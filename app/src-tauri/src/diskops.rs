//! Porządki na dysku: polecenia dla interfejsu (lista dysków, kontrola planu, start, pauza i przerwanie) nad rdzeniem z `diskops_core`.
//! Wszystko lokalne: żadnych połączeń z internetem. Dyski sieciowe w sieci lokalnej (udziały SMB, mapowane litery) działają jak zwykłe ścieżki.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::diskops_core::{self as core, Check, Ctl, DriveKind, Env, Event, Op, Options, Report, SpaceReport};
use crate::{jobs, AppState};

static CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static SCAN_CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static SCANNING: AtomicBool = AtomicBool::new(false);

/// Ostatni stan skanu i operacji po stronie programu. Interfejs może zostać zbudowany od nowa (przeładowanie okna, powrót do zakładki),
/// a skan i przenoszenie trwają dalej, więc po powrocie pytamy o ten stan zamiast liczyć na to, że widok pamięta sam.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub scanning: bool,
    pub scan_event: Option<core::ScanEvent>,
    /// Wynik skanu, który nie został jeszcze odebrany przez interfejs.
    pub scan_done: Option<Result<Vec<core::ScanGroup>, String>>,
    pub running: bool,
    pub op_event: Option<Event>,
    pub op_done: Option<Result<Report, String>>,
}
static SNAP: Mutex<Snapshot> = Mutex::new(Snapshot { scanning: false, scan_event: None, scan_done: None, running: false, op_event: None, op_done: None });

