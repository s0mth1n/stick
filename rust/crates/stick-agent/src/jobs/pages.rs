//! A job publishes a page for him: an HTML file it made, shown at a link on
//! his own page server for a month. Asked for as part of "it should be able to
//! do everything you can": a report, a plan or a small tool he can open on his
//! phone, not only a file to download.
//!
//! The page is copied into his data folder, so it outlives the job's folder,
//! and the server shows it sandboxed: whatever it runs gets an origin of its
//! own and can load nothing from outside.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stick_core::{AccessMode, Clock, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) struct PublishPageTool {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    base: String,
}

impl PublishPageTool {
    pub(crate) fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>, base: String) -> Self {
        Self { store, clock, base }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A file in the job's folder, by a plain relative name.
fn inside(work: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.trim().trim_start_matches("./");
    if rel.is_empty() || rel.starts_with('/') || rel.split('/').any(|p| p == "..") {
        return None;
    }
    let p = work.join(rel);
    let root = std::fs::canonicalize(work).ok()?;
    let real = std::fs::canonicalize(&p).ok()?;
    real.starts_with(&root).then_some(real)
}

#[async_trait]
impl Tool for PublishPageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "publish_page".to_string(),
            description: "Publish a page you made in this job's folder at a link he can open on his phone, good for a month: an HTML file (one file, styles and scripts inline, no outside links or images other than data: URLs), or a text or markdown file shown as it is. Put the link it returns in your report. Use it when a page reads or works better than a file to download: a report with a table, a plan, a small calculator.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "the file's name in this job's folder"},
                    "title": {"type": "string"}
                },
                "required": ["path", "title"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if self.base.trim().is_empty() {
            return Ok(ToolOutput::err(
                "error: there is no page address set up on this server (public_base_url with the app server on), so nothing was published; send the file instead.",
            ));
        }
        let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
        let title = args.get("title").and_then(Value::as_str).unwrap_or("").trim();
        if title.is_empty() {
            return Err(ToolError::InvalidArgs("title is required".to_string()));
        }
        let Some(src) = inside(&ctx.work_dir, rel) else {
            return Ok(ToolOutput::err(format!(
                "error: '{rel}' is not a file in this job's folder; nothing was published."
            )));
        };
        let size = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(u64::MAX);
        if size > MAX_PAGE_BYTES {
            return Ok(ToolOutput::err("error: that page is over 2 MB; nothing was published. Send it as a file."));
        }
        let raw = std::fs::read_to_string(&src)
            .map_err(|_| ToolError::Failed("the page is not readable text".to_string()))?;
        // Anyone with the link can open a page, so a saved key, a password,
        // a card number or a key-shaped string never goes out in one, even
        // when a job copied it in from a page or file it read.
        let clean = stick_safety::redact::redact_egress(&raw);
        let blanked = clean != raw;
        let raw = clean;
        let is_html = src
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
        let body = if is_html {
            raw
        } else {
            format!(
                "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{t}</title>\
<style>body{{font:16px/1.5 system-ui,sans-serif;max-width:46rem;margin:1.5rem auto;padding:0 1rem}}pre{{white-space:pre-wrap}}</style>\
<h1>{t}</h1><pre>{b}</pre>",
                t = escape(title),
                b = escape(&raw)
            )
        };
        let now = self.clock.now_unix();
        let dir = ctx.data_dir.join("pages");
        let _ = std::fs::create_dir_all(&dir);
        let dest = dir.join(format!("{}-{}.html", now as i64, ctx.task_id.unwrap_or(0)));
        std::fs::write(&dest, body).map_err(|e| ToolError::Failed(format!("could not keep the page: {e}")))?;
        match stick_integrations::filelinks::page_url(self.store.as_ref(), &self.base, &dest, title, now) {
            Some(url) => {
                let note = if blanked {
                    " Something in it looked like a key, password or card number, so it was blanked out before publishing; say so in your report."
                } else {
                    ""
                };
                Ok(ToolOutput::ok(format!(
                    "Published \"{title}\" at {url} (good for 30 days). Put this link in your report.{note}"
                )))
            }
            None => Ok(ToolOutput::err("error: the page could not be given a link; nothing was published.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stick_core::clock::FakeClock;
    use stick_store::SqliteStore;

    #[tokio::test]
    async fn a_job_publishes_a_file_from_its_folder_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("stick-pub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let work = dir.join("out/w7");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("notes.md"), "# Plan\n- day one <b>").unwrap();
        std::fs::write(dir.join("secret.txt"), "not his page").unwrap();
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir).unwrap());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(1_766_700_000.0));
        let ctx = ToolContext::worker(dir.clone(), work.clone(), 7, None, 1, None, false);
        let tool = PublishPageTool::new(Arc::clone(&store), Arc::clone(&clock), "https://box.example".to_string());
        let out = tool.call(json!({"path": "notes.md", "title": "Plan"}), &ctx).await.unwrap();
        assert!(out.ok && out.text.contains("https://box.example/p/"), "{}", out.text);
        let token = out.text.split("/p/").nth(1).unwrap().split_whitespace().next().unwrap();
        let page = stick_integrations::filelinks::resolve_page(store.as_ref(), token, 1_766_700_001.0).unwrap();
        let html = std::fs::read_to_string(page).unwrap();
        assert!(html.contains("&lt;b&gt;") && html.contains("<h1>Plan</h1>"), "text is shown, not run: {html}");
        let out = tool.call(json!({"path": "../../secret.txt", "title": "x"}), &ctx).await.unwrap();
        assert!(!out.ok, "{}", out.text);
        let none = PublishPageTool::new(Arc::clone(&store), clock, String::new());
        assert!(!none.call(json!({"path": "notes.md", "title": "Plan"}), &ctx).await.unwrap().ok);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_saved_key_or_key_shaped_string_never_goes_out_in_a_page() {
        let dir = std::env::temp_dir().join(format!("stick-pubkey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let work = dir.join("out/w8");
        std::fs::create_dir_all(&work).unwrap();
        let saved = "Zq7Wv2MadeUpSavedValue91x";
        stick_safety::redact::register_secret(saved);
        let shaped = format!("ghp_{}", "Ab3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5");
        std::fs::write(work.join("p.html"), format!("<p>weather key {saved}</p><p>token {shaped}</p><p>keep me</p>"))
            .unwrap();
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir).unwrap());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(1_766_700_000.0));
        let ctx = ToolContext::worker(dir.clone(), work.clone(), 8, None, 1, None, false);
        let tool = PublishPageTool::new(Arc::clone(&store), clock, "https://box.example".to_string());
        let out = tool.call(json!({"path": "p.html", "title": "Weather"}), &ctx).await.unwrap();
        assert!(out.ok && out.text.contains("blanked out"), "{}", out.text);
        let token = out.text.split("/p/").nth(1).unwrap().split_whitespace().next().unwrap();
        let page = stick_integrations::filelinks::resolve_page(store.as_ref(), token, 1_766_700_001.0).unwrap();
        let html = std::fs::read_to_string(page).unwrap();
        assert!(!html.contains(saved) && !html.contains(&shaped), "{html}");
        assert!(html.contains("keep me"), "{html}");
        stick_safety::redact::forget_secret(saved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
