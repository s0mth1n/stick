//! The weekly review: one line for each area of his week that has something
//! in it (to-dos, his personal logs, what he logged spending, next week's
//! calendar, trips and parcels, birthdays, bills due), built from his own
//! store and the read-only tools already connected. No model call.
//!
//! Off until he turns it on. "send me a weekly review on Sundays at 6pm"
//! turns it on with its day and time, kept in his store the way the morning
//! brief's time is (`review_on`, `review_day`, `review_at`); "weekly review"
//! gives it now.

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::{tz, AccessMode, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_integrations::bills as b;
use stick_store::logs::{self, day_number, day_string, fmt_amount, unit_for};

use crate::quiet;
use crate::tools_approval::{str_arg, wrap_untrusted};

pub(crate) const TOOL: &str = "weekly_review";
const ON: &str = "review_on";
const DAY: &str = "review_day";
const AT: &str = "review_at";
const LAST: &str = "review_last";
/// Sunday, at 18:00, until he names another day or time.
const DEFAULT_DAY: u32 = 0;
const DEFAULT_AT: (u32, u32) = (18, 0);
const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// When the weekly review goes out, as kept in his store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Schedule {
    pub on: bool,
    /// 0 = Sunday.
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
}

impl Schedule {
    fn words(&self) -> String {
        format!("every {} at {:02}:{:02}", WEEKDAYS[self.weekday as usize % 7], self.hour, self.minute)
    }
}

pub(crate) fn schedule(store: &dyn Store) -> Schedule {
    let on = matches!(store.kv_get(ON).ok().flatten().as_deref(), Some("1" | "on" | "true"));
    let weekday = store.kv_get(DAY).ok().flatten().and_then(|d| weekday_named(&d)).unwrap_or(DEFAULT_DAY);
    let (hour, minute) =
        store.kv_get(AT).ok().flatten().and_then(|t| stick_core::dates::parse_clock_hm(t.trim())).unwrap_or(DEFAULT_AT);
    Schedule { on, weekday, hour, minute }
}

/// "sunday", "Sun", "sundays", "every friday" -> 0..6.
fn weekday_named(raw: &str) -> Option<u32> {
    let w = raw.trim().to_ascii_lowercase();
    let w = w.trim_start_matches("every ").trim_start_matches("on ").trim().trim_end_matches('s');
    if w.len() < 3 {
        return None;
    }
    WEEKDAYS
        .iter()
        .position(|d| d.to_ascii_lowercase().starts_with(w) || w.starts_with(&d[..3].to_ascii_lowercase()))
        .map(|i| i as u32)
}

/// Turn it on (with a day and time when he gave them) or off. Returns the
/// line to tell him, or why nothing changed.
pub(crate) fn set(store: &dyn Store, on: bool, day: &str, time: &str) -> Result<String, String> {
    if !on {
        let _ = store.kv_set(ON, "0");
        return Ok("The weekly review is off.".to_string());
    }
    let weekday = if day.trim().is_empty() {
        None
    } else {
        Some(
            weekday_named(day)
                .ok_or_else(|| format!("\"{}\" is not a day of the week; nothing changed.", day.trim()))?,
        )
    };
    let at = if time.trim().is_empty() {
        None
    } else {
        Some(
            stick_core::dates::parse_clock_hm(time.trim().to_ascii_lowercase().as_str())
                .ok_or_else(|| format!("\"{}\" is not a time like 18:00; nothing changed.", time.trim()))?,
        )
    };
    if let Some(w) = weekday {
        let _ = store.kv_set(DAY, WEEKDAYS[w as usize].to_ascii_lowercase().as_str());
    }
    if let Some((h, m)) = at {
        let _ = store.kv_set(AT, &format!("{h:02}:{m:02}"));
    }
    let _ = store.kv_set(ON, "1");
    let _ = store.kv_set(LAST, "");
    Ok(format!("The weekly review is on, {}.", schedule(store).words()))
}

