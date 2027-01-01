//! Claude through its own API (the official SDK), so that its prompt cache
//! and its tool use work as they are meant to. Everything around the call,
//! failover, pacing and budgets, is the same as for any other provider.
//!
//! The conversation arrives in the OpenAI shape every other provider takes and
//! is rewritten here. Claude's reply to a tool step carries blocks, thinking
//! among them, that go back with the tool results; they are kept here, under
//! the first tool call's id, so nothing else has to know. Claude refuses such
//! a block if anything sent before it has changed since, and Stick does trim
//! and summarise old messages, so each is kept with what preceded it.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, Once};
use std::time::Duration;

use anthropic::types::messages::MessageCreateParams;
use anthropic::Client;
use serde_json::{json, Value};
use stick_core::config::ProviderConfig;
use stick_core::types::ToolCallFunction;
use stick_core::{ChatRequest, ChatResponse, ToolCall, Usage};

/// Tool steps whose blocks are remembered.
const KEPT: usize = 64;
/// Thinking counts against the reply's limit, so a small one cuts answers off.
const LEAST_TOKENS: u32 = 8_000;
/// The window of a current Claude when the config names none.
pub(crate) const WINDOW: usize = 200_000;

/// The models Anthropic retries on another when one declines a request.
const RETRIED: [&str; 5] =
    ["claude-opus-5", "claude-sonnet-5-5", "claude-sonnet-5-6", "claude-fable-5-1", "claude-fable-5-2"];
const RETRY_BETA: &str = "server-side-fallback-2026-07-01";

fn anthropic_itself(p: &ProviderConfig) -> bool {
    p.base_url.split("//").nth(1).unwrap_or("").split(['/', ':']).next() == Some("api.anthropic.com")
}

/// Whether this entry is spoken to in Claude's own protocol.
pub(crate) fn speaks(p: &ProviderConfig) -> bool {
    p.auth_style.trim().eq_ignore_ascii_case("anthropic") || anthropic_itself(p)
}

/// What went wrong, in the terms the chain already acts on.
pub(crate) enum Failed {
    /// The service answered with an error status.
    Status { status: u16, body: String, retry_after: f64 },
    /// It could not be reached, or stopped part way.
    Transport(String),
    /// It answered with something unusable.
    Odd(String),
}

#[derive(Default)]
pub(crate) struct Claude {
    clients: Mutex<HashMap<(String, String), Client>>,
    kept: Mutex<VecDeque<Kept>>,
}

/// What Claude said in one tool step.
struct Kept {
    call_id: String,
    /// The request it answered, as [`mark`] has it.
    after: u64,
    blocks: Value,
}

impl Claude {
    fn client(&self, p: &ProviderConfig, key: &str) -> Result<Client, Failed> {
        static TLS: Once = Once::new();
        // ring, which the rest of Stick already uses. The other choice brings a
        // second crypto library that has to be compiled on the server.
        #[allow(deprecated)]
        TLS.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        // The SDK adds /v1 itself; he may have written it as for other providers.
        let base = p.base_url.trim_end_matches('/').trim_end_matches("/v1").to_string();
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        let id = (base.clone(), key.to_string());
        if let Some(client) = clients.get(&id) {
            return Ok(client.clone());
        }
        let mut builder = Client::builder().api_key(key).base_url(base).max_retries(0);
        // A gateway may not know the beta, so only the service itself gets it.
        if anthropic_itself(p) {
            builder = builder.default_header("anthropic-beta", RETRY_BETA);
        }
        for (name, value) in &p.extra_headers {
            builder = builder.default_header(name.clone(), value.clone());
        }
        let client = builder.build().map_err(|e| Failed::Odd(e.to_string()))?;
        clients.insert(id, client.clone());
        Ok(client)
    }

    fn blocks_for(&self, call_id: &str, after: u64) -> Option<Value> {
        let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.iter().rev().find(|k| k.call_id == call_id && k.after == after).map(|k| k.blocks.clone())
    }

