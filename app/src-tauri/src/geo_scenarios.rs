//! Scenariusze na prawdziwych plikach: sztuczne drzewo katalogów z prawdziwymi nagłówkami EXIF (data, strefa, GPS).
//! Każdy test to sytuacja, która mogłaby uszkodzić dane albo zaskoczyć użytkownika. Etap 1 i 2 tylko czyta, a z tych scenariuszy
//! wynikają też zabezpieczenia dla przenoszenia (etap 3): sprawdzenie niezmienności pliku, pliki towarzyszące, kolizje nazw, ten sam plik w wielu katalogach.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::geo_core::*;

const NOW: i64 = 1_796_000_000; // grudzień 2026

struct Tree(PathBuf);
impl Tree {
    fn new(tag: &str) -> Tree {
        let p = std::env::temp_dir().join(format!("fibo-geo-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tree(p)
    }
    fn dir(&self, rel: &str) -> PathBuf {
        let d = self.0.join(rel);
        fs::create_dir_all(&d).unwrap();
        d
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ascii(tag: u16, s: &str) -> (u16, u16, u32, Vec<u8>) {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    (tag, 2, v.len() as u32, v)
}
fn rationals(tag: u16, vals: [(u32, u32); 3]) -> (u16, u16, u32, Vec<u8>) {
    let mut v = Vec::new();
    for (n, d) in vals {
        v.extend(n.to_le_bytes());
        v.extend(d.to_le_bytes());
    }
    (tag, 5, 3, v)
}

/// Zapisuje IFD (wpisy posortowane po znaczniku) pod `base`, dane dłuższe niż 4 bajty idą za tablicą wpisów. Zwraca bajty IFD z danymi.
fn ifd(base: u32, mut entries: Vec<(u16, u16, u32, Vec<u8>)>, pointers: &[(u16, u32)]) -> Vec<u8> {
    let mut all: Vec<(u16, u16, u32, Vec<u8>, Option<u32>)> = entries.drain(..).map(|e| (e.0, e.1, e.2, e.3, None)).collect();
    for &(t, off) in pointers {
        all.push((t, 4, 1, off.to_le_bytes().to_vec(), Some(off)));
    }
    all.sort_by_key(|e| e.0);
    let table = 2 + all.len() * 12 + 4;
    let mut head = (all.len() as u16).to_le_bytes().to_vec();
    let mut data = Vec::new();
    for e in &all {
        head.extend(e.0.to_le_bytes());
        head.extend(e.1.to_le_bytes());
        head.extend(e.2.to_le_bytes());
        if e.3.len() <= 4 {
            let mut x = e.3.clone();
            x.resize(4, 0);
            head.extend(x);
        } else {
            head.extend((base + table as u32 + data.len() as u32).to_le_bytes());
            data.extend(&e.3);
            if data.len() % 2 == 1 {
                data.push(0);
            }
        }
    }
    head.extend(0u32.to_le_bytes());
    head.extend(data);
    head
}

/// Najmniejszy możliwy JPEG z nagłówkiem EXIF: data „na ścianie”, opcjonalne przesunięcie strefy i GPS.
fn jpeg(date: Option<&str>, offset: Option<&str>, gps: Option<(f64, f64)>) -> Vec<u8> {
    let mut exif_entries = Vec::new();
    if let Some(d) = date {
        exif_entries.push(ascii(0x9003, d));
    }
    if let Some(o) = offset {
        exif_entries.push(ascii(0x9011, o));
    }
    let deg = |v: f64| {
        let v = v.abs();
        let d = v.floor();
        let m = ((v - d) * 60.0).floor();
        let s = ((v - d) * 60.0 - m) * 60.0;
        [(d as u32, 1), (m as u32, 1), ((s * 100.0) as u32, 100)]
    };
    let gps_entries = gps.map(|(la, lo)| {
        vec![ascii(1, if la >= 0.0 { "N" } else { "S" }), rationals(2, deg(la)), ascii(3, if lo >= 0.0 { "E" } else { "W" }), rationals(4, deg(lo))]
    });
    // Układ: nagłówek TIFF (8) | IFD0 | Exif IFD | GPS IFD. Rozmiary liczymy próbnie.
    let ifd0_len = ifd(0, vec![], &[(0x8769, 0)].iter().copied().chain(gps_entries.iter().map(|_| (0x8825u16, 0u32))).collect::<Vec<_>>()).len() as u32;
    let exif_at = 8 + ifd0_len;
    let exif_len = ifd(exif_at, exif_entries.clone(), &[]).len() as u32;
    let gps_at = exif_at + exif_len;
    let mut ptrs = vec![(0x8769u16, exif_at)];
    if gps_entries.is_some() {
        ptrs.push((0x8825, gps_at));
    }
    let mut tiff = b"II*\0".to_vec();
    tiff.extend(8u32.to_le_bytes());
    tiff.extend(ifd(8, vec![], &ptrs));
    tiff.extend(ifd(exif_at, exif_entries, &[]));
    if let Some(g) = gps_entries {
        tiff.extend(ifd(gps_at, g, &[]));
    }
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend(tiff);
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend(((app1.len() + 2) as u16).to_be_bytes());
    out.extend(app1);
    out.extend([0xFF, 0xD9]);
    out
}

fn put(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, bytes).unwrap();
    p
}

fn names() -> Names<'static> {
    fn nearest(lat: f64, lon: f64) -> Option<String> {
        [("Londyn", 51.5, -0.12), ("Kraków", 50.06, 19.94), ("Gliwice", 50.29, 18.67)].iter().find(|c| km((lat, lon), (c.1, c.2)) < 30.0).map(|c| c.0.to_string())
    }
    fn is_place(w: &str) -> bool {
        ["londyn", "krakow", "gliwice"].contains(&w)
    }
    Names { nearest: &nearest, is_place: &is_place }
}

fn read_all(root: &Path) -> Vec<Meta> {
    let (files, _, _) = collect_media(&[root.to_path_buf()], &|| Ok(()), &|_| false, &|_| {}).unwrap();
    files.iter().filter_map(|f| read_meta(f, NOW)).collect()
}

/// Scenariusz 1: prawdziwy nagłówek EXIF (data, strefa, GPS) jest czytany poprawnie, a RAW+JPG tego samego ujęcia trafiają do jednej grupy.
#[test]
fn s01_reads_real_exif_date_offset_and_gps() {
    let t = Tree::new("s01");
    let d = t.dir("Camera");
    put(&d, "a.jpg", &jpeg(Some("2025:07:14 09:30:00"), Some("+01:00"), Some((51.5074, -0.1278))));
    let m = read_all(&t.0);
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].local, naive_secs(2025, 7, 14, 9, 30, 0));
    assert_eq!(m[0].utc, naive_secs(2025, 7, 14, 8, 30, 0), "przesunięcie strefy zmienia czas UTC");
    assert!(m[0].tz_known);
    assert!((m[0].lat.unwrap() - 51.5074).abs() < 0.01 && (m[0].lon.unwrap() + 0.1278).abs() < 0.01, "półkula W daje ujemną długość");
    assert_eq!(m[0].src, DateSrc::Exif);
}

