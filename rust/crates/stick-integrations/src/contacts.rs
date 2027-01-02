//! Finding a person's address by name: from a CardDAV address book and from
//! the To and Cc lines of the mail he sent. Everything here only reads.
//!
//! The address book is reached through the guarded web client, declared for
//! its own host, with redirects refused so the sign-in is never carried to
//! another address. The address must be https unless the host is loopback,
//! so the password only ever travels over TLS.

#![deny(unsafe_code)]

use crate::caldav::{check_url, host_of, is_loopback, xml_text};
use regex::Regex;
use std::sync::OnceLock;
use std::time::Duration;
use stick_web::egress::{Egress, GetOptions};

/// Where an address came from.
pub const FROM_BOOK: &str = "address book";
pub const FROM_SENT: &str = "mail you sent";

/// The most people one answer shows.
pub const MAX_SHOWN: usize = 5;

/// One address or number and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub value: String,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    /// The name to show.
    pub name: String,
    /// The parts of a structured name (family, given, middle).
    pub names: Vec<String>,
    pub nicknames: Vec<String>,
    pub org: String,
    pub emails: Vec<Found>,
    pub phones: Vec<Found>,
    /// How many of the sent mails read went to this person.
    pub times_written: usize,
    /// The day of the year they were born, with the year when known.
    pub birthday: Option<Birthday>,
}

// ---------------- birthdays ----------------

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A birthday: always a month and day, the year only when it is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Birthday {
    pub year: Option<i32>,
    pub month: u32,
    pub day: u32,
}

impl Birthday {
    /// A real day of the year (29 February allowed); a year before 1800 is
    /// taken as not known, the way some address books mark a missing year.
    pub fn new(year: Option<i32>, month: u32, day: u32) -> Option<Self> {
        if !(1..=12).contains(&month) || day == 0 {
            return None;
        }
        let most = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month as usize - 1];
        if day > most {
            return None;
        }
        let year = year.filter(|y| (1800..=9999).contains(y));
        if let Some(y) = year {
            if month == 2 && day == 29 && !stick_core::dates::is_leap_year(y as i64) {
                return None;
            }
        }
        Some(Self { year, month, day })
    }

    /// A vCard or calendar date: `1990-04-12`, `19900412`, `--04-12` or
    /// `--0412` (no year), with any time after a `T` left off.
    pub fn parse(raw: &str) -> Option<Self> {
        let v = raw.trim();
        let v = v.split('T').next().unwrap_or(v).trim();
        let digits = |t: &str| t.chars().all(|c| c.is_ascii_digit());
        let num = |t: &str| t.parse::<u32>().ok();
        if let Some(rest) = v.strip_prefix("--") {
            let md: String = rest.chars().filter(|c| *c != '-').collect();
            if md.len() != 4 || !digits(&md) {
                return None;
            }
            return Self::new(None, num(&md[..2])?, num(&md[2..])?);
        }
        let ymd: String = v.chars().filter(|c| *c != '-').collect();
        if ymd.len() != 8 || !digits(&ymd) || (v.contains('-') && v.len() != 10) {
            return None;
        }
        Self::new(ymd[..4].parse().ok(), num(&ymd[4..6])?, num(&ymd[6..])?)
    }

    /// "12 April 1990", or "12 April" without a year.
    pub fn words(&self) -> String {
        let m = MONTHS[self.month as usize - 1];
        match self.year {
            Some(y) => format!("{} {m} {y}", self.day),
            None => format!("{} {m}", self.day),
        }
    }

    /// How many days from `today` (year, month, day) until the next one, 0
    /// on the day itself, and the year it falls in. 29 February is kept on
    /// 28 February in other years.
    pub fn next_from(&self, today: (i64, u32, u32)) -> (i64, i64) {
        let t = stick_core::dates::days_from_civil(today.0, today.1, today.2);
        let on = |y: i64| {
            let d =
                if self.month == 2 && self.day == 29 && !stick_core::dates::is_leap_year(y) { 28 } else { self.day };
            stick_core::dates::days_from_civil(y, self.month, d)
        };
        let mut y = today.0;
        if on(y) < t {
            y += 1;
        }
        (on(y) - t, y)
    }
}

/// One coming birthday: in how many days, the year it falls in, and whose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coming {
    pub in_days: i64,
    pub year: i64,
    pub name: String,
    pub birthday: Birthday,
}

impl Coming {
    /// The age they turn, when the year of birth is known.
    pub fn turns(&self) -> Option<i64> {
        self.birthday.year.map(|y| self.year - y as i64).filter(|a| *a > 0)
    }
}

