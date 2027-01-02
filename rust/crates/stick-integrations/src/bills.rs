//! Bills and subscriptions read out of his mail, for tracking only.
//!
//! Receipts, bills and statements are read from the last months of mail:
//! streaming, telecom and broadband, electricity, gas and water, credit
//! card statements, insurance premiums, app-store receipts and software
//! renewals. schema.org `Invoice` markup (JSON-LD) is read first; without
//! it the plain text is read for the amount, the due date, a renewal date,
//! the cycle the mail names, and a card's last four digits. One table
//! (`RULES`) names each company, the domains it sends from and the words
//! that name it.
//!
//! Charges from one company are put together: their dates give the cycle
//! (monthly, every two months, quarterly, half-yearly, yearly) and the next
//! date. A mail whose sender's domain is not the company it names is a
//! lookalike: it is listed as such, nothing in it is believed, and it never
//! counts towards a total.
//!
//! Nothing here pays, opens a link or keeps a link: a payment link in a mail
//! is not read at all. A card number is only ever kept as its last four
//! digits.

#![deny(unsafe_code)]

use crate::itinerary::{self as itin, Mail, Trust};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use stick_core::dates::{add_months, civil_from_days, days_from_civil};
use stick_core::tz;

/// What kind of bill it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Streaming,
    Telecom,
    Broadband,
    Utility,
    CreditCard,
    Insurance,
    AppStore,
    Software,
}

impl Category {
    pub fn word(self) -> &'static str {
        match self {
            Category::Streaming => "streaming",
            Category::Telecom => "mobile",
            Category::Broadband => "broadband",
            Category::Utility => "utility",
            Category::CreditCard => "credit card",
            Category::Insurance => "insurance",
            Category::AppStore => "app store",
            Category::Software => "software",
        }
    }

    /// A subscription he chose (streaming, apps, software), as against a
    /// bill for a service.
    pub fn is_subscription(self) -> bool {
        matches!(self, Category::Streaming | Category::AppStore | Category::Software)
    }
}

/// How often it comes round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cycle {
    Monthly,
    TwoMonthly,
    Quarterly,
    HalfYearly,
    Yearly,
}

impl Cycle {
    pub fn months(self) -> i32 {
        match self {
            Cycle::Monthly => 1,
            Cycle::TwoMonthly => 2,
            Cycle::Quarterly => 3,
            Cycle::HalfYearly => 6,
            Cycle::Yearly => 12,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Cycle::Monthly => "monthly",
            Cycle::TwoMonthly => "every two months",
            Cycle::Quarterly => "quarterly",
            Cycle::HalfYearly => "half-yearly",
            Cycle::Yearly => "yearly",
        }
    }

    /// The cycle a gap between two charges, in days, points to.
    pub fn from_gap(days: i64) -> Option<Cycle> {
        match days {
            25..=35 => Some(Cycle::Monthly),
            55..=66 => Some(Cycle::TwoMonthly),
            84..=98 => Some(Cycle::Quarterly),
            170..=195 => Some(Cycle::HalfYearly),
            350..=380 => Some(Cycle::Yearly),
            _ => None,
        }
    }

    /// An ISO 8601 billing period ("P1M", "P3M", "P1Y").
    pub fn from_iso(period: &str) -> Option<Cycle> {
        match period.trim().to_ascii_uppercase().as_str() {
            "P1M" | "P30D" | "P4W" => Some(Cycle::Monthly),
            "P2M" => Some(Cycle::TwoMonthly),
            "P3M" => Some(Cycle::Quarterly),
            "P6M" => Some(Cycle::HalfYearly),
            "P1Y" | "P12M" | "P365D" => Some(Cycle::Yearly),
            _ => None,
        }
    }
}

/// Where a bill's cycle came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CycleFrom {
    /// The dates of two or more charges.
    Charges,
    /// What the mail or its markup says.
    Mail,
    /// What is usual for this kind of bill (one charge, nothing said).
    Usual,
}

/// Where a charge was found in its mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    JsonLd,
    Text,
}

/// One row of the table.
#[derive(Debug)]
pub struct Rule {
    pub name: &'static str,
    pub category: Category,
    pub domains: &'static [&'static str],
    /// Lower-case words that name it in a sender's name or a subject.
    pub cues: &'static [&'static str],
    /// When a domain sends for more than one thing (google.com sends Play,
    /// YouTube and Google One mail; a bank sends much more than its card
    /// statements), one of these must be in the subject or text.
    pub need: &'static [&'static str],
    /// The cycle to assume from a single charge that names none.
    pub usual: Option<Cycle>,
}

