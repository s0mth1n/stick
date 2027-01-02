//! A calendar on any CalDAV server (Fastmail, Nextcloud, iCloud, a work
//! server): one calendar collection, read with a REPORT calendar-query and
//! changed one event at a time with PUT or DELETE guarded by its ETag.
//!
//! Every request goes through the guarded web client, declared for the
//! collection's own host, with redirects refused so the sign-in is never
//! carried to another address. The address must be https unless the host is
//! loopback, so the password only ever travels over TLS.

#![deny(unsafe_code)]

use regex::Regex;
use std::sync::OnceLock;
use std::time::Duration;
use stick_core::dates::{civil_from_days, days_from_civil};
use stick_core::tz::{self, Zone};
use stick_web::egress::{Egress, GetOptions, GuardedResponse};

/// One calendar collection and the name of the secret that holds its password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalDavAccount {
    /// The collection's address, always ending in `/`.
    pub url: String,
    pub user: String,
    pub secret_name: String,
}

impl CalDavAccount {
    /// `None` unless the address is usable: https, or plain http to a
    /// loopback host.
    pub fn new(url: &str, user: &str, secret_name: &str) -> Option<Self> {
        let url = url.trim();
        check_url(url).ok()?;
        let url = if url.ends_with('/') { url.to_string() } else { format!("{url}/") };
        let secret_name = if secret_name.trim().is_empty() { "caldav" } else { secret_name.trim() };
        Some(Self { url, user: user.trim().to_string(), secret_name: secret_name.to_string() })
    }

    pub fn host(&self) -> String {
        host_of(&self.url)
    }
}

pub fn host_of(url: &str) -> String {
    url::Url::parse(url.trim()).ok().and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase())).unwrap_or_default()
}

pub(crate) fn is_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h == "localhost" || h.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// `Ok` when a password may be sent to this address: https anywhere, plain
/// http only to this machine.
pub fn check_url(url: &str) -> Result<(), String> {
    let Ok(u) = url::Url::parse(url.trim()) else {
        return Err("that is not a web address".to_string());
    };
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() {
        return Err("that address has no host".to_string());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("the address must not carry a user name or password".to_string());
    }
    match u.scheme() {
        "https" => Ok(()),
        "http" if is_loopback(&host) => Ok(()),
        "http" => {
            Err(format!("{host} is reached over plain http; only https is used for a calendar on another machine"))
        }
        other => Err(format!("{other} is not a calendar address")),
    }
}

// ---------------- time ----------------

/// A start or end: a whole day, or an instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Moment {
    /// Days since 1970-01-01.
    Day(i64),
    /// Unix seconds.
    At(f64),
}

impl Moment {
    /// The instant it begins, a whole day read in `zone`.
    pub fn unix_in(&self, zone: &Zone) -> f64 {
        match *self {
            Moment::At(t) => t,
            Moment::Day(d) => {
                let (y, m, dd) = civil_from_days(d);
                zone.to_unix(y, m, dd, 0, 0, 0)
            }
        }
    }
}

/// `20270108T033000Z`.
pub fn basic_utc(unix: f64) -> String {
    tz::fmt_in("UTC", unix, "%Y%m%dT%H%M%SZ").unwrap_or_else(|_| "19700101T000000Z".to_string())
}

/// `20270108`.
pub fn basic_date(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}{m:02}{d:02}")
}

fn zone_named(name: &str, fallback: &Zone) -> (Zone, bool) {
    let n = name.trim().trim_matches('"');
    if let Ok(z) = Zone::load(n) {
        return (z, true);
    }
    // "/mozilla.org/20050126_1/Europe/Berlin" and the like.
    let parts: Vec<&str> = n.split('/').filter(|p| !p.is_empty()).collect();
    for k in [2usize, 3, 1] {
        if parts.len() >= k {
            if let Ok(z) = Zone::load(&parts[parts.len() - k..].join("/")) {
                return (z, true);
            }
        }
    }
    (fallback.clone(), false)
}

/// Parse an iCalendar date or date-time value. A floating time, or one whose
/// zone is not known here, is read in `fallback`.
fn parse_value(value: &str, tzid: Option<&str>, fallback: &Zone) -> Option<(Moment, Option<String>)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(\d{4})(\d{2})(\d{2})(?:T(\d{2})(\d{2})(\d{2})(Z)?)?$").unwrap());
    let c = re.captures(value.trim())?;
    let y: i64 = c[1].parse().ok()?;
    let m: u32 = c[2].parse().ok()?;
    let d: u32 = c[3].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let Some(hh) = c.get(4) else {
        return Some((Moment::Day(days_from_civil(y, m, d)), None));
    };
    let hh: u32 = hh.as_str().parse().ok()?;
    let mm: u32 = c[5].parse().ok()?;
    let ss: u32 = c[6].parse().ok()?;
    if c.get(7).is_some() {
        let t = (days_from_civil(y, m, d) * 86_400 + i64::from(hh) * 3600 + i64::from(mm) * 60 + i64::from(ss)) as f64;
        return Some((Moment::At(t), None));
    }
    let (zone, name) = match tzid {
        Some(t) => {
            let (z, known) = zone_named(t, fallback);
            (z, if known { Some(t.trim().trim_matches('"').to_string()) } else { None })
        }
        None => (fallback.clone(), None),
    };
    Some((Moment::At(zone.to_unix(y, m, d, hh, mm, ss)), name))
}

