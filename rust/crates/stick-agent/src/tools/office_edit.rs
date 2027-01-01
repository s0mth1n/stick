//! Change a Word, Excel or PDF file he already has: `edit_word`,
//! `edit_excel`, `edit_pdf`. The original is never written over; the result
//! is a new file next to it (or in this turn's folder when the original sits
//! where files are not sent from) and goes to him with the reply.

#![deny(unsafe_code)]

use crate::tools::record_produced_file;
use crate::tools_approval::{str_arg, wrap_untrusted};
use crate::tools_files::resolve_tool_path;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use stick_core::{AccessMode, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_media::officeedit::{self, DocxOp, SheetEdit};
use stick_media::pdfedit;
use stick_media::zip_pure::write_bytes_atomic;
use stick_safety::deny;

const MAX_INPUT_BYTES: u64 = 60 * 1024 * 1024;

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Open one input: the same path fence and deny list as the other file tools.
pub(crate) fn open_input(
    raw: &str,
    ctx: &ToolContext,
    deny_cfg: Option<&deny::DenyConfig>,
    exts: &[&str],
) -> Result<(PathBuf, Vec<u8>), ToolOutput> {
    let path = resolve_tool_path(raw, ctx, deny_cfg, true).map_err(|e| ToolOutput::err(format!("error: {e}")))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if !exts.contains(&ext.as_str()) {
        return Err(ToolOutput::err(format!(
            "error: {} is not a .{} file. Nothing was changed.",
            file_name(&path),
            exts.join(" or .")
        )));
    }
    let meta = std::fs::metadata(&path).map_err(|_| ToolOutput::err(format!("error: no file found at {raw}.")))?;
    if !meta.is_file() {
        return Err(ToolOutput::err(format!("error: no file found at {raw}.")));
    }
    if meta.len() > MAX_INPUT_BYTES {
        return Err(ToolOutput::err(format!("error: {} is too big to edit here.", file_name(&path))));
    }
    if let Some(reason) = stick_safety::untrusted::refuse_reason(&path) {
        return Err(ToolOutput::err(format!("error: {reason}")));
    }
    let bytes = std::fs::read(&path).map_err(|e| ToolOutput::err(format!("error: could not read {raw}: {e}")))?;
    Ok((path, bytes))
}

/// Strip the `u123-t1a2b-` a chat attachment is saved under.
fn plain_stem(name: &str) -> String {
    static SAVED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = SAVED.get_or_init(|| regex::Regex::new(r"^u\d+-t[0-9a-f]+-").unwrap());
    let s = re.replace(name, "").into_owned();
    if s.is_empty() {
        name.to_string()
    } else {
        s
    }
}

/// Where the changed copy goes: next to the original when that is inside the
/// folder files are sent from, otherwise in that folder; never the original.
pub(crate) fn output_path(original: &Path, ctx: &ToolContext, tag: &str, ext: &str) -> PathBuf {
    let stem = plain_stem(&original.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
    let dir = match original.parent() {
        Some(d) if d.starts_with(&ctx.work_dir) => d.to_path_buf(),
        _ => ctx.work_dir.clone(),
    };
    let base = dir.join(format!("{stem}.{ext}"));
    let p = officeedit::edited_path(&base, tag);
    if p == original {
        officeedit::edited_path(&dir.join(format!("{stem}-{tag}.{ext}")), tag)
    } else {
        p
    }
}

pub(crate) fn write_output(
    path: &Path,
    bytes: &[u8],
    ctx: &ToolContext,
    deny_cfg: Option<&deny::DenyConfig>,
) -> Result<(), ToolError> {
    let data_dir_s = ctx.data_dir.to_string_lossy().into_owned();
    if let Some(why) = deny::refuse(&path.to_string_lossy(), deny_cfg, Some(&data_dir_s)) {
        return Err(ToolError::Denied(why));
    }
    write_bytes_atomic(path, bytes).map_err(ToolError::Failed)?;
    record_produced_file(ctx, path);
    Ok(())
}

pub(crate) fn report(made: &[PathBuf], original: &str, done: &[String], missed: &[String], extra: &str) -> String {
    let names: Vec<String> = made.iter().map(|p| file_name(p)).collect();
    let mut out = format!(
        "Made {} from {original}; {original} itself was not changed. It is sent to him with your reply.",
        names.join(", ")
    );
    if !done.is_empty() || !missed.is_empty() {
        let mut body = String::new();
        if !done.is_empty() {
            body.push_str(&format!("Changed:\n- {}", done.join("\n- ")));
        }
        if !missed.is_empty() {
            body.push_str(&format!("\nNot changed (say so):\n- {}", missed.join("\n- ")));
        }
        out.push('\n');
        out.push_str(&wrap_untrusted("EDIT RESULT", body.trim()));
    }
    if !extra.is_empty() {
        out.push('\n');
        out.push_str(extra);
    }
    out
}

fn string_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| match x {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "yes" } else { "no" }.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

// ---------------- edit_word ----------------

pub struct EditWordTool {
    deny_cfg: Option<deny::DenyConfig>,
}

impl EditWordTool {
    pub fn new(deny_cfg: Option<deny::DenyConfig>) -> Self {
        Self { deny_cfg }
    }
}

#[async_trait]
impl Tool for EditWordTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_word".to_string(),
            description: "Change a Word file (.docx) he already has: replace words (found even where Word split them over several formatting runs), add a paragraph after a given paragraph or heading (or at the end), or remove a paragraph. Everything not touched keeps its formatting. The original is never overwritten: the result is a new file (e.g. resume-edited.docx) that goes to him with your reply. A change that matches nothing is reported, and when nothing matched no file is made. Read the file first and copy the words exactly as they appear.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The .docx to change."},
                    "changes": {
                        "type": "array",
                        "description": "Done in order. Each item is one of: {\"find\": old words, \"replace_with\": new words}, {\"add\": text (one paragraph per line), \"after\": words of the paragraph or heading to add it after, empty for the end}, {\"remove\": words of the paragraph to remove, \"all\": true to remove every paragraph containing them}.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "find": {"type": "string"},
                                "replace_with": {"type": "string"},
                                "add": {"type": "string"},
                                "after": {"type": "string"},
                                "remove": {"type": "string"},
                                "all": {"type": "boolean"}
                            }
                        }
                    }
                },
                "required": ["path", "changes"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let raw = str_arg(&args, "path");
        if raw.is_empty() {
            return Err(ToolError::InvalidArgs("path is required".to_string()));
        }
        let mut ops = Vec::new();
        for c in args.get("changes").and_then(Value::as_array).into_iter().flatten() {
            let s = |k: &str| c.get(k).and_then(Value::as_str).map(str::to_string);
            if let Some(find) = s("find").filter(|f| !f.is_empty()) {
                ops.push(DocxOp::Replace { find, with: s("replace_with").unwrap_or_default() });
            } else if let Some(text) = s("add") {
                ops.push(DocxOp::Insert { after: s("after").unwrap_or_default(), text });
            } else if let Some(matching) = s("remove").filter(|m| !m.trim().is_empty()) {
                ops.push(DocxOp::Delete { matching, all: c.get("all").and_then(Value::as_bool).unwrap_or(false) });
            }
        }
        if ops.is_empty() {
            return Err(ToolError::InvalidArgs(
                "changes needs at least one {find, replace_with}, {add, after} or {remove}".to_string(),
            ));
        }
        let (path, bytes) = match open_input(raw, ctx, self.deny_cfg.as_ref(), &["docx"]) {
            Ok(x) => x,
            Err(out) => return Ok(out),
        };
        let (new, rep) = match officeedit::edit_docx(&bytes, &ops) {
            Ok(x) => x,
            Err(e) => {
                return Ok(ToolOutput::err(format!("error: {}. No file was made.", wrap_untrusted("EDIT RESULT", &e))))
            }
        };
        let out = output_path(&path, ctx, "edited", "docx");
        write_output(&out, &new, ctx, self.deny_cfg.as_ref())?;
        Ok(ToolOutput::ok(report(&[out], &file_name(&path), &rep.done, &rep.missed, "")))
    }
}