/// Everyone whose birthday falls within `days` of `today` (0 is today
/// only), soonest first; a person listed by more than one source once.
pub fn upcoming(people: &[Person], today: (i64, u32, u32), days: i64) -> Vec<Coming> {
    let mut out: Vec<Coming> = Vec::new();
    for p in people {
        let Some(b) = p.birthday else { continue };
        if p.name.trim().is_empty() {
            continue;
        }
        let (in_days, year) = b.next_from(today);
        if in_days > days {
            continue;
        }
        let same = out.iter_mut().find(|c| {
            c.name.eq_ignore_ascii_case(p.name.trim()) && (c.birthday.month, c.birthday.day) == (b.month, b.day)
        });
        match same {
            Some(c) => {
                if c.birthday.year.is_none() {
                    c.birthday.year = b.year;
                }
            }
            None => out.push(Coming { in_days, year, name: p.name.trim().to_string(), birthday: b }),
        }
    }
    out.sort_by(|a, b| a.in_days.cmp(&b.in_days).then(a.name.cmp(&b.name)));
    out
}

// ---------------- vCard ----------------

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

/// Split a value at `sep` where it is not escaped, undoing the escapes.
fn split_unescaped(value: &str, sep: char) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut it = value.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => parts.last_mut().unwrap().push(' '),
                Some(o) => parts.last_mut().unwrap().push(o),
                None => {}
            }
        } else if c == sep {
            parts.push(String::new());
        } else {
            parts.last_mut().unwrap().push(c);
        }
    }
    parts.into_iter().map(|p| p.trim().to_string()).collect()
}

fn unescape(value: &str) -> String {
    // A separator no vCard value holds, so nothing is split.
    split_unescaped(value, '\u{0}').join("")
}

/// `NAME;PARAMS:value` with any `item1.` group taken off the name.
fn content_line(line: &str) -> Option<(String, String)> {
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
    let head = line[..i].split(';').next()?.trim();
    let name = head.rsplit('.').next().unwrap_or(head).to_ascii_uppercase();
    Some((name, line[i + 1..].to_string()))
}

