//! Rdzeń porządków na dysku: bezpieczne przenoszenie, przenoszenie do Kosza i usuwanie zduplikowanych katalogów.
//! Bez żadnych zależności od Tauri i bez sieci: czyta i zapisuje tylko wskazane ścieżki (dyski lokalne i udziały w sieci lokalnej).
//!
//! Zasady, na których opiera się cały moduł:
//! 1. Przeniesienie to kopia plik po pliku z sumą SHA-256 liczoną w trakcie czytania źródła. Potem plik docelowy jest czytany z powrotem
//!    i jego suma musi się zgadzać. Źródło jest ruszane dopiero po zweryfikowaniu wszystkich plików katalogu.
//! 2. Przed jakąkolwiek zmianą sprawdzane są wszystkie operacje naraz (ścieżki, blokady, miejsce). Jeden błąd zatrzymuje całość.
//! 3. Do Kosza i usunięcia trwałego dochodzi dopiero po ponownym porównaniu zawartości usuwanego katalogu z kopią, która zostaje.
//! 4. Zerwane połączenie (dysk sieciowy) nie kończy operacji: czekamy i ponawiamy, a plik przerwany w połowie jest kopiowany od nowa.
//! 5. Każdy krok trafia do dziennika (JSON w linii): skąd, dokąd, rozmiar, suma.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::diskops_store::{self as store, DoneRec, HashCache, OpRec};

pub const CHUNK: usize = 1 << 20;
pub const QUARANTINE: &str = "_FIBO_do_usuniecia";

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Move,
    Trash,
    Delete,
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum After {
    /// Do Kosza, a na dysku bez Kosza do folderu kwarantanny na tym samym dysku.
    Trash,
    Keep,
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Op {
    pub source: String,
    /// Katalog, który zostaje (kopia o tej samej zawartości).
    pub keeper: String,
    pub action: Action,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub dest_dir: Option<String>,
    pub after_move: After,
    pub dry_run: bool,
    /// Słowo potwierdzające trwałe usunięcie („USUŃ”).
    pub confirm: Option<String>,
}

/// Sterowanie z interfejsu: 0 pracuje, 1 pauza, 2 przerwanie.
#[derive(Default)]
pub struct Ctl(pub AtomicU8);

impl Ctl {
    pub fn set(&self, v: u8) {
        self.0.store(v, Ordering::SeqCst)
    }
    pub fn get(&self) -> u8 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    /// preflight, copy, verify, release, done, offline, paused
    pub phase: String,
    pub item: usize,
    pub items: usize,
    pub leaf: String,
    pub total_bytes: u64,
    pub copied: u64,
    pub verified: u64,
    pub freed: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub rate: f64,
    pub message: String,
}

pub trait Env {
    fn emit(&self, e: &Event);
    fn log(&self, line: &str);
    fn is_locked(&self, p: &Path) -> bool;
    fn drive_kind(&self, p: &Path) -> DriveKind;
    fn free_space(&self, p: &Path) -> Option<u64>;
    /// Przeniesienie do Kosza systemu.
    fn trash(&self, p: &Path) -> Result<(), String>;
    /// Ile razy ponawiać po błędzie wejścia/wyjścia i jak długo czekać między próbami.
    fn retries(&self) -> (u32, Duration) {
        (120, Duration::from_secs(5))
    }
    /// Wznowienie: co dziennik wie o operacji o tym numerze (None: zaczynamy od zera).
    fn resume_op(&self, _i: usize, _src: &str) -> Option<OpRec> {
        None
    }
    /// Trwały zapis kroku (plan, plik skopiowany i zweryfikowany, wynik operacji).
    fn checkpoint(&self, _rec: serde_json::Value) {}
    /// Wołane po porównaniu z kopią, tuż przed ponownym sprawdzeniem źródła i usunięciem (w testach zmienia źródło w tym oknie).
    fn after_compare(&self, _src: &Path) {}
    /// Strażnik ostatniej kopii (Księga dysków): sprawdzenia wykonywane tuż przed prawdziwym startem, nie przy samym planie, bo czytają pliki.
    fn guard_ops(&self, _ops: &[Op]) -> Vec<Check> {
        Vec::new()
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Zawartość katalogu: pliki, puste i niepuste podkatalogi oraz liczba elementów, których nie umiemy bezpiecznie skopiować (dowiązania, urządzenia).
pub struct Tree {
    pub files: Vec<FileEntry>,
    pub dirs: Vec<PathBuf>,
    pub odd: Vec<PathBuf>,
}

pub fn walk_tree(dir: &Path) -> io::Result<Tree> {
    let mut t = Tree { files: Vec::new(), dirs: Vec::new(), odd: Vec::new() };
    for e in walkdir::WalkDir::new(dir).follow_links(false).sort_by_file_name() {
        let e = e.map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let rel = e.path().strip_prefix(dir).unwrap_or(e.path()).to_path_buf();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let ft = e.file_type();
        if ft.is_dir() {
            t.dirs.push(rel);
        } else if ft.is_file() {
            let md = e.metadata().map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
            let modified = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            t.files.push(FileEntry { rel, size: md.len(), modified });
        } else {
            t.odd.push(rel);
        }
    }
    Ok(t)
}

pub struct FileEntry {
    pub rel: PathBuf,
    pub size: u64,
    pub modified: i64,
}

/// Wszystkie pliki katalogu (rekurencyjnie), posortowane po ścieżce względnej. Dowiązania symboliczne nie są śledzone.
pub fn walk_files(dir: &Path) -> io::Result<Vec<FileEntry>> {
    let mut out = Vec::new();
    for e in walkdir::WalkDir::new(dir).follow_links(false).sort_by_file_name() {
        let e = e.map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        if e.file_type().is_file() {
            let md = e.metadata().map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
            let modified = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            out.push(FileEntry { rel: e.path().strip_prefix(dir).unwrap_or(e.path()).to_path_buf(), size: md.len(), modified });
        }
    }
    Ok(out)
}

pub fn hash_file(p: &Path, ctl: &Ctl, mut progress: impl FnMut(u64)) -> Result<String, String> {
    let mut f = File::open(p).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        gate(ctl)?;
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        progress(n as u64);
    }
    Ok(hex(&h.finalize()))
}

/// Pauza i przerwanie: czeka, gdy wstrzymano, i zwraca błąd „przerwano”, gdy użytkownik przerwał.
fn gate(ctl: &Ctl) -> Result<(), String> {
    loop {
        match ctl.get() {
            2 => return Err("przerwano".into()),
            1 => std::thread::sleep(Duration::from_millis(150)),
            _ => return Ok(()),
        }
    }
}

/// Podpis całego drzewa: ścieżki względne, rozmiary i sumy plików. Dwa katalogi mają ten sam podpis tylko wtedy, gdy są identyczne.
pub fn tree_hash(dir: &Path, ctl: &Ctl, progress: impl FnMut(u64)) -> Result<String, String> {
    tree_hash_with(dir, ctl, progress, None)
}

/// To samo, ale sumy plików, które nie zmieniły rozmiaru ani czasu od ostatniego odczytu, bierze z pamięci (tylko skan: porównania przed usunięciem zawsze czytają pliki).
pub fn tree_hash_with(dir: &Path, ctl: &Ctl, mut progress: impl FnMut(u64), cache: Option<&HashCache>) -> Result<String, String> {
    let tree = walk_tree(dir).map_err(|e| e.to_string())?;
    if !tree.odd.is_empty() {
        return Err(format!("katalog zawiera dowiązania lub elementy specjalne: {}", tree.odd[0].display()));
    }
    let files = tree.files;
    let mut h = Sha256::new();
    for d in &tree.dirs {
        h.update(b"D\0");
        h.update(d.to_string_lossy().replace('\\', "/").as_bytes());
        h.update([b'\n']);
    }
    for f in &files {
        let path = dir.join(&f.rel);
        let key = path.display().to_string();
        let cached = cache.and_then(|c| c.get(&key, f.size, f.modified));
        let sum = match cached {
            Some(s) => {
                gate(ctl)?;
                progress(f.size);
                s
            }
            None => {
                let s = hash_file(&path, ctl, &mut progress)?;
                // Zapamiętujemy tylko, gdy plik nie zmienił się w trakcie czytania.
                if let (Some(c), Ok(md)) = (cache, fs::metadata(&path)) {
                    let mt = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                    if md.len() == f.size && mt == f.modified {
                        c.put(&key, f.size, f.modified, &s);
                    }
                }
                s
            }
        };
        h.update(f.rel.to_string_lossy().replace('\\', "/").as_bytes());
        h.update([0]);
        h.update(f.size.to_le_bytes());
        h.update(sum.as_bytes());
        h.update([b'\n']);
    }
    Ok(hex(&h.finalize()))
}

/// Kopiuje plik z liczeniem sumy w trakcie czytania, zapisuje pod tymczasową nazwą, a po zakończeniu czyta kopię z powrotem i porównuje sumy.
/// Zwraca sumę SHA-256. `progress(bajty, weryfikacja)`.
pub fn copy_verified(src: &Path, dst: &Path, ctl: &Ctl, mut progress: impl FnMut(u64, bool)) -> Result<String, String> {
    let tmp = PathBuf::from(format!("{}.fibo-part", dst.display()));
    let before = fs::metadata(src).map(|m| (m.len(), m.modified().ok())).map_err(|e| format!("nie można odczytać pliku: {e}"))?;
    let result = (|| {
        let mut r = File::open(src).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&tmp);
        let mut w = fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; CHUNK];
        loop {
            gate(ctl)?;
            let n = r.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            w.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            progress(n as u64, false);
        }
        w.flush().map_err(|e| e.to_string())?;
        w.sync_all().map_err(|e| e.to_string())?;
        drop(w);
        // Oryginał nie mógł się zmienić w trakcie kopiowania, a rozmiar kopii musi się zgadzać (dysk wirtualny mógłby zgłosić inny).
        let after = fs::metadata(src).map(|m| (m.len(), m.modified().ok())).map_err(|e| e.to_string())?;
        if after != before {
            return Err("suma kontrolna nieaktualna: plik został zmieniony w trakcie kopiowania".into());
        }
        if fs::metadata(&tmp).map_err(|e| e.to_string())?.len() != before.0 {
            return Err("suma kontrolna: rozmiar kopii różni się od oryginału".into());
        }
        fs::rename(&tmp, dst).map_err(|e| e.to_string())?;
        let want = hex(&h.finalize());
        let got = hash_file(dst, ctl, |n| progress(n, true))?;
        if want != got {
            let _ = fs::remove_file(dst);
            return Err(format!("suma kontrolna kopii się nie zgadza: {}", dst.display()));
        }
        Ok(want)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn is_inside(child: &Path, parent: &Path) -> bool {
    let (c, p) = (norm(child), norm(parent));
    c.starts_with(&p)
}

/// Liczy sumy drzew tak, że każdy dysk (`lane`) czyta własny wątek: katalogi z dwóch dysków czytają się jednocześnie, a z jednego po kolei
/// (kilka długich odczytów naraz spowalnia dysk talerzowy). Wyniki w kolejności wejścia. `progress(numer katalogu, przeczytane bajty)`.
fn hash_trees(dirs: &[(PathBuf, &Path)], ctl: &Ctl, cache: Option<&HashCache>, mut progress: impl FnMut(usize, u64)) -> Vec<Result<String, String>> {
    let mut lanes: std::collections::BTreeMap<&Path, Vec<usize>> = Default::default();
    for (i, (lane, _)) in dirs.iter().enumerate() {
        lanes.entry(lane).or_default().push(i);
    }
    let mut out: Vec<Result<String, String>> = dirs.iter().map(|_| Err("nie policzono sumy".into())).collect();
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Result<u64, Result<String, String>>)>();
    std::thread::scope(|sc| {
        for mine in lanes.values() {
            let tx = tx.clone();
            sc.spawn(move || {
                for &i in mine {
                    let r = tree_hash_with(dirs[i].1, ctl, |n| drop(tx.send((i, Ok(n)))), cache);
                    let _ = tx.send((i, Err(r)));
                }
            });
        }
        drop(tx);
        for (i, m) in rx {
            match m {
                Ok(n) => progress(i, n),
                Err(r) => out[i] = r,
            }
        }
    });
    out
}

/// Ścieżka w postaci porównywalnej: istniejąca część jest kanonizowana (na Windows także rozwija skróty 8.3 i dodaje prefiks \\?\),
/// a część, która jeszcze nie istnieje (np. nowy folder docelowy), jest doklejana do kanonicznego najbliższego istniejącego rodzica.
/// Bez tego folder docelowy wewnątrz źródła nie byłby rozpoznany. Na Windows porównanie ignoruje wielkość liter.
fn norm(p: &Path) -> PathBuf {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    let mut base = loop {
        if let Ok(c) = fs::canonicalize(&cur) {
            break c;
        }
        match (cur.file_name().map(|n| n.to_owned()), cur.parent().map(|x| x.to_path_buf())) {
            (Some(n), Some(par)) => {
                tail.push(n);
                cur = par;
            }
            _ => break p.to_path_buf(),
        }
    };
    for t in tail.into_iter().rev() {
        base.push(t);
    }
    if cfg!(windows) {
        PathBuf::from(base.to_string_lossy().to_lowercase())
    } else {
        base
    }
}

/// Korzeń dysku lub udziału (np. „D:\” albo „\\NAS\Foto\”), na którym leży ścieżka.
pub fn volume_root(p: &Path) -> PathBuf {
    let mut root = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => root.push(c.as_os_str()),
            _ => break,
        }
    }
    root
}

