//! Scenariusze wykonania planu (etap D) na sztucznych dyskach: awaria w KAŻDYM punkcie, strażnik ostatniej kopii przed każdym krokiem,
//! dowiązania, kolizje nazw z decyzją w trakcie, pauza i przerwanie, odłączony dysk, brak miejsca, cofanie (całe i częściowe), weryfikacja
//! i losowe światy z psującymi plik użytkownikami. Główna zasada: żadna treść, która była żywa, nie przestaje być żywa.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::diskops_core::Ctl;
use crate::pelny_core::*;
use crate::pelny_exec::*;
use crate::pelny_scenarios::*;

fn nohook(_: &str) -> Result<(), String> {
    Ok(())
}
fn noprog(_: &ExecProgress) {}
fn nobprog(_: &BackupProgress) {}

/// Plan + udana kopia zapasowa (warunek wykonania).
fn prepared(w: &World) -> (Inventory, Plan, Journal) {
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(w), 1);
    let j = Journal::new(&w.base.join("d.jsonl"));
    let live = w.live();
    let out = run_backup(&Run { plan: &plan, batch: "B1", live: &live, journal: &j, ctl: &Ctl::default(), progress: &nobprog, hook: &nohook }).unwrap();
    assert!(matches!(out, BackupOutcome::Done { .. }), "{out:?}");
    (inv, plan, j)
}

fn exec_with(w: &World, plan: &Plan, j: &Journal, ctl: &Ctl, hook: &dyn Fn(&str) -> Result<(), String>) -> Result<ExecOutcome, String> {
    let live = w.live();
    let none = HashMap::new();
    run_execute(&Exec { plan, batch: "B1", live: &live, journal: j, ctl, progress: &noprog, hook, batch_size: 2, excluded: &none, moved: &|_, _| {} })
}

fn run_ok(w: &World, plan: &Plan, j: &Journal) -> ExecOutcome {
    exec_with(w, plan, j, &Ctl::default(), &nohook).unwrap()
}

/// Zbiór (dysk, ścieżka, sha) żywych plików (bez kwarantanny i kopii zapasowej).
fn live_set(w: &World) -> HashSet<(String, String, String)> {
    w.inventory().files.iter().filter(|f| Inventory::countable(f)).map(|f| (f.disk.clone(), f.rel.clone(), f.sha.clone().unwrap())).collect()
}

fn contents(w: &World) -> HashSet<String> {
    w.live_contents()
}

fn quarantined(w: &World) -> usize {
    w.inventory().files.iter().filter(|f| f.rel.split('/').next() == Some(QDIR)).count()
}

#[test]
fn execution_moves_and_quarantines_and_conserves_everything() {
    let w = world("x01");
    let before = contents(&w);
    let (_, plan, j) = prepared(&w);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { skipped: 0, .. }), "{out:?}");
    assert_eq!(contents(&w), before, "żadna treść nie zginęła");
    let a = analyze(&w.inventory());
    assert_eq!(a.dup_groups, 0, "duplikaty zniknęły z żywych");
    assert_eq!(quarantined(&w), 4, "oryginały i duplikaty są w kwarantannie, nie skasowane");
    // Przeniesione pliki leżą w uporządkowanych folderach.
    let live = live_set(&w);
    assert!(live.iter().any(|(d, r, _)| d == "E" && r.starts_with("Porzadek/2023-")));
    let v = verify_run(&plan, "B1", &w.live(), &j, &Ctl::default());
    assert!(v.problems.is_empty() && v.ok == v.checked && v.checked as usize == plan.steps.len(), "{v:?}");
}

#[test]
fn execution_refuses_without_a_verified_backup() {
    let w = world("x02");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let j = Journal::new(&w.base.join("d.jsonl"));
    let before = live_set(&w);
    let out = exec_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    assert!(matches!(out, ExecOutcome::Halted(ref m) if m.contains("kopię zapasową")), "{out:?}");
    assert_eq!(live_set(&w), before, "nic nie ruszone");
}

#[test]
fn crash_at_every_point_then_resume_gives_the_same_result_and_never_loses_content() {
    let (total, reference) = {
        let w = world("x03ref");
        let (_, plan, j) = prepared(&w);
        let n = Cell::new(0usize);
        exec_with(&w, &plan, &j, &Ctl::default(), &|_| {
            n.set(n.get() + 1);
            Ok(())
        })
        .unwrap();
        (n.get(), live_set(&w))
    };
    assert!(total >= 20, "{total}");
    for crash_at in 1..=total {
        let w = world(&format!("x03_{crash_at}"));
        let before = contents(&w);
        let (_, plan, j) = prepared(&w);
        let n = Cell::new(0usize);
        let r = exec_with(&w, &plan, &j, &Ctl::default(), &|p| {
            n.set(n.get() + 1);
            if n.get() == crash_at {
                Err(format!("crash:{p}"))
            } else {
                Ok(())
            }
        });
        assert!(r.is_err(), "punkt {crash_at}");
        assert!(before.is_subset(&contents(&w)), "punkt {crash_at}: UTRATA treści w chwili awarii");
        let out = run_ok(&w, &plan, &j);
        assert!(matches!(out, ExecOutcome::Finished { .. }), "punkt {crash_at}: {out:?}");
        assert_eq!(live_set(&w), reference, "punkt {crash_at}: wynik inny niż bez awarii");
        assert!(before.is_subset(&contents(&w)), "punkt {crash_at}");
        let v = verify_run(&plan, "B1", &w.live(), &j, &Ctl::default());
        assert!(v.problems.is_empty(), "punkt {crash_at}: {v:?}");
        assert!(w.inventory().files.iter().all(|f| !f.rel.ends_with(".fibo-part")), "punkt {crash_at}: resztki");
    }
}

