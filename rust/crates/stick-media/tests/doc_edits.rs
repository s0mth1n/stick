//! Editing files he already has: each test builds a small real file, edits
//! it, opens the result with the readers Stick uses, and checks the change,
//! the parts left alone, and that the original bytes did not change.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use std::path::PathBuf;
use stick_media::docread::read_pages;
use stick_media::officeedit::{edit_docx, edit_xlsx, edited_path, DocxOp, SheetEdit};
use stick_media::pdfedit;
use stick_media::zip_pure::{build_zip, read_zip_entries};

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stick-doc-edits-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn entries(bytes: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    read_zip_entries(bytes, 2000, 64 << 20).unwrap()
}

// ---------------------------------------------------------------- Word

const DOC_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Sam Example</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">Updated: 14 Febr</w:t></w:r><w:proofErr w:type="spellStart"/><w:r><w:rPr><w:i/></w:rPr><w:t>uary 20</w:t></w:r><w:r><w:t>23 &amp; later</w:t></w:r></w:p>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Experience</w:t></w:r></w:p>
<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>Made-up Corp, 2020 to 2023</w:t></w:r></w:p>
<w:p><w:r><w:t>Old hobby line to drop</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell only paragraph</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
<w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>
</w:body></w:document>"#;

const HEADER_XML: &str = r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Sam Example - 14 February 2023</w:t></w:r></w:p></w:hdr>"#;

fn sample_docx() -> Vec<u8> {
    sample_docx_with(DOC_XML.to_string())
}