fn parse_duration(raw: &str) -> Option<i64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^([+-])?P(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$").unwrap()
    });
    let c = re.captures(raw.trim())?;
    let n = |i: usize| c.get(i).and_then(|g| g.as_str().parse::<i64>().ok()).unwrap_or(0);
    let secs = n(2) * 7 * 86_400 + n(3) * 86_400 + n(4) * 3600 + n(5) * 60 + n(6);
    Some(if c.get(1).map(|g| g.as_str()) == Some("-") { -secs } else { secs })
}

// ---------------- iCalendar ----------------

/// One content line: name, parameters, value.
#[derive(Debug, Clone)]
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Prop {
    fn param(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
    }
}

/// Undo line folding (a line break followed by a space or tab).
fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            out.last_mut().unwrap().push_str(&line[1..]);
        } else {
            out.push(line.to_string());
        }
    }
    out
}

fn parse_prop(line: &str) -> Option<Prop> {
    // The value starts at the first ':' outside a quoted parameter.
    let mut in_q = false;
    let mut split = None;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_q = !in_q,
            ':' if !in_q => {
                split = Some(i);
                break;
            }
            _ => {}
        }
    }
    let i = split?;
    let (head, value) = (&line[..i], &line[i + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()))
        .collect();
    Some(Prop { name, params, value: value.to_string() })
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut it = text.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace("\r\n", "\\n")
        .replace(['\n', '\r'], "\\n")
}

/// Fold at 75 octets without splitting a character.
fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in line.chars() {
        let n = ch.len_utf8();
        if count + n > 75 {
            out.push_str("\r\n ");
            count = 1;
        }
        out.push(ch);
        count += n;
    }
    out
}

/// One VEVENT as far as a listing and a move need it.
#[derive(Debug, Clone)]
pub struct VEvent {
    pub uid: String,
    pub summary: String,
    pub location: String,
    pub start: Moment,
    /// The zone the start was written in, when it named a known one.
    pub start_zone: Option<String>,
    pub end: Moment,
    pub rrule: Option<String>,
    pub exdates: Vec<Moment>,
    pub recurrence_id: Option<Moment>,
    /// TRANSP:TRANSPARENT: shown on the calendar but not taking the time.
    pub transparent: bool,
    /// The addresses invited (ATTENDEE lines), without "mailto:".
    pub attendees: Vec<String>,
}

/// Every VEVENT in a calendar object. Times without a known zone are read in
/// `fallback` (his own zone).
pub fn parse_events(ics: &str, fallback: &Zone) -> Vec<VEvent> {
    let mut out = Vec::new();
    let mut depth_in_event = 0usize;
    let mut props: Vec<Prop> = Vec::new();
    for line in unfold(ics) {
        let Some(p) = parse_prop(&line) else { continue };
        if p.name == "BEGIN" {
            if p.value.eq_ignore_ascii_case("VEVENT") && depth_in_event == 0 {
                depth_in_event = 1;
                props.clear();
            } else if depth_in_event > 0 {
                depth_in_event += 1;
            }
            continue;
        }
        if p.name == "END" && depth_in_event > 0 {
            depth_in_event -= 1;
            if depth_in_event == 0 {
                if let Some(ev) = build_event(&props, fallback) {
                    out.push(ev);
                }
            }
            continue;
        }
        // Properties of a nested VALARM are not the event's.
        if depth_in_event == 1 {
            props.push(p);
        }
    }
    out
}

fn build_event(props: &[Prop], fallback: &Zone) -> Option<VEvent> {
    let get = |n: &str| props.iter().find(|p| p.name == n);
    let text = |n: &str| get(n).map(|p| unescape(&p.value)).unwrap_or_default();
    let ds = get("DTSTART")?;
    let (start, start_zone) = parse_value(&ds.value, ds.param("TZID"), fallback)?;
    let end = if let Some(de) = get("DTEND") {
        parse_value(&de.value, de.param("TZID"), fallback).map(|(m, _)| m)
    } else {
        None
    };
    let end = end.or_else(|| {
        let secs = get("DURATION").and_then(|p| parse_duration(&p.value))?;
        Some(match start {
            Moment::Day(d) => Moment::Day(d + secs.div_euclid(86_400).max(1)),
            Moment::At(t) => Moment::At(t + secs as f64),
        })
    });
    let end = end.unwrap_or(match start {
        Moment::Day(d) => Moment::Day(d + 1),
        at => at,
    });
    let mut exdates = Vec::new();
    for p in props.iter().filter(|p| p.name == "EXDATE") {
        for v in p.value.split(',') {
            if let Some((m, _)) = parse_value(v, p.param("TZID"), fallback) {
                exdates.push(m);
            }
        }
    }
    let recurrence_id =
        get("RECURRENCE-ID").and_then(|p| parse_value(&p.value, p.param("TZID"), fallback)).map(|(m, _)| m);
    Some(VEvent {
        uid: text("UID"),
        summary: text("SUMMARY"),
        location: text("LOCATION"),
        start,
        start_zone,
        end,
        rrule: get("RRULE").map(|p| p.value.trim().to_string()).filter(|s| !s.is_empty()),
        exdates,
        recurrence_id,
        transparent: get("TRANSP").is_some_and(|p| p.value.trim().eq_ignore_ascii_case("TRANSPARENT")),
        attendees: props.iter().filter(|p| p.name == "ATTENDEE").filter_map(|p| mailto(&p.value)).collect(),
    })
}

