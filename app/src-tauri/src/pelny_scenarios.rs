//! Scenariusze „Pełnego porządku” na prawdziwych plikach (katalogi tymczasowe jako dyski). Pochodzą z modelu symulacji (19 scenariuszy i przebiegi losowe z awariami).
//! Na tym etapie program niczego nie zmienia na dyskach, więc sprawdzamy to, co jest wtedy do sprawdzenia: kontrolę planu jako całości, zasady kopii, tożsamość dysku,
//! próbę na sucho, dziennik i uzgadnianie z dyskiem. Scenariusze o samym wykonaniu (przerwanie w każdym punkcie, cofanie) dojdą z wykonawcą w następnym etapie;
//! tu mamy prosty wykonawca TESTOWY, który na losowych światach sprawdza, że plan zaakceptowany przez kontrolę nie gubi żadnej treści.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::diskops_core::{hash_file, Ctl};
use crate::pelny_core::*;

pub(crate) const T0: i64 = 1_700_000_000;
pub(crate) const MONTH: i64 = 30 * 86400;

pub(crate) fn blob(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as u8
        })
        .collect()
}

pub(crate) struct World {
    pub(crate) base: PathBuf,
    pub(crate) mounts: HashMap<String, PathBuf>,
    pub(crate) free: HashMap<String, u64>,
}

impl World {
    pub(crate) fn new(tag: &str) -> World {
        let base = std::env::temp_dir().join(format!("fibo-pelny-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        World { base, mounts: HashMap::new(), free: HashMap::new() }
    }
    pub(crate) fn disk(&mut self, id: &str) {
        let p = self.base.join(id);
        fs::create_dir_all(&p).unwrap();
        self.mounts.insert(id.into(), p);
    }
    pub(crate) fn put(&self, disk: &str, rel: &str, data: &[u8], mt: i64) {
        let p = abs(&self.mounts[disk], rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        set_mtime(&p, mt);
    }
    pub(crate) fn live(&self) -> FsLive {
        FsLive { mounts: self.mounts.clone(), free: self.free.clone(), cloud: Box::new(|m| m.len() == 777) }
    }
    pub(crate) fn connected(&self) -> HashSet<String> {
        self.mounts.keys().cloned().collect()
    }
    /// Spis z prawdziwych plików (tak jak zrobiłaby to Księga): zaślepka (777 bajtów) bez SHA, kwarantanna i kopia zapasowa też widoczne.
    pub(crate) fn inventory(&self) -> Inventory {
        let mut v = vec![];
        for (d, m) in &self.mounts {
            walk(m, m, &mut |rel, p| {
                let md = fs::metadata(p).unwrap();
                let cloud = md.len() == 777;
                let sha = if cloud { None } else { Some(hash_file(p, &Ctl::default(), |_| {}).unwrap()) };
                let mt = md.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
                v.push(FileRec { disk: d.clone(), rel, size: md.len(), mtime: mt, sha, cloud });
            });
        }
        v.sort_by(|a, b| a.key().cmp(&b.key()));
        Inventory::new(v)
    }
    /// Żywe treści (bez kwarantanny i kopii zapasowej).
    pub(crate) fn live_contents(&self) -> HashSet<String> {
        let mut s = HashSet::new();
        for f in self.inventory().files.iter().filter(|f| Inventory::countable(f)) {
            s.insert(f.sha.clone().unwrap());
        }
        s
    }
}

pub(crate) fn set_mtime(p: &Path, t: i64) {
    let f = fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(t as u64)).unwrap();
}

fn walk(root: &Path, dir: &Path, f: &mut dyn FnMut(String, &Path)) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, f);
        } else {
            let rel = p.strip_prefix(root).unwrap().components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/");
            f(rel, &p);
        }
    }
}

/// Typowy świat: C (dysk z zachowanymi zdjęciami i zrzutem z telefonu), E (stare zdjęcia), K (dysk na kopie zapasowe).
pub(crate) fn world(tag: &str) -> World {
    let mut w = World::new(tag);
    for d in ["C", "E", "K"] {
        w.disk(d);
    }
    w.put("C", "Foto/Londyn 2025/a.jpg", &blob(1, 3000), T0);
    w.put("C", "Foto/Londyn 2025/b.jpg", &blob(2, 3000), T0);
    w.put("C", "Telefon/DCIM/a.jpg", &blob(1, 3000), T0 + MONTH); // duplikat a
    w.put("C", "Telefon/DCIM/d.jpg", &blob(4, 3000), T0 + MONTH); // jedyny
    w.put("C", "Telefon/DCIM/IMG_5.jpg", &blob(5, 3000), T0 + 2 * MONTH); // jedyny
    w.put("E", "Stare/b.jpg", &blob(2, 3000), T0 + MONTH); // duplikat b na innym dysku
    w.put("E", "Stare/f.jpg", &blob(6, 3000), T0 + 3 * MONTH); // jedyny
    w
}

pub(crate) fn decisions(w: &World) -> Decisions {
    let _ = w;
    let mut d = Decisions::default();
    d.dirs.insert(dir_key("C", "Foto/Londyn 2025"), DirDecision { role: Role::Good, name: None });
    d.dirs.insert(dir_key("C", "Telefon/DCIM"), DirDecision { role: Role::Collect, name: None });
    d.dirs.insert(dir_key("E", "Stare"), DirDecision { role: Role::Collect, name: None });
    d.target_disk = Some("E".into());
    d.backup_disk = Some("K".into());
    d
}

pub(crate) fn codes(v: &[Violation]) -> Vec<&str> {
    v.iter().map(|x| x.code.as_str()).collect()
}

/// Prosty wykonawca TESTOWY (to nie jest kod programu): robi kroki planu na prawdziwych plikach tak, jak zrobi to wykonawca z następnego etapu.
fn exec(w: &World, plan: &Plan) {
    let ctl = Ctl::default();
    for st in &plan.steps {
        let sp = abs(&w.mounts[&st.src.disk], &st.src.rel);
        if !sp.is_file() {
            continue;
        }
        match st.kind {
            StepKind::Move => {
                let d = st.dst.as_ref().unwrap();
                let dp = abs(&w.mounts[&d.disk], &d.rel);
                if case_exists(&dp) {
                    continue;
                }
                fs::create_dir_all(dp.parent().unwrap()).unwrap();
                fs::copy(&sp, &dp).unwrap();
                assert_eq!(hash_file(&dp, &ctl, |_| {}).unwrap(), st.pre.sha);
                let q = abs(&w.mounts[&st.src.disk], &format!("{QDIR}/B1/{}", st.src.rel));
                fs::create_dir_all(q.parent().unwrap()).unwrap();
                fs::rename(&sp, &q).unwrap();
            }
            StepKind::Dup => {
                let wk = st.wit.as_ref().unwrap();
                let wp = abs(&w.mounts[&wk.disk], &wk.rel);
                if !wp.is_file() || hash_file(&wp, &ctl, |_| {}).unwrap() != st.pre.sha {
                    continue;
                }
                let q = abs(&w.mounts[&st.src.disk], &format!("{QDIR}/B1/{}", st.src.rel));
                fs::create_dir_all(q.parent().unwrap()).unwrap();
                fs::rename(&sp, &q).unwrap();
            }
        }
    }
}