/// Whether the weekly review is due now: on, his day, at or past his time,
/// not sent yet today, and outside his quiet hours.
pub(crate) fn is_due(store: &dyn Store, quiet_start: u8, quiet_end: u8, tz_name: &str, now: f64) -> bool {
    let s = schedule(store);
    if !s.on {
        return false;
    }
    let Ok(zone) = tz::resolve_zone(tz_name) else { return false };
    let l = zone.local_datetime(now);
    if l.weekday_sun0 != s.weekday || quiet::in_window(l.hour as u8, quiet::window(quiet_start, quiet_end)) {
        return false;
    }
    let today = format!("{:04}-{:02}-{:02}", l.year, l.month, l.day);
    if store.kv_get(LAST).ok().flatten().as_deref() == Some(today.as_str()) {
        return false;
    }
    (l.hour, l.minute) >= (s.hour, s.minute)
}

/// The connected tools the review reads, looked up once.
#[derive(Default, Clone)]
pub(crate) struct Sources {
    pub calendars: Vec<Arc<dyn Tool>>,
    pub trips: Option<Arc<dyn Tool>>,
    pub parcels: Option<Arc<dyn Tool>>,
    pub birthdays: Option<Arc<dyn Tool>>,
    pub bills: Option<Arc<dyn Tool>>,
}

impl Sources {
    pub(crate) fn from_shared(shared: &crate::AgentShared) -> Self {
        let reg = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner());
        Sources {
            calendars: crate::ticks::calendar_tools(&reg),
            trips: reg.get("trips"),
            parcels: reg.get("parcels"),
            birthdays: reg.get("birthdays"),
            bills: reg.get("bills"),
        }
    }
}

async fn ask(tool: &Arc<dyn Tool>, args: Value, ctx: &ToolContext) -> Option<String> {
    match tokio::time::timeout(Duration::from_secs(25), tool.call(args, ctx)).await {
        Ok(Ok(out)) if out.ok => Some(out.text),
        _ => None,
    }
}

fn shorts(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines().filter_map(|l| l.trim().strip_prefix("short: ")).map(str::to_string)
}

/// A money unit as he logs it ("rs", "rupees", "inr", "₹", "usd", "$").
fn currency_of(unit: &str) -> Option<&'static str> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "₹" | "rs" | "r" | "inr" | "rupee" | "rupees" => Some("INR"),
        "$" | "usd" | "dollar" | "dollars" => Some("USD"),
        "€" | "eur" | "euro" | "euros" => Some("EUR"),
        "£" | "gbp" => Some("GBP"),
        _ => None,
    }
}

fn to_dos(store: &dyn Store, week_start: f64) -> Option<String> {
    let open = store.todos_open().map(|r| r.len()).unwrap_or(0);
    let done = store
        .db_path()
        .and_then(|p| logs::LogBook::open(&p).ok())
        .and_then(|book| {
            book.conn
                .query_row("SELECT COUNT(*) FROM todos WHERE done=1 AND done_at>=?1", [week_start], |r| {
                    r.get::<_, i64>(0)
                })
                .ok()
        })
        .unwrap_or(0);
    (open > 0 || done > 0).then(|| format!("To-dos: {done} done this week, {open} open"))
}

