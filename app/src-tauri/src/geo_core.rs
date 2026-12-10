//! Katalogowanie zdjęć po miejscu i dacie: rdzeń bez Tauri (czytanie daty i GPS, ocena katalogów, grupowanie, dopasowanie do istniejących katalogów).
//! Tylko odczyt: nic tu nie zmienia, nie kopiuje i nie usuwa plików. Wszystko lokalne, bez internetu.
//! Nazwy miejsc dostarcza wołający (słownik offline z `places.rs`), dzięki czemu moduł da się testować w zwykłym crate.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use serde::{Deserialize, Serialize};

/* ===== Czas ===== */

/// Dni od 1970-01-01 dla daty z kalendarza (algorytm Howarda Hinnanta).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Sekundy od 1970 dla czasu „na ścianie” (bez strefy).
pub fn naive_secs(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..61).contains(&s) {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s)
}

pub fn day_string(local_secs: i64) -> String {
    let (y, m, d) = civil_from_days(local_secs.div_euclid(86400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Poprawny rok zdjęcia: aparaty bez ustawionego zegara dają 1970 albo 2000, a data z przyszłości to błąd.
pub fn plausible(local_secs: i64, now_secs: i64) -> bool {
    local_secs >= naive_secs(1995, 1, 1, 0, 0, 0).unwrap_or(0) && local_secs <= now_secs + 2 * 86400
}

fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// „2024:08:08 14:03:11” albo „2024-08-08 14:03:11”.
pub fn parse_exif_time(s: &str) -> Option<i64> {
    let s = s.trim().trim_matches('"');
    if s.len() < 19 {
        return None;
    }
    let b = s.as_bytes();
    let (y, mo, d) = (digits(&s[0..4])?, digits(&s[5..7])?, digits(&s[8..10])?);
    if !(matches!(b[4], b':' | b'-') && matches!(b[7], b':' | b'-')) {
        return None;
    }
    let (h, mi, se) = (digits(&s[11..13])?, digits(&s[14..16])?, digits(&s[17..19])?);
    naive_secs(y, mo, d, h, mi, se)
}

/// „+02:00” → minuty.
pub fn parse_offset(s: &str) -> Option<i32> {
    let s = s.trim().trim_matches('"');
    if s.len() != 6 {
        return None;
    }
    let sign = match &s[0..1] {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    let (h, m) = (digits(&s[1..3])?, digits(&s[4..6])?);
    if h > 14 || m > 59 {
        return None;
    }
    Some(sign * (h * 60 + m) as i32)
}

/// Data z nazwy pliku: IMG_20240808_101500.jpg, PXL_20240808_101500123.jpg, 20240808_101500.mp4, Screenshot_2024-08-08-10-15-00.png, WhatsApp Image 2024-08-08 at 10.15.00.jpeg.
pub fn date_from_name(name: &str, now_secs: i64) -> Option<i64> {
    let b = name.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i + 8 <= n {
        // RRRRMMDD, przed nim nie może być cyfry
        if b[i..i + 8].iter().all(|c| c.is_ascii_digit()) && (i == 0 || !b[i - 1].is_ascii_digit()) && (i + 8 == n || !b[i + 8].is_ascii_digit() || i + 14 <= n) {
            let (y, mo, d) = (digits(&name[i..i + 4])?, digits(&name[i + 4..i + 6])?, digits(&name[i + 6..i + 8])?);
            if (1995..=2100).contains(&y) {
                let (mut h, mut mi, mut s) = (12, 0, 0);
                let rest = &name[i + 8..];
                if rest.len() >= 7 && matches!(rest.as_bytes()[0], b'_' | b'-' | b' ') && rest.as_bytes()[1..7].iter().all(|c| c.is_ascii_digit()) {
                    h = digits(&rest[1..3])?;
                    mi = digits(&rest[3..5])?;
                    s = digits(&rest[5..7])?;
                }
                if let Some(t) = naive_secs(y, mo, d, h, mi, s).or_else(|| naive_secs(y, mo, d, 12, 0, 0)) {
                    if plausible(t, now_secs) {
                        return Some(t);
                    }
                }
            }
        }
        i += 1;
    }
    // RRRR-MM-DD
    let mut i = 0;
    while i + 10 <= n {
        // Bajty zamiast wycinania &str: okno 10 bajtów może kończyć się w środku polskiej litery (np. „ę”), a to wywołuje panikę.
        let s = &b[i..i + 10];
        if s[4] == b'-' && s[7] == b'-' {
            if let (Some(y), Some(mo), Some(d)) = (name.get(i..i + 4).and_then(digits), name.get(i + 5..i + 7).and_then(digits), name.get(i + 8..i + 10).and_then(digits)) {
                if let Some(t) = naive_secs(y, mo, d, 12, 0, 0) {
                    if plausible(t, now_secs) {
                        return Some(t);
                    }
                }
            }
        }
        i += 1;
        while i < n && !name.is_char_boundary(i) {
            i += 1;
        }
    }
    None
}

/* ===== Plik → dane ===== */

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Photo,
    Video,
    /// Zrzut ekranu lub obrazek z komunikatora (bez EXIF, nazwa typowa): nie tworzy wyjazdów.
    Screenshot,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DateSrc {
    Exif,
    Name,
    /// Tylko data modyfikacji pliku (filmy): słabsza.
    Mtime,
    None,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Meta {
    pub path: String,
    pub dir: String,
    pub size: u64,
    /// Data modyfikacji pliku w chwili skanu (sekundy UTC): przed jakąkolwiek operacją sprawdzamy, czy plik się nie zmienił.
    pub mtime: i64,
    pub kind: Kind,
    /// Czas „na ścianie” (sekundy od 1970 bez strefy) albo None.
    pub local: Option<i64>,
    /// Ten sam czas w UTC, gdy znamy przesunięcie strefy (OffsetTimeOriginal), w przeciwnym razie równy `local`.
    pub utc: Option<i64>,
    pub tz_known: bool,
    pub src: DateSrc,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// Data wygląda na błędną (zegar aparatu nieustawiony albo z przyszłości).
    pub bad_date: bool,
}

pub const PHOTO_EXT: &[&str] = &["jpg", "jpeg", "jpe", "png", "heic", "heif", "webp", "tif", "tiff", "dng", "arw", "cr2", "cr3", "nef", "orf", "raf", "rw2", "gif", "bmp"];
pub const VIDEO_EXT: &[&str] = &["mp4", "mov", "m4v", "3gp", "avi", "mkv", "mts", "m2ts", "wmv"];

pub fn mtime_of(md: &std::fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

/// Czy plik jest taki sam jak w chwili skanu (rozmiar i data modyfikacji). Zmieniony, usunięty albo odłączony dysk = false.
pub fn unchanged(m: &Meta) -> bool {
    std::fs::metadata(&m.path).map_or(false, |md| md.is_file() && md.len() == m.size && mtime_of(&md) == m.mtime)
}

pub const QUARANTINE_DIR: &str = "_FIBO_do_usuniecia";

pub fn skip_dir(name: &str) -> bool {
    name == QUARANTINE_DIR || name.eq_ignore_ascii_case("$RECYCLE.BIN") || name.eq_ignore_ascii_case("System Volume Information") || name == ".git"
}

/// Zbiera zdjęcia i filmy z drzew `roots`. Dowiązań i skrzyżowań nie śledzimy (pętle), kwarantanna i kosz są pomijane,
/// pliki tylko w chmurze (`is_cloud`) liczymy osobno. Zwraca (pliki, tylko w chmurze, katalogi nieczytelne).
pub fn collect_media(roots: &[std::path::PathBuf], check: &dyn Fn() -> Result<(), String>, is_cloud: &dyn Fn(&std::fs::Metadata) -> bool, on: &dyn Fn(usize)) -> Result<(Vec<std::path::PathBuf>, usize, usize), String> {
    let mut out = Vec::new();
    let (mut cloud, mut unreadable) = (0, 0);
    for r in roots {
        let walker = walkdir::WalkDir::new(r).follow_links(false).into_iter().filter_entry(|e| !(e.file_type().is_dir() && skip_dir(&e.file_name().to_string_lossy())));
        for e in walker {
            check()?;
            let e = match e {
                Ok(e) => e,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            if !e.file_type().is_file() || ext_kind(e.path()).is_none() {
                continue;
            }
            if e.metadata().map_or(false, |m| is_cloud(&m)) {
                cloud += 1;
                continue;
            }
            out.push(e.into_path());
            if out.len() % 500 == 0 {
                on(out.len());
            }
        }
    }
    Ok((out, cloud, unreadable))
}

pub const SIDECAR_EXT: &[&str] = &["xmp", "aae", "thm", "pp3", "dop", "xml", "srt"];

/// Pliki towarzyszące zdjęciu (XMP, AAE, THM…): ten sam katalog, ta sama nazwa bazowa („IMG_1.xmp”) albo nazwa z rozszerzeniem („IMG_1.jpg.xmp”).
/// Przy przenoszeniu zdjęcia muszą jechać razem z nim, inaczej zostaną osierocone.
pub fn sidecars(path: &Path) -> Vec<std::path::PathBuf> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().map(|n| n.to_string_lossy().to_lowercase())) else { return Vec::new() };
    let stem = name.rsplit_once('.').map_or(name.clone(), |x| x.0.to_string());
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            let Some((base, ext)) = n.rsplit_once('.') else { continue };
            if SIDECAR_EXT.contains(&ext) && (base == stem || base == name) && e.path() != path {
                out.push(e.path());
            }
        }
    }
    out.sort();
    out
}

/// Nazwa wolna w katalogu docelowym: „IMG_1.jpg”, potem „IMG_1 (2).jpg”, „IMG_1 (3).jpg”. `taken` zawiera nazwy małymi literami (Windows nie rozróżnia wielkości).
pub fn unique_name(taken: &HashSet<String>, name: &str) -> String {
    if !taken.contains(&name.to_lowercase()) {
        return name.to_string();
    }
    let (stem, ext) = name.rsplit_once('.').map_or((name, String::new()), |(a, b)| (a, format!(".{b}")));
    (2..)
        .map(|i| format!("{stem} ({i}){ext}"))
        .find(|c| !taken.contains(&c.to_lowercase()))
        .unwrap_or_else(|| name.to_string())
}

pub fn ext_kind(path: &Path) -> Option<Kind> {
    let e = path.extension()?.to_str()?.to_ascii_lowercase();
    if PHOTO_EXT.contains(&e.as_str()) {
        Some(Kind::Photo)
    } else if VIDEO_EXT.contains(&e.as_str()) {
        Some(Kind::Video)
    } else {
        None
    }
}

fn is_screenshot_name(name: &str) -> bool {
    let l = name.to_lowercase();
    l.contains("screenshot") || l.contains("zrzut") || l.contains("screen shot") || l.starts_with("img-") && l.contains("-wa") || l.contains("whatsapp") || l.starts_with("signal-") || l.starts_with("fb_img") || l.starts_with("received_") || l.starts_with("messenger")
}

fn gps_coord(exif: &exif::Exif, tag: exif::Tag, ref_tag: exif::Tag) -> Option<f64> {
    let field = exif.get_field(tag, exif::In::PRIMARY)?;
    let exif::Value::Rational(v) = &field.value else { return None };
    if v.len() < 3 {
        return None;
    }
    let deg = v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0;
    let hemi = exif.get_field(ref_tag, exif::In::PRIMARY).map(|f| f.display_value().to_string()).unwrap_or_default();
    Some(if hemi.contains('S') || hemi.contains('W') { -deg } else { deg })
}

/// Czyta nagłówek pliku. Nigdy nie zmienia pliku. `mtime_secs`: data modyfikacji (UTC) do awaryjnej daty filmów.
pub fn read_meta(path: &Path, now_secs: i64) -> Option<Meta> {
    let kind0 = ext_kind(path)?;
    let md = std::fs::metadata(path).ok()?;
    let name = path.file_name()?.to_string_lossy().to_string();
    let dir = path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let mut m = Meta { path: path.to_string_lossy().to_string(), dir, size: md.len(), mtime: mtime_of(&md), kind: kind0, local: None, utc: None, tz_known: false, src: DateSrc::None, lat: None, lon: None, bad_date: false };
    let mut had_exif = false;
    if kind0 == Kind::Photo {
        if let Ok(file) = File::open(path) {
            if let Ok(exif) = exif::Reader::new().read_from_container(&mut BufReader::new(file)) {
                had_exif = true;
                let text = |tag| exif.get_field(tag, exif::In::PRIMARY).map(|f| f.display_value().to_string());
                let t = text(exif::Tag::DateTimeOriginal).or_else(|| text(exif::Tag::DateTime)).and_then(|s| parse_exif_time(&s));
                if let Some(t) = t {
                    if plausible(t, now_secs) {
                        m.local = Some(t);
                        m.src = DateSrc::Exif;
                        let off = text(exif::Tag(exif::Context::Exif, 0x9011)).and_then(|s| parse_offset(&s));
                        match off {
                            Some(o) => {
                                m.utc = Some(t - o as i64 * 60);
                                m.tz_known = true;
                            }
                            None => m.utc = Some(t),
                        }
                    } else {
                        m.bad_date = true;
                    }
                }
                let lat = gps_coord(&exif, exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef);
                let lon = gps_coord(&exif, exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef);
                if let (Some(la), Some(lo)) = (lat, lon) {
                    if la.abs() <= 90.0 && lo.abs() <= 180.0 && !(la == 0.0 && lo == 0.0) {
                        m.lat = Some(la);
                        m.lon = Some(lo);
                    }
                }
            }
        }
    }
    // Sprzeczność: zegar aparatu był źle ustawiony (np. 2000-01-01), a nazwa pliku nadana przez telefon zna prawdziwy dzień. Wygrywa nazwa.
    if let (Some(l), Some(n)) = (m.local, date_from_name(&name, now_secs)) {
        if m.src == DateSrc::Exif && (l - n).abs() > 2 * 86400 {
            m.local = Some(n);
            m.utc = Some(n);
            m.tz_known = false;
            m.src = DateSrc::Name;
            m.bad_date = true;
        }
    }
    if m.local.is_none() {
        if let Some(t) = date_from_name(&name, now_secs) {
            m.local = Some(t);
            m.utc = Some(t);
            m.src = DateSrc::Name;
        } else if kind0 == Kind::Video {
            if let Ok(mt) = md.modified() {
                if let Ok(d) = mt.duration_since(std::time::UNIX_EPOCH) {
                    let t = d.as_secs() as i64;
                    if plausible(t, now_secs) {
                        m.local = Some(t);
                        m.utc = Some(t);
                        m.src = DateSrc::Mtime;
                    }
                }
            }
        }
    }
    // Zrzut ekranu: nazwa typowa, albo PNG bez żadnego EXIF.
    let ext_png = path.extension().map_or(false, |e| e.eq_ignore_ascii_case("png"));
    if kind0 == Kind::Photo && (is_screenshot_name(&name) || (ext_png && !had_exif)) {
        m.kind = Kind::Screenshot;
    }
    Some(m)
}

/* ===== Odległość i miejsca ===== */

pub fn km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, la2) = (a.0.to_radians(), b.0.to_radians());
    let (dla, dlo) = (la2 - la1, (b.1 - a.1).to_radians());
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    12742.0 * h.sqrt().asin()
}

/// Wołający podaje nazwę najbliższej miejscowości (słownik offline) i zestaw nazw miejsc znanych słownikowi.
pub struct Names<'a> {
    pub nearest: &'a dyn Fn(f64, f64) -> Option<String>,
    /// Czy fragment nazwy folderu (słowo) jest nazwą miejscowości ze słownika (małe litery, bez polskich znaków).
    pub is_place: &'a dyn Fn(&str) -> bool,
}

pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'ą' => 'a',
            'ć' => 'c',
            'ę' => 'e',
            'ł' => 'l',
            'ń' => 'n',
            'ó' => 'o',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            o => o,
        })
        .collect()
}

fn words(s: &str) -> Vec<String> {
    fold(s).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_string()).collect()
}

/* ===== Ocena katalogów ===== */

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DirKind {
    Good,
    Bulk,
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DirInfo {
    pub path: String,
    pub n: usize,
    pub kind: DirKind,
    pub why: String,
    /// Wykluczony ze skanu: nie jest grupowany ani zmieniany, ale może być celem dla zdjęć z innych katalogów. Domyślnie wykluczone są katalogi dobre i niejasne.
    pub excluded: bool,
    pub first: Option<String>,
    pub last: Option<String>,
    pub place: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    #[serde(skip)]
    pub t0: i64,
    #[serde(skip)]
    pub t1: i64,
}

const BULK_NAMES: &[&str] = &[
    "camera", "dcim", "100andro", "100apple", "100media", "100canon", "101apple", "pictures", "zdjecia", "foto", "fotki", "telefon", "phone", "download", "downloads", "pobrane", "import", "backup", "kopia", "rozne", "inne", "nowe", "nowy", "new", "misc", "various", "tmp", "temp", "do posegregowania", "niesegregowane", "wszystkie", "all", "photos", "images", "obrazy", "mobile", "samsung", "iphone", "whatsapp", "sdcard", "karta", "sd",
];

fn has_year(w: &[String]) -> bool {
    w.iter().any(|x| x.len() == 4 && x.starts_with(['1', '2']) && x.parse::<i32>().map_or(false, |y| (1950..=2100).contains(&y)))
}

fn is_bulk_name(w: &[String]) -> bool {
    !w.is_empty() && w.iter().all(|x| BULK_NAMES.contains(&x.as_str()) || x.chars().all(|c| c.is_ascii_digit()) && x.len() <= 3) || w.iter().any(|x| x.ends_with("andro") || x.ends_with("apple") || x == "dcim")
}

fn cell(lat: f64, lon: f64) -> (i32, i32) {
    ((lat / 0.5).floor() as i32, (lon / 0.5).floor() as i32)
}

pub fn classify_dirs(metas: &[Meta], names: &Names) -> Vec<DirInfo> {
    let mut by: HashMap<&str, Vec<&Meta>> = HashMap::new();
    for m in metas {
        by.entry(m.dir.as_str()).or_default().push(m);
    }
    let mut out = Vec::new();
    for (dir, ms) in by {
        let n = ms.len();
        let leaf = dir.rsplit(['\\', '/']).next().unwrap_or(dir);
        let w = words(leaf);
        let times: Vec<i64> = ms.iter().filter(|m| m.src != DateSrc::None).filter_map(|m| m.local).collect();
        let (t0, t1) = (times.iter().copied().min().unwrap_or(0), times.iter().copied().max().unwrap_or(0));
        let span = if times.is_empty() { 0 } else { (t1 - t0) / 86400 };
        let gps: Vec<(f64, f64)> = ms.iter().filter_map(|m| m.lat.zip(m.lon)).collect();
        let cells: HashSet<(i32, i32)> = gps.iter().map(|&(a, b)| cell(a, b)).collect();
        let (clat, clon) = if gps.is_empty() { (None, None) } else { (Some(gps.iter().map(|g| g.0).sum::<f64>() / gps.len() as f64), Some(gps.iter().map(|g| g.1).sum::<f64>() / gps.len() as f64)) };
        let place_in_name = w.iter().any(|x| x.len() >= 3 && (names.is_place)(x));
        let near = clat.zip(clon).and_then(|(a, b)| (names.nearest)(a, b));
        // Zgodność nazwy z miejscem: które zdjęcia mają w pobliżu miejscowość o nazwie z nazwy folderu.
        let fit = if place_in_name && !gps.is_empty() {
            let ok = gps.iter().filter(|&&(a, b)| (names.nearest)(a, b).map_or(false, |p| w.contains(&fold(&p)) || w.iter().any(|x| x.len() >= 4 && fold(&p).starts_with(&x[..x.len().saturating_sub(1)])))).count();
            ok as f64 / gps.len() as f64
        } else {
            0.0
        };
        let (kind, why) = if n < 5 {
            (DirKind::Unknown, "za mało zdjęć, żeby ocenić".to_string())
        } else if is_bulk_name(&w) {
            (DirKind::Bulk, "nazwa nic nie mówi (typowy folder zbiorczy)".to_string())
        } else if span > 90 && cells.len() >= 4 {
            (DirKind::Bulk, format!("zdjęcia z {} dni w {} różnych miejscach", span + 1, cells.len()))
        } else if n > 1500 && span > 365 {
            (DirKind::Bulk, format!("{} zdjęć rozciągniętych na {} dni", n, span + 1))
        } else if place_in_name && fit >= 0.8 && span <= 60 {
            (DirKind::Good, format!("nazwa ma miejsce, {}% zdjęć pasuje, okres {} dni", (fit * 100.0).round(), span + 1))
        } else if (place_in_name || has_year(&w)) && span <= 45 && cells.len() <= 3 && !times.is_empty() {
            (DirKind::Good, format!("nazwa opisowa, jedno miejsce i krótki okres ({} dni)", span + 1))
        } else if span <= 14 && cells.len() <= 2 && !times.is_empty() && !w.is_empty() {
            (DirKind::Good, format!("spójny katalog: {} dni, {} miejsc", span + 1, cells.len().max(1)))
        } else {
            (DirKind::Unknown, "nie umiem tego jednoznacznie ocenić, zostawiam bez zmian".to_string())
        };
        out.push(DirInfo {
            path: dir.to_string(),
            n,
            kind,
            why,
            excluded: kind != DirKind::Bulk,
            first: if times.is_empty() { None } else { Some(day_string(t0)) },
            last: if times.is_empty() { None } else { Some(day_string(t1)) },
            place: near,
            lat: clat,
            lon: clon,
            t0,
            t1,
        });
    }
    out.sort_by(|a, b| b.n.cmp(&a.n).then(a.path.cmp(&b.path)));
    out
}

/* ===== Grupowanie ===== */

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    pub gap_hours: f64,
    pub radius_km: f64,
    pub min_photos: usize,
    /// Promień strefy domu w km; 0 wyłącza.
    pub home_km: f64,
    /// Środek domu wskazany ręcznie (None = wykryj sam).
    pub home: Option<(f64, f64)>,
}