/// The one table of billers.
pub const RULES: &[Rule] = &[
    // streaming
    Rule {
        name: "Netflix",
        category: Category::Streaming,
        domains: &["netflix.com"],
        cues: &["netflix"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Amazon Prime",
        category: Category::Streaming,
        domains: &["amazon.in", "amazon.com", "primevideo.com"],
        cues: &["amazon prime", "prime video", "prime membership"],
        need: &["prime"],
        usual: Some(Cycle::Yearly),
    },
    Rule {
        name: "JioHotstar",
        category: Category::Streaming,
        domains: &["hotstar.com", "jiohotstar.com"],
        cues: &["hotstar", "jiohotstar", "disney+ hotstar"],
        need: &[],
        usual: None,
    },
    Rule {
        name: "Spotify",
        category: Category::Streaming,
        domains: &["spotify.com"],
        cues: &["spotify"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "YouTube Premium",
        category: Category::Streaming,
        domains: &["youtube.com", "google.com"],
        cues: &["youtube premium", "youtube music"],
        need: &["youtube premium", "youtube music"],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "SonyLIV",
        category: Category::Streaming,
        domains: &["sonyliv.com"],
        cues: &["sonyliv", "sony liv"],
        need: &[],
        usual: None,
    },
    Rule {
        name: "ZEE5",
        category: Category::Streaming,
        domains: &["zee5.com"],
        cues: &["zee5"],
        need: &[],
        usual: None,
    },
    Rule {
        name: "Tata Play",
        category: Category::Streaming,
        domains: &["tataplay.com"],
        cues: &["tata play", "tataplay"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    // mobile and broadband
    Rule {
        name: "Jio",
        category: Category::Telecom,
        domains: &["jio.com", "ril.com"],
        cues: &["jio"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Airtel",
        category: Category::Telecom,
        domains: &["airtel.in", "airtel.com"],
        cues: &["airtel"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Vi",
        category: Category::Telecom,
        domains: &["myvi.in", "vodafoneidea.com"],
        cues: &["vodafone idea", "vi postpaid"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "BSNL",
        category: Category::Telecom,
        domains: &["bsnl.co.in", "bsnl.in"],
        cues: &["bsnl"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "ACT Fibernet",
        category: Category::Broadband,
        domains: &["actcorp.in", "actfibernet.com"],
        cues: &["act fibernet"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Hathway",
        category: Category::Broadband,
        domains: &["hathway.net", "hathway.com"],
        cues: &["hathway"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Excitel",
        category: Category::Broadband,
        domains: &["excitel.com"],
        cues: &["excitel"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    // electricity, gas, water
    Rule {
        name: "BESCOM",
        category: Category::Utility,
        domains: &["bescom.co.in", "bescom.org"],
        cues: &["bescom"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "MSEDCL",
        category: Category::Utility,
        domains: &["mahadiscom.in"],
        cues: &["msedcl", "mahadiscom", "mahavitaran"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Tata Power",
        category: Category::Utility,
        domains: &["tatapower.com", "tatapower-ddl.com"],
        cues: &["tata power"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Adani Electricity",
        category: Category::Utility,
        domains: &["adanielectricity.com"],
        cues: &["adani electricity"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "BSES",
        category: Category::Utility,
        domains: &["bsesdelhi.com"],
        cues: &["bses"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "TANGEDCO",
        category: Category::Utility,
        domains: &["tangedco.gov.in", "tnebltd.gov.in"],
        cues: &["tangedco", "tneb"],
        need: &[],
        usual: Some(Cycle::TwoMonthly),
    },
    Rule {
        name: "Mahanagar Gas",
        category: Category::Utility,
        domains: &["mahanagargas.com"],
        cues: &["mahanagar gas"],
        need: &[],
        usual: Some(Cycle::TwoMonthly),
    },
    Rule {
        name: "Indraprastha Gas",
        category: Category::Utility,
        domains: &["iglonline.net"],
        cues: &["indraprastha gas"],
        need: &[],
        usual: Some(Cycle::TwoMonthly),
    },
    Rule {
        name: "BWSSB",
        category: Category::Utility,
        domains: &["bwssb.gov.in"],
        cues: &["bwssb"],
        need: &[],
        usual: Some(Cycle::Monthly),
    },
    // credit card statements: only mails that are statements
    Rule {
        name: "HDFC Bank card",
        category: Category::CreditCard,
        domains: &["hdfcbank.com", "hdfcbank.net"],
        cues: &["hdfc bank"],
        need: &["statement"],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "ICICI Bank card",
        category: Category::CreditCard,
        domains: &["icicibank.com"],
        cues: &["icici bank"],
        need: &["statement"],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "SBI Card",
        category: Category::CreditCard,
        domains: &["sbicard.com"],
        cues: &["sbi card"],
        need: &["statement"],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Axis Bank card",
        category: Category::CreditCard,
        domains: &["axisbank.com"],
        cues: &["axis bank"],
        need: &["statement"],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Kotak card",
        category: Category::CreditCard,
        domains: &["kotak.com"],
        cues: &["kotak"],
        need: &["statement"],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "American Express",
        category: Category::CreditCard,
        domains: &["americanexpress.com", "aexp.com"],
        cues: &["american express", "amex"],
        need: &["statement"],
        usual: Some(Cycle::Monthly),
    },
    // insurance
    Rule {
        name: "LIC",
        category: Category::Insurance,
        domains: &["licindia.in", "licindia.com"],
        cues: &["lic of india", "life insurance corporation"],
        need: &["premium"],
        usual: Some(Cycle::Yearly),
    },
    Rule {
        name: "HDFC Life",
        category: Category::Insurance,
        domains: &["hdfclife.com"],
        cues: &["hdfc life"],
        need: &["premium"],
        usual: Some(Cycle::Yearly),
    },
    Rule {
        name: "ICICI Lombard",
        category: Category::Insurance,
        domains: &["icicilombard.com"],
        cues: &["icici lombard"],
        need: &[],
        usual: Some(Cycle::Yearly),
    },
    Rule {
        name: "Star Health",
        category: Category::Insurance,
        domains: &["starhealth.in"],
        cues: &["star health"],
        need: &[],
        usual: Some(Cycle::Yearly),
    },
    // app stores
    Rule {
        name: "Apple",
        category: Category::AppStore,
        domains: &["apple.com"],
        cues: &["apple", "app store", "icloud"],
        need: &["receipt", "subscription", "renew", "invoice"],
        usual: None,
    },
    Rule {
        name: "Google Play",
        category: Category::AppStore,
        domains: &["google.com"],
        cues: &["google play"],
        need: &["google play"],
        usual: None,
    },
    Rule {
        name: "Google One",
        category: Category::Software,
        domains: &["google.com"],
        cues: &["google one"],
        need: &["google one"],
        usual: Some(Cycle::Monthly),
    },
    // software
    Rule {
        name: "GitHub",
        category: Category::Software,
        domains: &["github.com"],
        cues: &["github"],
        need: &["receipt", "payment", "invoice", "renew", "billing"],
        usual: None,
    },
    Rule {
        name: "Microsoft 365",
        category: Category::Software,
        domains: &["microsoft.com"],
        cues: &["microsoft 365", "office 365"],
        need: &["microsoft 365", "office 365", "subscription"],
        usual: Some(Cycle::Yearly),
    },
    Rule {
        name: "Notion",
        category: Category::Software,
        domains: &["notion.so", "makenotion.com"],
        cues: &["notion"],
        need: &["receipt", "invoice", "renew", "payment"],
        usual: None,
    },
    Rule {
        name: "Dropbox",
        category: Category::Software,
        domains: &["dropbox.com"],
        cues: &["dropbox"],
        need: &["receipt", "invoice", "renew", "payment"],
        usual: None,
    },
    Rule {
        name: "Adobe",
        category: Category::Software,
        domains: &["adobe.com"],
        cues: &["adobe"],
        need: &["receipt", "invoice", "renew", "payment", "order"],
        usual: None,
    },
    Rule {
        name: "Canva",
        category: Category::Software,
        domains: &["canva.com"],
        cues: &["canva"],
        need: &["receipt", "invoice", "renew", "payment"],
        usual: None,
    },
    Rule {
        name: "OpenAI",
        category: Category::Software,
        domains: &["openai.com"],
        cues: &["chatgpt", "openai"],
        need: &["receipt", "invoice", "renew", "payment"],
        usual: Some(Cycle::Monthly),
    },
    Rule {
        name: "Zoom",
        category: Category::Software,
        domains: &["zoom.us", "zoom.com"],
        cues: &["zoom"],
        need: &["receipt", "invoice", "renew", "payment"],
        usual: None,
    },
];

/// Words in a sender or subject that make a mail worth reading for this.
pub const MAIL_CUES: &[&str] = &[
    "bill",
    "invoice",
    "receipt",
    "renew",
    "subscription",
    "statement",
    "payment due",
    "amount due",
    "premium",
    "membership",
    "autopay",
    "auto-pay",
    "auto debit",
    "charged",
    "your plan",
];

/// One charge, bill or statement read from one mail.
#[derive(Debug, Clone, PartialEq)]
pub struct Charge {
    pub provider: String,
    pub category: Option<Category>,
    pub found: Found,
    pub trust: Trust,
    pub mail_id: String,
    pub source: String,
    /// The sender's bare address.
    pub sender: String,
    /// The mail's date, as his day (days since 1970-01-01 in his zone).
    pub day: i64,
    /// The amount in the currency's minor unit (paise, cents).
    pub amount: Option<i64>,
    pub currency: String,
    /// The day it is due, when the mail says.
    pub due: Option<i64>,
    /// The day it renews, when the mail says.
    pub renews: Option<i64>,
    /// The cycle the mail names, if any.
    pub cycle: Option<Cycle>,
    /// Paid already (a receipt), as against a bill still to pay.
    pub paid: bool,
    /// What it is for, when the mail names it ("Premium plan").
    pub item: String,
    /// The last four digits of a card, never more.
    pub card: String,
}

/// One bill or subscription, from one or more charges.
#[derive(Debug, Clone, PartialEq)]
pub struct Bill {
    pub provider: String,
    pub category: Option<Category>,
    pub trust: Trust,
    pub item: String,
    pub card: String,
    pub amount: Option<i64>,
    pub currency: String,
    pub cycle: Option<Cycle>,
    pub cycle_from: Option<CycleFrom>,
    /// How many separate charges were seen.
    pub charges: usize,
    /// The day of the newest charge or bill.
    pub last: i64,
    /// Whether the newest one was paid (a receipt).
    pub last_paid: bool,
    /// The next day it is due or renews.
    pub next: Option<i64>,
    /// `true` when `next` is what a mail says; `false` when it is worked out
    /// from the cycle.
    pub next_from_mail: bool,
    /// The newest mail it came from.
    pub mail_id: String,
    pub source: String,
    pub sender: String,
}

impl Bill {
    /// A sum a month in the same currency, when the amount and cycle are
    /// known. Rounded to the minor unit.
    pub fn per_month(&self) -> Option<i64> {
        let (a, c) = (self.amount?, self.cycle?);
        Some(((a as f64) / c.months() as f64).round() as i64)
    }
}

// ---------------------------------------------------------------- days

/// His day for a moment, as days since 1970-01-01.
pub fn day_of(t: f64, zone: &str) -> i64 {
    let s = tz::day_in(zone, t).unwrap_or_else(|_| tz::day_in("UTC", t).unwrap_or_default());
    day_from_str(&s).unwrap_or((t / 86_400.0).floor() as i64)
}

/// `YYYY-MM-DD` as days since 1970-01-01.
pub fn day_from_str(s: &str) -> Option<i64> {
    let s = s.get(..10)?;
    let y: i64 = s.get(..4)?.parse().ok()?;
    let m: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days_from_civil(y, m, d))
}

/// Days since 1970-01-01 as `YYYY-MM-DD`.
pub fn day_str(n: i64) -> String {
    let (y, m, d) = civil_from_days(n);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A day as "Tue 05 Jan".
pub fn day_words(n: i64) -> String {
    const WD: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MO: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (_, m, d) = civil_from_days(n);
    format!("{} {d:02} {}", WD[n.rem_euclid(7) as usize], MO[(m.clamp(1, 12) - 1) as usize])
}

fn plus_months(day: i64, months: i32) -> i64 {
    let (y, m, d) = civil_from_days(day);
    let (ny, nm, nd) = add_months(y, m, d, months);
    days_from_civil(ny, nm, nd)
}

// ---------------------------------------------------------------- money

/// An amount in minor units as he reads it: "₹1,299", "₹649.50",
/// "$20"; Indian grouping for rupees.
pub fn money(minor: i64, currency: &str) -> String {
    let neg = minor < 0;
    let minor = minor.abs();
    let (whole, frac) = (minor / 100, minor % 100);
    let digits = whole.to_string();
    let grouped = if currency == "INR" {
        indian_groups(&digits)
    } else {
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        out
    };
    let sign = match currency {
        "INR" => "₹",
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        _ => "",
    };
    let body = if frac == 0 { grouped } else { format!("{grouped}.{frac:02}") };
    let body = if sign.is_empty() { format!("{body} {currency}") } else { format!("{sign}{body}") };
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

fn indian_groups(digits: &str) -> String {
    if digits.len() <= 3 {
        return digits.to_string();
    }
    let (head, last3) = digits.split_at(digits.len() - 3);
    let mut parts: Vec<String> = Vec::new();
    let mut h = head.to_string();
    while h.len() > 2 {
        parts.insert(0, h[h.len() - 2..].to_string());
        h.truncate(h.len() - 2);
    }
    if !h.is_empty() {
        parts.insert(0, h);
    }
    format!("{},{last3}", parts.join(","))
}

fn currency_of(sym: &str) -> String {
    let s = sym.trim().to_ascii_lowercase();
    let s = s.trim_end_matches('.');
    match s {
        "₹" | "rs" | "inr" | "rupees" => "INR",
        "$" | "us$" | "usd" => "USD",
        "€" | "eur" => "EUR",
        "£" | "gbp" => "GBP",
        other => return other.to_ascii_uppercase(),
    }
    .to_string()
}

/// "1,234.50" as 123450.
fn minor_of(raw: &str) -> Option<i64> {
    let clean: String = raw.chars().filter(|c| c.is_ascii_digit() || *c == '.').collect();
    let (w, f) = clean.split_once('.').unwrap_or((&clean, ""));
    if w.is_empty() || w.len() > 12 {
        return None;
    }
    let whole: i64 = w.parse().ok()?;
    let frac: i64 = match f.len() {
        0 => 0,
        1 => f.parse::<i64>().ok()? * 10,
        _ => f[..2].parse().ok()?,
    };
    Some(whole * 100 + frac)
}

fn money_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(₹|\brs\.?|\binr\b|\bus\$|\busd\b|\$|€|\beur\b|£|\bgbp\b)\s*([0-9][0-9,]*(?:\.[0-9]{1,2})?)|\b([0-9][0-9,]*(?:\.[0-9]{1,2})?)\s*(inr|usd|eur|gbp|rupees)\b").unwrap()
    })
}

/// The first sum of money in `text`: (minor units, currency).
fn first_money(text: &str) -> Option<(i64, String)> {
    let c = money_re().captures(text)?;
    if let (Some(sym), Some(num)) = (c.get(1), c.get(2)) {
        return Some((minor_of(num.as_str())?, currency_of(sym.as_str())));
    }
    let (num, sym) = (c.get(3)?, c.get(4)?);
    Some((minor_of(num.as_str())?, currency_of(sym.as_str())))
}

/// The labelled amount in a bill's text, the label that best says what is
/// owed or was paid winning: "Total amount due" over "Minimum amount due".
fn labelled_amount(text: &str) -> Option<(i64, String)> {
    const LABELS: &[&str] = &[
        r"total\s+amount\s+due",
        r"total\s+due",
        r"net\s+amount\s+payable",
        r"total\s+payable",
        r"amount\s+payable",
        r"bill\s+amount",
        r"amount\s+due",
        r"premium\s+amount",
        r"premium\s+due",
        r"renewal\s+amount",
        r"amount\s+charged",
        r"amount\s+paid",
        r"total\s+paid",
        r"you\s+paid",
        r"grand\s+total",
        r"order\s+total",
        r"total",
        r"amount",
        r"price",
    ];
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| LABELS.iter().map(|l| Regex::new(&format!(r"(?i)\b{l}\b")).unwrap()).collect());
    for re in res {
        for m in re.find_iter(text) {
            let before = text[..m.start()].to_ascii_lowercase();
            let before = before.trim_end();
            if before.ends_with("minimum") || before.ends_with("min.") || before.ends_with("min") {
                continue;
            }
            let end = (m.end() + 80).min(text.len());
            let mut end = end;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let after = &text[m.end()..end];
            // the sum is on the label's own line or the next one
            let near: String = after.splitn(3, '\n').take(2).collect::<Vec<_>>().join("\n");
            if let Some(found) = first_money(&near) {
                return Some(found);
            }
        }
    }
    None
}

// ---------------------------------------------------------------- cards

fn card_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(?:\d[ -]?){12,18}\d\b").unwrap())
}

/// Any run of 13 to 19 digits (a card number, spaced or not) cut to its
/// last four.
pub fn mask_cards(text: &str) -> String {
    card_re()
        .replace_all(text, |c: &regex::Captures| {
            let digits: String = c[0].chars().filter(char::is_ascii_digit).collect();
            format!("•••• {}", &digits[digits.len() - 4..])
        })
        .into_owned()
}

/// The last four digits of the card a mail names, if it names one.
pub fn card_last4(text: &str) -> String {
    static MASKED: OnceLock<Regex> = OnceLock::new();
    static ENDING: OnceLock<Regex> = OnceLock::new();
    let ending =
        ENDING.get_or_init(|| Regex::new(r"(?i)\bending\s+(?:in|with)\s*[:\-]?\s*(?:[x*•]+\s*)?(\d{4})\b").unwrap());
    if let Some(c) = ending.captures(text) {
        return c[1].to_string();
    }
    let masked = MASKED.get_or_init(|| {
        Regex::new(r"(?i)(?:\d{4}[ -]?)?(?:[x*•]{2,}[ -]?){1,4}(?:[x*•\d]{0,4}[ -]?)?(\d{4})\b").unwrap()
    });
    if let Some(c) = masked.captures(text) {
        return c[1].to_string();
    }
    if let Some(m) = card_re().find(text) {
        let digits: String = m.as_str().chars().filter(char::is_ascii_digit).collect();
        return digits[digits.len() - 4..].to_string();
    }
    String::new()
}

// ---------------------------------------------------------------- senders

/// `true` when a rule's `need` words are met by the mail's subject and text.
fn need_met(rule: &Rule, subject: &str, text: &str) -> bool {
    if rule.need.is_empty() {
        return true;
    }
    let hay = format!("{subject}\n{text}").to_ascii_lowercase();
    rule.need.iter().any(|w| hay.contains(w))
}

/// The row a mail is from, by its sender's domain and, where a domain is
/// shared, the words it must carry.
pub fn rule_for_mail(from: &str, subject: &str, text: &str) -> Option<&'static Rule> {
    let d = itin::sender_domain(from);
    if d.is_empty() {
        return None;
    }
    RULES.iter().filter(|r| r.domains.iter().any(|b| itin::domain_is(&d, b))).find(|r| need_met(r, subject, text))
}

/// `true` when the sender's domain is any row's.
pub fn sender_known(from: &str) -> bool {
    let d = itin::sender_domain(from);
    !d.is_empty() && RULES.iter().any(|r| r.domains.iter().any(|b| itin::domain_is(&d, b)))
}

/// The row a company name (or a sender's name, or a subject) names.
pub fn rule_named(text: &str) -> Option<&'static Rule> {
    let low = text.to_ascii_lowercase();
    RULES.iter().find(|r| r.cues.iter().any(|c| has_word(&low, c)))
}

fn has_word(hay: &str, needle: &str) -> bool {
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

/// Whether a mail is worth reading for this, by its sender and subject.
pub fn looks_relevant(from: &str, subject: &str) -> bool {
    if sender_known(from) {
        return true;
    }
    let low = format!("{from} {subject}").to_ascii_lowercase();
    MAIL_CUES.iter().any(|c| low.contains(c))
}

// ---------------------------------------------------------------- reading

/// Whether a mail reads like a bill, a receipt or a renewal, by its
/// sender, subject and the start of its text.
fn reads_like_bill(mail: &Mail, text: &str) -> bool {
    let head: String = text.chars().take(2000).collect();
    let low = format!("{} {} {head}", mail.from, mail.subject).to_ascii_lowercase();
    MAIL_CUES.iter().any(|c| low.contains(c))
}

fn cycle_in_text(text: &str) -> Option<Cycle> {
    static Y: OnceLock<Regex> = OnceLock::new();
    static H: OnceLock<Regex> = OnceLock::new();
    static Q: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    static M: OnceLock<Regex> = OnceLock::new();
    let y = Y.get_or_init(|| {
        Regex::new(r"(?i)\b(?:yearly|annual(?:ly)?\s+(?:plan|membership|subscription|premium|renewal)|per\s+(?:year|annum)|/\s*(?:year|yr)\b|12[- ]months?\s+(?:plan|membership|subscription)|every\s+year|a\s+year)\b").unwrap()
    });
    let h =
        H.get_or_init(|| Regex::new(r"(?i)\b(?:half[- ]yearly|semi[- ]annual(?:ly)?|every\s+6\s+months)\b").unwrap());
    let q = Q.get_or_init(|| Regex::new(r"(?i)\b(?:quarterly|every\s+(?:3|three)\s+months)\b").unwrap());
    let b = B.get_or_init(|| Regex::new(r"(?i)\b(?:bi-?monthly|every\s+(?:2|two)\s+months)\b").unwrap());
    let m = M.get_or_init(|| {
        Regex::new(r"(?i)\b(?:monthly|per\s+month|/\s*(?:month|mo)\b|every\s+month|a\s+month|1[- ]month\s+(?:plan|membership|subscription))").unwrap()
    });
    if y.is_match(text) {
        Some(Cycle::Yearly)
    } else if h.is_match(text) {
        Some(Cycle::HalfYearly)
    } else if q.is_match(text) {
        Some(Cycle::Quarterly)
    } else if b.is_match(text) {
        Some(Cycle::TwoMonthly)
    } else if m.is_match(text) {
        Some(Cycle::Monthly)
    } else {
        None
    }
}

/// The day after a label, on the label's line: "Due date: 15 Jan 2027".
fn day_after(text: &str, labels: &'static str, mail_date: f64, zone: &str) -> Option<i64> {
    static CACHE: OnceLock<std::sync::Mutex<BTreeMap<&'static str, &'static Regex>>> = OnceLock::new();
    let re: &'static Regex = {
        let mut g = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        match g.get(labels) {
            Some(r) => r,
            None => {
                let r: &'static Regex =
                    Box::leak(Box::new(Regex::new(&format!(r"(?i)\b(?:{labels})\b\s*(?:is|on|:|-|–)?\s*")).ok()?));
                g.insert(labels, r);
                r
            }
        }
    };
    for m in re.find_iter(text) {
        let rest = &text[m.end()..];
        let line = rest.split('\n').next().unwrap_or("");
        let line: String = line.chars().take(48).collect();
        if let Some((t, _)) = itin::parse_loose(&line, mail_date, zone) {
            return Some(day_of(t, zone));
        }
    }
    None
}

const DUE_LABELS: &str = r"payment\s+due\s+date|due\s+date|due\s+on|due\s+by|pay\s+by|last\s+date\s+(?:for|of|to)\s+pay(?:ment)?|payment\s+due";
const RENEW_LABELS: &str = r"renews\s+on|will\s+renew\s+on|auto[- ]renews\s+on|renewal\s+date|next\s+billing\s+date|next\s+billing|next\s+payment\s+date|next\s+charge|next\s+renewal|valid\s+till|valid\s+until|expires\s+on|membership\s+renews\s+on|renews";

fn paid_in_text(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    [
        "payment received",
        "payment successful",
        "paid successfully",
        "thank you for your payment",
        "thanks for your payment",
        "we have received your payment",
        "has been charged",
        "you were charged",
        "amount charged",
        "amount paid",
        "receipt",
        "successfully renewed",
        "has been renewed",
    ]
    .iter()
    .any(|w| low.contains(w))
        && !low.contains("payment failed")
        && !low.contains("could not be charged")
        && !low.contains("was declined")
}

fn item_in_text(text: &str) -> String {
    static PLAN: OnceLock<Regex> = OnceLock::new();
    let re = PLAN.get_or_init(|| {
        Regex::new(r"(?im)^\s*(?:plan|subscription|product|item|pack)\s*[:\-]\s*([^\n]{2,50})$|\b((?:premium|standard|basic|mobile|individual|family|duo|student|super|pro|plus|personal)\s+plan)\b").unwrap()
    });
    re.captures(text)
        .and_then(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| mask_cards(m.as_str().trim()))
        .unwrap_or_default()
}

fn new_charge(mail: &Mail, zone: &str, found: Found) -> Charge {
    Charge {
        provider: String::new(),
        category: None,
        found,
        trust: Trust::Unknown,
        mail_id: mail.id.clone(),
        source: mail.source.clone(),
        sender: itin::bare_address(&mail.from),
        day: day_of(mail.date, zone),
        amount: None,
        currency: String::new(),
        due: None,
        renews: None,
        cycle: None,
        paid: false,
        item: String::new(),
        card: String::new(),
    }
}

/// Where a charge's sender stands: its own row's domain is trusted; a mail
/// that names a row (in its sender's name, subject or markup) from any
/// other domain is a lookalike.
fn settle_trust(c: &mut Charge, mail: &Mail, named: &str) {
    let own = rule_for_mail(&mail.from, &mail.subject, &mail.text);
    if let Some(r) = own {
        c.trust = Trust::Verified;
        if c.provider.is_empty() || rule_named(&c.provider).is_none_or(|n| std::ptr::eq(n, r)) {
            c.provider = r.name.to_string();
        }
        c.category = c.category.or(Some(r.category));
        return;
    }
    let display = mail.from.split('<').next().unwrap_or("");
    let names = rule_named(named).or_else(|| rule_named(display)).or_else(|| rule_named(&mail.subject));
    match names {
        Some(r) if !sender_known(&mail.from) => {
            c.trust = Trust::Lookalike;
            if c.provider.is_empty() {
                c.provider = r.name.to_string();
            }
            c.category = c.category.or(Some(r.category));
        }
        _ => c.trust = Trust::Unknown,
    }
}

fn invoice_in(v: &Value, out: &mut Vec<Value>, depth: usize) {
    if depth > 5 {
        return;
    }
    match v {
        Value::Array(a) => a.iter().for_each(|x| invoice_in(x, out, depth + 1)),
        Value::Object(o) => {
            let ty = match o.get("@type") {
                Some(Value::String(s)) => vec![s.clone()],
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                _ => Vec::new(),
            };
            if ty.iter().any(|t| t.rsplit(['/', '#', ':']).next() == Some("Invoice")) {
                out.push(v.clone());
            }
            if let Some(g) = o.get("@graph") {
                invoice_in(g, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn name_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Object(o) => o.get("name").map(name_of).unwrap_or_default(),
        Value::Array(a) => a.first().map(name_of).unwrap_or_default(),
        _ => String::new(),
    }
}

fn price_of(v: &Value) -> Option<(i64, String)> {
    let v = match v {
        Value::Array(a) => a.first()?,
        other => other,
    };
    match v {
        Value::Number(n) => Some((((n.as_f64()?) * 100.0).round() as i64, String::new())),
        Value::String(s) => first_money(s).or_else(|| minor_of(s).map(|m| (m, String::new()))),
        Value::Object(o) => {
            let raw = o.get("price").or_else(|| o.get("value")).or_else(|| o.get("amount"))?;
            let minor = match raw {
                Value::Number(n) => ((n.as_f64()?) * 100.0).round() as i64,
                Value::String(s) => minor_of(s)?,
                _ => return None,
            };
            let cur = o
                .get("priceCurrency")
                .or_else(|| o.get("currency"))
                .and_then(Value::as_str)
                .map(currency_of)
                .unwrap_or_default();
            Some((minor, cur))
        }
        _ => None,
    }
}

fn from_invoice(inv: &Value, mail: &Mail, zone: &str) -> Charge {
    let mut c = new_charge(mail, zone, Found::JsonLd);
    c.provider = inv.get("provider").or_else(|| inv.get("seller")).map(name_of).unwrap_or_default();
    if let Some((m, cur)) = inv.get("totalPaymentDue").and_then(price_of) {
        c.amount = Some(m);
        c.currency = cur;
    } else if let Some((m, cur)) = inv.get("minimumPaymentDue").and_then(price_of) {
        c.amount = Some(m);
        c.currency = cur;
    }
    if c.currency.is_empty() {
        c.currency = "INR".into();
    }
    if let Some(d) = inv.get("paymentDueDate").or_else(|| inv.get("paymentDue")).and_then(Value::as_str) {
        if let Some((t, _)) = itin::parse_iso(d, zone).or_else(|| itin::parse_loose(d, mail.date, zone)) {
            c.due = Some(day_of(t, zone));
        }
    }
    if let Some(p) = inv.get("billingPeriod").and_then(Value::as_str) {
        c.cycle = Cycle::from_iso(p);
    }
    let status = inv.get("paymentStatus").map(name_of).unwrap_or_default().to_ascii_lowercase();
    c.paid = status.contains("complete") || status.contains("paid") && !status.contains("due");
    let account = inv.get("accountId").map(name_of).unwrap_or_default();
    c.card = card_last4(&account);
    c.item = inv
        .get("referencesOrder")
        .and_then(|o| o.get("orderedItem").or_else(|| o.get("description")))
        .map(name_of)
        .or_else(|| inv.get("description").map(name_of))
        .map(|s| mask_cards(&s))
        .unwrap_or_default();
    c
}

/// The charge in one mail, if it holds one. Markup first, then the text by
/// the table: by the sender's row or, failing that, by the company the
/// mail names (then a lookalike). A mail with neither an amount nor a due
/// day holds no charge.
pub fn extract(mail: &Mail, zone: &str) -> Option<Charge> {
    let mut invoices = Vec::new();
    for block in itin::json_ld_blocks(&mail.html) {
        invoice_in(&block, &mut invoices, 0);
    }
    let text =
        if mail.text.trim().is_empty() { crate::google::gmail::html_to_text(&mail.html) } else { mail.text.clone() };
    if let Some(inv) = invoices.first() {
        let mut c = from_invoice(inv, mail, zone);
        let named = c.provider.clone();
        settle_trust(&mut c, mail, &named);
        if c.cycle.is_none() {
            c.cycle = cycle_in_text(&text);
        }
        if c.renews.is_none() {
            c.renews = day_after(&text, RENEW_LABELS, mail.date, zone);
        }
        if c.card.is_empty() && c.category == Some(Category::CreditCard) {
            c.card = card_last4(&text);
        }
        if c.provider.is_empty() {
            c.provider = itin::sender_domain(&mail.from);
        }
        return (c.amount.is_some() || c.due.is_some()).then_some(c);
    }
    let own = rule_for_mail(&mail.from, &mail.subject, &text);
    let display = mail.from.split('<').next().unwrap_or("");
    let named = rule_named(display).or_else(|| rule_named(&mail.subject));
    // A known sender's mail that is not one of its bills (a bank's alert,
    // a newsletter) is not read; a lookalike must still read like a bill.
    if own.is_none() && (sender_known(&mail.from) || !reads_like_bill(mail, &text)) {
        return None;
    }
    let rule = own.or(named)?;
    let mut c = new_charge(mail, zone, Found::Text);
    c.provider = rule.name.to_string();
    c.category = Some(rule.category);
    settle_trust(&mut c, mail, "");
    let subject_and_text = format!("{}\n{text}", mail.subject);
    if let Some((m, cur)) = labelled_amount(&text).or_else(|| first_money(&subject_and_text)) {
        c.amount = Some(m);
        c.currency = cur;
    }
    c.due = day_after(&text, DUE_LABELS, mail.date, zone);
    c.renews = day_after(&text, RENEW_LABELS, mail.date, zone);
    c.cycle = cycle_in_text(&subject_and_text);
    c.paid = paid_in_text(&subject_and_text) && !text.to_ascii_lowercase().contains("amount due");
    c.item = item_in_text(&text);
    if rule.category == Category::CreditCard {
        c.card = card_last4(&subject_and_text);
    }
    (c.amount.is_some() || c.due.is_some() || c.renews.is_some()).then_some(c)
}

// ---------------------------------------------------------------- putting together

fn group_key(c: &Charge) -> String {
    format!(
        "{}|{}|{}|{:?}",
        c.provider.to_ascii_lowercase(),
        c.card,
        if c.category == Some(Category::AppStore) { c.item.to_ascii_lowercase() } else { String::new() },
        c.trust == Trust::Lookalike
    )
}

/// The day a charge stands for: the day it is due when the mail says,
/// else the mail's own day.
fn anchor(c: &Charge) -> i64 {
    c.due.unwrap_or(c.day)
}

/// Charges put together into bills, as of `today` (his day). The charges of
/// one company within ten days of each other (a bill, then its receipt) are
/// one; the gaps between those give the cycle.
pub fn bills(charges: Vec<Charge>, today: i64) -> Vec<Bill> {
    let mut groups: BTreeMap<String, Vec<Charge>> = BTreeMap::new();
    for c in charges {
        groups.entry(group_key(&c)).or_default().push(c);
    }
    let mut out = Vec::new();
    for (_, mut cs) in groups {
        cs.sort_by_key(anchor);
        // one billing event per cluster; the newest mail in it speaks for it
        let mut clusters: Vec<Vec<Charge>> = Vec::new();
        for c in cs {
            match clusters.last_mut() {
                Some(last) if anchor(&c) - anchor(last.last().unwrap()) <= 10 => last.push(c),
                _ => clusters.push(vec![c]),
            }
        }
        let anchors: Vec<i64> = clusters.iter().map(|cl| cl.iter().map(anchor).min().unwrap_or(0)).collect();
        let mut gaps: Vec<i64> = anchors.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort_unstable();
        let newest = clusters.last().cloned().unwrap_or_default();
        let pick = |f: &dyn Fn(&Charge) -> bool| newest.iter().rev().find(|c| f(c)).cloned();
        let head = newest.iter().max_by_key(|c| c.day).cloned().unwrap();
        let amount_from = pick(&|c| c.amount.is_some());
        let told = clusters.iter().rev().flat_map(|cl| cl.iter().rev()).find_map(|c| c.cycle);
        let rule = rule_named(&head.provider);
        let (cycle, cycle_from) = if let Some(c) = gaps.get(gaps.len() / 2).and_then(|g| Cycle::from_gap(*g)) {
            (Some(c), Some(CycleFrom::Charges))
        } else if let Some(c) = told {
            (Some(c), Some(CycleFrom::Mail))
        } else if let Some(c) = rule.filter(|_| head.trust == Trust::Verified).and_then(|r| r.usual) {
            (Some(c), Some(CycleFrom::Usual))
        } else {
            (None, None)
        };
        let paid = newest.iter().any(|c| c.paid);
        let due = pick(&|c| c.due.is_some()).and_then(|c| c.due);
        let renews = pick(&|c| c.renews.is_some()).and_then(|c| c.renews);
        let base = anchors.last().copied().unwrap_or(head.day);
        let (next, from_mail) = match (due, renews) {
            (Some(d), _) if d >= today && !paid => (Some(d), true),
            (_, Some(r)) if r >= today => (Some(r), true),
            _ => match cycle {
                Some(cy) => {
                    let mut k = 1;
                    let mut n = plus_months(base, cy.months());
                    while n < today && k < 60 {
                        k += 1;
                        n = plus_months(base, cy.months() * k);
                    }
                    (Some(n), false)
                }
                None => (None, false),
            },
        };
        out.push(Bill {
            provider: head.provider.clone(),
            category: head.category,
            trust: if clusters.iter().flatten().any(|c| c.trust == Trust::Verified) {
                Trust::Verified
            } else {
                head.trust
            },
            item: pick(&|c| !c.item.is_empty()).map(|c| c.item).unwrap_or_default(),
            card: head.card.clone(),
            amount: amount_from.as_ref().and_then(|c| c.amount),
            currency: amount_from.map(|c| c.currency).unwrap_or_default(),
            cycle,
            cycle_from,
            charges: clusters.len(),
            last: head.day,
            last_paid: paid,
            next,
            next_from_mail: from_mail,
            mail_id: head.mail_id.clone(),
            source: head.source.clone(),
            sender: head.sender.clone(),
        });
    }
    out.sort_by(|a, b| a.next.unwrap_or(i64::MAX).cmp(&b.next.unwrap_or(i64::MAX)).then(a.provider.cmp(&b.provider)));
    out
}

/// What he pays a month, per currency: (subscriptions, every bill), each a
/// map of currency to minor units. Only trusted bills with an amount and a
/// cycle count; card statements never do (they are what he spent, not a
/// bill of their own). `left_out` names the rest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    pub subscriptions: BTreeMap<String, i64>,
    pub all: BTreeMap<String, i64>,
    pub left_out: Vec<String>,
}

pub fn monthly_totals(bills: &[Bill]) -> Totals {
    let mut t = Totals::default();
    for b in bills {
        if b.trust != Trust::Verified || b.category == Some(Category::CreditCard) {
            continue;
        }
        match b.per_month() {
            Some(m) => {
                *t.all.entry(b.currency.clone()).or_default() += m;
                if b.category.is_some_and(Category::is_subscription) {
                    *t.subscriptions.entry(b.currency.clone()).or_default() += m;
                }
            }
            None => t.left_out.push(b.provider.clone()),
        }
    }
    t
}

/// A total as words: "₹1,248" or "₹1,248 and $20" (currencies never added).
pub fn total_words(m: &BTreeMap<String, i64>) -> String {
    let parts: Vec<String> = m.iter().map(|(c, v)| money(*v, c)).collect();
    if parts.is_empty() {
        "nothing".to_string()
    } else {
        parts.join(" and ")
    }
}

/// His mails in one folder of his own mailbox that may hold bills, since
/// `since`: the newest 400 headers are looked at, at most `limit` read.
pub async fn imap_bill_mails(
    transport: &mut dyn crate::imap::ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
    since: f64,
    limit: usize,
) -> Result<Vec<Mail>, String> {
    itin::imap_mails_where(transport, user, password, folder, since, limit, 400, &looks_relevant).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const IST: &str = "Asia/Kolkata";

    fn at(iso: &str) -> f64 {
        chrono::DateTime::parse_from_rfc3339(iso).unwrap().timestamp() as f64
    }

    fn mail(id: &str, from: &str, subject: &str, date: &str, text: &str, html: &str) -> Mail {
        Mail {
            id: id.into(),
            source: "Gmail".into(),
            from: from.into(),
            subject: subject.into(),
            date: at(date),
            html: html.into(),
            text: text.into(),
        }
    }

    fn d(s: &str) -> i64 {
        day_from_str(s).unwrap()
    }

    fn netflix(id: &str, date: &str) -> Mail {
        mail(
            id,
            "Netflix <info@mailer.netflix.com>",
            "Your Netflix receipt",
            date,
            "Thanks for your payment.\nPlan: Standard plan\nAmount charged: ₹499.00\nYour membership is billed monthly.",
            "",
        )
    }

    #[test]
    fn three_netflix_receipts_make_a_monthly_bill_with_its_next_date() {
        let mails = [
            netflix("n1", "2026-10-05T09:00:00+05:30"),
            netflix("n2", "2026-11-05T09:00:00+05:30"),
            netflix("n3", "2026-12-05T09:00:00+05:30"),
        ];
        let charges: Vec<Charge> = mails.iter().filter_map(|m| extract(m, IST)).collect();
        assert_eq!(charges.len(), 3);
        let b = bills(charges, d("2027-01-02"));
        assert_eq!(b.len(), 1, "{b:?}");
        let n = &b[0];
        assert_eq!(n.provider, "Netflix");
        assert_eq!(n.trust, Trust::Verified);
        assert_eq!(n.amount, Some(49_900));
        assert_eq!(n.currency, "INR");
        assert_eq!((n.cycle, n.cycle_from), (Some(Cycle::Monthly), Some(CycleFrom::Charges)));
        assert_eq!(n.charges, 3);
        assert_eq!(n.last, d("2026-12-05"));
        assert_eq!(n.next, Some(d("2027-01-05")));
        assert!(!n.next_from_mail);
        assert_eq!(n.mail_id, "n3");
        assert_eq!(n.item, "Standard plan");
        assert_eq!(monthly_totals(&b).subscriptions.get("INR"), Some(&49_900));
    }

    #[test]
    fn an_airtel_bill_gives_its_amount_and_due_date() {
        let m = mail(
            "a1",
            "Airtel <ebill@airtel.in>",
            "Your Airtel Postpaid bill for December",
            "2026-12-20T10:00:00+05:30",
            "Dear customer,\nBill amount: Rs. 799.00\nDue date: 08-Jan-2027\nPay by the due date to avoid late fees.",
            "",
        );
        let c = extract(&m, IST).expect("a charge");
        assert_eq!((c.amount, c.currency.as_str()), (Some(79_900), "INR"));
        assert_eq!(c.due, Some(d("2027-01-08")));
        assert!(!c.paid);
        let b = bills(vec![c], d("2027-01-02"));
        assert_eq!(b[0].next, Some(d("2027-01-08")));
        assert!(b[0].next_from_mail);
        assert_eq!((b[0].cycle, b[0].cycle_from), (Some(Cycle::Monthly), Some(CycleFrom::Usual)));
    }

    #[test]
    fn a_card_statement_keeps_the_total_due_and_only_the_last_four_digits() {
        let m = mail(
            "h1",
            "HDFC Bank <emailstatements.cards@hdfcbank.net>",
            "Your HDFC Bank Credit Card Statement for December 2026",
            "2026-12-18T08:00:00+05:30",
            "Card number: 4321 8765 1234 5678\nStatement date: 16/12/2026\nMinimum amount due: Rs. 1,250.00\nTotal amount due: Rs. 24,875.50\nPayment due date: 05/01/2027",
            "",
        );
        let c = extract(&m, IST).expect("a charge");
        assert_eq!(c.amount, Some(2_487_550), "the total due, not the minimum");
        assert_eq!(c.card, "5678");
        assert_eq!(c.due, Some(d("2027-01-05")));
        assert_eq!(c.category, Some(Category::CreditCard));
        let b = bills(vec![c], d("2027-01-02"));
        // what he spent is not a bill of its own
        assert!(monthly_totals(&b).all.is_empty());
        assert_eq!(money(2_487_550, "INR"), "₹24,875.50");
        assert_eq!(mask_cards("card 4321 8765 1234 5678 used"), "card •••• 5678 used");
        assert_eq!(card_last4("Card ending in 9012"), "9012");
        assert_eq!(card_last4("XXXX XXXX XXXX 3456"), "3456");
    }

    #[test]
    fn a_yearly_renewal_is_a_twelfth_of_itself_a_month() {
        let m = mail(
            "p1",
            "Amazon.in <auto-confirm@amazon.in>",
            "Your Prime membership has been renewed",
            "2026-03-14T12:00:00+05:30",
            "Your Amazon Prime annual membership has been renewed.\nAmount charged: ₹1,499.00\nYour membership renews on 14 March 2027.",
            "",
        );
        let c = extract(&m, IST).expect("a charge");
        assert_eq!(c.cycle, Some(Cycle::Yearly));
        assert_eq!(c.renews, Some(d("2027-03-14")));
        let b = bills(vec![c], d("2027-01-02"));
        assert_eq!(b[0].provider, "Amazon Prime");
        assert_eq!(b[0].next, Some(d("2027-03-14")));
        assert_eq!(b[0].per_month(), Some(12_492));
        assert_eq!(monthly_totals(&b).subscriptions.get("INR"), Some(&12_492));
    }

    #[test]
    fn a_lookalike_sender_is_flagged_and_never_counted() {
        let m = mail(
            "x1",
            "Netflix <billing@netflix-account-help.com>",
            "Your Netflix payment failed - update your card",
            "2026-12-28T09:00:00+05:30",
            "Your membership is on hold. Amount due: ₹649. Update your payment details at the link below.",
            "",
        );
        let c = extract(&m, IST).expect("listed, flagged");
        assert_eq!(c.trust, Trust::Lookalike);
        assert_eq!(c.provider, "Netflix");
        let b = bills(vec![c], d("2027-01-02"));
        assert_eq!(b[0].trust, Trust::Lookalike);
        assert_eq!(b[0].cycle, None, "nothing about a lookalike is assumed");
        assert!(monthly_totals(&b).all.is_empty());
        // a subdomain trick is no better
        assert!(rule_for_mail("a@netflix.com.evil.io", "receipt", "").is_none());
        assert!(rule_for_mail("a@mailer.netflix.com", "receipt", "").is_some());
    }

    #[test]
    fn an_invoice_in_json_ld_is_read_before_the_text() {
        let ld = json!({
            "@context": "https://schema.org",
            "@type": "Invoice",
            "provider": {"@type": "Organization", "name": "ACT Fibernet"},
            "accountId": "ACT-55501",
            "totalPaymentDue": {"@type": "PriceSpecification", "price": 1178.82, "priceCurrency": "INR"},
            "paymentDueDate": "2027-01-10",
            "paymentStatus": "https://schema.org/PaymentDue",
            "billingPeriod": "P1M",
            "url": "https://pay.example.invalid/x"
        });
        let html = format!(r#"<html><script type="application/ld+json">{ld}</script><p>Total Rs 9,999</p></html>"#);
        let m = mail("i1", "ACT Fibernet <billing@actcorp.in>", "Your bill", "2026-12-26T10:00:00+05:30", "", &html);
        let c = extract(&m, IST).expect("a charge");
        assert_eq!(c.found, Found::JsonLd);
        assert_eq!((c.amount, c.currency.as_str()), (Some(117_882), "INR"));
        assert_eq!(c.due, Some(d("2027-01-10")));
        assert_eq!(c.cycle, Some(Cycle::Monthly));
        assert_eq!(c.trust, Trust::Verified);
        assert!(!c.paid);
        // markup naming a company from someone else's domain is a lookalike
        let fake = mail("i2", "Billing <bill@act-fibre-pay.in>", "Your bill", "2026-12-26T10:00:00+05:30", "", &html);
        assert_eq!(extract(&fake, IST).unwrap().trust, Trust::Lookalike);
    }

    #[test]
    fn rupees_are_grouped_the_indian_way() {
        assert_eq!(money(12_345_600, "INR"), "₹1,23,456");
        assert_eq!(money(64_950, "INR"), "₹649.50");
        assert_eq!(money(2_000, "USD"), "$20");
        assert_eq!(day_words(d("2027-01-05")), "Tue 05 Jan");
    }

    /// A year of mail holds far more than a week's: the newest 400 headers
    /// are looked at (the trips reader looks at 80), read-only.
    #[tokio::test]
    async fn a_year_of_headers_is_looked_at_without_changing_anything() {
        struct Log(Vec<String>);
        #[async_trait::async_trait]
        impl crate::imap::ImapTransport for Log {
            async fn run_command(&mut self, _tag: &str, cmd: &str) -> Result<Vec<String>, String> {
                self.0.push(cmd.to_string());
                Ok(if cmd.starts_with("SEARCH") {
                    vec![format!("* SEARCH {}", (1..=500).map(|n| n.to_string()).collect::<Vec<_>>().join(" "))]
                } else {
                    Vec::new()
                })
            }
        }
        let mut t = Log(Vec::new());
        let got = imap_bill_mails(&mut t, "me@example.com", "made-up", "INBOX", at("2026-01-02T00:00:00+05:30"), 60)
            .await
            .unwrap();
        assert!(got.is_empty());
        let fetch = t.0.iter().find(|c| c.starts_with("FETCH ")).expect("a header fetch");
        let set = fetch.trim_start_matches("FETCH ").split(' ').next().unwrap();
        let ids: Vec<&str> = set.split(',').collect();
        assert_eq!((ids.len(), ids[0], ids[399]), (400, "500", "101"), "{fetch}");
        assert!(fetch.contains("BODY.PEEK[HEADER.FIELDS"), "{fetch}");
        assert!(t.0.iter().all(|c| !c.starts_with("SELECT") && !c.starts_with("STORE")), "{:?}", t.0);
    }

    #[test]
    fn a_mail_that_is_not_a_bill_holds_no_charge() {
        let m = mail(
            "z",
            "Netflix <info@mailer.netflix.com>",
            "New on Netflix this week",
            "2026-12-01T09:00:00+05:30",
            "Watch the new season now.",
            "",
        );
        assert!(extract(&m, IST).is_none());
        // a bank mail that is not a card statement is not read as one
        let otp = mail(
            "o",
            "HDFC Bank <alerts@hdfcbank.net>",
            "Transaction alert",
            "2026-12-01T09:00:00+05:30",
            "Rs. 500.00 was spent on your card.",
            "",
        );
        assert!(extract(&otp, IST).is_none());
    }
}
