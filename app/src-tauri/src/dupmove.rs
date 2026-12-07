//! Przenoszenie duplikatów na inny dysk (etap 2). Zamiast kasować, FIBO kopiuje nadmiarowe zdjęcia do wskazanego folderu na innym dysku,
//! sprawdza kopię sumą SHA-256 (odczyt pliku docelowego od nowa po zapisie) i dopiero wtedy usuwa oryginał z dotychczasowego miejsca.
//! Kopia, która „zostaje” w bibliotece, jest sprawdzana tak samo jak przy Koszu (`dups::check_pairs`). Nic nie jest nadpisywane:
//! gdy plik o tej nazwie już leży w miejscu docelowym, dostaje inną nazwę (albo jest uznany za już przeniesiony, jeśli ma identyczną sumę).
//! Układ folderów zostaje zachowany: `Z:\Foto\2019\a.jpg` trafia do `<cel>\Z\Foto\2019\a.jpg` (UNC: `<cel>\serwer\udział\...`).
//!
//! Dysk wirtualny w rodzaju pCloud Drive: wolne miejsce bywa nieznane albo oznacza limit konta, a zapis idzie przez lokalną pamięć podręczną
//! i wysyłanie do chmury odbywa się w tle. Dlatego plik jest najpierw zapisywany pod nazwą tymczasową (`.fibo-part`), sprawdzany i dopiero
//! potem przemianowywany, a program po sprawdzeniu nie zakłada nic poza tym, co odczytał z dysku.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::State;

use crate::dups::{check_pairs, stamp, DupDelete, DupSkip};
use crate::{locks, AppState};

/// Dziennik przeniesionych duplikatów (obok bazy biblioteki).
pub const LOG_NAME: &str = "przeniesione-duplikaty.log";
const PART_EXT: &str = "fibo-part";
/// Zapas wolnego miejsca ponad sumę rozmiarów (system plików, rozmiar klastra, pliki tymczasowe).
const MIN_MARGIN: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Default, Debug)]
pub struct DupMoveReport {
    pub moved: usize,
    pub bytes: u64,
    pub skipped: Vec<DupSkip>,
    pub log: String,
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 pliku, czytanego od początku do końca.
pub fn sha256_file(p: &Path) -> io::Result<String> {
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(&h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

/// Ścieżka w folderze docelowym z zachowaniem układu folderów (litera dysku albo „serwer\udział” stają się pierwszym podfolderem).
pub fn dest_for(dest: &Path, src: &Path) -> PathBuf {
    let mut out = dest.to_path_buf();
    for c in src.components() {
        match c {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy().to_string();
                let s = s.trim_start_matches(r"\\?\UNC\").trim_start_matches(r"\\?\").trim_start_matches(r"\\").trim_end_matches(':').replace([':', '?'], "");
                for part in s.split('\\').filter(|x| !x.is_empty()) {
                    out.push(part);
                }
            }
            Component::Normal(n) => out.push(n),
            _ => {}
        }
    }
    out
}

/// Wolna nazwa: `a.jpg`, potem `a (2).jpg`, `a (3).jpg`...
fn unique(p: &Path) -> PathBuf {
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| p.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|c| !c.exists())
        .unwrap()
}

/// Kopiuje plik do `dst` przez plik tymczasowy i sprawdza zapis sumą SHA-256 odczytaną z dysku docelowego. Zwraca sumę.
/// Przy każdym błędzie plik tymczasowy jest usuwany, a `dst` nie powstaje.
pub fn copy_verified(src: &Path, dst: &Path) -> Result<String, String> {
    copy_verified_hook(src, dst, &|_| {})
}

/// Jak `copy_verified`; `after_write` jest wołane po zapisie pliku tymczasowego, a przed jego sprawdzeniem (w testach psuje kopię).
pub fn copy_verified_hook(src: &Path, dst: &Path, after_write: &dyn Fn(&Path)) -> Result<String, String> {
    let before = fs::metadata(src).map(|m| (m.len(), m.modified().ok())).map_err(|e| format!("nie można odczytać pliku: {e}"))?;
    let part = dst.with_file_name(format!("{}.{PART_EXT}", dst.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()));
    let run = || -> Result<String, String> {
        if let Some(dir) = dst.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("nie można utworzyć folderu {}: {e}", dir.display()))?;
        }
        let mut input = File::open(src).map_err(|e| format!("nie można odczytać pliku: {e}"))?;
        let mut out = OpenOptions::new().write(true).create_new(true).open(&part).map_err(|e| format!("nie można zapisać pliku docelowego: {e}"))?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = input.read(&mut buf).map_err(|e| format!("błąd odczytu: {e}"))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| format!("błąd zapisu (brak miejsca?): {e}"))?;
        }
        out.sync_all().map_err(|e| format!("błąd zapisu: {e}"))?;
        drop(out);
        after_write(&part);
        let want = hex(&h.finalize());
        let got = sha256_file(&part).map_err(|e| format!("nie udało się sprawdzić kopii: {e}"))?;
        // Oryginał nie mógł się zmienić w trakcie kopiowania (inaczej kopia byłaby nieaktualna, a oryginał usuwany).
        let after = fs::metadata(src).map(|m| (m.len(), m.modified().ok())).map_err(|e| e.to_string())?;
        if after != before {
            return Err("plik został zmieniony w trakcie kopiowania".into());
        }
        if got != want {
            return Err("suma SHA-256 kopii różni się od oryginału".into());
        }
        // Rozmiar na dysku docelowym musi zgadzać się z oryginałem (dysk wirtualny mógłby zgłosić inny).
        if fs::metadata(&part).map_err(|e| e.to_string())?.len() != fs::metadata(src).map_err(|e| e.to_string())?.len() {
            return Err("rozmiar kopii różni się od oryginału".into());
        }
        fs::rename(&part, dst).map_err(|e| format!("nie można nadać kopii nazwy: {e}"))?;
        Ok(want)
    };
    let r = run();
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r
}

