//! Prints what Stick reads from each file given, the way a job sees it:
//! `cargo run -p stick-media --example read_samples -- a.pdf b.docx`.

fn main() {
    for arg in std::env::args().skip(1) {
        let path = std::path::Path::new(&arg);
        match stick_media::docread::read_document(path, 0, 400) {
            Ok(r) => println!("== {arg} ({} pages): {}", r.meta.pages, r.text.replace('\n', " / ")),
            Err(e) => println!("== {arg}: unreadable: {e:?}"),
        }
    }
}
