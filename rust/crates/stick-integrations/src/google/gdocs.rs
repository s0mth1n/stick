//! Google Docs wrapper mirroring `backend/stick/gdocs.py`.
//! Renders structured Markdown while keeping leading/trailing spaces OUTSIDE
//! `**` / `*` emphasis markers (so `**Pack **` can never occur).

use crate::google::auth::GoogleAuth;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;

pub const DEFAULT_BASE_URL: &str = "https://docs.googleapis.com/v1/documents";

pub fn doc_id(input: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/document/d/([A-Za-z0-9_-]+)").unwrap());
    if let Some(c) = re.captures(input) {
        return c[1].to_string();
    }
    input.trim().to_string()
}

pub fn resolve_link_target(link: &Value) -> Option<String> {
    if let Some(u) = link.get("url").and_then(Value::as_str) {
        if !u.trim().is_empty() {
            return Some(u.trim().to_string());
        }
    }
    if let Some(hid) = link.get("headingId").and_then(Value::as_str) {
        return Some(format!("#{hid}"));
    }
    if let Some(bid) = link.get("bookmarkId").and_then(Value::as_str) {
        return Some(format!("#{bid}"));
    }
    None
}

fn wrap_marker(text: &str, marker: &str) -> String {
    let lead_len = text.len() - text.trim_start().len();
    let trail_start = text.trim_end().len();
    if trail_start <= lead_len {
        return text.to_string();
    }
    let lead = &text[..lead_len];
    let core = &text[lead_len..trail_start];
    let trail = &text[trail_start..];
    format!("{lead}{marker}{core}{marker}{trail}")
}

pub fn render_plain_text(doc: &Value) -> String {
    let mut out = String::new();
    let Some(content) = doc.get("body").and_then(|b| b.get("content")).and_then(Value::as_array) else {
        return out;
    };
    for elem in content {
        if let Some(para) = elem.get("paragraph") {
            if let Some(runs) = para.get("elements").and_then(Value::as_array) {
                for r in runs {
                    if let Some(t) = r.get("textRun").and_then(|tr| tr.get("content")).and_then(Value::as_str) {
                        out.push_str(t);
                    }
                }
            }
        }
    }
    out
}

pub fn render_structure(doc: &Value) -> String {
    let mut lines = Vec::new();
    let Some(content) = doc.get("body").and_then(|b| b.get("content")).and_then(Value::as_array) else {
        return String::new();
    };
    for elem in content {
        let Some(para) = elem.get("paragraph") else {
            continue;
        };
        let style = para
            .get("paragraphStyle")
            .and_then(|ps| ps.get("namedStyleType"))
            .and_then(Value::as_str)
            .unwrap_or("NORMAL_TEXT");
        let prefix = match style {
            "HEADING_1" => "# ",
            "HEADING_2" => "## ",
            "HEADING_3" => "### ",
            _ if para.get("bullet").is_some() => "- ",
            _ => "",
        };
        let mut line = String::new();
        if let Some(runs) = para.get("elements").and_then(Value::as_array) {
            for r in runs {
                let Some(tr) = r.get("textRun") else {
                    continue;
                };
                let raw = tr.get("content").and_then(Value::as_str).unwrap_or("");
                let txt = raw.trim_end_matches('\n');
                if txt.is_empty() {
                    continue;
                }
                let ts = tr.get("textStyle");
                let bold = ts.and_then(|s| s.get("bold")).and_then(Value::as_bool).unwrap_or(false);
                let italic = ts.and_then(|s| s.get("italic")).and_then(Value::as_bool).unwrap_or(false);
                let mut seg = txt.to_string();
                if bold {
                    seg = wrap_marker(&seg, "**");
                }
                if italic {
                    seg = wrap_marker(&seg, "*");
                }
                if let Some(target) = ts.and_then(|s| s.get("link")).and_then(resolve_link_target) {
                    seg = format!("[{seg}]({target})");
                }
                line.push_str(&seg);
            }
        }
        if !line.trim().is_empty() {
            lines.push(format!("{prefix}{line}"));
        }
    }
    lines.join("\n")
}

pub async fn docs_read(auth: &GoogleAuth, base_url: &str, id_or_url: &str) -> Result<String, String> {
    let base = base_url.trim_end_matches('/');
    let id = doc_id(id_or_url);
    let (status, doc) = auth.call("GET", &format!("{base}/{id}"), None, Duration::from_secs(12)).await?;
    if !(200..300).contains(&status) {
        return Err(format!("Docs read failed (HTTP {status})"));
    }
    Ok(render_plain_text(&doc))
}

pub async fn docs_structure(auth: &GoogleAuth, base_url: &str, id_or_url: &str) -> Result<String, String> {
    let base = base_url.trim_end_matches('/');
    let id = doc_id(id_or_url);
    let (status, doc) = auth.call("GET", &format!("{base}/{id}"), None, Duration::from_secs(12)).await?;
    if !(200..300).contains(&status) {
        return Err(format!("Docs read failed (HTTP {status})"));
    }
    Ok(render_structure(&doc))
}