#[test]
fn guard_skips_duplicate_when_the_kept_copy_changed_or_vanished() {
    for what in ["changed", "deleted", "hardlink_replaced"] {
        let w = world(&format!("x04{what}"));
        let (_, plan, j) = prepared(&w);
        let before = contents(&w);
        // Kopia, która miała zostać (a.jpg w folderze „dobrym”), ginie albo zmienia zawartość PO analizie i kopii zapasowej.
        let wit = plan.steps.iter().find(|s| s.kind == StepKind::Dup && s.src.rel == "Telefon/DCIM/a.jpg").unwrap().wit.clone().unwrap();
        let wp = abs(&w.mounts[&wit.disk], &wit.rel);
        match what {
            "changed" => fs::write(&wp, blob(777, 3000)).unwrap(),
            "deleted" => fs::remove_file(&wp).unwrap(),
            _ => {
                fs::remove_file(&wp).unwrap();
                fs::hard_link(abs(&w.mounts["C"], "Telefon/DCIM/a.jpg"), &wp).unwrap();
            }
        }
        let out = run_ok(&w, &plan, &j);
        assert!(matches!(out, ExecOutcome::Finished { skipped, .. } if skipped >= 1), "{what}: {out:?}");
        // Duplikat został (to ostatnia prawdziwa kopia tej treści), a stara treść „a” nadal jest żywa, o ile nie zniszczył jej sam użytkownik.
        assert!(abs(&w.mounts["C"], "Telefon/DCIM/a.jpg").is_file() || abs(&w.mounts["C"], &format!("{QDIR}/B1/Telefon/DCIM/a.jpg")).is_file() == false, "{what}");
        let now_c = contents(&w);
        let lost: Vec<_> = before.difference(&now_c).collect();
        if what == "changed" || what == "deleted" {
            assert!(lost.len() <= 1, "{what}: poza treścią zniszczoną przez użytkownika nic nie zginęło: {lost:?}");
        } else {
            assert!(lost.is_empty(), "{what}: {lost:?}");
        }
        assert!(abs(&w.mounts["C"], "Telefon/DCIM/a.jpg").is_file(), "{what}: duplikat z ostatnią żywą kopią zostaje na miejscu");
    }
}

#[test]
fn collision_asks_a_question_then_resumes_with_rename_and_dedupes_against_the_new_name() {
    let w = world("x05");
    let (_, plan, j) = prepared(&w);
    // Zajmujemy miejsce docelowe przeniesienia d.jpg innym plikiem (np. synchronizacja w tle).
    let m = plan.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("d.jpg")).unwrap();
    let d = m.dst.clone().unwrap();
    w.put(&d.disk, &d.rel, &blob(9999, 500), T0);
    let out = run_ok(&w, &plan, &j);
    let step = match out {
        ExecOutcome::Decision { step, ref what, .. } => {
            assert_eq!(what, "kolizja");
            step
        }
        o => panic!("{o:?}"),
    };
    assert_eq!(step, m.i);
    assert!(abs(&w.mounts["C"], "Telefon/DCIM/d.jpg").is_file(), "niczego nie ruszono bez odpowiedzi");
    // Odpowiedź „dla wszystkich takich”: zapisz pod nową nazwą.
    j.append(&Rec::Decision { i: usize::MAX, what: "kolizja".into(), ans: "rename".into(), at: 1 }).unwrap();
    let before = contents(&w);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { renamed: 1, .. }), "{out:?}");
    assert!(before.is_subset(&contents(&w)));
    assert!(abs(&w.mounts[&d.disk], &d.rel).is_file(), "cudzy plik nietknięty");
    let ren = d.rel.replace("d.jpg", "d (2).jpg");
    assert!(abs(&w.mounts[&d.disk], &ren).is_file(), "nowa nazwa: {ren}");
    assert!(verify_run(&plan, "B1", &w.live(), &j, &Ctl::default()).problems.is_empty());
}

#[test]
fn collision_skip_decision_leaves_the_file_in_place() {
    let w = world("x05b");
    let (_, plan, j) = prepared(&w);
    let m = plan.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("d.jpg")).unwrap();
    let d = m.dst.clone().unwrap();
    w.put(&d.disk, &d.rel, &blob(9999, 500), T0);
    assert!(matches!(run_ok(&w, &plan, &j), ExecOutcome::Decision { .. }));
    j.append(&Rec::Decision { i: m.i, what: "kolizja".into(), ans: "skip".into(), at: 1 }).unwrap();
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { skipped: 1, .. }), "{out:?}");
    assert!(abs(&w.mounts["C"], "Telefon/DCIM/d.jpg").is_file());
}

