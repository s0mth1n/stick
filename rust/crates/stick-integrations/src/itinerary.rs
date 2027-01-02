//! Trips and parcels read out of booking and order mails.
//!
//! A confirmation mail often carries schema.org markup (JSON-LD in a
//! `<script type="application/ld+json">`, or microdata on the HTML itself):
//! FlightReservation, TrainReservation, BusReservation, LodgingReservation,
//! EventReservation, ParcelDelivery and Order. That is read first. Without
//! it, the plain text is read with the patterns of one table (`RULES`) for
//! the Indian railways, airlines, shops and couriers he is likely to hear
//! from.
//!
//! Everything pulled out is data. Each item keeps the mail it came from and
//! its sender, links in the mail are kept as text and never opened, and the
//! sender's domain is checked against the table, so a mail that only says
//! it is from an airline is marked as such and never trusted as the airline.

#![deny(unsafe_code)]

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;
use stick_core::tz;

/// What a booking or order is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Flight,
    Train,
    Bus,
    Hotel,
    Event,
    Parcel,
}

impl Kind {
    pub fn is_trip(self) -> bool {
        !matches!(self, Kind::Parcel)
    }

    pub fn word(self) -> &'static str {
        match self {
            Kind::Flight => "flight",
            Kind::Train => "train",
            Kind::Bus => "bus",
            Kind::Hotel => "hotel",
            Kind::Event => "event",
            Kind::Parcel => "parcel",
        }
    }
}

/// Where in the mail an item was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    JsonLd,
    Microdata,
    Text,
}

/// What stands in front of a status page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Plain HTML: it can be read through the guarded fetch.
    Plain,
    /// Built by scripts: a real browser is needed to read it.
    Script,
    /// Only after he signs in.
    Login,
    /// Behind a CAPTCHA.
    Captcha,
}

/// How far the sender can be believed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The sender's domain is one in the table.
    Verified,
    /// The mail names a company in the table, but its sender's domain is
    /// not that company's (nor any in the table): a lookalike.
    Lookalike,
    /// Neither the sender nor anything it names is in the table.
    Unknown,
}

/// One mail, as any source reads it.
#[derive(Debug, Clone, Default)]
pub struct Mail {
    pub id: String,
    /// Where it was read: "Gmail", "his mailbox", "Outlook".
    pub source: String,
    pub from: String,
    pub subject: String,
    /// When it arrived, Unix seconds (0 when unknown).
    pub date: f64,
    pub html: String,
    pub text: String,
}

/// One trip or parcel.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub kind: Kind,
    pub found: Found,
    pub mail_id: String,
    pub source: String,
    /// The sender's bare address.
    pub sender: String,
    pub trust: Trust,
    /// Airline, railway, bus company, hotel, venue or shop.
    pub provider: String,
    /// Flight, train or bus number.
    pub number: String,
    /// Train name, hotel name, event name or what was shipped.
    pub name: String,
    /// PNR, booking reference or order number.
    pub reference: String,
    pub from: String,
    pub from_code: String,
    pub to: String,
    pub to_code: String,
    /// Departure, check-in, start, or the expected delivery.
    pub start: Option<f64>,
    /// Arrival, check-out or end.
    pub end: Option<f64>,
    /// The zone of the place it starts from, when known.
    pub start_zone: String,
    pub end_zone: String,
    /// Only a day was given, no time.
    pub date_only: bool,
    pub seat: String,
    pub class: String,
    pub address: String,
    pub tracking: String,
    /// The tracking link as the mail gave it. Kept as text, never opened.
    pub tracking_url: String,
    pub carrier: String,
    pub status: String,
    /// When web check-in opens, in hours before departure, if the mail says.
    pub checkin_hours: Option<u32>,
    pub mail_date: f64,
}

impl Item {
    fn new(kind: Kind, found: Found, mail: &Mail) -> Self {
        Self {
            kind,
            found,
            mail_id: mail.id.clone(),
            source: mail.source.clone(),
            sender: bare_address(&mail.from),
            trust: Trust::Unknown,
            provider: String::new(),
            number: String::new(),
            name: String::new(),
            reference: String::new(),
            from: String::new(),
            from_code: String::new(),
            to: String::new(),
            to_code: String::new(),
            start: None,
            end: None,
            start_zone: String::new(),
            end_zone: String::new(),
            date_only: false,
            seat: String::new(),
            class: String::new(),
            address: String::new(),
            tracking: String::new(),
            tracking_url: String::new(),
            carrier: String::new(),
            status: String::new(),
            checkin_hours: None,
            mail_date: mail.date,
        }
    }

    /// What identifies it across mails: the same booking or parcel told
    /// twice (booked, then shipped) is one.
    pub fn key(&self) -> String {
        let id = if !self.tracking.is_empty() {
            self.tracking.clone()
        } else if !self.reference.is_empty() {
            self.reference.clone()
        } else {
            format!("{}|{}|{:?}", self.number, self.name, self.start.map(|s| s as i64))
        };
        let family = if self.kind == Kind::Parcel { "parcel" } else { "trip" };
        format!("{family}:{}:{}", id.to_ascii_uppercase(), if self.kind == Kind::Parcel { "" } else { &self.number })
    }

    /// Delivered, cancelled or returned: not open any more.
    pub fn is_closed(&self) -> bool {
        let s = self.status.to_ascii_lowercase();
        ["delivered", "cancel", "returned", "refunded"].iter().any(|w| s.contains(w))
            && !s.contains("out for delivery")
            && !s.contains("undelivered")
    }
}

/// One row of the table: a company whose mails are read, the domains it
/// sends from, how its plain-text mails are read, and where its status page
/// is.
#[derive(Debug)]
pub struct Rule {
    pub name: &'static str,
    pub kind: Kind,
    pub domains: &'static [&'static str],
    /// Lower-case words that name it in a mail.
    pub cues: &'static [&'static str],
    /// Its booking or order number in its plain-text mails (group 1).
    pub reference: &'static str,
    /// Its flight number (groups 1 and 2) in its plain-text mails.
    pub number: &'static str,
    /// Its tracking number (group 1) in its plain-text mails.
    pub tracking: &'static str,
    /// Where status is shown; `{n}` is the flight, PNR or tracking number.
    pub status_url: &'static str,
    pub gate: Gate,
    /// Hours before departure web check-in opens (0: not a flight).
    pub checkin_hours: u32,
}

