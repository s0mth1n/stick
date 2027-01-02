//! His personal logs by plain words: "log 5 km run", "drank 2 glasses of
//! water", "studied 3 hours DSA", "weight 71.2", then "how many km this
//! month?", "what's my streak?", "undo that". Rows live in his own store
//! (`log_entries`), never in memory facts or the profile. Deleting one entry
//! by id waits for his tap on a card; taking back the entry just made does not.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::{tz, AccessMode, Clock, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_store::logs::{self, day_number, day_string, fmt_amount, unit_for, CategoryTotal, LogBook, NewEntry};

use crate::tools::ApprovalBroker;
use crate::tools_approval::{str_arg, ApprovalNonces};

pub(crate) const TOOL: &str = "personal_log";

pub(crate) struct PersonalLogTool {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    tz: String,
    nonces: Arc<ApprovalNonces>,
    broker: Option<Arc<dyn ApprovalBroker>>,
}

impl PersonalLogTool {
    pub(crate) fn new(
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        tz: String,
        nonces: Arc<ApprovalNonces>,
        broker: Option<Arc<dyn ApprovalBroker>>,
    ) -> Self {
        Self { store, clock, tz, nonces, broker }
    }
}

/// His log book, on the store's own file.
pub(crate) fn open_book(store: &dyn Store) -> Result<LogBook, ToolError> {
    let path = store.db_path().ok_or_else(|| ToolError::Failed("this store keeps no logs".to_string()))?;
    LogBook::open(&path).map_err(|e| ToolError::Failed(e.to_string()))
}

/// Whether a message of his was written to his log this turn: it is then a
/// log entry, not a fact to keep about him.
pub(crate) fn was_logged(store: &dyn Store, msg_id: Option<i64>) -> bool {
    let (Some(id), Some(path)) = (msg_id, store.db_path()) else { return false };
    LogBook::open(&path).map(|b| logs::has_msg(&b.conn, id)).unwrap_or(false)
}

/// His day for a plain word: "today", "yesterday", "3 days ago", a weekday
/// (the latest one up to today), or `YYYY-MM-DD`.
pub(crate) fn parse_day(raw: &str, today: &str) -> Option<String> {
    let t = day_number(today)?;
    let low = raw.trim().to_ascii_lowercase();
    let low = low.trim_start_matches("on ").trim_start_matches("last ").trim();
    match low {
        "" | "now" | "today" | "tonight" | "this morning" | "this evening" => return Some(today.to_string()),
        "yesterday" | "last night" => return Some(day_string(t - 1)),
        _ => {}
    }
    if let Some(n) = low.strip_suffix(" days ago").or_else(|| low.strip_suffix(" day ago")) {
        let n: i64 = if n.trim() == "a" { 1 } else { n.trim().parse().ok()? };
        return Some(day_string(t - n));
    }
    const DAYS: [&str; 7] = ["thursday", "friday", "saturday", "sunday", "monday", "tuesday", "wednesday"];
    if let Some(i) = DAYS.iter().position(|d| *d == low || d[..3] == *low) {
        // 1970-01-01 was a Thursday
        let back = (t - i as i64).rem_euclid(7);
        return Some(day_string(t - back));
    }
    let date = low.get(..10).unwrap_or(low);
    day_number(date).map(day_string)
}

