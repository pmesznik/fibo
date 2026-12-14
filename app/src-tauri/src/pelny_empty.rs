//! Pełny porządek: sprzątanie PUSTYCH folderów po przeniesieniach (bez Tauri, testowalne na sztucznych dyskach).
//!
//! Zasady: kandydatem jest folder, z którego plan zabrał plik, albo jego folder nadrzędny (aż do korzenia dysku, którego nie ruszamy).
//! Usuwamy tylko foldery NAPRAWDĘ puste: bez żadnego pliku, także ukrytego i systemowego, bez dowiązań, tylko z pustymi podfolderami,
//! i sprawdzamy to jeszcze raz tuż przed usunięciem. Foldery chronione (np. z decyzją „zachowaj” albo „wyklucz”), kwarantanna, kopia zapasowa i kosz systemu nie są ruszane.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::pelny_core::*;

/// Czy w folderze nie ma NIC poza pustymi podfolderami. Błąd odczytu albo dowiązanie liczy się jak „nie jest pusty”.
pub fn fully_empty(p: &Path) -> bool {
    let Ok(rd) = fs::read_dir(p) else { return false };
    for e in rd {
        let Ok(e) = e else { return false };
        let Ok(md) = fs::symlink_metadata(e.path()) else { return false };
        if md.file_type().is_symlink() || !md.is_dir() || !fully_empty(&e.path()) {
            return false;
        }
    }
    true
}

fn ancestors_of(dir: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = dir.to_string();
    while !cur.is_empty() {
        out.push(cur.clone());
        cur = match cur.rfind('/') {
            Some(i) => cur[..i].to_string(),
            None => String::new(),
        };
    }
    out
}

