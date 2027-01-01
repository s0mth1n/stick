//! The file-writing tools: PDF, spreadsheet, slides and a voice note
//! (Python `tools.py`). Each writes into the job's own folder and records the
//! file; delivery sends what was recorded.

use crate::tables::{self, DocRowsOutcome};
use crate::tools::record_produced_file;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stick_core::clock::Clock;
use stick_core::{AccessMode, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_media::{docgen, photo_pdf, sheetwrite, slidewrite, tts};
use stick_web::rows;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pdf,
    Sheet,
    Slides,
    Word,
    Speak,
}

pub struct DocTool {
    kind: Kind,
    speech: tts::TtsConfig,
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    timezone: String,
}

impl DocTool {
    /// The writers, plus `speak` when a speech endpoint and key are set.
    pub fn all(
        speech: tts::TtsConfig,
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        timezone: String,
    ) -> Vec<Arc<dyn Tool>> {
        let voiced = !speech.base_url.trim().is_empty() && !speech.api_key.trim().is_empty();
        [Kind::Pdf, Kind::Sheet, Kind::Slides, Kind::Word, Kind::Speak]
            .into_iter()
            .filter(|k| *k != Kind::Speak || voiced)
            .map(|kind| {
                Arc::new(DocTool {
                    kind,
                    speech: speech.clone(),
                    store: Arc::clone(&store),
                    clock: Arc::clone(&clock),
                    timezone: timezone.clone(),
                }) as Arc<dyn Tool>
            })
            .collect()
    }
}

fn str_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

/// A name inside the job folder, from the given filename or else the title.
fn target(ctx: &ToolContext, args: &Value, ext: &str) -> Result<PathBuf, ToolError> {
    let given = str_arg(args, "filename");
    let stem = if given.is_empty() { str_arg(args, "title") } else { given };
    let stem = Path::new(stem).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut stem = photo_pdf::slug(&stem);
    if stem.is_empty() {
        stem = "document".to_string();
    }
    std::fs::create_dir_all(&ctx.work_dir).map_err(|e| ToolError::Failed(e.to_string()))?;
    Ok(ctx.work_dir.join(format!("{stem}.{ext}")))
}

fn cell(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Rows for a spreadsheet given in any of the shapes a model sends: a list
/// of lists, a list of "Rent, 15000" lines, a list of plain objects
/// ({"item": "Rent", "amount": 15000}, keys becoming the header), or all of
/// that written as one string. On Qwen 4 35B every try at "rent 15000, food
/// 6000, travel 2000, with a total" was refused as "rows must be a list of
/// lists", and no spreadsheet was made.
fn plain_rows(v: &Value) -> Vec<Vec<String>> {
    let line = |s: &str| -> Vec<String> {
        let sep = if s.contains('\t') {
            '\t'
        } else if s.contains('|') {
            '|'
        } else {
            ','
        };
        s.split(sep).map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect()
    };
    match v {
        Value::String(s) => match serde_json::from_str::<Value>(s.trim()) {
            Ok(inner @ Value::Array(_)) => plain_rows(&inner),
            _ => s.lines().map(line).filter(|r| !r.is_empty()).collect(),
        },
        Value::Array(items) => {
            let mut rows: Vec<Vec<String>> = Vec::new();
            let mut header: Option<Vec<String>> = None;
            for item in items {
                match item {
                    Value::Array(r) => rows.push(r.iter().map(cell).collect()),
                    Value::String(s) => {
                        let r = line(s);
                        if !r.is_empty() {
                            rows.push(r);
                        }
                    }
                    Value::Object(o) => {
                        let keys: Vec<String> = o.keys().cloned().collect();
                        if header.is_none() {
                            header = Some(keys.clone());
                            rows.push(keys.clone());
                        }
                        let h = header.as_ref().unwrap();
                        rows.push(h.iter().map(|k| o.get(k).map(cell).unwrap_or_default()).collect());
                    }
                    _ => {}
                }
            }
            rows
        }
        // {"rows": [...]} or {"data": [...]} wrapped once more, or a plain
        // map of names to amounts: {"Rent": 15000, "Food": 6000}.
        Value::Object(o) => {
            if let Some(inner) = ["rows", "data", "values", "table"].iter().find_map(|k| o.get(*k)) {
                return plain_rows(inner);
            }
            o.iter().map(|(k, v)| vec![k.clone(), cell(v)]).collect()
        }
        _ => Vec::new(),
    }
}

/// The text of a document. Models often send it as `content`, `text` or
/// `markdown` instead of `body`, or as a list of lines; all are taken.
fn body_text(args: &Value) -> String {
    for key in ["body", "content", "text", "markdown"] {
        match args.get(key) {
            Some(Value::String(s)) if !s.trim().is_empty() => return s.clone(),
            Some(Value::Array(items)) => {
                let lines: Vec<String> = items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| if l.trim_start().starts_with(['-', '#', '*']) { l.to_string() } else { format!("- {l}") })
                    .collect();
                if !lines.is_empty() {
                    return lines.join("\n");
                }
            }
            _ => {}
        }
    }
    String::new()
}