/// His logs over the week (totals, and the streaks still standing) and what
/// he logged spending, as two lines.
fn logs_and_spend(store: &dyn Store, from: &str, today: &str) -> (Option<String>, Option<String>) {
    let Some(book) = store.db_path().and_then(|p| logs::LogBook::open(&p).ok()) else { return (None, None) };
    let totals = logs::totals(&book.conn, None, Some(from), Some(today)).unwrap_or_default();
    let mut kept: Vec<String> = Vec::new();
    let mut streaks: Vec<String> = Vec::new();
    let mut spent: std::collections::BTreeMap<&'static str, (i64, Vec<String>)> = Default::default();
    for t in &totals {
        if let Some(cur) = currency_of(&t.unit) {
            let minor = (t.sum * 100.0).round() as i64;
            let e = spent.entry(cur).or_default();
            e.0 += minor;
            e.1.push(format!("{} {}", t.category, b::money(minor, cur)));
            continue;
        }
        let days = if t.days == 1 { "1 day".to_string() } else { format!("{} days", t.days) };
        let amount = if t.unit.is_empty() {
            format!("{} {}", fmt_amount(t.sum), if t.count == 1 { "time" } else { "times" })
        } else {
            format!("{} {}", fmt_amount(t.sum), unit_for(&t.unit, t.sum))
        };
        kept.push(format!("{} {amount} ({days})", t.category));
        if let Ok(s) = logs::streak(&book.conn, Some(&t.category), today) {
            if s.current >= 2 {
                streaks.push(format!("{} {} days", t.category, s.current));
            }
        }
    }
    let log_line = (!kept.is_empty()).then(|| {
        let mut l = format!("Logs: {}", kept.join(", "));
        if !streaks.is_empty() {
            l.push_str(&format!("; streaks: {}", streaks.join(", ")));
        }
        l
    });
    let spend_line = (!spent.is_empty()).then(|| {
        let parts: Vec<String> = spent
            .iter()
            .map(|(cur, (sum, by))| {
                if by.len() > 1 {
                    format!("{} ({})", b::money(*sum, cur), by.join(", "))
                } else {
                    format!("{} ({})", b::money(*sum, cur), by[0].split(' ').next().unwrap_or(""))
                }
            })
            .collect();
        format!("Spent (as logged): {}", parts.join("; "))
    });
    (log_line, spend_line)
}

/// "- [id] start -> end | title" -> (start, title).
fn event_parts(line: &str) -> Option<(String, String)> {
    let rest = line.trim().strip_prefix("- [")?;
    let (_, rest) = rest.split_once(']')?;
    let (when, title) = rest.split_once('|')?;
    Some((when.trim().split(" -> ").next().unwrap_or("").trim().to_string(), title.trim().to_string()))
}

/// Next week's events from every connected calendar, merged in one order.
async fn next_week(cals: &[Arc<dyn Tool>], first: i64, last: i64, tz_name: &str, ctx: &ToolContext) -> Option<String> {
    if cals.is_empty() {
        return None;
    }
    let args = json!({"time_min": day_string(first), "time_max": format!("{}T23:59", day_string(last)), "limit": 50});
    let mut events: Vec<(f64, String)> = Vec::new();
    for cal in cals {
        let Some(text) = ask(cal, args.clone(), ctx).await else { continue };
        for line in text.lines() {
            let Some((start, title)) = event_parts(line) else { continue };
            if start.starts_with("cancelled") {
                continue;
            }
            let title: String =
                if title.is_empty() { "(untitled)".to_string() } else { title.chars().take(40).collect() };
            let (key, shown) = if start.contains('T') {
                let Some(at) = crate::tools_google::rfc3339_to_unix(&start) else { continue };
                let day = tz::fmt_in(tz_name, at, "%a %H:%M").unwrap_or_default();
                (at, format!("{day} {title}"))
            } else {
                let Some(n) = day_number(&start) else { continue };
                let at = tz::resolve_zone(tz_name)
                    .map(|z| {
                        let (y, m, d) = stick_core::dates::civil_from_days(n);
                        z.to_unix(y, m, d, 0, 0, 0)
                    })
                    .unwrap_or(n as f64 * 86_400.0);
                (at - 1.0, format!("{} all day: {title}", &b::day_words(n)[..3]))
            };
            if !events.iter().any(|(k, s)| *k == key && *s == shown) {
                events.push((key, shown));
            }
        }
    }
    if events.is_empty() {
        return None;
    }
    events.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n = events.len();
    let firsts: Vec<String> = events.into_iter().take(3).map(|(_, s)| s).collect();
    let more = if n > 3 { format!(", and {} more", n - 3) } else { String::new() };
    Some(format!("Next week: {n} event{}: {}{more}", if n == 1 { "" } else { "s" }, firsts.join(", ")))
}