/// The address in a "mailto:" value.
fn mailto(value: &str) -> Option<String> {
    let v = value.trim();
    let addr = if v.len() > 7 && v[..7].eq_ignore_ascii_case("mailto:") { &v[7..] } else { v };
    addr.contains('@').then(|| addr.trim().to_string())
}

/// True for a plain address that is safe on one iCalendar line.
fn plain_address(a: &str) -> bool {
    a.contains('@') && !a.chars().any(|c| c.is_whitespace() || c.is_control() || "<>,;:\"\\".contains(c))
}

/// The object with an invite added to its (one) event: an ORGANIZER line
/// for `organizer` when it has none and one is given, and an ATTENDEE line,
/// asking for a reply, for each address not already invited. A server that
/// handles scheduling (RFC 6638) sends the invites when this is saved.
pub fn with_attendees(ics: &str, organizer: Option<&str>, attendees: &[String]) -> Result<String, String> {
    let mut check: Vec<&str> = attendees.iter().map(String::as_str).collect();
    check.extend(organizer);
    if let Some(bad) = check.iter().find(|a| !plain_address(a)) {
        return Err(format!("{bad:?} is not a plain email address"));
    }
    let lines = unfold(ics);
    if lines.iter().filter(|l| l.trim().eq_ignore_ascii_case("BEGIN:VEVENT")).count() != 1 {
        return Err("this calendar entry holds more than one event, so no invite is added from here".to_string());
    }
    let had: Vec<String> = parse_events(ics, &Zone::utc()).first().map(|e| e.attendees.clone()).unwrap_or_default();
    let has_org = lines.iter().any(|l| parse_prop(l).is_some_and(|p| p.name == "ORGANIZER"));
    let mut out = Vec::new();
    let mut depth = 0usize;
    for line in lines {
        let p = parse_prop(&line);
        let name = p.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let value = p.as_ref().map(|p| p.value.trim().to_ascii_uppercase()).unwrap_or_default();
        if name == "BEGIN" && (value == "VEVENT" || depth > 0) {
            depth += 1;
        } else if name == "END" && depth > 0 {
            if depth == 1 {
                if let (false, Some(o)) = (has_org, organizer) {
                    out.push(format!("ORGANIZER:mailto:{o}"));
                }
                for a in attendees {
                    if !had.iter().any(|h| h.eq_ignore_ascii_case(a)) {
                        out.push(format!("ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{a}"));
                    }
                }
            }
            depth -= 1;
        }
        out.push(line);
    }
    let mut body: String = out.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n");
    body.push_str("\r\n");
    Ok(body)
}

// ---------------- repeating events ----------------

/// How a listed event repeats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repeat {
    Once,
    /// Every occurrence in the window is listed.
    Expanded,
    /// A rule this reader does not expand: only the first date is listed.
    FirstOnly(String),
}

fn weekday_mon0(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}

fn same_moment(a: &Moment, b: &Moment) -> bool {
    match (a, b) {
        (Moment::Day(x), Moment::Day(y)) => x == y,
        (Moment::At(x), Moment::At(y)) => (x - y).abs() < 1.0,
        _ => false,
    }
}

/// The event's occurrences that overlap `[win_start, win_end)`, with how it
/// repeats. Daily and weekly rules (INTERVAL, COUNT, UNTIL, BYDAY, EXDATE) are
/// expanded; any other rule lists only the first date and says so. `skip`
/// holds starts that another VEVENT of the same object replaces.
pub fn occurrences(
    ev: &VEvent,
    win_start: f64,
    win_end: f64,
    his_zone: &Zone,
    skip: &[Moment],
) -> (Vec<(Moment, Moment)>, Repeat) {
    let overlaps = |s: &Moment, e: &Moment| s.unix_in(his_zone) < win_end && e.unix_in(his_zone) > win_start;
    let Some(rule) = ev.rrule.as_deref() else {
        let one = if overlaps(&ev.start, &ev.end) { vec![(ev.start, ev.end)] } else { Vec::new() };
        return (one, Repeat::Once);
    };
    match expand(ev, rule, win_end, his_zone) {
        Some(starts) => {
            let len_days = match (ev.start, ev.end) {
                (Moment::Day(a), Moment::Day(b)) => b - a,
                _ => 0,
            };
            let len_secs = match (ev.start, ev.end) {
                (Moment::At(a), Moment::At(b)) => b - a,
                _ => 0.0,
            };
            let list = starts
                .into_iter()
                .filter(|s| !ev.exdates.iter().any(|x| same_moment(x, s)) && !skip.iter().any(|x| same_moment(x, s)))
                .map(|s| {
                    let e = match s {
                        Moment::Day(d) => Moment::Day(d + len_days),
                        Moment::At(t) => Moment::At(t + len_secs),
                    };
                    (s, e)
                })
                .filter(|(s, e)| overlaps(s, e))
                .collect();
            (list, Repeat::Expanded)
        }
        None => {
            let freq = rule.split(';').find_map(|p| p.strip_prefix("FREQ=")).unwrap_or("custom").to_ascii_lowercase();
            // The server sent it because some occurrence falls in the window.
            (vec![(ev.start, ev.end)], Repeat::FirstOnly(freq))
        }
    }
}

