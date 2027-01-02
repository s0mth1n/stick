//! His own files and his computer, end to end through a chat turn: the file
//! tool is there only when pc.folders names folders, the computer tool only
//! where computer control is on, listing needs no tap, and the trash waits for
//! his tap on the card and then puts the file in his trash, never deleting it.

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

/// A model that makes the calls it is given, one a turn, and keeps what it saw.
struct Scripted {
    calls: Mutex<VecDeque<(String, serde_json::Value)>>,
    seen: Mutex<Vec<ChatRequest>>,
}

impl Scripted {
    fn next(&self, tool: &str, args: serde_json::Value) {
        self.calls.lock().unwrap().push_back((tool.to_string(), args));
    }
    fn everything_seen(&self) -> String {
        self.seen.lock().unwrap().iter().flat_map(|r| r.messages.iter().map(|m| m.content.clone())).collect()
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
        Ok(ChatResponse { content: "Okay.".to_string(), ..ChatResponse::default() })
    }
}

#[derive(Default)]
struct Chat {
    sent: Mutex<Vec<OutboundMessage>>,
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
    fn newest_card(&self) -> Option<OutboundMessage> {
        self.sent.lock().unwrap().iter().rev().find(|m| !m.buttons.is_empty()).cloned()
    }
    fn cards(&self) -> usize {
        self.sent.lock().unwrap().iter().filter(|m| !m.buttons.is_empty()).count()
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

fn agent(dir: &std::path::Path, extra: &str) -> (Agent, Arc<Scripted>, Arc<Chat>) {
    let data = dir.join(format!("data{}", extra.len()));
    fs::create_dir_all(&data).unwrap();
    let path = data.join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\n{extra}providers:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n",
            data.display()
        ),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(&data).unwrap());
    let chat = Arc::new(Chat::default());
    let model = Arc::new(Scripted { calls: Mutex::default(), seen: Mutex::default() });
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::clone(&chat) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    (agent, model, chat)
}