fn unique_dir(base: &Path, leaf: &str) -> PathBuf {
    let first = base.join(leaf);
    if !first.exists() {
        return first;
    }
    (2..).map(|i| base.join(format!("{leaf} ({i})"))).find(|p| !p.exists()).unwrap()
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Check {
    pub level: String,
    pub title: String,
    pub text: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SpaceReport {
    pub need: u64,
    pub free: u64,
    pub margin: u64,
    /// ok, warn, err
    pub level: String,
}

/// Czy w miejscu docelowym starczy miejsca: potrzeba rozmiaru wszystkich katalogów plus rezerwa (5% lub co najmniej 10 GB).
pub fn check_space(need: u64, free: u64) -> SpaceReport {
    let margin = (need / 20).max(10_000_000_000);
    let level = if free < need {
        "err"
    } else if free - need < margin {
        "warn"
    } else {
        "ok"
    };
    SpaceReport { need, free, margin, level: level.into() }
}

pub fn dir_size(dir: &Path) -> io::Result<(u64, u64)> {
    let f = walk_files(dir)?;
    Ok((f.iter().map(|x| x.size).sum(), f.len() as u64))
}

/// Sprawdzenie wszystkich operacji przed startem. Nic nie zmienia na dysku (poza próbą zapisu małego pliku w miejscu docelowym).
pub fn preflight(env: &dyn Env, ops: &[Op], opt: &Options) -> (Vec<Check>, Option<SpaceReport>, u64) {
    let mut checks = Vec::new();
    let mut err = |t: &str, x: String| checks.push(Check { level: "err".into(), title: t.into(), text: x });
    let mut need = 0u64;
    let mut move_need = 0u64;
    let any_move = ops.iter().any(|o| o.action == Action::Move);
    // Ścieżki kanonizujemy raz (to zapytania do dysku, a niżej porównujemy każdą parę).
    let paths: Vec<(PathBuf, PathBuf)> = ops.iter().map(|o| (norm(Path::new(&o.source)), norm(Path::new(&o.keeper)))).collect();
    if ops.is_empty() {
        err("Pusta lista", "Nie wskazano żadnych katalogów.".into());
    }
    for (o, (ns, nk)) in ops.iter().zip(&paths) {
        let (s, k) = (Path::new(&o.source), Path::new(&o.keeper));
        if !s.is_dir() {
            err("Brak katalogu", format!("Katalog nie istnieje albo jest niedostępny: {}", s.display()));
            continue;
        }
        if !k.is_dir() {
            err("Brak kopii, która zostaje", format!("Nie ma katalogu, który miał zostać: {}", k.display()));
            continue;
        }
        if ns.starts_with(nk) || nk.starts_with(ns) {
            err("Zagnieżdżone katalogi", format!("„{}” i „{}” nie są osobnymi kopiami.", s.display(), k.display()));
        }
        if env.is_locked(s) {
            err("Folder chroniony", format!("Folder jest chroniony przed zmianami: {}", s.display()));
        }
        if o.action == Action::Trash && env.drive_kind(s) != DriveKind::Fixed {
            err("Brak Kosza", format!("Dysk {} nie ma Kosza Windows, więc „do Kosza” skasowałoby pliki od razu.", volume_root(s).display()));
        }
        if o.action == Action::Delete && !matches!(opt.confirm.as_deref().map(|c| c.trim().to_uppercase()).as_deref(), Some("USUŃ" | "USUN")) {
            err("Brak potwierdzenia", "Trwałe usunięcie wymaga wpisania słowa USUŃ.".into());
        }
        match walk_tree(s) {
            Ok(t) => {
                let sz: u64 = t.files.iter().map(|f| f.size).sum();
                need += sz;
                if o.action == Action::Move {
                    move_need += sz;
                }
                if let Some(x) = t.odd.first() {
                    err("Dowiązania w katalogu", format!("„{}” zawiera element, którego nie przenosimy bezpiecznie (dowiązanie lub plik specjalny): {}", s.display(), x.display()));
                }
            }
            Err(e) => err("Nie mogę odczytać", format!("{}: {e}", s.display())),
        }
        if o.action != Action::Move {
            if let Ok(t) = walk_tree(k) {
                if let Some(x) = t.odd.first() {
                    err("Dowiązania w katalogu", format!("Katalog, który zostaje, zawiera dowiązanie: {}", k.join(x).display()));
                }
            }
        }
    }
    // Żaden katalog nie może być jednocześnie usuwany i potrzebny jako kopia, która zostaje (także pośrednio), ani wystąpić dwa razy.
    for (i, a) in ops.iter().enumerate() {
        for (j, b) in ops.iter().enumerate() {
            let (sa, sb, kb) = (&paths[i].0, &paths[j].0, &paths[j].1);
            if sa.starts_with(kb) || kb.starts_with(sa) {
                err("Kopia, która zostaje, jest usuwana", format!("„{}” jest zaznaczony do zwolnienia, a „{}” ma zostać jako jego kopia.", a.source, b.keeper));
            }
            if i < j && (sa.starts_with(sb) || sb.starts_with(sa)) {
                err("Powtórzony katalog", format!("Katalog „{}” jest na liście więcej niż raz albo zawiera inny z listy.", a.source));
            }
        }
    }
    if let Some(d) = &opt.dest_dir {
        if any_move {
            let nd = norm(Path::new(d));
            for (o, (ns, _)) in ops.iter().zip(&paths) {
                if nd.starts_with(ns) {
                    err("Cel wewnątrz źródła", format!("Folder docelowy leży wewnątrz „{}”.", o.source));
                }
            }
        }
    }
    let mut space = None;
    if any_move {
        match &opt.dest_dir {
            None => err("Brak miejsca docelowego", "Wskaż folder, do którego przenieść katalogi.".into()),
            Some(d) => {
                let dest = Path::new(d);
                let probe = dest.ancestors().find(|a| a.is_dir()).map(|p| p.to_path_buf());
                match probe {
                    None => err("Miejsce docelowe niedostępne", format!("Nie znaleziono dysku dla {d}")),
                    Some(p) => {
                        let tmp = p.join(".fibo-test-zapisu");
                        match File::create(&tmp).and_then(|mut f| f.write_all(b"x")) {
                            Ok(()) => {
                                let _ = fs::remove_file(&tmp);
                            }
                            Err(e) => err("Brak prawa zapisu", format!("Nie mogę zapisać w {}: {e}", p.display())),
                        }
                        match env.free_space(&p) {
                            Some(free) => space = Some(check_space(move_need, free)),
                            None => err("Nieznane wolne miejsce", format!("Nie udało się odczytać wolnego miejsca na {}", p.display())),
                        }
                    }
                }
            }
        }
    }
    if let Some(sp) = &space {
        let (lvl, txt) = match sp.level.as_str() {
            "err" => ("err", format!("Potrzeba {} B, wolne tylko {} B.", sp.need, sp.free)),
            "warn" => ("warn", format!("Mieści się, ale zapas jest mniejszy niż rezerwa ({} B).", sp.margin)),
            _ => ("ok", format!("Potrzeba {} B, wolne {} B.", sp.need, sp.free)),
        };
        checks.push(Check { level: lvl.into(), title: "Miejsce w miejscu docelowym".into(), text: txt });
    }
    (checks, space, need)
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct OpResult {
    pub source: String,
    pub dest: Option<String>,
    /// done, skipped, failed
    pub status: String,
    pub bytes: u64,
    pub files: u64,
    pub message: String,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub results: Vec<OpResult>,
    pub aborted: bool,
    pub bytes_done: u64,
    pub freed: u64,
    pub dry_run: bool,
    /// Dysk zniknął w trakcie: częściowe kopie zostały, stan jest zapisany i pracę można wznowić.
    pub resumable: bool,
}

struct Progress<'a> {
    env: &'a dyn Env,
    ev: Event,
    last: Instant,
    start: Instant,
    last_bytes: u64,
}

impl Progress<'_> {
    fn push(&mut self, force: bool) {
        let el = self.last.elapsed();
        if !force && el < Duration::from_millis(200) {
            return;
        }
        let bytes = self.ev.copied + self.ev.verified;
        let secs = self.start.elapsed().as_secs_f64().max(0.001);
        // Prędkość kopiowania liczona od początku (zapisane bajty), wygładzona.
        self.ev.rate = if el.as_secs_f64() > 0.0 && self.last_bytes <= bytes { (self.ev.copied as f64) / secs } else { self.ev.rate };
        self.last = Instant::now();
        self.last_bytes = bytes;
        self.env.emit(&self.ev);
    }
}

fn jlog(env: &dyn Env, mut v: serde_json::Value) {
    v["t"] = now().into();
    env.log(&v.to_string());
}

/// Uruchamia operacje. Najpierw sprawdza wszystko (preflight); przy błędzie nie zmienia niczego.
pub fn run(env: &dyn Env, ctl: &Ctl, ops: &[Op], opt: &Options) -> Result<Report, String> {
    // Wznowienie: operacje zakończone przed wyłączeniem programu pomijamy (ich źródła już nie ma), niedokończone kontynuujemy.
    let recs: Vec<Option<OpRec>> = ops.iter().enumerate().map(|(i, o)| env.resume_op(i, &o.source).filter(|r| r.src == o.source)).collect();
    let resumed = recs.iter().any(|r| r.is_some());
    let pending: Vec<Op> = ops.iter().zip(&recs).filter(|(_, r)| r.as_ref().map_or(true, |r| r.done.is_none())).map(|(o, _)| o.clone()).collect();
    let (mut checks, _space, _need) = preflight(env, &pending, opt);
    if resumed {
        // Część danych jest już w miejscu docelowym, więc „brak miejsca” liczone od zera byłoby zbyt surowe.
        for c in checks.iter_mut().filter(|c| c.title == "Miejsce w miejscu docelowym" && c.level == "err") {
            c.level = "warn".into();
        }
    }
    if let Some(c) = checks.iter().find(|c| c.level == "err") {
        jlog(env, serde_json::json!({"op": "odmowa", "powod": c.title, "tekst": c.text}));
        return Err(format!("{}: {}", c.title, c.text));
    }
    if !opt.dry_run {
        let pend: Vec<Op> = pending.clone();
        if let Some(c) = env.guard_ops(&pend).into_iter().find(|c| c.level == "err") {
            jlog(env, serde_json::json!({"op": "odmowa", "powod": c.title, "tekst": c.text}));
            return Err(format!("{}: {}", c.title, c.text));
        }
    }
    jlog(env, serde_json::json!({"op": if resumed { "wznowienie" } else { "start" }, "ilosc": ops.len(), "tryb_probny": opt.dry_run}));
    let sizes: Vec<(u64, u64)> = ops
        .iter()
        .zip(&recs)
        .map(|(o, r)| match r.as_ref().and_then(|r| r.done.as_ref()) {
            Some(d) => (d.bytes, d.files),
            None => dir_size(Path::new(&o.source)).unwrap_or((0, 0)),
        })
        .collect();
    let mut p = Progress {
        env,
        ev: Event {
            phase: "copy".into(),
            items: ops.len(),
            total_bytes: sizes.iter().map(|x| x.0).sum(),
            files_total: sizes.iter().map(|x| x.1).sum(),
            ..Default::default()
        },
        last: Instant::now(),
        start: Instant::now(),
        last_bytes: 0,
    };
    let mut report = Report { dry_run: opt.dry_run, ..Default::default() };
    for (i, o) in ops.iter().enumerate() {
        let src = Path::new(&o.source);
        let leaf = src.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "katalog".into());
        p.ev.item = i;
        p.ev.leaf = leaf.clone();
        p.ev.phase = "copy".into();
        p.push(true);
        let res = match recs[i].as_ref().and_then(|r| r.done.as_ref()) {
            Some(d) => {
                jlog(env, serde_json::json!({"op": "pominieto_zrobione_wczesniej", "zrodlo": o.source}));
                p.ev.copied += d.bytes;
                p.ev.verified += d.bytes;
                Ok(OpResult { source: o.source.clone(), dest: d.dest.clone(), status: d.status.clone(), bytes: d.bytes, files: d.files, message: format!("{} (zrobione przed wznowieniem)", d.message) })
            }
            None => one(env, ctl, o, opt, &leaf, &mut p, i, recs[i].as_ref()),
        };
        let fresh = recs[i].as_ref().map_or(true, |r| r.done.is_none());
        match res {
            Ok(r) => {
                if fresh && !opt.dry_run {
                    env.checkpoint(store::rec_done(i, &DoneRec { status: r.status.clone(), message: r.message.clone(), bytes: r.bytes, files: r.files, dest: r.dest.clone() }));
                }
                report.bytes_done += r.bytes;
                if r.status == "done" && !opt.dry_run {
                    report.freed += if opt.after_move == After::Keep && o.action == Action::Move { 0 } else { r.bytes };
                }
                p.ev.freed = report.freed;
                p.ev.files_done += r.files;
                report.results.push(r);
            }
            Err(e) if e == "przerwano" => {
                jlog(env, serde_json::json!({"op": "przerwano", "zrodlo": o.source}));
                report.aborted = true;
                report.results.push(OpResult { source: o.source.clone(), status: "skipped".into(), message: "przerwano przez użytkownika, oryginał nietknięty".into(), ..Default::default() });
                break;
            }
            Err(e) if e.starts_with(UNAVAILABLE) => {
                // Dysk zniknął: nie kasujemy niczego, stan zostaje zapisany i kolejnych operacji nie zaczynamy.
                jlog(env, serde_json::json!({"op": "dysk_niedostepny", "zrodlo": o.source, "tekst": e}));
                report.aborted = true;
                report.resumable = true;
                report.results.push(OpResult { source: o.source.clone(), status: "skipped".into(), message: format!("{e}. Zapisano postęp, można wznowić po podłączeniu dysku."), ..Default::default() });
                break;
            }
            Err(e) => {
                jlog(env, serde_json::json!({"op": "blad", "zrodlo": o.source, "tekst": e}));
                if !opt.dry_run {
                    env.checkpoint(store::rec_done(i, &DoneRec { status: "failed".into(), message: e.clone(), bytes: 0, files: 0, dest: None }));
                }
                report.results.push(OpResult { source: o.source.clone(), status: "failed".into(), message: e, ..Default::default() });
            }
        }
    }
    p.ev.phase = "done".into();
    p.push(true);
    jlog(env, serde_json::json!({"op": "koniec", "przerwano": report.aborted, "bajty": report.bytes_done}));
    Ok(report)
}