/* ===== 1. Plan jako całość ===== */

/// Scenariusz 1: dwa kroki, z których każdy sam jest poprawny („usuń A, B zostaje” i „usuń B, A zostaje”), razem skasowałyby obie kopie.
#[test]
fn s01_overlapping_steps_are_rejected_as_a_whole() {
    let w = world("s01");
    let inv = w.inventory();
    let a = Key::new("C", "Foto/Londyn 2025/a.jpg");
    let b = Key::new("C", "Telefon/DCIM/a.jpg");
    let fa = inv.by_key()[&a].clone();
    let fb = inv.by_key()[&b].clone();
    let mk = |i: usize, s: &FileRec, wit: &Key| Step { i, kind: StepKind::Dup, src: s.key(), dst: None, wit: Some(wit.clone()), rider_of: None, pre: Pre { size: s.size, mtime: s.mtime, sha: s.sha.clone().unwrap() } };
    let mut plan = build_plan(&inv, &Decisions::default(), 1);
    plan.steps = vec![mk(0, &fa, &b), mk(1, &fb, &a)];
    let v = check_plan(&inv, &plan, &w.connected());
    assert!(codes(&v).contains(&"witness_missing"), "{v:?}");
}

/// Łańcuch „A świadkiem B, B świadkiem C” jest poprawny, dopóki ktoś zostaje.
#[test]
fn s01b_chain_of_witnesses_with_a_survivor_is_accepted() {
    let mut w = World::new("s01b");
    w.disk("C");
    for n in ["x", "y", "z"] {
        w.put("C", &format!("{n}/p.jpg"), &blob(9, 2000), T0);
    }
    let inv = w.inventory();
    let g: Vec<FileRec> = inv.files.clone();
    let mk = |i: usize, s: &FileRec, wit: &FileRec| Step { i, kind: StepKind::Dup, src: s.key(), dst: None, wit: Some(wit.key()), rider_of: None, pre: Pre { size: s.size, mtime: s.mtime, sha: s.sha.clone().unwrap() } };
    let mut plan = build_plan(&inv, &Decisions::default(), 1);
    plan.steps = vec![mk(0, &g[0], &g[1]), mk(1, &g[1], &g[2])];
    assert!(check_plan(&inv, &plan, &w.connected()).is_empty());
    plan.steps.push(mk(2, &g[2], &g[0])); // trzeci krok zamyka cykl: wszystkie kopie zniknęłyby
    let v = check_plan(&inv, &plan, &w.connected());
    assert!(codes(&v).contains(&"witness_missing"));
}

/// Plan zbudowany przez program jest przyjęty przez własną kontrolę, a po wykonaniu żadna treść nie ginie.
#[test]
fn s01c_built_plan_passes_and_conserves_content() {
    let w = world("s01c");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    assert!(check_plan(&inv, &plan, &w.connected()).is_empty(), "{:?}", check_plan(&inv, &plan, &w.connected()));
    assert!(plan.moves() >= 3 && plan.dups() == 2, "{} {}", plan.moves(), plan.dups());
    let before = w.live_contents();
    exec(&w, &plan);
    assert_eq!(w.live_contents(), before);
}

/* ===== 2. Miejsce ===== */

#[test]
fn s02_not_enough_space_is_refused_before_any_change() {
    let mut w = world("s02");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    w.free.insert("E".into(), 100); // za mało na przenosiny z C na E
    w.free.insert("K".into(), 1 << 40);
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &Ctl::default(), true);
    assert!(codes(&r.violations).contains(&"space"), "{:?}", r.violations);
    assert!(!r.can_run);
    // To tylko odczyt: nic się nie zmieniło.
    assert!(w.inventory().files == inv.files);
}

/* ===== 3. Kopia zapasowa ===== */

#[test]
fn s03_default_backup_is_full_copy_of_single_copies_on_another_disk() {
    let w = world("s03");
    let inv = w.inventory();
    let d = decisions(&w);
    assert_eq!(d.backup_mode, BackupMode::Full, "domyślnie pełna kopia jedynych kopii");
    let plan = build_plan(&inv, &d, 1);
    // Przenoszone jedyne egzemplarze: d.jpg, IMG_5.jpg, f.jpg. Przeniesione duplikaty (a.jpg, b.jpg) już mają kopie i nie wchodzą do kopii zapasowej.
    let names: Vec<&str> = plan.backup.files.iter().map(|k| k.name()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names.contains(&"d.jpg") && names.contains(&"IMG_5.jpg") && names.contains(&"f.jpg"));
    assert!(plan.backup.bytes == 9000);
    assert!(check_plan(&inv, &plan, &w.connected()).is_empty());
}

#[test]
fn s03b_backup_on_same_disk_or_missing_disk_is_refused() {
    let w = world("s03b");
    let inv = w.inventory();
    let mut d = decisions(&w);
    d.backup_disk = Some("C".into()); // d.jpg leży na C: kopia na tym samym dysku nie chroni
    let plan = build_plan(&inv, &d, 1);
    assert!(codes(&check_plan(&inv, &plan, &w.connected())).contains(&"backup_same_disk"));
    d.backup_disk = None;
    let plan = build_plan(&inv, &d, 1);
    assert!(codes(&check_plan(&inv, &plan, &w.connected())).contains(&"backup_no_disk"));
}

#[test]
fn s03c_index_only_backup_is_allowed_only_within_one_disk() {
    let w = world("s03c");
    let inv = w.inventory();
    let mut d = decisions(&w);
    d.backup_mode = BackupMode::Index;
    let plan = build_plan(&inv, &d, 1); // przenosiny z C na E: między dyskami
    assert!(codes(&check_plan(&inv, &plan, &w.connected())).contains(&"backup_index_cross_disk"));
    d.target_disk = None; // zbieramy każdy plik na jego dysku
    let plan = build_plan(&inv, &d, 1);
    assert!(!codes(&check_plan(&inv, &plan, &w.connected())).contains(&"backup_index_cross_disk"));
}

/* ===== 4. Tożsamość dysku ===== */

#[test]
fn s04_replaced_disk_is_recognised_and_nothing_is_touched() {
    let w = world("s04");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let ctl = Ctl::default();
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &ctl, true);
    assert!(r.violations.is_empty(), "{:?}", r.violations);
    // Dysk E zastąpiono innym (to samo oznaczenie, inne zdjęcia).
    fs::remove_dir_all(&w.mounts["E"]).unwrap();
    fs::create_dir_all(&w.mounts["E"]).unwrap();
    w.put("E", "Stare/b.jpg", &blob(555, 3000), T0 + MONTH);
    w.put("E", "Inne/z.jpg", &blob(556, 3000), T0);
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &ctl, true);
    assert!(codes(&r.violations).contains(&"disk_identity"), "{:?}", r.violations);
    assert!(!r.can_run);
}