/// Wolne miejsce na dysku, na którym leży `p` (None: nie wiadomo, np. dysk wirtualny nie podaje).
#[cfg(windows)]
pub fn free_space(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
    w.push(0);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: wskaźniki wskazują na lokalne zmienne, a `w` jest zakończone zerem.
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0 && total > 0).then_some(avail)
}
#[cfg(not(windows))]
pub fn free_space(_p: &Path) -> Option<u64> {
    None
}

/// Czy plik jest tylko w chmurze (OneDrive, Dropbox, Dysk Google, pCloud jako „pliki na żądanie”): jego odczyt pobrałby go z internetu.
#[cfg(windows)]
pub fn cloud_only(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    // OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS
    const CLOUD: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
    fs::symlink_metadata(p).map(|m| m.file_attributes() & CLOUD != 0).unwrap_or(false)
}
#[cfg(not(windows))]
pub fn cloud_only(_p: &Path) -> bool {
    false
}

/// Przenosi pary na inny dysk (patrz opis modułu). `free`: zwraca wolne miejsce w folderze docelowym; `del`: usuwa oryginał po sprawdzeniu kopii;
/// `progress(zrobione, wszystkie)` jest wołane po każdym pliku.
#[allow(clippy::too_many_arguments)]
pub fn move_duplicates_core(
    state: &AppState,
    items: &[DupDelete],
    dest: &Path,
    allow_similar: bool,
    allow_download: bool,
    confirm: Option<String>,
    free: &dyn Fn(&Path) -> Option<u64>,
    cloud: &dyn Fn(&Path) -> bool,
    del: &dyn Fn(&str) -> Result<(), String>,
    log: Option<&Path>,
    progress: &dyn Fn(usize, usize),
) -> Result<DupMoveReport, String> {
    if !dest.is_dir() {
        return Err(format!("Folder docelowy nie istnieje: {}", dest.display()));
    }
    // Cel w folderze obserwowanym przez FIBO oznaczałby, że przeniesione zdjęcia znowu staną się duplikatami.
    let dest_canon = fs::canonicalize(dest).unwrap_or_else(|_| dest.to_path_buf());
    {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare("SELECT path FROM roots").map_err(|e| e.to_string())?;
        let roots: Vec<String> = stmt.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
        for r in roots {
            let rc = fs::canonicalize(&r).unwrap_or_else(|_| PathBuf::from(&r));
            if dest_canon.starts_with(&rc) || rc.starts_with(&dest_canon) {
                return Err(format!("Folder docelowy musi leżeć poza folderami biblioteki ({r}). Wybierz folder na innym dysku."));
            }
        }
    }
    // Pliki „tylko w chmurze” pomijamy, dopóki nie ma zgody na pobranie: porównanie i kopiowanie ściągnęłoby je z internetu.
    let mut skipped = Vec::new();
    let mut local_items = Vec::new();
    for it in items {
        let paths = (crate::photo_path(state, it.id), crate::photo_path(state, it.keep));
        let online = |r: &Result<(String, Option<String>, Option<String>), String>| r.as_ref().map(|(p, _, _)| cloud(Path::new(p))).unwrap_or(false);
        if !allow_download && (online(&paths.0) || online(&paths.1)) {
            if let Ok((p, _, _)) = paths.0 {
                skipped.push(DupSkip { path: p, reason: "plik (lub jego kopia) jest tylko w chmurze; pobierz go albo zezwól na pobieranie".into() });
            }
            continue;
        }
        local_items.push(it.clone());
    }
    let (checked, skipped2) = check_pairs(state, &local_items, allow_similar)?;
    skipped.extend(skipped2);
    let mut work = Vec::new();
    for c in checked {
        if let Err(e) = locks::ensure_unlocked_state(state, Path::new(&c.path)) {
            skipped.push(DupSkip { path: c.path, reason: e });
            continue;
        }
        work.push(c);
    }
    let mut report = DupMoveReport { skipped, ..Default::default() };
    if work.is_empty() {
        return Ok(report);
    }
    if work.len() >= crate::TRASH_CONFIRM_FROM && confirm.as_deref().map(str::trim) != Some(crate::TRASH_CONFIRM_WORD) {
        return Err(format!("Przeniesienie {} zdjęć wymaga wpisania słowa {}", work.len(), crate::TRASH_CONFIRM_WORD));
    }
    let need: u64 = work.iter().filter(|c| !c.missing).map(|c| fs::metadata(&c.path).map(|m| m.len()).unwrap_or(0)).sum();
    if let Some(avail) = free(dest) {
        let need = need + (need / 100).max(MIN_MARGIN);
        if avail < need {
            return Err(format!("Za mało miejsca na dysku docelowym: potrzeba około {} MB, wolne {} MB. Nic nie zostało przeniesione.", need / 1_048_576, avail / 1_048_576));
        }
    }
    let mut logf = log.and_then(|l| OpenOptions::new().create(true).append(true).open(l).ok());
    if let (Some(_), Some(l)) = (&logf, log) {
        report.log = l.to_string_lossy().to_string();
    }
    let total = work.len();
    let mut done_ids = Vec::new();
    for (i, c) in work.iter().enumerate() {
        progress(i, total);
        if c.missing {
            done_ids.push(c.id);
            continue;
        }
        let src = Path::new(&c.path);
        let mut dst = dest_for(dest, src);
        let mut result = None;
        if dst.exists() {
            // Plik o tej nazwie już tam jest: identyczny uznajemy za przeniesiony wcześniej, inny dostaje nową nazwę.
            match (sha256_file(src), sha256_file(&dst)) {
                (Ok(a), Ok(b)) if a == b => result = Some(Ok(a)),
                _ => dst = unique(&dst),
            }
        }
        let res = result.unwrap_or_else(|| copy_verified(src, &dst));
        match res {
            Ok(sum) => {
                if let Some(f) = logf.as_mut() {
                    let _ = writeln!(f, "{}\tprzeniesiono\t{}\t{}\tsha256 {sum}\tzostaje: {}", stamp(), c.path, dst.display(), c.keep_path);
                }
                report.bytes += fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
                done_ids.push(c.id);
            }
            Err(e) => report.skipped.push(DupSkip { path: c.path.clone(), reason: e }),
        }
    }
    progress(total, total);
    // Oryginały znikają dopiero po sprawdzeniu wszystkich kopii.
    // Gdyby usunięcie oryginału się nie udało, kopie na dysku docelowym już są sprawdzone, więc nic nie ginie.
    report.moved = crate::trash_photos_core(state, done_ids, Some(crate::TRASH_CONFIRM_WORD.into()), del)
        .map_err(|e| format!("Kopie na dysku docelowym są gotowe i sprawdzone, ale nie udało się usunąć oryginału: {e}. Nic nie zginęło; uruchom przenoszenie jeszcze raz."))?;
    Ok(report)
}

