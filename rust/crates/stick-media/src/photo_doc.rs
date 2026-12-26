//! Turn photo transcription text into a clean `.docx` or `.pdf` mirroring
//! `backend/stick/photo_doc.py`.

use crate::docgen::write_pdf;
use crate::photo_pdf::slug;
use crate::zip_pure::{build_zip, write_bytes_atomic, xml_escape};
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

/// What a page read from a photo is asked for.
pub const PROMPT: &str = "Read the photograph of a document and write out its text as simple Markdown: its own title first as '# Title' (or a short name from its content), headings as '## ', tables as pipe tables with their own columns in their own order. Transcribe what is on the page and nothing else: no commentary, no summary. A word or number you cannot read with confidence is written [?word?]; never guess a digit or a name. If there is no readable page, answer exactly NOTHING.";

/// "docx" for a file he can edit, "pdf" when he named a PDF, else `None`. A
/// question about a document is not an ask for one.
pub fn wants_document(text: &str) -> Option<&'static str> {
    static RULES: OnceLock<[Regex; 4]> = OnceLock::new();
    let [make, question, about_file, pdf] = RULES.get_or_init(|| {
        [
            r"(?i)\b(?:put|type|write|turn|make|save|convert|get|give|create|transcribe|export|need|want)\b[^\n]{0,60}?\b(?:docx|doc|document|word|pdf|file)\b|\btype (?:this|it) up\b|\bwrite (?:this|it) up\b|\b(?:docx|pdf) (?:of|version of|copy of) (?:this|it)\b|\bsomething (?:i can|to) print\b|\bprintable\b|\bon paper\b",
            r"(?i)\bwhat(?:'s| is| does| do)\b.*\b(?:document|page|photo|say|says|read)\b",
            r"(?i)\bmake sense of\b|\bsave (?:this|that|the) file\b",
            r"(?i)\bpdf\b",
        ]
        .map(|p| Regex::new(p).expect("fixed pattern"))
    });
    let t = text.trim();
    let asked = t.chars().count() <= 300
        && make.is_match(t)
        && !(question.is_match(t) && !make.is_match(t))
        && !(about_file.is_match(t) && !pdf.is_match(t));
    asked.then_some(if pdf.is_match(t) { "pdf" } else { "docx" })
}

pub fn first_heading(text: &str) -> String {
    for raw in text.lines() {
        let ln = raw.trim().trim_start_matches('#').trim();
        if !ln.is_empty() {
            return ln.chars().take(80).collect();
        }
    }
    "Document".to_string()
}

/// Words on the page; table rules and pipes are not words.
pub fn words(text: &str) -> usize {
    text.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count()
}

/// Spots the reader could not make out.
pub fn marks(text: &str) -> usize {
    text.matches("[?").count()
}

pub fn provenance(source_label: &str, pages: usize, unclear_marks: usize) -> String {
    let mut s = format!("Transcribed from {source_label} ({pages} page");
    if pages != 1 {
        s.push('s');
    }
    s.push(')');
    if unclear_marks > 0 {
        s.push_str(&format!("; {unclear_marks} unclear mark(s)"));
    }
    s.push('.');
    s
}

pub fn doc_filename(title: &str, ext: &str) -> String {
    let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    format!("{}.{}", slug(title), if e == "pdf" { "pdf" } else { "docx" })
}

/// Pipe-table lines as a bordered Word table; the `|---|` rule is left out.
fn table_xml(rows: &[&str]) -> String {
    let mut out = String::from(
        r#"<w:tbl><w:tblPr><w:tblBorders><w:top w:val="single"/><w:left w:val="single"/><w:bottom w:val="single"/><w:right w:val="single"/><w:insideH w:val="single"/><w:insideV w:val="single"/></w:tblBorders></w:tblPr>"#,
    );
    for row in rows {
        if row.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
            continue;
        }
        out.push_str("<w:tr>");
        for cell in row.trim_matches('|').split('|') {
            out.push_str(&format!(
                r#"<w:tc><w:p><w:r><w:t xml:space="preserve">{}</w:t></w:r></w:p></w:tc>"#,
                xml_escape(cell.trim())
            ));
        }
        out.push_str("</w:tr>");
    }
    out.push_str("</w:tbl><w:p/>");
    out
}

pub fn build_docx(title: &str, body: &str, out_path: &Path) -> Result<usize, String> {
    let mut paras = String::new();
    if !title.trim().is_empty() {
        paras.push_str(&format!(
            r#"<w:p><w:r><w:rPr><w:b/><w:sz w:val="32"/></w:rPr><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
            xml_escape(title.trim())
        ));
    }
    let mut lines = body.lines().peekable();
    while let Some(raw) = lines.next() {
        let line = raw.trim();
        if line.starts_with('|') {
            let mut rows = vec![line];
            while let Some(next) = lines.next_if(|l| l.trim_start().starts_with('|')) {
                rows.push(next.trim());
            }
            paras.push_str(&table_xml(&rows));
            continue;
        }
        if line.is_empty() {
            paras.push_str("<w:p/>");
            continue;
        }
        let (is_bold, content) = if let Some(h) = line.strip_prefix("## ").or_else(|| line.strip_prefix("# ")) {
            (true, h.trim())
        } else {
            (false, line)
        };
        if is_bold {
            paras.push_str(&format!(
                r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
                xml_escape(content)
            ));
        } else {
            paras.push_str(&format!(
                r#"<w:p><w:r><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
                xml_escape(content)
            ));
        }
    }

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>{paras}</w:body>
</w:document>"#
    );
    let bytes = build_zip(&[
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", root_rels.as_bytes()),
        ("word/document.xml", doc_xml.as_bytes()),
    ]);
    let n = bytes.len();
    write_bytes_atomic(out_path, &bytes)?;
    Ok(n)
}

pub fn build_pdf(title: &str, body: &str, out_path: &Path) -> Result<usize, String> {
    write_pdf(out_path, title, body, "prose", &[])
}
