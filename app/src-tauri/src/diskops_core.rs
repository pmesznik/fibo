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
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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

#[derive(Deserialize, Clone, Debug)]
pub struct Op {
    pub source: String,
    /// Katalog, który zostaje (kopia o tej samej zawartości).
    pub keeper: String,
    pub action: Action,
}

#[derive(Deserialize, Clone, Debug)]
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
pub fn tree_hash(dir: &Path, ctl: &Ctl, mut progress: impl FnMut(u64)) -> Result<String, String> {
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
        let sum = hash_file(&dir.join(&f.rel), ctl, &mut progress)?;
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
    let any_move = ops.iter().any(|o| o.action == Action::Move);
    if ops.is_empty() {
        err("Pusta lista", "Nie wskazano żadnych katalogów.".into());
    }
    for o in ops {
        let (s, k) = (Path::new(&o.source), Path::new(&o.keeper));
        if !s.is_dir() {
            err("Brak katalogu", format!("Katalog nie istnieje albo jest niedostępny: {}", s.display()));
            continue;
        }
        if !k.is_dir() {
            err("Brak kopii, która zostaje", format!("Nie ma katalogu, który miał zostać: {}", k.display()));
            continue;
        }
        if norm(s) == norm(k) || is_inside(s, k) || is_inside(k, s) {
            err("Zagnieżdżone katalogi", format!("„{}” i „{}” nie są osobnymi kopiami.", s.display(), k.display()));
        }
        if env.is_locked(s) {
            err("Folder chroniony", format!("Folder jest chroniony przed zmianami: {}", s.display()));
        }
        if o.action == Action::Trash && env.drive_kind(s) != DriveKind::Fixed {
            err("Brak Kosza", format!("Dysk {} nie ma Kosza Windows, więc „do Kosza” skasowałoby pliki od razu.", volume_root(s).display()));
        }
        if o.action == Action::Delete && opt.confirm.as_deref().map(|c| c.trim().to_uppercase()) != Some("USUŃ".into()) {
            err("Brak potwierdzenia", "Trwałe usunięcie wymaga wpisania słowa USUŃ.".into());
        }
        match dir_size(s) {
            Ok((sz, _)) => need += sz,
            Err(e) => err("Nie mogę odczytać", format!("{}: {e}", s.display())),
        }
        if let Ok(t) = walk_tree(s) {
            if let Some(x) = t.odd.first() {
                err("Dowiązania w katalogu", format!("„{}” zawiera element, którego nie przenosimy bezpiecznie (dowiązanie lub plik specjalny): {}", s.display(), x.display()));
            }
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
            let (sa, kb) = (Path::new(&a.source), Path::new(&b.keeper));
            if is_inside(sa, kb) || is_inside(kb, sa) {
                err("Kopia, która zostaje, jest usuwana", format!("„{}” jest zaznaczony do zwolnienia, a „{}” ma zostać jako jego kopia.", sa.display(), kb.display()));
            }
            if i < j && (norm(sa) == norm(Path::new(&b.source)) || is_inside(sa, Path::new(&b.source)) || is_inside(Path::new(&b.source), sa)) {
                err("Powtórzony katalog", format!("Katalog „{}” jest na liście więcej niż raz albo zawiera inny z listy.", sa.display()));
            }
        }
    }
    if let Some(d) = &opt.dest_dir {
        if any_move {
            for o in ops {
                if is_inside(Path::new(d), Path::new(&o.source)) {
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
                let move_need: u64 = ops.iter().filter(|o| o.action == Action::Move).filter_map(|o| dir_size(Path::new(&o.source)).ok()).map(|x| x.0).sum();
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
    let (checks, _space, _need) = preflight(env, ops, opt);
    if let Some(c) = checks.iter().find(|c| c.level == "err") {
        jlog(env, serde_json::json!({"op": "odmowa", "powod": c.title, "tekst": c.text}));
        return Err(format!("{}: {}", c.title, c.text));
    }
    jlog(env, serde_json::json!({"op": "start", "ilosc": ops.len(), "tryb_probny": opt.dry_run}));
    let sizes: Vec<(u64, u64)> = ops.iter().map(|o| dir_size(Path::new(&o.source)).unwrap_or((0, 0))).collect();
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
        let res = one(env, ctl, o, opt, &leaf, &mut p);
        match res {
            Ok(r) => {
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
            Err(e) => {
                jlog(env, serde_json::json!({"op": "blad", "zrodlo": o.source, "tekst": e}));
                report.results.push(OpResult { source: o.source.clone(), status: "failed".into(), message: e, ..Default::default() });
            }
        }
    }
    p.ev.phase = "done".into();
    p.push(true);
    jlog(env, serde_json::json!({"op": "koniec", "przerwano": report.aborted, "bajty": report.bytes_done}));
    Ok(report)
}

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
                    return Err(format!("{what}: {e}"));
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

fn one(env: &dyn Env, ctl: &Ctl, o: &Op, opt: &Options, leaf: &str, p: &mut Progress) -> Result<OpResult, String> {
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
        let dest = unique_dir(Path::new(opt.dest_dir.as_deref().unwrap()), leaf);
        fs::create_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        res.dest = Some(dest.display().to_string());
        // Katalog docelowy jest nowy (unique_dir), więc w razie przerwania lub błędu można go w całości usunąć: nic cudzego tam nie ma.
        let r = move_tree(env, ctl, src, &dest, &files, &dirs, p, bytes, &mut res, o);
        match r {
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
    let a = tree_hash(src, ctl, |n| {
        p.ev.verified += n / 2;
        p.push(false)
    })?;
    let b = tree_hash(keeper, ctl, |n| {
        p.ev.verified += n / 2;
        p.push(false)
    })?;
    if a != b {
        res.status = "failed".into();
        res.message = "zawartość różni się od kopii, która zostaje, więc nic nie usunięto".into();
        jlog(env, serde_json::json!({"op": "rozne", "zrodlo": o.source, "keeper": o.keeper}));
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
fn move_tree(env: &dyn Env, ctl: &Ctl, src: &Path, dest: &Path, files: &[FileEntry], dirs: &[PathBuf], p: &mut Progress, bytes: u64, res: &mut OpResult, o: &Op) -> Result<bool, String> {
    for d in dirs {
        fs::create_dir_all(dest.join(d)).map_err(|e| e.to_string())?;
    }
    jlog(env, serde_json::json!({"op": "kopiowanie", "zrodlo": o.source, "cel": dest.display().to_string(), "pliki": files.len(), "bajty": bytes}));
    for f in files {
        let (from, to) = (src.join(&f.rel), dest.join(&f.rel));
        let (c0, v0) = (p.ev.copied, p.ev.verified);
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


/* ===== Skan duplikatów katalogów po ścieżkach (bez biblioteki) ===== */

#[derive(Serialize, Clone, Debug)]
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
    // Kandydaci: ten sam podpis, co najmniej dwa miejsca. Korzenie skanu nie są kandydatami do usunięcia, jeśli leżą jeden w drugim (to ta sama zawartość).
    let mut by: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
    for (i, d) in infos.iter().enumerate() {
        by.entry(d.sig.clone()).or_default().push(i);
    }
    let cands: Vec<Vec<usize>> = by.into_values().filter(|v| v.len() > 1).collect();
    let total: u64 = cands.iter().flat_map(|g| g.iter()).map(|&i| infos[i].bytes).sum();
    ev.phase = "hash".into();
    ev.total = total;
    emit(&ev);
    let mut confirmed: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
    let mut done = 0u64;
    for g in &cands {
        for &i in g {
            ev.current = infos[i].path.display().to_string();
            let mut last = ev.done;
            let h = match tree_hash(&infos[i].path, ctl, |n| {
                done += n;
                ev.done = done;
                if done - last > 64 << 20 {
                    last = done;
                    emit(&ev);
                }
            }) {
                Ok(h) => h,
                Err(e) if e == "przerwano" => return Err(e),
                Err(_) => continue, // nieczytelny lub z dowiązaniami: bez ryzyka pomijamy
            };
            confirmed.entry(format!("{}:{h}", infos[i].sig)).or_default().push(i);
        }
    }
    let mut groups: Vec<(String, Vec<usize>)> = confirmed.into_iter().filter(|(_, v)| v.len() > 1).collect();
    // Katalogi zagnieżdżone w powielonym katalogu (podfoldery kopii) nie są osobnymi duplikatami.
    let member_paths: Vec<(usize, Vec<PathBuf>)> = groups.iter().enumerate().map(|(gi, (_, v))| (gi, v.iter().map(|&i| norm(&infos[i].path)).collect())).collect();
    let nested = |gi: usize| -> bool {
        let mine = &member_paths[gi].1;
        member_paths.iter().any(|(hj, others)| {
            *hj != gi && mine.iter().all(|m| others.iter().any(|o| m != o && m.starts_with(o)))
        })
    };
    let drop: Vec<bool> = (0..groups.len()).map(nested).collect();
    let mut i = 0;
    groups.retain(|_| {
        i += 1;
        !drop[i - 1]
    });
    let mut out: Vec<ScanGroup> = groups
        .into_iter()
        .map(|(id, v)| {
            let mut members: Vec<String> = v.iter().map(|&i| infos[i].path.display().to_string()).collect();
            members.sort();
            ScanGroup { id, files: infos[v[0]].files, bytes: infos[v[0]].bytes, members }
        })
        .collect();
    out.sort_by(|a, b| (b.bytes * (b.members.len() as u64 - 1)).cmp(&(a.bytes * (a.members.len() as u64 - 1))));
    ev.phase = "done".into();
    emit(&ev);
    Ok(out)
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
    }
    impl T {
        fn new(kind: DriveKind) -> T {
            T { events: RefCell::new(vec![]), lines: RefCell::new(vec![]), kind, locked: vec![], free: 1 << 50, trashed: RefCell::new(vec![]) }
        }
    }
    impl Env for T {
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
    fn trash_action_refused_without_recycle_bin() {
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
}