fn sample_docx_with(doc: String) -> Vec<u8> {
    build_zip(&[
        ("[Content_Types].xml", br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/></Types>"#),
        ("word/document.xml", doc.as_bytes()),
        ("word/header1.xml", HEADER_XML.as_bytes()),
        ("word/styles.xml", b"<w:styles/>"),
    ])
}

fn docx_text(bytes: &[u8], dir: &std::path::Path) -> String {
    let p = dir.join("check.docx");
    std::fs::write(&p, bytes).unwrap();
    read_pages(&p).unwrap().join("\n")
}

#[test]
fn word_replace_finds_text_split_over_runs_and_keeps_the_rest() {
    let dir = tmp("docx-replace");
    let original = sample_docx();
    let orig_path = dir.join("resume.docx");
    std::fs::write(&orig_path, &original).unwrap();

    let ops = vec![DocxOp::Replace { find: "14 February 2023".into(), with: "2 January 2027".into() }];
    let (out, report) = edit_docx(&std::fs::read(&orig_path).unwrap(), &ops).unwrap();
    assert!(report.missed.is_empty(), "{report:?}");
    // once in the body (over three runs) and once in the header
    assert!(report.done[0].contains("2 times"), "{report:?}");

    let text = docx_text(&out, &dir);
    assert!(text.contains("Updated: 2 January 2027 & later"), "{text}");
    assert!(!text.contains("February"), "{text}");
    for kept in ["Sam Example", "Experience", "Made-up Corp, 2020 to 2023", "Cell only paragraph"] {
        assert!(text.contains(kept), "{kept} in {text}");
    }
    let e = entries(&out);
    let doc = String::from_utf8_lossy(&e["word/document.xml"]);
    // the replacement took the bold run's formatting; the italic run lost only its matched letters
    assert!(doc.contains(r#"<w:rPr><w:b/></w:rPr><w:t xml:space="preserve">Updated: 2 January 2027</w:t>"#), "{doc}");
    assert!(doc.contains(r#"<w:rPr><w:i/></w:rPr><w:t xml:space="preserve"></w:t>"#), "{doc}");
    assert!(doc.contains(r#"<w:t xml:space="preserve"> &amp; later</w:t>"#), "{doc}");
    assert!(String::from_utf8_lossy(&e["word/header1.xml"]).contains("Sam Example - 2 January 2027"));
    // untouched parts are byte for byte the same
    assert_eq!(e["word/styles.xml"], b"<w:styles/>");
    assert!(doc.contains(r#"<w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Experience</w:t>"#));
    // the original file is unchanged
    assert_eq!(std::fs::read(&orig_path).unwrap(), original);
}

#[test]
fn word_insert_after_a_heading_copies_the_body_style_not_the_heading() {
    let dir = tmp("docx-insert");
    let ops = vec![
        DocxOp::Insert { after: "experience".into(), text: "Example Labs, 2024 to now".into() },
        DocxOp::Insert { after: String::new(), text: "References on request".into() },
    ];
    let (out, report) = edit_docx(&sample_docx(), &ops).unwrap();
    assert_eq!(report.done.len(), 2, "{report:?}");
    let text = docx_text(&out, &dir);
    let lines: Vec<&str> = text.lines().collect();
    let h = lines.iter().position(|l| *l == "Experience").unwrap();
    assert_eq!(lines[h + 1], "Example Labs, 2024 to now", "{text}");
    assert_eq!(lines[h + 2], "Made-up Corp, 2020 to 2023", "{text}");
    assert_eq!(*lines.last().unwrap(), "References on request", "{text}");
    let doc = String::from_utf8_lossy(&entries(&out)["word/document.xml"]).into_owned();
    assert!(doc.contains(r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t xml:space="preserve">Example Labs, 2024 to now</w:t>"#), "{doc}");
    // before a heading, the new paragraph takes no heading style
    let (out2, _) =
        edit_docx(&sample_docx(), &[DocxOp::Insert { after: "Updated:".into(), text: "Plain line".into() }]).unwrap();
    let doc2 = String::from_utf8_lossy(&entries(&out2)["word/document.xml"]).into_owned();
    let plain = doc2.find(r#"<w:p><w:r><w:t xml:space="preserve">Plain line</w:t></w:r></w:p>"#).expect(&doc2);
    assert!(plain < doc2.find("Heading1").unwrap() && plain > doc2.find("later").unwrap(), "{doc2}");
    // a section break in the copied paragraph's properties is not copied
    let with_break = sample_docx_with(DOC_XML.replace(
        r#"<w:pStyle w:val="BodyText"/></w:pPr>"#,
        r#"<w:pStyle w:val="BodyText"/><w:sectPr><w:cols w:num="2"/></w:sectPr></w:pPr>"#,
    ));
    let (out3, _) =
        edit_docx(&with_break, &[DocxOp::Insert { after: "Experience".into(), text: "New job".into() }]).unwrap();
    let doc3 = String::from_utf8_lossy(&entries(&out3)["word/document.xml"]).into_owned();
    assert_eq!(doc3.matches("<w:cols w:num=\"2\"/>").count(), 1, "{doc3}");
    assert!(doc3.contains(r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t xml:space="preserve">New job</w:t>"#), "{doc3}");
    // the end paragraph goes before the section properties, which stay last
    let end_para = doc.find("References on request").unwrap();
    assert!(end_para < doc.find("<w:sectPr>").unwrap());
}

#[test]
fn word_delete_removes_one_paragraph_and_a_cell_keeps_an_empty_one() {
    let dir = tmp("docx-delete");
    let ops = vec![
        DocxOp::Delete { matching: "old hobby".into(), all: false },
        DocxOp::Delete { matching: "Cell only paragraph".into(), all: false },
    ];
    let (out, report) = edit_docx(&sample_docx(), &ops).unwrap();
    assert_eq!(report.done.len(), 2, "{report:?}");
    let text = docx_text(&out, &dir);
    assert!(!text.contains("Old hobby") && !text.contains("Cell only"), "{text}");
    assert!(text.contains("Made-up Corp"), "{text}");
    let doc = String::from_utf8_lossy(&entries(&out)["word/document.xml"]).into_owned();
    assert!(doc.contains("<w:tc><w:p></w:p></w:tc>"), "{doc}");
}

#[test]
fn word_edits_that_match_nothing_say_so_and_hand_back_no_file() {
    let err =
        edit_docx(&sample_docx(), &[DocxOp::Replace { find: "Nowhere Street".into(), with: "x".into() }]).unwrap_err();
    assert!(err.contains("nothing was changed") && err.contains("Nowhere Street"), "{err}");
    // "Example" is in two paragraphs: removing one needs more words, and nothing goes
    let err = edit_docx(&sample_docx(), &[DocxOp::Delete { matching: "20".into(), all: false }]).unwrap_err();
    assert!(err.contains("paragraphs contain"), "{err}");
    // a partial edit is written and names the miss
    let (_, report) = edit_docx(
        &sample_docx(),
        &[
            DocxOp::Replace { find: "Made-up Corp".into(), with: "Pretend Inc".into() },
            DocxOp::Replace { find: "Nowhere Street".into(), with: "x".into() },
        ],
    )
    .unwrap();
    assert_eq!(report.done.len(), 1);
    assert!(report.missed[0].contains("Nowhere Street"));
}

// ---------------------------------------------------------------- Excel

fn sample_xlsx() -> Vec<u8> {
    let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/calcChain.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml"/></Types>"#;
    let wb = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Budget" sheetId="1" r:id="rId1"/><sheet name="Notes" sheetId="2" r:id="rId2"/></sheets></workbook>"#;
    let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/><Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain" Target="calcChain.xml"/></Relationships>"#;
    let ss = r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Item</t></si><si><t>Cost</t></si><si><t>Rent</t></si><si><t>Food</t></si><si><t>Pretend note</t></si></sst>"#;
    let s1 = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:C3"/><sheetData><row r="1" spans="1:3"><c r="A1" s="1" t="s"><v>0</v></c><c r="B1" s="1" t="s"><v>1</v></c></row><row r="2" spans="1:3"><c r="A2" t="s"><v>2</v></c><c r="B2" s="2"><v>1000</v></c><c r="C2"><f>B2*12</f><v>12000</v></c></row><row r="3" spans="1:3"><c r="A3" t="s"><v>3</v></c><c r="B3" s="2"><v>250</v></c><c r="C3"><f>B3*12</f><v>3000</v></c></row></sheetData></worksheet>"#;
    let s2 = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>4</v></c></row></sheetData></worksheet>"#;
    build_zip(&[
        ("[Content_Types].xml", ct.as_bytes()),
        ("xl/workbook.xml", wb.as_bytes()),
        ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
        ("xl/sharedStrings.xml", ss.as_bytes()),
        ("xl/styles.xml", b"<styleSheet/>"),
        ("xl/calcChain.xml", b"<calcChain/>"),
        ("xl/worksheets/sheet1.xml", s1.as_bytes()),
        ("xl/worksheets/sheet2.xml", s2.as_bytes()),
    ])
}

fn xlsx_pages(bytes: &[u8], dir: &std::path::Path) -> Vec<String> {
    let p = dir.join("check.xlsx");
    std::fs::write(&p, bytes).unwrap();
    read_pages(&p).unwrap()
}

#[test]
fn excel_cell_change_rows_and_total_keep_other_sheets_styles_and_formulas() {
    let dir = tmp("xlsx");
    let original = sample_xlsx();
    let orig_path = dir.join("budget.xlsx");
    std::fs::write(&orig_path, &original).unwrap();
    let edit = SheetEdit {
        sheet: "budget".into(),
        set: vec![("B2".into(), "1200".into())],
        append: vec![vec!["Travel".into(), "80".into()], vec!["Phone".into(), "20".into()]],
        total: vec!["B".into()],
    };
    let (out, report) = edit_xlsx(&std::fs::read(&orig_path).unwrap(), &edit).unwrap();
    let said = report.done.join("\n");
    assert!(said.contains("B2: 1000 -> 1200"), "{said}");
    assert!(said.contains("added rows 4-5"), "{said}");
    assert!(said.contains("B6 = 1550 (SUM(B2:B5))"), "{said}");

    let pages = xlsx_pages(&out, &dir);
    assert_eq!(pages.len(), 2, "{pages:?}");
    let budget: Vec<&str> = pages[0].lines().collect();
    assert_eq!(budget[1], "Item\tCost", "{budget:?}");
    assert_eq!(budget[2], "Rent\t1200\t12000", "{budget:?}");
    assert_eq!(budget[3], "Food\t250\t3000", "{budget:?}");
    assert_eq!(budget[4], "Travel\t80", "{budget:?}");
    assert_eq!(budget[5], "Phone\t20", "{budget:?}");
    assert_eq!(budget[6], "Total\t1550", "{budget:?}");
    // the second sheet is kept as it was
    assert_eq!(pages[1], "# Notes\nPretend note");

    let e = entries(&out);
    let s1 = String::from_utf8_lossy(&e["xl/worksheets/sheet1.xml"]).into_owned();
    assert!(s1.contains(r#"<c r="B2" s="2"><v>1200</v></c>"#), "{s1}");
    assert!(s1.contains(r#"<c r="C2"><f>B2*12</f><v>12000</v></c>"#), "{s1}");
    // new rows copy the number style of the row above them
    assert!(s1.contains(r#"<c r="B4" s="2"><v>80</v></c>"#), "{s1}");
    assert!(s1.contains(r#"<c r="B6" s="2"><f>SUM(B2:B5)</f><v>1550</v></c>"#), "{s1}");
    assert!(!s1.contains("<dimension"));
    assert_eq!(e["xl/worksheets/sheet2.xml"], entries(&original)["xl/worksheets/sheet2.xml"]);
    assert_eq!(e["xl/styles.xml"], b"<styleSheet/>");
    // Excel recalculates on open and rebuilds the calculation chain
    assert!(String::from_utf8_lossy(&e["xl/workbook.xml"]).contains(r#"<calcPr fullCalcOnLoad="1"/>"#));
    assert!(!e.contains_key("xl/calcChain.xml"));
    assert!(!String::from_utf8_lossy(&e["xl/_rels/workbook.xml.rels"]).contains("calcChain"));
    assert!(!String::from_utf8_lossy(&e["[Content_Types].xml"]).contains("calcChain"));
    assert_eq!(std::fs::read(&orig_path).unwrap(), original);
}

#[test]
fn excel_keeps_a_copied_formula_and_says_when_rows_land_below_a_total() {
    let dir = tmp("xlsx-total");
    let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets><calcPr calcId="191029"/></workbook>"#;
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/sheet1.xml" Type="worksheet"/></Relationships>"#;
    let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="inlineStr"><is><t>Cost</t></is></c><c r="C1" t="inlineStr"><is><t>Year</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Rent</t></is></c><c r="B2"><v>5</v></c><c r="C2"><f t="shared" ref="C2:C3" si="0">B2*12</f><v>60</v></c></row><row r="3"><c r="A3" t="inlineStr"><is><t>Total</t></is></c><c r="B3"><v>5</v></c><c r="C3"><f t="shared" si="0"/><v>60</v></c></row></sheetData></worksheet>"#;
    let bytes = build_zip(&[
        ("xl/workbook.xml", wb.as_bytes()),
        ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ]);
    let (out, report) = edit_xlsx(
        &bytes,
        &SheetEdit {
            set: vec![("C2".into(), "99".into())],
            append: vec![vec!["Food".into(), "7".into()]],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(report.missed[0].contains("C2 holds a formula that other cells copy"), "{report:?}");
    let said = report.done.join("\n");
    assert!(said.contains("added row 4") && said.contains("ended with a Total row (row 3)"), "{said}");
    let e = entries(&out);
    let s1 = String::from_utf8_lossy(&e["xl/worksheets/sheet1.xml"]).into_owned();
    assert!(s1.contains(r#"<f t="shared" ref="C2:C3" si="0">B2*12</f>"#), "{s1}");
    // an existing calcPr gains the recalculation flag rather than a second calcPr
    let w = String::from_utf8_lossy(&e["xl/workbook.xml"]).into_owned();
    assert!(w.contains(r#"<calcPr fullCalcOnLoad="1" calcId="191029"/>"#) && w.matches("<calcPr").count() == 1, "{w}");
    let page = &xlsx_pages(&out, &dir)[0];
    assert!(page.ends_with("Food\t7"), "{page}");
}

#[test]
fn excel_edits_that_match_nothing_say_so() {
    let err = edit_xlsx(
        &sample_xlsx(),
        &SheetEdit { sheet: "Savings".into(), set: vec![("A1".into(), "x".into())], ..Default::default() },
    )
    .unwrap_err();
    assert!(err.contains("no sheet called \"Savings\"") && err.contains("Budget, Notes"), "{err}");
    let err =
        edit_xlsx(&sample_xlsx(), &SheetEdit { set: vec![("row four".into(), "x".into())], ..Default::default() })
            .unwrap_err();
    assert!(err.contains("nothing was changed"), "{err}");
}

// ---------------------------------------------------------------- PDF

fn sample_pdf(label: &str, pages: usize) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier"});
    let resources_id = doc.add_object(dictionary! {"Font" => dictionary! {"F1" => font_id}});
    let mut kids = Vec::new();
    for n in 1..=pages {
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 24.into()]),
                Operation::new("Td", vec![72.into(), 700.into()]),
                Operation::new("Tj", vec![Object::string_literal(format!("{label} page {n}"))]),
                Operation::new("ET", vec![]),
            ],
        };
        let cid = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        // resources and page size are inherited from the tree, as many real files do
        kids.push(Object::Reference(
            doc.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id, "Contents" => cid}),
        ));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => kids.clone(), "Count" => pages as i64,
            "Resources" => resources_id, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        }),
    );
    // the file opens at its last page, so that page is referred to from outside the page tree
    let last = kids.last().cloned().unwrap();
    let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id, "OpenAction" => vec![last, Object::Name(b"Fit".to_vec())]});
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// Whether every page has `key`, its own or from a parent in the tree.
fn every_page_has(bytes: &[u8], key: &[u8]) -> bool {
    let doc = Document::load_mem(bytes).unwrap();
    doc.get_pages().values().all(|&id| {
        let mut cur = Some(id);
        while let Some(c) = cur {
            let d = doc.get_dictionary(c).unwrap();
            if d.has(key) {
                return true;
            }
            cur = d.get(b"Parent").and_then(Object::as_reference).ok();
        }
        false
    })
}

fn pdf_pages(bytes: &[u8], dir: &std::path::Path, name: &str) -> Vec<String> {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    read_pages(&p).unwrap().into_iter().map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).collect()
}

#[test]
fn pdf_merge_split_delete_and_rotate_keep_pages_readable() {
    let dir = tmp("pdf");
    let a = sample_pdf("Alpha", 2);
    let b = sample_pdf("Beta", 3);

    let merged = pdfedit::merge(&[a.clone(), b.clone()]).unwrap();
    assert_eq!(pdfedit::page_count(&merged).unwrap(), 5);
    let text = pdf_pages(&merged, &dir, "merged.pdf");
    assert_eq!(text, vec!["Alpha page 1", "Alpha page 2", "Beta page 1", "Beta page 2", "Beta page 3"]);

    let part = pdfedit::keep_pages(&merged, &pdfedit::parse_pages("4-5", 5).unwrap()).unwrap();
    assert_eq!(pdf_pages(&part, &dir, "part.pdf"), vec!["Beta page 2", "Beta page 3"]);

    let fewer = pdfedit::delete_pages(&merged, &[2, 3]).unwrap();
    assert_eq!(pdf_pages(&fewer, &dir, "fewer.pdf"), vec!["Alpha page 1", "Beta page 2", "Beta page 3"]);
    // a deleted page's words do not stay in the file
    let raw = String::from_utf8_lossy(&fewer).into_owned();
    assert!(!raw.contains("Alpha page 2") && !raw.contains("Beta page 1"));

    // pages keep the fonts and page size they inherited from the tree they came from
    for out in [&merged, &part, &fewer] {
        assert!(every_page_has(out, b"Resources") && every_page_has(out, b"MediaBox"));
    }
    // a deleted page the file still pointed at (it opened there) is gone too
    let no_last = pdfedit::delete_pages(&b, &[3]).unwrap();
    assert_eq!(pdfedit::page_count(&no_last).unwrap(), 2);
    assert!(!String::from_utf8_lossy(&no_last).contains("Beta page 3"));
    let first_of_b = pdfedit::keep_pages(&b, &[1]).unwrap();
    for out in [&no_last, &first_of_b] {
        assert!(every_page_has(out, b"Resources") && every_page_has(out, b"MediaBox"));
    }

    let turned = pdfedit::rotate_pages(&merged, &[1, 3], 90).unwrap();
    assert_eq!(pdfedit::page_rotations(&turned).unwrap(), vec![90, 0, 90, 0, 0]);
    let again = pdfedit::rotate_pages(&turned, &[1], 270).unwrap();
    assert_eq!(pdfedit::page_rotations(&again).unwrap(), vec![0, 0, 90, 0, 0]);
    assert_eq!(pdf_pages(&turned, &dir, "turned.pdf").len(), 5);

    assert!(pdfedit::delete_pages(&a, &[1, 2]).unwrap_err().contains("every page"));
    assert!(pdfedit::rotate_pages(&a, &[3], 90).unwrap_err().contains("does not exist"));
    assert!(pdfedit::merge(&[a.clone()]).is_err());
    // the inputs were not touched
    assert_eq!(a, sample_pdf("Alpha", 2));
}

fn form_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let on = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
    let off = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
    let name = doc.add_object(dictionary! {"FT" => "Tx", "T" => Object::string_literal("full_name"), "TU" => Object::string_literal("Full name"), "Subtype" => "Widget", "Rect" => vec![0.into(), 0.into(), 100.into(), 20.into()]});
    let news = doc.add_object(dictionary! {"FT" => "Btn", "T" => Object::string_literal("newsletter"), "Subtype" => "Widget", "AP" => dictionary! {"N" => dictionary! {"Yes" => on, "Off" => off}}, "AS" => "Off"});
    let cert = doc.add_object(dictionary! {"FT" => "Btn", "T" => Object::string_literal("cb7"), "TU" => Object::string_literal("I certify the above is true"), "Subtype" => "Widget"});
    let sig = doc
        .add_object(dictionary! {"FT" => "Sig", "T" => Object::string_literal("applicant_sig"), "Subtype" => "Widget"});
    let page = doc.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()], "Annots" => vec![name.into(), news.into(), cert.into(), sig.into()]});
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1}),
    );
    let form = doc.add_object(dictionary! {"Fields" => vec![name.into(), news.into(), cert.into(), sig.into()]});
    let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id, "AcroForm" => form});
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn pdf_form_fills_ordinary_fields_and_leaves_signing_and_certifying_to_him() {
    let original = form_pdf();
    let fields = pdfedit::list_fields(&original).unwrap();
    let names: Vec<(&str, &str, bool)> =
        fields.iter().map(|f| (f.name.as_str(), f.kind.as_str(), f.his_to_do)).collect();
    assert_eq!(
        names,
        vec![
            ("full_name", "text", false),
            ("newsletter", "checkbox", false),
            ("cb7", "checkbox", true),
            ("applicant_sig", "signature", true)
        ]
    );
    let (out, outcome) = pdfedit::fill_fields(
        &original,
        &[
            ("Full name".into(), "Sam Ñame".into()),
            ("newsletter".into(), "yes".into()),
            ("cb7".into(), "yes".into()),
            ("applicant_sig".into(), "Sam".into()),
            ("favourite colour".into(), "blue".into()),
        ],
    )
    .unwrap();
    assert_eq!(outcome.filled, vec!["full_name: Sam Ñame".to_string(), "newsletter: Yes".to_string()]);
    assert_eq!(outcome.left.len(), 2, "{outcome:?}");
    assert!(outcome.left[0].starts_with("cb7") && outcome.left[0].contains("certifies"), "{outcome:?}");
    assert!(outcome.left[1].starts_with("applicant_sig") && outcome.left[1].contains("yours to sign"), "{outcome:?}");
    assert_eq!(outcome.unknown, vec!["favourite colour".to_string()]);
    let after = pdfedit::list_fields(&out).unwrap();
    assert_eq!(after[0].value, "Sam Ñame");
    assert_eq!(after[1].value, "Yes");
    assert_eq!(after[2].value, "");
    assert_eq!(after[3].value, "");
    let doc = Document::load_mem(&out).unwrap();
    let root = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let form = doc.get_dictionary(root).unwrap().get(b"AcroForm").unwrap().as_reference().unwrap();
    assert_eq!(doc.get_dictionary(form).unwrap().get(b"NeedAppearances").unwrap().as_bool().unwrap(), true);
    // nothing fillable asked for: an error, not an unchanged copy
    assert!(pdfedit::fill_fields(&original, &[("cb7".into(), "yes".into())])
        .unwrap_err()
        .contains("nothing was filled"));
    assert!(pdfedit::fill_fields(&sample_pdf("Plain", 1), &[("a".into(), "b".into())])
        .unwrap_err()
        .contains("no form fields"));
}

#[test]
fn edited_copies_sit_next_to_the_original() {
    let dir = tmp("names");
    assert_eq!(edited_path(&dir.join("budget.xlsx"), "edited"), dir.join("budget-edited.xlsx"));
}