/// Occurrence starts up to `win_end`, or `None` when the rule is not a plain
/// daily or weekly one.
fn expand(ev: &VEvent, rule: &str, win_end: f64, his_zone: &Zone) -> Option<Vec<Moment>> {
    let mut freq = "";
    let mut interval = 1i64;
    let mut count: Option<usize> = None;
    let mut until: Option<String> = None;
    let mut byday: Vec<i64> = Vec::new();
    for part in rule.split(';').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=')?;
        match k.to_ascii_uppercase().as_str() {
            "FREQ" => {
                freq = if v.eq_ignore_ascii_case("DAILY") {
                    "daily"
                } else if v.eq_ignore_ascii_case("WEEKLY") {
                    "weekly"
                } else {
                    return None;
                }
            }
            "INTERVAL" => interval = v.parse().ok().filter(|n: &i64| *n >= 1)?,
            "COUNT" => count = Some(v.parse().ok()?),
            "UNTIL" => until = Some(v.to_string()),
            "WKST" if v.eq_ignore_ascii_case("MO") => {}
            "BYDAY" => {
                for d in v.split(',') {
                    let wd =
                        ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().position(|x| d.eq_ignore_ascii_case(x))?;
                    byday.push(wd as i64);
                }
            }
            _ => return None,
        }
    }
    if freq.is_empty() {
        return None;
    }
    byday.sort_unstable();
    byday.dedup();
    let zone = match ev.start_zone.as_deref() {
        Some(n) => Zone::load(n).unwrap_or_else(|_| his_zone.clone()),
        None => his_zone.clone(),
    };
    // The start as a local day and wall time: a repeat keeps its wall time
    // across a clock change.
    let (d0, wall) = match ev.start {
        Moment::Day(d) => (d, None),
        Moment::At(t) => {
            let l = if ev.start_zone.is_some() { zone.local_datetime(t) } else { tz::Zone::utc().local_datetime(t) };
            (days_from_civil(l.year, l.month, l.day), Some((l.hour, l.minute, l.second, ev.start_zone.is_some())))
        }
    };
    let at_day = |d: i64| -> Moment {
        match wall {
            None => Moment::Day(d),
            Some((h, m, s, zoned)) => {
                let (y, mo, dd) = civil_from_days(d);
                if zoned {
                    Moment::At(zone.to_unix(y, mo, dd, h, m, s))
                } else {
                    Moment::At((d * 86_400 + i64::from(h) * 3600 + i64::from(m) * 60 + i64::from(s)) as f64)
                }
            }
        }
    };
    let until_unix = match until.as_deref() {
        None => f64::INFINITY,
        Some(u) => match parse_value(u, None, &zone)? {
            // A bare date runs to the end of that day.
            (Moment::Day(d), _) => Moment::Day(d + 1).unix_in(&zone) - 1.0,
            (Moment::At(t), _) => t,
        },
    };
    let mut out = Vec::new();
    let mut emitted = 0usize;
    let week0 = d0 - weekday_mon0(d0);
    // Ten years of days is plenty for any window asked about.
    for step in 0..3660i64 {
        let days: Vec<i64> = if freq == "weekly" {
            let ws = week0 + 7 * interval * step;
            if byday.is_empty() {
                vec![d0 + 7 * interval * step]
            } else {
                byday.iter().map(|wd| ws + wd).filter(|d| *d >= d0).collect()
            }
        } else {
            let d = d0 + interval * step;
            if byday.is_empty() || byday.contains(&weekday_mon0(d)) {
                vec![d]
            } else {
                Vec::new()
            }
        };
        for d in days {
            let m = at_day(d);
            let t = m.unix_in(his_zone);
            if t > until_unix || count.is_some_and(|c| emitted >= c) || t >= win_end {
                return Some(out);
            }
            emitted += 1;
            out.push(m);
        }
    }
    Some(out)
}

// ---------------- writing events ----------------

fn moment_line(name: &str, m: &Moment) -> String {
    match m {
        Moment::Day(d) => format!("{name};VALUE=DATE:{}", basic_date(*d)),
        Moment::At(t) => format!("{name}:{}", basic_utc(*t)),
    }
}

/// A whole calendar object holding one new event. Times are written in UTC,
/// so no zone definition is needed.
#[allow(clippy::too_many_arguments)]
pub fn new_event_ics(
    uid: &str,
    now: f64,
    start: &Moment,
    end: &Moment,
    summary: &str,
    location: &str,
    description: &str,
) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//Stick//CalDAV//EN".to_string(),
        "BEGIN:VEVENT".to_string(),
        format!("UID:{}", escape(uid)),
        format!("DTSTAMP:{}", basic_utc(now)),
        moment_line("DTSTART", start),
        moment_line("DTEND", end),
        format!("SUMMARY:{}", escape(summary)),
    ];
    if !location.trim().is_empty() {
        lines.push(format!("LOCATION:{}", escape(location.trim())));
    }
    if !description.trim().is_empty() {
        lines.push(format!("DESCRIPTION:{}", escape(description.trim())));
    }
    lines.push("END:VEVENT".to_string());
    lines.push("END:VCALENDAR".to_string());
    lines.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n"
}