/// Trips or parcels in the next week, from the tool's answer for each day.
async fn days_ahead(
    tool: &Option<Arc<dyn Tool>>,
    word: &str,
    first: i64,
    last: i64,
    ctx: &ToolContext,
) -> Option<String> {
    let tool = tool.as_ref()?;
    let mut seen: Vec<String> = Vec::new();
    for n in first..=last {
        let Some(text) = ask(tool, json!({"day": day_string(n)}), ctx).await else { continue };
        for s in shorts(&text) {
            if !seen.contains(&s) {
                seen.push(s);
            }
        }
    }
    (!seen.is_empty()).then(|| format!("{word}: {}", seen.into_iter().take(3).collect::<Vec<_>>().join("; ")))
}

/// "- Priya Nair: in 3 days, Tuesday 5 January 2027 (turns 30)" -> "Priya Nair (Tue 5 Jan, turns 30)".
fn birthday_bits(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("- ")?;
            let (name, when) = rest.split_once(": ")?;
            let (_, date) = when.split_once(", ")?;
            let mut w = date.split_whitespace();
            let (wd, d, mo) = (w.next()?, w.next()?, w.next()?);
            let turns = date
                .rsplit_once("(turns ")
                .and_then(|(_, t)| t.split(')').next())
                .filter(|t| t.chars().all(|c| c.is_ascii_digit()));
            let day = format!("{} {d} {}", wd.get(..3)?, mo.get(..3)?);
            let name: String = name.trim().chars().take(40).collect();
            Some(match turns {
                Some(t) if !t.is_empty() => format!("{name} ({day}, turns {t})"),
                _ => format!("{name} ({day})"),
            })
        })
        .collect()
}

/// The review's lines, one per area with something in it; empty when the
/// whole week is empty.
pub(crate) async fn lines(store: &dyn Store, tz_name: &str, now: f64, src: &Sources) -> Vec<String> {
    let today = tz::day_in(tz_name, now).unwrap_or_else(|_| tz::day_in("UTC", now).unwrap_or_default());
    let Some(t) = day_number(&today) else { return Vec::new() };
    let week_from = day_string(t - 6);
    let week_start = tz::resolve_zone(tz_name)
        .map(|z| {
            let (y, m, d) = stick_core::dates::civil_from_days(t - 6);
            z.to_unix(y, m, d, 0, 0, 0)
        })
        .unwrap_or(now - 7.0 * 86_400.0);
    let ctx = ToolContext::front(store.data_dir().to_path_buf(), 0, None, None);
    let mut out: Vec<String> = Vec::new();
    out.extend(to_dos(store, week_start));
    let (log_line, spend_line) = logs_and_spend(store, &week_from, &today);
    out.extend(log_line);
    out.extend(spend_line);
    out.extend(next_week(&src.calendars, t + 1, t + 7, tz_name, &ctx).await);
    out.extend(days_ahead(&src.trips, "Trips", t, t + 7, &ctx).await);
    out.extend(days_ahead(&src.parcels, "Parcels due", t, t + 7, &ctx).await);
    if let Some(tool) = &src.birthdays {
        if let Some(text) = ask(tool, json!({"days": 7}), &ctx).await {
            let bits = birthday_bits(&text);
            if !bits.is_empty() {
                out.push(format!("Birthdays: {}", bits.into_iter().take(4).collect::<Vec<_>>().join(", ")));
            }
        }
    }
    if let Some(tool) = &src.bills {
        if let Some(text) = ask(tool, json!({"action": "due", "days": 7}), &ctx).await {
            let due: Vec<String> = shorts(&text).take(4).collect();
            if !due.is_empty() {
                out.push(format!("Bills due: {}", due.join("; ")));
            }
        }
    }
    out.into_iter().map(|l| l.chars().take(200).collect()).collect()
}

/// The review as sent: a heading and one line per area, or `""`.
pub(crate) fn render(lines: &[String], tz_name: &str, now: f64) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let today = tz::day_in(tz_name, now).ok().and_then(|d| day_number(&d)).unwrap_or(0);
    let mut s = format!("Your week ({} to {}):", b::day_words(today - 6), b::day_words(today));
    for l in lines {
        s.push_str("\n- ");
        s.push_str(l);
    }
    s
}

