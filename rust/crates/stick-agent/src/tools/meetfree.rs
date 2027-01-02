//! Free time for a meeting on a calendar that is not Google, and the people
//! an invite goes to. Shared by `outlook_free_time` / `outlook_calendar_manage`
//! and `caldav_free_time` / `caldav_manage`.
//!
//! Free stretches are cut from his working hours on each day of the window
//! (what he set with the `work_hours` key, or 09:00-18:00), weekdays only
//! unless asked, and shown in his own zone.

#![deny(unsafe_code)]

use crate::tools_caldav::{parse_when, weekday_of};
use serde_json::Value;
use stick_core::dates::{civil_from_days, days_from_civil};
use stick_core::tz::{self, Zone};
use stick_core::{Store, ToolError};
use stick_integrations::caldav::Moment;

/// Where his own working hours are kept, as "HH:MM-HH:MM".
pub(crate) const WORK_HOURS_KEY: &str = "work_hours";
/// Working hours when he has set none: 9 to 6.
pub(crate) const DEFAULT_HOURS: (u32, u32) = (9 * 60, 18 * 60);
/// The most people one invite is sent to from here.
pub(crate) const MAX_ATTENDEES: usize = 20;

/// "9-18", "09:00-18:30", "10am-7pm" as minutes of the day.
pub(crate) fn parse_hours(raw: &str) -> Option<(u32, u32)> {
    let low = raw.trim().to_ascii_lowercase().replace(' ', "");
    let (a, b) = low.split_once(['-', '\u{2013}']).or_else(|| low.split_once("to"))?;
    let one = |s: &str| -> Option<u32> {
        let (num, pm, am) = if let Some(n) = s.strip_suffix("pm") {
            (n, true, false)
        } else if let Some(n) = s.strip_suffix("am") {
            (n, false, true)
        } else {
            (s, false, false)
        };
        let (h, m) = match num.split_once(':') {
            Some((h, m)) => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
            None => (num.parse::<u32>().ok()?, 0),
        };
        let h = match (pm, am) {
            (true, _) if h < 12 => h + 12,
            (_, true) if h == 12 => 0,
            _ => h,
        };
        (h <= 24 && m < 60 && h * 60 + m <= 24 * 60).then_some(h * 60 + m)
    };
    let (s, e) = (one(a)?, one(b)?);
    (e > s).then_some((s, e))
}

/// The hours for this search: what the call names, else what he set, else
/// 9-6. With `keep_hours: true` (he said these are his usual hours) the
/// hours named are kept for later searches.
pub(crate) fn work_hours(store: Option<&dyn Store>, args: &Value) -> Result<(u32, u32), ToolError> {
    let arg = args.get("hours").and_then(Value::as_str).unwrap_or("");
    if !arg.trim().is_empty() {
        let got = parse_hours(arg)
            .ok_or_else(|| ToolError::InvalidArgs("hours must look like 09:00-18:00 or 10am-7pm".to_string()))?;
        if args.get("keep_hours").and_then(Value::as_bool).unwrap_or(false) {
            if let Some(st) = store {
                let _ = st.kv_set(WORK_HOURS_KEY, &format!("{}-{}", hm(got.0), hm(got.1)));
            }
        }
        return Ok(got);
    }
    Ok(store
        .and_then(|s| s.kv_get(WORK_HOURS_KEY).ok().flatten())
        .and_then(|v| parse_hours(&v))
        .unwrap_or(DEFAULT_HOURS))
}

fn hm(m: u32) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// The window of a search from `time_min`/`time_max` (a bare end day is whole);
/// by default from now for seven days.
pub(crate) fn window(args: &Value, zone: &Zone, now: f64) -> Result<(f64, f64), ToolError> {
    let bound = |key: &str, default: f64, end: bool| -> Result<f64, ToolError> {
        let raw = args.get(key).and_then(Value::as_str).unwrap_or("").trim();
        if raw.is_empty() {
            return Ok(default);
        }
        match parse_when(raw, zone) {
            Some(Moment::Day(d)) if end => Ok(Moment::Day(d + 1).unix_in(zone)),
            Some(m) => Ok(m.unix_in(zone)),
            None => Err(ToolError::InvalidArgs(format!("{key} must look like 2027-01-08 or 2027-01-08T09:00"))),
        }
    };
    let from = bound("time_min", now, false)?.max(now);
    let to = bound("time_max", from + 7.0 * 86_400.0, true)?;
    if to <= from {
        return Err(ToolError::InvalidArgs("time_max must be after time_min (and in the future)".to_string()));
    }
    if to - from > 31.0 * 86_400.0 {
        return Err(ToolError::InvalidArgs("look at most a month at a time".to_string()));
    }
    Ok((from, to))
}