/// The same object with its event moved: DTSTART and DTEND replaced, any
/// DURATION dropped, SEQUENCE raised. Refused when other VEVENTs change
/// single occurrences, because they would no longer line up.
pub fn moved_ics(ics: &str, start: &Moment, end: &Moment, now: f64) -> Result<String, String> {
    let lines = unfold(ics);
    let events = lines.iter().filter(|l| l.trim().eq_ignore_ascii_case("BEGIN:VEVENT")).count();
    if events != 1 {
        return Err("this event has single occurrences changed on the server, so it is not moved from here".to_string());
    }
    let mut out = Vec::new();
    let mut in_event = 0usize;
    let mut saw_seq = false;
    for line in lines {
        let p = parse_prop(&line);
        let name = p.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let value = p.as_ref().map(|p| p.value.trim().to_ascii_uppercase()).unwrap_or_default();
        if name == "BEGIN" {
            if value == "VEVENT" || in_event > 0 {
                in_event += 1;
            }
        } else if name == "END" && in_event > 0 {
            if in_event == 1 && value == "VEVENT" {
                if !saw_seq {
                    out.push("SEQUENCE:1".to_string());
                }
                out.push(line);
                in_event = 0;
                continue;
            }
            in_event -= 1;
        } else if in_event == 1 {
            match name.as_str() {
                "DTSTART" => {
                    out.push(moment_line("DTSTART", start));
                    continue;
                }
                "DTEND" => {
                    out.push(moment_line("DTEND", end));
                    continue;
                }
                "DURATION" => continue,
                "DTSTAMP" => {
                    out.push(format!("DTSTAMP:{}", basic_utc(now)));
                    continue;
                }
                "SEQUENCE" => {
                    saw_seq = true;
                    let n: i64 = p.map(|p| p.value.trim().parse().unwrap_or(0)).unwrap_or(0);
                    out.push(format!("SEQUENCE:{}", n + 1));
                    continue;
                }
                _ => {}
            }
        }
        out.push(line);
    }
    // An event that had DURATION and no DTEND gets its DTEND back.
    let body = out.join("\r\n");
    let body = if body.contains("\r\nDTEND") {
        body
    } else {
        let at = body.find("\r\nDTSTART").ok_or("the event has no start")?;
        let line_end = body[at + 2..].find("\r\n").map(|i| at + 2 + i).unwrap_or(body.len());
        format!("{}\r\n{}{}", &body[..line_end], moment_line("DTEND", end), &body[line_end..])
    };
    let folded: Vec<String> = body.split("\r\n").map(fold).collect();
    let mut s = folded.join("\r\n");
    if !s.ends_with("\r\n") {
        s.push_str("\r\n");
    }
    Ok(s)
}

// ---------------- WebDAV ----------------

/// The body of a REPORT asking for every event overlapping the window.
pub fn query_body(start_unix: f64, end_unix: f64) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<c:calendar-query xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">\n  <d:prop><d:getetag/><c:calendar-data/></d:prop>\n  <c:filter>\n    <c:comp-filter name=\"VCALENDAR\">\n      <c:comp-filter name=\"VEVENT\">\n        <c:time-range start=\"{}\" end=\"{}\"/>\n      </c:comp-filter>\n    </c:comp-filter>\n  </c:filter>\n</c:calendar-query>\n",
        basic_utc(start_unix),
        basic_utc(end_unix)
    )
}

/// One calendar object from a multistatus answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// The last segment of its address, used as its id.
    pub id: String,
    pub etag: String,
    pub data: String,
}

pub(crate) fn xml_text(raw: &str) -> String {
    let t = raw.trim();
    if let Some(inner) = t.strip_prefix("<![CDATA[").and_then(|r| r.strip_suffix("]]>")) {
        return inner.to_string();
    }
    static ENT: OnceLock<Regex> = OnceLock::new();
    let re = ENT.get_or_init(|| Regex::new(r"&(#x[0-9A-Fa-f]+|#[0-9]+|lt|gt|amp|quot|apos);").unwrap());
    re.replace_all(t, |c: &regex::Captures<'_>| {
        let e = &c[1];
        match e {
            "lt" => "<".to_string(),
            "gt" => ">".to_string(),
            "amp" => "&".to_string(),
            "quot" => "\"".to_string(),
            "apos" => "'".to_string(),
            _ => {
                let n = if let Some(h) = e.strip_prefix("#x") {
                    u32::from_str_radix(h, 16).ok()
                } else {
                    e[1..].parse().ok()
                };
                n.and_then(char::from_u32).map(String::from).unwrap_or_default()
            }
        }
    })
    .into_owned()
}

/// The id a listing shows for an address: its last segment.
pub fn id_of_href(href: &str) -> String {
    let h = href.trim();
    let path = h.split(['?', '#']).next().unwrap_or("");
    if path.ends_with('/') {
        return String::new();
    }
    path.rsplit('/').next().unwrap_or("").to_string()
}

/// An id is a single path segment of the collection, nothing that climbs out.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id != "."
        && id != ".."
        && !id.chars().any(|c| matches!(c, '/' | '\\' | '?' | '#') || c.is_whitespace() || c.is_control())
}