/// Every person in a run of vCards, with each address marked as from the
/// address book. FN, N, EMAIL, TEL, ORG, NICKNAME and BDAY are read.
pub fn parse_vcards(text: &str) -> Vec<Person> {
    let mut out = Vec::new();
    let mut cur: Option<Person> = None;
    for line in unfold(text) {
        let Some((name, value)) = content_line(&line) else { continue };
        match name.as_str() {
            "BEGIN" if value.trim().eq_ignore_ascii_case("VCARD") => cur = Some(Person::default()),
            "END" if value.trim().eq_ignore_ascii_case("VCARD") => {
                if let Some(mut p) = cur.take() {
                    if p.name.is_empty() {
                        let given = p.names.get(1).cloned().unwrap_or_default();
                        let family = p.names.first().cloned().unwrap_or_default();
                        p.name = format!("{given} {family}").trim().to_string();
                    }
                    if p.name.is_empty() {
                        p.name = if p.org.is_empty() {
                            p.emails.first().map(|e| e.value.clone()).unwrap_or_default()
                        } else {
                            p.org.clone()
                        };
                    }
                    if !p.name.is_empty() || !p.emails.is_empty() || !p.phones.is_empty() {
                        out.push(p);
                    }
                }
            }
            _ => {
                let Some(p) = cur.as_mut() else { continue };
                match name.as_str() {
                    "FN" => p.name = unescape(&value),
                    "N" => {
                        p.names = split_unescaped(&value, ';').into_iter().take(3).filter(|s| !s.is_empty()).collect()
                    }
                    "NICKNAME" => {
                        p.nicknames.extend(split_unescaped(&value, ',').into_iter().filter(|s| !s.is_empty()))
                    }
                    "ORG" => p.org = split_unescaped(&value, ';').into_iter().next().unwrap_or_default(),
                    "BDAY" => p.birthday = Birthday::parse(&unescape(&value)),
                    "EMAIL" => {
                        let v = unescape(&value);
                        let v = v.strip_prefix("mailto:").unwrap_or(&v).trim().to_string();
                        if plain_address(&v) {
                            push_found(&mut p.emails, &v, FROM_BOOK);
                        }
                    }
                    "TEL" => {
                        let v = unescape(&value);
                        let v = v.strip_prefix("tel:").or_else(|| v.strip_prefix("TEL:")).unwrap_or(&v).trim();
                        let v = v.split(";ext=").next().unwrap_or(v).trim();
                        if v.chars().any(|c| c.is_ascii_digit()) {
                            push_found(&mut p.phones, v, FROM_BOOK);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

fn push_found(list: &mut Vec<Found>, value: &str, source: &str) {
    if !list.iter().any(|f| f.value.eq_ignore_ascii_case(value)) {
        list.push(Found { value: value.to_string(), source: source.to_string() });
    }
}

/// One address with nothing else around it.
fn plain_address(addr: &str) -> bool {
    let Some((local, domain)) = addr.split_once('@') else { return false };
    !local.is_empty()
        && domain.contains('.')
        && !domain.contains('@')
        && !addr.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';' | '"'))
}

// ---------------- sent mail headers ----------------

/// The names and addresses in a To or Cc line, such as
/// `"Rao, Asha" <asha@example.com>, ravi@example.org (Ravi)`. Parts that are
/// not one address are left out.
pub fn address_list(header: &str) -> Vec<(String, String)> {
    let mut parts = Vec::new();
    let (mut cur, mut quoted, mut angle, mut escaped) = (String::new(), false, false, false);
    for c in header.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if quoted => {
                escaped = true;
                continue;
            }
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' | ';' if !quoted && !angle => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    let mut out = Vec::new();
    for part in parts {
        let mut p = part.trim().to_string();
        // A group's name ("Team: a@x.com, b@x.com;") is not a person.
        if let Some(i) = p.find(':') {
            let before = &p[..i];
            if !before.contains('"') && !before.contains('<') && !before.contains('@') {
                p = p[i + 1..].trim().to_string();
            }
        }
        let (name, addr) = if let (Some(a), Some(b)) = (p.rfind('<'), p.rfind('>')) {
            if b < a {
                continue;
            }
            (p[..a].trim().to_string(), p[a + 1..b].trim().to_string())
        } else if let (Some(a), Some(b)) = (p.find('('), p.rfind(')')) {
            if b < a {
                continue;
            }
            (p[a + 1..b].trim().to_string(), p[..a].trim().to_string())
        } else {
            (String::new(), p.clone())
        };
        let name = crate::imap::decode_rfc2047(name.trim().trim_matches('"').trim()).replace(['\r', '\n'], " ");
        let addr = addr.trim().to_string();
        if !plain_address(&addr) {
            continue;
        }
        let name = if name.eq_ignore_ascii_case(&addr) { String::new() } else { name };
        out.push((name, addr));
    }
    out
}

/// The people he wrote to, from `(header, value)` pairs of his sent mail
/// (`from`, `to`, `cc`). His own addresses, the From of those mails, are
/// left out. Most written to first.
pub fn people_from_sent(headers: &[(String, String)]) -> Vec<Person> {
    let own: Vec<String> = headers
        .iter()
        .filter(|(h, _)| h.eq_ignore_ascii_case("from"))
        .flat_map(|(_, v)| address_list(v))
        .map(|(_, a)| a.to_lowercase())
        .collect();
    let mut people: Vec<Person> = Vec::new();
    for (_, value) in headers.iter().filter(|(h, _)| h.eq_ignore_ascii_case("to") || h.eq_ignore_ascii_case("cc")) {
        for (name, addr) in address_list(value) {
            let key = addr.to_lowercase();
            if own.contains(&key) {
                continue;
            }
            match people.iter_mut().find(|p| p.emails.iter().any(|e| e.value.to_lowercase() == key)) {
                Some(p) => {
                    p.times_written += 1;
                    if p.name == p.emails[0].value && !name.is_empty() {
                        p.name = name;
                    }
                }
                None => people.push(Person {
                    name: if name.is_empty() { addr.clone() } else { name },
                    emails: vec![Found { value: addr, source: FROM_SENT.to_string() }],
                    times_written: 1,
                    ..Person::default()
                }),
            }
        }
    }
    people.sort_by_key(|p| std::cmp::Reverse(p.times_written));
    people
}

/// The address book's people with the sent-mail ones added: an address in
/// both is one entry, marked as from both.
pub fn merge(mut book: Vec<Person>, sent: Vec<Person>) -> Vec<Person> {
    for s in sent {
        let addr = s.emails[0].value.to_lowercase();
        let known = book.iter_mut().find_map(|p| {
            let i = p.emails.iter().position(|e| e.value.to_lowercase() == addr)?;
            Some((p, i))
        });
        match known {
            Some((p, i)) => {
                p.emails[i].source = format!("{}, {FROM_SENT}", p.emails[i].source);
                p.times_written += s.times_written;
            }
            None => book.push(s),
        }
    }
    book
}

// ---------------- matching ----------------

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

fn person_words(p: &Person) -> (Vec<String>, Vec<String>) {
    let mut name_words = words(&p.name);
    for n in &p.names {
        name_words.extend(words(n));
    }
    // With no name of its own, the part of the address before the @.
    if p.emails.iter().any(|e| e.value.eq_ignore_ascii_case(&p.name)) {
        name_words = p.emails.iter().flat_map(|e| words(e.value.split('@').next().unwrap_or(""))).collect();
    }
    let nick_words = p.nicknames.iter().flat_map(|n| words(n)).collect();
    (name_words, nick_words)
}

/// How well a person fits the words asked for: every word must start one of
/// the person's name or nickname words. `None` when they do not fit.
fn score(p: &Person, query: &[String]) -> Option<usize> {
    let (names, nicks) = person_words(p);
    let mut total = 0;
    for q in query {
        let exact = names.iter().chain(nicks.iter()).any(|w| w == q);
        let starts = names.iter().chain(nicks.iter()).any(|w| w.starts_with(q.as_str()));
        total += if exact {
            2
        } else if starts {
            1
        } else {
            return None;
        };
    }
    Some(total)
}

/// Everyone who fits `query` (case-insensitive, any word of the name or a
/// nickname, or the start of one), best fit first.
pub fn find<'a>(people: &'a [Person], query: &str) -> Vec<&'a Person> {
    let q = words(query);
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(usize, &Person)> = people.iter().filter_map(|p| score(p, &q).map(|s| (s, p))).collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.times_written.cmp(&a.1.times_written)).then(a.1.name.cmp(&b.1.name)));
    hits.into_iter().map(|(_, p)| p).collect()
}

/// The answer for `query`: at most [`MAX_SHOWN`] people, and a plain line
/// when more than one fits so he is asked which one.
pub fn render(query: &str, hits: &[&Person]) -> String {
    let (head, list) = render_parts(query, hits);
    if list.is_empty() {
        head
    } else {
        format!("{head}\n{list}")
    }
}

/// The first line (how many fit, in words of its own) and the list of
/// people (names and addresses as the sources gave them).
pub fn render_parts(query: &str, hits: &[&Person]) -> (String, String) {
    let q: String = query.trim().chars().filter(|c| !c.is_control()).take(80).collect();
    if hits.is_empty() {
        return (format!("No one matches \"{q}\"."), String::new());
    }
    let head = if hits.len() == 1 {
        format!("One person matches \"{q}\":")
    } else {
        format!("Several people match \"{q}\" ({}). Ask him which one he means; do not pick one yourself.", hits.len())
    };
    let mut lines = Vec::new();
    for p in hits.iter().take(MAX_SHOWN) {
        let mut head = format!("- {}", p.name);
        if !p.nicknames.is_empty() {
            head.push_str(&format!(" (also {})", p.nicknames.join(", ")));
        }
        if !p.org.is_empty() && p.org != p.name {
            head.push_str(&format!(", {}", p.org));
        }
        lines.push(head);
        for e in &p.emails {
            lines.push(format!("  email {} ({})", e.value, e.source));
        }
        for t in &p.phones {
            lines.push(format!("  phone {} ({})", t.value, t.source));
        }
        if p.emails.is_empty() && p.phones.is_empty() {
            lines.push("  no email or phone saved".to_string());
        }
        if let Some(b) = p.birthday {
            lines.push(format!("  birthday {}", b.words()));
        }
    }
    if hits.len() > MAX_SHOWN {
        lines.push(format!("Showing {MAX_SHOWN} of {}; a fuller name or a surname narrows it.", hits.len()));
    }
    (head, lines.join("\n"))
}

// ---------------- CardDAV ----------------

/// One address book collection and the name of the secret that holds its
/// password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardDavAccount {
    /// The collection's address, always ending in `/`.
    pub url: String,
    pub user: String,
    pub secret_name: String,
}

