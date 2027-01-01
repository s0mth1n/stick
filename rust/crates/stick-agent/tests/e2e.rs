//! End-to-end vertical-slice tests against real loopback fake Telegram Bot API
//! and fake OpenAI-compatible model servers (using `STICK_TG_API` semantics,
//! SQLite store with Python schema & migrations, allowlist gating, provider
//! failover + cooldowns, pre-model stop-word interception, slash stripping, and
//! whole-message replies).

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stick_agent::Agent;
use stick_core::env::MapEnv;
use stick_core::signals::new_soft_interrupt_queue;
use stick_core::{AccessMode, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_core::{Channel, Config, FakeClock, InterruptSignal, Store};
use stick_llm::ProviderChain;
use stick_store::SqliteStore;
use stick_telegram::TelegramClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("stick-e2e-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Read one HTTP/1.1 request completely (headers + Content-Length body).
async fn read_http_request(sock: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
    let content_len = head
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..(header_end + content_len).min(buf.len())]).to_string();
    Some((path, body))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn write_json(sock: &mut TcpStream, status: u16, extra_headers: &[(&str, &str)], body: &Value) {
    let encoded = body.to_string();
    let mut resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        encoded.len()
    );
    for (k, v) in extra_headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    resp.push_str(&encoded);
    let _ = sock.write_all(resp.as_bytes()).await;
}

#[derive(Default)]
struct FakeTelegramState {
    batches: VecDeque<Vec<Value>>,
    sent_messages: Vec<Value>,
    commands_set: Vec<Value>,
    poll_offsets: Vec<i64>,
    next_mid: i64,
}

async fn spawn_fake_telegram(batches: Vec<Vec<Value>>) -> (String, Arc<Mutex<FakeTelegramState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(FakeTelegramState {
        batches: VecDeque::from(batches),
        next_mid: 100,
        ..Default::default()
    }));
    let st_c = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let st_c = Arc::clone(&st_c);
            tokio::spawn(async move {
                let Some((path, raw_body)) = read_http_request(&mut sock).await else {
                    return;
                };
                let body: Value = serde_json::from_str(&raw_body).unwrap_or(Value::Null);
                let method = path.rsplit('/').next().unwrap_or("");
                let resp = {
                    let mut st = st_c.lock().unwrap();
                    match method {
                        "getMe" => {
                            json!({"ok": true, "result": {"id": 999, "is_bot": true, "username": "stick_test_bot"}})
                        }
                        "setMyCommands" => {
                            st.commands_set.push(body);
                            json!({"ok": true, "result": true})
                        }
                        "getUpdates" => {
                            let off = body.get("offset").and_then(Value::as_i64).unwrap_or(0);
                            st.poll_offsets.push(off);
                            let batch = st.batches.pop_front().unwrap_or_default();
                            json!({"ok": true, "result": batch})
                        }
                        "sendMessage" => {
                            st.next_mid += 1;
                            let mid = st.next_mid;
                            st.sent_messages.push(body);
                            json!({"ok": true, "result": {"message_id": mid}})
                        }
                        _ => json!({"ok": false, "error_code": 404, "description": "unknown method"}),
                    }
                };
                write_json(&mut sock, 200, &[], &resp).await;
            });
        }
    });
    (format!("http://{addr}"), state)
}

#[derive(Default)]
struct FakeModelState {
    requests: Vec<Value>,
    responses: VecDeque<(u16, Vec<(&'static str, &'static str)>, Value)>,
}

async fn spawn_fake_model(
    responses: Vec<(u16, Vec<(&'static str, &'static str)>, Value)>,
) -> (String, Arc<Mutex<FakeModelState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(FakeModelState { responses: VecDeque::from(responses), ..Default::default() }));
    let st_c = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let st_c = Arc::clone(&st_c);
            tokio::spawn(async move {
                let Some((_path, raw_body)) = read_http_request(&mut sock).await else {
                    return;
                };
                let body: Value = serde_json::from_str(&raw_body).unwrap_or(Value::Null);
                let (status, hdrs, resp) = {
                    let mut st = st_c.lock().unwrap();
                    st.requests.push(body);
                    st.responses.pop_front().unwrap_or((500, vec![], json!({"error": {"message": "script exhausted"}})))
                };
                write_json(&mut sock, status, &hdrs, &resp).await;
            });
        }
    });
    (format!("http://{addr}/v1"), state)
}

