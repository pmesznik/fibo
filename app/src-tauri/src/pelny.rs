//! Pełny porządek: polecenia dla interfejsu nad rdzeniem z `pelny_core`.
//! Etapy 1-4 kreatora (Dyski, Analiza, Decyzje, Plan z próbą na sucho). Program NICZEGO tu nie zmienia na dyskach: czyta księgę dysków,
//! a próba na sucho tylko czyta pliki (pełny SHA-256 kopii, które zostają). Zapisuje wyłącznie własną sesję kreatora w danych programu.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::book::{book, vols_for};
use crate::book_core::Vols;
use crate::diskops::sys;
use crate::diskops_core::Ctl;
use crate::pelny_empty::{self as empty, SweepReport};
use crate::pelny_exec::{self as exec, BackupOutcome, BackupProgress, ExecOutcome, ExecProgress, UndoReport, VerifyReport};
use crate::pelny_core::{self as core, Analysis, BackupMode, DirDecision, DirStat, Decisions, DryReport, FsLive, Inventory, Plan, Role, Violation};

static CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);
static W: Mutex<Option<Wizard>> = Mutex::new(None);
/// Jedno wczytanie sesji naraz (kilka poleceń startuje równolegle) i numer „pokolenia”: reset w trakcie wczytywania unieważnia je.
static INIT: Mutex<()> = Mutex::new(());
static GEN: AtomicU32 = AtomicU32::new(0);
static BCTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static ECTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static EX: Mutex<ExecLive> = Mutex::new(ExecLive { running: false, paused: false, progress: None, outcome: None, verify: None, undo: None });
static BK: Mutex<BackupLive> = Mutex::new(BackupLive { running: false, paused: false, progress: None, outcome: None });

fn ctl() -> Arc<Ctl> {
    CTL.get_or_init(|| Arc::new(Ctl::default())).clone()
}

struct Wizard {
    stage: u8,
    disks: Vec<String>,
    inv: Arc<Inventory>,
    analysis: Option<Analysis>,
    stamp: String,
    an_rev: u32,
    decisions: Decisions,
    dec_rev: u32,
    plan: Option<Built>,
    dry: Option<(u32, DryReport)>,
    /// Ostatni numer wersji planu (rośnie przy każdym budowaniu).
    plan_version: u32,
    /// Partia kopii zapasowej i wersja planu, dla której powstała (wznowienie po restarcie programu).
    run: Option<(String, u32)>,
}

struct Built {
    plan: Arc<Plan>,
    dec_rev: u32,
    an_rev: u32,
    violations: Vec<Violation>,
}

/// Co zapisujemy na dysku: wybór dysków, decyzje i etap. Spis plików jest odtwarzany z księgi.
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Saved {
    stage: u8,
    disks: Vec<String>,
    decisions: Decisions,
    #[serde(default)]
    plan_version: u32,
    #[serde(default)]
    run: Option<(String, u32)>,
}

fn session_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("pelny").join("sesja.json"))
}

fn save(app: &AppHandle, w: &Wizard) {
    let Ok(p) = session_path(app) else { return };
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    let s = Saved { stage: w.stage, disks: w.disks.clone(), decisions: w.decisions.clone(), plan_version: w.plan_version, run: w.run.clone() };
    if let Ok(t) = serde_json::to_string_pretty(&s) {
        let tmp = p.with_extension("json.tmp");
        if fs::write(&tmp, t).is_ok() {
            let _ = fs::rename(&tmp, &p);
        }
    }
}

