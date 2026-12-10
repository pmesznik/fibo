//! Pełny porządek, etap C: kopia zapasowa jedynych egzemplarzy (bez Tauri, testowalna na sztucznych dyskach).
//!
//! Zasady:
//! 1. Przed kopiowaniem sprawdzamy dyski (tożsamość), miejsce (z zapasem 5%) i to, że plik nie zmienił się od analizy.
//! 2. Każdy plik: zapis „zamiar” w dzienniku, kopia przez `copy_verified` (SHA-256 liczone w trakcie czytania i jeszcze raz z zapisanego pliku, zapis pod nazwą tymczasową
//!    i dopiero potem właściwa nazwa), zapis „zrobione” w dzienniku. Przerwanie w dowolnym miejscu nie psuje niczego: wznowienie uzgadnia dziennik z dyskiem.
//! 3. Tuż przed pierwszą zmianą (koniec kopii) wszystkie kopie są sprawdzane jeszcze raz, pełnym SHA-256. Uszkodzoną kopię robimy od nowa (jedno ponowienie), a jeśli się nie da, stop.
//! 4. Kopia leży w folderze kopii zapasowej (`_FIBO_kopia`), który nie jest nigdy „drugą kopią” przy ocenie bezpieczeństwa.
//! 5. Wstrzymanie, przerwanie, odłączenie dysku i brak miejsca zatrzymują pracę bez błędu: stan zostaje w dzienniku, można wznowić.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::diskops_core::{copy_verified, hash_file, now, Ctl};
use crate::pelny_core::*;

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupProgress {
    /// preflight, copy, verify, done
    pub phase: String,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum BackupOutcome {
    /// Wszystkie kopie zrobione i sprawdzone ponownie. `skipped`: pliki pominięte (zmienione albo tylko w chmurze): ich przeniesienie też zostanie pominięte.
    Done { copied: u64, reused: u64, skipped: Vec<Key>, bytes: u64 },
    /// Wstrzymane bez błędu (dysk odłączony, brak miejsca, awaria zapisu): można wznowić.
    Halted(String),
    Cancelled,
}

pub struct Run<'a> {
    pub plan: &'a Plan,
    pub batch: &'a str,
    pub live: &'a dyn Live,
    pub journal: &'a Journal,
    pub ctl: &'a Ctl,
    pub progress: &'a dyn Fn(&BackupProgress),
    /// Punkty wstrzyknięcia awarii w testach (zwrócenie Err udaje zamknięcie programu w tym miejscu). W programie: zawsze Ok.
    pub hook: &'a dyn Fn(&str) -> Result<(), String>,
}

/// Ścieżka kopii zapasowej pliku: `<dysk kopii>/_FIBO_kopia/<partia>/<dysk źródłowy>/<ścieżka>`.
pub fn backup_path(mount: &Path, batch: &str, k: &Key) -> PathBuf {
    let disk: String = k.disk.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    abs(mount, &format!("{BDIR}/{batch}/{disk}/{}", k.rel))
}