/// The meeting length asked for, in minutes (default 30).
pub(crate) fn duration_mins(args: &Value) -> Result<i64, ToolError> {
    let d = args.get("duration").and_then(Value::as_i64).unwrap_or(30);
    if !(5..=600).contains(&d) {
        return Err(ToolError::InvalidArgs("duration is minutes, between 5 and 600".to_string()));
    }
    Ok(d)
}

fn merged(busy: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut b: Vec<(f64, f64)> = busy.iter().copied().filter(|(s, e)| e > s).collect();
    b.sort_by(|a, c| a.0.partial_cmp(&c.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (s, e) in b {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// The stretches at least `need` seconds long, inside his working hours on
/// each day of `from..to` (weekdays only unless `weekends`), not covered by
/// any busy block. Starts are rounded up to the quarter hour.
pub(crate) fn free_slots(
    busy: &[(f64, f64)],
    from: f64,
    to: f64,
    zone: &Zone,
    hours: (u32, u32),
    need: f64,
    weekends: bool,
) -> Vec<(f64, f64)> {
    let busy = merged(busy);
    let day_of = |t: f64| {
        let l = zone.local_datetime(t);
        days_from_civil(l.year, l.month, l.day)
    };
    let quarter = |t: f64| (t / 900.0).ceil() * 900.0;
    let at = |day: i64, mins: u32| {
        let (y, m, d) = civil_from_days(day + i64::from(mins / (24 * 60)));
        let mins = mins % (24 * 60);
        zone.to_unix(y, m, d, mins / 60, mins % 60, 0)
    };
    let mut out = Vec::new();
    for day in day_of(from)..=day_of(to) {
        let wd = (day + 3).rem_euclid(7);
        if !weekends && wd >= 5 {
            continue;
        }
        let ws = at(day, hours.0).max(from);
        let we = at(day, hours.1).min(to);
        let mut cursor = quarter(ws);
        for &(s, e) in &busy {
            if e <= cursor || s >= we {
                continue;
            }
            if s - cursor >= need {
                out.push((cursor, s));
            }
            cursor = quarter(cursor.max(e));
            if cursor >= we {
                break;
            }
        }
        if we - cursor >= need {
            out.push((cursor, we));
        }
    }
    out
}

/// One line per free stretch, in his zone: "- Mon 2027-01-11 09:00 -> 12:00 (3h)".
pub(crate) fn slot_lines(slots: &[(f64, f64)], zone: &Zone, zname: &str, limit: usize) -> Vec<String> {
    let mut lines: Vec<String> = slots
        .iter()
        .take(limit)
        .map(|&(s, e)| {
            let mins = ((e - s) / 60.0).round() as i64;
            let len = match (mins / 60, mins % 60) {
                (0, m) => format!("{m}m"),
                (h, 0) => format!("{h}h"),
                (h, m) => format!("{h}h{m:02}"),
            };
            format!(
                "- {} {} -> {} ({len})",
                weekday_of(&Moment::At(s), zone),
                tz::fmt_in(zname, s, "%Y-%m-%d %H:%M").unwrap_or_default(),
                tz::fmt_in(zname, e, "%H:%M").unwrap_or_default()
            )
        })
        .collect();
    if slots.len() > limit {
        lines.push(format!("({} more free stretches; narrow the window to see them)", slots.len() - limit));
    }
    lines
}

/// The header of a free-time answer: hours, zone and length.
pub(crate) fn header(hours: (u32, u32), weekends: bool, zname: &str, need_mins: i64) -> String {
    format!(
        "Free for {need_mins} minutes or more, within {}-{} {} ({zname}):",
        hm(hours.0),
        hm(hours.1),
        if weekends { "every day" } else { "on weekdays" }
    )
}

/// The addresses an invite goes to, checked: plain addresses only, no
/// repeats, at most [`MAX_ATTENDEES`].
pub(crate) fn attendees(args: &Value, key: &str) -> Result<Vec<String>, ToolError> {
    let raw: Vec<String> = match args.get(key) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(s)) => s.split([',', ';']).map(str::to_string).collect(),
        Some(_) => return Err(ToolError::InvalidArgs(format!("{key} is a list of email addresses"))),
    };
    let mut out: Vec<String> = Vec::new();
    for a in raw {
        let a = a.trim().trim_start_matches("mailto:").to_string();
        if a.is_empty() {
            continue;
        }
        let ok = a.len() <= 254
            && a.split_once('@').is_some_and(|(u, d)| !u.is_empty() && d.contains('.') && !d.starts_with('.'))
            && !a.chars().any(|c| c.is_whitespace() || c.is_control() || "<>,;:\"()[]\\".contains(c));
        if !ok {
            return Err(ToolError::InvalidArgs(format!(
                "{a:?} is not an email address; look the person up with contacts_find first"
            )));
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&a)) {
            out.push(a);
        }
    }
    if out.len() > MAX_ATTENDEES {
        return Err(ToolError::InvalidArgs(format!("an invite from here goes to at most {MAX_ATTENDEES} people")));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hours_are_read_in_the_ways_he_says_them() {
        assert_eq!(parse_hours("9-18"), Some((540, 1080)));
        assert_eq!(parse_hours("09:30 - 18:00"), Some((570, 1080)));
        assert_eq!(parse_hours("10am-7pm"), Some((600, 1140)));
        assert_eq!(parse_hours("18-9"), None);
        assert_eq!(parse_hours("lunch"), None);
    }

    #[test]
    fn free_stretches_fall_inside_working_hours_between_busy_blocks() {
        let zone = tz::resolve_zone("Asia/Kolkata").unwrap();
        // Mon 2027-01-11 to Tue 2027-01-12 (whole days) in Kolkata.
        let from = zone.to_unix(2027, 1, 11, 0, 0, 0);
        let to = zone.to_unix(2027, 1, 13, 0, 0, 0);
        let busy = [(zone.to_unix(2027, 1, 11, 10, 0, 0), zone.to_unix(2027, 1, 11, 17, 50, 0))];
        let slots = free_slots(&busy, from, to, &zone, DEFAULT_HOURS, 1800.0, false);
        let lines = slot_lines(&slots, &zone, "Asia/Kolkata", 10);
        assert_eq!(
            lines,
            vec!["- Mon 2027-01-11 09:00 -> 10:00 (1h)", "- Tue 2027-01-12 09:00 -> 18:00 (9h)"],
            "the 10 minutes left at 17:50 are too short and the start is rounded"
        );
        // A weekend is skipped unless asked for.
        let sat = zone.to_unix(2027, 1, 9, 0, 0, 0);
        assert!(free_slots(&[], sat, sat + 86_400.0, &zone, DEFAULT_HOURS, 1800.0, false).is_empty());
        assert_eq!(free_slots(&[], sat, sat + 86_400.0, &zone, DEFAULT_HOURS, 1800.0, true).len(), 1);
    }

    #[test]
    fn invite_addresses_are_checked_and_deduplicated() {
        let got = attendees(
            &json!({"attendees": ["priya@example.com", "PRIYA@example.com", " sam@example.org "]}),
            "attendees",
        )
        .unwrap();
        assert_eq!(got, vec!["priya@example.com", "sam@example.org"]);
        assert!(attendees(&json!({"attendees": ["Priya"]}), "attendees").is_err());
        assert!(attendees(&json!({"attendees": ["a@b.com\r\nBCC:x@y.com"]}), "attendees").is_err());
        assert!(attendees(&json!({}), "attendees").unwrap().is_empty());
    }
}
