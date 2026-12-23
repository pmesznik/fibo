//! Trwały zapis stanu Porządków na dysku: można wyłączyć komputer lub program w dowolnej chwili i wrócić do pracy.
//! Bez Tauri i bez sieci (jak `diskops_core`), więc testowalny osobno.
//!
//! Trzy pliki w katalogu stanu:
//! * `sesja.json`: wybrane miejsca, wynik skanu, wybory użytkownika (np. co zaznaczono), zlecone przenoszenie. Zapis atomowy (plik tymczasowy, `fsync`, zmiana nazwy),
//!   więc po awarii zawsze jest cały stary albo cały nowy plik, nigdy połowa.
//! * `hasze.jsonl`: pamięć sum SHA-256 plików (ścieżka, rozmiar, czas modyfikacji, suma). Dopisywana na bieżąco. Plik, który nie zmienił rozmiaru ani czasu,
//!   nie jest czytany drugi raz, a zmieniony jest wykrywany sam (inny rozmiar lub czas). Ostatnia, urwana linia jest ignorowana.
//! * `postep.jsonl`: dziennik przenoszenia: plan każdego katalogu (pliki, rozmiary, czasy) i każdy plik skopiowany oraz zweryfikowany (z sumą).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::diskops_core::{Op, Options, ScanGroup};

/// Zapis atomowy: tymczasowy plik obok, zapis na dysk, potem zmiana nazwy na docelową.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// Po zaniku prądu ostatnia linia może być urwana: zaczynamy nowy wpis od nowej linii, żeby go nie skleić z resztką.
pub(crate) fn ensure_newline(path: &Path) {
    use std::io::{Read, Seek, SeekFrom};
    if let Ok(mut f) = File::open(path) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len > 0 && f.seek(SeekFrom::Start(len - 1)).is_ok() {
            let mut b = [0u8; 1];
            if f.read_exact(&mut b).is_ok() && b[0] != b'\n' {
                if let Ok(mut w) = OpenOptions::new().append(true).open(path) {
                    let _ = w.write_all(b"\n");
                }
            }
        }
    }
}

/* ---------- pamięć sum plików ---------- */

type Entry = (u64, i64, String);

pub struct HashCache {
    map: Mutex<HashMap<String, Entry>>,
    out: Mutex<Option<BufWriter<File>>>,
    pending: Mutex<u32>,
}

impl HashCache {
    /// Bez zapisu na dysk (testy, tryby bez stanu).
    pub fn memory() -> HashCache {
        HashCache { map: Mutex::new(HashMap::new()), out: Mutex::new(None), pending: Mutex::new(0) }
    }

    /// Wczytuje zapisane sumy (późniejszy wpis dla tej samej ścieżki wygrywa) i otwiera plik do dopisywania.
    pub fn open(path: &Path) -> io::Result<HashCache> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let mut map: HashMap<String, Entry> = HashMap::new();
        let mut lines = 0usize;
        if let Ok(f) = File::open(path) {
            for l in BufReader::new(f).lines().map_while(Result::ok) {
                lines += 1;
                if let Ok(v) = serde_json::from_str::<Value>(&l) {
                    if let (Some(p), Some(s), Some(m), Some(h)) = (v["p"].as_str(), v["s"].as_u64(), v["m"].as_i64(), v["h"].as_str()) {
                        map.insert(p.to_string(), (s, m, h.to_string()));
                    }
                }
            }
        }
        // Zbyt dużo nadpisanych wpisów: przepisujemy plik atomowo, żeby nie rósł bez końca.
        if lines > map.len() * 2 + 1000 {
            let mut buf = String::new();
            for (p, (s, m, h)) in &map {
                buf.push_str(&json!({"p": p, "s": s, "m": m, "h": h}).to_string());
                buf.push('\n');
            }
            write_atomic(path, buf.as_bytes())?;
        }
        ensure_newline(path);
        let f = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(HashCache { map: Mutex::new(map), out: Mutex::new(Some(BufWriter::new(f))), pending: Mutex::new(0) })
    }

    /// Suma pliku, jeśli ścieżka, rozmiar i czas modyfikacji zgadzają się z zapisem.
    pub fn get(&self, path: &str, size: u64, mtime: i64) -> Option<String> {
        let m = self.map.lock().unwrap_or_else(|e| e.into_inner());
        m.get(path).filter(|(s, t, _)| *s == size && *t == mtime).map(|e| e.2.clone())
    }

    pub fn put(&self, path: &str, size: u64, mtime: i64, sha: &str) {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_string(), (size, mtime, sha.to_string()));
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = out.as_mut() {
            let _ = writeln!(w, "{}", json!({"p": path, "s": size, "m": mtime, "h": sha}));
            let mut n = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            *n += 1;
            if *n >= 32 {
                *n = 0;
                let _ = w.flush();
                let _ = w.get_ref().sync_data();
            }
        }
    }

    /// Zapis na dysk (po każdym zakończonym etapie i przy wstrzymaniu).
    pub fn flush(&self) {
        if let Some(w) = self.out.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = w.flush();
            let _ = w.get_ref().sync_data();
        }
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

