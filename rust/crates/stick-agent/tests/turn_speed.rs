//! How long Stick takes on its own side of a chat turn, with a model that
//! answers at once. Run by hand: `cargo test --release -p stick-agent --test
//! turn_speed -- --ignored --nocapture`.

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use stick_agent::Agent;
use stick_core::clock::Clock;
use stick_core::env::MapEnv;
use stick_core::signals::new_soft_interrupt_queue;
use stick_core::{
    Channel, ChannelError, ChatRequest, ChatResponse, Config, InboundEvent, InboundKind, InterruptSignal,
    OutboundMessage, Provider, ProviderError, SendReceipt, Store,
};
use stick_store::SqliteStore;

struct Instant0;
#[async_trait]
impl Provider for Instant0 {
    fn name(&self) -> &str {
        "instant"
    }
    fn model(&self) -> &str {
        "instant"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let words: usize = req.messages.iter().map(|m| m.content.len()).sum();
        Ok(ChatResponse {
            content: format!("Noted, that comes to {words} letters of context."),
            ..ChatResponse::default()
        })
    }
}

#[derive(Default)]
struct Quiet(Mutex<usize>);
#[async_trait]
impl Channel for Quiet {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        Ok(Vec::new())
    }
    async fn send(&self, _: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        let mut n = self.0.lock().unwrap();
        *n += 1;
        Ok(SendReceipt { message_id: Some(1000 + *n as i64), ambiguous: false, chunks_sent: 1, queued_tail: false })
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

#[tokio::test]
#[ignore]
async fn time_a_turn_with_an_instant_model() {
    let dir = std::env::temp_dir().join(format!("stick-speed-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.yaml");
    fs::write(&path, format!("paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n", dir.display())).unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let t0 = Instant::now();
    let agent = Agent::new(
        10,
        Arc::new(SqliteStore::open(&dir).unwrap()) as Arc<dyn Store>,
        Arc::new(Instant0) as Arc<dyn Provider>,
        Arc::new(Quiet::default()) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    println!("start: {:?}", t0.elapsed());
    let lines = [
        "what's 17 times 23?",
        "remember that my sister's name is Asha",
        "what's my sister called?",
        "thanks",
        "tell me a fact about Pune",
    ];
    let mut times = Vec::new();
    for i in 0..40 {
        let t = Instant::now();
        agent.process_batch(vec![says(10 + i, lines[i as usize % lines.len()])]).await;
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let mut sorted = times.clone();
    sorted.sort_by(f64::total_cmp);
    println!(
        "turns: first {:.1} ms, median {:.1} ms, p90 {:.1} ms, max {:.1} ms",
        times[0], sorted[20], sorted[36], sorted[39]
    );
    let _ = fs::remove_dir_all(&dir);
}