/// "body is required", with the names that did come, so the next try can be
/// put right instead of repeated.
fn body_missing(args: &Value) -> String {
    let keys: Vec<&str> = args.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
    format!(
        "body is required: put the whole text of the document in body as one string. This call sent only: {}",
        if keys.is_empty() { "nothing".to_string() } else { keys.join(", ") }
    )
}

#[async_trait]
impl Tool for DocTool {
    fn spec(&self) -> ToolSpec {
        let (name, description, parameters) = match self.kind {
            Kind::Pdf => (
                "pdf",
                "Write a PDF and hand it over. Set kind='table' for a table of flights, fares or \
                 options and send it as 'rows' (from parse_page_rows, never as a pipe table in the \
                 body). Set kind='prose' for a brief/summary using ## headings and - bullets. \
                 Sources must be real URLs.",
                json!({"type": "object", "properties": {
                    "title": {"type": "string"}, "body": {"type": "string"},
                    "kind": {"type": "string", "enum": ["table", "prose"]},
                    "date": {"type": "string"},
                    "rows": {"type": "array", "items": {
                        "type": "object",
                        "properties": {
                            "dep": {"type": "string"}, "arr": {"type": "string"},
                            "flight": {"type": "string"}, "airline": {"type": "string"},
                            "fare": {"type": "string"}, "fare_source": {"type": "string"},
                            "duration": {"type": "string"}, "stops": {},
                            "date": {"type": "string"},
                            "source": {"type": "string"}, "span": {"type": "string"}},
                        "required": ["span", "source"]}},
                    "sources": {"type": "array", "items": {"type": "string"}},
                    "filename": {"type": "string"}}, "required": ["title"]}),
            ),
            Kind::Sheet => (
                "spreadsheet",
                "Write a spreadsheet file (.xlsx) and hand it over: rows is either a list of \
                 lists (first row header) or a list of verified row objects (with span and source, \
                 e.g. from parse_page_rows) validated against stored page text.",
                json!({"type": "object", "properties": {
                    "title": {"type": "string"},
                    // Each row spelled out: with a bare "array" and no items,
                    // Qwen 4 35B on NVIDIA's API sent "rows": [] every time,
                    // and no spreadsheet was ever made.
                    "rows": {
                        "type": "array",
                        "description": "One entry per row, header first: [[\"Item\", \"Amount\"], [\"Rent\", 15000]]. Verified row objects from parse_page_rows are taken too.",
                        "items": {"anyOf": [
                            {"type": "array", "items": {"anyOf": [{"type": "string"}, {"type": "number"}]}},
                            {"type": "object"}
                        ]}
                    },
                    "sources": {"type": "array", "items": {"type": "string"}},
                    "date": {"type": "string"},
                    "filename": {"type": "string"}}, "required": ["rows"]}),
            ),
            Kind::Slides => (
                "slides",
                "Write a presentation (.pptx) and hand it over: content has one slide per block, \
                 blocks separated by a line of three dashes; a block's first line is its title.",
                json!({"type": "object", "properties": {
                    "title": {"type": "string"}, "content": {"type": "string"},
                    "filename": {"type": "string"}}, "required": ["title", "content"]}),
            ),
            Kind::Word => (
                "word_document",
                "Write a Word document (.docx) and hand it over: a title and the body as plain \
                 text, one paragraph per line. Use this when he asks for a Word file or a .docx; \
                 a .docx made with write_file is only text and Word cannot open it.",
                json!({"type": "object", "properties": {
                    "title": {"type": "string"}, "body": {"type": "string"},
                    "filename": {"type": "string"}}, "required": ["title", "body"]}),
            ),
            Kind::Speak => (
                "speak",
                "Say words as a voice note. Only when the owner's own message asks for voice.",
                json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}),
            ),
        };
        ToolSpec { name: name.to_string(), description: description.to_string(), parameters }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let invalid = |m: &str| ToolError::InvalidArgs(m.to_string());
        let mut extra_note = String::new();
        let path = match self.kind {
            Kind::Pdf => {
                let mut title = str_arg(&args, "title").to_string();
                let body_owned = body_text(&args);
                let body_in = body_owned.as_str();
                let sources: Vec<String> = args
                    .get("sources")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(cell).collect())
                    .unwrap_or_default();
                let parsed_rows: Option<Vec<Value>> = match args.get("rows") {
                    None | Some(Value::Null) => None,
                    Some(Value::Array(arr)) => Some(arr.clone()),
                    Some(Value::String(s)) => {
                        let t = s.trim();
                        if t.is_empty() {
                            None
                        } else {
                            match serde_json::from_str::<Value>(t) {
                                Ok(Value::Array(arr)) => Some(arr),
                                Ok(_) => {
                                    return Ok(ToolOutput::err(
                                        "error: the rows argument parsed as something other than a list of rows. Send rows as a list of objects, one per row.",
                                    ));
                                }
                                Err(_) => {
                                    return Ok(ToolOutput::err(
                                        "error: the rows argument is one string that does not parse as JSON, so nothing was read from it and nothing was built.",
                                    ));
                                }
                            }
                        }
                    }
                    Some(_) => {
                        return Ok(ToolOutput::err(
                            "error: the rows argument is not a list of rows. Send rows as a list of objects, one per row.",
                        ));
                    }
                };
                let raw_kind = str_arg(&args, "kind").to_ascii_lowercase();
                let has_rows = parsed_rows.as_ref().is_some_and(|r| !r.is_empty());
                let kind = match raw_kind.as_str() {
                    "table" => "table",
                    "prose" => "prose",
                    "" if has_rows => "table",
                    "" if !body_in.is_empty() => "prose",
                    "" => {
                        return Err(invalid("pdf needs either body or rows"));
                    }
                    _ => {
                        return Ok(ToolOutput::err(
                            "error: this call must say which kind of document it is: kind='table' with rows, or kind='prose' for a document that is not a table.",
                        ));
                    }
                };
                let scope = tables::scope_key(ctx.task_id);
                if kind == "table" && !has_rows {
                    let _ = self.store.kv_set(&format!("rows_contract:{scope}"), "refused:no-rows");
                    let _ = self.store.kv_set(&format!("doc_refused:{scope}"), "table had no rows sent as data");
                    return Ok(ToolOutput::err(
                        "error: This document needs its rows sent as data, and none came with it. Parse the fetched page with parse_page_rows and send its rows, or report that the rows could not be traced to the text they came from.",
                    ));
                }
                if kind == "prose" && tables::body_has_table(body_in) {
                    let prev = self.store.kv_get(&format!("doc_refused:{scope}")).ok().flatten().unwrap_or_default();
                    if !prev.is_empty() {
                        return Ok(ToolOutput::err(format!(
                            "error: a table was already refused for this task ({prev}). Sending the same content as prose does not fix it: fix the rows and send them with kind=table, or leave the table out and answer in words."
                        )));
                    }
                }
                let (task_title, task_brief) = ctx
                    .task_id
                    .and_then(|tid| self.store.task_get(tid).ok().flatten())
                    .map(|t| (t.title, t.brief))
                    .unwrap_or_default();
                let date = {
                    let d = str_arg(&args, "date");
                    if d.is_empty() {
                        stick_core::tz::day_in(&self.timezone, self.clock.now_unix()).unwrap_or_default()
                    } else {
                        d.to_string()
                    }
                };
                let before_snap = tables::save_state_snapshot(self.store.as_ref(), &scope);
                let mut final_body = match tables::doc_rows_state(
                    self.store.as_ref(),
                    ctx.task_id,
                    body_in,
                    &sources,
                    &date,
                    parsed_rows.as_deref(),
                    if task_title.is_empty() { &title } else { &task_title },
                    &task_brief,
                ) {
                    DocRowsOutcome::Body(b) => b,
                    DocRowsOutcome::SetRefused { message } => {
                        return Ok(ToolOutput::err(message));
                    }
                    DocRowsOutcome::AllRejected { rejected_note } => {
                        let _ = self
                            .store
                            .kv_set(&format!("doc_refused:{scope}"), "no row could be traced to its source page");
                        return Ok(ToolOutput::err(format!(
                            "error: no row in this document could be traced to the page it came from, so nothing was built.{rejected_note}"
                        )));
                    }
                };
                if final_body.trim().is_empty() {
                    return Err(invalid(&body_missing(&args)));
                }
                let new_rows: Vec<Value> = self
                    .store
                    .kv_get(&format!("doc_rows:{scope}"))
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();
                let prev_build: Value = self
                    .store
                    .kv_get(&format!("doc_built:{scope}"))
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_else(|| json!({}));
                let prev_n = prev_build.get("rows").and_then(Value::as_u64).unwrap_or(0) as usize;
                let has_prev = prev_build.as_object().is_some_and(|m| !m.is_empty());
                if has_prev && new_rows.len() < prev_n {
                    tables::restore_state_snapshot(self.store.as_ref(), &scope, &before_snap);
                    let was = prev_build.get("file").and_then(Value::as_str).unwrap_or("the document");
                    let s = if prev_n == 1 { "" } else { "s" };
                    return Ok(ToolOutput::err(format!(
                        "error: nothing was replaced. This task already has {was} holding {prev_n} flight{s}, and this build keeps {}: a build that holds fewer rows than the document it would replace is not built.",
                        new_rows.len()
                    )));
                }
                let mut cite: Vec<String> = self
                    .store
                    .kv_get(&format!("doc_cite:{scope}"))
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();
                for u in &sources {
                    if !u.trim().is_empty() && !cite.contains(u) {
                        cite.push(u.clone());
                    }
                }
                if !new_rows.is_empty() {
                    let row_objs: Vec<rows::Row> = new_rows.iter().map(rows::Row::from_dict).collect();
                    let ask_src = format!("{task_brief} {title}");
                    let ask_strs: Vec<String> =
                        rows::clock_spans(&ask_src).into_iter().map(|(_, _, m)| rows::hhm(m)).collect();
                    let (marked_body, _nout) = tables::rows_outside_window(&final_body, &ask_strs);
                    final_body = marked_body;
                    title = rows::title_with_window(&title, &row_objs, 90);
                    let doc_scope = self.store.kv_get(&format!("doc_scope:{scope}")).ok().flatten().unwrap_or_default();
                    if !doc_scope.trim().is_empty()
                        && !title.to_ascii_lowercase().contains(&doc_scope.to_ascii_lowercase())
                    {
                        title = format!("{title} ({doc_scope} only)");
                    }
                    let cov: Value = self
                        .store
                        .kv_get(&format!("doc_cover:{scope}"))
                        .ok()
                        .flatten()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_else(|| json!({}));
                    let shown = cov.get("shown").and_then(Value::as_i64).unwrap_or(0);
                    let read = cov.get("read").and_then(Value::as_i64).unwrap_or(0);
                    if shown > 0 && read > shown {
                        title = format!("{title} ({shown} of {read} flights read from the page)");
                    }
                    let (backed, _dropped) = tables::title_figures_backed(&title, &new_rows, &[shown, read]);
                    title = backed;
                } else if kind == "prose" && tables::body_has_table(body_in) {
                    extra_note.push_str(
                        " The table in it is printed as the lines you wrote, and its values were not checked against any page. If you want them checked, send them as rows with kind=table.",
                    );
                }
                let rej_note = tables::rejection_note(self.store.as_ref(), &scope);
                if !rej_note.is_empty() {
                    extra_note.push_str(&rej_note);
                }
                let path = target(ctx, &args, "pdf")?;
                docgen::write_pdf(&path, &title, &final_body, kind, &cite).map_err(ToolError::Failed)?;
                if docgen::pdf_loses_letters(&format!("{title}\n{final_body}")) {
                    extra_note.push_str(
                        " Some letters in it cannot be shown in a PDF and came out as '?'. Tell him, and offer a Word file, which keeps them.",
                    );
                } else if stick_media::translit::has_devanagari(&format!("{title}\n{final_body}")) {
                    extra_note.push_str(" Its Hindi is written in Latin letters, since a PDF here cannot show Devanagari; a Word file keeps the script. Tell him.");
                }
                let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let _ = self.store.kv_set(
                    &format!("doc_built:{scope}"),
                    &json!({
                        "rows": new_rows.len(),
                        "file": fname,
                        "kind": kind,
                        "cols": tables::drawn_columns(&final_body),
                        "replaced": has_prev,
                    })
                    .to_string(),
                );
                path
            }
            Kind::Sheet => {
                let raw_rows = args.get("rows").and_then(Value::as_array);
                // Verified rows carry where they came from; plain objects are
                // just a table written as objects.
                let is_objects = raw_rows.is_some_and(|arr| {
                    !arr.is_empty()
                        && arr
                            .iter()
                            .all(|r| r.as_object().is_some_and(|o| o.contains_key("source") || o.contains_key("span")))
                });
                let rows: Vec<Vec<String>> = if is_objects {
                    let objs = raw_rows.unwrap();
                    let sources: Vec<String> = args
                        .get("sources")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().map(cell).collect())
                        .unwrap_or_default();
                    let date = {
                        let d = str_arg(&args, "date");
                        if d.is_empty() {
                            stick_core::tz::day_in(&self.timezone, self.clock.now_unix()).unwrap_or_default()
                        } else {
                            d.to_string()
                        }
                    };
                    let scope = tables::scope_key(ctx.task_id);
                    match tables::doc_rows_state(
                        self.store.as_ref(),
                        ctx.task_id,
                        "",
                        &sources,
                        &date,
                        Some(objs),
                        str_arg(&args, "title"),
                        "",
                    ) {
                        DocRowsOutcome::Body(_) => {
                            let rej_note = tables::rejection_note(self.store.as_ref(), &scope);
                            if !rej_note.is_empty() {
                                extra_note.push_str(&rej_note);
                            }
                            tables::spreadsheet_rows_from_doc_rows(self.store.as_ref(), &scope)
                        }
                        DocRowsOutcome::SetRefused { message } => {
                            return Ok(ToolOutput::err(message));
                        }
                        DocRowsOutcome::AllRejected { rejected_note } => {
                            return Ok(ToolOutput::err(format!(
                                "error: no row in this spreadsheet could be traced to the page it came from, so nothing was built.{rejected_note}"
                            )));
                        }
                    }
                } else {
                    args.get("rows").map(plain_rows).unwrap_or_default()
                };
                if rows.is_empty() {
                    // Say what came, so the next try can be put right.
                    let got: String = args.get("rows").map(|v| v.to_string()).unwrap_or_else(|| "nothing".to_string());
                    let got: String = got.chars().take(80).collect();
                    return Err(invalid(&format!(
                        "rows must be a list of lists, e.g. [[\"Item\", \"Amount\"], [\"Rent\", 15000]]; got {got}"
                    )));
                }
                let path = target(ctx, &args, "xlsx")?;
                let title = str_arg(&args, "title");
                let sheet = if title.is_empty() { "Sheet1" } else { title };
                sheetwrite::write_xlsx(&path, sheet, &rows).map_err(ToolError::Failed)?;
                path
            }
            Kind::Slides => {
                let slides = slidewrite::slides_from_text(str_arg(&args, "content"));
                if slides.is_empty() {
                    return Err(invalid("content is required"));
                }
                let path = target(ctx, &args, "pptx")?;
                slidewrite::write_pptx(&path, &slides).map_err(ToolError::Failed)?;
                path
            }
            Kind::Word => {
                let body_owned = body_text(&args);
                let body = body_owned.as_str();
                if body.is_empty() {
                    return Err(invalid(&body_missing(&args)));
                }
                let title = str_arg(&args, "title");
                let path = target(ctx, &args, "docx")?;
                stick_media::photo_doc::build_docx(title, body, &path).map_err(ToolError::Failed)?;
                path
            }
            Kind::Speak => {
                let audio =
                    tts::synthesize(&self.speech, &tts::ReqwestTtsTransport::new(), str_arg(&args, "text"), "alloy")
                        .await
                        .map_err(ToolError::Failed)?;
                std::fs::create_dir_all(&ctx.work_dir).map_err(|e| ToolError::Failed(e.to_string()))?;
                let path = ctx.work_dir.join("voice-note.ogg");
                std::fs::write(&path, audio).map_err(|e| ToolError::Failed(e.to_string()))?;
                path
            }
        };
        record_produced_file(ctx, &path);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(ToolOutput::ok(format!("Wrote {name} ({size} bytes). It is sent to the owner with your reply.{extra_note}")))
    }
}