/// Przenosi duplikaty na inny dysk z weryfikacją SHA-256 (patrz opis modułu).
#[tauri::command]
pub async fn move_duplicates(app: tauri::AppHandle, items: Vec<DupDelete>, dest: String, allow_similar: bool, allow_download: bool, confirm: Option<String>) -> Result<DupMoveReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager;
        let state: State<'_, AppState> = app.state();
        let _job = crate::jobs::Guard::new("dupmove");
        let log = state.thumbs.parent().map(|d| d.join(LOG_NAME));
        move_duplicates_core(
            &state,
            &items,
            Path::new(&dest),
            allow_similar,
            allow_download,
            confirm,
            &free_space,
            &cloud_only,
            &|p| trash::delete(p).map_err(|e| e.to_string()),
            log.as_deref(),
            &|d, t| crate::jobs::tick("dupmove", d, t),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_keeps_folder_layout() {
        let d = dest_for(Path::new("/cel"), Path::new("/Foto/2019/a.jpg"));
        assert_eq!(d, Path::new("/cel/Foto/2019/a.jpg"));
    }

    #[test]
    fn copy_is_verified_and_leaves_no_partial_file() {
        let dir = std::env::temp_dir().join("mz-dupmove-copy");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
        fs::write(dir.join("a.jpg"), &data).unwrap();
        let sum = copy_verified(&dir.join("a.jpg"), &dir.join("x/y/a.jpg")).unwrap();
        assert_eq!(sum, sha256_file(&dir.join("a.jpg")).unwrap());
        assert_eq!(fs::read(dir.join("x/y/a.jpg")).unwrap(), data);
        assert!(!dir.join("x/y/a.jpg.fibo-part").exists());
        assert!(copy_verified(&dir.join("brak.jpg"), &dir.join("x/b.jpg")).is_err());
        assert!(!dir.join("x/b.jpg").exists() && !dir.join("x/b.jpg.fibo-part").exists());
        assert_eq!(unique(&dir.join("a.jpg")), dir.join("a (2).jpg"));
    }

    #[test]
    fn corrupted_or_changed_copy_is_rejected_and_cleaned_up() {
        let dir = std::env::temp_dir().join("mz-dupmove-bad");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let data: Vec<u8> = (0..2_000_000u32).map(|i| (i % 249) as u8).collect();
        fs::write(dir.join("a.jpg"), &data).unwrap();
        // Jeden bajt zmieniony w środku pliku docelowego (ten sam rozmiar): sama kontrola rozmiaru by tego nie wykryła.
        let flip = |p: &Path| { let mut v = fs::read(p).unwrap(); v[1_000_000] ^= 1; fs::write(p, v).unwrap(); };
        let e = copy_verified_hook(&dir.join("a.jpg"), &dir.join("o/a.jpg"), &flip).unwrap_err();
        assert!(e.contains("SHA-256"), "{e}");
        assert!(!dir.join("o/a.jpg").exists() && !dir.join("o/a.jpg.fibo-part").exists());
        // Ucięta kopia (np. koniec miejsca albo zerwane połączenie).
        let cut = |p: &Path| { let v = fs::read(p).unwrap(); fs::write(p, &v[..v.len() / 2]).unwrap(); };
        assert!(copy_verified_hook(&dir.join("a.jpg"), &dir.join("o/b.jpg"), &cut).is_err());
        assert!(!dir.join("o/b.jpg").exists() && !dir.join("o/b.jpg.fibo-part").exists());
        // Oryginał zmieniony w trakcie kopiowania.
        let touch = |_: &Path| { let mut v = data.clone(); v.push(1); fs::write(dir.join("a.jpg"), v).unwrap(); };
        let e = copy_verified_hook(&dir.join("a.jpg"), &dir.join("o/c.jpg"), &touch).unwrap_err();
        assert!(e.contains("zmieniony"), "{e}");
        assert!(!dir.join("o/c.jpg").exists() && dir.join("a.jpg").exists());
    }
}