#[test]
fn loads_repo_config_example_yaml() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config.example.yaml");
    let env = MapEnv::default();
    let cfg = Config::load_with_env(&example, &env).expect("config.example.yaml must parse and validate");
    assert!(!cfg.providers.is_empty());
    assert!(cfg.app_api);
    assert!(!cfg.telegram_on);
}

#[tokio::test]
async fn e2e_allowlist_stop_words_failover_cooldown_and_reply() {
    let dir = TempDir::new("slice");

    // Fake Telegram batches:
    // 1) Stranger message (must be ignored: no reply, no model call).
    // 2) Owner normal message (p1 returns 429 w/ Retry-After 120, fails over to p2).
    // 3) Owner stop word while a task is running (cancels task, ZERO model calls).
    // 4) Owner /help (plain words, no slash commands, ZERO model calls).
    // 5) Owner /tasks (slash stripped to "tasks"; p1 still cooling so skipped, p2 answers).
    // 6) Forwarded "stop" from someone else (must NOT trigger stop intent).
    let updates = vec![
        vec![json!({
            "update_id": 10,
            "message": {
                "message_id": 1,
                "from": {"id": 999999, "first_name": "Stranger"},
                "chat": {"id": 999999, "type": "private"},
                "text": "hello stranger"
            }
        })],
        vec![json!({
            "update_id": 11,
            "message": {
                "message_id": 2,
                "from": {"id": 424242, "first_name": "Owner"},
                "chat": {"id": 424242, "type": "private"},
                "text": "what is two plus two"
            }
        })],
        vec![json!({
            "update_id": 12,
            "message": {
                "message_id": 3,
                "from": {"id": 424242, "first_name": "Owner"},
                "chat": {"id": 424242, "type": "private"},
                "text": "stop"
            }
        })],
        vec![json!({
            "update_id": 13,
            "message": {
                "message_id": 4,
                "from": {"id": 424242, "first_name": "Owner"},
                "chat": {"id": 424242, "type": "private"},
                "text": "/help"
            }
        })],
        vec![json!({
            "update_id": 14,
            "message": {
                "message_id": 5,
                "from": {"id": 424242, "first_name": "Owner"},
                "chat": {"id": 424242, "type": "private"},
                "text": "/tasks"
            }
        })],
        vec![json!({
            "update_id": 15,
            "message": {
                "message_id": 6,
                "from": {"id": 424242, "first_name": "Owner"},
                "chat": {"id": 424242, "type": "private"},
                "forward_origin": {
                    "type": "user",
                    "sender_user": {"id": 777777, "first_name": "Alice"}
                },
                "text": "stop"
            }
        })],
    ];

    let (tg_url, tg_state) = spawn_fake_telegram(updates).await;
    let (p1_url, p1_state) =
        spawn_fake_model(vec![(429, vec![("Retry-After", "120")], json!({"error": {"message": "rate limited"}}))])
            .await;
    let (p2_url, p2_state) = spawn_fake_model(vec![
        (
            200,
            vec![],
            json!({"choices": [{"message": {"content": "Four."}, "finish_reason": "stop"}]}),
        ),
        (
            200,
            vec![],
            json!({"choices": [{"message": {"content": "No active tasks."}, "finish_reason": "stop"}]}),
        ),
        (
            200,
            vec![],
            json!({"choices": [{"message": {"content": "That forwarded note just says stop."}, "finish_reason": "stop"}]}),
        ),
    ])
    .await;

    let yaml = format!(
        r#"
telegram:
  enabled: true
  token_env: STICK_TG_TOKEN
  allowed_users: [424242]
paths:
  data: {}
providers:
  - name: p1
    base_url: {p1_url}
    api_key_env: KEY_P1
    model: model-one
    cooldown_429: 60
    timeout: 10
  - name: p2
    base_url: {p2_url}
    api_key_env: KEY_P2
    model: model-two
    cooldown_429: 60
    timeout: 10
"#,
        dir.path().display()
    );
    let cfg_path = dir.path().join("config.yaml");
    fs::write(&cfg_path, yaml).unwrap();

    let env = MapEnv::from_pairs([
        ("STICK_TG_API", tg_url.as_str()),
        ("STICK_TG_TOKEN", "123456:FAKE_TOKEN"),
        ("KEY_P1", "sk-fake-p1-123456"),
        ("KEY_P2", "sk-fake-p2-654321"),
    ]);
    let cfg = Config::load_with_env(&cfg_path, &env).unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&cfg.data_dir).unwrap());
    let clock = Arc::new(FakeClock::new(1_700_000_000.0));
    let provider = Arc::new(
        ProviderChain::new(
            cfg.providers.clone(),
            cfg.env_overrides.clone(),
            Arc::new(env.clone()),
            clock.clone(),
            Some(Arc::clone(&store)),
        )
        .unwrap(),
    );
    let channel = Arc::new(TelegramClient::from_config(&cfg, Arc::clone(&store), clock.clone(), &env).unwrap());
    channel.setup().await.unwrap();

    let interrupt = InterruptSignal::new();
    let agent = Agent::new(
        cfg.history_messages,
        Arc::clone(&store),
        provider,
        channel.clone(),
        clock.clone(),
        interrupt.clone(),
        new_soft_interrupt_queue(),
    );

    // Seed a running task so the stop word has real work to cancel.
    store.task_create("slow research", "check fares", Some(2), 1, None, 1_700_000_000.0).unwrap();

    // Poll 1: stranger -> ignored, offset still advances after batch finishes.
    let b1 = channel.poll().await.unwrap();
    assert!(b1.is_empty());
    agent.process_batch(b1).await;
    assert_eq!(store.kv_get("tg_offset").unwrap().as_deref(), Some("11"));
    assert_eq!(tg_state.lock().unwrap().sent_messages.len(), 0);
    assert_eq!(p1_state.lock().unwrap().requests.len(), 0);
    assert_eq!(p2_state.lock().unwrap().requests.len(), 0);

    // Poll 2: owner question -> p1 429s, fails over to p2, replies "Four."
    let b2 = channel.poll().await.unwrap();
    assert_eq!(b2.len(), 1);
    agent.process_batch(b2).await;
    assert_eq!(store.kv_get("tg_offset").unwrap().as_deref(), Some("12"));
    assert_eq!(p1_state.lock().unwrap().requests.len(), 1);
    assert_eq!(p2_state.lock().unwrap().requests.len(), 1);
    {
        let tg = tg_state.lock().unwrap();
        assert_eq!(tg.sent_messages.len(), 1);
        assert_eq!(tg.sent_messages[0]["text"], "Four.");
        assert_eq!(tg.sent_messages[0]["chat_id"], 424242);
    }

    // Poll 3: owner "stop" -> cancels task, fires interrupt, ZERO model calls.
    clock.advance(Duration::from_secs(10));
    let b3 = channel.poll().await.unwrap();
    agent.process_batch(b3).await;
    assert!(interrupt.is_set());
    assert_eq!(agent.stop_generation(), 1);
    assert!(store.running_tasks().unwrap().is_empty());
    assert_eq!(p1_state.lock().unwrap().requests.len(), 1);
    assert_eq!(p2_state.lock().unwrap().requests.len(), 1);
    {
        let tg = tg_state.lock().unwrap();
        assert_eq!(tg.sent_messages.len(), 2);
        let stop_reply = tg.sent_messages[1]["text"].as_str().unwrap();
        assert!(stop_reply.contains("Stopped 1 running task: slow research."), "got {stop_reply:?}");
    }

    // Poll 4: /help -> plain words, zero slashes, zero model calls.
    let b4 = channel.poll().await.unwrap();
    agent.process_batch(b4).await;
    assert_eq!(p1_state.lock().unwrap().requests.len(), 1);
    assert_eq!(p2_state.lock().unwrap().requests.len(), 1);
    {
        let tg = tg_state.lock().unwrap();
        let help_reply = tg.sent_messages[2]["text"].as_str().unwrap();
        assert!(!help_reply.contains('/'), "help must list no commands: {help_reply:?}");
        assert!(help_reply.to_ascii_lowercase().contains("plain words"));
    }

    // Poll 5: /tasks -> slash stripped to "tasks"; p1 still in cooldown so skipped!
    let b5 = channel.poll().await.unwrap();
    agent.process_batch(b5).await;
    assert_eq!(p1_state.lock().unwrap().requests.len(), 1, "cooling p1 must be skipped");
    assert_eq!(p2_state.lock().unwrap().requests.len(), 2);
    {
        let p2_req = &p2_state.lock().unwrap().requests[1];
        let last_user = p2_req["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "user").unwrap()
            ["content"]
            .as_str()
            .unwrap();
        assert_eq!(last_user, "tasks", "slash must be stripped before reaching model");
    }

    // Poll 6: forwarded "stop" must NOT trigger stop interception.
    store.task_create("keep running", "still working", Some(6), 1, None, 1_700_000_010.0).unwrap();
    let b6 = channel.poll().await.unwrap();
    assert_eq!(b6.len(), 1);
    assert!(b6[0].is_forwarded());
    agent.process_batch(b6).await;
    assert_eq!(agent.stop_generation(), 1, "forwarded stop must not bump stop_gen");
    assert_eq!(store.running_tasks().unwrap().len(), 1, "forwarded stop must not cancel tasks");
    assert_eq!(p2_state.lock().unwrap().requests.len(), 3);

    // Verify Telegram menu registered exactly /start and /help.
    let tg = tg_state.lock().unwrap();
    assert_eq!(tg.commands_set.len(), 1);
    let cmds = tg.commands_set[0]["commands"].as_array().unwrap();
    let names: Vec<&str> = cmds.iter().map(|c| c["command"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["start", "help"]);

    // Verify pool state persisted into SQLite kv table.
    let pool_kv = store.kv_get(stick_llm::POOL_STATE_KEY).unwrap();
    assert!(pool_kv.is_some());
    assert!(store.kv_get("tg_chat_id").unwrap().as_deref() == Some("424242"));

    // Verify history rows stored cleanly with redacted values and no stranger text.
    let hist = store.history("chat", 20).unwrap();
    assert!(!hist.iter().any(|h| h.content.contains("stranger")));
    assert!(hist.iter().any(|h| h.role == "assistant" && h.content == "Four."));
    assert!(hist.iter().any(|h| h.role == "assistant" && h.content == "No active tasks."));
}

#[tokio::test]
async fn his_voice_rules_in_soul_md_reach_the_model() {
    let dir = TempDir::new("soul");
    let (tg_url, tg_state) = spawn_fake_telegram(vec![vec![json!({
        "update_id": 1,
        "message": {
            "message_id": 7,
            "from": {"id": 424242, "first_name": "Owner"},
            "chat": {"id": 424242, "type": "private"},
            "text": "aaj kya banau yaar"
        }
    })]])
    .await;
    let (model_url, model_state) = spawn_fake_model(vec![(
        200,
        vec![],
        json!({"choices": [{"message": {"role": "assistant", "content": "Dal."}, "finish_reason": "stop"}]}),
    )])
    .await;
    fs::write(dir.path().join("SOUL.md"), "# Voice\nAlways sign off as Stick.\n").unwrap();
    let yaml = format!(
        "telegram:\n  enabled: true\n  token_env: STICK_TG_TOKEN\n  allowed_users: [424242]\npaths:\n  data: {}\nproviders:\n  - name: p1\n    base_url: {model_url}\n    api_key_env: KEY_P1\n    model: m\n",
        dir.path().display()
    );
    let cfg_path = dir.path().join("config.yaml");
    fs::write(&cfg_path, yaml).unwrap();
    let env = MapEnv::from_pairs([
        ("STICK_TG_API", tg_url.as_str()),
        ("STICK_TG_TOKEN", "123456:FAKE_TOKEN"),
        ("KEY_P1", "sk-fake-p1-123456"),
    ]);
    let cfg = Config::load_with_env(&cfg_path, &env).unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&cfg.data_dir).unwrap());
    let clock = Arc::new(FakeClock::new(1_700_000_000.0));
    let provider = Arc::new(
        ProviderChain::new(
            cfg.providers.clone(),
            cfg.env_overrides.clone(),
            Arc::new(env.clone()),
            clock.clone(),
            Some(Arc::clone(&store)),
        )
        .unwrap(),
    );
    let channel = Arc::new(TelegramClient::from_config(&cfg, Arc::clone(&store), clock.clone(), &env).unwrap());
    let agent = Agent::new(
        cfg.history_messages,
        Arc::clone(&store),
        provider,
        channel.clone(),
        clock.clone(),
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg.clone());
    let batch = channel.poll().await.unwrap();
    agent.process_batch(batch).await;
    drop(tg_state);
    let model = model_state.lock().unwrap();
    let system = model.requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("Voice (from SOUL.md):\n# Voice\nAlways sign off as Stick."), "{system}");
    // His language changes with each message, so it sits in the note just
    // before his message, not in the system prompt.
    let msgs = model.requests[0]["messages"].as_array().unwrap();
    let ask = msgs.iter().rposition(|m| m["role"] == "user").unwrap();
    let note = msgs[ask - 1]["content"].as_str().unwrap();
    assert_eq!(msgs[ask - 1]["role"], "system");
    assert!(note.contains("answer in Hinglish"), "{note}");
    assert!(!system.contains("answer in Hinglish"), "{system}");
}