impl CardDavAccount {
    /// `None` unless the address is usable: https, or plain http to a
    /// loopback host.
    pub fn new(url: &str, user: &str, secret_name: &str) -> Option<Self> {
        let url = url.trim();
        check_url(url).ok()?;
        let url = if url.ends_with('/') { url.to_string() } else { format!("{url}/") };
        let secret_name = if secret_name.trim().is_empty() { "carddav" } else { secret_name.trim() };
        Some(Self { url, user: user.trim().to_string(), secret_name: secret_name.to_string() })
    }

    pub fn host(&self) -> String {
        host_of(&self.url)
    }
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The body of a REPORT asking for every card whose name, nickname or email
/// contains `word`.
pub fn query_body(word: &str) -> String {
    let w = xml_escape(word);
    let filters: String = ["FN", "N", "NICKNAME", "EMAIL"]
        .iter()
        .map(|p| {
            format!(
                "    <c:prop-filter name=\"{p}\"><c:text-match match-type=\"contains\">{w}</c:text-match></c:prop-filter>\n"
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<c:addressbook-query xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:carddav\">\n  <d:prop><d:getetag/><c:address-data/></d:prop>\n  <c:filter test=\"anyof\">\n{filters}  </c:filter>\n</c:addressbook-query>\n"
    )
}

/// The body of a REPORT asking for every card that has a birthday.
pub fn birthday_query_body() -> String {
    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<c:addressbook-query xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:carddav\">\n  <d:prop><d:getetag/><c:address-data/></d:prop>\n  <c:filter>\n    <c:prop-filter name=\"BDAY\"/>\n  </c:filter>\n</c:addressbook-query>\n".to_string()
}

/// The vCards in a multistatus answer.
pub fn parse_multistatus(xml: &str) -> Vec<String> {
    static DATA: OnceLock<Regex> = OnceLock::new();
    let data = DATA.get_or_init(|| {
        Regex::new(r"(?is)<(?:[A-Za-z][\w.-]*:)?address-data\b[^>]*>(.*?)</(?:[A-Za-z][\w.-]*:)?address-data\s*>")
            .unwrap()
    });
    data.captures_iter(xml)
        .filter_map(|c| Some(xml_text(c.get(1)?.as_str())))
        .filter(|s| !s.trim().is_empty())
        .collect()
}

fn vcard_value(text: &str) -> String {
    text.trim()
        .replace('\\', "\\\\")
        .replace(',', "\\,")
        .replace(';', "\\;")
        .replace("\r\n", "\\n")
        .replace(['\r', '\n'], "\\n")
}

/// A new vCard 3.0 for one person. The name is split at its last space into
/// given and family name; every value is escaped, so nothing in it can add a
/// line of its own.
pub fn new_vcard(uid: &str, name: &str, phones: &[String], emails: &[String], org: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let (given, family) = match name.rsplit_once(' ') {
        Some((g, f)) => (g, f),
        None => (name.as_str(), ""),
    };
    let mut card = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{}\r\nFN:{}\r\nN:{};{};;;\r\n",
        vcard_value(uid),
        vcard_value(&name),
        vcard_value(family),
        vcard_value(given)
    );
    for p in phones.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        card.push_str(&format!("TEL;TYPE=CELL:{}\r\n", vcard_value(p)));
    }
    for e in emails.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        card.push_str(&format!("EMAIL;TYPE=INTERNET:{}\r\n", vcard_value(e)));
    }
    if !org.trim().is_empty() {
        card.push_str(&format!("ORG:{}\r\n", vcard_value(org)));
    }
    card.push_str("END:VCARD\r\n");
    card
}