#[test]
fn pause_boundary_cancel_and_resume() {
    let w = world("x06");
    let (_, plan, j) = prepared(&w);
    let before = contents(&w);
    let ctl = Ctl::default();
    let live = w.live();
    let none = HashMap::new();
    let prog = |p: &ExecProgress| {
        if p.done == 2 {
            ctl.set(2);
        }
    };
    let out = run_execute(&Exec { plan: &plan, batch: "B1", live: &live, journal: &j, ctl: &ctl, progress: &prog, hook: &nohook, batch_size: 2, excluded: &none, moved: &|_, _| {} }).unwrap();
    assert_eq!(out, ExecOutcome::Cancelled);
    assert!(before.is_subset(&contents(&w)));
    ctl.set(0);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { .. }), "{out:?}");
    assert_eq!(analyze(&w.inventory()).dup_groups, 0);
}

/// Dysk znika w środku pracy, potem wraca.
struct Flaky {
    inner: FsLive,
    off: Cell<Option<String>>,
}
impl Live for Flaky {
    fn mount(&self, d: &str) -> Option<PathBuf> {
        if self.off.take_clone().as_deref() == Some(d) {
            return None;
        }
        self.inner.mount(d)
    }
    fn free(&self, d: &str) -> Option<u64> {
        self.inner.free(d)
    }
    fn cloud_only(&self, p: &Path) -> bool {
        self.inner.cloud_only(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.inner.same_file(a, b)
    }
}
trait TakeClone {
    fn take_clone(&self) -> Option<String>;
}
impl TakeClone for Cell<Option<String>> {
    fn take_clone(&self) -> Option<String> {
        let v = self.take();
        self.set(v.clone());
        v
    }
}

#[test]
fn disk_unplugged_mid_run_halts_and_resumes_without_loss() {
    let w = world("x07");
    let (_, plan, j) = prepared(&w);
    let before = contents(&w);
    let fl = Flaky { inner: w.live(), off: Cell::new(None) };
    let none = HashMap::new();
    let count = Cell::new(0);
    let hook = |p: &str| -> Result<(), String> {
        if p == "after_quarantine" {
            count.set(count.get() + 1);
            if count.get() == 2 {
                fl.off.set(Some("E".into()));
            }
        }
        Ok(())
    };
    let out = run_execute(&Exec { plan: &plan, batch: "B1", live: &fl, journal: &j, ctl: &Ctl::default(), progress: &noprog, hook: &hook, batch_size: 2, excluded: &none, moved: &|_, _| {} }).unwrap();
    assert!(matches!(out, ExecOutcome::Halted(_)), "{out:?}");
    assert!(before.is_subset(&contents(&w)));
    fl.off.set(None);
    let out = run_execute(&Exec { plan: &plan, batch: "B1", live: &fl, journal: &j, ctl: &Ctl::default(), progress: &noprog, hook: &nohook, batch_size: 2, excluded: &none, moved: &|_, _| {} }).unwrap();
    assert!(matches!(out, ExecOutcome::Finished { .. }), "{out:?}");
    assert_eq!(analyze(&w.inventory()).dup_groups, 0);
}

#[test]
fn no_space_halts_the_step_and_resumes_after_freeing() {
    let mut w = world("x08");
    let (_, plan, j) = prepared(&w);
    let before = contents(&w);
    w.free.insert("E".into(), 100);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Halted(ref m) if m.contains("miejsca")), "{out:?}");
    assert!(before.is_subset(&contents(&w)));
    w.free.insert("E".into(), 1 << 40);
    assert!(matches!(run_ok(&w, &plan, &j), ExecOutcome::Finished { .. }));
}

#[test]
fn file_changed_after_analysis_is_skipped_and_reported() {
    let w = world("x09");
    let (_, plan, j) = prepared(&w);
    let before = live_set(&w);
    w.put("C", "Telefon/DCIM/IMG_5.jpg", &blob(31337, 3100), T0 + 9 * MONTH);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { skipped, .. } if skipped >= 1), "{out:?}");
    assert!(abs(&w.mounts["C"], "Telefon/DCIM/IMG_5.jpg").is_file(), "zmieniony plik nie został ruszony");
    assert!(before.len() > 0);
}

#[test]
fn undo_restores_the_original_layout_and_never_deletes() {
    let w = world("x10");
    let original = live_set(&w);
    let (_, plan, j) = prepared(&w);
    assert!(matches!(run_ok(&w, &plan, &j), ExecOutcome::Finished { .. }));
    assert_ne!(live_set(&w), original);
    let rep = undo_run(&plan, "B1", &w.live(), &j, &Ctl::default(), None).unwrap();
    assert!(rep.problems.is_empty(), "{rep:?}");
    assert_eq!(rep.restored as usize, plan.steps.len());
    assert_eq!(live_set(&w), original, "stan sprzed porządków przywrócony co do pliku");
    // Nowe egzemplarze nie zostały skasowane, tylko odłożone do kwarantanny cofnięcia.
    assert!(w.inventory().files.iter().any(|f| f.rel.contains("B1_cofniecie")));
}

