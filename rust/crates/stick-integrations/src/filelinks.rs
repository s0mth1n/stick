//! A short-lived link to one file, for a file too big to send
//! (`backend/stick/filelinks.py`).
//!
//! Only the hash of the token is kept, the link names one file fixed when it
//! was made, and an expired link and an unknown one answer the same way.

use std::path::PathBuf;

use serde_json::{json, Value};
use stick_core::Store;

/// The app server's path for these links.
pub const PREFIX: &str = "/d/";
const KEY: &str = "dl_links";
const TTL_S: f64 = 3600.0;
const MAX_LINKS: usize = 50;

fn hash(token: &str) -> String {
    stick_safety::crypto::sha256(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn live(store: &dyn Store, now: f64) -> Vec<Value> {
    let raw = store.kv_get(KEY).ok().flatten().unwrap_or_default();
    let mut rows: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
    rows.retain(|r| r.get("exp").and_then(Value::as_f64).unwrap_or(0.0) > now);
    rows
}

/// The full address for `path`, good for an hour, or `None` without a public
/// address to put in front of it.
pub fn url(store: &dyn Store, base: &str, path: &std::path::Path, name: &str, now: f64) -> Option<String> {
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let token = stick_safety::crypto::random_hex(24).ok()?;
    let mut rows = live(store, now);
    rows.push(json!({"h": hash(&token), "path": path.to_str()?, "name": name, "made": now, "exp": now + TTL_S}));
    let from = rows.len().saturating_sub(MAX_LINKS);
    store.kv_set(KEY, &Value::from(rows.split_off(from)).to_string()).ok()?;
    Some(format!("{base}{PREFIX}{token}"))
}

/// The file and its name for a live token whose file is still there.
pub fn resolve(store: &dyn Store, token: &str, now: f64) -> Option<(PathBuf, String)> {
    if token.is_empty() {
        return None;
    }
    let want = hash(token);
    let row = live(store, now).into_iter().find(|r| r.get("h").and_then(Value::as_str) == Some(want.as_str()))?;
    let path = PathBuf::from(row.get("path")?.as_str()?);
    let name = row.get("name")?.as_str()?.to_string();
    path.is_file().then_some((path, name))
}

// ---------------------------------------------------------------- pages

/// The app server's path for a published page.
pub const PAGE_PREFIX: &str = "/p/";
const PAGE_KEY: &str = "page_links";
/// A page he asked for stays up for a month.
pub const PAGE_TTL_S: f64 = 30.0 * 86_400.0;
const MAX_PAGES: usize = 100;

fn live_pages(store: &dyn Store, now: f64) -> Vec<Value> {
    let raw = store.kv_get(PAGE_KEY).ok().flatten().unwrap_or_default();
    let mut rows: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
    rows.retain(|r| r.get("exp").and_then(Value::as_f64).unwrap_or(0.0) > now);
    rows
}

/// The address of a page made from `path` (an HTML file kept in his data
/// folder), good for a month, or `None` without a public address.
pub fn page_url(store: &dyn Store, base: &str, path: &std::path::Path, title: &str, now: f64) -> Option<String> {
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let token = stick_safety::crypto::random_hex(24).ok()?;
    let mut rows = live_pages(store, now);
    rows.push(json!({"h": hash(&token), "path": path.to_str()?, "name": title, "made": now, "exp": now + PAGE_TTL_S}));
    let from = rows.len().saturating_sub(MAX_PAGES);
    store.kv_set(PAGE_KEY, &Value::from(rows.split_off(from)).to_string()).ok()?;
    Some(format!("{base}{PAGE_PREFIX}{token}"))
}

/// The page file for a live page token.
pub fn resolve_page(store: &dyn Store, token: &str, now: f64) -> Option<PathBuf> {
    if token.is_empty() {
        return None;
    }
    let want = hash(token);
    let row = live_pages(store, now).into_iter().find(|r| r.get("h").and_then(Value::as_str) == Some(want.as_str()))?;
    let path = PathBuf::from(row.get("path")?.as_str()?);
    path.is_file().then_some(path)
}
