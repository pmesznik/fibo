//! Scenariusze Księgi dysków na prawdziwych plikach: sztuczne dyski to osobne katalogi z atrapą systemu dysków.
//! Każdy test to sytuacja, która mogłaby zgubić zdjęcie albo oszukać mapę kopii (dysk odłączony w trakcie, ta sama zawartość pod inną literą,
//! dwa dyski z tymi samymi plikami, plik zmieniony lub zniknięty po skanie, zbieżne odciski, pliki tylko w chmurze, uszkodzona księga, zamknięcie w środku zapisu,
//! skany jednocześnie, bardzo długie ścieżki). Z nich wynikają zabezpieczenia opisane w `book_core`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::book_core::*;
use crate::diskops_core::Ctl;

struct D {
    id: String,
    mount: PathBuf,
    online: bool,
}

/// Atrapa systemu dysków: każdy „dysk” to katalog, litera (korzeń) może się zmienić, a dysk można „odłączyć”.
struct Fake {
    disks: Mutex<Vec<D>>,
    cloud: AtomicBool,
    /// Wywoływane dla każdego pliku w trakcie spisu (do symulowania zdarzeń w środku skanu).
    hook: Mutex<Option<Box<dyn Fn(&Path) + Send>>>,
}

impl Fake {
    fn new() -> Fake {
        Fake { disks: Mutex::new(vec![]), cloud: AtomicBool::new(true), hook: Mutex::new(None) }
    }
    fn add(&self, id: &str, mount: &Path) {
        self.disks.lock().unwrap().push(D { id: id.into(), mount: mount.to_path_buf(), online: true });
    }
    fn set_online(&self, id: &str, on: bool) {
        for d in self.disks.lock().unwrap().iter_mut().filter(|d| d.id == id) {
            d.online = on;
        }
    }
    fn remount(&self, id: &str, mount: &Path) {
        for d in self.disks.lock().unwrap().iter_mut().filter(|d| d.id == id) {
            d.mount = mount.to_path_buf();
        }
    }
}

fn vol(d: &D) -> Volume {
    Volume { id: d.id.clone(), label: d.id.clone(), fs: "NTFS".into(), total: 1 << 40, mount: d.mount.clone() }
}

impl Vols for Fake {
    fn volume_of(&self, p: &Path) -> Option<Volume> {
        self.disks.lock().unwrap().iter().filter(|d| d.online && p.starts_with(&d.mount)).max_by_key(|d| d.mount.as_os_str().len()).map(vol)
    }
    fn mounts(&self) -> Vec<Volume> {
        self.disks.lock().unwrap().iter().filter(|d| d.online).map(vol).collect()
    }
    fn cloud_only(&self, md: &fs::Metadata) -> bool {
        let _ = md;
        false
    }
    fn parallelism(&self, _v: &Volume) -> usize {
        3
    }
}

/// Atrapa z regułą chmury po nazwie: plik „cloud_*” jest tylko w chmurze, dopóki flaga `cloud` jest włączona.
struct CloudFake(Fake);
impl Vols for CloudFake {
    fn volume_of(&self, p: &Path) -> Option<Volume> {
        self.0.volume_of(p)
    }
    fn mounts(&self) -> Vec<Volume> {
        self.0.mounts()
    }
    fn cloud_only(&self, _md: &fs::Metadata) -> bool {
        // Nazwa pliku nie jest dostępna z metadanych: reguła chmury działa po rozmiarze 777 bajtów (znacznik w testach).
        self.0.cloud.load(Ordering::SeqCst) && _md.len() == 777
    }
}

struct Tree(PathBuf);
impl Tree {
    fn new(tag: &str) -> Tree {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("fibo-book-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tree(p)
    }
    fn dir(&self, rel: &str) -> PathBuf {
        let d = self.0.join(rel);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn book(&self) -> Book {
        Book::open(&self.0.join("ksiega").join("book.db")).unwrap()
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Zawartość o zadanej długości, zależna od ziarna (różne ziarna dają różne próbki z początku, środka i końca).
fn blob(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i as u32).wrapping_mul(31).wrapping_add(seed as u32 * 97) >> 3) as u8 ^ seed).collect()
}
fn put(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, data).unwrap();
    p
}
const BIG: usize = 600_000;

