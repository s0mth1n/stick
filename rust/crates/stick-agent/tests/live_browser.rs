//! Live-style chats that browse the real web with a real Chromium, as Stick
//! does for him: a message comes in, the model calls Stick's browser tools,
//! the page is read and the answer goes back. Runs only where
//! `STICK_LIVE_BROWSER` is set (GitHub's runner, which has Chrome and the
//! internet); the dev sandbox can install neither.
//!
//! The first chat uses a scripted model, so it checks Stick's own side. The
//! second, where `STICK_LIVE_MODEL_URL` points at a real model (a small free
//! one in Ollama on the runner), lets that model choose the steps itself.

use std::fs;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use stick_agent::Agent;
use stick_core::clock::Clock;
use stick_core::env::MapEnv;
use stick_core::signals::new_soft_interrupt_queue;
use stick_core::types::{ToolCall, ToolCallFunction};
use stick_core::{
    Channel, ChannelError, ChatRequest, ChatResponse, Config, InboundEvent, InboundKind, InterruptSignal,
    OutboundMessage, Provider, ProviderError, Role, SendReceipt, Store,
};
use stick_store::SqliteStore;

#[derive(Default)]
struct Chat(Mutex<Vec<String>>);

#[async_trait]
impl Channel for Chat {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        Ok(Vec::new())
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        let mut sent = self.0.lock().unwrap();
        sent.push(msg.text.clone());
        Ok(SendReceipt {
            message_id: Some(100 + sent.len() as i64),
            ambiguous: false,
            chunks_sent: 1,
            queued_tail: false,
        })
    }
    async fn react(&self, _: i64, _: i64, _: &str) -> Result<bool, ChannelError> {
        Ok(true)
    }
    async fn answer_callback(&self, _: &str, _: &str) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn edit_message(&self, _: i64, _: i64, _: &str, _: bool) -> Result<bool, ChannelError> {
        Ok(true)
    }
    fn commit_offset(&self) {}
    fn rollback_offset(&self) {}
    fn allowed_users(&self) -> Vec<i64> {
        vec![42]
    }
    fn owner_id(&self) -> Option<i64> {
        Some(42)
    }
}

fn says(mid: i64, text: &str) -> InboundEvent {
    InboundEvent {
        update_id: mid,
        kind: InboundKind::Message,
        message_id: Some(mid),
        chat_id: 42,
        chat_type: "private".to_string(),
        chat_title: String::new(),
        from_id: 42,
        from_name: "owner".to_string(),
        text: text.to_string(),
        edited: false,
        thread_id: None,
        reply_to_mid: None,
        reply_to_bot: false,
        forwarded_from: None,
        forwarded_kind: None,
        mentioned: true,
        ts: None,
        attachment: None,
    }
}

fn agent_with(tag: &str, model_yaml: &str, model: Arc<dyn Provider>, chat: Arc<Chat>) -> (Agent, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("stick-live-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.yaml");
    fs::write(
        &path,
        format!("paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nservices:\n  browser: true\nproviders:\n{model_yaml}", dir.display()),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let agent = Agent::new(
        10,
        Arc::new(SqliteStore::open(&dir).unwrap()) as Arc<dyn Store>,
        model,
        chat as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    (agent, dir)
}

/// Opens the page, then clicks its link, then answers from what the tools
/// returned, the way a model would; keeps every request it was sent.
struct Scripted(Mutex<Vec<ChatRequest>>);

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.0.lock().unwrap().push(req.clone());
        let last = req.messages.last().unwrap();
        let call = |name: &str, args: serde_json::Value| ChatResponse {
            tool_calls: vec![ToolCall {
                id: format!("c-{name}"),
                kind: "function".to_string(),
                extra_content: None,
                function: ToolCallFunction { name: name.to_string(), arguments: args.to_string() },
            }],
            ..ChatResponse::default()
        };
        if last.role == Role::User {
            return Ok(if last.content.contains("example.com") {
                call("browser_open", json!({"url": "https://example.com"}))
            } else {
                call("browser_click", json!({"text": "Learn more"}))
            });
        }
        let seen = last.content.clone();
        let heading = if seen.contains("Example Domain") { "Example Domain" } else { "a page I couldn't read" };
        Ok(ChatResponse {
            content: format!(
                "The page I opened is titled {heading}, and here is what it says: {}",
                &seen.chars().take(300).collect::<String>()
            ),
            ..ChatResponse::default()
        })
    }
}