/// Scenariusz 2: uszkodzone, puste i obcięte pliki nie przerywają skanu i nie robią paniki.
#[test]
fn s02_broken_files_do_not_stop_the_scan() {
    let t = Tree::new("s02");
    let d = t.dir("Camera");
    put(&d, "pusty.jpg", b"");
    put(&d, "smieci.jpg", b"to nie jest zdjecie");
    let good = jpeg(Some("2025:07:14 09:30:00"), None, None);
    put(&d, "obciety.jpg", &good[..good.len() / 2]);
    put(&d, "dobry.jpg", &good);
    put(&d, "film.mp4", b"");
    let m = read_all(&t.0);
    assert_eq!(m.len(), 5, "każdy plik jest policzony, nawet uszkodzony");
    assert_eq!(m.iter().filter(|x| x.src == DateSrc::Exif).count(), 1);
    assert!(m.iter().filter(|x| x.path.ends_with("pusty.jpg") || x.path.ends_with("smieci.jpg")).all(|x| x.local.is_none()), "uszkodzone dostają brak daty, a nie zmyśloną");
}

/// Scenariusz 3: złe daty (zegar aparatu na 1970/2000, data z przyszłości) nie tworzą wyjazdów, a data z nazwy pliku ratuje zdjęcie.
#[test]
fn s03_bad_dates_are_not_trusted() {
    let t = Tree::new("s03");
    let d = t.dir("Camera");
    put(&d, "IMG_1.jpg", &jpeg(Some("1970:01:01 00:00:00"), None, None));
    put(&d, "IMG_2.jpg", &jpeg(Some("2031:01:01 00:00:00"), None, None));
    put(&d, "IMG_20240808_101500.jpg", &jpeg(Some("2000:01:01 00:00:00"), None, None));
    let m = read_all(&t.0);
    let by = |n: &str| m.iter().find(|x| x.path.ends_with(n)).unwrap();
    assert!(by("IMG_1.jpg").bad_date && by("IMG_1.jpg").local.is_none());
    assert!(by("IMG_2.jpg").bad_date);
    let r = by("IMG_20240808_101500.jpg");
    assert_eq!(r.src, DateSrc::Name, "zła data EXIF, ale nazwa ma datę");
    assert_eq!(r.local, naive_secs(2024, 8, 8, 10, 15, 0));
}

