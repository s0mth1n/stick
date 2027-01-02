//! His personal logs: "ran 5 km", "drank 2 glasses of water", "studied 3
//! hours DSA", "weight 71.2". One row per entry in `log_entries`, counted
//! on his own day (the `day` column is his local date when it was logged or
//! the date he named), so a streak or a month total never shifts with the
//! server's zone.
//!
//! Categories are free words, folded for case and plural ("Runs" and "run"
//! are one log). Each category keeps the unit of its first entry, and an
//! entry in another unit is refused rather than silently added up.
//!
//! These rows are his store only: nothing here writes memory facts or the
//! profile.

use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use stick_core::dates::{civil_from_days, days_from_civil};
use stick_core::StoreError;

pub const LOG_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS log_entries (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  category TEXT NOT NULL,
  amount REAL NOT NULL,
  unit TEXT NOT NULL DEFAULT '',
  note TEXT NOT NULL DEFAULT '',
  day TEXT NOT NULL,
  ts REAL NOT NULL,
  msg_id INTEGER
);
CREATE INDEX IF NOT EXISTS idx_log_entries_cat_day ON log_entries(category, day);
CREATE INDEX IF NOT EXISTS idx_log_entries_msg ON log_entries(msg_id);
"#;

pub const MAX_CATEGORY_CHARS: usize = 40;
pub const MAX_NOTE_CHARS: usize = 200;

