//! His personal logs and charts, end to end through chat turns: "log 5 km
//! run" writes an entry, "how far this month" gives the total from the log,
//! a logged message never becomes a memory fact, deleting an entry waits for
//! his tap, and "graph my runs" sends a PNG with the reply.

use std::collections::VecDeque;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use stick_agent::Agent;
use stick_core::clock::Clock;
use stick_core::env::MapEnv;
use stick_core::signals::new_soft_interrupt_queue;
use stick_core::types::{ToolCall, ToolCallFunction};
use stick_core::{
    Channel, ChannelError, ChatRequest, ChatResponse, Config, InboundEvent, InboundKind, InterruptSignal,
    OutboundMessage, Provider, ProviderError, SendReceipt, Store,
};
use stick_store::SqliteStore;

/// A model that makes the calls it is given, one a turn, then says the words
/// it is given; background asks (facts to keep) get their own answers.
struct Scripted {
    calls: Mutex<VecDeque<(String, serde_json::Value)>>,
    replies: Mutex<VecDeque<String>>,
    seen: Mutex<Vec<ChatRequest>>,
}

impl Scripted {
    fn next(&self, tool: &str, args: serde_json::Value, reply: &str) {
        self.calls.lock().unwrap().push_back((tool.to_string(), args));
        self.replies.lock().unwrap().push_back(reply.to_string());
    }
    fn tool_results(&self) -> String {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .flat_map(|r| r.messages.iter().filter(|m| m.role == stick_core::Role::Tool).map(|m| m.content.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.seen.lock().unwrap().push(req.clone());
        let last = req.messages.last().map(|m| m.content.clone()).unwrap_or_default();
        let extractor = req.messages.first().is_some_and(|m| m.content.contains("extract durable facts"));
        if extractor {
            // the fact extractor: a model that would happily keep his weight
            let content = if last.contains("71.2") {
                "fact: the owner weighs 71.2 kg".to_string()
            } else if last.contains("Pune") {
                "fact: the owner lives in Pune".to_string()
            } else {
                "NOTHING".to_string()
            };
            return Ok(ChatResponse { content, ..ChatResponse::default() });
        }
        let last_is_user = req.messages.last().is_some_and(|m| m.role == stick_core::Role::User);
        if last_is_user {
            if let Some((tool, args)) = self.calls.lock().unwrap().pop_front() {
                return Ok(ChatResponse {
                    tool_calls: vec![ToolCall {
                        id: "c1".to_string(),
                        kind: "function".to_string(),
                        extra_content: None,
                        function: ToolCallFunction { name: tool, arguments: args.to_string() },
                    }],
                    ..ChatResponse::default()
                });
            }
        }
        let content = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| "Okay.".to_string());
        Ok(ChatResponse { content, ..ChatResponse::default() })
    }
}

#[derive(Default)]
struct Chat {
    sent: Mutex<Vec<OutboundMessage>>,
    files: Mutex<Vec<std::path::PathBuf>>,
}

#[async_trait]
impl Channel for Chat {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        Ok(Vec::new())
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        let mut sent = self.sent.lock().unwrap();
        sent.push(msg.clone());
        Ok(SendReceipt {
            message_id: Some(100 + sent.len() as i64),
            ambiguous: false,
            chunks_sent: 1,
            queued_tail: false,
        })
    }
    async fn send_file(
        &self,
        _: i64,
        path: &std::path::Path,
        _: Option<i64>,
        _: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        self.files.lock().unwrap().push(path.to_path_buf());
        Ok(SendReceipt { message_id: Some(500), ambiguous: false, chunks_sent: 1, queued_tail: false })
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

impl Chat {
    fn told(&self) -> String {
        self.sent.lock().unwrap().iter().map(|m| m.text.clone()).collect::<Vec<_>>().join("\n")
    }
    fn last_text(&self) -> String {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m.buttons.is_empty())
            .map(|m| m.text.clone())
            .unwrap_or_default()
    }
    fn newest_card(&self) -> Option<OutboundMessage> {
        self.sent.lock().unwrap().iter().rev().find(|m| !m.buttons.is_empty()).cloned()
    }
    fn files(&self) -> Vec<String> {
        self.files.lock().unwrap().iter().map(|p| p.to_string_lossy().into_owned()).collect()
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

fn tap(card: &OutboundMessage) -> InboundEvent {
    let mut ev = says(900, "");
    ev.kind = InboundKind::Callback { callback_id: "cb".to_string(), data: card.buttons[0].callback_data.clone() };
    ev.message_id = None;
    ev
}

fn agent(dir: &std::path::Path) -> (Agent, Arc<Scripted>, Arc<Chat>, Arc<SqliteStore>) {
    let data = dir.join("data");
    fs::create_dir_all(&data).unwrap();
    let path = data.join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n",
            data.display()
        ),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(&data).unwrap());
    let chat = Arc::new(Chat::default());
    let model = Arc::new(Scripted { calls: Mutex::default(), replies: Mutex::default(), seen: Mutex::default() });
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::clone(&chat) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg)
    .with_timezone("Asia/Kolkata")
    .with_auto_remember(true);
    (agent, model, chat, store)
}

