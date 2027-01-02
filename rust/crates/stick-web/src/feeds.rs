//! RSS 2.0 (and RSS 1.0), Atom and JSON Feed, read into one shape; and the
//! feed a site's page points to with `<link rel="alternate">`. Titles and
//! summaries are someone else's words: the caller shows them as outside text.

use regex::Regex;
use std::sync::OnceLock;

/// Past this many items the rest of a feed is not read.
pub const MAX_ITEMS: usize = 100;
/// A summary is clipped to this many characters.
pub const SUMMARY_CHARS: usize = 280;
/// Where a site keeps its feed when its page does not say.
pub const COMMON_FEED_PATHS: &[&str] = &["/feed.xml", "/atom.xml", "/rss.xml", "/index.xml", "/feed", "/rss"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedItem {
    /// The feed's own id for it (guid, id), else its link, else its title.
    pub id: String,
    pub title: String,
    pub link: String,
    pub summary: String,
    /// Unix seconds, when the feed dates it.
    pub published: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedFeed {
    /// "rss", "atom" or "json".
    pub kind: String,
    pub title: String,
    /// The site the feed is for, when it says.
    pub site: String,
    pub items: Vec<FeedItem>,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// XML's five letters and numbered ones, decoded.
fn unescape(s: &str) -> String {
    static ENT: OnceLock<Regex> = OnceLock::new();
    re(&ENT, r"&(#x[0-9a-fA-F]+|#[0-9]+|amp|lt|gt|quot|apos|nbsp);")
        .replace_all(s, |c: &regex::Captures| {
            let e = &c[1];
            match e {
                "amp" => "&".to_string(),
                "lt" => "<".to_string(),
                "gt" => ">".to_string(),
                "quot" => "\"".to_string(),
                "apos" => "'".to_string(),
                "nbsp" => " ".to_string(),
                _ if e.starts_with("#x") => {
                    u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32).map(String::from).unwrap_or_default()
                }
                _ => e[1..].parse::<u32>().ok().and_then(char::from_u32).map(String::from).unwrap_or_default(),
            }
        })
        .into_owned()
}

/// An element's text: CDATA kept as is, the rest unescaped.
fn xml_text(raw: &str) -> String {
    static CDATA: OnceLock<Regex> = OnceLock::new();
    let r = re(&CDATA, r"(?s)<!\[CDATA\[(.*?)\]\]>");
    let mut out = String::new();
    let mut last = 0;
    for m in r.captures_iter(raw) {
        let whole = m.get(0).unwrap();
        out.push_str(&unescape(&raw[last..whole.start()]));
        out.push_str(&m[1]);
        last = whole.end();
    }
    out.push_str(&unescape(&raw[last..]));
    out
}

/// HTML (a summary, an escaped title) as one line of plain words.
fn plain(html: &str) -> String {
    let text = if html.contains('<') { crate::webread::page_text(html) } else { html.to_string() };
    unescape(&text).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(s: &str, most: usize) -> String {
    if s.chars().count() <= most {
        return s.to_string();
    }
    let cut: String = s.chars().take(most).collect();
    format!("{}…", cut.trim_end())
}

/// The value of one attribute in a tag's text, or "".
fn attr(tag: &str, name: &str) -> String {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    for c in re(&ATTR, r#"(?s)([\w:.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).captures_iter(tag) {
        if c[1].eq_ignore_ascii_case(name) {
            return unescape(c.get(2).or_else(|| c.get(3)).map_or("", |m| m.as_str()));
        }
    }
    String::new()
}

/// Each `<name ...>...</name>` (or `<name .../>`) in `xml`: (attributes, inner).
fn elements(xml: &str, name: &str) -> Vec<(String, String)> {
    let n = regex::escape(name);
    let Ok(r) = Regex::new(&format!(r"(?is)<{n}(\s[^>]*?)?(?:/>|>(.*?)</{n}\s*>)")) else {
        return Vec::new();
    };
    r.captures_iter(xml)
        .map(|c| (c.get(1).map_or("", |m| m.as_str()).to_string(), c.get(2).map_or("", |m| m.as_str()).to_string()))
        .collect()
}

/// The text of the first child named one of `names` that has any.
fn child(xml: &str, names: &[&str]) -> String {
    for name in names {
        for (_, inner) in elements(xml, name) {
            let t = xml_text(&inner);
            if !t.trim().is_empty() {
                return t.trim().to_string();
            }
        }
    }
    String::new()
}

/// Unix seconds from an RSS (RFC 2822) or Atom / JSON Feed (RFC 3339) date.
pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp());
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc2822(s) {
        return Some(d.timestamp());
    }
    // "2026-12-30" alone, or RFC 2822 with a zone name chrono does not know
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d") {
        return d.and_hms_opt(0, 0, 0).map(|t| t.and_utc().timestamp());
    }
    let cut = s.rsplit_once(' ').map(|(head, _)| format!("{head} +0000"))?;
    chrono::DateTime::parse_from_rfc2822(&cut).ok().map(|d| d.timestamp())
}

fn item_of(id: String, title: String, link: String, summary: String, date: &str) -> FeedItem {
    let title = clip(&plain(&title), 300);
    let summary = clip(&plain(&summary), SUMMARY_CHARS);
    let id = [id, link.clone(), title.clone()].into_iter().map(|s| s.trim().to_string()).find(|s| !s.is_empty());
    FeedItem { id: id.unwrap_or_default(), title, link: link.trim().to_string(), summary, published: parse_date(date) }
}

