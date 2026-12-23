//! Porządki na dysku: polecenia dla interfejsu (lista dysków, kontrola planu, start, pauza i przerwanie) nad rdzeniem z `diskops_core`.
//! Wszystko lokalne: żadnych połączeń z internetem. Dyski sieciowe w sieci lokalnej (udziały SMB, mapowane litery) działają jak zwykłe ścieżki.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::diskops_core::{self as core, Changed, Check, Ctl, DriveKind, Env, Event, Op, Options, Report, SpaceReport};
use crate::diskops_store::{self as store, Journal, OpRec, RunSpec, Store};
use crate::{jobs, AppState};

static CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static SCAN_CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static SCANNING: AtomicBool = AtomicBool::new(false);
/// Katalogi, których skan jeszcze potrzebuje do porównań: operacje na dysku ich nie ruszają.
static PENDING: core::Pending = core::Pending::new();

/// Ostatni stan skanu i operacji po stronie programu. Interfejs może zostać zbudowany od nowa (przeładowanie okna, powrót do zakładki),
/// a skan i przenoszenie trwają dalej, więc po powrocie pytamy o ten stan zamiast liczyć na to, że widok pamięta sam.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub scanning: bool,
    /// Skan lub przenoszenie wstrzymane przyciskiem (wątek stoi i czeka na „Wznów”).
    pub scan_paused: bool,
    pub paused: bool,
    pub scan_event: Option<core::ScanEvent>,
    /// Wynik skanu, który nie został jeszcze odebrany przez interfejs.
    pub scan_done: Option<Result<Vec<core::ScanGroup>, String>>,
    /// Grupy potwierdzone sumami SHA-256 do tej pory (do odtworzenia widoku w trakcie skanu) i grupy wstępne (tylko podgląd).
    pub scan_groups: Vec<core::ScanGroup>,
    pub scan_prelim: Vec<core::ScanGroup>,
    pub running: bool,
    pub op_event: Option<Event>,
    pub op_done: Option<Result<Report, String>>,
}
static SNAP: Mutex<Snapshot> = Mutex::new(Snapshot { scanning: false, scan_paused: false, paused: false, scan_event: None, scan_done: None, scan_groups: Vec::new(), scan_prelim: Vec::new(), running: false, op_event: None, op_done: None });