/// The one table of senders, their patterns and their status pages.
pub const RULES: &[Rule] = &[
    Rule {
        name: "IRCTC",
        kind: Kind::Train,
        domains: &["irctc.co.in"],
        cues: &["irctc", "indian railways", "indian railway"],
        reference: r"(?i)\bPNR\s*(?:No\.?|Number)?\s*[:\-]?\s*(\d{10})\b",
        number: "",
        tracking: "",
        status_url: "https://www.indianrail.gov.in/enquiry/PNR/PnrEnquiry.html?locale=en",
        gate: Gate::Captcha,
        checkin_hours: 0,
    },
    Rule {
        name: "IndiGo",
        kind: Kind::Flight,
        domains: &["goindigo.in", "customer.goindigo.in"],
        cues: &["indigo"],
        reference: r"(?i)\b(?:PNR|Booking\s+Reference)\s*(?:No\.?)?\s*[:\-]?\s*([A-Z0-9]{6})\b",
        number: r"\b(6E)\s*-?\s*(\d{1,4})\b",
        tracking: "",
        status_url: "https://www.goindigo.in/check-flight-status.html",
        gate: Gate::Script,
        checkin_hours: 48,
    },
    Rule {
        name: "Air India",
        kind: Kind::Flight,
        domains: &["airindia.com", "airindia.in"],
        cues: &["air india"],
        reference: r"(?i)\b(?:PNR|Booking\s+Reference)\s*(?:No\.?)?\s*[:\-]?\s*([A-Z0-9]{6})\b",
        number: r"\b(AI)\s*-?\s*(\d{1,4})\b",
        tracking: "",
        status_url: "https://www.airindia.com/in/en/manage/flight-status.html",
        gate: Gate::Script,
        checkin_hours: 48,
    },
    Rule {
        name: "Akasa Air",
        kind: Kind::Flight,
        domains: &["akasaair.com"],
        cues: &["akasa"],
        reference: r"(?i)\b(?:PNR|Booking\s+Reference)\s*(?:No\.?)?\s*[:\-]?\s*([A-Z0-9]{6})\b",
        number: r"\b(QP)\s*-?\s*(\d{1,4})\b",
        tracking: "",
        status_url: "https://www.akasaair.com/flight-status",
        gate: Gate::Script,
        checkin_hours: 48,
    },
    Rule {
        name: "Emirates",
        kind: Kind::Flight,
        domains: &["emirates.com"],
        cues: &["emirates"],
        reference: r"(?i)\b(?:Booking\s+Reference|PNR)\s*[:\-]?\s*([A-Z0-9]{6})\b",
        number: r"\b(EK)\s*-?\s*(\d{1,4})\b",
        tracking: "",
        status_url: "https://www.emirates.com/in/english/manage-booking/flight-status/",
        gate: Gate::Script,
        checkin_hours: 48,
    },
    Rule {
        name: "Amazon",
        kind: Kind::Parcel,
        domains: &["amazon.in"],
        cues: &["amazon"],
        reference: r"(?i)\bOrder\s*(?:#|No\.?|Number|ID)?\s*[:\-]?\s*(\d{3}-\d{7}-\d{7})\b",
        number: "",
        tracking: r"(?i)\bTracking\s*(?:ID|No\.?|Number)\s*[:\-]?\s*([A-Z0-9]{8,20})\b",
        status_url: "https://www.amazon.in/gp/your-account/order-history",
        gate: Gate::Login,
        checkin_hours: 0,
    },
    Rule {
        name: "Flipkart",
        kind: Kind::Parcel,
        domains: &["flipkart.com", "nct.flipkart.com"],
        cues: &["flipkart"],
        reference: r"(?i)\bOrder\s*(?:ID|No\.?|Number)?\s*[:\-#]?\s*(OD\d{12,20})\b",
        number: "",
        tracking: r"(?i)\bTracking\s*(?:ID|No\.?|Number)\s*[:\-]?\s*([A-Z0-9]{8,20})\b",
        status_url: "https://www.flipkart.com/account/orders",
        gate: Gate::Login,
        checkin_hours: 0,
    },
    Rule {
        name: "Myntra",
        kind: Kind::Parcel,
        domains: &["myntra.com"],
        cues: &["myntra"],
        reference: r"(?i)\bOrder\s*(?:ID|No\.?|Number)\s*[:\-#]?\s*(\d{4,8}-\d{4,8}-\d{4,8}|\d{10,20})\b",
        number: "",
        tracking: r"(?i)\bTracking\s*(?:ID|No\.?|Number)\s*[:\-]?\s*([A-Z0-9]{8,20})\b",
        status_url: "https://www.myntra.com/my/orders",
        gate: Gate::Login,
        checkin_hours: 0,
    },
    Rule {
        name: "Delhivery",
        kind: Kind::Parcel,
        domains: &["delhivery.com"],
        cues: &["delhivery"],
        reference: "",
        number: "",
        tracking: r"(?i)\b(?:AWB|Waybill|Tracking)\s*(?:No\.?|Number|ID)?\s*[:\-]?\s*(\d{10,14})\b",
        status_url: "https://www.delhivery.com/track-v2/package/{n}",
        gate: Gate::Script,
        checkin_hours: 0,
    },
    Rule {
        name: "Blue Dart",
        kind: Kind::Parcel,
        domains: &["bluedart.com"],
        cues: &["blue dart", "bluedart"],
        reference: "",
        number: "",
        tracking: r"(?i)\b(?:AWB|Waybill|Tracking)\s*(?:No\.?|Number|ID)?\s*[:\-]?\s*(\d{8,11})\b",
        status_url: "https://www.bluedart.com/web/guest/trackdartresultthirdparty?trackFor=0&trackNo={n}",
        gate: Gate::Plain,
        checkin_hours: 0,
    },
    Rule {
        name: "Ekart",
        kind: Kind::Parcel,
        domains: &["ekartlogistics.com", "ekartlogistics.in"],
        cues: &["ekart"],
        reference: "",
        number: "",
        tracking: r"(?i)\b(?:Tracking|Shipment)\s*(?:ID|No\.?|Number)\s*[:\-]?\s*([A-Z]{2,6}\d{8,14})\b",
        status_url: "https://ekartlogistics.com/shipmenttrack/{n}",
        gate: Gate::Script,
        checkin_hours: 0,
    },
    Rule {
        name: "India Post",
        kind: Kind::Parcel,
        domains: &["indiapost.gov.in"],
        cues: &["india post", "speed post"],
        reference: "",
        number: "",
        tracking: r"\b([A-Z]{2}\d{9}IN)\b",
        status_url: "https://www.indiapost.gov.in/_layouts/15/dop.portal.tracking/trackconsignment.aspx",
        gate: Gate::Captcha,
        checkin_hours: 0,
    },
    // Agents that send bookings for others: trusted as senders, read from
    // their markup only.
    Rule {
        name: "MakeMyTrip",
        kind: Kind::Flight,
        domains: &["makemytrip.com"],
        cues: &["makemytrip"],
        reference: "",
        number: "",
        tracking: "",
        status_url: "",
        gate: Gate::Login,
        checkin_hours: 0,
    },
    Rule {
        name: "Booking.com",
        kind: Kind::Hotel,
        domains: &["booking.com"],
        cues: &["booking.com"],
        reference: "",
        number: "",
        tracking: "",
        status_url: "",
        gate: Gate::Login,
        checkin_hours: 0,
    },
    Rule {
        name: "redBus",
        kind: Kind::Bus,
        domains: &["redbus.in"],
        cues: &["redbus"],
        reference: "",
        number: "",
        tracking: "",
        status_url: "",
        gate: Gate::Login,
        checkin_hours: 0,
    },
    Rule {
        name: "BookMyShow",
        kind: Kind::Event,
        domains: &["bookmyshow.com"],
        cues: &["bookmyshow"],
        reference: "",
        number: "",
        tracking: "",
        status_url: "",
        gate: Gate::Login,
        checkin_hours: 0,
    },
];

/// Words in a sender or subject that make a mail worth reading for this.
pub const MAIL_CUES: &[&str] = &[
    "booking",
    "booked",
    "e-ticket",
    "eticket",
    "ticket",
    "itinerary",
    "pnr",
    "boarding",
    "reservation",
    "check-in",
    "order",
    "shipped",
    "dispatched",
    "out for delivery",
    "delivery",
    "delivered",
    "shipment",
    "tracking",
    "awb",
];

// ---------------------------------------------------------------- senders

/// The bare address out of a From line ("IndiGo <a@b.in>" -> "a@b.in").
pub fn bare_address(from: &str) -> String {
    let f = from.trim();
    let inner = match (f.rfind('<'), f.rfind('>')) {
        (Some(a), Some(b)) if b > a => &f[a + 1..b],
        _ => f,
    };
    inner.trim().trim_matches('"').to_ascii_lowercase()
}

/// The domain of a sender, lower case, without a trailing dot.
pub fn sender_domain(from: &str) -> String {
    let addr = bare_address(from);
    addr.rsplit_once('@').map(|(_, d)| d.trim().trim_end_matches('.').to_string()).unwrap_or_default()
}

/// `domain` is `base` or a subdomain of it ("mail.goindigo.in" under
/// "goindigo.in"; never "goindigo.in.example.com" or "xgoindigo.in").
pub fn domain_is(domain: &str, base: &str) -> bool {
    let d = domain.to_ascii_lowercase();
    d == base || d.ends_with(&format!(".{base}"))
}

/// The row whose domains the sender's domain falls under.
pub fn rule_for_sender(from: &str) -> Option<&'static Rule> {
    let d = sender_domain(from);
    if d.is_empty() {
        return None;
    }
    RULES.iter().find(|r| r.domains.iter().any(|b| domain_is(&d, b)))
}

/// The row a company name (or a sentence) names.
pub fn rule_named(text: &str) -> Option<&'static Rule> {
    let low = text.to_ascii_lowercase();
    RULES.iter().find(|r| r.cues.iter().any(|c| contains_word(&low, c)))
}

fn contains_word(hay: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        let at = from + i;
        let before = hay[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let after = hay[at + needle.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric());
        if before && after {
            return true;
        }
        from = at + needle.len();
    }
    false
}

/// How far a mail's sender can be believed about the companies it names.
pub fn trust_of(from: &str, named: &[&str]) -> Trust {
    if rule_for_sender(from).is_some() {
        return Trust::Verified;
    }
    let display = from.split('<').next().unwrap_or("");
    let names_one = named.iter().any(|n| rule_named(n).is_some()) || rule_named(display).is_some();
    if names_one {
        Trust::Lookalike
    } else {
        Trust::Unknown
    }
}

/// Whether a mail is worth reading for trips and parcels, by its sender and
/// subject alone.
pub fn looks_relevant(from: &str, subject: &str) -> bool {
    if rule_for_sender(from).is_some() {
        return true;
    }
    let low = format!("{from} {subject}").to_ascii_lowercase();
    MAIL_CUES.iter().any(|c| low.contains(c))
}

// ---------------------------------------------------------------- zones

/// The zone of an airport by its IATA code, for the ones he is likely to
/// fly through.
pub fn airport_zone(code: &str) -> Option<&'static str> {
    const ZONES: &[(&[&str], &str)] = &[
        (
            &[
                "DEL", "BOM", "BLR", "MAA", "HYD", "CCU", "COK", "GOI", "GOX", "PNQ", "AMD", "JAI", "LKO", "IXC",
                "TRV", "GAU", "PAT", "BBI", "NAG", "IXB", "SXR", "IXJ", "VNS", "IDR", "CJB", "IXE", "IXM", "VTZ",
                "ATQ", "RPR", "BHO", "UDR", "DED", "IXR", "IXZ", "TRZ", "CCJ", "STV", "BDQ", "RAJ",
            ],
            "Asia/Kolkata",
        ),
        (&["DXB", "DWC", "AUH", "SHJ"], "Asia/Dubai"),
        (&["DOH"], "Asia/Qatar"),
        (&["MCT"], "Asia/Muscat"),
        (&["BAH"], "Asia/Bahrain"),
        (&["KWI"], "Asia/Kuwait"),
        (&["RUH", "JED", "DMM"], "Asia/Riyadh"),
        (&["SIN"], "Asia/Singapore"),
        (&["KUL"], "Asia/Kuala_Lumpur"),
        (&["BKK", "DMK", "HKT"], "Asia/Bangkok"),
        (&["HKG"], "Asia/Hong_Kong"),
        (&["NRT", "HND", "KIX"], "Asia/Tokyo"),
        (&["ICN"], "Asia/Seoul"),
        (&["CMB"], "Asia/Colombo"),
        (&["KTM"], "Asia/Kathmandu"),
        (&["DAC"], "Asia/Dhaka"),
        (&["MLE"], "Indian/Maldives"),
        (&["LHR", "LGW", "MAN"], "Europe/London"),
        (&["CDG"], "Europe/Paris"),
        (&["FRA", "MUC"], "Europe/Berlin"),
        (&["AMS"], "Europe/Amsterdam"),
        (&["IST"], "Europe/Istanbul"),
        (&["ZRH"], "Europe/Zurich"),
        (&["JFK", "EWR", "BOS", "IAD"], "America/New_York"),
        (&["ORD"], "America/Chicago"),
        (&["SFO", "LAX", "SEA"], "America/Los_Angeles"),
        (&["YYZ"], "America/Toronto"),
        (&["SYD"], "Australia/Sydney"),
        (&["MEL"], "Australia/Melbourne"),
    ];
    let c = code.trim().to_ascii_uppercase();
    ZONES.iter().find(|(codes, _)| codes.contains(&c.as_str())).map(|(_, z)| *z)
}

