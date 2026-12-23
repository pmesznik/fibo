//! Pełny porządek: rdzeń bezpieczeństwa (bez Tauri, testowalny w zwykłym crate). Na tym etapie NICZEGO nie zmienia na dyskach:
//! buduje plan, sprawdza go jako całość i robi próbę na sucho (tylko odczyt).
//!
//! Zasady (z modelu symulacji: 19 scenariuszy i przebiegi losowe z awariami):
//! 1. Plan sprawdzamy jako CAŁOŚĆ, w stanie po wykonaniu wszystkich kroków: każda treść (SHA-256), która była żywa, ma być żywa także po planie.
//!    Świadek kopii nie może sam być w planie do usunięcia, a odwołanie świadka musi istnieć w chwili kroku (kolejność: najpierw przenosiny, potem kwarantanna duplikatów).
//! 2. Kopią jest wyłącznie plik o tym samym pełnym SHA-256 na PODŁĄCZONYM dysku. Nie są kopią: kwarantanna, folder kopii zapasowej, kosz,
//!    zaślepka „tylko w chmurze”, plik bez pełnego SHA-256 (czeka na potwierdzenie), dowiązanie twarde do tego samego pliku, kopia na dysku odłączonym.
//! 3. Dysk poznajemy po numerze I po próbce plików (ścieżka, rozmiar, SHA-256), przy czym próbka składa się tylko z plików, których plan nie rusza
//!    (własne zmiany nie mogą unieważnić tożsamości).
//! 4. Nazwy porównujemy bez względu na wielkość liter (Windows), nigdy nic nie nadpisujemy.
//! 5. Domyślna kopia zapasowa: pełna kopia JEDYNYCH egzemplarzy, które plan przeniesie (na inny dysk, z weryfikacją SHA-256).
//!    Tryb „tylko spis” jest dozwolony wyłącznie, gdy wszystkie przenosiny zostają w obrębie jednego dysku.
//! 6. Dziennik (JSON w linii): zamiar → zrobione, odporny na urwany ostatni wiersz; przy wznowieniu stan z dziennika uzgadniamy z tym, co naprawdę jest na dysku.
//!    Plan jest wersjonowany, a zmiana planu w trakcie jest możliwa tylko w pauzie i nie może ruszyć kroków już wykonanych.

#![allow(dead_code)] // dziennik, uzgadnianie i zmiana planu w trakcie czekają na wykonawcę (następny etap)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diskops_core::{hash_file, Ctl};
use crate::geo_core::civil_from_days;

pub const QDIR: &str = "_FIBO_do_usuniecia";
pub const BDIR: &str = "_FIBO_kopia";
/// Zapas miejsca przy kopiowaniu (5%).
pub const SPACE_MARGIN: f64 = 1.05;

/* ===== Spis ===== */

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub disk: String,
    pub rel: String,
}

impl Key {
    pub fn new(disk: &str, rel: &str) -> Key {
        Key { disk: disk.into(), rel: rel.into() }
    }
    /// Folder, w którym leży plik („” dla korzenia dysku).
    pub fn dir(&self) -> String {
        match self.rel.rfind('/') {
            Some(i) => self.rel[..i].to_string(),
            None => String::new(),
        }
    }
    pub fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or(&self.rel)
    }
}

/// Plik ze spisu (Księga dysków). `sha: None` = tylko tani odcisk, czeka na potwierdzenie (nie jest kopią).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileRec {
    pub disk: String,
    pub rel: String,
    pub size: u64,
    pub mtime: i64,
    pub sha: Option<String>,
    pub cloud: bool,
}

impl FileRec {
    pub fn key(&self) -> Key {
        Key::new(&self.disk, &self.rel)
    }
}

/// Czy ścieżka leży w miejscu, które NIE liczy się jako kopia i którego plan nie rusza.
pub fn is_special(rel: &str) -> bool {
    rel.split('/').any(|c| c == QDIR || c == BDIR || c.eq_ignore_ascii_case("$RECYCLE.BIN") || c.eq_ignore_ascii_case("System Volume Information"))
}

fn ci(s: &str) -> String {
    s.to_lowercase()
}

#[derive(Clone, Debug, Default)]
pub struct Inventory {
    pub files: Vec<FileRec>,
}

impl Inventory {
    pub fn new(files: Vec<FileRec>) -> Inventory {
        Inventory { files }
    }
    /// Plik, który może być kopią albo świadkiem: pełny SHA-256, nie zaślepka z chmury, nie kwarantanna/kopia/kosz.
    pub fn countable(f: &FileRec) -> bool {
        f.sha.is_some() && !f.cloud && !is_special(&f.rel)
    }
    pub fn by_key(&self) -> HashMap<Key, &FileRec> {
        self.files.iter().map(|f| (f.key(), f)).collect()
    }
    /// Grupy o tej samej treści (tylko policzalne pliki).
    pub fn groups(&self) -> BTreeMap<String, Vec<&FileRec>> {
        let mut m: BTreeMap<String, Vec<&FileRec>> = BTreeMap::new();
        for f in self.files.iter().filter(|f| Self::countable(f)) {
            m.entry(f.sha.clone().unwrap()).or_default().push(f);
        }
        for v in m.values_mut() {
            v.sort_by(|a, b| a.key().cmp(&b.key()));
        }
        m
    }
    pub fn disks(&self) -> Vec<String> {
        let mut s: Vec<String> = self.files.iter().map(|f| f.disk.clone()).collect::<HashSet<_>>().into_iter().collect();
        s.sort();
        s
    }
}

/* ===== Analiza (etap 2) ===== */

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirStat {
    pub disk: String,
    pub dir: String,
    pub files: u64,
    pub bytes: u64,
    /// Pliki z tą samą treścią co inny policzalny plik (gdziekolwiek).
    pub with_copy: u64,
    /// Jedyne egzemplarze (nie mają kopii).
    pub unique: u64,
    pub unchecked: u64,
    pub cloud: u64,
    /// Propozycja roli z nazwy folderu: good, collect albo pusty tekst.
    pub hint: String,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    pub disks: u64,
    pub files: u64,
    pub bytes: u64,
    /// Ile różnych treści ma więcej niż jeden egzemplarz i ile plików jest „nadmiarowych”.
    pub dup_groups: u64,
    pub dup_extra_files: u64,
    pub dup_extra_bytes: u64,
    pub single_files: u64,
    pub single_bytes: u64,
    /// Bez pełnego SHA-256 (nie ruszamy ich) i zaślepki z chmury (nie ruszamy ich).
    pub unchecked: u64,
    pub cloud: u64,
    pub special: u64,
    pub dirs: u64,
    #[serde(skip)]
    pub dir_stats: Vec<DirStat>,
}

/// Podpowiedź z nazwy folderu: typowe zrzuty z telefonu/aparatu to kandydaci do zebrania, foldery z rokiem lub miejscem w nazwie zwykle są już uporządkowane.
pub fn hint_for(dir: &str) -> &'static str {
    let name = dir.rsplit('/').next().unwrap_or(dir).to_lowercase();
    const BULK: [&str; 10] = ["dcim", "camera", "100apple", "pobrane", "download", "whatsapp", "telefon", "screenshots", "nowy folder", "new folder"];
    if BULK.iter().any(|b| name.contains(b)) || name.starts_with("img_") {
        return "collect";
    }
    let has_year = name.as_bytes().windows(4).any(|w| w.iter().all(|c| c.is_ascii_digit()) && (w[0] == b'1' || w[0] == b'2'));
    let words = name.split(|c: char| !c.is_alphabetic()).filter(|w| w.chars().count() >= 3).count();
    if has_year && words >= 1 {
        return "good";
    }
    ""
}

pub fn analyze(inv: &Inventory) -> Analysis {
    let groups = inv.groups();
    let multi: HashSet<&str> = groups.iter().filter(|(_, v)| v.len() > 1).map(|(k, _)| k.as_str()).collect();
    let mut a = Analysis { disks: inv.disks().len() as u64, ..Default::default() };
    let mut dirs: BTreeMap<(String, String), DirStat> = BTreeMap::new();
    for f in &inv.files {
        if is_special(&f.rel) {
            a.special += 1;
            continue;
        }
        a.files += 1;
        a.bytes += f.size;
        let k = f.key();
        let d = dirs.entry((k.disk.clone(), k.dir())).or_insert_with(|| DirStat { disk: k.disk.clone(), dir: k.dir(), hint: hint_for(&k.dir()).into(), ..Default::default() });
        d.files += 1;
        d.bytes += f.size;
        if f.cloud {
            a.cloud += 1;
            d.cloud += 1;
        } else if let Some(h) = &f.sha {
            if multi.contains(h.as_str()) {
                d.with_copy += 1;
            } else {
                d.unique += 1;
                a.single_files += 1;
                a.single_bytes += f.size;
            }
        } else {
            a.unchecked += 1;
            d.unchecked += 1;
        }
    }
    for v in groups.values().filter(|v| v.len() > 1) {
        a.dup_groups += 1;
        a.dup_extra_files += v.len() as u64 - 1;
        a.dup_extra_bytes += v[0].size * (v.len() as u64 - 1);
    }
    a.dirs = dirs.len() as u64;
    a.dir_stats = dirs.into_values().collect();
    a
}

