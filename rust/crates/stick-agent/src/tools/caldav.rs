//! His calendar on any CalDAV server, offered only when `caldav.json` in the
//! data folder or `STICK_CALDAV_*` settings name one:
//! - `caldav_list`: the events in a window, one line each, in his zone
//! - `caldav_manage`: add, move or delete one event, after his tap on a card;
//!   an add or move can invite people (ATTENDEE lines)
//! - `caldav_free_time`: free stretches on his own calendar for a meeting
//!
//! The collection address must be https unless it is on this machine. The
//! password is the secret named in the setup, scoped to the collection's host.

#![deny(unsafe_code)]

use crate::tools::ApprovalBroker;
use crate::tools_approval::{clip_str, str_arg, wrap_untrusted, ApprovalNonces};
use crate::tools_google::{env_map_with_cfg, rfc3339_to_unix};
use crate::tools_meetfree as meetfree;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use stick_core::clock::Clock;
use stick_core::dates::days_from_civil;
use stick_core::tz::{self, Zone};
use stick_core::{AccessMode, Config, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_integrations::caldav::{self, CalDav, CalDavAccount, Moment, Repeat};

/// The calendar collection from `data_dir/caldav.json` (`url`, `user`,
/// `secret_name`) or `STICK_CALDAV_URL`, `STICK_CALDAV_USER` and
/// `STICK_CALDAV_SECRET`; the settings win. `None` without a url and user, or
/// when the url is plain http to another machine.
pub(crate) fn detect_caldav(data_dir: &Path, cfg: Option<&Config>) -> Option<CalDavAccount> {
    let env = env_map_with_cfg(cfg);
    let from_file: Option<Value> =
        fs::read_to_string(data_dir.join("caldav.json")).ok().and_then(|s| serde_json::from_str(&s).ok());
    let pick = |env_key: &str, file_key: &str| {
        let e = env.get(env_key).map(|s| s.trim().to_string()).unwrap_or_default();
        if !e.is_empty() {
            return e;
        }
        from_file.as_ref().and_then(|v| v.get(file_key)).and_then(Value::as_str).unwrap_or("").trim().to_string()
    };
    let url = pick("STICK_CALDAV_URL", "url");
    let user = pick("STICK_CALDAV_USER", "user");
    if url.is_empty() || user.is_empty() {
        return None;
    }
    CalDavAccount::new(&url, &user, &pick("STICK_CALDAV_SECRET", "secret_name"))
}

pub(crate) fn zone_of(name: &str) -> Zone {
    tz::resolve_zone(name).unwrap_or_else(|_| Zone::utc())
}

/// `2027-01-08` (a whole day), `2027-01-08T09:00` (his zone) or RFC 3339.
pub(crate) fn parse_when(raw: &str, zone: &Zone) -> Option<Moment> {
    let s = raw.trim();
    if let Some(t) = rfc3339_to_unix(s) {
        return Some(Moment::At(t));
    }
    let re = regex::Regex::new(r"^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2}))?)?$").ok()?;
    let c = re.captures(s)?;
    let y: i64 = c[1].parse().ok()?;
    let m: u32 = c[2].parse().ok()?;
    let d: u32 = c[3].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    match c.get(4) {
        None => Some(Moment::Day(days_from_civil(y, m, d))),
        Some(h) => {
            let hh: u32 = h.as_str().parse().ok()?;
            let mm: u32 = c[5].parse().ok()?;
            let ss: u32 = c.get(6).and_then(|g| g.as_str().parse().ok()).unwrap_or(0);
            (hh < 24 && mm < 60).then(|| Moment::At(zone.to_unix(y, m, d, hh, mm, ss)))
        }
    }
}

pub(crate) fn rfc3339_in(zone: &Zone, t: f64) -> String {
    let l = zone.local_datetime(t);
    let off = l.offset_secs;
    let zone_part = if off == 0 {
        "Z".to_string()
    } else {
        let a = off.unsigned_abs();
        format!("{}{:02}:{:02}", if off < 0 { '-' } else { '+' }, a / 3600, (a % 3600) / 60)
    };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{zone_part}", l.year, l.month, l.day, l.hour, l.minute, l.second)
}

pub(crate) fn day_text(d: i64) -> String {
    let (y, m, dd) = stick_core::dates::civil_from_days(d);
    format!("{y:04}-{m:02}-{dd:02}")
}

pub(crate) fn weekday_of(m: &Moment, zone: &Zone) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let day = match *m {
        Moment::Day(d) => d,
        Moment::At(t) => {
            let l = zone.local_datetime(t);
            days_from_civil(l.year, l.month, l.day)
        }
    };
    DAYS[(day + 3).rem_euclid(7) as usize].to_string()
}

/// "Fri 2027-01-08 09:00 -> 10:00" or "Sat 2027-01-09 -> Sun 2027-01-10 (all day)", for a card.
pub(crate) fn human_span(s: &Moment, e: &Moment, zone: &Zone, zone_name: &str) -> String {
    match (s, e) {
        (Moment::Day(a), Moment::Day(b)) => {
            let last = (*b - 1).max(*a);
            if last == *a {
                format!("{} {} (all day)", weekday_of(s, zone), day_text(*a))
            } else {
                format!(
                    "{} {} -> {} {} (all day)",
                    weekday_of(s, zone),
                    day_text(*a),
                    weekday_of(&Moment::Day(last), zone),
                    day_text(last)
                )
            }
        }
        _ => {
            let (a, b) = (s.unix_in(zone), e.unix_in(zone));
            let la = tz::fmt_in(zone_name, a, "%Y-%m-%d %H:%M").unwrap_or_default();
            let same_day = tz::day_in(zone_name, a).ok() == tz::day_in(zone_name, b).ok();
            let lb = if same_day {
                tz::fmt_in(zone_name, b, "%H:%M").unwrap_or_default()
            } else {
                format!("{} {}", weekday_of(e, zone), tz::fmt_in(zone_name, b, "%Y-%m-%d %H:%M").unwrap_or_default())
            };
            format!("{} {la} -> {lb} ({zone_name})", weekday_of(s, zone))
        }
    }
}

// ---------------- caldav_list ----------------

pub struct CalDavListTool {
    cal: CalDav,
    clock: Arc<dyn Clock>,
    tz: String,
}

impl CalDavListTool {
    pub(crate) fn new(cal: CalDav, clock: Arc<dyn Clock>, tz: String) -> Self {
        Self { cal, clock, tz }
    }
}