/// Największe puste foldery (bez ich pustych podfolderów osobno), które plan opróżnił. `protect`: foldery, których nie wolno usunąć.
pub fn empty_dirs(plan: &Plan, live: &dyn Live, protect: &HashSet<Key>) -> Vec<Key> {
    let mut cand: HashSet<Key> = HashSet::new();
    for s in &plan.steps {
        for a in ancestors_of(&s.src.dir()) {
            cand.insert(Key::new(&s.src.disk, &a));
        }
    }
    let ok = |k: &Key| -> bool {
        if is_special(&k.rel) || protect.contains(k) {
            return false;
        }
        // Folder z chronionym podfolderem nie może zniknąć razem z nim.
        if protect.iter().any(|p| p.disk == k.disk && (p.rel == k.rel || p.rel.starts_with(&format!("{}/", k.rel)))) {
            return false;
        }
        match live.mount(&k.disk) {
            Some(m) => abs(&m, &k.rel).is_dir() && fully_empty(&abs(&m, &k.rel)),
            None => false,
        }
    };
    let empties: HashSet<Key> = cand.iter().filter(|k| ok(k)).cloned().collect();
    let mut out: Vec<Key> = empties
        .iter()
        .filter(|k| {
            let parent = Key::new(&k.disk, k.rel.rsplit_once('/').map_or("", |x| x.0));
            parent.rel.is_empty() || !empties.contains(&parent)
        })
        .cloned()
        .collect();
    out.sort();
    out
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SweepReport {
    pub removed: u64,
    pub skipped: Vec<String>,
}

/// Usuń wskazane puste foldery przez `remover` (Kosz systemu albo zwykłe usunięcie pustego folderu). Przed każdym usunięciem sprawdza pustość jeszcze raz.
pub fn remove_empty(dirs: &[Key], live: &dyn Live, remover: &dyn Fn(&Path) -> Result<(), String>) -> SweepReport {
    let mut r = SweepReport::default();
    for k in dirs {
        let Some(m) = live.mount(&k.disk) else {
            r.skipped.push(format!("{}: dysk niepodłączony", k.rel));
            continue;
        };
        let p = abs(&m, &k.rel);
        if k.rel.is_empty() || is_special(&k.rel) {
            continue;
        }
        if !p.is_dir() {
            continue;
        }
        if !fully_empty(&p) {
            r.skipped.push(format!("{}: nie jest już pusty", k.rel));
            continue;
        }
        match remover(&p) {
            Ok(()) => r.removed += 1,
            Err(e) => r.skipped.push(format!("{}: {e}", k.rel)),
        }
    }
    r
}

/// Zwykłe usunięcie pustego drzewa folderów od środka (bez niczego do utraty): użyte, gdy Kosz systemu odmawia (np. dysk sieciowy).
pub fn remove_empty_tree(p: &Path) -> Result<(), String> {
    if !fully_empty(p) {
        return Err("nie jest pusty".into());
    }
    fn rec(p: &Path) -> std::io::Result<()> {
        for e in fs::read_dir(p)?.flatten() {
            rec(&e.path())?;
        }
        fs::remove_dir(p)
    }
    rec(p).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diskops_core::Ctl;
    use crate::pelny_exec::*;
    use crate::pelny_scenarios::*;
    use std::collections::HashMap;

    fn executed(tag: &str) -> (World, Plan) {
        let w = world(tag);
        // Zagnieżdżone foldery źródłowe: po przeniesieniu mają zostać puste, jeden dostaje plik „obcy”.
        w.put("C", "Telefon/DCIM/2019/lato/x.jpg", &blob(41, 3000), T0 + 5 * MONTH);
        w.put("C", "Telefon/DCIM/2019/zima/y.jpg", &blob(42, 3000), T0 + 6 * MONTH);
        w.put("C", "Telefon/DCIM/2019/zima/zostaje.dat", &[7u8; 777], T0); // zaślepka z chmury: plan jej nie rusza
        let inv = w.inventory();
        let mut d = decisions(&w);
        d.dirs.insert(dir_key("C", "Telefon/DCIM/2019/lato"), DirDecision { role: Role::Collect, name: None });
        d.dirs.insert(dir_key("C", "Telefon/DCIM/2019/zima"), DirDecision { role: Role::Collect, name: None });
        let plan = build_plan(&inv, &d, 1);
        let j = Journal::new(&w.base.join("e.jsonl"));
        let live = w.live();
        let b = run_backup(&Run { plan: &plan, batch: "B1", live: &live, journal: &j, ctl: &Ctl::default(), progress: &|_| {}, hook: &|_| Ok(()) }).unwrap();
        assert!(matches!(b, BackupOutcome::Done { .. }), "{b:?}");
        let none = HashMap::new();
        let out = run_execute(&Exec { plan: &plan, batch: "B1", live: &live, journal: &j, ctl: &Ctl::default(), progress: &|_| {}, hook: &|_| Ok(()), batch_size: 50, excluded: &none, moved: &|_, _| {} }).unwrap();
        assert!(matches!(out, ExecOutcome::Finished { .. }), "{out:?}");
        (w, plan)
    }

    fn rels(v: &[Key]) -> Vec<String> {
        v.iter().map(|k| format!("{}:{}", k.disk, k.rel)).collect()
    }

    #[test]
    fn only_really_empty_dirs_are_listed_and_removed() {
        let (w, plan) = executed("empty1");
        let live = w.live();
        let list = empty_dirs(&plan, &live, &HashSet::new());
        let r = rels(&list);
        // lato jest puste, a zima ma plik, którego plan nie rusza: nie jest puste, więc 2019 i DCIM też zostają.
        assert!(r.contains(&"C:Telefon/DCIM/2019/lato".to_string()), "{r:?}");
        assert!(!r.iter().any(|x| x.contains("zima") || x == "C:Telefon/DCIM/2019" || x == "C:Telefon/DCIM" || x == "C:Telefon"), "{r:?}");
        assert!(!r.iter().any(|x| x.contains(QDIR) || x.contains(BDIR)));
        let rep = remove_empty(&list, &live, &|p| remove_empty_tree(p));
        assert_eq!(rep.skipped, Vec::<String>::new());
        assert!(!abs(&w.mounts["C"], "Telefon/DCIM/2019/lato").exists());
        assert!(abs(&w.mounts["C"], "Telefon/DCIM/2019/zima/zostaje.dat").exists(), "plik spoza planu zostaje");
        assert!(abs(&w.mounts["C"], "Telefon/DCIM/2019").is_dir());
    }

    #[test]
    fn nested_empty_tree_is_one_maximal_dir_and_protected_dirs_stay() {
        let (w, plan) = executed("empty2");
        let live = w.live();
        // Po usunięciu zostaje.dat całe drzewo 2019 jest puste: lista ma jeden największy folder, nie osobne.
        fs::remove_file(abs(&w.mounts["C"], "Telefon/DCIM/2019/zima/zostaje.dat")).unwrap();
        let list = empty_dirs(&plan, &live, &HashSet::new());
        let r = rels(&list);
        assert!(r.contains(&"C:Telefon".to_string()) || r.contains(&"C:Telefon/DCIM".to_string()), "{r:?}");
        assert!(!r.iter().any(|x| x.contains("2019")), "podfoldery nie są osobno: {r:?}");
        // Chroniony folder wewnątrz: nadrzędny nie znika razem z nim.
        let mut prot = HashSet::new();
        prot.insert(Key::new("C", "Telefon/DCIM/2019/zima"));
        let r2 = rels(&empty_dirs(&plan, &live, &prot));
        assert!(!r2.iter().any(|x| x == "C:Telefon" || x == "C:Telefon/DCIM" || x == "C:Telefon/DCIM/2019" || x.contains("zima")), "{r2:?}");
        assert!(r2.contains(&"C:Telefon/DCIM/2019/lato".to_string()));
        // Korzeń dysku nigdy.
        assert!(!r.iter().any(|x| x == "C:"));
    }

    #[test]
    fn a_file_that_appears_before_removal_stops_it() {
        let (w, plan) = executed("empty3");
        let live = w.live();
        let list = empty_dirs(&plan, &live, &HashSet::new());
        assert!(!list.is_empty());
        let target = abs(&w.mounts["C"], &list[0].rel);
        fs::write(target.join("nowy.jpg"), b"x").unwrap();
        let rep = remove_empty(&list, &live, &|p| remove_empty_tree(p));
        assert!(rep.skipped.iter().any(|s| s.contains("nie jest już pusty")), "{rep:?}");
        assert!(target.join("nowy.jpg").exists());
    }
}
