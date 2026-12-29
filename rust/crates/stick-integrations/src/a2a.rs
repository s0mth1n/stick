//! Talking to other agents over the Agent2Agent (A2A) protocol: Stick reads
//! an agent's card, sends it a message and brings back its answer.
//!
//! Only agents he lists in `agents:` are reached. Both the v0.3 wire shape
//! (`message/send`, parts with `kind`) and v1.0 (`SendMessage`, parts by
//! member, `TASK_STATE_*`) are read; v0.3 is tried first because most
//! servers speak it, and v1.0 when the server does not know that method.
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentPeer {
    pub name: String,
    /// The agent's base address; its card is at `/.well-known/agent-card.json`.
    pub url: String,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentAnswer {
    pub state: String,
    pub text: String,
    pub task_id: Option<String>,
}

/// The card's own address for messages, if it gives one; else the base.
pub fn endpoint_from_card(base: &str, card: &Value) -> String {
    let from_card = card
        .get("url")
        .and_then(Value::as_str)
        .or_else(|| {
            card.get("supportedInterfaces")
                .or_else(|| card.get("additionalInterfaces"))
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find_map(|i| i.get("url").and_then(Value::as_str)))
        })
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
    from_card.unwrap_or(base).to_string()
}

/// "TASK_STATE_INPUT_REQUIRED" and "input-required" both read as the latter.
pub fn norm_state(s: &str) -> String {
    s.trim().trim_start_matches("TASK_STATE_").to_ascii_lowercase().replace('_', "-")
}

fn texts_in(parts: Option<&Value>, out: &mut Vec<String>) {
    for p in parts.and_then(Value::as_array).into_iter().flatten() {
        let is_text = p.get("kind").and_then(Value::as_str).map_or(true, |k| k == "text");
        if let (true, Some(t)) = (is_text, p.get("text").and_then(Value::as_str)) {
            if !t.trim().is_empty() {
                out.push(t.trim().to_string());
            }
        }
    }
}

/// Read a `result` that is a message or a task, in either version.
pub fn read_result(result: &Value) -> AgentAnswer {
    let result = result.get("task").or_else(|| result.get("message")).unwrap_or(result);
    let mut text = Vec::new();
    let is_task = result.get("status").is_some() || result.get("artifacts").is_some();
    if is_task {
        for a in result.get("artifacts").and_then(Value::as_array).into_iter().flatten() {
            texts_in(a.get("parts"), &mut text);
        }
        if text.is_empty() {
            texts_in(result.pointer("/status/message/parts"), &mut text);
        }
        if text.is_empty() {
            // The agent's last word in the history.
            if let Some(last) = result.get("history").and_then(Value::as_array).and_then(|h| {
                h.iter()
                    .rev()
                    .find(|m| matches!(m.get("role").and_then(Value::as_str), Some("agent") | Some("ROLE_AGENT")))
            }) {
                texts_in(last.get("parts"), &mut text);
            }
        }
        AgentAnswer {
            state: norm_state(result.pointer("/status/state").and_then(Value::as_str).unwrap_or("completed")),
            text: text.join("\n\n"),
            task_id: result.get("id").and_then(Value::as_str).map(str::to_string),
        }
    } else {
        texts_in(result.get("parts"), &mut text);
        AgentAnswer { state: "completed".to_string(), text: text.join("\n\n"), task_id: None }
    }
}

fn message_v03(text: &str, id: &str) -> Value {
    json!({"message": {"role": "user", "kind": "message", "messageId": id, "parts": [{"kind": "text", "text": text}]}})
}

fn message_v1(text: &str, id: &str) -> Value {
    json!({"message": {"role": "ROLE_USER", "messageId": id, "parts": [{"text": text, "mediaType": "text/plain"}]}})
}

pub struct A2aClient {
    http: reqwest::Client,
}

impl Default for A2aClient {
    fn default() -> Self {
        Self::new()
    }
}

impl A2aClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { http }
    }

    async fn post(&self, peer: &AgentPeer, url: &str, method: &str, params: Value, v1: bool) -> Result<Value, String> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut req = self.http.post(url).json(&body);
        if v1 {
            req = req.header("A2A-Version", "1.0");
        }
        if !peer.token.is_empty() {
            req = req.bearer_auth(&peer.token);
        }
        let resp = req.send().await.map_err(|e| format!("{} did not answer: {e}", peer.name))?;
        let status = resp.status();
        let v: Value = resp.json().await.map_err(|_| format!("{} answered HTTP {status} with no JSON", peer.name))?;
        if let Some(err) = v.get("error") {
            let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
            let msg = err.get("message").and_then(Value::as_str).unwrap_or("");
            return Err(format!("rpc {code}: {msg}"));
        }
        v.get("result").cloned().ok_or_else(|| format!("{} answered HTTP {status} with no result", peer.name))
    }

    /// The agent's card: who it is and what it can do.
    pub async fn card(&self, peer: &AgentPeer) -> Result<Value, String> {
        let base = peer.url.trim_end_matches('/');
        for path in ["/.well-known/agent-card.json", "/.well-known/agent.json"] {
            let mut req = self.http.get(format!("{base}{path}"));
            if !peer.token.is_empty() {
                req = req.bearer_auth(&peer.token);
            }
            if let Ok(r) = req.send().await {
                if r.status().is_success() {
                    if let Ok(v) = r.json::<Value>().await {
                        return Ok(v);
                    }
                }
            }
        }
        Err(format!("{} has no agent card at {base}", peer.name))
    }

    /// Send one message and wait (up to `wait`) for the answer.
    pub async fn ask(&self, peer: &AgentPeer, text: &str, wait: Duration) -> Result<AgentAnswer, String> {
        let card = self.card(peer).await.unwrap_or(Value::Null);
        let url = endpoint_from_card(&peer.url, &card);
        let id = format!(
            "stick-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        );
        let (result, v1) = match self.post(peer, &url, "message/send", message_v03(text, &id), false).await {
            Ok(r) => (r, false),
            Err(e) if e.starts_with("rpc -32601") => {
                (self.post(peer, &url, "SendMessage", message_v1(text, &id), true).await?, true)
            }
            Err(e) => return Err(e),
        };
        let mut answer = read_result(&result);
        let started = std::time::Instant::now();
        while matches!(answer.state.as_str(), "submitted" | "working") && started.elapsed() < wait {
            let Some(task_id) = answer.task_id.clone() else { break };
            tokio::time::sleep(Duration::from_secs(2)).await;
            let method = if v1 { "GetTask" } else { "tasks/get" };
            let params = if v1 { json!({"id": task_id}) } else { json!({"id": task_id}) };
            answer = read_result(&self.post(peer, &url, method, params, v1).await?);
        }
        Ok(answer)
    }
}