impl Drop for HashCache {
    fn drop(&mut self) {
        self.flush();
    }
}

/* ---------- sesja ---------- */

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RunSpec {
    pub ops: Vec<Op>,
    pub options: Options,
    pub started: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub version: u32,
    pub saved_at: i64,
    /// Dyski i foldery wybrane do przeszukania.
    pub roots: Vec<String>,
    pub scan_done: bool,
    pub groups: Vec<ScanGroup>,
    /// Wybory użytkownika w interfejsie (zaznaczenia, kopie, które zostają, miejsce docelowe): dla programu nieprzezroczyste.
    pub ui: Value,
    pub run: Option<RunSpec>,
}

pub const VERSION: u32 = 1;

pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }
    pub fn session_path(&self) -> PathBuf {
        self.dir.join("sesja.json")
    }
    pub fn cache_path(&self) -> PathBuf {
        self.dir.join("hasze.jsonl")
    }
    pub fn progress_path(&self) -> PathBuf {
        self.dir.join("postep.jsonl")
    }

    /// Brak pliku albo plik nieczytelny lub z nowszej wersji: `None` (nie przerywa pracy programu).
    pub fn load(&self) -> Option<Session> {
        let s: Session = serde_json::from_slice(&fs::read(self.session_path()).ok()?).ok()?;
        (s.version == VERSION).then_some(s)
    }

    pub fn save(&self, s: &Session) -> io::Result<()> {
        let mut s = s.clone();
        s.version = VERSION;
        s.saved_at = crate::diskops_core::now();
        write_atomic(&self.session_path(), serde_json::to_string(&s)?.as_bytes())
    }

    pub fn update(&self, f: impl FnOnce(&mut Session)) -> io::Result<()> {
        let mut s = self.load().unwrap_or_default();
        f(&mut s);
        self.save(&s)
    }

    /// Kasuje sesję i dziennik przenoszenia. Pamięć sum zostaje: to tylko odczyty, przyspiesza kolejne skany.
    pub fn clear(&self) {
        let _ = fs::remove_file(self.session_path());
        let _ = fs::remove_file(self.progress_path());
    }

    pub fn clear_progress(&self) {
        let _ = fs::remove_file(self.progress_path());
    }

    pub fn open_cache(&self) -> HashCache {
        HashCache::open(&self.cache_path()).unwrap_or_else(|_| HashCache::memory())
    }

    pub fn records(&self) -> Vec<Value> {
        read_records(&self.progress_path())
    }
}

/* ---------- dziennik przenoszenia ---------- */

pub struct Journal {
    f: Mutex<File>,
}