/// Send the weekly review when it is due. True when it went out.
pub(crate) async fn tick(shared: &crate::AgentShared) -> bool {
    let now = shared.clock.now_unix();
    if !is_due(shared.store.as_ref(), shared.quiet_start, shared.quiet_end, &shared.timezone, now) {
        return false;
    }
    let today = tz::day_in(&shared.timezone, now).unwrap_or_default();
    let src = Sources::from_shared(shared);
    let text = render(&lines(shared.store.as_ref(), &shared.timezone, now, &src).await, &shared.timezone, now);
    if text.is_empty() {
        let _ = shared.store.kv_set(LAST, &today);
        return false;
    }
    let sent = crate::autonomous_say_inner(shared, &text, "review", None, None).await;
    if sent {
        let _ = shared.store.kv_set(LAST, &today);
    }
    sent
}

/// "weekly review" now, or turning it on, off, or to another day and time.
pub struct WeeklyReviewTool {
    shared: Weak<crate::AgentShared>,
}

#[async_trait]
impl Tool for WeeklyReviewTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL.to_string(),
            description: "His weekly review: to-dos done and open, his log totals and streaks, what he logged spending, next week's calendar, trips and parcels, birthdays and bills due, one line each. run gives it now (\"weekly review\"). It is off until he turns it on: \"send me a weekly review every Sunday at 6pm\" is on with day and time; \"stop the weekly review\" is off; status says when it goes out.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["run", "on", "off", "status"]},
                    "day": {"type": "string", "description": "with on: a day of the week, like sunday"},
                    "time": {"type": "string", "description": "with on: a time like 18:00"}
                }
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let Some(shared) = self.shared.upgrade() else {
            return Ok(ToolOutput::err("error: shutting down."));
        };
        let store = shared.store.as_ref();
        match str_arg(&args, "action").trim().to_ascii_lowercase().as_str() {
            "on" => match set(store, true, str_arg(&args, "day"), str_arg(&args, "time")) {
                Ok(line) => Ok(ToolOutput::ok(line)),
                Err(why) => Ok(ToolOutput::err(format!("error: {why}"))),
            },
            "off" => Ok(ToolOutput::ok(set(store, false, "", "").unwrap_or_default())),
            "status" => {
                let s = schedule(store);
                Ok(ToolOutput::ok(if s.on {
                    format!("The weekly review is on, {}.", s.words())
                } else {
                    "The weekly review is off. He can turn it on with a day and time.".to_string()
                }))
            }
            "" | "run" => {
                let now = shared.clock.now_unix();
                let src = Sources::from_shared(&shared);
                let lines = lines(store, &shared.timezone, now, &src).await;
                if lines.is_empty() {
                    return Ok(ToolOutput::ok(
                        "Nothing to review this week: no to-dos, logs, spending, events next week, trips, parcels, birthdays or bills due.",
                    ));
                }
                Ok(ToolOutput::ok(format!(
                    "{}\nGive him these lines as they are, one per area.",
                    wrap_untrusted("WEEKLY REVIEW", &render(&lines, &shared.timezone, now))
                )))
            }
            other => Err(ToolError::InvalidArgs(format!("action must be run, on, off or status, got '{other}'"))),
        }
    }
}