fn snap<R>(f: impl FnOnce(&mut Snapshot) -> R) -> R {
    let mut g = SNAP.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

#[tauri::command]
pub fn diskops_state() -> Snapshot {
    snap(|s| {
        s.scanning = SCANNING.load(Ordering::SeqCst);
        s.running = RUNNING.load(Ordering::SeqCst);
        s.clone()
    })
}

/// Interfejs odebrał wynik („scan” albo „op”): nie pokazujemy go drugi raz.
#[tauri::command]
pub fn diskops_ack(kind: String) {
    snap(|s| match kind.as_str() {
        "scan" => s.scan_done = None,
        "op" => s.op_done = None,
        _ => {}
    })
}

fn ctl() -> Arc<Ctl> {
    CTL.get_or_init(|| Arc::new(Ctl::default())).clone()
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DriveInfo {
    pub root: String,
    pub kind: DriveKind,
    pub total: u64,
    pub free: u64,
}

/// Informacje o dyskach bez kodu `unsafe` (zasada projektu: unsafe tylko w secure.rs): rozmiary przez fs2, rodzaj dysku przez sysinfo.
mod sys {
    use super::DriveKind;
    use std::path::Path;

    /// Dysk sieciowy to ścieżka UNC albo litera, której nie ma na liście dysków lokalnych. Nieznany rodzaj traktujemy jak „nie stały”,
    /// czyli bez Kosza: oryginał po przeniesieniu trafia wtedy do folderu kwarantanny, a nie do Kosza.
    pub fn kind(root: &Path) -> DriveKind {
        let r = root.to_string_lossy();
        if r.starts_with("\\\\") && !r.starts_with("\\\\?\\") {
            return DriveKind::Network;
        }
        let disks = sysinfo::Disks::new_with_refreshed_list();
        let want = r.trim_end_matches(['\\', '/']).to_lowercase();
        match disks.list().iter().find(|d| d.mount_point().to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase() == want) {
            Some(d) if d.is_removable() => DriveKind::Removable,
            Some(_) => DriveKind::Fixed,
            None => DriveKind::Network,
        }
    }
    pub fn space(root: &Path) -> Option<(u64, u64)> {
        Some((fs2::total_space(root).ok()?, fs2::available_space(root).ok()?))
    }
    pub fn letters() -> Vec<String> {
        if !cfg!(windows) {
            return Vec::new();
        }
        (b'A'..=b'Z').map(|c| format!("{}:\\", c as char)).filter(|r| Path::new(r).exists()).collect()
    }
}

struct AppEnv {
    app: AppHandle,
    journal: Mutex<fs::File>,
}

impl Env for AppEnv {
    fn emit(&self, e: &Event) {
        snap(|s| s.op_event = Some(e.clone()));
        let _ = self.app.emit("diskops-progress", e);
        let mb = |b: u64| (b / 1_048_576) as usize;
        jobs::tick("diskops", mb(e.verified.min(e.total_bytes)), mb(e.total_bytes).max(1));
    }
    fn log(&self, line: &str) {
        if let Ok(mut f) = self.journal.lock() {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }
    fn is_locked(&self, p: &Path) -> bool {
        self.app.try_state::<AppState>().map(|s| crate::locks::ensure_unlocked_state(&s, &p.join("x")).is_err()).unwrap_or(false)
    }
    fn drive_kind(&self, p: &Path) -> DriveKind {
        sys::kind(&core::volume_root(p))
    }
    fn free_space(&self, p: &Path) -> Option<u64> {
        sys::space(p).map(|x| x.1)
    }
    fn trash(&self, p: &Path) -> Result<(), String> {
        trash::delete(p).map_err(|e| e.to_string())
    }
}

fn journal_file(app: &AppHandle) -> Result<(fs::File, String), String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("dziennik");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (y, m, d) = crate::civil_from_days(core::now() / 86400);
    let path = dir.join(format!("duplikaty-{y:04}-{m:02}-{d:02}.jsonl"));
    let f = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
    Ok((f, path.display().to_string()))
}

#[tauri::command]
pub fn diskops_drives() -> Vec<DriveInfo> {
    sys::letters()
        .into_iter()
        .filter_map(|r| {
            let p = Path::new(&r);
            let (total, free) = sys::space(p)?;
            Some(DriveInfo { root: r.clone(), kind: sys::kind(p), total, free })
        })
        .collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanReport {
    pub checks: Vec<Check>,
    pub space: Option<SpaceReport>,
    pub need: u64,
    /// Rodzaj dysku źródłowego pierwszego katalogu (czy „do Kosza” jest możliwe).
    pub source_kind: Option<DriveKind>,
    pub dest_kind: Option<DriveKind>,
}

/// Sprawdza plan bez zmieniania czegokolwiek: miejsce, prawa, blokady, Kosz.
#[tauri::command]
pub fn diskops_plan(app: AppHandle, ops: Vec<Op>, options: Options) -> Result<PlanReport, String> {
    let (journal, _) = journal_file(&app)?;
    let env = AppEnv { app, journal: Mutex::new(journal) };
    let (checks, space, need) = core::preflight(&env, &ops, &options);
    Ok(PlanReport {
        checks,
        space,
        need,
        source_kind: ops.first().map(|o| env.drive_kind(Path::new(&o.source))),
        dest_kind: options.dest_dir.as_ref().map(|d| env.drive_kind(Path::new(d))),
    })
}

/// Uruchamia operacje w tle. Postęp: zdarzenie `diskops-progress`, koniec: `diskops-done` (raport albo błąd).
#[tauri::command]
pub fn diskops_start(app: AppHandle, ops: Vec<Op>, options: Options) -> Result<String, String> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err("Inna operacja na dysku jeszcze trwa".into());
    }
    let (journal, path) = match journal_file(&app) {
        Ok(j) => j,
        Err(e) => {
            RUNNING.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    let c = ctl();
    c.set(0);
    snap(|s| { s.op_event = None; s.op_done = None; });
    let env = AppEnv { app: app.clone(), journal: Mutex::new(journal) };
    std::thread::spawn(move || {
        let _guard = jobs::Guard::new("diskops");
        let res: Result<Report, String> = core::run(&env, &c, &ops, &options);
        snap(|s| s.op_done = Some(res.clone()));
        let _ = app.emit("diskops-done", &res);
        RUNNING.store(false, Ordering::SeqCst);
    });
    Ok(path)
}

/// „pause”, „resume” albo „cancel”. Przerwanie nie niszczy niczego: źródło jest ruszane dopiero po weryfikacji.
#[tauri::command]
pub fn diskops_control(cmd: String) -> Result<(), String> {
    let c = ctl();
    match cmd.as_str() {
        "pause" => c.set(1),
        "resume" => c.set(0),
        "cancel" => c.set(2),
        _ => return Err("Nieznane polecenie".into()),
    }
    Ok(())
}

#[tauri::command]
pub fn diskops_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}


/// Skanuje wskazane dyski i foldery (jeden lub kilka) w poszukiwaniu identycznych katalogów, bez dodawania ich do biblioteki.
/// Tylko odczyt. Postęp: `diskops-scan-progress`, koniec: `diskops-scan-done` (lista grup albo błąd).
#[tauri::command]
pub fn diskops_scan(app: AppHandle, roots: Vec<String>) -> Result<(), String> {
    if roots.is_empty() {
        return Err("Wskaż dysk lub folder do przeszukania".into());
    }
    if SCANNING.swap(true, Ordering::SeqCst) {
        return Err("Poprzednie szukanie jeszcze trwa".into());
    }
    let c = SCAN_CTL.get_or_init(|| Arc::new(Ctl::default())).clone();
    c.set(0);
    snap(|s| { s.scan_event = None; s.scan_done = None; });
    std::thread::spawn(move || {
        let paths: Vec<std::path::PathBuf> = roots.iter().map(std::path::PathBuf::from).collect();
        let res = core::scan_duplicates(&paths, &c, &|e| {
            snap(|s| s.scan_event = Some(e.clone()));
            let _ = app.emit("diskops-scan-progress", e);
        });
        snap(|s| s.scan_done = Some(res.clone()));
        let _ = app.emit("diskops-scan-done", &res);
        SCANNING.store(false, Ordering::SeqCst);
    });
    Ok(())
}

#[tauri::command]
pub fn diskops_scan_cancel() {
    if let Some(c) = SCAN_CTL.get() {
        c.set(2);
    }
}
