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
    r.journal.mend();
    let mut log = Follow::default();
    r.journal.catch_up(&mut log);
    let st = &log.st;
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
        // Każdy plik jest na liście raz, a wpisy z tego przebiegu dotyczą tylko już przerobionych: stan z początku wystarcza.
        let prev = st.backup.get(*k).cloned();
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
        r.journal.note(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Intent, at: now() })?;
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
        r.journal.note(&Rec::Backup { disk: k.disk.clone(), rel: k.rel.clone(), st: BackupState::Done, at: now() })?;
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
    r.journal.catch_up(&mut log);
    let st = &log.st;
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

/* ===================================================================================================
   Etap D: wykonanie planu partiami (przenoszenie, kwarantanna duplikatów), cofanie i weryfikacja.
   Nic nigdy nie jest kasowane: oryginał po przeniesieniu i duplikat idą do kwarantanny `_FIBO_do_usuniecia/<partia>/…` na swoim dysku.
   Przed KAŻDYM krokiem sprawdzamy plik (niezmieniony od analizy), a przed każdym duplikatem kopię, która zostaje (istnieje, ma tę samą zawartość
   pełnego SHA-256 liczonego teraz, nie jest tym samym plikiem co duplikat, nie jest zaślepką z chmury).
   =================================================================================================== */

use std::collections::HashSet;

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExecProgress {
    /// preflight, run
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
    pub batch: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum ExecOutcome {
    Finished { done: u64, skipped: u64, renamed: u64 },
    /// Wstrzymane bez błędu (dysk odłączony, brak miejsca, brak kopii zapasowej): można wznowić.
    Halted(String),
    Cancelled,
    /// Program pyta, co zrobić (np. miejsce docelowe zajęte). Po odpowiedzi (`Rec::Decision`) wznawiamy.
    Decision { step: usize, what: String, detail: String },
}

pub struct Exec<'a> {
    pub plan: &'a Plan,
    pub batch: &'a str,
    pub live: &'a dyn Live,
    pub journal: &'a Journal,
    pub ctl: &'a Ctl,
    pub progress: &'a dyn Fn(&ExecProgress),
    pub hook: &'a dyn Fn(&str) -> Result<(), String>,
    /// Ile kroków w partii (po każdej partii wpis w dzienniku i punkt zatrzymania).
    pub batch_size: usize,
    /// Kroki, których nie ruszamy, z powodem (np. zdjęcie jest w bibliotece FIBO: osobny etap synchronizacji biblioteki).
    pub excluded: &'a HashMap<usize, String>,
    /// Po przeniesieniu pliku (ścieżka bezwzględna skąd, dokąd), jeszcze przed zapisem „zrobione”: tu biblioteka FIBO dostaje nową ścieżkę zdjęcia.
    /// Wywoływane też przy wznowieniu, więc musi być idempotentne.
    pub moved: &'a dyn Fn(&str, &str),
}

enum Flow {
    Next,
    Stop(ExecOutcome),
}

fn qpath(mount: &Path, batch: &str, rel: &str) -> PathBuf {
    abs(mount, &format!("{QDIR}/{batch}/{rel}"))
}

fn unique_free(p: &Path) -> PathBuf {
    if !case_exists(p) {
        return p.to_path_buf();
    }
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let mut n = 2;
    loop {
        let c = dir.join(format!("{stem} ({n}){ext}"));
        if !case_exists(&c) {
            return c;
        }
        n += 1;
    }
}

fn unchanged(p: &Path, pre: &Pre) -> bool {
    fs::metadata(p).map_or(false, |m| {
        let mt = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        m.is_file() && m.len() == pre.size && mt == pre.mtime
    })
}

fn sha_is(p: &Path, want: &str, ctl: &Ctl) -> bool {
    fs::metadata(p).map_or(false, |m| m.is_file()) && hash_file(p, ctl, |_| {}).map_or(false, |h| h == want)
}

