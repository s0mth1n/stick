//! Property tests for memory: bugs it once had (duplicate rows, a changed
//! time leaving the old one live, rupees saved as dollars, facts lost in an
//! export) turned into rules checked on many made-up facts.
use proptest::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};
use stick_core::{MemoryWriteRequest, Store};
use stick_store::SqliteStore;

static N: AtomicU64 = AtomicU64::new(0);
const NOW: f64 = 1_766_000_000.0;

struct Tmp(std::path::PathBuf);
impl Tmp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "stick-props-mem-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const WHO: &[&str] = &[
    "the shoot",
    "the dentist visit",
    "dad's flight",
    "the team call",
    "the gym class",
    "the parcel pickup",
    "meera's party",
];
const DAYS: &[&str] = &["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

fn live(s: &SqliteStore) -> Vec<String> {
    s.memory_all_live(1000).unwrap().into_iter().map(|r| r.text).collect()
}

fn variant(text: &str, k: u8) -> String {
    match k % 4 {
        0 => text.to_string(),
        1 => text.to_uppercase(),
        2 => format!("  {text}.  "),
        _ => text.replace(' ', "  "),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    /// Bug K3: the same fact said again (louder, with a full stop, with
    /// extra spaces) made a second row. It stays one live row.
    #[test]
    fn the_same_fact_said_again_stays_one_row(w in 0usize..WHO.len(), d in 0usize..7, h in 1u32..12, ks in prop::collection::vec(any::<u8>(), 1..4)) {
        let t = Tmp::new();
        let s = SqliteStore::open(&t.0).unwrap();
        let fact = format!("{} is on {} at {}pm", WHO[w], DAYS[d], h);
        s.remember(&MemoryWriteRequest::owner_fact(fact.clone(), NOW)).unwrap();
        for (i, k) in ks.iter().enumerate() {
            s.remember(&MemoryWriteRequest::owner_fact(variant(&fact, *k), NOW + 10.0 * (i as f64 + 1.0))).unwrap();
        }
        let rows = live(&s);
        prop_assert_eq!(rows.len(), 1, "{:?}", rows);
    }

    /// Bug C2: "6pm" then "7pm" left the old time live. After a change of
    /// time only the newest one is live.
    #[test]
    fn a_changed_time_leaves_only_the_new_one(w in 0usize..WHO.len(), d in 0usize..7, h1 in 1u32..12, h2 in 1u32..12) {
        prop_assume!(h1 != h2);
        let t = Tmp::new();
        let s = SqliteStore::open(&t.0).unwrap();
        s.remember(&MemoryWriteRequest::owner_fact(format!("{} is on {} at {}pm", WHO[w], DAYS[d], h1), NOW)).unwrap();
        s.remember(&MemoryWriteRequest::owner_fact(format!("{} is on {} at {}pm", WHO[w], DAYS[d], h2), NOW + 60.0)).unwrap();
        let rows = live(&s);
        prop_assert_eq!(rows.len(), 1, "{:?}", rows);
        let want = format!("{}pm", h2);
        prop_assert!(rows[0].contains(&want), "{:?}", rows);
    }

    /// Bug: "1800 rupees" was saved as "$1800". An amount keeps its own
    /// money.
    #[test]
    fn rupees_stay_rupees(n in 1u32..100_000, w in 0usize..WHO.len()) {
        let t = Tmp::new();
        let s = SqliteStore::open(&t.0).unwrap();
        s.remember(&MemoryWriteRequest::owner_fact(format!("{} costs {} rupees", WHO[w], n), NOW)).unwrap();
        let rows = live(&s);
        prop_assert!(rows.iter().all(|r| !r.contains('$')), "{:?}", rows);
        prop_assert!(rows.iter().any(|r| r.contains(&n.to_string())), "{:?}", rows);
    }

    /// Facts survive an export and an import into a fresh memory.
    #[test]
    fn facts_survive_export_and_import(picks in prop::collection::btree_set((0usize..WHO.len(), 0usize..7, 1u32..12), 1..5)) {
        let a = Tmp::new();
        let s = SqliteStore::open(&a.0).unwrap();
        let mut seen = std::collections::HashSet::new();
        for (i, (w, d, h)) in picks.iter().enumerate() {
            if !seen.insert(*w) { continue; }
            s.remember(&MemoryWriteRequest::owner_fact(format!("{} is on {} at {}pm", WHO[*w], DAYS[*d], h), NOW + i as f64)).unwrap();
        }
        let before = { let mut v = live(&s); v.sort(); v };
        let md = s.memory_export_markdown().unwrap();
        let b = Tmp::new();
        let s2 = SqliteStore::open(&b.0).unwrap();
        s2.memory_import_markdown(&md, NOW + 100.0).unwrap();
        let after = { let mut v = live(&s2); v.sort(); v };
        prop_assert_eq!(before, after, "export was {}", md);
    }
}