pub fn ensure_table(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(LOG_SCHEMA).map_err(|e| StoreError::Sqlite(e.to_string()))
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogRow {
    pub id: i64,
    pub category: String,
    pub amount: f64,
    pub unit: String,
    pub note: String,
    pub day: String,
    pub ts: f64,
    pub msg_id: Option<i64>,
}

impl LogRow {
    /// "5 km run", "2 glass water", "71.2 kg weight".
    pub fn said(&self) -> String {
        let amt = fmt_amount(self.amount);
        if self.unit.is_empty() {
            format!("{amt} {}", self.category)
        } else {
            format!("{amt} {} {}", unit_for(&self.unit, self.amount), self.category)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CategoryTotal {
    pub category: String,
    pub unit: String,
    pub sum: f64,
    pub count: i64,
    pub min: f64,
    pub max: f64,
    /// The newest entry's amount (by day, then id).
    pub last: f64,
    /// Distinct days with an entry.
    pub days: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Streak {
    /// Days in a row up to today, or up to yesterday when today has none yet.
    pub current: i64,
    pub longest: i64,
    pub last_day: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LogError {
    UnitMismatch { category: String, kept: String, given: String },
    Bad(String),
    Store(String),
}

impl std::fmt::Display for LogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogError::UnitMismatch { category, kept, given } => write!(
                f,
                "Not logged: {category} is kept in {kept}, and this entry is in {given}. Give it in {kept}, or log it under another name."
            ),
            LogError::Bad(s) | LogError::Store(s) => f.write_str(s),
        }
    }
}

impl From<rusqlite::Error> for LogError {
    fn from(e: rusqlite::Error) -> Self {
        LogError::Store(e.to_string())
    }
}

/// A new entry, before it is folded and checked.
#[derive(Debug, Clone, Default)]
pub struct NewEntry {
    pub category: String,
    pub amount: f64,
    pub unit: String,
    pub note: String,
    pub day: String,
    pub ts: f64,
    pub msg_id: Option<i64>,
}

// ---------------- normalising ----------------

/// One word to its singular: "runs" -> "run", "glasses" -> "glass",
/// "studies" -> "study". Short words and "-ss" words stay.
pub fn singular(word: &str) -> String {
    let w = word;
    let n = w.chars().count();
    if n <= 3 || w.ends_with("ss") || w.ends_with("us") || w.ends_with("is") {
        return w.to_string();
    }
    if let Some(stem) = w.strip_suffix("ies") {
        return format!("{stem}y");
    }
    for tail in ["sses", "shes", "ches", "xes", "zes"] {
        if w.ends_with(tail) {
            return w[..w.len() - 2].to_string();
        }
    }
    match w.strip_suffix('s') {
        Some(stem) => stem.to_string(),
        None => w.to_string(),
    }
}

/// A category as it is kept: lower case, single spaces, letters and digits,
/// the last word singular. "Runs" / "run" / " RUN " are one category.
pub fn norm_category(raw: &str) -> String {
    let low = raw.to_lowercase();
    let cleaned: String =
        low.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == ' ' { c } else { ' ' }).collect();
    let mut words: Vec<String> = cleaned.split_whitespace().map(str::to_string).collect();
    while words.first().is_some_and(|w| matches!(w.as_str(), "of" | "a" | "an" | "the" | "my")) {
        words.remove(0);
    }
    if let Some(last) = words.last_mut() {
        *last = singular(last);
    }
    words.join(" ").chars().take(MAX_CATEGORY_CHARS).collect::<String>().trim().to_string()
}

/// A unit as it is kept: "kms", "kilometres" -> "km"; "hrs", "hours" ->
/// "hour"; "glasses" -> "glass". Unknown units are folded like a category.
pub fn norm_unit(raw: &str) -> String {
    let low = raw.trim().trim_end_matches('.').to_lowercase();
    let low = low.as_str();
    let known = match low {
        "" => "",
        "km" | "kms" | "kilometer" | "kilometers" | "kilometre" | "kilometres" | "k" => "km",
        "mi" | "mile" | "miles" => "mi",
        "m" | "meter" | "meters" | "metre" | "metres" => "m",
        "h" | "hr" | "hrs" | "hour" | "hours" => "hour",
        "min" | "mins" | "minute" | "minutes" => "min",
        "s" | "sec" | "secs" | "second" | "seconds" => "sec",
        "kg" | "kgs" | "kilo" | "kilos" | "kilogram" | "kilograms" => "kg",
        "g" | "gm" | "gms" | "gram" | "grams" => "g",
        "lb" | "lbs" | "pound" | "pounds" => "lb",
        "l" | "ltr" | "litre" | "litres" | "liter" | "liters" => "l",
        "ml" | "millilitre" | "millilitres" | "milliliter" | "milliliters" => "ml",
        "kcal" | "cal" | "cals" | "calorie" | "calories" => "kcal",
        _ => return norm_category(low),
    };
    known.to_string()
}

/// The unit as said with an amount: "1 hour", "3 hours", "2 glasses".
pub fn unit_for(unit: &str, amount: f64) -> String {
    let short = matches!(unit, "km" | "mi" | "m" | "kg" | "g" | "lb" | "l" | "ml" | "kcal" | "min" | "sec" | "%");
    if short || (amount - 1.0).abs() < f64::EPSILON {
        return unit.to_string();
    }
    if unit.ends_with('s') || unit.ends_with("sh") || unit.ends_with("ch") || unit.ends_with('x') {
        format!("{unit}es")
    } else if unit.ends_with('y') && !unit.ends_with("ay") && !unit.ends_with("ey") && !unit.ends_with("oy") {
        format!("{}ies", &unit[..unit.len() - 1])
    } else {
        format!("{unit}s")
    }
}

/// 5 -> "5", 71.25 -> "71.25", 2.5000001 -> "2.5".
pub fn fmt_amount(x: f64) -> String {
    let r = (x * 100.0).round() / 100.0;
    if (r - r.trunc()).abs() < 1e-9 {
        format!("{}", r as i64)
    } else {
        let s = format!("{r:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// `YYYY-MM-DD` -> days since 1970-01-01.
pub fn day_number(day: &str) -> Option<i64> {
    let mut it = day.trim().splitn(3, '-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

pub fn day_string(n: i64) -> String {
    let (y, m, d) = civil_from_days(n);
    format!("{y:04}-{m:02}-{d:02}")
}

// ---------------- rows ----------------

fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<LogRow> {
    Ok(LogRow {
        id: r.get(0)?,
        category: r.get(1)?,
        amount: r.get(2)?,
        unit: r.get(3)?,
        note: r.get(4)?,
        day: r.get(5)?,
        ts: r.get(6)?,
        msg_id: r.get(7)?,
    })
}

const COLS: &str = "id, category, amount, unit, note, day, ts, msg_id";

/// The unit a category keeps: that of its first entry that had one.
pub fn kept_unit(conn: &Connection, category: &str) -> Result<Option<String>, LogError> {
    Ok(conn
        .query_row("SELECT unit FROM log_entries WHERE category=? AND unit<>'' ORDER BY id LIMIT 1", [category], |r| {
            r.get::<_, String>(0)
        })
        .optional()?)
}

/// Add one entry. The category and unit are folded; a unit other than the
/// one the category keeps is refused; no unit takes the kept one.
pub fn add(conn: &Connection, e: &NewEntry) -> Result<LogRow, LogError> {
    let category = norm_category(&e.category);
    if category.is_empty() {
        return Err(LogError::Bad("what should this be logged under? (run, water, study...)".to_string()));
    }
    if !e.amount.is_finite() {
        return Err(LogError::Bad("the amount has to be a number".to_string()));
    }
    if day_number(&e.day).is_none() {
        return Err(LogError::Bad(format!("{} is not a date (YYYY-MM-DD)", e.day)));
    }
    let given = norm_unit(&e.unit);
    let unit = match kept_unit(conn, &category)? {
        Some(kept) if given.is_empty() => kept,
        Some(kept) if kept != given => {
            return Err(LogError::UnitMismatch { category, kept, given });
        }
        _ => given,
    };
    let note: String = e.note.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_NOTE_CHARS).collect();
    conn.execute(
        "INSERT INTO log_entries(category, amount, unit, note, day, ts, msg_id) VALUES(?,?,?,?,?,?,?)",
        params![category, e.amount, unit, note, e.day.trim(), e.ts, e.msg_id],
    )?;
    let id = conn.last_insert_rowid();
    get(conn, id)?.ok_or_else(|| LogError::Store("the entry was not written".to_string()))
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<LogRow>, LogError> {
    Ok(conn.query_row(&format!("SELECT {COLS} FROM log_entries WHERE id=?"), [id], map_row).optional()?)
}

/// Entries newest first, optionally for one category and between two days
/// (both included).
pub fn list(
    conn: &Connection,
    category: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    limit: usize,
) -> Result<Vec<LogRow>, LogError> {
    let cat = category.map(norm_category).filter(|c| !c.is_empty());
    let sql = format!(
        "SELECT {COLS} FROM log_entries WHERE (?1 IS NULL OR category=?1) AND (?2 IS NULL OR day>=?2) AND (?3 IS NULL OR day<=?3) ORDER BY day DESC, id DESC LIMIT ?4"
    );
    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map(params![cat, from, to, limit as i64], map_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Totals per category between two days (both included).
pub fn totals(
    conn: &Connection,
    category: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<Vec<CategoryTotal>, LogError> {
    let rows = list(conn, category, from, to, 100_000)?;
    let mut out: Vec<CategoryTotal> = Vec::new();
    // newest first, so the first row seen for a category is its last value
    for r in &rows {
        match out.iter_mut().find(|t| t.category == r.category) {
            Some(t) => {
                t.sum += r.amount;
                t.count += 1;
                t.min = t.min.min(r.amount);
                t.max = t.max.max(r.amount);
            }
            None => out.push(CategoryTotal {
                category: r.category.clone(),
                unit: r.unit.clone(),
                sum: r.amount,
                count: 1,
                min: r.amount,
                max: r.amount,
                last: r.amount,
                days: 0,
            }),
        }
    }
    for t in &mut out {
        let mut days: Vec<&str> = rows.iter().filter(|r| r.category == t.category).map(|r| r.day.as_str()).collect();
        days.sort_unstable();
        days.dedup();
        t.days = days.len() as i64;
    }
    out.sort_by(|a, b| a.category.cmp(&b.category));
    Ok(out)
}

/// Days in a row with an entry (in one category, or any), counted on his
/// days. A streak still stands through today until today ends: with
/// nothing yet today, it is counted up to yesterday.
pub fn streak(conn: &Connection, category: Option<&str>, today: &str) -> Result<Streak, LogError> {
    let cat = category.map(norm_category).filter(|c| !c.is_empty());
    let mut st = conn.prepare("SELECT DISTINCT day FROM log_entries WHERE (?1 IS NULL OR category=?1) ORDER BY day")?;
    let days: Vec<String> = st.query_map(params![cat], |r| r.get::<_, String>(0))?.collect::<Result<_, _>>()?;
    let Some(today_n) = day_number(today) else {
        return Err(LogError::Bad(format!("{today} is not a date")));
    };
    let mut nums: Vec<i64> = days.iter().filter_map(|d| day_number(d)).filter(|n| *n <= today_n).collect();
    nums.sort_unstable();
    nums.dedup();
    let mut longest = 0i64;
    let mut run = 0i64;
    let mut prev: Option<i64> = None;
    for &n in &nums {
        run = if prev == Some(n - 1) { run + 1 } else { 1 };
        longest = longest.max(run);
        prev = Some(n);
    }
    let mut current = 0i64;
    let end = match nums.last() {
        Some(&last) if last == today_n || last == today_n - 1 => Some(last),
        _ => None,
    };
    if let Some(mut want) = end {
        for &n in nums.iter().rev() {
            if n == want {
                current += 1;
                want -= 1;
            } else {
                break;
            }
        }
    }
    Ok(Streak { current, longest, last_day: nums.last().map(|n| day_string(*n)) })
}

/// Take back the newest entry (the last one written). Returns it.
pub fn undo_last(conn: &Connection) -> Result<Option<LogRow>, LogError> {
    let last =
        conn.query_row(&format!("SELECT {COLS} FROM log_entries ORDER BY id DESC LIMIT 1"), [], map_row).optional()?;
    if let Some(r) = &last {
        conn.execute("DELETE FROM log_entries WHERE id=?", [r.id])?;
    }
    Ok(last)
}

/// Delete one entry by id. Returns what was deleted.
pub fn delete(conn: &Connection, id: i64) -> Result<Option<LogRow>, LogError> {
    let row = get(conn, id)?;
    if row.is_some() {
        conn.execute("DELETE FROM log_entries WHERE id=?", [id])?;
    }
    Ok(row)
}

/// Every category with its unit and how many entries it has.
pub fn categories(conn: &Connection) -> Result<Vec<(String, String, i64)>, LogError> {
    let mut st = conn.prepare(
        "SELECT category, COALESCE((SELECT unit FROM log_entries u WHERE u.category=l.category AND u.unit<>'' ORDER BY id LIMIT 1), ''), COUNT(*) FROM log_entries l GROUP BY category ORDER BY category",
    )?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Whether one of his messages was logged: such a message is a log entry,
/// not a fact to keep about him.
pub fn has_msg(conn: &Connection, msg_id: i64) -> bool {
    conn.query_row("SELECT 1 FROM log_entries WHERE msg_id=? LIMIT 1", [msg_id], |_| Ok(()))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

/// A side connection to the store's file, with the table in place.
pub struct LogBook {
    pub conn: Connection,
}

impl LogBook {
    pub fn open(db_path: &Path) -> Result<Self, LogError> {
        let conn = Connection::open(db_path)?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        ensure_table(&conn).map_err(|e| LogError::Store(e.to_string()))?;
        Ok(Self { conn })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        ensure_table(&c).unwrap();
        c
    }

    fn entry(cat: &str, amount: f64, unit: &str, day: &str) -> NewEntry {
        NewEntry { category: cat.into(), amount, unit: unit.into(), day: day.into(), ts: 1.0, ..Default::default() }
    }

    #[test]
    fn categories_and_units_fold_for_case_and_plural() {
        assert_eq!(norm_category("Runs"), "run");
        assert_eq!(norm_category("  RUN "), "run");
        assert_eq!(norm_category("glasses of water"), "glasses of water");
        assert_eq!(norm_category("water"), "water");
        assert_eq!(norm_category("Studies"), "study");
        assert_eq!(norm_category("press"), "press");
        assert_eq!(norm_category("DSA sessions"), "dsa session");
        assert_eq!(norm_unit("kms"), "km");
        assert_eq!(norm_unit("Kilometres"), "km");
        assert_eq!(norm_unit("hrs"), "hour");
        assert_eq!(norm_unit("glasses"), "glass");
        assert_eq!(unit_for("hour", 3.0), "hours");
        assert_eq!(unit_for("hour", 1.0), "hour");
        assert_eq!(unit_for("glass", 2.0), "glasses");
        assert_eq!(unit_for("km", 5.0), "km");
        let c = book();
        add(&c, &entry("Runs", 5.0, "kms", "2027-01-01")).unwrap();
        add(&c, &entry("run", 3.5, "km", "2027-01-02")).unwrap();
        let t = totals(&c, Some("RUNS"), None, None).unwrap();
        assert_eq!(t.len(), 1, "{t:?}");
        assert_eq!((t[0].category.as_str(), t[0].unit.as_str(), t[0].sum, t[0].count), ("run", "km", 8.5, 2));
    }

    #[test]
    fn add_then_total_over_a_range() {
        let c = book();
        add(&c, &entry("run", 5.0, "km", "2026-12-30")).unwrap();
        add(&c, &entry("run", 10.0, "km", "2027-01-01")).unwrap();
        add(&c, &entry("run", 8.0, "km", "2027-01-02")).unwrap();
        add(&c, &entry("water", 2.0, "glasses", "2027-01-02")).unwrap();
        let jan = totals(&c, Some("run"), Some("2027-01-01"), Some("2027-01-31")).unwrap();
        assert_eq!(jan[0].sum, 18.0);
        assert_eq!(jan[0].count, 2);
        assert_eq!(jan[0].last, 8.0);
        let all = totals(&c, None, Some("2027-01-02"), Some("2027-01-02")).unwrap();
        let names: Vec<&str> = all.iter().map(|t| t.category.as_str()).collect();
        assert_eq!(names, vec!["run", "water"]);
        assert_eq!(all[1].unit, "glass");
        assert_eq!(list(&c, None, None, None, 10).unwrap()[0].category, "water", "newest first");
    }

    #[test]
    fn a_unit_the_category_does_not_keep_is_refused_plainly() {
        let c = book();
        add(&c, &entry("run", 5.0, "km", "2027-01-01")).unwrap();
        let err = add(&c, &entry("runs", 3.0, "miles", "2027-01-02")).unwrap_err();
        assert_eq!(err, LogError::UnitMismatch { category: "run".into(), kept: "km".into(), given: "mi".into() });
        let said = err.to_string();
        assert!(said.starts_with("Not logged: run is kept in km") && said.contains("mi"), "{said}");
        assert_eq!(list(&c, None, None, None, 10).unwrap().len(), 1, "nothing was written");
        // no unit takes the kept one
        let r = add(&c, &entry("run", 2.0, "", "2027-01-02")).unwrap();
        assert_eq!(r.unit, "km");
        assert_eq!(r.said(), "2 km run");
    }

    #[test]
    fn a_streak_runs_across_a_month_boundary_and_holds_until_today_ends() {
        let c = book();
        for d in ["2026-12-20", "2026-12-29", "2026-12-30", "2026-12-31", "2027-01-01", "2027-01-02"] {
            add(&c, &entry("run", 3.0, "km", d)).unwrap();
        }
        add(&c, &entry("water", 1.0, "glass", "2026-12-25")).unwrap();
        let s = streak(&c, Some("run"), "2027-01-02").unwrap();
        assert_eq!((s.current, s.longest), (5, 5));
        assert_eq!(s.last_day.as_deref(), Some("2027-01-02"));
        // nothing yet today: still standing up to yesterday
        assert_eq!(streak(&c, Some("run"), "2027-01-03").unwrap().current, 5);
        // a day missed: broken
        assert_eq!(streak(&c, Some("run"), "2027-01-04").unwrap().current, 0);
        assert_eq!(streak(&c, Some("run"), "2027-01-04").unwrap().longest, 5);
        // any category: the water day does not join the run days
        let any = streak(&c, None, "2027-01-02").unwrap();
        assert_eq!(any.current, 5);
    }

    #[test]
    fn undo_takes_back_the_newest_and_delete_one_by_id() {
        let c = book();
        let a = add(&c, &entry("run", 5.0, "km", "2027-01-02")).unwrap();
        let b = add(&c, &entry("water", 2.0, "glass", "2027-01-01")).unwrap();
        let undone = undo_last(&c).unwrap().unwrap();
        assert_eq!(undone.id, b.id, "the last one written, not the latest day");
        assert_eq!(list(&c, None, None, None, 10).unwrap().len(), 1);
        assert_eq!(delete(&c, a.id).unwrap().unwrap().category, "run");
        assert!(delete(&c, a.id).unwrap().is_none());
        assert!(undo_last(&c).unwrap().is_none());
    }

    #[test]
    fn a_logged_message_is_known_by_its_id() {
        let c = book();
        let mut e = entry("weight", 71.2, "kg", "2027-01-02");
        e.msg_id = Some(77);
        add(&c, &e).unwrap();
        assert!(has_msg(&c, 77));
        assert!(!has_msg(&c, 78));
    }
}