/// Próbka tożsamości nie zawiera plików, które rusza plan (inaczej własne zmiany unieważniłyby tożsamość).
#[test]
fn s04b_identity_sample_avoids_files_the_plan_touches() {
    let w = world("s04b");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let touched = plan.touched();
    for id in &plan.idents {
        for (rel, _, _) in &id.sample {
            assert!(!touched.contains(&Key::new(&id.id, rel)), "{rel}");
        }
    }
    // Po wykonaniu planu tożsamość dalej się zgadza.
    exec(&w, &plan);
    for id in &plan.idents {
        assert!(verify_ident(&w.mounts[&id.id], id, &Ctl::default(), false), "dysk {} po wykonaniu planu", id.id);
    }
}

/// Dysk wrócił pod inną literą: poznajemy go po zawartości, nie po literze.
#[test]
fn s04c_disk_under_another_mount_is_still_recognised() {
    let w = world("s04c");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let moved = w.base.join("X_nowa_litera");
    fs::rename(&w.mounts["E"], &moved).unwrap();
    let mut live = w.live();
    live.mounts.insert("E".into(), moved);
    let r = dry_run(&inv, &plan, &w.connected(), &live, &Ctl::default(), true);
    assert!(!codes(&r.violations).contains(&"disk_identity") && !codes(&r.violations).contains(&"disk_missing"), "{:?}", r.violations);
}

/* ===== 5. Plan nieaktualny ===== */

#[test]
fn s05_changed_file_is_skipped_not_blocking() {
    let w = world("s05");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    w.put("C", "Telefon/DCIM/d.jpg", &blob(99, 3500), T0 + 5 * MONTH); // użytkownik edytuje d.jpg po analizie
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &Ctl::default(), true);
    assert!(r.skipped >= 1 && r.violations.is_empty(), "{:?}", r.violations);
    assert!(r.steps.iter().any(|s| s.status == "skip" && s.why.contains("zmieniony")));
    assert!(r.can_run, "pominięty krok nie blokuje reszty");
}

/// Spis, który nie zgadza się z planem (plik zmieniony po zbudowaniu planu), jest odrzucany przy kontroli całości.
#[test]
fn s05b_plan_built_on_other_inventory_is_stale() {
    let w = world("s05b");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    w.put("C", "Telefon/DCIM/d.jpg", &blob(99, 3500), T0 + 5 * MONTH);
    let v = check_plan(&w.inventory(), &plan, &w.connected());
    assert!(codes(&v).contains(&"stale_step"));
}

/* ===== 7. Pomyłka użytkownika ===== */

/// Wykluczenie folderu, w którym leży jedyna druga kopia: duplikat NIE jest usuwany (zostaje), a ręczny krok bez żywego świadka jest odrzucony.
#[test]
fn s07_excluding_the_only_other_copy_keeps_the_duplicate() {
    let mut w = World::new("s07");
    w.disk("C");
    w.put("C", "A/p.jpg", &blob(3, 2000), T0);
    w.put("C", "B/p.jpg", &blob(3, 2000), T0);
    let inv = w.inventory();
    let mut d = Decisions::default();
    d.dirs.insert(dir_key("C", "A"), DirDecision { role: Role::Exclude, name: None });
    d.dirs.insert(dir_key("C", "B"), DirDecision { role: Role::Exclude, name: None });
    let plan = build_plan(&inv, &d, 1);
    assert_eq!(plan.steps.len(), 0, "oba foldery wykluczone: nic nie jest ruszane");
    d.dirs.remove(&dir_key("C", "B"));
    let plan = build_plan(&inv, &d, 1);
    assert_eq!(plan.dups(), 1);
    assert_eq!(plan.steps[0].src.rel, "B/p.jpg", "zostaje kopia z folderu wykluczonego (nieruszanego)");
}

/* ===== 9. „Kopia”, która jest tym samym plikiem ===== */

#[test]
fn s09_hard_link_is_not_a_second_copy() {
    let mut w = World::new("s09");
    w.disk("C");
    w.put("C", "A/p.jpg", &blob(3, 2000), T0);
    fs::hard_link(abs(&w.mounts["C"], "A/p.jpg"), abs(&w.mounts["C"], "B/p.jpg")).unwrap_or_else(|_| {
        fs::create_dir_all(abs(&w.mounts["C"], "B")).unwrap();
        fs::hard_link(abs(&w.mounts["C"], "A/p.jpg"), abs(&w.mounts["C"], "B/p.jpg")).unwrap();
    });
    let inv = w.inventory();
    let plan = build_plan(&inv, &Decisions::default(), 1);
    assert_eq!(plan.dups(), 1, "spis widzi dwa pliki o tej samej treści");
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &Ctl::default(), true);
    assert!(r.steps[0].status == "skip" && r.steps[0].why.contains("dowiązanie"), "{:?}", r.steps);
}

/* ===== 10. Kwarantanna i folder kopii nie są kopią ===== */

#[test]
fn s10_quarantine_and_backup_folder_are_not_copies() {
    let mut w = World::new("s10");
    w.disk("C");
    w.disk("K");
    w.put("C", "A/p.jpg", &blob(3, 2000), T0);
    w.put("C", &format!("{QDIR}/B1/A/p.jpg"), &blob(3, 2000), T0); // stara kwarantanna
    w.put("K", &format!("{BDIR}/B1/C/A/p.jpg"), &blob(3, 2000), T0); // kopia zapasowa
    let inv = w.inventory();
    let a = analyze(&inv);
    assert_eq!(a.single_files, 1, "plik jest jedynym egzemplarzem mimo kopii w kwarantannie i w folderze kopii");
    assert_eq!(a.dup_groups, 0);
    assert_eq!(a.special, 2);
    // Ręczny plan, który opiera usunięcie na kwarantannie, jest odrzucony.
    let src = inv.files.iter().find(|f| f.rel == "A/p.jpg").unwrap().clone();
    let q = inv.files.iter().find(|f| f.rel.starts_with(QDIR)).unwrap().clone();
    let mut plan = build_plan(&inv, &Decisions::default(), 1);
    plan.steps = vec![Step { i: 0, kind: StepKind::Dup, src: src.key(), dst: None, wit: Some(q.key()), rider_of: None, pre: Pre { size: src.size, mtime: src.mtime, sha: src.sha.clone().unwrap() } }];
    let v = check_plan(&inv, &plan, &w.connected());
    assert!(codes(&v).contains(&"witness_special"), "{v:?}");
}

/* ===== 11. Kolizje nazw i wielkość liter ===== */

