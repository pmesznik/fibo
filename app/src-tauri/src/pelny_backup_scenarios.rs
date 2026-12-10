//! Scenariusze kopii zapasowej (etap C) na sztucznych dyskach: awaria w KAŻDYM punkcie, uszkodzona kopia, dysk odłączony, brak miejsca,
//! plik zmieniony po analizie, przerwanie i wznowienie. Kopia zapasowa nie jest nigdy „drugą kopią”.

use std::cell::Cell;
use std::fs;
use std::path::PathBuf;

use crate::diskops_core::{hash_file, Ctl};
use crate::pelny_core::*;
use crate::pelny_exec::*;
use crate::pelny_scenarios::*;

fn nohook(_: &str) -> Result<(), String> {
    Ok(())
}
fn noprog(_: &BackupProgress) {}

fn plan_of(w: &World) -> (Inventory, Plan) {
    let inv = w.inventory();
    let plan = build_plan(&inv, &decisions(w), 1);
    (inv, plan)
}

fn run_with(w: &World, plan: &Plan, j: &Journal, ctl: &Ctl, hook: &dyn Fn(&str) -> Result<(), String>) -> Result<BackupOutcome, String> {
    let live = w.live();
    run_backup(&Run { plan, batch: "B1", live: &live, journal: j, ctl, progress: &noprog, hook })
}

fn leftovers(w: &World) -> Vec<PathBuf> {
    let mut v = vec![];
    for m in w.mounts.values() {
        fn rec(d: &std::path::Path, v: &mut Vec<PathBuf>) {
            for e in fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    rec(&p, v)
                } else if p.to_string_lossy().ends_with(".fibo-part") {
                    v.push(p)
                }
            }
        }
        rec(m, &mut v);
    }
    v
}

#[test]
fn backup_copies_single_copies_verifies_twice_and_changes_nothing_else() {
    let w = world("b01");
    let (inv, plan) = plan_of(&w);
    let before = w.inventory().files;
    let j = Journal::new(&w.base.join("d.jsonl"));
    let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    match out {
        BackupOutcome::Done { copied, skipped, bytes, .. } => {
            assert_eq!(copied, 3);
            assert!(skipped.is_empty());
            assert_eq!(bytes, 9000);
        }
        o => panic!("{o:?}"),
    }
    let st = j.state();
    assert!(backup_ready(&st, &plan));
    for k in &plan.backup.files {
        let dp = backup_path(&w.mounts["K"], "B1", k);
        let want = inv.by_key()[k].sha.clone().unwrap();
        assert_eq!(hash_file(&dp, &Ctl::default(), |_| {}).unwrap(), want, "{}", k.rel);
    }
    // Pliki źródłowe nietknięte; kopie zapasowe NIE liczą się jako kopie (to „special”).
    let after = w.inventory();
    let src: Vec<_> = after.files.iter().filter(|f| !is_special(&f.rel)).collect();
    assert_eq!(src.len(), before.len());
    assert!(leftovers(&w).is_empty());
    let a = analyze(&after);
    assert_eq!(a.special, 3);
    assert_eq!(a.single_files, analyze(&inv).single_files, "kopia zapasowa nie zmienia liczby jedynych egzemplarzy");
}

#[test]
fn backup_is_resumable_after_a_crash_at_every_point() {
    // Najpierw policz punkty przy bezawaryjnym przebiegu.
    let total = {
        let w = world("b02ref");
        let (_, plan) = plan_of(&w);
        let n = Cell::new(0usize);
        let j = Journal::new(&w.base.join("d.jsonl"));
        run_with(&w, &plan, &j, &Ctl::default(), &|_| {
            n.set(n.get() + 1);
            Ok(())
        })
        .unwrap();
        n.get()
    };
    assert!(total >= 10);
    for crash_at in 1..=total {
        let w = world(&format!("b02_{crash_at}"));
        let (inv, plan) = plan_of(&w);
        let j = Journal::new(&w.base.join("d.jsonl"));
        let n = Cell::new(0usize);
        let r = run_with(&w, &plan, &j, &Ctl::default(), &|p| {
            n.set(n.get() + 1);
            if n.get() == crash_at {
                Err(format!("crash:{p}"))
            } else {
                Ok(())
            }
        });
        assert!(r.is_err(), "punkt {crash_at} powinien przerwać");
        // Po awarii źródła są nietknięte i nic nie zginęło.
        assert_eq!(w.live_contents(), inv.files.iter().filter(|f| Inventory::countable(f)).map(|f| f.sha.clone().unwrap()).collect(), "punkt {crash_at}");
        // Wznowienie od miejsca przerwania.
        let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
        assert!(matches!(out, BackupOutcome::Done { .. }), "punkt {crash_at}: {out:?}");
        assert!(backup_ready(&j.state(), &plan), "punkt {crash_at}");
        for k in &plan.backup.files {
            let dp = backup_path(&w.mounts["K"], "B1", k);
            assert_eq!(hash_file(&dp, &Ctl::default(), |_| {}).unwrap(), inv.by_key()[k].sha.clone().unwrap(), "punkt {crash_at}: {}", k.rel);
        }
        assert!(leftovers(&w).is_empty(), "punkt {crash_at}: zostały pliki tymczasowe");
    }
}