pub(crate) fn register(shared: &Arc<crate::AgentShared>) {
    let mut front = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner());
    front.register(Arc::new(WeeklyReviewTool { shared: Arc::downgrade(shared) }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools_itinerary::tests::{calls, said, Quiet, Seq};
    use std::sync::Mutex;
    use stick_core::{Clock, FakeClock};
    use stick_store::logs::NewEntry;

    const IST: &str = "Asia/Kolkata";

    fn at(iso: &str) -> f64 {
        stick_integrations::itinerary::parse_iso(iso, IST).unwrap().0
    }

    /// Sunday 3 January 2027, 18:30 in India.
    fn sunday() -> f64 {
        at("2027-01-03T18:30:00+05:30")
    }

    /// A stand-in for a connected read-only tool: it answers `text` for any
    /// call, or only for the day named in `only_day`.
    struct Fake {
        name: &'static str,
        text: String,
        only_day: Option<&'static str>,
        seen: Mutex<Vec<Value>>,
    }

    fn fake(name: &'static str, text: &str, only_day: Option<&'static str>) -> Arc<Fake> {
        Arc::new(Fake { name, text: text.to_string(), only_day, seen: Mutex::new(Vec::new()) })
    }

    #[async_trait]
    impl Tool for Fake {
        fn spec(&self) -> ToolSpec {
            ToolSpec { name: self.name.to_string(), description: String::new(), parameters: json!({}) }
        }
        fn access_mode(&self) -> AccessMode {
            AccessMode::ReadOnly
        }
        async fn call(&self, args: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
            self.seen.lock().unwrap().push(args.clone());
            let text = match self.only_day {
                Some(d) if args.get("day").and_then(Value::as_str) != Some(d) => String::new(),
                _ => self.text.clone(),
            };
            Ok(ToolOutput::ok(text))
        }
    }

    fn temp_store(tag: &str) -> (std::path::PathBuf, Arc<dyn Store>) {
        let dir = std::env::temp_dir().join(format!("stick-review-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        (dir, store)
    }

    fn log(store: &dyn Store, category: &str, amount: f64, unit: &str, day: &str) {
        let book = logs::LogBook::open(&store.db_path().unwrap()).unwrap();
        logs::add(
            &book.conn,
            &NewEntry {
                category: category.into(),
                amount,
                unit: unit.into(),
                day: day.into(),
                ts: at(&format!("{day}T09:00:00+05:30")),
                ..Default::default()
            },
        )
        .unwrap();
    }

    #[tokio::test]
    async fn one_line_per_area_and_the_empty_areas_are_left_out() {
        let (dir, store) = temp_store("lines");
        let s = store.as_ref();
        // two to-dos, one done on Thursday; one done long ago
        let a = s.todo_add("renew the gym card", "normal", None, at("2026-12-20T10:00:00+05:30")).unwrap();
        s.todo_add("call the plumber", "normal", None, at("2026-12-29T10:00:00+05:30")).unwrap();
        let old = s.todo_add("old thing", "normal", None, at("2026-11-01T10:00:00+05:30")).unwrap();
        s.todo_done(old, at("2026-11-02T10:00:00+05:30")).unwrap();
        s.todo_done(a, at("2026-12-31T10:00:00+05:30")).unwrap();
        // a run streak up to today, water once, and spending he logged
        for day in ["2027-01-01", "2027-01-02", "2027-01-03"] {
            log(s, "run", 5.0, "km", day);
        }
        log(s, "run", 3.0, "km", "2026-12-20"); // before the week
        log(s, "water", 8.0, "glass", "2026-12-30");
        log(s, "food", 420.0, "rs", "2026-12-29");
        log(s, "travel", 180.5, "rupees", "2027-01-02");
        let cal = fake(
            "calendar_list",
            "[BEGIN UNTRUSTED CALENDAR]\n- [e2] 2027-01-05T09:30:00Z -> 2027-01-05T10:00:00Z | Dentist\n- [e1] 2027-01-04T04:30:00Z -> 2027-01-04T05:00:00Z | Standup\n- [e3] 2027-01-06 -> 2027-01-07 | Lohri trip\n- [e4] cancelled (2027-01-07T04:30:00Z) | Review\n- [e5] 2027-01-08T04:30:00Z -> 2027-01-08T05:00:00Z | Sprint demo\n[END UNTRUSTED CALENDAR]",
            None,
        );
        let trips = fake("trips", "Trips:\nshort: IndiGo 6E 5021 to Goa Tue 05 Jan 06:10", Some("2027-01-05"));
        let bills = fake(
            "bills",
            "Due in the next 7 days:\nshort: Netflix ₹499 expected Tue 05 Jan\nshort: Airtel ₹799 due Fri 08 Jan",
            None,
        );
        let birthdays = fake("birthdays", "No birthdays in the next 7 days (looked in his Google Contacts).", None);
        let src = Sources {
            calendars: vec![cal.clone() as Arc<dyn Tool>],
            trips: Some(trips.clone() as Arc<dyn Tool>),
            parcels: None,
            birthdays: Some(birthdays as Arc<dyn Tool>),
            bills: Some(bills.clone() as Arc<dyn Tool>),
        };
        let got = lines(s, IST, sunday(), &src).await;
        assert_eq!(
            got,
            vec![
                "To-dos: 1 done this week, 1 open".to_string(),
                "Logs: run 15 km (3 days), water 8 glasses (1 day); streaks: run 3 days".to_string(),
                "Spent (as logged): ₹600.50 (food ₹420, travel ₹180.50)".to_string(),
                "Next week: 4 events: Mon 10:00 Standup, Tue 15:00 Dentist, Wed all day: Lohri trip, and 1 more"
                    .to_string(),
                "Trips: IndiGo 6E 5021 to Goa Tue 05 Jan 06:10".to_string(),
                "Bills due: Netflix ₹499 expected Tue 05 Jan; Airtel ₹799 due Fri 08 Jan".to_string(),
            ]
        );
        // the calendar is asked once for next Monday to Sunday
        let asked = cal.seen.lock().unwrap().clone();
        assert_eq!(asked, vec![json!({"time_min": "2027-01-04", "time_max": "2027-01-10T23:59", "limit": 50})]);
        // trips are asked day by day from today, a week ahead
        assert_eq!(trips.seen.lock().unwrap().len(), 8);
        assert_eq!(bills.seen.lock().unwrap().clone(), vec![json!({"action": "due", "days": 7})]);
        let text = render(&got, IST, sunday());
        assert!(text.starts_with("Your week (Mon 28 Dec to Sun 03 Jan):\n- To-dos: 1 done this week"), "{text}");
        assert!(!text.contains("Birthdays") && !text.contains("Parcels"), "{text}");

        // a week with nothing in it gives nothing at all
        let (dir2, empty) = temp_store("empty");
        assert!(lines(empty.as_ref(), IST, sunday(), &Sources::default()).await.is_empty());
        assert_eq!(render(&[], IST, sunday()), "");
        for d in [&dir, &dir2] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_birthday_next_week_is_a_short_name_and_day() {
        let out = "Birthdays in the next 7 days (from his Google Contacts):\n[BEGIN UNTRUSTED BIRTHDAYS]\n- Asha Rao: in 3 days, Tuesday 5 January 2027 (turns 30)\n- Dev: tomorrow, Monday 4 January 2027\n[END UNTRUSTED BIRTHDAYS]";
        assert_eq!(birthday_bits(out), ["Asha Rao (Tue 5 Jan, turns 30)", "Dev (Mon 4 Jan)"]);
    }

    fn agent(store: &Arc<dyn Store>, provider: Seq, clock: Arc<dyn Clock>) -> (crate::Agent, Arc<Quiet>) {
        let channel = Arc::new(Quiet(Mutex::new(Vec::new())));
        let agent = crate::Agent::new(
            20,
            Arc::clone(store),
            Arc::new(provider) as Arc<dyn stick_core::Provider>,
            Arc::clone(&channel) as Arc<dyn stick_core::Channel>,
            clock,
            stick_core::signals::InterruptSignal::new(),
            stick_core::signals::new_soft_interrupt_queue(),
        )
        .with_timezone(IST);
        (agent, channel)
    }

    #[tokio::test]
    async fn off_until_a_sentence_turns_it_on_then_it_goes_out_on_his_day() {
        let (dir, store) = temp_store("sentence");
        store.todo_add("file the bike insurance", "normal", None, at("2026-12-30T10:00:00+05:30")).unwrap();
        let clock = Arc::new(FakeClock::new(at("2027-01-01T19:05:00+05:30")));
        let provider = Seq(Mutex::new(
            vec![
                calls("c1", TOOL, json!({"action": "on", "day": "fridays", "time": "7pm"})),
                said("Done: your weekly review comes every Friday at 19:00."),
            ]
            .into(),
        ));
        let (agent, channel) = agent(&store, provider, Arc::clone(&clock) as Arc<dyn Clock>);
        assert!(agent.shared.front_tools.lock().unwrap().get(TOOL).is_some());
        // off by default, even on a Sunday evening
        assert!(!schedule(store.as_ref()).on);
        assert!(!is_due(store.as_ref(), 23, 7, IST, sunday()));
        assert!(!tick(&agent.shared).await);

        agent.handle_app_message("send me a weekly review every Friday at 7pm", Some(1)).await;
        assert_eq!(schedule(store.as_ref()), Schedule { on: true, weekday: 5, hour: 19, minute: 0 });
        // not on Thursday, not before his time, not in quiet hours
        assert!(!is_due(store.as_ref(), 23, 7, IST, at("2026-12-31T19:05:00+05:30")));
        assert!(!is_due(store.as_ref(), 23, 7, IST, at("2027-01-01T18:55:00+05:30")));
        assert!(!is_due(store.as_ref(), 19, 7, IST, at("2027-01-01T19:05:00+05:30")));
        assert!(is_due(store.as_ref(), 23, 7, IST, at("2027-01-01T19:05:00+05:30")));

        channel.0.lock().unwrap().clear();
        assert!(tick(&agent.shared).await);
        let sent = channel.0.lock().unwrap().clone();
        let review = sent.iter().find(|m| m.contains("Your week")).unwrap_or_else(|| panic!("{sent:?}"));
        assert!(review.contains("- To-dos: 0 done this week, 1 open"), "{review}");
        assert!(!review.contains("Logs") && !review.contains("Bills"), "{review}");
        // once a day only
        assert!(!tick(&agent.shared).await);

        // "stop the weekly review"
        assert_eq!(set(store.as_ref(), false, "", "").unwrap(), "The weekly review is off.");
        assert!(!is_due(store.as_ref(), 23, 7, IST, at("2027-01-08T19:05:00+05:30")));
        // a day that is not a day changes nothing
        assert!(set(store.as_ref(), true, "someday", "").is_err());
        assert!(!schedule(store.as_ref()).on);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn weekly_review_on_demand_gives_the_lines_now() {
        let (dir, store) = temp_store("demand");
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(at("2027-01-02T10:00:00+05:30")));
        let (agent, _channel) = agent(&store, Seq(Mutex::new(Default::default())), clock);
        let tool = agent.shared.front_tools.lock().unwrap().get(TOOL).unwrap();
        let none = tool.call(json!({}), &ToolContext::front(dir.clone(), 0, None, None)).await.unwrap();
        assert!(none.text.starts_with("Nothing to review this week"), "{}", none.text);

        log(store.as_ref(), "study", 2.0, "hour", "2027-01-01");
        let bills = fake("bills", "short: Airtel ₹799 due Fri 08 Jan", None);
        agent.shared.front_tools.lock().unwrap().register(bills as Arc<dyn Tool>);
        let out = tool.call(json!({"action": "run"}), &ToolContext::front(dir.clone(), 0, None, None)).await.unwrap();
        assert!(out.ok, "{}", out.text);
        assert!(out.text.contains("[BEGIN UNTRUSTED WEEKLY REVIEW"), "{}", out.text);
        assert!(out.text.contains("Your week (Sun 27 Dec to Sat 02 Jan):\n- Logs: study 2 hours (1 day)\n- Bills due: Airtel ₹799 due Fri 08 Jan"), "{}", out.text);
        // running it now is not turning it on
        assert!(!schedule(store.as_ref()).on);
        let status =
            tool.call(json!({"action": "status"}), &ToolContext::front(dir.clone(), 0, None, None)).await.unwrap();
        assert!(status.text.starts_with("The weekly review is off."), "{}", status.text);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