/// The words of an incoming message, in either version's part shape.
pub fn text_of_message(m: &Value) -> String {
    let mut out = Vec::new();
    texts_in(m.get("parts"), &mut out);
    out.join("\n")
}

/// A task holding Stick's replies: completed with them, or still working.
pub fn task_json(id: &str, replies: &[String], v1: bool) -> Value {
    let done = !replies.is_empty();
    let state = match (done, v1) {
        (true, false) => "completed",
        (false, false) => "working",
        (true, true) => "TASK_STATE_COMPLETED",
        (false, true) => "TASK_STATE_WORKING",
    };
    let parts: Vec<Value> = replies
        .iter()
        .map(|t| if v1 { json!({"text": t, "mediaType": "text/plain"}) } else { json!({"kind": "text", "text": t}) })
        .collect();
    let mut task = json!({"id": id, "contextId": "stick", "status": {"state": state}});
    if !v1 {
        task["kind"] = json!("task");
    }
    if done {
        task["artifacts"] = json!([{"artifactId": "reply", "parts": parts}]);
    }
    if v1 {
        json!({"task": task})
    } else {
        task
    }
}

/// Stick's own card, for agents that hold his app token.
pub fn stick_card(endpoint: &str) -> Value {
    json!({
        "name": "Stick",
        "description": "A personal assistant that chats, remembers, sets reminders, researches and does jobs for its owner.",
        "url": endpoint,
        "version": env!("CARGO_PKG_VERSION"),
        "protocolVersion": "0.3.0",
        "preferredTransport": "JSONRPC",
        "supportedInterfaces": [{"url": endpoint, "protocolBinding": "JSONRPC", "protocolVersion": "1.0"}],
        "capabilities": {"streaming": false, "pushNotifications": false},
        "defaultInputModes": ["text/plain"],
        "defaultOutputModes": ["text/plain"],
        "securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}},
        "security": [{"bearer": []}],
        "skills": [{"id": "chat", "name": "Ask Stick", "description": "Ask a question or hand over a job, in plain words.", "tags": ["assistant"]}]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_in_both_versions_from_messages_and_tasks() {
        let v03_task = json!({"id": "t1", "kind": "task", "status": {"state": "completed"},
            "artifacts": [{"parts": [{"kind": "text", "text": "Flights from Pune start at 4,200 rupees."}, {"kind": "data", "data": {}}]}]});
        assert_eq!(
            read_result(&v03_task),
            AgentAnswer {
                state: "completed".into(),
                text: "Flights from Pune start at 4,200 rupees.".into(),
                task_id: Some("t1".into())
            }
        );
        let v1_task = json!({"task": {"id": "t2", "status": {"state": "TASK_STATE_INPUT_REQUIRED", "message": {"role": "ROLE_AGENT", "parts": [{"text": "Which date?"}]}}}});
        let a = read_result(&v1_task);
        assert_eq!((a.state.as_str(), a.text.as_str()), ("input-required", "Which date?"));
        let msg = json!({"kind": "message", "role": "agent", "parts": [{"kind": "text", "text": "Done."}]});
        assert_eq!(read_result(&msg).text, "Done.");
        let from_history = json!({"id": "t3", "status": {"state": "working"}, "history": [
            {"role": "user", "parts": [{"kind": "text", "text": "hi"}]}, {"role": "agent", "parts": [{"kind": "text", "text": "On it"}]}]});
        assert_eq!(read_result(&from_history).text, "On it");
    }

    #[test]
    fn the_card_names_where_to_send_and_a_bad_address_is_ignored() {
        assert_eq!(
            endpoint_from_card("https://a.example", &json!({"url": "https://a.example/rpc"})),
            "https://a.example/rpc"
        );
        assert_eq!(
            endpoint_from_card(
                "https://a.example",
                &json!({"supportedInterfaces": [{"url": "https://a.example/v1", "protocolBinding": "JSONRPC"}]})
            ),
            "https://a.example/v1"
        );
        assert_eq!(
            endpoint_from_card("https://a.example", &json!({"url": "javascript:alert(1)"})),
            "https://a.example"
        );
        assert_eq!(norm_state("TASK_STATE_AUTH_REQUIRED"), "auth-required");
    }
}
