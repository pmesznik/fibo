//! Katalogowanie zdjęć po miejscu i dacie: polecenia dla interfejsu nad rdzeniem z `geo_core`.
//! Tylko odczyt (nagłówki plików), nic nie jest kopiowane, przenoszone ani usuwane. Bez internetu: nazwy miejsc ze słownika z `places.rs`.
//! Stan skanu zostaje w programie, więc po zmianie zakładki widok odtwarza się z `geo_state`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::diskops_core::Ctl;
use crate::geo_core::{self as core, DirInfo, DirKind, Group, Leftovers, Meta, Params};
use crate::places;

static CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static SCANNING: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State::new());

struct State {
    metas: Vec<Meta>,
    dirs: Vec<DirInfo>,
    groups: Vec<Group>,
    left: Leftovers,
    params: Option<Params>,
    next_id: u64,
    done: bool,
    cloud_only: usize,
    progress: Progress,
}

impl State {
    const fn new() -> Self {
        State { metas: Vec::new(), dirs: Vec::new(), groups: Vec::new(), left: Leftovers { screenshots: 0, undated: 0, from_name: 0, bad_date: 0, home: 0, small: 0, home_place: None, home_lat: None, home_lon: None }, params: None, next_id: 1, done: false, cloud_only: 0, progress: Progress { phase: String::new(), done: 0, total: 0, current: String::new() } }
    }
}

fn st<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

