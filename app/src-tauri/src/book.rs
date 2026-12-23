//! Księga dysków i Mapa kopii: polecenia dla interfejsu nad rdzeniem z `book_core`.
//! Tylko odczyt plików na dyskach (zapisujemy wyłącznie własną bazę księgi w danych programu), nic nie idzie do internetu.
//! Stan skanu zostaje w programie, więc po zmianie zakładki widok odtwarza się z `book_state`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::book_core::{self as core, Book, BookEvent, DiskRow, GuardReport, MapSummary, ScanOpts, ScanSummary, SingleRow, Volume, Vols};
use crate::diskops::sys;
use crate::diskops_core::{Check, Ctl, DriveKind, Op};

static CTL: OnceLock<Arc<Ctl>> = OnceLock::new();
static SCANNING: AtomicBool = AtomicBool::new(false);
static LAST: Mutex<Last> = Mutex::new(Last { event: None, done: None, note: None });

struct Last {
    event: Option<BookEvent>,
    /// Wynik skanu, którego interfejs jeszcze nie odebrał.
    done: Option<Result<ScanSummary, String>>,
    /// Komunikat z otwarcia księgi (np. „była uszkodzona, przywrócono kopię”), pokazywany raz.
    note: Option<String>,
}

fn last<R>(f: impl FnOnce(&mut Last) -> R) -> R {
    f(&mut LAST.lock().unwrap_or_else(|e| e.into_inner()))
}

fn ctl() -> Arc<Ctl> {
    CTL.get_or_init(|| Arc::new(Ctl::default())).clone()
}

/// Księga zostaje otwarta raz (z ochroną przed uszkodzeniem); komunikat o naprawie czeka na interfejs.
pub(crate) fn book(app: &AppHandle) -> Result<Book, String> {
    static OPENED: OnceLock<PathBuf> = OnceLock::new();
    let path = app.path().app_data_dir().map_err(|e| e.to_string())?.join("ksiega").join("ksiega.db");
    if OPENED.get().is_none() {
        let (b, note) = Book::open_safe(&path)?;
        let _ = OPENED.set(path);
        if note.is_some() {
            last(|l| l.note = note);
        }
        return Ok(b);
    }
    Book::open(&path)
}

/* ===== System dysków ===== */

/// Dyski Windows: litera, numer seryjny woluminu (nie zmienia się z literą), udziały sieciowe po nazwie. Wyniki trzymamy kilkanaście sekund.
pub struct SysVols {
    known: Vec<(String, PathBuf)>,
}

impl SysVols {
    /// `known`: dyski z księgi (identyfikator i ostatnia ścieżka), żeby rozpoznać udziały sieciowe bez litery.
    pub fn new(known: Vec<(String, PathBuf)>) -> SysVols {
        SysVols { known }
    }
}

fn cache() -> &'static Mutex<HashMap<String, (Instant, Option<Volume>)>> {
    static C: OnceLock<Mutex<HashMap<String, (Instant, Option<Volume>)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn volume_for_root(root: &str) -> Option<Volume> {
    {
        let c = cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((t, v)) = c.get(root) {
            if t.elapsed().as_secs() < 15 {
                return v.clone();
            }
        }
    }
    let p = Path::new(root);
    let v = if p.exists() {
        let (label, fs) = sys::label_fs(p);
        let total = sys::space(p).map_or(0, |x| x.0);
        let id = match sys::serial(root) {
            Some(s) => format!("ser:{s}"),
            None => format!("lab:{}|{}", label.to_lowercase(), total),
        };
        Some(Volume { id, label, fs, total, mount: p.to_path_buf() })
    } else {
        None
    };
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(root.to_string(), (Instant::now(), v.clone()));
    v
}

/// Korzeń udziału sieciowego `\\serwer\udział` dla ścieżki UNC.
fn unc_root(p: &str) -> Option<String> {
    let t = p.strip_prefix("\\\\")?;
    if t.starts_with('?') {
        return None;
    }
    let mut it = t.split(['\\', '/']).filter(|s| !s.is_empty());
    Some(format!("\\\\{}\\{}", it.next()?, it.next()?))
}