/// Odpowiedź użytkownika na pytanie w trakcie: dla tego kroku albo dla wszystkich takich (numer kroku usize::MAX).
pub fn decision_for(j: &Journal, i: usize, what: &str) -> Option<String> {
    let (mut specific, mut global) = (None, None);
    for r in j.read() {
        if let Rec::Decision { i: ix, what: w, ans, .. } = r {
            if w == what {
                if ix == i {
                    specific = Some(ans);
                } else if ix == usize::MAX {
                    global = Some(ans);
                }
            }
        }
    }
    specific.or(global)
}

/// Gdzie jest teraz kopia, która ma zostać: jeśli to cel przenosin, to dopiero po jego wykonaniu; pominięte przenosiny zostawiają plik w starym miejscu.
fn resolve_witness(plan: &Plan, by_dst: &HashMap<Key, usize>, st: &JournalState, w: &Key) -> Option<Key> {
    match by_dst.get(w).map(|&n| &plan.steps[n]) {
        None => Some(w.clone()),
        Some(mv) => match st.steps.get(&mv.i) {
            Some(StepState::Done) => Some(w.clone()),
            Some(StepState::Skip(_)) => Some(mv.src.clone()),
            _ => None,
        },
    }
}

pub fn run_execute(e: &Exec) -> Result<ExecOutcome, String> {
    e.journal.mend();
    let mut log = Follow::default();
    e.journal.catch_up(&mut log);
    let st0 = &log.st;
    if !backup_ready(st0, e.plan) {
        return Ok(ExecOutcome::Halted("Najpierw trzeba zrobić i sprawdzić kopię zapasową.".into()));
    }
    let mut plan = st0.plan.clone().unwrap_or_else(|| e.plan.clone());
    let started = st0.steps.values().any(|s| matches!(s, StepState::Intent | StepState::Copied | StepState::Done));
    let halt = |why: String| -> Result<ExecOutcome, String> {
        let _ = e.journal.append(&Rec::Halt { why: why.clone(), at: now() });
        Ok(ExecOutcome::Halted(why))
    };
    for id in &plan.idents {
        match e.live.mount(&id.id) {
            None => return halt(format!("Dysk „{}” jest niedostępny. Podłącz go i wznów.", id.id)),
            Some(m) => {
                if !verify_ident(&m, id, e.ctl, !started) {
                    return halt(format!("Dysk „{}” wygląda na inny niż przy analizie. Nic nie zostało ruszone.", id.id));
                }
            }
        }
    }
    let total = plan.steps.len() as u64;
    let bytes_total: u64 = plan.steps.iter().filter(|s| s.kind == StepKind::Move).map(|s| s.pre.size).sum();
    let mut prog = ExecProgress { phase: "run".into(), total, bytes_total, ..Default::default() };
    let (mut done, mut skipped, mut renamed) = (0u64, 0u64, 0u64);
    let mut in_batch = 0usize;
    let mut idx = 0usize;
    let by_src: HashMap<Key, usize> = plan.steps.iter().enumerate().rev().map(|(n, s)| (s.src.clone(), n)).collect();
    let mut by_dst = plan.moves_by_dst();
    while idx < plan.steps.len() {
        let step = plan.steps[idx].clone();
        idx += 1;
        let st = &log.st;
        let prev = st.steps.get(&step.i).cloned();
        if matches!(prev, Some(StepState::Done) | Some(StepState::Skip(_))) {
            prog.done += 1;
            continue;
        }
        // Pauza (czekamy na kroku granicznym) i przerwanie.
        while e.ctl.get() == 1 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        if e.ctl.get() == 2 {
            let _ = e.journal.append(&Rec::Halt { why: "przerwano".into(), at: now() });
            return Ok(ExecOutcome::Cancelled);
        }
        prog.current = step.src.rel.clone();
        prog.batch = (in_batch / e.batch_size.max(1)) as u64;
        (e.progress)(&prog);
        let skip = |why: &str| -> Result<Flow, String> {
            e.journal.append(&Rec::Step { i: step.i, st: StepState::Skip(why.into()), at: now() })?;
            Ok(Flow::Next)
        };
        let flow = if let Some(why) = e.excluded.get(&step.i) {
            skip(why)?
        } else if step.kind == StepKind::Move && matches!(st.backup.get(&step.src), Some(BackupState::Skip(_))) {
            skip("kopia zapasowa tego pliku została pominięta")?
        } else {
            match step.kind {
                StepKind::Move => {
                    let v = plan.version;
                    let f = do_move(e, &mut plan, idx - 1, &by_src, prev, st, &skip)?;
                    if plan.version != v {
                        by_dst = plan.moves_by_dst();
                    }
                    f
                }
                StepKind::Dup => do_dup(e, &plan, &by_dst, &step, prev, st, &skip)?,
            }
        };
        match flow {
            Flow::Stop(o) => return Ok(o),
            Flow::Next => {}
        }
        e.journal.catch_up(&mut log);
        match log.st.steps.get(&step.i) {
            Some(StepState::Done) => {
                done += 1;
                if step.kind == StepKind::Move {
                    prog.bytes_done += step.pre.size;
                }
            }
            Some(StepState::Skip(_)) => skipped += 1,
            _ => {}
        }
        if plan.steps[idx - 1].dst != step.dst {
            renamed += 1;
        }
        prog.done += 1;
        in_batch += 1;
        if in_batch % e.batch_size.max(1) == 0 {
            e.journal.append(&Rec::BatchDone { n: in_batch, at: now() })?;
            (e.hook)("batch_done")?;
        }
    }
    e.journal.append(&Rec::Finished { at: now() })?;
    prog.phase = "done".into();
    (e.progress)(&prog);
    Ok(ExecOutcome::Finished { done, skipped, renamed })
}