#[tokio::test]
async fn a_run_logged_in_chat_is_totalled_kept_out_of_memory_and_charted() {
    let dir = std::env::temp_dir().join(format!("stick-logs-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let (agent, model, chat, store) = agent(&dir);

    // "log 5 km run", then another, then "how far this month"
    model.next(
        "personal_log",
        json!({"action": "add", "category": "run", "amount": 5, "unit": "km"}),
        "Logged 5 km run.",
    );
    agent.process_batch(vec![says(1, "log 5 km run")]).await;
    assert!(model.tool_results().contains("Logged: 5 km run, today"), "{}", model.tool_results());
    assert_eq!(chat.last_text(), "Logged 5 km run.");

    model.next(
        "personal_log",
        json!({"action": "add", "category": "runs", "amount": 3, "unit": "kms"}),
        "Logged 3 km run.",
    );
    agent.process_batch(vec![says(2, "ran 3 kms this evening")]).await;

    model.next(
        "personal_log",
        json!({"action": "total", "category": "run", "period": "month"}),
        "You've run 8 km this month.",
    );
    agent.process_batch(vec![says(3, "how far this month")]).await;
    assert!(model.tool_results().contains("run: 8 km over 2 entries"), "{}", model.tool_results());
    assert_eq!(chat.last_text(), "You've run 8 km this month.");

    // a total the log never gave is put right
    model.next(
        "personal_log",
        json!({"action": "total", "category": "run", "period": "month"}),
        "You ran 12 km this month.",
    );
    agent.process_batch(vec![says(4, "and the total again?")]).await;
    let fixed = chat.last_text();
    assert!(fixed.starts_with("Your log says:") && fixed.contains("8 km"), "{fixed}");

    // a unit the log doesn't keep is refused plainly, nothing is written
    model.next("personal_log", json!({"action": "add", "category": "run", "amount": 2, "unit": "miles"}), "Okay.");
    agent.process_batch(vec![says(5, "log a 2 mile run")]).await;
    assert!(model.tool_results().contains("Not logged: run is kept in km"), "{}", model.tool_results());

    // "weight 71.2" goes to his log; the extractor would keep it, but nothing lands in memory
    model.next("personal_log", json!({"action": "add", "category": "weight", "amount": 71.2, "unit": "kg"}), "Logged.");
    agent.process_batch(vec![says(6, "weight 71.2")]).await;
    // a real fact in another message is still kept, so the extractor ran
    agent.process_batch(vec![says(7, "I moved to Pune last week")]).await;
    let mut live = Vec::new();
    for _ in 0..40 {
        live = store.memory_all_live(100).unwrap().into_iter().map(|m| m.text).collect::<Vec<_>>();
        if live.iter().any(|t| t.contains("Pune")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(live.iter().any(|t| t.contains("Pune")), "the extractor ran: {live:?}");
    assert!(!live.iter().any(|t| t.contains("71.2") || t.contains("weigh")), "a log entry became a fact: {live:?}");

    // "graph my runs": a PNG goes out with the reply
    model.next("make_chart", json!({"log": {"category": "run", "by": "day", "period": "week"}}), "Here's your week.");
    agent.process_batch(vec![says(8, "graph my runs")]).await;
    let files = chat.files();
    let png = files.iter().find(|f| f.ends_with(".png")).unwrap_or_else(|| panic!("no chart sent: {files:?}"));
    let bytes = fs::read(png).unwrap();
    assert!(bytes.starts_with(b"\x89PNG"), "a png");
    assert!(model.tool_results().contains("run (km)"), "{}", model.tool_results());

    // deleting an entry waits for his tap, then it is gone
    model.next("personal_log", json!({"action": "delete", "id": 1}), "It's on the card.");
    agent.process_batch(vec![says(9, "delete the first run")]).await;
    let card = chat.newest_card().expect("a card for the delete");
    assert!(card.text.contains("delete log entry 1") && card.text.contains("5 km run"), "{}", card.text);
    let still = stick_store::logs::LogBook::open(&store.db_path()).unwrap();
    assert!(stick_store::logs::get(&still.conn, 1).unwrap().is_some(), "nothing goes before his tap");
    agent.process_batch(vec![tap(&card)]).await;
    let mut gone = false;
    for _ in 0..50 {
        if stick_store::logs::get(&still.conn, 1).unwrap().is_none() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone, "deleted after the tap: {}", chat.told());
    assert!(chat.told().contains("Deleted log entry 1: 5 km run"), "{}", chat.told());
    let _ = fs::remove_dir_all(&dir);
}

/// "add milk and eggs to my shopping list", "tick off eggs", "what's on my
/// shopping list", then "clear the shopping list": the clear waits for his
/// tap on a card, and the list is empty after it.
#[tokio::test]
async fn a_shopping_list_is_kept_ticked_and_cleared_only_after_his_tap() {
    let dir = std::env::temp_dir().join(format!("stick-lists-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let (agent, model, chat, store) = agent(&dir);
    model.next(
        "lists",
        json!({"action": "add", "list": "shopping list", "items": ["milk", "eggs"]}),
        "Added milk and eggs to your shopping list.",
    );
    agent.process_batch(vec![says(1, "add milk and eggs to my shopping list")]).await;
    assert!(model.tool_results().contains("Added to your Shopping list: milk, eggs."), "{}", model.tool_results());
    assert_eq!(chat.last_text(), "Added milk and eggs to your shopping list.");

    model.next("lists", json!({"action": "tick", "list": "Shopping", "item": "eggs"}), "Ticked off eggs.");
    agent.process_batch(vec![says(2, "tick off eggs")]).await;
    model.next("lists", json!({"action": "show", "list": "shopping lists"}), "Just milk left.");
    agent.process_batch(vec![says(3, "what's on my shopping list")]).await;
    assert!(model.tool_results().contains("Shopping list:\n☐ milk"), "{}", model.tool_results());

    model.next("lists", json!({"action": "clear", "list": "shopping"}), "It's on the card.");
    agent.process_batch(vec![says(4, "clear the shopping list")]).await;
    let card = chat.newest_card().expect("a card for clearing the list");
    assert!(card.text.contains("clear your Shopping list: 1 item (milk)"), "{}", card.text);
    assert_eq!(store.todos_open().unwrap().len(), 1, "nothing goes before his tap");
    agent.process_batch(vec![tap(&card)]).await;
    let mut cleared = false;
    for _ in 0..50 {
        if store.todos_open().unwrap().is_empty() {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(cleared, "cleared after the tap: {}", chat.told());
    assert!(chat.told().contains("Cleared your Shopping list: 1 item removed."), "{}", chat.told());
    let _ = fs::remove_dir_all(&dir);
}