impl Vols for SysVols {
    fn volume_of(&self, p: &Path) -> Option<Volume> {
        let s = p.to_string_lossy().to_string();
        if let Some(r) = unc_root(&s) {
            return Some(Volume { id: format!("unc:{}", r.to_lowercase()), label: r.clone(), fs: String::new(), total: 0, mount: PathBuf::from(r) });
        }
        if cfg!(windows) {
            let b = s.as_bytes();
            if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
                return volume_for_root(&format!("{}:\\", (b[0] as char).to_ascii_uppercase()));
            }
            return None;
        }
        // Poza Windows (rozwój): najdłuższy punkt montowania z listy dysków.
        let disks = sysinfo::Disks::new_with_refreshed_list();
        disks.list().iter().filter(|d| p.starts_with(d.mount_point())).max_by_key(|d| d.mount_point().as_os_str().len()).map(|d| {
            let total = d.total_space();
            let label = d.name().to_string_lossy().to_string();
            Volume { id: format!("lab:{}|{}", label.to_lowercase(), total), label, fs: d.file_system().to_string_lossy().to_string(), total, mount: d.mount_point().to_path_buf() }
        })
    }

    fn mounts(&self) -> Vec<Volume> {
        let mut v: Vec<Volume> = sys::letters().iter().filter_map(|r| volume_for_root(r)).collect();
        // Udziały sieciowe znane z księgi, które odpowiadają teraz.
        for (id, mount) in &self.known {
            if id.starts_with("unc:") && mount.exists() && !v.iter().any(|x| &x.id == id) {
                v.push(Volume { id: id.clone(), label: mount.display().to_string(), fs: String::new(), total: 0, mount: mount.clone() });
            }
        }
        v
    }

    fn cloud_only(&self, md: &std::fs::Metadata) -> bool {
        crate::geo::cloud_only(md)
    }

    fn parallelism(&self, v: &Volume) -> usize {
        // Dysk sieciowy i zewnętrzny: mało wątków (dysk talerzowy i łącze nie lubią rozrzuconych odczytów); wewnętrzny: więcej.
        let kind = if v.id.starts_with("unc:") { DriveKind::Network } else { sys::kind(&v.mount) };
        match kind {
            DriveKind::Fixed => 4,
            _ => 2,
        }
    }

    fn full_reads(&self, v: &Volume) -> usize {
        if sys::spinning(&v.mount) {
            1
        } else {
            self.parallelism(v)
        }
    }
}

pub(crate) fn vols_for(book: &Book) -> SysVols {
    SysVols::new(book.disk_mounts().unwrap_or_default())
}

/* ===== Odcisk podobieństwa zdjęcia ===== */

/// Hash różnicowy (dHash) zdjęcia 9×8 jak w `perceptual_hash` w main.rs, ale liczony wprost z pliku: JPEG dekodowany od razu w małej skali,
/// inne formaty tylko do rozsądnego rozmiaru (żeby jeden wielki plik nie zatrzymał skanu).
fn dhash_file(path: &Path) -> Option<u64> {
    use image::imageops::FilterType;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let img = if ext == "jpg" || ext == "jpeg" || ext == "jpe" {
        crate::decode_jpeg_for_thumb(path, 64)?
    } else if matches!(ext.as_str(), "png" | "webp" | "bmp" | "gif" | "tif" | "tiff") && std::fs::metadata(path).map_or(false, |m| m.len() < 25_000_000) {
        image::open(path).ok()?
    } else {
        return None;
    };
    let g = img.resize_exact(9, 8, FilterType::Triangle).to_luma8();
    let mut h = 0u64;
    for y in 0..8u32 {
        for x in 0..8u32 {
            if g.get_pixel(x, y)[0] > g.get_pixel(x + 1, y)[0] {
                h |= 1 << (y * 8 + x);
            }
        }
    }
    Some(h)
}