fn ctl() -> Arc<Ctl> {
    CTL.get_or_init(|| Arc::new(Ctl::default())).clone()
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// list, read, group
    pub phase: String,
    pub done: usize,
    pub total: usize,
    pub current: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct GeoResult {
    pub dirs: Vec<DirInfo>,
    pub groups: Vec<Group>,
    pub left: Leftovers,
    pub params: Params,
    pub files: usize,
    pub videos: usize,
    pub cloud_only: usize,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct GeoState {
    pub scanning: bool,
    pub paused: bool,
    pub progress: Progress,
    pub has_result: bool,
}

fn names_fn<R>(f: impl FnOnce(&core::Names) -> R) -> R {
    let nearest = |a: f64, b: f64| places::nearest(a, b).map(|p| p.0.to_string());
    let is_place = |w: &str| places::is_place_word(w);
    f(&core::Names { nearest: &nearest, is_place: &is_place })
}

fn now() -> i64 {
    crate::diskops_core::now()
}

fn result(s: &State) -> Option<GeoResult> {
    if !s.done {
        return None;
    }
    Some(GeoResult {
        dirs: s.dirs.clone(),
        groups: s.groups.clone(),
        left: s.left.clone(),
        params: s.params.clone().unwrap_or_default(),
        files: s.metas.len(),
        videos: s.metas.iter().filter(|m| m.kind == core::Kind::Video).count(),
        cloud_only: s.cloud_only,
    })
}

/// Plik tylko w chmurze (placeholder pCloud, OneDrive, Dropbox): odczyt nagłówka pobrałby go, więc go pomijamy.
#[cfg(windows)]
pub(crate) fn cloud_only(md: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & (0x0040_0000 | 0x0004_0000 | 0x0000_1000) != 0
}
#[cfg(not(windows))]
pub(crate) fn cloud_only(_md: &std::fs::Metadata) -> bool {
    false
}

/// 0 = pracuj, 1 = pauza, 2 = przerwij.
fn wait(c: &Ctl) -> Result<(), String> {
    loop {
        match c.get() {
            2 => return Err("przerwano".into()),
            1 => std::thread::sleep(std::time::Duration::from_millis(150)),
            _ => return Ok(()),
        }
    }
}

/// Czytelny tekst z paniki (to, co program napisał przed upadkiem).
pub(crate) fn panic_text(e: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = e.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = e.downcast_ref::<String>() {
        s.clone()
    } else {
        "nieznany błąd".to_string()
    }
}

fn regroup_locked(s: &mut State, p: &Params) {
    // Do grupowania trafiają tylko pliki z katalogów oznaczonych „Skanuj”; wykluczone nie są ruszane.
    let skip: std::collections::HashSet<&str> = s.dirs.iter().filter(|d| d.excluded).map(|d| d.path.as_str()).collect();
    let pool: Vec<usize> = (0..s.metas.len()).filter(|&i| !skip.contains(s.metas[i].dir.as_str())).collect();
    let (mut g, left) = names_fn(|n| core::group(&s.metas, &pool, p, n, 1));
    core::match_existing(&mut g, &s.dirs, &s.metas);
    s.next_id = g.iter().map(|x| x.id).max().unwrap_or(0) + 1;
    s.groups = g;
    s.left = left;
    s.params = Some(p.clone());
}

/// Skanuje dyski i foldery: czyta daty i GPS z nagłówków, ocenia katalogi i proponuje grupy. Postęp: `geo-progress`, koniec: `geo-done` (tekst błędu albo null).
#[tauri::command]
pub fn geo_scan(app: AppHandle, roots: Vec<String>, params: Option<Params>) -> Result<(), String> {
    if roots.is_empty() {
        return Err("Wskaż dysk lub folder do przeszukania".into());
    }
    if SCANNING.swap(true, Ordering::SeqCst) {
        return Err("Poprzednie szukanie jeszcze trwa".into());
    }
    let c = ctl();
    c.set(0);
    st(|s| *s = State::new());
    let p = params.unwrap_or_default();
    std::thread::spawn(move || {
        let progress = |phase: &str, done: usize, total: usize, cur: &str| {
            let pr = Progress { phase: phase.into(), done, total, current: cur.into() };
            st(|s| s.progress = pr.clone());
            let _ = app.emit("geo-progress", pr);
        };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
            let paths: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
            for r in &paths {
                if !r.is_dir() {
                    return Err(format!("Nie ma folderu {}", r.display()));
                }
            }
            progress("list", 0, 0, "");
            let (files, cloud, _unreadable) = core::collect_media(&paths, &|| wait(&c), &cloud_only, &|n| progress("list", n, 0, ""))?;
            let total = files.len();
            let done = AtomicUsize::new(0);
            let now_s = now();
            let chunks: Vec<&[PathBuf]> = files.chunks((total / 4).max(1)).collect();
            let mut metas: Vec<Meta> = Vec::with_capacity(total);
            let mut failure: Option<String> = None;
            std::thread::scope(|sc| {
                let hs: Vec<_> = chunks
                    .iter()
                    .map(|ch| {
                        let (c, done, progress) = (&c, &done, &progress);
                        sc.spawn(move || {
                            let mut v = Vec::with_capacity(ch.len());
                            for p in ch.iter() {
                                if wait(c).is_err() {
                                    return Err("przerwano".to_string());
                                }
                                // Jeden dziwny plik nie może wywrócić całego skanu: panika przy nim to błąd z nazwą pliku.
                                match std::panic::catch_unwind(|| core::read_meta(Path::new(p), now_s)) {
                                    Ok(Some(m)) => v.push(m),
                                    Ok(None) => {}
                                    Err(e) => return Err(format!("Błąd przy czytaniu pliku {}: {}", p.display(), panic_text(&*e))),
                                }
                                let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                                if d % 200 == 0 {
                                    progress("read", d, total, &p.parent().map(|x| x.to_string_lossy().to_string()).unwrap_or_default());
                                }
                            }
                            Ok(v)
                        })
                    })
                    .collect();
                for h in hs {
                    match h.join() {
                        Ok(Ok(mut v)) => metas.append(&mut v),
                        // Błąd (np. panika przy pliku) ma pierwszeństwo przed zwykłym „przerwano” z innego wątku.
                        Ok(Err(e)) => {
                            if failure.is_none() || failure.as_deref() == Some("przerwano") {
                                failure = Some(e);
                            }
                        }
                        Err(e) => failure = Some(format!("Błąd wewnętrzny wątku skanu: {}", panic_text(&*e))),
                    }
                }
            });
            if let Some(e) = failure {
                return Err(e);
            }
            progress("group", total, total, "");
            let mut dirs = names_fn(|n| core::classify_dirs(&metas, n));
            // Wcześniejsze wybory Pawła (Skanuj / Wyklucz) mają pierwszeństwo przed domyślnymi.
            let saved = load_choices(&app);
            for d in dirs.iter_mut() {
                if let Some(&x) = saved.get(&d.path) {
                    d.excluded = x;
                }
            }
            st(|s| {
                s.metas = metas;
                s.dirs = dirs;
                s.cloud_only = cloud;
                regroup_locked(s, &p);
                s.done = true;
            });
            Ok(())
        }))
        .unwrap_or_else(|e| Err(format!("Błąd wewnętrzny skanu: {}", panic_text(&*e))));
        SCANNING.store(false, Ordering::SeqCst);
        let _ = app.emit("geo-done", res.err());
    });
    Ok(())
}

#[tauri::command]
pub fn geo_control(cmd: String) {
    let c = ctl();
    match cmd.as_str() {
        "pause" if SCANNING.load(Ordering::SeqCst) => c.set(1),
        "resume" => c.set(0),
        "cancel" => c.set(2),
        _ => {}
    }
}

#[tauri::command]
pub fn geo_state() -> GeoState {
    st(|s| GeoState { scanning: SCANNING.load(Ordering::SeqCst), paused: SCANNING.load(Ordering::SeqCst) && ctl().get() == 1, progress: s.progress.clone(), has_result: s.done })
}

