//! Minimal pure safe Rust `.pptx` OOXML writer mirroring `backend/stick/slidewrite.py`.
//! Round-trips cleanly through `docread::read_document`.

use crate::zip_pure::{build_zip, write_bytes_atomic, xml_escape};
use std::path::Path;

pub const MAX_SLIDES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slide {
    pub title: String,
    pub bullets: Vec<String>,
}

pub fn slides_from_text(text: &str) -> Vec<Slide> {
    let mut slides: Vec<Slide> = Vec::new();
    for raw in text.lines() {
        let ln = raw.trim();
        if ln.is_empty() || ln == "---" {
            continue;
        }
        if let Some(h) = ln.strip_prefix("## ").or_else(|| ln.strip_prefix("# ")) {
            slides.push(Slide { title: h.trim().to_string(), bullets: Vec::new() });
        } else {
            let item = ln.strip_prefix("- ").or_else(|| ln.strip_prefix("* ")).unwrap_or(ln).trim().to_string();
            if slides.is_empty() {
                slides.push(Slide { title: item, bullets: Vec::new() });
            } else {
                slides.last_mut().unwrap().bullets.push(item);
            }
        }
    }
    normalize_slides(slides)
}

pub fn normalize_slides(slides: Vec<Slide>) -> Vec<Slide> {
    let mut out = Vec::new();
    for s in slides.into_iter().take(MAX_SLIDES) {
        let title = s.title.trim().to_string();
        let bullets: Vec<String> =
            s.bullets.into_iter().map(|b| b.trim().to_string()).filter(|b| !b.is_empty()).collect();
        if !title.is_empty() || !bullets.is_empty() {
            out.push(Slide { title, bullets });
        }
    }
    out
}

pub fn pptx_from_text(text: &str) -> Result<Vec<u8>, String> {
    let slides = slides_from_text(text);
    pptx_from_slides(&slides)
}

// A deck needs a slide master, a layout and a theme, and each text box a
// place and a size: without them a sandbox render stacked every letter in a
// column at the slide's edge, and PowerPoint reads such a file as broken.
const LAYOUT_REL: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#;
const MASTER: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:bg><p:bgRef idx="1001"><a:schemeClr val="bg1"/></p:bgRef></p:bg><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/><p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst></p:sldMaster>"#;
const MASTER_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/></Relationships>"#;
const LAYOUT: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank" preserve="1"><p:cSld name="Blank"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#;
const LAYOUT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/></Relationships>"#;
const THEME: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Stick"><a:themeElements><a:clrScheme name="Stick"><a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1><a:dk2><a:srgbClr val="1F2937"/></a:dk2><a:lt2><a:srgbClr val="F3F4F6"/></a:lt2><a:accent1><a:srgbClr val="2F7D32"/></a:accent1><a:accent2><a:srgbClr val="1565C0"/></a:accent2><a:accent3><a:srgbClr val="EF6C00"/></a:accent3><a:accent4><a:srgbClr val="6A1B9A"/></a:accent4><a:accent5><a:srgbClr val="00838F"/></a:accent5><a:accent6><a:srgbClr val="C62828"/></a:accent6><a:hlink><a:srgbClr val="1565C0"/></a:hlink><a:folHlink><a:srgbClr val="6A1B9A"/></a:folHlink></a:clrScheme><a:fontScheme name="Stick"><a:majorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont><a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont></a:fontScheme><a:fmtScheme name="Stick"><a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst><a:lnStyleLst><a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="25400"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="38100"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst><a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst><a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>"#;

pub fn pptx_from_slides(slides: &[Slide]) -> Result<Vec<u8>, String> {
    build_deck(slides, &[])
}

/// A picture placed on a slide: PNG bytes and its pixel size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlidePicture {
    pub slide: usize,
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// A deck whose slides may carry a PNG (a chart) under their title.
pub fn pptx_with_pictures(slides: &[Slide], pictures: &[SlidePicture]) -> Result<Vec<u8>, String> {
    build_deck(slides, pictures)
}

