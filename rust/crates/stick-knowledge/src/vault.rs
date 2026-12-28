//! File-first knowledge pages under `<data>/vault`, ported from
//! `backend/stick/vault.py`. Git history is skipped (no git dependency in the
//! single-process Rust build); pages, facts, archive, scrub, recall and the
//! SQLite index are ported.

use crate::open_db;
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use stick_core::Store;

pub const KINDS: [&str; 5] = ["fact", "person", "project", "place", "topic"];

pub fn slugify(text: &str) -> String {
    let re = stick_safety::re::new(r"[^a-z0-9]+").unwrap();
    let low = text.to_lowercase();
    let s = re.replace_all(&low, "-");
    s.trim_matches('-').chars().take(60).collect()
}

fn yaml_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " "))
}

pub fn render(kind: &str, slug: &str, title: &str, tags: &[String], body: &str) -> String {
    let tag_s = if tags.is_empty() {
        "[]".to_string()
    } else {
        format!(
            "[{}]",
            tags.iter().map(|t| yaml_quote(t)).collect::<Vec<_>>().join(", ")
        )
    };
    format!(
        "---\nkind: {kind}\nslug: {}\ntitle: {}\ntags: {tag_s}\n---\n{}\n",
        yaml_quote(slug),
        yaml_quote(title),
        body.trim_matches('\n')
    )
}

#[derive(Debug, Clone, Default)]
pub struct Page {
    pub kind: String,
    pub slug: String,
    pub title: String,
    pub tags: Vec<String>,
    pub body: String,
}

