//! The line he gets after a restart: why it stopped, how long it was gone,
//! and whether it keeps happening.

use std::path::Path;
use stick_agent::backonline;
use stick_core::traits::Store;
use stick_upkeep::{crashnote, unitrecord};

/// A clean stop shorter than this is a routine restart and is not announced.
pub const LONG_CLEAN_S: f64 = 300.0;
/// Unclean restarts are counted over this window, for "N in the last hour".
const RESTARTS_KEY: &str = "restart_ts";

/// Reads and clears what the last run left behind, and says what happened.
/// `unit` reads the service manager's record of the last exit; it is only
/// asked when the run was cut off and left no crash note. `server_boot` is
/// when the machine itself last started, if it can be read.
pub fn restart_line(
    store: &dyn Store,
    data_dir: &Path,
    now: f64,
    period: f64,
    server_boot: Option<f64>,
    unit: impl FnOnce() -> unitrecord::UnitRecord,
) -> Option<String> {
    let prev_exit = store.kv_get("prev_exit").ok().flatten().unwrap_or_default();
    let clean = crashnote::read_clean(data_dir);
    crashnote::clear_clean(data_dir);
    let crash = crashnote::read(data_dir);
    crashnote::clear(data_dir);
    let pulse = store.kv_get("alive_ts").ok().flatten();
    // until this run shuts down cleanly, the next one reads it as cut off
    let _ = store.kv_set("prev_exit", "killed");
    if prev_exit.is_empty() {
        return None;
    }
    if prev_exit != "clean" && clean.is_none() {
        let restarts = count_unclean_restart(store, now);
        let line = match crash {
            Some(note) => crashnote::line(&note, restarts),
            None => {
                let rec = unit();
                unitrecord::line(Some(&rec), restarts).unwrap_or_else(|_| unitrecord::killed_line(restarts))
            }
        };
        return Some(match backonline::downtime("killed", pulse.as_deref(), None, now, period) {
            Some((least, most)) => format!("{line} I was down for {}.", backonline::down_words(least, most)),
            None => line,
        });
    }
    // A clean stop is said only when it was away long enough to be noticed.
    let stop = clean?;
    let gap = now - stop.ts;
    if !(LONG_CLEAN_S..=backonline::MAX_GAP_S).contains(&gap) {
        return None;
    }
    let why = if server_boot.is_some_and(|b| b > stop.ts && b <= now) {
        "The server restarted, and I shut down cleanly before it went."
    } else {
        "I was stopped cleanly, by the service manager or someone on the server, not by a fault."
    };
    Some(format!("{why} I was down for {}.", backonline::phrase(gap)))
}

/// Records this unclean restart and returns how many fell in the last hour,
/// this one included.
fn count_unclean_restart(store: &dyn Store, now: f64) -> usize {
    let mut stamps: Vec<f64> = store
        .kv_get(RESTARTS_KEY)
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    stamps.retain(|t| now - t < 86_400.0 && *t <= now);
    stamps.push(now);
    let keep = stamps.len().saturating_sub(50);
    stamps.drain(..keep);
    if let Ok(s) = serde_json::to_string(&stamps) {
        let _ = store.kv_set(RESTARTS_KEY, &s);
    }
    stamps.iter().filter(|t| now - **t < 3600.0).count()
}

/// When this machine last started, from the kernel's own record.
pub fn server_boot_time() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    stat.lines()
        .find_map(|l| l.strip_prefix("btime "))
        .and_then(|v| v.trim().parse::<f64>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stick_store::SqliteStore;

    fn store(label: &str) -> (SqliteStore, std::path::PathBuf) {
        let p = std::env::temp_dir().join(format!("stick-restart-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        (SqliteStore::open(&p).unwrap(), p)
    }

    fn no_record() -> unitrecord::UnitRecord {
        unitrecord::UnitRecord::default()
    }

    const T: f64 = 1_766_000_000.0;

    #[test]
    fn a_long_clean_stop_says_why_and_how_long() {
        let (s, dir) = store("clean");
        s.kv_set("prev_exit", "clean").unwrap();
        crashnote::write_clean(&dir, "shutdown", T);
        let line = restart_line(&s, &dir, T + 7200.0, 60.0, Some(T + 30.0), no_record).unwrap();
        assert!(line.starts_with("The server restarted"), "{line}");
        assert!(line.contains("2 hours"), "{line}");

        s.kv_set("prev_exit", "clean").unwrap();
        crashnote::write_clean(&dir, "shutdown", T);
        let line = restart_line(&s, &dir, T + 1200.0, 60.0, Some(T - 9000.0), no_record).unwrap();
        assert!(line.starts_with("I was stopped cleanly"), "{line}");

        // a quick restart, such as an update, is not announced
        s.kv_set("prev_exit", "clean").unwrap();
        crashnote::write_clean(&dir, "shutdown", T);
        assert!(restart_line(&s, &dir, T + 40.0, 60.0, None, no_record).is_none());
        assert_eq!(s.kv_get("prev_exit").unwrap().as_deref(), Some("killed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restarts_that_keep_coming_are_counted_and_said() {
        let (s, dir) = store("count");
        let mut last = String::new();
        for i in 0..3 {
            s.kv_set("prev_exit", "killed").unwrap();
            s.kv_set("alive_ts", &format!("{}", T + i as f64 * 600.0 - 30.0)).unwrap();
            last = restart_line(&s, &dir, T + i as f64 * 600.0, 60.0, None, no_record).unwrap();
        }
        assert!(last.starts_with("I was killed from outside"), "{last}");
        assert!(last.contains("3 restarts in the last hour"), "{last}");
        // an hour later the count starts again
        s.kv_set("prev_exit", "killed").unwrap();
        let later = restart_line(&s, &dir, T + 9000.0, 60.0, None, no_record).unwrap();
        assert!(!later.contains("restarts in the last hour"), "{later}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