#[async_trait]
impl Tool for CalDavListTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "caldav_list".to_string(),
            description: "What is on his CalDAV calendar (Fastmail, Nextcloud, iCloud or a work server). Give a window as time_min/time_max (2027-01-08 or 2027-01-08T09:00, his own zone; default the next 7 days). One line per event: both ends, the weekday, the zone and the id caldav_manage takes. Daily and weekly repeats are listed on each date; a repeat with another rule is listed once and the line says so. query keeps events whose title or place contains it.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "time_min": {"type": "string"},
                    "time_max": {"type": "string"},
                    "query": {"type": "string"},
                    "limit": {"type": "integer"}
                },
                "required": []
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::ReadOnly
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let zone = zone_of(&self.tz);
        let now = self.clock.now_unix();
        let bound = |key: &str, default: f64, end: bool| -> Result<f64, ToolError> {
            let raw = str_arg(&args, key);
            if raw.is_empty() {
                return Ok(default);
            }
            match parse_when(raw, &zone) {
                // A bare day as the end of a window means the whole of that day.
                Some(Moment::Day(d)) if end => Ok(Moment::Day(d + 1).unix_in(&zone)),
                Some(m) => Ok(m.unix_in(&zone)),
                None => Err(ToolError::InvalidArgs(format!("{key} must look like 2027-01-08 or 2027-01-08T09:00"))),
            }
        };
        let from = bound("time_min", now, false)?;
        let to = bound("time_max", from + 7.0 * 86_400.0, true)?;
        if to <= from {
            return Err(ToolError::InvalidArgs("time_max must be after time_min".to_string()));
        }
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25).clamp(1, 50) as usize;
        let query = str_arg(&args, "query").to_lowercase();
        let resources = match self.cal.query(from, to).await {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("Calendar read failed: {e}"))),
        };
        let mut rows: Vec<(f64, String)> = Vec::new();
        for res in &resources {
            let events = caldav::parse_events(&res.data, &zone);
            let replaced: Vec<Moment> = events.iter().filter_map(|e| e.recurrence_id).collect();
            for ev in &events {
                if !query.is_empty()
                    && !ev.summary.to_lowercase().contains(&query)
                    && !ev.location.to_lowercase().contains(&query)
                {
                    continue;
                }
                let skip: &[Moment] = if ev.recurrence_id.is_none() { &replaced } else { &[] };
                let (list, rep) = caldav::occurrences(ev, from, to, &zone, skip);
                for (s, e) in list {
                    let when = match (s, e) {
                        (Moment::Day(a), Moment::Day(b)) => {
                            let last = (b - 1).max(a);
                            if last == a {
                                format!("{} ({}, all day", day_text(a), weekday_of(&s, &zone))
                            } else {
                                format!(
                                    "{} -> {} ({}-{}, all day",
                                    day_text(a),
                                    day_text(last),
                                    weekday_of(&s, &zone),
                                    weekday_of(&Moment::Day(last), &zone)
                                )
                            }
                        }
                        _ => format!(
                            "{} -> {} ({}, {}",
                            rfc3339_in(&zone, s.unix_in(&zone)),
                            rfc3339_in(&zone, e.unix_in(&zone)),
                            weekday_of(&s, &zone),
                            if self.tz.trim().is_empty() { "UTC" } else { self.tz.trim() }
                        ),
                    };
                    let note = match &rep {
                        Repeat::Once if ev.recurrence_id.is_some() => {
                            ", one changed date of a repeating event".to_string()
                        }
                        Repeat::Once => String::new(),
                        Repeat::Expanded => ", repeats".to_string(),
                        Repeat::FirstOnly(f) => {
                            format!(", repeats {f}: only its first date is shown, later dates are not listed here")
                        }
                    };
                    let title = if ev.summary.trim().is_empty() {
                        "(untitled)".to_string()
                    } else {
                        clip_str(ev.summary.trim(), 120)
                    };
                    let place = if ev.location.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" (at {})", clip_str(ev.location.trim(), 80))
                    };
                    rows.push((s.unix_in(&zone), format!("- [{}] {when}{note}) | {title}{place}", res.id)));
                }
            }
        }
        if rows.is_empty() {
            return Ok(ToolOutput::ok("No calendar events in that range."));
        }
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let total = rows.len();
        let mut lines: Vec<String> = rows.into_iter().take(limit).map(|(_, l)| l).collect();
        if total > limit {
            lines.push(format!("({} more in this window; narrow it or raise limit)", total - limit));
        }
        Ok(ToolOutput::ok(wrap_untrusted("CALENDAR", &lines.join("\n"))))
    }
}

// ---------------- caldav_manage ----------------

/// What the card says about who sends the invites: the server, when it says
/// it handles scheduling; otherwise plainly that it may not.
pub(crate) fn invite_note(server_sends: Option<bool>) -> &'static str {
    match server_sends {
        Some(true) => "your calendar server sends them the invite",
        _ => "your calendar server may not send invites itself, so they may not hear of it unless you tell them",
    }
}

pub struct CalDavManageTool {
    cal: CalDav,
    clock: Arc<dyn Clock>,
    tz: String,
    nonces: Arc<ApprovalNonces>,
    broker: Option<Arc<dyn ApprovalBroker>>,
}

impl CalDavManageTool {
    pub(crate) fn new(
        cal: CalDav,
        clock: Arc<dyn Clock>,
        tz: String,
        nonces: Arc<ApprovalNonces>,
        broker: Option<Arc<dyn ApprovalBroker>>,
    ) -> Self {
        Self { cal, clock, tz, nonces, broker }
    }

    fn zone_name(&self) -> String {
        if self.tz.trim().is_empty() {
            "UTC".to_string()
        } else {
            self.tz.trim().to_string()
        }
    }

    /// The new start and end from `start`/`end`. An all-day end is its last
    /// day; without an end a timed event lasts `keep` seconds (or an hour)
    /// and an all-day one `keep_days` days (or one).
    fn span(
        &self,
        args: &Value,
        zone: &Zone,
        keep: Option<f64>,
        keep_days: Option<i64>,
    ) -> Result<(Moment, Moment), ToolError> {
        let start = parse_when(str_arg(args, "start"), zone).ok_or_else(|| {
            ToolError::InvalidArgs("start must look like 2027-01-08 (all day) or 2027-01-08T09:00".to_string())
        })?;
        let end_raw = str_arg(args, "end");
        let end = if end_raw.is_empty() {
            match start {
                Moment::Day(d) => Moment::Day(d + keep_days.unwrap_or(1).max(1)),
                Moment::At(t) => Moment::At(t + keep.filter(|k| *k > 0.0).unwrap_or(3600.0)),
            }
        } else {
            match (start, parse_when(end_raw, zone)) {
                (Moment::Day(_), Some(Moment::Day(d))) => Moment::Day(d + 1),
                (Moment::At(_), Some(Moment::At(t))) => Moment::At(t),
                (_, Some(_)) => {
                    return Err(ToolError::InvalidArgs("start and end must both be days or both be times".to_string()))
                }
                (_, None) => return Err(ToolError::InvalidArgs("end must look like start".to_string())),
            }
        };
        if end.unix_in(zone) <= start.unix_in(zone) {
            return Err(ToolError::InvalidArgs("end must be after start".to_string()));
        }
        Ok((start, end))
    }