/// Where a picture goes: under the title, as large as fits, centred.
fn picture_box(width: u32, height: u32) -> (u64, u64, u64, u64) {
    let (max_w, max_h) = (8_229_600f64, 4_800_600f64);
    let (w, h) = (width.max(1) as f64, height.max(1) as f64);
    let k = (max_w / w).min(max_h / h);
    let (cx, cy) = ((w * k) as u64, (h * k) as u64);
    (457_200 + (max_w as u64 - cx) / 2, 1_600_200, cx, cy)
}

fn build_deck(slides: &[Slide], pictures: &[SlidePicture]) -> Result<Vec<u8>, String> {
    let norm = normalize_slides(slides.to_vec());
    if norm.is_empty() {
        return Err("no slides to write".to_string());
    }
    if norm.len() > MAX_SLIDES {
        return Err(format!("too many slides (max {MAX_SLIDES})"));
    }

    let mut ct_overrides = vec![
        r#"<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>"#.to_string(),
        r#"<Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/>"#.to_string(),
        r#"<Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>"#.to_string(),
        r#"<Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>"#.to_string(),
    ];
    let mut sld_id_lst = String::new();
    let mut pres_rels = Vec::new();
    let mut owned_files: Vec<(String, Vec<u8>)> = Vec::new();

    for (i, slide) in norm.iter().enumerate() {
        let num = i + 1;
        let rid = format!("rId{num}");
        ct_overrides.push(format!(
            r#"<Override PartName="/ppt/slides/slide{num}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>"#
        ));
        sld_id_lst.push_str(&format!(r#"<p:sldId id="{}" r:id="{rid}"/>"#, 255 + num));
        pres_rels.push(format!(
            r#"<Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide{num}.xml"/>"#
        ));
        let title = if slide.title.is_empty() {
            String::new()
        } else {
            format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="304800"/><a:ext cx="8229600" cy="1143000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr wrap="square" anchor="b"><a:normAutofit/></a:bodyPr><a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="3200" b="1"/><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp>"#,
                xml_escape(&slide.title)
            )
        };
        let mut bullets = String::new();
        for b in &slide.bullets {
            bullets.push_str(&format!(
                r#"<a:p><a:pPr marL="342900" indent="-342900"><a:buFont typeface="Arial"/><a:buChar char="&#8226;"/></a:pPr><a:r><a:rPr lang="en-US" sz="2000"/><a:t>{}</a:t></a:r></a:p>"#,
                xml_escape(b)
            ));
        }
        let body = if bullets.is_empty() {
            String::new()
        } else {
            format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="3" name="Body"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="1600200"/><a:ext cx="8229600" cy="4800600"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr wrap="square"><a:normAutofit/></a:bodyPr><a:lstStyle/>{bullets}</p:txBody></p:sp>"#
            )
        };
        let mut pic = String::new();
        let mut rels = LAYOUT_REL.to_string();
        if let Some(p) = pictures.iter().find(|p| p.slide == i) {
            let (x, y, cx, cy) = picture_box(p.width, p.height);
            pic = format!(
                r#"<p:pic><p:nvPicPr><p:cNvPr id="4" name="Chart {num}"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rIdPic"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#
            );
            rels = rels.replace(
                "</Relationships>",
                &format!(
                    r#"<Relationship Id="rIdPic" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/chart{num}.png"/></Relationships>"#
                ),
            );
            owned_files.push((format!("ppt/media/chart{num}.png"), p.png.clone()));
        }
        let sxml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{title}{body}{pic}</p:spTree></p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#
        );
        owned_files.push((format!("ppt/slides/_rels/slide{num}.xml.rels"), rels.into_bytes()));
        owned_files.push((format!("ppt/slides/slide{num}.xml"), sxml.into_bytes()));
    }

    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>{}
  {}