impl Default for Params {
    fn default() -> Self {
        Params { gap_hours: 20.0, radius_km: 40.0, min_photos: 15, home_km: 15.0, home: None }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub path: String,
    pub name: String,
    pub score: f64,
    /// Ile zdjęć grupy już tam jest (ten sam rozmiar, czas i nazwa), więc przeniesienie ich pominie.
    pub have: usize,
    pub fit: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: u64,
    pub name: String,
    pub place: Option<String>,
    pub n: usize,
    pub videos: usize,
    pub dups: usize,
    pub days: usize,
    pub first: String,
    pub last: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// Odsetek plików z GPS (0 do 1).
    pub gps: f64,
    pub tz_mixed: bool,
    /// Daty tylko z nazw plików lub dat modyfikacji.
    pub weak_dates: usize,
    pub candidates: Vec<Candidate>,
    /// Słupki osi czasu: (początek przedziału w sekundach UTC, liczba plików).
    pub bars: Vec<(i64, usize)>,
    pub sample: Vec<String>,
    pub sources: Vec<String>,
    #[serde(skip)]
    pub files: Vec<usize>,
    #[serde(skip)]
    pub t0: i64,
    #[serde(skip)]
    pub t1: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Leftovers {
    /// Zrzuty ekranu i obrazki z komunikatorów w zbiorczych katalogach.
    pub screenshots: usize,
    /// Pliki w zbiorczych katalogach bez wiarygodnej daty (z nazwy pliku daje się odczytać `from_name`).
    pub undated: usize,
    pub from_name: usize,
    pub bad_date: usize,
    /// Zdjęcia z okolic domu (nie tworzą wyjazdów).
    pub home: usize,
    /// Dużo mniejsze grupy niż minimum.
    pub small: usize,
    pub home_place: Option<String>,
    pub home_lat: Option<f64>,
    pub home_lon: Option<f64>,
}

/// Dom: komórka 0,2° (około 20 km) z największą liczbą różnych dni ze zdjęciami, o ile obejmuje co najmniej 25% dni z GPS.
pub fn detect_home(metas: &[&Meta]) -> Option<(f64, f64)> {
    let mut cells: HashMap<(i32, i32), (HashSet<i64>, f64, f64, usize)> = HashMap::new();
    let mut all_days: HashSet<i64> = HashSet::new();
    for m in metas {
        let (Some(la), Some(lo), Some(t)) = (m.lat, m.lon, m.local) else { continue };
        let day = t.div_euclid(86400);
        all_days.insert(day);
        let e = cells.entry(((la / 0.2).floor() as i32, (lo / 0.2).floor() as i32)).or_insert((HashSet::new(), 0.0, 0.0, 0));
        e.0.insert(day);
        e.1 += la;
        e.2 += lo;
        e.3 += 1;
    }
    let (_, (days, sl, so, c)) = cells.into_iter().max_by_key(|(k, v)| (v.0.len(), *k))?;
    if days.len() >= 10 && days.len() * 4 >= all_days.len() {
        Some((sl / c as f64, so / c as f64))
    } else {
        None
    }
}

fn dup_key(m: &Meta) -> (u64, i64, String) {
    let name = m.path.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    // Kopie mają często dopisek „ (1)”, „-2”, „ - Kopia”, więc porównujemy rozmiar i czas, a nazwę bez dopisków.
    let stem = name.rsplit_once('.').map_or(name.clone(), |x| x.0.to_string());
    let stem = stem.replace(" - kopia", "").replace(" - copy", "");
    let stem = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '(' || c == ')' || c == ' ' || c == '-' || c == '_').to_string();
    (m.size, m.utc.unwrap_or(0), stem)
}

fn range_label(first: &str, last: &str) -> String {
    const M: [&str; 12] = ["stycznia", "lutego", "marca", "kwietnia", "maja", "czerwca", "lipca", "sierpnia", "września", "października", "listopada", "grudnia"];
    let p = |s: &str| (s[0..4].parse::<i32>().unwrap_or(0), s[5..7].parse::<usize>().unwrap_or(1), s[8..10].parse::<i32>().unwrap_or(1));
    let (a, b) = (p(first), p(last));
    let one = |x: (i32, usize, i32), y: bool| format!("{} {}{}", x.2, M[x.1.clamp(1, 12) - 1], if y { format!(" {}", x.0) } else { String::new() });
    if first == last {
        one(a, true)
    } else if a.0 != b.0 {
        format!("{} do {}", one(a, true), one(b, true))
    } else if a.1 == b.1 {
        format!("{} do {} {} {}", a.2, b.2, M[a.1.clamp(1, 12) - 1], a.0)
    } else {
        format!("{} do {}", one(a, false), one(b, true))
    }
}

fn build_group(id: u64, files: Vec<usize>, metas: &[Meta], names: &Names) -> Group {
    let ms: Vec<&Meta> = files.iter().map(|&i| &metas[i]).collect();
    let n = ms.len();
    let videos = ms.iter().filter(|m| m.kind == Kind::Video).count();
    let t0 = ms.iter().filter_map(|m| m.utc).min().unwrap_or(0);
    let t1 = ms.iter().filter_map(|m| m.utc).max().unwrap_or(0);
    let locals: Vec<i64> = ms.iter().filter_map(|m| m.local).collect();
    let (l0, l1) = (locals.iter().copied().min().unwrap_or(0), locals.iter().copied().max().unwrap_or(0));
    let days: HashSet<i64> = locals.iter().map(|t| t.div_euclid(86400)).collect();
    let gps: Vec<(f64, f64)> = ms.iter().filter_map(|m| m.lat.zip(m.lon)).collect();
    let (lat, lon) = if gps.is_empty() { (None, None) } else { (Some(gps.iter().map(|g| g.0).sum::<f64>() / gps.len() as f64), Some(gps.iter().map(|g| g.1).sum::<f64>() / gps.len() as f64)) };
    let place = lat.zip(lon).and_then(|(a, b)| (names.nearest)(a, b));
    let (first, last) = (day_string(l0), day_string(l1));
    let mut seen: HashSet<(u64, i64, String)> = HashSet::new();
    let mut dups = 0;
    for m in &ms {
        if !seen.insert(dup_key(m)) {
            dups += 1;
        }
    }
    let offs: HashSet<i64> = ms.iter().filter(|m| m.tz_known).filter_map(|m| Some(m.local? - m.utc?)).collect();
    let bins = 24usize;
    let span = (t1 - t0).max(1);
    let mut bars = vec![0usize; bins];
    for m in &ms {
        if let Some(t) = m.utc {
            bars[(((t - t0) as f64 / span as f64) * (bins as f64 - 1e-9)) as usize] += 1;
        }
    }
    let bars: Vec<(i64, usize)> = bars.into_iter().enumerate().map(|(i, c)| (t0 + span * i as i64 / bins as i64, c)).collect();
    let mut src: HashMap<&str, usize> = HashMap::new();
    for m in &ms {
        *src.entry(m.dir.as_str()).or_default() += 1;
    }
    let mut sources: Vec<(&str, usize)> = src.into_iter().collect();
    sources.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let name = match &place {
        Some(p) => format!("{}, {}", p, range_label(&first, &last)),
        None => format!("Bez miejsca, {}", range_label(&first, &last)),
    };
    Group {
        id,
        name,
        place,
        n,
        videos,
        dups,
        days: days.len(),
        first,
        last,
        lat,
        lon,
        gps: gps.len() as f64 / n.max(1) as f64,
        tz_mixed: offs.len() > 1,
        weak_dates: ms.iter().filter(|m| matches!(m.src, DateSrc::Name | DateSrc::Mtime)).count(),
        candidates: Vec::new(),
        bars,
        sample: ms.iter().take(12).map(|m| m.path.clone()).collect(),
        sources: sources.into_iter().take(3).map(|s| s.0.to_string()).collect(),
        files,
        t0,
        t1,
    }
}

/// Grupuje pliki o wskazanych numerach (indeksy w `metas`), ze zdjęciami bez GPS dołączanymi do sąsiada w czasie (do 3 godzin).
pub fn group(metas: &[Meta], pool: &[usize], p: &Params, names: &Names, first_id: u64) -> (Vec<Group>, Leftovers) {
    let mut left = Leftovers::default();
    let all: Vec<&Meta> = pool.iter().map(|&i| &metas[i]).collect();
    let home = if p.home_km > 0.0 { p.home.or_else(|| detect_home(&all)) } else { None };
    if let Some((a, b)) = home {
        left.home_lat = Some(a);
        left.home_lon = Some(b);
        left.home_place = (names.nearest)(a, b);
    }
    let mut items: Vec<usize> = Vec::new();
    for &i in pool {
        let m = &metas[i];
        match m.kind {
            Kind::Screenshot => {
                left.screenshots += 1;
                continue;
            }
            _ => {}
        }
        if m.bad_date {
            left.bad_date += 1;
        }
        if m.utc.is_none() {
            left.undated += 1;
            continue;
        }
        if m.src == DateSrc::Name {
            left.from_name += 1;
        }
        if let (Some(h), Some(la), Some(lo)) = (home, m.lat, m.lon) {
            if km(h, (la, lo)) <= p.home_km {
                left.home += 1;
                continue;
            }
        }
        items.push(i);
    }
    items.sort_by_key(|&i| (metas[i].utc.unwrap_or(0), metas[i].path.clone()));
    // Pozycja zdjęcia bez GPS: z najbliższego w czasie (do 3 godzin) zdjęcia z GPS.
    let eff: Vec<Option<(f64, f64)>> = items
        .iter()
        .enumerate()
        .map(|(k, &i)| {
            let m = &metas[i];
            if let Some(g) = m.lat.zip(m.lon) {
                return Some(g);
            }
            let t = m.utc.unwrap_or(0);
            let mut best: Option<(i64, (f64, f64))> = None;
            for dir in [-1i64, 1] {
                let mut j = k as i64 + dir;
                while j >= 0 && (j as usize) < items.len() {
                    let o = &metas[items[j as usize]];
                    let dt = (o.utc.unwrap_or(0) - t).abs();
                    if dt > 3 * 3600 {
                        break;
                    }
                    if let Some(g) = o.lat.zip(o.lon) {
                        if best.map_or(true, |b| dt < b.0) {
                            best = Some((dt, g));
                        }
                        break;
                    }
                    j += dir;
                }
            }
            best.map(|b| b.1)
        })
        .collect();
    let gap = (p.gap_hours * 3600.0) as i64;
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let (mut sla, mut slo, mut sn) = (0.0f64, 0.0f64, 0usize);
    let mut last_t = 0i64;
    for (k, &i) in items.iter().enumerate() {
        let t = metas[i].utc.unwrap_or(0);
        let mut cut = !cur.is_empty() && t - last_t > gap;
        if !cut {
            if let (Some((a, b)), true) = (eff[k], sn > 0) {
                if km((sla / sn as f64, slo / sn as f64), (a, b)) > p.radius_km {
                    cut = true;
                }
            }
        }
        if cut {
            clusters.push(std::mem::take(&mut cur));
            sla = 0.0;
            slo = 0.0;
            sn = 0;
        }
        if let Some((a, b)) = eff[k] {
            sla += a;
            slo += b;
            sn += 1;
        }
        cur.push(i);
        last_t = t;
    }
    if !cur.is_empty() {
        clusters.push(cur);
    }
    let mut out = Vec::new();
    let mut id = first_id;
    for c in clusters {
        if c.len() < p.min_photos {
            left.small += c.len();
            continue;
        }
        out.push(build_group(id, c, metas, names));
        id += 1;
    }
    out.sort_by(|a, b| b.t0.cmp(&a.t0));
    (out, left)
}

/// Do każdej grupy dopisuje pasujące katalogi „dobre”: wspólny czas (z tolerancją 3 dni) i, gdy są współrzędne, odległość do 60 km.
pub fn match_existing(groups: &mut [Group], dirs: &[DirInfo], metas: &[Meta]) {
    // Celem mogą być katalogi wykluczone ze skanu (Paweł zostawia je w spokoju) i mające daty.
    let good: Vec<&DirInfo> = dirs.iter().filter(|d| d.excluded && d.first.is_some()).collect();
    let mut idx: HashMap<&str, HashSet<(u64, i64, String)>> = HashMap::new();
    for g in &good {
        idx.insert(g.path.as_str(), HashSet::new());
    }
    for m in metas {
        if let Some(s) = idx.get_mut(m.dir.as_str()) {
            s.insert(dup_key(m));
        }
    }
    let tol = 3 * 86400;
    for g in groups.iter_mut() {
        let (gl0, gl1) = (g.t0, g.t1);
        let mut cands: Vec<Candidate> = Vec::new();
        for d in &good {
            let overlap = gl0 - tol <= d.t1 && d.t0 - tol <= gl1;
            if !overlap {
                continue;
            }
            let (score, fit) = match (g.lat.zip(g.lon), d.lat.zip(d.lon)) {
                (Some(a), Some(b)) => {
                    let dist = km(a, b);
                    if dist > 60.0 {
                        continue;
                    }
                    (1.0 - dist / 120.0, format!("to samo miejsce ({:.0} km) i zgodne daty", dist))
                }
                (None, _) | (_, None) => (0.3, "zgodne daty, brak GPS do porównania miejsca".to_string()),
            };
            let have = g.files.iter().filter(|&&i| idx.get(d.path.as_str()).map_or(false, |s| s.contains(&dup_key(&metas[i])))).count();
            let name = d.path.rsplit(['\\', '/']).next().unwrap_or(&d.path).to_string();
            cands.push(Candidate { path: d.path.clone(), name, score, have, fit });
        }
        cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then(a.path.cmp(&b.path)));
        cands.truncate(3);
        g.candidates = cands;
    }
}

