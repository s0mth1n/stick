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
/// A Kani proof counts as a test: `cargo kani` checks it.
fn tests_in(source: &str, into: &mut HashSet<String>) {
    let mut marked = false;
    for line in source.lines().map(str::trim) {
        if line.starts_with("#[test") || line.starts_with("#[tokio::test") || line.starts_with("#[kani::proof") {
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

/// The same for the vision checklist: a ticked rule names at least one test,
/// and every test it names exists. A rule left unticked says why in its line.
#[test]
fn every_ticked_vision_rule_names_tests_that_exist() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let list = std::fs::read_to_string(crates.join("../VISION_CHECKLIST.md")).unwrap();
    let mut files = Vec::new();
    sources(&crates, &mut files);
    let mut known = HashSet::new();
    for file in files {
        tests_in(&std::fs::read_to_string(file).unwrap(), &mut known);
    }
    let mut wrong = Vec::new();
    let mut ticked = 0;
    let mut rule = String::new();
    let mut is_ticked = false;
    for line in list.lines() {
        if let Some(rest) = line.strip_prefix("- [x] ") {
            rule = rest.split_whitespace().next().unwrap_or("").to_string();
            is_ticked = true;
            ticked += 1;
            continue;
        }
        if line.starts_with("- [ ] ") {
            rule = line[6..].split_whitespace().next().unwrap_or("").to_string();
            is_ticked = false;
            continue;
        }
        let Some(proof) = line.split("test:").nth(1).filter(|_| is_ticked) else { continue };
        // drop notes in brackets, then take each name's last path part
        let mut plain = String::new();
        let mut depth = 0;
        for c in proof.chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ if depth == 0 => plain.push(c),
                _ => {}
            }
        }
        let names: Vec<String> = plain
            .split([',', ';'])
            .filter_map(|p| {
                let last = p.trim().rsplit("::").next()?.trim();
                let word: String = last.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                (word.len() > 3 && word == last && word != "tests" && !word.contains('.')).then_some(word)
            })
            .collect();
        if names.is_empty() && !plain.contains("::tests") {
            wrong.push(format!("{rule}: ticked with no test named"));
        }
        for n in names {
            if !known.contains(&n) {
                wrong.push(format!("{rule}: no test called {n}"));
            }
        }
    }
    assert!(ticked > 0, "the checklist was not read");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The page of what has been tested may only name tests that exist, so it
/// cannot claim a check that was renamed or taken out.
#[test]
fn every_test_the_tested_page_names_exists() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let page = std::fs::read_to_string(crates.join("../../docs/TESTED.md")).unwrap();
    let mut files = Vec::new();
    sources(&crates, &mut files);
    let mut known = HashSet::new();
    for file in files {
        tests_in(&std::fs::read_to_string(file).unwrap(), &mut known);
    }
    let named: Vec<&str> = page
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|t| {
            t.matches('_').count() >= 2 && t.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
        .collect();
    assert!(named.len() >= 20, "the page names only {} tests", named.len());
    let missing: Vec<&&str> = named.iter().filter(|t| !known.contains(**t)).collect();
    assert!(missing.is_empty(), "no such tests: {missing:?}");
}