    /// The card's words for an invite, with the addresses (and him as the
    /// organizer, when his sign-in is an address) kept in the card's args.
    /// Whether the server sends invites itself is asked, never assumed.
    async fn invite_part(&self, clean: &mut Value, invite: Vec<String>) -> String {
        let organizer = self.cal.account.user.trim().to_string();
        let organizer = if organizer.contains('@') { organizer } else { String::new() };
        if let Some(o) = clean.as_object_mut() {
            o.insert("attendees".to_string(), json!(invite));
            o.insert("organizer".to_string(), json!(organizer));
        }
        if invite.is_empty() {
            return String::new();
        }
        let sends = if organizer.is_empty() { None } else { self.cal.auto_schedules().await };
        format!(", and invite {} ({})", invite.join(", "), invite_note(sends))
    }

    /// The object with the invite from the card added, and the words for it.
    fn invite_after_tap(card: &Value, ics: &str) -> Result<(String, String), String> {
        let invite: Vec<String> = card
            .get("attendees")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if invite.is_empty() {
            return Ok((ics.to_string(), String::new()));
        }
        let org = str_arg(card, "organizer").trim();
        let body = caldav::with_attendees(ics, (!org.is_empty()).then_some(org), &invite)?;
        Ok((body, format!(" Invited {}.", invite.join(", "))))
    }

    /// The one event at `id` (its master when it repeats) and the object's ETag.
    async fn read_event(&self, id: &str, zone: &Zone) -> Result<(String, String, caldav::VEvent), String> {
        let (ics, etag) = self.cal.get(id).await?;
        let events = caldav::parse_events(&ics, zone);
        let ev = events
            .iter()
            .find(|e| e.recurrence_id.is_none())
            .or(events.first())
            .cloned()
            .ok_or_else(|| "that calendar entry holds no event".to_string())?;
        Ok((ics, etag, ev))
    }
}

#[async_trait]
impl Tool for CalDavManageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "caldav_manage".to_string(),
            description: "Add, move or delete one event on his CalDAV calendar. Shown to him on an approval card first; nothing changes before his tap. Times are 2027-01-08 for an all-day event (end is its last day) or 2027-01-08T09:00 in his own zone. add needs summary and start (end defaults to an hour later); move and delete need the event_id from caldav_list, and move needs the new start (the length is kept unless end is given). A repeating event is moved or deleted as a whole series only with series: true. attendees (email addresses) on add or move invites them: the card names every one and says whether his server sends the invites itself.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["add", "move", "delete"]},
                    "event_id": {"type": "string"},
                    "summary": {"type": "string"},
                    "start": {"type": "string"},
                    "end": {"type": "string"},
                    "location": {"type": "string"},
                    "description": {"type": "string"},
                    "series": {"type": "boolean"},
                    "attendees": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["action"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let approved = self.nonces.consume_if_valid("caldav_manage", &args);
        let (_, mut clean) = ApprovalNonces::strip_nonce(&args);
        let zone = zone_of(&self.tz);
        let zname = self.zone_name();
        let action = str_arg(&clean, "action").trim().to_ascii_lowercase();
        let action = match action.as_str() {
            "add" | "create" => "add",
            "move" | "update" | "reschedule" => "move",
            "delete" | "remove" | "cancel" => "delete",
            other => return Err(ToolError::InvalidArgs(format!("unknown action '{other}': use add, move or delete"))),
        };
        let host = self.cal.account.host();
        let series = clean.get("series").and_then(Value::as_bool).unwrap_or(false);

        let Some(clean_args) = approved else {
            // Before the tap: check everything and read what is there, change nothing.
            let summary = match action {
                "add" => {
                    let title = str_arg(&clean, "summary").trim().to_string();
                    if title.is_empty() {
                        return Err(ToolError::InvalidArgs("add needs a summary (the event's title)".to_string()));
                    }
                    let (s, e) = self.span(&clean, &zone, None, None)?;
                    let place = str_arg(&clean, "location").trim();
                    let place = if place.is_empty() { String::new() } else { format!(" at {}", clip_str(place, 80)) };
                    let invite = meetfree::attendees(&clean, "attendees")?;
                    let to = self.invite_part(&mut clean, invite).await;
                    format!(
                        "add \"{}\" to your calendar on {host}: {}{place}{to}",
                        clip_str(&title, 120),
                        human_span(&s, &e, &zone, &zname)
                    )
                }
                _ => {
                    let id = str_arg(&clean, "event_id").trim().to_string();
                    if !caldav::valid_id(&id) {
                        return Err(ToolError::InvalidArgs(format!("{action} needs the event_id from caldav_list")));
                    }
                    let (_, etag, ev) = match self.read_event(&id, &zone).await {
                        Ok(x) => x,
                        Err(e) => return Ok(ToolOutput::err(format!("Nothing was changed: {e}"))),
                    };
                    if ev.rrule.is_some() && !series {
                        return Ok(ToolOutput::err(format!(
                            "Nothing was changed: \"{}\" repeats, and only the whole series can be changed from here. Ask him whether he means every date; if he does, call again with series: true.",
                            clip_str(&ev.summary, 80)
                        )));
                    }
                    if etag.is_empty() {
                        return Ok(ToolOutput::err(
                            "Nothing was changed: the calendar server gave no version tag for that event, so a change could overwrite someone else's.",
                        ));
                    }
                    let title = if ev.summary.trim().is_empty() {
                        "(untitled)".to_string()
                    } else {
                        clip_str(ev.summary.trim(), 120)
                    };
                    let was = human_span(&ev.start, &ev.end, &zone, &zname);
                    let whole = if ev.rrule.is_some() { " (the whole repeating series)" } else { "" };
                    // The card is bound to the version he saw: a change made
                    // on the server after this is refused, not overwritten.
                    if let Some(obj) = clean.as_object_mut() {
                        obj.insert("etag".to_string(), json!(etag));
                    }
                    if action == "move" {
                        let keep = ev.end.unix_in(&zone) - ev.start.unix_in(&zone);
                        let keep_days = match (ev.start, ev.end) {
                            (Moment::Day(a), Moment::Day(b)) => Some(b - a),
                            _ => None,
                        };
                        let (s, e) = self.span(&clean, &zone, Some(keep), keep_days)?;
                        let fresh: Vec<String> = meetfree::attendees(&clean, "attendees")?
                            .into_iter()
                            .filter(|a| !ev.attendees.iter().any(|h| h.eq_ignore_ascii_case(a)))
                            .collect();
                        let to = self.invite_part(&mut clean, fresh).await;
                        format!(
                            "move \"{title}\"{whole} on {host} from {was} to {}{to}",
                            human_span(&s, &e, &zone, &zname)
                        )
                    } else {
                        format!("delete \"{title}\"{whole} ({was}) from your calendar on {host}")
                    }
                }
            };
            return self
                .nonces
                .ask_card(self.broker.as_deref(), ctx, "caldav_manage", clean, summary, String::new())
                .await;
        };

        // After the tap: exactly what the card showed.
        match action {
            "add" => {
                let (s, e) = self.span(&clean_args, &zone, None, None)?;
                let uid = stick_safety::crypto::random_hex(16)
                    .map_err(|e| ToolError::Failed(format!("could not make an event id: {e}")))?;
                let uid = format!("{uid}@stick");
                let title = str_arg(&clean_args, "summary").trim().to_string();
                let ics = caldav::new_event_ics(
                    &uid,
                    self.clock.now_unix(),
                    &s,
                    &e,
                    &title,
                    str_arg(&clean_args, "location"),
                    str_arg(&clean_args, "description"),
                );
                let (ics, sent) = match Self::invite_after_tap(&clean_args, &ics) {
                    Ok(x) => x,
                    Err(why) => return Ok(ToolOutput::err(format!("Nothing was changed: {why}."))),
                };
                let id = format!("{uid}.ics");
                match self.cal.put(&id, &ics, None).await {
                    Ok(()) => Ok(ToolOutput::ok(format!(
                        "Added \"{}\" to your calendar on {host}: {} (id {id}).{sent}",
                        clip_str(&title, 120),
                        human_span(&s, &e, &zone, &zname)
                    ))),
                    Err(e) => Ok(ToolOutput::err(format!("Calendar add failed: {e}"))),
                }
            }
            _ => {
                let id = str_arg(&clean_args, "event_id").trim().to_string();
                let seen = str_arg(&clean_args, "etag").to_string();
                if seen.is_empty() {
                    return Ok(ToolOutput::err("Nothing was changed: the card carried no version of the event."));
                }
                if action == "delete" {
                    return match self.cal.delete(&id, &seen).await {
                        Ok(()) => Ok(ToolOutput::ok(format!("Deleted event {id} from your calendar on {host}."))),
                        Err(e) => Ok(ToolOutput::err(format!("Calendar delete failed: {e}"))),
                    };
                }
                let (ics, etag, ev) = match self.read_event(&id, &zone).await {
                    Ok(x) => x,
                    Err(e) => return Ok(ToolOutput::err(format!("Nothing was changed: {e}"))),
                };
                if etag != seen {
                    return Ok(ToolOutput::err(
                        "Nothing was changed: the event changed on the server after the card was shown. List it again and ask him once more.",
                    ));
                }
                let keep = ev.end.unix_in(&zone) - ev.start.unix_in(&zone);
                let keep_days = match (ev.start, ev.end) {
                    (Moment::Day(a), Moment::Day(b)) => Some(b - a),
                    _ => None,
                };
                let (s, e) = self.span(&clean_args, &zone, Some(keep), keep_days)?;
                let body = match caldav::moved_ics(&ics, &s, &e, self.clock.now_unix())
                    .and_then(|b| Self::invite_after_tap(&clean_args, &b))
                {
                    Ok(b) => b,
                    Err(why) => return Ok(ToolOutput::err(format!("Nothing was changed: {why}."))),
                };
                let (body, sent) = body;
                match self.cal.put(&id, &body, Some(&seen)).await {
                    Ok(()) => Ok(ToolOutput::ok(format!(
                        "Moved \"{}\" on your calendar on {host} to {} (id {id}).{sent}",
                        clip_str(&ev.summary, 120),
                        human_span(&s, &e, &zone, &zname)
                    ))),
                    Err(e) => Ok(ToolOutput::err(format!("Calendar move failed: {e}"))),
                }
            }
        }
    }
}

