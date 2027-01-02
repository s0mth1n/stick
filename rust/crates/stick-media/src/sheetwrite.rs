//! Minimal pure safe Rust `.xlsx` OOXML writer mirroring `backend/stick/sheetwrite.py`.
//! Writes inline strings and numeric cells, atomic `.tmp` + rename, and round-trips
//! cleanly through `docread::read_document`.

use crate::chart::{fmt_num, ChartKind, ChartSpec};
use crate::zip_pure::{build_zip, write_bytes_atomic, xml_escape};
use std::path::Path;

pub const MAX_ROWS: usize = 20_000;
pub const MAX_COLS: usize = 200;

/// 0-indexed column name (`0 -> "A"`, `25 -> "Z"`, `26 -> "AA"`).
pub fn column_name(mut index: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push((b'A' + (index % 26) as u8) as char);
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

pub fn build_xlsx(sheet_name: &str, rows: &[Vec<String>]) -> Result<Vec<u8>, String> {
    build_inner(sheet_name, rows, None)
}

/// A native chart drawn by the spreadsheet app from the sheet's own cells:
/// the first row holds the series names, column A the labels, and each
/// further column one series, so editing a cell moves the chart.
#[derive(Debug, Clone, PartialEq)]
pub struct SheetChart {
    pub kind: ChartKind,
    pub title: String,
}

/// A sheet with the labels and series of `spec` and a native chart that
/// refers to that range.
pub fn build_xlsx_with_chart(sheet_name: &str, spec: &ChartSpec) -> Result<Vec<u8>, String> {
    spec.check()?;
    let mut rows = vec![std::iter::once(String::new()).chain(spec.series.iter().map(|s| s.name.clone())).collect()];
    for (i, l) in spec.labels.iter().enumerate() {
        let mut row = vec![l.clone()];
        row.extend(spec.series.iter().map(|s| fmt_num(s.values[i])));
        rows.push(row);
    }
    build_inner(sheet_name, &rows, Some(&SheetChart { kind: spec.kind, title: spec.title.clone() }))
}

pub fn write_xlsx_with_chart(path: &Path, sheet_name: &str, spec: &ChartSpec) -> Result<usize, String> {
    let bytes = build_xlsx_with_chart(sheet_name, spec)?;
    let n = bytes.len();
    write_bytes_atomic(path, &bytes)?;
    Ok(n)
}

fn build_inner(sheet_name: &str, rows: &[Vec<String>], chart: Option<&SheetChart>) -> Result<Vec<u8>, String> {
    if rows.len() > MAX_ROWS {
        return Err(format!("too many rows (max {MAX_ROWS})"));
    }
    for r in rows {
        if r.len() > MAX_COLS {
            return Err(format!("too many columns (max {MAX_COLS})"));
        }
    }
    let clean_name: String =
        sheet_name.chars().filter(|c| !matches!(c, '\\' | '/' | '?' | '*' | '[' | ']' | ':')).take(31).collect();
    let sname = if clean_name.trim().is_empty() { "Sheet1" } else { clean_name.trim() };

    let mut sheet_rows = String::new();
    for (r_idx, row) in rows.iter().enumerate() {
        let rnum = r_idx + 1;
        sheet_rows.push_str(&format!("<row r=\"{rnum}\">"));
        for (c_idx, val) in row.iter().enumerate() {
            let cell_ref = format!("{}{}", column_name(c_idx), rnum);
            // a chart's figures are numbers even when they start with "0."
            let figure = chart.is_some() && r_idx > 0 && c_idx > 0;
            if let (true, Ok(num)) = (figure, val.trim().parse::<f64>()) {
                if num.is_finite() {
                    sheet_rows.push_str(&format!("<c r=\"{cell_ref}\"><v>{}</v></c>", val.trim()));
                    continue;
                }
            }
            if let Ok(num) = val.trim().parse::<f64>() {
                if !val.trim().is_empty() && num.is_finite() && !val.trim().starts_with('0') || val.trim() == "0" {
                    sheet_rows.push_str(&format!("<c r=\"{cell_ref}\"><v>{}</v></c>", val.trim()));
                    continue;
                }
            }
            sheet_rows.push_str(&format!(
                "<c r=\"{cell_ref}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                xml_escape(val)
            ));
        }
        sheet_rows.push_str("</row>");
    }

    let chart_types = if chart.is_some() {
        r#"
  <Override PartName="/xl/drawings/drawing1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawing+xml"/>
  <Override PartName="/xl/charts/chart1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.chart+xml"/>"#
    } else {
        ""
    };
    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>{chart_types}
</Types>"#
    );

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

    let workbook = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="{}" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
        xml_escape(sname)
    );

    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;

    let drawing_ref = if chart.is_some() { r#"<drawing r:id="rId1"/>"# } else { "" };
    let sheet_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheetData>{sheet_rows}</sheetData>{drawing_ref}
</worksheet>"#
    );

    let mut parts: Vec<(String, Vec<u8>)> = vec![
        ("[Content_Types].xml".into(), content_types.into_bytes()),
        ("_rels/.rels".into(), root_rels.as_bytes().to_vec()),
        ("xl/workbook.xml".into(), workbook.into_bytes()),
        ("xl/_rels/workbook.xml.rels".into(), wb_rels.as_bytes().to_vec()),
        ("xl/worksheets/sheet1.xml".into(), sheet_xml.into_bytes()),
    ];
    if let Some(ch) = chart {
        let cols = rows.first().map_or(0, Vec::len);
        parts.push(("xl/worksheets/_rels/sheet1.xml.rels".into(), SHEET_RELS.as_bytes().to_vec()));
        parts.push(("xl/drawings/drawing1.xml".into(), drawing_xml(cols).into_bytes()));
        parts.push(("xl/drawings/_rels/drawing1.xml.rels".into(), DRAWING_RELS.as_bytes().to_vec()));
        parts.push(("xl/charts/chart1.xml".into(), chart_xml(sname, rows, ch).into_bytes()));
    }
    let refs: Vec<(&str, &[u8])> = parts.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    Ok(build_zip(&refs))
}

