//! Pełny porządek: polecenia dla interfejsu nad rdzeniem z `pelny_core`.
//! Etapy 1-4 kreatora (Dyski, Analiza, Decyzje, Plan z próbą na sucho). Program NICZEGO tu nie zmienia na dyskach: czyta księgę dysków,
//! a próba na sucho tylko czyta pliki (pełny SHA-256 kopii, które zostają). Zapisuje wyłącznie własną sesję kreatora w danych programu.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::book::{book, vols_for};
use crate::book_core::Vols;
use crate::diskops::sys;
use crate::diskops_core::Ctl;
use crate::pelny_exec::{self as exec, BackupOutcome, BackupProgress};
use crate::pelny_core::{self as core, Analysis, BackupMode, DirDecision, DirStat, Decisions, DryReport, FsLive, Inventory, Plan, Role, Violation};

static CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);
static W: Mutex<Option<Wizard>> = Mutex::new(None);
static BCTL: OnceLock<Arc<Ctl>> = OnceLock::new();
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
    let b = book(app)?;
    let rows = b.disks()?;
    Ok(disks.iter().map(|d| rows.iter().find(|r| &r.id == d).map(|r| format!("{}:{}:{}", d, r.last_scan.unwrap_or(0), r.files)).unwrap_or_else(|| format!("{d}:?"))).collect::<Vec<_>>().join("|"))
}

fn load(app: &AppHandle, disks: &[String]) -> Result<(Inventory, Analysis, String), String> {
    let conn = connected(app)?;
    let b = book(app)?;
    // Tylko dyski podłączone: kopie na odłączonych nie są świadkami i nie są ruszane.
    let use_disks: Vec<String> = disks.iter().filter(|d| conn.contains_key(*d)).cloned().collect();
    let inv = Inventory::new(b.inventory(&use_disks)?);
    let a = core::analyze(&inv);
    Ok((inv, a, stamp_of(app, disks)?))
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

fn view(app: &AppHandle, w: &Wizard) -> View {
    let analysis_stale = stamp_of(app, &w.disks).map_or(false, |s| s != w.stamp) && w.analysis.is_some();
    let plan_stale = w.plan.as_ref().map_or(false, |p| p.dec_rev != w.dec_rev || p.an_rev != w.an_rev);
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
        stale: Stale { analysis: analysis_stale, plan: plan_stale, dry: dry_stale },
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
fn ensure(app: &AppHandle) -> Result<(), String> {
    if lock(|w| w.is_some()) {
        return Ok(());
    }
    let saved: Saved = session_path(app).ok().and_then(|p| fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut w = Wizard { stage: saved.stage.max(1), disks: saved.disks.clone(), inv: Arc::new(Inventory::default()), analysis: None, stamp: String::new(), an_rev: 0, decisions: saved.decisions, dec_rev: 0, plan: None, dry: None, plan_version: saved.plan_version, run: saved.run };
    if !saved.disks.is_empty() && saved.stage >= 2 {
        if let Ok((inv, a, st)) = load(app, &saved.disks) {
            w.inv = Arc::new(inv);
            w.analysis = Some(a);
            w.stamp = st;
            w.an_rev = 1;
        }
    }
    lock(|slot| {
        if slot.is_none() {
            *slot = Some(w);
        }
    });
    Ok(())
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
            w.stage = stage.clamp(1, 5);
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
        let (inv, a, st) = load(&app, &disks)?;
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
            if BUSY.load(Ordering::SeqCst) || backup_running() {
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
}

#[tauri::command]
pub async fn pelny_set_options(app: AppHandle, options: Options) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with(&app, |w| {
            if BUSY.load(Ordering::SeqCst) || backup_running() {
                return Err("Trwa próba na sucho albo kopia zapasowa. Poczekaj na jej koniec albo ją przerwij.".into());
            }
            w.decisions.target_disk = options.target_disk.filter(|s| !s.is_empty());
            w.decisions.dest_root = core::clean_name(&options.dest_root);
            w.decisions.dedupe = options.dedupe;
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

/// Etap 4: zbuduj plan z aktualnych decyzji i sprawdź go jako całość. Nic nie jest zmieniane na dyskach.
#[tauri::command]
pub async fn pelny_build(app: AppHandle) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn: HashSet<String> = connected(&app)?.into_keys().collect();
        with(&app, |w| {
            if w.analysis.is_none() {
                return Err("Najpierw wykonaj analizę".into());
            }
            if backup_running() {
                return Err("Trwa kopia zapasowa. Poczekaj na jej koniec albo ją przerwij.".into());
            }
            w.plan_version += 1;
            let plan = core::build_plan(&w.inv, &w.decisions, w.plan_version);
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

/// Próba na sucho: tylko odczyt. Sprawdza dyski, każdy krok na żywo, kopie (pełny SHA-256) i miejsce.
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
            let rep = core::dry_run(&inv, &plan, &conn, &live, &ctl(), true);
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

/// Raport tekstowy (do skopiowania albo zapisania): analiza, plan i wynik próby na sucho.
#[tauri::command]
pub async fn pelny_report(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let names: HashMap<String, String> = book(&app)?.disks()?.into_iter().map(|d| (d.id, d.name)).collect();
        with(&app, |w| {
            let a = w.analysis.as_ref().ok_or("Najpierw wykonaj analizę")?;
            let b = w.plan.as_ref().ok_or("Plan nie jest jeszcze zbudowany")?;
            Ok(core::report_text(&w.inv, a, &b.plan, w.dry.as_ref().map(|d| &d.1), &names))
        })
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
        lock(|w| *w = None);
        ensure(&app)?;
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
        let v = view(app, w);
        let why = match (&w.plan, &w.dry) {
            (None, _) => Some("Najpierw zbuduj plan (etap 4).".to_string()),
            (_, None) => Some("Najpierw zrób próbę na sucho (etap 4).".to_string()),
            (Some(b), Some((ver, d))) => {
                if v.stale.plan || *ver != b.plan.version {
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
        let st = core::Journal::new(&journal_path(app, bt)?).state();
        ready = exec::backup_ready(&st, p) && st.plan.as_ref().map_or(false, |sp| sp.version == p.version);
        files = p.backup.files.len();
        done = st.backup.values().filter(|s| **s == core::BackupState::Done).count();
        skipped = st.backup.values().filter(|s| matches!(s, core::BackupState::Skip(_))).count();
        halted = st.halted;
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
