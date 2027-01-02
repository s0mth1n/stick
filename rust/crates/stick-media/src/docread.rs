//! Document reader for plain text, `.docx`, `.pptx`, `.xlsx`, and `.pdf`.
//! Mirrors `backend/stick/docread.py` and screens hostile files via
//! `stick_safety::untrusted::refuse_reason` before opening them.

use crate::unreadable::Unreadable;
use crate::zip_pure::{read_zip_entries, xml_unescape, zlib_decompress, MAX_ZIP_ENTRIES, MAX_ZIP_EXPANDED};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

pub const DEFAULT_LIMIT: usize = 6000;
pub const MAX_PAGES: usize = 300;
/// A PDF is read to this many pages (a long book), and read a part at a time.
pub const MAX_PDF_PAGES: usize = 2000;
pub const MAX_TEXT_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocMeta {
    pub kind: String,
    pub from: usize,
    pub to: usize,
    pub total: usize,
    pub more: bool,
    pub pages: usize,
    pub scanned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocReadResult {
    pub text: String,
    pub meta: DocMeta,
}

/// Reason a returned string is NOT real document content (checks `(refused:` first).
pub fn unreadable_reason(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return "it gave no text".to_string();
    }
    if t.starts_with("(refused:") {
        return t.to_string();
    }
    let low = t.to_ascii_lowercase();
    for pat in ["(could not read", "(unreadable", "(no selectable text", "(scanned pdf", "error: could not"] {
        if low.starts_with(pat) {
            return t.to_string();
        }
    }
    String::new()
}

pub fn read_document(path: &Path, start: usize, limit: usize) -> Result<DocReadResult, Unreadable> {
    read_document_in(path, &Pick::All, start, limit)
}

/// Which part of a document to read: all of it, a run of pages (counted
/// from 1), or the chapter or section his words name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    All,
    Pages(usize, usize),
    Chapter(String),
}

/// A page, slide, sheet or chapter with the name it goes by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub text: String,
}

fn is_epub(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("epub"))
}

/// The document in named parts: a book's chapters by their titles, a PDF's
/// pages as "Page N".
pub fn read_sections(path: &Path) -> Result<Vec<Section>, Unreadable> {
    if is_epub(path) {
        screen(path)?;
        let bytes = fs::read(path).map_err(|e| Unreadable::new(e.to_string()))?;
        let chapters = crate::epub::read_epub_bytes(&bytes)?;
        return Ok(chapters
            .into_iter()
            .enumerate()
            .map(|(i, c)| Section {
                title: if c.title.trim().is_empty() { format!("Part {}", i + 1) } else { c.title },
                text: c.text,
            })
            .collect());
    }
    let pages = read_pages(path)?;
    let many = pages.len() > 1;
    Ok(pages
        .into_iter()
        .enumerate()
        .map(|(i, text)| Section { title: if many { format!("Page {}", i + 1) } else { String::new() }, text })
        .collect())
}

/// What is read of a document: the chosen part, `limit` characters from
/// `start`, with each page or chapter labelled so a long one can be read on.
pub fn read_document_in(path: &Path, pick: &Pick, start: usize, limit: usize) -> Result<DocReadResult, Unreadable> {
    let sections = read_sections(path)?;
    let epub = is_epub(path);
    let chosen: Vec<usize> = match pick {
        Pick::All => (0..sections.len()).collect(),
        Pick::Pages(a, b) => {
            let (a, b) = ((*a).max(1), (*b).max(*a).min(sections.len()));
            if a > sections.len() {
                return Err(Unreadable::new(format!("(it has only {} pages)", sections.len())));
            }
            (a - 1..b).collect()
        }
        Pick::Chapter(said) => {
            let titles: Vec<String> = sections.iter().map(|s| s.title.clone()).collect();
            match crate::epub::pick_section(&titles, said) {
                Some(i) => vec![i],
                None => {
                    let names: Vec<&str> = titles.iter().take(60).map(String::as_str).collect();
                    return Err(Unreadable::new(format!(
                        "(no chapter matches '{said}'; its parts are: {})",
                        names.join("; ")
                    )));
                }
            }
        }
    };
    let full = chosen
        .iter()
        .map(|&i| {
            let s = &sections[i];
            if epub {
                format!("[{}]\n{}", s.title, s.text.trim())
            } else if sections.len() > 1 {
                format!("[page {}]\n{}", i + 1, s.text.trim())
            } else {
                s.text.trim().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let chars: Vec<char> = full.chars().collect();
    let total = chars.len();
    let from = start.min(total);
    let cap = if limit == 0 { DEFAULT_LIMIT } else { limit };
    let to = from.saturating_add(cap).min(total);
    let slice: String = chars[from..to].iter().collect();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let scanned = ext == "pdf"
        && !sections.is_empty()
        && sections.iter().map(|p| p.text.trim().chars().count()).sum::<usize>() < sections.len() * 10;
    Ok(DocReadResult {
        text: if scanned && slice.trim().is_empty() {
            "(scanned PDF: no selectable text; OCR is required to read it)".to_string()
        } else {
            slice
        },
        meta: DocMeta { kind: ext, from, to, total, more: to < total, pages: sections.len(), scanned },
    })
}

fn screen(path: &Path) -> Result<(), Unreadable> {
    if !path.exists() {
        return Err(Unreadable::new(format!("file not found: {}", path.display())));
    }
    if let Some(reason) = stick_safety::untrusted::refuse_reason(path) {
        return Err(Unreadable::new(format!("({reason})")));
    }
    Ok(())
}

/// Read raw per-page / per-slide / per-sheet text chunks after safety screening.
pub fn read_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    screen(path)?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "docx" => read_docx_pages(path),
        "pptx" => read_pptx_pages(path),
        "xlsx" => read_xlsx_pages(path),
        "pdf" => read_pdf_pages(path),
        "odt" | "ods" | "odp" => read_odf_pages(path),
        "zip" => read_zip_listing(path),
        "rtf" => read_rtf_pages(path),
        "epub" => Ok(read_sections(path)?.into_iter().map(|c| format!("{}\n\n{}", c.title, c.text)).collect()),
        "doc" => read_word97_pages(path),
        _ => read_text_pages(path),
    }
}

/// An RTF file's words: control words and the font, colour, style and
/// picture tables are dropped; \'hh and \uN letters are kept.
fn read_rtf_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let raw = fs::read(path).map_err(|e| Unreadable::new(format!("(could not read the file: {e})")))?;
    if !raw.starts_with(b"{\\rtf") {
        return Err(Unreadable::new("(this is not an RTF file)"));
    }
    Ok(vec![rtf_to_text(&raw)])
}