fn parse_rss(xml: &str) -> ParsedFeed {
    let head = xml.find("<item").map_or(xml, |i| &xml[..i]);
    let items = elements(xml, "item")
        .into_iter()
        .take(MAX_ITEMS)
        .map(|(_, it)| {
            let mut link = child(&it, &["link"]);
            if link.is_empty() {
                link = elements(&it, "link").first().map(|(a, _)| attr(a, "href")).unwrap_or_default();
            }
            item_of(
                child(&it, &["guid"]),
                child(&it, &["title"]),
                link,
                child(&it, &["description", "content:encoded"]),
                &child(&it, &["pubDate", "dc:date", "published", "updated"]),
            )
        })
        .filter(|i| !i.id.is_empty())
        .collect();
    ParsedFeed { kind: "rss".into(), title: plain(&child(head, &["title"])), site: child(head, &["link"]), items }
}

/// An Atom link's address: the `alternate` one (or one with no rel).
fn atom_link(xml: &str) -> String {
    let links = elements(xml, "link");
    links
        .iter()
        .find(|(a, _)| matches!(attr(a, "rel").as_str(), "" | "alternate"))
        .or_else(|| links.first())
        .map(|(a, _)| attr(a, "href"))
        .unwrap_or_default()
}

fn parse_atom(xml: &str) -> ParsedFeed {
    let head = xml.find("<entry").map_or(xml, |i| &xml[..i]);
    let items = elements(xml, "entry")
        .into_iter()
        .take(MAX_ITEMS)
        .map(|(_, e)| {
            item_of(
                child(&e, &["id"]),
                child(&e, &["title"]),
                atom_link(&e),
                child(&e, &["summary", "content"]),
                &child(&e, &["published", "updated"]),
            )
        })
        .filter(|i| !i.id.is_empty())
        .collect();
    ParsedFeed { kind: "atom".into(), title: plain(&child(head, &["title"])), site: atom_link(head), items }
}

fn parse_json(body: &str) -> Option<ParsedFeed> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if !v.get("version").and_then(|x| x.as_str()).is_some_and(|s| s.contains("jsonfeed")) {
        return None;
    }
    let s = |x: &serde_json::Value, k: &str| x.get(k).and_then(|y| y.as_str()).unwrap_or("").to_string();
    let items = v
        .get("items")
        .and_then(|i| i.as_array())
        .map(|arr| {
            arr.iter()
                .take(MAX_ITEMS)
                .map(|it| {
                    let id = it.get("id").map(|i| i.as_str().map(str::to_string).unwrap_or_else(|| i.to_string()));
                    let summary = [s(it, "summary"), s(it, "content_text"), s(it, "content_html")]
                        .into_iter()
                        .find(|t| !t.trim().is_empty())
                        .unwrap_or_default();
                    let link = [s(it, "url"), s(it, "external_url")].into_iter().find(|t| !t.is_empty());
                    item_of(
                        id.unwrap_or_default(),
                        s(it, "title"),
                        link.unwrap_or_default(),
                        summary,
                        &[s(it, "date_published"), s(it, "date_modified")]
                            .into_iter()
                            .find(|d| !d.trim().is_empty())
                            .unwrap_or_default(),
                    )
                })
                .filter(|i| !i.id.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Some(ParsedFeed { kind: "json".into(), title: s(&v, "title"), site: s(&v, "home_page_url"), items })
}

/// The feed in `body`, or `None` when it is not RSS, Atom or JSON Feed.
pub fn parse_feed(body: &str) -> Option<ParsedFeed> {
    let t = body.trim_start_matches('\u{feff}').trim_start();
    if t.starts_with('{') {
        return parse_json(t);
    }
    let head: String = t.chars().take(2000).collect::<String>().to_ascii_lowercase();
    if head.contains("<html") && !head.contains("<rss") && !head.contains("<feed") {
        return None;
    }
    if head.contains("<rss") || head.contains("<rdf:rdf") {
        return Some(parse_rss(t));
    }
    if head.contains("<feed") {
        return Some(parse_atom(t));
    }
    None
}

/// The feeds a web page names in its `<link rel="alternate">` tags, as
/// whole addresses.
pub fn discover_feed_links(html: &str, base: &str) -> Vec<String> {
    static LINK: OnceLock<Regex> = OnceLock::new();
    let base = url::Url::parse(base).ok();
    let mut out = Vec::new();
    for c in re(&LINK, r"(?is)<link\b([^>]*)>").captures_iter(html) {
        let tag = &c[1];
        let rel = attr(tag, "rel").to_ascii_lowercase();
        let kind = attr(tag, "type").to_ascii_lowercase();
        if !rel.split_whitespace().any(|r| r == "alternate") {
            continue;
        }
        if !["application/rss+xml", "application/atom+xml", "application/feed+json", "application/json"]
            .iter()
            .any(|k| kind.starts_with(k))
        {
            continue;
        }
        let href = attr(tag, "href");
        let full = match &base {
            Some(b) => b.join(href.trim()).map(|u| u.to_string()).unwrap_or_default(),
            None => href,
        };
        if full.starts_with("http") && !out.contains(&full) {
            out.push(full);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_in_either_shape_are_read() {
        assert_eq!(parse_date("Wed, 30 Dec 2026 08:00:00 GMT"), Some(1_798_617_600));
        assert_eq!(parse_date("2026-12-30T08:00:00Z"), Some(1_798_617_600));
        assert_eq!(parse_date("2026-12-30T13:30:00+05:30"), Some(1_798_617_600));
        assert!(parse_date("Wed, 30 Dec 2026 08:00:00 XYZ").is_some());
        assert_eq!(parse_date("soon"), None);
    }
}
