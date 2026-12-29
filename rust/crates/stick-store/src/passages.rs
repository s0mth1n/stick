//! His past conversation, cut into short passages and searched two ways: by
//! the words (BM25) and, when a model is loaded, by meaning. The two rankings
//! are merged, so a passage either one is sure of comes through.
//!
//! Only his own chat is indexed. A passage outlives the folding of its message
//! into the archive, and goes when retention or "forget" takes the message.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use stick_core::{Passage, StoreError};

use crate::embed::{self, Embedder};
use crate::ftsquery;
use crate::SqliteStore;

/// The session his own conversation is kept under.
pub const OWNER_SESSION: &str = "chat";
/// About this many characters a passage; a long message makes several.
const PASSAGE_CHARS: usize = 600;
const MOST_PASSAGES: usize = 60;
/// How deep each ranking is read before the two are merged.
const DEPTH: usize = 100;
// The next three were chosen on every second question of LongMemEval and
// LoCoMo and checked on the others (`examples/recall_bench.rs`).
/// Reciprocal rank fusion: a lane adds 1 / (RRF + rank).
const RRF: f64 = 30.0;
/// How much the meaning lane counts beside the word lane.
const MEANING: f64 = 0.25;
/// What a matching message lends to the one said just before or after it.
const NEIGHBOUR: f64 = 0.1;
/// Below this likeness a passage sharing no word with the question is noise.
const ALIKE: f32 = 0.35;

const COMMON: &[&str] = &[
    "a",
    "about",
    "after",
    "again",
    "all",
    "also",
    "am",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "between",
    "both",
    "but",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "during",
    "each",
    "for",
    "from",
    "further",
    "had",
    "has",
    "have",
    "having",
    "he",
    "her",
    "here",
    "hers",
    "him",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "just",
    "me",
    "more",
    "most",
    "my",
    "no",
    "nor",
    "not",
    "now",
    "of",
    "off",
    "on",
    "once",
    "only",
    "or",
    "other",
    "our",
    "out",
    "over",
    "own",
    "same",
    "she",
    "should",
    "so",
    "some",
    "such",
    "than",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "through",
    "to",
    "too",
    "under",
    "until",
    "up",
    "very",
    "was",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "whom",
    "why",
    "will",
    "with",
    "would",
    "you",
    "your",
    "tell",
    "told",
    "remind",
    "remember",
    "please",
    "previous",
    "conversation",
    "chat",
    "earlier",
    "mentioned",
    // Small talk, in English and Hinglish: nothing to look up.
    "ok",
    "okay",
    "thanks",
    "thank",
    "hi",
    "hey",
    "hello",
    "yes",
    "yeah",
    "yep",
    "sure",
    "cool",
    "nice",
    "great",
    "good",
    "fine",
    "lol",
    "haha",
    "bro",
    "got",
    "done",
    "hai",
    "haan",
    "nahi",
    "kya",
    "ka",
    "ki",
    "ko",
    "se",
    "mein",
    "aur",
    "bhai",
    "yaar",
    "acha",
    "achha",
    "theek",
];