fn scan(book: &Book, v: &dyn Vols, roots: &[&Path]) -> ScanSummary {
    let roots: Vec<PathBuf> = roots.iter().map(|p| p.to_path_buf()).collect();
    scan_roots(book, v, &roots, &Ctl::default(), &ScanOpts::default(), &|_| None, &|_| {}).unwrap()
}
fn no_cp(_: &Path) -> Option<PathBuf> {
    None
}
fn guard(book: &Book, v: &dyn Vols, files: &[&Path], doomed: &[&Path]) -> GuardReport {
    let f: Vec<PathBuf> = files.iter().map(|p| p.to_path_buf()).collect();
    let d: Vec<PathBuf> = doomed.iter().map(|p| p.to_path_buf()).collect();
    guard_files(book, v, &f, &d, &no_cp, &plain_hasher).unwrap()
}
fn touch_later(p: &Path) {
    let f = fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)).unwrap();
}

#[test]
fn large_unique_files_are_never_read_in_full() {
    let t = Tree::new("fast");
    let a = t.dir("A");
    for i in 0..5 {
        put(&a, &format!("d/big{i}.jpg"), &blob(i, BIG));
    }
    put(&a, "d/small.jpg", &blob(9, 1000));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    let s = scan(&b, &f, &[&a]);
    let o = &s.disks[0];
    assert_eq!(o.status, Status::Done);
    assert_eq!(o.files, 6);
    // 5 dużych plików po 3 próbki po 64 KB, mały w całości: ułamek zawartości.
    assert!(o.read_bytes < 5 * 3 * 65536 + 1000 + 10, "przeczytano {}", o.read_bytes);
    assert_eq!(s.confirmed, 0, "bez kandydatów na kopie nie liczymy pełnych sum");
    let m = b.summary().unwrap();
    assert_eq!(m.single.groups, 6);
    assert_eq!(m.multi.groups + m.one_disk.groups + m.unresolved, 0);
}

#[test]
fn rescan_skips_unchanged_files_and_reads_changed_ones() {
    let t = Tree::new("rescan");
    let a = t.dir("A");
    for i in 0..4 {
        put(&a, &format!("f{i}.jpg"), &blob(i, BIG));
    }
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    scan(&b, &f, &[&a]);
    let s = scan(&b, &f, &[&a]);
    assert_eq!((s.disks[0].unchanged, s.disks[0].read_bytes), (4, 0));
    put(&a, "f2.jpg", &blob(50, BIG + 10));
    put(&a, "nowy.jpg", &blob(60, 500));
    let s = scan(&b, &f, &[&a]);
    assert_eq!((s.disks[0].changed, s.disks[0].added, s.disks[0].unchanged), (1, 1, 3));
}