const SHEET_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#;

const DRAWING_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="../charts/chart1.xml"/></Relationships>"#;

/// The chart sits to the right of the data, about 8 columns by 17 rows.
fn drawing_xml(data_cols: usize) -> String {
    let from = data_cols + 1;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><xdr:twoCellAnchor><xdr:from><xdr:col>{from}</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>1</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from><xdr:to><xdr:col>{}</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>18</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to><xdr:graphicFrame macro=""><xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Chart 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr><xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="rId1"/></a:graphicData></a:graphic></xdr:graphicFrame><xdr:clientData/></xdr:twoCellAnchor></xdr:wsDr>"#,
        from + 8
    )
}

/// `'My sheet'!$B$2:$B$4`
fn range_ref(sheet: &str, col: usize, r0: usize, r1: usize) -> String {
    let c = column_name(col);
    let quoted = sheet.replace('\'', "''");
    if r0 == r1 {
        format!("'{quoted}'!${c}${r0}")
    } else {
        format!("'{quoted}'!${c}${r0}:${c}${r1}")
    }
}

fn str_cache(items: &[&str]) -> String {
    let mut out = format!("<c:strCache><c:ptCount val=\"{}\"/>", items.len());
    for (i, s) in items.iter().enumerate() {
        out.push_str(&format!("<c:pt idx=\"{i}\"><c:v>{}</c:v></c:pt>", xml_escape(s)));
    }
    out.push_str("</c:strCache>");
    out
}