#[test]
fn partial_undo_and_edited_file_are_handled_without_loss() {
    let w = world("x11");
    let original = contents(&w);
    let (_, plan, j) = prepared(&w);
    assert!(matches!(run_ok(&w, &plan, &j), ExecOutcome::Finished { .. }));
    // Użytkownik edytuje przeniesiony plik, dopiero potem Cofnij.
    let mv = plan.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("d.jpg")).unwrap();
    let d = mv.dst.clone().unwrap();
    let dp = abs(&w.mounts[&d.disk], &d.rel);
    fs::write(&dp, blob(4321, 3000)).unwrap();
    let rep = undo_run(&plan, "B1", &w.live(), &j, &Ctl::default(), None).unwrap();
    assert!(rep.problems.iter().any(|p| p.contains("zmieniony")), "{rep:?}");
    assert!(dp.is_file(), "zmieniony plik zostaje");
    assert!(original.is_subset(&contents(&w)), "oryginały wróciły");
    // Częściowe cofnięcie jednego kroku.
    let w2 = world("x11b");
    let (_, plan2, j2) = prepared(&w2);
    run_ok(&w2, &plan2, &j2);
    let one: HashSet<usize> = [plan2.steps.iter().find(|s| s.kind == StepKind::Dup).unwrap().i].into_iter().collect();
    let rep = undo_run(&plan2, "B1", &w2.live(), &j2, &Ctl::default(), Some(&one)).unwrap();
    assert_eq!(rep.restored, 1);
}

#[test]
fn verification_names_a_missing_file() {
    let w = world("x12");
    let (_, plan, j) = prepared(&w);
    run_ok(&w, &plan, &j);
    let mv = plan.steps.iter().find(|s| s.kind == StepKind::Move).unwrap();
    let d = mv.dst.clone().unwrap();
    fs::remove_file(abs(&w.mounts[&d.disk], &d.rel)).unwrap();
    let v = verify_run(&plan, "B1", &w.live(), &j, &Ctl::default());
    assert_eq!(v.problems.len(), 1, "{v:?}");
    assert!(v.problems[0].contains(&d.rel));
}

#[test]
fn excluded_steps_are_skipped_with_a_reason() {
    let w = world("x13");
    let (_, plan, j) = prepared(&w);
    let mv = plan.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("d.jpg")).unwrap();
    let mut ex = HashMap::new();
    ex.insert(mv.i, "zdjęcie jest w bibliotece FIBO".to_string());
    let live = w.live();
    let out = run_execute(&Exec { plan: &plan, batch: "B1", live: &live, journal: &j, ctl: &Ctl::default(), progress: &noprog, hook: &nohook, batch_size: 5, excluded: &ex, moved: &|_, _| {} }).unwrap();
    assert!(matches!(out, ExecOutcome::Finished { skipped: 1, .. }), "{out:?}");
    assert!(abs(&w.mounts["C"], "Telefon/DCIM/d.jpg").is_file());
    let st = j.state();
    assert!(matches!(st.steps.get(&mv.i), Some(StepState::Skip(r)) if r.contains("bibliotece")));
}

#[test]
fn fuzz_execution_with_crashes_and_hostile_edits_never_loses_content() {
    let mut rng = Rng(777);
    for round in 0..60 {
        let mut w = World::new(&format!("xf{round}"));
        for d in ["C", "E", "K"] {
            w.disk(d);
        }
        let dirs = ["Foto/Londyn", "Telefon/DCIM", "Rok/2020", "Inne", "Stare"];
        for _ in 0..(6 + rng.below(10)) {
            let d = ["C", "E"][rng.below(2) as usize];
            let dir = dirs[rng.below(5) as usize];
            let name = ["a", "b", "IMG_1", "img_1", "D"][rng.below(5) as usize].to_string() + [".jpg", ".JPG"][rng.below(2) as usize];
            w.put(d, &format!("{dir}/{name}"), &blob(rng.below(6), 400 + rng.below(3) as usize * 700), T0 + rng.below(5) as i64 * MONTH);
        }
        let inv = w.inventory();
        let mut dec = Decisions::default();
        dec.backup_disk = Some("K".into());
        dec.target_disk = [None, Some("E".to_string()), Some("C".to_string())][rng.below(3) as usize].clone();
        for dk in ["C", "E"] {
            for dir in dirs {
                let role = [Role::Neutral, Role::Good, Role::Collect, Role::Exclude][rng.below(4) as usize];
                dec.dirs.insert(dir_key(dk, dir), DirDecision { role, name: None });
            }
        }
        let plan = build_plan(&inv, &dec, 1);
        if !check_plan(&inv, &plan, &w.connected()).is_empty() {
            continue;
        }
        let j = Journal::new(&w.base.join("d.jsonl"));
        let live = w.live();
        let b = run_backup(&Run { plan: &plan, batch: "B1", live: &live, journal: &j, ctl: &Ctl::default(), progress: &nobprog, hook: &nohook }).unwrap();
        assert!(matches!(b, BackupOutcome::Done { .. }), "round {round}: {b:?}");
        // Użytkownik psuje plik po kopii zapasowej (zmiana zawartości albo usunięcie świadka).
        let mut destroyed: HashSet<String> = HashSet::new();
        if rng.below(2) == 0 {
            let files: Vec<FileRec> = inv.files.iter().filter(|f| Inventory::countable(f)).cloned().collect();
            let f = &files[rng.below(files.len() as u64) as usize];
            let p = abs(&w.mounts[&f.disk], &f.rel);
            // Nie niszczymy jedynego egzemplarza treści (to byłaby strata użytkownika, nie programu): tylko zmieniamy plik mający kopię.
            let copies = inv.groups()[f.sha.as_ref().unwrap()].len();
            if copies >= 2 {
                if rng.below(2) == 0 {
                    fs::write(&p, blob(5000 + rng.below(50), 450)).unwrap();
                } else {
                    fs::remove_file(&p).unwrap();
                }
            } else {
                destroyed.insert(f.sha.clone().unwrap());
            }
        }
        let before = w.live_contents();
        // Awaria w losowym punkcie, potem wznowienie.
        let crash_at = 1 + rng.below(40) as usize;
        let n = Cell::new(0usize);
        let r = exec_with(&w, &plan, &j, &Ctl::default(), &|_| {
            n.set(n.get() + 1);
            if n.get() == crash_at {
                Err("crash".into())
            } else {
                Ok(())
            }
        });
        let mid = w.live_contents();
        // Treści, które człowiek już zniszczył przed uruchomieniem, nie liczą się; reszta musi przeżyć także awarię.
        let orig: HashSet<String> = inv.files.iter().filter(|f| Inventory::countable(f)).map(|f| f.sha.clone().unwrap()).collect();
        let _ = destroyed;
        let need: HashSet<String> = orig.intersection(&before).cloned().collect();
        assert!(need.is_subset(&mid), "round {round}: UTRATA w chwili awarii");
        if r.is_err() {
            let out = run_ok(&w, &plan, &j);
            assert!(matches!(out, ExecOutcome::Finished { .. } | ExecOutcome::Decision { .. }), "round {round}: {out:?}");
        }
        assert!(need.is_subset(&w.live_contents()), "round {round}: UTRATA po wykonaniu planu");
        let _ = fs::remove_dir_all(&w.base);
    }
}