fn lock<R>(f: impl FnOnce(&mut Option<Wizard>) -> R) -> R {
    f(&mut W.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Dyski podłączone teraz (identyfikator → korzeń).
fn connected(app: &AppHandle) -> Result<HashMap<String, PathBuf>, String> {
    let b = book(app)?;
    Ok(vols_for(&b).mounts().into_iter().map(|v| (v.id, v.mount)).collect())
}

fn stamp_of(app: &AppHandle, disks: &[String]) -> Result<String, String> {
    book(app)?.stamp(disks)
}

fn load(app: &AppHandle, disks: &[String], hints: bool) -> Result<(Inventory, Analysis, String), String> {
    let conn = connected(app)?;
    let b = book(app)?;
    // Tylko dyski podłączone: kopie na odłączonych nie są świadkami i nie są ruszane.
    let use_disks: Vec<String> = disks.iter().filter(|d| conn.contains_key(*d)).cloned().collect();
    let inv = Inventory::new(b.inventory(&use_disks)?);
    let mut a = core::analyze(&inv);
    if hints {
        content_hints(&inv, &conn, &mut a);
    }
    Ok((inv, a, stamp_of(app, disks)?))
}

/// EXIF wielu zdjęć naraz (4 wątki, bo to krótkie odczyty nagłówków), w kolejności wejścia. Pliki nieczytelne są pomijane.
fn read_metas<K: Send + Sync + Clone>(jobs: Vec<(PathBuf, K)>, now_s: i64) -> Vec<(crate::geo_core::Meta, K)> {
    const THREADS: usize = 4;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<(usize, crate::geo_core::Meta)> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..THREADS)
            .map(|_| {
                s.spawn(|| {
                    let mut v = vec![];
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((p, _)) = jobs.get(i) else { return v };
                        if let Ok(Some(m)) = std::panic::catch_unwind(|| crate::geo_core::read_meta(p, now_s)) {
                            v.push((i, m));
                        }
                    }
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|(i, m)| (m, jobs[i].1.clone())).collect()
}

/// Folder bez podpowiedzi z nazwy dostaje „collect”, gdy jego zawartość wygląda na zbiorczą (EXIF z próbki do 60 zdjęć na folder, dyski podłączone teraz).
fn content_hints(inv: &Inventory, mounts: &HashMap<String, PathBuf>, a: &mut Analysis) {
    let now_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let mut by_dir: HashMap<(String, String), Vec<&core::FileRec>> = HashMap::new();
    for f in inv.files.iter().filter(|f| Inventory::countable(f)) {
        by_dir.entry((f.disk.clone(), f.key().dir())).or_default().push(f);
    }
    let empty: HashSet<(String, String)> = a.dir_stats.iter().filter(|d| d.hint.is_empty()).map(|d| (d.disk.clone(), d.dir.clone())).collect();
    let mut jobs: Vec<(PathBuf, (String, String))> = vec![];
    let mut metas = vec![];
    let mut dir_of: HashMap<String, (String, String)> = HashMap::new();
    for (k, mut files) in by_dir.into_iter().filter(|(k, _)| empty.contains(k)) {
        let Some(m) = mounts.get(&k.0) else { continue };
        files.sort_by(|x, y| x.rel.cmp(&y.rel));
        for f in core::sample_even(&files, 60) {
            jobs.push((core::abs(m, &f.rel), k.clone()));
        }
    }
    for (meta, k) in read_metas(jobs, now_s) {
        dir_of.insert(meta.dir.clone(), k);
        metas.push(meta);
    }
    let nearest = |x: f64, y: f64| crate::places::nearest(x, y).map(|p| p.0.to_string());
    let is_place = |w: &str| crate::places::is_place_word(w);
    let names = crate::geo_core::Names { nearest: &nearest, is_place: &is_place };
    let hints = core::content_hints(&metas, &names, &|d| dir_of.get(d).cloned());
    for d in a.dir_stats.iter_mut().filter(|d| d.hint.is_empty()) {
        if let Some(h) = hints.get(&(d.disk.clone(), d.dir.clone())) {
            d.hint = (*h).to_string();
        }
    }
}

/* ===== Widok dla interfejsu ===== */

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Stale {
    /// Spis w księdze zmienił się po analizie.
    pub analysis: bool,
    /// Plan zbudowany przed ostatnią zmianą decyzji albo analizy.
    pub plan: bool,
    /// Próba na sucho dotyczy innej wersji planu.
    pub dry: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PlanView {
    pub version: u32,
    pub moves: usize,
    pub dups: usize,
    pub notes: Vec<String>,
    pub backup_files: usize,
    pub backup_bytes: u64,
    pub backup_mode: BackupMode,
    pub backup_disk: Option<String>,
    pub violations: Vec<Violation>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub stage: u8,
    pub disks: Vec<String>,
    pub analysis: Option<Analysis>,
    pub decisions: Decisions,
    pub stale: Stale,
    pub plan: Option<PlanView>,
    pub dry: Option<DryReport>,
    pub busy: bool,
}

fn plan_stale(w: &Wizard) -> bool {
    w.plan.as_ref().map_or(false, |p| p.dec_rev != w.dec_rev || p.an_rev != w.an_rev)
}

fn view(app: &AppHandle, w: &Wizard) -> View {
    let analysis_stale = stamp_of(app, &w.disks).map_or(false, |s| s != w.stamp) && w.analysis.is_some();
    let dry_stale = match (&w.dry, &w.plan) {
        (Some((v, _)), Some(p)) => *v != p.plan.version,
        (Some(_), None) => true,
        _ => false,
    };
    View {
        stage: w.stage,
        disks: w.disks.clone(),
        analysis: w.analysis.clone(),
        decisions: w.decisions.clone(),
        stale: Stale { analysis: analysis_stale, plan: plan_stale(w), dry: dry_stale },
        plan: w.plan.as_ref().map(|b| PlanView {
            version: b.plan.version,
            moves: b.plan.moves(),
            dups: b.plan.dups(),
            notes: b.plan.notes.clone(),
            backup_files: b.plan.backup.files.len(),
            backup_bytes: b.plan.backup.bytes,
            backup_mode: b.plan.backup.mode.clone(),
            backup_disk: b.plan.backup.disk.clone(),
            violations: b.violations.clone(),
        }),
        dry: w.dry.as_ref().map(|d| d.1.clone()),
        busy: BUSY.load(Ordering::SeqCst),
    }
}

/// Odtwarza kreator z zapisanej sesji (po restarcie programu), jeśli w pamięci go jeszcze nie ma.
/// Czysty stan kreatora (etap 1, bez wyborów).
fn fresh_wizard() -> Wizard {
    Wizard { stage: 1, disks: vec![], inv: Arc::new(Inventory::default()), analysis: None, stamp: String::new(), an_rev: 0, decisions: Decisions::default(), dec_rev: 0, plan: None, dry: None, plan_version: 0, run: None }
}

fn ensure(app: &AppHandle) -> Result<(), String> {
    if lock(|w| w.is_some()) {
        return Ok(());
    }
    // Tylko jedno wczytanie naraz: reszta poleceń czeka na gotowy stan zamiast powtarzać ciężką pracę.
    let _guard = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if lock(|w| w.is_some()) {
        return Ok(());
    }
    let epoch = GEN.load(Ordering::SeqCst);
    let saved: Saved = session_path(app).ok().and_then(|p| fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut w = Wizard { stage: saved.stage.max(1), disks: saved.disks.clone(), inv: Arc::new(Inventory::default()), analysis: None, stamp: String::new(), an_rev: 0, decisions: saved.decisions, dec_rev: 0, plan: None, dry: None, plan_version: saved.plan_version, run: saved.run };
    let mut want_hints = false;
    if !saved.disks.is_empty() && saved.stage >= 2 {
        // Szybkie wczytanie bez czytania zdjęć z dysków (EXIF dla podpowiedzi liczy się potem w tle).
        if let Ok((inv, a, st)) = load(app, &saved.disks, false) {
            w.inv = Arc::new(inv);
            w.analysis = Some(a);
            w.stamp = st;
            w.an_rev = 1;
            want_hints = true;
        }
    }
    let installed = lock(|slot| {
        if slot.is_none() && GEN.load(Ordering::SeqCst) == epoch {
            *slot = Some(w);
            true
        } else {
            false
        }
    });
    if installed && want_hints {
        let app2 = app.clone();
        std::thread::spawn(move || late_hints(&app2, epoch));
    }
    Ok(())
}

/// Podpowiedzi z zawartości folderów (EXIF) po szybkim starcie: liczone w tle i dopisywane do analizy, o ile nic się w międzyczasie nie zmieniło.
fn late_hints(app: &AppHandle, epoch: u32) {
    let Some((inv, mut a, rev)) = lock(|w| w.as_ref().and_then(|w| w.analysis.clone().map(|a| (w.inv.clone(), a, w.an_rev)))) else { return };
    let Ok(conn) = connected(app) else { return };
    content_hints(&inv, &conn, &mut a);
    lock(|slot| {
        if GEN.load(Ordering::SeqCst) != epoch {
            return;
        }
        if let Some(w) = slot.as_mut() {
            if w.an_rev != rev {
                return;
            }
            if let Some(cur) = w.analysis.as_mut() {
                for d in cur.dir_stats.iter_mut().filter(|d| d.hint.is_empty()) {
                    if let Some(n) = a.dir_stats.iter().find(|x| x.disk == d.disk && x.dir == d.dir) {
                        d.hint = n.hint.clone();
                    }
                }
            }
        }
    });
}

fn with<R>(app: &AppHandle, f: impl FnOnce(&mut Wizard) -> Result<R, String>) -> Result<R, String> {
    ensure(app)?;
    lock(|w| f(w.as_mut().ok_or("brak sesji")?))
}

/* ===== Polecenia ===== */

#[tauri::command]
pub async fn pelny_state(app: AppHandle) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || with(&app, |w| Ok(view(&app, w)))).await.map_err(|e| e.to_string())?
}

/// Skok do etapu: wybory zostają, nieaktualne etapy są tylko oznaczane.
#[tauri::command]
pub async fn pelny_stage(app: AppHandle, stage: u8) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            w.stage = stage.clamp(1, 7);
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Etap 1 → 2: wybór dysków i analiza spisu z księgi (tylko dyski podłączone).
#[tauri::command]
pub async fn pelny_analyze(app: AppHandle, disks: Vec<String>) -> Result<View, String> {
    if disks.is_empty() {
        return Err("Wybierz co najmniej jeden dysk".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        ensure(&app)?;
        let (inv, a, st) = load(&app, &disks, true)?;
        with(&app, |w| {
            // Dyski, które przestały być wybrane, znikają z decyzji (nie mogą zostać „sierotami” w planie).
            w.decisions.dirs.retain(|k, _| disks.iter().any(|d| k.starts_with(&format!("{d}|"))));
            if w.decisions.target_disk.as_ref().map_or(false, |t| !disks.contains(t)) {
                w.decisions.target_disk = None;
            }
            w.disks = disks.clone();
            w.inv = Arc::new(inv);
            w.analysis = Some(a);
            w.stamp = st;
            w.an_rev += 1;
            w.stage = 2;
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DirRow {
    #[serde(flatten)]
    pub stat: DirStat,
    pub role: Role,
    pub name: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DirPage {
    pub total: usize,
    pub rows: Vec<DirRow>,
}

/// Foldery z analizy (najpierw te z największą liczbą plików z kopiami), z filtrem po nazwie i dysku.
#[tauri::command]
pub async fn pelny_dirs(app: AppHandle, query: Option<String>, disk: Option<String>, only_copies: Option<bool>, only_decided: Option<bool>, offset: Option<usize>, limit: Option<usize>) -> Result<DirPage, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            let q = query.unwrap_or_default().to_lowercase();
            let a = w.analysis.as_ref().ok_or("Najpierw wykonaj analizę")?;
            let mut v: Vec<&DirStat> = a
                .dir_stats
                .iter()
                .filter(|d| disk.as_deref().map_or(true, |x| x.is_empty() || d.disk == x))
                .filter(|d| q.is_empty() || d.dir.to_lowercase().contains(&q))
                .filter(|d| !only_copies.unwrap_or(false) || d.with_copy > 0)
                .filter(|d| !only_decided.unwrap_or(false) || w.decisions.dirs.contains_key(&core::dir_key(&d.disk, &d.dir)))
                .collect();
            v.sort_by(|a, b| b.with_copy.cmp(&a.with_copy).then(b.files.cmp(&a.files)).then(a.dir.cmp(&b.dir)));
            let total = v.len();
            let rows = v
                .into_iter()
                .skip(offset.unwrap_or(0))
                .take(limit.unwrap_or(100).min(500))
                .map(|s| {
                    let d = w.decisions.dirs.get(&core::dir_key(&s.disk, &s.dir)).cloned().unwrap_or_default();
                    DirRow { stat: s.clone(), role: d.role, name: d.name }
                })
                .collect();
            Ok(DirPage { total, rows })
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Gdzie leżą kopie plików z folderu (foldery i dyski, próbka pełnych ścieżek) i, gdy plan jest aktualny, co z tego pójdzie do kwarantanny. Tylko odczyt z analizy.
#[tauri::command]
pub async fn pelny_dir_copies(app: AppHandle, disk: String, dir: String) -> Result<core::DirCopies, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            let plan = w.plan.as_ref().filter(|b| b.dec_rev == w.dec_rev && b.an_rev == w.an_rev).map(|b| b.plan.clone());
            Ok(core::dir_copies(&w.inv, plan.as_deref(), &disk, &dir, 12, 5))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DirChange {
    pub disk: String,
    pub dir: String,
    pub role: Role,
    pub name: Option<String>,
}

/// Zmiana decyzji dla folderów (rola, własna nazwa folderu docelowego). Plan i próba na sucho zostają oznaczone jako nieaktualne.
#[tauri::command]
pub async fn pelny_set_dirs(app: AppHandle, changes: Vec<DirChange>) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            if BUSY.load(Ordering::SeqCst) || backup_running() || exec_running() {
                return Err("Trwa próba na sucho albo kopia zapasowa. Poczekaj na jej koniec albo ją przerwij.".into());
            }
            for c in changes {
                let key = core::dir_key(&c.disk, &c.dir);
                let name = c.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                if c.role == Role::Neutral && name.is_none() {
                    w.decisions.dirs.remove(&key);
                } else {
                    w.decisions.dirs.insert(key, DirDecision { role: c.role, name });
                }
            }
            w.dec_rev += 1;
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Zastosuj podpowiedzi z nazw folderów (zrzuty z telefonu: zbieraj; foldery z rokiem i miejscem: zachowaj) tylko tam, gdzie nie ma jeszcze decyzji.
#[tauri::command]
pub async fn pelny_apply_hints(app: AppHandle) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            let a = w.analysis.as_ref().ok_or("Najpierw wykonaj analizę")?;
            let mut add = vec![];
            for d in &a.dir_stats {
                let k = core::dir_key(&d.disk, &d.dir);
                if w.decisions.dirs.contains_key(&k) {
                    continue;
                }
                match d.hint.as_str() {
                    "collect" => add.push((k, Role::Collect)),
                    "good" => add.push((k, Role::Good)),
                    _ => {}
                }
            }
            for (k, role) in add {
                w.decisions.dirs.insert(k, DirDecision { role, name: None });
            }
            w.dec_rev += 1;
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub target_disk: Option<String>,
    pub dest_root: String,
    pub dedupe: bool,
    pub backup_mode: BackupMode,
    pub backup_disk: Option<String>,
    /// Brak = bez zmiany (starsze wywołania interfejsu go nie przekazują).
    #[serde(default)]
    pub trips: Option<bool>,
}

#[tauri::command]
pub async fn pelny_set_options(app: AppHandle, options: Options) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            if BUSY.load(Ordering::SeqCst) || backup_running() || exec_running() {
                return Err("Trwa próba na sucho albo kopia zapasowa. Poczekaj na jej koniec albo ją przerwij.".into());
            }
            w.decisions.target_disk = options.target_disk.filter(|s| !s.is_empty());
            w.decisions.dest_root = core::clean_name(&options.dest_root);
            w.decisions.dedupe = options.dedupe;
            if let Some(t) = options.trips {
                w.decisions.trips = t;
            }
            w.decisions.backup_mode = options.backup_mode;
            w.decisions.backup_disk = options.backup_disk.filter(|s| !s.is_empty());
            w.dec_rev += 1;
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

type Layout = Arc<HashMap<core::Key, String>>;
static LAYOUT: Mutex<Option<(String, Layout)>> = Mutex::new(None);

/// Foldery wyjazdów, wydarzeń i lat (propozycje programu) z pamięci podręcznej: liczone od nowa tylko po zmianie analizy albo zbioru folderów „zbierz”
/// (czytanie EXIF jest wolne, a zmiana nazwy folderu go nie unieważnia). `need_trips`: bez opcji układania wynik jest pusty.
fn layout_cached(app: &AppHandle, mounts: &HashMap<String, PathBuf>, need_trips: bool) -> Result<Layout, String> {
    let (inv, dec, an) = with(app, |w| Ok((w.inv.clone(), w.decisions.clone(), w.an_rev)))?;
    if need_trips && !dec.trips {
        return Ok(Arc::new(HashMap::new()));
    }
    let collect: Vec<&String> = dec.dirs.iter().filter(|(_, d)| d.role == Role::Collect).map(|(k, _)| k).collect();
    let key = format!("{an}|{}|{}", mounts.keys().cloned().collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(","), collect.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(";"));
    if let Some((k, v)) = LAYOUT.lock().map_err(|e| e.to_string())?.as_ref() {
        if *k == key {
            return Ok(v.clone());
        }
    }
    let v: Layout = Arc::new(trip_folders(&inv, &dec, mounts));
    *LAYOUT.lock().map_err(|e| e.to_string())? = Some((key, v.clone()));
    Ok(v)
}

/// Foldery wyjazdów dla zdjęć z folderów „zbierz”: EXIF (GPS i data) czytany z dysków podłączonych teraz, grupowanie jak w Katalogach zdjęć.
fn trip_folders(inv: &Inventory, dec: &Decisions, mounts: &HashMap<String, PathBuf>) -> HashMap<core::Key, String> {
    let now_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let mut jobs = vec![];
    let mut metas = vec![];
    let mut by_path: HashMap<String, core::Key> = HashMap::new();
    for f in inv.files.iter().filter(|f| Inventory::countable(f) && dec.role(&f.key()) == Role::Collect) {
        let Some(m) = mounts.get(&f.disk) else { continue };
        jobs.push((core::abs(m, &f.rel), f.key()));
    }
    for (meta, k) in read_metas(jobs, now_s) {
        by_path.insert(meta.path.clone(), k);
        metas.push(meta);
    }
    let nearest = |a: f64, b: f64| crate::places::nearest(a, b).map(|p| p.0.to_string());
    let is_place = |w: &str| crate::places::is_place_word(w);
    let names = crate::geo_core::Names { nearest: &nearest, is_place: &is_place };
    core::layout_map(&metas, &names, &crate::geo_core::Params::default(), &|path| by_path.get(path).cloned())
}

/// Etap 4: zbuduj plan z aktualnych decyzji i sprawdź go jako całość. Nic nie jest zmieniane na dyskach.
#[tauri::command]
pub async fn pelny_build(app: AppHandle) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mounts = connected(&app)?;
        let conn: HashSet<String> = mounts.keys().cloned().collect();
        // Foldery wyjazdów liczymy poza blokadą stanu (czytanie EXIF może potrwać).
        let trips = layout_cached(&app, &mounts, true)?;
        with(&app, |w| {
            if w.analysis.is_none() {
                return Err("Najpierw wykonaj analizę".into());
            }
            if backup_running() || exec_running() {
                return Err("Trwa kopia zapasowa albo wykonanie. Poczekaj na jej koniec albo ją przerwij.".into());
            }
            w.plan_version += 1;
            let plan = core::build_plan_with(&w.inv, &w.decisions, w.plan_version, &trips);
            let violations = core::check_plan(&w.inv, &plan, &conn);
            w.plan = Some(Built { plan: Arc::new(plan), dec_rev: w.dec_rev, an_rev: w.an_rev, violations });
            w.dry = None;
            w.stage = 4;
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct StepRow {
    pub i: usize,
    pub kind: core::StepKind,
    pub src: core::Key,
    pub dst: Option<core::Key>,
    pub wit: Option<core::Key>,
    pub size: u64,
    /// ok, skip, block (po próbie na sucho) albo pusty tekst
    pub status: String,
    pub why: String,
}

#[tauri::command]
pub async fn pelny_steps(app: AppHandle, kind: Option<String>, offset: Option<usize>, limit: Option<usize>) -> Result<(usize, Vec<StepRow>), String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            let b = w.plan.as_ref().ok_or("Plan nie jest jeszcze zbudowany")?;
            let dry: HashMap<usize, &core::StepResult> = w.dry.as_ref().map(|d| d.1.steps.iter().map(|s| (s.i, s)).collect()).unwrap_or_default();
            let it = b.plan.steps.iter().filter(|s| match kind.as_deref() {
                Some("move") => s.kind == core::StepKind::Move,
                Some("dup") => s.kind == core::StepKind::Dup,
                _ => true,
            });
            let all: Vec<&core::Step> = it.collect();
            let rows = all
                .iter()
                .skip(offset.unwrap_or(0))
                .take(limit.unwrap_or(100).min(500))
                .map(|s| {
                    let r = dry.get(&s.i);
                    StepRow { i: s.i, kind: s.kind, src: s.src.clone(), dst: s.dst.clone(), wit: s.wit.clone(), size: s.pre.size, status: r.map(|r| r.status.clone()).unwrap_or_default(), why: r.map(|r| r.why.clone()).unwrap_or_default() }
                })
                .collect();
            Ok((all.len(), rows))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Próba na sucho: tylko odczyt. Sprawdza dyski, każdy krok na żywo, kopie (są, rozmiar i czas jak przy analizie, nie dowiązania ani zaślepki) i miejsce.
/// Pełnego SHA-256 kopii tu nie liczymy: robi to wykonanie tuż przed KAŻDYM krokiem, a tutaj oznaczałoby godziny czytania tych samych plików.
#[tauri::command]
pub async fn pelny_dry_run(app: AppHandle) -> Result<View, String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("Próba na sucho już trwa".into());
    }
    ctl().set(0);
    let r = tauri::async_runtime::spawn_blocking(move || -> Result<View, String> {
        let res = (|| {
            let mounts = connected(&app)?;
            let (inv, plan, version) = with(&app, |w| {
                let b = w.plan.as_ref().ok_or("Najpierw zbuduj plan")?;
                Ok((w.inv.clone(), b.plan.clone(), b.plan.version))
            })?;
            let free: HashMap<String, u64> = mounts.iter().filter_map(|(id, m)| sys::space(m).map(|s| (id.clone(), s.1))).collect();
            let conn: HashSet<String> = mounts.keys().cloned().collect();
            let live = FsLive { mounts, free, cloud: Box::new(|md| crate::geo::cloud_only(md)) };
            let rep = core::dry_run(&inv, &plan, &conn, &live, &ctl(), false);
            if ctl().get() == 2 {
                return Err("Próba na sucho przerwana".to_string());
            }
            with(&app, |w| {
                w.dry = Some((version, rep));
                Ok(view(&app, w))
            })
        })();
        BUSY.store(false, Ordering::SeqCst);
        res
    })
    .await
    .map_err(|e| e.to_string())?;
    BUSY.store(false, Ordering::SeqCst);
    r
}

#[tauri::command]
pub fn pelny_cancel() {
    ctl().set(2);
}

/// Raport tekstowy (do skopiowania albo zapisania): analiza, plan, wynik próby na sucho, a po wykonaniu także przebieg i weryfikacja.
#[tauri::command]
pub async fn pelny_report(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let names: HashMap<String, String> = book(&app)?.disks()?.into_iter().map(|d| (d.id, d.name)).collect();
        let mut text = with(&app, |w| {
            let a = w.analysis.as_ref().ok_or("Najpierw wykonaj analizę")?;
            let b = w.plan.as_ref().ok_or("Plan nie jest jeszcze zbudowany")?;
            Ok(core::report_text(&w.inv, a, &b.plan, w.dry.as_ref().map(|d| &d.1), &names))
        })?;
        if let Ok(v) = exec_view(&app) {
            if v.done + v.skipped + v.undone > 0 {
                text.push_str(&format!("\nWykonanie: wykonane kroki {}, pominięte {}, cofnięte {} z {}{}\n", v.done, v.skipped, v.undone, v.total, if v.finished { " (zakończone)" } else { " (nie zakończone)" }));
                for (why, n) in &v.skip_reasons {
                    text.push_str(&format!("  pominięto {n}: {why}\n"));
                }
                text.push_str("Nic nie zostało skasowane: oryginały i duplikaty leżą w folderach „_FIBO_do_usuniecia” na swoich dyskach, kopie zapasowe w „_FIBO_kopia”.\n");
            }
            if let Some(x) = &v.verify {
                text.push_str(&format!("Weryfikacja: sprawdzono {}, w porządku {}, problemy {}\n", x.checked, x.ok, x.problems.len()));
                for p in x.problems.iter().take(100) {
                    text.push_str(&format!("  PROBLEM: {p}\n"));
                }
            }
            if let Some(u) = &v.undo {
                text.push_str(&format!("Cofnięcie: przywrócono {}, uwagi {}\n", u.restored, u.problems.len()));
                for p in u.problems.iter().take(100) {
                    text.push_str(&format!("  uwaga: {p}\n"));
                }
            }
        }
        Ok(text)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Zaczyna od nowa (wybory i plan znikają). Dyski i księga nie są ruszane.
#[tauri::command]
pub async fn pelny_reset(app: AppHandle) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if BUSY.load(Ordering::SeqCst) {
            return Err("Trwa próba na sucho".to_string());
        }
        if let Ok(p) = session_path(&app) {
            let _ = fs::remove_file(p);
        }
        // Reset nie czeka na ewentualne wolne wczytywanie: unieważnia je i od razu daje czysty stan.
        GEN.fetch_add(1, Ordering::SeqCst);
        lock(|w| *w = Some(fresh_wizard()));
        with(&app, |w| Ok(view(&app, w)))
    })
    .await
    .map_err(|e| e.to_string())?
}

/* ===== Kopia zapasowa (etap C) ===== */

struct BackupLive {
    running: bool,
    paused: bool,
    progress: Option<BackupProgress>,
    outcome: Option<BackupOutcome>,
}

fn bctl() -> Arc<Ctl> {
    BCTL.get_or_init(|| Arc::new(Ctl::default())).clone()
}

fn bk<R>(f: impl FnOnce(&mut BackupLive) -> R) -> R {
    f(&mut BK.lock().unwrap_or_else(|e| e.into_inner()))
}

fn backup_running() -> bool {
    bk(|b| b.running)
}

fn journal_path(app: &AppHandle, batch: &str) -> Result<PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("pelny").join(format!("dziennik-{batch}.jsonl")))
}

/// Stan dziennika dla widoków: interfejs pyta co sekundę, więc trzymamy go w pamięci i dociągamy tylko nowe wiersze.
fn with_journal<R>(path: &Path, f: impl FnOnce(&core::JournalState) -> R) -> R {
    static LOG: Mutex<Option<(PathBuf, core::Follow)>> = Mutex::new(None);
    let mut g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().map_or(true, |(p, _)| p != path) {
        *g = Some((path.to_path_buf(), core::Follow::default()));
    }
    let (p, log) = g.as_mut().unwrap();
    core::Journal::new(p).catch_up(log);
    f(&log.st)
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BackupView {
    pub running: bool,
    pub paused: bool,
    pub progress: Option<BackupProgress>,
    pub outcome: Option<BackupOutcome>,
    /// Kopie zrobione i sprawdzone ponownie: można przejść do zmian (w następnym etapie).
    pub ready: bool,
    pub files: usize,
    pub done: usize,
    pub skipped: usize,
    pub halted: Option<String>,
    pub batch: Option<String>,
    /// Czy aktualny plan jest gotowy do kopii (świeży, bez blokad, po udanej próbie na sucho).
    pub can_start: bool,
    pub why_not: Option<String>,
}

fn backup_view(app: &AppHandle) -> Result<BackupView, String> {
    let (plan, batch, can, why) = with(app, |w| {
        let why = match (&w.plan, &w.dry) {
            (None, _) => Some("Najpierw zbuduj plan (etap 4).".to_string()),
            (_, None) => Some("Najpierw zrób próbę na sucho (etap 4).".to_string()),
            (Some(b), Some((ver, d))) => {
                if plan_stale(w) || *ver != b.plan.version {
                    Some("Plan lub decyzje zmieniły się po próbie na sucho. Zbuduj plan i zrób próbę ponownie.".to_string())
                } else if !b.violations.is_empty() || !d.can_run {
                    Some("Plan nie przeszedł próby na sucho. Popraw decyzje.".to_string())
                } else {
                    None
                }
            }
        };
        let batch = w.run.as_ref().filter(|r| w.plan.as_ref().map_or(false, |b| b.plan.version == r.1)).map(|r| r.0.clone());
        Ok((w.plan.as_ref().map(|b| b.plan.clone()), batch, why.is_none(), why))
    })?;
    let (running, paused, progress, outcome) = bk(|b| (b.running, b.paused, b.progress.clone(), b.outcome.clone()));
    let (mut ready, mut files, mut done, mut skipped, mut halted) = (false, 0, 0, 0, None);
    if let (Some(p), Some(bt)) = (&plan, &batch) {
        files = p.backup.files.len();
        (ready, done, skipped, halted) = with_journal(&journal_path(app, bt)?, |st| {
            (
                exec::backup_ready(st, p) && st.plan.as_ref().map_or(false, |sp| sp.version == p.version),
                st.backup.values().filter(|s| **s == core::BackupState::Done).count(),
                st.backup.values().filter(|s| matches!(s, core::BackupState::Skip(_))).count(),
                st.halted.clone(),
            )
        });
    } else if let Some(p) = &plan {
        files = p.backup.files.len();
        ready = p.backup.mode == BackupMode::Index || p.backup.files.is_empty();
    }
    Ok(BackupView { running, paused, progress, outcome, ready, files, done, skipped, halted, batch, can_start: can && !running, why_not: why })
}

#[tauri::command]
pub async fn pelny_backup_state(app: AppHandle) -> Result<BackupView, String> {
    tauri::async_runtime::spawn_blocking(move || backup_view(&app)).await.map_err(|e| e.to_string())?
}

/// Start (albo wznowienie) kopii zapasowej jedynych egzemplarzy. Tylko dla planu świeżego, bez blokad i po udanej próbie na sucho.
/// Kopia kopiuje pliki na wskazany dysk i sprawdza je SHA-256; plików źródłowych nie rusza.
#[tauri::command]
pub async fn pelny_backup_start(app: AppHandle) -> Result<BackupView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let v = backup_view(&app)?;
        if v.running {
            return Err("Kopia zapasowa już trwa".into());
        }
        if let Some(w) = v.why_not {
            return Err(w);
        }
        let mounts = connected(&app)?;
        let (plan, batch) = with(&app, |w| {
            let b = w.plan.as_ref().ok_or("Najpierw zbuduj plan")?;
            let reuse = w.run.as_ref().filter(|r| r.1 == b.plan.version).map(|r| r.0.clone());
            let batch = reuse.unwrap_or_else(|| format!("{}", crate::diskops_core::now()));
            w.run = Some((batch.clone(), b.plan.version));
            save(&app, w);
            Ok((b.plan.clone(), batch))
        })?;
        let jpath = journal_path(&app, &batch)?;
        bctl().set(0);
        bk(|b| *b = BackupLive { running: true, paused: false, progress: None, outcome: None });
        std::thread::spawn(move || {
            let free: HashMap<String, u64> = mounts.iter().filter_map(|(id, m)| sys::space(m).map(|s| (id.clone(), s.1))).collect();
            let live = FsLive { mounts, free, cloud: Box::new(|md| crate::geo::cloud_only(md)) };
            let journal = core::Journal::new(&jpath);
            let progress = |p: &BackupProgress| bk(|b| b.progress = Some(p.clone()));
            let hook = |_: &str| -> Result<(), String> { Ok(()) };
            let c = bctl();
            let out = exec::run_backup(&exec::Run { plan: &plan, batch: &batch, live: &live, journal: &journal, ctl: &c, progress: &progress, hook: &hook });
            let outcome = out.unwrap_or_else(|e| BackupOutcome::Halted(e));
            bk(|b| {
                b.running = false;
                b.paused = false;
                b.outcome = Some(outcome);
            });
        });
        backup_view(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn pelny_backup_control(cmd: String) {
    let c = bctl();
    match cmd.as_str() {
        "pause" => {
            c.set(1);
            bk(|b| b.paused = true);
        }
        "resume" => {
            c.set(0);
            bk(|b| b.paused = false);
        }
        "cancel" => c.set(2),
        _ => {}
    }
}

/* ===== Wykonanie (etap D), weryfikacja i cofanie ===== */

struct ExecLive {
    running: bool,
    paused: bool,
    progress: Option<ExecProgress>,
    outcome: Option<ExecOutcome>,
    verify: Option<VerifyReport>,
    undo: Option<UndoReport>,
}

fn ectl() -> Arc<Ctl> {
    ECTL.get_or_init(|| Arc::new(Ctl::default())).clone()
}

fn ex<R>(f: impl FnOnce(&mut ExecLive) -> R) -> R {
    f(&mut EX.lock().unwrap_or_else(|e| e.into_inner()))
}

fn exec_running() -> bool {
    ex(|e| e.running)
}

/// Kroki, których nie ruszamy. Zdjęcie z biblioteki FIBO można PRZENIEŚĆ (biblioteka dostaje nową ścieżkę, opisy, tagi, twarze i albumy zostają), ale:
/// nie do miejsca poza folderami biblioteki (następne skanowanie uznałoby je za zgubione), nie z/do zablokowanego folderu,
/// i nie wolno odłożyć go do kwarantanny jako duplikatu (wiersz w bibliotece wskazywałby brakujący plik).
fn library_excluded(app: &AppHandle, plan: &Plan, mounts: &HashMap<String, PathBuf>) -> HashMap<usize, String> {
    let mut out = HashMap::new();
    let state = app.state::<crate::AppState>();
    let Ok(conn) = state.db.lock() else { return out };
    let roots: Vec<String> = conn
        .prepare("SELECT path FROM roots")
        .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0)).map(|it| it.filter_map(Result::ok).collect()))
        .unwrap_or_default();
    let Ok(mut st) = conn.prepare("SELECT 1 FROM photos WHERE path = ?1 COLLATE NOCASE LIMIT 1") else { return out };
    let under_root = |p: &str| {
        let pl = p.to_lowercase().replace('\\', "/");
        roots.iter().any(|r| {
            let rl = r.to_lowercase().replace('\\', "/");
            let rl = rl.trim_end_matches('/');
            pl == rl || pl.starts_with(&format!("{rl}/"))
        })
    };
    let locked = |p: &str| crate::locks::ensure_unlocked(&conn, std::path::Path::new(p)).is_err();
    for s in &plan.steps {
        let Some(m) = mounts.get(&s.src.disk) else { continue };
        let p = core::abs(m, &s.src.rel).display().to_string();
        if !st.exists([p.clone()]).unwrap_or(false) {
            continue;
        }
        match s.kind {
            core::StepKind::Dup => {
                out.insert(s.i, "zdjęcie jest w bibliotece FIBO: nie odkładamy go do kwarantanny, bo biblioteka wskazywałaby brakujący plik".to_string());
            }
            core::StepKind::Move => {
                let dp = s.dst.as_ref().and_then(|d| mounts.get(&d.disk).map(|dm| core::abs(dm, &d.rel).display().to_string()));
                match dp {
                    None => {}
                    Some(dp) if !under_root(&dp) => {
                        out.insert(s.i, "zdjęcie jest w bibliotece FIBO, a miejsce docelowe leży poza jej folderami: zostaje, żeby biblioteka go nie zgubiła".to_string());
                    }
                    Some(dp) if locked(&p) || locked(&dp) => {
                        out.insert(s.i, "zdjęcie jest w zablokowanym folderze biblioteki FIBO".to_string());
                    }
                    Some(_) => {}
                }
            }
        }
    }
    out
}

/// Biblioteka FIBO: zdjęcie, które zmieniło miejsce, dostaje nową ścieżkę (id, opisy, tagi, twarze i albumy zostają). Bezpieczne przy powtórzeniu.
fn library_relocate(app: &AppHandle, from: &str, to: &str) {
    let state = app.state::<crate::AppState>();
    let id: Option<i64> = {
        let Ok(conn) = state.db.lock() else { return };
        conn.query_row("SELECT id FROM photos WHERE path = ?1 COLLATE NOCASE", [from], |r| r.get(0)).ok()
    };
    let Some(id) = id else { return };
    let target = std::path::Path::new(to);
    if let Some(dest) = target.parent() {
        let _ = crate::relocate_in_db(&state, id, target, dest);
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PendingDecision {
    pub step: usize,
    pub what: String,
    pub detail: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ExecView {
    pub running: bool,
    pub paused: bool,
    pub progress: Option<ExecProgress>,
    pub outcome: Option<ExecOutcome>,
    pub can_start: bool,
    pub why_not: Option<String>,
    pub total: usize,
    pub done: usize,
    pub skipped: usize,
    pub undone: usize,
    pub finished: bool,
    pub decision: Option<PendingDecision>,
    pub library_skipped: usize,
    pub verify: Option<VerifyReport>,
    pub undo: Option<UndoReport>,
    /// Powody pominięć (najczęstsze najpierw) do pokazania w raporcie.
    pub skip_reasons: Vec<(String, usize)>,
}

fn exec_view(app: &AppHandle) -> Result<ExecView, String> {
    let b = backup_view(app)?;
    let (plan, batch) = with(app, |w| Ok((w.plan.as_ref().map(|x| x.plan.clone()), w.run.clone())))?;
    let (running, paused, progress, outcome, verify, undo) = ex(|e| (e.running, e.paused, e.progress.clone(), e.outcome.clone(), e.verify.clone(), e.undo.clone()));
    let mut v = ExecView { running, paused, progress, outcome: outcome.clone(), can_start: false, why_not: None, total: 0, done: 0, skipped: 0, undone: 0, finished: false, decision: None, library_skipped: 0, verify, undo, skip_reasons: vec![] };
    let (Some(p), Some((bt, ver))) = (plan, batch) else {
        v.why_not = Some("Najpierw zbuduj plan i zrób kopię zapasową.".into());
        return Ok(v);
    };
    v.total = p.steps.len();
    if ver == p.version {
        let mut reasons: HashMap<String, usize> = HashMap::new();
        with_journal(&journal_path(app, &bt)?, |st| {
            for s in st.steps.values() {
                match s {
                    core::StepState::Done => v.done += 1,
                    core::StepState::Undone => v.undone += 1,
                    core::StepState::Skip(r) => {
                        *reasons.entry(r.clone()).or_default() += 1;
                        v.skipped += 1;
                    }
                    _ => {}
                }
            }
            v.finished = st.finished;
        });
        v.library_skipped = reasons.iter().filter(|(k, _)| k.contains("bibliotece")).map(|(_, n)| *n).sum();
        let mut rs: Vec<(String, usize)> = reasons.into_iter().collect();
        rs.sort_by(|a, b| b.1.cmp(&a.1));
        v.skip_reasons = rs;
        if let Some(ExecOutcome::Decision { step, what, detail }) = &outcome {
            v.decision = Some(PendingDecision { step: *step, what: what.clone(), detail: detail.clone() });
        }
    }
    if running {
        v.why_not = Some("Wykonanie trwa.".into());
    } else if backup_running() {
        v.why_not = Some("Trwa kopia zapasowa.".into());
    } else if !b.ready || p.backup.mode == BackupMode::Full && !p.backup.files.is_empty() && b.batch.is_none() {
        v.why_not = Some("Najpierw zrób kopię zapasową (etap 5) i poczekaj na jej ponowne sprawdzenie.".into());
    } else if let Some(w) = b.why_not.clone().filter(|_| b.batch.is_none()) {
        v.why_not = Some(w);
    } else if v.finished && v.undone == 0 {
        v.why_not = Some("Plan został już wykonany.".into());
    } else {
        v.can_start = true;
    }
    Ok(v)
}

#[tauri::command]
pub async fn pelny_exec_state(app: AppHandle) -> Result<ExecView, String> {
    tauri::async_runtime::spawn_blocking(move || exec_view(&app)).await.map_err(|e| e.to_string())?
}

/// Start (albo wznowienie) wykonania: przenosi jedyne egzemplarze i odkłada duplikaty do kwarantanny `_FIBO_do_usuniecia`. Niczego nie kasuje.
#[tauri::command]
pub async fn pelny_exec_start(app: AppHandle) -> Result<ExecView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let v = exec_view(&app)?;
        if !v.can_start {
            return Err(v.why_not.unwrap_or_else(|| "Nie można uruchomić wykonania".into()));
        }
        let mounts = connected(&app)?;
        let (plan, batch) = with(&app, |w| {
            let b = w.plan.as_ref().ok_or("Najpierw zbuduj plan")?;
            let r = w.run.clone().ok_or("Najpierw zrób kopię zapasową")?;
            Ok((b.plan.clone(), r.0))
        })?;
        let excluded = library_excluded(&app, &plan, &mounts);
        let jpath = journal_path(&app, &batch)?;
        ectl().set(0);
        ex(|e| {
            e.running = true;
            e.paused = false;
            e.progress = None;
            e.outcome = None;
            e.undo = None;
            e.verify = None;
        });
        let app2 = app.clone();
        std::thread::spawn(move || {
            let free: HashMap<String, u64> = mounts.iter().filter_map(|(id, m)| sys::space(m).map(|s| (id.clone(), s.1))).collect();
            let live = FsLive { mounts, free, cloud: Box::new(|md| crate::geo::cloud_only(md)) };
            let journal = core::Journal::new(&jpath);
            let progress = |p: &ExecProgress| ex(|e| e.progress = Some(p.clone()));
            let hook = |_: &str| -> Result<(), String> { Ok(()) };
            let moved = |from: &str, to: &str| library_relocate(&app2, from, to);
            let c = ectl();
            let out = exec::run_execute(&exec::Exec { plan: &plan, batch: &batch, live: &live, journal: &journal, ctl: &c, progress: &progress, hook: &hook, batch_size: 25, excluded: &excluded, moved: &moved });
            let outcome = out.unwrap_or_else(|e| ExecOutcome::Halted(e));
            ex(|e| {
                e.running = false;
                e.paused = false;
                e.outcome = Some(outcome);
            });
        });
        exec_view(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn pelny_exec_control(cmd: String) {
    let c = ectl();
    match cmd.as_str() {
        "pause" => {
            c.set(1);
            ex(|e| e.paused = true);
        }
        "resume" => {
            c.set(0);
            ex(|e| e.paused = false);
        }
        "cancel" => c.set(2),
        _ => {}
    }
}

/// Odpowiedź na pytanie w trakcie (np. miejsce docelowe zajęte): „skip” albo „rename”, dla tego kroku albo dla wszystkich takich. Potem wznów.
#[tauri::command]
pub async fn pelny_exec_decide(app: AppHandle, what: String, answer: String, all: bool, step: Option<usize>) -> Result<ExecView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !matches!(answer.as_str(), "skip" | "rename") || what != "kolizja" {
            return Err("Nieznana odpowiedź".to_string());
        }
        let batch = with(&app, |w| w.run.clone().map(|r| r.0).ok_or_else(|| "Brak przebiegu".to_string()))?;
        let i = if all { usize::MAX } else { step.ok_or("Brak numeru kroku")? };
        core::Journal::new(&journal_path(&app, &batch)?).append(&core::Rec::Decision { i, what, ans: answer, at: crate::diskops_core::now() })?;
        ex(|e| e.outcome = None);
        exec_view(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Weryfikacja po wykonaniu: dla każdego kroku żywy egzemplarz istnieje i ma właściwy SHA-256, a oryginał leży w kwarantannie.
#[tauri::command]
pub async fn pelny_verify(app: AppHandle) -> Result<ExecView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if exec_running() || backup_running() {
            return Err("Trwa inna operacja".to_string());
        }
        let mounts = connected(&app)?;
        let (plan, batch) = with(&app, |w| {
            let b = w.plan.as_ref().ok_or("Brak planu")?;
            let r = w.run.clone().ok_or("Brak przebiegu")?;
            Ok((b.plan.clone(), r.0))
        })?;
        let live = FsLive { mounts, free: HashMap::new(), cloud: Box::new(|md| crate::geo::cloud_only(md)) };
        ectl().set(0);
        let progress = |p: &ExecProgress| ex(|e| e.progress = Some(p.clone()));
        let rep = exec::verify_run_with(&plan, &batch, &live, &core::Journal::new(&journal_path(&app, &batch)?), &ectl(), &progress);
        ex(|e| e.progress = None);
        if ectl().get() == 2 {
            return Err("Sprawdzanie przerwane. Nic nie zostało zmienione, możesz zacząć je od nowa.".to_string());
        }
        ex(|e| e.verify = Some(rep));
        exec_view(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Cofnij: wszystkie wykonane kroki (`only` puste) albo wybrane. Niczego nie kasuje: nadmiar idzie do kwarantanny cofnięcia.
#[tauri::command]
pub async fn pelny_undo(app: AppHandle, only: Option<Vec<usize>>) -> Result<ExecView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if exec_running() || backup_running() {
            return Err("Trwa inna operacja. Wstrzymaj ją albo poczekaj.".to_string());
        }
        let mounts = connected(&app)?;
        let (plan, batch) = with(&app, |w| {
            let b = w.plan.as_ref().ok_or("Brak planu")?;
            let r = w.run.clone().ok_or("Brak przebiegu")?;
            Ok((b.plan.clone(), r.0))
        })?;
        let live = FsLive { mounts, free: HashMap::new(), cloud: Box::new(|md| crate::geo::cloud_only(md)) };
        ectl().set(0);
        let set: Option<std::collections::HashSet<usize>> = only.map(|v| v.into_iter().collect());
        let rep = exec::undo_run_with(&plan, &batch, &live, &core::Journal::new(&journal_path(&app, &batch)?), &ectl(), set.as_ref(), &|from: &str, to: &str| library_relocate(&app, from, to))?;
        ex(|e| {
            e.undo = Some(rep);
            e.outcome = None;
            e.verify = None;
        });
        exec_view(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

/* ===== Puste foldery po porządkach ===== */

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EmptyRow {
    pub disk: String,
    pub rel: String,
    pub path: String,
}

/// Foldery z decyzją „zachowaj” albo „wyklucz” nigdy nie są sprzątane, nawet jeśli są puste.
fn empty_protect(dec: &Decisions) -> HashSet<core::Key> {
    dec.dirs
        .iter()
        .filter(|(_, d)| matches!(d.role, Role::Good | Role::Exclude))
        .filter_map(|(k, _)| k.split_once('|').map(|(disk, dir)| core::Key::new(disk, dir)))
        .collect()
}

fn empty_candidates(app: &AppHandle) -> Result<(Vec<core::Key>, FsLive), String> {
    let mounts = connected(app)?;
    let (plan, prot) = with(app, |w| {
        let b = w.plan.as_ref().ok_or("Brak planu")?;
        Ok((b.plan.clone(), empty_protect(&w.decisions)))
    })?;
    let live = FsLive { mounts, free: HashMap::new(), cloud: Box::new(|md| crate::geo::cloud_only(md)) };
    Ok((empty::empty_dirs(&plan, &live, &prot), live))
}

/// Lista pustych folderów, które po wykonaniu planu można posprzątać. Tylko odczyt.
#[tauri::command]
pub async fn pelny_empty_list(app: AppHandle) -> Result<Vec<EmptyRow>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (list, live) = empty_candidates(&app)?;
        Ok(list
            .into_iter()
            .filter_map(|k| {
                let m = core::Live::mount(&live, &k.disk)?;
                Some(EmptyRow { path: core::abs(&m, &k.rel).display().to_string(), disk: k.disk, rel: k.rel })
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Usuń WYBRANE puste foldery (do Kosza; na dysku sieciowym zwykłe usunięcie pustego folderu). Interfejsowi nie ufamy: lista jest liczona od nowa,
/// a usuwane jest tylko to, co jest jednocześnie na świeżej liście i na liście wybranej przez użytkownika.
#[tauri::command]
pub async fn pelny_empty_clean(app: AppHandle, dirs: Vec<(String, String)>) -> Result<SweepReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if exec_running() || backup_running() {
            return Err("Trwa inna operacja".to_string());
        }
        let (list, live) = empty_candidates(&app)?;
        let want: HashSet<(String, String)> = dirs.into_iter().collect();
        let chosen: Vec<core::Key> = list.into_iter().filter(|k| want.contains(&(k.disk.clone(), k.rel.clone()))).collect();
        let remover = |p: &std::path::Path| -> Result<(), String> {
            let kind = sys::kind(&crate::diskops_core::volume_root(p));
            if !matches!(kind, crate::diskops_core::DriveKind::Network) && trash::delete(p).is_ok() {
                return Ok(());
            }
            empty::remove_empty_tree(p)
        };
        Ok(empty::remove_empty(&chosen, &live, &remover))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Odznacz (albo przywróć) pojedyncze kroki planu: odznaczony plik zostaje dokładnie tam, gdzie jest. Plan i próba na sucho stają się nieaktualne.
#[tauri::command]
pub async fn pelny_set_skip(app: AppHandle, files: Vec<(String, String)>, skip: bool) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            if BUSY.load(Ordering::SeqCst) || backup_running() || exec_running() {
                return Err("Trwa próba na sucho, kopia zapasowa albo wykonanie. Poczekaj na jej koniec albo ją przerwij.".into());
            }
            for (disk, rel) in files {
                let key = format!("{disk}|{rel}");
                if skip {
                    w.decisions.skip.insert(key);
                } else {
                    w.decisions.skip.remove(&key);
                }
            }
            w.dec_rev += 1;
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/* ===== Propozycje folderów (wyjazdy, wydarzenia, lata): podgląd, zmiana nazw, scalanie ===== */

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    /// Nazwa zaproponowana przez program (klucz zmian).
    pub auto: String,
    /// Nazwa, która zostanie użyta (własna albo zaproponowana).
    pub name: String,
    pub files: usize,
    /// Rok-folder (4 cyfry) albo wyjazd/wydarzenie.
    pub year: bool,
    pub sample: Vec<String>,
}

/// Lista proponowanych folderów z liczbą zdjęć i kilkoma przykładami. Tylko odczyt.
#[tauri::command]
pub async fn pelny_proposals(app: AppHandle) -> Result<Vec<Proposal>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mounts = connected(&app)?;
        let dec = with(&app, |w| Ok(w.decisions.clone()))?;
        if !dec.trips {
            return Ok(vec![]);
        }
        let lay = layout_cached(&app, &mounts, true)?;
        let mut by: std::collections::BTreeMap<String, Vec<&core::Key>> = Default::default();
        for (k, f) in lay.iter() {
            by.entry(f.clone()).or_default().push(k);
        }
        Ok(by
            .into_iter()
            .map(|(auto, mut ks)| {
                ks.sort();
                let name = dec.folder_names.get(&auto).filter(|n| !n.trim().is_empty()).cloned().unwrap_or_else(|| auto.clone());
                Proposal { year: auto.len() == 4 && auto.chars().all(|c| c.is_ascii_digit()), files: ks.len(), sample: ks.iter().take(3).map(|k| k.rel.clone()).collect(), name, auto }
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Własna nazwa proponowanego folderu (None albo pusta = wróć do propozycji). Ta sama nazwa dla dwóch folderów je scala. Plan staje się nieaktualny.
#[tauri::command]
pub async fn pelny_set_folder_name(app: AppHandle, auto: String, name: Option<String>) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            if BUSY.load(Ordering::SeqCst) || backup_running() || exec_running() {
                return Err("Trwa próba na sucho, kopia zapasowa albo wykonanie. Poczekaj na jej koniec albo ją przerwij.".into());
            }
            match name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty() && *n != auto) {
                Some(n) => {
                    w.decisions.folder_names.insert(auto, core::clean_name(&n));
                }
                None => {
                    w.decisions.folder_names.remove(&auto);
                }
            }
            w.dec_rev += 1;
            save(&app, w);
            Ok(view(&app, w))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}