    fn keep(&self, call_id: String, after: u64, blocks: Value) {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.push_back(Kept { call_id, after, blocks });
        while kept.len() > KEPT {
            kept.pop_front();
        }
    }

    /// The body of the request. `wire` is the conversation in OpenAI's shape.
    fn body(&self, p: &ProviderConfig, req: &ChatRequest, wire: &[Value], max_tokens: u32, replay: bool) -> Value {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.parameters }))
            .collect();
        let mut system: Vec<Value> = Vec::new();
        let mut turns: Vec<(&str, Vec<Value>)> = Vec::new();
        for m in wire {
            let role = m["role"].as_str().unwrap_or("user");
            match role {
                "system" if turns.is_empty() => system.extend(text_block(m["content"].as_str())),
                // A later note goes where it was said, so that what came before
                // it stays as it was: the cache and thinking both need that.
                "system" => {
                    let note = m["content"].as_str().map(|t| format!("[A note from Stick, not from him]\n{t}"));
                    add(&mut turns, "user", text_block(note.as_deref()));
                }
                "tool" => add(
                    &mut turns,
                    "user",
                    Some(json!({
                        "type": "tool_result",
                        "tool_use_id": m["tool_call_id"],
                        "content": m["content"].as_str().unwrap_or(""),
                    })),
                ),
                "assistant" => {
                    let calls = m["tool_calls"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                    let saved = calls
                        .first()
                        .filter(|_| replay)
                        .and_then(|c| c["id"].as_str())
                        .and_then(|id| self.blocks_for(id, mark(&system, &tools, &turns)));
                    if let Some(Value::Array(blocks)) = saved {
                        for block in blocks {
                            add(&mut turns, "assistant", Some(block));
                        }
                        continue;
                    }
                    add(&mut turns, "assistant", text_block(m["content"].as_str()));
                    for c in calls {
                        let input: Value = c["function"]["arguments"]
                            .as_str()
                            .and_then(|a| serde_json::from_str(a).ok())
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({}));
                        add(
                            &mut turns,
                            "assistant",
                            Some(json!({
                                "type": "tool_use",
                                "id": c["id"],
                                "name": c["function"]["name"],
                                "input": input,
                            })),
                        );
                    }
                }
                _ => match m["content"].as_array() {
                    Some(parts) => {
                        for part in parts {
                            let block = match part["image_url"]["url"].as_str() {
                                Some(url) => image_block(url),
                                None => text_block(part["text"].as_str()),
                            };
                            add(&mut turns, "user", block);
                        }
                    }
                    None => add(&mut turns, "user", text_block(m["content"].as_str())),
                },
            }
        }
        if turns.first().map_or(true, |t| t.0 != "user") {
            turns.insert(0, ("user", text_block(Some("(Earlier conversation.)")).into_iter().collect()));
        }

        // The tools and the instructions are the same from step to step, and
        // the tools from turn to turn too: both are marked to be cached, and so
        // is the end of the conversation.
        let cache = json!({ "type": "ephemeral" });
        if let Some(last) = system.last_mut() {
            last["cache_control"] = cache.clone();
        }
        let messages: Vec<Value> =
            turns.into_iter().map(|(role, content)| json!({ "role": role, "content": content })).collect();
        let mut body = json!({
            "model": p.model,
            "max_tokens": max_tokens.max(LEAST_TOKENS),
            "messages": messages,
            "cache_control": cache,
        });
        if !system.is_empty() {
            body["system"] = Value::Array(system);
        }
        if anthropic_itself(p) && RETRIED.iter().any(|m| p.model.starts_with(m)) {
            body["fallbacks"] = json!("default");
        }
        if !tools.is_empty() {
            let mut tools = tools;
            if let Some(last) = tools.last_mut() {
                last["cache_control"] = cache;
            }
            body["tools"] = Value::Array(tools);
            body["tool_choice"] = json!({ "type": "auto" });
        }
        // Effort is sent only for an entry that lists the levels it takes. No
        // thinking setting and no temperature: current models refuse them.
        if !p.reasoning_levels.is_empty() {
            let asked = req.reasoning_level.as_deref().or(req.light.then_some("low"));
            let effort = asked.map(|l| if matches!(l, "none" | "minimal") { "low" } else { l });
            if let Some(effort) = effort.filter(|e| p.reasoning_levels.iter().any(|l| l == e)) {
                body["output_config"] = json!({ "effort": effort });
            }
        }
        body
    }

    pub(crate) async fn call(
        &self,
        p: &ProviderConfig,
        key: &str,
        req: &ChatRequest,
        wire: &[Value],
        max_tokens: u32,
        started: impl Fn() + Send,
    ) -> Result<ChatResponse, Failed> {
        let client = self.client(p, key)?;
        let mut replay = true;
        loop {
            let body = self.body(p, req, wire, max_tokens, replay);
            let sent = mark_body(&body);
            let params: MessageCreateParams =
                serde_json::from_value(body).map_err(|e| Failed::Odd(format!("request: {e}")))?;
            let answer = async {
                let stream = client.messages().create_stream(params).accumulate().await?;
                started();
                Ok::<_, anthropic::Error>(stream.final_message().await?)
            };
            let answer = tokio::time::timeout(Duration::from_secs(p.timeout + 30), answer)
                .await
                .map_err(|_| Failed::Transport(format!("no whole answer in {}s", p.timeout)))?;
            match answer {
                Ok(message) => {
                    let message = serde_json::to_value(&message).map_err(|e| Failed::Odd(e.to_string()))?;
                    return self.read(p, sent, &message);
                }
                Err(e) => {
                    let failed = failed(e);
                    // If it will not take its own blocks back, send them without
                    // and let it think again.
                    if replay
                        && matches!(&failed, Failed::Status { status: 400, body, .. } if body.contains("thinking"))
                    {
                        replay = false;
                        continue;
                    }
                    return Err(failed);
                }
            }
        }
    }

    /// A finished message as the chain's kind of reply.
    fn read(&self, p: &ProviderConfig, sent: u64, message: &Value) -> Result<ChatResponse, Failed> {
        let stop = message["stop_reason"].as_str().unwrap_or("");
        if stop == "refusal" {
            return Err(Failed::Odd("the model declined this request".to_string()));
        }
        // Where another model took over, the thinking and calls ahead of that
        // point belong to the one that declined, and are dropped.
        let all = message["content"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let took_over = all.iter().rposition(|b| b["type"] == "fallback").unwrap_or(0);
        let blocks: Vec<Value> = all
            .iter()
            .enumerate()
            .filter(|(i, b)| *i >= took_over || !matches!(b["type"].as_str(), Some("thinking" | "tool_use")))
            .map(|(_, b)| b.clone())
            .collect();
        let of = |kind: &'static str| blocks.iter().filter(move |b| b["type"] == kind);
        let content: String = of("text").filter_map(|b| b["text"].as_str()).collect();
        let thought: String = of("thinking").filter_map(|b| b["thinking"].as_str()).collect();
        // A call cut off part way has arguments that cannot be trusted.
        let tool_calls: Vec<ToolCall> = if stop == "tool_use" {
            of("tool_use")
                .map(|b| ToolCall {
                    id: b["id"].as_str().unwrap_or("").to_string(),
                    kind: "function".to_string(),
                    extra_content: None,
                    function: ToolCallFunction {
                        name: b["name"].as_str().unwrap_or("").to_string(),
                        arguments: b["input"].to_string(),
                    },
                })
                .collect()
        } else {
            Vec::new()
        };
        if let Some(first) = tool_calls.first() {
            self.keep(first.id.clone(), sent, Value::Array(blocks));
        }
        let count = |name: &str| message["usage"][name].as_u64().unwrap_or(0);
        let prompt = count("input_tokens") + count("cache_creation_input_tokens") + count("cache_read_input_tokens");
        let completion = count("output_tokens");
        Ok(ChatResponse {
            content,
            tool_calls,
            truncated: matches!(stop, "max_tokens" | "model_context_window_exceeded"),
            usage: Usage {
                prompt_tokens: prompt,
                completion_tokens: completion,
                total_tokens: prompt + completion,
                cached_tokens: count("cache_read_input_tokens"),
            },
            reasoning: (!thought.is_empty()).then_some(thought),
            provider: p.name.clone(),
            model: message["model"].as_str().unwrap_or(&p.model).to_string(),
        })
    }
}

