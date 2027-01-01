//! Change a Word or Excel file he already has, keeping everything the change
//! does not touch: other runs, paragraphs, sheets, styles and formulas stay as
//! they were. Functions take the original bytes and return new bytes; the
//! caller writes them to a new file next to the original.

use crate::zip_pure::{build_zip, read_zip_entries, xml_escape, xml_unescape, MAX_ZIP_ENTRIES, MAX_ZIP_EXPANDED};
use regex::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A free name next to `original` for the changed copy: `resume.docx` ->
/// `resume-edited.docx`, then `resume-edited-2.docx` and so on.
pub fn edited_path(original: &Path, tag: &str) -> PathBuf {
    let dir = original.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = original.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "file".to_string());
    let ext = original.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    let first = dir.join(format!("{stem}-{tag}{ext}"));
    if !first.exists() {
        return first;
    }
    (2..1000).map(|n| dir.join(format!("{stem}-{tag}-{n}{ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

fn open_zip(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    read_zip_entries(bytes, MAX_ZIP_ENTRIES, MAX_ZIP_EXPANDED)
        .map_err(|e| format!("the file could not be opened ({e})"))
}

fn pack(entries: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    // BTreeMap order puts [Content_Types].xml first, where Office looks for it
    let list: Vec<(&str, &[u8])> = entries.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    build_zip(&list)
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

// ================================================================ Word

/// One change to a .docx.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocxOp {
    /// Replace every occurrence of `find`, even where Word split it over
    /// several runs. The replacement takes the formatting of the run the
    /// match starts in.
    Replace { find: String, with: String },
    /// Add paragraphs (one per line of `text`) after the paragraph matching
    /// `after`; an empty `after` adds them at the end of the document.
    Insert { after: String, text: String },
    /// Remove the paragraph matching `matching`; `all` removes every match.
    Delete { matching: String, all: bool },
}

/// What a set of changes did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditReport {
    pub done: Vec<String>,
    /// Changes that matched nothing, with the reason.
    pub missed: Vec<String>,
}

struct TextNode {
    /// whole `<w:t ...>...</w:t>` element
    start: usize,
    end: usize,
    text: String,
    para: Option<usize>,
}

struct Para {
    open: usize,
    /// end of the closing `</w:p>`
    close: usize,
    nodes: Vec<usize>,
}

struct Parsed {
    nodes: Vec<TextNode>,
    paras: Vec<Para>,
}

impl Parsed {
    fn para_text(&self, p: usize) -> String {
        self.paras[p].nodes.iter().map(|&i| self.nodes[i].text.as_str()).collect()
    }
}

fn parse_word_xml(xml: &str) -> Parsed {
    static P_TAG: OnceLock<Regex> = OnceLock::new();
    static T_TAG: OnceLock<Regex> = OnceLock::new();
    let p_tag = re(&P_TAG, r"<(/?)w:p(?:\s[^>]*?)?(/?)>");
    let t_tag = re(&T_TAG, r"<w:t(?:\s[^>]*)?>([^<]*)</w:t>");
    // (position, kind): 0 open, 1 close, 2 text node index
    let mut events: Vec<(usize, u8, usize)> = Vec::new();
    for c in p_tag.captures_iter(xml) {
        let m = c.get(0).unwrap();
        if &c[2] == "/" {
            continue; // <w:p/>: an empty paragraph, nothing to edit in it
        }
        events.push((m.start(), if &c[1] == "/" { 1 } else { 0 }, m.end()));
    }
    let mut nodes = Vec::new();
    for c in t_tag.captures_iter(xml) {
        let m = c.get(0).unwrap();
        events.push((m.start(), 2, nodes.len()));
        nodes.push(TextNode { start: m.start(), end: m.end(), text: xml_unescape(&c[1]), para: None });
    }
    events.sort();
    let mut paras: Vec<Para> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (pos, kind, extra) in events {
        match kind {
            0 => {
                paras.push(Para { open: pos, close: pos, nodes: Vec::new() });
                stack.push(paras.len() - 1);
            }
            1 => {
                if let Some(p) = stack.pop() {
                    paras[p].close = extra;
                }
            }
            _ => {
                if let Some(&p) = stack.last() {
                    nodes[extra].para = Some(p);
                    paras[p].nodes.push(extra);
                }
            }
        }
    }
    paras.retain(|p| p.close > p.open);
    // indexes shifted by retain: rebuild node -> para links
    for n in nodes.iter_mut() {
        n.para = None;
    }
    for (pi, p) in paras.iter().enumerate() {
        for &ni in &p.nodes {
            nodes[ni].para = Some(pi);
        }
    }
    Parsed { nodes, paras }
}

/// Replace `find` across the runs of each paragraph; returns the new XML and
/// how many matches were replaced.
fn replace_in_xml(xml: &str, find: &str, with: &str) -> (String, usize) {
    if find.is_empty() {
        return (xml.to_string(), 0);
    }
    let parsed = parse_word_xml(xml);
    let mut texts: Vec<String> = parsed.nodes.iter().map(|n| n.text.clone()).collect();
    let mut changed = vec![false; texts.len()];
    let mut count = 0usize;
    for para in &parsed.paras {
        if para.nodes.is_empty() {
            continue;
        }
        let mut starts = Vec::with_capacity(para.nodes.len());
        let mut joined = String::new();
        for &ni in &para.nodes {
            starts.push(joined.len());
            joined.push_str(&parsed.nodes[ni].text);
        }
        let hits: Vec<(usize, usize)> = joined.match_indices(find).map(|(s, m)| (s, s + m.len())).collect();
        count += hits.len();
        // right to left, so earlier offsets stay valid
        for &(s, e) in hits.iter().rev() {
            let first = starts.iter().rposition(|&st| st <= s).unwrap_or(0);
            let last = starts.iter().rposition(|&st| st < e).unwrap_or(first);
            for k in first..=last {
                let ni = para.nodes[k];
                let node_start = starts[k];
                let t = &texts[ni];
                let from = s.saturating_sub(node_start).min(t.len());
                let to = (e - node_start).min(t.len());
                let mut next = String::new();
                next.push_str(&t[..from]);
                if k == first {
                    next.push_str(with);
                }
                next.push_str(&t[to..]);
                texts[ni] = next;
                changed[ni] = true;
            }
        }
    }
    if count == 0 {
        return (xml.to_string(), 0);
    }
    let mut out = String::with_capacity(xml.len() + 64);
    let mut at = 0usize;
    for (i, n) in parsed.nodes.iter().enumerate() {
        if !changed[i] {
            continue;
        }
        out.push_str(&xml[at..n.start]);
        out.push_str("<w:t xml:space=\"preserve\">");
        out.push_str(&xml_escape(&texts[i]));
        out.push_str("</w:t>");
        at = n.end;
    }
    out.push_str(&xml[at..]);
    (out, count)
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Paragraphs matching `want`: exact (ignoring case and spacing) first, then
/// those that contain it.
fn find_paras(parsed: &Parsed, want: &str) -> Vec<usize> {
    let w = norm(want);
    if w.is_empty() {
        return Vec::new();
    }
    let texts: Vec<String> = (0..parsed.paras.len()).map(|p| norm(&parsed.para_text(p))).collect();
    let exact: Vec<usize> = (0..texts.len()).filter(|&p| texts[p] == w).collect();
    if !exact.is_empty() {
        return exact;
    }
    (0..texts.len()).filter(|&p| texts[p].contains(&w)).collect()
}

fn is_heading_ppr(ppr: &str) -> bool {
    static STYLE: OnceLock<Regex> = OnceLock::new();
    re(&STYLE, r#"(?i)<w:pStyle\s+w:val="(heading|title|subtitle)"#).is_match(ppr) || ppr.contains("<w:outlineLvl")
}

/// The paragraph and run properties a new body paragraph should copy.
fn template_props(xml: &str, parsed: &Parsed, p: Option<usize>) -> (String, String) {
    static PPR: OnceLock<Regex> = OnceLock::new();
    static RPR: OnceLock<Regex> = OnceLock::new();
    static SECT: OnceLock<Regex> = OnceLock::new();
    let Some(p) = p else { return (String::new(), String::new()) };
    let body = &xml[parsed.paras[p].open..parsed.paras[p].close];
    let ppr = re(&PPR, r"(?s)<w:pPr>.*?</w:pPr>").find(body).map(|m| m.as_str().to_string()).unwrap_or_default();
    if is_heading_ppr(&ppr) {
        return (String::new(), String::new());
    }
    // a section break inside the copied properties would start a new section
    let ppr = re(&SECT, r"(?s)<w:sectPr\b.*?</w:sectPr>").replace_all(&ppr, "").into_owned();
    let after_ppr = body.find("</w:pPr>").map(|i| i + 8).unwrap_or(0);
    let rpr = re(&RPR, r"(?s)<w:r(?:\s[^>]*)?>\s*(<w:rPr>.*?</w:rPr>)")
        .captures(&body[after_ppr..])
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    (ppr, rpr)
}

fn new_paragraphs(text: &str, ppr: &str, rpr: &str) -> String {
    text.lines()
        .map(|line| {
            format!("<w:p>{ppr}<w:r>{rpr}<w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>", xml_escape(line.trim_end()))
        })
        .collect()
}

fn inside_table_cell(xml: &str, pos: usize) -> bool {
    let before = &xml[..pos];
    match (before.rfind("<w:tc>").max(before.rfind("<w:tc ")), before.rfind("</w:tc>")) {
        (Some(o), Some(c)) => o > c,
        (Some(_), None) => true,
        _ => false,
    }
}

fn insert_in_body(xml: &str, after: &str, text: &str) -> Result<(String, String), String> {
    let parsed = parse_word_xml(xml);
    if after.trim().is_empty() {
        // at the end of the body, before its closing section properties
        let body_end = xml.rfind("</w:body>").ok_or("the document has no body")?;
        let last_block = xml[..body_end].rfind("</w:p>").max(xml[..body_end].rfind("</w:tbl>")).unwrap_or(0);
        let at = match xml[..body_end].rfind("<w:sectPr") {
            Some(s) if s > last_block => s,
            _ => body_end,
        };
        let last_text = (0..parsed.paras.len()).rev().find(|&p| !parsed.para_text(p).trim().is_empty());
        let (ppr, rpr) = template_props(xml, &parsed, last_text);
        let mut out = xml.to_string();
        out.insert_str(at, &new_paragraphs(text, &ppr, &rpr));
        return Ok((out, "added at the end of the document".to_string()));
    }
    let hits = find_paras(&parsed, after);
    let Some(&anchor) = hits.first() else {
        return Err(format!("no paragraph says \"{}\"", after.trim()));
    };
    let next = (0..parsed.paras.len())
        .find(|&p| parsed.paras[p].open >= parsed.paras[anchor].close && !parsed.para_text(p).trim().is_empty());
    let (ppr, rpr) = template_props(xml, &parsed, next);
    let at = parsed.paras[anchor].close;
    let mut out = xml.to_string();
    out.insert_str(at, &new_paragraphs(text, &ppr, &rpr));
    let more = if hits.len() > 1 { format!(" (the first of {} that match)", hits.len()) } else { String::new() };
    Ok((out, format!("added after \"{}\"{more}", parsed.para_text(anchor).trim())))
}

fn delete_in_body(xml: &str, matching: &str, all: bool) -> Result<(String, String), String> {
    static PPR: OnceLock<Regex> = OnceLock::new();
    let parsed = parse_word_xml(xml);
    let hits = find_paras(&parsed, matching);
    if hits.is_empty() {
        return Err(format!("no paragraph says \"{}\"", matching.trim()));
    }
    if hits.len() > 1 && !all {
        return Err(format!(
            "{} paragraphs contain \"{}\"; nothing was removed. Quote more of the one to remove, or ask for all of them",
            hits.len(),
            matching.trim()
        ));
    }
    let mut out = xml.to_string();
    let mut gone = Vec::new();
    for &p in hits.iter().rev() {
        let (o, c) = (parsed.paras[p].open, parsed.paras[p].close);
        let body = &xml[o..c];
        gone.push(parsed.para_text(p).trim().to_string());
        // a table cell needs a paragraph, and a section break lives in one
        let replacement = if inside_table_cell(xml, o) || body.contains("<w:sectPr") {
            let ppr = re(&PPR, r"(?s)<w:pPr>.*?</w:pPr>").find(body).map(|m| m.as_str()).unwrap_or("");
            format!("<w:p>{ppr}</w:p>")
        } else {
            String::new()
        };
        out.replace_range(o..c, &replacement);
    }
    gone.reverse();
    let shown: Vec<String> = gone.iter().map(|g| format!("\"{}\"", g.chars().take(80).collect::<String>())).collect();
    Ok((out, format!("removed {}", shown.join(", "))))
}

fn is_text_part(name: &str) -> bool {
    name == "word/document.xml"
        || name == "word/footnotes.xml"
        || name == "word/endnotes.xml"
        || (name.starts_with("word/header") && name.ends_with(".xml"))
        || (name.starts_with("word/footer") && name.ends_with(".xml"))
}

/// Apply changes to a .docx. Fails, writing nothing, when no change matched.
pub fn edit_docx(bytes: &[u8], ops: &[DocxOp]) -> Result<(Vec<u8>, EditReport), String> {
    let mut entries = open_zip(bytes)?;
    if !entries.contains_key("word/document.xml") {
        return Err("this is not a Word document (no word/document.xml inside)".to_string());
    }
    if ops.is_empty() {
        return Err("no change was asked for".to_string());
    }
    let mut report = EditReport::default();
    let parts: Vec<String> = entries.keys().filter(|k| is_text_part(k)).cloned().collect();
    for op in ops {
        match op {
            DocxOp::Replace { find, with } => {
                let mut total = 0;
                for part in &parts {
                    let xml = String::from_utf8_lossy(&entries[part]).into_owned();
                    let (new, n) = replace_in_xml(&xml, find, with);
                    if n > 0 {
                        entries.insert(part.clone(), new.into_bytes());
                        total += n;
                    }
                }
                if total == 0 {
                    report.missed.push(format!("\"{find}\" is not in the document"));
                } else {
                    report.done.push(format!(
                        "replaced \"{find}\" with \"{with}\" ({total} time{})",
                        if total == 1 { "" } else { "s" }
                    ));
                }
            }
            DocxOp::Insert { after, text } => {
                if text.trim().is_empty() {
                    report.missed.push("no text was given to add".to_string());
                    continue;
                }
                let xml = String::from_utf8_lossy(&entries["word/document.xml"]).into_owned();
                match insert_in_body(&xml, after, text) {
                    Ok((new, what)) => {
                        entries.insert("word/document.xml".to_string(), new.into_bytes());
                        report.done.push(what);
                    }
                    Err(e) => report.missed.push(e),
                }
            }
            DocxOp::Delete { matching, all } => {
                let xml = String::from_utf8_lossy(&entries["word/document.xml"]).into_owned();
                match delete_in_body(&xml, matching, *all) {
                    Ok((new, what)) => {
                        entries.insert("word/document.xml".to_string(), new.into_bytes());
                        report.done.push(what);
                    }
                    Err(e) => report.missed.push(e),
                }
            }
        }
    }
    if report.done.is_empty() {
        return Err(format!("nothing was changed: {}", report.missed.join("; ")));
    }
    Ok((pack(&entries), report))
}

// ================================================================ Excel

/// Changes to one sheet of an .xlsx.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SheetEdit {
    /// Sheet name; empty means the first sheet.
    pub sheet: String,
    /// (cell, value): a number, text, a formula starting with `=`, or empty to clear.
    pub set: Vec<(String, String)>,
    /// Rows to add below the last filled row, starting in column A.
    pub append: Vec<Vec<String>>,
    /// Columns (e.g. "B") to total in a new row below the data.
    pub total: Vec<String>,
}

#[derive(Clone)]
struct XCell {
    col: usize,
    xml: String,
}

#[derive(Clone)]
struct XRow {
    num: usize,
    /// attributes other than r and spans
    attrs: String,
    cells: Vec<XCell>,
    raw: Option<String>,
}

fn col_index(letters: &str) -> Option<usize> {
    if letters.is_empty() || letters.len() > 3 || !letters.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut idx = 0usize;
    for b in letters.to_ascii_uppercase().bytes() {
        idx = idx * 26 + (b - b'A') as usize + 1;
    }
    Some(idx - 1)
}

/// "B4" -> (column 1, row 4).
pub fn parse_cell_ref(r: &str) -> Option<(usize, usize)> {
    let r = r.trim().replace('$', "");
    let letters: String = r.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits = &r[letters.len()..];
    let col = col_index(&letters)?;
    let row: usize = digits.parse().ok()?;
    if row == 0 || row > 1_048_576 || col >= 16_384 {
        return None;
    }
    Some((col, row))
}

fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let i = format!(" {attrs}").find(&key)?;
    let rest = &attrs[i + key.len() - 1..];
    rest.find('"').map(|j| &rest[..j])
}

fn strip_attr(attrs: &str, name: &str) -> String {
    let re = Regex::new(&format!(r#"\s*\b{name}="[^"]*""#)).unwrap();
    re.replace_all(attrs, "").trim().to_string()
}

fn parse_rows(sheet_data: &str) -> Vec<XRow> {
    static ROW: OnceLock<Regex> = OnceLock::new();
    static CELL: OnceLock<Regex> = OnceLock::new();
    let row_re = re(&ROW, r"(?s)<row\b([^>]*?)(?:/>|>(.*?)</row>)");
    let cell_re = re(&CELL, r"(?s)<c\b([^>]*?)(?:/>|>.*?</c>)");
    let mut rows = Vec::new();
    let mut prev = 0usize;
    for rc in row_re.captures_iter(sheet_data) {
        let attrs = rc.get(1).map(|m| m.as_str()).unwrap_or("");
        let num = attr(attrs, "r").and_then(|v| v.parse().ok()).unwrap_or(prev + 1);
        prev = num;
        let mut cells = Vec::new();
        let mut pcol: Option<usize> = None;
        if let Some(body) = rc.get(2) {
            for cc in cell_re.captures_iter(body.as_str()) {
                let col =
                    attr(&cc[1], "r").and_then(parse_cell_ref).map(|(c, _)| c).unwrap_or(pcol.map_or(0, |c| c + 1));
                pcol = Some(col);
                let xml = cc[0].to_string();
                // write r= so a cell keeps its place when neighbours are added
                let xml = if attr(&cc[1], "r").is_none() {
                    xml.replacen("<c", &format!("<c r=\"{}{num}\"", crate::sheetwrite::column_name(col)), 1)
                } else {
                    xml
                };
                cells.push(XCell { col, xml });
            }
        }
        let other = strip_attr(&strip_attr(attrs, "r"), "spans");
        rows.push(XRow { num, attrs: other, cells, raw: Some(rc[0].to_string()) });
    }
    rows
}

fn render_rows(rows: &[XRow]) -> String {
    let mut out = String::new();
    for r in rows {
        if let Some(raw) = &r.raw {
            out.push_str(raw);
            continue;
        }
        let extra = if r.attrs.is_empty() { String::new() } else { format!(" {}", r.attrs) };
        out.push_str(&format!("<row r=\"{}\"{extra}>", r.num));
        for c in &r.cells {
            out.push_str(&c.xml);
        }
        out.push_str("</row>");
    }
    out
}

fn shared_strings(entries: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    static SI: OnceLock<Regex> = OnceLock::new();
    static T: OnceLock<Regex> = OnceLock::new();
    let Some(b) = entries.get("xl/sharedStrings.xml") else { return Vec::new() };
    let xml = String::from_utf8_lossy(b);
    re(&SI, r"(?s)<si\b[^>]*>(.*?)</si>")
        .captures_iter(&xml)
        .map(|c| re(&T, r"(?s)<t\b[^>]*>(.*?)</t>").captures_iter(&c[1]).map(|t| xml_unescape(&t[1])).collect())
        .collect()
}

fn cell_value(xml: &str, shared: &[String]) -> String {
    static V: OnceLock<Regex> = OnceLock::new();
    static T: OnceLock<Regex> = OnceLock::new();
    static F: OnceLock<Regex> = OnceLock::new();
    let head = &xml[..xml.find('>').unwrap_or(xml.len())];
    let t = attr(head.trim_start_matches("<c"), "t").unwrap_or("");
    let v = re(&V, r"(?s)<v\b[^>]*>(.*?)</v>").captures(xml).map(|c| xml_unescape(&c[1]));
    match t {
        "s" => v.and_then(|i| i.trim().parse::<usize>().ok()).and_then(|i| shared.get(i).cloned()).unwrap_or_default(),
        "inlineStr" => re(&T, r"(?s)<t\b[^>]*>(.*?)</t>").captures_iter(xml).map(|c| xml_unescape(&c[1])).collect(),
        _ => match (v, re(&F, r"(?s)<f\b[^>]*>(.*?)</f>").captures(xml)) {
            (Some(v), _) => v,
            (None, Some(f)) => format!("={}", xml_unescape(&f[1])),
            _ => String::new(),
        },
    }
}

fn cell_number(xml: &str) -> Option<f64> {
    static V: OnceLock<Regex> = OnceLock::new();
    let head = &xml[..xml.find('>').unwrap_or(xml.len())];
    let t = attr(head.trim_start_matches("<c"), "t").unwrap_or("n");
    if t != "n" {
        return None;
    }
    re(&V, r"(?s)<v\b[^>]*>(.*?)</v>").captures(xml)?[1].trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

fn has_content(xml: &str) -> bool {
    xml.contains("<v>") || xml.contains("<v ") || xml.contains("<is>") || xml.contains("<f>") || xml.contains("<f ")
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.10}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn looks_numeric(v: &str) -> Option<f64> {
    let t = v.trim();
    if t.is_empty() || t.starts_with('+') || (t.len() > 1 && t.starts_with('0') && !t.starts_with("0.")) {
        return None;
    }
    t.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn build_cell(reference: &str, style: Option<&str>, value: &str, cached: Option<f64>) -> String {
    let s = style.map(|s| format!(" s=\"{s}\"")).unwrap_or_default();
    if value.is_empty() {
        return format!("<c r=\"{reference}\"{s}/>");
    }
    if let Some(f) = value.strip_prefix('=') {
        let v = cached.map(|n| format!("<v>{}</v>", fmt_num(n))).unwrap_or_default();
        return format!("<c r=\"{reference}\"{s}><f>{}</f>{v}</c>", xml_escape(f.trim()));
    }
    if let Some(n) = looks_numeric(value) {
        return format!("<c r=\"{reference}\"{s}><v>{}</v></c>", fmt_num(n));
    }
    format!("<c r=\"{reference}\"{s} t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>", xml_escape(value))
}

struct Sheet {
    rows: Vec<XRow>,
    shared: Vec<String>,
}

impl Sheet {
    fn row_mut(&mut self, num: usize) -> &mut XRow {
        let pos = self.rows.iter().position(|r| r.num >= num).unwrap_or(self.rows.len());
        if self.rows.get(pos).map(|r| r.num) != Some(num) {
            self.rows.insert(pos, XRow { num, attrs: String::new(), cells: Vec::new(), raw: None });
        }
        &mut self.rows[pos]
    }

    fn get(&self, col: usize, row: usize) -> Option<&XCell> {
        self.rows.iter().find(|r| r.num == row)?.cells.iter().find(|c| c.col == col)
    }

    fn style_of(&self, col: usize, row: usize) -> Option<String> {
        let c = self.get(col, row)?;
        let head = &c.xml[..c.xml.find('>').unwrap_or(c.xml.len())];
        attr(head.trim_start_matches("<c"), "s").map(str::to_string)
    }

    /// Put a value in a cell; returns what was there before.
    fn put(
        &mut self,
        col: usize,
        row: usize,
        value: &str,
        style: Option<String>,
        cached: Option<f64>,
    ) -> Result<String, String> {
        let reference = format!("{}{row}", crate::sheetwrite::column_name(col));
        let old = self.get(col, row).map(|c| c.xml.clone());
        if let Some(o) = &old {
            if o.contains("t=\"shared\"") && o.contains(" ref=\"") {
                return Err(format!("{reference} holds a formula that other cells copy, so it was left alone"));
            }
        }
        let before = old.as_deref().map(|o| cell_value(o, &self.shared)).unwrap_or_default();
        let style = style.or_else(|| self.style_of(col, row));
        let xml = build_cell(&reference, style.as_deref(), value, cached);
        let r = self.row_mut(row);
        r.raw = None;
        match r.cells.iter().position(|c| c.col >= col) {
            Some(i) if r.cells[i].col == col => r.cells[i].xml = xml,
            Some(i) => r.cells.insert(i, XCell { col, xml }),
            None => r.cells.push(XCell { col, xml }),
        }
        Ok(before)
    }

    fn last_filled_row(&self) -> Option<usize> {
        self.rows.iter().rev().find(|r| r.cells.iter().any(|c| has_content(&c.xml))).map(|r| r.num)
    }

    fn first_filled_row(&self) -> Option<usize> {
        self.rows.iter().find(|r| r.cells.iter().any(|c| has_content(&c.xml))).map(|r| r.num)
    }
}

fn sheet_targets(entries: &BTreeMap<String, Vec<u8>>) -> Vec<(String, String)> {
    static REL: OnceLock<Regex> = OnceLock::new();
    static SH: OnceLock<Regex> = OnceLock::new();
    let mut rels = BTreeMap::new();
    if let Some(b) = entries.get("xl/_rels/workbook.xml.rels") {
        let x = String::from_utf8_lossy(b);
        for m in re(&REL, r"<Relationship\b[^>]*>").find_iter(&x) {
            let t = m.as_str();
            if let (Some(id), Some(tgt)) = (attr(&t[13..], "Id"), attr(&t[13..], "Target")) {
                let norm = tgt.trim_start_matches('/');
                let full = if norm.starts_with("xl/") { norm.to_string() } else { format!("xl/{norm}") };
                rels.insert(id.to_string(), full);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(b) = entries.get("xl/workbook.xml") {
        let x = String::from_utf8_lossy(b);
        for m in re(&SH, r"<sheet\b[^>]*>").find_iter(&x) {
            let t = &m.as_str()[6..];
            let name = attr(t, "name").map(xml_unescape).unwrap_or_default();
            if let Some(target) = attr(t, "r:id").and_then(|id| rels.get(id)) {
                out.push((name, target.clone()));
            }
        }
    }
    out
}

/// Excel recalculates every formula on open, and the stale calculation
/// chain is dropped (Excel rebuilds it), so changed values flow into totals.
fn recalc_on_open(entries: &mut BTreeMap<String, Vec<u8>>) {
    if let Some(b) = entries.get("xl/workbook.xml") {
        let mut x = String::from_utf8_lossy(b).into_owned();
        if let Some(i) = x.find("<calcPr") {
            let end = i + x[i..].find('>').unwrap_or(0);
            if !x[i..end].contains("fullCalcOnLoad") {
                x.insert_str(i + 7, " fullCalcOnLoad=\"1\"");
            }
        } else {
            let at = ["</sheets>", "</functionGroups>", "</externalReferences>", "</definedNames>", "<definedNames/>"]
                .iter()
                .filter_map(|t| x.find(t).map(|i| i + t.len()))
                .max();
            if let Some(at) = at {
                x.insert_str(at, "<calcPr fullCalcOnLoad=\"1\"/>");
            }
        }
        entries.insert("xl/workbook.xml".to_string(), x.into_bytes());
    }
    if entries.remove("xl/calcChain.xml").is_some() {
        static CHAIN_REL: OnceLock<Regex> = OnceLock::new();
        static CHAIN_CT: OnceLock<Regex> = OnceLock::new();
        if let Some(b) = entries.get("xl/_rels/workbook.xml.rels") {
            let x = String::from_utf8_lossy(b);
            let y = re(&CHAIN_REL, r#"<Relationship\b[^>]*calcChain[^>]*/>"#).replace_all(&x, "").into_owned();
            entries.insert("xl/_rels/workbook.xml.rels".to_string(), y.into_bytes());
        }
        if let Some(b) = entries.get("[Content_Types].xml") {
            let x = String::from_utf8_lossy(b);
            let y = re(&CHAIN_CT, r#"<Override\b[^>]*calcChain[^>]*/>"#).replace_all(&x, "").into_owned();
            entries.insert("[Content_Types].xml".to_string(), y.into_bytes());
        }
    }
}

/// Apply changes to one sheet of an .xlsx. Other sheets, styles and formulas
/// are kept byte for byte. Fails, writing nothing, when nothing changed.
pub fn edit_xlsx(bytes: &[u8], edit: &SheetEdit) -> Result<(Vec<u8>, EditReport), String> {
    static DATA: OnceLock<Regex> = OnceLock::new();
    static DIM: OnceLock<Regex> = OnceLock::new();
    let mut entries = open_zip(bytes)?;
    let sheets = sheet_targets(&entries);
    if sheets.is_empty() {
        return Err("this is not an Excel workbook (no sheets inside)".to_string());
    }
    let (name, target) = if edit.sheet.trim().is_empty() {
        sheets[0].clone()
    } else {
        let w = edit.sheet.trim().to_lowercase();
        sheets.iter().find(|(n, _)| n.to_lowercase() == w).cloned().ok_or_else(|| {
            format!(
                "there is no sheet called \"{}\" (the sheets are: {})",
                edit.sheet.trim(),
                sheets.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
            )
        })?
    };
    let xml =
        String::from_utf8_lossy(entries.get(&target).ok_or("the sheet's data is missing from the file")?).into_owned();
    let data_re = re(&DATA, r"(?s)<sheetData\s*/>|<sheetData\b[^>]*>(.*?)</sheetData>");
    let m = data_re.captures(&xml).ok_or("the sheet has no data section")?;
    let whole = m.get(0).unwrap();
    let mut sheet =
        Sheet { rows: parse_rows(m.get(1).map(|x| x.as_str()).unwrap_or("")), shared: shared_strings(&entries) };
    let mut report = EditReport::default();

    for (reference, value) in &edit.set {
        let Some((col, row)) = parse_cell_ref(reference) else {
            report.missed.push(format!("\"{reference}\" is not a cell like B4"));
            continue;
        };
        match sheet.put(col, row, value.trim(), None, None) {
            Ok(before) => {
                let r = reference.trim().to_ascii_uppercase();
                report.done.push(if before.is_empty() {
                    format!("{r} set to {}", value.trim())
                } else {
                    format!("{r}: {before} -> {}", value.trim())
                });
            }
            Err(e) => report.missed.push(e),
        }
    }

    if !edit.append.is_empty() {
        let last = sheet.last_filled_row();
        let header_only = last.is_some() && last == sheet.first_filled_row();
        let ends_in_total = last
            .and_then(|l| sheet.rows.iter().find(|r| r.num == l))
            .map(|r| r.cells.iter().any(|c| cell_value(&c.xml, &sheet.shared).trim().eq_ignore_ascii_case("total")))
            .unwrap_or(false);
        let start = last.map_or(1, |l| l + 1);
        let mut added = 0usize;
        for (i, vals) in edit.append.iter().enumerate() {
            let row = start + i;
            for (col, v) in vals.iter().enumerate() {
                if v.trim().is_empty() {
                    continue;
                }
                let style = if header_only { None } else { last.and_then(|t| sheet.style_of(col, t)) };
                if let Err(e) = sheet.put(col, row, v.trim(), style, None) {
                    report.missed.push(e);
                }
            }
            added += 1;
        }
        if added > 0 {
            let end = start + added - 1;
            report.done.push(if added == 1 {
                format!("added row {start}")
            } else {
                format!("added rows {start}-{end}")
            });
            if ends_in_total {
                report.done.push(format!(
                    "note: the sheet ended with a Total row (row {}); the new rows are below it and that total does not include them",
                    start - 1
                ));
            }
        }
    }

    if !edit.total.is_empty() {
        match (sheet.first_filled_row(), sheet.last_filled_row()) {
            (Some(first), Some(last)) => {
                let cols: Vec<(String, usize)> = edit
                    .total
                    .iter()
                    .filter_map(|c| {
                        let l = c.trim().trim_end_matches(|ch: char| ch.is_ascii_digit()).to_ascii_uppercase();
                        col_index(&l).map(|i| (l, i))
                    })
                    .collect();
                if cols.is_empty() {
                    report.missed.push("no column to total was named (use letters like B)".to_string());
                } else {
                    // a text header in the first filled row is not summed
                    let header = cols.iter().any(|(_, i)| {
                        sheet.get(*i, first).is_some_and(|c| has_content(&c.xml) && cell_number(&c.xml).is_none())
                    });
                    let from = if header { first + 1 } else { first };
                    let row = last + 1;
                    let mut parts = Vec::new();
                    if !cols.iter().any(|(_, i)| *i == 0) && sheet.get(0, row).is_none() {
                        let style = sheet.style_of(0, last);
                        let _ = sheet.put(0, row, "Total", style, None);
                    }
                    for (letter, i) in &cols {
                        let sum: f64 =
                            (from..=last).filter_map(|r| sheet.get(*i, r)).filter_map(|c| cell_number(&c.xml)).sum();
                        let style = sheet.style_of(*i, last);
                        let formula = format!("=SUM({letter}{from}:{letter}{last})");
                        match sheet.put(*i, row, &formula, style, Some(sum)) {
                            Ok(_) => parts.push(format!("{letter}{row} = {} ({})", fmt_num(sum), &formula[1..])),
                            Err(e) => report.missed.push(e),
                        }
                    }
                    if !parts.is_empty() {
                        report.done.push(format!("total row {row}: {}", parts.join(", ")));
                    }
                }
            }
            _ => report.missed.push("the sheet is empty, so there is nothing to total".to_string()),
        }
    }

    if report.done.is_empty() {
        return Err(format!("nothing was changed: {}", report.missed.join("; ")));
    }
    let new_data = format!("<sheetData>{}</sheetData>", render_rows(&sheet.rows));
    let mut new_xml = format!("{}{}{}", &xml[..whole.start()], new_data, &xml[whole.end()..]);
    // the used-range hint is optional and would now be stale
    new_xml = re(&DIM, r"<dimension\b[^>]*/>").replace(&new_xml, "").into_owned();
    entries.insert(target, new_xml.into_bytes());
    recalc_on_open(&mut entries);
    report.done.insert(0, format!("sheet \"{name}\""));
    Ok((pack(&entries), report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_split_over_three_runs_is_replaced_in_the_first_run() {
        let xml = r#"<w:body><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Date: 12 Ma</w:t></w:r><w:r><w:t>rch 20</w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>24 ok</w:t></w:r></w:p></w:body>"#;
        let (out, n) = replace_in_xml(xml, "12 March 2024", "3 June 2025");
        assert_eq!(n, 1);
        let p = parse_word_xml(&out);
        assert_eq!(p.para_text(0), "Date: 3 June 2025 ok");
        assert!(out.contains("<w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">Date: 3 June 2025</w:t>"));
        assert!(out.contains("<w:rPr><w:i/></w:rPr><w:t xml:space=\"preserve\"> ok</w:t>"));
    }

    #[test]
    fn a_heading_or_a_section_break_is_never_copied_into_a_new_paragraph() {
        assert!(is_heading_ppr(r#"<w:pPr><w:pStyle w:val="Heading2"/></w:pPr>"#));
        assert!(is_heading_ppr(r#"<w:pPr><w:outlineLvl w:val="0"/></w:pPr>"#));
        assert!(!is_heading_ppr(r#"<w:pPr><w:pStyle w:val="ListBullet"/></w:pPr>"#));
        let xml = r#"<w:body><w:p><w:pPr><w:jc w:val="both"/><w:sectPr><w:cols w:num="2"/></w:sectPr></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>x</w:t></w:r></w:p></w:body>"#;
        let parsed = parse_word_xml(xml);
        let (ppr, rpr) = template_props(xml, &parsed, Some(0));
        assert_eq!(ppr, r#"<w:pPr><w:jc w:val="both"/></w:pPr>"#);
        assert_eq!(rpr, "<w:rPr><w:b/></w:rPr>");
    }

    #[test]
    fn cell_refs_parse() {
        assert_eq!(parse_cell_ref("B4"), Some((1, 4)));
        assert_eq!(parse_cell_ref("$AA$10"), Some((26, 10)));
        assert_eq!(parse_cell_ref("4B"), None);
        assert_eq!(parse_cell_ref("B0"), None);
    }

    #[test]
    fn edited_copies_get_a_free_name_next_to_the_original() {
        let dir = std::env::temp_dir().join(format!("stick-edited-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("resume.docx");
        assert_eq!(edited_path(&orig, "edited"), dir.join("resume-edited.docx"));
        std::fs::write(dir.join("resume-edited.docx"), b"x").unwrap();
        assert_eq!(edited_path(&orig, "edited"), dir.join("resume-edited-2.docx"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