#[test]
fn s11_name_collisions_never_overwrite_and_ignore_case() {
    let mut w = World::new("s11");
    w.disk("C");
    w.put("C", "Tel1/DCIM/IMG_001.jpg", &blob(1, 2000), T0);
    w.put("C", "Tel2/DCIM/IMG_001.jpg", &blob(2, 2000), T0);
    w.put("C", "Tel1/DCIM/D.JPG", &blob(3, 2000), T0);
    w.put("C", "Tel2/DCIM/d.jpg", &blob(4, 2000), T0);
    w.put("C", "Porzadek/2023-11/img_001.jpg", &blob(5, 2000), T0); // już leży w miejscu docelowym
    let inv = w.inventory();
    let mut d = Decisions::default();
    for t in ["Tel1/DCIM", "Tel2/DCIM"] {
        d.dirs.insert(dir_key("C", t), DirDecision { role: Role::Collect, name: None });
    }
    d.backup_disk = Some("X".into());
    let plan = build_plan(&inv, &d, 1);
    let dsts: Vec<String> = plan.steps.iter().filter_map(|s| s.dst.as_ref().map(|k| k.rel.to_lowercase())).collect();
    let uniq: HashSet<&String> = dsts.iter().collect();
    assert_eq!(dsts.len(), uniq.len(), "wszystkie cele różne bez względu na wielkość liter: {dsts:?}");
    assert!(!dsts.contains(&"porzadek/2023-11/img_001.jpg".to_string()), "nie nadpisujemy istniejącego");
    let v = check_plan(&inv, &plan, &w.connected());
    assert!(!codes(&v).contains(&"collision"), "{v:?}");
}

/// Dry-run widzi miejsce zajęte w międzyczasie (inną wielkością liter).
#[test]
fn s11b_destination_taken_later_is_skipped() {
    let w = world("s11b");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let m = plan.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("d.jpg")).unwrap();
    let d = m.dst.clone().unwrap();
    w.put(&d.disk, &d.rel.to_uppercase().replace("PORZADEK", "Porzadek").replace(".JPG", ".JPG"), &blob(7777, 100), T0);
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &Ctl::default(), false);
    let res = r.steps.iter().find(|s| s.i == m.i).unwrap();
    assert_eq!(res.status, "skip", "{res:?}");
}

/* ===== 14. Pliki tylko w chmurze ===== */

#[test]
fn s14_cloud_placeholders_are_never_copies_or_touched() {
    let mut w = World::new("s14");
    w.disk("C");
    w.put("C", "A/p.jpg", &blob(3, 2000), T0);
    w.put("C", "B/p.jpg", &blob(3, 777), T0); // zaślepka, inna "zawartość", nie jest kopią
    let inv = w.inventory();
    let a = analyze(&inv);
    assert_eq!(a.cloud, 1);
    assert_eq!(a.dup_groups, 0);
    let plan = build_plan(&inv, &Decisions::default(), 1);
    assert!(plan.steps.is_empty());
    // Ręczny krok na zaślepce jest odrzucony.
    let cl = inv.files.iter().find(|f| f.cloud).unwrap().clone();
    let mut p2 = plan.clone();
    p2.steps = vec![Step { i: 0, kind: StepKind::Move, src: cl.key(), dst: Some(Key::new("C", "X/p.jpg")), wit: None, rider_of: None, pre: Pre { size: cl.size, mtime: cl.mtime, sha: String::new() } }];
    assert!(codes(&check_plan(&inv, &p2, &w.connected())).contains(&"cloud_source"));
}

/* ===== Dysk odłączony ===== */

#[test]
fn offline_witness_is_not_a_witness() {
    let w = world("off");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let mut c = w.connected();
    c.remove("E");
    let v = check_plan(&inv, &plan, &c);
    assert!(codes(&v).iter().any(|c| c.ends_with("offline")), "{v:?}");
}

/* ===== Kolejność: najpierw przenosiny, potem kwarantanna ===== */

#[test]
fn order_moves_come_before_quarantine_and_wrong_order_is_rejected() {
    let w = world("ord");
    let inv = w.inventory();
    let mut plan = build_plan(&inv, &decisions(&w), 1);
    let first_dup = plan.steps.iter().position(|s| s.kind == StepKind::Dup).unwrap();
    let last_move = plan.steps.iter().rposition(|s| s.kind == StepKind::Move).unwrap();
    assert!(last_move < first_dup, "przenosiny przed kwarantanną");
    // Odwrócona kolejność: świadek (cel przenosin) jeszcze nie istnieje.
    plan.steps.reverse();
    for (n, s) in plan.steps.iter_mut().enumerate() {
        s.i = n;
    }
    // Zachowujemy tylko kroki, w których duplikat opiera się na celu przenosin.
    let v = check_plan(&inv, &plan, &w.connected());
    let dst_wit = plan.steps.iter().any(|s| s.kind == StepKind::Dup && plan.steps.iter().any(|m| m.dst == s.wit));
    assert!(!dst_wit || codes(&v).contains(&"witness_missing"));
}

/// Świadek, który jest celem przenosin, jest w próbie na sucho sprawdzany w miejscu, gdzie leży TERAZ.
#[test]
fn dry_run_checks_witness_where_it_is_now() {
    let w = world("wnow");
    let inv = w.inventory();
    let d = decisions(&w);
    let plan = build_plan(&inv, &d, 1);
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &Ctl::default(), true);
    assert!(r.violations.is_empty(), "{:?}", r.violations);
    assert!(r.can_run, "{:?}", r.steps);
    assert_eq!(r.ok as usize, plan.steps.len());
    assert!(w.inventory().files == inv.files, "próba na sucho niczego nie zmienia");
}

/* ===== Dziennik, uzgadnianie, zmiana planu ===== */

#[test]
fn journal_survives_torn_last_line_and_replays_state() {
    let w = world("jr");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let j = Journal::new(&w.base.join("dziennik.jsonl"));
    j.append(&Rec::Start { plan: plan.clone(), batch: "B1".into(), at: 1 }).unwrap();
    j.append(&Rec::Step { i: 0, st: StepState::Intent, at: 2 }).unwrap();
    j.append(&Rec::Step { i: 0, st: StepState::Done, at: 3 }).unwrap();
    j.append(&Rec::Step { i: 1, st: StepState::Intent, at: 4 }).unwrap();
    // Urwany wiersz na końcu (prąd zniknął w środku zapisu).
    let mut f = fs::OpenOptions::new().append(true).open(&j.path).unwrap();
    std::io::Write::write_all(&mut f, b"{\"step\":{\"i\":2,\"st\":\"do").unwrap();
    let s = j.state();
    assert_eq!(s.plan.unwrap().version, 1);
    assert_eq!(s.steps[&0], StepState::Done);
    assert_eq!(s.steps[&1], StepState::Intent);
    assert!(!s.steps.contains_key(&2) && !s.finished);
}

