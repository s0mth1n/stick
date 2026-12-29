//! Helpers: a job splits its work across several agents that run at once and
//! report back to it, the way a lead hands parts to helpers and writes one
//! answer from what they bring. Asked for in plain words ("it should be able
//! to do everything you can, multiple agents and everything"); a sibling group
//! (`delegate_group`) already starts separate jobs that each tell him their
//! own result, but nothing let one job gather several helpers' findings.
//!
//! A helper is a short tool loop with the job's own tools, less this one (no
//! helper starts helpers), in its own folder under the job's. It speaks to no
//! one: what it finds comes back to the job as text. Every call goes through
//! the same switch-offs, egress checks and approval cards as the job's own.

use crate::checkpoints;
use crate::tools::AgentOps;
use crate::AgentShared;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use stick_core::{AccessMode, ChatRequest, Message, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_safety::{deny, egress};

pub(crate) const MIN_HELPERS: usize = 2;
pub(crate) const MAX_HELPERS: usize = 5;
/// Steps one helper may take before it must report what it has.
const HELPER_STEPS: usize = 12;
/// How much of one helper's report the job is shown.
const REPORT_CHARS: usize = 4000;

const HELPER_NOTE: &str =
    "You are a helper on one part of a larger job. Nobody can answer you and nothing you write reaches him: \
do your part with your tools, then reply with what you found or made, plainly, with file names for anything you wrote. \
Say what you could not do and why. Do not ask questions.";

pub(crate) struct HelpersTool {
    ops: Arc<dyn AgentOps>,
}

impl HelpersTool {
    pub(crate) fn new(ops: Arc<dyn AgentOps>) -> Self {
        Self { ops }
    }
}

#[async_trait]
impl Tool for HelpersTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "helpers".to_string(),
            description: format!(
                "Split this job across {MIN_HELPERS} to {MAX_HELPERS} helpers that work at the same time and report back to you, then write one answer from their reports. \
Use it when parts are independent and each takes real work: research from several angles, several files to write, several things to check. \
Each helper gets a title and a brief that stands alone (it sees nothing else), your tools less this one, and its own folder inside yours. \
The call returns when all have reported."
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "helpers": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string"},
                                "brief": {"type": "string"}
                            },
                            "required": ["title", "brief"]
                        }
                    }
                },
                "required": ["helpers"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let Some(lead) = ctx.task_id.filter(|_| ctx.is_worker) else {
            return Ok(ToolOutput::err(
                "error: helpers work inside a background job; in chat, start a job with delegate_task.",
            ));
        };
        let jobs: Vec<(String, String)> = args
            .get("helpers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|h| {
                        let s = |k: &str| h.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
                        (s("title"), s("brief"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !(MIN_HELPERS..=MAX_HELPERS).contains(&jobs.len()) || jobs.iter().any(|(t, b)| t.is_empty() || b.is_empty())
        {
            return Err(ToolError::InvalidArgs(format!(
                "give {MIN_HELPERS} to {MAX_HELPERS} helpers, each with a title and a brief"
            )));
        }
        let reports = self
            .ops
            .run_helpers(lead, &ctx.work_dir, ctx.chat_id, ctx.role_restricted, jobs.clone())
            .await
            .map_err(ToolError::Failed)?;
        let mut out = Vec::new();
        for ((title, _), report) in jobs.iter().zip(reports) {
            out.push(format!("## {title}\n{report}"));
        }
        Ok(ToolOutput::ok(format!(
            "All {} helpers reported. Their reports are what they say they did; check anything you will rely on.\n\n{}",
            out.len(),
            out.join("\n\n")
        )))
    }
}

/// Runs every helper at once and returns their reports in order.
pub(crate) async fn run(
    shared: Arc<AgentShared>,
    lead: i64,
    lead_dir: &Path,
    chat_id: i64,
    role_restricted: bool,
    jobs: Vec<(String, String)>,
) -> Vec<String> {
    let handles: Vec<_> = jobs
        .into_iter()
        .enumerate()
        .map(|(i, (title, brief))| {
            let shared = Arc::clone(&shared);
            let dir = lead_dir.join(format!("helper-{}", i + 1));
            tokio::spawn(async move { one(shared, lead, &dir, chat_id, role_restricted, &title, &brief).await })
        })
        .collect();
    let mut out = Vec::new();
    for h in handles {
        out.push(h.await.unwrap_or_else(|e| format!("The helper stopped with an error: {e}")));
    }
    out
}

async fn one(
    shared: Arc<AgentShared>,
    lead: i64,
    dir: &Path,
    chat_id: i64,
    role_restricted: bool,
    title: &str,
    brief: &str,
) -> String {
    let _ = std::fs::create_dir_all(dir);
    let ctx = ToolContext::worker(
        shared.store.data_dir().to_path_buf(),
        dir.to_path_buf(),
        lead,
        None,
        chat_id,
        None,
        role_restricted,
    );
    let specs: Vec<ToolSpec> = shared
        .worker_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .specs(false)
        .into_iter()
        .filter(|s| !matches!(s.name.as_str(), "helpers" | "need_access" | "wait_note" | "handback"))
        .collect();
    let sys = stick_knowledge::prompts::worker_system(brief, HELPER_NOTE);
    let mut messages = vec![Message::system(sys), Message::user(format!("Part: {title}\nBrief: {brief}"))];
    let scope = format!("task:{lead}");
    let mut last_tool = String::new();
    for _ in 0..HELPER_STEPS {
        if crate::shellrun::scope_stopped(&scope) {
            return "Stopped before finishing: the job was stopped.".to_string();
        }
        let req =
            ChatRequest { messages: messages.clone(), tools: specs.clone(), background: true, ..Default::default() };
        let resp = match shared.provider.chat(&req).await {
            Ok(r) => r,
            Err(e) => return format!("Could not finish: the model failed ({e})."),
        };
        if resp.tool_calls.is_empty() {
            let text = resp.content.trim();
            return if text.is_empty() {
                format!("Reported nothing. Last step: {last_tool}")
            } else {
                text.chars().take(REPORT_CHARS).collect()
            };
        }
        messages.push(Message::assistant_with_tools(resp.content.clone(), resp.tool_calls.clone()));
        for call in &resp.tool_calls {
            let name = call.function.name.as_str();
            let args = crate::parse_tool_args(&call.function.arguments);
            let (tool, deny_pat, deny_cfg) = {
                let reg = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner());
                (reg.get(name), reg.deny_match(name).map(ToString::to_string), reg.deny_config().cloned())
            };
            let out = if name == "helpers" {
                "error: a helper cannot start helpers; do this part yourself.".to_string()
            } else if let Some(pat) = deny_pat {
                format!("error: denied: tool '{name}' is switched off by deny pattern '{pat}'")
            } else if let Some(why) = deny::check_call(name, &args, deny_cfg.as_ref())
                .or_else(|| egress::inspect(name, &args, deny_cfg.as_ref()))
            {
                format!("error: denied: {why}")
            } else if let Some(t) = tool {
                match checkpoints::call_tracked(t.as_ref(), args.clone(), &ctx).await {
                    Ok(o) => o.text,
                    Err(e) => format!("error: {e}"),
                }
            } else {
                format!("error: '{name}' is not a helper's tool; do this part with the tools you have")
            };
            crate::audit_call(
                &shared,
                &format!("helper#{lead}"),
                name,
                &call.function.arguments,
                !out.starts_with("error"),
            );
            last_tool = format!("{name}: {}", out.chars().take(120).collect::<String>());
            messages.push(Message::tool(call.id.clone(), out));
        }
    }
    let close = ChatRequest {
        messages: {
            let mut m = messages.clone();
            m.push(Message::user("Out of steps. Report now what you found or made, and what is left."));
            m
        },
        tools: Vec::new(),
        background: true,
        ..Default::default()
    };
    match shared.provider.chat(&close).await {
        Ok(r) if !r.content.trim().is_empty() => r.content.trim().chars().take(REPORT_CHARS).collect(),
        _ => format!("Ran out of steps without a report. Last step: {last_tool}"),
    }
}