/* ===== Polecenia ===== */

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BookState {
    pub scanning: bool,
    pub paused: bool,
    pub event: Option<BookEvent>,
    pub done: Option<Result<ScanSummary, String>>,
    /// Komunikat o naprawie księgi (pokazywany raz).
    pub note: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DiskView {
    #[serde(flatten)]
    pub row: DiskRow,
    /// Dysk jest teraz podłączony.
    pub online: bool,
    /// Litera lub ścieżka, pod którą jest teraz (gdy podłączony).
    pub now_at: Option<String>,
}

#[tauri::command]
pub fn book_state() -> BookState {
    let scanning = SCANNING.load(Ordering::SeqCst);
    last(|l| BookState { scanning, paused: scanning && ctl().get() == 1, event: l.event.clone(), done: l.done.clone(), note: l.note.take() })
}

#[tauri::command]
pub fn book_ack() {
    last(|l| l.done = None);
}

#[tauri::command]
pub async fn book_disks(app: AppHandle) -> Result<Vec<DiskView>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let b = book(&app)?;
        let v = vols_for(&b);
        let mounts: HashMap<String, PathBuf> = v.mounts().into_iter().map(|m| (m.id, m.mount)).collect();
        Ok(b.disks()?.into_iter().map(|row| DiskView { online: mounts.contains_key(&row.id), now_at: mounts.get(&row.id).map(|m| m.display().to_string()), row }).collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Dyski podłączone teraz, także jeszcze nieznane księdze (do wyboru „skanuj ten dysk”).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Connected {
    pub id: String,
    pub root: String,
    pub label: String,
    pub total: u64,
    /// Nazwa w księdze, gdy dysk już w niej jest.
    pub known_as: Option<String>,
}

#[tauri::command]
pub async fn book_connected(app: AppHandle) -> Result<Vec<Connected>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let b = book(&app)?;
        let known: HashMap<String, String> = b.disks()?.into_iter().map(|d| (d.id, d.name)).collect();
        Ok(vols_for(&b).mounts().into_iter().map(|v| Connected { known_as: known.get(&v.id).cloned(), id: v.id, root: v.mount.display().to_string(), label: v.label, total: v.total }).collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn book_summary(app: AppHandle) -> Result<MapSummary, String> {
    tauri::async_runtime::spawn_blocking(move || book(&app)?.summary()).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn book_singles(app: AppHandle, disk: Option<String>, limit: Option<usize>, offset: Option<usize>) -> Result<Vec<SingleRow>, String> {
    tauri::async_runtime::spawn_blocking(move || book(&app)?.singles(disk.as_deref(), limit.unwrap_or(100).min(500), offset.unwrap_or(0))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn book_search(app: AppHandle, query: String, disk: Option<String>, kind: Option<u8>, from: Option<i64>, to: Option<i64>, limit: Option<usize>, offset: Option<usize>) -> Result<Vec<core::FoundRow>, String> {
    tauri::async_runtime::spawn_blocking(move || book(&app)?.search(&query, disk.as_deref(), kind.unwrap_or(0), from, to, limit.unwrap_or(100).min(500), offset.unwrap_or(0))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn book_copies(app: AppHandle, disk: String, rel: String) -> Result<Vec<core::CopyRow>, String> {
    tauri::async_runtime::spawn_blocking(move || book(&app)?.copies_of(&disk, &rel)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn book_rename(app: AppHandle, disk: String, name: String) -> Result<(), String> {
    book(&app)?.set_name(&disk, &name)
}

/// Usuwa dysk z księgi (tylko wpisy księgi). Pliki na dysku zostają nietknięte.
#[tauri::command]
pub async fn book_forget(app: AppHandle, disk: String) -> Result<(), String> {
    if SCANNING.load(Ordering::SeqCst) {
        return Err("Skan jeszcze trwa. Zapomnij dysk po jego zakończeniu.".into());
    }
    tauri::async_runtime::spawn_blocking(move || book(&app)?.forget(&disk)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn book_report(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let b = book(&app)?;
        let connected: HashSet<String> = vols_for(&b).mounts().into_iter().map(|v| v.id).collect();
        core::report_text(&b, &connected)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Skanuje wskazane dyski i foldery do księgi. Postęp: `book-progress`, koniec: `book-done` (podsumowanie albo błąd).
#[tauri::command]
pub fn book_scan(app: AppHandle, roots: Vec<String>, with_similar: Option<bool>) -> Result<(), String> {
    if roots.is_empty() {
        return Err("Wskaż dysk lub folder do spisania".into());
    }
    if SCANNING.swap(true, Ordering::SeqCst) {
        return Err("Poprzedni skan jeszcze trwa".into());
    }
    let b = match book(&app) {
        Ok(b) => b,
        Err(e) => {
            SCANNING.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    let c = ctl();
    c.set(0);
    last(|l| {
        l.event = None;
        l.done = None;
    });
    std::thread::spawn(move || {
        let vols = vols_for(&b);
        let paths: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
        let res = core::scan_roots(&b, &vols, &paths, &c, &ScanOpts { with_ph: with_similar.unwrap_or(false) }, &dhash_file, &|e| {
            last(|l| l.event = Some(e.clone()));
            let _ = app.emit("book-progress", e);
        });
        last(|l| {
            l.done = Some(res.clone());
            l.event = None;
        });
        SCANNING.store(false, Ordering::SeqCst);
        let _ = app.emit("book-done", &res);
    });
    Ok(())
}

#[tauri::command]
pub fn book_control(cmd: String) {
    let c = ctl();
    match cmd.as_str() {
        "pause" if SCANNING.load(Ordering::SeqCst) => c.set(1),
        "resume" => c.set(0),
        "cancel" => c.set(2),
        _ => {}
    }
}

/// Sprawdza, czy podane pliki mają jeszcze inną kopię (pełny SHA-256 na żywo). Nic nie zmienia. Dla widoków, które proponują usuwanie lub przenoszenie.
#[tauri::command]
pub async fn book_guard(app: AppHandle, paths: Vec<String>) -> Result<GuardReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let b = book(&app)?;
        let files: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        core::guard_files(&b, &vols_for(&b), &files, &files, &|_| None, &core::plain_hasher)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Strażnik dla Porządków: przed „do Kosza” i „usuń trwale” każdy plik katalogu ma mieć sprawdzony odpowiednik w katalogu, który zostaje,
/// albo inną kopię znaną księdze. Używa pamięci sum Porządków (te same pliki były właśnie liczone przy skanie).
pub fn guard_porzadki(app: &AppHandle, ops: &[Op]) -> Vec<Check> {
    use crate::diskops_core::{walk_files, Action};
    use crate::diskops_store::Store;
    let doomed_ops: Vec<&Op> = ops.iter().filter(|o| o.action != Action::Move).collect();
    if doomed_ops.is_empty() {
        return vec![];
    }
    let err = |t: &str, x: String| vec![Check { level: "err".into(), title: t.into(), text: x }];
    // Gdy księga nie działa, strażnik liczy tylko na katalogi, które zostają (pusta księga tymczasowa).
    let tmp;
    let b = match book(app) {
        Ok(b) => b,
        Err(_) => {
            tmp = std::env::temp_dir().join(format!("fibo-ksiega-pusta-{}.db", std::process::id()));
            match Book::open(&tmp) {
                Ok(b) => b,
                Err(e) => return err("Strażnik ostatniej kopii", format!("Księga dysków jest niedostępna ({e}), więc nie mogę potwierdzić kopii. Nic nie zostało usunięte.")),
            }
        }
    };
    let vols = vols_for(&b);
    let cache = app.path().app_data_dir().ok().map(|d| Store::new(d.join("porzadki")).open_cache());
    let hasher = |p: &Path| -> Result<String, String> {
        let md = std::fs::metadata(p).map_err(|e| e.to_string())?;
        let m = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        let key = p.to_string_lossy().to_string();
        if let Some(h) = cache.as_ref().and_then(|c| c.get(&key, md.len(), m)) {
            return Ok(h);
        }
        let h = core::plain_hasher(p)?;
        if let Some(c) = &cache {
            c.put(&key, md.len(), m, &h);
        }
        Ok(h)
    };
    let doomed: Vec<PathBuf> = ops.iter().map(|o| PathBuf::from(&o.source)).collect();
    let mut checks = Vec::new();
    for o in doomed_ops {
        let (src, keep) = (Path::new(&o.source), PathBuf::from(&o.keeper));
        let files: Vec<PathBuf> = match walk_files(src) {
            Ok(f) => f.into_iter().map(|e| src.join(e.rel)).collect(),
            Err(e) => return err("Strażnik ostatniej kopii", format!("Nie mogę przejrzeć „{}”: {e}", src.display())),
        };
        let counterpart = |p: &Path| p.strip_prefix(src).ok().map(|r| keep.join(r));
        match core::guard_files(&b, &vols, &files, &doomed, &counterpart, &hasher) {
            Ok(rep) if rep.blocked() => {
                let first = rep.items.first().map(|i| format!(" Pierwszy plik: {} ({}).", i.path, i.note)).unwrap_or_default();
                checks.extend(err("Strażnik ostatniej kopii", format!("W „{}” jest {} plików bez sprawdzonej kopii (ostatnich kopii: {}, nieznanych: {}, tylko na odłączonym dysku: {}). Nic nie zostało usunięte.{first}", src.display(), rep.last + rep.unknown + rep.offline, rep.last, rep.unknown, rep.offline)));
            }
            Ok(_) => {}
            Err(e) => checks.extend(err("Strażnik ostatniej kopii", format!("Nie mogę potwierdzić kopii dla „{}”: {e}. Nic nie zostało usunięte.", src.display()))),
        }
    }
    if let Some(c) = &cache {
        c.flush();
    }
    checks
}