impl Journal {
    /// Dopisuje do istniejącego dziennika (wznowienie) albo zaczyna nowy (`fresh`).
    pub fn open(path: &Path, fresh: bool) -> io::Result<Journal> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let mut o = OpenOptions::new();
        o.create(true);
        if fresh {
            o.write(true).truncate(true);
        } else {
            ensure_newline(path);
            o.append(true);
        }
        Ok(Journal { f: Mutex::new(o.open(path)?) })
    }

    /// Każdy wpis trafia na dysk od razu: po zaniku prądu plik jest co najwyżej o jeden wpis krótszy.
    pub fn append(&self, rec: &Value) {
        if let Ok(mut f) = self.f.lock() {
            let _ = writeln!(f, "{rec}");
            let _ = f.flush();
            let _ = f.sync_data();
        }
    }
}

/// Wpisy dziennika; urwana (niepełna) linia na końcu jest pomijana.
pub fn read_records(path: &Path) -> Vec<Value> {
    match File::open(path) {
        Ok(f) => BufReader::new(f).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()).collect(),
        Err(_) => Vec::new(),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileRec {
    pub size: u64,
    pub mtime: i64,
    pub sha: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DoneRec {
    pub status: String,
    pub message: String,
    pub bytes: u64,
    pub files: u64,
    pub dest: Option<String>,
}

/// Co dziennik wie o jednej operacji: katalog docelowy, plan plików (rozmiar i czas modyfikacji na początku), pliki już skopiowane i zweryfikowane, wynik.
#[derive(Clone, Debug, Default)]
pub struct OpRec {
    pub src: String,
    pub dest: Option<String>,
    pub plan: Option<Vec<(String, u64, i64)>>,
    pub files: HashMap<String, FileRec>,
    pub done: Option<DoneRec>,
}

/// Klucz pliku w dzienniku: ścieżka względna z ukośnikami `/`.
pub fn rel_key(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub fn rec_op(i: usize, src: &str, dest: &str) -> Value {
    json!({"t": "op", "i": i, "src": src, "dest": dest})
}
pub fn rec_plan(i: usize, files: &[(String, u64, i64)]) -> Value {
    json!({"t": "plan", "i": i, "files": files.iter().map(|(r, s, m)| json!([r, s, m])).collect::<Vec<_>>()})
}
pub fn rec_file(i: usize, rel: &str, size: u64, mtime: i64, sha: &str) -> Value {
    json!({"t": "file", "i": i, "rel": rel, "size": size, "mtime": mtime, "sha": sha})
}
pub fn rec_done(i: usize, d: &DoneRec) -> Value {
    json!({"t": "opdone", "i": i, "status": d.status, "message": d.message, "bytes": d.bytes, "files": d.files, "dest": d.dest})
}

/// Odtwarza stan operacji z dziennika. Wpis „op” dla tego samego numeru zaczyna operację od nowa.
pub fn replay(records: &[Value]) -> HashMap<usize, OpRec> {
    let mut m: HashMap<usize, OpRec> = HashMap::new();
    for r in records {
        let Some(i) = r["i"].as_u64().map(|x| x as usize) else { continue };
        match r["t"].as_str() {
            Some("op") => {
                m.insert(i, OpRec { src: r["src"].as_str().unwrap_or("").into(), dest: r["dest"].as_str().map(String::from), ..Default::default() });
            }
            Some("plan") => {
                if let Some(o) = m.get_mut(&i) {
                    o.plan = r["files"].as_array().map(|a| a.iter().filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_u64()?, x[2].as_i64()?))).collect());
                }
            }
            Some("file") => {
                if let (Some(o), Some(rel)) = (m.get_mut(&i), r["rel"].as_str()) {
                    o.files.insert(rel.to_string(), FileRec { size: r["size"].as_u64().unwrap_or(0), mtime: r["mtime"].as_i64().unwrap_or(0), sha: r["sha"].as_str().unwrap_or("").into() });
                }
            }
            Some("opdone") => {
                let o = m.entry(i).or_default();
                o.done = Some(DoneRec {
                    status: r["status"].as_str().unwrap_or("failed").into(),
                    message: r["message"].as_str().unwrap_or("").into(),
                    bytes: r["bytes"].as_u64().unwrap_or(0),
                    files: r["files"].as_u64().unwrap_or(0),
                    dest: r["dest"].as_str().map(String::from),
                });
            }
            _ => {}
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fibo-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let d = tmp("atomic");
        let p = d.join("a.json");
        write_atomic(&p, b"1").unwrap();
        write_atomic(&p, b"22").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"22");
        assert!(!d.join("a.json.tmp").exists());
    }

    #[test]
    fn hash_cache_survives_restart_and_detects_change() {
        let d = tmp("cache");
        let p = d.join("h.jsonl");
        {
            let c = HashCache::open(&p).unwrap();
            c.put("Z:/a.jpg", 10, 100, "aaa");
            c.put("Z:/b.jpg", 20, 200, "bbb");
        } // Drop zapisuje
        // symulacja urwanej linii po zaniku prądu
        OpenOptions::new().append(true).open(&p).unwrap().write_all(b"{\"p\":\"Z:/c.jpg\",\"s\":1").unwrap();
        let c = HashCache::open(&p).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c.get("Z:/a.jpg", 10, 100).as_deref(), Some("aaa"));
        assert_eq!(c.get("Z:/a.jpg", 11, 100), None, "inny rozmiar = zmieniony");
        assert_eq!(c.get("Z:/a.jpg", 10, 101), None, "inny czas = zmieniony");
        assert_eq!(c.get("Z:/c.jpg", 1, 0), None);
    }

    #[test]
    fn session_roundtrip_and_corrupt_file_is_ignored() {
        let d = tmp("sess");
        let st = Store::new(d.clone());
        assert!(st.load().is_none());
        st.update(|s| {
            s.roots = vec!["Z:\\".into()];
            s.scan_done = true;
            s.ui = json!({"sel": ["Z:\\a"]});
        })
        .unwrap();
        let s = st.load().unwrap();
        assert_eq!(s.roots, vec!["Z:\\"]);
        assert!(s.scan_done && s.saved_at > 0);
        assert_eq!(s.ui["sel"][0], "Z:\\a");
        fs::write(st.session_path(), b"{ nie json").unwrap();
        assert!(st.load().is_none());
    }

    #[test]
    fn journal_replay_rebuilds_state_and_skips_torn_tail() {
        let d = tmp("journal");
        let p = d.join("postep.jsonl");
        let j = Journal::open(&p, true).unwrap();
        j.append(&rec_op(0, "Z:\\a", "D:\\out\\a"));
        j.append(&rec_plan(0, &[("x.jpg".into(), 5, 50), ("s/y.jpg".into(), 6, 60)]));
        j.append(&rec_file(0, "x.jpg", 5, 50, "sha1"));
        j.append(&rec_op(1, "Z:\\b", "D:\\out\\b"));
        j.append(&rec_done(1, &DoneRec { status: "done".into(), message: "ok".into(), bytes: 9, files: 2, dest: Some("D:\\out\\b".into()) }));
        drop(j);
        OpenOptions::new().append(true).open(&p).unwrap().write_all(b"{\"t\":\"file\",\"i\":0,\"rel\":\"s/y").unwrap();
        let m = replay(&read_records(&p));
        let a = &m[&0];
        assert_eq!(a.dest.as_deref(), Some("D:\\out\\a"));
        assert_eq!(a.plan.as_ref().unwrap().len(), 2);
        assert_eq!(a.files.len(), 1);
        assert_eq!(a.files["x.jpg"].sha, "sha1");
        assert!(a.done.is_none());
        assert_eq!(m[&1].done.as_ref().unwrap().status, "done");
        // dopisywanie po wznowieniu nie kasuje poprzednich wpisów
        let j = Journal::open(&p, false).unwrap();
        j.append(&rec_file(0, "s/y.jpg", 6, 60, "sha2"));
        let m = replay(&read_records(&p));
        assert_eq!(m[&0].files.len(), 2, "urwana linia zostaje poza, nowy wpis dopisany od nowej linii");
    }
}