#[tokio::test]
async fn a_live_chat_opens_and_reads_a_real_web_page() {
    if std::env::var("STICK_LIVE_BROWSER").is_err() {
        eprintln!("skipped: no real browser and internet here");
        return;
    }
    let chat = Arc::new(Chat::default());
    let model = Arc::new(Scripted(Mutex::default()));
    let yaml = "  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n";
    let (agent, dir) = agent_with("scripted", yaml, Arc::clone(&model) as Arc<dyn Provider>, Arc::clone(&chat));
    agent.process_batch(vec![says(1, "what does example.com say?")]).await;
    let reqs = model.0.lock().unwrap().clone();
    let tool_out: String = reqs
        .iter()
        .flat_map(|r| r.messages.iter())
        .filter(|m| m.role == Role::Tool)
        .map(|m| m.content.clone())
        .collect();
    println!("browser said: {}", tool_out.chars().take(400).collect::<String>());
    assert!(tool_out.contains("Example Domain"), "the real page reached the model: {tool_out}");
    let said = chat.0.lock().unwrap().clone();
    println!("Stick said: {said:?}");
    assert!(said.iter().any(|s| s.contains("Example Domain")), "{said:?}");

    agent.process_batch(vec![says(2, "follow the link on it")]).await;
    let reqs = model.0.lock().unwrap().clone();
    let last_tool = reqs
        .iter()
        .flat_map(|r| r.messages.iter())
        .filter(|m| m.role == Role::Tool)
        .last()
        .map(|m| m.content.clone())
        .unwrap_or_default();
    println!("after the click: {}", last_tool.chars().take(300).collect::<String>());
    assert!(!last_tool.starts_with("error"), "the click went through: {last_tool}");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_live_chat_with_a_real_model_browses_by_itself() {
    let (Ok(_), Ok(url)) = (std::env::var("STICK_LIVE_BROWSER"), std::env::var("STICK_LIVE_MODEL_URL")) else {
        eprintln!("skipped: no real browser or real model here");
        return;
    };
    let name = std::env::var("STICK_LIVE_MODEL").unwrap_or_else(|_| "qwen2.5:3b".to_string());
    let chat = Arc::new(Chat::default());
    let yaml = format!("  - name: local\n    base_url: {url}\n    api_key_env: \"\"\n    model: {name}\n    keyless: true\n    timeout: 600\n    first_byte_timeout: 600\n");
    let cfg_dir = std::env::temp_dir().join(format!("stick-live-real-cfg-{}", std::process::id()));
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("c.yaml");
    fs::write(
        &cfg_path,
        format!("paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nproviders:\n{yaml}", cfg_dir.display()),
    )
    .unwrap();
    let cfg = Config::load_with_env(&cfg_path, &MapEnv::default()).unwrap();
    let chain = stick_llm::ProviderChain::new(
        cfg.providers.clone(),
        cfg.env_overrides.clone(),
        Arc::new(MapEnv::default()),
        Arc::new(stick_core::clock::SystemClock),
        None,
    )
    .unwrap();
    let (agent, dir) = agent_with("real", &yaml, Arc::new(chain) as Arc<dyn Provider>, Arc::clone(&chat));
    agent.process_batch(vec![says(1, "Open https://example.com in the browser and tell me the page's heading.")]).await;
    let said = chat.0.lock().unwrap().clone();
    println!("Stick said: {said:?}");
    assert!(said.iter().any(|s| s.contains("Example Domain")), "{said:?}");
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&cfg_dir);
}