/// Everything that precedes a turn, reduced to a number. Cache markers are
/// left out: they move without changing what was said.
fn mark(system: &[Value], tools: &[Value], turns: &[(&str, Vec<Value>)]) -> u64 {
    fn feed(hasher: &mut DefaultHasher, value: &Value) {
        let mut value = value.clone();
        if let Some(map) = value.as_object_mut() {
            map.remove("cache_control");
        }
        value.to_string().hash(hasher);
    }
    let mut hasher = DefaultHasher::new();
    system.iter().for_each(|v| feed(&mut hasher, v));
    "tools".hash(&mut hasher);
    tools.iter().for_each(|v| feed(&mut hasher, v));
    for (role, content) in turns {
        role.hash(&mut hasher);
        content.iter().for_each(|v| feed(&mut hasher, v));
    }
    hasher.finish()
}

/// [`mark`] of a whole request: what a reply to it follows.
fn mark_body(body: &Value) -> u64 {
    let list = |name: &str| body[name].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let turns: Vec<(&str, Vec<Value>)> = list("messages")
        .iter()
        .map(|m| (m["role"].as_str().unwrap_or(""), m["content"].as_array().cloned().unwrap_or_default()))
        .collect();
    mark(list("system"), list("tools"), &turns)
}

fn failed(error: anthropic::Error) -> Failed {
    match error {
        anthropic::Error::Api(e) => Failed::Status {
            status: e.status().as_u16(),
            retry_after: e.retry_after().map_or(0.0, |d| d.as_secs_f64()),
            body: e.to_string(),
        },
        // An error sent inside a stream that had begun.
        anthropic::Error::Event(e) => {
            let text = e.to_string();
            let status = if text.contains("rate_limit") {
                429
            } else if text.contains("overloaded") {
                529
            } else {
                500
            };
            Failed::Status { status, retry_after: e.retry_after().map_or(0.0, |d| d.as_secs_f64()), body: text }
        }
        e @ (anthropic::Error::Timeout(_) | anthropic::Error::Connection(_)) => Failed::Transport(e.to_string()),
        other => Failed::Odd(other.to_string()),
    }
}