/// Kroki Move (przenosiny) z planu zbudowanego na świecie: (src, dst, między dyskami?).
fn move_steps(w: &World) -> Vec<(Key, Key, bool)> {
    let plan = build_plan(&w.inventory(), &decisions(w), 1);
    plan.steps.iter().filter(|s| s.kind == StepKind::Move).map(|s| (s.src.clone(), s.dst.clone().unwrap(), s.src.disk != s.dst.as_ref().unwrap().disk)).collect()
}

fn exists(w: &World, k: &Key) -> bool {
    abs(&w.mounts[&k.disk], &k.rel).is_file()
}

/// Dokłada pliki towarzyszące (nazwa z rozszerzeniem i sam rdzeń) przy wszystkich zdjęciach, które plan przeniesie.
fn add_sidecars(w: &World) -> Vec<(Key, Key, bool)> {
    let moves = move_steps(w);
    assert!(!moves.is_empty());
    for (i, (s, _, _)) in moves.iter().enumerate() {
        let stem = s.rel.rsplit_once('.').map_or(s.rel.clone(), |x| x.0.to_string());
        w.put(&s.disk, &format!("{}.xmp", s.rel), format!("xmp-a-{i}").as_bytes(), 1_600_000_000);
        w.put(&s.disk, &format!("{stem}.aae"), format!("aae-b-{i}").as_bytes(), 1_600_000_000);
    }
    moves
}

fn side_of(k: &Key, ext: &str, with_full: bool) -> Key {
    let stem = k.rel.rsplit_once('.').map_or(k.rel.clone(), |x| x.0.to_string());
    Key { disk: k.disk.clone(), rel: if with_full { format!("{}.{ext}", k.rel) } else { format!("{stem}.{ext}") } }
}

#[test]
fn sidecars_travel_with_the_photo_and_are_never_deleted() {
    let w = world("x30");
    let moves = add_sidecars(&w);
    let before = contents(&w);
    let (_, plan, j) = prepared(&w);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { skipped: 0, .. }), "{out:?}");
    assert_eq!(contents(&w), before, "pliki towarzyszące nadal żyją (żadna treść nie zginęła)");
    let mut cross = 0;
    for (s, d, x) in &moves {
        assert!(exists(&w, &side_of(d, "xmp", true)), "xmp przy {}", d.rel);
        assert!(exists(&w, &side_of(d, "aae", false)), "aae przy {}", d.rel);
        assert!(!exists(&w, &side_of(s, "xmp", true)), "xmp nie został przy {}", s.rel);
        if *x {
            cross += 1;
        }
    }
    println!("przenosin: {}, między dyskami: {cross}", moves.len());
}

#[test]
fn sidecars_follow_through_a_crash_at_every_point() {
    let w0 = world("x31");
    let moves = add_sidecars(&w0);
    let n = {
        let (_, plan, j) = prepared(&w0);
        let count = Cell::new(0usize);
        exec_with(&w0, &plan, &j, &Ctl::default(), &|_| { count.set(count.get() + 1); Ok(()) }).unwrap();
        count.get()
    };
    assert!(n > 5);
    for k in 0..n {
        let w = world(&format!("x32-{k}"));
        add_sidecars(&w);
        let before = contents(&w);
        let (_, plan, j) = prepared(&w);
        let c = Cell::new(0usize);
        let r = exec_with(&w, &plan, &j, &Ctl::default(), &|h| { if c.get() == k { return Err(format!("awaria w {h}")); } c.set(c.get() + 1); Ok(()) });
        assert!(r.is_err(), "k={k}");
        let out = run_ok(&w, &plan, &j);
        assert!(matches!(out, ExecOutcome::Finished { .. }), "k={k} {out:?}");
        assert_eq!(contents(&w), before, "k={k}: treść zachowana");
        for (_, d, _) in &moves {
            assert!(exists(&w, &side_of(d, "xmp", true)), "k={k}: xmp przy {}", d.rel);
            assert!(exists(&w, &side_of(d, "aae", false)), "k={k}: aae przy {}", d.rel);
        }
    }
}