/// Łączy grupy w jedną (pliki w kolejności czasu).
pub fn merge_groups(groups: &mut Vec<Group>, ids: &[u64], metas: &[Meta], names: &Names) -> Option<u64> {
    let mut files = Vec::new();
    let mut at = None;
    for (k, g) in groups.iter().enumerate() {
        if ids.contains(&g.id) {
            files.extend(g.files.iter().copied());
            at.get_or_insert(k);
        }
    }
    if ids.len() < 2 || files.is_empty() {
        return None;
    }
    files.sort_by_key(|&i| (metas[i].utc.unwrap_or(0), metas[i].path.clone()));
    let id = ids.iter().copied().min()?;
    groups.retain(|g| !ids.contains(&g.id));
    let ng = build_group(id, files, metas, names);
    groups.insert(at.unwrap_or(0).min(groups.len()), ng);
    Some(id)
}

/// Dzieli grupę na dwie: pierwsza część do czasu `at_utc` (włącznie), druga po nim. `new_id` dostaje druga część.
pub fn split_group(groups: &mut Vec<Group>, id: u64, at_utc: i64, new_id: u64, metas: &[Meta], names: &Names) -> bool {
    let Some(k) = groups.iter().position(|g| g.id == id) else { return false };
    let (a, b): (Vec<usize>, Vec<usize>) = groups[k].files.iter().copied().partition(|&i| metas[i].utc.unwrap_or(0) < at_utc);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    groups[k] = build_group(id, a, metas, names);
    groups.insert(k + 1, build_group(new_id, b, metas, names));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nearest(lat: f64, lon: f64) -> Option<String> {
        let c = [("Londyn", 51.5, -0.12), ("Kraków", 50.06, 19.94), ("Zakopane", 49.3, 19.95), ("Gliwice", 50.29, 18.67)];
        c.iter().filter(|c| km((lat, lon), (c.1, c.2)) < 30.0).map(|c| c.0.to_string()).next()
    }
    fn is_place(w: &str) -> bool {
        ["londyn", "krakow", "zakopane", "gliwice", "chorwacja"].contains(&w)
    }
    fn names() -> Names<'static> {
        Names { nearest: &nearest, is_place: &is_place }
    }
    fn meta(dir: &str, name: &str, day: i64, hour: i64, gps: Option<(f64, f64)>) -> Meta {
        let t = days_from_civil(2025, 7, day) * 86400 + hour * 3600;
        Meta { path: format!("{dir}\\{name}"), dir: dir.into(), size: 1000 + t as u64 % 977, mtime: 0, kind: Kind::Photo, local: Some(t), utc: Some(t), tz_known: false, src: DateSrc::Exif, lat: gps.map(|g| g.0), lon: gps.map(|g| g.1), bad_date: false }
    }

    #[test]
    fn civil_roundtrip() {
        for d in [-1000, 0, 19000, 20000, 25000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        assert_eq!(day_string(naive_secs(2024, 8, 8, 10, 0, 0).unwrap()), "2024-08-08");
    }

    #[test]
    fn parses_exif_time_offsets_and_names() {
        assert_eq!(parse_exif_time("2024:08:08 14:03:11"), naive_secs(2024, 8, 8, 14, 3, 11));
        assert_eq!(parse_exif_time("2024-08-08 14:03:11"), naive_secs(2024, 8, 8, 14, 3, 11));
        assert_eq!(parse_exif_time("0000:00:00 00:00:00"), None);
        assert_eq!(parse_offset("+02:00"), Some(120));
        assert_eq!(parse_offset("-05:30"), Some(-330));
        assert_eq!(parse_offset("xx"), None);
        let now = naive_secs(2026, 12, 10, 0, 0, 0).unwrap();
        assert_eq!(date_from_name("IMG_20240808_101500.jpg", now), naive_secs(2024, 8, 8, 10, 15, 0));
        assert_eq!(date_from_name("PXL_20240808_101500123.jpg", now), naive_secs(2024, 8, 8, 10, 15, 0));
        assert_eq!(date_from_name("Screenshot_2024-08-08-10-15-00.png", now), naive_secs(2024, 8, 8, 12, 0, 0));
        assert_eq!(date_from_name("20240808.jpg", now), naive_secs(2024, 8, 8, 12, 0, 0));
        assert_eq!(date_from_name("DSC00123.jpg", now), None);
        assert_eq!(date_from_name("IMG_20990101_000000.jpg", now), None, "data z przyszłości to nie data zdjęcia");
        assert_eq!(date_from_name("IMG_1234567890.jpg", now), None);
    }

    #[test]
    fn date_from_name_survives_polish_letters_and_any_utf8() {
        // Błąd „Skan przerwany”: okno 10 bajtów kończyło się w środku litery „ę” i wycinanie &str wywoływało panikę.
        let now = naive_secs(2026, 12, 10, 0, 0, 0).unwrap();
        for n in ["Zdjęcie z komórki 1.jpg", "Wakacje żółć ęąść.jpg", "ąęćłńóśźż ąęćłńóśźż.jpg", "123ę4567-ęę.jpg", "日本語の写真ファイル名.jpg", "😀😀😀😀😀😀.jpg", "a-ę-b-ę-c-ę-d-ęę.jpg"] {
            assert_eq!(date_from_name(n, now), None, "{n}");
        }
        assert_eq!(date_from_name("Zdjęcie 2024-08-08 ąę.jpg", now), naive_secs(2024, 8, 8, 12, 0, 0));
        // każde okno przesunięte o jeden bajt względem liter wielobajtowych
        for pre in ["", "ę", "ęę", "ęęę", "😀"] {
            for post in ["", "ę", "😀"] {
                let n = format!("{pre}2024-08-08{post}.jpg");
                assert_eq!(date_from_name(&n, now), naive_secs(2024, 8, 8, 12, 0, 0), "{n}");
            }
        }
    }

    #[test]
    fn splits_trips_by_gap_and_distance_and_skips_small_groups() {
        let mut ms = Vec::new();
        for i in 0..40 {
            ms.push(meta("D:\\Camera", &format!("a{i}.jpg"), 14 + i / 15, 9 + i % 15, Some((51.5, -0.12))));
        }
        // dwa tygodnie później Kraków, 30 zdjęć
        for i in 0..30 {
            ms.push(meta("D:\\Camera", &format!("b{i}.jpg"), 28, i % 24 / 2 + 8, Some((50.06, 19.94))));
        }
        // 5 zdjęć: za mało
        for i in 0..5 {
            ms.push(meta("D:\\Camera", &format!("c{i}.jpg"), 20, 10, Some((49.3, 19.95))));
        }
        let pool: Vec<usize> = (0..ms.len()).collect();
        let p = Params { home_km: 0.0, ..Params::default() };
        let (g, left) = group(&ms, &pool, &p, &names(), 1);
        assert_eq!(g.len(), 2);
        assert_eq!(left.small, 5);
        assert!(g[0].name.starts_with("Kraków, 28 lipca"), "{}", g[0].name);
        assert!(g[1].name.starts_with("Londyn, 14 do 16 lipca 2025"), "{}", g[1].name);
        assert_eq!(g[1].n, 40);
        assert_eq!(g[1].days, 3);
    }

    #[test]
    fn distance_splits_even_without_a_time_gap() {
        let mut ms = Vec::new();
        for i in 0..20 {
            ms.push(meta("D:\\C", &format!("a{i}.jpg"), 14, 8 + i / 5, Some((50.06, 19.94))));
        }
        for i in 0..20 {
            ms.push(meta("D:\\C", &format!("b{i}.jpg"), 14, 13 + i / 5, Some((49.3, 19.95))));
        }
        let pool: Vec<usize> = (0..ms.len()).collect();
        let p = Params { home_km: 0.0, ..Params::default() };
        let (g, _) = group(&ms, &pool, &p, &names(), 1);
        assert_eq!(g.len(), 2, "Kraków i Zakopane tego samego dnia to dwie grupy");
    }

    #[test]
    fn photos_without_gps_join_neighbour_within_three_hours() {
        let mut ms = Vec::new();
        for i in 0..16 {
            ms.push(meta("D:\\C", &format!("a{i}.jpg"), 14, 8 + i / 4, Some((51.5, -0.12))));
        }
        for i in 0..4 {
            ms.push(meta("D:\\C", &format!("n{i}.jpg"), 14, 13, None));
        }
        let pool: Vec<usize> = (0..ms.len()).collect();
        let (g, _) = group(&ms, &pool, &Params { home_km: 0.0, ..Params::default() }, &names(), 1);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].n, 20);
        assert!((g[0].gps - 0.8).abs() < 1e-9);
    }

    #[test]
    fn screenshots_undated_and_home_do_not_make_trips() {
        let mut ms = Vec::new();
        // dom: 40 dni po 1 zdjęciu w Gliwicach plus wyjazd do Londynu
        for d in 1..=28 {
            ms.push(meta("D:\\C", &format!("h{d}.jpg"), d, 18, Some((50.29, 18.67))));
        }
        for i in 0..20 {
            ms.push(meta("D:\\C", &format!("l{i}.jpg"), 29 + i / 20, 9 + i % 10, Some((51.5, -0.12))));
        }
        let mut s = meta("D:\\C", "Screenshot_1.png", 5, 5, None);
        s.kind = Kind::Screenshot;
        ms.push(s);
        let mut u = meta("D:\\C", "x.jpg", 5, 5, None);
        u.local = None;
        u.utc = None;
        u.src = DateSrc::None;
        ms.push(u);
        let pool: Vec<usize> = (0..ms.len()).collect();
        let (g, left) = group(&ms, &pool, &Params::default(), &names(), 1);
        assert_eq!(left.home, 28, "dom wykryty automatycznie");
        assert_eq!(left.home_place.as_deref(), Some("Gliwice"));
        assert_eq!(left.screenshots, 1);
        assert_eq!(left.undated, 1);
        assert_eq!(g.len(), 1);
        assert!(g[0].name.starts_with("Londyn"));
    }

    #[test]
    fn classifies_good_bulk_and_unknown_dirs() {
        let mut ms = Vec::new();
        for i in 0..30 {
            ms.push(meta("Z:\\Foto\\Londyn, lipiec 2025", &format!("a{i}.jpg"), 14 + i / 10, 9 + i % 10, Some((51.5, -0.12))));
        }
        // zbiorczy: 12 miejsc, wiele miesięcy
        let places = [(51.5, -0.12), (50.06, 19.94), (49.3, 19.95), (48.85, 2.35), (52.5, 13.4), (41.9, 12.5)];
        for i in 0..60 {
            let mut m = meta("D:\\Telefon\\Wakacje inne", &format!("w{i}.jpg"), 1, 8, Some(places[i % 6]));
            m.local = Some(m.local.unwrap() + (i as i64) * 5 * 86400);
            m.utc = m.local;
            ms.push(m);
        }
        for i in 0..50 {
            ms.push(meta("D:\\Telefon\\Camera", &format!("c{i}.jpg"), 1 + i as i64 % 28, 8, None));
        }
        for i in 0..3 {
            ms.push(meta("Z:\\Ślub", &format!("s{i}.jpg"), 1, 8, None));
        }
        let d = classify_dirs(&ms, &names());
        let get = |s: &str| d.iter().find(|x| x.path.ends_with(s)).unwrap();
        assert_eq!(get("Londyn, lipiec 2025").kind, DirKind::Good);
        assert!(get("Londyn, lipiec 2025").excluded, "dobry katalog jest domyślnie wykluczony");
        assert!(!get("Camera").excluded);
        assert!(get("Ślub").excluded);
        assert_eq!(get("Camera").kind, DirKind::Bulk);
        assert_eq!(get("Wakacje inne").kind, DirKind::Bulk, "{}", get("Wakacje inne").why);
        assert_eq!(get("Ślub").kind, DirKind::Unknown);
    }

    #[test]
    fn matches_group_to_existing_good_dir_and_counts_duplicates() {
        let mut ms = Vec::new();
        let good = "Z:\\Foto\\Londyn, lipiec 2025";
        for i in 0..30 {
            ms.push(meta(good, &format!("a{i}.jpg"), 14 + i / 10, 9 + i % 10, Some((51.5, -0.12))));
        }
        // te same zdjęcia w zbiorczym (kopia z telefonu) plus nowe z tego samego wyjazdu
        let mut pool = Vec::new();
        for i in 0..30 {
            let mut m = ms[i].clone();
            m.dir = "D:\\Camera".into();
            m.path = format!("D:\\Camera\\a{i}.jpg");
            ms.push(m);
            pool.push(ms.len() - 1);
        }
        for i in 0..10 {
            ms.push(meta("D:\\Camera", &format!("new{i}.jpg"), 16, 12, Some((51.5, -0.12))));
            pool.push(ms.len() - 1);
        }
        // Kraków w zbiorczym bez dopasowania
        for i in 0..20 {
            ms.push(meta("D:\\Camera", &format!("k{i}.jpg"), 30, 8 + i / 4, Some((50.06, 19.94))));
            pool.push(ms.len() - 1);
        }
        let dirs = classify_dirs(&ms, &names());
        assert_eq!(dirs.iter().find(|d| d.path == good).unwrap().kind, DirKind::Good);
        let (mut g, _) = group(&ms, &pool, &Params { home_km: 0.0, ..Params::default() }, &names(), 1);
        match_existing(&mut g, &dirs, &ms);
        let lon = g.iter().find(|x| x.place.as_deref() == Some("Londyn")).unwrap();
        assert_eq!(lon.candidates.len(), 1);
        assert_eq!(lon.candidates[0].have, 30);
        let kr = g.iter().find(|x| x.place.as_deref() == Some("Kraków")).unwrap();
        assert!(kr.candidates.is_empty());
    }

    #[test]
    fn merge_and_split_roundtrip() {
        let mut ms = Vec::new();
        for i in 0..20 {
            ms.push(meta("D:\\C", &format!("a{i}.jpg"), 14, 8 + i / 4, Some((51.5, -0.12))));
        }
        for i in 0..20 {
            ms.push(meta("D:\\C", &format!("b{i}.jpg"), 20, 8 + i / 4, Some((51.5, -0.12))));
        }
        let pool: Vec<usize> = (0..ms.len()).collect();
        let n = names();
        let (mut g, _) = group(&ms, &pool, &Params { home_km: 0.0, ..Params::default() }, &n, 1);
        assert_eq!(g.len(), 2);
        let ids: Vec<u64> = g.iter().map(|x| x.id).collect();
        let id = merge_groups(&mut g, &ids, &ms, &n).unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].n, 40);
        let at = days_from_civil(2025, 7, 17) * 86400;
        assert!(split_group(&mut g, id, at, 99, &ms, &n));
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].n + g[1].n, 40);
        assert!(!split_group(&mut g, id, 0, 100, &ms, &n), "podział poza zakresem nic nie robi");
    }

    #[test]
    fn local_vs_utc_does_not_split_a_night_flight() {
        // Lot z Warszawy (+01:00) do Tokio (+09:00): czas UTC jest ciągły, więc to jedna grupa.
        let mut ms = Vec::new();
        for i in 0..20 {
            let mut m = meta("D:\\C", &format!("p{i}.jpg"), 10, 0, None);
            let utc = days_from_civil(2025, 7, 10) * 86400 + i as i64 * 3600;
            m.utc = Some(utc);
            let off = if i < 10 { 3600 } else { 9 * 3600 };
            m.local = Some(utc + off);
            m.tz_known = true;
            ms.push(m);
        }
        let pool: Vec<usize> = (0..ms.len()).collect();
        let (g, _) = group(&ms, &pool, &Params { home_km: 0.0, ..Params::default() }, &names(), 1);
        assert_eq!(g.len(), 1);
        assert!(g[0].tz_mixed);
    }

    #[test]
    fn excluded_dirs_are_targets_but_included_ones_are_not() {
        let mut ms = Vec::new();
        let d1 = "Z:\\Foto\\Londyn, lipiec 2025";
        for i in 0..30 {
            ms.push(meta(d1, &format!("a{i}.jpg"), 14 + i / 10, 9 + i % 10, Some((51.5, -0.12))));
        }
        let mut pool = Vec::new();
        for i in 0..20 {
            ms.push(meta("D:\\Camera", &format!("n{i}.jpg"), 15, 8 + i / 4, Some((51.5, -0.12))));
            pool.push(ms.len() - 1);
        }
        let mut dirs = classify_dirs(&ms, &names());
        let (mut g, _) = group(&ms, &pool, &Params { home_km: 0.0, ..Params::default() }, &names(), 1);
        match_existing(&mut g, &dirs, &ms);
        assert_eq!(g[0].candidates.len(), 1);
        // Paweł wybiera „Skanuj” dla tego katalogu: przestaje być celem.
        dirs.iter_mut().find(|d| d.path == d1).unwrap().excluded = false;
        match_existing(&mut g, &dirs, &ms);
        assert!(g[0].candidates.is_empty());
    }
}