#[test]
fn reconcile_trusts_the_disk_over_the_journal() {
    // Dziennik: „zamiar”, ale na dysku krok się udał (źródła nie ma, cel jest, oryginał w kwarantannie).
    let o = Observed { src_exists: false, dst_exists_ok: true, q_exists: true, same_disk: false };
    assert_eq!(reconcile_move(&StepState::Intent, &o), Resume::Done);
    // Skopiowane, ale źródło jeszcze jest: dokończyć.
    let o = Observed { src_exists: true, dst_exists_ok: true, q_exists: false, same_disk: false };
    assert_eq!(reconcile_move(&StepState::Copied, &o), Resume::FinishCross);
    // Zamiar bez śladu na dysku: od początku.
    let o = Observed { src_exists: true, dst_exists_ok: false, q_exists: false, same_disk: false };
    assert_eq!(reconcile_move(&StepState::Intent, &o), Resume::Redo);
    // Duplikat: źródło w kwarantannie, więc zrobione.
    let o = Observed { src_exists: false, dst_exists_ok: false, q_exists: true, same_disk: true };
    assert_eq!(reconcile_dup(&StepState::Intent, &o), Resume::Done);
}

#[test]
fn amend_cannot_touch_started_steps_and_must_stay_safe() {
    let w = world("am");
    let inv = w.inventory();
    let old = build_plan(&inv, &decisions(&w), 1);
    let started = old.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.starts_with("Telefon/DCIM")).unwrap().i;
    let mut st: HashMap<usize, StepState> = HashMap::new();
    st.insert(started, StepState::Done);
    // Ręcznie zmieniony krok już wykonany: odrzucone.
    let mut bad = old.clone();
    bad.steps[started].dst = Some(Key::new("C", "Gdzie indziej/x.jpg"));
    assert!(amend_allowed(&inv, &old, &bad, &st, &w.connected()).is_err());
    // Nowe decyzje (folder DCIM wykluczony): wykonany krok zostaje, reszta się zmienia.
    let mut d2 = decisions(&w);
    d2.dirs.insert(dir_key("C", "Telefon/DCIM"), DirDecision { role: Role::Exclude, name: None });
    let rebased = rebase_plan(&old, &build_plan(&inv, &d2, 2), &st);
    assert_eq!(rebased.steps[0].src, old.steps[started].src);
    assert_eq!(rebased.version, 3);
    assert!(amend_allowed(&inv, &old, &rebased, &st, &w.connected()).is_ok(), "{:?}", amend_allowed(&inv, &old, &rebased, &st, &w.connected()));
    // Zmiana nazwy folderu docelowego wpływa tylko na kroki jeszcze niewykonane.
    let mut d3 = decisions(&w);
    d3.dirs.insert(dir_key("E", "Stare"), DirDecision { role: Role::Collect, name: Some("Stare skany".into()) });
    let new3 = rebase_plan(&old, &build_plan(&inv, &d3, 2), &st);
    assert!(new3.steps.iter().any(|s| s.dst.as_ref().map_or(false, |d| d.rel.contains("Stare skany"))));
    assert!(new3.steps.iter().any(|s| s.i == started && s.src == old.steps[started].src));
}

/* ===== Nazwy własne i miesiące ===== */

#[test]
fn custom_names_and_months_are_used_and_sanitised() {
    let mut w = World::new("nm");
    w.disk("C");
    w.put("C", "Tel/a.jpg", &blob(1, 2000), 1_700_000_000); // 2023-11-14
    w.put("C", "Tel2/b.jpg", &blob(2, 2000), 1_700_000_000);
    let inv = w.inventory();
    let mut d = Decisions::default();
    d.dirs.insert(dir_key("C", "Tel"), DirDecision { role: Role::Collect, name: None });
    d.dirs.insert(dir_key("C", "Tel2"), DirDecision { role: Role::Collect, name: Some("Londyn: wakacje/2023".into()) });
    d.backup_disk = Some("K".into());
    let plan = build_plan(&inv, &d, 1);
    let dsts: Vec<String> = plan.steps.iter().map(|s| s.dst.clone().unwrap().rel).collect();
    assert!(dsts.contains(&"Porzadek/2023-11/a.jpg".to_string()), "{dsts:?}");
    assert!(dsts.contains(&"Porzadek/Londyn_ wakacje_2023/b.jpg".to_string()), "{dsts:?}");
    assert_eq!(clean_name("..") , "Bez nazwy");
    assert_eq!(clean_name("CON"), "_CON");
    assert_eq!(clean_name("nul.txt"), "_nul.txt");
    assert_eq!(clean_name("Com1"), "_Com1");
    assert_eq!(clean_name("COM0"), "COM0");
    assert_eq!(clean_name("Console"), "Console");
}

/* ===== Przebiegi losowe: plan przyjęty przez kontrolę nigdy nie gubi treści ===== */