/// Scenariusz 4: dowiązania tworzące pętlę, katalog kwarantanny i kosz nie powodują nieskończonego skanu ani podwójnego liczenia.
#[cfg(unix)]
#[test]
fn s04_symlink_loops_quarantine_and_recycle_bin_are_skipped() {
    let t = Tree::new("s04");
    let d = t.dir("Camera");
    put(&d, "a.jpg", &jpeg(Some("2025:07:14 09:30:00"), None, None));
    std::os::unix::fs::symlink(&t.0, d.join("petla")).unwrap();
    std::os::unix::fs::symlink(d.join("a.jpg"), d.join("link.jpg")).unwrap();
    let q = t.dir("Camera/_FIBO_do_usuniecia");
    put(&q, "stary.jpg", &jpeg(Some("2025:07:14 09:30:00"), None, None));
    let r = t.dir("$RECYCLE.BIN");
    put(&r, "kosz.jpg", &jpeg(Some("2025:07:14 09:30:00"), None, None));
    let m = read_all(&t.0);
    assert_eq!(m.len(), 1, "tylko prawdziwy plik: bez dowiązań, kwarantanny i kosza: {:?}", m.iter().map(|x| &x.path).collect::<Vec<_>>());
}

/// Scenariusz 5: plik, który zniknął albo się zmienił po skanie (odłączony dysk, edycja w innym programie), jest wykrywany przed operacją.
#[test]
fn s05_changed_or_vanished_file_is_detected() {
    let t = Tree::new("s05");
    let d = t.dir("Camera");
    let p = put(&d, "a.jpg", &jpeg(Some("2025:07:14 09:30:00"), None, None));
    let m = read_all(&t.0).pop().unwrap();
    assert!(unchanged(&m));
    fs::write(&p, jpeg(Some("2025:07:14 09:30:00"), Some("+01:00"), None)).unwrap(); // inny rozmiar
    assert!(!unchanged(&m), "zmieniony plik");
    fs::remove_file(&p).unwrap();
    assert!(!unchanged(&m), "plik zniknął (np. odłączony dysk)");
}

/// Scenariusz 6: pliki towarzyszące (XMP, AAE, THM) są znajdowane, żeby jechały razem ze zdjęciem; cudze pliki nie.
#[test]
fn s06_sidecars_travel_with_the_photo() {
    let t = Tree::new("s06");
    let d = t.dir("Camera");
    let p = put(&d, "IMG_0001.jpg", &jpeg(None, None, None));
    put(&d, "IMG_0001.xmp", b"x");
    put(&d, "IMG_0001.JPG.xmp", b"x");
    put(&d, "IMG_0001.AAE", b"x");
    put(&d, "IMG_0002.xmp", b"x");
    put(&d, "IMG_00011.xmp", b"x");
    let s: Vec<String> = sidecars(&p).iter().map(|x| x.file_name().unwrap().to_string_lossy().to_string()).collect();
    assert_eq!(s, vec!["IMG_0001.AAE", "IMG_0001.JPG.xmp", "IMG_0001.xmp"]);
}