#[tokio::test]
async fn something_that_cannot_be_read_is_said_not_dropped() {
    let dir = TempDir::new("unreadable");
    let (tg_url, tg_state) = spawn_fake_telegram(vec![vec![json!({
        "update_id": 1,
        "message": {
            "message_id": 7,
            "from": {"id": 424242, "first_name": "Owner"},
            "chat": {"id": 424242, "type": "private"},
            "sticker": {"file_id": "made-up-sticker", "emoji": "x", "width": 512, "height": 512}
        }
    })]])
    .await;
    let yaml = format!(
        "telegram:\n  enabled: true\n  token_env: STICK_TG_TOKEN\n  allowed_users: [424242]\npaths:\n  data: {}\nproviders:\n  - name: p1\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: KEY_P1\n    model: m\n",
        dir.path().display()
    );
    let cfg_path = dir.path().join("config.yaml");
    fs::write(&cfg_path, yaml).unwrap();
    let env = MapEnv::from_pairs([
        ("STICK_TG_API", tg_url.as_str()),
        ("STICK_TG_TOKEN", "123456:FAKE_TOKEN"),
        ("KEY_P1", "sk-fake-p1-123456"),
    ]);
    let cfg = Config::load_with_env(&cfg_path, &env).unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&cfg.data_dir).unwrap());
    let clock = Arc::new(FakeClock::new(1_700_000_000.0));
    let provider = Arc::new(
        ProviderChain::new(
            cfg.providers.clone(),
            cfg.env_overrides.clone(),
            Arc::new(env.clone()),
            clock.clone(),
            Some(Arc::clone(&store)),
        )
        .unwrap(),
    );
    let channel = Arc::new(TelegramClient::from_config(&cfg, Arc::clone(&store), clock.clone(), &env).unwrap());
    let agent = Agent::new(
        cfg.history_messages,
        Arc::clone(&store),
        provider,
        channel.clone(),
        clock.clone(),
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let batch = channel.poll().await.unwrap();
    agent.process_batch(batch).await;
    let tg = tg_state.lock().unwrap();
    assert_eq!(tg.sent_messages.len(), 1);
    let said = tg.sent_messages[0]["text"].as_str().unwrap();
    // A location is read now (tests/telegram_inputs.rs); a sticker still is not.
    assert!(said.contains("a sticker") && said.contains("cannot read"), "{said}");
}

