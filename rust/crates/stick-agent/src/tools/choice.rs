//! `ask_buttons`: a question with two to four short answers he can tap, in
//! place of making him type one. His tap comes back as his own reply.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::types::Button;
use stick_core::{AccessMode, Channel, OutboundMessage, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

const LIVES_FOR: Duration = Duration::from_secs(24 * 60 * 60);

fn picks() -> &'static Mutex<HashMap<String, (Vec<String>, Instant)>> {
    static PICKS: OnceLock<Mutex<HashMap<String, (Vec<String>, Instant)>>> = OnceLock::new();
    PICKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The answer a tap on `data` ("pick:<token>:<n>") picked, once; `None` for
/// a question that has passed or a tap on something else.
pub(crate) fn resolve(data: &str) -> Option<String> {
    let rest = data.strip_prefix("pick:")?;
    let (token, n) = rest.split_once(':')?;
    let n: usize = n.parse().ok()?;
    let mut g = picks().lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|_, (_, at)| at.elapsed() < LIVES_FOR);
    let (options, _) = g.remove(token)?;
    options.get(n).cloned()
}

pub(crate) struct AskButtonsTool {
    channel: Arc<dyn Channel>,
}

impl AskButtonsTool {
    pub(crate) fn new(channel: Arc<dyn Channel>) -> Self {
        Self { channel }
    }
}

#[async_trait]
impl Tool for AskButtonsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_buttons".to_string(),
            description: "Ask him a question with 2 to 4 short answers (a few words each) as buttons he can tap, instead of making him type. His tap comes back to you as his reply. Use it when the next step needs his pick; the question itself is the message, so add nothing after it this turn.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string"},
                    "options": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 4}
                },
                "required": ["question", "options"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::ReadOnly
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if ctx.is_worker {
            return Ok(ToolOutput::err("error: only the chat can ask him with buttons."));
        }
        let question = args.get("question").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let options: Vec<String> = args
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
            })
            .unwrap_or_default();
        if question.is_empty() || !(2..=4).contains(&options.len()) {
            return Ok(ToolOutput::err("error: a question and 2 to 4 answers are needed."));
        }
        if let Some(long) = options.iter().find(|o| o.chars().count() > 40) {
            return Ok(ToolOutput::err(format!(
                "error: \"{long}\" is too long for a button; keep each answer to a few words."
            )));
        }
        let token = stick_safety::crypto::random_hex(6).map_err(|e| ToolError::Failed(e.to_string()))?;
        let buttons = options
            .iter()
            .enumerate()
            .map(|(i, o)| Button { label: o.clone(), callback_data: format!("pick:{token}:{i}") })
            .collect();
        let msg =
            OutboundMessage { chat_id: ctx.chat_id, text: question, reply_to: None, thread_id: ctx.thread_id, buttons };
        picks().lock().unwrap_or_else(|e| e.into_inner()).insert(token, (options, Instant::now()));
        match self.channel.send(&msg).await {
            Ok(_) => {
                Ok(ToolOutput::ok("Asked with buttons. His tap comes back as his reply; say nothing more this turn."))
            }
            Err(e) => Ok(ToolOutput::err(format!("error: could not send the question: {e}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_tap_picks_its_answer_once() {
        super::picks().lock().unwrap().insert(
            "abc".to_string(),
            (vec!["Tonight".to_string(), "Tomorrow".to_string()], std::time::Instant::now()),
        );
        assert_eq!(super::resolve("pick:abc:1").as_deref(), Some("Tomorrow"));
        assert_eq!(super::resolve("pick:abc:0"), None, "one tap per question");
        assert_eq!(super::resolve("pick:zzz:0"), None);
        assert_eq!(super::resolve("ap:1:y"), None);
    }
}