#[test]
fn undo_brings_sidecars_back_and_a_shared_stem_stays_put() {
    let w = world("x33");
    let moves = add_sidecars(&w);
    let before = contents(&w);
    let (_, plan, j) = prepared(&w);
    run_ok(&w, &plan, &j);
    let rep = undo_run(&plan, "B1", &w.live(), &j, &Ctl::default(), None).unwrap();
    assert!(rep.problems.is_empty(), "{:?}", rep.problems);
    assert_eq!(contents(&w), before);
    for (s, d, _) in &moves {
        assert!(exists(&w, &side_of(s, "xmp", true)), "xmp wrócił do {}", s.rel);
        assert!(exists(&w, &side_of(s, "aae", false)), "aae wrócił do {}", s.rel);
        assert!(!exists(&w, &side_of(d, "xmp", true)), "w nowym miejscu nic nie zostało");
    }
}

#[test]
fn sidecar_with_a_taken_destination_stays_behind_without_overwriting() {
    let w = world("x34");
    let moves = add_sidecars(&w);
    let (s, d, _) = moves[0].clone();
    // Cel pliku towarzyszącego zajęty cudzą treścią.
    w.put(&d.disk, &side_of(&d, "xmp", true).rel, b"cudze", 1_500_000_000);
    let before = contents(&w);
    let (_, plan, j) = prepared(&w);
    run_ok(&w, &plan, &j);
    assert_eq!(fs::read(abs(&w.mounts[&d.disk], &side_of(&d, "xmp", true).rel)).unwrap(), b"cudze");
    assert!(exists(&w, &side_of(&s, "xmp", true)), "xmp zostaje przy dawnym miejscu");
    assert_eq!(contents(&w), before);
}

#[test]
fn sidecar_follows_a_photo_renamed_after_a_collision() {
    let w = world("x35");
    w.put("C", "Telefon/DCIM/d.jpg.xmp", b"xmp-d", T0);
    let (_, plan, j) = prepared(&w);
    let m = plan.steps.iter().find(|s| s.kind == StepKind::Move && s.src.rel.ends_with("d.jpg")).unwrap().clone();
    assert!(plan.steps.iter().any(|s| s.rider_of.as_ref() == Some(&m.src)), "plik towarzyszący ma własny krok");
    let d = m.dst.clone().unwrap();
    w.put(&d.disk, &d.rel, &blob(9999, 500), T0);
    assert!(matches!(run_ok(&w, &plan, &j), ExecOutcome::Decision { .. }));
    j.append(&Rec::Decision { i: usize::MAX, what: "kolizja".into(), ans: "rename".into(), at: 1 }).unwrap();
    let before = contents(&w);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { .. }), "{out:?}");
    assert!(before.is_subset(&contents(&w)));
    let ren = d.rel.replace("d.jpg", "d (2).jpg");
    assert!(abs(&w.mounts[&d.disk], &format!("{ren}.xmp")).is_file(), "xmp obok zmienionej nazwy");
    assert!(!abs(&w.mounts["C"], "Telefon/DCIM/d.jpg.xmp").is_file());
    let rep = undo_run(&plan, "B1", &w.live(), &j, &Ctl::default(), None).unwrap();
    assert!(abs(&w.mounts["C"], "Telefon/DCIM/d.jpg.xmp").is_file(), "xmp wrócił: {:?}", rep.problems);
}

/* ===== Audyt założeń: jedno kliknięcie = plan na papierze, nic nie ginie, wszystko do cofnięcia ===== */

fn count_under(w: &World, top: &str) -> usize {
    w.inventory().files.iter().filter(|f| f.rel.split('/').next() == Some(top)).count()
}

/// Cały tor: plan (tylko odczyt) → kopia zapasowa (tylko dopisuje) → wykonanie (przenosi, kwarantanna) → weryfikacja → cofnięcie przywraca dokładnie stan wyjściowy.
#[test]
fn audit_full_path_changes_nothing_until_execute_and_undo_restores_the_start() {
    let w = world("audit1");
    let start = live_set(&w);
    let files_start = w.inventory().files.len();
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    // Samo budowanie planu i kontrola niczego nie zmieniają.
    assert!(check_plan(&inv, &plan, &w.connected()).is_empty());
    assert_eq!(w.inventory().files.len(), files_start);
    // Kopia zapasowa: oryginały stoją, przybywają tylko pliki w folderze kopii.
    let j = Journal::new(&w.base.join("d.jsonl"));
    let out = run_backup(&Run { plan: &plan, batch: "B1", live: &w.live(), journal: &j, ctl: &Ctl::default(), progress: &nobprog, hook: &nohook }).unwrap();
    assert!(matches!(out, BackupOutcome::Done { .. }), "{out:?}");
    assert_eq!(live_set(&w), start, "kopia zapasowa nie rusza oryginałów");
    assert!(count_under(&w, BDIR) > 0, "jest kopia zapasowa jedynych egzemplarzy");
    assert_eq!(count_under(&w, QDIR), 0);
    // Wykonanie: nic nie jest kasowane (liczba plików w sumie rośnie o kopie, a żywa treść się zachowuje).
    let before = contents(&w);
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { .. }), "{out:?}");
    assert_eq!(contents(&w), before);
    assert!(count_under(&w, QDIR) > 0);
    let v = verify_run(&plan, "B1", &w.live(), &j, &Ctl::default());
    assert!(v.problems.is_empty(), "{v:?}");
    // Cofnięcie: żywe pliki wracają na dawne miejsca, kwarantanna jest pusta.
    let rep = undo_run(&plan, "B1", &w.live(), &j, &Ctl::default(), None).unwrap();
    assert!(rep.problems.is_empty(), "{:?}", rep.problems);
    assert_eq!(live_set(&w), start, "po cofnięciu jest dokładnie stan wyjściowy");
    // Cofnięcie niczego nie kasuje: nowe egzemplarze (przeniesione kopie) idą do kwarantanny cofnięcia, a żywa treść zostaje ta sama.
    assert_eq!(contents(&w), before);
    assert!(count_under(&w, QDIR) <= plan.moves(), "w kwarantannie tylko odłożone nowe egzemplarze");
}