// ---------------- edit_excel ----------------

pub struct EditExcelTool {
    deny_cfg: Option<deny::DenyConfig>,
}

impl EditExcelTool {
    pub fn new(deny_cfg: Option<deny::DenyConfig>) -> Self {
        Self { deny_cfg }
    }
}

#[async_trait]
impl Tool for EditExcelTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_excel".to_string(),
            description: "Change an Excel file (.xlsx) he already has: set cells (\"B4\": 1200, text, or a formula starting with =), add rows below the last filled row, and add a Total row that sums named columns. Other sheets, styles, number formats and formulas are kept; new rows take the formatting of the row above, and Excel recalculates formulas when he opens it. The original is never overwritten: the result is a new file (e.g. budget-edited.xlsx) that goes to him with your reply. Read the sheet first so cell references are right.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The .xlsx to change."},
                    "sheet": {"type": "string", "description": "Sheet name; the first sheet when left out."},
                    "set": {"type": "object", "description": "Cell -> new value, e.g. {\"B4\": 1200, \"A9\": \"Travel\"}. An empty string clears a cell.", "additionalProperties": {"type": ["string", "number", "boolean"]}},
                    "add_rows": {"type": "array", "description": "Rows to add below the data, each a list of values starting in column A.", "items": {"type": "array", "items": {"type": ["string", "number"]}}},
                    "total_columns": {"type": "array", "description": "Column letters to total in a new row below the data, e.g. [\"B\", \"C\"].", "items": {"type": "string"}}
                },
                "required": ["path"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let raw = str_arg(&args, "path");
        if raw.is_empty() {
            return Err(ToolError::InvalidArgs("path is required".to_string()));
        }
        let mut edit = SheetEdit { sheet: str_arg(&args, "sheet").to_string(), ..Default::default() };
        if let Some(obj) = args.get("set").and_then(Value::as_object) {
            edit.set = obj.iter().map(|(k, v)| (k.clone(), value_text(v))).collect();
        }
        edit.append = args
            .get("add_rows")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .map(|r| r.as_array().map(|c| c.iter().map(value_text).collect()).unwrap_or_default())
                    .collect()
            })
            .unwrap_or_default();
        edit.total = string_list(args.get("total_columns"));
        if edit.set.is_empty() && edit.append.is_empty() && edit.total.is_empty() {
            return Err(ToolError::InvalidArgs("give set, add_rows or total_columns".to_string()));
        }
        let (path, bytes) = match open_input(raw, ctx, self.deny_cfg.as_ref(), &["xlsx", "xlsm"]) {
            Ok(x) => x,
            Err(out) => return Ok(out),
        };
        let (new, rep) = match officeedit::edit_xlsx(&bytes, &edit) {
            Ok(x) => x,
            Err(e) => {
                return Ok(ToolOutput::err(format!("error: {}. No file was made.", wrap_untrusted("EDIT RESULT", &e))))
            }
        };
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("xlsx").to_ascii_lowercase();
        let out = output_path(&path, ctx, "edited", &ext);
        write_output(&out, &new, ctx, self.deny_cfg.as_ref())?;
        Ok(ToolOutput::ok(report(&[out], &file_name(&path), &rep.done, &rep.missed, "")))
    }
}