/// The words of RTF bytes.
pub fn rtf_to_text(raw: &[u8]) -> String {
    const SKIP: &[&str] = &[
        "fonttbl",
        "colortbl",
        "stylesheet",
        "info",
        "pict",
        "header",
        "footer",
        "headerl",
        "headerr",
        "footerl",
        "footerr",
        "listtable",
        "listoverridetable",
        "rsidtbl",
        "generator",
        "xmlnstbl",
        "themedata",
        "colorschememapping",
        "datastore",
        "latentstyles",
        "pgdsctbl",
        "object",
        "fldinst",
    ];
    let mut out = String::new();
    // Per group: skipping it, and how many characters follow a \u letter.
    let mut stack: Vec<(bool, usize)> = vec![(false, 1)];
    let mut skip_next = 0usize;
    let mut i = 0;
    while i < raw.len() {
        let (skipping, uc) = *stack.last().unwrap_or(&(false, 1));
        let b = raw[i];
        match b {
            b'{' => {
                stack.push((skipping, uc));
                i += 1;
                if raw.get(i..i + 2) == Some(b"\\*") {
                    if let Some(top) = stack.last_mut() {
                        top.0 = true;
                    }
                }
            }
            b'}' => {
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                let Some(&c) = raw.get(i) else { break };
                if c == b'\'' {
                    let hex = raw
                        .get(i + 1..i + 3)
                        .and_then(|h| std::str::from_utf8(h).ok())
                        .and_then(|h| u8::from_str_radix(h, 16).ok());
                    i += 3;
                    if let Some(h) = hex {
                        if skip_next > 0 {
                            skip_next -= 1;
                        } else if !skipping {
                            out.push(cp1252(h));
                        }
                    }
                    continue;
                }
                if !c.is_ascii_alphabetic() {
                    i += 1;
                    if !skipping {
                        match c {
                            b'~' => out.push(' '),
                            b'\\' | b'{' | b'}' => out.push(c as char),
                            _ => {}
                        }
                    }
                    continue;
                }
                let start = i;
                while i < raw.len() && raw[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let word = std::str::from_utf8(&raw[start..i]).unwrap_or("");
                let num_start = i;
                if i < raw.len() && (raw[i] == b'-' || raw[i].is_ascii_digit()) {
                    i += 1;
                    while i < raw.len() && raw[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let num: Option<i64> = std::str::from_utf8(&raw[num_start..i]).ok().and_then(|n| n.parse().ok());
                if raw.get(i) == Some(&b' ') {
                    i += 1;
                }
                if SKIP.contains(&word) {
                    if let Some(top) = stack.last_mut() {
                        top.0 = true;
                    }
                    continue;
                }
                if skipping {
                    continue;
                }
                match word {
                    "par" | "line" | "row" | "sect" | "page" => out.push('\n'),
                    "tab" | "cell" => out.push('\t'),
                    "emdash" => out.push('\u{2014}'),
                    "endash" => out.push('\u{2013}'),
                    "lquote" => out.push('\u{2018}'),
                    "rquote" => out.push('\u{2019}'),
                    "ldblquote" => out.push('\u{201c}'),
                    "rdblquote" => out.push('\u{201d}'),
                    "bullet" => out.push('\u{2022}'),
                    "uc" => {
                        if let Some(top) = stack.last_mut() {
                            top.1 = num.unwrap_or(1).max(0) as usize;
                        }
                    }
                    "u" => {
                        let n = num.unwrap_or(0);
                        let cp = if n < 0 { n + 65536 } else { n } as u32;
                        if let Some(ch) = char::from_u32(cp) {
                            out.push(ch);
                        }
                        skip_next = uc;
                    }
                    _ => {}
                }
            }
            b'\r' | b'\n' => i += 1,
            _ => {
                i += 1;
                if skip_next > 0 {
                    skip_next -= 1;
                } else if !skipping {
                    out.push(b as char);
                }
            }
        }
    }
    tidy_lines(&out)
}

fn cp1252(b: u8) -> char {
    const HIGH: [char; 32] = [
        '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{2c6}',
        '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}', '\u{8f}', '\u{90}', '\u{2018}', '\u{2019}',
        '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}', '\u{2014}', '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}',
        '\u{153}', '\u{9d}', '\u{17e}', '\u{178}',
    ];
    if (0x80..0xa0).contains(&b) {
        HIGH[usize::from(b - 0x80)]
    } else {
        char::from(b)
    }
}

/// Trim each line and keep at most one empty line in a row.
fn tidy_lines(s: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in s.lines().map(str::trim_end) {
        if line.trim().is_empty() && out.last().is_none_or(|l| l.trim().is_empty()) {
            continue;
        }
        out.push(line);
    }
    out.join("\n").trim().to_string()
}

/// A Word 97-2003 (.doc) file's words, through its piece table: the
/// WordDocument stream holds the text, the table stream says where.
fn read_word97_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let bad = |why: &str| Unreadable::new(format!("(could not read the old Word file: {why})"));
    let mut file = cfb::open(path).map_err(|e| bad(&e.to_string()))?;
    let mut word = Vec::new();
    std::io::Read::read_to_end(
        &mut file.open_stream("/WordDocument").map_err(|_| bad("no WordDocument part"))?,
        &mut word,
    )
    .map_err(|e| bad(&e.to_string()))?;
    let u16_at = |b: &[u8], o: usize| b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]));
    let u32_at = |b: &[u8], o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]));
    if u16_at(&word, 0) != Some(0xA5EC) {
        return Err(bad("it is not a Word 97-2003 document"));
    }
    let flags = u16_at(&word, 0x0A).ok_or_else(|| bad("too short"))?;
    if flags & 0x0100 != 0 {
        return Err(bad("it is password-protected"));
    }
    let table_name = if flags & 0x0200 != 0 { "/1Table" } else { "/0Table" };
    let mut table = Vec::new();
    std::io::Read::read_to_end(&mut file.open_stream(table_name).map_err(|_| bad("no table part"))?, &mut table)
        .map_err(|e| bad(&e.to_string()))?;
    let fc_clx = u32_at(&word, 0x01A2).ok_or_else(|| bad("too short"))? as usize;
    let lcb_clx = u32_at(&word, 0x01A6).ok_or_else(|| bad("too short"))? as usize;
    let clx = table.get(fc_clx..fc_clx + lcb_clx).ok_or_else(|| bad("its piece table is out of range"))?;
    let mut at = 0;
    while clx.get(at) == Some(&1) {
        let n = u16_at(clx, at + 1).ok_or_else(|| bad("bad piece table"))? as usize;
        at += 3 + n;
    }
    if clx.get(at) != Some(&2) {
        return Err(bad("no piece table"));
    }
    let lcb = u32_at(clx, at + 1).ok_or_else(|| bad("bad piece table"))? as usize;
    let plc = clx.get(at + 5..at + 5 + lcb).ok_or_else(|| bad("bad piece table"))?;
    let pieces = lcb.saturating_sub(4) / 12;
    let mut text = String::new();
    for k in 0..pieces {
        let cp0 = u32_at(plc, k * 4).unwrap_or(0) as usize;
        let cp1 = u32_at(plc, (k + 1) * 4).unwrap_or(0) as usize;
        let pcd = (pieces + 1) * 4 + k * 8;
        let fc_raw = u32_at(plc, pcd + 2).unwrap_or(0);
        let n = cp1.saturating_sub(cp0);
        if fc_raw & 0x4000_0000 != 0 {
            let fc = ((fc_raw & 0x3FFF_FFFF) / 2) as usize;
            for &b in word.get(fc..fc + n).unwrap_or(&[]) {
                text.push(cp1252(b));
            }
        } else {
            let fc = fc_raw as usize;
            let units: Vec<u16> =
                word.get(fc..fc + n * 2).unwrap_or(&[]).chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            text.push_str(&String::from_utf16_lossy(&units));
        }
    }
    // Field codes (between 0x13 and 0x14) are dropped; their results stay.
    let mut out = String::new();
    let mut in_code = 0usize;
    for ch in text.chars() {
        match ch {
            '\u{13}' => in_code += 1,
            '\u{14}' => in_code = in_code.saturating_sub(1),
            '\u{15}' => in_code = 0,
            _ if in_code > 0 => {}
            '\r' | '\u{0b}' | '\u{0c}' => out.push('\n'),
            '\u{07}' => out.push('\t'),
            c if c < ' ' && c != '\t' => {}
            c => out.push(c),
        }
    }
    Ok(vec![tidy_lines(&out)])
}