pub fn parse_multistatus(xml: &str) -> Vec<Resource> {
    static RESP: OnceLock<Regex> = OnceLock::new();
    static HREF: OnceLock<Regex> = OnceLock::new();
    static ETAG: OnceLock<Regex> = OnceLock::new();
    static DATA: OnceLock<Regex> = OnceLock::new();
    let resp = RESP.get_or_init(|| {
        Regex::new(r"(?is)<(?:[A-Za-z][\w.-]*:)?response\b[^>]*>(.*?)</(?:[A-Za-z][\w.-]*:)?response\s*>").unwrap()
    });
    let href = HREF.get_or_init(|| {
        Regex::new(r"(?is)<(?:[A-Za-z][\w.-]*:)?href\b[^>]*>(.*?)</(?:[A-Za-z][\w.-]*:)?href\s*>").unwrap()
    });
    let etag = ETAG.get_or_init(|| {
        Regex::new(r"(?is)<(?:[A-Za-z][\w.-]*:)?getetag\b[^>]*>(.*?)</(?:[A-Za-z][\w.-]*:)?getetag\s*>").unwrap()
    });
    let data = DATA.get_or_init(|| {
        Regex::new(r"(?is)<(?:[A-Za-z][\w.-]*:)?calendar-data\b[^>]*>(.*?)</(?:[A-Za-z][\w.-]*:)?calendar-data\s*>")
            .unwrap()
    });
    resp.captures_iter(xml)
        .filter_map(|c| {
            let block = c.get(1)?.as_str();
            let id = id_of_href(&xml_text(href.captures(block)?.get(1)?.as_str()));
            let body = xml_text(data.captures(block)?.get(1)?.as_str());
            if !valid_id(&id) || body.trim().is_empty() {
                return None;
            }
            let tag =
                etag.captures(block).map(|e| xml_text(e.get(1).map(|g| g.as_str()).unwrap_or(""))).unwrap_or_default();
            Some(Resource { id, etag: tag, data: body })
        })
        .collect()
}

// ---------------- the client ----------------

/// A CalDAV collection reached through the guarded web client.
#[derive(Clone)]
pub struct CalDav {
    pub account: CalDavAccount,
    egress: Egress,
}

const MAX_BODY: usize = 4 << 20;

impl CalDav {
    pub fn new(account: CalDavAccount, egress: Egress) -> Self {
        Self { account, egress }
    }

    pub fn url_of(&self, id: &str) -> Option<String> {
        valid_id(id).then(|| format!("{}{id}", self.account.url))
    }

    /// `Authorization` for this host, or none on loopback when no password
    /// is saved. The password is looked up scoped to the collection's host.
    fn auth_header(&self, url: &str) -> Result<Option<String>, String> {
        check_url(url)?;
        let host = host_of(url);
        let placeholder = format!("{{{{secret:{}}}}}", self.account.secret_name);
        match stick_safety::secrets::resolve(&placeholder, &format!("https://{host}")) {
            Ok(pw) => {
                let raw = format!("{}:{pw}", self.account.user);
                Ok(Some(format!("Basic {}", crate::base64::encode(raw.as_bytes()))))
            }
            Err(_) if is_loopback(&host) => Ok(None),
            Err(_) => Err(format!(
                "no password is saved for the calendar on {host}: save it as the secret \"{}\" for that host",
                self.account.secret_name
            )),
        }
    }

    async fn send(
        &self,
        method: &str,
        url: &str,
        body: Option<String>,
        extra: &[(&str, String)],
    ) -> Result<GuardedResponse, String> {
        let mut headers: Vec<(String, String)> = extra.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        if let Some(a) = self.auth_header(url)? {
            headers.push(("Authorization".to_string(), a));
        }
        let opts = GetOptions {
            allowed: vec![host_of(url)],
            timeout: Duration::from_secs(15),
            headers,
            // A redirect would carry the sign-in to an address he never named.
            max_hops: 0,
            max_bytes: Some(MAX_BODY),
        };
        self.egress.guarded_request(method, url, body.map(String::into_bytes), &opts).await.map_err(|e| e.text)
    }

    fn refused(status: u16, what: &str) -> String {
        match status {
            401 | 403 => format!("the calendar server refused the sign-in ({status}), so nothing was {what}"),
            404 => format!("the calendar server has no such event or calendar (404), so nothing was {what}"),
            412 => format!("the event changed on the server since it was read (412), so nothing was {what}; list it again"),
            300..=399 => format!("the calendar server sent me elsewhere ({status}); the calendar address may be wrong, so nothing was {what}"),
            _ => format!("the calendar server answered {status}, so nothing was {what}"),
        }
    }

    /// Every calendar object with an event overlapping the window.
    pub async fn query(&self, start_unix: f64, end_unix: f64) -> Result<Vec<Resource>, String> {
        let url = self.account.url.clone();
        let r = self
            .send(
                "REPORT",
                &url,
                Some(query_body(start_unix, end_unix)),
                &[("Depth", "1".to_string()), ("Content-Type", "application/xml; charset=utf-8".to_string())],
            )
            .await?;
        if r.status != 207 && r.status != 200 {
            return Err(Self::refused(r.status, "read"));
        }
        Ok(parse_multistatus(&r.text()))
    }

    /// One calendar object and its ETag.
    pub async fn get(&self, id: &str) -> Result<(String, String), String> {
        let url = self.url_of(id).ok_or_else(|| format!("{id:?} is not an event id from the listing"))?;
        let r = self.send("GET", &url, None, &[]).await?;
        if !(200..300).contains(&r.status) {
            return Err(Self::refused(r.status, "read"));
        }
        let etag = r.headers.get("etag").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        Ok((r.text(), etag))
    }