/// An address book collection reached through the guarded web client.
#[derive(Clone)]
pub struct CardDav {
    pub account: CardDavAccount,
    egress: Egress,
}

const MAX_BODY: usize = 4 << 20;

impl CardDav {
    pub fn new(account: CardDavAccount, egress: Egress) -> Self {
        Self { account, egress }
    }

    /// `Authorization` for this host, or none on loopback when no password
    /// is saved. The password is looked up scoped to the collection's host.
    fn auth_header(&self, url: &str) -> Result<Option<String>, String> {
        check_url(url)
            .map_err(|e| e.replace("a calendar address", "an address book").replace("a calendar", "an address book"))?;
        let host = host_of(url);
        let placeholder = format!("{{{{secret:{}}}}}", self.account.secret_name);
        match stick_safety::secrets::resolve(&placeholder, &format!("https://{host}")) {
            Ok(pw) => {
                let raw = format!("{}:{pw}", self.account.user);
                Ok(Some(format!("Basic {}", crate::base64::encode(raw.as_bytes()))))
            }
            Err(_) if is_loopback(&host) => Ok(None),
            Err(_) => Err(format!(
                "no password is saved for the address book on {host}: save it as the secret \"{}\" for that host",
                self.account.secret_name
            )),
        }
    }

    /// Write one new card at `id` (a plain file name ending `.vcf`), only if
    /// nothing is at that address yet (`If-None-Match: *`).
    pub async fn put_new(&self, id: &str, vcard: &str) -> Result<(), String> {
        let ok_id = id.ends_with(".vcf")
            && id.len() <= 100
            && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-@".contains(c))
            && !id.starts_with('.');
        if !ok_id {
            return Err(format!("{id:?} is not a card name I make"));
        }
        let url = format!("{}{id}", self.account.url);
        let mut headers = vec![
            ("Content-Type".to_string(), "text/vcard; charset=utf-8".to_string()),
            ("If-None-Match".to_string(), "*".to_string()),
        ];
        if let Some(a) = self.auth_header(&url)? {
            headers.push(("Authorization".to_string(), a));
        }
        let opts = GetOptions {
            allowed: vec![host_of(&url)],
            timeout: Duration::from_secs(15),
            headers,
            // A redirect would carry the sign-in to an address he never named.
            max_hops: 0,
            max_bytes: Some(MAX_BODY),
        };
        let r = self
            .egress
            .guarded_request("PUT", &url, Some(vcard.as_bytes().to_vec()), &opts)
            .await
            .map_err(|e| format!("{}, so nothing was saved", e.text))?;
        match r.status {
            200..=299 => Ok(()),
            401 | 403 => Err(format!("the address book server refused the sign-in ({}), so nothing was saved", r.status)),
            412 => Err("a card with that name is already there (412), so nothing was saved".to_string()),
            300..=399 => Err(format!(
                "the address book server sent me elsewhere ({}); the address book address may be wrong, so nothing was saved",
                r.status
            )),
            s => Err(format!("the address book server answered {s}, so nothing was saved")),
        }
    }

