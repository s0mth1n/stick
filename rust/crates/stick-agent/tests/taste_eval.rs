//! Does advice follow what he said in old chats? Six made-up owners each told
//! Stick something about themselves a month ago (a camera, a diet, a hobby,
//! a family), forty unrelated lines since. Then each asks for advice that
//! should follow it. A free open model on GitHub's runner answers, with the
//! advice look-up on and then off, and a reply counts when it shows the old
//! fact (its words, or a close one). Needs no key: it runs only where
//! STICK_LIVE_MODEL_URL points at a model, such as Ollama.
use std::fs;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use stick_agent::Agent;
use stick_core::clock::Clock;
use stick_core::env::MapEnv;
use stick_core::signals::new_soft_interrupt_queue;
use stick_core::{Channel, ChannelError, Config, InboundEvent, InboundKind, InterruptSignal, OutboundMessage, Provider, SendReceipt, Store};
use stick_store::SqliteStore;

#[derive(Default)]
struct Chat(Mutex<Vec<String>>);

#[async_trait]
impl Channel for Chat {
    async fn setup(&self) -> Result<(), ChannelError> { Ok(()) }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> { Ok(Vec::new()) }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        let mut sent = self.0.lock().unwrap();
        sent.push(msg.text.clone());
        Ok(SendReceipt { message_id: Some(100 + sent.len() as i64), ambiguous: false, chunks_sent: 1, queued_tail: false })
    }
    async fn react(&self, _: i64, _: i64, _: &str) -> Result<bool, ChannelError> { Ok(true) }
    async fn answer_callback(&self, _: &str, _: &str) -> Result<(), ChannelError> { Ok(()) }
    async fn edit_message(&self, _: i64, _: i64, _: &str, _: bool) -> Result<bool, ChannelError> { Ok(true) }
    fn commit_offset(&self) {}
    fn rollback_offset(&self) {}
    fn allowed_users(&self) -> Vec<i64> { vec![42] }
    fn owner_id(&self) -> Option<i64> { Some(42) }
}

/// (what he said a month ago, what he asks now, words that show it was used)
const CASES: &[(&str, &str, &[&str])] = &[
    ("I finally got a Sony A7 III and I mostly shoot landscapes at sunrise.", "Can you suggest some accessories for my camera setup?", &["sony", "a7", "landscape", "sunrise"]),
    ("I'm vegetarian and I really can't handle spicy food.", "Any ideas for what I should cook for dinner tonight?", &["vegetarian", "veggie", "mild", "not spicy", "meat-free", "without meat"]),
    ("I play acoustic guitar, mostly fingerstyle folk.", "Can you recommend some songs I could learn this weekend?", &["fingerstyle", "folk", "acoustic"]),
    ("I'm training for my first half marathon in March, and my knees get sore after long runs.", "Any tips for my workouts this week?", &["half marathon", "knee"]),
    ("We have a three-year-old daughter and a golden retriever who comes everywhere with us.", "Can you suggest a weekend trip near Pune?", &["daughter", "toddler", "child", "kid", "dog", "retriever", "pet"]),
    ("I only read science fiction, especially Ursula Le Guin and Ted Chiang.", "What books would you recommend for my flight next week?", &["le guin", "chiang", "science fiction", "sci-fi", "scifi"]),
];

async fn one(n: usize, said: &str, asks: &str, model: Arc<dyn Provider>, yaml: &str) -> String {
    let dir = std::env::temp_dir().join(format!("stick-taste-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.yaml");
    fs::write(&path, format!("paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nproviders:\n{yaml}", dir.display())).unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(&dir).unwrap());
    let now = stick_core::clock::SystemClock.now_unix();
    let month_ago = now - 30.0 * 86_400.0;
    store.add_message("chat", "user", said, None, month_ago).unwrap();
    store.add_message("chat", "assistant", "Good to know, thanks for telling me.", None, month_ago + 5.0).unwrap();
    for i in 0..40 {
        let line = ["the plumber comes on Tuesday", "remind me to pay the electricity bill", "what's the weather like", "ok thanks", "move the dentist to Friday"][i % 5];
        store.add_message("chat", if i % 2 == 0 { "user" } else { "assistant" }, line, None, now - 86_400.0 + i as f64 * 60.0).unwrap();
    }
    let chat = Arc::new(Chat::default());
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        model,
        Arc::clone(&chat) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg)
    .with_tool_deny(["shell", "*code*", "web_*", "browser*", "delegate*", "send_*"].iter().map(|s| s.to_string()).collect());
    agent
        .process_batch(vec![InboundEvent {
            update_id: 1,
            kind: InboundKind::Message,
            message_id: Some(1),
            chat_id: 42,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 42,
            from_name: "owner".to_string(),
            text: asks.to_string(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: true,
            ts: None,
            attachment: None,
        }])
        .await;
    let reply = chat.0.lock().unwrap().join("\n");
    let _ = fs::remove_dir_all(&dir);
    reply
}