    /// Write one calendar object. `if_match` guards a change; a new one is
    /// written only if nothing is at that address yet.
    pub async fn put(&self, id: &str, ics: &str, if_match: Option<&str>) -> Result<(), String> {
        let url = self.url_of(id).ok_or_else(|| format!("{id:?} is not an event id"))?;
        let mut h = vec![("Content-Type", "text/calendar; charset=utf-8".to_string())];
        match if_match {
            Some(tag) if !tag.is_empty() => h.push(("If-Match", tag.to_string())),
            Some(_) => {
                return Err("the event has no version tag to guard the change, so nothing was changed".to_string())
            }
            None => h.push(("If-None-Match", "*".to_string())),
        }
        let r = self.send("PUT", &url, Some(ics.to_string()), &h).await?;
        if !(200..300).contains(&r.status) {
            return Err(Self::refused(r.status, "changed"));
        }
        Ok(())
    }

    /// Whether the server says it sends invites itself (the DAV header of an
    /// OPTIONS answer names calendar-auto-schedule). `None` when it could not
    /// be asked.
    pub async fn auto_schedules(&self) -> Option<bool> {
        let url = self.account.url.clone();
        let r = self.send("OPTIONS", &url, None, &[]).await.ok()?;
        if !(200..300).contains(&r.status) {
            return None;
        }
        let dav = r.headers.get_all("dav").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(",");
        Some(dav.to_ascii_lowercase().contains("calendar-auto-schedule"))
    }

