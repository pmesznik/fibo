//! Księga dysków i Mapa kopii: rdzeń bez Tauri (testowalny w zwykłym crate).
//!
//! Księga to stały, offline'owy spis zdjęć i filmów z dysków (dysk, ścieżka, rozmiar, czas, odcisk, SHA-256, odcisk podobieństwa) zapisany w SQLite.
//! Dysk skanujemy, gdy jest podłączony, a po odłączeniu spis zostaje. Mapa kopii liczy z księgi, ile identycznych kopii ma każde zdjęcie i na ilu dyskach,
//! a `guard_files` pilnuje, żeby nikt nie usunął OSTATNIEJ kopii.
//!
//! Szybkość bez utraty jakości (to jest sedno przy setkach tysięcy plików na ~8 dyskach):
//! 1. Plik niezmieniony od ostatniego skanu (ten sam rozmiar i czas) nie jest czytany wcale.
//! 2. Nowy plik dostaje najpierw tani odcisk: rozmiar plus po 64 KB z początku, środka i końca (małe pliki są czytane w całości, bo to to samo co SHA-256).
//!    Różny odcisk to na pewno różna zawartość, więc plik z unikalnym (rozmiar, odcisk) nie ma kopii i NIE trzeba go czytać w całości.
//! 3. Pełny SHA-256 liczymy tylko dla kandydatów, czyli plików o tym samym rozmiarze i odcisku co jakiś inny plik w księdze.
//!    Kopią jest wyłącznie plik o tym samym pełnym SHA-256 (odcisk sam niczego nie potwierdza).
//! 4. Czytanie równolegle (liczba wątków zależy od rodzaju dysku: dysk sieciowy i zewnętrzny talerzowy 1–2, SSD więcej), zapisy do SQLite w transakcjach.
//! 5. Przerwanie, odłączenie dysku lub zamknięcie programu niczego nie psuje: zapisane wpisy zostają i skan wznawia się od miejsca przerwania.
//!
//! Zasady: tylko odczyt plików, nic do internetu, pliki „tylko w chmurze” nie są pobierane, a wpisy księgi znikają dopiero po pełnym, czystym skanie.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Instant, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::diskops_core::{hash_file, now, Ctl};
use crate::geo_core::{ext_kind, skip_dir, Kind};

/* ===== Dyski ===== */

/// Dysk (wolumin) tak, jak go widzi system. `id` nie zależy od litery: numer seryjny woluminu albo, gdy go brak, etykieta z rozmiarem.
#[derive(Clone, Debug, Serialize)]
pub struct Volume {
    pub id: String,
    pub label: String,
    pub fs: String,
    pub total: u64,
    /// Korzeń woluminu w tej chwili („Z:\”, „/mnt/foto”).
    pub mount: PathBuf,
}

/// Środowisko dysków dostarcza wołający (prawdziwy system albo atrapa w testach).
pub trait Vols {
    /// Wolumin, na którym leży ścieżka (None, gdy dysku nie ma).
    fn volume_of(&self, p: &Path) -> Option<Volume>;
    /// Dyski podłączone w tej chwili.
    fn mounts(&self) -> Vec<Volume>;
    /// Plik tylko w chmurze (placeholder pCloud, OneDrive, Dropbox, Dysk Google): odczyt pobrałby go.
    fn cloud_only(&self, md: &fs::Metadata) -> bool;
    /// Ile plików czytać naraz z tego dysku (dysk sieciowy i talerzowy zewnętrzny: mało, SSD: więcej).
    fn parallelism(&self, _v: &Volume) -> usize {
        2
    }
    /// Ile plików czytać naraz W CAŁOŚCI. Dysk talerzowy przy kilku długich odczytach naraz skacze głowicą i zwalnia, więc tam jeden po drugim.
    fn full_reads(&self, v: &Volume) -> usize {
        self.parallelism(v)
    }
}

/// Klucz ścieżki względnej: w Windows wielkość liter nie ma znaczenia.
fn key_of(rel: &str) -> String {
    if cfg!(windows) {
        rel.to_lowercase()
    } else {
        rel.to_string()
    }
}