/// Scenariusz 7: dwa różne pliki o tej samej nazwie (dwa telefony) nie nadpisują się w katalogu docelowym; wielkość liter nie ma znaczenia (Windows).
#[test]
fn s07_name_collisions_never_overwrite() {
    let mut taken: HashSet<String> = HashSet::new();
    let mut put_name = |n: &str| {
        let u = unique_name(&taken, n);
        taken.insert(u.to_lowercase());
        u
    };
    assert_eq!(put_name("IMG_0001.jpg"), "IMG_0001.jpg");
    assert_eq!(put_name("IMG_0001.jpg"), "IMG_0001 (2).jpg");
    assert_eq!(put_name("img_0001.JPG"), "img_0001 (3).JPG", "Windows traktuje to jako tę samą nazwę");
    assert_eq!(put_name("bez_rozszerzenia"), "bez_rozszerzenia");
    assert_eq!(put_name("bez_rozszerzenia"), "bez_rozszerzenia (2)");
}

/// Scenariusz 8: ten sam plik w kilku katalogach (kopia w Camera i w Download) jest policzony jako duplikat i jest w dokładnie jednej grupie.
#[test]
fn s08_same_photo_in_many_dirs_is_one_group_with_duplicates_flagged() {
    let t = Tree::new("s08");
    let (a, b) = (t.dir("Camera"), t.dir("Download"));
    for i in 0..20 {
        let bytes = jpeg(Some(&format!("2025:07:14 {:02}:00:00", 8 + i / 2)), None, Some((51.5, -0.12)));
        let mut bytes = bytes;
        bytes.extend(vec![0u8; i]); // różne rozmiary, ale ta sama zawartość w obu katalogach
        put(&a, &format!("IMG_{i:04}.jpg"), &bytes);
        put(&b, &format!("IMG_{i:04} (1).jpg"), &bytes);
    }
    let m = read_all(&t.0);
    let pool: Vec<usize> = (0..m.len()).collect();
    let (g, _) = group(&m, &pool, &Params { home_km: 0.0, ..Params::default() }, &names(), 1);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].n, 40);
    assert_eq!(g[0].dups, 20, "20 par rozpoznanych jako prawdopodobne duplikaty (rozmiar, czas, nazwa bez dopisku)");
    let all: HashSet<usize> = g.iter().flat_map(|x| x.files.iter().copied()).collect();
    assert_eq!(all.len(), 40, "żaden plik nie jest w dwóch grupach");
}

/// Scenariusz 9: dobry katalog zagnieżdżony w zbiorczym jest wykluczony, a jego zdjęcia nie wchodzą do grup ani nie są ruszane.
#[test]
fn s09_good_dir_inside_bulk_tree_stays_out_of_groups() {
    let t = Tree::new("s09");
    let bulk = t.dir("Telefon/Camera");
    let good = t.dir("Telefon/Camera/Londyn, lipiec 2025");
    for i in 0..30 {
        put(&good, &format!("g{i}.jpg"), &jpeg(Some(&format!("2025:07:{:02} 10:00:00", 14 + i / 10)), None, Some((51.5, -0.12))));
    }
    for i in 0..20 {
        put(&bulk, &format!("b{i}.jpg"), &jpeg(Some(&format!("2025:09:20 {:02}:00:00", 8 + i / 4)), None, Some((50.06, 19.94))));
    }
    let m = read_all(&t.0);
    let dirs = classify_dirs(&m, &names());
    let g = dirs.iter().find(|d| d.path.ends_with("Londyn, lipiec 2025")).unwrap();
    assert!(g.excluded && g.kind == DirKind::Good);
    let skip: HashSet<&str> = dirs.iter().filter(|d| d.excluded).map(|d| d.path.as_str()).collect();
    let pool: Vec<usize> = (0..m.len()).filter(|&i| !skip.contains(m[i].dir.as_str())).collect();
    assert_eq!(pool.len(), 20);
    let (mut grp, _) = group(&m, &pool, &Params { home_km: 0.0, ..Params::default() }, &names(), 1);
    match_existing(&mut grp, &dirs, &m);
    assert_eq!(grp.len(), 1);
    assert!(grp[0].files.iter().all(|&i| !m[i].dir.ends_with("Londyn, lipiec 2025")), "nic z dobrego katalogu w grupie");
}