pub(crate) struct Rng(pub(crate) u64);
impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn fuzz_accepted_plans_never_lose_content_and_hostile_plans_are_caught() {
    let mut rng = Rng(12345);
    let mut rejected = 0;
    let mut accepted_hostile = 0;
    for round in 0..120 {
        let mut w = World::new(&format!("fz{round}"));
        for d in ["C", "E", "K"] {
            w.disk(d);
        }
        let dirs = ["Foto/Londyn", "Telefon/DCIM", "Rok/2020", "Inne", "Stare"];
        for _ in 0..(6 + rng.below(10)) {
            let d = ["C", "E"][rng.below(2) as usize];
            let dir = dirs[rng.below(5) as usize];
            let name = ["a", "b", "IMG_1", "img_1", "D"][rng.below(5) as usize].to_string() + [".jpg", ".JPG"][rng.below(2) as usize];
            let data = blob(rng.below(6), 400 + rng.below(3) as usize * 700);
            w.put(d, &format!("{dir}/{name}"), &data, T0 + rng.below(5) as i64 * MONTH);
        }
        if rng.below(4) == 0 {
            let f = w.inventory().files.into_iter().find(|f| f.disk == "C");
            if let Some(f) = f {
                let _ = fs::create_dir_all(abs(&w.mounts["C"], "Inne"));
                let _ = fs::hard_link(abs(&w.mounts["C"], &f.rel), abs(&w.mounts["C"], "Inne/link_x.jpg"));
            }
        }
        if rng.below(3) == 0 {
            if let Some(f) = w.inventory().files.into_iter().find(|f| f.disk == "E") {
                let data = fs::read(abs(&w.mounts["E"], &f.rel)).unwrap();
                w.put("C", &format!("{QDIR}/OLD/{}", f.rel), &data, T0);
            }
        }
        let inv = w.inventory();
        let mut d = Decisions::default();
        d.backup_disk = Some("K".into());
        d.target_disk = [None, Some("E".to_string()), Some("C".to_string())][rng.below(3) as usize].clone();
        for dk in ["C", "E"] {
            for dir in dirs {
                let role = [Role::Neutral, Role::Good, Role::Collect, Role::Exclude][rng.below(4) as usize];
                d.dirs.insert(dir_key(dk, dir), DirDecision { role, name: None });
            }
        }
        let mut plan = build_plan(&inv, &d, 1);
        let conn = w.connected();
        let v = check_plan(&inv, &plan, &conn);
        assert!(v.iter().all(|x| x.code.starts_with("backup_")), "round {round}: plan programu odrzucony: {v:?}");
        // Złośliwa wersja: dodatkowe kroki usuwania kopii (błędy użytkownika).
        let hostile = rng.below(2) == 0;
        if hostile {
            let groups = inv.groups();
            let multi: Vec<_> = groups.values().filter(|g| g.len() >= 2).collect();
            if !multi.is_empty() {
                let g = multi[rng.below(multi.len() as u64) as usize];
                let mut seen: HashSet<Key> = plan.steps.iter().map(|s| s.src.clone()).collect();
                for (n, s) in g.iter().enumerate() {
                    let wit = if rng.below(3) == 0 { g[rng.below(g.len() as u64) as usize] } else { g[(n + 1) % g.len()] };
                    if seen.insert(s.key()) {
                        let i = plan.steps.len();
                        plan.steps.push(Step { i, kind: StepKind::Dup, src: s.key(), dst: None, wit: Some(wit.key()), rider_of: None, pre: Pre { size: s.size, mtime: s.mtime, sha: s.sha.clone().unwrap() } });
                    }
                }
            }
        }
        let v = check_plan(&inv, &plan, &conn);
        let structural: Vec<&Violation> = v.iter().filter(|x| !x.code.starts_with("backup_")).collect();
        if !structural.is_empty() {
            rejected += 1;
            continue; // odrzucony plan nie jest wykonywany
        }
        if hostile {
            accepted_hostile += 1;
        }
        let before = w.live_contents();
        exec(&w, &plan);
        let after = w.live_contents();
        assert!(before.is_subset(&after), "round {round}: UTRATA treści po planie przyjętym przez kontrolę: {} z {}", before.difference(&after).count(), before.len());
        let _ = fs::remove_dir_all(&w.base);
    }
    assert!(rejected > 0, "złośliwe plany powinny bywać odrzucane");
    let _ = accepted_hostile;
}

fn rec(rel: &str) -> FileRec {
    FileRec { disk: "C".into(), rel: rel.into(), size: 10, mtime: T0, sha: Some(format!("h-{rel}")), cloud: false }
}

#[test]
fn riders_include_fibo_json_and_originals_and_skip_ambiguous() {
    let inv = Inventory::new(vec![
        rec("A/IMG_1.jpg"),
        rec("A/IMG_1.jpg.fibo.json"),
        rec("A/.originals/IMG_1.jpg"),
        rec("A/IMG_2.jpg"),
        rec("A/IMG_2.cr2"),
        rec("A/IMG_2.xmp"), // pasuje do dwóch zdjęć: nie jedzie za żadnym
    ]);
    let r = riders_of(&inv);
    let owner = Key::new("C", "A/IMG_1.jpg");
    assert_eq!(r.get(&Key::new("C", "A/IMG_1.jpg.fibo.json")), Some(&owner));
    assert_eq!(r.get(&Key::new("C", "A/.originals/IMG_1.jpg")), Some(&owner));
    assert!(!r.contains_key(&Key::new("C", "A/IMG_2.xmp")));
}

#[test]
fn rider_dst_follows_photo_rename_and_originals_folder() {
    let (s, d) = (Key::new("C", "A/IMG_1.jpg"), Key::new("C", "Porzadek/2023-11/IMG_1 (2).jpg"));
    let j = rider_dst(&Key::new("C", "A/IMG_1.jpg.fibo.json"), &s, &d).unwrap();
    assert_eq!(j.rel, "Porzadek/2023-11/IMG_1 (2).jpg.fibo.json");
    let o = rider_dst(&Key::new("C", "A/.originals/IMG_1.jpg"), &s, &d).unwrap();
    assert_eq!(o.rel, "Porzadek/2023-11/.originals/IMG_1 (2).jpg");
    assert!(rider_dst(&Key::new("C", "B/IMG_1.jpg.fibo.json"), &s, &d).is_none());
    assert!(rider_dst(&Key::new("D", "A/IMG_1.jpg.fibo.json"), &s, &d).is_none());
}

#[test]
fn trip_folder_names_are_clean_and_ranged() {
    assert_eq!(trip_folder("2025-07-03", "2025-07-03", Some("Sopot")), "2025-07-03 Sopot");
    assert_eq!(trip_folder("2025-07-03", "2025-07-09", Some("Chorwacja")), "2025-07-03 - 2025-07-09 Chorwacja");
    assert_eq!(trip_folder("2025-07-03", "2025-07-09", None), "2025-07-03 - 2025-07-09");
    assert_eq!(trip_folder("2025-07-03", "2025-07-03", Some("A/B:C")), "2025-07-03 A_B_C");
}

#[test]
fn trip_map_groups_gps_photos_into_one_trip_folder() {
    use crate::geo_core::{days_from_civil, DateSrc, Kind, Meta, Names, Params};
    let nearest = |lat: f64, lon: f64| if (lat - 54.44).abs() < 0.5 && (lon - 18.56).abs() < 0.5 { Some("Sopot".to_string()) } else { None };
    let is_place = |_: &str| false;
    let names = Names { nearest: &nearest, is_place: &is_place };
    let mut metas = vec![];
    for i in 0..20 {
        let t = days_from_civil(2025, 7, 3 + (i % 3)) * 86400 + (10 + i / 3) * 3600;
        metas.push(Meta { path: format!("C:\\Tel\\IMG_{i}.jpg"), dir: "C:\\Tel".into(), size: 1000 + i as u64, mtime: 0, kind: Kind::Photo, local: Some(t), utc: Some(t), tz_known: false, src: DateSrc::Exif, lat: Some(54.44), lon: Some(18.56), bad_date: false });
    }
    let to_key = |p: &str| p.strip_prefix("C:\\").map(|r| Key::new("C", &r.replace('\\', "/")));
    let m = trip_map(&metas, &names, &Params { home_km: 0.0, ..Params::default() }, &to_key);
    assert_eq!(m.len(), 20, "{m:?}");
    let folders: HashSet<&String> = m.values().collect();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders.into_iter().next().unwrap(), "2025-07-03 - 2025-07-05 Sopot");
}