/// Kroki odznaczone przez użytkownika zostają nietknięte w pełnym przebiegu: plik leży na miejscu i nie ma go w kwarantannie.
#[test]
fn audit_unticked_steps_are_untouched_in_a_full_run() {
    let w = world("audit2");
    let inv = w.inventory();
    let mut d = decisions(&w);
    d.skip.insert("C|Telefon/DCIM/d.jpg".into());
    d.skip.insert("C|Telefon/DCIM/a.jpg".into());
    let plan = build_plan_with(&inv, &d, 1, &HashMap::new());
    assert!(check_plan(&inv, &plan, &w.connected()).is_empty());
    assert!(!plan.steps.iter().any(|s| s.src.rel == "Telefon/DCIM/d.jpg" || s.src.rel == "Telefon/DCIM/a.jpg"), "odznaczone nie są w planie");
    let j = Journal::new(&w.base.join("d.jsonl"));
    let out = run_backup(&Run { plan: &plan, batch: "B1", live: &w.live(), journal: &j, ctl: &Ctl::default(), progress: &nobprog, hook: &nohook }).unwrap();
    assert!(matches!(out, BackupOutcome::Done { .. }));
    let out = run_ok(&w, &plan, &j);
    assert!(matches!(out, ExecOutcome::Finished { .. }), "{out:?}");
    let live = live_set(&w);
    assert!(live.iter().any(|(d, r, _)| d == "C" && r == "Telefon/DCIM/d.jpg"), "d.jpg zostało na miejscu");
    assert!(live.iter().any(|(d, r, _)| d == "C" && r == "Telefon/DCIM/a.jpg"), "a.jpg zostało na miejscu");
    assert!(!w.inventory().files.iter().any(|f| f.rel.starts_with(QDIR) && (f.rel.ends_with("d.jpg") || f.rel.ends_with("/a.jpg") && f.disk == "C" && f.rel.contains("DCIM"))), "odznaczone nie trafiły do kwarantanny");
}

/// Dysk, którego nie ma wśród podłączonych (odłączony), nie bierze udziału: jego plików nie ma w planie i nic na nim się nie zmienia, a jego kopie nie są świadkami.
#[test]
fn audit_disk_missing_from_the_inventory_is_never_a_witness_and_stays_untouched() {
    let w = world("audit3");
    let full = w.inventory();
    let e_before: Vec<_> = full.files.iter().filter(|f| f.disk == "E").map(|f| (f.rel.clone(), f.sha.clone())).collect();
    // Spis tylko z C i K: E jest odłączony.
    let inv = Inventory::new(full.files.iter().filter(|f| f.disk != "E").cloned().collect());
    let mut d = decisions(&w);
    d.target_disk = None;
    d.dirs.remove(&dir_key("E", "Stare"));
    let plan = build_plan(&inv, &d, 1);
    assert!(plan.steps.iter().all(|s| s.src.disk != "E" && s.dst.as_ref().map_or(true, |k| k.disk != "E") && s.wit.as_ref().map_or(true, |k| k.disk != "E")), "E nie występuje w planie");
    // Duplikat b.jpg jest tylko między E i C: bez E nie ma świadka, więc C/Foto/Londyn 2025/b.jpg nie wolno ruszać.
    assert!(!plan.steps.iter().any(|s| s.src.rel == "Foto/Londyn 2025/b.jpg"));
    let j = Journal::new(&w.base.join("d.jsonl"));
    let _ = run_backup(&Run { plan: &plan, batch: "B1", live: &w.live(), journal: &j, ctl: &Ctl::default(), progress: &nobprog, hook: &nohook }).unwrap();
    let _ = run_ok(&w, &plan, &j);
    let e_after: Vec<_> = w.inventory().files.iter().filter(|f| f.disk == "E").map(|f| (f.rel.clone(), f.sha.clone())).collect();
    assert_eq!(e_before, e_after, "dysk E nietknięty");
}