#[tokio::test]
async fn his_files_are_reached_only_when_named_and_the_trash_waits_for_his_tap() {
    let dir = std::env::temp_dir().join(format!("stick-pc-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let (docs, dl) = (dir.join("home/Documents"), dir.join("home/Downloads"));
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&dl).unwrap();
    fs::write(dl.join("old-setup.zip"), "zip").unwrap();
    // the freedesktop trash lives under XDG_DATA_HOME; this test binary has no other test
    std::env::set_var("XDG_DATA_HOME", dir.join("xdg"));

    // No folders named, no computer control: neither tool is there.
    let (plain, model, chat) = agent(&dir, "desktop:\n  display: \"off\"\n");
    model.next("pc_files", json!({"action": "trash", "paths": [dl.join("old-setup.zip").to_string_lossy()]}));
    plain.process_batch(vec![says(1, "clean up my downloads")]).await;
    assert!(dl.join("old-setup.zip").exists());
    assert_eq!(chat.cards(), 0);
    let seen = model.everything_seen();
    assert!(!seen.contains("pc_files,") && !seen.contains("pc_system"), "neither tool is offered: {seen}");

    // With his folders named and a screen to work, both are found by a search.
    let extra =
        format!("pc:\n  folders: [\"{}\", \"{}\"]\ndesktop:\n  display: \":977\"\n", docs.display(), dl.display());
    let (agent, model, chat) = agent(&dir, &extra);
    model.next("pc_files", json!({"action": "list", "path": "Downloads"}));
    agent.process_batch(vec![says(2, "what's in Downloads")]).await;
    let seen = model.everything_seen();
    assert!(seen.contains("pc_files") && seen.contains("pc_system"), "both named for a search: {seen}");
    assert!(seen.contains("old-setup.zip"), "the listing reached the model: {seen}");
    assert_eq!(chat.cards(), 0, "a listing needs no tap");

    model.next("pc_files", json!({"action": "trash", "paths": ["Downloads/old-setup.zip"]}));
    agent.process_batch(vec![says(3, "trash old-setup.zip")]).await;
    let card = chat.newest_card().expect("a card for the trash");
    assert!(card.text.contains("old-setup.zip") && card.text.contains("trash"), "{}", card.text);
    assert!(dl.join("old-setup.zip").exists(), "nothing moves before his tap");

    agent.process_batch(vec![tap(&card)]).await;
    let trashed = dir.join("xdg/Trash/files/old-setup.zip");
    for _ in 0..50 {
        if trashed.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(trashed.is_file() && !dl.join("old-setup.zip").exists(), "in his trash after the tap");
    assert!(dir.join("xdg/Trash/info/old-setup.zip.trashinfo").is_file());
    let told: String = chat.sent.lock().unwrap().iter().map(|m| m.text.clone()).collect::<Vec<_>>().join("\n");
    assert!(told.contains("Moved 1 file to the trash"), "{told}");
    let _ = fs::remove_dir_all(&dir);
}

/// The names in the "more tools" line the model was shown, the last time.
fn named_tools(seen: &[ChatRequest]) -> Vec<String> {
    seen.iter()
        .rev()
        .flat_map(|r| r.messages.iter())
        .find_map(|m| m.content.strip_prefix("More tools you can use, not described here to save space: "))
        .map(|rest| rest.split(". ").next().unwrap_or("").split(", ").map(str::to_string).collect())
        .unwrap_or_default()
}

/// "back up my College folder to my disk every night": the backup tool is
/// there only with pc.folders, the setup waits for his tap, and when the
/// schedule comes due the backup runs by itself (no model) and says its counts.
#[tokio::test]
async fn a_backup_is_set_up_on_his_tap_and_runs_when_due_without_the_model() {
    let dir = std::env::temp_dir().join(format!("stick-backup-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let college = dir.join("home/Documents/College");
    let disk = dir.join("media/ExtDisk");
    fs::create_dir_all(&college).unwrap();
    fs::create_dir_all(&disk).unwrap();
    fs::write(college.join("timetable.pdf"), "monday maths").unwrap();

    // without pc.folders there is no backup tool; Spotify's connect is always named
    let (plain, model, _chat) = agent(&dir, "desktop:\n  display: \"off\"\n");
    plain.process_batch(vec![says(1, "hello")]).await;
    let named = named_tools(&model.seen.lock().unwrap());
    assert!(named.contains(&"spotify_connect".to_string()), "{named:?}");
    assert!(!named.contains(&"pc_backup".to_string()) && !named.contains(&"spotify".to_string()), "{named:?}");

    let extra =
        format!("pc:\n  folders: [\"{}\"]\ndesktop:\n  display: \"off\"\n", dir.join("home/Documents").display());
    let (agent, model, chat) = agent(&dir, &extra);
    model.next(
        "pc_backup",
        json!({"action": "setup", "folder": "College", "to": disk.to_string_lossy(), "at": "02:00"}),
    );
    agent.process_batch(vec![says(2, "back up my College folder to my external disk every night")]).await;
    assert!(named_tools(&model.seen.lock().unwrap()).contains(&"pc_backup".to_string()));
    let card = chat.newest_card().expect("a card for the backup");
    assert!(card.text.contains("College") && card.text.contains("every day at 02:00"), "{}", card.text);
    let data = dir.join(format!("data{}", extra.len()));
    let store = SqliteStore::open(&data).unwrap();
    assert!(store.schedules_active().unwrap().is_empty(), "nothing is scheduled before his tap");

    agent.process_batch(vec![tap(&card)]).await;
    let mut sched = Vec::new();
    for _ in 0..50 {
        sched = store.schedules_active().unwrap();
        if !sched.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sched.len(), 1, "scheduled after the tap");
    // it comes due
    let now = stick_core::clock::SystemClock.now_unix();
    store.schedule_advance(sched[0].id, now - 5.0, now, "waiting", false).unwrap();
    let asked_before = model.seen.lock().unwrap().len();
    assert_eq!(agent.tick_schedules().await, 1);
    assert_eq!(fs::read_to_string(disk.join("College/timetable.pdf")).unwrap(), "monday maths");
    assert_eq!(model.seen.lock().unwrap().len(), asked_before, "the backup ran without the model");
    let told: String = chat.sent.lock().unwrap().iter().map(|m| m.text.clone()).collect::<Vec<_>>().join("\n");
    assert!(told.contains("Backed up ") && told.contains("1 file copied"), "{told}");
    let _ = fs::remove_dir_all(&dir);
}