/// One message from the owner against a scripted model: what was sent to him,
/// what the model was asked, and the store afterwards.
async fn one_turn(label: &str, text: &str, replies: Vec<Value>) -> (TempDir, Vec<String>, Vec<Value>, Arc<dyn Store>) {
    one_turn_with(label, text, replies, None).await
}

async fn one_turn_with(
    label: &str,
    text: &str,
    replies: Vec<Value>,
    tool: Option<Arc<dyn Tool>>,
) -> (TempDir, Vec<String>, Vec<Value>, Arc<dyn Store>) {
    let dir = TempDir::new(label);
    let (tg_url, tg_state) = spawn_fake_telegram(vec![vec![json!({
        "update_id": 1,
        "message": {
            "message_id": 7,
            "from": {"id": 424242, "first_name": "Owner"},
            "chat": {"id": 424242, "type": "private"},
            "text": text
        }
    })]])
    .await;
    let (model_url, model_state) = spawn_fake_model(replies.into_iter().map(|r| (200, vec![], r)).collect()).await;
    let yaml = format!(
        "telegram:\n  enabled: true\n  token_env: STICK_TG_TOKEN\n  allowed_users: [424242]\npaths:\n  data: {}\nproviders:\n  - name: p1\n    base_url: {model_url}\n    api_key_env: KEY_P1\n    model: m\n",
        dir.path().display()
    );
    let cfg_path = dir.path().join("config.yaml");
    fs::write(&cfg_path, yaml).unwrap();
    let env = MapEnv::from_pairs([
        ("STICK_TG_API", tg_url.as_str()),
        ("STICK_TG_TOKEN", "123456:FAKE_TOKEN"),
        ("KEY_P1", "sk-fake-p1-123456"),
    ]);
    let cfg = Config::load_with_env(&cfg_path, &env).unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&cfg.data_dir).unwrap());
    let clock = Arc::new(FakeClock::new(1_700_000_000.0));
    let provider = Arc::new(
        ProviderChain::new(
            cfg.providers.clone(),
            cfg.env_overrides.clone(),
            Arc::new(env.clone()),
            clock.clone(),
            Some(Arc::clone(&store)),
        )
        .unwrap(),
    );
    let channel = Arc::new(TelegramClient::from_config(&cfg, Arc::clone(&store), clock.clone(), &env).unwrap());
    let agent = Agent::new(
        cfg.history_messages,
        Arc::clone(&store),
        provider,
        channel.clone(),
        clock,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg.clone());
    let agent = match tool {
        Some(tool) => agent.with_front_tool(tool),
        None => agent,
    };
    let batch = channel.poll().await.unwrap();
    agent.process_batch(batch).await;
    let sent =
        tg_state.lock().unwrap().sent_messages.iter().map(|m| m["text"].as_str().unwrap_or("").to_string()).collect();
    let requests = model_state.lock().unwrap().requests.clone();
    (dir, sent, requests, store)
}

