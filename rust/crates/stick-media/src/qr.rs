//! QR codes and barcodes in a photo he sends, read with zbarimg (zbar-tools)
//! when it is on this machine. What a code says is shown as data: a link is
//! named, never opened; a UPI code says who it pays and how much, and that
//! nothing is paid; a Wi-Fi code names its network and keeps its password out
//! of the chat unless he asks for it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What to tell him when there is no decoder.
pub const INSTALL_LINE: &str = "Reading QR codes and barcodes needs zbarimg on the computer I run on, and it isn't installed. Install it with: sudo apt install zbar-tools (Fedora: sudo dnf install zbar; macOS: brew install zbar), then send the photo again.";

/// zbarimg on this machine, if there is one. `STICK_ZBARIMG_BIN` names it when
/// it is not on the PATH.
pub fn zbarimg(env: &HashMap<String, String>) -> Option<PathBuf> {
    match env.get("STICK_ZBARIMG_BIN").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(named) => crate::asr::on_path(named, env),
        None => crate::asr::on_path("zbarimg", env),
    }
}

/// One code found in a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    /// zbar's name for it: "QR-Code", "EAN-13", "CODE-128" and so on.
    pub kind: String,
    pub data: String,
}

/// True when his words are about a code in the picture.
pub fn asks_about_code(caption: &str) -> bool {
    let low = caption.to_lowercase();
    ["qr", "barcode", "bar code", "scan this", "scan it", "upi code", "wifi code", "wi-fi code"]
        .iter()
        .any(|w| low.contains(w))
}

/// True when he asks to see a Wi-Fi password.
pub fn asks_for_password(caption: &str) -> bool {
    let low = caption.to_lowercase();
    low.contains("password") || low.contains("passcode") || low.contains(" pass ") || low.contains("wifi key")
}

const KINDS: &[&str] = &[
    "QR-Code",
    "SQ-Code",
    "EAN-13",
    "EAN-8",
    "EAN-5",
    "EAN-2",
    "UPC-A",
    "UPC-E",
    "ISBN-10",
    "ISBN-13",
    "CODE-128",
    "CODE-93",
    "CODE-39",
    "I2/5",
    "DataBar",
    "DataBar-Exp",
    "Codabar",
    "PDF417",
];

/// zbarimg's plain output: one "KIND:data" per code; a code whose data runs
/// over several lines carries on in the lines that follow.
pub fn parse(out: &str) -> Vec<Code> {
    let mut codes: Vec<Code> = Vec::new();
    for line in out.lines() {
        let start = line.split_once(':').filter(|(k, _)| KINDS.contains(k));
        match (start, codes.last_mut()) {
            (Some((kind, data)), _) => codes.push(Code { kind: kind.to_string(), data: data.to_string() }),
            (None, Some(last)) => {
                last.data.push('\n');
                last.data.push_str(line);
            }
            (None, None) => {}
        }
    }
    codes
}

/// Read the codes in a picture. An empty list when there are none.
pub async fn decode(bin: &Path, picture: &Path) -> Result<Vec<Code>, String> {
    let run = tokio::process::Command::new(bin)
        .arg("--quiet")
        .arg(picture)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = match tokio::time::timeout(Duration::from_secs(20), run).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(format!("zbarimg could not start: {e}")),
        Err(_) => return Err("zbarimg took too long".to_string()),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let codes = parse(&text);
    // zbarimg exits 4 when it found nothing; anything else non-zero is a fault.
    match out.status.code() {
        Some(0) | Some(4) => Ok(codes),
        _ if !codes.is_empty() => Ok(codes),
        _ => {
            let why = String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect::<String>();
            Err(if why.is_empty() { "zbarimg could not read the picture".to_string() } else { why })
        }
    }
}

fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query(uri: &str) -> HashMap<String, String> {
    let q = uri.split_once('?').map(|(_, q)| q).unwrap_or("");
    q.split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_ascii_lowercase(), unpercent(v).trim().to_string()))
        .collect()
}