    /// The people whose card has `word` in a name, nickname or email.
    pub async fn search(&self, word: &str) -> Result<Vec<Person>, String> {
        self.report(query_body(word)).await
    }

    /// Everyone in the book whose card has a birthday.
    pub async fn with_birthdays(&self) -> Result<Vec<Person>, String> {
        self.report(birthday_query_body()).await
    }

    async fn report(&self, body: String) -> Result<Vec<Person>, String> {
        let url = self.account.url.clone();
        let mut headers = vec![
            ("Depth".to_string(), "1".to_string()),
            ("Content-Type".to_string(), "application/xml; charset=utf-8".to_string()),
        ];
        if let Some(a) = self.auth_header(&url)? {
            headers.push(("Authorization".to_string(), a));
        }
        let opts = GetOptions {
            allowed: vec![host_of(&url)],
            timeout: Duration::from_secs(15),
            headers,
            // A redirect would carry the sign-in to an address he never named.
            max_hops: 0,
            max_bytes: Some(MAX_BODY),
        };
        let r =
            self.egress.guarded_request("REPORT", &url, Some(body.into_bytes()), &opts).await.map_err(|e| e.text)?;
        match r.status {
            200 | 207 => Ok(parse_multistatus(&r.text()).iter().flat_map(|c| parse_vcards(c)).collect()),
            401 | 403 => Err(format!("the address book server refused the sign-in ({})", r.status)),
            300..=399 => Err(format!(
                "the address book server sent me elsewhere ({}); the address book address may be wrong",
                r.status
            )),
            s => Err(format!("the address book server answered {s}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARDS: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Priya Nair\r\nN:Nair;Priya;;;\r\nNICKNAME:Pri\r\nitem1.EMAIL;TYPE=INTERNET:priya.nair@example.com\r\nTEL;TYPE=CELL:+91 90000 11111\r\nORG:Made Up Labs;Research\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nN:Menon;Priya;K;;\r\nEMAIL:pk.menon@example.org\r\nTEL;VALUE=uri:tel:+91-90000-22222\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Ravi\\, the plumber\r\nNICKNAME:Fixit,Ravi P\r\nTEL:+1 555 0100\r\nEND:VCARD\r\n";

    #[test]
    fn a_new_card_reads_back_whole_and_no_value_can_add_a_line() {
        let card = new_vcard(
            "abc123@stick",
            "  Asha   Verma ",
            &["+91 90000 33333".to_string(), " ".to_string()],
            &["asha.v@example.com".to_string()],
            "Made Up Co; Ltd",
        );
        assert!(
            card.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:abc123@stick\r\nFN:Asha Verma\r\nN:Verma;Asha;;;\r\n"),
            "{card}"
        );
        assert!(card.contains("ORG:Made Up Co\\; Ltd\r\n"), "{card}");
        let back = parse_vcards(&card);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].name, "Asha Verma");
        let values = |f: &[Found]| f.iter().map(|x| x.value.clone()).collect::<Vec<_>>();
        assert_eq!(values(&back[0].phones), vec!["+91 90000 33333".to_string()]);
        assert_eq!(values(&back[0].emails), vec!["asha.v@example.com".to_string()]);
        // A value with a line break in it stays one line.
        let sly = new_vcard("u", "Ravi\r\nEMAIL:x@example.net", &[], &[], "Made Up\r\nEMAIL:y@example.net");
        assert_eq!(sly.matches("\r\nEMAIL").count(), 0, "{sly}");
        assert_eq!(parse_vcards(&sly)[0].emails.len(), 0);
    }

    #[test]
    fn vcards_give_names_nicknames_orgs_emails_and_numbers() {
        let people = parse_vcards(CARDS);
        assert_eq!(people.len(), 3);
        assert_eq!(people[0].name, "Priya Nair");
        assert_eq!(people[0].nicknames, ["Pri"]);
        assert_eq!(people[0].org, "Made Up Labs");
        assert_eq!(people[0].emails[0], Found { value: "priya.nair@example.com".into(), source: FROM_BOOK.into() });
        assert_eq!(people[0].phones[0].value, "+91 90000 11111");
        // No FN: the name is built from N.
        assert_eq!(people[1].name, "Priya Menon");
        assert_eq!(people[1].phones[0].value, "+91-90000-22222");
        assert_eq!(people[2].name, "Ravi, the plumber");
        assert_eq!(people[2].nicknames, ["Fixit", "Ravi P"]);
    }

    #[test]
    fn header_lists_keep_quoted_commas_encoded_names_and_comments() {
        let got = address_list(
            "\"Rao, Asha\" <asha@example.com>, ravi@example.org (Ravi K), =?UTF-8?Q?Jos=C3=A9?= <jose@example.net>, Team: a@example.com;, not an address",
        );
        assert_eq!(
            got,
            [
                ("Rao, Asha".to_string(), "asha@example.com".to_string()),
                ("Ravi K".to_string(), "ravi@example.org".to_string()),
                ("José".to_string(), "jose@example.net".to_string()),
                (String::new(), "a@example.com".to_string()),
            ]
        );
    }

    #[test]
    fn sent_mail_gives_people_without_his_own_address_most_written_first() {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let sent = people_from_sent(&[
            h("from", "Me <me@example.com>"),
            h("to", "Priya Nair <priya.nair@example.com>"),
            h("cc", "me@example.com, dev.team@example.com"),
            h("from", "me@example.com"),
            h("to", "priya.nair@example.com, Arjun Das <arjun@example.com>"),
        ]);
        let names: Vec<&str> = sent.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Priya Nair", "dev.team@example.com", "Arjun Das"]);
        assert_eq!(sent[0].times_written, 2);
        assert_eq!(sent[0].emails[0].source, FROM_SENT);

        let all = merge(parse_vcards(CARDS), sent);
        let priya = all.iter().find(|p| p.name == "Priya Nair").unwrap();
        assert_eq!(priya.emails[0].source, "address book, mail you sent");
        assert_eq!(all.iter().filter(|p| p.name == "Priya Nair").count(), 1);
    }

    #[test]
    fn matching_is_by_any_word_or_nickname_and_several_are_named_as_several() {
        let mut people = parse_vcards(CARDS);
        people.push(Person {
            name: "ravi.kumar@example.com".into(),
            emails: vec![Found { value: "ravi.kumar@example.com".into(), source: FROM_SENT.into() }],
            ..Person::default()
        });
        let names = |q: &str| find(&people, q).iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("PRIYA").len(), 2);
        assert_eq!(names("nair"), ["Priya Nair"]);
        assert_eq!(names("pri"), ["Priya Nair", "Priya Menon"]);
        assert_eq!(names("priya m"), ["Priya Menon"]);
        assert_eq!(names("fixit"), ["Ravi, the plumber"]);
        assert_eq!(names("kumar"), ["ravi.kumar@example.com"]);
        assert!(names("iya").is_empty());
        assert!(names("  ").is_empty());

        let hits = find(&people, "priya");
        let out = render("priya", &hits);
        assert!(out.starts_with("Several people match \"priya\" (2). Ask him which one he means"), "{out}");
        assert!(out.contains("- Priya Nair (also Pri), Made Up Labs\n  email priya.nair@example.com (address book)\n  phone +91 90000 11111 (address book)"), "{out}");
        assert!(out.contains("- Priya Menon\n  email pk.menon@example.org (address book)"), "{out}");
        let one = render("nair", &find(&people, "nair"));
        assert!(one.starts_with("One person matches \"nair\":"), "{one}");
        assert!(!one.contains("Several"), "{one}");
    }

    #[test]
    fn no_more_than_five_people_are_shown() {
        let people: Vec<Person> = (1..=8)
            .map(|i| Person {
                name: format!("Sam Person{i}"),
                emails: vec![Found { value: format!("sam{i}@example.com"), source: FROM_SENT.into() }],
                ..Person::default()
            })
            .collect();
        let out = render("sam", &find(&people, "sam"));
        assert_eq!(out.lines().filter(|l| l.starts_with("- ")).count(), MAX_SHOWN, "{out}");
        assert!(out.contains("(8)") && out.contains("Showing 5 of 8"), "{out}");
    }

    #[test]
    fn address_book_setup_needs_https_or_loopback_and_asks_by_name_nickname_and_email() {
        assert!(CardDavAccount::new("https://dav.example.com/card/me", "me", "").is_some());
        assert_eq!(CardDavAccount::new("https://dav.example.com/card/me", "me", "").unwrap().secret_name, "carddav");
        assert!(CardDavAccount::new("http://127.0.0.1:5232/me/book", "me", "").is_some());
        assert!(CardDavAccount::new("http://dav.example.com/card/", "me", "").is_none());
        assert!(CardDavAccount::new("https://me:pw@dav.example.com/card/", "me", "").is_none());
        let body = query_body("O'Brien & <x>");
        assert!(body.contains("<c:addressbook-query"), "{body}");
        for p in ["FN", "N", "NICKNAME", "EMAIL"] {
            assert!(body.contains(&format!("<c:prop-filter name=\"{p}\">")), "{body}");
        }
        assert!(body.contains("match-type=\"contains\">O'Brien &amp; &lt;x&gt;<"), "{body}");
        let xml = "<d:multistatus xmlns:d=\"DAV:\" xmlns:card=\"urn:ietf:params:xml:ns:carddav\"><d:response><d:href>/c/a.vcf</d:href><d:propstat><d:prop><card:address-data>BEGIN:VCARD&#13;\nFN:Tea &amp; Co&#13;\nEND:VCARD</card:address-data></d:prop></d:propstat></d:response><response xmlns=\"DAV:\"><C:address-data xmlns:C=\"urn:ietf:params:xml:ns:carddav\"><![CDATA[BEGIN:VCARD\nFN:B\nEND:VCARD]]></C:address-data></response></d:multistatus>";
        let cards = parse_multistatus(xml);
        assert_eq!(cards.len(), 2);
        assert_eq!(parse_vcards(&cards[0])[0].name, "Tea & Co");
        assert_eq!(parse_vcards(&cards[1])[0].name, "B");
    }

    #[tokio::test]
    async fn nothing_is_sent_to_a_plain_http_address_book_on_another_machine() {
        let acct = CardDavAccount {
            url: "http://dav.example.com/me/book/".to_string(),
            user: "me".to_string(),
            secret_name: "carddav".to_string(),
        };
        let book = CardDav::new(
            acct,
            Egress::new(
                stick_web::netpolicy::Policy::default(),
                std::sync::Arc::new(stick_web::egress::StaticResolver::default()),
            ),
        );
        let err = book.search("priya").await.unwrap_err();
        assert!(err.contains("only https"), "{err}");
    }

    #[test]
    fn a_birthday_is_read_from_a_vcard_with_or_without_the_year() {
        let cards = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Priya Nair\r\nBDAY:1997-01-02\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ravi Kumar\r\nBDAY:--12-31\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Asha Verma\r\nBDAY;VALUE=date:20000229\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Sam Made\r\nBDAY:--0704\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:No Day\r\nBDAY;VALUE=text:circa 1800\r\nEND:VCARD\r\n";
        let people = parse_vcards(cards);
        let b = |i: usize| people[i].birthday;
        assert_eq!(b(0), Some(Birthday { year: Some(1997), month: 1, day: 2 }));
        assert_eq!(b(1), Some(Birthday { year: None, month: 12, day: 31 }));
        assert_eq!(b(2), Some(Birthday { year: Some(2000), month: 2, day: 29 }));
        assert_eq!(b(3), Some(Birthday { year: None, month: 7, day: 4 }));
        assert_eq!(b(4), None);
        // a time after the date, and a placeholder year, as other books write them
        assert_eq!(Birthday::parse("1990-04-12T11:59:00Z"), Some(Birthday { year: Some(1990), month: 4, day: 12 }));
        assert_eq!(Birthday::parse("1604-04-12"), Some(Birthday { year: None, month: 4, day: 12 }));
        for bad in ["--13-01", "2001-02-29", "1990-4-12", "--02-30", ""] {
            assert_eq!(Birthday::parse(bad), None, "{bad}");
        }
        // the address list shows it
        let out = render("ravi", &find(&people, "ravi"));
        assert!(out.contains("- Ravi Kumar\n  no email or phone saved\n  birthday 31 December"), "{out}");
    }

    #[test]
    fn coming_birthdays_run_across_the_year_end_and_each_person_once() {
        let mut people = parse_vcards(
            "BEGIN:VCARD\r\nFN:Priya Nair\r\nBDAY:1997-01-02\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Ravi Kumar\r\nBDAY:--12-31\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Asha Verma\r\nBDAY:2000-02-29\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Was Yesterday\r\nBDAY:--12-29\r\nEND:VCARD\r\n",
        );
        // the same person from another source, with the year this time
        people.push(Person {
            name: "ravi kumar".into(),
            birthday: Birthday::new(Some(1990), 12, 31),
            ..Person::default()
        });
        let coming = upcoming(&people, (2026, 12, 30), 30);
        let names: Vec<(&str, i64, i64)> = coming.iter().map(|c| (c.name.as_str(), c.in_days, c.year)).collect();
        assert_eq!(names, [("Ravi Kumar", 1, 2026), ("Priya Nair", 3, 2027)]);
        assert_eq!(coming[0].turns(), Some(36));
        assert_eq!(coming[1].turns(), Some(30));
        // on the day itself it is 0 days away; yesterday's is a year off
        assert_eq!(
            upcoming(&people, (2027, 1, 2), 0).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Priya Nair"]
        );
        assert_eq!(Birthday::new(None, 12, 29).unwrap().next_from((2026, 12, 30)), (364, 2027));
        // 29 February falls on the 28th in a year without one, and on the 29th in one with it
        let leap = Birthday::new(Some(2000), 2, 29).unwrap();
        assert_eq!(leap.next_from((2027, 1, 1)), (58, 2027));
        assert_eq!(leap.next_from((2028, 1, 1)), (59, 2028));
    }
}