/// OpenDocument text, sheets and slides (LibreOffice's own formats): the
/// words of content.xml, a paragraph, heading or cell to a line. A sandbox
/// test got an .odt as raw zip bytes.
fn read_odf_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let entries = load_zip(path)?;
    let xml = entries
        .get("content.xml")
        .ok_or_else(|| Unreadable::new("(could not read the OpenDocument file: no content.xml)"))?;
    let xml = String::from_utf8_lossy(xml);
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    let re = BLOCK.get_or_init(|| Regex::new(r"(?s)<text:(?:p|h)\b[^>]*>(.*?)</text:(?:p|h)>").unwrap());
    let lines: Vec<String> = re
        .captures_iter(&xml)
        .map(|c| {
            strip_xml_tags(&c[1].replace("<text:tab/>", "\t").replace("<text:line-break/>", "\n")).trim().to_string()
        })
        .filter(|l| !l.is_empty())
        .collect();
    Ok(vec![lines.join("\n")])
}

/// What is in a zip: its file names, and the words of the small text files
/// in it. A sandbox test passed the archive's raw bytes on as text.
fn read_zip_listing(path: &Path) -> Result<Vec<String>, Unreadable> {
    let entries = load_zip(path)?;
    let mut out = vec![format!("A zip with {} files:", entries.len())];
    for (name, bytes) in entries.iter().take(200) {
        out.push(format!("- {name} ({} bytes)", bytes.len()));
    }
    let texty = ["txt", "md", "csv", "json", "html", "htm", "xml", "yaml", "yml", "log"];
    for (name, bytes) in entries.iter().take(50) {
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if texty.contains(&ext.as_str()) && bytes.len() <= 200_000 && !looks_binary(bytes) {
            out.push(format!("\n[{name}]\n{}", String::from_utf8_lossy(bytes)));
        }
    }
    Ok(vec![out.join("\n")])
}

