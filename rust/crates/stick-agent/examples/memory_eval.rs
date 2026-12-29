//! The whole agent, on a real model, asked the questions of LongMemEval: each
//! haystack is put in the chat, the question is sent as his message, and what
//! comes back is written down for grading. Tools that run code or reach other
//! services are switched off.
//!
//!   NVIDIA_API_KEY=... cargo run --release -p stick-agent --example memory_eval -- \
//!       longmemeval_s_cleaned.json out.jsonl [every-nth] [recall-model-folder]

use std::io::Write;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_agent::Agent;
use stick_core::env::MapEnv;
use stick_core::signals::new_soft_interrupt_queue;
use stick_core::{
    dates, Channel, ChannelError, Config, FakeClock, InboundEvent, InboundKind, OutboundMessage, Provider, SendReceipt,
    Store,
};
use stick_llm::ProviderChain;
use stick_store::SqliteStore;

const OWNER: i64 = 7;

#[derive(Default)]
struct Capture {
    sent: Mutex<Vec<String>>,
}

#[async_trait]
impl Channel for Capture {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        Ok(Vec::new())
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.sent.lock().unwrap().push(msg.text.clone());
        Ok(SendReceipt { message_id: Some(1), ambiguous: false, chunks_sent: 1, queued_tail: false })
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
        vec![OWNER]
    }
    fn owner_id(&self) -> Option<i64> {
        Some(OWNER)
    }
}

/// "2023/05/20 (Sat) 02:21"
fn when(v: &Value) -> f64 {
    let n: Vec<i64> =
        v.as_str().unwrap_or("").split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect();
    if n.len() < 5 {
        return 0.0;
    }
    (dates::days_from_civil(n[0], n[1] as u32, n[2] as u32) * 86_400 + n[3] * 3600 + n[4] * 60) as f64
}

fn config(dir: &std::path::Path) -> Config {
    let yaml = format!(
        r#"
telegram:
  enabled: true
  token_env: STICK_TG_TOKEN
  allowed_users: [{OWNER}]
paths:
  data: {}
providers:
  - name: nvidia
    base_url: https://integrate.api.nvidia.com/v1
    api_key_env: NVIDIA_API_KEY
    model: nvidia/nemotron-3.5-super-vl-120b-a12b
    context: 65536
    rpm: 35
"#,
        dir.display()
    );
    let env = MapEnv::from_pairs([
        ("STICK_TG_TOKEN", "123456:FAKE_TOKEN"),
        ("NVIDIA_API_KEY", std::env::var("NVIDIA_API_KEY").expect("NVIDIA_API_KEY").as_str()),
    ]);
    Config::parse_str(&yaml, false, &env).expect("config")
}

async fn ask(q: &Value, n: usize, provider: Arc<dyn Provider>, model: Option<String>) -> Value {
    let dir = std::path::PathBuf::from(format!("/dev/shm/stick-eval-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = config(&dir);
    let sqlite = Arc::new(SqliteStore::open(&cfg.data_dir).expect("store"));
    if let Some(m) = &model {
        sqlite.load_recall_model(std::path::Path::new(m)).expect("model");
    }
    let mut turns: Vec<(f64, &str, &str)> = Vec::new();
    for (session, day) in q["haystack_sessions"].as_array().unwrap().iter().zip(q["haystack_dates"].as_array().unwrap())
    {
        for (j, t) in session.as_array().unwrap().iter().enumerate() {
            turns.push((
                when(day) + j as f64,
                t["role"].as_str().unwrap_or("user"),
                t["content"].as_str().unwrap_or(""),
            ));
        }
    }
    turns.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (ts, role, said) in turns {
        sqlite.add_message("chat", role, said, None, ts).expect("add");
    }
    let now = when(&q["question_date"]);
    let store: Arc<dyn Store> = sqlite;
    let channel = Arc::new(Capture::default());
    let agent = Agent::new(
        cfg.history_messages,
        Arc::clone(&store),
        provider,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(now)),
        stick_core::InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg.clone())
    .with_tool_deny(
        [
            "shell",
            "*code*",
            "web_*",
            "weather",
            "maps",
            "browser*",
            "mail*",
            "google*",
            "drive*",
            "delegate*",
            "wasm_tool",
            "worktree",
            "write_file",
            "send_*",
            "update_self",
            "request_secret",
            "set_setting",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    );
    let question = q["question"].as_str().unwrap_or("").to_string();
    agent
        .process_batch(vec![InboundEvent {
            update_id: 1,
            kind: InboundKind::Message,
            message_id: Some(1),
            chat_id: OWNER,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: OWNER,
            from_name: "Owner".to_string(),
            text: question.clone(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: false,
            ts: Some(now),
            attachment: None,
        }])
        .await;
    let reply = channel.sent.lock().unwrap().join("\n");
    let _ = std::fs::remove_dir_all(&dir);
    let answer = q["answer"].as_str().map_or_else(|| q["answer"].to_string(), str::to_string);
    json!({"kind": q["question_type"], "now": now, "question": question, "answer": answer, "reply": reply})
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(data), Some(out)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: memory_eval DATA OUT [every-nth] [recall-model]");
        std::process::exit(2);
    };
    let every: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let model = args.get(4).cloned();
    let data: Value = serde_json::from_slice(&std::fs::read(data).expect("data")).expect("json");
    let cases: Vec<Value> = data
        .as_array()
        .expect("list")
        .iter()
        .filter(|q| !q["question_id"].as_str().unwrap_or("").ends_with("_abs"))
        .step_by(every)
        .cloned()
        .collect();
    drop(data);
    // One chain for all of them, so that the free tier's pace is shared.
    let provider: Arc<dyn Provider> =
        Arc::new(ProviderChain::from_config(&config(std::path::Path::new("/dev/shm")), None).expect("provider"));
    let mut file = std::fs::File::create(out).expect("out");
    let total = cases.len();
    let mut waiting = cases.into_iter().enumerate();
    let mut running = tokio::task::JoinSet::new();
    let mut done = 0;
    loop {
        while running.len() < 4 {
            let Some((n, q)) = waiting.next() else { break };
            let (provider, model) = (Arc::clone(&provider), model.clone());
            running.spawn(async move { ask(&q, n, provider, model).await });
        }
        let Some(finished) = running.join_next().await else { break };
        match finished {
            Ok(line) => writeln!(file, "{line}").expect("write"),
            Err(e) => eprintln!("a question failed: {e}"),
        }
        done += 1;
        eprintln!("{done}/{total}");
    }
}