pub async fn docs_create(auth: &GoogleAuth, base_url: &str, title: &str, body_text: &str) -> Result<String, String> {
    if let Some(why) = auth.write_refusal("create a Google Doc") {
        return Err(why);
    }
    let base = base_url.trim_end_matches('/');
    let (status, created) = auth.call("POST", base, Some(&json!({ "title": title })), Duration::from_secs(12)).await?;
    if !(200..300).contains(&status) {
        return Err(format!("Docs create failed (HTTP {status})"));
    }
    let id = created
        .get("documentId")
        .and_then(Value::as_str)
        .ok_or_else(|| "Docs create response missing documentId".to_string())?;
    if !body_text.is_empty() {
        let req = json!({
            "requests": [{
                "insertText": {
                    "location": { "index": 1 },
                    "text": body_text
                }
            }]
        });
        let (us, _) =
            auth.call("POST", &format!("{base}/{id}:batchUpdate"), Some(&req), Duration::from_secs(15)).await?;
        if !(200..300).contains(&us) {
            return Err(format!("Docs created ({id}), but text insert failed (HTTP {us})"));
        }
    }
    // Read back doc before confirming.
    let (vs, verified) = auth.call("GET", &format!("{base}/{id}"), None, Duration::from_secs(12)).await?;
    if !(200..300).contains(&vs) {
        return Err(format!("Docs created ({id}), but read-back failed (HTTP {vs})"));
    }
    let read_chars = render_plain_text(&verified).chars().count();
    Ok(format!("Created Google Doc \"{title}\" (id: {id}, {read_chars} chars verified)."))
}

// ---------------- editing ----------------

/// One paragraph of a Doc's body: its words (without the closing newline),
/// its named style, and where it starts and ends (Docs indices, which count
/// UTF-16 code units).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Para {
    pub text: String,
    pub style: String,
    pub start: i64,
    pub end: i64,
    /// Whether another paragraph follows it directly in the body.
    pub next_is_para: bool,
}

/// The body's paragraphs in order (tables and the like are skipped).
pub fn paragraphs(doc: &Value) -> Vec<Para> {
    let Some(content) = doc.get("body").and_then(|b| b.get("content")).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<Para> = Vec::new();
    for (i, elem) in content.iter().enumerate() {
        let Some(para) = elem.get("paragraph") else { continue };
        let mut text = String::new();
        for r in para.get("elements").and_then(Value::as_array).into_iter().flatten() {
            if let Some(t) = r.get("textRun").and_then(|tr| tr.get("content")).and_then(Value::as_str) {
                text.push_str(t);
            }
        }
        let style = para
            .get("paragraphStyle")
            .and_then(|ps| ps.get("namedStyleType"))
            .and_then(Value::as_str)
            .unwrap_or("NORMAL_TEXT")
            .to_string();
        out.push(Para {
            text: text.trim_end_matches('\n').to_string(),
            style,
            start: elem.get("startIndex").and_then(Value::as_i64).unwrap_or(0),
            end: elem.get("endIndex").and_then(Value::as_i64).unwrap_or(0),
            next_is_para: content.get(i + 1).is_some_and(|n| n.get("paragraph").is_some()),
        });
    }
    out
}

