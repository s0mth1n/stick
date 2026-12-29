//! Files of the kinds people send, made by the programs that usually make
//! them, read the way a job sees them. A sandbox test found a ReportLab PDF
//! read as "scanned", a LibreOffice PDF read as font bytes, an OpenDocument
//! file and a zip passed on as raw bytes.

use std::path::Path;
use stick_media::docread::read_document;

fn read(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    read_document(&path, 0, 0).map(|r| r.text).unwrap_or_else(|e| format!("unreadable: {e:?}"))
}

#[test]
fn a_reportlab_pdf_is_read_on_every_page() {
    let text = read("reportlab-two-pages.pdf");
    assert!(text.contains("4,210,550") && text.contains("Zebra-Mango-77"), "{text}");
}

#[test]
fn an_office_export_pdf_is_read_as_words_not_font_bytes() {
    let text = read("office-export.pdf");
    assert!(text.contains("Kiwi-Lantern-31") && text.contains("Basil-Orbit-42"), "{text}");
    assert!(!text.contains("glyf") && !text.contains("hmtx"), "font bytes came through: {text}");
}

#[test]
fn an_opendocument_file_is_read_as_its_words() {
    let text = read("notes.odt");
    assert!(text.contains("Kiwi-Lantern-31") && !text.contains("mimetype"), "{text}");
}

#[test]
fn a_zip_is_listed_with_the_words_of_its_text_files() {
    let text = read("bundle.zip");
    assert!(text.contains("inner.txt") && text.contains("Maple-Ion-90") && !text.contains("PK"), "{text}");
}

#[test]
fn a_file_that_is_not_text_is_refused_not_passed_on_as_noise() {
    let dir = std::env::temp_dir().join(format!("stick-binary-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sound.wav");
    std::fs::write(&path, b"RIFF\x00\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00").unwrap();
    let out = read_document(&path, 0, 0);
    assert!(out.is_err(), "{:?}", out.map(|r| r.text));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Old Word (.doc) and RTF files, both saved by LibreOffice from the same
/// page, were refused; their words now come through, Hindi and table included.
#[test]
fn old_word_and_rtf_files_are_read_as_their_words() {
    for name in ["office-rent.doc", "office-rent.rtf"] {
        let text = read(name);
        for want in
            ["Rent agreement", "18,500 rupees a month", "नमस्ते", "“quotes” — dash", "Deposit", "37,000", "2 months"]
        {
            assert!(text.contains(want), "{name} lacks {want:?}:\n{text}");
        }
        assert!(!text.contains("Times New Roman") && !text.contains("\\fonttbl"), "{name} leaks formatting:\n{text}");
    }
}