// ---------------- edit_pdf ----------------

pub struct EditPdfTool {
    deny_cfg: Option<deny::DenyConfig>,
}

impl EditPdfTool {
    pub fn new(deny_cfg: Option<deny::DenyConfig>) -> Self {
        Self { deny_cfg }
    }
}

#[async_trait]
impl Tool for EditPdfTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_pdf".to_string(),
            description: "Change PDFs he already has. action: merge (paths, in order, into one PDF), extract (the listed pages into a new PDF), split (one PDF per comma-separated group of pages, or one per page when pages is empty), delete (remove the listed pages), rotate (turn the listed pages, or all, by angle 90/180/270 clockwise), fields (list a form's fields) or fill (fill form fields by name). fill leaves signature fields and boxes that sign, certify or agree to something for him to do himself, and says which. The original is never overwritten: results are new files next to it (e.g. contract-edited.pdf) that go to him with your reply.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["merge", "extract", "split", "delete", "rotate", "fields", "fill"]},
                    "path": {"type": "string", "description": "The PDF to change (every action but merge)."},
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "merge only: the PDFs in the order they go."},
                    "pages": {"type": "string", "description": "Pages like \"1-3,5\", \"4-\" or \"last\"."},
                    "angle": {"type": "integer", "description": "rotate only: 90, 180 or 270."},
                    "values": {"type": "object", "description": "fill only: field name -> value; a tick box takes yes or no.", "additionalProperties": {"type": ["string", "number", "boolean"]}}
                },
                "required": ["action"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let action = str_arg(&args, "action").to_ascii_lowercase();
        let deny_cfg = self.deny_cfg.as_ref();
        let fail = |e: String| -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::err(format!("error: {e}. No file was made.")))
        };
        if action == "merge" {
            let raws = string_list(args.get("paths"));
            if raws.len() < 2 {
                return Err(ToolError::InvalidArgs("merge needs at least two paths".to_string()));
            }
            let mut inputs = Vec::new();
            let mut first: Option<PathBuf> = None;
            for r in &raws {
                match open_input(r, ctx, deny_cfg, &["pdf"]) {
                    Ok((p, b)) => {
                        first.get_or_insert(p);
                        inputs.push(b);
                    }
                    Err(out) => return Ok(out),
                }
            }
            let merged = match pdfedit::merge(&inputs) {
                Ok(m) => m,
                Err(e) => return fail(e),
            };
            let first = first.unwrap_or_default();
            let out = output_path(&first, ctx, "merged", "pdf");
            write_output(&out, &merged, ctx, deny_cfg)?;
            let count = pdfedit::page_count(&merged).unwrap_or(0);
            let names: Vec<String> = raws.iter().map(|r| file_name(Path::new(r))).collect();
            return Ok(ToolOutput::ok(format!(
                "Made {} ({count} pages) from {} in that order; the originals were not changed. It is sent to him with your reply.",
                file_name(&out),
                names.join(", ")
            )));
        }
        let raw = str_arg(&args, "path");
        if raw.is_empty() {
            return Err(ToolError::InvalidArgs("path is required".to_string()));
        }
        let (path, bytes) = match open_input(raw, ctx, deny_cfg, &["pdf"]) {
            Ok(x) => x,
            Err(out) => return Ok(out),
        };
        let name = file_name(&path);
        let count = match pdfedit::page_count(&bytes) {
            Ok(c) => c,
            Err(e) => return fail(e),
        };
        let spec = str_arg(&args, "pages");
        match action.as_str() {
            "fields" => {
                let fields = match pdfedit::list_fields(&bytes) {
                    Ok(f) => f,
                    Err(e) => return Ok(ToolOutput::err(format!("error: {e}."))),
                };
                if fields.is_empty() {
                    return Ok(ToolOutput::ok(format!("{name} has no form fields to fill.")));
                }
                let lines: Vec<String> = fields
                    .iter()
                    .map(|f| {
                        let mut l = format!("{} ({})", f.name, f.kind);
                        if !f.label.is_empty() {
                            l.push_str(&format!(" \"{}\"", f.label));
                        }
                        if !f.value.is_empty() {
                            l.push_str(&format!(" = {}", f.value));
                        }
                        if f.his_to_do {
                            l.push_str(" [his to fill: it signs, certifies or agrees]");
                        }
                        l
                    })
                    .collect();
                Ok(ToolOutput::ok(format!(
                    "{name} has {} form fields:\n{}",
                    fields.len(),
                    wrap_untrusted("FORM FIELDS", &lines.join("\n"))
                )))
            }
            "fill" => {
                let values: Vec<(String, String)> = args
                    .get("values")
                    .and_then(Value::as_object)
                    .map(|o| o.iter().map(|(k, v)| (k.clone(), value_text(v))).collect())
                    .unwrap_or_default();
                if values.is_empty() {
                    return Err(ToolError::InvalidArgs("fill needs values: {field name: value}".to_string()));
                }
                let (new, outcome) = match pdfedit::fill_fields(&bytes, &values) {
                    Ok(x) => x,
                    Err(e) => return fail(wrap_untrusted("EDIT RESULT", &e)),
                };
                let out = output_path(&path, ctx, "filled", "pdf");
                write_output(&out, &new, ctx, deny_cfg)?;
                let mut missed: Vec<String> = outcome.left.iter().map(|l| format!("left for him: {l}")).collect();
                missed.extend(outcome.unknown.iter().map(|u| format!("no field called {u}")));
                Ok(ToolOutput::ok(report(&[out], &name, &outcome.filled, &missed, "")))
            }
            "extract" | "delete" | "rotate" => {
                if action != "rotate" && spec.is_empty() {
                    return Err(ToolError::InvalidArgs(format!("{action} needs pages, e.g. \"2-4\"")));
                }
                let pages = match pdfedit::parse_pages(spec, count) {
                    Ok(p) => p,
                    Err(e) => return fail(e),
                };
                let (result, tag, what) = match action.as_str() {
                    "extract" => (
                        pdfedit::keep_pages(&bytes, &pages),
                        format!("pages-{}", spec.replace([',', ' '], "_")),
                        format!("pages {spec} of {count}"),
                    ),
                    "delete" => (
                        pdfedit::delete_pages(&bytes, &pages),
                        "edited".to_string(),
                        format!("removed pages {spec}; {} of {count} left", count as usize - pages.len()),
                    ),
                    _ => {
                        let angle = args.get("angle").and_then(Value::as_i64).unwrap_or(90);
                        let which = if spec.is_empty() { "every page".to_string() } else { format!("pages {spec}") };
                        (
                            pdfedit::rotate_pages(&bytes, &pages, angle),
                            "rotated".to_string(),
                            format!("turned {which} by {angle} degrees"),
                        )
                    }
                };
                let new = match result {
                    Ok(n) => n,
                    Err(e) => return fail(e),
                };
                let out = output_path(&path, ctx, &tag, "pdf");
                write_output(&out, &new, ctx, deny_cfg)?;
                Ok(ToolOutput::ok(report(&[out], &name, &[], &[], &format!("Done: {what}."))))
            }
            "split" => {
                let groups = match pdfedit::parse_groups(spec, count) {
                    Ok(g) => g,
                    Err(e) => return fail(e),
                };
                if groups.len() > 50 {
                    return fail(format!("that would make {} files; name fewer groups of pages", groups.len()));
                }
                let mut made = Vec::new();
                for (i, g) in groups.iter().enumerate() {
                    let new = match pdfedit::keep_pages(&bytes, g) {
                        Ok(n) => n,
                        Err(e) => return fail(e),
                    };
                    let out = output_path(&path, ctx, &format!("part-{}", i + 1), "pdf");
                    write_output(&out, &new, ctx, deny_cfg)?;
                    made.push(out);
                }
                Ok(ToolOutput::ok(report(
                    &made,
                    &name,
                    &[],
                    &[],
                    &format!("Done: split {count} pages into {} files.", made.len()),
                )))
            }
            _ => Err(ToolError::InvalidArgs(
                "action must be merge, extract, split, delete, rotate, fields or fill".to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stick_media::docread::read_pages;
    use stick_media::zip_pure::build_zip;

    fn docx(body: &str) -> Vec<u8> {
        let doc = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
        );
        build_zip(&[("word/document.xml", doc.as_bytes())])
    }

    fn front(name: &str) -> (PathBuf, ToolContext) {
        let tmp = std::env::temp_dir().join(format!("stick-office-edit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("out")).unwrap();
        std::fs::create_dir_all(tmp.join("inbox")).unwrap();
        let ctx = ToolContext::front(tmp.clone(), 1, None, None);
        (tmp, ctx)
    }

    #[tokio::test]
    async fn a_word_edit_makes_a_new_file_that_is_sent_and_leaves_the_original() {
        let (tmp, ctx) = front("word");
        let original = docx("<w:p><w:r><w:t>Joined in 20</w:t></w:r><w:r><w:t>19</w:t></w:r></w:p>");
        // a chat attachment lands in the inbox, outside the folder files are sent from
        let src = tmp.join("inbox").join("u5-t1f-cv.docx");
        std::fs::write(&src, &original).unwrap();
        let tool = EditWordTool::new(None);
        let out = tool
            .call(json!({"path": src.to_string_lossy(), "changes": [{"find": "2019", "replace_with": "2021"}]}), &ctx)
            .await
            .unwrap();
        assert!(out.ok, "{}", out.text);
        assert!(out.text.starts_with("Made cv-edited.docx from u5-t1f-cv.docx"), "{}", out.text);
        let made = tmp.join("out").join("cv-edited.docx");
        assert_eq!(read_pages(&made).unwrap()[0], "Joined in 2021");
        assert_eq!(std::fs::read(&src).unwrap(), original);
        assert_eq!(ctx.produced_files.lock().unwrap().clone(), vec!["cv-edited.docx".to_string()]);

        // a second edit of the same file does not write over the first copy
        let again = tool
            .call(
                json!({"path": src.to_string_lossy(), "changes": [{"find": "Joined", "replace_with": "Started"}]}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(again.text.starts_with("Made cv-edited-2.docx"), "{}", again.text);
        assert_eq!(read_pages(&made).unwrap()[0], "Joined in 2021");

        // nothing matched: no file, and it says so
        let miss = tool
            .call(json!({"path": src.to_string_lossy(), "changes": [{"find": "1999", "replace_with": "x"}]}), &ctx)
            .await
            .unwrap();
        assert!(!miss.ok && miss.text.contains("No file was made") && miss.text.contains("1999"), "{}", miss.text);
        assert!(!tmp.join("out").join("cv-edited-3.docx").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn the_deny_list_and_the_job_folder_fence_hold_for_edits() {
        let (tmp, ctx) = front("deny");
        std::fs::write(tmp.join("out").join("a.docx"), docx("<w:p><w:r><w:t>x</w:t></w:r></w:p>")).unwrap();
        let worker = ToolContext::worker(tmp.clone(), tmp.join("out").join("w1"), 1, None, 1, None, false);
        std::fs::create_dir_all(&worker.work_dir).unwrap();
        let tool = EditWordTool::new(None);
        let outside = tool
            .call(json!({"path": tmp.join("out").join("a.docx").to_string_lossy(), "changes": [{"find": "x", "replace_with": "y"}]}), &worker)
            .await;
        assert!(matches!(outside, Ok(ref o) if !o.ok && o.text.contains("outside")), "{outside:?}");
        let cfg =
            deny::DenyConfig { deny_paths: vec![tmp.join("out").to_string_lossy().into_owned()], ..Default::default() };
        let denied = EditWordTool::new(Some(cfg))
            .call(json!({"path": "a.docx", "changes": [{"find": "x", "replace_with": "y"}]}), &ctx)
            .await
            .unwrap();
        assert!(!denied.ok, "{}", denied.text);
        assert!(!tmp.join("out").join("a-edited.docx").exists());
        // the copy of an allowed file is still not written where the deny list forbids
        let src = tmp.join("inbox").join("b.docx");
        std::fs::write(&src, docx("<w:p><w:r><w:t>x</w:t></w:r></w:p>")).unwrap();
        let cfg =
            deny::DenyConfig { deny_paths: vec![tmp.join("out").to_string_lossy().into_owned()], ..Default::default() };
        let copy = EditWordTool::new(Some(cfg))
            .call(json!({"path": src.to_string_lossy(), "changes": [{"find": "x", "replace_with": "y"}]}), &ctx)
            .await;
        assert!(matches!(copy, Err(ToolError::Denied(_))), "{copy:?}");
        assert!(!tmp.join("out").join("b-edited.docx").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn excel_and_pdf_edits_make_new_files_in_the_sent_folder() {
        let (tmp, ctx) = front("xp");
        let sheet = tmp.join("out").join("budget.xlsx");
        stick_media::sheetwrite::write_xlsx(
            &sheet,
            "Budget",
            &[vec!["Item".into(), "Cost".into()], vec!["Rent".into(), "900".into()]],
        )
        .unwrap();
        let before = std::fs::read(&sheet).unwrap();
        let out = EditExcelTool::new(None)
            .call(
                json!({"path": "budget.xlsx", "set": {"B2": 950}, "add_rows": [["Food", 200]], "total_columns": ["B"]}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.ok, "{}", out.text);
        assert!(out.text.contains("B2: 900 -> 950") && out.text.contains("B4 = 1150"), "{}", out.text);
        let page = &read_pages(&tmp.join("out").join("budget-edited.xlsx")).unwrap()[0];
        assert!(page.contains("Rent\t950") && page.contains("Food\t200") && page.contains("Total\t1150"), "{page}");
        assert_eq!(std::fs::read(&sheet).unwrap(), before);
        assert!(ctx.produced_files.lock().unwrap().contains(&"budget-edited.xlsx".to_string()));

        let pdf = tmp.join("out").join("notes.pdf");
        stick_media::docgen::write_pdf(&pdf, "Notes", "Made-up text for a test.", "note", &[]).unwrap();
        let twice = tmp.join("out").join("more.pdf");
        std::fs::copy(&pdf, &twice).unwrap();
        let tool = EditPdfTool::new(None);
        let merged = tool.call(json!({"action": "merge", "paths": ["notes.pdf", "more.pdf"]}), &ctx).await.unwrap();
        assert!(merged.ok, "{}", merged.text);
        let made = tmp.join("out").join("notes-merged.pdf");
        let n = pdfedit::page_count(&std::fs::read(&made).unwrap()).unwrap();
        assert_eq!(n, 2 * pdfedit::page_count(&std::fs::read(&pdf).unwrap()).unwrap());
        let rotated = tool
            .call(json!({"action": "rotate", "path": "notes-merged.pdf", "pages": "1", "angle": 180}), &ctx)
            .await
            .unwrap();
        assert!(rotated.ok, "{}", rotated.text);
        let r =
            pdfedit::page_rotations(&std::fs::read(tmp.join("out").join("notes-merged-rotated.pdf")).unwrap()).unwrap();
        assert_eq!(r[0], 180);
        assert!(r[1..].iter().all(|a| *a == 0));
        let bad = tool.call(json!({"action": "delete", "path": "notes.pdf", "pages": "9"}), &ctx).await.unwrap();
        assert!(!bad.ok && bad.text.contains("does not exist"), "{}", bad.text);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
