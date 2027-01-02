//! Writes one of each file Stick makes into the folder given, so they can be
//! opened by other programs and checked by eye: `cargo run -p stick-media
//! --example write_samples -- /tmp/out`.

use std::path::PathBuf;
use stick_media::{chart, docgen, photo_doc, photo_pdf, sheetwrite, slidewrite};

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("give a folder"));
    std::fs::create_dir_all(&dir).unwrap();
    let body = "Trip budget\n\nThe trip to Goa costs about 18,500 rupees.\n\n| Item | Cost |\n| --- | --- |\n| Train | 2,400 |\n| Hotel | 9,600 |\n| Food | 6,500 |\n\nनमस्ते, Hindi text and an em dash — and quotes “like these”.";
    std::fs::write(
        dir.join("report.pdf"),
        docgen::build_pdf("Goa trip budget", body, "report", &["https://example.com/fares".to_string()]),
    )
    .unwrap();
    photo_doc::build_docx("Goa trip budget", body, &dir.join("report.docx")).unwrap();
    photo_doc::build_pdf("Goa trip budget", body, &dir.join("typed.pdf")).unwrap();
    let rows = vec![
        vec!["Item".to_string(), "Cost".to_string(), "Note".to_string()],
        vec!["Train".to_string(), "2400".to_string(), "sleeper".to_string()],
        vec!["Hotel".to_string(), "9600".to_string(), "=HYPERLINK(\"http://evil.example\")".to_string()],
        vec!["Food".to_string(), "6,500".to_string(), "नमस्ते".to_string()],
        vec!["Total".to_string(), "18500".to_string(), "".to_string()],
    ];
    sheetwrite::write_xlsx(&dir.join("budget.xlsx"), "Budget", &rows).unwrap();
    let deck = "# Goa trip\n- Leave on 3 Jan\n- Back on 7 Jan\n\n# Budget\n- Train 2,400\n- Hotel 9,600\n- Food 6,500\n\n# नमस्ते\n- Hindi on a slide";
    std::fs::write(dir.join("deck.pptx"), slidewrite::pptx_from_text(deck).unwrap()).unwrap();
    // a spreadsheet with a native chart over its cells, and a slide with the chart picture
    let mut spend = chart::ChartSpec {
        title: "Spending by month".to_string(),
        labels: vec!["Oct".to_string(), "Nov".to_string(), "Dec".to_string()],
        series: vec![
            chart::Series { name: "food".to_string(), values: vec![4200.0, 3900.5, 5100.0] },
            chart::Series { name: "travel".to_string(), values: vec![1200.0, 0.5, 9600.0] },
        ],
        kind: chart::ChartKind::Bar,
    };
    sheetwrite::write_xlsx_with_chart(&dir.join("chart.xlsx"), "Spending", &spend).unwrap();
    spend.kind = chart::ChartKind::Line;
    sheetwrite::write_xlsx_with_chart(&dir.join("chart-line.xlsx"), "Spending", &spend).unwrap();
    spend.kind = chart::ChartKind::Pie;
    sheetwrite::write_xlsx_with_chart(&dir.join("chart-pie.xlsx"), "Spending", &spend).unwrap();
    let chart_png = chart::render_png(&spend, chart::DEFAULT_W, chart::DEFAULT_H).unwrap();
    std::fs::write(dir.join("chart.png"), &chart_png).unwrap();
    let chart_deck = slidewrite::pptx_with_pictures(
        &[slidewrite::Slide { title: "Spending".to_string(), bullets: Vec::new() }],
        &[slidewrite::SlidePicture { slide: 0, png: chart_png, width: chart::DEFAULT_W, height: chart::DEFAULT_H }],
    )
    .unwrap();
    std::fs::write(dir.join("chart-deck.pptx"), chart_deck).unwrap();
    let mut img = image::RgbImage::new(400, 300);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgb([(x % 255) as u8, (y % 255) as u8, 200]);
    }
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    let mut jpg = Vec::new();
    image::load_from_memory(&png)
        .unwrap()
        .write_to(&mut std::io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg)
        .unwrap();
    photo_pdf::build(&[(jpg.clone(), "page one".to_string()), (jpg, "page two".to_string())], &dir.join("photos.pdf"))
        .unwrap();
    match photo_pdf::build(&[(png, "a screenshot".to_string())], &dir.join("png-photo.pdf")) {
        Ok(_) => println!("a PNG went into a PDF"),
        Err(e) => println!("a PNG did not go into a PDF: {e}"),
    }
    println!("wrote samples to {}", dir.display());
}
