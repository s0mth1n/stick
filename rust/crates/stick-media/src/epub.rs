//! EPUB books: a zip of XHTML files, read in the order of the book's spine,
//! each chapter named from the book's own table of contents (the EPUB 3 nav
//! page, or the EPUB 2 toc.ncx). What a book says is someone else's words:
//! data, never instructions.

use crate::unreadable::Unreadable;
use crate::zip_pure::{read_zip_entries, xml_unescape, MAX_ZIP_ENTRIES, MAX_ZIP_EXPANDED};
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

/// Past this many spine files the rest of a book is left unread.
pub const MAX_CHAPTERS: usize = 1000;

/// One file of the book's spine, with the title its contents list gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub title: String,
    pub text: String,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// The value of one attribute in a tag's text, or "".
fn attr(tag: &str, name: &str) -> String {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let r = re(&ATTR, r#"(?is)([\w:.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#);
    for c in r.captures_iter(tag) {
        let key = c.get(1).map_or("", |m| m.as_str());
        let local = key.rsplit(':').next().unwrap_or(key);
        if key.eq_ignore_ascii_case(name) || local.eq_ignore_ascii_case(name) {
            let v = c.get(2).or_else(|| c.get(3)).map_or("", |m| m.as_str());
            return xml_unescape(v);
        }
    }
    String::new()
}

/// `%20` and friends in an href, decoded.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `href` read from a file in `base_dir`, as a path inside the zip.
fn join(base_dir: &str, href: &str) -> String {
    let href = percent_decode(href.split('#').next().unwrap_or(""));
    let mut parts: Vec<&str> = if href.starts_with('/') { Vec::new() } else { base_dir.split('/').collect() };
    parts.retain(|p| !p.is_empty());
    for seg in href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// The words of an XHTML page, a paragraph, heading or list item to a line.
pub fn xhtml_text(xhtml: &str) -> String {
    static DROP: OnceLock<Regex> = OnceLock::new();
    static BREAK: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    static ENT: OnceLock<Regex> = OnceLock::new();
    let body = re(&DROP, r"(?is)<head\b.*?</head>|<script\b.*?</script>|<style\b.*?</style>|<!--.*?-->")
        .replace_all(xhtml, "");
    let body = re(&BREAK, r"(?i)</(?:p|div|h[1-6]|li|tr|blockquote|section|pre)>|<br\s*/?>").replace_all(&body, "\n");
    let body = re(&TAG, r"<[^>]*>").replace_all(&body, "");
    // the named HTML letters books use most; the XML five and numbers below
    let body = re(&ENT, r"&(nbsp|mdash|ndash|hellip|rsquo|lsquo|rdquo|ldquo|copy|eacute|shy);").replace_all(
        &body,
        |c: &regex::Captures| {
            match &c[1] {
                "nbsp" => " ",
                "mdash" => "\u{2014}",
                "ndash" => "\u{2013}",
                "hellip" => "\u{2026}",
                "rsquo" => "\u{2019}",
                "lsquo" => "\u{2018}",
                "rdquo" => "\u{201d}",
                "ldquo" => "\u{201c}",
                "copy" => "\u{a9}",
                "eacute" => "\u{e9}",
                _ => "",
            }
            .to_string()
        },
    );
    let body = xml_unescape(&body);
    body.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Titles by spine file, from the EPUB 3 nav page's table of contents.
fn nav_titles(xhtml: &str, nav_dir: &str) -> HashMap<String, String> {
    static NAV: OnceLock<Regex> = OnceLock::new();
    static LINK: OnceLock<Regex> = OnceLock::new();
    let toc = re(&NAV, r"(?is)<nav\b[^>]*>.*?</nav>")
        .find_iter(xhtml)
        .map(|m| m.as_str())
        .find(|n| n.split('>').next().is_some_and(|open| open.contains("toc")))
        .or_else(|| re(&NAV, "").find(xhtml).map(|m| m.as_str()))
        .unwrap_or("");
    let mut out = HashMap::new();
    for c in re(&LINK, r#"(?is)<a\b([^>]*)>(.*?)</a>"#).captures_iter(toc) {
        let href = attr(&c[1], "href");
        let title = xhtml_text(&c[2]).replace('\n', " ");
        if !href.is_empty() && !title.is_empty() {
            out.entry(join(nav_dir, &href)).or_insert(title);
        }
    }
    out
}

/// Titles by spine file, from the EPUB 2 toc.ncx.
fn ncx_titles(xml: &str, ncx_dir: &str) -> HashMap<String, String> {
    static POINT: OnceLock<Regex> = OnceLock::new();
    let mut out = HashMap::new();
    let r = re(&POINT, r#"(?is)<navLabel>\s*<text>(.*?)</text>\s*</navLabel>\s*<content\b([^>]*)/?>"#);
    for c in r.captures_iter(xml) {
        let title = xhtml_text(&c[1]).replace('\n', " ");
        let src = attr(&c[2], "src");
        if !src.is_empty() && !title.is_empty() {
            out.entry(join(ncx_dir, &src)).or_insert(title);
        }
    }
    out
}

/// A chapter's own first heading, when the contents list names it not.
fn first_heading(xhtml: &str) -> String {
    static H: OnceLock<Regex> = OnceLock::new();
    static TITLE: OnceLock<Regex> = OnceLock::new();
    re(&H, r"(?is)<h[1-3]\b[^>]*>(.*?)</h[1-3]>")
        .captures(xhtml)
        .or_else(|| re(&TITLE, r"(?is)<title\b[^>]*>(.*?)</title>").captures(xhtml))
        .map(|c| xhtml_text(&c[1]).replace('\n', " "))
        .unwrap_or_default()
}

/// The chapters of an EPUB held in memory, in spine order.
pub fn read_epub_bytes(bytes: &[u8]) -> Result<Vec<Chapter>, Unreadable> {
    let entries = read_zip_entries(bytes, MAX_ZIP_ENTRIES, MAX_ZIP_EXPANDED)
        .map_err(|e| Unreadable::new(format!("(could not read the book: {e})")))?;
    read_epub_entries(&entries)
}

fn text_of(entries: &BTreeMap<String, Vec<u8>>, name: &str) -> Option<String> {
    entries.get(name).map(|b| String::from_utf8_lossy(b).into_owned())
}

fn read_epub_entries(entries: &BTreeMap<String, Vec<u8>>) -> Result<Vec<Chapter>, Unreadable> {
    static ROOTFILE: OnceLock<Regex> = OnceLock::new();
    static ITEM: OnceLock<Regex> = OnceLock::new();
    static ITEMREF: OnceLock<Regex> = OnceLock::new();
    static SPINE: OnceLock<Regex> = OnceLock::new();
    let opf_path = text_of(entries, "META-INF/container.xml")
        .and_then(|c| re(&ROOTFILE, r"(?is)<rootfile\b([^>]*)>").captures(&c).map(|m| attr(&m[1], "full-path")))
        .filter(|p| !p.is_empty())
        .or_else(|| entries.keys().find(|k| k.to_ascii_lowercase().ends_with(".opf")).cloned())
        .ok_or_else(|| Unreadable::new("(could not read the book: it has no package file)"))?;
    let opf = text_of(entries, &opf_path)
        .ok_or_else(|| Unreadable::new("(could not read the book: its package file is missing)"))?;
    let opf_dir = dir_of(&opf_path).to_string();
    // manifest: id -> (path, media type, properties)
    let mut manifest: HashMap<String, (String, String, String)> = HashMap::new();
    for c in re(&ITEM, r"(?is)<(?:\w+:)?item\b([^>]*)>").captures_iter(&opf) {
        let tag = &c[1];
        let id = attr(tag, "id");
        let href = attr(tag, "href");
        if id.is_empty() || href.is_empty() {
            continue;
        }
        manifest.insert(id, (join(&opf_dir, &href), attr(tag, "media-type"), attr(tag, "properties")));
    }
    let spine_tag = re(&SPINE, r"(?is)<(?:\w+:)?spine\b([^>]*)>").captures(&opf).map(|c| c[1].to_string());
    let mut titles: HashMap<String, String> = HashMap::new();
    if let Some((path, _, _)) = manifest.values().find(|(_, _, props)| props.split_whitespace().any(|p| p == "nav")) {
        if let Some(x) = text_of(entries, path) {
            titles = nav_titles(&x, dir_of(path));
        }
    }
    if titles.is_empty() {
        let ncx = spine_tag
            .as_deref()
            .map(|t| attr(t, "toc"))
            .and_then(|id| manifest.get(&id).map(|m| m.0.clone()))
            .or_else(|| manifest.values().find(|m| m.1.contains("dtbncx")).map(|m| m.0.clone()));
        if let Some(path) = ncx {
            if let Some(x) = text_of(entries, &path) {
                titles = ncx_titles(&x, dir_of(&path));
            }
        }
    }
    let mut chapters = Vec::new();
    for c in re(&ITEMREF, r"(?is)<(?:\w+:)?itemref\b([^>]*)>").captures_iter(&opf) {
        if chapters.len() >= MAX_CHAPTERS {
            break;
        }
        let tag = &c[1];
        if attr(tag, "linear").eq_ignore_ascii_case("no") {
            continue;
        }
        let Some((path, media, _)) = manifest.get(&attr(tag, "idref")) else {
            continue;
        };
        if !(media.contains("html") || media.is_empty()) {
            continue;
        }
        let Some(xhtml) = text_of(entries, path) else {
            continue;
        };
        let text = xhtml_text(&xhtml);
        if text.is_empty() {
            continue;
        }
        let title = titles.get(path).cloned().filter(|t| !t.is_empty()).unwrap_or_else(|| first_heading(&xhtml));
        chapters.push(Chapter { title, text });
    }
    if chapters.is_empty() {
        return Err(Unreadable::new("(could not read the book: no chapters with text in it)"));
    }
    Ok(chapters)
}

const FRONT_MATTER: &[&str] =
    &["cover", "title page", "copyright", "contents", "table of contents", "dedication", "acknowledg"];

fn roman(n: usize) -> String {
    let table = [(10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")];
    let (mut n, mut out) = (n.min(39), String::new());
    for (v, s) in table {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

/// Which of the titled sections his words name ("chapter 3", "3", "the
/// storm"): a title that says that chapter number first, then the Nth one
/// that is not a cover or contents page, then a title holding his words.
pub fn pick_section(titles: &[String], said: &str) -> Option<usize> {
    static NUM: OnceLock<Regex> = OnceLock::new();
    let said_t = said.trim();
    if said_t.is_empty() {
        return None;
    }
    let low = said_t.to_lowercase();
    if let Some(n) = re(&NUM, r"\b(\d{1,4})\b").captures(&low).and_then(|c| c[1].parse::<usize>().ok()) {
        let r = Regex::new(&format!(
            r"(?i)^\s*(?:(?:chapter|ch\.?|part|section|book)\s+(?:{n}|{})\b|{n}(?:[.:)\s]|$))",
            roman(n)
        ))
        .ok()?;
        if let Some(i) = titles.iter().position(|t| r.is_match(t)) {
            return Some(i);
        }
        let body: Vec<usize> = titles
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                let t = t.to_lowercase();
                !FRONT_MATTER.iter().any(|f| t.contains(f))
            })
            .map(|(i, _)| i)
            .collect();
        return n.checked_sub(1).and_then(|k| body.get(k).copied());
    }
    let words = low.trim_start_matches("chapter ").trim_start_matches("the chapter ").trim();
    titles.iter().position(|t| t.to_lowercase().contains(words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hrefs_are_joined_and_decoded_inside_the_book() {
        assert_eq!(join("OEBPS", "text/ch%201.xhtml#p2"), "OEBPS/text/ch 1.xhtml");
        assert_eq!(join("OEBPS/nav", "../text/c.xhtml"), "OEBPS/text/c.xhtml");
        assert_eq!(join("", "c.xhtml"), "c.xhtml");
    }

    #[test]
    fn a_chapter_is_picked_by_its_number_or_its_name() {
        let titles: Vec<String> =
            ["Cover", "Contents", "Chapter 1: Dawn", "Chapter 2: Noon", "Chapter 3: The Storm", "Afterword"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        assert_eq!(pick_section(&titles, "chapter 3"), Some(4));
        assert_eq!(pick_section(&titles, "3"), Some(4));
        assert_eq!(pick_section(&titles, "the storm"), Some(4));
        let plain: Vec<String> = ["Title page", "Dawn", "Noon", "Storm"].iter().map(|s| s.to_string()).collect();
        // no title says "3": the third that is not front matter
        assert_eq!(pick_section(&plain, "chapter 3"), Some(3));
        let roman_t: Vec<String> = ["Chapter I", "Chapter II", "Chapter III"].iter().map(|s| s.to_string()).collect();
        assert_eq!(pick_section(&roman_t, "chapter 3"), Some(2));
        assert_eq!(pick_section(&titles, "chapter 40"), None);
    }
}