// ---------------- caldav_free_time ----------------

/// Free stretches on his own CalDAV calendar. CalDAV gives no general way to
/// see other people's free/busy, so the answer says so when people are named.
pub struct CalDavFreeTimeTool {
    cal: CalDav,
    clock: Arc<dyn Clock>,
    tz: String,
    store: Option<Arc<dyn Store>>,
}

impl CalDavFreeTimeTool {
    pub(crate) fn new(cal: CalDav, clock: Arc<dyn Clock>, tz: String, store: Option<Arc<dyn Store>>) -> Self {
        Self { cal, clock, tz, store }
    }
}

/// Said whenever he names people on a CalDAV search.
pub(crate) fn others_unseen_line(people: &[String]) -> String {
    format!(
        "A CalDAV calendar gives me no way to see other people's free/busy, so these times are free on your own calendar only; check them with {} before the invite goes.",
        people.join(", ")
    )
}

#[async_trait]
impl Tool for CalDavFreeTimeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "caldav_free_time".to_string(),
            description: "Find a time to meet from his CalDAV calendar: the stretches free on his own calendar (other people's free/busy cannot be seen over CalDAV; name them in people and the answer says so). Window time_min/time_max (2027-01-11 or 2027-01-11T09:00, his zone; default the next 7 days), duration in minutes (default 30), within his working hours (hours like 10:00-19:00 overrides, and keep_hours: true keeps them as his usual hours; default his kept hours, else 09:00-18:00), weekdays unless weekends: true. Then caldav_manage add with attendees invites them after his tap.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "people": {"type": "array", "items": {"type": "string"}},
                    "time_min": {"type": "string"},
                    "time_max": {"type": "string"},
                    "duration": {"type": "integer"},
                    "hours": {"type": "string"},
                    "keep_hours": {"type": "boolean"},
                    "weekends": {"type": "boolean"}
                },
                "required": []
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::ReadOnly
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let zone = zone_of(&self.tz);
        let zname = if self.tz.trim().is_empty() { "UTC".to_string() } else { self.tz.trim().to_string() };
        let (from, to) = meetfree::window(&args, &zone, self.clock.now_unix())?;
        let need = meetfree::duration_mins(&args)?;
        let hours = meetfree::work_hours(self.store.as_deref(), &args)?;
        let weekends = args.get("weekends").and_then(Value::as_bool).unwrap_or(false);
        // Names without an address are fine here: nothing is sent to them.
        let people: Vec<String> = args
            .get("people")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter().filter_map(Value::as_str).map(|p| clip_str(p.trim(), 80)).filter(|p| !p.is_empty()).collect()
            })
            .unwrap_or_default();
        let resources = match self.cal.query(from, to).await {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("Calendar read failed: {e}"))),
        };
        let mut busy: Vec<(f64, f64)> = Vec::new();
        let mut unexpanded: Vec<String> = Vec::new();
        for res in &resources {
            let events = caldav::parse_events(&res.data, &zone);
            let replaced: Vec<Moment> = events.iter().filter_map(|e| e.recurrence_id).collect();
            for ev in events.iter().filter(|e| !e.transparent) {
                let skip: &[Moment] = if ev.recurrence_id.is_none() { &replaced } else { &[] };
                let (list, rep) = caldav::occurrences(ev, from, to, &zone, skip);
                if let Repeat::FirstOnly(_) = rep {
                    unexpanded.push(clip_str(ev.summary.trim(), 60));
                }
                busy.extend(list.iter().map(|(s, e)| (s.unix_in(&zone), e.unix_in(&zone))));
            }
        }
        let slots = meetfree::free_slots(&busy, from, to, &zone, hours, need as f64 * 60.0, weekends);
        let mut lines = vec![meetfree::header(hours, weekends, &zname, need)];
        if !people.is_empty() {
            lines.push(others_unseen_line(&people));
        }
        if !unexpanded.is_empty() {
            lines.push(format!(
                "These repeat by a rule I only read the first date of, so later dates may take time not shown: {}.",
                unexpanded.join(", ")
            ));
        }
        if slots.is_empty() {
            lines.push(format!("No free stretch of {need} minutes in that window."));
        } else {
            lines.extend(meetfree::slot_lines(&slots, &zone, &zname, 12));
        }
        Ok(ToolOutput::ok(wrap_untrusted("FREE TIME", &lines.join("\n"))))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tools::ApprovalRequest;
    use std::net::IpAddr;
    use std::sync::Mutex;
    use stick_web::egress::{Egress, StaticResolver};
    use stick_web::netpolicy::Policy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Log = Arc<Mutex<Vec<Seen>>>;

    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
        }
    }

    /// A made-up CalDAV server on loopback: answers REPORT with `listing`,
    /// GET with `object` and its ETag "v1", PUT and DELETE with 201/204
    /// (412 when If-Match is not "v1"), and records every request.
    async fn fake_server(listing: String, object: String) -> (u16, Log) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let keep = Arc::clone(&log);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let keep = Arc::clone(&keep);
                let (listing, object) = (listing.clone(), object.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head_end, head) = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break (i + 4, String::from_utf8_lossy(&buf[..i]).into_owned());
                        }
                    };
                    let mut lines = head.split("\r\n");
                    let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
                    let headers: Vec<(String, String)> = lines
                        .filter_map(|l| l.split_once(':'))
                        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                        .collect();
                    let len: usize = headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.parse().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + len {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let seen = Seen {
                        method: first.first().unwrap_or(&"").to_string(),
                        path: first.get(1).unwrap_or(&"").to_string(),
                        body: String::from_utf8_lossy(&buf[head_end..]).into_owned(),
                        headers,
                    };
                    let matches = seen.header("If-Match") == Some("\"v1\"");
                    let (status, extra, body) = match seen.method.as_str() {
                        "REPORT" => ("207 Multi-Status", "Content-Type: application/xml\r\n", listing),
                        "GET" => ("200 OK", "Content-Type: text/calendar\r\nETag: \"v1\"\r\n", object),
                        "PUT" if seen.header("If-Match").is_some() && !matches => {
                            ("412 Precondition Failed", "", String::new())
                        }
                        "PUT" => ("201 Created", "", String::new()),
                        "DELETE" if matches => ("204 No Content", "", String::new()),
                        "DELETE" => ("412 Precondition Failed", "", String::new()),
                        // A server that says it sends invites itself (RFC 6638).
                        "OPTIONS" => {
                            ("200 OK", "DAV: 1, 2, calendar-access\r\nDAV: calendar-auto-schedule\r\n", String::new())
                        }
                        _ => ("405 Method Not Allowed", "", String::new()),
                    };
                    keep.lock().unwrap().push(seen);
                    let reply = format!(
                        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });
        (port, log)
    }

    fn client(port: u16) -> CalDav {
        let resolver = StaticResolver::new([("127.0.0.1", vec!["127.0.0.1".parse::<IpAddr>().unwrap()])]);
        let egress = Egress::new(Policy::default(), Arc::new(resolver));
        let acct =
            CalDavAccount::new(&format!("http://127.0.0.1:{port}/dav/me/home"), "me@example.com", "stick_caldav_test")
                .unwrap();
        CalDav::new(acct, egress)
    }

    struct KeepCard(Mutex<Option<ApprovalRequest>>);

    #[async_trait]
    impl ApprovalBroker for KeepCard {
        async fn ask_approval(&self, req: ApprovalRequest) -> Result<String, String> {
            *self.0.lock().unwrap() = Some(req);
            Ok("card sent".to_string())
        }
    }

    fn ctx() -> ToolContext {
        ToolContext::front(std::env::temp_dir(), 1, None, None)
    }

    fn clock_at(t: f64) -> Arc<dyn Clock> {
        Arc::new(stick_core::clock::FakeClock::new(t))
    }

    const DENTIST: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dentist-1\r\nDTSTART;TZID=Asia/Kolkata:20270108T090000\r\nDTEND;TZID=Asia/Kolkata:20270108T093000\r\nSUMMARY:Dentist\r\nLOCATION:Clinic\\, 2nd floor\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    /// A REPORT answer holding these calendar objects (file name, iCalendar).
    pub(crate) fn listing_of(objects: &[(&str, &str)]) -> String {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
        format!(
            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">{}</d:multistatus>",
            objects
                .iter()
                .map(|(id, body)| format!(
                    "<d:response><d:href>/dav/me/home/{id}</d:href><d:propstat><d:prop><d:getetag>\"v1\"</d:getetag><c:calendar-data>{}</c:calendar-data></d:prop></d:propstat></d:response>",
                    esc(body)
                ))
                .collect::<String>()
        )
    }

    /// The calendar list tool over a stand-in server answering `listing`.
    pub(crate) async fn stand_in_list_tool(listing: String, now: f64, tz: &str) -> CalDavListTool {
        let (port, _) = fake_server(listing, String::new()).await;
        CalDavListTool::new(client(port), clock_at(now), tz.to_string())
    }

    /// "What's on Tuesday?" with only a CalDAV calendar connected: its
    /// events are in the day, and no line says no calendar is connected.
    #[tokio::test]
    async fn the_day_view_reads_a_caldav_calendar_when_google_is_not_connected() {
        let tool: Arc<dyn Tool> = Arc::new(stand_in_list_tool(listing(), MON, "Asia/Kolkata").await);
        let dir = std::env::temp_dir().join(format!("stick-dayview-caldav-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn stick_core::Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let view = crate::tools_everyday::DayViewTool::new(store, clock_at(MON), "Asia/Kolkata".into(), None)
            .with_other_calendars(Arc::new(move || vec![Arc::clone(&tool)]));
        let out = view.call(json!({"day": "tomorrow"}), &ctx()).await.unwrap();
        assert!(out.ok, "{}", out.text);
        let t = &out.text;
        assert!(t.contains("Calendar:\n[BEGIN UNTRUSTED CALENDAR"), "{t}");
        assert!(t.contains("- [yoga.ics] 2027-01-05T07:00:00+05:30"), "{t}");
        assert!(!t.contains("No calendar is connected"), "{t}");
        assert!(!t.contains("(CalDAV)"), "one calendar needs no label: {t}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn listing() -> String {
        let weekly = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:yoga\r\nDTSTART:20270105T013000Z\r\nDTEND:20270105T023000Z\r\nRRULE:FREQ=WEEKLY;BYDAY=TU,TH\r\nSUMMARY:Yoga\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let trip = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:trip\r\nDTSTART;VALUE=DATE:20270109\r\nDTEND;VALUE=DATE:20270111\r\nSUMMARY:Trip to the hills\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let rent = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:rent\r\nDTSTART:20261204T043000Z\r\nRRULE:FREQ=MONTHLY\r\nSUMMARY:Rent\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
        format!(
            "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">{}</d:multistatus>",
            [("dentist-1.ics", DENTIST), ("yoga.ics", weekly), ("trip.ics", trip), ("rent.ics", rent)]
                .iter()
                .map(|(id, body)| format!(
                    "<d:response><d:href>/dav/me/home/{id}</d:href><d:propstat><d:prop><d:getetag>\"v1\"</d:getetag><c:calendar-data>{}</c:calendar-data></d:prop></d:propstat></d:response>",
                    esc(body)
                ))
                .collect::<String>()
        )
    }

    // 2027-01-04 00:00 in Kolkata, a Monday.
    const MON: f64 = 1_799_001_000.0;

    #[tokio::test]
    async fn caldav_list_shows_each_event_in_his_zone_with_weekday_and_id() {
        let (port, log) = fake_server(listing(), DENTIST.to_string()).await;
        let tool = CalDavListTool::new(client(port), clock_at(MON), "Asia/Kolkata".to_string());
        let out = tool.call(json!({"time_min": "2027-01-04", "time_max": "2027-01-10"}), &ctx()).await.unwrap();
        assert!(out.ok, "{}", out.text);
        let t = &out.text;
        assert!(
            t.contains("- [dentist-1.ics] 2027-01-08T09:00:00+05:30 -> 2027-01-08T09:30:00+05:30 (Fri, Asia/Kolkata) | Dentist (at Clinic, 2nd floor)"),
            "{t}"
        );
        // Weekly on Tuesday and Thursday, 07:00 his time, each date listed.
        assert!(t.contains("- [yoga.ics] 2027-01-05T07:00:00+05:30 -> 2027-01-05T08:00:00+05:30 (Tue, Asia/Kolkata, repeats) | Yoga"), "{t}");
        assert!(t.contains("- [yoga.ics] 2027-01-07T07:00:00+05:30"), "{t}");
        assert!(t.contains("- [trip.ics] 2027-01-09 -> 2027-01-10 (Sat-Sun, all day) | Trip to the hills"), "{t}");
        assert!(t.contains("[rent.ics]") && t.contains("repeats monthly: only its first date is shown"), "{t}");
        let order: Vec<usize> = ["yoga.ics] 2027-01-05", "yoga.ics] 2027-01-07", "dentist-1", "trip.ics"]
            .iter()
            .map(|k| t.find(k).unwrap())
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "not in time order: {t}");
        // The brief reads these lines as it reads Google's.
        let brief = crate::brief::calendar_lines(t, "Asia/Kolkata");
        assert!(brief.contains(&"09:00 Dentist (at Clinic, 2nd floor)".to_string()), "{brief:?}");

        let seen = log.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "REPORT");
        assert_eq!(seen[0].path, "/dav/me/home/");
        assert_eq!(seen[0].header("Depth"), Some("1"));
        assert!(
            seen[0].body.contains("<c:time-range start=\"20270103T183000Z\" end=\"20270110T183000Z\"/>"),
            "{}",
            seen[0].body
        );

        let none = CalDavListTool::new(client(port), clock_at(MON), "Asia/Kolkata".to_string());
        let out = none
            .call(json!({"time_min": "2027-03-01", "time_max": "2027-03-02", "query": "dentist"}), &ctx())
            .await
            .unwrap();
        assert_eq!(out.text, "No calendar events in that range.");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the secret store is one per process
    async fn caldav_add_makes_a_card_first_and_puts_the_event_only_after_his_tap() {
        let _g = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("stick-caldav-pw-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        stick_safety::secrets::configure(dir.to_str().unwrap()).unwrap();
        stick_safety::secrets::save("stick_caldav_test", "made-up-pw-5521", &["127.0.0.1".to_string()], None).unwrap();

        let (port, log) = fake_server(listing(), DENTIST.to_string()).await;
        let broker = Arc::new(KeepCard(Mutex::new(None)));
        let tool = CalDavManageTool::new(
            client(port),
            clock_at(MON),
            "Asia/Kolkata".to_string(),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
        );
        let args =
            json!({"action": "add", "summary": "Team lunch", "start": "2027-01-06T13:00", "location": "Cafe Blue"});
        let first = tool.call(args.clone(), &ctx()).await.unwrap();
        assert!(first.ok, "{}", first.text);
        assert!(log.lock().unwrap().is_empty(), "the server was told something before his tap");
        let card = broker.0.lock().unwrap().clone().expect("no approval card");
        assert_eq!(card.tool_name, "caldav_manage");
        assert!(
            card.summary.contains("add \"Team lunch\" to your calendar on 127.0.0.1: Wed 2027-01-06 13:00 -> 14:00 (Asia/Kolkata) at Cafe Blue"),
            "{}",
            card.summary
        );
        // Calling again without the tap still changes nothing.
        let _ = tool.call(args, &ctx()).await.unwrap();
        assert!(log.lock().unwrap().is_empty());

        let done = tool.call(card.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        assert!(done.text.starts_with("Added \"Team lunch\""), "{}", done.text);
        let seen = log.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        let put = &seen[0];
        assert_eq!(put.method, "PUT");
        assert!(put.path.starts_with("/dav/me/home/") && put.path.ends_with("@stick.ics"), "{}", put.path);
        assert_eq!(put.header("If-None-Match"), Some("*"));
        assert!(put.header("Content-Type").unwrap_or("").starts_with("text/calendar"));
        let expect = format!("Basic {}", stick_integrations::base64::encode(b"me@example.com:made-up-pw-5521"));
        assert_eq!(put.header("Authorization"), Some(expect.as_str()));
        // 13:00 in Kolkata is 07:30 UTC.
        assert!(put.body.contains("DTSTART:20270106T073000Z\r\nDTEND:20270106T083000Z\r\n"), "{}", put.body);
        assert!(
            put.body.contains("SUMMARY:Team lunch\r\n") && put.body.contains("LOCATION:Cafe Blue\r\n"),
            "{}",
            put.body
        );

        // The same card cannot be used twice.
        let again = tool.call(card.args.clone(), &ctx()).await.unwrap();
        assert_eq!(log.lock().unwrap().len(), 1, "{}", again.text);
        let _ = stick_safety::secrets::delete("stick_caldav_test");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Like a Google calendar change, a CalDAV change is checked for a
    /// credential in what it sends; a real server's version tag passes.
    #[test]
    fn a_calendar_change_is_checked_like_any_outbound_send() {
        assert!(stick_safety::egress::is_outbound("caldav_manage"));
        let args = json!({"action": "move", "event_id": "a.ics", "etag": "\"63856c1e2f9a7d4b8e1f0a3c5d7e9b2f\"", "start": "2027-01-09T11:00"});
        assert!(stick_safety::egress::inspect("caldav_manage", &args, None).is_none());
        let leak = format!("sk-ant-{}", "Zx9".repeat(12));
        let bad = json!({"action": "add", "title": format!("key {leak}"), "start": "2027-01-09T11:00"});
        assert!(stick_safety::egress::inspect("caldav_manage", &bad, None).is_some());
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the secret store is one per process
    async fn caldav_move_and_delete_are_carded_and_guarded_by_the_version_he_saw() {
        let _g = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let _ = stick_safety::secrets::delete("stick_caldav_test");
        let (port, log) = fake_server(listing(), DENTIST.to_string()).await;
        let broker = Arc::new(KeepCard(Mutex::new(None)));
        let tool = CalDavManageTool::new(
            client(port),
            clock_at(MON),
            "Asia/Kolkata".to_string(),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
        );
        let first = tool
            .call(json!({"action": "move", "event_id": "dentist-1.ics", "start": "2027-01-09T11:00"}), &ctx())
            .await
            .unwrap();
        assert!(first.ok, "{}", first.text);
        let card = broker.0.lock().unwrap().clone().expect("no card");
        assert!(
            card.summary.contains("move \"Dentist\" on 127.0.0.1 from Fri 2027-01-08 09:00 -> 09:30 (Asia/Kolkata) to Sat 2027-01-09 11:00 -> 11:30 (Asia/Kolkata)"),
            "{}",
            card.summary
        );
        assert_eq!(card.args.get("etag").and_then(Value::as_str), Some("\"v1\""));
        let methods = |log: &Log| log.lock().unwrap().iter().map(|s| s.method.clone()).collect::<Vec<_>>();
        assert_eq!(methods(&log), ["GET"], "only a read before the tap");

        let done = tool.call(card.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        let seen = log.lock().unwrap().clone();
        let put = seen.iter().find(|s| s.method == "PUT").expect("no PUT");
        assert_eq!(put.path, "/dav/me/home/dentist-1.ics");
        assert_eq!(put.header("If-Match"), Some("\"v1\""));
        assert!(put.header("Authorization").is_none(), "no password is saved, so none is sent on loopback");
        assert!(put.body.contains("DTSTART:20270109T053000Z\r\nDTEND:20270109T060000Z\r\n"), "{}", put.body);
        assert!(
            put.body.contains("UID:dentist-1") && put.body.contains("LOCATION:Clinic\\, 2nd floor"),
            "{}",
            put.body
        );

        // A card made for another version is refused by the server and said so.
        *broker.0.lock().unwrap() = None;
        let _ = tool.call(json!({"action": "delete", "event_id": "dentist-1.ics"}), &ctx()).await.unwrap();
        let card = broker.0.lock().unwrap().clone().expect("no delete card");
        assert!(
            card.summary.starts_with("delete \"Dentist\" (Fri 2027-01-08 09:00 -> 09:30 (Asia/Kolkata))"),
            "{}",
            card.summary
        );
        assert!(!methods(&log).contains(&"DELETE".to_string()), "deleted before the tap");
        let done = tool.call(card.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        let del = log.lock().unwrap().iter().find(|s| s.method == "DELETE").cloned().expect("no DELETE");
        assert_eq!(del.path, "/dav/me/home/dentist-1.ics");
        assert_eq!(del.header("If-Match"), Some("\"v1\""));

        // An id that climbs out of the collection is refused before anything is sent.
        let n = log.lock().unwrap().len();
        let bad = tool.call(json!({"action": "delete", "event_id": "../other/x.ics"}), &ctx()).await;
        assert!(bad.is_err());
        assert_eq!(log.lock().unwrap().len(), n);
    }

    #[tokio::test]
    async fn a_repeating_event_is_only_changed_as_a_whole_series_when_asked() {
        let weekly = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:yoga\r\nDTSTART:20270105T013000Z\r\nDTEND:20270105T023000Z\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Yoga\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let (port, _log) = fake_server(listing(), weekly.to_string()).await;
        let broker = Arc::new(KeepCard(Mutex::new(None)));
        let tool = CalDavManageTool::new(
            client(port),
            clock_at(MON),
            "Asia/Kolkata".to_string(),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
        );
        let out = tool.call(json!({"action": "delete", "event_id": "yoga.ics"}), &ctx()).await.unwrap();
        assert!(!out.ok && out.text.contains("repeats"), "{}", out.text);
        assert!(broker.0.lock().unwrap().is_none());
        let out = tool.call(json!({"action": "delete", "event_id": "yoga.ics", "series": true}), &ctx()).await.unwrap();
        assert!(out.ok, "{}", out.text);
        let card = broker.0.lock().unwrap().clone().unwrap();
        assert!(card.summary.contains("the whole repeating series"), "{}", card.summary);
    }

    /// A redirect is never followed, so the sign-in is not carried to an
    /// address he did not name.
    #[tokio::test]
    async fn a_redirect_from_the_calendar_server_is_not_followed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(Vec::<String>::new()));
        let keep = Arc::clone(&hits);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string();
                keep.lock().unwrap().push(head);
                let reply = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/elsewhere/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        let tool = CalDavListTool::new(client(port), clock_at(MON), "UTC".to_string());
        let out = tool.call(json!({}), &ctx()).await.unwrap();
        assert!(!out.ok, "{}", out.text);
        let seen = hits.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "followed the redirect: {seen:?}");
        assert!(seen[0].starts_with("REPORT /dav/me/home/ "), "{seen:?}");
    }

    #[test]
    fn the_calendar_is_set_up_from_a_file_or_settings_and_never_plain_http_elsewhere() {
        let dir = std::env::temp_dir().join(format!("stick-caldav-detect-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(detect_caldav(&dir, None).is_none());
        fs::write(
            dir.join("caldav.json"),
            r#"{"url":"https://dav.example.com/me/cal","user":"me@example.com","secret_name":"fastmail"}"#,
        )
        .unwrap();
        let acct = detect_caldav(&dir, None).unwrap();
        assert_eq!(acct.url, "https://dav.example.com/me/cal/");
        assert_eq!(acct.secret_name, "fastmail");
        fs::write(dir.join("caldav.json"), r#"{"url":"http://dav.example.com/me/cal","user":"me@example.com"}"#)
            .unwrap();
        assert!(detect_caldav(&dir, None).is_none(), "plain http to another machine");
        let yaml = format!(
            "services:\n  app_api: true\npaths:\n  data: \"{}\"\nproviders:\n  - name: p\n    base_url: https://example.com/v1\n    api_key_env: K\n    model: m\n",
            dir.display()
        );
        let mut cfg = Config::parse_str(&yaml, false, &stick_core::env::MapEnv::default()).unwrap();
        cfg.env_overrides.insert("STICK_CALDAV_URL".into(), "http://127.0.0.1:5232/me/cal/".into());
        cfg.env_overrides.insert("STICK_CALDAV_USER".into(), "me".into());
        let acct = detect_caldav(&dir, Some(&cfg)).unwrap();
        assert_eq!(acct.url, "http://127.0.0.1:5232/me/cal/");
        assert_eq!(acct.secret_name, "caldav");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Monday 2027-01-11 in Kolkata: a meeting 10:00-12:00, an all-day
    /// birthday marked free, and a call 17:00-17:45.
    fn monday_listing() -> String {
        let meeting = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:m1\r\nDTSTART;TZID=Asia/Kolkata:20270111T100000\r\nDTEND;TZID=Asia/Kolkata:20270111T120000\r\nSUMMARY:Design review\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let birthday = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:b1\r\nDTSTART;VALUE=DATE:20270111\r\nDTEND;VALUE=DATE:20270112\r\nTRANSP:TRANSPARENT\r\nSUMMARY:Mum's birthday\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let call = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:c1\r\nDTSTART:20270111T113000Z\r\nDTEND:20270111T121500Z\r\nSUMMARY:Call\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        listing_of(&[("m1.ics", meeting), ("b1.ics", birthday), ("c1.ics", call)])
    }

    /// "Find 30 minutes with Priya on Monday" on a CalDAV calendar: free
    /// time comes from his own events in his working hours, and the answer
    /// says plainly that her free/busy can't be seen.
    #[tokio::test]
    async fn caldav_free_time_is_worked_out_from_his_own_events() {
        let (port, _log) = fake_server(monday_listing(), String::new()).await;
        let tool = CalDavFreeTimeTool::new(client(port), clock_at(MON), "Asia/Kolkata".to_string(), None);
        let args = json!({"people": ["Priya"], "time_min": "2027-01-11", "time_max": "2027-01-11", "duration": 30});
        let out = tool.call(args, &ctx()).await.unwrap();
        assert!(out.ok, "{}", out.text);
        let t = &out.text;
        assert!(t.contains("within 09:00-18:00 on weekdays (Asia/Kolkata)"), "{t}");
        let slots: Vec<&str> = t.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(
            slots,
            vec!["- Mon 2027-01-11 09:00 -> 10:00 (1h)", "- Mon 2027-01-11 12:00 -> 17:00 (5h)"],
            "the free-marked birthday takes no time; 17:45-18:00 is too short: {t}"
        );
        assert!(t.contains(&others_unseen_line(&["Priya".to_string()])), "{t}");
        assert!(t.contains("no way to see other people's free/busy"), "{t}");
        // His own hours, when set, are used instead of 9 to 6.
        let dir = std::env::temp_dir().join(format!("stick-caldav-hours-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        store.kv_set(meetfree::WORK_HOURS_KEY, "12:00-17:30").unwrap();
        let tool = CalDavFreeTimeTool::new(client(port), clock_at(MON), "Asia/Kolkata".to_string(), Some(store));
        let mine = tool.call(json!({"time_min": "2027-01-11", "time_max": "2027-01-11"}), &ctx()).await.unwrap();
        assert!(mine.text.contains("within 12:00-17:30"), "{}", mine.text);
        assert!(!mine.text.contains("free/busy"), "no one named, no line: {}", mine.text);
        // "I work 10 to 7": kept when he says they are his usual hours, and
        // a one-off range is not kept.
        let once = tool.call(json!({"time_min": "2027-01-11", "hours": "8am-9am"}), &ctx()).await.unwrap();
        assert!(once.text.contains("within 08:00-09:00"), "{}", once.text);
        let after = tool.call(json!({"time_min": "2027-01-11"}), &ctx()).await.unwrap();
        assert!(after.text.contains("within 12:00-17:30"), "a one-off range was kept: {}", after.text);
        let keep = json!({"time_min": "2027-01-11", "hours": "10am-7pm", "keep_hours": true});
        assert!(tool.call(keep, &ctx()).await.unwrap().text.contains("within 10:00-19:00"));
        let later = tool.call(json!({"time_min": "2027-01-11", "time_max": "2027-01-11"}), &ctx()).await.unwrap();
        assert!(later.text.contains("within 10:00-19:00"), "{}", later.text);
        let _ = fs::remove_dir_all(&dir);
    }

    /// An invite on CalDAV is carded naming every person and saying who
    /// sends it; the event carries ORGANIZER and ATTENDEE lines after the tap.
    #[tokio::test]
    async fn a_caldav_invite_is_carded_and_written_with_attendee_lines() {
        let (port, log) = fake_server(listing(), DENTIST.to_string()).await;
        let broker = Arc::new(KeepCard(Mutex::new(None)));
        let tool = CalDavManageTool::new(
            client(port),
            clock_at(MON),
            "Asia/Kolkata".to_string(),
            Arc::new(ApprovalNonces::new()),
            Some(broker.clone() as Arc<dyn ApprovalBroker>),
        );
        let args = json!({"action": "add", "summary": "Plan review", "start": "2027-01-11T12:00",
                          "attendees": ["priya@example.com", "sam@example.org"]});
        let first = tool.call(args, &ctx()).await.unwrap();
        assert!(first.ok, "{}", first.text);
        assert!(!log.lock().unwrap().iter().any(|s| s.method == "PUT"), "written before his tap");
        let card = broker.0.lock().unwrap().clone().expect("no card");
        assert!(
            card.summary.contains(
                ", and invite priya@example.com, sam@example.org (your calendar server sends them the invite)"
            ),
            "{}",
            card.summary
        );
        let done = tool.call(card.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        assert!(done.text.contains("Invited priya@example.com, sam@example.org."), "{}", done.text);
        let put = log.lock().unwrap().iter().find(|s| s.method == "PUT").cloned().expect("no PUT");
        assert!(put.body.contains("\r\nORGANIZER:mailto:me@example.com\r\n"), "{}", put.body);
        for who in ["priya@example.com", "sam@example.org"] {
            assert!(
                put.body.contains(&format!(
                    "ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{who}"
                )) || put.body.replace("\r\n ", "").contains(&format!("RSVP=TRUE:mailto:{who}")),
                "{}",
                put.body
            );
        }
        let ev = &caldav::parse_events(&put.body, &Zone::utc())[0];
        assert_eq!(ev.attendees, vec!["priya@example.com", "sam@example.org"]);

        // A move that adds Priya to the dentist names her and writes her in.
        *broker.0.lock().unwrap() = None;
        let _ = tool
            .call(
                json!({"action": "move", "event_id": "dentist-1.ics", "start": "2027-01-09T11:00",
                       "attendees": ["priya@example.com"]}),
                &ctx(),
            )
            .await
            .unwrap();
        let card = broker.0.lock().unwrap().clone().expect("no move card");
        assert!(card.summary.contains(", and invite priya@example.com ("), "{}", card.summary);
        let done = tool.call(card.args.clone(), &ctx()).await.unwrap();
        assert!(done.ok, "{}", done.text);
        let put = log.lock().unwrap().iter().rev().find(|s| s.method == "PUT").cloned().unwrap();
        let ev = &caldav::parse_events(&put.body, &Zone::utc())[0];
        assert_eq!(ev.attendees, vec!["priya@example.com"]);
        // A server that doesn't say it sends invites is not trusted to.
        assert!(invite_note(None).contains("may not send invites itself"));
        assert!(invite_note(Some(false)).contains("may not send invites itself"));
    }
}