fn model_says(content: &str, finish: &str) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": finish}]})
}

#[tokio::test]
async fn a_cut_off_answer_is_asked_for_again() {
    let (_dir, sent, requests, _store) = one_turn(
        "cut",
        "how do I make dal",
        vec![
            model_says("Rinse the lentils, then boil them with turmeric and", "length"),
            model_says("Boil lentils with turmeric, temper with cumin and garlic.", "stop"),
        ],
    )
    .await;
    assert_eq!(sent, ["Boil lentils with turmeric, temper with cumin and garlic."]);
    let last = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
    assert!(last.contains("cut off"), "{last}");
}

#[tokio::test]
async fn a_tool_call_written_as_text_is_run() {
    let (_dir, sent, requests, store) = one_turn(
        "salvage",
        "remind me in 20 minutes to drink water",
        vec![
            model_says(r#"set_reminder({"text": "drink water", "when": "in 20 minutes"})"#, "stop"),
            model_says("I'll remind you in 20 minutes to drink water.", "stop"),
        ],
    )
    .await;
    assert!(sent.iter().all(|s| !s.contains("set_reminder")), "{sent:?}");
    let result =
        requests[1]["messages"].as_array().unwrap().iter().find(|m| m["role"] == "tool").expect("the call was run");
    assert_eq!(result["tool_call_id"], "salvage1", "{result}");
    assert_eq!(store.reminders_upcoming(10).unwrap().len(), 1, "{result}");
}

#[test]
fn only_a_request_to_read_a_link_reads_it() {
    use stick_agent::guard::link_to_read;
    assert_eq!(
        link_to_read("open https://example.com/a?b=1, and tell me the price").as_deref(),
        Some("https://example.com/a?b=1")
    );
    assert_eq!(
        link_to_read("summarise this for me: https://example.com/read/me.").as_deref(),
        Some("https://example.com/read/me")
    );
    // A question about what a page says is a request to read it too: asked
    // "What does the page at https://example.com say?", the free model
    // answered from what it knew and called the page unreachable.
    for text in [
        "What does the page at https://example.com say?",
        "what's on https://example.com",
        "tell me about https://example.com",
        "explain this https://example.com",
    ] {
        assert_eq!(link_to_read(text).as_deref(), Some("https://example.com"), "{text}");
    }
    for text in [
        "save https://example.com/read for later",
        "remind me to read https://example.com tonight",
        "open the window",
        "send https://example.com to Ravi and tell me what he says",
        "share this with the group, tell me about lunch https://example.com",
    ] {
        assert_eq!(link_to_read(text), None, "{text}");
    }
}

struct FakePage;

#[async_trait::async_trait]
impl Tool for FakePage {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_fetch".to_string(),
            description: "Read a page.".to_string(),
            parameters: json!({"type": "object", "properties": {"url": {"type": "string"}}}),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::ReadOnly
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::ok(format!("page at {}: the desk costs Rs 18500", args["url"].as_str().unwrap_or(""))))
    }
}