/* ===== Gdzie są kopie (podgląd folderu) ===== */

/// Inny folder, w którym leżą kopie plików z oglądanego folderu.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CopyPlace {
    pub disk: String,
    pub dir: String,
    /// Ile plików z oglądanego folderu ma kopię właśnie tu.
    pub files: u64,
    pub bytes: u64,
    /// Wg planu: pliki z oglądanego folderu, które pójdą do kwarantanny (kopia zostaje tu).
    pub quarantine_here: u64,
    /// Wg planu: pliki z tamtego folderu, które pójdą do kwarantanny (kopia zostaje w oglądanym folderze).
    pub quarantine_there: u64,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CopySample {
    pub name: String,
    pub size: u64,
    /// Pełne miejsca kopii: (dysk, ścieżka).
    pub others: Vec<(String, String)>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirCopies {
    pub files_with_copy: u64,
    pub places: Vec<CopyPlace>,
    pub samples: Vec<CopySample>,
    pub plan_known: bool,
}

/// Gdzie leżą kopie plików z folderu: foldery z liczbą plików i bajtów (największe najpierw), próbka plików z pełnymi ścieżkami kopii i, gdy jest plan, co z tego pójdzie do kwarantanny.
pub fn dir_copies(inv: &Inventory, plan: Option<&Plan>, disk: &str, dir: &str, max_places: usize, max_samples: usize) -> DirCopies {
    let groups = inv.groups();
    let mut out = DirCopies { plan_known: plan.is_some(), ..Default::default() };
    let mut places: BTreeMap<(String, String), CopyPlace> = BTreeMap::new();
    let mut here: Vec<&FileRec> = inv.files.iter().filter(|f| f.disk == disk && f.key().dir() == dir && Inventory::countable(f)).collect();
    here.sort_by(|a, b| a.rel.cmp(&b.rel));
    let quarantined: HashMap<Key, Option<Key>> = plan.map(|p| p.steps.iter().filter(|s| s.kind == StepKind::Dup).map(|s| (s.src.clone(), s.wit.clone())).collect()).unwrap_or_default();
    for f in here {
        let g = &groups[f.sha.as_ref().unwrap()];
        if g.len() < 2 {
            continue;
        }
        out.files_with_copy += 1;
        let others: Vec<&&FileRec> = g.iter().filter(|o| o.key() != f.key()).collect();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for o in &others {
            let k = (o.disk.clone(), o.key().dir());
            if seen.insert(k.clone()) {
                let e = places.entry(k.clone()).or_insert_with(|| CopyPlace { disk: k.0.clone(), dir: k.1.clone(), ..Default::default() });
                e.files += 1;
                e.bytes += f.size;
                if quarantined.contains_key(&f.key()) {
                    e.quarantine_here += 1;
                }
            }
            if quarantined.contains_key(&o.key()) {
                places.get_mut(&(o.disk.clone(), o.key().dir())).map(|e| e.quarantine_there += 1);
            }
        }
        if out.samples.len() < max_samples {
            out.samples.push(CopySample { name: f.key().name().to_string(), size: f.size, others: others.iter().map(|o| (o.disk.clone(), o.rel.clone())).collect() });
        }
    }
    let mut v: Vec<CopyPlace> = places.into_values().collect();
    v.sort_by(|a, b| b.files.cmp(&a.files).then(a.disk.cmp(&b.disk)).then(a.dir.cmp(&b.dir)));
    v.truncate(max_places);
    out.places = v;
    out
}

/* ===== Decyzje (etap 3) ===== */

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Folder nie ma decyzji: nie jest zbierany, ale duplikaty w nim mogą trafić do kwarantanny.
    #[default]
    Neutral,
    /// Najlepsze miejsce: egzemplarz z tego folderu zostaje, duplikaty gdzie indziej są usuwane do kwarantanny.
    Good,
    /// Folder zbiorczy: jedyne egzemplarze są przenoszone do uporządkowanych folderów docelowych.
    Collect,
    /// Poza planem: nic w tym folderze nie jest ruszane (nadal liczy się jako kopia).
    Exclude,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DirDecision {
    pub role: Role,
    /// Własna nazwa folderu docelowego (tylko Collect); domyślnie rok-miesiąc zdjęcia.
    pub name: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum BackupMode {
    /// Domyślnie: pełna kopia jedynych egzemplarzy, które plan przeniesie, na wskazany dysk (SHA-256).
    Full,
    /// Tylko spis: wolno wyłącznie, gdy wszystkie przenosiny zostają w obrębie jednego dysku.
    Index,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Decisions {
    /// Klucz: „dysk|folder”.
    pub dirs: BTreeMap<String, DirDecision>,
    /// Dysk, na który zbieramy pliki z folderów zbiorczych (None: zostają na swoim dysku).
    pub target_disk: Option<String>,
    pub dest_root: String,
    pub dedupe: bool,
    pub backup_mode: BackupMode,
    pub backup_disk: Option<String>,
    /// Zdjęcia zbierane do uporządkowanych trafiają do folderów wyjazdów (miejsce z GPS + data), a nie do folderów miesięcy.
    #[serde(default)]
    pub trips: bool,
    /// Pliki, których krok planu użytkownik odznaczył („dysk|ścieżka”): zostają dokładnie tam, gdzie są (nie są przenoszone ani odkładane do kwarantanny).
    #[serde(default)]
    pub skip: std::collections::BTreeSet<String>,
    /// Własne nazwy proponowanych folderów (wyjazdów, wydarzeń, lat): klucz to nazwa zaproponowana przez program. Dwa foldery o tej samej własnej nazwie są SCALONE w jeden.
    #[serde(default)]
    pub folder_names: std::collections::BTreeMap<String, String>,
}

impl Default for Decisions {
    fn default() -> Self {
        Decisions { dirs: BTreeMap::new(), target_disk: None, dest_root: "Porzadek".into(), dedupe: true, backup_mode: BackupMode::Full, backup_disk: None, trips: false, skip: Default::default(), folder_names: Default::default() }
    }
}

pub fn dir_key(disk: &str, dir: &str) -> String {
    format!("{disk}|{dir}")
}

impl Decisions {
    pub fn skipped(&self, k: &Key) -> bool {
        self.skip.contains(&format!("{}|{}", k.disk, k.rel))
    }
    pub fn role(&self, k: &Key) -> Role {
        self.dirs.get(&dir_key(&k.disk, &k.dir())).map(|d| d.role).unwrap_or_default()
    }
    pub fn name_of(&self, k: &Key) -> Option<&str> {
        self.dirs.get(&dir_key(&k.disk, &k.dir())).and_then(|d| d.name.as_deref()).filter(|n| !n.trim().is_empty())
    }
}

/// Nazwa folderu docelowego nie może wyjść poza folder ani zawierać znaków zabronionych w Windows.
pub fn clean_name(s: &str) -> String {
    let t: String = s.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32 { '_' } else { c }).collect();
    let t = t.trim().trim_end_matches('.').trim().to_string();
    if t.is_empty() || t == ".." {
        return "Bez nazwy".into();
    }
    // Windows nie pozwala utworzyć folderu o nazwie zastrzeżonej (CON, NUL, COM1 …, także z rozszerzeniem): krok planu kończyłby się błędem.
    let stem = t.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0');
    if reserved {
        format!("_{t}")
    } else {
        t
    }
}

fn year_of(mtime: i64) -> String {
    let (y, _, _) = civil_from_days(mtime.div_euclid(86400));
    format!("{y:04}")
}

fn month_of(mtime: i64) -> String {
    let (y, m, _) = civil_from_days(mtime.div_euclid(86400));
    format!("{y:04}-{m:02}")
}

/* ===== Plan ===== */

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StepKind {
    /// Przeniesienie jedynego egzemplarza do uporządkowanego miejsca.
    Move,
    /// Duplikat do kwarantanny (nie do skasowania); zostaje świadek.
    Dup,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pre {
    pub size: u64,
    pub mtime: i64,
    pub sha: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub i: usize,
    pub kind: StepKind,
    pub src: Key,
    pub dst: Option<Key>,
    /// Kopia, która zostaje (tylko Dup): jej ścieżka PO wykonaniu przenosin.
    pub wit: Option<Key>,
    pub pre: Pre,
    /// Plik towarzyszący (XMP, AAE, THM…): jedzie za zdjęciem o tej ścieżce i trafia obok niego. Pomijany, gdy zdjęcie nie zostało przeniesione.
    #[serde(default)]
    pub rider_of: Option<Key>,
}

/// Tożsamość dysku zapisana w planie.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiskIdent {
    pub id: String,
    /// Stała próbka: pliki, których plan nie rusza (ważna także w trakcie i po wykonaniu).
    pub sample: Vec<(String, u64, String)>,
    /// Próbka z plików, które plan rusza: ważna tylko PRZED startem (próba na sucho, start), bo wykonanie je zmienia.
    /// Dzięki niej dysk, na którym plan rusza wszystko, też da się rozpoznać.
    #[serde(default)]
    pub first: Vec<(String, u64, String)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupPlan {
    pub mode: BackupMode,
    pub disk: Option<String>,
    /// Jedyne egzemplarze, które plan przenosi (każdy dostaje kopię zapasową przed ruszeniem).
    pub files: Vec<Key>,
    pub bytes: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// Rośnie z każdą zmianą planu; dziennik zapisuje, która wersja jest wykonywana.
    pub version: u32,
    pub steps: Vec<Step>,
    pub notes: Vec<String>,
    pub idents: Vec<DiskIdent>,
    pub backup: BackupPlan,
}

impl Plan {
    pub fn moves(&self) -> usize {
        self.steps.iter().filter(|s| s.kind == StepKind::Move).count()
    }
    pub fn dups(&self) -> usize {
        self.steps.iter().filter(|s| s.kind == StepKind::Dup).count()
    }
    /// Cel przenosin → pozycja kroku na liście (przy powtórzeniu pierwszy).
    pub fn moves_by_dst(&self) -> HashMap<Key, usize> {
        let mut m = HashMap::with_capacity(self.steps.len());
        for (n, s) in self.steps.iter().enumerate().filter(|(_, s)| s.kind == StepKind::Move) {
            if let Some(d) = &s.dst {
                m.entry(d.clone()).or_insert(n);
            }
        }
        m
    }
    pub fn touched(&self) -> HashSet<Key> {
        self.steps.iter().flat_map(|s| [Some(s.src.clone()), s.dst.clone()]).flatten().collect()
    }
}

/// Próbka tożsamości dysku: do 6 plików, których plan nie rusza (ani jako źródła, ani jako celu, ani jako świadka).
pub fn sample_for(inv: &Inventory, disk: &str, touched: &HashSet<Key>) -> Vec<(String, u64, String)> {
    let mut v: Vec<&FileRec> = inv.files.iter().filter(|f| f.disk == disk && Inventory::countable(f) && !touched.contains(&f.key())).collect();
    v.sort_by(|a, b| a.rel.cmp(&b.rel));
    v.into_iter().take(6).map(|f| (f.rel.clone(), f.size, f.sha.clone().unwrap())).collect()
}

fn fix_idents(inv: &Inventory, plan: &mut Plan) {
    let mut touched = plan.touched();
    touched.extend(plan.steps.iter().filter_map(|s| s.wit.clone()));
    let mut disks: Vec<String> = plan.steps.iter().flat_map(|s| [Some(s.src.disk.clone()), s.dst.as_ref().map(|d| d.disk.clone()), s.wit.as_ref().map(|d| d.disk.clone())]).flatten().collect::<HashSet<_>>().into_iter().collect();
    if let Some(d) = &plan.backup.disk {
        if !plan.backup.files.is_empty() && !disks.contains(d) {
            disks.push(d.clone());
        }
    }
    disks.sort();
    plan.idents = disks
        .into_iter()
        .map(|d| {
            let sample = sample_for(inv, &d, &touched);
            let first = sample_for(inv, &d, &HashSet::new()).into_iter().filter(|x| !sample.contains(x)).collect();
            DiskIdent { sample, first, id: d }
        })
        .collect();
}

/// Buduje plan: najpierw przenosiny zachowywanych egzemplarzy, potem kwarantanna duplikatów (każdy z dowodem: kopia w miejscu, które zostaje).
/// Ścieżka względna: folder + nazwa (folder może być pusty = korzeń dysku).
pub fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// Nowa nazwa pliku towarzyszącego po zmianie nazwy zdjęcia: „IMG_1.jpg.xmp” → „<nowa>.jpg.xmp”, „IMG_1.xmp” → „<nowy rdzeń>.xmp”.
pub fn side_name(sc: &str, from: &str, to: &str) -> Option<String> {
    let (scl, froml) = (sc.to_lowercase(), from.to_lowercase());
    if scl.len() == sc.len() && froml.len() == from.len() && scl.starts_with(&froml) && sc.is_char_boundary(from.len()) {
        return Some(format!("{to}{}", &sc[from.len()..]));
    }
    let stem = |n: &str| n.rsplit_once('.').map_or(n.to_string(), |x| x.0.to_string());
    let (fs_, ts_) = (stem(from), stem(to));
    if scl.len() == sc.len() && scl.starts_with(&fs_.to_lowercase()) && sc.is_char_boundary(fs_.len()) {
        return Some(format!("{ts_}{}", &sc[fs_.len()..]));
    }
    None
}

fn is_side_ext(name: &str) -> bool {
    name.to_lowercase().ends_with(".fibo.json") || name.rsplit_once('.').map_or(false, |(_, e)| crate::geo_core::SIDECAR_EXT.contains(&e.to_lowercase().as_str()))
}

/// Podfolder FIBO z kopią oryginału sprzed edycji („Przywróć oryginał”): jedzie ze zdjęciem.
pub const ORIGINALS: &str = ".originals";

/// Dokąd jedzie plik towarzyszący, gdy jego zdjęcie jedzie z `owner_src` do `owner_dst`: obok zdjęcia (nazwa pochodna) albo do jego podfolderu .originals.
pub fn rider_dst(rider: &Key, owner_src: &Key, owner_dst: &Key) -> Option<Key> {
    if rider.disk != owner_src.disk {
        return None;
    }
    if rider.dir() == owner_src.dir() {
        let n = side_name(rider.name(), owner_src.name(), owner_dst.name())?;
        Some(Key::new(&owner_dst.disk, &join_rel(&owner_dst.dir(), &n)))
    } else if rider.dir() == join_rel(&owner_src.dir(), ORIGINALS) && rider.name().eq_ignore_ascii_case(owner_src.name()) {
        Some(Key::new(&owner_dst.disk, &join_rel(&join_rel(&owner_dst.dir(), ORIGINALS), owner_dst.name())))
    } else {
        None
    }
}

/// Pliki towarzyszące → zdjęcie, do którego należą (ten sam folder, ta sama nazwa albo rdzeń nazwy). Plik, który pasuje do kilku zdjęć naraz
/// (IMG_1.jpg i IMG_1.cr2 dzielą IMG_1.xmp), nie jedzie za żadnym: zostaje na miejscu.
pub fn riders_of(inv: &Inventory) -> HashMap<Key, Key> {
    // Folder → nazwa (małe litery) → pliki, oraz folder → nazwa zdjęcia, do którego pasuje plik towarzyszący → pliki towarzyszące.
    type ByName<'a> = HashMap<String, Vec<&'a FileRec>>;
    let mut names: HashMap<(String, String), ByName> = HashMap::new();
    let mut sides: HashMap<(String, String), ByName> = HashMap::new();
    let stem = |n: &str| n.rsplit_once('.').map_or(n, |x| x.0).to_string();
    for f in inv.files.iter().filter(|f| Inventory::countable(f)) {
        let k = f.key();
        let (d, name) = ((f.disk.clone(), k.dir().to_lowercase()), k.name().to_lowercase());
        if is_side_ext(&name) {
            let base = name.strip_suffix(".fibo.json").map_or_else(|| stem(&name), String::from);
            sides.entry(d.clone()).or_default().entry(base).or_default().push(f);
        }
        names.entry(d).or_default().entry(name).or_default().push(f);
    }
    let mut claim: HashMap<Key, Vec<Key>> = HashMap::new();
    for (d, files) in &names {
        let side = sides.get(d);
        // Kopia oryginału sprzed edycji w podfolderze .originals.
        let originals = names.get(&(d.0.clone(), join_rel(&d.1, ORIGINALS)));
        for (name, fs_) in files.iter().filter(|(n, _)| !is_side_ext(n)) {
            let st = stem(name);
            let by_stem = side.and_then(|m| m.get(&st)).into_iter().flatten();
            let by_name = side.filter(|_| st != *name).and_then(|m| m.get(name)).into_iter().flatten();
            let orig = originals.and_then(|m| m.get(name)).into_iter().flatten();
            for r in by_stem.chain(by_name).chain(orig) {
                claim.entry(r.key()).or_default().extend(fs_.iter().map(|f| f.key()));
            }
        }
    }
    claim.into_iter().filter(|(_, v)| v.len() == 1).map(|(k, v)| (k, v.into_iter().next().unwrap())).collect()
}

/// Podpowiedź po ZAWARTOŚCI: foldery, które zakładka Katalogi zdjęć uznaje za zbiorcze (zdjęcia z wielu miejsc i długiego okresu, bez względu na nazwę),
/// dostają „collect”. Dobre foldery i niejasne zostawiamy bez podpowiedzi (decyzja należy do użytkownika). Klucz: (dysk, folder).
pub fn content_hints(metas: &[crate::geo_core::Meta], names: &crate::geo_core::Names, to_dir: &dyn Fn(&str) -> Option<(String, String)>) -> HashMap<(String, String), &'static str> {
    let mut out = HashMap::new();
    for d in crate::geo_core::classify_dirs(metas, names) {
        if d.kind == crate::geo_core::DirKind::Bulk {
            if let Some(k) = to_dir(&d.path) {
                out.insert(k, "collect");
            }
        }
    }
    out
}

/// Próbka plików folderu do oceny zawartości: równomiernie rozłożone, nie więcej niż `max` (EXIF czytamy tylko z próbki).
pub fn sample_even<T: Clone>(items: &[T], max: usize) -> Vec<T> {
    if items.len() <= max || max == 0 {
        return items.to_vec();
    }
    (0..max).map(|i| items[i * items.len() / max].clone()).collect()
}

pub fn build_plan(inv: &Inventory, dec: &Decisions, version: u32) -> Plan {
    build_plan_with(inv, dec, version, &HashMap::new())
}

/// Folder wyjazdu: data pierwszego dnia (i ostatniego, gdy inny) oraz miejsce, o ile znane.
pub fn trip_folder(first: &str, last: &str, place: Option<&str>) -> String {
    let when = if first == last || last.is_empty() { first.to_string() } else { format!("{first} - {last}") };
    clean_name(&match place.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("{when} {p}"),
        None => when,
    })
}

/// Zdjęcia z `metas` pogrupowane w wyjazdy (miejsce + data, ten sam algorytm co w Katalogach zdjęć) → folder docelowy każdego zdjęcia.
/// Zdjęcia spoza grup (za mało zdjęć, bez GPS i bez sąsiada w czasie) nie dostają wpisu i zostaną w folderze miesiąca.
pub fn trip_map(metas: &[crate::geo_core::Meta], names: &crate::geo_core::Names, params: &crate::geo_core::Params, to_key: &dyn Fn(&str) -> Option<Key>) -> HashMap<Key, String> {
    let pool: Vec<usize> = (0..metas.len()).collect();
    let (groups, _) = crate::geo_core::group(metas, &pool, params, names, 1);
    let mut out = HashMap::new();
    for g in &groups {
        let folder = trip_folder(&g.first, &g.last, g.place.as_deref());
        for &i in &g.files {
            if let Some(k) = to_key(&metas[i].path) {
                out.insert(k, folder.clone());
            }
        }
    }
    out
}

/// Zdjęcia, które nie są z wyjazdu: dzień (grupa zdjęć w odstępach do 6 godzin) z co najmniej `EVENT_MIN` zdjęciami to wydarzenie
/// („2025-05-24 Gliwice”, miejsce z GPS, jeśli jest), reszta trafia do folderu roku (rok z daty zdjęcia). Zdjęcia bez żadnej daty nie dostają wpisu.
pub const EVENT_MIN: usize = 8;
pub const EVENT_GAP_SECS: i64 = 6 * 3600;

pub fn layout_map(metas: &[crate::geo_core::Meta], names: &crate::geo_core::Names, params: &crate::geo_core::Params, to_key: &dyn Fn(&str) -> Option<Key>) -> HashMap<Key, String> {
    use crate::geo_core::{day_string, DateSrc, Kind};
    let mut out = trip_map(metas, names, params, to_key);
    let mut rest: Vec<(i64, usize)> = vec![];
    for (i, m) in metas.iter().enumerate() {
        let Some(k) = to_key(&m.path) else { continue };
        if out.contains_key(&k) || m.kind == Kind::Screenshot || m.src == DateSrc::None {
            continue;
        }
        if let Some(t) = m.local {
            rest.push((t, i));
        }
    }
    rest.sort();
    let mut i = 0;
    while i < rest.len() {
        let mut j = i + 1;
        while j < rest.len() && rest[j].0 - rest[j - 1].0 <= EVENT_GAP_SECS {
            j += 1;
        }
        let cluster = &rest[i..j];
        let folder = if cluster.len() >= EVENT_MIN {
            let (first, last) = (day_string(cluster[0].0), day_string(cluster[cluster.len() - 1].0));
            let gps: Vec<(f64, f64)> = cluster.iter().filter_map(|&(_, x)| metas[x].lat.zip(metas[x].lon)).collect();
            let place = if gps.is_empty() { None } else { (names.nearest)(gps.iter().map(|g| g.0).sum::<f64>() / gps.len() as f64, gps.iter().map(|g| g.1).sum::<f64>() / gps.len() as f64) };
            Some(trip_folder(&first, &last, place.as_deref()))
        } else {
            None
        };
        for &(t, x) in cluster {
            if let Some(k) = to_key(&metas[x].path) {
                out.insert(k, folder.clone().unwrap_or_else(|| day_string(t)[..4].to_string()));
            }
        }
        i = j;
    }
    out
}

/// To samo co `build_plan`, ale z folderami wyjazdów (jeśli `dec.trips`): pierwszeństwo ma nazwa wpisana przez użytkownika, potem wyjazd, na końcu miesiąc.
pub fn build_plan_with(inv: &Inventory, dec: &Decisions, version: u32, trips: &HashMap<Key, String>) -> Plan {
    let groups = inv.groups();
    let all: HashSet<(String, String)> = inv.files.iter().map(|f| (f.disk.clone(), ci(&f.rel))).collect();
    let mut taken: HashSet<(String, String)> = all;
    let mut moves: Vec<Step> = vec![];
    let mut dups: Vec<Step> = vec![];
    let mut notes: Vec<String> = vec![];
    let mut excluded_skipped = 0usize;
    let rank = |f: &FileRec| -> (u8, u8, u8, usize, Key) {
        let k = f.key();
        let r = match dec.role(&k) {
            Role::Good => 0,
            Role::Exclude => 1, // nieruszany egzemplarz to najpewniejszy świadek
            _ => 2,
        };
        let on_target = if dec.target_disk.as_deref() == Some(f.disk.as_str()) { 0 } else { 1 };
        let coll = if dec.role(&k) == Role::Collect { 1 } else { 0 };
        (r, coll, on_target, f.rel.len(), k)
    };
    // Pliki towarzyszące jadą za zdjęciem, które plan przenosi; reszta jest traktowana jak zwykłe pliki.
    let riders = riders_of(inv);
    let mut moving: HashSet<Key> = HashSet::new();
    for (_, g) in groups.iter() {
        let mut g: Vec<&FileRec> = g.iter().copied().filter(|f| !riders.contains_key(&f.key())).collect();
        g.sort_by_key(|f| rank(f));
        if let Some(k) = g.first() {
            if dec.role(&k.key()) == Role::Collect {
                moving.insert(k.key());
            }
        }
    }
    let mut riders_by_owner: HashMap<&Key, std::collections::BTreeMap<&Key, &Key>> = HashMap::new();
    for (r, o) in &riders {
        riders_by_owner.entry(o).or_default().insert(r, o);
    }
    let by_key = inv.by_key();
    for (_, g) in groups.iter() {
        let mut g: Vec<&FileRec> = g.iter().copied().filter(|f| !riders.get(&f.key()).map_or(false, |o| moving.contains(o))).collect();
        if g.is_empty() {
            continue;
        }
        g.sort_by_key(|f| rank(f));
        let keep = g[0];
        let kk = keep.key();
        let mut final_key = kk.clone();
        if dec.role(&kk) == Role::Collect && !dec.skipped(&kk) {
            let disk = dec.target_disk.clone().unwrap_or_else(|| kk.disk.clone());
            let folder = dec.name_of(&kk).map(clean_name).or_else(|| if dec.trips { trips.get(&kk).map(|auto| dec.folder_names.get(auto).filter(|n| !n.trim().is_empty()).map(|n| clean_name(n)).unwrap_or_else(|| auto.clone())) } else { None }).unwrap_or_else(|| if dec.trips { year_of(keep.mtime) } else { month_of(keep.mtime) });
            let root = dec.dest_root.trim_matches('/');
            let base = if root.is_empty() { folder } else { format!("{}/{}", clean_name(root), folder) };
            let orig = kk.name().to_string();
            let (stem, ext) = match orig.rfind('.') {
                Some(i) if i > 0 => (orig[..i].to_string(), orig[i..].to_string()),
                _ => (orig.clone(), String::new()),
            };
            let mut n = 1;
            let mut dst = Key::new(&disk, &format!("{base}/{orig}"));
            while taken.contains(&(dst.disk.clone(), ci(&dst.rel))) {
                n += 1;
                dst = Key::new(&disk, &format!("{base}/{stem} ({n}){ext}"));
            }
            taken.insert((dst.disk.clone(), ci(&dst.rel)));
            final_key = dst.clone();
            moves.push(Step { i: 0, kind: StepKind::Move, src: kk.clone(), dst: Some(dst.clone()), wit: None, pre: pre_of(keep), rider_of: None });
            for (rk, ok) in riders_by_owner.remove(&kk).unwrap_or_default() {
                if dec.skipped(rk) {
                    continue;
                }
                let Some(rf) = by_key.get(rk) else { continue };
                let Some(mut rd) = rider_dst(rk, ok, &dst) else { continue };
                let base_rd = rd.clone();
                let mut n = 1;
                while taken.contains(&(rd.disk.clone(), ci(&rd.rel))) {
                    n += 1;
                    rd = Key::new(&base_rd.disk, &join_rel(&base_rd.dir(), &format!("({n}) {}", base_rd.name())));
                }
                taken.insert((rd.disk.clone(), ci(&rd.rel)));
                moves.push(Step { i: 0, kind: StepKind::Move, src: rk.clone(), dst: Some(rd), wit: None, pre: pre_of(rf), rider_of: Some(kk.clone()) });
            }
        }
        if !dec.dedupe {
            continue;
        }
        for o in g.iter().skip(1) {
            if dec.role(&o.key()) == Role::Exclude {
                excluded_skipped += 1;
                continue;
            }
            if dec.skipped(&o.key()) {
                continue;
            }
            dups.push(Step { i: 0, kind: StepKind::Dup, src: o.key(), dst: None, wit: Some(final_key.clone()), pre: pre_of(o), rider_of: None });
        }
    }
    if excluded_skipped > 0 {
        notes.push(format!("{excluded_skipped} duplikatów leży w folderach wykluczonych z planu i zostaje bez zmian."));
    }
    let mut steps = moves;
    steps.extend(dups);
    for (n, s) in steps.iter_mut().enumerate() {
        s.i = n;
    }
    // Kopia zapasowa: jedyne egzemplarze, które plan przenosi.
    let mut bfiles: Vec<Key> = vec![];
    let mut bbytes = 0u64;
    for s in steps.iter().filter(|s| s.kind == StepKind::Move) {
        let single = groups.get(&s.pre.sha).map_or(true, |g| g.len() == 1);
        if single {
            bfiles.push(s.src.clone());
            bbytes += s.pre.size;
        }
    }
    let mut plan = Plan { version, steps, notes, idents: vec![], backup: BackupPlan { mode: dec.backup_mode.clone(), disk: dec.backup_disk.clone(), files: bfiles, bytes: bbytes } };
    fix_idents(inv, &mut plan);
    plan
}

fn pre_of(f: &FileRec) -> Pre {
    Pre { size: f.size, mtime: f.mtime, sha: f.sha.clone().unwrap_or_default() }
}

/* ===== Kontrola planu jako całości ===== */

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Violation {
    /// Krótki kod, po którym interfejs i testy rozpoznają powód.
    pub code: String,
    pub message: String,
    pub step: Option<usize>,
}

fn viol(code: &str, step: Option<usize>, message: String) -> Violation {
    Violation { code: code.into(), message, step }
}

/// Sprawdza plan w stanie PO wykonaniu. `connected`: dyski podłączone teraz (kopie na innych nie liczą się jako świadkowie).
pub fn check_plan(inv: &Inventory, plan: &Plan, connected: &HashSet<String>) -> Vec<Violation> {
    let mut out = vec![];
    let by_key = inv.by_key();
    // Żywe pliki: klucz (z porównaniem bez wielkości liter) → SHA.
    let mut live: HashMap<(String, String), (Key, String)> = HashMap::new();
    for f in inv.files.iter().filter(|f| Inventory::countable(f)) {
        live.insert((f.disk.clone(), f.rel.clone()), (f.key(), f.sha.clone().unwrap()));
    }
    let before: HashSet<String> = live.values().map(|(_, h)| h.clone()).collect();
    let all_taken: HashSet<(String, String)> = inv.files.iter().map(|f| (f.disk.clone(), ci(&f.rel))).collect();
    let mut taken = all_taken;
    let mut srcs: HashSet<Key> = HashSet::new();
    for st in &plan.steps {
        let s = &st.src;
        let skey = (s.disk.clone(), s.rel.clone());
        if !srcs.insert(s.clone()) {
            out.push(viol("duplicate_source", Some(st.i), format!("Plik „{}” występuje w planie więcej niż raz.", s.rel)));
            continue;
        }
        if is_special(&s.rel) {
            out.push(viol("special_source", Some(st.i), format!("„{}” leży w kwarantannie, kopii zapasowej lub koszu: plan tego nie rusza.", s.rel)));
            continue;
        }
        if !connected.contains(&s.disk) {
            out.push(viol("source_offline", Some(st.i), format!("Dysk pliku „{}” jest odłączony.", s.rel)));
            continue;
        }
        match by_key.get(s) {
            None => {
                out.push(viol("source_unknown", Some(st.i), format!("Spis nie zna pliku „{}”.", s.rel)));
                continue;
            }
            Some(f) => {
                if f.cloud {
                    out.push(viol("cloud_source", Some(st.i), format!("„{}” jest tylko w chmurze: nie ruszamy.", s.rel)));
                    continue;
                }
                if f.sha.as_deref() != Some(st.pre.sha.as_str()) || f.size != st.pre.size || f.mtime != st.pre.mtime {
                    out.push(viol("stale_step", Some(st.i), format!("Plik „{}” zmienił się od analizy: plan jest nieaktualny.", s.rel)));
                    continue;
                }
            }
        }
        match st.kind {
            StepKind::Move => {
                let Some(d) = &st.dst else {
                    out.push(viol("no_destination", Some(st.i), "Krok przenoszenia bez miejsca docelowego.".into()));
                    continue;
                };
                if !connected.contains(&d.disk) {
                    out.push(viol("dest_offline", Some(st.i), format!("Dysk docelowy dla „{}” jest odłączony.", d.rel)));
                }
                if is_special(&d.rel) {
                    out.push(viol("special_destination", Some(st.i), format!("Miejsce docelowe „{}” leży w kwarantannie lub kopii zapasowej.", d.rel)));
                }
                let dk = (d.disk.clone(), ci(&d.rel));
                if dk == (s.disk.clone(), ci(&s.rel)) {
                    out.push(viol("noop_move", Some(st.i), format!("„{}” ma trafić tam, gdzie już jest.", d.rel)));
                    continue;
                }
                if taken.contains(&dk) {
                    out.push(viol("collision", Some(st.i), format!("Miejsce „{}” jest już zajęte (wielkość liter nie ma znaczenia).", d.rel)));
                    continue;
                }
                taken.insert(dk);
                if let Some((_, h)) = live.remove(&skey) {
                    live.insert((d.disk.clone(), d.rel.clone()), (d.clone(), h));
                }
            }
            StepKind::Dup => {
                let Some(w) = &st.wit else {
                    out.push(viol("no_witness", Some(st.i), "Krok usuwania duplikatu bez wskazanej kopii, która zostaje.".into()));
                    continue;
                };
                if is_special(&w.rel) {
                    out.push(viol("witness_special", Some(st.i), format!("Kopia „{}” leży w kwarantannie lub kopii zapasowej: to nie jest kopia.", w.rel)));
                    continue;
                }
                if !connected.contains(&w.disk) {
                    out.push(viol("witness_offline", Some(st.i), format!("Kopia „{}” jest na odłączonym dysku: nie da się jej sprawdzić.", w.rel)));
                    continue;
                }
                let wk = (w.disk.clone(), w.rel.clone());
                if wk == skey {
                    out.push(viol("witness_is_source", Some(st.i), format!("Kopia „{}” to ten sam plik, który miał zniknąć.", w.rel)));
                    continue;
                }
                match live.get(&wk) {
                    Some((_, h)) if *h == st.pre.sha => {}
                    _ => {
                        out.push(viol("witness_missing", Some(st.i), format!("Kopia „{}”, na której opiera się usunięcie „{}”, nie istnieje w tym momencie planu (jest usuwana, przenoszona później albo ma inną treść).", w.rel, s.rel)));
                        continue;
                    }
                }
                live.remove(&skey);
            }
        }
    }
    let after: HashSet<String> = live.values().map(|(_, h)| h.clone()).collect();
    let lost = before.difference(&after).count();
    if lost > 0 {
        out.push(viol("content_lost", None, format!("Po wykonaniu planu {lost} zdjęć(ia) nie miałoby żadnego żywego egzemplarza. Plan odrzucony w całości.")));
    }
    // Kopia zapasowa.
    let moved_cross = plan.steps.iter().any(|s| s.kind == StepKind::Move && s.dst.as_ref().map_or(false, |d| d.disk != s.src.disk));
    match plan.backup.mode {
        BackupMode::Index => {
            if moved_cross {
                out.push(viol("backup_index_cross_disk", None, "Tryb „tylko spis” jest dozwolony wyłącznie, gdy wszystkie przenosiny zostają na jednym dysku. Wybierz pełną kopię jedynych egzemplarzy.".into()));
            }
        }
        BackupMode::Full => {
            if !plan.backup.files.is_empty() {
                match &plan.backup.disk {
                    None => out.push(viol("backup_no_disk", None, "Nie wskazano dysku na kopię zapasową jedynych egzemplarzy.".into())),
                    Some(bd) => {
                        if !connected.contains(bd) {
                            out.push(viol("backup_offline", None, "Dysk kopii zapasowej jest odłączony.".into()));
                        }
                        if let Some(k) = plan.backup.files.iter().find(|k| &k.disk == bd) {
                            out.push(viol("backup_same_disk", None, format!("Kopia zapasowa „{}” leżałaby na tym samym dysku co oryginał: nie chroni przed awarią dysku. Wybierz inny dysk.", k.rel)));
                        }
                    }
                }
            }
        }
    }
    out
}

/* ===== Próba na sucho (tylko odczyt) ===== */

/// Dostęp do prawdziwych dysków. W programie to dyski Windows, w testach katalogi tymczasowe.
pub trait Live {
    fn mount(&self, disk: &str) -> Option<PathBuf>;
    fn free(&self, disk: &str) -> Option<u64>;
    fn cloud_only(&self, p: &Path) -> bool;
    fn same_file(&self, a: &Path, b: &Path) -> bool;
}

/// Prawdziwe dyski: korzenie z systemu (litery mogą się zmieniać, dlatego znamy je po identyfikatorze), wolne miejsce i reguła „tylko w chmurze” dostarcza wołający.
pub struct FsLive {
    pub mounts: HashMap<String, PathBuf>,
    pub free: HashMap<String, u64>,
    pub cloud: Box<dyn Fn(&fs::Metadata) -> bool + Send + Sync>,
}

impl Live for FsLive {
    fn mount(&self, disk: &str) -> Option<PathBuf> {
        self.mounts.get(disk).cloned()
    }
    fn free(&self, disk: &str) -> Option<u64> {
        self.free.get(disk).copied()
    }
    fn cloud_only(&self, p: &Path) -> bool {
        fs::metadata(p).map_or(false, |m| (self.cloud)(&m))
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        same_file::is_same_file(a, b).unwrap_or(true)
    }
}

pub fn abs(mount: &Path, rel: &str) -> PathBuf {
    let mut p = mount.to_path_buf();
    for c in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(c);
    }
    p
}