#[cfg(test)]
mod word_tests {
    use super::*;

    /// He asks for a Word file: what comes back opens in Word (a zip with
    /// the document part), not a text file named .docx.
    #[tokio::test]
    async fn a_word_document_is_a_real_docx() {
        let dir = std::env::temp_dir().join(format!("stick-word-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let tools =
            DocTool::all(tts::TtsConfig::default(), store, Arc::new(stick_core::clock::SystemClock), "UTC".to_string());
        let word = tools.iter().find(|t| t.spec().name == "word_document").expect("a Word writer");
        let ctx = ToolContext::front(dir.join("job"), 1, None, None);
        let out = word
            .call(json!({"title": "Sleeping better", "body": "Keep the same bedtime.\nNo screens after ten.\nKeep the room cool."}), &ctx)
            .await
            .unwrap();
        assert!(out.ok, "{}", out.text);
        let made = std::fs::read_dir(&ctx.work_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x == "docx"))
            .unwrap_or_else(|| panic!("no .docx: {} / {:?}", out.text, ctx.work_dir));
        let bytes = std::fs::read(made).unwrap();
        assert!(bytes.starts_with(b"PK"), "not a zip");
        assert!(bytes.windows(17).any(|w| w == b"word/document.xml"));
        // the same ask through write_file is refused, with the writer named
        let store2: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(dir.join("db2")).unwrap());
        let plain = crate::tools::WriteFileTool::new(store2, Arc::new(stick_core::clock::SystemClock));
        let refused =
            plain.call(json!({"path": "tips.docx", "content": "Keep the same bedtime."}), &ctx).await.unwrap();
        assert!(!refused.ok && refused.text.contains("word_document"), "{}", refused.text);
        assert!(!ctx.work_dir.join("tips.docx").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Seen from Qwen 4 35B on NVIDIA: a packing-list PDF sent five times
    /// with its text under another name than body, failing each time. The
    /// text is taken from content, text or markdown too, and when none came
    /// the refusal names what did.
    #[tokio::test]
    async fn a_document_sent_with_its_text_under_another_name_is_still_made() {
        let dir = std::env::temp_dir().join(format!("stick-doc-alias-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let tools =
            DocTool::all(tts::TtsConfig::default(), store, Arc::new(stick_core::clock::SystemClock), "UTC".to_string());
        let pdf = tools.iter().find(|t| t.spec().name == "pdf").expect("a PDF writer");
        let word = tools.iter().find(|t| t.spec().name == "word_document").expect("a Word writer");
        let ctx = ToolContext::front(dir.join("job"), 1, None, None);
        let out = pdf
            .call(
                json!({"title": "Manali packing list", "kind": "prose", "filename": "manali",
                       "content": "## Warm layers\n- Down jacket\n- Thermals\n## Feet\n- Waterproof boots"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.ok, "{}", out.text);
        let out = word
            .call(json!({"title": "Sleep tips", "text": ["Same bedtime", "No screens after ten"]}), &ctx)
            .await
            .unwrap();
        assert!(out.ok, "{}", out.text);
        let made: Vec<String> = std::fs::read_dir(&ctx.work_dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.path().extension().map(|x| x.to_string_lossy().to_string()))
            .collect();
        assert!(made.iter().any(|x| x == "pdf") && made.iter().any(|x| x == "docx"), "{made:?}");
        let err = pdf.call(json!({"title": "Empty", "kind": "prose", "date": "Jan"}), &ctx).await.err().unwrap();
        let said = format!("{err:?}");
        assert!(
            said.contains("sent only: title, kind, date") || said.contains("sent only: date, kind, title"),
            "{said}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_spreadsheet_is_made_from_rows_in_any_shape_a_model_sends() {
        let dir = std::env::temp_dir().join(format!("stick-sheet-shapes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let tools =
            DocTool::all(tts::TtsConfig::default(), store, Arc::new(stick_core::clock::SystemClock), "UTC".to_string());
        let sheet = tools.iter().find(|t| t.spec().name == "spreadsheet").expect("a spreadsheet writer");
        let shapes = [
            json!([["Item", "Amount"], ["Rent", 15000], ["Food", 6000]]),
            json!("[[\"Item\", \"Amount\"], [\"Rent\", 15000], [\"Food\", 6000]]"),
            json!(["Item, Amount", "Rent, 15000", "Food, 6000"]),
            json!("Item, Amount\nRent, 15000\nFood, 6000"),
            json!([{"Item": "Rent", "Amount": 15000}, {"Item": "Food", "Amount": 6000}]),
            json!({"Rent": 15000, "Food": 6000}),
            json!({"rows": [["Rent", 15000], ["Food", 6000]]}),
        ];
        for (n, rows) in shapes.into_iter().enumerate() {
            let ctx = ToolContext::front(dir.join(format!("job{n}")), 1, None, None);
            let out = sheet.call(json!({"title": "Costs", "rows": rows.clone(), "filename": "costs"}), &ctx).await;
            let out = out.unwrap_or_else(|e| panic!("shape {n} {rows}: {e:?}"));
            assert!(out.ok, "shape {n}: {}", out.text);
            let bytes = std::fs::read(ctx.work_dir.join("costs.xlsx")).unwrap();
            assert!(bytes.starts_with(b"PK"), "shape {n} not an xlsx");
        }
        assert_eq!(plain_rows(&json!(["Rent | 15000"])), vec![vec!["Rent".to_string(), "15000".to_string()]]);
        // The model is told what a row is, not just "an array".
        let rows = &sheet.spec().parameters["properties"]["rows"];
        assert_eq!(rows["items"]["anyOf"][0]["type"], json!("array"), "{rows}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