/// Wynik pomocniczy: przerwanie awarią testową to Err("crash:..."), reszta to normalny wynik.
pub fn run_backup(r: &Run) -> Result<BackupOutcome, String> {
    let plan = r.plan;
    let files: Vec<&Key> = plan.backup.files.iter().collect();
    let pre: HashMap<&Key, &Pre> = plan.steps.iter().filter(|s| s.kind == StepKind::Move).map(|s| (&s.src, &s.pre)).collect();
    let bytes_total: u64 = files.iter().filter_map(|k| pre.get(k)).map(|p| p.size).sum();
    let mut prog = BackupProgress { phase: "preflight".into(), files_total: files.len() as u64, bytes_total, ..Default::default() };
    (r.progress)(&prog);
    if plan.backup.mode == BackupMode::Index || files.is_empty() {
        return Ok(BackupOutcome::Done { copied: 0, reused: 0, skipped: vec![], bytes: 0 });
    }
    let Some(bd) = plan.backup.disk.clone() else { return Ok(BackupOutcome::Halted("Nie wskazano dysku na kopię zapasową.".into())) };
    let halt = |why: String| -> Result<BackupOutcome, String> {
        let _ = r.journal.append(&Rec::Halt { why: why.clone(), at: now() });
        Ok(BackupOutcome::Halted(why))
    };
    if r.journal.read().is_empty() {
        r.journal.append(&Rec::Start { plan: plan.clone(), batch: r.batch.to_string(), at: now() })?;
    }
    let st = r.journal.state();
    if r.ctl.get() == 2 {
        let _ = r.journal.append(&Rec::Halt { why: "przerwano".into(), at: now() });
        return Ok(BackupOutcome::Cancelled);
    }
    // Tożsamość dysków (przed pierwszą zmianą wolno użyć też próbki z plików, które plan ruszy).
    let Some(bm) = r.live.mount(&bd) else { return halt(format!("Dysk kopii zapasowej „{bd}” jest niedostępny. Podłącz go i wznów.")) };
    for id in &plan.idents {
        match r.live.mount(&id.id) {
            None => return halt(format!("Dysk „{}” jest niedostępny. Podłącz go i wznów.", id.id)),
            Some(m) => {
                if !verify_ident(&m, id, r.ctl, true) {
                    return halt(format!("Dysk „{}” wygląda na inny niż przy analizie. Nic nie zostało ruszone.", id.id));
                }
            }
        }
    }
    // Miejsce: tylko na to, czego jeszcze nie skopiowano.
    let todo_bytes: u64 = files.iter().filter(|k| !matches!(st.backup.get(**k), Some(BackupState::Done) | Some(BackupState::Skip(_)))).filter_map(|k| pre.get(*k)).map(|p| p.size).sum();
    let need = (todo_bytes as f64 * SPACE_MARGIN).ceil() as u64;
    if let Some(free) = r.live.free(&bd) {
        if free < need {
            return halt(format!("Za mało miejsca na dysku kopii: potrzeba {} MB z zapasem, wolne {} MB. Zwolnij miejsce albo wybierz inny dysk i wznów.", need / 1_000_000, free / 1_000_000));
        }
    }
    prog.phase = "copy".into();
    let (mut copied, mut reused, mut done_bytes) = (0u64, 0u64, 0u64);
    for k in &files {
        let Some(p) = pre.get(k) else { continue };
        prog.current = k.rel.clone();
        (r.progress)(&prog);
        if r.ctl.get() == 2 {
            let _ = r.journal.append(&Rec::Halt { why: "przerwano".into(), at: now() });
            return Ok(BackupOutcome::Cancelled);
        }
        let prev = r.journal.state().backup.get(*k).cloned();
        let src_m = r.live.mount(&k.disk).ok_or("dysk źródłowy zniknął")?;
        let sp = abs(&src_m, &k.rel);
        let dp = backup_path(&bm, r.batch, k);
        if let Some(BackupState::Skip(_)) = prev {
            prog.files_done += 1;
            continue;
        }
        // Już zrobione: kopia na miejscu i zgadza się rozmiar (pełne sprawdzenie robi przejście końcowe).
        if prev == Some(BackupState::Done) && fs::metadata(&dp).map_or(false, |m| m.len() == p.size) {
            reused += 1;
            prog.files_done += 1;
            prog.bytes_done += p.size;
            continue;
        }
        // Plik źródłowy: jest, nie zmienił się od analizy, nie jest zaślepką z chmury.
        match fs::metadata(&sp) {
            Err(_) => {
                r.journal.append(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Skip("pliku już nie ma".into()), at: now() })?;
                prog.files_done += 1;
                continue;
            }
            Ok(md) => {
                let mt = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                if r.live.cloud_only(&sp) || md.len() != p.size || mt != p.mtime {
                    let why = if r.live.cloud_only(&sp) { "plik tylko w chmurze" } else { "plik zmieniony od analizy" };
                    r.journal.append(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Skip(why.into()), at: now() })?;
                    prog.files_done += 1;
                    continue;
                }
            }
        }
        (r.hook)("before_intent")?;
        r.journal.append(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Intent, at: now() })?;
        (r.hook)("after_intent")?;
        if let Some(d) = dp.parent() {
            if let Err(e) = fs::create_dir_all(d) {
                return halt(format!("Nie można utworzyć folderu kopii: {e}"));
            }
        }
        // Po przerwaniu mogła zostać kompletna kopia z poprzedniego razu: jeśli się zgadza, bierzemy ją.
        let existing_ok = fs::metadata(&dp).map_or(false, |m| m.len() == p.size) && hash_file(&dp, r.ctl, |_| {}).map_or(false, |h| h == p.sha);
        if !existing_ok {
            let mut last = 0u64;
            let res = copy_verified(&sp, &dp, r.ctl, |n, verify| {
                if !verify {
                    last += n;
                }
            });
            match res {
                Ok(sha) if sha == p.sha => {}
                Ok(_) => {
                    let _ = fs::remove_file(&dp);
                    r.journal.append(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Skip("zawartość inna niż przy analizie".into()), at: now() })?;
                    prog.files_done += 1;
                    continue;
                }
                Err(e) if e == "przerwano" => {
                    let _ = r.journal.append(&Rec::Halt { why: "przerwano".into(), at: now() });
                    return Ok(BackupOutcome::Cancelled);
                }
                Err(e) if e.contains("zmieniony w trakcie") => {
                    r.journal.append(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Skip("plik zmieniony w trakcie kopiowania".into()), at: now() })?;
                    prog.files_done += 1;
                    continue;
                }
                Err(e) => return halt(format!("Kopiowanie „{}” zatrzymane: {e}. Sprawdź dyski i wznów.", k.rel)),
            }
        }
        (r.hook)("after_copy")?;
        r.journal.append(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Done, at: now() })?;
        copied += 1;
        done_bytes += p.size;
        prog.files_done += 1;
        prog.bytes_done += p.size;
    }
    // Przejście końcowe: każda kopia jeszcze raz pełnym SHA-256, tuż przed pierwszą zmianą.
    prog.phase = "verify".into();
    prog.files_done = 0;
    prog.bytes_done = 0;
    (r.hook)("before_final_verify")?;
    let st = r.journal.state();
    let mut skipped: Vec<Key> = vec![];
    for k in &files {
        let Some(p) = pre.get(k) else { continue };
        match st.backup.get(*k) {
            Some(BackupState::Skip(_)) | None => {
                skipped.push((*k).clone());
                prog.files_done += 1;
                continue;
            }
            _ => {}
        }
        prog.current = k.rel.clone();
        (r.progress)(&prog);
        if r.ctl.get() == 2 {
            let _ = r.journal.append(&Rec::Halt { why: "przerwano".into(), at: now() });
            return Ok(BackupOutcome::Cancelled);
        }
        let dp = backup_path(&bm, r.batch, k);
        let ok = |ctl: &Ctl| fs::metadata(&dp).map_or(false, |m| m.len() == p.size) && hash_file(&dp, ctl, |_| {}).map_or(false, |h| h == p.sha);
        if !ok(r.ctl) {
            if r.ctl.get() == 2 {
                return Ok(BackupOutcome::Cancelled);
            }
            // Jedno ponowienie: kopia uszkodzona lub zniknęła, oryginał jeszcze jest na miejscu (nic nie ruszaliśmy).
            let src_m = r.live.mount(&k.disk).ok_or("dysk źródłowy zniknął")?;
            let sp = abs(&src_m, &k.rel);
            let _ = fs::remove_file(&dp);
            match copy_verified(&sp, &dp, r.ctl, |_, _| {}) {
                Ok(sha) if sha == p.sha => {}
                _ => return halt(format!("Kopia zapasowa „{}” jest uszkodzona i nie udało się zrobić jej od nowa. Nic nie zostało ruszone.", k.rel)),
            }
        }
        prog.files_done += 1;
        prog.bytes_done += p.size;
    }
    r.journal.append(&Rec::BackupVerified { files: files.len() - skipped.len(), at: now() })?;
    prog.phase = "done".into();
    (r.progress)(&prog);
    Ok(BackupOutcome::Done { copied, reused, skipped, bytes: done_bytes })
}

/// Czy można przejść do zmian: wszystkie kopie zrobione albo świadomie pominięte i sprawdzone ponownie.
pub fn backup_ready(st: &JournalState, plan: &Plan) -> bool {
    if plan.backup.mode == BackupMode::Index || plan.backup.files.is_empty() {
        return true;
    }
    st.backup_verified && plan.backup.files.iter().all(|k| matches!(st.backup.get(k), Some(BackupState::Done) | Some(BackupState::Skip(_))))
}