fn secs(md: &fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Czy dysk jest tym samym dyskiem, co przy analizie: co najmniej połowa próbki zgadza się z rzeczywistością (rozmiar i SHA-256).
/// Czy dysk da się rozpoznać tylko po numerze (brak plików do próbki).
pub fn ident_is_weak(i: &DiskIdent) -> bool {
    i.sample.is_empty() && i.first.is_empty()
}

/// `before_start`: plan jeszcze nie ruszył plików, więc można użyć też próbki z plików ruszanych przez plan. Gdy nie ma żadnej próbki, dysk NIE jest rozpoznany.
pub fn verify_ident(mount: &Path, ident: &DiskIdent, ctl: &Ctl, before_start: bool) -> bool {
    let mut all: Vec<&(String, u64, String)> = ident.sample.iter().collect();
    if before_start {
        all.extend(ident.first.iter());
    }
    if all.is_empty() {
        // Dysk bez znanych plików (np. pusty dysk na kopie): poznajemy go tylko po numerze, to słabsze (zob. `ident_is_weak`).
        return true;
    }
    let mut ok = 0;
    for (rel, size, sha) in all.iter().map(|x| (&x.0, &x.1, &x.2)) {
        let p = abs(mount, rel);
        if fs::metadata(&p).map_or(false, |m| m.is_file() && m.len() == *size) && hash_file(&p, ctl, |_| {}).map_or(false, |h| &h == sha) {
            ok += 1;
        }
    }
    ok * 2 >= (if before_start { ident.sample.len() + ident.first.len() } else { ident.sample.len() })
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StepResult {
    pub i: usize,
    /// ok, skip (krok zostanie pominięty, reszta idzie dalej), block (plan do poprawy)
    pub status: String,
    pub why: String,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DryReport {
    pub ok: u64,
    pub skipped: u64,
    pub blocked: u64,
    pub violations: Vec<Violation>,
    /// Interfejs pobiera kroki stronami (`pelny_steps`), a cała lista ważyłaby megabajty przy każdym odświeżeniu.
    #[serde(skip)]
    pub steps: Vec<StepResult>,
    /// Ile bajtów trzeba skopiować między dyskami i ile jest wolne (dysk → (potrzeba z zapasem, wolne)).
    pub space: BTreeMap<String, (u64, Option<u64>)>,
    pub backup_bytes: u64,
    pub sidecars: u64,
    pub warnings: Vec<String>,
    /// Plan przeszedł wszystko: nic nie blokuje (kroki pominięte nie blokują).
    pub can_run: bool,
}

/// Próba na sucho: nic nie zmienia. Sprawdza plan jako całość, tożsamość dysków, każdy krok na żywo (istnienie, zmiany, świadek z pełnym SHA-256,
/// dowiązania twarde, zaślepki z chmury, kolizje nazw) i miejsce na dyskach.
pub fn dry_run(inv: &Inventory, plan: &Plan, connected: &HashSet<String>, live: &dyn Live, ctl: &Ctl, verify_witness_hash: bool) -> DryReport {
    let mut r = DryReport { violations: check_plan(inv, plan, connected), ..Default::default() };
    // Tożsamość dysków.
    let mut ident_bad: HashSet<String> = HashSet::new();
    for id in &plan.idents {
        match live.mount(&id.id) {
            None => {
                ident_bad.insert(id.id.clone());
                if connected.contains(&id.id) {
                    r.violations.push(viol("disk_missing", None, format!("Dysk „{}” nie jest dostępny.", id.id)));
                }
            }
            Some(m) => {
                if ident_is_weak(id) {
                    r.warnings.push(format!("Dysk „{}” nie ma jeszcze plików w spisie, więc poznajemy go tylko po numerze (to słabsze zabezpieczenie niż próbka plików).", id.id));
                }
                if !verify_ident(&m, id, ctl, true) {
                    ident_bad.insert(id.id.clone());
                    r.violations.push(viol("disk_identity", None, format!("Dysk „{}” wygląda na inny niż przy analizie (próbka plików się nie zgadza). Nic nie zostanie ruszone.", id.id)));
                }
            }
        }
    }
    let mut need: BTreeMap<String, u64> = BTreeMap::new();
    let mut blocked: HashMap<usize, String> = HashMap::new();
    for v in &r.violations {
        if let Some(i) = v.step {
            blocked.entry(i).or_insert_with(|| v.message.clone());
        }
    }
    let by_dst = plan.moves_by_dst();
    let by_key = inv.by_key();
    for st in &plan.steps {
        if ctl.get() == 2 {
            break; // przerwano: wołający odrzuca niepełny wynik
        }
        let mut res = StepResult { i: st.i, status: "ok".into(), why: String::new() };
        if let Some(why) = blocked.remove(&st.i) {
            res.status = "block".into();
            res.why = why;
        } else if ident_bad.contains(&st.src.disk) {
            res.status = "block".into();
            res.why = "Dysk źródłowy nie przeszedł sprawdzenia tożsamości.".into();
        } else if let Some(m) = live.mount(&st.src.disk) {
            let sp = abs(&m, &st.src.rel);
            match fs::metadata(&sp) {
                Err(_) => {
                    res.status = "skip".into();
                    res.why = "Pliku już nie ma.".into();
                }
                Ok(md) => {
                    if live.cloud_only(&sp) {
                        res.status = "block".into();
                        res.why = "Plik jest tylko w chmurze.".into();
                    } else if md.len() != st.pre.size || secs(&md) != st.pre.mtime {
                        res.status = "skip".into();
                        res.why = "Plik zmieniony od analizy: zostanie pominięty.".into();
                    } else {
                        match st.kind {
                            StepKind::Move => {
                                let d = st.dst.as_ref().unwrap();
                                match live.mount(&d.disk) {
                                    None => {
                                        res.status = "block".into();
                                        res.why = "Dysk docelowy niedostępny.".into();
                                    }
                                    Some(dm) => {
                                        if ident_bad.contains(&d.disk) {
                                            res.status = "block".into();
                                            res.why = "Dysk docelowy nie przeszedł sprawdzenia tożsamości.".into();
                                        } else if case_exists(&abs(&dm, &d.rel)) {
                                            res.status = "skip".into();
                                            res.why = "Miejsce docelowe jest już zajęte.".into();
                                        } else if d.disk != st.src.disk {
                                            *need.entry(d.disk.clone()).or_default() += st.pre.size;
                                        }
                                        // Pliki towarzyszące (xmp, aae itp.) jadą razem ze zdjęciem jako osobne kroki.
                                        if st.rider_of.is_some() {
                                            r.sidecars += 1;
                                        }
                                    }
                                }
                            }
                            StepKind::Dup => {
                                let w = st.wit.as_ref().unwrap();
                                match live.mount(&w.disk) {
                                    None => {
                                        res.status = "block".into();
                                        res.why = "Dysk z kopią niedostępny.".into();
                                    }
                                    Some(_) => {
                                        // Świadek jest sprawdzany tam, gdzie leży TERAZ: jeśli to cel przenosin, jeszcze go nie ma, więc patrzymy na źródło tego ruchu.
                                        let wk = by_dst.get(w).map_or(w, |&n| &plan.steps[n].src);
                                        let wp = live.mount(&wk.disk).map_or_else(PathBuf::new, |m| abs(&m, &wk.rel));
                                        if !wp.is_file() {
                                            res.status = "skip".into();
                                            res.why = "Kopia, która miała zostać, nie istnieje.".into();
                                        } else if live.cloud_only(&wp) {
                                            res.status = "block".into();
                                            res.why = "Kopia jest tylko w chmurze: to nie jest kopia.".into();
                                        } else if live.same_file(&sp, &wp) {
                                            res.status = "skip".into();
                                            res.why = "To ten sam plik (dowiązanie twarde), nie druga kopia.".into();
                                        } else if !by_key.get(wk).map_or(false, |f| fs::metadata(&wp).map_or(false, |m| m.len() == f.size && secs(&m) == f.mtime)) {
                                            res.status = "skip".into();
                                            res.why = "Kopia, która miała zostać, zmieniła się od analizy.".into();
                                        } else if verify_witness_hash && hash_file(&wp, ctl, |_| {}).map_or(true, |h| h != st.pre.sha) {
                                            res.status = "skip".into();
                                            res.why = "Kopia ma inną zawartość niż przy analizie.".into();
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            res.status = "block".into();
            res.why = "Dysk niedostępny.".into();
        }
        match res.status.as_str() {
            "ok" => r.ok += 1,
            "skip" => r.skipped += 1,
            _ => r.blocked += 1,
        }
        r.steps.push(res);
    }
    for (d, n) in &need {
        r.space.insert(d.clone(), (((*n as f64) * SPACE_MARGIN).ceil() as u64, live.free(d)));
    }
    if plan.backup.mode == BackupMode::Full && !plan.backup.files.is_empty() {
        if let Some(bd) = &plan.backup.disk {
            let n = ((plan.backup.bytes as f64) * SPACE_MARGIN).ceil() as u64;
            let e = r.space.entry(bd.clone()).or_insert((0, live.free(bd)));
            e.0 += n;
            r.backup_bytes = plan.backup.bytes;
        }
    }
    for (d, (n, free)) in &r.space {
        if let Some(f) = free {
            if f < n {
                r.violations.push(viol("space", None, format!("Za mało miejsca na dysku „{d}”: potrzeba {} MB z zapasem, wolne {} MB.", n / 1_000_000, f / 1_000_000)));
            }
        }
    }
    r.can_run = r.violations.is_empty() && r.blocked == 0;
    r
}

/// Czy w miejscu docelowym coś jest, także pod nazwą różniącą się wielkością liter.
pub fn case_exists(p: &Path) -> bool {
    if fs::symlink_metadata(p).is_ok() {
        return true;
    }
    // Windows sam nie rozróżnia wielkości liter, więc powyższe wystarcza (listowanie całego folderu przy każdym pliku trwałoby na dysku sieciowym sekundy).
    if cfg!(windows) {
        return false;
    }
    let (Some(d), Some(n)) = (p.parent(), p.file_name()) else { return false };
    let n = n.to_string_lossy().to_lowercase();
    fs::read_dir(d).map_or(false, |rd| rd.flatten().any(|e| e.file_name().to_string_lossy().to_lowercase() == n))
}

/* ===== Zmiana planu w trakcie ===== */

/// Składa plan po zmianie decyzji w pauzie: kroki już rozpoczęte lub wykonane zostają dokładnie takie, jakie były (z tymi samymi numerami),
/// a pozostałe bierzemy z nowo zbudowanego planu (bez tych, które dotyczą już rozpoczętych plików), numerując od końca.
pub fn rebase_plan(old: &Plan, new: &Plan, state: &HashMap<usize, StepState>) -> Plan {
    let started: Vec<Step> = old.steps.iter().filter(|s| matches!(state.get(&s.i), Some(StepState::Intent) | Some(StepState::Copied) | Some(StepState::Done))).cloned().collect();
    let used: HashSet<Key> = started.iter().flat_map(|s| [Some(s.src.clone()), s.dst.clone()]).flatten().collect();
    let mut steps = started;
    let mut next = old.steps.iter().map(|s| s.i + 1).max().unwrap_or(0);
    for s in new.steps.iter().filter(|s| !used.contains(&s.src) && s.dst.as_ref().map_or(true, |d| !used.contains(d))) {
        let mut s = s.clone();
        s.i = next;
        next += 1;
        steps.push(s);
    }
    Plan { version: old.version.max(new.version) + 1, steps, notes: new.notes.clone(), idents: new.idents.clone(), backup: new.backup.clone() }
}

/// Zmiana planu jest możliwa tylko w pauzie i nie może ruszyć kroków, które już się zaczęły albo skończyły; całość nadal przechodzi kontrolę.
pub fn amend_allowed(inv: &Inventory, old: &Plan, new: &Plan, state: &HashMap<usize, StepState>, connected: &HashSet<String>) -> Result<(), String> {
    for s in &old.steps {
        if matches!(state.get(&s.i), Some(StepState::Intent) | Some(StepState::Copied) | Some(StepState::Done)) {
            match new.steps.iter().find(|n| n.i == s.i) {
                Some(n) if n.kind == s.kind && n.src == s.src && n.dst == s.dst => {}
                _ => return Err(format!("Krok {} jest już rozpoczęty lub wykonany i nie można go zmienić (można go cofnąć osobno).", s.i + 1)),
            }
        }
    }
    let v = check_plan(inv, new, connected);
    if let Some(x) = v.first() {
        return Err(format!("Zmiana zostawiłaby plan niebezpiecznym: {}", x.message));
    }
    Ok(())
}

/* ===== Dziennik ===== */

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum StepState {
    Intent,
    Copied,
    Done,
    Skip(String),
    /// Krok cofnięty (nic nie zostało skasowane: nadmiar poszedł do kwarantanny).
    Undone,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum BackupState {
    Intent,
    Done,
    Skip(String),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub enum Rec {
    Start { plan: Plan, batch: String, at: i64 },
    Amend { plan: Plan, at: i64 },
    Step { i: usize, st: StepState, at: i64 },
    Decision { i: usize, what: String, ans: String, at: i64 },
    /// Kopia zapasowa jednego pliku (dysk, ścieżka źródła): zamiar, zrobione, pominięte.
    Backup { disk: String, rel: String, st: BackupState, at: i64 },
    /// Wszystkie kopie zapasowe sprawdzone ponownie (SHA-256) tuż przed pierwszą zmianą.
    BackupVerified { files: usize, at: i64 },
    Halt { why: String, at: i64 },
    BatchDone { n: usize, at: i64 },
    Finished { at: i64 },
}

pub struct Journal {
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct JournalState {
    pub plan: Option<Plan>,
    pub batch: String,
    pub steps: HashMap<usize, StepState>,
    pub finished: bool,
    pub halted: Option<String>,
    pub backup: HashMap<Key, BackupState>,
    pub backup_verified: bool,
}

impl Journal {
    pub fn new(path: &Path) -> Journal {
        Journal { path: path.to_path_buf() }
    }
    /// Zapis jednego wiersza z wymuszonym zapisem na dysk (po powrocie wiersz przetrwa wyłączenie prądu).
    pub fn append(&self, rec: &Rec) -> Result<(), String> {
        self.write(rec, true)
    }
    /// Wpis o czymś, co już się stało (skopiowane, zrobione): bez czekania na dysk, utrwala go następny `append`. Gdyby zginął przy zaniku prądu,
    /// wznowienie zobaczy „zamiar” i samo uzgodni krok z dyskiem (`reconcile_*`), dokładnie jak po awarii tuż przed tym wpisem.
    pub fn note(&self, rec: &Rec) -> Result<(), String> {
        self.write(rec, false)
    }
    fn write(&self, rec: &Rec, sync: bool) -> Result<(), String> {
        if let Some(d) = self.path.parent() {
            fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let mut f = fs::OpenOptions::new().create(true).append(true).open(&self.path).map_err(|e| e.to_string())?;
        let mut line = serde_json::to_string(rec).map_err(|e| e.to_string())?;
        line.push('\n');
        f.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        if sync {
            f.sync_all().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    /// Odczyt odporny na urwany (niedokończony) ostatni wiersz.
    pub fn read(&self) -> Vec<Rec> {
        let Ok(t) = fs::read_to_string(&self.path) else { return vec![] };
        t.lines().filter_map(|l| serde_json::from_str::<Rec>(l).ok()).collect()
    }
    pub fn state(&self) -> JournalState {
        let mut s = JournalState::default();
        self.read().into_iter().for_each(|r| s.apply(r));
        s
    }
    /// Po awarii ostatni wiersz może być urwany: zaczynamy od nowej linii, żeby następny wpis nie skleił się z resztką i nie przepadł.
    pub fn mend(&self) {
        crate::diskops_store::ensure_newline(&self.path);
    }
    /// Dociąga do `f` tylko wiersze dopisane od poprzedniego razu. Czytanie całego dziennika (z planem w środku) przy każdym pliku
    /// kosztowało kwadrat liczby kroków: godziny przy stu tysiącach zdjęć.
    pub fn catch_up(&self, f: &mut Follow) {
        let Ok(mut file) = fs::File::open(&self.path) else { return };
        let mut buf = Vec::new();
        if file.seek(SeekFrom::Start(f.pos)).is_err() || file.read_to_end(&mut buf).is_err() {
            return;
        }
        // Niedokończony wiersz zostaje na następny raz.
        let Some(end) = buf.iter().rposition(|b| *b == b'\n') else { return };
        f.pos += end as u64 + 1;
        buf[..end].split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Rec>(l).ok()).for_each(|r| f.st.apply(r));
    }
}

/// Stan dziennika dociągany przyrostowo (`Journal::catch_up`).
#[derive(Debug, Default)]
pub struct Follow {
    pub st: JournalState,
    pos: u64,
}

impl JournalState {
    fn apply(&mut self, r: Rec) {
        match r {
            Rec::Start { plan, batch, .. } => {
                self.plan = Some(plan);
                self.batch = batch;
            }
            Rec::Amend { plan, .. } => self.plan = Some(plan),
            Rec::Step { i, st, .. } => {
                self.halted = None;
                self.steps.insert(i, st);
            }
            Rec::Halt { why, .. } => self.halted = Some(why),
            Rec::Backup { disk, rel, st, .. } => {
                self.backup.insert(Key { disk, rel }, st);
                self.backup_verified = false;
                self.halted = None;
            }
            Rec::BackupVerified { .. } => self.backup_verified = true,
            Rec::Finished { .. } => self.finished = true,
            _ => {}
        }
    }
}

/// Co zaobserwowano na dysku przy wznowieniu kroku, który w dzienniku został „w trakcie”.
#[derive(Clone, Copy, Debug, Default)]
pub struct Observed {
    pub src_exists: bool,
    pub dst_exists_ok: bool,
    pub q_exists: bool,
    pub same_disk: bool,
}

#[derive(Debug, PartialEq, Clone)]
pub enum Resume {
    /// Krok jest faktycznie wykonany (dziennik nie zdążył tego zapisać).
    Done,
    /// Kopia gotowa, trzeba dokończyć (zweryfikować i odłożyć źródło do kwarantanny).
    FinishCross,
    /// Nic nie zostało zrobione, zaczynamy krok od początku.
    Redo,
}

/// Uzgadnianie dziennika z dyskiem przy wznowieniu kroku Move: dziennik mówi, co MIAŁO się dziać, dysk mówi, co się stało.
pub fn reconcile_move(prev: &StepState, o: &Observed) -> Resume {
    match prev {
        StepState::Done | StepState::Skip(_) => Resume::Done,
        StepState::Undone => Resume::Redo,
        StepState::Intent | StepState::Copied => {
            if !o.src_exists && o.dst_exists_ok && (o.same_disk || o.q_exists) {
                Resume::Done
            } else if o.src_exists && o.dst_exists_ok && *prev == StepState::Copied {
                Resume::FinishCross
            } else {
                Resume::Redo
            }
        }
    }
}

/// To samo dla duplikatu: jeśli źródła nie ma, a jest w kwarantannie, krok się udał.
pub fn reconcile_dup(prev: &StepState, o: &Observed) -> Resume {
    match prev {
        StepState::Done | StepState::Skip(_) => Resume::Done,
        StepState::Undone => Resume::Redo,
        _ => {
            if !o.src_exists && o.q_exists {
                Resume::Done
            } else {
                Resume::Redo
            }
        }
    }
}

/* ===== Raport tekstowy ===== */

pub fn report_text(inv: &Inventory, a: &Analysis, plan: &Plan, dry: Option<&DryReport>, names: &HashMap<String, String>) -> String {
    let nm = |d: &str| names.get(d).cloned().unwrap_or_else(|| d.to_string());
    let mut s = String::new();
    s.push_str("RAPORT FIBO / Pełny porządek (plan, nic nie zostało zmienione)\n\n");
    s.push_str(&format!("Dyski: {}, plików w analizie: {}\n", a.disks, a.files));
    s.push_str(&format!("Zdjęcia w kilku egzemplarzach: {} treści, nadmiarowych plików {}\n", a.dup_groups, a.dup_extra_files));
    s.push_str(&format!("Jedyne egzemplarze: {}; bez pełnego SHA-256 (nie ruszane): {}; tylko w chmurze (nie ruszane): {}\n\n", a.single_files, a.unchecked, a.cloud));
    s.push_str(&format!("Plan w wersji {}: przeniesienia {}, duplikaty do kwarantanny {}\n", plan.version, plan.moves(), plan.dups()));
    s.push_str(&format!("Kopia zapasowa: {} jedynych egzemplarzy ({} MB){}\n", plan.backup.files.len(), plan.backup.bytes / 1_000_000, plan.backup.disk.as_ref().map(|d| format!(" na dysku {}", nm(d))).unwrap_or_default()));
    for n in &plan.notes {
        s.push_str(&format!("Uwaga: {n}\n"));
    }
    if let Some(d) = dry {
        s.push_str(&format!("\nPróba na sucho: ok {}, pominięte {}, zablokowane {}; można uruchomić: {}\n", d.ok, d.skipped, d.blocked, if d.can_run { "tak" } else { "nie" }));
        for v in &d.violations {
            s.push_str(&format!("BLOKADA: {}\n", v.message));
        }
        for r in d.steps.iter().filter(|r| r.status != "ok").take(200) {
            s.push_str(&format!("krok {}: {} ({})\n", r.i + 1, r.why, r.status));
        }
    }
    s.push_str("\nKroki:\n");
    let _ = inv;
    for st in plan.steps.iter().take(2000) {
        match st.kind {
            StepKind::Move => s.push_str(&format!("{}. PRZENIEŚ {}:{} -> {}:{}\n", st.i + 1, nm(&st.src.disk), st.src.rel, nm(&st.dst.as_ref().unwrap().disk), st.dst.as_ref().unwrap().rel)),
            StepKind::Dup => s.push_str(&format!("{}. DUPLIKAT do kwarantanny {}:{} (zostaje {}:{})\n", st.i + 1, nm(&st.src.disk), st.src.rel, nm(&st.wit.as_ref().unwrap().disk), st.wit.as_ref().unwrap().rel)),
        }
    }
    if plan.steps.len() > 2000 {
        s.push_str(&format!("... i {} kolejnych kroków\n", plan.steps.len() - 2000));
    }
    s
}