// ---------------------------------------------------------------- times

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

fn month_of(word: &str) -> Option<u32> {
    let w = word.trim().to_ascii_lowercase();
    if w.len() < 3 {
        return None;
    }
    MONTHS.iter().position(|m| w.starts_with(m)).map(|i| i as u32 + 1)
}

/// An ISO 8601 time: with an offset it is exact; without one, it is a wall
/// time in `zone`. A bare date is that day's start in `zone`, said as
/// date-only.
pub fn parse_iso(raw: &str, zone: &str) -> Option<(f64, bool)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2}))?(?:\.\d+)?\s*(Z|z|[+-]\d{2}:?\d{2})?)?$",
        )
        .unwrap()
    });
    let c = re.captures(raw.trim())?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<u32>().ok());
    let (y, mo, d) = (n(1)? as i64, n(2)?, n(3)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let Some(h) = n(4) else {
        let z = tz::resolve_zone(zone).ok()?;
        return Some((z.to_unix(y, mo, d, 0, 0, 0), true));
    };
    let (mi, s) = (n(5).unwrap_or(0), n(6).unwrap_or(0));
    if h > 23 || mi > 59 {
        return None;
    }
    match c.get(7).map(|m| m.as_str()) {
        Some(off) => {
            let secs = if off.eq_ignore_ascii_case("z") {
                0
            } else {
                let sign = if off.starts_with('-') { -1 } else { 1 };
                let digits: String = off.chars().filter(char::is_ascii_digit).collect();
                let oh: i64 = digits.get(0..2)?.parse().ok()?;
                let om: i64 = digits.get(2..4)?.parse().ok()?;
                sign * (oh * 3600 + om * 60)
            };
            let utc = tz::Zone::utc().to_unix(y, mo, d, h, mi, s);
            Some((utc - secs as f64, false))
        }
        None => {
            let z = tz::resolve_zone(zone).ok()?;
            Some((z.to_unix(y, mo, d, h, mi, s), false))
        }
    }
}

/// A day and maybe a time as mails write them: "20-Jan-2027 17:00",
/// "Thu, 7 January", "20 Jan 2027, 5:30 PM", "20/01/2027" (day first),
/// "2027-01-20 09:15". A day without a year is the next one on or after
/// the mail's own date. The wall time is read in `zone`.
pub fn parse_loose(raw: &str, mail_date: f64, zone: &str) -> Option<(f64, bool)> {
    let s = raw.trim();
    if let Some(found) = parse_iso(s, zone) {
        return Some(found);
    }
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static NAMED_US: OnceLock<Regex> = OnceLock::new();
    static NUM: OnceLock<Regex> = OnceLock::new();
    static ISO_IN: OnceLock<Regex> = OnceLock::new();
    static TIME: OnceLock<Regex> = OnceLock::new();
    let named = NAMED.get_or_init(|| {
        Regex::new(r"(?i)\b(\d{1,2})(?:st|nd|rd|th)?[\s\-/.,]+([A-Za-z]{3,9})\.?(?:[\s\-/.,]+(\d{4}|\d{2}))?\b")
            .unwrap()
    });
    let named_us = NAMED_US.get_or_init(|| {
        Regex::new(r"(?i)\b([A-Za-z]{3,9})\.?\s+(\d{1,2})(?:st|nd|rd|th)?(?:,?\s+(\d{4}))?\b").unwrap()
    });
    let num = NUM.get_or_init(|| Regex::new(r"\b(\d{1,2})[/\-.](\d{1,2})[/\-.](\d{4})\b").unwrap());
    let iso_in = ISO_IN.get_or_init(|| Regex::new(r"\b(\d{4})-(\d{2})-(\d{2})\b").unwrap());
    let time =
        TIME.get_or_init(|| Regex::new(r"(?i)\b(\d{1,2})[:.](\d{2})(?::\d{2})?\s*(am|pm|a\.m\.|p\.m\.)?").unwrap());
    let mut day: Option<(Option<i64>, u32, u32, usize)> = None; // (year, month, day, end of match)
    if let Some(c) = iso_in.captures(s) {
        let m = c.get(0).unwrap();
        day = Some((c[1].parse().ok(), c[2].parse().ok()?, c[3].parse().ok()?, m.end()));
    }
    if day.is_none() {
        for c in named.captures_iter(s) {
            if let Some(mo) = month_of(&c[2]) {
                let y =
                    c.get(3).and_then(|y| y.as_str().parse::<i64>().ok()).map(|y| if y < 100 { 2000 + y } else { y });
                day = Some((y, mo, c[1].parse().ok()?, c.get(0).unwrap().end()));
                break;
            }
        }
    }
    if day.is_none() {
        for c in named_us.captures_iter(s) {
            if let Some(mo) = month_of(&c[1]) {
                let y = c.get(3).and_then(|y| y.as_str().parse::<i64>().ok());
                day = Some((y, mo, c[2].parse().ok()?, c.get(0).unwrap().end()));
                break;
            }
        }
    }
    if day.is_none() {
        if let Some(c) = num.captures(s) {
            day = Some((c[3].parse().ok(), c[2].parse().ok()?, c[1].parse().ok()?, c.get(0).unwrap().end()));
        }
    }
    let (year, mo, d, end) = day?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let z = tz::resolve_zone(zone).ok()?;
    let year = match year {
        Some(y) => y,
        None => {
            let base = if mail_date > 0.0 { mail_date } else { 0.0 };
            let ldt = z.local_datetime(base);
            let this_year = z.to_unix(ldt.year, mo, d, 23, 59, 0);
            if this_year + 1.0 >= base {
                ldt.year
            } else {
                ldt.year + 1
            }
        }
    };
    // The time after the day if there is one, else anywhere in the text.
    let rest = &s[end..];
    let t = time.captures(rest).or_else(|| time.captures(s));
    match t {
        Some(c) => {
            let mut h: u32 = c[1].parse().ok()?;
            let mi: u32 = c[2].parse().ok()?;
            if let Some(ap) = c.get(3) {
                let pm = ap.as_str().to_ascii_lowercase().starts_with('p');
                if h == 12 {
                    h = 0;
                }
                if pm {
                    h += 12;
                }
            }
            if h > 23 || mi > 59 {
                return None;
            }
            Some((z.to_unix(year, mo, d, h, mi, 0), false))
        }
        None => Some((z.to_unix(year, mo, d, 0, 0, 0), true)),
    }
}

// ---------------------------------------------------------------- reading a raw mail

/// A raw RFC 5322 mail as a `Mail`, with its HTML kept whole (where the
/// markup is) and its plain text beside it.
pub fn mail_from_raw(id: &str, source: &str, raw: &str) -> Mail {
    let (headers, _) = split_head(raw);
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default();
    let mut html = String::new();
    let mut text = String::new();
    walk_mime(raw, 0, &mut html, &mut text);
    if text.trim().is_empty() && !html.is_empty() {
        text = crate::google::gmail::html_to_text(&html);
    }
    Mail {
        id: id.to_string(),
        source: source.to_string(),
        from: crate::imap::decode_rfc2047(&get("from")),
        subject: crate::imap::decode_rfc2047(&get("subject")),
        date: parse_mail_date(&get("date")),
        html,
        text,
    }
}

/// A Date header as Unix seconds, 0 when it can't be read.
pub fn parse_mail_date(raw: &str) -> f64 {
    let s = raw.trim();
    let s = s.split(" (").next().unwrap_or(s);
    chrono::DateTime::parse_from_rfc2822(s).map(|d| d.timestamp() as f64).unwrap_or(0.0)
}

fn split_head(part: &str) -> (Vec<(String, String)>, &str) {
    let (head, body) = part.split_once("\r\n\r\n").or_else(|| part.split_once("\n\n")).unwrap_or((part, ""));
    let mut out: Vec<(String, String)> = Vec::new();
    for line in head.lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            let last = out.last_mut().unwrap();
            last.1.push(' ');
            last.1.push_str(line.trim());
        } else if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    (out, body)
}

fn walk_mime(part: &str, depth: usize, html: &mut String, text: &mut String) {
    if depth > 6 {
        return;
    }
    let (headers, body) = split_head(part);
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default();
    let ct = get("content-type");
    let ct_low = ct.to_ascii_lowercase();
    static BOUNDARY: OnceLock<Regex> = OnceLock::new();
    let b = BOUNDARY.get_or_init(|| Regex::new(r#"(?i)boundary\s*=\s*"?([^";\r\n]+)"?"#).unwrap());
    if ct_low.starts_with("multipart/") {
        if let Some(c) = b.captures(&ct) {
            let delim = format!("--{}", c[1].trim());
            for sub in body.split(&delim).skip(1) {
                if sub.starts_with("--") {
                    break;
                }
                walk_mime(sub.trim_start_matches(['\r', '\n']), depth + 1, html, text);
            }
        }
        return;
    }
    let disposition = get("content-disposition").to_ascii_lowercase();
    if disposition.starts_with("attachment") {
        return;
    }
    let cte = get("content-transfer-encoding").to_ascii_lowercase();
    let bytes = match cte.trim() {
        "base64" => crate::base64::decode(body).unwrap_or_else(|_| body.as_bytes().to_vec()),
        "quoted-printable" => crate::imap::decode_quoted_printable(body),
        _ => body.as_bytes().to_vec(),
    };
    let decoded = String::from_utf8_lossy(&bytes).into_owned();
    if ct_low.contains("text/html") {
        if !html.is_empty() {
            html.push('\n');
        }
        html.push_str(&decoded);
    } else if ct_low.is_empty() || ct_low.contains("text/plain") {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(decoded.trim());
    }
}

// ---------------------------------------------------------------- markup

/// Every JSON-LD block in an HTML body, parsed.
pub fn json_ld_blocks(html: &str) -> Vec<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?is)<script\b[^>]*type\s*=\s*["']?application/ld\+json["']?[^>]*>(.*?)</script\s*>"#).unwrap()
    });
    let mut out = Vec::new();
    for c in re.captures_iter(html) {
        let raw = c[1].trim().trim_start_matches("<!--").trim_end_matches("-->").trim();
        let parsed = serde_json::from_str::<Value>(raw)
            .or_else(|_| serde_json::from_str::<Value>(&stick_web::webread::unescape_html(raw)));
        if let Ok(v) = parsed {
            out.push(v);
        }
    }
    out
}