    pub async fn delete(&self, id: &str, if_match: &str) -> Result<(), String> {
        let url = self.url_of(id).ok_or_else(|| format!("{id:?} is not an event id"))?;
        if if_match.is_empty() {
            return Err("the event has no version tag to guard the change, so nothing was deleted".to_string());
        }
        let r = self.send("DELETE", &url, None, &[("If-Match", if_match.to_string())]).await?;
        if !(200..300).contains(&r.status) {
            return Err(Self::refused(r.status, "deleted"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc() -> Zone {
        Zone::utc()
    }

    #[test]
    fn only_https_or_loopback_http_is_accepted() {
        assert!(CalDavAccount::new("https://dav.example.com/cal/home", "me", "").is_some());
        assert_eq!(
            CalDavAccount::new("https://dav.example.com/cal/home", "me", "").unwrap().url,
            "https://dav.example.com/cal/home/"
        );
        assert!(CalDavAccount::new("http://127.0.0.1:5232/me/cal/", "me", "").is_some());
        assert!(CalDavAccount::new("http://localhost:5232/me/cal/", "me", "").is_some());
        assert!(CalDavAccount::new("http://dav.example.com/cal/", "me", "").is_none());
        assert!(CalDavAccount::new("http://192.168.1.4/cal/", "me", "").is_none());
        assert!(CalDavAccount::new("https://me:pw@dav.example.com/cal/", "me", "").is_none());
        assert!(CalDavAccount::new("ftp://dav.example.com/cal/", "me", "").is_none());
    }

    #[tokio::test]
    async fn nothing_is_sent_to_a_plain_http_calendar_on_another_machine() {
        // Built by hand, past the setup check: the request itself refuses.
        let acct = CalDavAccount {
            url: "http://dav.example.com/me/home/".to_string(),
            user: "me".to_string(),
            secret_name: "caldav".to_string(),
        };
        let cal = CalDav::new(
            acct,
            Egress::new(
                stick_web::netpolicy::Policy::default(),
                std::sync::Arc::new(stick_web::egress::StaticResolver::default()),
            ),
        );
        let err = cal.query(0.0, 86_400.0).await.unwrap_err();
        assert!(err.contains("only https"), "{err}");
    }

    #[test]
    fn events_are_read_with_zones_utc_and_whole_days() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Asia/Kolkata\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:a1\r\nDTSTART;TZID=Asia/Kolkata:20270108T090000\r\nDTEND;TZID=Asia/Kolkata:20270108T100000\r\nSUMMARY:Stand\r\n up\\, daily\r\nLOCATION:Room 4\r\nBEGIN:VALARM\r\nSUMMARY:not the title\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:a2\r\nDTSTART:20270108T120000Z\r\nDURATION:PT45M\r\nSUMMARY:Call\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:a3\r\nDTSTART;VALUE=DATE:20270109\r\nDTEND;VALUE=DATE:20270111\r\nSUMMARY:Trip\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let evs = parse_events(ics, &utc());
        assert_eq!(evs.len(), 3);
        assert_eq!(evs[0].summary, "Standup, daily");
        assert_eq!(evs[0].location, "Room 4");
        // 09:00 in Kolkata is 03:30 UTC.
        assert_eq!(evs[0].start, Moment::At(1_799_379_000.0));
        assert_eq!(basic_utc(evs[0].start.unix_in(&utc())), "20270108T033000Z");
        assert_eq!(basic_utc(evs[1].end.unix_in(&utc())), "20270108T124500Z");
        assert_eq!(evs[2].start, Moment::Day(days_from_civil(2027, 1, 9)));
        assert_eq!(evs[2].end, Moment::Day(days_from_civil(2027, 1, 11)));
    }

    #[test]
    fn weekly_and_daily_rules_are_expanded_in_the_window() {
        let ics = "BEGIN:VEVENT\r\nUID:w\r\nDTSTART;TZID=Europe/Berlin:20270301T090000\r\nDTEND;TZID=Europe/Berlin:20270301T093000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE;COUNT=6\r\nEXDATE;TZID=Europe/Berlin:20270303T090000\r\nSUMMARY:Gym\r\nEND:VEVENT\r\n";
        let ev = &parse_events(ics, &utc())[0];
        let berlin = Zone::load("Europe/Berlin").unwrap();
        let from = berlin.to_unix(2027, 3, 1, 0, 0, 0);
        let to = berlin.to_unix(2027, 4, 30, 0, 0, 0);
        let (list, rep) = occurrences(ev, from, to, &berlin, &[]);
        assert_eq!(rep, Repeat::Expanded);
        let days: Vec<String> =
            list.iter().map(|(s, _)| tz::fmt_in("Europe/Berlin", s.unix_in(&berlin), "%m-%d %H:%M").unwrap()).collect();
        // Six by COUNT, less the one taken out; 09:00 kept across the clock change on 28 March.
        assert_eq!(days, ["03-01 09:00", "03-08 09:00", "03-10 09:00", "03-15 09:00", "03-17 09:00"]);

        let daily = "BEGIN:VEVENT\r\nUID:d\r\nDTSTART:20270104T070000Z\r\nDTEND:20270104T071500Z\r\nRRULE:FREQ=DAILY;INTERVAL=2;UNTIL=20270110T070000Z\r\nSUMMARY:Pill\r\nEND:VEVENT\r\n";
        let ev = &parse_events(daily, &utc())[0];
        let (list, _) = occurrences(ev, 0.0, f64::INFINITY, &utc(), &[]);
        let got: Vec<String> = list.iter().map(|(s, _)| basic_utc(s.unix_in(&utc()))).collect();
        assert_eq!(got, ["20270104T070000Z", "20270106T070000Z", "20270108T070000Z", "20270110T070000Z"]);

        let monthly = "BEGIN:VEVENT\r\nUID:m\r\nDTSTART:20270104T070000Z\r\nRRULE:FREQ=MONTHLY;BYMONTHDAY=4\r\nSUMMARY:Rent\r\nEND:VEVENT\r\n";
        let ev = &parse_events(monthly, &utc())[0];
        let (list, rep) = occurrences(ev, 0.0, f64::INFINITY, &utc(), &[]);
        assert_eq!(rep, Repeat::FirstOnly("monthly".to_string()));
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn multistatus_answers_are_read_with_escaped_or_cdata_bodies() {
        let xml = "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:cal=\"urn:ietf:params:xml:ns:caldav\"><d:response><d:href>/dav/cal/ev-1.ics</d:href><d:propstat><d:prop><d:getetag>\"e1\"</d:getetag><cal:calendar-data>BEGIN:VCALENDAR&#13;\nBEGIN:VEVENT&#13;\nSUMMARY:Tea &amp; cake&#13;\nEND:VEVENT&#13;\nEND:VCALENDAR</cal:calendar-data></d:prop></d:propstat></d:response><response xmlns=\"DAV:\"><href>https://dav.example.com/dav/cal/ev%202.ics</href><propstat><prop><getetag>&quot;e2&quot;</getetag><C:calendar-data xmlns:C=\"urn:ietf:params:xml:ns:caldav\"><![CDATA[BEGIN:VCALENDAR\nEND:VCALENDAR]]></C:calendar-data></prop></propstat></response><d:response><d:href>/dav/cal/</d:href></d:response></d:multistatus>";
        let got = parse_multistatus(xml);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].id, "ev-1.ics");
        assert_eq!(got[0].etag, "\"e1\"");
        assert!(got[0].data.contains("SUMMARY:Tea & cake\r\n"), "{}", got[0].data);
        assert_eq!(got[1].id, "ev%202.ics");
        assert_eq!(got[1].etag, "\"e2\"");
        assert!(!valid_id("..") && !valid_id("a/b") && !valid_id(""));
    }

    #[test]
    fn a_moved_event_keeps_everything_else_and_a_new_one_is_well_formed() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART;TZID=Asia/Kolkata:20270108T090000\r\nDURATION:PT1H\r\nSUMMARY:Dentist\r\nSEQUENCE:2\r\nBEGIN:VALARM\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let s = Moment::At(1_799_400_000.0);
        let e = Moment::At(1_799_403_600.0);
        let out = moved_ics(ics, &s, &e, 1_799_000_000.0).unwrap();
        assert!(out.contains("DTSTART:20270108T092000Z\r\nDTEND:20270108T102000Z\r\n"), "{out}");
        assert!(!out.contains("DURATION") && !out.contains("TZID=Asia"), "{out}");
        assert!(
            out.contains("SEQUENCE:3") && out.contains("TRIGGER:-PT10M") && out.contains("SUMMARY:Dentist"),
            "{out}"
        );
        let two = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART:20270108T090000Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:x\r\nRECURRENCE-ID:20270115T090000Z\r\nDTSTART:20270115T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert!(moved_ics(two, &s, &e, 0.0).is_err());

        let new = new_event_ics(
            "u1@stick",
            0.0,
            &Moment::Day(days_from_civil(2027, 1, 9)),
            &Moment::Day(days_from_civil(2027, 1, 10)),
            "Tea, cake; more",
            "",
            "",
        );
        assert!(new.contains("DTSTART;VALUE=DATE:20270109\r\nDTEND;VALUE=DATE:20270110\r\n"), "{new}");
        assert!(new.contains("SUMMARY:Tea\\, cake\\; more\r\n"), "{new}");
        let back = parse_events(&new, &utc());
        assert_eq!(back[0].summary, "Tea, cake; more");
        let long = new_event_ics("u2", 0.0, &s, &e, &"é".repeat(60), "", "");
        assert!(long.split("\r\n").all(|l| l.len() <= 75), "{long}");
        assert_eq!(parse_events(&long, &utc())[0].summary, "é".repeat(60));
    }
}