#[tokio::test]
async fn a_linked_page_is_read_before_the_model_answers() {
    let (_dir, sent, requests, _store) = one_turn_with(
        "link",
        "open https://example.com/desk and tell me the price",
        vec![model_says("The desk costs Rs 18500.", "stop")],
        Some(Arc::new(FakePage)),
    )
    .await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    let page = requests[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("the page went to the model");
    assert!(page["content"].as_str().unwrap().contains("https://example.com/desk: the desk"));
    assert!(sent[0].starts_with("The desk costs Rs 18500."), "{sent:?}");
}

#[test]
fn only_a_plain_reminder_is_read_from_his_words() {
    use stick_agent::guard::plain_reminder;
    let now = 1_700_000_000.0; // Tue 2023-11-14 22:13 UTC
    for (said, when, what) in [
        ("remind me in 20 minutes to drink water", "in 20 minutes", "drink water"),
        ("Remind me tomorrow at 9am to pay the rent.", "tomorrow at 9am", "pay the rent"),
        ("please remind me to call mom at 11:30pm", "at 11:30pm", "call mom"),
        ("at 11pm remind me about the oven", "at 11pm", "the oven"),
    ] {
        assert_eq!(plain_reminder(said, now, "UTC"), Some((when.to_string(), what.to_string())), "{said}");
    }
    for said in [
        "remind me to call mom",
        "remind me every day at 9am to stretch",
        "did you remind me at 5pm to call?",
        "remind me tomorrow to ring the bank at 5pm",
        "remind me at 5pm to call and at 6pm to leave",
        "what did the invoice say, remind me",
    ] {
        assert_eq!(plain_reminder(said, now, "UTC"), None, "{said}");
    }
}

#[tokio::test]
async fn a_reminder_the_model_only_talked_about_is_written() {
    let (_dir, sent, _requests, store) = one_turn(
        "backstop",
        "remind me in 20 minutes to drink water",
        vec![
            model_says("Sure, I'll remind you to drink water.", "stop"),
            model_says("Okay, will do.", "stop"),
            model_says("Okay, will do.", "stop"),
        ],
    )
    .await;
    let rows = store.reminders_upcoming(10).unwrap();
    assert_eq!(rows.len(), 1, "{sent:?}");
    assert_eq!(rows[0].text, "drink water");
    assert!((rows[0].due - 1_700_001_200.0).abs() < 1.0);
    assert!(sent.last().unwrap().starts_with("Reminder set for "), "{sent:?}");
}

/// Seen in a sandbox run: in a group he switched on, Stick never heard
/// anyone but him, because strangers were dropped before the group was
/// looked at. In a group, others' words come through (the group turn decides);
/// in a private chat, a stranger is still ignored.
#[tokio::test]
async fn others_in_a_group_reach_the_group_turn_and_private_strangers_do_not() {
    let dir = TempDir::new("groupwords");
    let updates = vec![vec![
        json!({"update_id": 1, "message": {"message_id": 1, "date": 1, "from": {"id": 777, "first_name": "Asha"}, "chat": {"id": -500, "type": "group", "title": "Flat 4B"}, "text": "dinner at seven?"}}),
        json!({"update_id": 2, "message": {"message_id": 2, "date": 1, "from": {"id": 777, "first_name": "Asha"}, "chat": {"id": -500, "type": "group", "title": "Flat 4B"}, "text": "@stick_test_bot what time did we say?"}}),
        json!({"update_id": 3, "message": {"message_id": 3, "date": 1, "from": {"id": 888, "first_name": "Stranger"}, "chat": {"id": 888, "type": "private"}, "text": "hello"}}),
    ]];
    let (tg_url, _state) = spawn_fake_telegram(updates).await;
    let yaml = format!(
        "telegram:\n  enabled: true\n  token_env: STICK_TG_TOKEN\n  allowed_users: [424242]\npaths:\n  data: {}\nproviders:\n  - name: p\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: K\n    model: m\n",
        dir.path().display()
    );
    let cfg_path = dir.path().join("config.yaml");
    fs::write(&cfg_path, yaml).unwrap();
    let env = MapEnv::from_pairs([
        ("STICK_TG_API", tg_url.as_str()),
        ("STICK_TG_TOKEN", "123456:FAKE_TOKEN"),
        ("K", "sk-fake-123456"),
    ]);
    let cfg = Config::load_with_env(&cfg_path, &env).unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&cfg.data_dir).unwrap());
    let channel =
        TelegramClient::from_config(&cfg, Arc::clone(&store), Arc::new(FakeClock::new(1_700_000_000.0)), &env).unwrap();
    channel.setup().await.unwrap();
    let events = channel.poll().await.unwrap();
    let got: Vec<(i64, i64, bool, String)> =
        events.iter().map(|e| (e.chat_id, e.from_id, e.mentioned, e.text.clone())).collect();
    assert_eq!(
        got,
        vec![
            (-500, 777, false, "dinner at seven?".to_string()),
            (-500, 777, true, "what time did we say?".to_string()),
        ],
        "{got:?}"
    );
    // The private stranger is kept by id and first name only, never words,
    // so he can later choose to reach them on a card.
    let knocks = store.kv_get("tg_knocks").unwrap().unwrap_or_default();
    assert!(knocks.contains("888") && knocks.contains("Stranger"), "{knocks}");
    assert!(!knocks.contains("hello"), "their words were kept: {knocks}");
    assert!(!knocks.contains("777"), "group members are not strangers: {knocks}");
}