/// Ścieżka względna wobec korzenia dysku, zawsze z ukośnikami `/`.
fn rel_of(p: &Path, mount: &Path) -> Option<String> {
    let r = p.strip_prefix(mount).ok()?;
    Some(r.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/"))
}

fn abs_of(mount: &Path, rel: &str) -> PathBuf {
    let mut p = mount.to_path_buf();
    for part in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p
}

fn secs(md: &fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/* ===== Odciski ===== */

/// Do tego rozmiaru czytamy plik w całości (SHA-256 od razu), bo tani odcisk nie oszczędzałby nic.
pub const SMALL: u64 = 256 * 1024;
const SAMPLE: u64 = 64 * 1024;

/// Wynik czytania jednego pliku.
struct Fp {
    size: u64,
    mtime: i64,
    qh: String,
    /// Pełny SHA-256 (tylko małe pliki; duże dopiero po potwierdzeniu kandydatów).
    sha: Option<String>,
    stable: bool,
    read: u64,
}

/// Tani odcisk: rozmiar plus początek, środek i koniec. Różny odcisk = na pewno różna zawartość.
fn fingerprint(path: &Path, ctl: &Ctl) -> Result<Fp, String> {
    let before = fs::metadata(path).map_err(|e| e.to_string())?;
    let (size, mtime) = (before.len(), secs(&before));
    let (qh, sha, read) = if size <= SMALL {
        let mut n = 0u64;
        let h = hash_file(path, ctl, |b| n += b)?;
        (h.clone(), Some(h), n)
    } else {
        let mut f = fs::File::open(path).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        h.update(size.to_le_bytes());
        let mut buf = vec![0u8; SAMPLE as usize];
        let mut read = 0u64;
        for off in [0, size / 2 - SAMPLE / 2, size - SAMPLE] {
            f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            f.read_exact(&mut buf).map_err(|e| e.to_string())?;
            h.update(&buf);
            read += SAMPLE;
        }
        (hex(&h.finalize()), None, read)
    };
    let after = fs::metadata(path).map_err(|e| e.to_string())?;
    let stable = after.len() == size && secs(&after) == mtime;
    Ok(Fp { size: after.len(), mtime: secs(&after), qh, sha, stable, read })
}

/* ===== Baza ===== */

pub struct Book {
    path: PathBuf,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS disks(
  id TEXT PRIMARY KEY, name TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', fs TEXT NOT NULL DEFAULT '', total INTEGER NOT NULL DEFAULT 0,
  mount TEXT NOT NULL DEFAULT '', last_seen INTEGER NOT NULL DEFAULT 0, last_scan INTEGER, complete INTEGER NOT NULL DEFAULT 0, stats TEXT
);
-- qh: tani odcisk (rozmiar + próbki), sha: pełny SHA-256 (może być pusty, dopóki plik nie jest kandydatem do kopii), ph: odcisk podobieństwa,
-- cls: 0 nieznany, 1 jedyny egzemplarz, 2 kopie tylko na jednym dysku, 3 kopie na wielu dyskach, 4 do potwierdzenia; nd: na ilu dyskach jest ta zawartość.
CREATE TABLE IF NOT EXISTS files(
  disk TEXT NOT NULL, rel TEXT NOT NULL, disp TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
  qh TEXT, sha TEXT, ph INTEGER, cloud INTEGER NOT NULL DEFAULT 0, kind INTEGER NOT NULL DEFAULT 0,
  cls INTEGER NOT NULL DEFAULT 0, nd INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(disk, rel)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS files_q ON files(size, qh) WHERE qh IS NOT NULL;
CREATE INDEX IF NOT EXISTS files_sha ON files(sha) WHERE sha IS NOT NULL;
CREATE INDEX IF NOT EXISTS files_cls ON files(cls, size);
";

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct DiskRow {
    pub id: String,
    pub name: String,
    pub label: String,
    pub fs: String,
    pub total: u64,
    pub mount: String,
    pub last_seen: i64,
    pub last_scan: Option<i64>,
    /// Ostatni skan objął cały dysk i przeszedł bez błędów (księga zna ten dysk w całości).
    pub complete: bool,
    pub files: u64,
    pub bytes: u64,
    /// Pliki z odciskiem (sprawdzone); reszta to głównie pliki tylko w chmurze.
    pub checked: u64,
    pub unchecked: u64,
    pub cloud: u64,
    /// Zdjęcia, których jedyny znany egzemplarz leży na tym dysku.
    pub unique_files: u64,
    pub unique_bytes: u64,
    /// Pliki czekające na potwierdzenie kopii (ten sam odcisk co inny plik, ale bez pełnego SHA-256, bo dysk był odłączony).
    pub unresolved: u64,
    /// Statystyki ostatniego skanu (JSON: czasy, odczytane bajty).
    pub stats: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Bucket {
    pub groups: u64,
    pub files: u64,
    /// Rozmiar jednego egzemplarza każdej grupy.
    pub bytes: u64,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct MapSummary {
    /// Zdjęcia w jednym egzemplarzu: najbardziej zagrożone.
    pub single: Bucket,
    /// Są kopie, ale wszystkie na jednym dysku (awaria tego dysku zabiera wszystko).
    pub one_disk: Bucket,
    /// Kopie na co najmniej dwóch dyskach.
    pub multi: Bucket,
    /// Ile zdjęć jest na 1, 2, 3 i 4 lub więcej dyskach.
    pub by_disks: Vec<u64>,
    /// Pliki o tym samym odcisku co inne, czekające na pełny SHA-256 (potrzebny podłączony dysk). Nie liczą się jako kopie ani jako jedyne.
    pub unresolved: u64,
    /// Pliki bez odcisku (tylko w chmurze, nieczytelne, zmieniane w trakcie skanu).
    pub unchecked: u64,
    pub unchecked_cloud: u64,
    pub files: u64,
    pub disks: u64,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SingleRow {
    pub disk: String,
    pub disk_name: String,
    pub rel: String,
    pub size: u64,
    pub mtime: i64,
    /// Ile podobnych (nie identycznych) zdjęć jest na innych dyskach: wskazówka, nie kopia.
    pub similar: u32,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CopyRow {
    pub disk: String,
    pub disk_name: String,
    pub rel: String,
    pub size: u64,
    pub mtime: i64,
    /// Zgodny pełny SHA-256 (false: tylko ten sam odcisk, czeka na potwierdzenie).
    pub confirmed: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FoundRow {
    pub disk: String,
    pub disk_name: String,
    pub rel: String,
    pub size: u64,
    pub mtime: i64,
    pub photo: bool,
    /// Na ilu dyskach jest ta zawartość (0: jeszcze niepoliczone).
    pub disks: u32,
}

/// Odległość Hamminga odcisków, do której zdjęcia uznajemy za podobne (z 64 bitów).
pub const SIMILAR_DISTANCE: u32 = 6;

fn e2s(e: rusqlite::Error) -> String {
    e.to_string()
}

impl Book {
    pub fn open(path: &Path) -> Result<Book, String> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let b = Book { path: path.to_path_buf() };
        b.conn()?.execute_batch(SCHEMA).map_err(e2s)?;
        Ok(b)
    }

    /// Otwiera księgę z ochroną przed uszkodzeniem: gdy plik jest uszkodzony, odkłada go na bok (`.uszkodzona-<czas>`, nic nie kasujemy),
    /// przywraca ostatnią kopię zapasową (`.bak`), a gdy jej nie ma, zaczyna od pustej księgi (skan odtworzy ją z dysków). Zwraca też komunikat dla użytkownika.
    pub fn open_safe(path: &Path) -> Result<(Book, Option<String>), String> {
        let healthy = |p: &Path| -> bool {
            let Ok(b) = Book::open(p) else { return false };
            b.conn().and_then(|c| c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)).map_err(e2s)).map_or(false, |s| s == "ok")
        };
        if !path.exists() || healthy(path) {
            return Ok((Book::open(path)?, None));
        }
        let bad = PathBuf::from(format!("{}.uszkodzona-{}", path.display(), now()));
        fs::rename(path, &bad).map_err(|e| format!("Księga dysków jest uszkodzona i nie mogę jej odłożyć: {e}"))?;
        for ext in ["-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{ext}", path.display()));
        }
        let bak = PathBuf::from(format!("{}.bak", path.display()));
        if bak.exists() && healthy(&bak) {
            fs::copy(&bak, path).map_err(|e| e.to_string())?;
            return Ok((Book::open(path)?, Some(format!("Księga dysków była uszkodzona. Przywrócono ostatnią kopię zapasową; uszkodzony plik zostawiono jako {}. Przeskanuj dyski, żeby ją odświeżyć.", bad.display()))));
        }
        Ok((Book::open(path)?, Some(format!("Księga dysków była uszkodzona i nie ma kopii zapasowej, więc zaczynamy od pustej (uszkodzony plik zostawiono jako {}). Twoje zdjęcia nie ucierpiały; przeskanuj dyski, żeby odbudować księgę.", bad.display()))))
    }

    /// Kopia zapasowa spójna w każdej chwili (`VACUUM INTO` do pliku tymczasowego, potem zmiana nazwy): plik `.bak` obok księgi.
    pub fn backup(&self) -> Result<(), String> {
        let bak = format!("{}.bak", self.path.display());
        let tmp = format!("{bak}.tmp");
        let _ = fs::remove_file(&tmp);
        self.conn()?.execute("VACUUM INTO ?1", [&tmp]).map_err(e2s)?;
        fs::rename(&tmp, &bak).map_err(|e| e.to_string())
    }

    /// Osobne połączenie na wątek (skan zapisuje, interfejs czyta: tryb WAL pozwala na jedno i drugie naraz).
    fn conn(&self) -> Result<Connection, String> {
        let c = Connection::open(&self.path).map_err(e2s)?;
        c.busy_timeout(std::time::Duration::from_secs(15)).map_err(e2s)?;
        let _: String = c.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).map_err(e2s)?;
        c.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA cache_size=-65536;").map_err(e2s)?;
        Ok(c)
    }

    pub fn set_name(&self, disk: &str, name: &str) -> Result<(), String> {
        let n = name.trim();
        if n.is_empty() {
            return Err("Nazwa dysku nie może być pusta".into());
        }
        self.conn()?.execute("UPDATE disks SET name=?2 WHERE id=?1", params![disk, n]).map_err(e2s)?;
        Ok(())
    }

    /// Usuwa dysk z księgi (tylko wpisy księgi; żadnego pliku na dysku).
    pub fn forget(&self, disk: &str) -> Result<(), String> {
        let c = self.conn()?;
        c.execute("DELETE FROM files WHERE disk=?1", [disk]).map_err(e2s)?;
        c.execute("DELETE FROM disks WHERE id=?1", [disk]).map_err(e2s)?;
        drop(c);
        self.recompute()?;
        Ok(())
    }

    /// Przelicza klasy zdjęć (jedyny egzemplarz, kopie na jednym dysku, na wielu, do potwierdzenia) w jednym przejściu po indeksie (rozmiar, odcisk).
    /// Zapisuje tylko to, co się zmieniło.
    pub fn recompute(&self) -> Result<u64, String> {
        let c = self.conn()?;
        c.execute("UPDATE files SET cls=0, nd=0 WHERE qh IS NULL AND (cls!=0 OR nd!=0)", []).map_err(e2s)?;
        struct R {
            disk: String,
            rel: String,
            sha: Option<String>,
            cls: i64,
            nd: i64,
        }
        let mut updates: Vec<(String, String, i64, i64)> = Vec::new();
        let flush_group = |g: &mut Vec<R>, updates: &mut Vec<(String, String, i64, i64)>| {
            if g.is_empty() {
                return;
            }
            let mut set = |r: &R, cls: i64, nd: i64| {
                if r.cls != cls || r.nd != nd {
                    updates.push((r.disk.clone(), r.rel.clone(), cls, nd));
                }
            };
            if g.len() == 1 {
                set(&g[0], 1, 1);
            } else {
                let unresolved = g.iter().any(|r| r.sha.is_none());
                let mut by: HashMap<&str, Vec<usize>> = HashMap::new();
                for (i, r) in g.iter().enumerate() {
                    if let Some(s) = &r.sha {
                        by.entry(s.as_str()).or_default().push(i);
                    }
                }
                for r in g.iter().filter(|r| r.sha.is_none()) {
                    set(r, 4, 0);
                }
                for idx in by.values() {
                    let disks: HashSet<&str> = idx.iter().map(|&i| g[i].disk.as_str()).collect();
                    for &i in idx {
                        if idx.len() >= 2 {
                            set(&g[i], if disks.len() >= 2 { 3 } else { 2 }, disks.len() as i64);
                        } else if unresolved {
                            set(&g[i], 4, 0);
                        } else {
                            set(&g[i], 1, 1);
                        }
                    }
                }
            }
            g.clear();
        };
        {
            let mut st = c.prepare("SELECT disk, rel, sha, cls, nd, size, qh FROM files WHERE qh IS NOT NULL ORDER BY size, qh").map_err(e2s)?;
            let mut q = st.query([]).map_err(e2s)?;
            let mut g: Vec<R> = Vec::new();
            let mut key: Option<(i64, String)> = None;
            while let Some(r) = q.next().map_err(e2s)? {
                let k = (r.get::<_, i64>(5).map_err(e2s)?, r.get::<_, String>(6).map_err(e2s)?);
                if key.as_ref() != Some(&k) {
                    flush_group(&mut g, &mut updates);
                    key = Some(k);
                }
                g.push(R { disk: r.get(0).map_err(e2s)?, rel: r.get(1).map_err(e2s)?, sha: r.get(2).map_err(e2s)?, cls: r.get(3).map_err(e2s)?, nd: r.get(4).map_err(e2s)? });
            }
            flush_group(&mut g, &mut updates);
        }
        drop(c);
        let c = self.conn()?;
        for chunk in updates.chunks(20_000) {
            c.execute_batch("BEGIN").map_err(e2s)?;
            {
                let mut st = c.prepare("UPDATE files SET cls=?3, nd=?4 WHERE disk=?1 AND rel=?2").map_err(e2s)?;
                for (d, r, cls, nd) in chunk {
                    st.execute(params![d, r, cls, nd]).map_err(e2s)?;
                }
            }
            c.execute_batch("COMMIT").map_err(e2s)?;
        }
        Ok(updates.len() as u64)
    }

    /// Same identyfikatory i ostatnie ścieżki dysków (bez liczenia plików, które przy dużej księdze trwa).
    pub fn disk_mounts(&self) -> Result<Vec<(String, PathBuf)>, String> {
        let c = self.conn()?;
        let mut st = c.prepare("SELECT id, mount FROM disks").map_err(e2s)?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, PathBuf::from(r.get::<_, String>(1)?)))).map_err(e2s)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(e2s)
    }

    /// Znacznik zmiany spisu: dysk, czas ostatniego skanu i liczba plików (tylko dla podanych dysków).
    pub fn stamp(&self, disks: &[String]) -> Result<String, String> {
        let c = self.conn()?;
        let mut out = Vec::new();
        for d in disks {
            let scan: Option<Option<i64>> = c.query_row("SELECT last_scan FROM disks WHERE id=?1", [d], |r| r.get(0)).optional().map_err(e2s)?;
            out.push(match scan {
                None => format!("{d}:?"),
                Some(t) => format!("{d}:{}:{}", t.unwrap_or(0), c.query_row("SELECT COUNT(*) FROM files WHERE disk=?1", [d], |r| r.get::<_, i64>(0)).map_err(e2s)?),
            });
        }
        Ok(out.join("|"))
    }

    pub fn disks(&self) -> Result<Vec<DiskRow>, String> {
        let c = self.conn()?;
        let mut uniq: HashMap<String, (u64, u64)> = HashMap::new();
        {
            let mut st = c.prepare("SELECT disk, COUNT(*), COALESCE(SUM(size),0) FROM files WHERE cls=1 GROUP BY disk").map_err(e2s)?;
            for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64))).map_err(e2s)? {
                let (d, n, b) = r.map_err(e2s)?;
                uniq.insert(d, (n, b));
            }
        }
        let mut st = c
            .prepare(
                "SELECT d.id, d.name, d.label, d.fs, d.total, d.mount, d.last_seen, d.last_scan, d.complete, d.stats,
                        COUNT(f.rel), COALESCE(SUM(f.size),0), COALESCE(SUM(f.qh IS NOT NULL),0), COALESCE(SUM(f.cloud),0), COALESCE(SUM(f.cls=4),0)
                 FROM disks d LEFT JOIN files f ON f.disk = d.id GROUP BY d.id ORDER BY d.name COLLATE NOCASE",
            )
            .map_err(e2s)?;
        let rows = st
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let files = r.get::<_, i64>(10)? as u64;
                let checked = r.get::<_, i64>(12)? as u64;
                Ok(DiskRow {
                    name: r.get(1)?,
                    label: r.get(2)?,
                    fs: r.get(3)?,
                    total: r.get::<_, i64>(4)? as u64,
                    mount: r.get(5)?,
                    last_seen: r.get(6)?,
                    last_scan: r.get(7)?,
                    complete: r.get::<_, i64>(8)? != 0,
                    stats: r.get(9)?,
                    files,
                    bytes: r.get::<_, i64>(11)? as u64,
                    checked,
                    unchecked: files - checked,
                    cloud: r.get::<_, i64>(13)? as u64,
                    unresolved: r.get::<_, i64>(14)? as u64,
                    unique_files: uniq.get(&id).map_or(0, |x| x.0),
                    unique_bytes: uniq.get(&id).map_or(0, |x| x.1),
                    id,
                })
            })
            .map_err(e2s)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(e2s)
    }

    /// Spis plików wskazanych dysków (do planowania porządków): wyświetlana ścieżka, rozmiar, czas, pełny SHA-256 (jeśli potwierdzony), zaślepka z chmury.
    pub fn inventory(&self, disks: &[String]) -> Result<Vec<crate::pelny_core::FileRec>, String> {
        let c = self.conn()?;
        let mut out = Vec::new();
        let mut st = c.prepare("SELECT disp, size, mtime, sha, cloud FROM files WHERE disk=?1 ORDER BY rel").map_err(e2s)?;
        for d in disks {
            let rows = st
                .query_map([d], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, i64>(4)? != 0)))
                .map_err(e2s)?;
            for r in rows {
                let (rel, size, mtime, sha, cloud) = r.map_err(e2s)?;
                out.push(crate::pelny_core::FileRec { disk: d.clone(), rel, size, mtime, sha, cloud });
            }
        }
        Ok(out)
    }

    pub fn summary(&self) -> Result<MapSummary, String> {
        let c = self.conn()?;
        let one = |sql: &str| -> Result<u64, String> { c.query_row(sql, [], |r| r.get::<_, i64>(0)).map(|x| x as u64).map_err(e2s) };
        let mut s = MapSummary::default();
        s.single = Bucket { groups: one("SELECT COUNT(*) FROM files WHERE cls=1")?, files: 0, bytes: one("SELECT COALESCE(SUM(size),0) FROM files WHERE cls=1")? };
        s.single.files = s.single.groups;
        for (cls, b) in [(2, &mut s.one_disk), (3, &mut s.multi)] {
            b.groups = one(&format!("SELECT COUNT(DISTINCT sha) FROM files WHERE cls={cls}"))?;
            b.files = one(&format!("SELECT COUNT(*) FROM files WHERE cls={cls}"))?;
            b.bytes = one(&format!("SELECT COALESCE(SUM(sz),0) FROM (SELECT MAX(size) sz FROM files WHERE cls={cls} GROUP BY sha)"))?;
        }
        s.by_disks = vec![s.single.groups + s.one_disk.groups, 0, 0, 0];
        let mut st = c.prepare("SELECT nd, COUNT(DISTINCT sha) FROM files WHERE cls=3 GROUP BY nd").map_err(e2s)?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64))).map_err(e2s)? {
            let (nd, n) = r.map_err(e2s)?;
            s.by_disks[(nd as usize).clamp(2, 4) - 1] += n;
        }
        s.unresolved = one("SELECT COUNT(*) FROM files WHERE cls=4")?;
        s.unchecked = one("SELECT COUNT(*) FROM files WHERE qh IS NULL")?;
        s.unchecked_cloud = one("SELECT COUNT(*) FROM files WHERE qh IS NULL AND cloud=1")?;
        s.files = one("SELECT COUNT(*) FROM files")?;
        s.disks = one("SELECT COUNT(*) FROM disks")?;
        Ok(s)
    }

    /// Zdjęcia w jednym egzemplarzu (opcjonalnie tylko z jednego dysku), największe pierwsze.
    pub fn singles(&self, disk: Option<&str>, limit: usize, offset: usize) -> Result<Vec<SingleRow>, String> {
        let c = self.conn()?;
        let mut st = c
            .prepare("SELECT f.disk, d.name, f.disp, f.size, f.mtime, f.ph FROM files f JOIN disks d ON d.id=f.disk WHERE f.cls=1 AND (?1 IS NULL OR f.disk=?1) ORDER BY f.size DESC, f.disp LIMIT ?2 OFFSET ?3")
            .map_err(e2s)?;
        let rows: Vec<(SingleRow, Option<i64>)> = st
            .query_map(params![disk, limit as i64, offset as i64], |r| Ok((SingleRow { disk: r.get(0)?, disk_name: r.get(1)?, rel: r.get(2)?, size: r.get::<_, i64>(3)? as u64, mtime: r.get(4)?, similar: 0 }, r.get::<_, Option<i64>>(5)?)))
            .map_err(e2s)?
            .collect::<Result<_, _>>()
            .map_err(e2s)?;
        drop(st);
        // Podobne zdjęcia na innych dyskach: jedno przejście po odciskach dla całej strony.
        let wanted: Vec<(String, i64)> = rows.iter().filter_map(|(r, ph)| ph.map(|p| (r.disk.clone(), p))).collect();
        let mut near = vec![0u32; wanted.len()];
        if !wanted.is_empty() {
            let mut st = c.prepare("SELECT disk, ph FROM files WHERE ph IS NOT NULL").map_err(e2s)?;
            let mut q = st.query([]).map_err(e2s)?;
            while let Some(r) = q.next().map_err(e2s)? {
                let (d, p): (String, i64) = (r.get(0).map_err(e2s)?, r.get(1).map_err(e2s)?);
                for (i, (wd, wp)) in wanted.iter().enumerate() {
                    if *wd != d && ((*wp ^ p) as u64).count_ones() <= SIMILAR_DISTANCE {
                        near[i] += 1;
                    }
                }
            }
        }
        let mut k = 0;
        Ok(rows
            .into_iter()
            .map(|(mut r, ph)| {
                if ph.is_some() {
                    r.similar = near[k];
                    k += 1;
                }
                r
            })
            .collect())
    }

    /// Szukanie w księdze po nazwie i ścieżce (wszystkie słowa, bez wielkości liter i polskich znaków), także na dyskach odłączonych. Tylko odczyt.
    /// kind: 1 zdjęcia, 2 filmy, inne wartości wszystko; from/to: czas pliku (sekundy, włącznie).
    pub fn search(&self, query: &str, disk: Option<&str>, kind: u8, from: Option<i64>, to: Option<i64>, limit: usize, offset: usize) -> Result<Vec<FoundRow>, String> {
        let words: Vec<String> = crate::geo_core::fold(query).split_whitespace().map(String::from).collect();
        if words.is_empty() && disk.is_none() && from.is_none() && to.is_none() && kind == 0 {
            return Ok(vec![]);
        }
        let c = self.conn()?;
        let mut st = c
            .prepare("SELECT f.disk, d.name, f.disp, f.size, f.mtime, f.kind, f.nd FROM files f JOIN disks d ON d.id=f.disk WHERE (?1 IS NULL OR f.disk=?1) AND f.mtime>=?2 AND f.mtime<=?3 AND (?4=0 OR f.kind=(?4=1)) ORDER BY f.mtime DESC, f.disp")
            .map_err(e2s)?;
        let mut q = st.query(params![disk, from.unwrap_or(i64::MIN), to.unwrap_or(i64::MAX), kind as i64]).map_err(e2s)?;
        let (mut out, mut skipped) = (Vec::new(), 0usize);
        while let Some(r) = q.next().map_err(e2s)? {
            let disp: String = r.get(2).map_err(e2s)?;
            let low = crate::geo_core::fold(&disp);
            if !words.iter().all(|w| low.contains(w.as_str())) {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            out.push(FoundRow { disk: r.get(0).map_err(e2s)?, disk_name: r.get(1).map_err(e2s)?, rel: disp, size: r.get::<_, i64>(3).map_err(e2s)? as u64, mtime: r.get(4).map_err(e2s)?, photo: r.get::<_, i64>(5).map_err(e2s)? != 0, disks: r.get::<_, i64>(6).map_err(e2s)? as u32 });
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Wszystkie znane kopie pliku: ten sam pełny SHA-256 (potwierdzone) albo ten sam odcisk (czeka na potwierdzenie).
    pub fn copies_of(&self, disk: &str, rel: &str) -> Result<Vec<CopyRow>, String> {
        let c = self.conn()?;
        let me: Option<(i64, Option<String>, Option<String>)> =
            c.query_row("SELECT size, qh, sha FROM files WHERE disk=?1 AND rel=?2", params![disk, key_of(rel)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(e2s)?;
        let Some((size, Some(qh), sha)) = me else { return Ok(vec![]) };
        let mut st = c
            .prepare("SELECT f.disk, d.name, f.disp, f.size, f.mtime, f.sha FROM files f JOIN disks d ON d.id=f.disk WHERE f.size=?1 AND f.qh=?2 AND (f.sha=?3 OR f.sha IS NULL OR ?3 IS NULL) ORDER BY d.name, f.disp")
            .map_err(e2s)?;
        let rows = st
            .query_map(params![size, qh, sha], |r| Ok(CopyRow { disk: r.get(0)?, disk_name: r.get(1)?, rel: r.get(2)?, size: r.get::<_, i64>(3)? as u64, mtime: r.get(4)?, confirmed: r.get::<_, Option<String>>(5)?.is_some() }))
            .map_err(e2s)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(e2s)
    }
}

/* ===== Skan ===== */

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct BookEvent {
    /// list, read, confirm, save
    pub phase: String,
    pub disk: String,
    pub disk_name: String,
    /// Który dysk z kolejki i ile ich jest.
    pub item: usize,
    pub items: usize,
    pub done: u64,
    pub total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Pełny, czysty skan: zniknięte pliki usunięte z księgi.
    Done,
    /// Skan doszedł do końca, ale część folderów była nieczytelna: nic nie usuwano z księgi.
    Partial,
    /// Przerwany przyciskiem: zapisano to, co zdążono, nic nie usunięto.
    Cancelled,
    /// Dysk odłączył się w trakcie: zapisano to, co zdążono, można wznowić po podłączeniu.
    Offline,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScanOutcome {
    pub disk: String,
    pub disk_name: String,
    pub status: Status,
    pub files: u64,
    pub bytes: u64,
    pub added: u64,
    pub changed: u64,
    pub unchanged: u64,
    /// Pliki tylko w chmurze: zapisane bez odcisku, nie pobierane.
    pub cloud: u64,
    pub unreadable: u64,
    pub read_errors: u64,
    /// Zmieniły się w trakcie czytania: bez odcisku do następnego skanu.
    pub unstable: u64,
    /// Wpisy usunięte z księgi, bo ich plików już nie ma (tylko po pełnym, czystym skanie).
    pub removed: u64,
    /// Bajty naprawdę przeczytane z dysku i bajty, których czytać nie było trzeba (pliki niezmienione i duże pliki znane z odcisku).
    pub read_bytes: u64,
    pub skipped_bytes: u64,
    pub list_secs: f64,
    pub read_secs: f64,
    pub message: String,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScanSummary {
    pub disks: Vec<ScanOutcome>,
    /// Pliki, którym policzono pełny SHA-256, bo miały kandydata na kopię, i ile bajtów to kosztowało.
    pub confirmed: u64,
    pub confirm_bytes: u64,
    pub confirm_secs: f64,
    pub recompute_secs: f64,
    pub total_secs: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ScanOpts {
    /// Licz odciski podobieństwa zdjęć (wolniej).
    pub with_ph: bool,
}

#[derive(Clone)]
struct Old {
    size: u64,
    mtime: i64,
    qh: Option<String>,
    ph: Option<i64>,
}

struct Found {
    path: PathBuf,
    rel: String,
    size: u64,
    mtime: i64,
    cloud: bool,
    photo: bool,
}

fn online(vols: &dyn Vols, id: &str, roots: &[PathBuf]) -> bool {
    roots.iter().all(|r| r.exists()) && vols.volume_of(&roots[0]).map_or(false, |v| v.id == id)
}

fn gate(ctl: &Ctl) -> Result<(), String> {
    loop {
        match ctl.get() {
            2 => return Err("przerwano".into()),
            1 => std::thread::sleep(std::time::Duration::from_millis(150)),
            _ => return Ok(()),
        }
    }
}

/// Wynik pracy jednego wątku czytającego.
struct Done {
    i: usize,
    fp: Result<Fp, String>,
    ph: Option<i64>,
    /// Plik już miał odcisk, liczono tylko odcisk podobieństwa.
    ph_only: bool,
}

fn upsert(tx: &Connection, disk: &str, key: &str, f: &Found, size: u64, mtime: i64, qh: Option<&str>, sha: Option<&str>, ph: Option<i64>) -> Result<(), String> {
    tx.execute(
        "INSERT INTO files(disk,rel,disp,size,mtime,qh,sha,ph,cloud,kind) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(disk,rel) DO UPDATE SET disp=?3, size=?4, mtime=?5, qh=?6, sha=?7, ph=?8, cloud=?9, kind=?10",
        params![disk, key, f.rel, size as i64, mtime, qh, sha, ph, f.cloud as i64, f.photo as i64],
    )
    .map_err(e2s)?;
    Ok(())
}

/// Skanuje wskazane foldery jednego dysku do księgi. Wszystkie `roots` muszą leżeć na dysku `vol`.
/// `ph` liczy odcisk podobieństwa zdjęcia (dostarcza wołający, bo wymaga dekodera obrazów).
pub fn scan_disk(book: &Book, vols: &dyn Vols, vol: &Volume, roots: &[PathBuf], ctl: &Ctl, opts: &ScanOpts, ph: &(dyn Fn(&Path) -> Option<u64> + Sync), emit: &(dyn Fn(&BookEvent) + Sync), pos: (usize, usize)) -> Result<ScanOutcome, String> {
    let conn = book.conn()?;
    let t = now();
    let name = conn.query_row("SELECT name FROM disks WHERE id=?1", [&vol.id], |r| r.get::<_, String>(0)).optional().map_err(e2s)?;
    let name = name.unwrap_or_else(|| if vol.label.is_empty() { vol.mount.display().to_string() } else { format!("{} ({})", vol.label, vol.mount.display().to_string().trim_end_matches(['\\', '/'])) });
    conn.execute(
        "INSERT INTO disks(id,name,label,fs,total,mount,last_seen) VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(id) DO UPDATE SET label=?3, fs=?4, total=?5, mount=?6, last_seen=?7",
        params![vol.id, name, vol.label, vol.fs, vol.total as i64, vol.mount.display().to_string(), t],
    )
    .map_err(e2s)?;
    let mut out = ScanOutcome {
        disk: vol.id.clone(), disk_name: name.clone(), status: Status::Done, files: 0, bytes: 0, added: 0, changed: 0, unchanged: 0, cloud: 0, unreadable: 0, read_errors: 0, unstable: 0, removed: 0,
        read_bytes: 0, skipped_bytes: 0, list_secs: 0.0, read_secs: 0.0, message: String::new(),
    };
    let ev = |phase: &str, done: u64, total: u64, bd: u64, bt: u64, cur: &str| BookEvent { phase: phase.into(), disk: vol.id.clone(), disk_name: name.clone(), item: pos.0, items: pos.1, done, total, bytes_done: bd, bytes_total: bt, current: cur.into() };
    let finish = |conn: &Connection, out: &mut ScanOutcome, st: Status, msg: &str| {
        out.status = st;
        out.message = msg.into();
        let _ = conn.execute("UPDATE disks SET complete=0, last_seen=?2, stats=?3 WHERE id=?1", params![out.disk, now(), serde_json::to_string(&*out).ok()]);
    };
    const OFFLINE_LIST: &str = "Dysk odłączył się w trakcie przeglądania. Zapisane wcześniej wpisy zostały nietknięte.";

    /* 1. Spis plików na dysku (bez czytania zawartości). */
    let t_list = Instant::now();
    let mut found: Vec<Found> = Vec::new();
    for r in roots {
        let walker = walkdir::WalkDir::new(r).follow_links(false).sort_by_file_name().into_iter().filter_entry(|e| !(e.file_type().is_dir() && skip_dir(&e.file_name().to_string_lossy())));
        for e in walker {
            if let Err(m) = gate(ctl) {
                finish(&conn, &mut out, Status::Cancelled, &m);
                return Ok(out);
            }
            let e = match e {
                Ok(e) => e,
                Err(_) => {
                    out.unreadable += 1;
                    continue;
                }
            };
            if !e.file_type().is_file() {
                continue;
            }
            let Some(kind) = ext_kind(e.path()) else { continue };
            let Ok(md) = e.metadata() else {
                out.unreadable += 1;
                continue;
            };
            let Some(rel) = rel_of(e.path(), &vol.mount) else { continue };
            found.push(Found { path: e.path().to_path_buf(), rel, size: md.len(), mtime: secs(&md), cloud: vols.cloud_only(&md), photo: kind == Kind::Photo });
            if found.len() % 500 == 0 {
                emit(&ev("list", found.len() as u64, 0, 0, 0, &e.path().parent().map(|p| p.display().to_string()).unwrap_or_default()));
                if !online(vols, &vol.id, roots) {
                    finish(&conn, &mut out, Status::Offline, OFFLINE_LIST);
                    return Ok(out);
                }
            }
        }
    }
    out.list_secs = t_list.elapsed().as_secs_f64();
    // Błędy odczytu mogły wynikać z odłączenia dysku: wtedy to nie jest „nieczytelny folder”, tylko brak dysku.
    if !online(vols, &vol.id, roots) {
        finish(&conn, &mut out, Status::Offline, OFFLINE_LIST);
        return Ok(out);
    }

    /* 2. Co już wiemy o tym dysku i co trzeba przeczytać. */
    let mut old: HashMap<String, Old> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT rel,size,mtime,qh,ph FROM files WHERE disk=?1").map_err(e2s)?;
        let rows = st.query_map([&vol.id], |r| Ok((r.get::<_, String>(0)?, Old { size: r.get::<_, i64>(1)? as u64, mtime: r.get(2)?, qh: r.get(3)?, ph: r.get(4)? }))).map_err(e2s)?;
        for r in rows {
            let (k, v) = r.map_err(e2s)?;
            old.insert(k, v);
        }
    }
    out.files = found.len() as u64;
    out.bytes = found.iter().map(|f| f.size).sum();
    let mut seen: HashSet<String> = HashSet::with_capacity(found.len());
    let mut jobs: Vec<(usize, bool)> = Vec::new();
    let mut cloud_rows: Vec<usize> = Vec::new();
    for (i, f) in found.iter().enumerate() {
        let key = key_of(&f.rel);
        seen.insert(key.clone());
        let prev = old.get(&key);
        let same = prev.map_or(false, |o| o.size == f.size && o.mtime == f.mtime);
        if f.cloud {
            out.cloud += 1;
            cloud_rows.push(i);
            if prev.is_none() {
                out.added += 1;
            } else if !same {
                out.changed += 1;
            } else {
                out.unchanged += 1;
            }
        } else if same && prev.unwrap().qh.is_some() {
            out.unchanged += 1;
            out.skipped_bytes += f.size;
            if opts.with_ph && f.photo && prev.unwrap().ph.is_none() {
                jobs.push((i, true));
            }
        } else {
            if prev.is_none() {
                out.added += 1;
            } else {
                out.changed += 1;
            }
            jobs.push((i, false));
        }
    }
    let jobs_total = jobs.len() as u64;
    let bytes_total: u64 = jobs.iter().map(|&(i, _)| found[i].size).sum();

    /* 3. Pliki tylko w chmurze: wpis bez odcisku (nie pobieramy), a jeśli się nie zmienił, zostaje to, co o nim wiemy. */
    {
        let tx = &conn;
        tx.execute_batch("BEGIN").map_err(e2s)?;
        for &i in &cloud_rows {
            let f = &found[i];
            let key = key_of(&f.rel);
            let same = old.get(&key).map_or(false, |o| o.size == f.size && o.mtime == f.mtime);
            if same {
                tx.execute("UPDATE files SET cloud=1, disp=?3 WHERE disk=?1 AND rel=?2", params![vol.id, key, f.rel]).map_err(e2s)?;
            } else {
                upsert(tx, &vol.id, &key, f, f.size, f.mtime, None, None, None)?;
            }
        }
        tx.execute_batch("COMMIT").map_err(e2s)?;
    }

    /* 4. Czytanie równolegle: wątki robocze liczą odciski, jeden wątek zapisuje wyniki partiami w transakcjach. */
    let t_read = Instant::now();
    let workers = vols.parallelism(vol).clamp(1, 8);
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let read_bytes = AtomicU64::new(0);
    let (tx_ch, rx_ch) = mpsc::sync_channel::<Done>(workers * 8);
    let mut verdict: Option<(Status, String)> = None;
    let mut done_n = 0u64;
    let mut done_bytes = 0u64;
    conn.execute_batch("BEGIN").map_err(e2s)?;
    let dbtx = &conn;
    let mut pending = 0;
    let mut last_emit = Instant::now();
    std::thread::scope(|sc| {
        for _ in 0..workers {
            let (tx, found, jobs, next, stop, read_bytes) = (tx_ch.clone(), &found, &jobs, &next, &stop, &read_bytes);
            sc.spawn(move || loop {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let n = next.fetch_add(1, Ordering::SeqCst);
                let Some(&(i, ph_only)) = jobs.get(n) else { return };
                if gate(ctl).is_err() {
                    let _ = tx.send(Done { i, fp: Err("przerwano".into()), ph: None, ph_only });
                    return;
                }
                let f = &found[i];
                let fp = if ph_only { Ok(Fp { size: f.size, mtime: f.mtime, qh: String::new(), sha: None, stable: true, read: 0 }) } else { fingerprint(&f.path, ctl) };
                if let Ok(x) = &fp {
                    read_bytes.fetch_add(x.read, Ordering::Relaxed);
                }
                let phv = match &fp {
                    Ok(x) if x.stable && opts.with_ph && f.photo => ph(&f.path).map(|h| h as i64),
                    _ => None,
                };
                if tx.send(Done { i, fp, ph: phv, ph_only }).is_err() {
                    return;
                }
            });
        }
        drop(tx_ch);
        while let Ok(d) = rx_ch.recv() {
            let f = &found[d.i];
            let key = key_of(&f.rel);
            done_n += 1;
            done_bytes += f.size;
            match d.fp {
                Ok(fp) if d.ph_only => {
                    let _ = fp;
                    if let Some(h) = d.ph {
                        let _ = dbtx.execute("UPDATE files SET ph=?3 WHERE disk=?1 AND rel=?2", params![vol.id, key, h]);
                        pending += 1;
                    }
                }
                Ok(fp) if fp.stable => {
                    let _ = upsert(dbtx, &vol.id, &key, f, fp.size, fp.mtime, Some(&fp.qh), fp.sha.as_deref(), d.ph);
                    pending += 1;
                }
                Ok(fp) => {
                    // Zmienił się w trakcie czytania: zapisujemy nowy stan bez odcisku, następny skan przeczyta go jeszcze raz.
                    out.unstable += 1;
                    let _ = upsert(dbtx, &vol.id, &key, f, fp.size, fp.mtime, None, None, None);
                    pending += 1;
                }
                Err(m) if m == "przerwano" => {
                    stop.store(true, Ordering::SeqCst);
                    verdict.get_or_insert((Status::Cancelled, "Przerwano: zapisano to, co zdążono; nic nie usunięto z księgi.".into()));
                }
                Err(_) => {
                    if !online(vols, &vol.id, roots) {
                        stop.store(true, Ordering::SeqCst);
                        verdict.get_or_insert((Status::Offline, "Dysk odłączył się w trakcie czytania. Zapisano to, co zdążono; po podłączeniu skan wznowi się od miejsca przerwania.".into()));
                    } else {
                        out.read_errors += 1;
                    }
                }
            }
            if pending >= 200 {
                pending = 0;
                if dbtx.execute_batch("COMMIT; BEGIN").is_err() {
                    stop.store(true, Ordering::SeqCst);
                }
                if !online(vols, &vol.id, roots) {
                    stop.store(true, Ordering::SeqCst);
                    verdict.get_or_insert((Status::Offline, "Dysk odłączył się w trakcie skanu. Zapisano to, co zdążono; po podłączeniu skan wznowi się od miejsca przerwania.".into()));
                }
            }
            if last_emit.elapsed().as_millis() > 400 {
                last_emit = Instant::now();
                emit(&ev("read", done_n, jobs_total, done_bytes, bytes_total, &f.path.display().to_string()));
            }
        }
    });
    let _ = conn.execute_batch("COMMIT");
    out.read_bytes = read_bytes.load(Ordering::Relaxed);
    out.skipped_bytes += bytes_total.saturating_sub(out.read_bytes);
    out.read_secs = t_read.elapsed().as_secs_f64();
    if let Some((st, m)) = verdict {
        finish(&conn, &mut out, st, &m);
        return Ok(out);
    }

    /* 5. Zamknięcie: sprzątanie wpisów po plikach, których już nie ma, tylko po pełnym i czystym skanie. */
    emit(&ev("save", out.files, out.files, done_bytes, bytes_total, ""));
    if !online(vols, &vol.id, roots) {
        finish(&conn, &mut out, Status::Offline, "Dysk odłączył się tuż przed końcem skanu. Nic nie usunięto z księgi.");
        return Ok(out);
    }
    let clean = out.unreadable == 0;
    if clean {
        let prefixes: Vec<String> = roots.iter().filter_map(|r| rel_of(r, &vol.mount)).map(|r| key_of(&r)).collect();
        let under_scanned = |k: &str| prefixes.iter().any(|p| p.is_empty() || k == p || k.starts_with(&format!("{p}/")));
        let gone: Vec<&String> = old.keys().filter(|k| under_scanned(k) && !seen.contains(*k)).collect();
        conn.execute_batch("BEGIN").map_err(e2s)?;
        for k in &gone {
            conn.execute("DELETE FROM files WHERE disk=?1 AND rel=?2", params![vol.id, k]).map_err(e2s)?;
        }
        conn.execute_batch("COMMIT").map_err(e2s)?;
        out.removed = gone.len() as u64;
    }
    // „Cały dysk znany” tylko wtedy, gdy skan objął cały dysk.
    let whole = roots.iter().any(|r| rel_of(r, &vol.mount).map_or(false, |x| x.is_empty()));
    if !clean {
        out.status = Status::Partial;
        out.message = format!("Nie udało się wejść do {} folderów lub plików. Niczego nie usunięto z księgi.", out.unreadable);
    }
    conn.execute("UPDATE disks SET last_scan=?2, last_seen=?2, complete=?3, stats=?4 WHERE id=?1", params![vol.id, now(), (clean && whole) as i64, serde_json::to_string(&out).ok()]).map_err(e2s)?;
    Ok(out)
}

/// Pełny SHA-256 dla kandydatów na kopie: plików z tym samym rozmiarem i odciskiem co inny plik w księdze, których sumy jeszcze nie ma.
/// Dotyczy tylko dysków podłączonych teraz (pliki sprawdzamy na żywo: rozmiar i czas muszą zgadzać się z księgą).
/// Każdy dysk ma własną kolejkę i własne wątki, więc dyski czytają się jednocześnie, a nie jeden po drugim.
pub fn confirm(book: &Book, vols: &dyn Vols, ctl: &Ctl, emit: &(dyn Fn(&BookEvent) + Sync)) -> Result<(u64, u64, Status), String> {
    let volumes = vols.mounts();
    let mounts: HashMap<String, PathBuf> = volumes.iter().map(|v| (v.id.clone(), v.mount.clone())).collect();
    let c = book.conn()?;
    let mut cands: Vec<(String, String, PathBuf, u64, i64)> = Vec::new();
    {
        let mut st = c
            .prepare(
                "SELECT f.disk, f.rel, f.disp, f.size, f.mtime FROM files f WHERE f.sha IS NULL AND f.qh IS NOT NULL AND f.cloud=0 AND
                 EXISTS(SELECT 1 FROM files g WHERE g.size=f.size AND g.qh=f.qh AND NOT (g.disk=f.disk AND g.rel=f.rel)) ORDER BY f.disk, f.rel",
            )
            .map_err(e2s)?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)? as u64, r.get::<_, i64>(4)?))).map_err(e2s)?;
        for r in rows {
            let (d, k, disp, size, mtime) = r.map_err(e2s)?;
            if let Some(m) = mounts.get(&d) {
                cands.push((d, k, abs_of(m, &disp), size, mtime));
            }
        }
    }
    drop(c);
    let total = cands.len() as u64;
    let bytes_total: u64 = cands.iter().map(|x| x.3).sum();
    // Kandydaci są posortowani po dysku: (pierwszy nieprzeczytany, koniec, liczba wątków) dla każdego dysku.
    let lanes: Vec<(AtomicUsize, usize, usize)> = volumes
        .iter()
        .filter(|v| mounts.get(&v.id) == Some(&v.mount)) // ten sam dysk pod dwiema ścieżkami: jedna kolejka
        .filter_map(|v| {
            let (a, b) = (cands.partition_point(|c| c.0 < v.id), cands.partition_point(|c| c.0 <= v.id));
            (a < b).then(|| (AtomicUsize::new(a), b, vols.full_reads(v).clamp(1, 8)))
        })
        .collect();
    let stop = AtomicBool::new(false);
    let hashed = AtomicU64::new(0);
    let (tx_ch, rx_ch) = mpsc::sync_channel::<(usize, Result<String, String>)>(64);
    let mut status = Status::Done;
    let conn = book.conn()?;
    conn.execute_batch("BEGIN").map_err(e2s)?;
    let dbtx = &conn;
    let (mut n, mut pending, mut bytes) = (0u64, 0, 0u64);
    let mut last_emit = Instant::now();
    std::thread::scope(|sc| {
        for (next, end) in lanes.iter().flat_map(|(n, e, w)| (0..*w).map(move |_| (n, *e))) {
            let (tx, cands, stop, hashed) = (tx_ch.clone(), &cands, &stop, &hashed);
            sc.spawn(move || loop {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let k = next.fetch_add(1, Ordering::SeqCst);
                if k >= end {
                    return;
                }
                let (_, _, path, size, mtime) = &cands[k];
                // Plik zmieniony po skanie nie dostaje sumy (księga jest nieaktualna dla tego pliku).
                let live = fs::metadata(path).map(|m| m.len() == *size && secs(&m) == *mtime).unwrap_or(false);
                let r = if !live {
                    Err("zmieniony".to_string())
                } else {
                    let r = hash_file(path, ctl, |b| {
                        hashed.fetch_add(b, Ordering::Relaxed);
                    });
                    match (&r, fs::metadata(path)) {
                        (Ok(_), Ok(m)) if m.len() != *size || secs(&m) != *mtime => Err("zmieniony".to_string()),
                        _ => r,
                    }
                };
                if tx.send((k, r)).is_err() {
                    return;
                }
            });
        }
        drop(tx_ch);
        while let Ok((k, r)) = rx_ch.recv() {
            let (d, key, path, size, _) = &cands[k];
            match r {
                Ok(sha) => {
                    let _ = dbtx.execute("UPDATE files SET sha=?3 WHERE disk=?1 AND rel=?2 AND sha IS NULL", params![d, key, sha]);
                    pending += 1;
                    n += 1;
                    bytes += size;
                }
                Err(m) if m == "przerwano" => {
                    stop.store(true, Ordering::SeqCst);
                    status = Status::Cancelled;
                }
                Err(_) => {}
            }
            if pending >= 100 {
                pending = 0;
                if dbtx.execute_batch("COMMIT; BEGIN").is_err() {
                    stop.store(true, Ordering::SeqCst);
                }
            }
            if last_emit.elapsed().as_millis() > 400 {
                last_emit = Instant::now();
                emit(&BookEvent { phase: "confirm".into(), done: n, total, bytes_done: bytes, bytes_total, current: path.display().to_string(), ..Default::default() });
            }
        }
    });
    let _ = conn.execute_batch("COMMIT");
    Ok((n, hashed.load(Ordering::Relaxed), status))
}

/// Skanuje foldery z jednego lub kilku dysków: grupuje je po dyskach i skanuje po kolei, potem potwierdza kandydatów na kopie pełnym SHA-256
/// i przelicza mapę kopii. Przy przerwaniu zapisane wpisy zostają, a mapa jest przeliczana na tym, co jest.
pub fn scan_roots(book: &Book, vols: &dyn Vols, roots: &[PathBuf], ctl: &Ctl, opts: &ScanOpts, ph: &(dyn Fn(&Path) -> Option<u64> + Sync), emit: &(dyn Fn(&BookEvent) + Sync)) -> Result<ScanSummary, String> {
    let t0 = Instant::now();
    let mut groups: Vec<(Volume, Vec<PathBuf>)> = Vec::new();
    for r in roots {
        if !r.is_dir() {
            return Err(format!("Nie ma folderu {}", r.display()));
        }
        let v = vols.volume_of(r).ok_or_else(|| format!("Nie rozpoznaję dysku dla {}", r.display()))?;
        match groups.iter_mut().find(|(g, _)| g.id == v.id) {
            Some((_, rs)) => rs.push(r.clone()),
            None => groups.push((v, vec![r.clone()])),
        }
    }
    let n = groups.len();
    let mut sum = ScanSummary::default();
    let mut cancelled = false;
    for (i, (v, rs)) in groups.iter().enumerate() {
        let o = scan_disk(book, vols, v, rs, ctl, opts, ph, emit, (i, n))?;
        cancelled = o.status == Status::Cancelled;
        sum.disks.push(o);
        if cancelled {
            break;
        }
    }
    if !cancelled {
        let t = Instant::now();
        let (c, b, st) = confirm(book, vols, ctl, emit)?;
        sum.confirmed = c;
        sum.confirm_bytes = b;
        sum.confirm_secs = t.elapsed().as_secs_f64();
        let _ = st;
    }
    let t = Instant::now();
    book.recompute()?;
    sum.recompute_secs = t.elapsed().as_secs_f64();
    // Kopia zapasowa księgi po każdym skanie, który się udał (uszkodzenie pliku nie kasuje wiedzy o dyskach).
    if !cancelled {
        let _ = book.backup();
    }
    sum.total_secs = t0.elapsed().as_secs_f64();
    Ok(sum)
}

/* ===== Strażnik ostatniej kopii ===== */

/// Zwykły pełny SHA-256 pliku (bez pamięci podręcznej).
pub fn plain_hasher(p: &Path) -> Result<String, String> {
    hash_file(p, &Ctl::default(), |_| {})
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// Jest inna kopia, którą sprawdzono teraz na podłączonym dysku (pełny SHA-256).
    Safe,
    /// Inne kopie znamy tylko z księgi, z dysków odłączonych: nie da się ich teraz sprawdzić.
    Offline,
    /// To ostatnia znana kopia: usunięcie jest zablokowane.
    Last,
    /// Księga nie zna tego pliku (albo zmienił się po skanie): nie wiadomo, czy ma kopię.
    Unknown,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct GuardItem {
    pub path: String,
    pub verdict: Verdict,
    /// Na ilu dyskach jest inna kopia (sprawdzona teraz albo z księgi).
    pub disks: usize,
    pub note: String,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct GuardReport {
    pub safe: u64,
    pub offline: u64,
    pub last: u64,
    pub unknown: u64,
    /// Pierwsze pliki, które blokują albo budzą wątpliwości (najwyżej 50, najgorsze pierwsze).
    pub items: Vec<GuardItem>,
}

impl GuardReport {
    /// Blokujemy wszystko, co nie ma sprawdzonej kopii: ostatnia kopia, kopia tylko na odłączonym dysku i plik nieznany księdze
    /// (nieświeży lub niepełny spis to brak pewności, a przy braku pewności nic nie jest usuwane).
    pub fn blocked(&self) -> bool {
        self.last > 0 || self.offline > 0 || self.unknown > 0
    }
}

/// Ocenia, czy usunięcie `files` zostawia każdemu zdjęciu inną kopię.
/// `doomed`: foldery i pliki, które znikną w tej samej operacji (kopie w nich nie liczą się jako ocalałe).
/// `counterpart`: opcjonalnie plik, który zastępuje dany (np. ten sam plik w katalogu, który zostaje); liczy się, jeśli istnieje, ma ten sam rozmiar i ten sam pełny SHA-256.
/// Każda kopia, na której opiera się werdykt „bezpieczne”, jest sprawdzana na żywo pełnym SHA-256 (rozmiar i czas z księgi nie wystarczają).
pub fn guard_files(book: &Book, vols: &dyn Vols, files: &[PathBuf], doomed: &[PathBuf], counterpart: &dyn Fn(&Path) -> Option<PathBuf>, hasher: &dyn Fn(&Path) -> Result<String, String>) -> Result<GuardReport, String> {
    let conn = book.conn()?;
    let mounts: HashMap<String, PathBuf> = vols.mounts().into_iter().map(|v| (v.id, v.mount)).collect();
    let mut rep = GuardReport::default();
    for f in files {
        let md = fs::metadata(f).ok();
        let me = vols.volume_of(f).and_then(|v| rel_of(f, &v.mount).map(|r| (v.id, key_of(&r))));
        let row: Option<(u64, i64, Option<String>)> = match &me {
            Some((d, k)) => conn.query_row("SELECT size,mtime,qh FROM files WHERE disk=?1 AND rel=?2", params![d, k], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?, r.get(2)?))).optional().map_err(e2s)?,
            None => None,
        };
        // Plik zmieniony po skanie nie jest tym, co księga pamięta.
        let known_qh = match (&row, &md) {
            (Some((s, m, Some(q))), Some(md)) if *s == md.len() && *m == secs(md) => Some(q.clone()),
            _ => None,
        };
        // Pełny SHA-256 pliku, który ma zniknąć: liczony teraz.
        let my_sha = if md.is_some() && (known_qh.is_some() || counterpart(f).is_some()) { hasher(f).ok() } else { None };
        let mut live: HashSet<String> = HashSet::new();
        let mut offline: HashSet<String> = HashSet::new();
        let same_live = |p: &Path| -> bool {
            match (&my_sha, fs::metadata(p)) {
                (Some(h), Ok(m)) if m.is_file() && Some(m.len()) == md.as_ref().map(|x| x.len()) => hasher(p).map_or(false, |x| x == *h),
                _ => false,
            }
        };
        if let Some(cp) = counterpart(f) {
            if !doomed.iter().any(|d| cp.starts_with(d)) && same_live(&cp) {
                live.insert(vols.volume_of(&cp).map(|v| v.id).unwrap_or_else(|| "?".into()));
            }
        }
        // Jedna kopia sprawdzona na żywo wystarcza do werdyktu „bezpieczne”: następnych nie czytamy.
        if let (true, Some(q), Some(_)) = (live.is_empty(), &known_qh, &my_sha) {
            let size = md.as_ref().unwrap().len();
            let mut st = conn.prepare("SELECT f.disk, f.rel, f.disp, f.size, f.mtime, f.sha, d.name FROM files f JOIN disks d ON d.id=f.disk WHERE f.size=?1 AND f.qh=?2").map_err(e2s)?;
            let rows = st
                .query_map(params![size as i64, q], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, String>(6)?)))
                .map_err(e2s)?;
            for r in rows {
                let (d, k, disp, mtime, sha, dname) = r.map_err(e2s)?;
                if me.as_ref().map_or(false, |(md_, mk)| *md_ == d && *mk == k) {
                    continue;
                }
                match mounts.get(&d) {
                    Some(m) => {
                        let abs = abs_of(m, &disp);
                        if doomed.iter().any(|x| abs.starts_with(x)) {
                            continue;
                        }
                        let fresh = fs::metadata(&abs).map(|x| x.is_file() && x.len() == size && secs(&x) == mtime).unwrap_or(false);
                        // Pełna suma na żywo (z księgi tylko podpowiedź, że warto sprawdzić).
                        if fresh && same_live(&abs) {
                            live.insert(d);
                            break;
                        }
                    }
                    // Dysk odłączony: kopia znana tylko z księgi, i to tylko gdy ma potwierdzony pełny SHA-256 równy naszemu.
                    None => {
                        if sha.is_some() && sha == my_sha {
                            offline.insert(dname);
                        }
                    }
                }
            }
        }
        let (verdict, note, nd) = if !live.is_empty() {
            (Verdict::Safe, String::new(), live.len())
        } else if !offline.is_empty() {
            let mut list: Vec<String> = offline.iter().cloned().collect();
            list.sort();
            (Verdict::Offline, format!("Inna kopia jest tylko na odłączonym dysku ({}); nie da się jej teraz sprawdzić.", list.join(", ")), offline.len())
        } else if known_qh.is_some() {
            (Verdict::Last, "To ostatnia znana kopia tego pliku.".into(), 0)
        } else {
            (Verdict::Unknown, "Księga dysków nie zna tego pliku (albo zmienił się po skanie), więc nie wiem, czy ma kopię.".into(), 0)
        };
        match verdict {
            Verdict::Safe => rep.safe += 1,
            Verdict::Offline => rep.offline += 1,
            Verdict::Last => rep.last += 1,
            Verdict::Unknown => rep.unknown += 1,
        }
        if verdict != Verdict::Safe && rep.items.len() < 400 {
            rep.items.push(GuardItem { path: f.display().to_string(), verdict, disks: nd, note });
        }
    }
    rep.items.sort_by_key(|i| match i.verdict {
        Verdict::Last => 0,
        Verdict::Unknown => 1,
        _ => 2,
    });
    rep.items.truncate(50);
    Ok(rep)
}