fn snap<R>(f: impl FnOnce(&mut Snapshot) -> R) -> R {
    let mut g = SNAP.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

#[tauri::command]
pub async fn diskops_state() -> Snapshot {
    let mut out = snap(|s| {
        s.scanning = SCANNING.load(Ordering::SeqCst);
        s.running = RUNNING.load(Ordering::SeqCst);
        s.paused = s.running && ctl().get() == 1;
        s.scan_paused = s.scanning && SCAN_CTL.get().map_or(false, |c| c.get() == 1);
        s.clone()
    });
    if out.scanning {
        // Katalogi przeniesione lub usunięte w trakcie skanu nie mogą wrócić na listę po odtworzeniu widoku (odczyt dysku poza blokadą stanu).
        let g = std::mem::take(&mut out.scan_groups);
        out.scan_groups = tauri::async_runtime::spawn_blocking(move || prune_gone(g)).await.unwrap_or_default();
    }
    out
}

/// Usuwa z grup katalogi, których już nie ma (np. przeniesione w trakcie skanu), i grupy, w których zostało mniej niż dwa miejsca.
fn prune_gone(groups: Vec<core::ScanGroup>) -> Vec<core::ScanGroup> {
    groups
        .into_iter()
        .filter_map(|mut g| {
            g.members.retain(|m| Path::new(m).is_dir());
            (g.members.len() > 1).then_some(g)
        })
        .collect()
}

/// Które z podanych katalogów są jeszcze potrzebne trwającemu skanowi (nie wolno ich ruszać). Tylko pamięć, bez dysku.
#[tauri::command]
pub fn diskops_blocked(paths: Vec<String>) -> Vec<String> {
    let ps: Vec<std::path::PathBuf> = paths.iter().map(std::path::PathBuf::from).collect();
    PENDING.blocking(&ps).into_iter().map(|p| p.display().to_string()).collect()
}

/// Które z podanych katalogów już nie istnieją (np. po przeniesieniu).
#[tauri::command]
pub async fn diskops_gone(paths: Vec<String>) -> Vec<String> {
    tauri::async_runtime::spawn_blocking(move || paths.into_iter().filter(|p| !Path::new(p).is_dir()).collect()).await.unwrap_or_default()
}

/// Operacja nie może ruszać katalogów, których skan jeszcze potrzebuje: ani źródeł, ani miejsca docelowego.
fn check_pending(ops: &[Op], options: &Options) -> Result<(), String> {
    let mut ps: Vec<std::path::PathBuf> = ops.iter().map(|o| std::path::PathBuf::from(&o.source)).collect();
    ps.extend(options.dest_dir.iter().map(std::path::PathBuf::from));
    match PENDING.blocking(&ps).first() {
        Some(p) => Err(format!("Skan jeszcze porównuje katalog „{}”. Poczekaj, aż skan sprawdzi tę grupę (zniknie oznaczenie „czeka na skan”), albo zakończ skan.", p.display())),
        None => Ok(()),
    }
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
pub(crate) mod sys {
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
    /// Dysk talerzowy (system zgłasza czas przesuwania głowicy). Nieznany rodzaj, np. część przejściówek USB: false.
    pub fn spinning(root: &Path) -> bool {
        let disks = sysinfo::Disks::new_with_refreshed_list();
        disks.list().iter().any(|d| d.mount_point() == root && d.kind() == sysinfo::DiskKind::HDD)
    }
    pub fn space(root: &Path) -> Option<(u64, u64)> {
        Some((fs2::total_space(root).ok()?, fs2::available_space(root).ok()?))
    }
    /// Numer seryjny woluminu („1A2B-3C4D”), niezależny od litery dysku. Bez unsafe: odczyt z polecenia systemowego `vol`
    /// (szukamy wzorca XXXX-XXXX, więc język systemu nie ma znaczenia). Brak numeru (np. niektóre dyski sieciowe) to None.
    #[cfg(windows)]
    pub fn serial(root: &str) -> Option<String> {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("cmd").args(["/C", "vol", root.trim_end_matches(['\\', '/'])]).creation_flags(0x0800_0000).output().ok()?;
        let t = String::from_utf8_lossy(&out.stdout).to_string();
        t.split_whitespace().find(|w| w.len() == 9 && w.as_bytes()[4] == b'-' && w.chars().enumerate().all(|(i, c)| i == 4 || c.is_ascii_hexdigit())).map(|w| w.to_uppercase())
    }
    #[cfg(not(windows))]
    pub fn serial(_root: &str) -> Option<String> {
        None
    }
    /// Etykieta i system plików dysku o danym korzeniu.
    pub fn label_fs(root: &Path) -> (String, String) {
        let disks = sysinfo::Disks::new_with_refreshed_list();
        let want = root.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
        disks.list().iter().find(|d| d.mount_point().to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase() == want).map(|d| (d.name().to_string_lossy().to_string(), d.file_system().to_string_lossy().to_string())).unwrap_or_default()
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
    /// Trwały dziennik przenoszenia (None w trybie próbnym i przy samym sprawdzaniu planu).
    progress: Option<Journal>,
    resume: std::collections::HashMap<usize, OpRec>,
}

impl Env for AppEnv {
    fn resume_op(&self, i: usize, src: &str) -> Option<OpRec> {
        self.resume.get(&i).filter(|r| r.src == src || r.src.is_empty()).cloned().map(|mut r| {
            r.src = src.to_string();
            r
        })
    }
    fn checkpoint(&self, rec: serde_json::Value) {
        if let Some(j) = &self.progress {
            j.append(&rec);
        }
    }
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
    /// Strażnik ostatniej kopii: przed „do Kosza” i „usuń trwale” każdy plik musi mieć sprawdzony pełnym SHA-256 odpowiednik
    /// w katalogu, który zostaje, albo kopię znaną Księdze dysków na podłączonym dysku. Inaczej operacja nie rusza.
    fn guard_ops(&self, ops: &[Op]) -> Vec<Check> {
        crate::book::guard_porzadki(&self.app, ops)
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

/// Wszystkie dzienniki przenoszenia (od najstarszego): z nich wiadomo, skąd i dokąd przeniesiono katalogi z kwarantanny.
fn read_journals(app: &AppHandle) -> Vec<String> {
    let Ok(dir) = app.path().app_data_dir().map(|d| d.join("dziennik")) else { return vec![] };
    let mut files: Vec<_> = fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().map_or(false, |x| x == "jsonl") && p.file_name().map_or(false, |n| n.to_string_lossy().starts_with("duplikaty-"))).collect()).unwrap_or_default();
    files.sort();
    files.iter().flat_map(|f| fs::read_to_string(f).unwrap_or_default().lines().map(String::from).collect::<Vec<_>>()).collect()
}

/// Foldery kwarantanny „_FIBO_do_usuniecia” na wszystkich dyskach i w podanych dodatkowo miejscach.
#[tauri::command]
pub async fn diskops_quarantine_list(app: AppHandle, roots: Vec<String>) -> Vec<core::QEntry> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut r: Vec<std::path::PathBuf> = sys::letters().into_iter().map(Into::into).collect();
        r.extend(roots.into_iter().map(Into::into));
        core::quarantine_list(&r, &read_journals(&app))
    })
    .await
    .unwrap_or_default()
}