/// Przerwanie w KAŻDYM punkcie pełnego toru z odznaczonym krokiem i wyjazdami: po wznowieniu ten sam wynik, a treść nigdy nie ginie.
#[test]
fn audit_crash_everywhere_with_skips_resumes_to_the_same_result() {
    let reference = {
        let w = world("audit4ref");
        let inv = w.inventory();
        let mut d = decisions(&w);
        d.skip.insert("C|Telefon/DCIM/d.jpg".into());
        let plan = build_plan_with(&inv, &d, 1, &HashMap::new());
        let j = Journal::new(&w.base.join("d.jsonl"));
        run_backup(&Run { plan: &plan, batch: "B1", live: &w.live(), journal: &j, ctl: &Ctl::default(), progress: &nobprog, hook: &nohook }).unwrap();
        run_ok(&w, &plan, &j);
        live_set(&w)
    };
    for crash_at in 0..40usize {
        let w = world(&format!("audit4_{crash_at}"));
        let before = contents(&w);
        let inv = w.inventory();
        let mut d = decisions(&w);
        d.skip.insert("C|Telefon/DCIM/d.jpg".into());
        let plan = build_plan_with(&inv, &d, 1, &HashMap::new());
        let j = Journal::new(&w.base.join("d.jsonl"));
        run_backup(&Run { plan: &plan, batch: "B1", live: &w.live(), journal: &j, ctl: &Ctl::default(), progress: &nobprog, hook: &nohook }).unwrap();
        let n = Cell::new(0usize);
        let hook = |_: &str| -> Result<(), String> {
            n.set(n.get() + 1);
            if n.get() == crash_at + 1 { Err("zanik prądu".into()) } else { Ok(()) }
        };
        let first = exec_with(&w, &plan, &j, &Ctl::default(), &hook);
        assert!(contents(&w).is_superset(&before), "żadna treść nie zginęła po awarii w punkcie {crash_at}");
        if first.is_err() || !matches!(first, Ok(ExecOutcome::Finished { .. })) {
            let out = run_ok(&w, &plan, &j);
            assert!(matches!(out, ExecOutcome::Finished { .. }), "wznowienie po punkcie {crash_at}: {out:?}");
        }
        assert_eq!(live_set(&w), reference, "ten sam wynik po awarii w punkcie {crash_at}");
    }
}

/// Stan dociągany przyrostowo po KAŻDYM wpisie jest taki sam jak czytany od zera, a naprawa urwanego wiersza nie gubi następnego wpisu.
#[test]
fn journal_followed_step_by_step_equals_a_full_read() {
    let w = world("fol");
    let (_, plan, j) = prepared(&w);
    run_ok(&w, &plan, &j);
    let full = fs::read(&j.path).unwrap();
    let j2 = Journal::new(&w.base.join("kopia.jsonl"));
    let mut f = Follow::default();
    let mut cut = 0;
    while cut < full.len() {
        // Porcje po 997 bajtów tną wiersze w środku.
        cut = (cut + 997).min(full.len());
        fs::write(&j2.path, &full[..cut]).unwrap();
        j2.catch_up(&mut f);
    }
    assert_eq!(format!("{:?}", sorted(&f.st)), format!("{:?}", sorted(&j.state())));
    fs::write(&j2.path, [&full[..], b"{\"step\":{\"i\":2,\"st"].concat()).unwrap();
    j2.mend();
    j2.append(&Rec::Step { i: 0, st: StepState::Undone, at: 9 }).unwrap();
    j2.catch_up(&mut f);
    assert_eq!(f.st.steps[&0], StepState::Undone);
    assert_eq!(j2.state().steps[&0], StepState::Undone);
}

fn sorted(s: &JournalState) -> (Vec<String>, Vec<String>, bool, bool, Option<u32>) {
    let mut a: Vec<String> = s.steps.iter().map(|x| format!("{x:?}")).collect();
    let mut b: Vec<String> = s.backup.iter().map(|x| format!("{x:?}")).collect();
    a.sort();
    b.sort();
    (a, b, s.backup_verified, s.finished, s.plan.as_ref().map(|p| p.version as u32))
}

/// Kopia, która miała zostać, a zmieniła się po analizie: próba na sucho mówi o tym od razu, bez czytania całej zawartości.
#[test]
fn dry_run_notices_a_kept_copy_changed_since_the_analysis() {
    let w = world("wchg");
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(&w), 1);
    let clean = dry_run(&inv, &plan, &w.connected(), &w.live(), &Ctl::default(), false);
    let wit = plan.steps.iter().find_map(|s| s.wit.clone()).expect("plan ma duplikat");
    let users = plan.steps.iter().filter(|s| s.wit.as_ref() == Some(&wit)).count() as u64;
    fs::write(abs(&w.mounts[&wit.disk], &wit.rel), b"inna tresc i dlugosc").unwrap();
    let r = dry_run(&inv, &plan, &w.connected(), &w.live(), &Ctl::default(), false);
    assert_eq!(r.ok, clean.ok - users, "{:?}", r.steps);
}

#[test]
fn verification_reports_progress_and_can_be_cancelled() {
    let w = world("vprog");
    let (_, plan, j) = prepared(&w);
    run_ok(&w, &plan, &j);
    let seen = Cell::new(0);
    let v = verify_run_with(&plan, "B1", &w.live(), &j, &Ctl::default(), &|_| seen.set(seen.get() + 1));
    assert_eq!((v.ok, v.checked, seen.get()), (plan.steps.len() as u64, plan.steps.len() as u64, plan.steps.len()));
    let ctl = Ctl::default();
    ctl.set(2);
    assert_eq!(verify_run_with(&plan, "B1", &w.live(), &j, &ctl, &noprog).checked, 0);
}
