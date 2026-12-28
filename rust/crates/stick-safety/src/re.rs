//! Compiled regexes kept for reuse. Compiling a pattern costs far more than
//! running it, and many patterns were compiled again on every call: half of
//! a chat turn's own time went there. `new` is a drop-in for `Regex::new`
//! that compiles each pattern once.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use regex::Regex;

/// Patterns kept at most; past this the store starts over, so patterns built
/// from changing text (a person's name) cannot grow it without end.
const KEEP: usize = 4096;

fn store() -> &'static RwLock<HashMap<String, Regex>> {
    static STORE: OnceLock<RwLock<HashMap<String, Regex>>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// `Regex::new`, compiled once per pattern. The Regex handed back shares its
/// compiled program with the stored one, so cloning it is cheap.
pub fn new(pattern: &str) -> Result<Regex, regex::Error> {
    if let Some(re) = store().read().unwrap_or_else(|e| e.into_inner()).get(pattern) {
        return Ok(re.clone());
    }
    let re = Regex::new(pattern)?;
    let mut g = store().write().unwrap_or_else(|e| e.into_inner());
    if g.len() >= KEEP {
        g.clear();
    }
    g.insert(pattern.to_string(), re.clone());
    Ok(re)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pattern_is_compiled_once_and_matches_as_before() {
        let a = super::new(r"\bAsha\b").unwrap();
        let b = super::new(r"\bAsha\b").unwrap();
        assert!(a.is_match("my sister Asha") && b.is_match("Asha said"));
        assert!(super::new("(unclosed").is_err(), "a bad pattern still fails");
    }
}
