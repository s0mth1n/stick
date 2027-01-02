//! The feeds he follows and, for each, the ids of the items he has already
//! been shown, so a digest never repeats one. Created on open like the app
//! tables, without a schema version bump.

use crate::SqliteStore;
use rusqlite::{params, Connection, OptionalExtension};
use stick_core::{FeedRow, StoreError};

/// Item ids kept per feed; older ones are dropped (a feed shows far fewer).
pub const SEEN_PER_FEED: i64 = 1000;

pub const FEEDS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS feeds (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  url TEXT NOT NULL UNIQUE,
  title TEXT NOT NULL DEFAULT '',
  site TEXT NOT NULL DEFAULT '',
  added REAL NOT NULL DEFAULT 0,
  last_checked REAL NOT NULL DEFAULT 0,
  failures INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS feed_seen (
  feed_id INTEGER NOT NULL,
  item_id TEXT NOT NULL,
  seen REAL NOT NULL DEFAULT 0,
  PRIMARY KEY (feed_id, item_id)
);
"#;

fn sql(e: rusqlite::Error) -> StoreError {
    StoreError::Sqlite(e.to_string())
}

pub fn ensure_tables(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(FEEDS_SCHEMA).map_err(sql)
}

impl SqliteStore {
    pub(crate) fn feed_add_impl(
        &self,
        url: &str,
        title: &str,
        site: &str,
        now: f64,
    ) -> Result<(i64, bool), StoreError> {
        self.with_conn(|c| {
            if let Some(id) =
                c.query_row("SELECT id FROM feeds WHERE url=?1", [url], |r| r.get::<_, i64>(0)).optional().map_err(sql)?
            {
                c.execute(
                    "UPDATE feeds SET title=CASE WHEN ?2<>'' THEN ?2 ELSE title END, site=CASE WHEN ?3<>'' THEN ?3 ELSE site END WHERE id=?1",
                    params![id, title, site],
                )
                .map_err(sql)?;
                return Ok((id, false));
            }
            c.execute("INSERT INTO feeds(url, title, site, added) VALUES (?1, ?2, ?3, ?4)", params![url, title, site, now])
                .map_err(sql)?;
            Ok((c.last_insert_rowid(), true))
        })
    }

    pub(crate) fn feeds_list_impl(&self) -> Result<Vec<FeedRow>, StoreError> {
        self.with_conn(|c| {
            let mut st = c
                .prepare("SELECT id, url, title, site, added, last_checked, failures FROM feeds ORDER BY id")
                .map_err(sql)?;
            let rows = st
                .query_map([], |r| {
                    Ok(FeedRow {
                        id: r.get(0)?,
                        url: r.get(1)?,
                        title: r.get(2)?,
                        site: r.get(3)?,
                        added: r.get(4)?,
                        last_checked: r.get(5)?,
                        failures: r.get(6)?,
                    })
                })
                .map_err(sql)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(sql)
        })
    }

    pub(crate) fn feed_remove_impl(&self, id: i64) -> Result<bool, StoreError> {
        self.with_conn(|c| {
            c.execute("DELETE FROM feed_seen WHERE feed_id=?1", [id]).map_err(sql)?;
            Ok(c.execute("DELETE FROM feeds WHERE id=?1", [id]).map_err(sql)? > 0)
        })
    }

    pub(crate) fn feed_unseen_impl(&self, feed_id: i64, ids: &[String]) -> Result<Vec<String>, StoreError> {
        self.with_conn(|c| {
            let mut st = c.prepare("SELECT 1 FROM feed_seen WHERE feed_id=?1 AND item_id=?2").map_err(sql)?;
            let mut out = Vec::new();
            for id in ids {
                if !st.exists(params![feed_id, id]).map_err(sql)? && !out.contains(id) {
                    out.push(id.clone());
                }
            }
            Ok(out)
        })
    }

    pub(crate) fn feed_mark_seen_impl(&self, feed_id: i64, ids: &[String], now: f64) -> Result<(), StoreError> {
        self.with_conn(|c| {
            for id in ids {
                c.execute(
                    "INSERT OR IGNORE INTO feed_seen(feed_id, item_id, seen) VALUES (?1, ?2, ?3)",
                    params![feed_id, id, now],
                )
                .map_err(sql)?;
            }
            c.execute(
                "DELETE FROM feed_seen WHERE feed_id=?1 AND rowid NOT IN (SELECT rowid FROM feed_seen WHERE feed_id=?1 ORDER BY seen DESC, rowid DESC LIMIT ?2)",
                params![feed_id, SEEN_PER_FEED],
            )
            .map_err(sql)?;
            Ok(())
        })
    }

    pub(crate) fn feed_checked_impl(&self, feed_id: i64, ok: bool, now: f64) -> Result<(), StoreError> {
        self.with_conn(|c| {
            let sql_text = if ok {
                "UPDATE feeds SET last_checked=?2, failures=0 WHERE id=?1"
            } else {
                "UPDATE feeds SET last_checked=?2, failures=failures+1 WHERE id=?1"
            };
            c.execute(sql_text, params![feed_id, now]).map_err(sql)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use stick_core::Store;

    #[test]
    fn feeds_are_kept_with_the_items_already_shown() {
        let d = std::env::temp_dir().join(format!("stick-feeds-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let store = crate::SqliteStore::open(&d).unwrap();
        let (id, new) = store.feed_add("https://a.example/feed.xml", "A", "https://a.example/", 1.0).unwrap();
        assert!(new);
        let (again, new) = store.feed_add("https://a.example/feed.xml", "A blog", "", 2.0).unwrap();
        assert_eq!((again, new), (id, false));
        let rows = store.feeds_list().unwrap();
        assert_eq!((rows.len(), rows[0].title.as_str(), rows[0].site.as_str()), (1, "A blog", "https://a.example/"));
        let ids: Vec<String> = ["x", "y", "z"].iter().map(|s| s.to_string()).collect();
        store.feed_mark_seen(id, &ids[..2], 3.0).unwrap();
        assert_eq!(store.feed_unseen(id, &ids).unwrap(), ["z"]);
        store.feed_checked(id, false, 4.0).unwrap();
        assert_eq!(store.feeds_list().unwrap()[0].failures, 1);
        store.feed_checked(id, true, 5.0).unwrap();
        assert_eq!(store.feeds_list().unwrap()[0].failures, 0);
        assert!(store.feed_remove(id).unwrap());
        assert!(store.feeds_list().unwrap().is_empty());
        // a feed followed again starts with nothing seen
        let (id2, _) = store.feed_add("https://a.example/feed.xml", "A", "", 6.0).unwrap();
        assert_eq!(store.feed_unseen(id2, &ids).unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }
}