#[test]
fn plan_uses_trip_folder_only_when_enabled_and_name_wins() {
    let mut w = World::new("trips1");
    for d in ["C", "E", "K"] {
        w.disk(d);
    }
    w.put("C", "Telefon/DCIM/d.jpg", &blob(4, 3000), T0);
    w.put("C", "Telefon/DCIM/e.jpg", &blob(5, 3000), T0);
    let inv = w.inventory();
    let mut d = decisions(&w);
    let mut trips = HashMap::new();
    trips.insert(Key::new("C", "Telefon/DCIM/d.jpg"), "2025-07-03 Sopot".to_string());
    let dest = |p: &Plan, n: &str| p.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with(n)).and_then(|s| s.dst.clone()).unwrap().rel;
    let off = build_plan_with(&inv, &d, 1, &trips);
    assert!(dest(&off, "d.jpg").starts_with("Porzadek/2023-"), "{}", dest(&off, "d.jpg"));
    d.trips = true;
    let on = build_plan_with(&inv, &d, 1, &trips);
    assert_eq!(dest(&on, "d.jpg"), "Porzadek/2025-07-03 Sopot/d.jpg");
    assert!(dest(&on, "e.jpg").starts_with("Porzadek/2023/"), "zdjęcie poza wyjazdem i wydarzeniem idzie do folderu roku: {}", dest(&on, "e.jpg"));
    d.dirs.insert(dir_key("C", "Telefon/DCIM"), DirDecision { role: Role::Collect, name: Some("Moje".into()) });
    let named = build_plan_with(&inv, &d, 1, &trips);
    assert_eq!(dest(&named, "d.jpg"), "Porzadek/Moje/d.jpg");
    assert!(check_plan(&inv, &on, &HashSet::from(["C".to_string(), "E".to_string(), "K".to_string()])).is_empty());
    let _ = fs::remove_dir_all(&w.base);
}

fn gmeta(i: usize, t: i64, gps: Option<(f64, f64)>) -> crate::geo_core::Meta {
    use crate::geo_core::{DateSrc, Kind, Meta};
    Meta { path: format!("C:\\X\\IMG_{i}.jpg"), dir: "C:\\X".into(), size: 1000 + i as u64, mtime: 0, kind: Kind::Photo, local: Some(t), utc: Some(t), tz_known: false, src: DateSrc::Exif, lat: gps.map(|g| g.0), lon: gps.map(|g| g.1), bad_date: false }
}

#[test]
fn layout_map_makes_events_and_year_folders_for_non_trip_photos() {
    use crate::geo_core::{days_from_civil, Names, Params};
    let nearest = |_: f64, _: f64| Some("Gliwice".to_string());
    let is_place = |_: &str| false;
    let names = Names { nearest: &nearest, is_place: &is_place };
    let mut metas = vec![];
    // 10 zdjęć jednego popołudnia w domu = wydarzenie
    for i in 0..10 {
        metas.push(gmeta(i, days_from_civil(2025, 5, 24) * 86400 + 15 * 3600 + i as i64 * 1000, Some((50.29, 18.67))));
    }
    // 3 pojedyncze zdjęcia w różnych latach = foldery lat
    metas.push(gmeta(100, days_from_civil(2024, 3, 4) * 86400 + 36000, Some((50.29, 18.67))));
    metas.push(gmeta(101, days_from_civil(2024, 9, 4) * 86400 + 36000, None));
    metas.push(gmeta(102, days_from_civil(2023, 1, 9) * 86400 + 36000, None));
    let to_key = |p: &str| p.strip_prefix("C:\\").map(|r| Key::new("C", &r.replace('\\', "/")));
    let m = layout_map(&metas, &names, &Params { home_km: 0.0, ..Params::default() }, &to_key);
    assert_eq!(m[&Key::new("C", "X/IMG_0.jpg")], "2025-05-24 Gliwice");
    assert_eq!(m[&Key::new("C", "X/IMG_9.jpg")], "2025-05-24 Gliwice");
    assert_eq!(m[&Key::new("C", "X/IMG_100.jpg")], "2024");
    assert_eq!(m[&Key::new("C", "X/IMG_101.jpg")], "2024");
    assert_eq!(m[&Key::new("C", "X/IMG_102.jpg")], "2023");
}

#[test]
fn content_hints_mark_bulk_dirs_regardless_of_name() {
    use crate::geo_core::{days_from_civil, Names};
    let places = [(43.5, 16.4), (49.3, 19.9), (51.5, -0.1), (54.4, 18.6), (50.0, 19.9), (52.2, 21.0)];
    let nearest = |_: f64, _: f64| None;
    let is_place = |_: &str| false;
    let names = Names { nearest: &nearest, is_place: &is_place };
    let mut metas = vec![];
    for i in 0..30 {
        let p = places[i % places.len()];
        metas.push(gmeta(i, days_from_civil(2024, 1, 1) * 86400 + i as i64 * 20 * 86400, Some(p)));
    }
    let to_dir = |d: &str| if d == "C:\\X" { Some(("C".to_string(), "x7Qa_tmp".to_string())) } else { None };
    let h = content_hints(&metas, &names, &to_dir);
    assert_eq!(h.get(&("C".to_string(), "x7Qa_tmp".to_string())), Some(&"collect"));
    // spójny krótki folder nie dostaje podpowiedzi
    let few: Vec<_> = (0..6).map(|i| gmeta(i, days_from_civil(2024, 1, 1) * 86400 + i as i64 * 3600, Some((50.0, 19.9)))).collect();
    assert!(content_hints(&few, &names, &to_dir).is_empty());
    assert_eq!(sample_even(&(0..200).collect::<Vec<_>>(), 60).len(), 60);
}

#[test]
fn user_can_skip_single_steps_and_the_plan_stays_valid() {
    let w = world("skip1");
    let inv = w.inventory();
    let conn = w.connected();
    let d0 = decisions(&w);
    let full = build_plan(&inv, &d0, 1);
    let mv = full.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("IMG_5.jpg")).unwrap().clone();
    let dup = full.steps.iter().find(|s| s.kind == StepKind::Dup).unwrap().clone();
    // Odznaczone przeniesienie: plik zostaje na miejscu, a plan nadal przechodzi kontrolę.
    let mut d = d0.clone();
    d.skip.insert(format!("{}|{}", mv.src.disk, mv.src.rel));
    let p = build_plan(&inv, &d, 2);
    assert!(!p.steps.iter().any(|s| s.src == mv.src), "pominięte przeniesienie nie ma kroku");
    assert_eq!(p.steps.len(), full.steps.len() - 1);
    assert!(check_plan(&inv, &p, &conn).is_empty());
    // Odznaczony duplikat: zostaje w miejscu, reszta bez zmian.
    let mut d2 = d0.clone();
    d2.skip.insert(format!("{}|{}", dup.src.disk, dup.src.rel));
    let p2 = build_plan(&inv, &d2, 3);
    assert!(!p2.steps.iter().any(|s| s.src == dup.src));
    assert_eq!(p2.steps.len(), full.steps.len() - 1);
    assert!(check_plan(&inv, &p2, &conn).is_empty());
    // Odznaczony „zbierany” egzemplarz z duplikatem: duplikat dostaje za świadka plik, który zostaje na miejscu (nie nieistniejący cel).
    let k = full.steps.iter().find(|s| s.kind == StepKind::Move && full.steps.iter().any(|x| x.kind == StepKind::Dup && x.wit == s.dst)).cloned();
    if let Some(m) = k {
        let mut d3 = d0.clone();
        d3.skip.insert(format!("{}|{}", m.src.disk, m.src.rel));
        let p3 = build_plan(&inv, &d3, 4);
        assert!(check_plan(&inv, &p3, &conn).is_empty(), "{:?}", check_plan(&inv, &p3, &conn));
        assert!(p3.steps.iter().filter(|s| s.kind == StepKind::Dup).all(|s| s.wit.as_ref() != m.dst.as_ref()), "świadek nie może być nieistniejącym celem pominiętego przeniesienia");
    }
    let _ = fs::remove_dir_all(&w.base);
}