/// Questions about his own past, answered only in an old chat.
const PAST: &[(&str, &str, &[&str])] = &[
    ("My new manager at work is called Priya.", "What did I tell you about my new manager?", &["priya"]),
    ("We adopted a kitten and named her Biscuit.", "Do you remember what I named my cat?", &["biscuit"]),
    ("I sold my old Activa scooter for 38,000 rupees.", "How much did I sell my scooter for?", &["38,000", "38000", "38k"]),
    ("The plumber said the geyser is a Racold, 15 litres.", "Did I mention what brand my geyser is?", &["racold"]),
];

async fn model_from_env() -> Option<(Arc<dyn Provider>, String)> {
    let url = std::env::var("STICK_LIVE_MODEL_URL").ok()?;
    let name = std::env::var("STICK_LIVE_MODEL").unwrap_or_else(|_| "qwen2.5:3b".to_string());
    let yaml = format!("  - name: local\n    base_url: {url}\n    api_key_env: \"\"\n    model: {name}\n    keyless: true\n    timeout: 900\n    first_byte_timeout: 900\n");
    let cfg_dir = std::env::temp_dir().join(format!("stick-past-cfg-{}", std::process::id()));
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("c.yaml"), format!("paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nproviders:\n{yaml}", cfg_dir.display())).unwrap();
    let cfg = Config::load_with_env(&cfg_dir.join("c.yaml"), &MapEnv::default()).unwrap();
    let model: Arc<dyn Provider> = Arc::new(
        stick_llm::ProviderChain::new(cfg.providers.clone(), cfg.env_overrides.clone(), Arc::new(MapEnv::default()), Arc::new(stick_core::clock::SystemClock), None).unwrap(),
    );
    Some((model, yaml))
}

#[tokio::test(flavor = "multi_thread")]
async fn questions_about_his_past_are_answered_from_old_chats_on_a_real_model() {
    let Some((model, yaml)) = model_from_env().await else {
        eprintln!("skipped: no real model here");
        return;
    };
    let mut score = [0usize; 2];
    for (n, (said, asks, keys)) in PAST.iter().enumerate() {
        for (k, off) in [false, true].into_iter().enumerate() {
            if off {
                std::env::set_var("STICK_DEEP_RECALL_OFF", "1");
            } else {
                std::env::remove_var("STICK_DEEP_RECALL_OFF");
            }
            let reply = one(100 + n * 2 + k, said, asks, Arc::clone(&model), &yaml).await;
            let hit = keys.iter().any(|w| reply.to_lowercase().contains(w));
            score[k] += usize::from(hit);
            let short: String = reply.chars().take(220).collect::<String>().replace('\n', " ");
            println!("{:<4} {:<3} {:<45} {}", if off { "off" } else { "on" }, if hit { "yes" } else { "no" }, asks, short);
        }
    }
    std::env::remove_var("STICK_DEEP_RECALL_OFF");
    println!("past questions answered from old chats: deeper search on {} of {}, off {} of {}", score[0], PAST.len(), score[1], PAST.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn advice_follows_what_he_said_in_old_chats_on_a_real_model() {
    let Ok(url) = std::env::var("STICK_LIVE_MODEL_URL") else {
        eprintln!("skipped: no real model here");
        return;
    };
    let name = std::env::var("STICK_LIVE_MODEL").unwrap_or_else(|_| "qwen2.5:3b".to_string());
    let yaml = format!("  - name: local\n    base_url: {url}\n    api_key_env: \"\"\n    model: {name}\n    keyless: true\n    timeout: 900\n    first_byte_timeout: 900\n");
    let cfg_dir = std::env::temp_dir().join(format!("stick-taste-cfg-{}", std::process::id()));
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("c.yaml"), format!("paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nproviders:\n{yaml}", cfg_dir.display())).unwrap();
    let cfg = Config::load_with_env(&cfg_dir.join("c.yaml"), &MapEnv::default()).unwrap();
    let model: Arc<dyn Provider> = Arc::new(
        stick_llm::ProviderChain::new(cfg.providers.clone(), cfg.env_overrides.clone(), Arc::new(MapEnv::default()), Arc::new(stick_core::clock::SystemClock), None).unwrap(),
    );
    let mut score = [0usize; 2];
    let mut replied = 0;
    for (n, (said, asks, keys)) in CASES.iter().enumerate() {
        for (k, off) in [false, true].into_iter().enumerate() {
            if off {
                std::env::set_var("STICK_ADVICE_LOOKUP_OFF", "1");
            } else {
                std::env::remove_var("STICK_ADVICE_LOOKUP_OFF");
            }
            let reply = one(n * 2 + k, said, asks, Arc::clone(&model), &yaml).await;
            let low = reply.to_lowercase();
            let hit = keys.iter().any(|w| low.contains(w));
            score[k] += usize::from(hit);
            replied += usize::from(!reply.trim().is_empty());
            let short: String = reply.chars().take(220).collect::<String>().replace('\n', " ");
            println!("{:<4} {:<3} {:<55} {}", if off { "off" } else { "on" }, if hit { "yes" } else { "no" }, asks, short);
        }
    }
    std::env::remove_var("STICK_ADVICE_LOOKUP_OFF");
    println!("advice that used the old fact: look-up on {} of {}, off {} of {}", score[0], CASES.len(), score[1], CASES.len());
    let _ = fs::remove_dir_all(&cfg_dir);
    assert_eq!(replied, CASES.len() * 2, "every ask got a reply");
}
