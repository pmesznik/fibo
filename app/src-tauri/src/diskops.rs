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

#[cfg(windows)]
mod sys {
    use super::DriveKind;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};

    fn wide(p: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }
    pub fn kind(root: &Path) -> DriveKind {
        // 2 wymienny, 3 stały, 4 sieciowy (także udziały UNC).
        match unsafe { GetDriveTypeW(wide(root).as_ptr()) } {
            2 => DriveKind::Removable,
            4 => DriveKind::Network,
            _ => DriveKind::Fixed,
        }
    }
    pub fn space(root: &Path) -> Option<(u64, u64)> {
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(wide(root).as_ptr(), &mut avail, &mut total, &mut free) };
        (ok != 0).then_some((total, avail))
    }
    pub fn letters() -> Vec<String> {
        let mask = unsafe { GetLogicalDrives() };
        (0..26).filter(|i| mask & (1 << i) != 0).map(|i| format!("{}:\\", (b'A' + i as u8) as char)).collect()
    }
}

#[cfg(not(windows))]
mod sys {
    use super::DriveKind;
    use std::path::Path;
    pub fn kind(_: &Path) -> DriveKind {
        DriveKind::Fixed
    }
    /// Tylko do prac deweloperskich poza Windows.
    pub fn space(p: &Path) -> Option<(u64, u64)> {
        let out = std::process::Command::new("df").args(["-Pk"]).arg(p).output().ok()?;
        let line = String::from_utf8_lossy(&out.stdout).lines().nth(1)?.to_string();
        let f: Vec<&str> = line.split_whitespace().collect();
        Some((f.get(1)?.parse::<u64>().ok()? * 1024, f.get(3)?.parse::<u64>().ok()? * 1024))
    }
    pub fn letters() -> Vec<String> {
        Vec::new()
    }
}

struct AppEnv {
    app: AppHandle,
    journal: Mutex<fs::File>,
}

impl Env for AppEnv {
    fn emit(&self, e: &Event) {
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
    let env = AppEnv { app: app.clone(), journal: Mutex::new(journal) };
    std::thread::spawn(move || {
        let _guard = jobs::Guard::new("diskops");
        let res: Result<Report, String> = core::run(&env, &c, &ops, &options);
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