/// Bytes that are not text: NULs, or many control characters.
fn looks_binary(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return true;
    }
    let odd = head.iter().filter(|b| **b < 0x09 || (**b > 0x0d && **b < 0x20)).count();
    !head.is_empty() && odd * 20 > head.len()
}

fn read_text_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let meta = fs::metadata(path).map_err(|e| Unreadable::new(e.to_string()))?;
    if meta.len() > MAX_TEXT_BYTES {
        return Err(Unreadable::new(format!("(refused: text file exceeds {} MB)", MAX_TEXT_BYTES / (1024 * 1024))));
    }
    let bytes = fs::read(path).map_err(|e| Unreadable::new(e.to_string()))?;
    if bytes.starts_with(b"\x7fELF") || bytes.starts_with(b"MZ") {
        return Err(Unreadable::new("(refused: binary executable file)"));
    }
    // Any other file that is not text would reach the model as noise.
    if looks_binary(&bytes) {
        return Err(Unreadable::new("(this file is not text and not a kind I can open, so nothing was read from it)"));
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(vec![text])
}

fn load_zip(path: &Path) -> Result<BTreeMap<String, Vec<u8>>, Unreadable> {
    let bytes = fs::read(path).map_err(|e| Unreadable::new(e.to_string()))?;
    read_zip_entries(&bytes, MAX_ZIP_ENTRIES, MAX_ZIP_EXPANDED)
        .map_err(|e| Unreadable::new(format!("(could not read archive: {e})")))
}

fn strip_xml_tags(xml: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let re = TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    xml_unescape(&re.replace_all(xml, ""))
}

fn read_docx_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let entries = load_zip(path)?;
    let doc_bytes = entries
        .get("word/document.xml")
        .ok_or_else(|| Unreadable::new("(could not read docx: missing word/document.xml)"))?;
    let xml = String::from_utf8_lossy(doc_bytes);
    static P_RE: OnceLock<Regex> = OnceLock::new();
    let p_re = P_RE.get_or_init(|| Regex::new(r"(?s)<w:p\b[^>]*>(.*?)</w:p>").unwrap());
    let mut lines = Vec::new();
    for cap in p_re.captures_iter(&xml) {
        let mut inner = cap[1].replace("<w:br/>", "\n").replace("<w:tab/>", "\t");
        inner = strip_xml_tags(&inner);
        let cleaned = inner.trim();
        if !cleaned.is_empty() {
            lines.push(cleaned.to_string());
        }
    }
    if lines.is_empty() {
        let fallback = strip_xml_tags(&xml).split_whitespace().collect::<Vec<_>>().join(" ");
        if !fallback.is_empty() {
            lines.push(fallback);
        }
    }
    Ok(vec![lines.join("\n")])
}