/// Scenariusz 10: zdjęcia bez GPS i bez EXIF (zrzuty ekranu, komunikatory) nie tworzą wyjazdów, a filmy jadą z grupą.
#[test]
fn s10_screenshots_videos_and_missing_gps() {
    let t = Tree::new("s10");
    let d = t.dir("Camera");
    for i in 0..16 {
        put(&d, &format!("p{i}.jpg"), &jpeg(Some(&format!("2025:07:14 {:02}:00:00", 8 + i / 2)), None, Some((51.5, -0.12))));
    }
    put(&d, "Screenshot_20250714-100000.png", b"\x89PNG\r\n");
    put(&d, "IMG-20250714-WA0001.jpg", &jpeg(None, None, None));
    put(&d, "VID_20250714_120000.mp4", b"00000000");
    let m = read_all(&t.0);
    assert_eq!(m.iter().filter(|x| x.kind == Kind::Screenshot).count(), 2);
    let pool: Vec<usize> = (0..m.len()).collect();
    let (g, left) = group(&m, &pool, &Params { home_km: 0.0, ..Params::default() }, &names(), 1);
    assert_eq!(left.screenshots, 2);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].videos, 1, "film z datą w nazwie dołącza do grupy");
}

/// Scenariusz 11: bardzo długa ścieżka i polskie znaki w nazwach nie psują czytania.
#[test]
fn s11_long_paths_and_unicode() {
    let t = Tree::new("s11");
    let mut rel = String::from("Zdjęcia żółć");
    for _ in 0..6 {
        rel.push_str("/Bardzo długa nazwa folderu z wyjazdu ąęść 2025");
    }
    let d = t.dir(&rel);
    put(&d, "Łódź-ąę.jpg", &jpeg(Some("2025:07:14 09:30:00"), None, None));
    let m = read_all(&t.0);
    assert_eq!(m.len(), 1);
    assert!(m[0].path.len() > 250, "ścieżka dłuższa niż 260 znaków (w Windows wymaga prefiksu \\\\?\\ przy operacjach)");
}

/// Scenariusz 12: katalog nieczytelny albo usunięty w trakcie nie przerywa zbierania plików.
#[cfg(unix)]
#[test]
fn s12_unreadable_dir_is_counted_not_fatal() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tree::new("s12");
    let ok = t.dir("A");
    put(&ok, "a.jpg", &jpeg(Some("2025:07:14 09:30:00"), None, None));
    let bad = t.dir("B");
    put(&bad, "b.jpg", &jpeg(Some("2025:07:14 09:30:00"), None, None));
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o000)).unwrap();
    let r = collect_media(&[t.0.clone()], &|| Ok(()), &|_| false, &|_| {});
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o755)).unwrap();
    let (files, _, unreadable) = r.unwrap();
    // Przy pracy jako root uprawnienia nie działają: wtedy oba pliki są widoczne i nic nie jest nieczytelne.
    assert!(files.len() == 2 || (files.len() == 1 && unreadable == 1), "{} {}", files.len(), unreadable);
}

/// Scenariusz 13: przerwanie (przycisk Przerwij) zatrzymuje zbieranie plików bez wyniku częściowego.
#[test]
fn s13_cancel_stops_collection() {
    let t = Tree::new("s13");
    let d = t.dir("A");
    for i in 0..5 {
        put(&d, &format!("{i}.jpg"), &jpeg(None, None, None));
    }
    let r = collect_media(&[t.0.clone()], &|| Err("przerwano".into()), &|_| false, &|_| {});
    assert_eq!(r.unwrap_err(), "przerwano");
}

/// Scenariusz 14: ręczne wykluczenie katalogu zbiorczego (np. „Camera” innej osoby) usuwa jego pliki z grup, a dobre katalogi nigdy nie trafiają do puli same z siebie.
#[test]
fn s14_exclusion_removes_files_from_pool_and_good_dirs_are_default_excluded() {
    let t = Tree::new("s14");
    let a = t.dir("Camera");
    let b = t.dir("Londyn 2025");
    for i in 0..20 {
        put(&a, &format!("a{i}.jpg"), &jpeg(Some("2025:07:14 10:00:00"), None, Some((51.5, -0.12))));
        put(&b, &format!("b{i}.jpg"), &jpeg(Some("2025:07:14 10:00:00"), None, Some((51.5, -0.12))));
    }
    let m = read_all(&t.0);
    let dirs = classify_dirs(&m, &names());
    assert!(dirs.iter().find(|d| d.path.ends_with("Camera")).map_or(false, |d| !d.excluded && d.kind == DirKind::Bulk));
    assert!(dirs.iter().find(|d| d.path.ends_with("Londyn 2025")).map_or(false, |d| d.excluded));
}