/// `(from, to, words)` for a period word, on his days. `None` bounds mean
/// the whole log.
pub(crate) fn period(
    word: &str,
    today: &str,
    from: &str,
    to: &str,
) -> Result<(Option<String>, Option<String>, String), String> {
    let t = day_number(today).ok_or_else(|| format!("{today} is not a date"))?;
    if !from.trim().is_empty() || !to.trim().is_empty() {
        let f = if from.trim().is_empty() {
            None
        } else {
            Some(parse_day(from, today).ok_or_else(|| format!("{from} is not a date I can read"))?)
        };
        let e = if to.trim().is_empty() {
            Some(today.to_string())
        } else {
            Some(parse_day(to, today).ok_or_else(|| format!("{to} is not a date I can read"))?)
        };
        let words = format!("{} to {}", f.as_deref().unwrap_or("the start"), e.as_deref().unwrap_or(today));
        return Ok((f, e, words));
    }
    // Monday starts the week
    let monday = t - (t + 3).rem_euclid(7);
    let (y, m) = (&today[..4], &today[5..7]);
    let month_start = format!("{y}-{m}-01");
    let w = word.trim().to_ascii_lowercase();
    let w = w.trim_start_matches("this ").trim_start_matches("the ").trim();
    Ok(match w {
        "today" | "day" => (Some(today.to_string()), Some(today.to_string()), "today".to_string()),
        "yesterday" => (Some(day_string(t - 1)), Some(day_string(t - 1)), "yesterday".to_string()),
        "week" => (Some(day_string(monday)), Some(today.to_string()), "this week".to_string()),
        "last week" => (Some(day_string(monday - 7)), Some(day_string(monday - 1)), "last week".to_string()),
        "month" => (Some(month_start), Some(today.to_string()), "this month".to_string()),
        "last month" => {
            let first = day_number(&month_start).unwrap_or(t);
            let prev_end = first - 1;
            let pe = day_string(prev_end);
            (Some(format!("{}-01", &pe[..7])), Some(pe), "last month".to_string())
        }
        "year" => (Some(format!("{y}-01-01")), Some(today.to_string()), "this year".to_string()),
        "all" | "ever" | "all time" | "" => (None, None, "in all".to_string()),
        other => {
            return Err(format!(
            "{other} is not a period I know: today, week, month, year, last week, last month, all, or from/to dates"
        ))
        }
    })
}

/// Levels, not amounts: a weight or a heart rate is read as its latest
/// value, never added up.
fn is_level(category: &str, unit: &str) -> bool {
    matches!(unit, "kg" | "lb" | "bpm" | "%")
        || ["weight", "bmi", "heart rate", "pulse", "blood pressure", "temperature", "body fat", "sleep score"]
            .iter()
            .any(|c| category == *c || category.ends_with(&format!(" {c}")))
}

fn amount_with_unit(x: f64, unit: &str) -> String {
    if unit.is_empty() {
        fmt_amount(x)
    } else {
        format!("{} {}", fmt_amount(x), unit_for(unit, x))
    }
}

/// One line per category: "run: 23 km over 5 entries on 5 days".
pub(crate) fn total_line(t: &CategoryTotal) -> String {
    if is_level(&t.category, &t.unit) {
        let avg = t.sum / t.count as f64;
        format!(
            "{}: latest {}, low {}, high {}, average {} ({} entries)",
            t.category,
            amount_with_unit(t.last, &t.unit),
            fmt_amount(t.min),
            fmt_amount(t.max),
            fmt_amount(avg),
            t.count
        )
    } else {
        let entries = if t.count == 1 { "1 entry".to_string() } else { format!("{} entries", t.count) };
        let days = if t.days == 1 { "1 day".to_string() } else { format!("{} days", t.days) };
        format!("{}: {} over {entries} on {days}", t.category, amount_with_unit(t.sum, &t.unit))
    }
}

fn nice_day(day: &str, today: &str) -> String {
    let (Some(d), Some(t)) = (day_number(day), day_number(today)) else { return day.to_string() };
    match t - d {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        _ => day.to_string(),
    }
}

fn number_arg(args: &Value, key: &str) -> Option<f64> {
    let v = args.get(key)?;
    v.as_f64().or_else(|| v.as_str()?.trim().replace(',', "").parse().ok())
}

fn failed(e: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(e.to_string())
}