/// Przedrostek błędu „dysk lub połączenie nie wróciły mimo ponawiania”: praca jest zatrzymywana bez sprzątania, żeby dało się ją wznowić.
pub const UNAVAILABLE: &str = "niedostępny: ";

/// Ponawia czynność po błędzie wejścia/wyjścia (np. zerwane połączenie z dyskiem sieciowym). Błąd „przerwano” wraca od razu.
fn retry<T>(env: &dyn Env, p: &mut Progress, ctl: &Ctl, what: &str, mut f: impl FnMut(&mut Progress) -> Result<T, String>) -> Result<T, String> {
    let (max, wait) = env.retries();
    let mut n = 0;
    loop {
        match f(p) {
            Ok(v) => {
                if n > 0 {
                    p.ev.phase = "copy".into();
                    p.ev.message = String::new();
                    jlog(env, serde_json::json!({"op": "wznowiono", "czynnosc": what}));
                    p.push(true);
                }
                return Ok(v);
            }
            Err(e) if e == "przerwano" || e.contains("suma kontrolna") => return Err(e),
            Err(e) => {
                n += 1;
                if n > max {
                    return Err(format!("{UNAVAILABLE}{what}: {e}"));
                }
                p.ev.phase = "offline".into();
                p.ev.message = e.clone();
                jlog(env, serde_json::json!({"op": "brak_polaczenia", "czynnosc": what, "tekst": e, "proba": n}));
                p.push(true);
                let until = Instant::now() + wait;
                while Instant::now() < until {
                    gate(ctl)?;
                    std::thread::sleep(Duration::from_millis(50).min(wait));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn one(env: &dyn Env, ctl: &Ctl, o: &Op, opt: &Options, leaf: &str, p: &mut Progress, idx: usize, prior: Option<&OpRec>) -> Result<OpResult, String> {
    let (src, keeper) = (Path::new(&o.source), Path::new(&o.keeper));
    let tree = walk_tree(src).map_err(|e| e.to_string())?;
    if let Some(x) = tree.odd.first() {
        return Err(format!("katalog zawiera dowiązanie lub plik specjalny: {}", x.display()));
    }
    let (files, dirs) = (tree.files, tree.dirs);
    let bytes: u64 = files.iter().map(|f| f.size).sum();
    let mut res = OpResult { source: o.source.clone(), bytes, files: files.len() as u64, status: "done".into(), ..Default::default() };
    if opt.dry_run {
        res.message = "tryb próbny: nic nie zmieniono".into();
        res.dest = opt.dest_dir.as_ref().filter(|_| o.action == Action::Move).map(|d| unique_dir(Path::new(d), leaf).display().to_string());
        p.ev.copied += bytes;
        p.ev.verified += bytes;
        p.push(true);
        jlog(env, serde_json::json!({"op": "proba", "zrodlo": o.source, "bajty": bytes, "pliki": files.len()}));
        return Ok(res);
    }
    if o.action == Action::Move {
        let dest_root = Path::new(opt.dest_dir.as_deref().unwrap());
        let plan: Vec<(String, u64, i64)> = files.iter().map(|f| (store::rel_key(&f.rel), f.size, f.modified)).collect();
        // Katalog z poprzedniego uruchomienia można użyć ponownie tylko wtedy, gdy jest nasz (zapisany w dzienniku, wewnątrz folderu docelowego) i ma zapisany plan.
        let prior = prior.filter(|r| r.plan.is_some()).filter(|r| r.dest.as_deref().map_or(false, |d| is_inside(Path::new(d), dest_root) && norm(Path::new(d)) != norm(dest_root)));
        if let Some(r) = prior {
            let old = PathBuf::from(r.dest.as_deref().unwrap());
            if r.plan.as_ref() != Some(&plan) {
                // Źródło zmieniło się od chwili, gdy zaczęliśmy: nie ufamy zapisanym sumom, nic nie przenosimy, zostawiamy oryginał i kasujemy tylko własną, niepełną kopię.
                let _ = fs::remove_dir_all(&old);
                jlog(env, serde_json::json!({"op": "zrodlo_zmienione_po_wznowieniu", "zrodlo": o.source, "cel": old.display().to_string()}));
                res.status = "changed".into();
                res.bytes = 0;
                res.message = "zmienione od poprzedniego uruchomienia (inne pliki, rozmiary lub czasy), pominięto: przeskanuj ten katalog ponownie".into();
                return Ok(res);
            }
        }
        let dest = match prior {
            Some(r) if Path::new(r.dest.as_deref().unwrap()).is_dir() => PathBuf::from(r.dest.as_deref().unwrap()),
            _ => unique_dir(dest_root, leaf),
        };
        fs::create_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        res.dest = Some(dest.display().to_string());
        let prior = prior.filter(|r| r.dest.as_deref().map(|d| norm(Path::new(d))) == Some(norm(&dest)));
        if prior.is_none() {
            env.checkpoint(store::rec_op(idx, &o.source, &dest.display().to_string()));
            env.checkpoint(store::rec_plan(idx, &plan));
        } else {
            jlog(env, serde_json::json!({"op": "wznowienie_kopiowania", "zrodlo": o.source, "cel": dest.display().to_string()}));
        }
        // Katalog docelowy jest nasz (nowy albo zapisany w dzienniku), więc w razie przerwania lub błędu można go w całości usunąć: nic cudzego tam nie ma.
        let r = move_tree(env, ctl, src, &dest, &files, &dirs, p, bytes, &mut res, o, idx, prior);
        match r {
            Err(e) if e.starts_with(UNAVAILABLE) => return Err(e),
            Err(e) => {
                let _ = fs::remove_dir_all(&dest);
                jlog(env, serde_json::json!({"op": "sprzatanie_celu", "cel": dest.display().to_string(), "powod": e}));
                return Err(e);
            }
            Ok(false) => return Ok(res),
            Ok(true) => {}
        }
        p.ev.phase = "release".into();
        p.push(true);
        match opt.after_move {
            After::Keep => res.message = "kopia zweryfikowana, oryginał zostawiony".into(),
            After::Trash => res.message = release(env, src)?,
        }
        return Ok(res);
    }
    // Do Kosza lub usunięcie: najpierw pełne porównanie z kopią, która zostaje.
    p.ev.phase = "verify".into();
    // Stan źródła przed porównaniem: porównanie dużego katalogu trwa minuty, a plik dodany lub zmieniony w tym czasie nie może zniknąć razem z resztą.
    let before: Vec<(PathBuf, u64, i64)> = files.iter().map(|f| (f.rel.clone(), f.size, f.modified)).collect();
    let mut sums = hash_trees(&[(volume_root(src), src), (volume_root(keeper), keeper)], ctl, None, |_, n| {
        p.ev.verified += n / 2;
        p.push(false)
    })
    .into_iter();
    let (a, b) = (sums.next().unwrap()?, sums.next().unwrap()?);
    if a != b {
        res.status = "failed".into();
        res.message = "zawartość różni się od kopii, która zostaje, więc nic nie usunięto".into();
        jlog(env, serde_json::json!({"op": "rozne", "zrodlo": o.source, "keeper": o.keeper}));
        return Ok(res);
    }
    env.after_compare(src);
    let now_state = walk_tree(src).map_err(|e| e.to_string())?;
    let same = now_state.dirs == dirs && now_state.odd.is_empty() && now_state.files.len() == before.len() && now_state.files.iter().zip(&before).all(|(f, b)| f.rel == b.0 && f.size == b.1 && f.modified == b.2);
    if !same {
        res.status = "failed".into();
        res.message = "katalog źródłowy zmienił się w trakcie porównania, więc nic nie usunięto: przeskanuj go ponownie".into();
        jlog(env, serde_json::json!({"op": "zrodlo_zmienione_przed_usunieciem", "zrodlo": o.source}));
        return Ok(res);
    }
    jlog(env, serde_json::json!({"op": "porownanie_ok", "zrodlo": o.source, "keeper": o.keeper, "sha256": a}));
    p.ev.phase = "release".into();
    p.push(true);
    if o.action == Action::Trash {
        env.trash(src)?;
        res.message = "w Koszu".into();
        jlog(env, serde_json::json!({"op": "kosz", "zrodlo": o.source}));
    } else {
        fs::remove_dir_all(src).map_err(|e| e.to_string())?;
        res.message = "usunięto trwale".into();
        jlog(env, serde_json::json!({"op": "usuniecie", "zrodlo": o.source}));
    }
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
fn move_tree(env: &dyn Env, ctl: &Ctl, src: &Path, dest: &Path, files: &[FileEntry], dirs: &[PathBuf], p: &mut Progress, bytes: u64, res: &mut OpResult, o: &Op, idx: usize, prior: Option<&OpRec>) -> Result<bool, String> {
    for d in dirs {
        fs::create_dir_all(dest.join(d)).map_err(|e| e.to_string())?;
    }
    jlog(env, serde_json::json!({"op": "kopiowanie", "zrodlo": o.source, "cel": dest.display().to_string(), "pliki": files.len(), "bajty": bytes}));
    for f in files {
        let (from, to) = (src.join(&f.rel), dest.join(&f.rel));
        let (c0, v0) = (p.ev.copied, p.ev.verified);
        let key = store::rel_key(&f.rel);
        // Plik skopiowany i zweryfikowany przed wyłączeniem programu: źródło musi mieć ten sam rozmiar i czas (plan już to sprawdził),
        // a kopia w celu ma ten sam rozmiar i tę samą sumę SHA-256, którą zapisano. Inaczej kopiujemy od nowa.
        if let Some(pr) = prior.and_then(|r| r.files.get(&key)) {
            if pr.size == f.size && pr.mtime == f.modified && fs::metadata(&to).map(|m| m.len() == f.size).unwrap_or(false) {
                match hash_file(&to, ctl, |n| {
                    p.ev.verified += n;
                    p.push(false)
                }) {
                    Ok(h) if h == pr.sha => {
                        p.ev.copied = c0 + f.size;
                        p.ev.verified = v0 + f.size;
                        p.push(false);
                        jlog(env, serde_json::json!({"op": "plik_juz_skopiowany", "do": to.display().to_string(), "rozmiar": f.size, "sha256": h}));
                        continue;
                    }
                    Err(e) if e == "przerwano" => return Err(e),
                    _ => jlog(env, serde_json::json!({"op": "kopia_z_poprzedniego_razu_niezgodna", "do": to.display().to_string()})),
                }
                p.ev.verified = v0;
            }
        }
        let sum = retry(env, p, ctl, &format!("kopiowanie {}", from.display()), |p| {
            // Po błędzie licznik wraca do stanu sprzed pliku, bo plik jest kopiowany od nowa.
            p.ev.copied = c0;
            p.ev.verified = v0;
            if let Some(d) = to.parent() {
                fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            copy_verified(&from, &to, ctl, |n, verify| {
                let want = if verify { "verify" } else { "copy" };
                let changed = p.ev.phase != want;
                p.ev.phase = want.into();
                if verify {
                    p.ev.verified += n;
                } else {
                    p.ev.copied += n;
                }
                p.push(changed);
            })
        })
        .map_err(|e| {
            jlog(env, serde_json::json!({"op": "blad_kopii", "plik": from.display().to_string(), "tekst": e}));
            e
        })?;
        env.checkpoint(store::rec_file(idx, &key, f.size, f.modified, &sum));
        jlog(env, serde_json::json!({"op": "plik", "z": from.display().to_string(), "do": to.display().to_string(), "rozmiar": f.size, "sha256": sum}));
    }
    // Czy źródło nie zmieniło się w trakcie kopiowania (nowe pliki, inne rozmiary)?
    let after = walk_tree(src).map_err(|e| e.to_string())?.files;
    let same = after.len() == files.len() && after.iter().zip(files).all(|(a, b)| a.rel == b.rel && a.size == b.size && a.modified == b.modified);
    if !same {
        res.status = "failed".into();
        res.message = "katalog źródłowy zmienił się w trakcie kopiowania, oryginał zostawiony".into();
        jlog(env, serde_json::json!({"op": "zrodlo_zmienione", "zrodlo": o.source}));
        return Ok(false);
    }
    // Zgodność całego drzewa po stronie celu: te same pliki i rozmiary, te same katalogi (także puste).
    let got = walk_tree(dest).map_err(|e| e.to_string())?;
    let ok = got.files.len() == files.len() && got.files.iter().zip(files).all(|(a, b)| a.rel == b.rel && a.size == b.size) && got.dirs == dirs && got.odd.is_empty();
    if !ok {
        return Err("drzewo po stronie celu nie zgadza się ze źródłem, oryginał zostawiony".into());
    }
    Ok(true)
}

/// Zwolnienie źródła po zweryfikowanym przeniesieniu: Kosz systemu (dysk lokalny) albo folder kwarantanny na tym samym dysku (bez Kosza).
fn release(env: &dyn Env, src: &Path) -> Result<String, String> {
    if env.drive_kind(src) == DriveKind::Fixed {
        // Kosz Windows nie radzi sobie ze ścieżkami dłuższymi niż 260 znaków; wtedy oryginał trafia do kwarantanny (std::fs obsługuje długie ścieżki), nic nie ginie.
        match env.trash(src) {
            Ok(()) => {
                jlog(env, serde_json::json!({"op": "zrodlo_do_kosza", "zrodlo": src.display().to_string()}));
                return Ok("kopia zweryfikowana, oryginał w Koszu".into());
            }
            Err(e) => jlog(env, serde_json::json!({"op": "kosz_nieudany_kwarantanna", "zrodlo": src.display().to_string(), "blad": e})),
        }
    }
    let q = volume_root(src).join(QUARANTINE);
    fs::create_dir_all(&q).map_err(|e| format!("kwarantanna: {e}"))?;
    let leaf = src.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "katalog".into());
    let target = unique_dir(&q, &format!("{leaf}-{}", now()));
    fs::rename(src, &target).map_err(|e| format!("kwarantanna: {e}"))?;
    jlog(env, serde_json::json!({"op": "zrodlo_do_kwarantanny", "zrodlo": src.display().to_string(), "do": target.display().to_string()}));
    Ok(format!("kopia zweryfikowana, oryginał w folderze {QUARANTINE}"))
}


/// Zwolnienie pojedynczego pliku (zdjęcia): Kosz systemu na dysku stałym, a na dysku bez Kosza (sieciowy, wymienny, chmura) albo gdy Kosz odmówi
/// (np. ścieżka dłuższa niż 260 znaków) plik trafia do `_FIBO_do_usuniecia/pojedyncze` na tym samym dysku. Nic nie jest kasowane od razu.
pub fn release_file(p: &Path, fixed: bool, trash: &dyn Fn(&Path) -> Result<(), String>) -> Result<(), String> {
    if fixed && trash(p).is_ok() {
        return Ok(());
    }
    let q = volume_root(p).join(QUARANTINE).join("pojedyncze");
    fs::create_dir_all(&q).map_err(|e| format!("kwarantanna: {e}"))?;
    let leaf = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "plik".into());
    let target = (0u32..).map(|i| if i == 0 { q.join(&leaf) } else { q.join(format!("{i}-{leaf}")) }).find(|t| !t.exists()).unwrap();
    fs::rename(p, &target).map_err(|e| format!("kwarantanna: {e}"))
}

/* ===== Kwarantanna: podgląd i opróżnianie po sprawdzeniu, że kopia docelowa istnieje ===== */

/// Katalog w kwarantannie. `orig` i `copy` pochodzą z dziennika: skąd go przeniesiono i gdzie leży zweryfikowana kopia.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct QEntry {
    pub path: String,
    pub name: String,
    pub bytes: u64,
    pub files: u64,
    pub orig: Option<String>,
    pub copy: Option<String>,
    /// Czy kopia istnieje teraz na dysku (pełne porównanie SHA-256 robi dopiero opróżnianie).
    pub copy_exists: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct QResult {
    pub path: String,
    /// done, refused, failed
    pub status: String,
    pub message: String,
    pub bytes: u64,
}

fn qkey(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Z linii dziennika (JSON, po jednej na linię, od najstarszej): kwarantanna -> (źródło, kopia).
fn quarantine_origins(journal: &[String]) -> std::collections::HashMap<String, (String, String)> {
    let mut last_copy: std::collections::HashMap<String, String> = Default::default();
    let mut out = std::collections::HashMap::new();
    for l in journal {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
        let op = v["op"].as_str().unwrap_or("");
        if op == "kopiowanie" || op == "wznowienie_kopiowania" {
            if let (Some(z), Some(c)) = (v["zrodlo"].as_str(), v["cel"].as_str()) {
                last_copy.insert(qkey(z), c.to_string());
            }
        } else if op == "zrodlo_do_kwarantanny" {
            if let (Some(z), Some(d)) = (v["zrodlo"].as_str(), v["do"].as_str()) {
                if let Some(c) = last_copy.get(&qkey(z)) {
                    out.insert(qkey(d), (z.to_string(), c.clone()));
                }
            }
        }
    }
    out
}

/// Katalogi kwarantanny na podanych dyskach (korzeniach). Nie czyta zawartości poza zliczeniem rozmiaru.
pub fn quarantine_list(roots: &[PathBuf], journal: &[String]) -> Vec<QEntry> {
    let origins = quarantine_origins(journal);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for r in roots {
        let q = volume_root(r).join(QUARANTINE);
        if !seen.insert(qkey(&q.display().to_string())) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&q) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let (bytes, files) = dir_size(&p).unwrap_or((0, 0));
            let o = origins.get(&qkey(&p.display().to_string()));
            out.push(QEntry {
                path: p.display().to_string(),
                name: e.file_name().to_string_lossy().to_string(),
                bytes,
                files,
                orig: o.map(|x| x.0.clone()),
                copy: o.map(|x| x.1.clone()),
                copy_exists: o.map_or(false, |x| Path::new(&x.1).is_dir()),
            });
        }
    }
    out
}

/// Trwale usuwa wskazane katalogi kwarantanny, ale tylko takie, które: leżą bezpośrednio w `_FIBO_do_usuniecia`, mają w dzienniku zapisaną kopię docelową,
/// kopia istnieje, a jej suma SHA-256 całego drzewa jest identyczna z kwarantanną. W każdym innym wypadku nic nie jest kasowane.
pub fn quarantine_empty(paths: &[String], journal: &[String], ctl: &Ctl, log: &dyn Fn(&str)) -> Vec<QResult> {
    let origins = quarantine_origins(journal);
    let mut out = Vec::new();
    for ps in paths {
        let p = Path::new(ps);
        let mut r = QResult { path: ps.clone(), ..Default::default() };
        let in_q = p.parent().and_then(|x| x.file_name()).map_or(false, |n| n.to_string_lossy().eq_ignore_ascii_case(QUARANTINE));
        if !in_q || !p.is_dir() {
            r.status = "refused".into();
            r.message = "to nie jest katalog w kwarantannie FIBO".into();
            out.push(r);
            continue;
        }
        r.bytes = dir_size(p).map(|x| x.0).unwrap_or(0);
        let Some((orig, copy)) = origins.get(&qkey(ps)) else {
            r.status = "refused".into();
            r.message = "brak w dzienniku informacji, gdzie jest kopia, więc nie kasuję (usuń ręcznie, jeśli jesteś pewien)".into();
            out.push(r);
            continue;
        };
        if !Path::new(copy).is_dir() {
            r.status = "refused".into();
            r.message = format!("kopia docelowa nie istnieje: {copy}");
            log(&serde_json::json!({"op": "kwarantanna_odmowa", "kwarantanna": ps, "powod": "brak kopii", "kopia": copy, "t": now()}).to_string());
            out.push(r);
            continue;
        }
        let a = tree_hash(p, ctl, |_| {});
        let b = tree_hash(Path::new(copy), ctl, |_| {});
        match (a, b) {
            (Ok(x), Ok(y)) if x == y => match fs::remove_dir_all(p) {
                Ok(()) => {
                    r.status = "done".into();
                    r.message = "usunięto, kopia zweryfikowana".into();
                    log(&serde_json::json!({"op": "kwarantanna_usunieta", "kwarantanna": ps, "zrodlo": orig, "kopia": copy, "sha256": x, "t": now()}).to_string());
                }
                Err(e) => {
                    r.status = "failed".into();
                    r.message = format!("nie udało się usunąć: {e}");
                    log(&serde_json::json!({"op": "kwarantanna_blad", "kwarantanna": ps, "blad": e.to_string(), "t": now()}).to_string());
                }
            },
            (Ok(_), Ok(_)) => {
                r.status = "refused".into();
                r.message = "zawartość kopii różni się od kwarantanny, nic nie usunięto".into();
                log(&serde_json::json!({"op": "kwarantanna_odmowa", "kwarantanna": ps, "powod": "rozne", "kopia": copy, "t": now()}).to_string());
            }
            (Err(e), _) | (_, Err(e)) => {
                r.status = if e == "przerwano" { "refused" } else { "failed" }.into();
                r.message = format!("nie udało się porównać z kopią: {e}");
            }
        }
        out.push(r);
    }
    out
}


/* ===== Skan duplikatów katalogów po ścieżkach (bez biblioteki) ===== */

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScanGroup {
    /// Skrót zawartości: stabilny identyfikator grupy.
    pub id: String,
    pub files: u64,
    pub bytes: u64,
    /// Identyczne katalogi (pełne ścieżki), z różnych miejsc i dysków.
    pub members: Vec<String>,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScanEvent {
    /// walk, hash, done
    pub phase: String,
    pub dirs: u64,
    pub files: u64,
    pub done: u64,
    pub total: u64,
    pub current: String,
}

const SKIP_DIRS: &[&str] = &["$recycle.bin", "system volume information", "recycler", QUARANTINE, ".git", "node_modules"];

struct DirInfo {
    path: PathBuf,
    sig: String,
    files: u64,
    bytes: u64,
}

fn skip_dir(name: &str, whole_drive: bool) -> bool {
    let n = name.to_lowercase();
    SKIP_DIRS.contains(&n.as_str()) || (whole_drive && ["windows", "program files", "program files (x86)", "programdata", "appdata"].contains(&n.as_str()))
}

/// Podpis katalogu jako drzewo Merkle z nazw i rozmiarów (bez nazwy samego katalogu, żeby kopie pod inną nazwą też się zgadzały).
fn signature(dir: &Path, whole_drive: bool, ctl: &Ctl, infos: &mut Vec<DirInfo>, ev: &mut ScanEvent, emit: &dyn Fn(&ScanEvent)) -> Result<(String, u64, u64), String> {
    gate(ctl)?;
    let mut entries: Vec<fs::DirEntry> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(Result::ok).collect(),
        Err(_) => return Ok((String::new(), 0, 0)), // brak dostępu: katalog pomijamy
    };
    entries.sort_by_key(|e| e.file_name());
    let mut h = Sha256::new();
    let (mut files, mut bytes) = (0u64, 0u64);
    for e in entries {
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().to_string();
        if ft.is_file() {
            if name.ends_with(".fibo-part") {
                continue;
            }
            let sz = e.metadata().map(|m| m.len()).unwrap_or(0);
            h.update(format!("F\0{name}\0{sz}\n").as_bytes());
            files += 1;
            bytes += sz;
            ev.files += 1;
        } else if ft.is_dir() {
            if skip_dir(&name, whole_drive) {
                continue;
            }
            let (sig, f, b) = signature(&e.path(), false, ctl, infos, ev, emit)?;
            if f > 0 {
                h.update(format!("D\0{name}\0{sig}\n").as_bytes());
                files += f;
                bytes += b;
            }
        }
        // dowiązania i pliki specjalne: pomijane w podpisie (a katalogi z nimi odrzuci później tree_hash)
    }
    ev.dirs += 1;
    if ev.dirs % 200 == 0 {
        ev.current = dir.display().to_string();
        emit(ev);
    }
    let sig = hex(&h.finalize());
    if files > 0 {
        infos.push(DirInfo { path: dir.to_path_buf(), sig: sig.clone(), files, bytes });
    }
    Ok((sig, files, bytes))
}

/// Szuka identycznych katalogów w podanych miejscach (dyski lub foldery). Nic nie zmienia. Kandydaci z tym samym podpisem
/// są potwierdzani sumami SHA-256 wszystkich plików, więc w wyniku są tylko katalogi o identycznej zawartości.
pub fn scan_duplicates(roots: &[PathBuf], ctl: &Ctl, emit: &dyn Fn(&ScanEvent)) -> Result<Vec<ScanGroup>, String> {
    scan_duplicates_cached(roots, ctl, emit, None)
}

/// Jak `scan_duplicates`, ale z pamięcią sum: po wyłączeniu programu skan wznawia się bez ponownego czytania plików, które się nie zmieniły.
pub fn scan_duplicates_cached(roots: &[PathBuf], ctl: &Ctl, emit: &dyn Fn(&ScanEvent), cache: Option<&HashCache>) -> Result<Vec<ScanGroup>, String> {
    scan_duplicates_feed(roots, ctl, emit, cache, &|_| {}, &Pending::new())
}

/// Katalogi (ścieżki znormalizowane), które skan jeszcze musi przeczytać, żeby potwierdzić kandydatów. Operacje na dysku (przenoszenie, usuwanie)
/// nie mogą ich ruszać w trakcie skanu: zmieniłyby zawartość porównywanych katalogów albo usunęły pliki, które skan dopiero ma przeczytać.
pub struct Pending(Mutex<Vec<(String, Vec<PathBuf>)>>);

impl Pending {
    pub const fn new() -> Pending {
        Pending(Mutex::new(Vec::new()))
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(String, Vec<PathBuf>)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn set(&self, v: Vec<(String, Vec<PathBuf>)>) {
        *self.lock() = v;
    }
    fn resolve(&self, sig: &str) {
        self.lock().retain(|(s, _)| s != sig);
    }
    pub fn clear(&self) {
        self.lock().clear();
    }
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
    /// Które z podanych ścieżek zachodzą na katalog, którego skan jeszcze potrzebuje (ta sama, w środku albo zawierająca go).
    pub fn blocking(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        let g = self.lock();
        if g.is_empty() {
            return vec![];
        }
        paths
            .iter()
            .filter(|p| {
                let n = norm(p);
                g.iter().any(|(_, ms)| ms.iter().any(|m| n.starts_with(m) || m.starts_with(&n)))
            })
            .cloned()
            .collect()
    }
}

/// Zdarzenie strumienia wyników skanu: grupy można oglądać i wybierać, zanim skan się skończy.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScanFeed {
    /// `prelim`: lista grup wstępnych (zgodne nazwy i rozmiary, sumy jeszcze niesprawdzone), tylko do podglądu.
    /// `resolved`: kandydat `id` sprawdzony sumami SHA-256, `groups` to potwierdzone grupy (może ich nie być wcale).
    /// `drop`: potwierdzone grupy `ids` okazały się zagnieżdżone w innych i znikają z listy.
    pub kind: String,
    pub id: String,
    pub groups: Vec<ScanGroup>,
    pub ids: Vec<String>,
}

/// Indeks grup do szybkiego sprawdzania zagnieżdżenia (bez porównywania każdej pary).
/// Grupa jest zagnieżdżona, gdy każdy jej katalog leży ściśle wewnątrz któregoś katalogu innej grupy (to podfoldery powielonego katalogu).
#[derive(Default)]
struct NestIndex {
    by_path: std::collections::HashMap<PathBuf, Vec<usize>>,
    sets: Vec<std::collections::HashSet<PathBuf>>,
}

impl NestIndex {
    fn add(&mut self, members: &[PathBuf]) -> usize {
        let i = self.sets.len();
        for m in members {
            self.by_path.entry(m.clone()).or_default().push(i);
        }
        self.sets.push(members.iter().cloned().collect());
        i
    }
    fn nested(&self, mine: &[PathBuf], skip: Option<usize>) -> bool {
        let Some(first) = mine.first() else { return false };
        for a in first.ancestors().skip(1) {
            for &j in self.by_path.get(a).into_iter().flatten() {
                if Some(j) != skip && mine.iter().all(|m| m.ancestors().skip(1).any(|x| self.sets[j].contains(x))) {
                    return true;
                }
            }
        }
        false
    }
}

/// Jak `scan_duplicates_cached`, ale potwierdzone grupy trafiają do `feed` od razu po sprawdzeniu sum, a katalogi jeszcze potrzebne skanowi są w `pending`.
/// Przeglądanie katalogów (nazwy i rozmiary) kończy się przed pierwszym czytaniem plików, więc zbiór kandydatów jest już pełny
/// i potwierdzona grupa nie może się później powiększyć.
pub fn scan_duplicates_feed(roots: &[PathBuf], ctl: &Ctl, emit: &dyn Fn(&ScanEvent), cache: Option<&HashCache>, feed: &dyn Fn(&ScanFeed), pending: &Pending) -> Result<Vec<ScanGroup>, String> {
    let mut infos = Vec::new();
    let mut ev = ScanEvent { phase: "walk".into(), ..Default::default() };
    for r in roots {
        if !r.is_dir() {
            return Err(format!("Nie ma katalogu lub dysku: {}", r.display()));
        }
        let whole = r.parent().is_none();
        signature(r, whole, ctl, &mut infos, &mut ev, emit)?;
    }
    emit(&ev);
    // Kandydaci: ten sam podpis, co najmniej dwa miejsca.
    let mut by: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
    for (i, d) in infos.iter().enumerate() {
        by.entry(d.sig.clone()).or_default().push(i);
    }
    let mut cands: Vec<(String, Vec<usize>)> = by.into_iter().filter(|(_, v)| v.len() > 1).collect();
    // Najpierw największe oszczędności; przy remisie krótsza ścieżka (katalog zewnętrzny przed zagnieżdżonym), a na końcu podpis dla stałej kolejności.
    let shortest = |v: &Vec<usize>| v.iter().map(|&i| infos[i].path.as_os_str().len()).min().unwrap_or(0);
    cands.sort_by(|a, b| {
        let key = |g: &(String, Vec<usize>)| infos[g.1[0]].bytes * (g.1.len() as u64 - 1);
        key(b).cmp(&key(a)).then(infos[b.1[0]].bytes.cmp(&infos[a.1[0]].bytes)).then(shortest(&a.1).cmp(&shortest(&b.1))).then(a.0.cmp(&b.0))
    });
    let paths_of = |v: &Vec<usize>| -> Vec<PathBuf> { v.iter().map(|&i| norm(&infos[i].path)).collect() };
    let cand_paths: Vec<Vec<PathBuf>> = cands.iter().map(|(_, v)| paths_of(v)).collect();
    pending.set(cands.iter().zip(&cand_paths).map(|((s, _), p)| (s.clone(), p.clone())).collect());
    // Podgląd wstępny: bez grup zagnieżdżonych w innych kandydatach (to podfoldery powielonego katalogu).
    let mut cand_ix = NestIndex::default();
    for p in &cand_paths {
        cand_ix.add(p);
    }
    let prelim: Vec<ScanGroup> = cands
        .iter()
        .enumerate()
        .filter(|(i, _)| !cand_ix.nested(&cand_paths[*i], Some(*i)))
        .map(|(_, (sig, v))| {
            let mut members: Vec<String> = v.iter().map(|&i| infos[i].path.display().to_string()).collect();
            members.sort();
            ScanGroup { id: sig.clone(), files: infos[v[0]].files, bytes: infos[v[0]].bytes, members }
        })
        .collect();
    feed(&ScanFeed { kind: "prelim".into(), groups: prelim, ..Default::default() });
    let total: u64 = cands.iter().flat_map(|g| g.1.iter()).map(|&i| infos[i].bytes).sum();
    ev.phase = "hash".into();
    ev.total = total;
    emit(&ev);
    let mut last = 0u64;
    let mut emitted: Vec<(String, Vec<PathBuf>)> = Vec::new();
    let mut emitted_ix = NestIndex::default();
    let mut out: Vec<ScanGroup> = Vec::new();
    for (sig, g) in &cands {
        let mut confirmed: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
        let dirs: Vec<(PathBuf, &Path)> = g.iter().map(|&i| (volume_root(&infos[i].path), infos[i].path.as_path())).collect();
        let sums = hash_trees(&dirs, ctl, cache, |n, b| {
            ev.done += b;
            if ev.done - last > 64 << 20 {
                last = ev.done;
                ev.current = dirs[n].1.display().to_string();
                emit(&ev);
            }
        });
        for (&i, sum) in g.iter().zip(sums) {
            let h = match sum {
                Ok(h) => h,
                Err(e) if e == "przerwano" => return Err(e),
                Err(_) => {
                    // Dysk mógł zniknąć w trakcie: wtedy nie udajemy, że skan się udał (zostaje zapisany postęp i sumy).
                    if let Some(gone) = roots.iter().find(|r| !r.is_dir()) {
                        if let Some(c) = cache {
                            c.flush();
                        }
                        return Err(format!("Dysk lub folder przestał być dostępny: {}. Postęp jest zapisany, można wznowić po jego podłączeniu.", gone.display()));
                    }
                    continue; // nieczytelny lub z dowiązaniami: bez ryzyka pomijamy
                }
            };
            confirmed.entry(h).or_default().push(i);
        }
        let mut fresh: Vec<ScanGroup> = Vec::new();
        let mut keys: Vec<&String> = confirmed.keys().collect();
        keys.sort();
        for h in keys {
            let v = &confirmed[h];
            if v.len() < 2 {
                continue;
            }
            let mine = paths_of(v);
            // Zagnieżdżona w grupie potwierdzonej wcześniej (zewnętrzne są sprawdzane pierwsze): to podfoldery kopii, nie osobny duplikat.
            if emitted_ix.nested(&mine, None) {
                continue;
            }
            let id = format!("{sig}:{h}");
            let mut members: Vec<String> = v.iter().map(|&i| infos[i].path.display().to_string()).collect();
            members.sort();
            emitted_ix.add(&mine);
            emitted.push((id.clone(), mine));
            fresh.push(ScanGroup { id, files: infos[v[0]].files, bytes: infos[v[0]].bytes, members });
        }
        out.extend(fresh.iter().cloned());
        pending.resolve(sig);
        feed(&ScanFeed { kind: "resolved".into(), id: sig.clone(), groups: fresh, ..Default::default() });
    }
    if let Some(c) = cache {
        c.flush();
    }
    // Kontrola końcowa na wypadek remisu w kolejności: grupa zagnieżdżona w innej potwierdzonej znika (jak w skanie bez strumienia).
    let drop: Vec<String> = emitted.iter().enumerate().filter(|(i, (_, p))| emitted_ix.nested(p, Some(*i))).map(|(_, (id, _))| id.clone()).collect();
    if !drop.is_empty() {
        out.retain(|g| !drop.contains(&g.id));
        feed(&ScanFeed { kind: "drop".into(), ids: drop, ..Default::default() });
    }
    out.sort_by(|a, b| (b.bytes * (b.members.len() as u64 - 1)).cmp(&(a.bytes * (a.members.len() as u64 - 1))));
    ev.phase = "done".into();
    emit(&ev);
    Ok(out)
}

/// Stan katalogu z wyniku skanu po wznowieniu: ok, brak (dysk lub folder niedostępny) albo zmieniony (inny zestaw plików, rozmiar lub czas niż przy liczeniu sum).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Changed {
    pub path: String,
    /// missing, changed
    pub status: String,
}

/// Sprawdza tylko metadane (bez czytania plików): każdy plik katalogu musi mieć w pamięci sum wpis o tym samym rozmiarze i czasie modyfikacji,
/// a w pamięci nie może być plików, których już nie ma, ani plików nowych. Zwraca tylko katalogi, które się nie zgadzają.
pub fn revalidate(groups: &[ScanGroup], cache: &HashCache) -> Vec<Changed> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for g in groups {
        for m in &g.members {
            if !seen.insert(m.clone()) {
                continue;
            }
            let dir = Path::new(m);
            if !dir.is_dir() {
                out.push(Changed { path: m.clone(), status: "missing".into() });
                continue;
            }
            let ok = match walk_files(dir) {
                Err(_) => false,
                Ok(files) => files.len() as u64 == g.files && files.iter().map(|f| f.size).sum::<u64>() == g.bytes && files.iter().all(|f| cache.get(&dir.join(&f.rel).display().to_string(), f.size, f.modified).is_some()),
            };
            if !ok {
                out.push(Changed { path: m.clone(), status: "changed".into() });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct T {
        events: RefCell<Vec<Event>>,
        lines: RefCell<Vec<String>>,
        kind: DriveKind,
        locked: Vec<PathBuf>,
        free: u64,
        trashed: RefCell<Vec<PathBuf>>,
        add_file: RefCell<Option<PathBuf>>,
    }
    impl T {
        fn new(kind: DriveKind) -> T {
            T { events: RefCell::new(vec![]), lines: RefCell::new(vec![]), kind, locked: vec![], free: 1 << 50, trashed: RefCell::new(vec![]), add_file: RefCell::new(None) }
        }
    }
    impl Env for T {
        fn after_compare(&self, _: &Path) {
            if let Some(f) = self.add_file.borrow_mut().take() {
                fs::write(f, b"nowy plik z ostatniej chwili").unwrap();
            }
        }
        fn emit(&self, e: &Event) {
            self.events.borrow_mut().push(e.clone());
        }
        fn log(&self, l: &str) {
            self.lines.borrow_mut().push(l.into());
        }
        fn is_locked(&self, p: &Path) -> bool {
            self.locked.iter().any(|l| p.starts_with(l))
        }
        fn drive_kind(&self, _: &Path) -> DriveKind {
            self.kind
        }
        fn free_space(&self, _: &Path) -> Option<u64> {
            Some(self.free)
        }
        fn trash(&self, p: &Path) -> Result<(), String> {
            self.trashed.borrow_mut().push(p.to_path_buf());
            fs::remove_dir_all(p).map_err(|e| e.to_string())
        }
        fn retries(&self) -> (u32, Duration) {
            (3, Duration::from_millis(10))
        }
    }

    /// Testy kwarantanny dzielą jeden folder w korzeniu dysku (volume_root), więc nie mogą iść równolegle (to była przyczyna losowych awarii).
    static QUARANTINE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fibo-diskops-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn mk(dir: &Path) {
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.jpg"), vec![7u8; 3_000_000]).unwrap();
        fs::write(dir.join("sub/b.jpg"), b"hello").unwrap();
    }
    fn opts(dest: Option<&Path>, after: After, dry: bool) -> Options {
        Options { dest_dir: dest.map(|d| d.display().to_string()), after_move: after, dry_run: dry, confirm: None }
    }
    fn mv(s: &Path, k: &Path) -> Op {
        Op { source: s.display().to_string(), keeper: k.display().to_string(), action: Action::Move }
    }

    #[test]
    fn move_copies_verifies_and_releases() {
        let r = tmp("move");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        let env = T::new(DriveKind::Fixed);
        let rep = run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Trash, false)).unwrap();
        assert_eq!(rep.results[0].status, "done");
        assert!(!s.exists() && k.exists());
        assert_eq!(fs::read(d.join("kopia/sub/b.jpg")).unwrap(), b"hello");
        assert_eq!(tree_hash(&k, &Ctl::default(), |_| {}).unwrap(), tree_hash(&d.join("kopia"), &Ctl::default(), |_| {}).unwrap());
        assert_eq!(env.trashed.borrow().len(), 1);
        assert!(env.lines.borrow().iter().any(|l| l.contains("sha256")));
        assert!(env.events.borrow().iter().any(|e| e.phase == "verify"));
    }

    #[test]
    fn copies_from_two_disks_go_to_new_nested_folder_on_third() {
        let r = tmp("trzy");
        let (a, b, c) = (r.join("A"), r.join("B"), r.join("C"));
        let (sa, sb, k) = (a.join("album"), b.join("album2"), r.join("orig"));
        mk(&sa);
        mk(&sb);
        mk(&k);
        let dest = c.join("nowy/jeszcze/FIBO");
        let env = T::new(DriveKind::Fixed);
        let rep = run(&env, &Ctl::default(), &[mv(&sa, &k), mv(&sb, &k)], &opts(Some(&dest), After::Trash, false)).unwrap();
        assert!(rep.results.iter().all(|x| x.status == "done"));
        assert!(!sa.exists() && !sb.exists() && k.exists());
        let h = tree_hash(&k, &Ctl::default(), |_| {}).unwrap();
        assert_eq!(h, tree_hash(&dest.join("album"), &Ctl::default(), |_| {}).unwrap());
        assert_eq!(h, tree_hash(&dest.join("album2"), &Ctl::default(), |_| {}).unwrap());
    }

    #[test]
    fn network_source_goes_to_quarantine_not_trash() {
        let _q = QUARANTINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = tmp("quar");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        let env = T::new(DriveKind::Network);
        run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Trash, false)).unwrap();
        assert!(!s.exists() && env.trashed.borrow().is_empty());
        let q = volume_root(&s).join(QUARANTINE);
        assert!(q.is_dir());
        let _ = fs::remove_dir_all(&q);
    }

    #[test]
    fn quarantine_empty_checks_copy_and_deletes() {
        let _q = QUARANTINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = tmp("qempty");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        let env = T::new(DriveKind::Network);
        run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Trash, false)).unwrap();
        let journal: Vec<String> = env.lines.borrow().clone();
        let list = quarantine_list(&[s.clone()], &journal);
        let e = list.iter().find(|e| e.orig.as_deref() == Some(&s.display().to_string())).expect("wpis w kwarantannie");
        assert!(e.copy_exists && e.files > 0);
        // kopia zmieniona: odmowa
        let copy = PathBuf::from(e.copy.clone().unwrap());
        let f = walk_files(&copy).unwrap().remove(0);
        fs::write(copy.join(&f.rel), b"inne").unwrap();
        let rr = quarantine_empty(&[e.path.clone()], &journal, &Ctl::default(), &|_| {});
        assert_eq!(rr[0].status, "refused");
        assert!(Path::new(&e.path).exists());
        // brak wpisu w dzienniku: odmowa
        let rr = quarantine_empty(&[e.path.clone()], &[], &Ctl::default(), &|_| {});
        assert_eq!(rr[0].status, "refused");
        // przywrócona kopia: usunięto
        fs::remove_dir_all(&copy).unwrap();
        fs::create_dir_all(&copy).unwrap();
        let q = PathBuf::from(&e.path);
        for fe in walk_files(&q).unwrap() {
            let to = copy.join(&fe.rel);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(q.join(&fe.rel), to).unwrap();
        }
        let rr = quarantine_empty(&[e.path.clone()], &journal, &Ctl::default(), &|_| {});
        assert_eq!(rr[0].status, "done", "{}", rr[0].message);
        assert!(!Path::new(&e.path).exists());
        // ścieżka spoza kwarantanny: odmowa
        let rr = quarantine_empty(&[k.display().to_string()], &journal, &Ctl::default(), &|_| {});
        assert_eq!(rr[0].status, "refused");
        assert!(k.exists());
        let _ = fs::remove_dir_all(volume_root(&s).join(QUARANTINE));
    }

    #[test]
    fn trash_action_refused_without_recycle_bin() {
        let _q = QUARANTINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = tmp("nobin");
        let (s, k) = (r.join("kopia"), r.join("orig"));
        mk(&s);
        mk(&k);
        let env = T::new(DriveKind::Network);
        let op = Op { source: s.display().to_string(), keeper: k.display().to_string(), action: Action::Trash };
        let e = run(&env, &Ctl::default(), &[op], &opts(None, After::Keep, false)).unwrap_err();
        assert!(e.contains("Kosza"));
        assert!(s.exists());
    }

    #[test]
    fn delete_needs_word_and_identical_content() {
        let r = tmp("del");
        let (s, k) = (r.join("kopia"), r.join("orig"));
        mk(&s);
        mk(&k);
        let env = T::new(DriveKind::Fixed);
        let op = Op { source: s.display().to_string(), keeper: k.display().to_string(), action: Action::Delete };
        assert!(run(&env, &Ctl::default(), &[op.clone()], &opts(None, After::Keep, false)).is_err());
        let mut o = opts(None, After::Keep, false);
        o.confirm = Some("usuń".into());
        fs::write(k.join("a.jpg"), b"inne").unwrap();
        let rep = run(&env, &Ctl::default(), &[op.clone()], &o).unwrap();
        assert_eq!(rep.results[0].status, "failed");
        assert!(s.exists(), "różne kopie nie mogą zostać usunięte");
        fs::write(k.join("a.jpg"), vec![7u8; 3_000_000]).unwrap();
        let rep = run(&env, &Ctl::default(), &[op], &o).unwrap();
        assert_eq!(rep.results[0].status, "done");
        assert!(!s.exists() && k.exists());
    }

    #[test]
    fn delete_and_trash_refuse_when_source_changes_during_comparison() {
        for action in [Action::Delete, Action::Trash] {
            let r = tmp(if action == Action::Delete { "chg-del" } else { "chg-trash" });
            let (s, k) = (r.join("kopia"), r.join("orig"));
            mk(&s);
            mk(&k);
            let env = T::new(DriveKind::Fixed);
            *env.add_file.borrow_mut() = Some(s.join("dodany.jpg"));
            let op = Op { source: s.display().to_string(), keeper: k.display().to_string(), action };
            let mut o = opts(None, After::Keep, false);
            o.confirm = Some("USUŃ".into());
            let rep = run(&env, &Ctl::default(), &[op], &o).unwrap();
            assert_eq!(rep.results[0].status, "failed");
            assert!(s.join("dodany.jpg").exists(), "plik dodany w trakcie porównania nie może zniknąć");
            assert!(env.trashed.borrow().is_empty());
        }
    }

    #[test]
    fn release_file_goes_to_quarantine_without_bin_and_never_deletes() {
        let _q = QUARANTINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = tmp("relfile");
        mk(&r);
        let f = r.join("a.jpg");
        let called = RefCell::new(false);
        let trash_ok = |_: &Path| -> Result<(), String> { *called.borrow_mut() = true; Ok(()) };
        // Dysk bez Kosza: Kosz nie jest nawet wołany, plik ląduje w kwarantannie.
        release_file(&f, false, &trash_ok).unwrap();
        assert!(!*called.borrow() && !f.exists());
        let q = volume_root(&f).join(QUARANTINE).join("pojedyncze");
        assert!(q.join("a.jpg").exists());
        // Kosz odmawia (np. za długa ścieżka): plik idzie do kwarantanny, a kolizja nazw nie nadpisuje.
        fs::write(&f, b"drugi").unwrap();
        let trash_fail = |_: &Path| -> Result<(), String> { Err("za długa ścieżka".into()) };
        release_file(&f, true, &trash_fail).unwrap();
        assert!(!f.exists() && q.join("1-a.jpg").exists() && q.join("a.jpg").exists());
        let _ = fs::remove_dir_all(volume_root(&f).join(QUARANTINE));
    }

    #[test]
    fn mixed_actions_in_one_run_each_dir_its_own_way() {
        // Grupa czterech katalogów: jeden zostaje, jeden idzie na inny dysk, jeden do Kosza, jeden jest usuwany trwale.
        let r = tmp("mixed");
        let (k, a, b, c, d) = (r.join("orig"), r.join("a"), r.join("b"), r.join("c"), r.join("cel"));
        for x in [&k, &a, &b, &c] {
            mk(x);
        }
        let env = T::new(DriveKind::Fixed);
        let op = |s: &Path, act| Op { source: s.display().to_string(), keeper: k.display().to_string(), action: act };
        let mut o = opts(Some(&d), After::Trash, false);
        o.confirm = Some("usun".into());
        let rep = run(&env, &Ctl::default(), &[op(&a, Action::Move), op(&b, Action::Trash), op(&c, Action::Delete)], &o).unwrap();
        assert!(rep.results.iter().all(|x| x.status == "done"), "{:?}", rep.results);
        assert!(k.exists(), "kopia, która zostaje, jest nietknięta");
        assert!(!a.exists() && d.join("a/sub/b.jpg").exists(), "a przeniesiony z weryfikacją");
        assert!(!b.exists() && !c.exists());
        assert_eq!(env.trashed.borrow().len(), 2, "Kosz: oryginał po przeniesieniu i katalog b");
    }

    #[test]
    fn cannot_remove_every_copy_in_a_group() {
        let r = tmp("allcopies");
        let (a, b) = (r.join("a"), r.join("b"));
        mk(&a);
        mk(&b);
        let env = T::new(DriveKind::Fixed);
        let op = |s: &Path, k: &Path| Op { source: s.display().to_string(), keeper: k.display().to_string(), action: Action::Trash };
        let e = run(&env, &Ctl::default(), &[op(&a, &b), op(&b, &a)], &opts(None, After::Keep, false)).unwrap_err();
        assert!(e.contains("zostaje"), "{e}");
        assert!(a.exists() && b.exists());
    }

    #[test]
    fn dry_run_changes_nothing() {
        let r = tmp("dry");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        let env = T::new(DriveKind::Fixed);
        let rep = run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Trash, true)).unwrap();
        assert!(rep.dry_run && s.exists() && !d.exists());
    }

    #[test]
    fn refuses_not_enough_space_locked_and_nested() {
        let r = tmp("refuse");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        let mut env = T::new(DriveKind::Fixed);
        env.free = 1000;
        assert!(run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Trash, false)).unwrap_err().contains("Miejsce"));
        env.free = 1 << 50;
        env.locked = vec![s.clone()];
        assert!(run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Trash, false)).unwrap_err().contains("chroniony"));
        env.locked = vec![];
        assert!(run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&s.join("w")), After::Trash, false)).unwrap_err().contains("wewnątrz"));
        assert!(s.exists());
    }

    #[test]
    fn cancel_leaves_source_untouched() {
        let r = tmp("cancel");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        let env = T::new(DriveKind::Fixed);
        let ctl = Ctl::default();
        ctl.set(2);
        let rep = run(&env, &ctl, &[mv(&s, &k)], &opts(Some(&d), After::Trash, false)).unwrap();
        assert!(rep.aborted && s.exists());
    }

    #[test]
    fn empty_dirs_are_copied_and_cancel_cleans_partial_target() {
        let r = tmp("emptydirs");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        fs::create_dir_all(s.join("pusty/jeszcze")).unwrap();
        let env = T::new(DriveKind::Fixed);
        run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Keep, false)).unwrap();
        assert!(d.join("kopia/pusty/jeszcze").is_dir());
        // Przerwanie w trakcie: katalog docelowy tej operacji znika, źródło zostaje.
        let (s2, d2) = (r.join("kopia2"), r.join("cel2"));
        mk(&s2);
        let ctl = Ctl::default();
        ctl.set(2);
        let rep = run(&env, &ctl, &[mv(&s2, &k)], &opts(Some(&d2), After::Trash, false)).unwrap();
        assert!(rep.aborted && s2.exists() && !d2.join("kopia2").exists());
    }

    #[test]
    fn refuses_keeper_being_released_duplicates_and_dest_in_other_source() {
        let r = tmp("chain");
        let (a, b, c, d) = (r.join("a"), r.join("b"), r.join("c"), r.join("cel"));
        for x in [&a, &b, &c] {
            mk(x);
        }
        let env = T::new(DriveKind::Fixed);
        // a zostaje dla b, ale b zostaje dla a: oba zniknęłyby.
        let e = run(&env, &Ctl::default(), &[mv(&a, &b), mv(&b, &a)], &opts(Some(&d), After::Trash, false)).unwrap_err();
        assert!(e.contains("zostaje"));
        // Ten sam katalog dwa razy.
        let e = run(&env, &Ctl::default(), &[mv(&a, &c), mv(&a, &c)], &opts(Some(&d), After::Trash, false)).unwrap_err();
        assert!(e.contains("Powtórzony"));
        // Cel w innym zwalnianym katalogu.
        let e = run(&env, &Ctl::default(), &[mv(&a, &c), mv(&b, &c)], &opts(Some(&b.join("x")), After::Trash, false)).unwrap_err();
        assert!(e.contains("wewnątrz"));
        assert!(a.exists() && b.exists() && c.exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_in_source() {
        let r = tmp("symlink");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk(&s);
        mk(&k);
        std::os::unix::fs::symlink(s.join("a.jpg"), s.join("link.jpg")).unwrap();
        let env = T::new(DriveKind::Fixed);
        let e = run(&env, &Ctl::default(), &[mv(&s, &k)], &opts(Some(&d), After::Trash, false)).unwrap_err();
        assert!(e.contains("Dowiązania"));
        assert!(s.exists() && !d.exists());
    }

    #[test]
    fn corrupted_copy_is_detected_and_source_stays() {
        let r = tmp("corrupt");
        let (src, dst) = (r.join("a.bin"), r.join("b.bin"));
        fs::write(&src, vec![1u8; 100]).unwrap();
        fs::write(&dst, b"stary").unwrap();
        // Poprawna kopia ma tę samą sumę co źródło.
        let sum = copy_verified(&src, &dst, &Ctl::default(), |_, _| {}).unwrap();
        assert_eq!(sum, hash_file(&src, &Ctl::default(), |_| {}).unwrap());
        // Ręcznie zepsuta kopia ma inną sumę, więc porównanie drzew to wykryje.
        let (t1, t2) = (r.join("t1"), r.join("t2"));
        mk(&t1);
        mk(&t2);
        fs::write(t2.join("sub/b.jpg"), b"hellX").unwrap();
        assert_ne!(tree_hash(&t1, &Ctl::default(), |_| {}).unwrap(), tree_hash(&t2, &Ctl::default(), |_| {}).unwrap());
    }

    #[test]
    fn scan_finds_identical_dirs_across_roots_and_skips_nested_and_different() {
        let r = tmp("scan");
        let (a, b) = (r.join("dysk1"), r.join("dysk2"));
        mk(&a.join("Ślub"));
        mk(&b.join("Ślub - kopia"));
        fs::create_dir_all(a.join("inne")).unwrap();
        fs::write(a.join("inne/a.jpg"), b"zupelnie inne").unwrap();
        fs::write(b.join("Ślub - kopia/sub/extra.txt"), b"x").unwrap(); // różny: nie jest duplikatem
        let ctl = Ctl::default();
        let none = scan_duplicates(&[a.clone(), b.clone()], &ctl, &|_| {}).unwrap();
        assert!(none.iter().all(|g| !g.members.iter().any(|m| m.contains("kopia"))), "katalog z dodatkowym plikiem nie może być duplikatem");
        fs::remove_file(b.join("Ślub - kopia/sub/extra.txt")).unwrap();
        let g = scan_duplicates(&[a.clone(), b.clone()], &ctl, &|_| {}).unwrap();
        let top = g.iter().find(|g| g.members.iter().any(|m| m.ends_with("Ślub"))).expect("grupa Ślub");
        assert_eq!(top.members.len(), 2);
        assert_eq!(top.files, 2);
        // Podkatalog sub też jest identyczny w obu kopiach, ale jako zagnieżdżony nie tworzy osobnej grupy.
        assert!(!g.iter().any(|g| g.members.iter().any(|m| m.ends_with("sub"))));
    }

    #[test]
    fn scan_feed_streams_confirmed_groups_and_locks_unresolved_dirs() {
        let r = tmp("feed");
        let (a, b) = (r.join("d1"), r.join("d2"));
        mk(&a.join("Ślub"));
        mk(&b.join("Ślub kopia"));
        // Ten sam podpis (nazwy i rozmiary), inna zawartość: wygląda na kopię, ale SHA-256 jej nie potwierdzi.
        for d in [&a, &b] {
            fs::create_dir_all(d.join("Fałszywe")).unwrap();
        }
        fs::write(a.join("Fałszywe/x.jpg"), b"aaaa").unwrap();
        fs::write(b.join("Fałszywe/x.jpg"), b"bbbb").unwrap();
        let ctl = Ctl::default();
        let pending = Pending::new();
        let feed: RefCell<Vec<ScanFeed>> = RefCell::new(vec![]);
        let seen_blocked: RefCell<Vec<usize>> = RefCell::new(vec![]);
        let res = scan_duplicates_feed(&[a.clone(), b.clone()], &ctl, &|_| {}, None, &|f| {
            // Podczas skanu katalogi niesprawdzone jeszcze skanem są zablokowane, sprawdzone (grupa potwierdzona) już nie.
            seen_blocked.borrow_mut().push(pending.blocking(&[a.join("Ślub"), a.join("Fałszywe")]).len());
            feed.borrow_mut().push(f.clone());
        }, &pending)
        .unwrap();
        let feed = feed.into_inner();
        assert_eq!(feed[0].kind, "prelim");
        // Wstępnie: Ślub i Fałszywe (sub jest zagnieżdżony w Ślubie, więc go nie ma).
        assert_eq!(feed[0].groups.len(), 2, "{:?}", feed[0].groups.iter().map(|g| &g.members).collect::<Vec<_>>());
        let resolved: Vec<&ScanFeed> = feed.iter().filter(|f| f.kind == "resolved").collect();
        assert_eq!(resolved.len(), 3, "po jednym zdarzeniu na kandydata (z podfolderem sub)");
        let confirmed: Vec<&ScanGroup> = resolved.iter().flat_map(|f| f.groups.iter()).collect();
        assert_eq!(confirmed.len(), 1, "tylko Ślub jest potwierdzony; sub jest zagnieżdżony, a Fałszywe różni się zawartością");
        assert!(confirmed[0].members.iter().all(|m| m.contains("Ślub")));
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, confirmed[0].id);
        // Pierwsze zdarzenie (prelim): wszystko zablokowane. Ostatnie: nic nie jest już potrzebne skanowi.
        assert!(seen_blocked.borrow()[0] >= 2);
        assert_eq!(*seen_blocked.borrow().last().unwrap(), 0);
        assert!(pending.is_empty());
        // Po wycofaniu się skanu można ruszać katalogi; a katalog spoza skanu nigdy nie jest blokowany.
        assert!(pending.blocking(&[r.join("inny")]).is_empty());
    }

    #[test]
    fn pending_blocks_paths_overlapping_in_both_directions() {
        let r = tmp("pend");
        mk(&r.join("x/kopia"));
        let p = Pending::new();
        p.set(vec![("s".into(), vec![norm(&r.join("x/kopia/sub"))])]);
        // sam katalog, katalog zawierający i katalog wewnątrz
        assert_eq!(p.blocking(&[r.join("x/kopia/sub")]).len(), 1);
        assert_eq!(p.blocking(&[r.join("x/kopia")]).len(), 1);
        assert_eq!(p.blocking(&[r.join("x/kopia/sub/glebiej")]).len(), 1);
        assert!(p.blocking(&[r.join("x/inny")]).is_empty());
        p.resolve("s");
        assert!(p.blocking(&[r.join("x/kopia")]).is_empty());
    }

    #[test]
    fn scan_cancel_returns_error() {
        let r = tmp("scancancel");
        mk(&r.join("a"));
        mk(&r.join("b"));
        let ctl = Ctl::default();
        ctl.set(2);
        assert!(scan_duplicates(&[r.clone()], &ctl, &|_| {}).is_err());
    }

    #[test]
    fn space_levels() {
        assert_eq!(check_space(100, 50).level, "err");
        assert_eq!(check_space(100, 100 + 5).level, "warn");
        assert_eq!(check_space(100, 100 + 20_000_000_000).level, "ok");
    }

    /* ---------- wznowienie po wyłączeniu programu ---------- */

    /// Środowisko z dziennikiem w pamięci. `crash_after`: po tylu zapisanych plikach „zanika prąd” (panika, bez żadnego sprzątania).
    struct R {
        inner: T,
        journal: RefCell<Vec<serde_json::Value>>,
        resume: std::collections::HashMap<usize, OpRec>,
        crash_after: Option<usize>,
    }
    impl R {
        fn new(prior: &[serde_json::Value], crash_after: Option<usize>) -> R {
            R { inner: T::new(DriveKind::Fixed), journal: RefCell::new(prior.to_vec()), resume: store::replay(prior), crash_after }
        }
    }
    impl Env for R {
        fn emit(&self, e: &Event) {
            self.inner.emit(e)
        }
        fn log(&self, l: &str) {
            self.inner.log(l)
        }
        fn is_locked(&self, p: &Path) -> bool {
            self.inner.is_locked(p)
        }
        fn drive_kind(&self, p: &Path) -> DriveKind {
            self.inner.drive_kind(p)
        }
        fn free_space(&self, p: &Path) -> Option<u64> {
            self.inner.free_space(p)
        }
        fn trash(&self, p: &Path) -> Result<(), String> {
            self.inner.trash(p)
        }
        fn retries(&self) -> (u32, Duration) {
            self.inner.retries()
        }
        fn resume_op(&self, i: usize, _src: &str) -> Option<OpRec> {
            self.resume.get(&i).cloned()
        }
        fn checkpoint(&self, rec: serde_json::Value) {
            self.journal.borrow_mut().push(rec);
            if let Some(n) = self.crash_after {
                if self.journal.borrow().iter().filter(|r| r["t"] == "file").count() >= n {
                    panic!("zanik prądu");
                }
            }
        }
    }
    fn mk3(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("a.jpg"), vec![1u8; 2_000_000]).unwrap();
        fs::write(dir.join("b.jpg"), vec![2u8; 1_000_000]).unwrap();
        fs::write(dir.join("c.jpg"), b"ccc").unwrap();
    }
    /// Uruchamia z awarią po `n` plikach i zwraca dziennik, który zostałby na dysku.
    fn crash_run(ops: &[Op], opt: &Options, n: usize) -> Vec<serde_json::Value> {
        let env = R::new(&[], Some(n));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&env, &Ctl::default(), ops, opt)));
        assert!(r.is_err(), "awaria miała przerwać pracę");
        let j = env.journal.borrow().clone();
        j
    }

    #[test]
    fn resume_after_crash_copies_only_what_is_missing_and_releases_source() {
        let r = tmp("wzn1");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk3(&s);
        mk3(&k);
        let ops = [mv(&s, &k)];
        let opt = opts(Some(&d), After::Trash, false);
        let journal = crash_run(&ops, &opt, 2);
        assert!(s.exists(), "po awarii źródło jest nietknięte");
        assert_eq!(journal.iter().filter(|r| r["t"] == "file").count(), 2);
        let env = R::new(&journal, None);
        let rep = run(&env, &Ctl::default(), &ops, &opt).unwrap();
        assert_eq!(rep.results[0].status, "done", "{:?}", rep.results);
        assert!(!s.exists(), "źródło zwolnione dopiero po pełnej weryfikacji");
        assert_eq!(tree_hash(&k, &Ctl::default(), |_| {}).unwrap(), tree_hash(&d.join("kopia"), &Ctl::default(), |_| {}).unwrap());
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "nie powstał drugi katalog docelowy");
        let lines = env.inner.lines.borrow();
        assert_eq!(lines.iter().filter(|l| l.contains("plik_juz_skopiowany")).count(), 2);
        assert_eq!(lines.iter().filter(|l| l.contains("\"op\":\"plik\"")).count(), 1, "tylko brakujący plik kopiowany od nowa");
    }

    #[test]
    fn resume_skips_source_changed_since_and_keeps_original() {
        let r = tmp("wzn2");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk3(&s);
        mk3(&k);
        let ops = [mv(&s, &k)];
        let opt = opts(Some(&d), After::Trash, false);
        let journal = crash_run(&ops, &opt, 1);
        fs::write(s.join("b.jpg"), vec![9u8; 1_000_001]).unwrap(); // plik zmieniony, gdy program był wyłączony
        let env = R::new(&journal, None);
        let rep = run(&env, &Ctl::default(), &ops, &opt).unwrap();
        assert_eq!(rep.results[0].status, "changed");
        assert!(s.join("b.jpg").exists() && s.join("a.jpg").exists(), "oryginał nietknięty");
        assert!(env.inner.trashed.borrow().is_empty());
        assert!(!d.join("kopia").exists(), "niepełna kopia własna posprzątana");
    }

    #[test]
    fn resume_rechecks_earlier_copy_and_recopies_when_it_is_damaged() {
        let r = tmp("wzn3");
        let (s, k, d) = (r.join("kopia"), r.join("orig"), r.join("cel"));
        mk3(&s);
        mk3(&k);
        let ops = [mv(&s, &k)];
        let opt = opts(Some(&d), After::Keep, false);
        let journal = crash_run(&ops, &opt, 1);
        let target = d.join("kopia/a.jpg");
        let mut bad = fs::read(&target).unwrap();
        bad[100] ^= 0xff; // ten sam rozmiar, inna zawartość
        fs::write(&target, bad).unwrap();
        let env = R::new(&journal, None);
        let rep = run(&env, &Ctl::default(), &ops, &opt).unwrap();
        assert_eq!(rep.results[0].status, "done");
        assert!(env.inner.lines.borrow().iter().any(|l| l.contains("kopia_z_poprzedniego_razu_niezgodna")));
        assert_eq!(tree_hash(&s, &Ctl::default(), |_| {}).unwrap(), tree_hash(&d.join("kopia"), &Ctl::default(), |_| {}).unwrap());
    }

    #[test]
    fn resume_skips_finished_operations_whose_source_is_gone() {
        let r = tmp("wzn4");
        let (s1, s2, k, d) = (r.join("k1"), r.join("k2"), r.join("orig"), r.join("cel"));
        mk3(&s1);
        mk3(&s2);
        mk3(&k);
        let ops = [mv(&s1, &k), mv(&s2, &k)];
        let opt = opts(Some(&d), After::Trash, false);
        let journal = crash_run(&ops, &opt, 4); // 3 pliki pierwszej operacji + 1 drugiej
        assert!(!s1.exists() && s2.exists());
        assert!(journal.iter().any(|r| r["t"] == "opdone" && r["i"] == 0));
        let env = R::new(&journal, None);
        let rep = run(&env, &Ctl::default(), &ops, &opt).unwrap();
        assert_eq!(rep.results.len(), 2);
        assert!(rep.results.iter().all(|x| x.status == "done"), "{:?}", rep.results);
        assert!(rep.results[0].message.contains("przed wznowieniem"));
        assert!(!s2.exists());
        assert_eq!(env.inner.trashed.borrow().len(), 1, "druga operacja zwolniła swoje źródło, pierwsza nie była powtarzana");
    }

    #[test]
    fn revalidate_flags_only_changed_or_missing_dirs_and_scan_reuses_cache() {
        let r = tmp("rewal");
        let st = r.join("stan");
        let (a, b, c) = (r.join("a"), r.join("b"), r.join("c"));
        for x in [&a, &b, &c] {
            mk3(x);
        }
        let cache = HashCache::open(&st.join("h.jsonl")).unwrap();
        let ctl = Ctl::default();
        let g = scan_duplicates_cached(&[r.join("a"), r.join("b"), r.join("c")], &ctl, &|_| {}, Some(&cache)).unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].members.len(), 3);
        assert!(cache.len() >= 9);
        assert!(revalidate(&g, &cache).is_empty());
        // po „restarcie” pamięć wraca z pliku i wynik skanu jest ten sam
        drop(cache);
        let cache = HashCache::open(&st.join("h.jsonl")).unwrap();
        let g2 = scan_duplicates_cached(&[r.join("a"), r.join("b"), r.join("c")], &ctl, &|_| {}, Some(&cache)).unwrap();
        assert_eq!(g2[0].id, g[0].id);
        fs::write(b.join("c.jpg"), b"inna dlugosc").unwrap();
        fs::remove_dir_all(&c).unwrap();
        let mut ch = revalidate(&g, &cache);
        ch.sort_by(|x, y| x.path.cmp(&y.path));
        assert_eq!(ch.len(), 2);
        assert_eq!((ch[0].path.as_str(), ch[0].status.as_str()), (b.to_str().unwrap(), "changed"));
        assert_eq!((ch[1].path.as_str(), ch[1].status.as_str()), (c.to_str().unwrap(), "missing"));
    }

    #[test]
    fn scan_pause_blocks_until_resumed() {
        let r = tmp("pauza");
        mk3(&r.join("a"));
        mk3(&r.join("b"));
        let ctl = std::sync::Arc::new(Ctl::default());
        ctl.set(1);
        let c2 = ctl.clone();
        let root = r.clone();
        let h = std::thread::spawn(move || scan_duplicates(&[root], &c2, &|_| {}));
        std::thread::sleep(Duration::from_millis(400));
        assert!(!h.is_finished(), "wstrzymany skan stoi");
        ctl.set(0);
        assert_eq!(h.join().unwrap().unwrap().len(), 1);
    }

    #[test]
    fn trees_from_two_disks_keep_order_and_match_single_hashing() {
        let r = tmp("tory");
        let dirs: Vec<PathBuf> = (0..5).map(|i| r.join(format!("k{i}"))).collect();
        for (i, d) in dirs.iter().enumerate() {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join("a.jpg"), vec![i as u8; 5000]).unwrap();
        }
        let ctl = Ctl::default();
        let jobs: Vec<(PathBuf, &Path)> = dirs.iter().enumerate().map(|(i, d)| (PathBuf::from(if i % 2 == 0 { "D" } else { "E" }), d.as_path())).collect();
        let mut bytes = [0u64; 5];
        let out = hash_trees(&jobs, &ctl, None, |i, n| bytes[i] += n);
        for (d, o) in dirs.iter().zip(&out) {
            assert_eq!(o.as_ref().unwrap(), &tree_hash_with(d, &ctl, |_| {}, None).unwrap());
        }
        assert!(bytes.iter().all(|b| *b >= 5000), "{bytes:?}");
        ctl.set(2);
        assert!(hash_trees(&jobs, &ctl, None, |_, _| {}).iter().all(|o| o.is_err()));
    }
}