/// `n`: pozycja kroku w planie, `by_src`: źródło → pozycja kroku.
fn do_move(e: &Exec, plan: &mut Plan, n: usize, by_src: &HashMap<Key, usize>, prev: Option<StepState>, st: &JournalState, skip: &dyn Fn(&str) -> Result<Flow, String>) -> Result<Flow, String> {
    let step = &plan.steps[n].clone();
    let dst0 = if let Some(ok) = &step.rider_of {
        // Plik towarzyszący jedzie za zdjęciem: tylko gdy zdjęcie jest już przeniesione, i pod jego (aktualną) nazwą.
        let Some(o) = by_src.get(ok).map(|&x| plan.steps[x].clone()) else { return skip("zdjęcia nie ma w planie") };
        if st.steps.get(&o.i) != Some(&StepState::Done) {
            return skip("zdjęcie nie zostało przeniesione");
        }
        let od = o.dst.clone().ok_or("krok bez celu")?;
        let Some(nk) = rider_dst(&step.src, &o.src, &od) else { return skip("nie da się ustalić nazwy obok zdjęcia") };
        if step.dst.as_ref() != Some(&nk) {
            plan.steps[n].dst = Some(nk.clone());
            plan.version += 1;
            e.journal.append(&Rec::Amend { plan: plan.clone(), at: now() })?;
        }
        nk
    } else {
        step.dst.clone().ok_or("krok bez celu")?
    };
    let (Some(sm), Some(dm)) = (e.live.mount(&step.src.disk), e.live.mount(&dst0.disk)) else {
        return Ok(Flow::Stop(ExecOutcome::Halted("Dysk niedostępny. Podłącz go i wznów.".into())));
    };
    let same = step.src.disk == dst0.disk;
    let sp = abs(&sm, &step.src.rel);
    let mut dp = abs(&dm, &dst0.rel);
    let qp = qpath(&sm, e.batch, &step.src.rel);
    let pre = &step.pre;
    // Wznowienie: dziennik mówi, co MIAŁO się dziać, dysk mówi, co się stało.
    if let Some(p @ (StepState::Intent | StepState::Copied)) = &prev {
        let obs = Observed { src_exists: sp.is_file(), dst_exists_ok: sha_is(&dp, &pre.sha, e.ctl), q_exists: qp.exists(), same_disk: same };
        match reconcile_move(p, &obs) {
            Resume::Done => {
                (e.moved)(&sp.display().to_string(), &dp.display().to_string());
                e.journal.note(&Rec::Step { i: step.i, st: StepState::Done, at: now() })?;
                return Ok(Flow::Next);
            }
            Resume::FinishCross => return finish_cross(e, step, &sp, &dp, &qp, false, skip),
            Resume::Redo => {}
        }
    }
    if !sp.is_file() {
        return skip("pliku już nie ma");
    }
    if e.live.cloud_only(&sp) {
        return skip("plik tylko w chmurze");
    }
    if !unchanged(&sp, pre) {
        return skip("plik zmieniony od analizy");
    }
    // Miejsce docelowe zajęte (także inną wielkością liter).
    if case_exists(&dp) {
        let identical = dp.is_file() && !e.live.same_file(&sp, &dp) && sha_is(&dp, &pre.sha, e.ctl);
        if identical {
            // Ta sama treść już leży w celu (np. po poprzednim, przerwanym przebiegu): oryginał to teraz duplikat, idzie do kwarantanny.
            e.journal.note(&Rec::Step { i: step.i, st: StepState::Copied, at: now() })?;
            return finish_cross(e, step, &sp, &dp, &qp, false, skip);
        }
        match decision_for(e.journal, step.i, "kolizja").as_deref() {
            Some("skip") => return skip("miejsce docelowe zajęte"),
            Some("rename") => {
                dp = unique_free(&dp);
                let rel = dp.strip_prefix(&dm).map(|r| r.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/")).unwrap_or_default();
                let newk = Key { disk: dst0.disk.clone(), rel };
                // Zmiana nazwy w planie: kroki, które opierają się na tym miejscu jako kopii, dostają nowe.
                for s in plan.steps.iter_mut() {
                    if s.i == step.i {
                        s.dst = Some(newk.clone());
                    }
                    if s.wit.as_ref() == Some(&dst0) {
                        s.wit = Some(newk.clone());
                    }
                }
                plan.version += 1;
                e.journal.append(&Rec::Amend { plan: plan.clone(), at: now() })?;
                e.journal.append(&Rec::Decision { i: step.i, what: "kolizja".into(), ans: "rename".into(), at: now() })?;
            }
            _ => {
                let _ = e.journal.append(&Rec::Halt { why: "czeka na decyzję".into(), at: now() });
                return Ok(Flow::Stop(ExecOutcome::Decision {
                    step: step.i,
                    what: "kolizja".into(),
                    detail: format!("Miejsce „{}” jest już zajęte. Co zrobić z plikiem „{}”: pominąć go czy zapisać pod nową nazwą?", dst0.rel, step.src.rel),
                }));
            }
        }
    }
    let dst_now = plan.steps[n].dst.clone().unwrap_or(dst0.clone());
    let step = &Step { dst: Some(dst_now), ..step.clone() };
    (e.hook)("before_intent")?;
    e.journal.append(&Rec::Step { i: step.i, st: StepState::Intent, at: now() })?;
    (e.hook)("after_intent")?;
    if let Some(d) = dp.parent() {
        fs::create_dir_all(d).map_err(|x| x.to_string())?;
    }
    if same {
        fs::rename(&sp, &dp).map_err(|x| format!("przeniesienie „{}”: {x}", step.src.rel))?;
        (e.hook)("after_rename")?;
        (e.moved)(&sp.display().to_string(), &dp.display().to_string());
        e.journal.note(&Rec::Step { i: step.i, st: StepState::Done, at: now() })?;
        return Ok(Flow::Next);
    }
    if let Some(free) = e.live.free(&dst0.disk) {
        if free < ((pre.size as f64) * SPACE_MARGIN) as u64 {
            let _ = e.journal.append(&Rec::Halt { why: "brak miejsca".into(), at: now() });
            return Ok(Flow::Stop(ExecOutcome::Halted(format!("Za mało miejsca na dysku docelowym dla „{}”. Zwolnij miejsce i wznów.", step.src.rel))));
        }
    }
    match copy_verified(&sp, &dp, e.ctl, |_, _| {}) {
        Ok(sha) if sha == pre.sha => {}
        Ok(_) => {
            let _ = fs::remove_file(&dp);
            return skip("zawartość inna niż przy analizie");
        }
        Err(x) if x == "przerwano" => {
            let _ = e.journal.append(&Rec::Halt { why: "przerwano".into(), at: now() });
            return Ok(Flow::Stop(ExecOutcome::Cancelled));
        }
        Err(x) if x.contains("zmieniony w trakcie") => return skip("plik zmieniony w trakcie kopiowania"),
        Err(x) => return Ok(Flow::Stop(ExecOutcome::Halted(format!("Kopiowanie „{}” zatrzymane: {x}. Sprawdź dyski i wznów.", step.src.rel)))),
    }
    (e.hook)("after_copy")?;
    e.journal.note(&Rec::Step { i: step.i, st: StepState::Copied, at: now() })?;
    (e.hook)("after_copied_record")?;
    finish_cross(e, step, &sp, &dp, &qp, true, skip)
}

/// `fresh`: `copy_verified` przed chwilą przeczytało kopię z powrotem i porównało SHA-256, więc drugi raz nie czytamy (tylko rozmiar).
/// Po skopiowaniu: kopia docelowa musi mieć właściwą sumę, a źródło nie może się zmienić; dopiero wtedy oryginał idzie do kwarantanny.
fn finish_cross(e: &Exec, step: &Step, sp: &Path, dp: &Path, qp: &Path, fresh: bool, skip: &dyn Fn(&str) -> Result<Flow, String>) -> Result<Flow, String> {
    let pre = &step.pre;
    let copy_ok = if fresh { fs::metadata(dp).map_or(false, |m| m.is_file() && m.len() == pre.size) } else { sha_is(dp, &pre.sha, e.ctl) };
    if !copy_ok {
        return skip("kopia docelowa nie zgadza się z oryginałem");
    }
    if !sp.is_file() {
        (e.moved)(&sp.display().to_string(), &dp.display().to_string());
        e.journal.note(&Rec::Step { i: step.i, st: StepState::Done, at: now() })?;
        return Ok(Flow::Next);
    }
    if !unchanged(sp, pre) {
        return skip("źródło zmienione po kopiowaniu, zostaje na miejscu");
    }
    (e.hook)("before_quarantine")?;
    let q = unique_free(qp);
    if let Some(d) = q.parent() {
        fs::create_dir_all(d).map_err(|x| x.to_string())?;
    }
    fs::rename(sp, &q).map_err(|x| format!("kwarantanna „{}”: {x}", step.src.rel))?;
    (e.hook)("after_quarantine")?;
    (e.moved)(&sp.display().to_string(), &dp.display().to_string());
    e.journal.note(&Rec::Step { i: step.i, st: StepState::Done, at: now() })?;
    Ok(Flow::Next)
}

fn do_dup(e: &Exec, plan: &Plan, by_dst: &HashMap<Key, usize>, step: &Step, prev: Option<StepState>, st: &JournalState, skip: &dyn Fn(&str) -> Result<Flow, String>) -> Result<Flow, String> {
    let w = step.wit.clone().ok_or("krok bez kopii, która zostaje")?;
    let Some(sm) = e.live.mount(&step.src.disk) else { return Ok(Flow::Stop(ExecOutcome::Halted("Dysk niedostępny. Podłącz go i wznów.".into()))) };
    let sp = abs(&sm, &step.src.rel);
    let qp = qpath(&sm, e.batch, &step.src.rel);
    let pre = &step.pre;
    if let Some(p @ (StepState::Intent | StepState::Copied)) = &prev {
        let obs = Observed { src_exists: sp.is_file(), dst_exists_ok: false, q_exists: qp.exists(), same_disk: true };
        if reconcile_dup(p, &obs) == Resume::Done {
            e.journal.note(&Rec::Step { i: step.i, st: StepState::Done, at: now() })?;
            return Ok(Flow::Next);
        }
    }
    if !sp.is_file() {
        return skip("pliku już nie ma");
    }
    if !unchanged(&sp, pre) {
        return skip("plik zmieniony od analizy");
    }
    // STRAŻNIK OSTATNIEJ KOPII, przed KAŻDYM duplikatem.
    let Some(wk) = resolve_witness(plan, by_dst, st, &w) else { return skip("kopia, która miała zostać, nie jest jeszcze na swoim miejscu") };
    if is_special(&wk.rel) {
        return skip("kopia leży w kwarantannie lub kopii zapasowej: to nie jest kopia");
    }
    let Some(wm) = e.live.mount(&wk.disk) else { return Ok(Flow::Stop(ExecOutcome::Halted("Dysk z kopią jest niedostępny. Podłącz go i wznów.".into()))) };
    let wp = abs(&wm, &wk.rel);
    if !wp.is_file() {
        return skip("kopia, która miała zostać, nie istnieje");
    }
    if e.live.cloud_only(&wp) {
        return skip("kopia jest tylko w chmurze: to nie jest kopia");
    }
    if e.live.same_file(&sp, &wp) {
        return skip("to ten sam plik (dowiązanie), nie druga kopia");
    }
    if !sha_is(&wp, &pre.sha, e.ctl) {
        return skip("kopia ma inną zawartość niż przy analizie");
    }
    (e.hook)("before_intent")?;
    e.journal.append(&Rec::Step { i: step.i, st: StepState::Intent, at: now() })?;
    (e.hook)("after_intent")?;
    let q = unique_free(&qp);
    if let Some(d) = q.parent() {
        fs::create_dir_all(d).map_err(|x| x.to_string())?;
    }
    fs::rename(&sp, &q).map_err(|x| format!("kwarantanna „{}”: {x}", step.src.rel))?;
    (e.hook)("after_quarantine")?;
    e.journal.note(&Rec::Step { i: step.i, st: StepState::Done, at: now() })?;
    Ok(Flow::Next)
}

/* ===== Cofanie ===== */

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UndoReport {
    pub restored: u64,
    /// Co się nie udało albo wymaga uwagi (plik zmieniony po porządkach, miejsce zajęte): nic nie jest kasowane.
    pub problems: Vec<String>,
}

/// Cofa wykonane kroki w odwrotnej kolejności (wszystkie albo wybrane). NIGDY niczego nie kasuje: nadmiar trafia do kwarantanny cofnięcia.
pub fn undo_run(plan: &Plan, batch: &str, live: &dyn Live, journal: &Journal, ctl: &Ctl, only: Option<&HashSet<usize>>) -> Result<UndoReport, String> {
    undo_run_with(plan, batch, live, journal, ctl, only, &|_, _| {})
}

/// Jak `undo_run`, a `moved(skąd, dokąd)` informuje o każdym pliku, który wrócił na dawne miejsce (biblioteka FIBO wraca do dawnych ścieżek).
pub fn undo_run_with(plan: &Plan, batch: &str, live: &dyn Live, journal: &Journal, ctl: &Ctl, only: Option<&HashSet<usize>>, moved: &dyn Fn(&str, &str)) -> Result<UndoReport, String> {
    let st = journal.state();
    let plan = st.plan.clone().unwrap_or_else(|| plan.clone());
    let mut rep = UndoReport::default();
    for step in plan.steps.iter().rev() {
        if st.steps.get(&step.i) != Some(&StepState::Done) {
            continue;
        }
        if only.map_or(false, |o| !o.contains(&step.i)) {
            continue;
        }
        let Some(sm) = live.mount(&step.src.disk) else {
            rep.problems.push(format!("Dysk „{}” niedostępny: krok {} nie cofnięty.", step.src.disk, step.i + 1));
            continue;
        };
        let sp = abs(&sm, &step.src.rel);
        let q = qpath(&sm, batch, &step.src.rel);
        // Oryginał (albo duplikat) w kwarantannie; kwarantanna mogła dostać nazwę z numerem, więc szukamy pierwszej istniejącej.
        let qfile = if q.is_file() { Some(q.clone()) } else { (2..10).map(|n| numbered(&q, n)).find(|c| c.is_file()) };
        match step.kind {
            StepKind::Dup => {
                let Some(qf) = qfile else {
                    rep.problems.push(format!("„{}” już nie ma w kwarantannie.", step.src.rel));
                    continue;
                };
                let mut tgt = sp.clone();
                if case_exists(&tgt) {
                    rep.problems.push(format!("„{}”: miejsce zajęte, odtwarzam jako „.odtworzony”.", step.src.rel));
                    tgt = PathBuf::from(format!("{}.odtworzony", sp.display()));
                }
                if let Some(d) = tgt.parent() {
                    fs::create_dir_all(d).map_err(|x| x.to_string())?;
                }
                fs::rename(&qf, &tgt).map_err(|x| x.to_string())?;
                journal.append(&Rec::Step { i: step.i, st: StepState::Undone, at: now() })?;
                rep.restored += 1;
            }
            StepKind::Move => {
                let d = step.dst.clone().ok_or("krok bez celu")?;
                let Some(dm) = live.mount(&d.disk) else {
                    rep.problems.push(format!("Dysk „{}” niedostępny: krok {} nie cofnięty.", d.disk, step.i + 1));
                    continue;
                };
                let dp = abs(&dm, &d.rel);
                let dst_ok = sha_is(&dp, &step.pre.sha, ctl);
                if step.src.disk == d.disk {
                    if !dst_ok {
                        rep.problems.push(format!("„{}”: plik zmieniony po porządkach albo zniknął, zostaje tam, gdzie jest.", d.rel));
                        continue;
                    }
                    if case_exists(&sp) {
                        rep.problems.push(format!("„{}”: dawne miejsce jest zajęte, plik zostaje w nowym.", step.src.rel));
                        continue;
                    }
                    if let Some(p) = sp.parent() {
                        fs::create_dir_all(p).map_err(|x| x.to_string())?;
                    }
                    fs::rename(&dp, &sp).map_err(|x| x.to_string())?;
                    moved(&dp.display().to_string(), &sp.display().to_string());
                } else {
                    let Some(qf) = qfile else {
                        rep.problems.push(format!("Oryginału „{}” już nie ma w kwarantannie: nie cofam, nowy plik zostaje.", step.src.rel));
                        continue;
                    };
                    let mut tgt = sp.clone();
                    if case_exists(&tgt) {
                        rep.problems.push(format!("„{}”: dawne miejsce jest zajęte, odtwarzam jako „.odtworzony”.", step.src.rel));
                        tgt = PathBuf::from(format!("{}.odtworzony", sp.display()));
                    }
                    if let Some(p) = tgt.parent() {
                        fs::create_dir_all(p).map_err(|x| x.to_string())?;
                    }
                    fs::rename(&qf, &tgt).map_err(|x| x.to_string())?;
                    if dst_ok {
                        moved(&dp.display().to_string(), &tgt.display().to_string());
                        // Nowy egzemplarz idzie do kwarantanny cofnięcia (nie kasujemy).
                        let dq = unique_free(&qpath(&dm, &format!("{batch}_cofniecie"), &d.rel));
                        if let Some(p) = dq.parent() {
                            fs::create_dir_all(p).map_err(|x| x.to_string())?;
                        }
                        fs::rename(&dp, &dq).map_err(|x| x.to_string())?;
                    } else {
                        rep.problems.push(format!("„{}”: nowy plik zmieniony po porządkach, zostaje obok przywróconego oryginału.", d.rel));
                    }
                }
                journal.append(&Rec::Step { i: step.i, st: StepState::Undone, at: now() })?;
                rep.restored += 1;
            }
        }
    }
    Ok(rep)
}

fn numbered(q: &Path, n: usize) -> PathBuf {
    let name = q.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    q.with_file_name(format!("{stem} ({n}){ext}"))
}

/* ===== Weryfikacja końcowa ===== */

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerifyReport {
    pub checked: u64,
    pub ok: u64,
    pub problems: Vec<String>,
}

/// Po wykonaniu: dla każdego wykonanego kroku sprawdza, że żywy egzemplarz istnieje i ma właściwy SHA-256 (nowe miejsce albo kopia, która została),
/// a oryginał/duplikat leży w kwarantannie. Każdy problem jest wymieniony z nazwy.
pub fn verify_run(plan: &Plan, batch: &str, live: &dyn Live, journal: &Journal, ctl: &Ctl) -> VerifyReport {
    verify_run_with(plan, batch, live, journal, ctl, &|_| {})
}

/// Jak `verify_run`, z postępem. Po przerwaniu (`ctl` = 2) raport jest niepełny i wołający go odrzuca.
pub fn verify_run_with(plan: &Plan, batch: &str, live: &dyn Live, journal: &Journal, ctl: &Ctl, progress: &dyn Fn(&ExecProgress)) -> VerifyReport {
    let st = journal.state();
    let plan = st.plan.clone().unwrap_or_else(|| plan.clone());
    let mut r = VerifyReport::default();
    let by_dst = plan.moves_by_dst();
    let steps: Vec<&Step> = plan.steps.iter().filter(|s| st.steps.get(&s.i) == Some(&StepState::Done)).collect();
    let mut prog = ExecProgress { phase: "verify".into(), total: steps.len() as u64, bytes_total: steps.iter().map(|s| s.pre.size).sum(), ..Default::default() };
    // Jedna kopia bywa świadkiem kilku duplikatów: czytamy ją raz.
    let mut good: HashSet<Key> = HashSet::new();
    for step in steps {
        if ctl.get() == 2 {
            break;
        }
        prog.current = step.src.rel.clone();
        progress(&prog);
        prog.done += 1;
        prog.bytes_done += step.pre.size;
        r.checked += 1;
        let live_key = match step.kind {
            StepKind::Move => step.dst.clone(),
            StepKind::Dup => step.wit.as_ref().and_then(|w| resolve_witness(&plan, &by_dst, &st, w)),
        };
        let Some(k) = live_key else {
            r.problems.push(format!("krok {}: brak miejsca żywego egzemplarza", step.i + 1));
            continue;
        };
        let Some(m) = live.mount(&k.disk) else {
            r.problems.push(format!("„{}”: dysk niedostępny, nie da się sprawdzić", k.rel));
            continue;
        };
        if !good.contains(&k) && !sha_is(&abs(&m, &k.rel), &step.pre.sha, ctl) {
            r.problems.push(format!("„{}”: brak żywego egzemplarza o właściwej zawartości", k.rel));
            continue;
        }
        good.insert(k);
        let same_disk_move = step.kind == StepKind::Move && step.dst.as_ref().map_or(false, |d| d.disk == step.src.disk);
        if !same_disk_move {
            if let Some(sm) = live.mount(&step.src.disk) {
                let q = qpath(&sm, batch, &step.src.rel);
                if !(q.is_file() || (2..10).any(|n| numbered(&q, n).is_file())) {
                    r.problems.push(format!("„{}”: nie ma jej w kwarantannie (a krok jest zapisany jako wykonany)", step.src.rel));
                    continue;
                }
            }
        }
        r.ok += 1;
    }
    r
}