#[async_trait]
impl Tool for PersonalLogTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL.to_string(),
            description: "His own logs of things he tracks: runs, water, study hours, weight, sleep, anything he counts. add (category, amount, unit, optional note and when: today, yesterday, a weekday or YYYY-MM-DD), list, total (period: today, week, month, year, last week, last month, all, or from/to), streak (days in a row), undo (takes back the entry just logged), delete (id; he confirms on a card), categories. Category is a short word (run, water, study); each keeps its first unit, and a different unit is refused. Kept in his store only, not in memory. For a nudge to log every day, use set_reminder.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["add", "list", "total", "streak", "undo", "delete", "categories"]},
                    "category": {"type": "string", "description": "run, water, study, weight..."},
                    "amount": {"type": "number"},
                    "unit": {"type": "string", "description": "km, glass, hour, kg... (empty for a plain count)"},
                    "note": {"type": "string", "description": "what it was, e.g. DSA"},
                    "when": {"type": "string", "description": "the day it counts for; default today"},
                    "period": {"type": "string"},
                    "from": {"type": "string"},
                    "to": {"type": "string"},
                    "id": {"type": "integer"}
                },
                "required": ["action"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let approved = self.nonces.consume_if_valid(TOOL, &args);
        let (_, clean) = ApprovalNonces::strip_nonce(&args);
        let now = self.clock.now_unix();
        let today = tz::day_in(&self.tz, now).map_err(failed)?;
        let book = open_book(self.store.as_ref())?;
        let c = &book.conn;
        let category = str_arg(&clean, "category");
        let cat = (!category.is_empty()).then_some(category);
        let text = match str_arg(&clean, "action") {
            "add" | "log" => {
                let Some(amount) = number_arg(&clean, "amount") else {
                    return Err(ToolError::InvalidArgs("how much? give the amount as a number".to_string()));
                };
                let day = parse_day(str_arg(&clean, "when"), &today).ok_or_else(|| {
                    ToolError::InvalidArgs(format!("{} is not a day I can read", str_arg(&clean, "when")))
                })?;
                if day_number(&day) > day_number(&today) {
                    return Err(ToolError::InvalidArgs("that day hasn't come yet; log it on the day".to_string()));
                }
                let entry = NewEntry {
                    category: category.to_string(),
                    amount,
                    unit: str_arg(&clean, "unit").to_string(),
                    note: str_arg(&clean, "note").to_string(),
                    day: day.clone(),
                    ts: now,
                    msg_id: ctx.origin_msg,
                };
                let row = match logs::add(c, &entry) {
                    Ok(r) => r,
                    Err(e @ logs::LogError::UnitMismatch { .. }) => return Ok(ToolOutput::err(e.to_string())),
                    Err(logs::LogError::Bad(s)) => return Err(ToolError::InvalidArgs(s)),
                    Err(e) => return Err(failed(e)),
                };
                let note = if row.note.is_empty() { String::new() } else { format!(" ({})", row.note) };
                let mut out =
                    format!("Logged: {}{note}, {} (entry {}).", row.said(), nice_day(&row.day, &today), row.id);
                let (f, t, words) = period("month", &today, "", "").map_err(failed)?;
                if let Some(tot) =
                    logs::totals(c, Some(&row.category), f.as_deref(), t.as_deref()).map_err(failed)?.first()
                {
                    out.push_str(&format!(" {words}: {}.", total_line(tot)));
                }
                if let Ok(s) = logs::streak(c, Some(&row.category), &today) {
                    if s.current > 1 {
                        out.push_str(&format!(" Streak: {} days in a row.", s.current));
                    }
                }
                out
            }
            "list" => {
                let (f, t, words) =
                    period(str_arg(&clean, "period"), &today, str_arg(&clean, "from"), str_arg(&clean, "to"))
                        .map_err(ToolError::InvalidArgs)?;
                let rows = logs::list(c, cat, f.as_deref(), t.as_deref(), 50).map_err(failed)?;
                if rows.is_empty() {
                    format!("No log entries{} {words}.", cat.map(|x| format!(" for {x}")).unwrap_or_default())
                } else {
                    let lines: Vec<String> = rows
                        .iter()
                        .map(|r| {
                            let note = if r.note.is_empty() { String::new() } else { format!(" ({})", r.note) };
                            format!("{}. {} {}{note}", r.id, r.day, r.said())
                        })
                        .collect();
                    format!("Log entries {words}, newest first:\n{}", lines.join("\n"))
                }
            }
            "total" | "totals" | "sum" => {
                let (f, t, words) =
                    period(str_arg(&clean, "period"), &today, str_arg(&clean, "from"), str_arg(&clean, "to"))
                        .map_err(ToolError::InvalidArgs)?;
                let tots = logs::totals(c, cat, f.as_deref(), t.as_deref()).map_err(failed)?;
                let range = match (&f, &t) {
                    (Some(a), Some(b)) if a == b => format!(" ({a})"),
                    (Some(a), Some(b)) => format!(" ({a} to {b})"),
                    _ => String::new(),
                };
                if tots.is_empty() {
                    format!(
                        "Nothing logged{} {words}{range}.",
                        cat.map(|x| format!(" for {}", logs::norm_category(x))).unwrap_or_default()
                    )
                } else {
                    let lines: Vec<String> = tots.iter().map(total_line).collect();
                    format!("Totals {words}{range}:\n{}", lines.join("\n"))
                }
            }
            "streak" => {
                let s = logs::streak(c, cat, &today).map_err(failed)?;
                let what = cat.map(logs::norm_category).unwrap_or_else(|| "anything".to_string());
                match s.last_day {
                    None => format!("Nothing logged for {what} yet, so no streak."),
                    Some(last) => {
                        let days = |n: i64| if n == 1 { "1 day".to_string() } else { format!("{n} days") };
                        let now_part = if s.current == 0 {
                            format!("No streak running for {what}: last logged {}", nice_day(&last, &today))
                        } else {
                            let still = if last != today { "; nothing yet today, log today to keep it" } else { "" };
                            format!(
                                "Streak for {what}: {} in a row, last logged {}{still}",
                                days(s.current),
                                nice_day(&last, &today)
                            )
                        };
                        format!("{now_part}. Longest: {}.", days(s.longest))
                    }
                }
            }
            "undo" => match logs::undo_last(c).map_err(failed)? {
                Some(r) => format!("Took back entry {}: {}, {}. It is no longer in your log.", r.id, r.said(), r.day),
                None => "Your log is empty; nothing to take back.".to_string(),
            },
            "delete" | "remove" => {
                let Some(id) = clean.get("id").and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
                else {
                    return Err(ToolError::InvalidArgs("which entry? give its id (list shows them)".to_string()));
                };
                let Some(row) = logs::get(c, id).map_err(failed)? else {
                    return Ok(ToolOutput::err(format!("No log entry {id}.")));
                };
                if approved.is_none() {
                    let summary = format!("delete log entry {id}: {} on {}", row.said(), row.day);
                    let card_args = json!({"action": "delete", "id": id});
                    return self
                        .nonces
                        .ask_card(self.broker.as_deref(), ctx, TOOL, card_args, summary, String::new())
                        .await;
                }
                match logs::delete(c, id).map_err(failed)? {
                    Some(r) => format!("Deleted log entry {}: {} on {}.", r.id, r.said(), r.day),
                    None => format!("No log entry {id}."),
                }
            }
            "categories" => {
                let cats = logs::categories(c).map_err(failed)?;
                if cats.is_empty() {
                    "Nothing logged yet.".to_string()
                } else {
                    let lines: Vec<String> = cats
                        .iter()
                        .map(|(cat, unit, n)| {
                            let u = if unit.is_empty() { String::new() } else { format!(" in {unit}") };
                            format!("{cat}{u}: {n} entries")
                        })
                        .collect();
                    format!("What you log:\n{}", lines.join("\n"))
                }
            }
            other => {
                return Err(ToolError::InvalidArgs(format!(
                    "action {other:?}: use add, list, total, streak, undo, delete or categories"
                )))
            }
        };
        Ok(ToolOutput::ok(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_periods_are_his() {
        let today = "2027-01-02"; // a Saturday
        assert_eq!(parse_day("", today).as_deref(), Some("2027-01-02"));
        assert_eq!(parse_day("yesterday", today).as_deref(), Some("2027-01-01"));
        assert_eq!(parse_day("3 days ago", today).as_deref(), Some("2026-12-30"));
        assert_eq!(parse_day("monday", today).as_deref(), Some("2026-12-28"));
        assert_eq!(parse_day("sat", today).as_deref(), Some("2027-01-02"));
        assert_eq!(parse_day("2026-12-25", today).as_deref(), Some("2026-12-25"));
        assert_eq!(parse_day("someday", today), None);
        let (f, t, w) = period("this week", today, "", "").unwrap();
        assert_eq!((f.as_deref(), t.as_deref(), w.as_str()), (Some("2026-12-28"), Some("2027-01-02"), "this week"));
        let (f, t, _) = period("month", today, "", "").unwrap();
        assert_eq!((f.as_deref(), t.as_deref()), (Some("2027-01-01"), Some("2027-01-02")));
        let (f, t, _) = period("last month", today, "", "").unwrap();
        assert_eq!((f.as_deref(), t.as_deref()), (Some("2026-12-01"), Some("2026-12-31")));
        let (f, t, _) = period("last week", today, "", "").unwrap();
        assert_eq!((f.as_deref(), t.as_deref()), (Some("2026-12-21"), Some("2026-12-27")));
        let (f, t, _) = period("", today, "2026-12-01", "2026-12-15").unwrap();
        assert_eq!((f.as_deref(), t.as_deref()), (Some("2026-12-01"), Some("2026-12-15")));
        assert!(period("fortnight", today, "", "").is_err());
    }

    #[test]
    fn a_weight_is_read_as_a_level_and_a_run_is_added_up() {
        let w = CategoryTotal {
            category: "weight".into(),
            unit: "kg".into(),
            sum: 142.4,
            count: 2,
            min: 71.2,
            max: 71.2,
            last: 71.2,
            days: 2,
        };
        assert!(total_line(&w).starts_with("weight: latest 71.2 kg"), "{}", total_line(&w));
        let r = CategoryTotal {
            category: "run".into(),
            unit: "km".into(),
            sum: 23.0,
            count: 5,
            min: 3.0,
            max: 8.0,
            last: 5.0,
            days: 5,
        };
        assert_eq!(total_line(&r), "run: 23 km over 5 entries on 5 days");
        let s = CategoryTotal {
            category: "study".into(),
            unit: "hour".into(),
            sum: 1.0,
            count: 1,
            min: 1.0,
            max: 1.0,
            last: 1.0,
            days: 1,
        };
        assert_eq!(total_line(&s), "study: 1 hour over 1 entry on 1 day");
    }
}

/// His logs and charts, on the front and for jobs.
pub(crate) fn register(
    shared: &Arc<crate::AgentShared>,
    nonces: &Arc<ApprovalNonces>,
    broker: &Arc<dyn ApprovalBroker>,
) {
    let log: Arc<dyn Tool> = Arc::new(PersonalLogTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&shared.clock),
        shared.timezone.clone(),
        Arc::clone(nonces),
        Some(Arc::clone(broker)),
    ));
    let chart: Arc<dyn Tool> = Arc::new(crate::tools_chart::MakeChartTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&shared.clock),
        shared.timezone.clone(),
    ));
    for registry in [&shared.front_tools, &shared.worker_tools] {
        let mut registry = registry.lock().unwrap_or_else(|e| e.into_inner());
        registry.register(Arc::clone(&log));
        registry.register(Arc::clone(&chart));
    }
}