fn slide_number(name: &str) -> Option<usize> {
    let rest = name.strip_prefix("ppt/slides/slide")?;
    let num = rest.strip_suffix(".xml")?;
    num.parse::<usize>().ok()
}

fn read_pptx_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let entries = load_zip(path)?;
    let mut slides: Vec<(usize, &Vec<u8>)> =
        entries.iter().filter_map(|(k, v)| slide_number(k).map(|n| (n, v))).collect();
    slides.sort_by_key(|(n, _)| *n);
    if slides.is_empty() {
        return Err(Unreadable::new("(could not read pptx: no slides found)"));
    }
    static T_RE: OnceLock<Regex> = OnceLock::new();
    let t_re = T_RE.get_or_init(|| Regex::new(r"(?s)<a:t\b[^>]*>(.*?)</a:t>").unwrap());
    let mut pages = Vec::new();
    for (_, data) in slides.into_iter().take(MAX_PAGES) {
        let xml = String::from_utf8_lossy(data);
        let mut parts = Vec::new();
        for cap in t_re.captures_iter(&xml) {
            let txt = xml_unescape(&cap[1]).trim().to_string();
            if !txt.is_empty() {
                parts.push(txt);
            }
        }
        pages.push(parts.join("\n"));
    }
    Ok(pages)
}

fn parse_shared_strings(xml: &str) -> Vec<String> {
    static SI_RE: OnceLock<Regex> = OnceLock::new();
    static T_RE: OnceLock<Regex> = OnceLock::new();
    let si_re = SI_RE.get_or_init(|| Regex::new(r"(?s)<si\b[^>]*>(.*?)</si>").unwrap());
    let t_re = T_RE.get_or_init(|| Regex::new(r"(?s)<t\b[^>]*>(.*?)</t>").unwrap());
    let mut out = Vec::new();
    for cap in si_re.captures_iter(xml) {
        let mut s = String::new();
        for tc in t_re.captures_iter(&cap[1]) {
            s.push_str(&xml_unescape(&tc[1]));
        }
        out.push(s);
    }
    out
}

fn col_index_from_ref(cell_ref: &str) -> Option<usize> {
    let letters: String = cell_ref.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    if letters.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    for b in letters.bytes() {
        idx = idx * 26 + ((b.to_ascii_uppercase() - b'A') as usize + 1);
    }
    Some(idx - 1)
}