/* ===== Raport tekstowy ===== */

fn size_text(b: u64) -> String {
    let (mut v, mut i) = (b as f64, 0);
    let units = ["B", "KB", "MB", "GB", "TB"];
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    format!("{:.1} {}", v, units[i]).replace('.', ",")
}

fn day(t: i64) -> String {
    let (y, m, dd) = crate::geo_core::civil_from_days(t.div_euclid(86400));
    format!("{y:04}-{m:02}-{dd:02}")
}

/// Raport tekstowy do wklejenia w czacie: dyski (z czasami ostatniego skanu), mapa kopii i największe zdjęcia w jednym egzemplarzu.
pub fn report_text(book: &Book, connected: &HashSet<String>) -> Result<String, String> {
    let (disks, s) = (book.disks()?, book.summary()?);
    let mut l = vec!["RAPORT FIBO / Księga dysków i Mapa kopii (tylko odczyt, żadne pliki nie zostały ruszone)".to_string()];
    l.push(format!("Dysków w księdze: {}, plików: {} (zdjęcia i filmy)", disks.len(), s.files));
    for d in &disks {
        let stan = if connected.contains(&d.id) { "podłączony" } else { "odłączony" };
        let scan = d.last_scan.map_or("nie skanowany do końca".to_string(), |t| format!("ostatni skan {}{}", day(t), if d.complete { ", cały dysk" } else { ", niepełny" }));
        l.push(format!("- {} [{}]: {} plików, {}, {}; jedyny egzemplarz: {} plików ({}); do potwierdzenia: {}; bez odcisku: {}", d.name, stan, d.files, size_text(d.bytes), scan, d.unique_files, size_text(d.unique_bytes), d.unresolved, d.unchecked));
        if let Some(v) = d.stats.as_deref().and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok()) {
            let f = |k: &str| v[k].as_f64().unwrap_or(0.0);
            let u = |k: &str| v[k].as_u64().unwrap_or(0);
            let (rb, sb) = (u("readBytes"), u("skippedBytes"));
            let pct = if rb + sb > 0 { sb * 100 / (rb + sb) } else { 0 };
            l.push(format!("    czas ostatniego skanu: spis {:.1} s, czytanie {:.1} s; przeczytano {}, pominięto {} ({}% pracy zaoszczędzone); nowe {}, zmienione {}, niezmienione {}, tylko w chmurze {}", f("listSecs"), f("readSecs"), size_text(rb), size_text(sb), pct, u("added"), u("changed"), u("unchanged"), u("cloud")));
        }
    }
    l.push(String::new());
    l.push("MAPA KOPII (kopia = identyczna zawartość, ten sam pełny SHA-256)".into());
    l.push(format!("- W jednym egzemplarzu: {} zdjęć ({})", s.single.groups, size_text(s.single.bytes)));
    l.push(format!("- Kopie tylko na jednym dysku: {} zdjęć, {} plików ({})", s.one_disk.groups, s.one_disk.files, size_text(s.one_disk.bytes)));
    l.push(format!("- Kopie na co najmniej 2 dyskach: {} zdjęć ({})", s.multi.groups, size_text(s.multi.bytes)));
    l.push(format!("- Rozkład: na 1 dysku {}, na 2 dyskach {}, na 3 dyskach {}, na 4 lub więcej {}", s.by_disks[0], s.by_disks[1], s.by_disks[2], s.by_disks[3]));
    if s.unresolved > 0 {
        l.push(format!("- Czeka na potwierdzenie (ten sam odcisk, brak pełnego SHA-256, potrzebny podłączony dysk): {} plików", s.unresolved));
    }
    if s.unchecked > 0 {
        l.push(format!("- Bez odcisku (nie liczone jako kopie): {} plików, w tym tylko w chmurze: {}", s.unchecked, s.unchecked_cloud));
    }
    let singles = book.singles(None, 30, 0)?;
    if !singles.is_empty() {
        l.push(String::new());
        l.push(format!("NAJWIĘKSZE ZDJĘCIA W JEDNYM EGZEMPLARZU (pierwsze {} z {}):", singles.len(), s.single.groups));
        for r in &singles {
            l.push(format!("- [{}] {} ({}){}", r.disk_name, r.rel, size_text(r.size), if r.similar > 0 { format!(", podobnych na innych dyskach: {}", r.similar) } else { String::new() }));
        }
    }
    Ok(l.join("\n"))
}