/// Cut at line and sentence ends, packing up to a passage's length.
fn cut(text: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    let mut length = 0;
    for sentence in text.split_inclusive(['\n', '.', '!', '?', '।']) {
        let words = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
        if words.is_empty() {
            continue;
        }
        let chars: Vec<char> = words.chars().collect();
        for part in chars.chunks(PASSAGE_CHARS) {
            if length > 0 && length + part.len() > PASSAGE_CHARS {
                pieces.push(std::mem::take(&mut current));
                length = 0;
            }
            if length > 0 {
                current.push(' ');
            }
            current.extend(part);
            length += part.len() + 1;
        }
        if pieces.len() >= MOST_PASSAGES {
            return pieces;
        }
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

fn sql(e: rusqlite::Error) -> StoreError {
    StoreError::Sqlite(e.to_string())
}

/// Put one of his messages in the index.
pub(crate) fn index(
    c: &Connection,
    model: Option<&Embedder>,
    message_id: i64,
    role: &str,
    content: &str,
    ts: f64,
) -> Result<(), StoreError> {
    let mut stmt =
        c.prepare_cached("INSERT INTO passages(message_id, role, ts, text, v) VALUES (?, ?, ?, ?, ?)").map_err(sql)?;
    for text in cut(content) {
        let vector = model.and_then(|m| m.embed(&text)).map(|v| embed::pack(&v));
        stmt.execute(params![message_id, role, ts, text, vector]).map_err(sql)?;
    }
    Ok(())
}

/// Index whatever of his chat is not indexed yet: an older database, or a
/// model that has just been added.
fn catch_up(c: &Connection, model: Option<&Embedder>) -> Result<usize, StoreError> {
    let missing: Vec<(i64, String, String, f64)> = c
        .prepare_cached(
            "SELECT id, role, content, ts FROM messages WHERE session=?1 AND id NOT IN (SELECT message_id FROM passages)
             UNION ALL
             SELECT COALESCE(origin_id, -id), role, content, ts FROM history_archive
             WHERE session=?1 AND COALESCE(origin_id, -id) NOT IN (SELECT message_id FROM passages)",
        )
        .map_err(sql)?
        .query_map([OWNER_SESSION], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(sql)?
        .filter_map(Result::ok)
        .collect();
    for (id, role, content, ts) in &missing {
        index(c, model, *id, role, content, *ts)?;
    }
    if let Some(model) = model {
        // Also read again what another model, of another size, had read.
        let size = model.embed("a").map_or(0, |v| v.len() as i64);
        let unread: Vec<(i64, String)> = c
            .prepare_cached("SELECT id, text FROM passages WHERE text != '' AND (v IS NULL OR length(v) != ?)")
            .map_err(sql)?
            .query_map([size], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?
            .filter_map(Result::ok)
            .collect();
        let mut set = c.prepare_cached("UPDATE passages SET v=? WHERE id=?").map_err(sql)?;
        for (id, text) in unread {
            if let Some(v) = model.embed(&text) {
                set.execute(params![embed::pack(&v), id]).map_err(sql)?;
            }
        }
    }
    Ok(missing.len())
}

/// Passages whose message is gone for good.
pub(crate) fn drop_orphans(c: &Connection) -> Result<(), StoreError> {
    c.execute(
        "DELETE FROM passages WHERE message_id NOT IN (SELECT id FROM messages)
         AND message_id NOT IN (SELECT COALESCE(origin_id, -id) FROM history_archive)",
        [],
    )
    .map(|_| ())
    .map_err(sql)
}

/// What he asked to be forgotten is taken out of the index, so it is never
/// brought back into a later prompt.
pub(crate) fn forget(c: &Connection, phrase: &str, words: &[String]) -> Result<(), StoreError> {
    let phrase = phrase.trim().to_lowercase();
    if phrase.is_empty() {
        return Ok(());
    }
    let gone: Vec<i64> = c
        .prepare_cached("SELECT id, text FROM passages")
        .map_err(sql)?
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(sql)?
        .filter_map(Result::ok)
        .filter(|(_, text)| {
            let low = text.to_lowercase();
            low.contains(&phrase) || (!words.is_empty() && words.iter().all(|w| low.contains(w.as_str())))
        })
        .map(|(id, _)| id)
        .collect();
    // An empty row is left in its place, so that the next start does not read
    // the message in again.
    let mut blank = c
        .prepare_cached(
            "INSERT INTO passages(message_id, role, ts, text) SELECT message_id, role, ts, '' FROM passages WHERE id=?",
        )
        .map_err(sql)?;
    let mut remove = c.prepare_cached("DELETE FROM passages WHERE id=?").map_err(sql)?;
    for id in gone {
        blank.execute([id]).map_err(sql)?;
        remove.execute([id]).map_err(sql)?;
    }
    Ok(())
}

/// `recent` of his newest messages are left out: the prompt already has them.
fn search(
    c: &Connection,
    model: Option<&Embedder>,
    query: &str,
    limit: usize,
    recent: usize,
) -> Result<Vec<Passage>, StoreError> {
    let newest: i64 = if recent == 0 {
        i64::MAX
    } else {
        let before: Option<i64> = c
            .query_row(
                "SELECT id FROM messages WHERE session=? ORDER BY id DESC LIMIT 1 OFFSET ?",
                params![OWNER_SESSION, recent as i64],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        match before {
            Some(id) => id,
            // Everything said is still in front of the model.
            None => return Ok(Vec::new()),
        }
    };
    let words: Vec<String> =
        ftsquery::terms(query, 48).into_iter().filter(|w| !COMMON.contains(&w.to_lowercase().as_str())).collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let mut score: HashMap<i64, f64> = HashMap::new();
    {
        let found: Vec<i64> = c
            .prepare_cached(
                "SELECT p.id FROM passages_fts JOIN passages p ON p.id = passages_fts.rowid
                 WHERE passages_fts MATCH ? AND p.message_id <= ? ORDER BY bm25(passages_fts) LIMIT ?",
            )
            .map_err(sql)?
            .query_map(params![ftsquery::join(&words), newest, DEPTH as i64], |r| r.get(0))
            .map_err(sql)?
            .filter_map(Result::ok)
            .collect();
        for (rank, id) in found.into_iter().enumerate() {
            *score.entry(id).or_default() += 1.0 / (RRF + rank as f64);
        }
    }
    if let Some(q) = model.and_then(|m| m.embed(query)) {
        let mut near: Vec<(f32, i64)> = Vec::new();
        let mut stmt =
            c.prepare_cached("SELECT id, v FROM passages WHERE v IS NOT NULL AND message_id <= ?").map_err(sql)?;
        let mut rows = stmt.query([newest]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            let id: i64 = row.get(0).map_err(sql)?;
            let v = row.get_ref(1).map_err(sql)?;
            let v = v.as_blob().map_err(|e| StoreError::Sqlite(e.to_string()))?;
            if v.len() == q.len() {
                near.push((embed::similarity(&q, v), id));
            }
        }
        near.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
        for (rank, (alike, id)) in near.into_iter().take(DEPTH).enumerate() {
            if alike >= ALIKE || score.contains_key(&id) {
                *score.entry(id).or_default() += MEANING / (RRF + rank as f64);
            }
        }
    }

    // Each message is stood for by its best passage.
    let mut of = c.prepare_cached("SELECT message_id FROM passages WHERE id=?").map_err(sql)?;
    let mut by_message: HashMap<i64, (f64, i64)> = HashMap::new();
    for (id, s) in score {
        let message: i64 = of.query_row([id], |r| r.get(0)).map_err(sql)?;
        let best = by_message.entry(message).or_insert((s, id));
        if s > best.0 || (s == best.0 && id > best.1) {
            *best = (s, id);
        }
    }
    let mut best: Vec<(f64, i64, i64)> = by_message
        .iter()
        .map(|(&message, &(s, id))| {
            let near = [message - 1, message + 1]
                .iter()
                .filter_map(|m| by_message.get(m))
                .map(|&(s, _)| s)
                .fold(0.0, f64::max);
            (s + NEIGHBOUR * near, message, id)
        })
        .collect();
    best.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
    let mut get = c.prepare_cached("SELECT message_id, role, ts, text FROM passages WHERE id=?").map_err(sql)?;
    let mut out = Vec::with_capacity(limit.min(best.len()));
    for (score, _, id) in best.into_iter().take(limit) {
        out.push(
            get.query_row([id], |r| {
                Ok(Passage { message_id: r.get(0)?, role: r.get(1)?, ts: r.get(2)?, text: r.get(3)?, score })
            })
            .map_err(sql)?,
        );
    }
    Ok(out)
}

/// The other half of an exchange, shown beside a hit.
const REPLY_CHARS: usize = 300;
/// One search result is looked for, for each so many characters of room. On
/// LongMemEval every turn holding the answer is in 6,000 characters for 76% of
/// questions, in 24,000 for 90% and in 40,000 for 92%.
const CHARS_A_HIT: usize = 400;

/// What was said before or after `hit`: the reply to what he said, or what he
/// said that got this reply.
fn partner(c: &Connection, hit: &Passage) -> Option<Passage> {
    let (other, role) =
        if hit.role == "assistant" { (hit.message_id - 1, "user") } else { (hit.message_id + 1, "assistant") };
    c.query_row(
        "SELECT message_id, role, ts, text FROM passages WHERE message_id=? AND role=? AND text != '' ORDER BY id LIMIT 1",
        params![other, role],
        |r| {
            let text: String = r.get(3)?;
            Ok(Passage {
                message_id: r.get(0)?,
                role: r.get(1)?,
                ts: r.get(2)?,
                text: text.chars().take(REPLY_CHARS).collect(),
                score: 0.0,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// The past that bears on `query`, written out for the prompt: oldest first,
/// each line dated and marked with who said it. Empty when nothing bears.
/// A question whose answer gathers things said on several days: "how many
/// times did I go hiking", "how much have I spent on gifts in total". On
/// LongMemEval these were the weakest answers (15 of 30): each needs a line
/// from every session that holds a piece of it.
pub(crate) fn needs_many(query: &str) -> bool {
    let low = format!(" {} ", query.to_lowercase());
    let low: String = low.chars().map(|c| if c.is_alphanumeric() || c == ' ' { c } else { ' ' }).collect();
    [
        " how many ",
        " how much ",
        " in total ",
        " total ",
        " altogether ",
        " in all ",
        " all the ",
        " every ",
        " how often ",
        " times ",
        " average ",
        " combined ",
        " so far ",
        " each of ",
    ]
    .iter()
    .any(|p| low.contains(p))
}

/// The best of his own lines from each day first, in rank order, then his
/// other lines, then the replies: an answer spread over several days is not
/// crowded out by one day, or by long replies, that match the words well.
fn spread_by_day(hits: Vec<Passage>, timezone: &str) -> Vec<Passage> {
    let day = |p: &Passage| stick_core::tz::day_in(timezone, p.ts).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let (mut first, mut rest, mut replies) = (Vec::new(), Vec::new(), Vec::new());
    for hit in hits {
        if hit.role == "assistant" {
            replies.push(hit);
        } else if seen.insert(day(&hit)) {
            first.push(hit);
        } else {
            rest.push(hit);
        }
    }
    first.extend(rest);
    first.extend(replies);
    first
}

fn block(c: &Connection, hits: Vec<Passage>, timezone: &str, room: usize, partners: bool) -> String {
    let mut chosen: Vec<Passage> = Vec::new();
    let mut used = 0;
    for hit in hits {
        let other = if partners { partner(c, &hit) } else { None };
        for passage in [Some(hit), other].into_iter().flatten() {
            let size = passage.text.chars().count() + 24;
            if used + size <= room && !chosen.iter().any(|p| p.message_id == passage.message_id) {
                used += size;
                chosen.push(passage);
            }
        }
    }
    chosen.sort_by_key(|p| p.message_id);
    chosen
        .iter()
        .map(|p| {
            let day = stick_core::tz::fmt_in(timezone, p.ts, "%a %d %b %Y").unwrap_or_default();
            let who = if p.role == "assistant" { "you" } else { "him" };
            let changed = if p.role == "user" { since_changed(c, p.message_id) } else { None };
            let note = changed.map(|now| format!(" (since changed: {now})")).unwrap_or_default();
            format!("- [{day}, {who}] {}{note}", stick_core::redact::redact_literals(&p.text))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a line he said has since become, when every fact saved from it was
/// replaced by a newer one. A month of chats showed "my sister Meera lives in
/// Pune" coming back from the record weeks after she moved to Delhi, beside
/// nothing that said it no longer held.
fn since_changed(c: &Connection, row_id: i64) -> Option<String> {
    let msg_id: i64 = c
        .query_row("SELECT msg_id FROM messages WHERE id=? AND msg_id IS NOT NULL", params![row_id], |r| r.get(0))
        .optional()
        .ok()
        .flatten()?;
    let replaced_by: Vec<Option<i64>> = c
        .prepare_cached("SELECT superseded_by FROM memory WHERE source_message_id=?")
        .ok()?
        .query_map(params![msg_id], |r| r.get(0))
        .ok()?
        .filter_map(Result::ok)
        .collect();
    if replaced_by.is_empty() || replaced_by.iter().any(|b| !matches!(b, Some(id) if *id > 0)) {
        return None;
    }
    let mut id = replaced_by.last().copied().flatten()?;
    for _ in 0..8 {
        let (text, next): (String, Option<i64>) = c
            .query_row("SELECT text, superseded_by FROM memory WHERE id=?", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()?;
        match next {
            Some(n) if n > 0 => id = n,
            Some(_) => return None,
            None => return Some(text),
        }
    }
    None
}

impl SqliteStore {
    pub(crate) fn past_impl(&self, query: &str, recent: usize, room: usize) -> Result<String, StoreError> {
        let timezone = self.timezone.read().unwrap_or_else(|e| e.into_inner()).clone();
        self.with_conn(|c| {
            let many = needs_many(query);
            let want = (room / CHARS_A_HIT).clamp(8, DEPTH);
            // For a gathering question: three times the hits (30 at least), one from each day
            // first, and no replies beside them, so more of what he said fits.
            let want = if many { (want * 3).clamp(30, DEPTH) } else { want };
            let hits = search(c, self.recall_model.get(), query, want, recent)?;
            let hits = if many { spread_by_day(hits, &timezone) } else { hits };
            Ok(block(c, hits, &timezone, room, !many))
        })
    }

    /// Read the meaning model from `dir` and index anything that lacks it.
    pub fn load_recall_model(&self, dir: &Path) -> Result<(), String> {
        let model = Embedder::load(dir)?;
        let _ = self.recall_model.set(model);
        self.index_history().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Bring the passage index up to date with the chat.
    pub fn index_history(&self) -> Result<usize, StoreError> {
        self.with_conn(|c| {
            let tx = c.unchecked_transaction().map_err(sql)?;
            let added = catch_up(&tx, self.recall_model.get())?;
            tx.commit().map_err(sql)?;
            Ok(added)
        })
    }

    pub(crate) fn passages_impl(&self, query: &str, limit: usize, recent: usize) -> Result<Vec<Passage>, StoreError> {
        self.with_conn(|c| search(c, self.recall_model.get(), query, limit, recent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gathering_question_is_told_what_was_said_on_each_day() {
        use stick_core::Store;
        assert!(needs_many("How many times did I go hiking this year?"));
        assert!(needs_many("how much have I spent on gifts in total"));
        assert!(!needs_many("What is my sister's name?"));
        let dir = std::env::temp_dir().join(format!("stick-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = crate::SqliteStore::open(&dir).unwrap();
        let day = 86_400.0;
        let base = 1_700_000_000.0;
        // One day that matches well again and again, with long replies...
        for i in 0..12 {
            store
                .add_message(
                    "chat",
                    "user",
                    &format!("I went hiking on the ridge trail, hike number {i} with the hiking club"),
                    None,
                    base + i as f64 * 60.0,
                )
                .unwrap();
            store
                .add_message(
                    "chat",
                    "assistant",
                    &"That sounds like a great hike. ".repeat(10),
                    None,
                    base + i as f64 * 60.0 + 1.0,
                )
                .unwrap();
        }
        // ...and the other days that also hold a hike.
        store.add_message("chat", "user", "Did a hiking trip to Sinhagad fort", None, base + 5.0 * day).unwrap();
        store.add_message("chat", "user", "Another hiking day, Rajmachi this time", None, base + 9.0 * day).unwrap();
        let block = store.past("How many times did I go hiking?", 0, 1_600).unwrap();
        assert!(block.contains("Sinhagad") && block.contains("Rajmachi"), "{block}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_messages_are_cut_at_sentence_ends() {
        let long = "One short sentence. ".repeat(100);
        let pieces = cut(&long);
        assert!(pieces.len() > 2);
        assert!(pieces.iter().all(|p| p.chars().count() <= PASSAGE_CHARS + 1 && p.ends_with('.')), "{pieces:?}");
        assert_eq!(cut("  "), Vec::<String>::new());
    }
}