fn chart_xml(sheet: &str, rows: &[Vec<String>], ch: &SheetChart) -> String {
    let last = rows.len();
    let labels: Vec<&str> = rows.iter().skip(1).map(|r| r.first().map_or("", String::as_str)).collect();
    let cols = rows.first().map_or(1, Vec::len).max(2);
    let series_cols: Vec<usize> = if ch.kind == ChartKind::Pie { vec![1] } else { (1..cols).collect() };
    let mut sers = String::new();
    for (i, &col) in series_cols.iter().enumerate() {
        let name = rows.first().and_then(|r| r.get(col)).map_or("", String::as_str);
        let mut nums = format!("<c:numCache><c:formatCode>General</c:formatCode><c:ptCount val=\"{}\"/>", labels.len());
        for (j, r) in rows.iter().skip(1).enumerate() {
            let v = r.get(col).map_or("0", String::as_str);
            nums.push_str(&format!("<c:pt idx=\"{j}\"><c:v>{}</c:v></c:pt>", xml_escape(v)));
        }
        nums.push_str("</c:numCache>");
        let marker = if ch.kind == ChartKind::Line { "<c:marker><c:symbol val=\"circle\"/></c:marker>" } else { "" };
        let smooth = if ch.kind == ChartKind::Line { "<c:smooth val=\"0\"/>" } else { "" };
        sers.push_str(&format!(
            "<c:ser><c:idx val=\"{i}\"/><c:order val=\"{i}\"/><c:tx><c:strRef><c:f>{}</c:f>{}</c:strRef></c:tx>{marker}<c:cat><c:strRef><c:f>{}</c:f>{}</c:strRef></c:cat><c:val><c:numRef><c:f>{}</c:f>{nums}</c:numRef></c:val>{smooth}</c:ser>",
            range_ref(sheet, col, 1, 1),
            str_cache(&[name]),
            range_ref(sheet, 0, 2, last),
            str_cache(&labels),
            range_ref(sheet, col, 2, last),
        ));
    }
    let axes = r#"<c:axId val="50010"/><c:axId val="50020"/>"#;
    let plot = match ch.kind {
        ChartKind::Bar => format!(
            r#"<c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>{sers}<c:gapWidth val="80"/>{axes}</c:barChart>"#
        ),
        ChartKind::Line => format!(
            r#"<c:lineChart><c:grouping val="standard"/><c:varyColors val="0"/>{sers}<c:marker val="1"/>{axes}</c:lineChart>"#
        ),
        ChartKind::Pie => {
            format!(r#"<c:pieChart><c:varyColors val="1"/>{sers}<c:firstSliceAng val="0"/></c:pieChart>"#)
        }
    };
    let axis_parts = if ch.kind == ChartKind::Pie {
        String::new()
    } else {
        r#"<c:catAx><c:axId val="50010"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/><c:numFmt formatCode="General" sourceLinked="1"/><c:tickLblPos val="nextTo"/><c:crossAx val="50020"/><c:crosses val="autoZero"/><c:auto val="1"/><c:lblAlgn val="ctr"/><c:lblOffset val="100"/></c:catAx><c:valAx><c:axId val="50020"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="l"/><c:majorGridlines/><c:numFmt formatCode="General" sourceLinked="1"/><c:tickLblPos val="nextTo"/><c:crossAx val="50010"/><c:crosses val="autoZero"/><c:crossBetween val="between"/></c:valAx>"#.to_string()
    };
    let title = if ch.title.trim().is_empty() {
        r#"<c:autoTitleDeleted val="1"/>"#.to_string()
    } else {
        format!(
            r#"<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title><c:autoTitleDeleted val="0"/>"#,
            xml_escape(ch.title.trim())
        )
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><c:roundedCorners val="0"/><c:chart>{title}<c:plotArea><c:layout/>{plot}{axis_parts}</c:plotArea><c:legend><c:legendPos val="b"/><c:overlay val="0"/></c:legend><c:plotVisOnly val="1"/></c:chart></c:chartSpace>"#
    )
}

pub fn write_xlsx(path: &Path, sheet_name: &str, rows: &[Vec<String>]) -> Result<usize, String> {
    let bytes = build_xlsx(sheet_name, rows)?;
    let n = bytes.len();
    write_bytes_atomic(path, &bytes)?;
    Ok(n)
}

#[cfg(test)]
mod chart_tests {
    use super::*;
    use crate::chart::Series;
    use crate::zip_pure::read_zip_entries;

    fn runs() -> ChartSpec {
        ChartSpec {
            title: "Runs by week".into(),
            labels: vec!["W1".into(), "W2".into(), "W3".into()],
            series: vec![
                Series { name: "km".into(), values: vec![12.0, 0.5, 20.0] },
                Series { name: "runs".into(), values: vec![3.0, 1.0, 4.0] },
            ],
            kind: ChartKind::Bar,
        }
    }

    /// "chart my runs" in a spreadsheet: a real chart part that points at the
    /// sheet's own cells, so the file opens with the chart drawn from them.
    #[test]
    fn a_sheet_carries_a_native_chart_over_its_own_range() {
        let bytes = build_xlsx_with_chart("Runs", &runs()).unwrap();
        let parts = read_zip_entries(&bytes, 100, 10 << 20).unwrap();
        for name in [
            "xl/charts/chart1.xml",
            "xl/drawings/drawing1.xml",
            "xl/drawings/_rels/drawing1.xml.rels",
            "xl/worksheets/_rels/sheet1.xml.rels",
        ] {
            assert!(parts.contains_key(name), "missing {name}: {:?}", parts.keys().collect::<Vec<_>>());
        }
        let text = |n: &str| String::from_utf8(parts[n].clone()).unwrap();
        let chart = text("xl/charts/chart1.xml");
        assert!(chart.contains("<c:barChart>"), "{chart}");
        assert!(chart.contains("<c:f>'Runs'!$A$2:$A$4</c:f>"), "labels range: {chart}");
        assert!(chart.contains("<c:f>'Runs'!$B$2:$B$4</c:f>") && chart.contains("<c:f>'Runs'!$C$2:$C$4</c:f>"));
        assert!(chart.contains("<c:f>'Runs'!$B$1</c:f>"), "series name cell");
        assert!(chart.contains("Runs by week"));
        assert!(text("xl/worksheets/sheet1.xml").contains(r#"<drawing r:id="rId1"/>"#));
        assert!(text("[Content_Types].xml").contains("/xl/charts/chart1.xml"));
        // the figures are number cells, "0.5" included
        assert!(text("xl/worksheets/sheet1.xml").contains(r#"<c r="B3"><v>0.5</v></c>"#));
        // a plain sheet has none of it
        let plain = read_zip_entries(&build_xlsx("x", &[vec!["a".into()]]).unwrap(), 100, 1 << 20).unwrap();
        assert!(!plain.contains_key("xl/charts/chart1.xml"));
        // pie and line name their own chart kind
        let mut pie = runs();
        pie.kind = ChartKind::Pie;
        let p = read_zip_entries(&build_xlsx_with_chart("Runs", &pie).unwrap(), 100, 1 << 20).unwrap();
        let pc = String::from_utf8(p["xl/charts/chart1.xml"].clone()).unwrap();
        assert!(pc.contains("<c:pieChart>") && !pc.contains("$C$2"), "a pie shows one series");
        let mut line = runs();
        line.kind = ChartKind::Line;
        let l = read_zip_entries(&build_xlsx_with_chart("Runs", &line).unwrap(), 100, 1 << 20).unwrap();
        assert!(String::from_utf8(l["xl/charts/chart1.xml"].clone()).unwrap().contains("<c:lineChart>"));
    }

    #[test]
    fn the_sheet_with_a_chart_reads_back_and_converts() {
        let dir = std::env::temp_dir().join(format!("stick-chart-xlsx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("runs.xlsx");
        write_xlsx_with_chart(&path, "Runs", &runs()).unwrap();
        let read = crate::docread::read_document(&path, 0, 10_000).unwrap();
        let all = read.text.clone();
        assert!(all.contains("W2") && all.contains("20"), "{all}");
        // An office suite, when this machine has one, opens it and prints it.
        let soffice = std::process::Command::new("soffice")
            .args(["--headless", "--convert-to", "pdf", "--outdir"])
            .arg(&dir)
            .arg(&path)
            .env("HOME", &dir)
            .output();
        match soffice {
            Ok(out) if out.status.success() && dir.join("runs.pdf").is_file() => {
                let pdf = std::fs::read(dir.join("runs.pdf")).unwrap();
                assert!(pdf.starts_with(b"%PDF"), "a pdf came out");
                // and it took the chart as a chart over the sheet's cells
                let ods = std::process::Command::new("soffice")
                    .args(["--headless", "--convert-to", "ods", "--outdir"])
                    .arg(&dir)
                    .arg(&path)
                    .env("HOME", &dir)
                    .output()
                    .unwrap();
                assert!(ods.status.success());
                let parts = read_zip_entries(&std::fs::read(dir.join("runs.ods")).unwrap(), 500, 50 << 20).unwrap();
                let objects: String = parts
                    .iter()
                    .filter(|(k, _)| k.ends_with("content.xml"))
                    .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
                    .collect();
                assert!(objects.contains(r#"chart:class="chart:bar""#), "no chart in the converted file");
                assert!(objects.contains("Runs.A2:Runs.A4"), "the chart reads the sheet's labels");
            }
            Ok(out) => eprintln!(
                "skipped: soffice could not convert here: {}",
                String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("")
            ),
            Err(e) => eprintln!("skipped: no soffice on this machine ({e})"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