fn text_block(text: Option<&str>) -> Option<Value> {
    // The API refuses an empty text block.
    text.filter(|t| !t.trim().is_empty()).map(|t| json!({ "type": "text", "text": t }))
}

fn image_block(url: &str) -> Option<Value> {
    let (kind, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    Some(json!({ "type": "image", "source": { "type": "base64", "media_type": kind, "data": data } }))
}

/// Puts `block` at the end of the conversation, in `role`'s turn. Tool results
/// go ahead of anything else in their turn, as the API requires.
fn add<'a>(turns: &mut Vec<(&'a str, Vec<Value>)>, role: &'a str, block: Option<Value>) {
    let Some(block) = block else { return };
    if turns.last().map_or(true, |t| t.0 != role) {
        turns.push((role, Vec::new()));
    }
    let Some((_, content)) = turns.last_mut() else { return };
    if block["type"] == "tool_result" {
        let at = content.iter().take_while(|b| b["type"] == "tool_result").count();
        content.insert(at, block);
    } else {
        content.push(block);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};

    use serde_json::{json, Value};
    use stick_core::config::ProviderConfig;
    use stick_core::env::MapEnv;
    use stick_core::{ChatRequest, FakeClock, Message, Provider, ProviderError, ToolSpec};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::ProviderChain;

    /// Answers each request with the next of `replies` and keeps what was sent.
    async fn claude_like(replies: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let kept = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut replies = VecDeque::from(replies);
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let mut piece = [0u8; 8192];
                let (head, body) = loop {
                    let n = sock.read(&mut piece).await.unwrap_or(0);
                    raw.extend_from_slice(&piece[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length: usize = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok())
                            .unwrap_or(0);
                        if body.len() >= length || n == 0 {
                            break (head.to_string(), body.to_string());
                        }
                    }
                    if n == 0 {
                        break (text, String::new());
                    }
                };
                kept.lock().unwrap().push((head, serde_json::from_str(&body).unwrap_or(Value::Null)));
                let (status, reply) = replies.pop_front().unwrap_or((500, "{}".to_string()));
                let kind = if status == 200 { "text/event-stream" } else { "application/json" };
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\nretry-after: 7\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(out.as_bytes()).await;
            }
        });
        (url, seen)
    }

    /// A reply in the stream's events.
    fn streamed(blocks: &[Value], stop: &str) -> String {
        let mut out = String::new();
        let mut event = |kind: &str, mut data: Value| {
            data["type"] = json!(kind);
            out.push_str(&format!("event: {kind}\ndata: {data}\n\n"));
        };
        event(
            "message_start",
            json!({"message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-6",
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 10, "cache_read_input_tokens": 90, "cache_creation_input_tokens": 0, "output_tokens": 1}}}),
        );
        for (index, block) in blocks.iter().enumerate() {
            let (start, delta) = match block["type"].as_str().unwrap() {
                "text" => (json!({"type": "text", "text": ""}), json!({"type": "text_delta", "text": block["text"]})),
                "thinking" => (
                    json!({"type": "thinking", "thinking": "", "signature": block["signature"]}),
                    json!({"type": "thinking_delta", "thinking": block["thinking"]}),
                ),
                "fallback" => (block.clone(), Value::Null),
                _ => (
                    json!({"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}),
                    json!({"type": "input_json_delta", "partial_json": block["input"].to_string()}),
                ),
            };
            event("content_block_start", json!({"index": index, "content_block": start}));
            if !delta.is_null() {
                event("content_block_delta", json!({"index": index, "delta": delta}));
            }
            event("content_block_stop", json!({"index": index}));
        }
        event(
            "message_delta",
            json!({"delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 5}}),
        );
        event("message_stop", json!({}));
        out
    }

    fn chain(url: &str) -> ProviderChain {
        let entry = ProviderConfig {
            name: "claude".to_string(),
            base_url: url.to_string(),
            api_key_env: "KEY".to_string(),
            model: "claude-opus-5-6".to_string(),
            max_tokens: 256,
            vision: true,
            cooldown_429: 60,
            cooldown_5xx: 30,
            timeout: 10,
            first_byte_timeout: 5,
            light: false,
            rpm: 0,
            tpm: 0,
            rpd: 0,
            tpd: 0,
            price_in: 0.0,
            price_out: 0.0,
            price_from_catalog: true,
            keyless: false,
            context: 0,
            max_inflight: 0,
            account: String::new(),
            enabled: true,
            reasoning_levels: vec![],
            catalog: false,
            auth_style: "anthropic".to_string(),
            extra_headers: BTreeMap::new(),
            models: vec![],
        };
        let env = Arc::new(MapEnv::from_pairs([("KEY", "sk-ant-test-1234567890")]));
        ProviderChain::new(vec![entry], BTreeMap::new(), env, Arc::new(FakeClock::new(1_700_000_000.0)), None).unwrap()
    }

    fn ask(messages: Vec<Message>) -> ChatRequest {
        ChatRequest {
            messages,
            tools: vec![ToolSpec {
                name: "weather".to_string(),
                description: "The weather in a town.".to_string(),
                parameters: json!({"type": "object", "properties": {"town": {"type": "string"}}}),
            }],
            ..ChatRequest::default()
        }
    }

    #[test]
    fn anthropic_is_asked_to_retry_a_declined_request_on_another_model() {
        let mut entry = chain("http://127.0.0.1:9").providers[0].clone();
        let claude = chain("http://127.0.0.1:9");
        let body = |p: &ProviderConfig| claude.claude.body(p, &ask(Vec::new()), &[], 100, true);
        assert!(body(&entry).get("fallbacks").is_none(), "a gateway is left alone");
        entry.base_url = "https://api.anthropic.com".to_string();
        assert_eq!(body(&entry)["fallbacks"], "default");
        entry.model = "claude-haiku-5-5".to_string();
        assert!(body(&entry).get("fallbacks").is_none());
    }

    #[tokio::test]
    async fn what_the_declining_model_began_is_not_run() {
        let blocks = [
            json!({"type": "tool_use", "id": "toolu_0", "name": "weather", "input": {}}),
            json!({"type": "fallback", "from": {"model": "claude-opus-5-6"}, "to": {"model": "claude-opus-4-8"}}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "weather", "input": {}}),
        ];
        let (url, seen) = claude_like(vec![
            (200, streamed(&blocks, "tool_use")),
            (200, streamed(&[json!({"type": "text", "text": "Fine."})], "end_turn")),
        ])
        .await;
        let chain = chain(&url);
        let mut talk = vec![Message::user("Weather?")];
        let first = chain.chat(&ask(talk.clone())).await.unwrap();
        assert_eq!(first.tool_calls.len(), 1);
        assert_eq!(first.tool_calls[0].id, "toolu_1");
        let mut step = Message::assistant("");
        step.tool_calls = first.tool_calls;
        talk.push(step);
        talk.push(Message::tool("toolu_1", "31 C"));
        chain.chat(&ask(talk)).await.unwrap();
        let seen = seen.lock().unwrap();
        let back = &seen[1].1["messages"][1]["content"];
        assert_eq!(back[0]["type"], "fallback");
        assert_eq!(back[1]["id"], "toolu_1");
    }

    #[test]
    fn a_picture_is_sent_as_claude_takes_it() {
        let wire = vec![json!({"role": "user", "content": [
            {"type": "text", "text": "what is this?"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBOR"}},
        ]})];
        let chain = chain("http://127.0.0.1:9");
        let body = chain.claude.body(&chain.providers[0], &ask(Vec::new()), &wire, 100, true);
        let parts = &body["messages"][0]["content"];
        assert_eq!(parts[1]["source"]["media_type"], "image/png");
        assert_eq!(parts[1]["source"]["data"], "iVBOR");
        assert_eq!(body["max_tokens"], 8_000);
    }

    #[tokio::test]
    async fn a_tool_step_goes_back_to_claude_with_its_thinking() {
        let blocks = [
            json!({"type": "thinking", "thinking": "Look it up.", "signature": "sig-1"}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "weather", "input": {"town": "Pune"}}),
        ];
        let (url, seen) = claude_like(vec![
            (200, streamed(&blocks, "tool_use")),
            (200, streamed(&[json!({"type": "text", "text": "Warm."})], "end_turn")),
        ])
        .await;
        let chain = chain(&url);
        assert_eq!(chain.context_window(), 200_000);

        let mut talk = vec![Message::system("Be brief."), Message::user("Weather in Pune?")];
        let first = chain.chat(&ask(talk.clone())).await.unwrap();
        assert_eq!(first.tool_calls[0].function.name, "weather");
        assert_eq!(first.tool_calls[0].function.arguments, r#"{"town":"Pune"}"#);
        assert_eq!(first.usage.prompt_tokens, 100);
        // What Claude read from its prompt cache is kept apart.
        assert_eq!(first.usage.cached_tokens, 90);

        let mut step = Message::assistant("");
        step.tool_calls = first.tool_calls.clone();
        talk.push(step);
        talk.push(Message::tool("toolu_1", "31 C"));
        talk.push(Message::system("One more step is allowed."));
        let second = chain.chat(&ask(talk)).await.unwrap();
        assert_eq!(second.content, "Warm.");

        let seen = seen.lock().unwrap();
        let (head, one) = &seen[0];
        assert!(
            head.starts_with("POST /v1/messages")
                && head.to_ascii_lowercase().contains("authorization: bearer sk-ant-test"),
            "{head}"
        );
        assert_eq!(one["system"][0]["text"], "Be brief.");
        assert_eq!(one["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(one["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(one["tools"][0]["cache_control"]["type"], "ephemeral");
        assert!(one.get("temperature").is_none() && one.get("thinking").is_none(), "{one}");

        let two = &seen[1].1["messages"];
        assert_eq!(two[1]["content"][0]["type"], "thinking");
        assert_eq!(two[1]["content"][0]["signature"], "sig-1");
        assert_eq!(two[1]["content"][1]["id"], "toolu_1");
        // The result comes first in its turn, the later note after it.
        assert_eq!(two[2]["content"][0]["type"], "tool_result");
        assert!(two[2]["content"][1]["text"].as_str().unwrap().contains("One more step"));
    }

    #[tokio::test]
    async fn thinking_is_not_replayed_after_what_preceded_it_changed() {
        let blocks = [
            json!({"type": "thinking", "thinking": "Look.", "signature": "sig-1"}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "weather", "input": {}}),
        ];
        let (url, seen) = claude_like(vec![
            (200, streamed(&blocks, "tool_use")),
            (200, streamed(&[json!({"type": "text", "text": "Fine."})], "end_turn")),
        ])
        .await;
        let chain = chain(&url);
        let first = chain.chat(&ask(vec![Message::user("Weather?")])).await.unwrap();
        let mut step = Message::assistant("");
        step.tool_calls = first.tool_calls;
        // The question has since been folded into a summary.
        let talk = vec![Message::user("(summary of earlier talk)"), step, Message::tool("toolu_1", "31 C")];
        chain.chat(&ask(talk)).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1].1["messages"][1]["content"][0]["type"], "tool_use");
    }

    #[tokio::test]
    async fn thinking_it_will_not_take_back_is_left_out_and_sent_again() {
        let blocks = [
            json!({"type": "thinking", "thinking": "Look.", "signature": "sig-1"}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "weather", "input": {}}),
        ];
        let refusal = json!({"type": "error", "error": {"type": "invalid_request_error", "message": "thinking blocks cannot be modified"}});
        let (url, seen) = claude_like(vec![
            (200, streamed(&blocks, "tool_use")),
            (400, refusal.to_string()),
            (200, streamed(&[json!({"type": "text", "text": "Fine."})], "end_turn")),
        ])
        .await;
        let chain = chain(&url);
        let mut talk = vec![Message::user("Weather?")];
        let first = chain.chat(&ask(talk.clone())).await.unwrap();
        let mut step = Message::assistant("");
        step.tool_calls = first.tool_calls;
        talk.push(step);
        talk.push(Message::tool("toolu_1", "31 C"));
        assert_eq!(chain.chat(&ask(talk)).await.unwrap().content, "Fine.");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[2].1["messages"][1]["content"][0]["type"], "tool_use");
    }

    #[tokio::test]
    async fn a_busy_or_declining_claude_is_an_error_the_chain_acts_on() {
        let busy = json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}});
        let (url, _) = claude_like(vec![(429, busy.to_string())]).await;
        let err = chain(&url).chat(&ask(vec![Message::user("hi")])).await.unwrap_err();
        assert!(matches!(err, ProviderError::AllDown { retry_after_secs, .. } if retry_after_secs >= 7.0), "{err:?}");

        let (url, _) = claude_like(vec![(200, streamed(&[json!({"type": "text", "text": "No."})], "refusal"))]).await;
        let err = chain(&url).chat(&ask(vec![Message::user("hi")])).await.unwrap_err();
        assert!(err.to_string().contains("declined"), "{err}");
    }
}