/// schema.org microdata in an HTML body, as JSON-LD-shaped values
/// (`@type` plus one key per itemprop).
pub fn microdata(html: &str) -> Vec<Value> {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let tag =
        TAG.get_or_init(|| Regex::new(r#"(?s)<(/?)([a-zA-Z][a-zA-Z0-9]*)((?:[^>"']|"[^"]*"|'[^']*')*)>"#).unwrap());
    let attr_re = ATTR.get_or_init(|| {
        Regex::new(r#"(?s)([a-zA-Z_:][-a-zA-Z0-9_:.]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?"#).unwrap()
    });
    if !html.contains("itemscope") {
        return Vec::new();
    }
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
    ];
    struct Frame {
        tag: String,
        scope: Option<usize>,
        prop: Option<String>,
        capture: Option<String>,
    }
    // scopes: (object, parent scope, prop under the parent)
    type Scope = (Map<String, Value>, Option<usize>, Option<String>);
    let mut scopes: Vec<Scope> = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut tops: Vec<usize> = Vec::new();
    let current_scope = |stack: &Vec<Frame>| stack.iter().rev().find_map(|f| f.scope);
    fn put(obj: &mut Map<String, Value>, key: &str, val: Value) {
        match obj.get_mut(key) {
            None => {
                obj.insert(key.to_string(), val);
            }
            Some(Value::Array(a)) => a.push(val),
            Some(old) => {
                let prev = old.take();
                *old = Value::Array(vec![prev, val]);
            }
        }
    }
    let mut last = 0;
    let mut closed_scopes: Vec<usize> = Vec::new();
    for m in tag.captures_iter(html) {
        let whole = m.get(0).unwrap();
        let between = &html[last..whole.start()];
        last = whole.end();
        if !between.is_empty() {
            let t = stick_web::webread::unescape_html(between);
            for f in stack.iter_mut() {
                if let Some(c) = f.capture.as_mut() {
                    c.push_str(&t);
                }
            }
        }
        let closing = !m[1].is_empty();
        let name = m[2].to_ascii_lowercase();
        if name == "script" || name == "style" {
            continue;
        }
        if closing {
            let Some(pos) = stack.iter().rposition(|f| f.tag == name) else { continue };
            while stack.len() > pos {
                let f = stack.pop().unwrap();
                if let (Some(prop), Some(text)) = (&f.prop, &f.capture) {
                    if f.scope.is_none() {
                        if let Some(s) = current_scope(&stack) {
                            let v = text.split_whitespace().collect::<Vec<_>>().join(" ");
                            for p in prop.split_whitespace() {
                                put(&mut scopes[s].0, p, Value::String(v.clone()));
                            }
                        }
                    }
                }
                if let Some(s) = f.scope {
                    closed_scopes.push(s);
                }
            }
            continue;
        }
        let attrs_raw = &m[3];
        let mut attrs: Vec<(String, String)> = Vec::new();
        for a in attr_re.captures_iter(attrs_raw) {
            let v = a.get(2).or(a.get(3)).or(a.get(4)).map(|x| x.as_str()).unwrap_or("");
            attrs.push((a[1].to_ascii_lowercase(), stick_web::webread::unescape_html(v)));
        }
        let get = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let is_scope = attrs.iter().any(|(n, _)| n == "itemscope");
        let prop = get("itemprop").filter(|p| !p.trim().is_empty());
        let self_closing = VOID.contains(&name.as_str()) || attrs_raw.trim_end().ends_with('/');
        let parent = current_scope(&stack);
        let mut frame = Frame { tag: name.clone(), scope: None, prop: prop.clone(), capture: None };
        if is_scope {
            let mut obj = Map::new();
            if let Some(t) = get("itemtype") {
                let ty = t.split_whitespace().next().unwrap_or("").to_string();
                obj.insert("@type".into(), Value::String(ty));
            }
            scopes.push((obj, parent, prop.clone()));
            let idx = scopes.len() - 1;
            if parent.is_none() || prop.is_none() {
                tops.push(idx);
            }
            frame.scope = Some(idx);
            if self_closing {
                closed_scopes.push(idx);
            }
        } else if let (Some(p), Some(s)) = (&prop, parent) {
            let direct = get("content").or_else(|| get("datetime")).or_else(|| {
                if matches!(name.as_str(), "a" | "link" | "area") {
                    get("href")
                } else if matches!(name.as_str(), "img" | "source" | "embed" | "iframe") {
                    get("src")
                } else if name == "meta" {
                    Some(String::new())
                } else {
                    None
                }
            });
            match direct {
                Some(v) => {
                    for one in p.split_whitespace() {
                        put(&mut scopes[s].0, one, Value::String(v.trim().to_string()));
                    }
                    frame.prop = None;
                }
                None => frame.capture = Some(String::new()),
            }
        }
        if !self_closing {
            stack.push(frame);
        }
    }
    // Nested scopes go into their parents, innermost first.
    let mut order: Vec<usize> = (0..scopes.len()).collect();
    order.sort_by(|a, b| b.cmp(a));
    let mut built: Vec<Option<Map<String, Value>>> = scopes.iter().map(|(o, _, _)| Some(o.clone())).collect();
    for i in order {
        let (_, parent, prop) = &scopes[i];
        if let (Some(p), Some(prop)) = (parent, prop) {
            if let Some(obj) = built[i].take() {
                if let Some(Some(parent_obj)) = built.get_mut(*p) {
                    for one in prop.split_whitespace() {
                        put(parent_obj, one, Value::Object(obj.clone()));
                    }
                }
                if tops.contains(&i) {
                    built[i] = Some(obj);
                }
            }
        }
    }
    let _ = closed_scopes;
    tops.into_iter().filter_map(|i| built[i].take().map(Value::Object)).collect()
}

fn type_of(v: &Value) -> Vec<String> {
    let short = |s: &str| s.rsplit(['/', '#', ':']).next().unwrap_or(s).to_string();
    match v.get("@type") {
        Some(Value::String(s)) => vec![short(s)],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(short).collect(),
        _ => Vec::new(),
    }
}

fn first(v: &Value) -> &Value {
    match v {
        Value::Array(a) => a.first().unwrap_or(&Value::Null),
        other => other,
    }
}

fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    let mut cur = first(v);
    for k in path {
        cur = first(cur.get(*k).unwrap_or(&Value::Null));
    }
    cur
}

fn text_of(v: &Value) -> String {
    match first(v) {
        Value::String(s) => s.split_whitespace().collect::<Vec<_>>().join(" "),
        Value::Number(n) => n.to_string(),
        Value::Object(o) => {
            o.get("name").or_else(|| o.get("iataCode")).or_else(|| o.get("@id")).map(text_of).unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn s_at(v: &Value, path: &[&str]) -> String {
    text_of(at(v, path))
}

fn address_of(v: &Value) -> String {
    match first(v) {
        Value::String(s) => s.trim().to_string(),
        Value::Object(_) => {
            let parts: Vec<String> = ["streetAddress", "addressLocality", "addressRegion", "postalCode"]
                .iter()
                .map(|k| s_at(v, &[k]))
                .filter(|s| !s.is_empty())
                .collect();
            parts.join(", ")
        }
        _ => String::new(),
    }
}

fn status_word(raw: &str) -> String {
    let last = raw.rsplit(['/', '#']).next().unwrap_or(raw).trim();
    let last = last.strip_prefix("OrderStatus").unwrap_or(last);
    let last = last.strip_prefix("Order").unwrap_or(last);
    // "InTransit" -> "in transit"
    let mut out = String::new();
    for (i, ch) in last.chars().enumerate() {
        if ch.is_uppercase() && i > 0 && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out.trim().to_string()
}

struct Ctx<'a> {
    mail: &'a Mail,
    zone: &'a str,
    found: Found,
}

fn when(v: &Value, zone: &str) -> Option<(f64, bool)> {
    let s = text_of(v);
    if s.is_empty() {
        None
    } else {
        parse_iso(&s, zone)
    }
}

fn set_trust(item: &mut Item, mail: &Mail) {
    let named = [item.provider.as_str(), item.carrier.as_str()];
    item.trust = trust_of(&mail.from, &named);
}

fn from_reservation(res: &Value, ty: &str, c: &Ctx) -> Vec<Item> {
    let mut out = Vec::new();
    let targets: Vec<&Value> = match res.get("reservationFor") {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v) => vec![v],
        None => vec![&Value::Null],
    };
    let reference = s_at(res, &["reservationNumber"]);
    let status = res.get("reservationStatus").map(|s| status_word(&text_of(s))).unwrap_or_default();
    for rf in targets {
        let kind = match ty {
            "FlightReservation" => Kind::Flight,
            "TrainReservation" => Kind::Train,
            "BusReservation" => Kind::Bus,
            "LodgingReservation" => Kind::Hotel,
            _ => Kind::Event,
        };
        let mut it = Item::new(kind, c.found, c.mail);
        it.reference = reference.clone();
        it.status = status.clone();
        match kind {
            Kind::Flight => {
                let code = s_at(rf, &["airline", "iataCode"]);
                let num = s_at(rf, &["flightNumber"]);
                it.number = if !code.is_empty() && num.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
                    format!("{code} {num}")
                } else {
                    num
                };
                it.provider = s_at(rf, &["airline"]);
                if it.provider.len() <= 3 && it.provider == code {
                    it.provider = s_at(rf, &["airline", "name"]);
                }
                it.from_code = s_at(rf, &["departureAirport", "iataCode"]).to_ascii_uppercase();
                it.to_code = s_at(rf, &["arrivalAirport", "iataCode"]).to_ascii_uppercase();
                it.from = s_at(rf, &["departureAirport", "name"]);
                it.to = s_at(rf, &["arrivalAirport", "name"]);
                it.start_zone = airport_zone(&it.from_code).unwrap_or(c.zone).to_string();
                it.end_zone = airport_zone(&it.to_code).unwrap_or(c.zone).to_string();
                let seat = s_at(res, &["airplaneSeat"]);
                it.seat =
                    if seat.is_empty() { s_at(res, &["reservedTicket", "ticketedSeat", "seatNumber"]) } else { seat };
                it.class = s_at(res, &["airplaneSeatClass"]);
                if let (Some((dep, _)), Some((open, _))) = (
                    when(at(rf, &["departureTime"]), &it.start_zone),
                    when(at(rf, &["webCheckinTime"]), &it.start_zone),
                ) {
                    if dep > open {
                        it.checkin_hours = Some(((dep - open) / 3600.0).round() as u32);
                    }
                }
                let (s, e) =
                    (when(at(rf, &["departureTime"]), &it.start_zone), when(at(rf, &["arrivalTime"]), &it.end_zone));
                it.start = s.map(|x| x.0);
                it.date_only = s.is_some_and(|x| x.1);
                it.end = e.map(|x| x.0);
            }
            Kind::Train | Kind::Bus => {
                let (num, name, dep, arr, company) = if kind == Kind::Train {
                    ("trainNumber", "trainName", "departureStation", "arrivalStation", "provider")
                } else {
                    ("busNumber", "busName", "departureBusStop", "arrivalBusStop", "busCompany")
                };
                it.number = s_at(rf, &[num]);
                it.name = s_at(rf, &[name]);
                it.provider = s_at(rf, &[company]);
                if it.provider.is_empty() {
                    it.provider = s_at(rf, &["provider"]);
                }
                it.from = s_at(rf, &[dep]);
                it.to = s_at(rf, &[arr]);
                it.start_zone = c.zone.to_string();
                it.end_zone = c.zone.to_string();
                it.seat = s_at(res, &["reservedTicket", "ticketedSeat", "seatNumber"]);
                it.class = s_at(res, &["reservedTicket", "ticketedSeat", "seatingType"]);
                let s = when(at(rf, &["departureTime"]), c.zone);
                it.start = s.map(|x| x.0);
                it.date_only = s.is_some_and(|x| x.1);
                it.end = when(at(rf, &["arrivalTime"]), c.zone).map(|x| x.0);
            }
            Kind::Hotel => {
                it.name = s_at(rf, &["name"]);
                it.provider = it.name.clone();
                it.address = address_of(at(rf, &["address"]));
                it.start_zone = c.zone.to_string();
                it.end_zone = c.zone.to_string();
                let s = when(at(res, &["checkinTime"]), c.zone).or_else(|| when(at(res, &["checkinDate"]), c.zone));
                let e = when(at(res, &["checkoutTime"]), c.zone).or_else(|| when(at(res, &["checkoutDate"]), c.zone));
                it.start = s.map(|x| x.0);
                it.date_only = s.is_some_and(|x| x.1);
                it.end = e.map(|x| x.0);
            }
            _ => {
                it.name = s_at(rf, &["name"]);
                it.provider = s_at(rf, &["location", "name"]);
                it.address = address_of(at(rf, &["location", "address"]));
                it.start_zone = c.zone.to_string();
                it.end_zone = c.zone.to_string();
                let s = when(at(rf, &["startDate"]), c.zone);
                it.start = s.map(|x| x.0);
                it.date_only = s.is_some_and(|x| x.1);
                it.end = when(at(rf, &["endDate"]), c.zone).map(|x| x.0);
                if it.seat.is_empty() {
                    it.seat = s_at(res, &["reservedTicket", "ticketedSeat", "seatNumber"]);
                }
            }
        }
        set_trust(&mut it, c.mail);
        out.push(it);
    }
    out
}

fn from_parcel(p: &Value, order: Option<&Value>, c: &Ctx) -> Item {
    let mut it = Item::new(Kind::Parcel, c.found, c.mail);
    it.carrier = s_at(p, &["carrier"]);
    if it.carrier.is_empty() {
        it.carrier = s_at(p, &["provider"]);
    }
    it.tracking = s_at(p, &["trackingNumber"]);
    it.tracking_url = s_at(p, &["trackingUrl"]);
    it.status = p.get("deliveryStatus").map(|s| status_word(&text_of(s))).unwrap_or_default();
    it.start_zone = c.zone.to_string();
    let exp = when(at(p, &["expectedArrivalUntil"]), c.zone).or_else(|| when(at(p, &["expectedArrivalFrom"]), c.zone));
    it.start = exp.map(|x| x.0);
    it.date_only = exp.is_some_and(|x| x.1);
    it.name = s_at(p, &["itemShipped"]);
    let ord = order.unwrap_or_else(|| at(p, &["partOfOrder"]));
    it.reference = s_at(ord, &["orderNumber"]);
    it.provider = s_at(ord, &["merchant"]);
    if it.provider.is_empty() {
        it.provider = s_at(ord, &["seller"]);
    }
    if it.status.is_empty() {
        it.status = ord.get("orderStatus").map(|s| status_word(&text_of(s))).unwrap_or_default();
    }
    if it.name.is_empty() {
        it.name = s_at(ord, &["acceptedOffer", "itemOffered"]);
    }
    set_trust(&mut it, c.mail);
    it
}

fn interpret(v: &Value, c: &Ctx, out: &mut Vec<Item>, depth: usize) {
    if depth > 8 {
        return;
    }
    match v {
        Value::Array(a) => {
            for x in a {
                interpret(x, c, out, depth + 1);
            }
        }
        Value::Object(o) => {
            let types = type_of(v);
            let ty = types.iter().find(|t| {
                matches!(
                    t.as_str(),
                    "FlightReservation"
                        | "TrainReservation"
                        | "BusReservation"
                        | "LodgingReservation"
                        | "EventReservation"
                        | "ParcelDelivery"
                        | "Order"
                )
            });
            match ty.map(String::as_str) {
                Some("ParcelDelivery") => out.push(from_parcel(v, None, c)),
                Some("Order") => {
                    let deliveries: Vec<&Value> = match o.get("orderDelivery") {
                        Some(Value::Array(a)) => a.iter().collect(),
                        Some(d) => vec![d],
                        None => Vec::new(),
                    };
                    if deliveries.is_empty() {
                        out.push(from_parcel(&Value::Null, Some(v), c));
                    } else {
                        for d in deliveries {
                            out.push(from_parcel(d, Some(v), c));
                        }
                    }
                }
                Some(t) => out.extend(from_reservation(v, t, c)),
                None => {
                    for (k, x) in o {
                        if k == "@graph" || x.is_object() || x.is_array() {
                            interpret(x, c, out, depth + 1);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- plain text

fn re_cached(pat: &'static str) -> Option<&'static Regex> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static CACHE: OnceLock<Mutex<HashMap<&'static str, &'static Regex>>> = OnceLock::new();
    if pat.is_empty() {
        return None;
    }
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = g.get(pat) {
        return Some(r);
    }
    let r: &'static Regex = Box::leak(Box::new(Regex::new(pat).ok()?));
    g.insert(pat, r);
    Some(r)
}

fn cap1(pat: &'static str, text: &str) -> String {
    re_cached(pat)
        .and_then(|r| r.captures(text))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_string())
        .unwrap_or_default()
}

fn labelled(text: &str, labels: &'static str) -> String {
    // "Label : value" up to the end of the line or two spaces
    let pat: &'static str = labels;
    cap1(pat, text)
}

fn parcel_status(text: &str) -> String {
    let low = text.to_ascii_lowercase();
    for (cue, word) in [
        ("out for delivery", "out for delivery"),
        ("has been delivered", "delivered"),
        ("was delivered", "delivered"),
        ("delivered on", "delivered"),
        ("is delivered", "delivered"),
        ("has been cancelled", "cancelled"),
        ("order cancelled", "cancelled"),
        ("in transit", "in transit"),
        ("has been shipped", "shipped"),
        ("has shipped", "shipped"),
        ("is shipped", "shipped"),
        ("shipped", "shipped"),
        ("dispatched", "shipped"),
        ("order confirmed", "ordered"),
        ("order placed", "ordered"),
        ("thank you for your order", "ordered"),
    ] {
        if low.contains(cue) {
            return word.to_string();
        }
    }
    String::new()
}

fn text_item(mail: &Mail, rule: &'static Rule, zone: &str) -> Option<Item> {
    let text =
        if mail.text.trim().is_empty() { crate::google::gmail::html_to_text(&mail.html) } else { mail.text.clone() };
    let mut it = Item::new(rule.kind, Found::Text, mail);
    match rule.kind {
        Kind::Train => {
            it.provider = "Indian Railways".into();
            it.reference = cap1(rule.reference, &text);
            let train = labelled(
                &text,
                r"(?i)Train\s*(?:No\.?\s*/\s*Name|No\.?|Number)\s*[:\-]?\s*(\d{5}\s*/?\s*[A-Z][A-Z .]*?)\s*(?:\s{2,}|\n|$|Quota|Class)",
            );
            let (num, name) = match train.split_once('/') {
                Some((n, m)) => (n.trim().to_string(), m.trim().to_string()),
                None => (
                    train.chars().take_while(char::is_ascii_digit).collect(),
                    train.chars().skip_while(char::is_ascii_digit).collect::<String>().trim().to_string(),
                ),
            };
            it.number = num;
            it.name = name;
            it.class = labelled(&text, r"(?i)\bClass\s*[:\-]\s*([A-Za-z0-9 ()]+?)\s*(?:\s{2,}|\n|$|From|Quota)");
            it.from = labelled(&text, r"(?i)\bFrom\s*[:\-]\s*([A-Z][A-Z .]*\([A-Z]{2,5}\))");
            it.to = labelled(&text, r"(?i)\bTo\s*[:\-]\s*([A-Z][A-Z .]*\([A-Z]{2,5}\))");
            it.start_zone = "Asia/Kolkata".into();
            it.end_zone = "Asia/Kolkata".into();
            let dep = labelled(
                &text,
                r"(?i)(?:Scheduled\s+)?Departure\*?\s*[:\-]\s*([^\n]{6,40}?)\s*(?:\s{2,}|\n|$|Scheduled|Arrival)",
            );
            let journey = labelled(
                &text,
                r"(?i)Date\s+of\s+Journey\s*[:\-]\s*([0-9A-Za-z\-/ ]{8,20}?)\s*(?:\s{2,}|\n|$|To|From)",
            );
            let s = parse_loose(&dep, mail.date, "Asia/Kolkata")
                .filter(|(_, d)| !*d)
                .or_else(|| parse_loose(&journey, mail.date, "Asia/Kolkata"));
            it.start = s.map(|x| x.0);
            it.date_only = s.is_some_and(|x| x.1);
            let arr = labelled(&text, r"(?i)(?:Scheduled\s+)?Arrival\*?\s*[:\-]\s*([^\n]{6,40}?)\s*(?:\s{2,}|\n|$)");
            it.end = parse_loose(&arr, mail.date, "Asia/Kolkata").filter(|(_, d)| !*d).map(|x| x.0);
            if it.reference.is_empty() {
                return None;
            }
        }
        Kind::Flight => {
            it.provider = rule.name.to_string();
            it.reference = cap1(rule.reference, &text);
            if let Some(c) = re_cached(rule.number).and_then(|r| r.captures(&text)) {
                it.number = format!("{} {}", &c[1], &c[2]);
            }
            static ROUTE: OnceLock<Regex> = OnceLock::new();
            let route = ROUTE.get_or_init(|| Regex::new(r"\b([A-Z]{3})\s*(?:-|–|—|to|→|>)\s*([A-Z]{3})\b").unwrap());
            if let Some(c) =
                route.captures_iter(&text).find(|c| airport_zone(&c[1]).is_some() || airport_zone(&c[2]).is_some())
            {
                it.from_code = c[1].to_string();
                it.to_code = c[2].to_string();
            }
            it.start_zone = airport_zone(&it.from_code).unwrap_or("Asia/Kolkata").to_string();
            it.end_zone = airport_zone(&it.to_code).unwrap_or("Asia/Kolkata").to_string();
            let dep = labelled(
                &text,
                r"(?i)Depart(?:ure|s)?\s*(?:Date\s*(?:&|and)\s*Time|Time)?\s*[:\-]\s*([^\n]{6,40}?)\s*(?:\s{2,}|\n|$|Arriv)",
            );
            let s = parse_loose(&dep, mail.date, &it.start_zone);
            it.start = s.map(|x| x.0);
            it.date_only = s.is_some_and(|x| x.1);
            let arr = labelled(
                &text,
                r"(?i)Arriv(?:al|es)?\s*(?:Date\s*(?:&|and)\s*Time|Time)?\s*[:\-]\s*([^\n]{6,40}?)\s*(?:\s{2,}|\n|$)",
            );
            it.end = parse_loose(&arr, mail.date, &it.end_zone).filter(|(_, d)| !*d).map(|x| x.0);
            it.seat = labelled(&text, r"(?i)\bSeat\s*(?:No\.?)?\s*[:\-]\s*(\d{1,2}[A-K])\b");
            let hours = labelled(&text, r"(?i)check-?in\s+(?:opens|is\s+open|starts)\s+(\d{1,3})\s*(?:hours|hrs|h)\b");
            it.checkin_hours = hours.parse().ok();
            if it.reference.is_empty() && it.number.is_empty() {
                return None;
            }
        }
        Kind::Parcel => {
            let is_carrier = !rule.tracking.is_empty() && rule.reference.is_empty();
            if is_carrier {
                it.carrier = rule.name.to_string();
            } else {
                it.provider = rule.name.to_string();
                // the courier, when the shop names one it ships with
                it.carrier = RULES
                    .iter()
                    .filter(|r| r.kind == Kind::Parcel && r.reference.is_empty())
                    .find(|r| r.cues.iter().any(|c| contains_word(&text.to_ascii_lowercase(), c)))
                    .map(|r| r.name.to_string())
                    .unwrap_or_default();
            }
            it.reference = cap1(rule.reference, &text);
            it.tracking = cap1(rule.tracking, &text);
            if it.tracking.is_empty() && !it.carrier.is_empty() {
                if let Some(r) = RULES.iter().find(|r| r.name == it.carrier) {
                    it.tracking = cap1(r.tracking, &text);
                }
            }
            it.status = parcel_status(&format!("{}\n{}", mail.subject, text));
            let exp = labelled(
                &text,
                r"(?i)(?:Arriving|Arrives|Delivery\s+by|Delivered\s+by|Expected\s+(?:delivery|by|on)(?:\s+date)?|Estimated\s+delivery(?:\s+date)?|Delivery\s+expected)\s*(?:on|by)?\s*[:\-]?\s*([^\n]{3,40}?)\s*(?:\n|$|\.|Track)",
            );
            let low = exp.to_ascii_lowercase();
            let s = if low.starts_with("today") {
                Some((mail.date, true))
            } else if low.starts_with("tomorrow") {
                Some((mail.date + 86_400.0, true))
            } else {
                parse_loose(&exp, mail.date, zone)
            };
            it.start_zone = zone.to_string();
            it.start = s.map(|x| x.0);
            it.date_only = true;
            it.name = labelled(&text, r"(?i)\bItem(?:s)?\s*[:\-]\s*([^\n]{3,80})");
            if it.reference.is_empty() && it.tracking.is_empty() {
                return None;
            }
        }
        _ => return None,
    }
    set_trust(&mut it, mail);
    Some(it)
}

// ---------------------------------------------------------------- the whole mail

/// Every trip and parcel in one mail. Markup first; without it, the plain
/// text by the table, chosen by the sender's domain or, failing that, by the
/// company the mail names (then marked as a lookalike). `zone` is his, for
/// times given without a zone.
pub fn extract(mail: &Mail, zone: &str) -> Vec<Item> {
    let mut out = Vec::new();
    let c = Ctx { mail, zone, found: Found::JsonLd };
    for block in json_ld_blocks(&mail.html) {
        interpret(&block, &c, &mut out, 0);
    }
    if out.is_empty() {
        let c = Ctx { mail, zone, found: Found::Microdata };
        for v in microdata(&mail.html) {
            interpret(&v, &c, &mut out, 0);
        }
    }
    if out.is_empty() {
        let rule = rule_for_sender(&mail.from)
            .or_else(|| rule_named(&format!("{} {}", mail.from.split('<').next().unwrap_or(""), mail.subject)));
        if let Some(rule) = rule.filter(|r| !(r.reference.is_empty() && r.tracking.is_empty() && r.number.is_empty())) {
            if let Some(it) = text_item(mail, rule, zone) {
                out.push(it);
            }
        }
    }
    out
}

/// Items from many mails, one per booking or parcel: the newest mail about
/// it wins, and fills in what it left out from the older ones.
pub fn merge(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by(|a, b| b.mail_date.partial_cmp(&a.mail_date).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<Item> = Vec::new();
    for it in items {
        if let Some(have) = out.iter_mut().find(|h| h.key() == it.key()) {
            macro_rules! fill {
                ($($f:ident),*) => { $( if have.$f.is_empty() { have.$f = it.$f.clone(); } )* };
            }
            fill!(
                provider,
                number,
                name,
                reference,
                from,
                from_code,
                to,
                to_code,
                seat,
                class,
                address,
                tracking,
                tracking_url,
                carrier,
                status,
                start_zone,
                end_zone
            );
            if have.start.is_none() {
                have.start = it.start;
                have.date_only = it.date_only;
            }
            if have.end.is_none() {
                have.end = it.end;
            }
            if have.checkin_hours.is_none() {
                have.checkin_hours = it.checkin_hours;
            }
            // a lookalike never upgrades, and never downgrades a real one
            if it.trust == Trust::Verified {
                have.trust = Trust::Verified;
            }
            continue;
        }
        out.push(it);
    }
    out
}

// ---------------------------------------------------------------- his own mailbox

/// `* 12 FETCH (...)` header blocks by message number, with the header
/// fields in lower case. Folded lines are joined.
fn header_blocks_by_number(lines: &[String]) -> Vec<(String, Vec<(String, String)>)> {
    static START: OnceLock<Regex> = OnceLock::new();
    let start = START.get_or_init(|| Regex::new(r"(?i)^\* (\d+) FETCH .*\}$").unwrap());
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut inside = false;
    for l in lines {
        if let Some(c) = start.captures(l) {
            out.push((c[1].to_string(), Vec::new()));
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        if l.trim().is_empty() || l.trim() == ")" {
            inside = false;
            continue;
        }
        let Some(last) = out.last_mut() else { continue };
        if l.starts_with(' ') || l.starts_with('\t') {
            if let Some(h) = last.1.last_mut() {
                h.1.push(' ');
                h.1.push_str(l.trim());
            }
        } else if let Some((k, v)) = l.split_once(':') {
            last.1.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    out
}

/// The booking and order mails in one folder of his own mailbox since
/// `since` (Unix seconds), newest first, at most `limit` read whole. Read
/// without changing anything: EXAMINE, SEARCH and FETCH with BODY.PEEK only,
/// and only the headers of the rest.
pub async fn imap_booking_mails(
    transport: &mut dyn crate::imap::ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
    since: f64,
    limit: usize,
) -> Result<Vec<Mail>, String> {
    imap_mails_where(transport, user, password, folder, since, limit, 80, &looks_relevant).await
}

/// The mails in one folder of his own mailbox since `since` whose From and
/// Subject pass `relevant`: the newest `scan` headers are looked at, and at
/// most `limit` of those that pass are read whole, newest first. Read
/// without changing anything: EXAMINE, SEARCH and FETCH with BODY.PEEK only.
#[allow(clippy::too_many_arguments)]
pub async fn imap_mails_where(
    transport: &mut dyn crate::imap::ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
    since: f64,
    limit: usize,
    scan: usize,
    relevant: &(dyn Fn(&str, &str) -> bool + Send + Sync),
) -> Result<Vec<Mail>, String> {
    transport
        .run_command("T1", &format!("LOGIN \"{}\" \"{}\"", user.replace('"', ""), password.replace('"', "")))
        .await?;
    let folder = if folder.trim().is_empty() { "INBOX" } else { folder.trim() };
    transport.run_command("T2", &format!("EXAMINE \"{}\"", folder.replace('"', ""))).await?;
    let d = tz::Zone::utc().local_datetime(since.max(0.0));
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        [(d.month.clamp(1, 12) - 1) as usize];
    let found = transport.run_command("T3", &format!("SEARCH SINCE {:02}-{month}-{}", d.day, d.year)).await?;
    let mut ids: Vec<u64> = found
        .iter()
        .filter_map(|l| l.strip_prefix("* SEARCH"))
        .flat_map(str::split_whitespace)
        .filter_map(|t| t.parse::<u64>().ok())
        .collect();
    ids.sort_unstable();
    let newest: Vec<String> = ids.iter().rev().take(scan.max(1)).map(u64::to_string).collect();
    if newest.is_empty() {
        let _ = transport.run_command("T9", "LOGOUT").await;
        return Ok(Vec::new());
    }
    let heads = transport
        .run_command("T4", &format!("FETCH {} (BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE)])", newest.join(",")))
        .await;
    let heads = match heads {
        Ok(h) => h,
        Err(e) => {
            let _ = transport.run_command("T9", "LOGOUT").await;
            return Err(e);
        }
    };
    let mut picked: Vec<(u64, String)> = header_blocks_by_number(&heads)
        .into_iter()
        .filter_map(|(n, fields)| {
            let get = |k: &str| fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.clone()).unwrap_or_default();
            let from = crate::imap::decode_rfc2047(&get("from"));
            let subject = crate::imap::decode_rfc2047(&get("subject"));
            relevant(&from, &subject).then(|| (n.parse().unwrap_or(0), n))
        })
        .collect();
    picked.sort_by_key(|p| std::cmp::Reverse(p.0));
    let mut out = Vec::new();
    for (i, (_, n)) in picked.into_iter().take(limit.max(1)).enumerate() {
        let tag = format!("TB{}", i + 1);
        if let Ok(lines) = transport.run_command(&tag, &format!("FETCH {n} (BODY.PEEK[])")).await {
            let raw = crate::imap::fetched_message(&lines, &tag);
            if !raw.trim().is_empty() {
                out.push(mail_from_raw(&format!("mailbox:{folder}/{n}"), "his mailbox", &raw));
            }
        }
    }
    let _ = transport.run_command("T9", "LOGOUT").await;
    Ok(out)
}

/// The status page for an item, built from the table and its own number:
/// never a link out of the mail.
pub fn status_page(it: &Item) -> Option<(String, Gate, &'static str)> {
    let rule = if it.kind == Kind::Parcel {
        rule_named(&it.carrier).filter(|r| r.kind == Kind::Parcel).or_else(|| rule_named(&it.provider))
    } else {
        rule_named(&it.provider).or_else(|| {
            let code = it.number.split_whitespace().next().unwrap_or("");
            RULES
                .iter()
                .find(|r| re_cached(r.number).is_some_and(|re| re.is_match(&format!("{code} 1"))) && !code.is_empty())
        })
    }?;
    if rule.status_url.is_empty() {
        return None;
    }
    let n = if it.kind == Kind::Parcel { &it.tracking } else { &it.number };
    let clean: String = n.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if rule.status_url.contains("{n}") && clean.is_empty() {
        return None;
    }
    Some((rule.status_url.replace("{n}", &clean), rule.gate, rule.name))
}

/// Hours before departure that web check-in opens: what the mail said, or
/// the airline's usual, or 24.
pub fn checkin_hours(it: &Item) -> u32 {
    if let Some(h) = it.checkin_hours {
        return h;
    }
    rule_named(&it.provider).map(|r| r.checkin_hours).filter(|h| *h > 0).unwrap_or(24)
}

#[cfg(test)]
mod tests {
    use super::*;

    const IST: &str = "Asia/Kolkata";

    fn mail(from: &str, subject: &str, html: &str, text: &str) -> Mail {
        Mail {
            id: "m1".into(),
            source: "Gmail".into(),
            from: from.into(),
            subject: subject.into(),
            date: parse_iso("2027-01-05T10:00:00+05:30", IST).unwrap().0,
            html: html.into(),
            text: text.into(),
        }
    }

    fn hm(t: f64, zone: &str) -> String {
        tz::fmt_in(zone, t, "%Y-%m-%d %H:%M").unwrap()
    }

    const FLIGHT_LD: &str = r#"<html><head><script type="application/ld+json">
{"@context":"http://schema.org","@type":"FlightReservation","reservationNumber":"QZX7KD",
 "reservationStatus":"http://schema.org/ReservationConfirmed",
 "underName":{"@type":"Person","name":"Test Traveller"},
 "airplaneSeat":"14C",
 "reservationFor":{"@type":"Flight","flightNumber":"5021",
   "airline":{"@type":"Airline","name":"IndiGo","iataCode":"6E"},
   "departureAirport":{"@type":"Airport","name":"Chhatrapati Shivaji Maharaj International","iataCode":"BOM"},
   "departureTime":"2027-01-20T06:10:00+05:30",
   "arrivalAirport":{"@type":"Airport","name":"Manohar International","iataCode":"GOX"},
   "arrivalTime":"2027-01-20T07:25:00+05:30"}}
</script></head><body>Your trip <a href="https://example.com/x">manage</a></body></html>"#;

    #[test]
    fn a_json_ld_flight_is_read_whole() {
        let m = mail("IndiGo <reservations@customer.goindigo.in>", "Booking confirmed", FLIGHT_LD, "");
        let items = extract(&m, IST);
        assert_eq!(items.len(), 1, "{items:?}");
        let f = &items[0];
        assert_eq!(f.kind, Kind::Flight);
        assert_eq!(f.found, Found::JsonLd);
        assert_eq!((f.number.as_str(), f.provider.as_str(), f.reference.as_str()), ("6E 5021", "IndiGo", "QZX7KD"));
        assert_eq!((f.from_code.as_str(), f.to_code.as_str(), f.seat.as_str()), ("BOM", "GOX", "14C"));
        assert_eq!(hm(f.start.unwrap(), IST), "2027-01-20 06:10");
        assert_eq!(hm(f.end.unwrap(), IST), "2027-01-20 07:25");
        assert_eq!(f.trust, Trust::Verified);
        assert_eq!(f.sender, "reservations@customer.goindigo.in");
        assert_eq!(f.mail_id, "m1");
        assert_eq!(f.status, "reservation confirmed");
        assert_eq!(checkin_hours(f), 48);
    }

    #[test]
    fn a_dubai_departure_is_an_exact_moment_and_a_bare_local_time_uses_the_airport_zone() {
        let ld = r#"<script type="application/ld+json">[{"@type":"FlightReservation","reservationNumber":"MKT4RA",
          "reservationFor":{"@type":"Flight","flightNumber":"EK500","airline":{"name":"Emirates","iataCode":"EK"},
          "departureAirport":{"iataCode":"DXB"},"arrivalAirport":{"iataCode":"BOM"},
          "departureTime":"2027-01-22T09:15:00","arrivalTime":"2027-01-22T13:55:00+05:30"}}]</script>"#;
        let m = mail("Emirates <do-not-reply@emirates.com>", "Your booking", ld, "");
        let f = &extract(&m, IST)[0];
        assert_eq!(f.number, "EK500");
        assert_eq!(f.start_zone, "Asia/Dubai");
        // 09:15 in Dubai is 10:45 in India
        assert_eq!(hm(f.start.unwrap(), IST), "2027-01-22 10:45");
        assert_eq!(hm(f.start.unwrap(), "Asia/Dubai"), "2027-01-22 09:15");
        assert_eq!(hm(f.end.unwrap(), IST), "2027-01-22 13:55");
    }

    const PARCEL_LD: &str = r#"<script type="application/ld+json">
{"@context":"https://schema.org","@type":"ParcelDelivery",
 "carrier":{"@type":"Organization","name":"Blue Dart"},
 "trackingNumber":"90817263541","trackingUrl":"https://track.example.net/?id=90817263541",
 "deliveryStatus":{"@type":"DeliveryEvent","name":"http://schema.org/OrderInTransit"},
 "expectedArrivalUntil":"2027-01-08",
 "itemShipped":{"@type":"Product","name":"Steel water bottle"},
 "partOfOrder":{"@type":"Order","orderNumber":"408-1234567-7654321","merchant":{"@type":"Organization","name":"Amazon.in"}}}
</script>"#;

    #[test]
    fn a_json_ld_parcel_keeps_its_link_as_text_and_its_status() {
        let m = mail("Amazon.in <shipment-tracking@amazon.in>", "Your package has shipped", PARCEL_LD, "");
        let items = extract(&m, IST);
        assert_eq!(items.len(), 1);
        let p = &items[0];
        assert_eq!(p.kind, Kind::Parcel);
        assert_eq!((p.carrier.as_str(), p.tracking.as_str()), ("Blue Dart", "90817263541"));
        assert_eq!((p.reference.as_str(), p.provider.as_str()), ("408-1234567-7654321", "Amazon.in"));
        assert_eq!(p.name, "Steel water bottle");
        assert_eq!(p.status, "in transit");
        assert_eq!(p.tracking_url, "https://track.example.net/?id=90817263541");
        assert!(p.date_only);
        assert_eq!(hm(p.start.unwrap(), IST), "2027-01-08 00:00");
        assert_eq!(p.trust, Trust::Verified);
        // The status page is built from the table, not the mail's link.
        let (url, gate, who) = status_page(p).unwrap();
        assert_eq!(who, "Blue Dart");
        assert_eq!(gate, Gate::Plain);
        assert!(url.starts_with("https://www.bluedart.com/") && url.ends_with("trackNo=90817263541"), "{url}");
    }

    pub(crate) const IRCTC_TEXT: &str = "Dear Passenger,\nYour ticket is booked.\nPNR No. : 4519283746   Train No. / Name : 12951 / MUMBAI RAJDHANI\nQuota : GENERAL   Class : THIRD AC (3A)\nFrom : MUMBAI CENTRAL (MMCT)   Date of Journey : 20-Jan-2027   To : NEW DELHI (NDLS)\nScheduled Departure* : 20-Jan-2027 17:00   Scheduled Arrival : 21-Jan-2027 08:32\nPassenger 1: TEST PERSON, CNF/B4/36\n";

    #[test]
    fn an_irctc_text_mail_is_read_by_the_table() {
        let m = mail("IRCTC <ticketadmin@irctc.co.in>", "Booking Confirmation on IRCTC, Train: 12951", "", IRCTC_TEXT);
        let items = extract(&m, IST);
        assert_eq!(items.len(), 1, "{items:?}");
        let t = &items[0];
        assert_eq!(t.kind, Kind::Train);
        assert_eq!(t.found, Found::Text);
        assert_eq!(t.reference, "4519283746");
        assert_eq!((t.number.as_str(), t.name.as_str()), ("12951", "MUMBAI RAJDHANI"));
        assert_eq!(t.class, "THIRD AC (3A)");
        assert_eq!((t.from.as_str(), t.to.as_str()), ("MUMBAI CENTRAL (MMCT)", "NEW DELHI (NDLS)"));
        assert_eq!(hm(t.start.unwrap(), IST), "2027-01-20 17:00");
        assert_eq!(hm(t.end.unwrap(), IST), "2027-01-21 08:32");
        assert!(!t.date_only);
        assert_eq!(t.trust, Trust::Verified);
        let (_, gate, _) = status_page(t).unwrap();
        assert_eq!(gate, Gate::Captcha);
    }

    pub(crate) const AMAZON_TEXT: &str = "Hello,\nYour package has been shipped!\nOrder #408-7654321-1234567\nArriving Thursday, 7 January\nItem: Cotton bedsheet, double\nShipped with Delhivery. Tracking ID: 2345678901234\nTrack your package: https://www.amazon.in/progress-tracker/package/ref=x\n";

    #[test]
    fn an_amazon_mail_with_no_markup_is_read_from_its_text() {
        let m =
            mail("\"Amazon.in\" <shipment-tracking@amazon.in>", "Your Amazon.in order has shipped", "", AMAZON_TEXT);
        let items = extract(&m, IST);
        assert_eq!(items.len(), 1, "{items:?}");
        let p = &items[0];
        assert_eq!(p.found, Found::Text);
        assert_eq!(p.provider, "Amazon");
        assert_eq!(p.reference, "408-7654321-1234567");
        assert_eq!(p.carrier, "Delhivery");
        assert_eq!(p.tracking, "2345678901234");
        assert_eq!(p.status, "shipped");
        assert_eq!(p.name, "Cotton bedsheet, double");
        // "Thursday, 7 January" after a mail of 5 January 2027
        assert_eq!(hm(p.start.unwrap(), IST), "2027-01-07 00:00");
        let (url, gate, who) = status_page(p).unwrap();
        assert_eq!((who, gate), ("Delhivery", Gate::Script));
        assert_eq!(url, "https://www.delhivery.com/track-v2/package/2345678901234");
    }

    const HOTEL_LD: &str = r#"<div itemscope itemtype="http://schema.org/LodgingReservation">
  <meta itemprop="reservationNumber" content="BKG-55120983">
  <div itemprop="reservationFor" itemscope itemtype="http://schema.org/LodgingBusiness">
    <span itemprop="name">Sea Breeze Residency</span>
    <div itemprop="address" itemscope itemtype="http://schema.org/PostalAddress">
      <span itemprop="streetAddress">12 Beach Road</span>, <span itemprop="addressLocality">Calangute</span>
    </div>
  </div>
  <time itemprop="checkinTime" datetime="2027-01-20T14:00:00+05:30">20 Jan, 2 PM</time>
  <time itemprop="checkoutTime" datetime="2027-01-23T11:00:00+05:30">23 Jan, 11 AM</time>
</div>"#;

    #[test]
    fn a_hotel_booking_in_microdata_is_read() {
        let m = mail("Booking.com <noreply@booking.com>", "Your booking is confirmed", HOTEL_LD, "");
        let items = extract(&m, IST);
        assert_eq!(items.len(), 1, "{items:?}");
        let h = &items[0];
        assert_eq!(h.kind, Kind::Hotel);
        assert_eq!(h.found, Found::Microdata);
        assert_eq!(h.name, "Sea Breeze Residency");
        assert_eq!(h.reference, "BKG-55120983");
        assert_eq!(h.address, "12 Beach Road, Calangute");
        assert_eq!(hm(h.start.unwrap(), IST), "2027-01-20 14:00");
        assert_eq!(hm(h.end.unwrap(), IST), "2027-01-23 11:00");
        assert_eq!(h.trust, Trust::Verified);
    }

    #[test]
    fn a_lookalike_sender_is_never_trusted_as_the_airline() {
        for from in [
            "IndiGo <bookings@goindigo-offers.in>",
            "IndiGo <reservations@goindigo.in.example.com>",
            "\"reservations@goindigo.in\" <x@mailer.example.org>",
        ] {
            let m = mail(from, "Booking confirmed", FLIGHT_LD, "");
            let f = &extract(&m, IST)[0];
            assert_eq!(f.trust, Trust::Lookalike, "{from}");
        }
        // Plain text claiming to be IndiGo, from elsewhere.
        let m = mail(
            "IndiGo Airlines <alerts@indigo-checkin.example>",
            "IndiGo booking 6E 204",
            "",
            "PNR: ZX12AB\nFlight 6E 204 DEL - BOM\nDeparture: 21 Jan 2027 08:00",
        );
        let f = &extract(&m, IST)[0];
        assert_eq!((f.trust, f.number.as_str()), (Trust::Lookalike, "6E 204"));
        // Nothing known named at all: unknown, not trusted either.
        let unknown = mail("Stay Desk <desk@stay.example>", "Reservation", HOTEL_LD, "");
        assert_eq!(extract(&unknown, IST)[0].trust, Trust::Unknown);
        assert!(domain_is("mail.goindigo.in", "goindigo.in"));
        assert!(!domain_is("xgoindigo.in", "goindigo.in"));
    }

    #[test]
    fn the_same_parcel_told_twice_is_one_and_the_newest_status_wins() {
        let mut older = mail("Amazon.in <shipment-tracking@amazon.in>", "Shipped", "", AMAZON_TEXT);
        older.id = "old".into();
        let mut newer = mail(
            "Amazon.in <shipment-tracking@amazon.in>",
            "Delivered: your package",
            "",
            "Your package was delivered.\nOrder #408-7654321-1234567\nTracking ID: 2345678901234",
        );
        newer.id = "new".into();
        newer.date = older.date + 86_400.0;
        let mut all = extract(&older, IST);
        all.extend(extract(&newer, IST));
        let merged = merge(all);
        assert_eq!(merged.len(), 1, "{merged:?}");
        assert_eq!(merged[0].status, "delivered");
        assert!(merged[0].is_closed());
        assert_eq!(merged[0].carrier, "Delhivery");
        assert_eq!(merged[0].mail_id, "new");
    }

    #[test]
    fn a_raw_mail_keeps_its_html_for_the_markup() {
        let raw = format!(
            "From: IndiGo <reservations@customer.goindigo.in>\r\nSubject: Booking\r\nDate: Tue, 05 Jan 2027 10:00:00 +0530\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nYour booking.\r\n--b1\r\nContent-Type: text/html\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--b1--\r\n",
            crate::base64::encode(FLIGHT_LD.as_bytes())
        );
        let m = mail_from_raw("imap:7", "his mailbox", &raw);
        assert_eq!(m.text, "Your booking.");
        assert!(m.html.contains("FlightReservation"));
        assert_eq!(m.date, parse_iso("2027-01-05T10:00:00+05:30", IST).unwrap().0);
        assert_eq!(extract(&m, IST)[0].number, "6E 5021");
    }

    #[test]
    fn loose_dates_read_as_mails_write_them() {
        let base = parse_iso("2027-12-28T10:00:00+05:30", IST).unwrap().0;
        // no year, and the day has passed this year: next year
        assert_eq!(hm(parse_loose("Tue, 4 January", base, IST).unwrap().0, IST), "2028-01-04 00:00");
        assert_eq!(hm(parse_loose("20 Jan 2027, 5:30 PM", base, IST).unwrap().0, IST), "2027-01-20 17:30");
        assert_eq!(hm(parse_loose("20/01/2027 09:05", base, IST).unwrap().0, IST), "2027-01-20 09:05");
        assert_eq!(hm(parse_loose("Jan 20, 2027 12:15 am", base, IST).unwrap().0, IST), "2027-01-20 00:15");
        assert!(parse_loose("soon", base, IST).is_none());
    }
}