/// Every word of the Doc, tables included, for counting what a replace finds.
pub fn all_text(doc: &Value) -> String {
    fn walk(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                if let Some(t) = m.get("textRun").and_then(|tr| tr.get("content")).and_then(Value::as_str) {
                    out.push_str(t);
                }
                for (k, child) in m {
                    if k != "textRun" {
                        walk(child, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    let mut out = String::new();
    if let Some(body) = doc.get("body") {
        walk(body, &mut out);
    }
    out
}

/// How many times `find` occurs in the Doc's words.
pub fn count_occurrences(doc: &Value, find: &str, match_case: bool) -> usize {
    if find.is_empty() {
        return 0;
    }
    let text = all_text(doc);
    if match_case {
        text.matches(find).count()
    } else {
        text.to_lowercase().matches(&find.to_lowercase()).count()
    }
}

/// The paragraph a line goes under: one whose words are `anchor` exactly
/// (any case) first, then a heading holding it, then any paragraph holding it.
pub fn find_anchor(doc: &Value, anchor: &str) -> Option<Para> {
    let want = anchor.trim().to_lowercase();
    if want.is_empty() {
        return None;
    }
    let paras = paragraphs(doc);
    let low = |p: &Para| p.text.trim().to_lowercase();
    paras
        .iter()
        .find(|p| low(p) == want)
        .or_else(|| {
            paras.iter().find(|p| (p.style.starts_with("HEADING") || p.style == "TITLE") && low(p).contains(&want))
        })
        .or_else(|| paras.iter().find(|p| low(p).contains(&want)))
        .cloned()
}

/// The batchUpdate requests that put `line` as a new paragraph right after
/// `after`. When a paragraph follows, the line goes at its start and takes
/// its style (body text under a heading); otherwise it goes before the
/// anchor's own newline and is set to body text.
pub fn insert_requests(after: &Para, line: &str) -> Value {
    let line = line.trim_end_matches('\n');
    if after.next_is_para {
        return json!([{ "insertText": { "location": { "index": after.end }, "text": format!("{line}\n") } }]);
    }
    let at = after.end - 1;
    let len = line.encode_utf16().count() as i64;
    json!([
        { "insertText": { "location": { "index": at }, "text": format!("\n{line}") } },
        { "updateParagraphStyle": {
            "range": { "startIndex": at + 1, "endIndex": at + 1 + len },
            "paragraphStyle": { "namedStyleType": "NORMAL_TEXT" },
            "fields": "namedStyleType"
        } }
    ])
}

/// The batchUpdate request that replaces every `find` with `replace`.
pub fn replace_requests(find: &str, replace: &str, match_case: bool) -> Value {
    json!([{ "replaceAllText": { "containsText": { "text": find, "matchCase": match_case }, "replaceText": replace } }])
}

/// The whole Doc as Google holds it.
pub async fn docs_get(auth: &GoogleAuth, base_url: &str, id_or_url: &str) -> Result<(u16, Value), String> {
    let base = base_url.trim_end_matches('/');
    auth.call("GET", &format!("{base}/{}", doc_id(id_or_url)), None, Duration::from_secs(12)).await
}

/// One batchUpdate, held to `revision` when given so a Doc that changed
/// since it was read is refused rather than edited in the wrong place.
pub async fn docs_batch(
    auth: &GoogleAuth,
    base_url: &str,
    id_or_url: &str,
    requests: Value,
    revision: Option<&str>,
) -> Result<(u16, Value), String> {
    let base = base_url.trim_end_matches('/');
    let mut body = json!({ "requests": requests });
    if let Some(rev) = revision.filter(|r| !r.is_empty()) {
        body["writeControl"] = json!({ "requiredRevisionId": rev });
    }
    auth.call("POST", &format!("{base}/{}:batchUpdate", doc_id(id_or_url)), Some(&body), Duration::from_secs(15)).await
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    fn doc() -> Value {
        json!({"title": "Resume", "body": {"content": [
            {"startIndex": 0, "endIndex": 1, "sectionBreak": {}},
            {"startIndex": 1, "endIndex": 12, "paragraph": {"paragraphStyle": {"namedStyleType": "HEADING_1"},
                "elements": [{"textRun": {"content": "Experience\n"}}]}},
            {"startIndex": 12, "endIndex": 40, "paragraph": {"elements": [{"textRun": {"content": "Worked on experience tools\n"}}]}},
            {"startIndex": 40, "endIndex": 50, "table": {"tableRows": [{"tableCells": [{"content": [
                {"paragraph": {"elements": [{"textRun": {"content": "2024 table\n"}}]}}]}]}]}},
            {"startIndex": 50, "endIndex": 60, "paragraph": {"paragraphStyle": {"namedStyleType": "HEADING_2"},
                "elements": [{"textRun": {"content": "Skills 2024\n"}}]}}
        ]}})
    }

    #[test]
    fn a_line_goes_under_the_heading_it_names() {
        let d = doc();
        // the heading, not the paragraph that also says "experience"
        let a = find_anchor(&d, "experience").unwrap();
        assert_eq!((a.text.as_str(), a.start, a.end, a.next_is_para), ("Experience", 1, 12, true));
        assert_eq!(
            insert_requests(&a, "Made Up Labs"),
            json!([{"insertText": {"location": {"index": 12}, "text": "Made Up Labs\n"}}])
        );
        // the last paragraph: before its own newline, then set to body text
        let last = find_anchor(&d, "skills").unwrap();
        assert!(!last.next_is_para);
        assert_eq!(
            insert_requests(&last, "Rust, Linux"),
            json!([
                {"insertText": {"location": {"index": 59}, "text": "\nRust, Linux"}},
                {"updateParagraphStyle": {"range": {"startIndex": 60, "endIndex": 71},
                    "paragraphStyle": {"namedStyleType": "NORMAL_TEXT"}, "fields": "namedStyleType"}}
            ])
        );
        assert!(find_anchor(&d, "hobbies").is_none());
        // a replace counts words in tables too
        assert_eq!(count_occurrences(&d, "2024", true), 2);
        assert_eq!(count_occurrences(&d, "EXPERIENCE", false), 2);
        assert_eq!(count_occurrences(&d, "EXPERIENCE", true), 0);
    }
}