pub fn parse(text: &str) -> Option<Page> {
    let t = text.replace("\r\n", "\n");
    let rest = t.strip_prefix("---\n")?;
    let (head, body) = rest.split_once("\n---\n")?;
    let mut meta = std::collections::HashMap::new();
    for ln in head.lines() {
        if let Some((k, v)) = ln.split_once(':') {
            let v = v.trim().trim_matches('"').to_string();
            meta.insert(k.trim().to_string(), v);
        }
    }
    let kind = meta.get("kind")?.clone();
    let slug = meta.get("slug")?.clone();
    let title = meta.get("title").cloned().unwrap_or_else(|| slug.clone());
    let tags = meta
        .get("tags")
        .map(|s| {
            s.trim_matches(|c| c == '[' || c == ']')
                .split(',')
                .map(|x| x.trim().trim_matches('"').to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Some(Page {
        kind,
        slug,
        title,
        tags,
        body: body.trim_matches('\n').to_string(),
    })
}

pub fn page_path(data_dir: &Path, kind: &str, slug: &str) -> PathBuf {
    data_dir.join("vault").join(kind).join(format!("{slug}.md"))
}

pub fn read(data_dir: &Path, kind: &str, slug: &str) -> Option<Page> {
    let raw = fs::read_to_string(page_path(data_dir, kind, slug)).ok()?;
    parse(&raw)
}

fn upsert_index(store: &dyn Store, kind: &str, slug: &str, title: &str, text: &str, now: f64) {
    let Ok(conn) = open_db(store) else { return };
    let _ = conn.execute(
        "INSERT INTO vault_pages(kind, slug, title, rev, updated) VALUES (?,?,?,?,?) \
         ON CONFLICT(kind, slug) DO UPDATE SET title=excluded.title, rev=excluded.rev, updated=excluded.updated",
        rusqlite::params![kind, slug, title, 1i64, now],
    );
    let refid = format!("{kind}/{slug}");
    let _ = conn.execute(
        "DELETE FROM vault_fts WHERE source='vault' AND ref=?",
        rusqlite::params![refid],
    );
    let body_for_fts = format!("{title}\n{text}");
    let _ = conn.execute(
        "INSERT INTO vault_fts(source, ref, text) VALUES ('vault', ?, ?)",
        rusqlite::params![refid, body_for_fts],
    );
}

pub fn write(
    store: &dyn Store,
    kind: &str,
    slug: &str,
    title: &str,
    tags: &[String],
    body: &str,
    now: f64,
) -> Result<PathBuf, String> {
    if !KINDS.contains(&kind) {
        return Err(format!("kind must be one of {}", KINDS.join(", ")));
    }
    let slug = slugify(slug);
    if slug.is_empty() {
        return Err("slug is empty".to_string());
    }
    let data_dir = store.data_dir();
    let p = page_path(data_dir, kind, &slug);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let rendered = render(kind, &slug, title, tags, body);
    // the page as it was is kept, so an earlier version can be put back
    if let Ok(old) = fs::read_to_string(&p) {
        if old != rendered {
            keep_version(data_dir, kind, &slug, &old, now);
        }
    }
    fs::write(&p, &rendered).map_err(|e| e.to_string())?;
    upsert_index(store, kind, &slug, title, &rendered, now);
    Ok(p)
}

/// Versions kept of one page; older ones are dropped.
pub const VERSIONS_KEPT: usize = 20;

fn history_dir(data_dir: &Path, kind: &str, slug: &str) -> PathBuf {
    data_dir.join("vault").join(".history").join(kind).join(slug)
}

fn keep_version(data_dir: &Path, kind: &str, slug: &str, text: &str, now: f64) {
    let dir = history_dir(data_dir, kind, slug);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut stamp = (now * 1000.0) as i64;
    while dir.join(format!("{stamp}.md")).exists() {
        stamp += 1;
    }
    let _ = fs::write(dir.join(format!("{stamp}.md")), text);
    for old in versions(data_dir, kind, slug).into_iter().skip(VERSIONS_KEPT) {
        let _ = fs::remove_file(old);
    }
}

/// Earlier versions of a page, newest first.
pub fn versions(data_dir: &Path, kind: &str, slug: &str) -> Vec<PathBuf> {
    let mut found: Vec<(i64, PathBuf)> = fs::read_dir(history_dir(data_dir, kind, slug))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let stamp = p.file_stem()?.to_str()?.parse::<i64>().ok()?;
                    Some((stamp, p))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Puts back the version `back` steps before the current one (1 = the one
/// just before). The page as it is now is kept too, so this can be undone.
pub fn restore(store: &dyn Store, kind: &str, slug: &str, back: usize, now: f64) -> Result<String, String> {
    let all = versions(store.data_dir(), kind, slug);
    if back == 0 || back > all.len() {
        return Err(format!(
            "{kind}/{slug} has {} earlier version{}",
            all.len(),
            if all.len() == 1 { "" } else { "s" }
        ));
    }
    let raw = fs::read_to_string(&all[back - 1]).map_err(|e| e.to_string())?;
    let page = parse(&raw).ok_or_else(|| "that version could not be read".to_string())?;
    write(store, kind, slug, &page.title, &page.tags, &page.body, now)?;
    Ok(format!("{kind}/{slug}"))
}

/// Add one fact bullet to the owner's facts page under a dated heading.
pub fn append_fact(store: &dyn Store, text: &str, now: f64, tz: &str) -> Result<String, String> {
    let fact = text.trim();
    if fact.is_empty() {
        return Err("empty fact".to_string());
    }
    if crate::looks_secret(fact) {
        return Err("never store secrets in the vault".to_string());
    }
    let day = crate::owner_day(now, tz);
    let existing = read(store.data_dir(), "fact", "owner").unwrap_or(Page {
        kind: "fact".to_string(),
        slug: "owner".to_string(),
        title: "Owner facts".to_string(),
        tags: Vec::new(),
        body: String::new(),
    });
    let bullet = format!("- {fact} ({} {})", crate::owner_day(now, tz), crate::owner_day(now, tz));
    let _ = bullet;
    let line = format!("- {fact} [{}]", day);
    let mut body = existing.body.clone();
    if !body.lines().any(|l| l.trim() == format!("- {fact}").trim()) {
        body = if body.trim().is_empty() {
            line
        } else {
            format!("{}\n{}", body.trim_end(), line)
        };
    }
    write(
        store,
        "fact",
        "owner",
        &existing.title,
        &existing.tags,
        &body,
        now,
    )?;
    Ok(store
        .data_dir()
        .join("vault")
        .join("fact")
        .join("owner.md")
        .display()
        .to_string())
}

/// Whether a page line is the bullet for this fact: "- fact" or "- fact [day]".
/// A longer fact that only starts with the same words is a different fact.
fn is_fact_line(line: &str, needle: &str) -> bool {
    let Some(rest) = line.trim().strip_prefix("- ") else {
        return false;
    };
    let rest = rest.to_lowercase();
    let Some(after) = rest.strip_prefix(needle) else {
        return false;
    };
    let after = after.trim();
    after.is_empty() || (after.starts_with('[') && after.ends_with(']'))
}

/// Mark a per-fact archive note and move a page out of active recall.
pub fn archive_fact(store: &dyn Store, fact: &str, now: f64) -> usize {
    let Some(mut page) = read(store.data_dir(), "fact", "owner") else {
        return 0;
    };
    let needle = fact.trim().to_lowercase();
    if needle.is_empty() {
        return 0;
    }
    let before: Vec<&str> = page.body.split('\n').collect();
    let kept: Vec<&str> = before
        .iter()
        .copied()
        .filter(|l| !is_fact_line(l, &needle))
        .collect();
    let n = before.len() - kept.len();
    if n > 0 {
        page.body = kept.join("\n");
        let _ = write(
            store,
            "fact",
            &page.slug,
            &page.title,
            &page.tags,
            &page.body,
            now,
        );
    }
    n
}

/// Remove every line in the vault containing a secret-looking value or the
/// query (forgotten facts). Returns files changed.
pub fn scrub(store: &dyn Store, query: &str) -> usize {
    let base = store.data_dir().join("vault");
    let q = query.trim().to_lowercase();
    let mut changed = 0;
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().and_then(|s| s.to_str()) == Some("md") {
                    out.push(p);
                }
            }
        }
    }
    let mut files = Vec::new();
    walk(&base, &mut files);
    for f in files {
        let Ok(raw) = fs::read_to_string(&f) else { continue };
        let Some(page) = parse(&raw) else { continue };
        let kept: Vec<&str> = page
            .body
            .split('\n')
            .filter(|l| {
                if crate::looks_secret(l) {
                    return false;
                }
                if q.chars().count() >= 3 && l.to_lowercase().contains(&q) {
                    return false;
                }
                true
            })
            .collect();
        if kept.len() != page.body.split('\n').count() {
            let new_page = render(&page.kind, &page.slug, &page.title, &page.tags, &kept.join("\n"));
            if fs::write(&f, new_page).is_ok() {
                changed += 1;
            }
        }
    }
    changed
}

/// Search the vault index; returns bullets/pages matching the query.
pub fn search(store: &dyn Store, query: &str, limit: usize) -> Vec<serde_json::Value> {
    let Ok(conn) = open_db(store) else { return Vec::new() };
    let terms: Vec<String> = stick_safety::re::new(r"[A-Za-z0-9]{2,}")
        .unwrap()
        .find_iter(query)
        .map(|m| format!("\"{}\"*", m.as_str().replace('"', "")))
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let q = terms.join(" OR ");
    let Ok(mut stmt) = conn.prepare(
        "SELECT source, ref, text, bm25(vault_fts) FROM vault_fts WHERE vault_fts MATCH ? ORDER BY bm25(vault_fts) LIMIT ?",
    ) else {
        return Vec::new();
    };
    stmt.query_map(rusqlite::params![q, limit as i64], |r| {
        Ok(serde_json::json!({
            "source": r.get::<_, String>(0)?,
            "ref": r.get::<_, String>(1)?,
            "text": r.get::<_, String>(2)?,
            "score": r.get::<_, f64>(3)?,
        }))
    })
    .map(|rows| rows.filter_map(Result::ok).collect())
    .unwrap_or_default()
}

pub fn list_pages(store: &dyn Store, kind: Option<&str>) -> Vec<serde_json::Value> {
    let Ok(conn) = open_db(store) else { return Vec::new() };
    let sql = if kind.is_some() {
        "SELECT kind, slug, title, rev, updated FROM vault_pages WHERE kind=? ORDER BY updated DESC"
    } else {
        "SELECT kind, slug, title, rev, updated FROM vault_pages ORDER BY updated DESC"
    };
    let map_row = |r: &rusqlite::Row<'_>| {
        Ok(serde_json::json!({
            "kind": r.get::<_, String>(0)?,
            "slug": r.get::<_, String>(1)?,
            "title": r.get::<_, Option<String>>(2)?,
            "rev": r.get::<_, Option<i64>>(3)?,
            "updated": r.get::<_, f64>(4)?,
        }))
    };
    if let Some(k) = kind {
        let Ok(mut stmt) = conn.prepare(sql) else { return Vec::new() };
        stmt.query_map(rusqlite::params![k], map_row)
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    } else {
        let Ok(mut stmt) = conn.prepare(sql) else { return Vec::new() };
        stmt.query_map([], map_row)
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }
}

/// Pages mentioning the query in title or body; used for recall.
pub fn page_recall(data_dir: &Path, query: &str, limit: usize) -> Vec<String> {
    let terms: std::collections::HashSet<String> = stick_safety::re::new(r"(?i)[a-z0-9]{3,}")
        .unwrap()
        .find_iter(query)
        .map(|m| m.as_str().to_lowercase())
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut stack = vec![data_dir.join("vault")];
    let mut files = Vec::new();
    while let Some(dir) = stack.pop() {
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    // earlier versions are history, not what he knows now
                    if p.file_name().and_then(|n| n.to_str()) != Some(".history") {
                        stack.push(p);
                    }
                } else if p.extension().and_then(|s| s.to_str()) == Some("md") {
                    files.push(p);
                }
            }
        }
    }
    files.sort();
    for f in files {
        let Ok(raw) = fs::read_to_string(&f) else { continue };
        let Some(page) = parse(&raw) else { continue };
        let low = format!("{} {}", page.title, page.body).to_lowercase();
        let hit = terms.iter().any(|t| low.contains(t));
        if hit {
            out.push(format!("{} ({}): {}", page.title, page.kind, page.body.chars().take(500).collect::<String>()));
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// One-hop related pages: bullets mentioning another page's title or slug.
pub fn subgraph(store: &dyn Store, kind: &str, slug: &str, limit: usize) -> Vec<serde_json::Value> {
    let Some(page) = read(store.data_dir(), kind, slug) else {
        return Vec::new();
    };
    let all = list_pages(store, None);
    let low = format!("{} {}", page.title, page.body).to_lowercase();
    all.into_iter()
        .filter(|p| {
            let k = p["kind"].as_str().unwrap_or("");
            let s = p["slug"].as_str().unwrap_or("");
            if k == kind && s == slug {
                return false;
            }
            let t = p["title"].as_str().unwrap_or(s).to_lowercase();
            !t.is_empty() && low.contains(&t)
        })
        .take(limit)
        .collect()
}

/// Route a fact to a person/project/topic page when named, otherwise the
/// owner fact page.
pub fn route(text: &str) -> (&'static str, String) {
    let low = text.to_lowercase();
    for (kind, label) in [("person", "person"), ("project", "project"), ("topic", "topic")] {
        let re = stick_safety::re::new(&format!(r"(?i)\b{label}\s+([A-Za-z][A-Za-z0-9 _-]{{1,40}})")).unwrap();
        if let Some(c) = re.captures(text) {
            let slug = slugify(&c[1]);
            if !slug.is_empty() {
                return (kind, slug);
            }
        }
        let _ = low;
    }
    ("fact", "owner".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(label: &str) -> (stick_store::SqliteStore, PathBuf) {
        let p = std::env::temp_dir().join(format!(
            "stick-knowledge-vault-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&p);
        let s = stick_store::SqliteStore::open(&p).unwrap();
        (s, p)
    }

    #[test]
    fn vault_slug_render_parse_write_facts_search_scrub_archive() {
        assert_eq!(slugify("  Flight to Goa!! 2026 "), "flight-to-goa-2026");
        let html = render("person", "asha", "Asha", &["friend".into()], "Likes tea\n");
        let page = parse(&html).unwrap();
        assert_eq!(page.title, "Asha");
        assert_eq!(page.tags, vec!["friend".to_string()]);
        let (s, dir) = store("main");
        write(&s, "fact", "owner", "Owner facts", &[], "seed", 100.0).unwrap();
        assert!(read(&dir, "fact", "owner").unwrap().body.contains("seed"));
        assert!(write(&s, "bogus", "x", "X", &[], "b", 1.0).is_err());
        let path = append_fact(&s, "prefers aisle seats", 1_766_000_000.0, "UTC").unwrap();
        assert!(Path::new(&path).exists());
        assert!(append_fact(&s, "sk-live-abcdef1234567890", 1.0, "UTC").is_err());
        let p = read(&dir, "fact", "owner").unwrap();
        assert!(p.body.contains("prefers aisle seats"));
        assert!(p.body.contains("2025-12-17"));
        let hits = search(&s, "aisle seats", 5);
        assert!(!hits.is_empty());
        assert_eq!(subgraph(&s, "fact", "owner", 5).len(), 0);
        // scrub drops a secret line
        let bad = format!("{}\n- token sk-live-abcdef1234567890", p.body);
        write(&s, "fact", "owner", "Owner facts", &[], &bad, 2.0).unwrap();
        assert_eq!(scrub(&s, ""), 1);
        assert!(!fs::read_to_string(page_path(&dir, "fact", "owner")).unwrap().contains("sk-live"));
        let longer = format!("{}\n- prefers aisle seats on long flights", read(&dir, "fact", "owner").unwrap().body);
        write(&s, "fact", "owner", "Owner facts", &[], &longer, 2.5).unwrap();
        assert_eq!(archive_fact(&s, "prefers aisle seats", 3.0), 1);
        assert!(read(&dir, "fact", "owner").unwrap().body.contains("on long flights"));
        assert_eq!(archive_fact(&s, "Prefers aisle seats on long flights", 3.0), 1);
        assert!(!read(&dir, "fact", "owner").unwrap().body.contains("aisle"));
        let rec = page_recall(&dir, "aisle", 5);
        assert!(rec.is_empty());
        // every overwrite above left the page as it was
        assert!(!versions(&dir, "fact", "owner").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_page_keeps_its_earlier_versions_and_one_can_be_put_back() {
        let (s, dir) = store("history");
        write(&s, "person", "asha", "Asha", &[], "- likes tea", 1.0).unwrap();
        write(&s, "person", "asha", "Asha", &[], "- likes coffee", 2.0).unwrap();
        write(&s, "person", "asha", "Asha", &[], "- likes coffee", 3.0).unwrap();
        assert_eq!(versions(&dir, "person", "asha").len(), 1, "an unchanged write is no new version");
        assert_eq!(restore(&s, "person", "asha", 1, 4.0).unwrap(), "person/asha");
        assert!(read(&dir, "person", "asha").unwrap().body.contains("likes tea"));
        // the restore itself can be undone
        restore(&s, "person", "asha", 1, 5.0).unwrap();
        assert!(read(&dir, "person", "asha").unwrap().body.contains("likes coffee"));
        assert!(restore(&s, "person", "asha", 9, 6.0).unwrap_err().contains("earlier version"));
        // old versions are not read as what he knows now, and forgetting reaches them
        assert!(page_recall(&dir, "tea", 5).is_empty());
        assert!(scrub(&s, "tea") >= 1);
        for v in versions(&dir, "person", "asha") {
            assert!(!fs::read_to_string(v).unwrap().contains("tea"));
        }
        for i in 0..30 {
            write(&s, "person", "asha", "Asha", &[], &format!("- note {i}"), 10.0 + i as f64).unwrap();
        }
        assert_eq!(versions(&dir, "person", "asha").len(), VERSIONS_KEPT);
        let _ = fs::remove_dir_all(&dir);
    }
}