fn read_xlsx_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let entries = load_zip(path)?;
    let shared: Vec<String> = entries
        .get("xl/sharedStrings.xml")
        .map(|b| parse_shared_strings(&String::from_utf8_lossy(b)))
        .unwrap_or_default();

    // Map rId -> target from xl/_rels/workbook.xml.rels
    let mut rels: HashMap<String, String> = HashMap::new();
    if let Some(b) = entries.get("xl/_rels/workbook.xml.rels") {
        let rxml = String::from_utf8_lossy(b);
        static REL_RE: OnceLock<Regex> = OnceLock::new();
        static ID_RE: OnceLock<Regex> = OnceLock::new();
        static TGT_RE: OnceLock<Regex> = OnceLock::new();
        let rel_re = REL_RE.get_or_init(|| Regex::new(r"<Relationship\b[^>]+>").unwrap());
        let id_re = ID_RE.get_or_init(|| Regex::new(r#"Id="([^"]+)""#).unwrap());
        let tgt_re = TGT_RE.get_or_init(|| Regex::new(r#"Target="([^"]+)""#).unwrap());
        for m in rel_re.find_iter(&rxml) {
            let tag = m.as_str();
            if let (Some(id), Some(tgt)) = (id_re.captures(tag), tgt_re.captures(tag)) {
                let norm = tgt[1].trim_start_matches('/').to_string();
                let full = if norm.starts_with("xl/") { norm } else { format!("xl/{norm}") };
                rels.insert(id[1].to_string(), full);
            }
        }
    }

    let mut sheets: Vec<(String, String)> = Vec::new();
    if let Some(wb) = entries.get("xl/workbook.xml") {
        let wbxml = String::from_utf8_lossy(wb);
        static SH_RE: OnceLock<Regex> = OnceLock::new();
        static NAME_RE: OnceLock<Regex> = OnceLock::new();
        static RID_RE: OnceLock<Regex> = OnceLock::new();
        let sh_re = SH_RE.get_or_init(|| Regex::new(r"<sheet\b[^>]+>").unwrap());
        let name_re = NAME_RE.get_or_init(|| Regex::new(r#"name="([^"]+)""#).unwrap());
        let rid_re = RID_RE.get_or_init(|| Regex::new(r#"r:id="([^"]+)""#).unwrap());
        for m in sh_re.find_iter(&wbxml) {
            let tag = m.as_str();
            let sname = name_re.captures(tag).map(|c| xml_unescape(&c[1])).unwrap_or_else(|| "Sheet".to_string());
            if let Some(rid) = rid_re.captures(tag) {
                if let Some(target) = rels.get(&rid[1]) {
                    sheets.push((sname, target.clone()));
                }
            }
        }
    }
    if sheets.is_empty() {
        let mut keys: Vec<String> =
            entries.keys().filter(|k| k.starts_with("xl/worksheets/sheet") && k.ends_with(".xml")).cloned().collect();
        keys.sort();
        for (i, k) in keys.into_iter().enumerate() {
            sheets.push((format!("Sheet{}", i + 1), k));
        }
    }
    if sheets.is_empty() {
        return Err(Unreadable::new("(could not read xlsx: no sheets found)"));
    }

    static ROW_RE: OnceLock<Regex> = OnceLock::new();
    static CELL_RE: OnceLock<Regex> = OnceLock::new();
    static REF_RE: OnceLock<Regex> = OnceLock::new();
    static TYPE_RE: OnceLock<Regex> = OnceLock::new();
    static VAL_RE: OnceLock<Regex> = OnceLock::new();
    static IT_RE: OnceLock<Regex> = OnceLock::new();
    let row_re = ROW_RE.get_or_init(|| Regex::new(r"(?s)<row\b[^>]*>(.*?)</row>").unwrap());
    let cell_re = CELL_RE.get_or_init(|| Regex::new(r"(?s)<c\b([^>]*)>(.*?)</c>").unwrap());
    let ref_re = REF_RE.get_or_init(|| Regex::new(r#"r="([A-Za-z]+\d+)""#).unwrap());
    let type_re = TYPE_RE.get_or_init(|| Regex::new(r#"t="([^"]+)""#).unwrap());
    let val_re = VAL_RE.get_or_init(|| Regex::new(r"(?s)<v\b[^>]*>(.*?)</v>").unwrap());
    let it_re = IT_RE.get_or_init(|| Regex::new(r"(?s)<t\b[^>]*>(.*?)</t>").unwrap());

    let mut pages = Vec::new();
    for (sname, target) in sheets {
        let Some(data) = entries.get(&target) else {
            continue;
        };
        let xml = String::from_utf8_lossy(data);
        let mut out_lines = vec![format!("# {sname}")];
        for rcap in row_re.captures_iter(&xml) {
            let mut row_vals: Vec<String> = Vec::new();
            for ccap in cell_re.captures_iter(&rcap[1]) {
                let attrs = &ccap[1];
                let body = &ccap[2];
                let col_idx = ref_re.captures(attrs).and_then(|c| col_index_from_ref(&c[1])).unwrap_or(row_vals.len());
                while row_vals.len() <= col_idx {
                    row_vals.push(String::new());
                }
                let ctype = type_re.captures(attrs).map(|c| c[1].to_string()).unwrap_or_default();
                let val = if ctype == "inlineStr" {
                    let mut buf = String::new();
                    for t in it_re.captures_iter(body) {
                        buf.push_str(&xml_unescape(&t[1]));
                    }
                    buf
                } else if ctype == "s" {
                    val_re
                        .captures(body)
                        .and_then(|v| v[1].trim().parse::<usize>().ok())
                        .and_then(|i| shared.get(i))
                        .cloned()
                        .unwrap_or_default()
                } else if ctype == "b" {
                    val_re
                        .captures(body)
                        .map(|v| if v[1].trim() == "1" { "TRUE" } else { "FALSE" }.to_string())
                        .unwrap_or_default()
                } else {
                    val_re.captures(body).map(|v| xml_unescape(&v[1])).unwrap_or_default()
                };
                row_vals[col_idx] = val;
            }
            if row_vals.iter().any(|s| !s.is_empty()) {
                out_lines.push(row_vals.join("\t"));
            }
        }
        pages.push(out_lines.join("\n"));
    }
    Ok(pages)
}

// ---------------------------------------------------------------- PDF text reader

fn find_subslice(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|i| from + i)
}

fn decode_pdf_literal(bytes: &[u8], mut i: usize) -> (String, usize) {
    let mut out = Vec::new();
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        i += 1;
        match b {
            b'\\' if i < bytes.len() => {
                let esc = bytes[i];
                i += 1;
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'(' | b')' | b'\\' => out.push(esc),
                    b'0'..=b'7' => {
                        let mut val = (esc - b'0') as u32;
                        for _ in 0..2 {
                            if i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                                val = val * 8 + (bytes[i] - b'0') as u32;
                                i += 1;
                            } else {
                                break;
                            }
                        }
                        out.push(val as u8);
                    }
                    b'\r' => {
                        if i < bytes.len() && bytes[i] == b'\n' {
                            i += 1;
                        }
                    }
                    b'\n' => {}
                    other => out.push(other),
                }
            }
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(b')');
                }
            }
            other => out.push(other),
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), i)
}

fn extract_pdf_stream_text(stream: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    while i < stream.len() {
        match stream[i] {
            b'(' => {
                let (s, nxt) = decode_pdf_literal(stream, i + 1);
                if !s.is_empty() {
                    out.push_str(&s);
                }
                i = nxt;
            }
            b'T' if i + 2 <= stream.len() && matches!(stream[i + 1], b'd' | b'D' | b'*') => {
                out.push('\n');
                i += 2;
            }
            b'T' if i + 2 <= stream.len() && stream[i + 1] == b'j' => {
                out.push(' ');
                i += 2;
            }
            b'E' if i + 2 <= stream.len() && stream[i + 1] == b'T' => {
                out.push('\n');
                i += 2;
            }
            _ => i += 1,
        }
    }
    out.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pages of text from pdf-extract, or `None` when it fails, panics or finds
/// no text (a scan), so the plain reader can try.
fn pdf_extract_pages(data: &[u8]) -> Option<Vec<String>> {
    let owned = data.to_vec();
    let pages = std::panic::catch_unwind(move || pdf_extract::extract_text_from_mem_by_pages(&owned)).ok()?.ok()?;
    let pages: Vec<String> = pages
        .into_iter()
        .take(MAX_PDF_PAGES)
        .map(|p| {
            p.lines()
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect();
    let letters: usize = pages.iter().map(|p| p.chars().filter(|c| c.is_alphanumeric()).count()).sum();
    (letters >= 10).then_some(pages)
}

/// Extract text streams from PDF 1.x files (uncompressed or `/FlateDecode`).
/// shortcut: does not interpret CMap/ToUnicode or cross-reference object streams;
/// scanned image-only PDFs are detected cleanly (< 10 chars/page) and reported.
fn read_pdf_pages(path: &Path) -> Result<Vec<String>, Unreadable> {
    let data = fs::read(path).map_err(|e| Unreadable::new(e.to_string()))?;
    if !data.starts_with(b"%PDF-") {
        return Err(Unreadable::new("(could not read pdf: missing %PDF- header)"));
    }
    // Most PDFs (from Word, LibreOffice, browsers, ReportLab) write text in
    // glyph codes with font maps or behind chained filters, which the plain
    // reader below cannot follow: a sandbox test read a Word-style export as
    // font bytes and a ReportLab report as "scanned". pdf-extract reads them;
    // the plain reader stays for anything it gives up on.
    if let Some(pages) = pdf_extract_pages(&data) {
        return Ok(pages);
    }
    let mut page_texts = Vec::new();
    let mut pos = 0usize;
    while let Some(s_idx) = find_subslice(&data, b"stream", pos) {
        let dict_start = s_idx.saturating_sub(256);
        let dict_slice = String::from_utf8_lossy(&data[dict_start..s_idx]);
        let mut body_start = s_idx + 6;
        if body_start < data.len() && data[body_start] == b'\r' {
            body_start += 1;
        }
        if body_start < data.len() && data[body_start] == b'\n' {
            body_start += 1;
        }
        let Some(end_idx) = find_subslice(&data, b"endstream", body_start) else {
            break;
        };
        let mut raw = &data[body_start..end_idx];
        while raw.ends_with(b"\n") || raw.ends_with(b"\r") {
            raw = &raw[..raw.len() - 1];
        }
        pos = end_idx + 9;
        // Skip binary image streams explicitly.
        if dict_slice.contains("/Subtype /Image") || dict_slice.contains("/Subtype/Image") {
            continue;
        }
        let decoded = if dict_slice.contains("/FlateDecode") {
            match zlib_decompress(raw, 8 * 1024 * 1024) {
                Ok(v) => v,
                Err(_) => continue,
            }
        } else {
            raw.to_vec()
        };
        // Only page content draws text; a font or image stream read as text
        // is noise.
        if find_subslice(&decoded, b"BT", 0).is_none() {
            continue;
        }
        let txt = extract_pdf_stream_text(&decoded);
        if !txt.trim().is_empty() {
            page_texts.push(txt);
            if page_texts.len() >= MAX_PDF_PAGES {
                break;
            }
        }
    }
    if page_texts.is_empty() {
        Ok(vec![String::new()])
    } else {
        Ok(page_texts)
    }
}

/// The pages of a scanned PDF as one picture a vision model can read: up to
/// four page images, each shrunk to at most 1200 pixels across, stacked top to
/// bottom, as JPEG, with how many pages are shown and how many it has.
/// `None` when it holds no page-sized image.
pub fn pdf_scan_picture(path: &Path) -> Option<(Vec<u8>, usize, usize)> {
    let data = fs::read(path).ok()?;
    let doc = std::panic::catch_unwind(|| lopdf::Document::load_mem(&data)).ok()?.ok()?;
    let mut pages: Vec<image::DynamicImage> = Vec::new();
    let mut found = 0usize;
    for obj in doc.objects.values() {
        let lopdf::Object::Stream(stream) = obj else { continue };
        let is_image = stream.dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Image".as_slice());
        if !is_image {
            continue;
        }
        let w = stream.dict.get(b"Width").ok().and_then(|o| o.as_i64().ok()).unwrap_or(0);
        let h = stream.dict.get(b"Height").ok().and_then(|o| o.as_i64().ok()).unwrap_or(0);
        if w < 300 || h < 150 {
            continue;
        }
        found += 1;
        if pages.len() >= 4 {
            continue;
        }
        let filters: Vec<Vec<u8>> =
            stream.filters().map(|f| f.iter().map(|x| x.to_vec()).collect()).unwrap_or_default();
        let img = if filters.iter().any(|f| f == b"DCTDecode") {
            let raw = if filters.len() > 1 {
                // ASCII85 or Flate in front of the JPEG: undo those first.
                let mut s = stream.clone();
                let keep: Vec<lopdf::Object> = filters
                    .iter()
                    .filter(|f| f.as_slice() != b"DCTDecode")
                    .map(|f| lopdf::Object::Name(f.clone()))
                    .collect();
                s.dict.set("Filter", lopdf::Object::Array(keep));
                s.decompressed_content().ok()
            } else {
                Some(stream.content.clone())
            };
            raw.and_then(|r| image::load_from_memory(&r).ok())
        } else {
            let bpc = stream.dict.get(b"BitsPerComponent").ok().and_then(|o| o.as_i64().ok()).unwrap_or(8);
            let space = stream.dict.get(b"ColorSpace").ok().and_then(|o| o.as_name().ok()).unwrap_or(b"DeviceRGB");
            let raw = stream.decompressed_content().ok();
            match (raw, bpc, space) {
                (Some(r), 8, b"DeviceRGB") => {
                    image::RgbImage::from_raw(w as u32, h as u32, r).map(image::DynamicImage::ImageRgb8)
                }
                (Some(r), 8, b"DeviceGray") => {
                    image::GrayImage::from_raw(w as u32, h as u32, r).map(image::DynamicImage::ImageLuma8)
                }
                _ => None,
            }
        };
        if let Some(img) = img {
            let img = if img.width() > 1200 || img.height() > 1600 {
                img.resize(1200, 1600, image::imageops::FilterType::Triangle)
            } else {
                img
            };
            pages.push(img);
        }
    }
    if pages.is_empty() {
        return None;
    }
    let width = pages.iter().map(|p| p.width()).max().unwrap_or(1200);
    let height: u32 = pages.iter().map(|p| p.height()).sum();
    let mut sheet = image::RgbImage::from_pixel(width, height, image::Rgb([255, 255, 255]));
    let mut y = 0i64;
    for p in &pages {
        image::imageops::overlay(&mut sheet, &p.to_rgb8(), 0, y);
        y += i64::from(p.height());
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(sheet)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg)
        .ok()?;
    Some((out, pages.len(), doc.get_pages().len().max(found)))
}

#[cfg(test)]
mod scan_tests {
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
    }

    /// Both ways scanners store a page, raw pixels behind Flate and a JPEG,
    /// come out as one picture; a PDF of plain text gives none.
    #[test]
    fn a_scanned_pdf_becomes_one_picture_of_its_pages() {
        let (jpeg, shown, all) = pdf_scan_picture(&fixture("scanned-page.pdf")).expect("flate scan");
        assert_eq!((shown, all), (1, 1));
        let pic = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(pic.width(), 900, "a page narrower than 1200 is kept at its size");
        let (jpeg, shown, all) = pdf_scan_picture(&fixture("scanned-jpeg-two-pages.pdf")).expect("jpeg scan");
        assert_eq!((shown, all), (2, 2));
        let pic = image::load_from_memory(&jpeg).unwrap().to_luma8();
        assert_eq!(pic.height(), 800, "two 400-pixel pages stacked");
        let dark = |y0: u32, y1: u32| {
            (y0..y1)
                .flat_map(|y| (0..pic.width()).map(move |x| (x, y)))
                .filter(|&(x, y)| pic.get_pixel(x, y)[0] < 100)
                .count()
        };
        assert!(dark(0, 400) > 500 && dark(400, 800) > 500, "each page's words show in its half");
        assert!(pdf_scan_picture(&fixture("reportlab-two-pages.pdf")).is_none());
    }
}