#[test]
fn backup_damaged_before_the_final_check_is_redone() {
    let w = world("b03");
    let (inv, plan) = plan_of(&w);
    let j = Journal::new(&w.base.join("d.jsonl"));
    let k0 = plan.backup.files[0].clone();
    let victim = backup_path(&w.mounts["K"], "B1", &k0);
    let out = run_with(&w, &plan, &j, &Ctl::default(), &|p| {
        if p == "before_final_verify" {
            let mut d = fs::read(&victim).unwrap();
            d[10] ^= 0xFF;
            fs::write(&victim, d).unwrap();
        }
        Ok(())
    })
    .unwrap();
    assert!(matches!(out, BackupOutcome::Done { .. }), "{out:?}");
    assert_eq!(hash_file(&victim, &Ctl::default(), |_| {}).unwrap(), inv.by_key()[&k0].sha.clone().unwrap());
}

#[test]
fn backup_damaged_and_original_gone_stops_before_any_change() {
    let w = world("b04");
    let (_, plan) = plan_of(&w);
    let j = Journal::new(&w.base.join("d.jsonl"));
    let k0 = plan.backup.files[0].clone();
    let victim = backup_path(&w.mounts["K"], "B1", &k0);
    let src = abs(&w.mounts[&k0.disk], &k0.rel);
    let out = run_with(&w, &plan, &j, &Ctl::default(), &|p| {
        if p == "before_final_verify" {
            let mut d = fs::read(&victim).unwrap();
            d[10] ^= 0xFF;
            fs::write(&victim, d).unwrap();
            let mut s = fs::read(&src).unwrap();
            s[0] ^= 0xFF; // oryginał też się zmienił: nie da się odtworzyć kopii z gwarancją
            fs::write(&src, s).unwrap();
        }
        Ok(())
    })
    .unwrap();
    assert!(matches!(out, BackupOutcome::Halted(ref m) if m.contains("uszkodzona")), "{out:?}");
    assert!(!backup_ready(&j.state(), &plan), "bez sprawdzonej kopii nie wolno przejść do zmian");
}

#[test]
fn backup_waits_for_missing_disk_and_for_space_then_resumes() {
    let mut w = world("b05");
    let (_, plan) = plan_of(&w);
    let j = Journal::new(&w.base.join("d.jsonl"));
    // Dysk kopii odłączony.
    let k = w.mounts.remove("K").unwrap();
    let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    assert!(matches!(out, BackupOutcome::Halted(ref m) if m.contains("niedostępny")), "{out:?}");
    w.mounts.insert("K".into(), k);
    // Za mało miejsca.
    w.free.insert("K".into(), 100);
    let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    assert!(matches!(out, BackupOutcome::Halted(ref m) if m.contains("miejsca")), "{out:?}");
    assert!(!backup_path(&w.mounts["K"], "B1", &plan.backup.files[0]).exists());
    w.free.insert("K".into(), 1 << 40);
    let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    assert!(matches!(out, BackupOutcome::Done { .. }), "{out:?}");
}

#[test]
fn backup_replaced_source_disk_is_refused() {
    let w = world("b06");
    let (_, plan) = plan_of(&w);
    let j = Journal::new(&w.base.join("d.jsonl"));
    fs::remove_dir_all(&w.mounts["E"]).unwrap();
    fs::create_dir_all(&w.mounts["E"]).unwrap();
    w.put("E", "Stare/b.jpg", &blob(555, 3000), T0 + MONTH);
    let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    assert!(matches!(out, BackupOutcome::Halted(ref m) if m.contains("inny")), "{out:?}");
    assert!(!w.mounts["K"].join(BDIR).exists(), "nic nie skopiowano");
}

#[test]
fn backup_skips_changed_source_and_reports_it() {
    let w = world("b07");
    let (_, plan) = plan_of(&w);
    let j = Journal::new(&w.base.join("d.jsonl"));
    let k0 = plan.backup.files[0].clone();
    w.put(&k0.disk, &k0.rel, &blob(4242, 3100), T0 + 9 * MONTH);
    let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    match out {
        BackupOutcome::Done { copied, skipped, .. } => {
            assert_eq!(copied, 2);
            assert_eq!(skipped, vec![k0.clone()]);
        }
        o => panic!("{o:?}"),
    }
    assert!(backup_ready(&j.state(), &plan));
}

#[test]
fn backup_cancel_then_resume_finishes() {
    let w = world("b08");
    let (_, plan) = plan_of(&w);
    let j = Journal::new(&w.base.join("d.jsonl"));
    let ctl = Ctl::default();
    ctl.set(2);
    let out = run_with(&w, &plan, &j, &ctl, &nohook).unwrap();
    assert_eq!(out, BackupOutcome::Cancelled);
    ctl.set(0);
    let out = run_with(&w, &plan, &j, &ctl, &nohook).unwrap();
    assert!(matches!(out, BackupOutcome::Done { .. }), "{out:?}");
}

#[test]
fn index_only_mode_copies_nothing() {
    let w = world("b09");
    let inv = w.inventory();
    let mut d = decisions(&w);
    d.backup_mode = BackupMode::Index;
    d.target_disk = None;
    let plan = build_plan(&inv, &d, 1);
    let j = Journal::new(&w.base.join("d.jsonl"));
    let out = run_with(&w, &plan, &j, &Ctl::default(), &nohook).unwrap();
    assert!(matches!(out, BackupOutcome::Done { copied: 0, .. }));
    assert!(!w.mounts["K"].join(BDIR).exists());
}