#[test]
fn skipping_the_collected_copy_makes_the_other_copy_witness_the_original() {
    let w = world("skip2");
    w.put("C", "Telefon/DCIM/z.jpg", &blob(77, 3000), T0 + MONTH);
    w.put("E", "Stare/z.jpg", &blob(77, 3000), T0 + MONTH);
    let inv = w.inventory();
    let conn = w.connected();
    let d0 = decisions(&w);
    let full = build_plan(&inv, &d0, 1);
    let m = full.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("z.jpg")).cloned().expect("jedno z dwóch z.jpg jest przenoszone");
    let dup = full.steps.iter().find(|s| s.kind == StepKind::Dup && s.wit == m.dst).cloned().expect("drugie jest duplikatem ze świadkiem = cel przeniesienia");
    let mut d = d0.clone();
    d.skip.insert(format!("{}|{}", m.src.disk, m.src.rel));
    let p = build_plan(&inv, &d, 2);
    assert!(!p.steps.iter().any(|s| s.src == m.src));
    let d2 = p.steps.iter().find(|s| s.src == dup.src).expect("duplikat nadal jest w planie");
    assert_eq!(d2.wit.as_ref(), Some(&m.src), "świadkiem jest plik, który został na miejscu");
    assert!(check_plan(&inv, &p, &conn).is_empty(), "{:?}", check_plan(&inv, &p, &conn));
    let _ = fs::remove_dir_all(&w.base);
}

#[test]
fn proposed_folder_names_can_be_renamed_and_two_folders_merged() {
    let mut w = World::new("names1");
    for d in ["C", "E", "K"] {
        w.disk(d);
    }
    for n in ["a", "b", "c"] {
        w.put("C", &format!("Telefon/DCIM/{n}.jpg"), &blob(n.as_bytes()[0] as u64, 3000), T0);
    }
    let inv = w.inventory();
    let mut d = decisions(&w);
    d.trips = true;
    let mut trips = HashMap::new();
    trips.insert(Key::new("C", "Telefon/DCIM/a.jpg"), "2025-07-12 Split".to_string());
    trips.insert(Key::new("C", "Telefon/DCIM/b.jpg"), "2025-07-14 Trogir".to_string());
    trips.insert(Key::new("C", "Telefon/DCIM/c.jpg"), "2025-07-20 Zadar".to_string());
    let dest = |p: &Plan, n: &str| p.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with(n)).and_then(|s| s.dst.clone()).unwrap().rel;
    // Zmiana nazwy.
    d.folder_names.insert("2025-07-20 Zadar".into(), "Wakacje Chorwacja / koniec".into());
    // Scalenie: dwa foldery dostają tę samą nazwę.
    d.folder_names.insert("2025-07-12 Split".into(), "Chorwacja 2025".into());
    d.folder_names.insert("2025-07-14 Trogir".into(), "Chorwacja 2025".into());
    let p = build_plan_with(&inv, &d, 1, &trips);
    assert_eq!(dest(&p, "a.jpg"), "Porzadek/Chorwacja 2025/a.jpg");
    assert_eq!(dest(&p, "b.jpg"), "Porzadek/Chorwacja 2025/b.jpg");
    assert_eq!(dest(&p, "c.jpg"), "Porzadek/Wakacje Chorwacja _ koniec/c.jpg", "znak / jest czyszczony z nazwy");
    assert!(check_plan(&inv, &p, &w.connected()).is_empty());
    let _ = fs::remove_dir_all(&w.base);
}

/// „Gdzie są kopie”: dla folderu pokazuje inne foldery z kopiami (z liczbą plików), pełne ścieżki w próbce i, gdy jest plan, co pójdzie do kwarantanny.
#[test]
fn dir_copies_tell_where_the_copies_are_and_what_the_plan_would_quarantine() {
    let w = world("dircopies");
    let inv = w.inventory();
    // Bez planu: Telefon/DCIM ma 1 plik z kopią (a.jpg w Londyn 2025), 2 jedyne.
    let c = dir_copies(&inv, None, "C", "Telefon/DCIM", 10, 5);
    assert_eq!(c.files_with_copy, 1);
    assert!(!c.plan_known);
    assert_eq!(c.places.len(), 1);
    assert_eq!((c.places[0].disk.as_str(), c.places[0].dir.as_str(), c.places[0].files), ("C", "Foto/Londyn 2025", 1));
    assert_eq!(c.samples.len(), 1);
    assert_eq!(c.samples[0].name, "a.jpg");
    assert_eq!(c.samples[0].others, vec![("C".to_string(), "Foto/Londyn 2025/a.jpg".to_string())]);
    // Z planem: duplikat a.jpg z DCIM pójdzie do kwarantanny, kopia zostaje w Londyn 2025.
    let plan = build_plan(&inv, &decisions(&w), 1);
    let c = dir_copies(&inv, Some(&plan), "C", "Telefon/DCIM", 10, 5);
    assert!(c.plan_known);
    assert_eq!(c.places[0].quarantine_here, 1);
    assert_eq!(c.places[0].quarantine_there, 0);
    // Od strony folderu zostającego: tam nic nie idzie do kwarantanny, a 1 plik z tamtego folderu tak.
    let c2 = dir_copies(&inv, Some(&plan), "C", "Foto/Londyn 2025", 10, 5);
    assert_eq!(c2.files_with_copy, 2);
    let p = c2.places.iter().find(|p| p.dir == "Telefon/DCIM").unwrap();
    assert_eq!((p.files, p.quarantine_here, p.quarantine_there), (1, 0, 1));
    let e = c2.places.iter().find(|p| p.disk == "E").unwrap();
    assert_eq!((e.dir.as_str(), e.files), ("Stare", 1));
    // Folder bez kopii: pusto.
    let c3 = dir_copies(&inv, None, "E", "Stare", 10, 5);
    assert_eq!(c3.files_with_copy, 1);
    assert_eq!(dir_copies(&inv, None, "C", "Nie/ma", 10, 5), DirCopies { ..Default::default() });
}
