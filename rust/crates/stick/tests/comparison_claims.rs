//! VISION: a capability is claimed only with code and a test that fails when it
//! breaks. Every test `docs/COMPARISON.md` names must exist, and its totals
//! must be the rows it has.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                sources(&path, into);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

/// Names of the functions that carry a test attribute.
fn tests_in(source: &str, into: &mut HashSet<String>) {
    let mut marked = false;
    for line in source.lines().map(str::trim) {
        if line.starts_with("#[test") || line.starts_with("#[tokio::test") {
            marked = true;
        } else if marked && !line.starts_with("#[") {
            if let Some(rest) = line.split("fn ").nth(1) {
                into.insert(rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect());
            }
            marked = false;
        }
    }
}

#[test]
fn every_row_names_a_test_that_exists() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let page = std::fs::read_to_string(crates.join("../../docs/COMPARISON.md")).unwrap();
    let mut files = Vec::new();
    sources(&crates, &mut files);
    let mut known = HashSet::new();
    for file in files {
        tests_in(&std::fs::read_to_string(file).unwrap(), &mut known);
    }

    let mut counted = [("Built", 0), ("Partial", 0), ("Not built", 0), ("Left out", 0)];
    let mut wrong = Vec::new();
    for line in page.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        if cells.len() < 8 || cells[1].parse::<u32>().is_err() {
            continue;
        }
        let (row, state, proof) = (cells[1], cells[3], cells[5]);
        match counted.iter_mut().find(|(name, _)| *name == state) {
            Some((_, n)) => *n += 1,
            None => wrong.push(format!("row {row}: unknown state {state:?}")),
        }
        let named: Vec<&str> = proof.split('`').skip(1).step_by(2).collect();
        if state == "Built" && named.is_empty() {
            wrong.push(format!("row {row}: built, with no test"));
        }
        for test in named {
            if !known.contains(test) {
                wrong.push(format!("row {row}: no test called {test}"));
            }
        }
    }
    let total: usize = counted.iter().map(|(_, n)| n).sum();
    let summary = format!(
        "**{total} rows: {} built, {} partial, {} not built, {} left out on purpose.**",
        counted[0].1, counted[1].1, counted[2].1, counted[3].1
    );
    if !page.contains(&summary) {
        wrong.push(format!("the totals should read {summary}"));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