#[tauri::command]
pub fn geo_result() -> Option<GeoResult> {
    st(|s| result(s))
}

/// Grupuje od nowa na zapamiętanych danych (bez czytania dysku), np. po zmianie suwaków albo oceny katalogu.
#[tauri::command]
pub fn geo_regroup(params: Params) -> Result<GeoResult, String> {
    st(|s| {
        if !s.done {
            return Err("Najpierw zrób skan".to_string());
        }
        regroup_locked(s, &params);
        Ok(result(s).ok_or("brak wyniku")?)
    })
}

fn choices_file(app: &AppHandle) -> Option<PathBuf> {
    use tauri::Manager;
    let dir = app.path().app_data_dir().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("geo_wybor.json"))
}

fn load_choices(app: &AppHandle) -> std::collections::HashMap<String, bool> {
    choices_file(app).and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Zapamiętuje wybór „Wyklucz” (true) albo „Skanuj” (false) dla katalogów na następny skan.
fn save_choices(app: &AppHandle, paths: &[String], excluded: bool) {
    let mut m = load_choices(app);
    for p in paths {
        m.insert(p.clone(), excluded);
    }
    if let (Some(f), Ok(t)) = (choices_file(app), serde_json::to_string(&m)) {
        let _ = std::fs::write(f, t);
    }
}

/// Wyklucza katalogi ze skanu (`excluded` = true) albo oddaje je do skanowania. Ścieżki podaje interfejs (też całe drzewo naraz).
/// Wybór jest zapamiętany, a grupy liczone od nowa. Nic na dysku się nie zmienia.
#[tauri::command]
pub fn geo_set_excluded(app: AppHandle, paths: Vec<String>, excluded: bool) -> Result<GeoResult, String> {
    save_choices(&app, &paths, excluded);
    st(|s| {
        if !s.done {
            return Err("Najpierw zrób skan".to_string());
        }
        let set: std::collections::HashSet<&String> = paths.iter().collect();
        for d in s.dirs.iter_mut().filter(|d| set.contains(&d.path)) {
            d.excluded = excluded;
        }
        let p = s.params.clone().unwrap_or_default();
        regroup_locked(s, &p);
        Ok(result(s).ok_or("brak wyniku")?)
    })
}

/// Ręczna zmiana oceny katalogu: `good`, `bulk` albo `unknown`. Grupy liczone są od nowa.
#[tauri::command]
pub fn geo_set_dir_kind(path: String, kind: String) -> Result<GeoResult, String> {
    let k = match kind.as_str() {
        "good" => DirKind::Good,
        "bulk" => DirKind::Bulk,
        "unknown" => DirKind::Unknown,
        _ => return Err("Nieznana ocena".into()),
    };
    st(|s| {
        let d = s.dirs.iter_mut().find(|d| d.path == path).ok_or("Nie ma takiego katalogu w wyniku")?;
        d.kind = k;
        d.why = "ocena zmieniona przez Ciebie".into();
        let p = s.params.clone().unwrap_or_default();
        regroup_locked(s, &p);
        Ok(result(s).ok_or("brak wyniku")?)
    })
}

#[tauri::command]
pub fn geo_merge(ids: Vec<u64>) -> Result<GeoResult, String> {
    st(|s| {
        let State { metas, groups, .. } = s;
        names_fn(|n| core::merge_groups(groups, &ids, metas, n)).ok_or("Zaznacz co najmniej dwie grupy")?;
        core::match_existing(&mut s.groups, &s.dirs, &s.metas);
        Ok(result(s).ok_or("brak wyniku")?)
    })
}

/// Dzieli grupę w wybranym miejscu osi czasu (`at`: sekundy UTC, pierwszy plik drugiej części jest nie wcześniejszy).
#[tauri::command]
pub fn geo_split(id: u64, at: i64) -> Result<GeoResult, String> {
    st(|s| {
        let new_id = s.next_id;
        let State { metas, groups, .. } = s;
        if !names_fn(|n| core::split_group(groups, id, at, new_id, metas, n)) {
            return Err("W tym miejscu nie da się podzielić grupy".to_string());
        }
        s.next_id += 1;
        core::match_existing(&mut s.groups, &s.dirs, &s.metas);
        Ok(result(s).ok_or("brak wyniku")?)
    })
}

/// Lista plików grupy (do podglądu, najwyżej `limit`).
#[tauri::command]
pub fn geo_group_files(id: u64, limit: Option<usize>) -> Vec<String> {
    st(|s| s.groups.iter().find(|g| g.id == id).map(|g| g.files.iter().take(limit.unwrap_or(200)).map(|&i| s.metas[i].path.clone()).collect()).unwrap_or_default())
}