</Types>"#,
        if pictures.is_empty() { "" } else { "\n  <Default Extension=\"png\" ContentType=\"image/png\"/>" },
        ct_overrides.join("\n  ")
    );
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#;
    let pres_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rIdMaster"/></p:sldMasterIdLst>
  <p:sldIdLst>{sld_id_lst}</p:sldIdLst>
  <p:sldSz cx="9144000" cy="6858000"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>"#
    );
    pres_rels.push(r#"<Relationship Id="rIdMaster" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>"#.to_string());
    pres_rels.push(r#"<Relationship Id="rIdTheme" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>"#.to_string());
    let pres_rels_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  {}
</Relationships>"#,
        pres_rels.join("\n  ")
    );

    owned_files.push(("[Content_Types].xml".to_string(), content_types.into_bytes()));
    owned_files.push(("_rels/.rels".to_string(), root_rels.as_bytes().to_vec()));
    owned_files.push(("ppt/presentation.xml".to_string(), pres_xml.into_bytes()));
    owned_files.push(("ppt/_rels/presentation.xml.rels".to_string(), pres_rels_xml.into_bytes()));
    owned_files.push(("ppt/slideMasters/slideMaster1.xml".to_string(), MASTER.as_bytes().to_vec()));
    owned_files.push(("ppt/slideMasters/_rels/slideMaster1.xml.rels".to_string(), MASTER_RELS.as_bytes().to_vec()));
    owned_files.push(("ppt/slideLayouts/slideLayout1.xml".to_string(), LAYOUT.as_bytes().to_vec()));
    owned_files.push(("ppt/slideLayouts/_rels/slideLayout1.xml.rels".to_string(), LAYOUT_RELS.as_bytes().to_vec()));
    owned_files.push(("ppt/theme/theme1.xml".to_string(), THEME.as_bytes().to_vec()));

    let refs: Vec<(&str, &[u8])> = owned_files.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    Ok(build_zip(&refs))
}

pub fn write_pptx(path: &Path, slides: &[Slide]) -> Result<usize, String> {
    let bytes = pptx_from_slides(slides)?;
    let n = bytes.len();
    write_bytes_atomic(path, &bytes)?;
    Ok(n)
}

#[cfg(test)]
mod package_tests {
    use super::*;

    /// A sandbox render of a deck stacked every letter in a column at the
    /// slide's edge: the text boxes had no place or size, and the package had
    /// no master, layout or theme, which PowerPoint reads as a broken file.
    #[test]
    fn a_deck_has_its_master_layout_theme_and_placed_text_boxes() {
        let bytes = pptx_from_text("# Goa trip\n- Leave on 3 Jan\n- Back on 7 Jan").unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        for part in [
            "ppt/slideMasters/slideMaster1.xml",
            "ppt/slideLayouts/slideLayout1.xml",
            "ppt/theme/theme1.xml",
            "ppt/slides/_rels/slide1.xml.rels",
            "sldMasterIdLst",
            "<a:xfrm><a:off",
            "<p:nvSpPr>",
            "<p:nvGrpSpPr>",
        ] {
            assert!(text.contains(part), "missing {part}");
        }
    }
}

#[cfg(test)]
mod picture_tests {
    use super::*;

    /// "put a chart in the slides": the PNG is in the deck, tied to its slide.
    #[test]
    fn a_slide_carries_a_chart_picture_under_its_title() {
        let png = vec![0x89, b'P', b'N', b'G', 1, 2, 3];
        let slides = vec![
            Slide { title: "Runs".into(), bullets: vec![] },
            Slide { title: "Notes".into(), bullets: vec!["fine".into()] },
        ];
        let bytes =
            pptx_with_pictures(&slides, &[SlidePicture { slide: 0, png: png.clone(), width: 800, height: 500 }])
                .unwrap();
        let parts = crate::zip_pure::read_zip_entries(&bytes, 100, 1 << 20).unwrap();
        assert_eq!(parts["ppt/media/chart1.png"], png);
        let rels = String::from_utf8(parts["ppt/slides/_rels/slide1.xml.rels"].clone()).unwrap();
        assert!(rels.contains("../media/chart1.png") && rels.contains("slideLayout1.xml"), "{rels}");
        let s1 = String::from_utf8(parts["ppt/slides/slide1.xml"].clone()).unwrap();
        assert!(s1.contains(r#"<a:blip r:embed="rIdPic"/>"#), "{s1}");
        assert!(!String::from_utf8(parts["ppt/slides/slide2.xml"].clone()).unwrap().contains("<p:pic>"));
        let types = String::from_utf8(parts["[Content_Types].xml"].clone()).unwrap();
        assert!(types.contains(r#"Extension="png""#));
        assert!(!String::from_utf8_lossy(&pptx_from_slides(&slides).unwrap()).contains(r#"Extension="png""#));
    }
}