/// Opróżnia wskazane katalogi kwarantanny, ale tylko po porównaniu SHA-256 z kopią docelową z dziennika (patrz `core::quarantine_empty`).
#[tauri::command]
pub async fn diskops_quarantine_empty(app: AppHandle, paths: Vec<String>) -> Result<Vec<core::QResult>, String> {
    if RUNNING.load(Ordering::SeqCst) {
        return Err("Przenoszenie jeszcze trwa. Opróżnij kwarantannę po jego zakończeniu.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let journal = read_journals(&app);
        let (file, _) = journal_file(&app)?;
        let f = Mutex::new(file);
        let log = |l: &str| {
            if let Ok(mut f) = f.lock() {
                let _ = writeln!(f, "{l}");
            }
        };
        Ok::<_, String>(core::quarantine_empty(&paths, &journal, &Ctl::default(), &log))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Zapisuje raport tekstowy obok dzienników i zwraca ścieżkę pliku.
#[tauri::command]
pub fn diskops_report_save(app: AppHandle, text: String) -> Result<String, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("dziennik");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let t = core::now();
    let (y, m, d) = crate::civil_from_days(t / 86400);
    let (hh, mm, ss) = (t % 86400 / 3600, t % 3600 / 60, t % 60);
    let path = dir.join(format!("raport-{y:04}-{m:02}-{d:02}-{hh:02}{mm:02}{ss:02}.txt"));
    fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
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
    check_pending(&ops, &options)?;
    let (journal, _) = journal_file(&app)?;
    let env = AppEnv { app, journal: Mutex::new(journal), progress: None, resume: Default::default() };
    let (checks, space, need) = core::preflight(&env, &ops, &options);
    Ok(PlanReport {
        checks,
        space,
        need,
        source_kind: ops.first().map(|o| env.drive_kind(Path::new(&o.source))),
        dest_kind: options.dest_dir.as_ref().map(|d| env.drive_kind(Path::new(d))),
    })
}

/// Katalog trwałego stanu Porządków (sesja, pamięć sum, dziennik przenoszenia).
fn open_store(app: &AppHandle) -> Result<Store, String> {
    Ok(Store::new(app.path().app_data_dir().map_err(|e| e.to_string())?.join("porzadki")))
}

/// Uruchamia operacje w tle. Postęp: zdarzenie `diskops-progress`, koniec: `diskops-done` (raport albo błąd).
/// Pełne uruchomienie (nie próbne) zapisuje zlecenie na dysk, więc po wyłączeniu programu można je wznowić.
#[tauri::command]
pub fn diskops_start(app: AppHandle, ops: Vec<Op>, options: Options) -> Result<String, String> {
    check_pending(&ops, &options)?;
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err("Inna operacja na dysku jeszcze trwa".into());
    }
    if !options.dry_run {
        let saved = open_store(&app).and_then(|st| {
            st.clear_progress();
            st.update(|s| s.run = Some(RunSpec { ops: ops.clone(), options: options.clone(), started: core::now() })).map_err(|e| e.to_string())
        });
        if let Err(e) = saved {
            RUNNING.store(false, Ordering::SeqCst);
            return Err(format!("Nie mogę zapisać stanu pracy na dysku: {e}"));
        }
    }
    spawn_run(app, ops, options, Default::default(), true)
}

fn spawn_run(app: AppHandle, ops: Vec<Op>, options: Options, resume: std::collections::HashMap<usize, OpRec>, fresh: bool) -> Result<String, String> {
    let (journal, path) = match journal_file(&app) {
        Ok(j) => j,
        Err(e) => {
            RUNNING.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    let progress = if options.dry_run { None } else { open_store(&app).ok().and_then(|st| Journal::open(&st.progress_path(), fresh).ok()) };
    let c = ctl();
    c.set(0);
    snap(|s| { s.op_event = None; s.op_done = None; });
    let dry = options.dry_run;
    let env = AppEnv { app: app.clone(), journal: Mutex::new(journal), progress, resume };
    std::thread::spawn(move || {
        let _guard = jobs::Guard::new("diskops");
        let res: Result<Report, String> = core::run(&env, &c, &ops, &options);
        if !dry {
            if let Ok(st) = open_store(&app) {
                match &res {
                    // Dysk zniknął: stan i częściowe kopie zostają do wznowienia.
                    Ok(r) if r.resumable => {}
                    // Koniec pracy (także przerwanie przez użytkownika, które sprząta niepełne kopie): nic do wznawiania.
                    Ok(r) if !r.aborted => st.clear(),
                    // Wznowienie nie przeszło kontroli (np. brak folderu): stan zostaje, nic nie jest kasowane.
                    Err(_) if !fresh => {}
                    _ => {
                        st.clear_progress();
                        let _ = st.update(|s| s.run = None);
                    }
                }
            }
        }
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
pub fn diskops_scan(app: AppHandle, roots: Vec<String>, keep: Option<Vec<core::ScanGroup>>) -> Result<(), String> {
    if roots.is_empty() {
        return Err("Wskaż dysk lub folder do przeszukania".into());
    }
    if SCANNING.swap(true, Ordering::SeqCst) {
        return Err("Poprzednie szukanie jeszcze trwa".into());
    }
    let c = SCAN_CTL.get_or_init(|| Arc::new(Ctl::default())).clone();
    c.set(0);
    snap(|s| { s.scan_event = None; s.scan_done = None; s.scan_groups.clear(); s.scan_prelim.clear(); });
    PENDING.clear();
    let st = open_store(&app).ok();
    if let Some(st) = &st {
        // Nowy skan zastępuje poprzednią sesję. Sumy plików zostają, więc wznowiony lub powtórzony skan nie czyta drugi raz niezmienionych plików.
        st.clear();
        let _ = st.update(|s| s.roots = roots.clone());
    }
    std::thread::spawn(move || {
        let paths: Vec<std::path::PathBuf> = roots.iter().map(std::path::PathBuf::from).collect();
        let cache = st.as_ref().map(|s| s.open_cache());
        let res = core::scan_duplicates_feed(&paths, &c, &|e| {
            snap(|s| s.scan_event = Some(e.clone()));
            let _ = app.emit("diskops-scan-progress", e);
        }, cache.as_ref(), &|f| {
            snap(|s| match f.kind.as_str() {
                "prelim" => s.scan_prelim = f.groups.clone(),
                "resolved" => {
                    s.scan_prelim.retain(|g| g.id != f.id);
                    s.scan_groups.extend(f.groups.iter().cloned());
                }
                "drop" => s.scan_groups.retain(|g| !f.ids.contains(&g.id)),
                _ => {}
            });
            let _ = app.emit("diskops-scan-feed", f);
        }, &PENDING);
        PENDING.clear();
        if let Some(cache) = &cache {
            cache.flush();
        }
        // Katalogi przeniesione lub usunięte w trakcie skanu nie wracają do wyniku (o ile dyski skanu nadal są podłączone).
        let res = match res {
            Ok(g) if roots.iter().all(|r| Path::new(r).is_dir()) => Ok(prune_gone(g)),
            r => r,
        };
        // Przeskanowanie tylko zmienionych katalogów: dołączamy grupy, których to nie dotyczyło.
        let res = match (res, keep) {
            (Ok(mut g), Some(mut k)) => {
                k.append(&mut g);
                k.sort_by(|a, b| (b.bytes * (b.members.len() as u64 - 1)).cmp(&(a.bytes * (a.members.len() as u64 - 1))));
                Ok(k)
            }
            (r, _) => r,
        };
        if let Some(st) = &st {
            match &res {
                Ok(g) => { let _ = st.update(|s| { s.scan_done = true; s.groups = g.clone(); }); }
                // Przerwane przyciskiem: użytkownik zrezygnował, nie proponujemy wznowienia (sumy zostają w pamięci).
                Err(e) if e == "przerwano" => st.clear(),
                // Błąd (np. dysk zniknął): sesja zostaje, można wznowić.
                Err(_) => {}
            }
        }
        snap(|s| { s.scan_done = Some(res.clone()); s.scan_groups.clear(); s.scan_prelim.clear(); });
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

/// „pause” albo „resume” dla skanu (przerwanie: `diskops_scan_cancel`).
#[tauri::command]
pub fn diskops_scan_control(cmd: String) -> Result<(), String> {
    let Some(c) = SCAN_CTL.get() else { return Ok(()) };
    match cmd.as_str() {
        "pause" if SCANNING.load(Ordering::SeqCst) => c.set(1),
        "resume" => c.set(0),
        _ => {}
    }
    Ok(())
}

/* ===== Zapis stanu na dysk i wznowienie po wyłączeniu programu ===== */

/// Interfejs zapisuje swoje wybory (zaznaczenia, kopie, które zostają, miejsce docelowe). Dla programu to nieprzezroczysty JSON.
#[tauri::command]
pub fn diskops_session_save(app: AppHandle, ui: serde_json::Value) -> Result<(), String> {
    let st = open_store(&app)?;
    if st.load().is_none() {
        return Ok(()); // nie ma sesji (np. skan został odrzucony): nie zakładamy jej od nowa samym zaznaczeniem
    }
    st.update(|s| s.ui = ui).map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub saved_at: i64,
    /// scan (skan niedokończony), select (skan gotowy, wybory zapisane), run (przenoszenie w toku)
    pub stage: String,
    pub roots: Vec<String>,
    pub groups: usize,
    pub ops_total: usize,
    pub ops_done: usize,
    pub bytes_done: u64,
    /// Dyski i foldery, których teraz nie ma (np. odłączony dysk). Stan jest wtedy zachowany, a „Wznów” czeka na ich podłączenie.
    pub missing: Vec<String>,
}

fn missing_of(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let root = core::volume_root(Path::new(&p));
        let probe = if root.as_os_str().is_empty() { Path::new(&p).to_path_buf() } else { root };
        if !probe.exists() {
            let name = probe.display().to_string();
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Czy jest niedokończona praca do wznowienia (sprawdzenie szybkie, bez czytania plików).
#[tauri::command]
pub fn diskops_session_info(app: AppHandle) -> Option<SessionInfo> {
    if RUNNING.load(Ordering::SeqCst) || SCANNING.load(Ordering::SeqCst) {
        return None; // praca trwa w tym uruchomieniu programu: nic do wznawiania
    }
    let st = open_store(&app).ok()?;
    let s = st.load()?;
    let recs = store::replay(&st.records());
    let (stage, paths): (&str, Vec<String>) = match &s.run {
        Some(r) => {
            // Zrobione operacje nie potrzebują już swoich źródeł, więc ich dysk nie blokuje wznowienia.
            let done = |i: usize| recs.get(&i).map_or(false, |x| x.done.is_some());
            let mut v: Vec<String> = r.ops.iter().enumerate().filter(|(i, _)| !done(*i)).flat_map(|(_, o)| [o.source.clone(), o.keeper.clone()]).collect();
            v.extend(r.options.dest_dir.clone());
            ("run", v)
        }
        None if s.scan_done => ("select", s.roots.clone()),
        None => ("scan", s.roots.clone()),
    };
    if stage == "scan" && s.roots.is_empty() {
        return None;
    }
    let (ops_total, ops_done, bytes_done) = match &s.run {
        Some(r) => (r.ops.len(), recs.values().filter(|x| x.done.as_ref().map_or(false, |d| d.status == "done")).count(), recs.values().flat_map(|x| x.done.iter()).map(|d| d.bytes).sum()),
        None => (0, 0, 0),
    };
    Some(SessionInfo { saved_at: s.saved_at, stage: stage.into(), groups: s.groups.len(), roots: s.roots, ops_total, ops_done, bytes_done, missing: missing_of(paths) })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resumed {
    /// scan, select, run
    pub kind: String,
    pub roots: Vec<String>,
    pub groups: Vec<core::ScanGroup>,
    pub ui: serde_json::Value,
    /// Katalogi z wyniku skanu, które zniknęły albo zmieniły się od zapisu (do pominięcia i ponownego przeskanowania).
    pub changed: Vec<Changed>,
    pub journal: String,
}

/// Wznawia zapisaną pracę. Gdy dysku brakuje, zwraca błąd i niczego nie kasuje.
#[tauri::command]
pub fn diskops_session_resume(app: AppHandle) -> Result<Resumed, String> {
    let info = diskops_session_info(app.clone()).ok_or("Nie ma zapisanej pracy do wznowienia")?;
    if !info.missing.is_empty() {
        return Err(format!("Niedostępne: {}. Podłącz dysk i spróbuj ponownie, zapisany stan jest zachowany.", info.missing.join(", ")));
    }
    let st = open_store(&app)?;
    let s = st.load().ok_or("Zapisany stan jest nieczytelny")?;
    let mut out = Resumed { kind: info.stage.clone(), roots: s.roots.clone(), groups: vec![], ui: s.ui.clone(), changed: vec![], journal: String::new() };
    match info.stage.as_str() {
        "scan" => diskops_scan(app, s.roots.clone(), None)?,
        "select" => {
            let cache = st.open_cache();
            out.changed = core::revalidate(&s.groups, &cache);
            out.groups = s.groups.clone();
        }
        _ => {
            out.groups = s.groups.clone();
            let run = s.run.clone().ok_or("Brak zapisanego zlecenia")?;
            if RUNNING.swap(true, Ordering::SeqCst) {
                return Err("Inna operacja na dysku jeszcze trwa".into());
            }
            let recs = store::replay(&st.records());
            out.journal = spawn_run(app, run.ops, run.options, recs, false)?;
        }
    }
    Ok(out)
}

/// Odrzuca zapisaną pracę (sumy plików zostają: to tylko odczyty). Nie rusza żadnych plików użytkownika; niepełne kopie w miejscu docelowym
/// po przerwanym przenoszeniu zostają na dysku i trzeba je usunąć ręcznie, jeśli praca nie ma być wznowiona.
#[tauri::command]
pub fn diskops_session_discard(app: AppHandle) -> Result<(), String> {
    if RUNNING.load(Ordering::SeqCst) || SCANNING.load(Ordering::SeqCst) {
        return Err("Praca jeszcze trwa".into());
    }
    open_store(&app)?.clear();
    Ok(())
}
