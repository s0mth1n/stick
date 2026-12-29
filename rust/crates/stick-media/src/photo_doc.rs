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
        .map(|p| stick_safety::re::new(p).expect("fixed pattern"))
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
/// The format wants the column grid before the rows, and every row as wide
/// as the grid, so short rows get empty cells.
fn table_xml(rows: &[&str]) -> String {
    let rows: Vec<Vec<&str>> = rows
        .iter()
        .filter(|row| !row.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')))
        .map(|row| row.trim().trim_matches('|').split('|').map(str::trim).collect())
        .collect();
    let cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let width = 9000 / cols;
    let mut out = String::from(
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/><w:tblBorders><w:top w:val="single"/><w:left w:val="single"/><w:bottom w:val="single"/><w:right w:val="single"/><w:insideH w:val="single"/><w:insideV w:val="single"/></w:tblBorders></w:tblPr><w:tblGrid>"#,
    );
    for _ in 0..cols {
        out.push_str(&format!(r#"<w:gridCol w:w="{width}"/>"#));
    }
    out.push_str("</w:tblGrid>");
    for row in &rows {
        out.push_str("<w:tr>");
        for i in 0..cols {
            let cell = row.get(i).copied().unwrap_or("");
            out.push_str(&format!(
                r#"<w:tc><w:p><w:r><w:t xml:space="preserve">{}</w:t></w:r></w:p></w:tc>"#,
                xml_escape(cell)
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
            paras
                .push_str(&format!(r#"<w:p><w:r><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#, xml_escape(content)));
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

// WHICH SIDE OF THE FRAME THE PAGE RUNS PAST. The method is the one the Python
// version took from pagescan (7RPlus-GmbH/pagescan, src/pagescan/edges.py):
// paper is bright, low-saturation pixels (S < 100, V >= 100 on 0-255), and
// paper that reaches an edge of the photo means the page goes on past it. A
// pixel only counts as paper where its 3x3 brightness spread is small, since
// noise is bright and grey often enough to pass the colour test alone.
const PAPER_S_MAX: u8 = 100;
const PAPER_V_MIN: u8 = 100;
const PAPER_EDGE_PX: u32 = 3;
const PAPER_FLAT_MAX: u8 = 12;
const PAPER_FILL_MIN: f64 = 0.55;
const PAPER_MIN_BOX: f64 = 0.02;
const INK_LUM_MAX: u8 = 110;
const INK_PAPER_NEAR: i64 = 6;
/// Photos are looked at no bigger than this on their long side.
const LOOK_PX: u32 = 1600;

struct Pixels {
    w: u32,
    h: u32,
    rgb: Vec<[u8; 3]>,
    lum: Vec<u8>,
}

impl Pixels {
    fn read(data: &[u8]) -> Option<Self> {
        let img = image::load_from_memory(data).ok()?;
        let img = if img.width().max(img.height()) > LOOK_PX {
            img.resize(LOOK_PX, LOOK_PX, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let rgb = img.to_rgb8();
        let (w, h) = rgb.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        let px: Vec<[u8; 3]> = rgb.pixels().map(|p| p.0).collect();
        let lum = px
            .iter()
            .map(|[r, g, b]| (0.299 * f64::from(*r) + 0.587 * f64::from(*g) + 0.114 * f64::from(*b)).round() as u8)
            .collect();
        Some(Self { w, h, rgb: px, lum })
    }
    fn at(&self, x: u32, y: u32) -> usize {
        (y * self.w + x) as usize
    }
    /// Bright and grey, as pagescan's paper mask has it.
    fn papery(&self, x: u32, y: u32) -> bool {
        let [r, g, b] = self.rgb[self.at(x, y)];
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let s = if max == 0 { 0 } else { ((u16::from(max - min) * 255) / u16::from(max)) as u8 };
        s < PAPER_S_MAX && max >= PAPER_V_MIN
    }
    /// Papery and flat: a page is a large even region, noise is not.
    fn paper(&self, x: u32, y: u32) -> bool {
        if !self.papery(x, y) {
            return false;
        }
        let (mut lo, mut hi) = (255u8, 0u8);
        for dy in -1i64..=1 {
            for dx in -1i64..=1 {
                let (xx, yy) = (i64::from(x) + dx, i64::from(y) + dy);
                if xx >= 0 && yy >= 0 && xx < i64::from(self.w) && yy < i64::from(self.h) {
                    let v = self.lum[self.at(xx as u32, yy as u32)];
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
        }
        hi - lo <= PAPER_FLAT_MAX
    }
    /// Dark and right beside paper: text, not the desk.
    fn ink(&self, x: u32, y: u32) -> bool {
        if self.lum[self.at(x, y)] >= INK_LUM_MAX {
            return false;
        }
        for dy in -INK_PAPER_NEAR..=INK_PAPER_NEAR {
            for dx in -INK_PAPER_NEAR..=INK_PAPER_NEAR {
                let (xx, yy) = (i64::from(x) + dx, i64::from(y) + dy);
                if xx >= 0
                    && yy >= 0
                    && xx < i64::from(self.w)
                    && yy < i64::from(self.h)
                    && self.papery(xx as u32, yy as u32)
                {
                    return true;
                }
            }
        }
        false
    }
    fn strip(&self, side: &str) -> Vec<(u32, u32)> {
        let e = PAPER_EDGE_PX;
        let (w, h) = (self.w, self.h);
        match side {
            "top" => (0..e.min(h)).flat_map(|y| (0..w).map(move |x| (x, y))).collect(),
            "bottom" => (h.saturating_sub(e)..h).flat_map(|y| (0..w).map(move |x| (x, y))).collect(),
            "left" => (0..e.min(w)).flat_map(|x| (0..h).map(move |y| (x, y))).collect(),
            _ => (w.saturating_sub(e)..w).flat_map(|x| (0..h).map(move |y| (x, y))).collect(),
        }
    }
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

fn paper_edges(px: &Pixels) -> Vec<&'static str> {
    // Is there a page at all? Sampled on a grid: the box the paper spans must
    // be mostly paper and not tiny.
    let step = (px.w.min(px.h) / 160).max(1);
    let (mut pts, mut x0, mut y0, mut x1, mut y1) = (0u64, u32::MAX, u32::MAX, 0u32, 0u32);
    for y in (0..px.h).step_by(step as usize) {
        for x in (0..px.w).step_by(step as usize) {
            if px.paper(x, y) {
                pts += 1;
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if pts == 0 {
        return Vec::new();
    }
    let boxed = u64::from((x1 - x0) / step + 1) * u64::from((y1 - y0) / step + 1);
    if (pts as f64) / (boxed as f64) < PAPER_FILL_MIN {
        return Vec::new();
    }
    if ((boxed * u64::from(step) * u64::from(step)) as f64) < PAPER_MIN_BOX * f64::from(px.w) * f64::from(px.h) {
        return Vec::new();
    }
    SIDES.into_iter().filter(|s| px.strip(s).iter().any(|&(x, y)| px.paper(x, y))).collect()
}

fn ink_edges(px: &Pixels) -> Vec<&'static str> {
    SIDES.into_iter().filter(|s| px.strip(s).iter().any(|&(x, y)| px.ink(x, y))).collect()
}

/// Sides of the photo the page runs past. Paper on one to three edges is proof
/// by itself; paper on all four (a page shot from too close, or a screenshot)
/// is decided by text reaching the edge.
pub fn cut_off_sides(data: &[u8]) -> Vec<&'static str> {
    let Some(px) = Pixels::read(data) else {
        return Vec::new();
    };
    let paper = paper_edges(&px);
    if paper.len() == 4 {
        return ink_edges(&px);
    }
    paper
}

/// What he is told when the page ran past the frame, or "" when it did not.
pub fn cut_off_line(sides: &[&str]) -> String {
    if sides.is_empty() {
        return String::new();
    }
    let place = sides.iter().map(|s| format!("the {s}")).collect::<Vec<_>>().join(" and ");
    let edge = if sides.len() == 1 { "edge" } else { "edges" };
    format!("The page runs past {place} {edge} of the photo, so part of it was never in the frame. Send it again with the whole page in view and I'll redo it.")
}

#[cfg(test)]
mod edge_tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn png(img: &RgbImage) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A dark desk with a white page in the given box, and lines of text on it.
    fn page_on_desk(w: u32, h: u32, page: (u32, u32, u32, u32), text_to_edge: bool) -> RgbImage {
        let mut img = RgbImage::from_pixel(w, h, Rgb([60, 45, 30]));
        let (x0, y0, x1, y1) = page;
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, Rgb([235, 235, 230]));
            }
        }
        for line in 0..6u32 {
            let y = y0 + 30 + line * 25;
            let end = if text_to_edge { x1 } else { x1.saturating_sub(30) };
            for yy in y..(y + 4).min(y1) {
                for x in (x0 + 30)..end {
                    img.put_pixel(x, yy, Rgb([20, 20, 20]));
                }
            }
        }
        img
    }

    /// Microsoft's validator rejected a table with no column grid.
    #[test]
    fn a_word_table_has_its_column_grid_and_full_rows() {
        let x = super::table_xml(&["| Item | Cost | Note |", "|---|---|---|", "| Train | 2,400 |"]);
        let grid = x.find("<w:tblGrid>").expect("a grid");
        assert!(grid < x.find("<w:tr>").unwrap(), "the grid comes before the rows");
        assert_eq!(x.matches("<w:gridCol ").count(), 3);
        assert_eq!(x.matches("<w:tc>").count(), 6, "the short row is filled out to three cells");
    }

    #[test]
    fn a_whole_page_on_a_desk_runs_past_no_edge() {
        let img = page_on_desk(400, 300, (80, 40, 320, 260), false);
        assert!(cut_off_sides(&png(&img)).is_empty());
    }

    #[test]
    fn a_page_off_the_bottom_is_named() {
        let img = page_on_desk(400, 300, (80, 40, 320, 300), false);
        let sides = cut_off_sides(&png(&img));
        assert_eq!(sides, vec!["bottom"]);
        assert!(cut_off_line(&sides).starts_with("The page runs past the bottom edge"));
    }

    #[test]
    fn a_page_shot_too_close_is_judged_by_its_text() {
        let full = page_on_desk(400, 300, (0, 0, 400, 300), true);
        assert_eq!(cut_off_sides(&png(&full)), vec!["right"]);
        let framed = page_on_desk(400, 300, (0, 0, 400, 300), false);
        assert!(cut_off_sides(&png(&framed)).is_empty());
    }

    #[test]
    fn noise_is_no_page_and_a_broken_file_is_no_answer() {
        let mut img = RgbImage::new(200, 150);
        let mut seed = 7u32;
        for p in img.pixels_mut() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let v = (seed >> 16) as u8;
            *p = Rgb([v, v, v]);
        }
        assert!(cut_off_sides(&png(&img)).is_empty());
        assert!(cut_off_sides(b"not a picture").is_empty());
    }
}