#[test]
fn same_files_on_two_disks_are_confirmed_by_full_sha256() {
    let t = Tree::new("two");
    let (a, c) = (t.dir("A"), t.dir("B"));
    for i in 0..3 {
        put(&a, &format!("x/p{i}.jpg"), &blob(i, BIG));
        put(&c, &format!("kopia/q{i}.jpg"), &blob(i, BIG));
    }
    put(&a, "x/tylko_a.jpg", &blob(80, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    let s = scan(&b, &f, &[&a, &c]);
    assert_eq!(s.disks.len(), 2);
    assert!(s.confirmed >= 3, "kandydaci na kopie dostają pełny SHA-256: {}", s.confirmed);
    let m = b.summary().unwrap();
    assert_eq!(m.multi.groups, 3);
    assert_eq!(m.multi.files, 6);
    assert_eq!(m.single.groups, 1);
    assert_eq!(m.by_disks, vec![1, 3, 0, 0]);
    let singles = b.singles(None, 10, 0).unwrap();
    assert_eq!(singles.len(), 1);
    assert_eq!(singles[0].rel, "x/tylko_a.jpg");
    let disks = b.disks().unwrap();
    assert_eq!(disks.iter().find(|d| d.id == "A").unwrap().unique_files, 1);
    assert_eq!(disks.iter().find(|d| d.id == "B").unwrap().unique_files, 0);
    let copies = b.copies_of("A", "x/p1.jpg").unwrap();
    assert_eq!(copies.len(), 2);
    assert!(copies.iter().all(|c| c.confirmed));
}

#[test]
fn copies_only_on_one_disk_are_not_a_backup() {
    let t = Tree::new("onedisk");
    let a = t.dir("A");
    put(&a, "1/a.jpg", &blob(1, BIG));
    put(&a, "2/a_kopia.jpg", &blob(1, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    scan(&b, &f, &[&a]);
    let m = b.summary().unwrap();
    assert_eq!((m.one_disk.groups, m.one_disk.files, m.multi.groups, m.single.groups), (1, 2, 0, 0));
    assert_eq!(m.by_disks, vec![1, 0, 0, 0]);
}

#[test]
fn same_disk_under_another_letter_is_the_same_disk() {
    let t = Tree::new("letter");
    let a = t.dir("E");
    for i in 0..3 {
        put(&a, &format!("rok/f{i}.jpg"), &blob(i, BIG));
    }
    let (b, f) = (t.book(), Fake::new());
    f.add("DYSK-1234", &a);
    scan(&b, &f, &[&a]);
    // Ten sam dysk po ponownym podłączeniu dostaje inną „literę”.
    let g = t.0.join("G");
    fs::rename(&a, &g).unwrap();
    f.remount("DYSK-1234", &g);
    let s = scan(&b, &f, &[&g]);
    assert_eq!((s.disks[0].unchanged, s.disks[0].added, s.disks[0].removed), (3, 0, 0), "nic nie jest czytane ani doliczane drugi raz");
    assert_eq!(b.disks().unwrap().len(), 1);
    assert_eq!(b.summary().unwrap().files, 3);
    assert_eq!(b.summary().unwrap().single.groups, 3, "żadnych fałszywych kopii samego siebie");
}

#[test]
fn disk_unplugged_during_scan_keeps_everything_and_resumes() {
    let t = Tree::new("unplug");
    let a = t.dir("A");
    for i in 0..600 {
        put(&a, &format!("f{i:04}.jpg"), &blob((i % 200) as u8, 300 + i));
    }
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    // Pierwszy, pełny skan.
    let s = scan(&b, &f, &[&a]);
    assert_eq!(s.disks[0].status, Status::Done);
    // Pliki zmieniają się, skan startuje od nowa, a dysk „odłącza się” po 250 przeczytanych plikach.
    for i in 0..600 {
        put(&a, &format!("f{i:04}.jpg"), &blob(((i + 1) % 200) as u8, 301 + i));
    }
    let n = AtomicUsize::new(0);
    let fr = &f;
    let ph = |_: &Path| {
        if n.fetch_add(1, Ordering::SeqCst) == 250 {
            fr.set_online("A", false);
        }
        None
    };
    let roots = vec![a.clone()];
    let s = scan_roots(&b, &f, &roots, &Ctl::default(), &ScanOpts { with_ph: true }, &ph, &|_| {}).unwrap();
    assert_eq!(s.disks[0].status, Status::Offline);
    assert_eq!(b.summary().unwrap().files, 600, "żaden wpis nie zniknął, bo dysk był tylko odłączony");
    assert!(!b.disks().unwrap()[0].complete, "księga nie udaje, że zna dysk w całości");
    // Dysk wraca: skan dokańcza, pliki już zapisane nie są czytane od nowa.
    f.set_online("A", true);
    let s = scan(&b, &f, &[&a]);
    assert_eq!(s.disks[0].status, Status::Done);
    assert!(s.disks[0].unchanged > 150 && s.disks[0].unchanged < 600, "wznowienie pomija to, co już zapisano: {}", s.disks[0].unchanged);
    assert!(b.disks().unwrap()[0].complete);
}

#[test]
fn cancel_never_removes_entries() {
    let t = Tree::new("cancel");
    let a = t.dir("A");
    for i in 0..10 {
        put(&a, &format!("f{i}.jpg"), &blob(i, 1000 + i as usize));
    }
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    scan(&b, &f, &[&a]);
    fs::remove_file(a.join("f3.jpg")).unwrap();
    for i in 0..10 {
        let _ = fs::write(a.join(format!("f{i}.jpg")), blob(i + 100, 2000 + i as usize));
    }
    let ctl = Ctl::default();
    let ph = |_: &Path| {
        ctl.set(2);
        None
    };
    let s = scan_roots(&b, &f, &[a.clone()], &ctl, &ScanOpts { with_ph: true }, &ph, &|_| {}).unwrap();
    assert_eq!(s.disks[0].status, Status::Cancelled);
    assert_eq!(b.summary().unwrap().files, 10, "przerwanie nie czyści księgi, także z wpisu po skasowanym pliku");
}

#[test]
fn removed_files_leave_the_book_only_after_a_clean_full_scan() {
    let t = Tree::new("gone");
    let a = t.dir("A");
    put(&a, "a.jpg", &blob(1, 500));
    put(&a, "sub/b.jpg", &blob(2, 500));
    put(&a, "sub/c.jpg", &blob(3, 500));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    scan(&b, &f, &[&a]);
    fs::remove_file(a.join("sub/b.jpg")).unwrap();
    // Skan tylko podfolderu usuwa wpisy tylko z podfolderu.
    fs::remove_file(a.join("a.jpg")).unwrap();
    let s = scan(&b, &f, &[&a.join("sub")]);
    assert_eq!(s.disks[0].removed, 1);
    assert_eq!(b.summary().unwrap().files, 2, "a.jpg leży poza skanowanym folderem, więc wpis zostaje do następnego skanu całości");
    assert!(!b.disks().unwrap()[0].complete);
    let s = scan(&b, &f, &[&a]);
    assert_eq!(s.disks[0].removed, 1);
    assert!(b.disks().unwrap()[0].complete);
}

#[test]
fn file_changed_after_scan_is_not_a_valid_copy() {
    let t = Tree::new("stale");
    let (a, c) = (t.dir("A"), t.dir("B"));
    let orig = put(&a, "f.jpg", &blob(1, BIG));
    let copy = put(&c, "f.jpg", &blob(1, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    scan(&b, &f, &[&a, &c]);
    let g = guard(&b, &f, &[&orig], &[&orig]);
    assert_eq!((g.safe, g.last), (1, 0));
    // Kopia zmieniona po skanie (inny czas): księga jest nieświeża, więc to nie jest już pewna kopia.
    touch_later(&copy);
    let g = guard(&b, &f, &[&orig], &[&orig]);
    assert_eq!((g.safe, g.last), (0, 1));
    assert!(g.blocked());
    // To samo, gdy kopia ma ten sam rozmiar i czas, ale inną zawartość: pełny SHA-256 na żywo to wychwytuje.
    let mut d = blob(1, BIG);
    d[100_000] ^= 0xff;
    let md = fs::metadata(&copy).unwrap().modified().unwrap();
    fs::write(&copy, &d).unwrap();
    fs::OpenOptions::new().write(true).open(&copy).unwrap().set_modified(md).unwrap();
    // przywracamy czas z księgi (sprzed touch_later)
    let t0 = fs::metadata(&orig).unwrap().modified().unwrap();
    fs::OpenOptions::new().write(true).open(&copy).unwrap().set_modified(t0).unwrap();
    let g = guard(&b, &f, &[&orig], &[&orig]);
    assert_eq!(g.safe, 0, "kopia z inną zawartością nie ratuje oryginału");
}

#[test]
fn file_changed_after_scan_is_unknown_to_the_guard() {
    let t = Tree::new("stale2");
    let (a, c) = (t.dir("A"), t.dir("B"));
    let orig = put(&a, "f.jpg", &blob(1, BIG));
    put(&c, "f.jpg", &blob(1, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    scan(&b, &f, &[&a, &c]);
    touch_later(&orig);
    let g = guard(&b, &f, &[&orig], &[&orig]);
    assert_eq!(g.unknown, 1, "plik zmieniony po skanie nie jest tym, co księga pamięta");
    assert!(g.blocked());
}

#[test]
fn copy_vanished_after_scan_means_last_copy() {
    let t = Tree::new("vanish");
    let (a, c) = (t.dir("A"), t.dir("B"));
    let orig = put(&a, "f.jpg", &blob(1, BIG));
    let copy = put(&c, "f.jpg", &blob(1, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    scan(&b, &f, &[&a, &c]);
    fs::remove_file(&copy).unwrap();
    let g = guard(&b, &f, &[&orig], &[&orig]);
    assert_eq!(g.last, 1);
    assert!(g.blocked());
    assert_eq!(g.items[0].path, orig.display().to_string());
}

#[test]
fn guard_cases_last_offline_doomed_and_counterpart() {
    let t = Tree::new("guard");
    let (a, c, d) = (t.dir("A"), t.dir("B"), t.dir("C"));
    let solo = put(&a, "solo.jpg", &blob(1, BIG));
    let two_a = put(&a, "dwa.jpg", &blob(2, BIG));
    let two_b = put(&c, "dwa_kopia.jpg", &blob(2, BIG));
    let off_a = put(&a, "tylko_offline.jpg", &blob(3, BIG));
    put(&d, "tylko_offline_kopia.jpg", &blob(3, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    f.add("C", &d);
    scan(&b, &f, &[&a, &c, &d]);
    // Ostatnia kopia: zablokowane.
    let g = guard(&b, &f, &[&solo], &[&solo]);
    assert_eq!((g.last, g.safe), (1, 0));
    // Jest kopia na innym dysku: bezpiecznie.
    assert_eq!(guard(&b, &f, &[&two_a], &[&two_a]).safe, 1);
    // Obie kopie mają zniknąć w tej samej operacji: kopia w usuwanym folderze się nie liczy.
    let g = guard(&b, &f, &[&two_a], &[&a, &c]);
    assert_eq!(g.last, 1);
    let _ = two_b;
    // Jedyna inna kopia jest na dysku odłączonym: nie da się jej sprawdzić, więc blokada (spis mógł się zestarzeć).
    f.set_online("C", false);
    let g = guard(&b, &f, &[&off_a], &[&off_a]);
    assert_eq!((g.offline, g.safe), (1, 0));
    assert!(g.blocked());
    assert!(g.items[0].note.contains("odłączonym"));
    // Plik, którego księga nie zna: brak pewności, blokada.
    let nowy = put(&a, "nowy.jpg", &blob(7, BIG));
    assert_eq!(guard(&b, &f, &[&nowy], &[&nowy]).unknown, 1);
    // Zastępnik w katalogu, który zostaje (Porządki): liczy się tylko przy tym samym pełnym SHA-256.
    let keep = t.dir("zostaje");
    put(&keep, "nowy.jpg", &blob(7, BIG));
    let cp = |p: &Path| Some(keep.join(p.file_name().unwrap()));
    let r = guard_files(&b, &f, &[nowy.clone()], &[nowy.clone()], &cp, &plain_hasher).unwrap();
    assert_eq!(r.safe, 1);
    put(&keep, "nowy.jpg", &blob(8, BIG));
    let r = guard_files(&b, &f, &[nowy.clone()], &[nowy.clone()], &cp, &plain_hasher).unwrap();
    assert_eq!(r.safe, 0, "zastępnik o innej zawartości nie ratuje pliku");
}

#[test]
fn colliding_quick_fingerprints_are_told_apart_by_full_sha256() {
    let t = Tree::new("collide");
    let (a, c) = (t.dir("A"), t.dir("B"));
    let x = blob(5, BIG);
    let mut y = x.clone();
    y[100_000] ^= 0x55; // poza próbkami (początek, środek, koniec): ten sam rozmiar i ten sam tani odcisk
    let pa = put(&a, "f.jpg", &x);
    put(&c, "f.jpg", &y);
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    let s = scan(&b, &f, &[&a, &c]);
    assert!(s.confirmed >= 2, "zbieżny odcisk wymusza pełny SHA-256");
    let m = b.summary().unwrap();
    assert_eq!((m.multi.groups, m.one_disk.groups, m.single.groups), (0, 0, 2), "różna zawartość to nie kopie, mimo tego samego odcisku");
    assert_eq!(guard(&b, &f, &[&pa], &[&pa]).last, 1);
}

#[test]
fn candidates_on_an_offline_disk_wait_for_confirmation_instead_of_being_called_single() {
    let t = Tree::new("unres");
    let (a, c) = (t.dir("A"), t.dir("B"));
    put(&a, "f.jpg", &blob(1, BIG));
    put(&c, "f.jpg", &blob(1, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    scan(&b, &f, &[&a]);
    assert_eq!(b.summary().unwrap().single.groups, 1);
    // Dysk A zostaje odłączony; skanujemy B: ten sam odcisk, ale A nie da się teraz przeczytać w całości.
    f.set_online("A", false);
    scan(&b, &f, &[&c]);
    let m = b.summary().unwrap();
    assert_eq!((m.unresolved, m.single.groups, m.multi.groups), (2, 0, 0), "nie twierdzimy ani „jedyna kopia”, ani „jest kopia”");
    assert_eq!(b.disks().unwrap().iter().map(|d| d.unresolved).sum::<u64>(), 2);
    // Po ponownym podłączeniu A kolejny skan potwierdza kopie.
    f.set_online("A", true);
    scan(&b, &f, &[&a]);
    let m = b.summary().unwrap();
    assert_eq!((m.unresolved, m.multi.groups), (0, 1));
}

#[test]
fn cloud_only_files_are_recorded_but_never_downloaded() {
    let t = Tree::new("cloud");
    let a = t.dir("A");
    put(&a, "w_chmurze.jpg", &blob(1, 777));
    put(&a, "lokalny.jpg", &blob(2, 500));
    let f = CloudFake(Fake::new());
    f.0.add("A", &a);
    let b = t.book();
    let s = scan_roots(&b, &f, &[a.clone()], &Ctl::default(), &ScanOpts::default(), &|_| None, &|_| {}).unwrap();
    assert_eq!(s.disks[0].cloud, 1);
    assert_eq!(s.disks[0].read_bytes, 500, "plik tylko w chmurze nie został otwarty");
    let m = b.summary().unwrap();
    assert_eq!((m.unchecked, m.unchecked_cloud, m.single.groups), (1, 1, 1), "plik bez odcisku nie jest ani kopią, ani „jedynym egzemplarzem”");
    // Ten sam plik po pobraniu z chmury dostaje odcisk.
    f.0.cloud.store(false, Ordering::SeqCst);
    let s = scan_roots(&b, &f, &[a.clone()], &Ctl::default(), &ScanOpts::default(), &|_| None, &|_| {}).unwrap();
    assert_eq!(s.disks[0].read_bytes, 777);
    assert_eq!(b.summary().unwrap().unchecked, 0);
}

#[test]
fn file_vanishing_between_listing_and_reading_is_a_read_error_not_a_failure() {
    let t = Tree::new("vanish2");
    let a = t.dir("A");
    for i in 0..5 {
        put(&a, &format!("f{i}.jpg"), &blob(i, 800));
    }
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    let victim = a.join("f4.jpg");
    // Atrapa nie ma haka w spisie, więc plik znika przed czytaniem: usuwamy go zaraz po spisie przez licznik wywołań `ph`.
    let ph = |_: &Path| {
        let _ = fs::remove_file(&victim);
        None
    };
    let _ = scan_roots(&b, &f, &[a.clone()], &Ctl::default(), &ScanOpts { with_ph: true }, &ph, &|_| {}).unwrap();
    // Niezależnie od wyścigu księga jest spójna i nie ma więcej wpisów niż plików.
    assert!(b.summary().unwrap().files <= 5);
    let s = scan(&b, &f, &[&a]);
    assert_eq!(b.summary().unwrap().files, 4);
    assert_eq!(s.disks[0].status, Status::Done);
}

#[test]
fn very_long_paths_are_scanned() {
    let t = Tree::new("long");
    let mut rel = String::new();
    for _ in 0..14 {
        rel.push_str(&"d".repeat(200));
        rel.push('/');
    }
    let a = t.dir("A");
    put(&a, &format!("{rel}zdjecie.jpg"), &blob(1, 900));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    let s = scan(&b, &f, &[&a]);
    assert_eq!(s.disks[0].files, 1);
    assert_eq!(b.summary().unwrap().single.groups, 1);
    let rows = b.singles(None, 5, 0).unwrap();
    assert!(rows[0].rel.len() > 2800);
}

#[test]
fn damaged_book_is_set_aside_and_restored_from_backup() {
    let t = Tree::new("corrupt");
    let a = t.dir("A");
    put(&a, "f.jpg", &blob(1, 900));
    let path = t.0.join("ksiega").join("book.db");
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    scan(&b, &f, &[&a]);
    assert!(t.0.join("ksiega").join("book.db.bak").exists(), "po skanie powstaje kopia zapasowa");
    drop(b);
    // Uszkodzenie pliku księgi.
    fs::write(&path, vec![0x42u8; 5000]).unwrap();
    let _ = fs::remove_file(format!("{}-wal", path.display()));
    let _ = fs::remove_file(format!("{}-shm", path.display()));
    let (b, note) = Book::open_safe(&path).unwrap();
    assert!(note.unwrap().contains("Przywrócono ostatnią kopię"));
    assert_eq!(b.summary().unwrap().files, 1);
    let bad = fs::read_dir(path.parent().unwrap()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("uszkodzona")).count();
    assert_eq!(bad, 1, "uszkodzonego pliku nie kasujemy");
    // Bez kopii zapasowej: pusta księga i jasny komunikat.
    drop(b);
    fs::write(&path, vec![0x42u8; 5000]).unwrap();
    fs::remove_file(format!("{}.bak", path.display())).unwrap();
    let (b, note) = Book::open_safe(&path).unwrap();
    assert!(note.unwrap().contains("pustej"));
    assert_eq!(b.summary().unwrap().files, 0);
}

#[test]
fn closing_in_the_middle_of_a_write_leaves_a_consistent_book() {
    let t = Tree::new("crash");
    let a = t.dir("A");
    for i in 0..30 {
        put(&a, &format!("f{i}.jpg"), &blob(i, 700 + i as usize));
    }
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    scan(&b, &f, &[&a]);
    let dir = t.0.join("ksiega");
    // Zapis w toku: transakcja otwarta, nic jeszcze nie zatwierdzone (to samo zostaje po awarii programu w środku zapisu).
    let c = rusqlite::Connection::open(dir.join("book.db")).unwrap();
    c.execute_batch("BEGIN").unwrap();
    c.execute("DELETE FROM files", []).unwrap();
    c.execute("UPDATE disks SET name='zepsute'", []).unwrap();
    // Czytelnik widzi w tym czasie tylko zatwierdzony stan.
    assert_eq!(b.summary().unwrap().files, 30);
    // „Awaria”: połączenie znika bez zatwierdzenia (na Windows nie da się kopiować otwartych plików bazy, więc nie kopiujemy).
    drop(c);
    drop(b);
    let (b2, note) = Book::open_safe(&dir.join("book.db")).unwrap();
    assert!(note.is_none());
    assert_eq!(b2.summary().unwrap().files, 30, "niezatwierdzony zapis znika w całości, zatwierdzone dane zostają");
    assert_ne!(b2.disks().unwrap()[0].name, "zepsute");
}

#[test]
fn two_scans_and_a_guard_at_the_same_time_do_not_break_the_book() {
    let t = Tree::new("conc");
    let (a, c) = (t.dir("A"), t.dir("B"));
    for i in 0..120 {
        put(&a, &format!("a{i}.jpg"), &blob((i % 40) as u8, 400 + i));
        put(&c, &format!("b{i}.jpg"), &blob((i % 40) as u8, 400 + i));
    }
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    let probe = a.join("a0.jpg");
    std::thread::scope(|s| {
        s.spawn(|| scan(&b, &f, &[&a]));
        s.spawn(|| scan(&b, &f, &[&c]));
        s.spawn(|| {
            for _ in 0..5 {
                let _ = b.summary();
                let _ = b.disks();
                let _ = guard_files(&b, &f, &[probe.clone()], &[probe.clone()], &no_cp, &plain_hasher);
            }
        });
    });
    scan(&b, &f, &[&a, &c]);
    let m = b.summary().unwrap();
    assert_eq!(m.files, 240);
    assert_eq!(m.single.groups + m.one_disk.groups + m.multi.groups + m.unresolved, m.single.groups + m.one_disk.groups + m.multi.groups);
    assert_eq!(m.unresolved, 0);
}

#[test]
fn forgetting_a_disk_changes_only_the_book() {
    let t = Tree::new("forget");
    let (a, c) = (t.dir("A"), t.dir("B"));
    let pa = put(&a, "f.jpg", &blob(1, BIG));
    put(&c, "f.jpg", &blob(1, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    scan(&b, &f, &[&a, &c]);
    assert_eq!(b.summary().unwrap().multi.groups, 1);
    b.forget("B").unwrap();
    assert!(pa.exists() && c.join("f.jpg").exists(), "zapominanie dysku nie rusza plików");
    let m = b.summary().unwrap();
    assert_eq!((m.multi.groups, m.single.groups, m.disks), (0, 1, 1));
}

#[test]
fn report_has_disks_map_and_timings() {
    let t = Tree::new("report");
    let (a, c) = (t.dir("A"), t.dir("B"));
    put(&a, "x.jpg", &blob(1, BIG));
    put(&c, "x.jpg", &blob(1, BIG));
    put(&a, "jedyne.jpg", &blob(2, BIG));
    let (b, f) = (t.book(), Fake::new());
    f.add("A", &a);
    f.add("B", &c);
    scan(&b, &f, &[&a, &c]);
    let txt = report_text(&b, &HashSet::from(["A".to_string()])).unwrap();
    assert!(txt.contains("[podłączony]") && txt.contains("[odłączony]"));
    assert!(txt.contains("W jednym egzemplarzu: 1 zdjęć"));
    assert!(txt.contains("czas ostatniego skanu"), "{txt}");
    assert!(txt.contains("jedyne.jpg"));
}

#[test]
fn search_finds_by_name_and_path_on_offline_disks_without_touching_files() {
    let t = Tree::new("search");
    let (a, b) = (t.dir("A"), t.dir("B"));
    put(&a, "Łódź zima.jpg", &blob(1, 3000));
    put(&b, "wakacje.jpg", &blob(2, 3000));
    let v = Fake::new();
    v.add("a", &a);
    v.add("b", &b);
    let book = t.book();
    scan(&book, &v, &[&a, &b]);
    v.set_online("a", false);
    let n = |q: &str, d: Option<&str>| book.search(q, d, 0, None, None, 50, 0).unwrap().len();
    assert_eq!(n("lodz ZIMA", None), 1); // bez polskich znaków i wielkości liter, dysk odłączony
    assert_eq!(n("jpg", None), 2);
    assert_eq!(n("jpg", Some("b")), 1);
    assert_eq!(n("", None), 0); // puste zapytanie nie zwraca całej księgi
    assert_eq!(book.search("jpg", None, 2, None, None, 50, 0).unwrap().len(), 0); // filtr: filmy
    assert_eq!(book.search("jpg", None, 1, Some(i64::MAX), None, 50, 0).unwrap().len(), 0); // data
    assert_eq!(book.search("jpg", None, 1, None, None, 1, 1).unwrap().len(), 1); // paginacja
    assert!(a.join("Łódź zima.jpg").exists());
}