/// A Wi-Fi code's fields (`WIFI:S:name;T:WPA;P:secret;;`), with `\;` escapes.
fn wifi_fields(data: &str) -> HashMap<char, String> {
    let body = &data[5..];
    let mut out = HashMap::new();
    let mut cur = String::new();
    let mut esc = false;
    for c in body.chars() {
        if esc {
            cur.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == ';' {
            let mut it = cur.splitn(2, ':');
            if let (Some(k), Some(v)) = (it.next(), it.next()) {
                if let Some(key) = k.chars().next().filter(|_| k.len() == 1) {
                    out.insert(key.to_ascii_uppercase(), v.to_string());
                }
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    out
}

/// What one code says, in plain words for the reply. `show_password` is set
/// only when he asked to see a Wi-Fi password.
pub fn describe(code: &Code, show_password: bool) -> String {
    let data = code.data.trim();
    let low = data.to_ascii_lowercase();
    if low.starts_with("upi://pay") {
        let q = query(data);
        let get = |k: &str| q.get(k).filter(|v| !v.is_empty()).cloned();
        let who = match (get("pn"), get("pa")) {
            (Some(n), Some(a)) => format!("{n} (UPI ID {a})"),
            (None, Some(a)) => format!("UPI ID {a}"),
            (Some(n), None) => n,
            (None, None) => "someone it does not name".to_string(),
        };
        let cur = get("cu").unwrap_or_else(|| "INR".to_string());
        let amount = match get("am") {
            Some(a) if cur.eq_ignore_ascii_case("INR") => format!("Rs {a}"),
            Some(a) => format!("{a} {cur}"),
            None => "no amount set (the payer types it)".to_string(),
        };
        let note = get("tn").map(|t| format!(" Note on it: {t}.")).unwrap_or_default();
        return format!(
            "UPI payment code: pays {who}; amount: {amount}.{note} I don't make payments: to pay, scan it in your UPI app and check the name there first."
        );
    }
    if low.starts_with("wifi:") {
        let f = wifi_fields(data);
        let name = f.get(&'S').cloned().unwrap_or_else(|| "(no name)".to_string());
        let security = f.get(&'T').filter(|t| !t.is_empty()).cloned().unwrap_or_else(|| "open".to_string());
        let pass = f.get(&'P').filter(|p| !p.is_empty());
        return match (pass, show_password) {
            (Some(p), true) => format!("Wi-Fi network: {name} ({security}). Password: {p}"),
            (Some(_), false) => format!(
                "Wi-Fi network: {name} ({security}). It holds the password; it is not shown here unless he asks to see it."
            ),
            (None, _) => format!("Wi-Fi network: {name} ({security}), with no password."),
        };
    }
    if low.starts_with("http://") || low.starts_with("https://") {
        return format!("Link: {data} (not opened; open it only if he asks)");
    }
    if let Some(n) = low.strip_prefix("tel:") {
        return format!("Phone number: {}", n.trim());
    }
    if low.starts_with("mailto:") {
        return format!("Email address: {}", &data[7..]);
    }
    if low.starts_with("begin:vcard") || low.starts_with("mecard:") {
        return format!("Contact card:\n{data}");
    }
    match code.kind.as_str() {
        "EAN-13" | "ISBN-13" if data.starts_with("978") || data.starts_with("979") => {
            format!("Book barcode (ISBN {data}). A web search for the number finds the book.")
        }
        "EAN-13" | "EAN-8" | "UPC-A" | "UPC-E" => {
            let india = if data.starts_with("890") { " The 890 prefix means it was registered in India." } else { "" };
            format!("Product barcode ({}) {data}.{india} A web search for the number finds the product.", code.kind)
        }
        "QR-Code" | "SQ-Code" => format!("QR code text: {data}"),
        other => format!("{other} barcode: {data}"),
    }
}

/// All the codes, one line each, for the note that goes with the picture.
pub fn describe_all(codes: &[Code], show_password: bool) -> String {
    codes.iter().map(|c| format!("- {}", describe(c, show_password))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qr(data: &str) -> Code {
        Code { kind: "QR-Code".into(), data: data.into() }
    }

    #[test]
    fn zbar_output_is_split_into_codes_and_long_data_is_kept_whole() {
        let out = "QR-Code:BEGIN:VCARD\nFN:Asha Verma\nEND:VCARD\nEAN-13:8901234567892\n";
        let codes = parse(out);
        assert_eq!(codes.len(), 2, "{codes:?}");
        assert_eq!(codes[0].data, "BEGIN:VCARD\nFN:Asha Verma\nEND:VCARD");
        assert_eq!(codes[1], Code { kind: "EAN-13".into(), data: "8901234567892".into() });
        assert!(parse("").is_empty());
    }

    #[test]
    fn a_upi_code_says_who_and_how_much_and_that_nothing_is_paid() {
        let line = describe(
            &qr("upi://pay?pa=sharma.store@okaxis&pn=Sharma%20General%20Store&am=250.00&cu=INR&tn=Order+42"),
            false,
        );
        assert!(line.contains("pays Sharma General Store (UPI ID sharma.store@okaxis)"), "{line}");
        assert!(line.contains("amount: Rs 250.00"), "{line}");
        assert!(line.contains("Note on it: Order 42"), "{line}");
        assert!(line.contains("I don't make payments"), "{line}");
        let open = describe(&qr("upi://pay?pa=a@ybl"), false);
        assert!(open.contains("no amount set"), "{open}");
    }

    #[test]
    fn a_wifi_code_keeps_its_password_out_unless_asked() {
        let c = qr("WIFI:T:WPA;S:Home\\;Net;P:made-up-pass-42;;");
        let hidden = describe(&c, false);
        assert!(hidden.contains("Wi-Fi network: Home;Net (WPA)"), "{hidden}");
        assert!(!hidden.contains("made-up-pass-42"), "{hidden}");
        assert!(describe(&c, true).contains("Password: made-up-pass-42"));
        assert!(asks_for_password("what's the wifi password?"));
        assert!(!asks_for_password("what does this qr say"));
    }

    #[test]
    fn links_are_named_not_opened_and_barcodes_are_named() {
        assert!(describe(&qr("https://example.com/menu"), false).contains("not opened"));
        let bar = describe(&Code { kind: "EAN-13".into(), data: "8901234567892".into() }, false);
        assert!(bar.contains("Product barcode (EAN-13) 8901234567892") && bar.contains("India"), "{bar}");
        let book = describe(&Code { kind: "EAN-13".into(), data: "9780140449136".into() }, false);
        assert!(book.contains("ISBN 9780140449136"), "{book}");
        assert!(asks_about_code("What does this QR say?") && asks_about_code("what product is this barcode"));
        assert!(!asks_about_code("crop it to a square"));
    }
}
