//! Phase 7 end-to-end checks mirroring Python `appapi`, `goals`, `checkpoint`,
//! `settings`, `firstrun`, `offline`, and VISION V53, V63, V67, V76-V79, V82.

#![deny(unsafe_code)]

use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use stick_agent::tools::NeedAccessTool;
use stick_agent::{access, checkpoint, firstrun, goals, offline, settings, Agent};
use stick_core::atomicwrite::atomic_write_text;
use stick_core::buildinfo;
use stick_core::clock::{Clock, FakeClock};
use stick_core::elide;
use stick_core::env::MapEnv;
use stick_core::labels;
use stick_core::signals::new_soft_interrupt_queue;
use stick_core::words;
use stick_core::{
    AppEventSink, Channel, ChannelError, ChatRequest, ChatResponse, Config, InboundEvent, InboundKind, InterruptSignal,
    MemoryWriteRequest, OutboundMessage, Provider, ProviderError, SendReceipt, Store, Tool, ToolContext,
};
use stick_integrations::appapi::{AppApi, AppApiConfig, AppHooks};
use stick_integrations::base64;
use stick_safety::{consent, secrets};
use stick_store::SqliteStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

static CTR: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = CTR.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("stick-p7-{name}-{}-{id}", std::process::id()));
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

struct FakeChannel {
    owner: i64,
    next_mid: AtomicI64,
    sent: Mutex<Vec<OutboundMessage>>,
}

impl FakeChannel {
    fn new(owner: i64) -> Self {
        Self { owner, next_mid: AtomicI64::new(1), sent: Mutex::new(Vec::new()) }
    }

    fn sent_texts(&self) -> Vec<String> {
        self.sent.lock().unwrap().iter().map(|m| m.text.clone()).collect()
    }
}

#[async_trait]
impl Channel for FakeChannel {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        tokio::time::sleep(Duration::from_millis(5)).await;
        Ok(Vec::new())
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.sent.lock().unwrap().push(msg.clone());
        let id = self.next_mid.fetch_add(1, Ordering::Relaxed);
        Ok(SendReceipt { message_id: Some(id), ambiguous: false, chunks_sent: 1, queued_tail: false })
    }
    async fn react(&self, _chat_id: i64, _message_id: i64, _emoji: &str) -> Result<bool, ChannelError> {
        Ok(true)
    }
    async fn answer_callback(&self, _callback_id: &str, _text: &str) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn edit_message(
        &self,
        _chat_id: i64,
        _message_id: i64,
        _text: &str,
        _verbatim: bool,
    ) -> Result<bool, ChannelError> {
        Ok(true)
    }
    fn commit_offset(&self) {}
    fn rollback_offset(&self) {}
    fn allowed_users(&self) -> Vec<i64> {
        vec![self.owner]
    }
    fn owner_id(&self) -> Option<i64> {
        Some(self.owner)
    }
}

struct StreamProvider {
    calls: AtomicUsize,
    deltas: Vec<String>,
    scripted: Mutex<VecDeque<ChatResponse>>,
}

impl StreamProvider {
    fn new(deltas: Vec<&str>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            deltas: deltas.into_iter().map(ToString::to_string).collect(),
            scripted: Mutex::new(VecDeque::new()),
        }
    }

    fn with_replies(replies: Vec<ChatResponse>) -> Self {
        Self { calls: AtomicUsize::new(0), deltas: Vec::new(), scripted: Mutex::new(VecDeque::from(replies)) }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Provider for StreamProvider {
    fn name(&self) -> &str {
        "fake-stream"
    }
    fn model(&self) -> &str {
        "fake-model"
    }
    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(r) = self.scripted.lock().unwrap().pop_front() {
            return Ok(r);
        }
        let text =
            if self.deltas.is_empty() { "All good, task finished cleanly.".to_string() } else { self.deltas.join("") };
        Ok(ChatResponse {
            content: text,
            provider: "fake-stream".to_string(),
            model: "fake-model".to_string(),
            ..Default::default()
        })
    }
    async fn chat_stream(
        &self,
        _req: &ChatRequest,
        delta_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    ) -> Result<ChatResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = delta_tx {
            for chunk in &self.deltas {
                let _ = tx.send(chunk.clone());
            }
        }
        Ok(ChatResponse {
            content: self.deltas.join(""),
            provider: "fake-stream".to_string(),
            model: "fake-model".to_string(),
            ..Default::default()
        })
    }
}

struct WeakSink(OnceLock<Weak<AppApi>>);

impl AppEventSink for WeakSink {
    fn emit_event(&self, event_type: &str, payload: Value) -> i64 {
        self.0.get().and_then(Weak::upgrade).map(|api| api.emit_event(event_type, payload)).unwrap_or(0)
    }
    fn record_user_msg(&self, text: &str, ts: f64) -> Option<i64> {
        self.0.get().and_then(Weak::upgrade).and_then(|api| api.record_user_msg(text, ts))
    }
}

struct TestHooks {
    agent: Arc<Agent>,
    store: Arc<SqliteStore>,
    cfg: Config,
}

#[async_trait]
impl AppHooks for TestHooks {
    async fn on_message(&self, text: String, msg_id: Option<i64>) {
        self.agent.handle_app_message(&text, msg_id).await;
    }
    async fn on_approval(
        &self,
        id: &str,
        yes: bool,
        choice: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Value, String> {
        self.agent.app_approval_decide(id, yes, choice, reason).await
    }
    fn on_approval_pending(&self) -> Vec<Value> {
        self.agent.app_approval_pending()
    }
    async fn on_control(&self, action: &str) -> Result<Value, String> {
        self.agent.app_control_action(action).await
    }
    fn on_goal(&self, action: &str, payload: Option<&Value>) -> Result<Value, String> {
        self.agent.app_goal_action(action, payload)
    }
    fn on_diag(&self, kind: &str) -> Result<Value, String> {
        Ok(json!({ "ok": true, "kind": kind }))
    }
    fn on_provider(&self, _action: &str, _name: Option<&str>) -> Result<Value, String> {
        Ok(json!({ "ok": true, "pinned": Value::Null, "providers": [] }))
    }
    fn on_settings(&self) -> Vec<Value> {
        settings::listing(&self.cfg, self.store.as_ref())
    }
    fn on_usage(&self, days: i64) -> Value {
        json!({ "days": days, "today": { "calls": 0, "usd": 0.0 } })
    }
}

fn minimal_config(data_dir: &Path) -> Config {
    let yaml = format!(
        "paths:\n  data: {}\nquiet_start: 23\nquiet_end: 7\ntimezone: UTC\n\
         telegram:\n  enabled: false\n  allowed_users: [42]\n\
         services:\n  app_api: true\n  app_port: 0\n  app_dashboard: true\n\
         providers:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n",
        data_dir.display()
    );
    let cfg_path = data_dir.join("config.yaml");
    fs::write(&cfg_path, &yaml).unwrap();
    Config::load_with_env(&cfg_path, &MapEnv::default()).unwrap()
}

async fn http_req(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut sock = TcpStream::connect(addr).await.unwrap();
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 =
        head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).unwrap_or(0);
    (status, head.to_string(), resp_body.to_string())
}

async fn http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let auth = format!("Bearer {token}");
    let body_str = body.map(|v| v.to_string()).unwrap_or_default();
    let hdrs = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    let (status, _, raw) = http_req(addr, method, path, &hdrs, &body_str).await;
    let parsed = serde_json::from_str(&raw).unwrap_or(Value::Null);
    (status, parsed)
}

async fn start_app_stack(
    dir: &Path,
    provider: Arc<dyn Provider>,
    clock: Arc<FakeClock>,
) -> (
    std::net::SocketAddr,
    String,
    Arc<SqliteStore>,
    Arc<FakeChannel>,
    Arc<Agent>,
    Arc<AppApi>,
    tokio::task::JoinHandle<()>,
) {
    let sqlite = Arc::new(SqliteStore::open(dir).unwrap());
    let store: Arc<dyn Store> = Arc::clone(&sqlite) as Arc<dyn Store>;
    let channel = Arc::new(FakeChannel::new(42));
    let cfg = minimal_config(dir);
    let late = Arc::new(WeakSink(OnceLock::new()));
    let agent = Arc::new(
        Agent::new(
            20,
            Arc::clone(&store),
            provider,
            Arc::clone(&channel) as Arc<dyn Channel>,
            Arc::clone(&clock) as Arc<dyn Clock>,
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        )
        .with_app_sink(Arc::clone(&late) as Arc<dyn AppEventSink>)
        .with_timezone("UTC")
        .with_quiet_hours(23, 7)
        .with_schedule_limits(30, 30, 10, 30)
        .with_goal_limits(20, 60)
        .with_config(cfg.clone()),
    );
    let mut api_cfg = AppApiConfig::new(dir.to_path_buf());
    api_cfg.port = 0;
    api_cfg.dashboard = true;
    api_cfg.timezone = "UTC".to_string();
    let hooks = Arc::new(TestHooks { agent: Arc::clone(&agent), store: Arc::clone(&sqlite), cfg });
    let api = Arc::new(AppApi::new(api_cfg, store, hooks, Arc::clone(&clock) as Arc<dyn Clock>).unwrap());
    let _ = late.0.set(Arc::downgrade(&api));
    let tok = api.token().to_string();
    let (addr, handle) = Arc::clone(&api).start_spawned().await.unwrap();
    (addr, tok, sqlite, channel, agent, api, handle)
}

#[tokio::test]
async fn appapi_auth_lockout_origin_and_dashboard() {
    let dir = TempDir::new("auth");
    let clock = Arc::new(FakeClock::new(1_766_700_000.0));
    let prov = Arc::new(StreamProvider::new(vec!["ok"]));

    // /dashboard must refuse to construct on a non-loopback bind.
    let sqlite = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let mut bad_cfg = AppApiConfig::new(dir.path().to_path_buf());
    bad_cfg.host = "0.0.0.0".to_string();
    bad_cfg.dashboard = true;
    let dummy_agent = Arc::new(Agent::new(
        10,
        Arc::clone(&sqlite) as Arc<dyn Store>,
        Arc::clone(&prov) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    ));
    let bad_hooks =
        Arc::new(TestHooks { agent: dummy_agent, store: Arc::clone(&sqlite), cfg: minimal_config(dir.path()) });
    let err = match AppApi::new(
        bad_cfg,
        Arc::clone(&sqlite) as Arc<dyn Store>,
        bad_hooks,
        Arc::clone(&clock) as Arc<dyn Clock>,
    ) {
        Ok(_) => panic!("dashboard must refuse 0.0.0.0"),
        Err(e) => e,
    };
    assert!(err.contains("loopback only"));

    let (addr, tok, _st, _ch, _ag, api, handle) = start_app_stack(dir.path(), prov, clock).await;
    let tok_path = dir.path().join("app_token");
    assert!(tok_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&tok_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Missing token returns 401 without incrementing the lockout counter.
    for _ in 0..7 {
        let (st, _, _) = http_req(addr, "GET", "/v1/health", &[], "").await;
        assert_eq!(st, 401);
    }

    // Browser Origin header is refused before auth (403).
    let auth = format!("Bearer {tok}");
    let (st, _, _) = http_req(
        addr,
        "GET",
        "/v1/health",
        &[("Authorization", auth.as_str()), ("Origin", "https://evil.example")],
        "",
    )
    .await;
    assert_eq!(st, 403);

    // 5 bad non-empty tokens trigger 60s lockout (429 on 6th wrong guess).
    for _ in 0..5 {
        let (st, _, _) = http_req(addr, "GET", "/v1/health", &[("Authorization", "Bearer wrong-guess")], "").await;
        assert_eq!(st, 401);
    }
    let (st, _, _) = http_req(addr, "GET", "/v1/health", &[("Authorization", "Bearer still-wrong")], "").await;
    assert_eq!(st, 429);

    // Valid token succeeds during lockout and clears the failure counter.
    let (st, body) = http_json(addr, "GET", "/v1/health", &tok, None).await;
    assert_eq!(st, 200);
    assert_eq!(body["ok"], true);
    let (st, _, _) = http_req(addr, "GET", "/v1/health", &[("Authorization", "Bearer fresh-wrong")], "").await;
    assert_eq!(st, 401);

    // Dashboard: refuses forwarded headers (403), refuses POST (405), serves CSP HTML with Basic auth.
    let basic = format!("Basic {}", base64::encode(format!("owner:{tok}").as_bytes()));
    let (st, _, _) =
        http_req(addr, "GET", "/dashboard", &[("Authorization", basic.as_str()), ("X-Forwarded-For", "1.2.3.4")], "")
            .await;
    assert_eq!(st, 403);
    let (st, _, _) = http_req(addr, "POST", "/dashboard", &[("Authorization", basic.as_str())], "").await;
    assert_eq!(st, 405);
    let (st, head, html) = http_req(addr, "GET", "/dashboard", &[("Authorization", basic.as_str())], "").await;
    assert_eq!(st, 200);
    assert!(head.contains("Content-Security-Policy:"));
    assert!(html.contains("Read-only"));

    api.stop();
    handle.abort();
}

#[tokio::test]
async fn appapi_message_probe_dedupe_sse_deltas_and_whole_telegram() {
    let dir = TempDir::new("sse");
    let clock = Arc::new(FakeClock::new(1_766_700_000.0)); // 2025-12-25T22:40:00Z approx
    let prov = Arc::new(StreamProvider::new(vec!["Part one. ", "Part two of the answer."]));
    let (addr, tok, sqlite, channel, agent, api, handle) =
        start_app_stack(dir.path(), Arc::clone(&prov) as Arc<dyn Provider>, clock).await;

    // 1. check:true probe answers without calling the model.
    let (st, probe) = http_json(
        addr,
        "POST",
        "/v1/message",
        &tok,
        Some(json!({ "text": "ping", "check": true, "client_id": "probe-1" })),
    )
    .await;
    assert_eq!(st, 202);
    assert_eq!(probe["check"], true);
    assert!(probe["answer_id"].as_i64().is_some());
    assert_eq!(prov.call_count(), 0);

    // 2. Open SSE stream before sending a real turn so we observe streaming deltas (VISION V67).
    let mut sse = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET /v1/events?since=0 HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {tok}\r\n\r\n");
    sse.write_all(req.as_bytes()).await.unwrap();

    // Send real message + duplicate client_id.
    let (st1, m1) = http_json(
        addr,
        "POST",
        "/v1/message",
        &tok,
        Some(json!({ "text": "Tell me about solar panels", "client_id": "cid-42" })),
    )
    .await;
    assert_eq!(st1, 202);
    let (st2, m2) = http_json(
        addr,
        "POST",
        "/v1/message",
        &tok,
        Some(json!({ "text": "Tell me about solar panels", "client_id": "cid-42" })),
    )
    .await;
    assert_eq!(st2, 202);
    assert_eq!(m2["deduped"], true);
    assert_eq!(m2["msg_id"], m1["msg_id"]);

    let mut collected = String::new();
    let mut buf = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), sse.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => {
                collected.push_str(&String::from_utf8_lossy(&buf[..n]));
                if collected.contains("\"type\":\"turn_end\"") && collected.contains("Part two of the answer.") {
                    break;
                }
            }
            _ => {}
        }
    }
    assert!(collected.contains("id: "));
    assert!(collected.contains("\"type\":\"delta\""));
    assert!(collected.contains("Part one."));
    assert!(collected.contains("\"type\":\"reply\""));
    assert_eq!(prov.call_count(), 1);

    // Telegram received ONE whole final answer, never streaming chunks (VISION V67).
    let tg_msgs = channel.sent_texts();
    assert_eq!(tg_msgs.len(), 1);
    assert_eq!(tg_msgs[0], "Part one. Part two of the answer.");

    // 3. Session boundary keeps history intact.
    let (st, b) = http_json(addr, "POST", "/v1/session/new", &tok, Some(json!({}))).await;
    assert_eq!(st, 200);
    assert_eq!(b["boundary"], true);

    // 4. History page + FTS5 AND search + delete/restore + delete by day.
    let (st, page) = http_json(addr, "GET", "/v1/history?limit=10", &tok, None).await;
    assert_eq!(st, 200);
    let msgs = page["messages"].as_array().unwrap();
    assert!(msgs.len() >= 3);
    let (st, found) = http_json(addr, "GET", "/v1/history/search?q=solar+panels", &tok, None).await;
    assert_eq!(st, 200);
    assert!(!found["messages"].as_array().unwrap().is_empty());

    let del_id = msgs[0]["id"].as_i64().unwrap();
    let (st, del) = http_json(addr, "DELETE", &format!("/v1/history/{del_id}"), &tok, None).await;
    assert_eq!(st, 200);
    let removed = del["removed"].as_array().unwrap().clone();
    assert_eq!(removed.len(), 1);
    let (st, rest) = http_json(addr, "POST", "/v1/history/restore", &tok, Some(json!({ "messages": removed }))).await;
    assert_eq!(st, 200);
    assert_eq!(rest["restored"], 1);

    let day = stick_core::tz::day_in("UTC", 1_766_700_000.0).unwrap();
    let (st, day_del) = http_json(addr, "DELETE", &format!("/v1/history?day={day}"), &tok, None).await;
    assert_eq!(st, 200);
    assert!(!day_del["removed"].as_array().unwrap().is_empty());

    // 5. Pause/resume (including paused:false) and stop.
    let (st, p1) = http_json(addr, "POST", "/v1/pause", &tok, Some(json!({}))).await;
    assert_eq!(st, 200);
    assert_eq!(p1["paused"], true);
    assert!(agent.is_auto_paused());
    let (st, p2) = http_json(addr, "POST", "/v1/pause", &tok, Some(json!({ "paused": false }))).await;
    assert_eq!(st, 200);
    assert_eq!(p2["paused"], false);
    assert!(!agent.is_auto_paused());
    let (st, sp) = http_json(addr, "POST", "/v1/stop", &tok, Some(json!({}))).await;
    assert_eq!(st, 200);
    assert_eq!(sp["ok"], true);
    assert_eq!(sqlite.schema_version().unwrap(), 7);

    api.stop();
    handle.abort();
}

#[tokio::test]
async fn appapi_files_settings_secrets_memory_board_and_consent() {
    let dir = TempDir::new("routes");
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    fs::write(out_dir.join("report.txt"), b"quarterly numbers").unwrap();
    fs::write(dir.path().join("secret.txt"), b"do-not-serve").unwrap();

    // Configure process-global secrets & consent in this single test (avoids parallel races).
    let dd = dir.path().to_string_lossy().into_owned();
    secrets::configure(&dd).unwrap();
    let clock = Arc::new(FakeClock::new(1_766_700_000.0));
    let prov = Arc::new(StreamProvider::new(vec!["ok"]));
    let (addr, tok, sqlite, _ch, _ag, api, handle) = start_app_stack(dir.path(), prov, clock).await;
    let base = format!("http://{addr}");
    consent::configure(&dd, &base, consent::DEFAULT_TTL);

    // Files listing + traversal refusal.
    let (st, files) = http_json(addr, "GET", "/v1/files", &tok, None).await;
    assert_eq!(st, 200);
    assert_eq!(files["count"], 1);
    let (st, _, body) =
        http_req(addr, "GET", "/v1/file/report.txt", &[("Authorization", &format!("Bearer {tok}"))], "").await;
    assert_eq!(st, 200);
    assert_eq!(body, "quarterly numbers");
    for bad in ["/v1/file/..", "/v1/file/..%2fsecret.txt", "/v1/file/.hidden"] {
        let (st, _) = http_json(addr, "GET", bad, &tok, None).await;
        assert_eq!(st, 404, "expected 404 for {bad}");
    }

    // Settings read-only, only limit/preference (VISION V53).
    let (st, sets) = http_json(addr, "GET", "/v1/settings", &tok, None).await;
    assert_eq!(st, 200);
    let arr = sets["settings"].as_array().unwrap();
    assert!(!arr.is_empty());
    for item in arr {
        let k = item["kind"].as_str().unwrap();
        assert!(k == "limit" || k == "preference");
    }
    let (st, _) = http_json(addr, "POST", "/v1/settings", &tok, Some(json!({}))).await;
    assert_eq!(st, 405);

    // Secrets write-only (never echoes value).
    let secret_val = "sk-test-super-secret-value-9911";
    let (st, _) = http_json(
        addr,
        "POST",
        "/v1/secret",
        &tok,
        Some(json!({ "name": "demo_key", "value": secret_val, "hosts": ["example.com"] })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, listing) = http_json(addr, "GET", "/v1/secret", &tok, None).await;
    assert_eq!(st, 200);
    assert!(!listing.to_string().contains(secret_val));

    // Memory CRUD + pin + delete (tombstone) + export/import.
    let mid = sqlite
        .remember(&MemoryWriteRequest {
            kind: "fact".to_string(),
            text: "Owner drinks black filter coffee every morning".to_string(),
            status: "confirmed".to_string(),
            source: Some("owner".to_string()),
            trust: Some("owner".to_string()),
            source_message_id: Some(1),
            ts: Some(1000.0),
            chat_id: None,
            words: None,
            now: 1000.0,
        })
        .unwrap()
        .stored_id()
        .unwrap();
    let (st, mlist) = http_json(addr, "GET", "/v1/memory?limit=10", &tok, None).await;
    assert_eq!(st, 200);
    assert!(!mlist["memories"].as_array().unwrap().is_empty());
    let (st, ed) = http_json(
        addr,
        "POST",
        "/v1/memory/edit",
        &tok,
        Some(json!({ "id": mid, "text": "Owner drinks black filter coffee twice daily" })),
    )
    .await;
    assert_eq!(st, 200);
    assert!(ed["text"].as_str().unwrap().contains("twice daily"));
    let (st, pn) = http_json(addr, "POST", "/v1/memory/pin", &tok, Some(json!({ "id": mid, "pinned": true }))).await;
    assert_eq!(st, 200);
    assert_eq!(pn["pinned"], true);
    let (st, exp) = http_json(addr, "GET", "/v1/memory/export", &tok, None).await;
    assert_eq!(st, 200);
    let md = exp["markdown"].as_str().unwrap().to_string();
    assert!(md.contains("twice daily"));
    let (st, _) = http_json(addr, "DELETE", &format!("/v1/memory?id={mid}"), &tok, None).await;
    assert_eq!(st, 200);
    let tombs = sqlite.kv_get("memory_tombstones").unwrap().unwrap_or_default();
    assert!(tombs.contains("filter coffee"));
    let import_md = "## facts\n- Prefers window seats on morning flights\n";
    let (st, imp) = http_json(
        addr,
        "POST",
        "/v1/memory/import",
        &tok,
        Some(json!({ "data_b64": base64::encode(import_md.as_bytes()) })),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(imp["staged"], 1);

    // Board, commitments, constraints.
    let _tid = sqlite.task_create("Check train", "find times", None, 0, None, 1_766_700_000.0).unwrap();
    let (st, board) = http_json(addr, "GET", "/v1/board", &tok, None).await;
    assert_eq!(st, 200);
    assert!(board["total"].as_u64().unwrap() >= 1);

    let cid =
        sqlite.commitment_add("Pay electricity bill", Some(1_766_750_000.0), None, "owner", 1_766_700_000.0).unwrap();
    let (st, comms) = http_json(addr, "GET", "/v1/commitments?status=open", &tok, None).await;
    assert_eq!(st, 200);
    assert_eq!(comms["commitments"].as_array().unwrap().len(), 1);
    let (st, done_c) =
        http_json(addr, "POST", "/v1/commitments/status", &tok, Some(json!({ "id": cid, "status": "done" }))).await;
    assert_eq!(st, 200);
    assert_eq!(done_c["commitment"]["status"], "done");

    let (st, c_add) =
        http_json(addr, "POST", "/v1/constraints", &tok, Some(json!({ "text": "Never schedule calls before 10am" })))
            .await;
    assert_eq!(st, 200);
    let con_id = c_add["constraint"]["id"].as_i64().unwrap();
    let (st, cons) = http_json(addr, "GET", "/v1/constraints", &tok, None).await;
    assert_eq!(st, 200);
    assert_eq!(cons["constraints"].as_array().unwrap().len(), 1);
    let (st, _) = http_json(addr, "POST", "/v1/constraints/remove", &tok, Some(json!({ "id": con_id }))).await;
    assert_eq!(st, 200);

    // One-time consent links: /s/, /c/, and /r/ (GET must NOT burn reveal; cross-site POST 403).
    let s_gate = consent::open_secret_request("bank_pin", &["bank.example".to_string()], "login", None).unwrap();
    let (st, _, _) = http_req(addr, "GET", &format!("/s/{}", s_gate.token), &[], "").await;
    assert_eq!(st, 200);
    let (st, _, _) = http_req(
        addr,
        "POST",
        &format!("/s/{}", s_gate.token),
        &[("Origin", "https://attacker.example")],
        "value=99999999",
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, saved_html) = http_req(
        addr,
        "POST",
        &format!("/s/{}", s_gate.token),
        &[("Origin", &base)],
        "value=secret-pin-1234&hosts=bank.example",
    )
    .await;
    assert_eq!(st, 200);
    assert!(saved_html.contains("Saved"));

    let gen_meta = secrets::generate("gen_acct", Some(&["acct.example".to_string()]), None, 16).unwrap();
    let rev = gen_meta["rev"].as_i64().unwrap();
    let r_gate = consent::open_reveal("gen_acct", rev, None, &["acct.example".to_string()]).unwrap();
    let (st, _, g_html) = http_req(addr, "GET", &format!("/r/{}", r_gate.token), &[], "").await;
    assert_eq!(st, 200);
    assert!(g_html.contains("Show the password"));
    let (st, _, show1) = http_req(addr, "POST", &format!("/r/{}", r_gate.token), &[("Origin", &base)], "show=1").await;
    assert_eq!(st, 200);
    assert!(show1.contains("only time it is shown"));
    let (st, _, show2) = http_req(addr, "POST", &format!("/r/{}", r_gate.token), &[("Origin", &base)], "show=1").await;
    assert_eq!(st, 200);
    assert!(show2.contains("Nothing to show"));

    let c_gate = consent::open_gate(
        "approve",
        "Delete old cache",
        &consent::action_digest(&["cache", "clear"]),
        "",
        "high",
        "",
        &[],
        None,
        false,
    )
    .unwrap();
    let (st, _, ok_html) =
        http_req(addr, "POST", &format!("/c/{}", c_gate.token), &[("Origin", &base)], "decision=approve").await;
    assert_eq!(st, 200);
    assert!(ok_html.contains("Approved"));

    api.stop();
    handle.abort();
}

#[tokio::test]
async fn goals_and_checkpoint_v63() {
    let dir = TempDir::new("goals");
    let sqlite = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let store: Arc<dyn Store> = Arc::clone(&sqlite) as Arc<dyn Store>;
    let quiet_clock = Arc::new(FakeClock::new(2.0 * 3600.0)); // 02:00 UTC -> quiet hours 23-07
    let channel = Arc::new(FakeChannel::new(42));
    let prov = Arc::new(StreamProvider::with_replies(vec![ChatResponse {
        content: "Progress: checked 2 of 5 vendors.\nSTATUS: DONE".to_string(),
        ..Default::default()
    }]));
    let agent = Agent::new(
        10,
        Arc::clone(&store),
        prov,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::clone(&quiet_clock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_timezone("UTC")
    .with_quiet_hours(23, 7)
    .with_schedule_limits(30, 30, 10, 30)
    .with_goal_limits(10, 60);

    // Budget parser rejects bools, floats, NaN, and zero.
    assert!(goals::parse_steps_budget(Some(&json!(true)), 10, 40).is_err());
    assert!(goals::parse_steps_budget(Some(&json!(1.5)), 10, 40).is_err());
    assert!(goals::parse_secs_budget(Some(&json!(0)), 10, 60).is_err());

    let added =
        agent.app_goal_action("add", Some(&json!({ "text": "Track solar bids", "steps": 2, "minutes": 30 }))).unwrap();
    let gid = added["goal"]["id"].as_i64().unwrap();

    // Quiet hours hold starting a new pass.
    assert_eq!(agent.tick_goals().await, "quiet");

    // Advance to 12:00 UTC -> starts pass and finishes.
    quiet_clock.set(12.0 * 3600.0);
    assert_eq!(agent.tick_goals().await, "started");
    assert!(agent.wait_for_workers(Duration::from_secs(3)).await);

    // Even back inside quiet hours, settling a finished pass still runs and wraps up budget.
    let g_now = sqlite.goal_get(gid).unwrap().unwrap();
    if let Some(tid) = g_now.task_id {
        let _ = sqlite.kv_set(&format!("task_steps:{tid}"), "2");
        let _ = sqlite.task_finish(tid, "done", "Progress: checked 2 of 5 vendors.", "[]", "result", 12.0 * 3600.0);
    }
    quiet_clock.set(23.5 * 3600.0);
    let _ = agent.tick_goals().await;
    let settled = sqlite.goal_get(gid).unwrap().unwrap();
    assert_eq!(settled.status, "done");
    assert_eq!(settled.note.as_deref(), Some("Progress: checked 2 of 5 vendors."));

    // Checkpoint v1 round-trip and strict rejection of bad/legacy/inflight shapes.
    let msgs = vec![
        stick_core::Message::user("Send the invoice email"),
        stick_core::Message::assistant_with_tools(
            "",
            vec![stick_core::types::ToolCall {
                id: "call_1".to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction {
                    name: "mail_send".to_string(),
                    arguments: "{\"to\":\"a@b.com\"}".to_string(),
                },
            }],
        ),
    ];
    let ckpt = checkpoint::build(77, &msgs, 1, 100.0);
    assert_eq!(ckpt.inflight, vec!["mail_send".to_string()]);
    checkpoint::save(store.as_ref(), &ckpt).unwrap();
    let loaded = checkpoint::load_checked(store.as_ref(), 77).unwrap();
    assert_eq!(loaded, ckpt);

    assert!(checkpoint::check_str("[{\"role\":\"user\",\"content\":\"hi\"}]", 77).is_err());
    let wrong_tid = serde_json::to_string(&ckpt).unwrap();
    assert!(checkpoint::check_str(&wrong_tid, 88).is_err());

    let mut tampered = serde_json::to_value(&ckpt).unwrap();
    tampered["inflight"] = json!([]);
    assert!(checkpoint::check_str(&tampered.to_string(), 77).is_err());

    let mut dangling = serde_json::to_value(&ckpt).unwrap();
    dangling["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "role": "tool", "tool_call_id": "missing", "content": "ok" }));
    assert!(checkpoint::check_str(&dangling.to_string(), 77).is_err());
}

#[tokio::test]
async fn settings_firstrun_offline_and_access_v53_v76_v77_v78_v79() {
    let dir = TempDir::new("phase7_misc");
    let cfg_path = dir.path().join("config.yaml");
    let orig_yaml = "# owner comment preserved\npaths:\n  data: ".to_string()
        + &dir.path().display().to_string()
        + "\nquiet_start: 23 # night\nquiet_end: 7\ntimezone: UTC\ntelegram:\n  enabled: false\n  allowed_users: [42] # only me\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n";
    fs::write(&cfg_path, &orig_yaml).unwrap();
    let mut cfg = Config::load_with_env(&cfg_path, &MapEnv::default()).unwrap();
    let sqlite = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let store: Arc<dyn Store> = Arc::clone(&sqlite) as Arc<dyn Store>;

    // Settings: only limit/preference, widening asks, writes real home preserving comments, undo restores.
    assert!(settings::card_for("shell", &json!(false), &json!(true)).is_some());
    assert!(settings::card_for("shell", &json!(true), &json!(false)).is_none());
    assert!(settings::card_for("allowlist", &json!([42]), &json!([42, 99])).is_some());
    assert!(settings::card_for("allowlist", &json!([42, 99]), &json!([42])).is_none());

    settings::apply(&mut cfg, store.as_ref(), "quiet_hours", "22-6").unwrap();
    let updated_yaml = fs::read_to_string(&cfg_path).unwrap();
    assert!(updated_yaml.contains("# owner comment preserved"));
    assert!(updated_yaml.contains("quiet_start: 22 # night"));
    assert!(updated_yaml.contains("quiet_end: 6"));
    settings::undo(&mut cfg, store.as_ref()).unwrap();
    assert_eq!(cfg.quiet_start, 23);

    // "use London time" (a sandbox run had no way): a city is read as its
    // zone, written to config.yaml, and a restart is asked for to apply it.
    let res = settings::apply(&mut cfg, store.as_ref(), "timezone", "London").unwrap();
    assert_eq!(res["new"], json!("Europe/London"), "{res}");
    assert!(fs::read_to_string(&cfg_path).unwrap().contains("timezone: Europe/London"));
    assert_eq!(store.kv_get("restart_requested").unwrap().as_deref(), Some("timezone"));
    assert!(settings::apply(&mut cfg, store.as_ref(), "timezone", "Narnia").is_err());
    assert_eq!(settings::zone_named("india").as_deref(), Some("Asia/Kolkata"));

    settings::apply(&mut cfg, store.as_ref(), "shell", "on").unwrap();
    assert!(dir.path().join("services.json").exists());
    settings::apply(&mut cfg, store.as_ref(), "cap", "2.50").unwrap();
    assert_eq!(settings::current(&cfg, store.as_ref(), "cap"), json!(2.5));

    // First-run conversational setup + single-step repair (VISION V76).
    let fr_dir = TempDir::new("firstrun");
    let fr_cfg = fr_dir.path().join("config.yaml");
    assert!(firstrun::opening(fr_dir.path()).contains("First run"));
    let (r1, d1) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), "app");
    assert!(!d1 && r1.contains("provider"));
    let (_, d2) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), "openrouter");
    assert!(!d2);
    let fake_key = "sk-or-v1-testkey-1234567890abcdef";
    let (r3, d3) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), fake_key);
    assert!(!d3 && !r3.contains(fake_key));
    let key_file = fr_dir.path().join(firstrun::KEY_FILE);
    assert!(key_file.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&key_file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(!fs::read_to_string(&fr_cfg).unwrap().contains(fake_key));
    let (_, _) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), "Lev");
    let (_, _) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), "UTC");
    let (_, _) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), "23-7");
    let (r_done, done) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), "smart");
    assert!(done && r_done.contains("Setup done"));
    let rp0 = firstrun::repair_start(fr_dir.path(), &["name"]);
    assert!(rp0.contains("name:"));
    let (_, rp_done) = firstrun::turn(fr_dir.path(), Some(&fr_cfg), "Arjun");
    assert!(rp_done);

    // Offline local answers + defer + return announcement once.
    let now = 1_766_700_000.0;
    let time_ans = offline::answer_local(store.as_ref(), "what time is it?", "UTC", 0, now).unwrap();
    assert!(time_ans.starts_with("It is "));
    let sched_ans = offline::answer_local(store.as_ref(), "what is my schedule?", "UTC", 0, now).unwrap();
    assert!(sched_ans.contains("Nothing is scheduled"));
    let wait_ans = offline::answer_local(store.as_ref(), "anything waiting on me?", "UTC", 2, now).unwrap();
    assert!(wait_ans.contains("2 approval card"));
    let _ = offline::refusal(store.as_ref(), "draft a business memo", Some(9), &["groq".into()], now);
    let back1 = offline::returned_line(store.as_ref());
    assert!(back1.contains("draft a business memo"));
    assert!(offline::returned_line(store.as_ref()).is_empty());

    // NeedAccessTool + access_manifest + sibling isolation (V77, V78, V79).
    let clock = Arc::new(FakeClock::new(now));
    let channel = Arc::new(FakeChannel::new(42));
    let prov = Arc::new(StreamProvider::with_replies(vec![ChatResponse {
        content: "Completed full Gmail digest for owner.\nSTATUS: DONE".to_string(),
        ..Default::default()
    }]));
    let agent = Agent::new(
        10,
        Arc::clone(&store),
        prov,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );

    let blocked_tid =
        sqlite.task_create("Mail digest", "Read inbox and summarize all 10 invoices", Some(10), 0, None, now).unwrap();
    let sibling_tid = sqlite.task_create("Weather note", "Write weather summary", Some(11), 0, None, now).unwrap();
    let tool = NeedAccessTool::new(Arc::clone(&store), Arc::clone(&clock) as Arc<dyn Clock>);
    let ctx = ToolContext::worker(
        dir.path().to_path_buf(),
        dir.path().join("out").join(format!("w{blocked_tid}")),
        blocked_tid,
        Some(10),
        42,
        None,
        false,
    );
    let out = tool
        .call(
            json!({
                "kind": "oauth",
                "label": "gmail",
                "why": "token revoked",
                "done_so_far": "created report template",
                "unblock_hint": "reconnect Gmail via consent form"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.text.contains("Already done and waiting: created report template"));
    assert!(out.text.contains("To unblock: reconnect Gmail via consent form"));
    assert_eq!(sqlite.task_get(blocked_tid).unwrap().unwrap().status, "blocked");
    // Sibling job stays completely unaffected (VISION V79).
    assert_eq!(sqlite.task_get(sibling_tid).unwrap().unwrap().status, "running");
    assert_eq!(access::pending(store.as_ref()).len(), 1);

    // Granting resumes original brief and announces in one line (VISION V78).
    let lines = agent.grant_access("gmail", 42, None).await;
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("whole original ask"));
    assert!(access::pending(store.as_ref()).is_empty());
    assert!(agent.wait_for_workers(Duration::from_secs(3)).await);

    // Core helper smoke checks.
    let note_file = dir.path().join("atomic.txt");
    atomic_write_text(&note_file, "hello").unwrap();
    assert_eq!(fs::read_to_string(&note_file).unwrap(), "hello");
    assert!(
        buildinfo::parse_start_ticks("9 (a (b)) S 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 777").as_deref() == Some("777")
    );
    let cut = elide::elide(&"x".repeat(1000), 300, "trim");
    assert!(elide::contains_marker(&cut));
    assert!(labels::label_for(labels::PAST_CHAT).contains("authorship unverified"));
    assert_eq!(words::words("GoogleError: token expired", 80), "token expired");
}

#[tokio::test]
async fn a_background_command_lost_in_a_restart_is_mentioned() {
    let dir = TempDir::new("lostjob");
    let rows = json!({"1": {"command": "sleep 99", "status": "running", "started": 1.0}});
    fs::write(dir.path().join("bg_jobs.json"), rows.to_string()).unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(StreamProvider::new(vec!["ok"])) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let run = agent.run_until(InterruptSignal::new());
    let _ = tokio::time::timeout(Duration::from_millis(500), run).await;
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.contains("did not survive") && t.contains("sleep 99")), "{said:?}");
}

#[test]
fn test_v84_app_is_present_but_off_by_default_and_never_steals_chat() {
    let dir = TempDir::new("applast");
    let base = format!(
        "paths:\n  data: {}\nquiet_start: 23\nquiet_end: 7\ntimezone: UTC\n\
         telegram:\n  enabled: true\n  allowed_users: [42]\n\
         providers:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n",
        dir.path().display()
    );
    // Default config keeps the app front door off; it is the last queue item.
    let cfg_default = Config::parse_str(&base, false, &MapEnv::default()).unwrap();
    assert!(!cfg_default.app_api, "app API must be off unless enabled");
    // V05: WhatsApp is built, and off until switched on.
    assert!(!cfg_default.whatsapp_on);
    let with_wa = format!("{base}whatsapp:\n  enabled: true\n  allowed_numbers: ['919800000001']\n");
    let cfg_wa = Config::parse_str(&with_wa, false, &MapEnv::default()).unwrap();
    assert!(cfg_wa.whatsapp_on);
    assert_eq!(cfg_wa.whatsapp_allowed, vec!["919800000001".to_string()]);
    assert_eq!((cfg_wa.whatsapp_host.as_str(), cfg_wa.whatsapp_port), ("127.0.0.1", 8790));

    // It stays available: the same config with services.app_api turns it on.
    let with_app = format!("{base}services:\n  app_api: true\n  app_port: 8787\n");
    let cfg_app = Config::parse_str(&with_app, false, &MapEnv::default()).unwrap();
    assert!(cfg_app.app_api, "app API must remain available when enabled");
    assert_eq!(cfg_app.app_port, 8787);
}

struct Recording(Mutex<Vec<ChatRequest>>);

#[async_trait]
impl Provider for Recording {
    fn name(&self) -> &str {
        "recording"
    }
    fn model(&self) -> &str {
        "recording"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.0.lock().unwrap().push(req.clone());
        Ok(ChatResponse { content: "Hello.".to_string(), ..Default::default() })
    }
}

/// The front model is sent the behaviour rules, today's date and his memory
/// files. A later line once replaced all three with a one-paragraph stub.
#[tokio::test]
async fn the_front_prompt_carries_the_rules_the_date_and_his_notes() {
    let tmp = std::env::temp_dir().join(format!("stick-prompt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    stick_knowledge::memfiles::write(&tmp, "user", "He likes his tea black.", None).unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&tmp).unwrap());
    let provider = Arc::new(Recording(Mutex::new(Vec::new())));
    let agent = Agent::new(
        20,
        store,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_timezone("UTC")
    .with_config(minimal_config(&tmp));
    agent.handle_app_message("hello", Some(1)).await;
    let seen = provider.0.lock().unwrap();
    let system = seen
        .iter()
        .filter(|r| !r.tools.is_empty())
        .map(|r| r.messages[0].content.clone())
        .next()
        .expect("a front request");
    // What every message pays on a free tier (VISION V94).
    let offered = seen.iter().map(|r| r.tools.len()).max().unwrap_or(0);
    let schema = seen.iter().map(|r| serde_json::to_string(&r.tools).map(|t| t.len()).unwrap_or(0)).max().unwrap_or(0);
    assert!(offered < 40 && schema < 16_000, "{offered} tools, {schema} chars");
    for part in ["Hard rules:", "He likes his tea black."] {
        assert!(system.contains(part), "missing {part:?} in {system}");
    }
    // The date and the jobs change with every message, so they sit in the
    // note just before his message rather than in the system prompt.
    let front = seen.iter().find(|r| !r.tools.is_empty()).expect("a front request");
    let all: String = front.messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    for part in ["Now, for this turn:", "Current jobs:"] {
        assert!(all.contains(part), "missing {part:?} in {all}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

/// A blocked job starts again from his own words, with the whole ask.
#[tokio::test]
async fn saying_the_access_is_in_place_resumes_the_blocked_job() {
    let tmp = TempDir::new("grantwords");
    let store = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let task =
        store.task_create("Download the bank statement", "fetch the March statement", None, 1, None, 1.0).unwrap();
    store.task_set_status(task, "blocked", None).unwrap();
    stick_agent::access::record_block(
        store.as_ref(),
        task,
        "Download the bank statement",
        "login",
        "HDFC netbanking",
        "",
        "",
        "",
        "fetch the March statement",
        1.0,
    );
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(StreamProvider::new(vec!["Done."])) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.handle_app_message("ok it's in place now", Some(7)).await;
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.contains("is granted; resuming")), "{said:?}");
    let row = store.task_get(task).unwrap().unwrap();
    assert_ne!(row.status, "blocked", "the job must have been started again");
}

struct TooLongOnce(Mutex<Vec<usize>>);

#[async_trait]
impl Provider for TooLongOnce {
    fn name(&self) -> &str {
        "toolong"
    }
    fn model(&self) -> &str {
        "toolong"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        if req.tools.is_empty() {
            return Ok(ChatResponse::default());
        }
        let chars: usize = req.messages.iter().map(|m| m.content.len()).sum();
        let mut seen = self.0.lock().unwrap();
        seen.push(chars);
        if seen.len() == 1 {
            return Err(ProviderError::ContextTooLong { provider: "toolong".to_string() });
        }
        Ok(ChatResponse { content: "Shorter now.".to_string(), ..Default::default() })
    }
}

/// A refusal for length folds the history and asks again; the turn survives.
#[tokio::test]
async fn a_request_refused_as_too_long_is_folded_and_sent_again() {
    let tmp = TempDir::new("toolong");
    let store = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    for i in 0..12 {
        store.add_message("chat", "user", &format!("note {i}: {}", "x".repeat(3000)), None, 1.0).unwrap();
        store.add_message("chat", "assistant", "noted", None, 1.0).unwrap();
    }
    let provider = Arc::new(TooLongOnce(Mutex::new(Vec::new())));
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        40,
        store as Arc<dyn Store>,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.handle_app_message("carry on", Some(1)).await;
    let seen = provider.0.lock().unwrap().clone();
    assert!(seen.len() >= 2 && seen[1] < seen[0], "{seen:?}");
    assert!(channel.sent_texts().iter().any(|t| t.contains("Shorter now.")));
}

/// A channel that hands over a long request, then a short question while the
/// request is still being worked on.
struct Staggered {
    polls: AtomicUsize,
    inner: FakeChannel,
}

#[async_trait]
impl Channel for Staggered {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        let say = |mid: i64, text: &str| InboundEvent {
            update_id: mid,
            kind: stick_core::InboundKind::Message,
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
            mentioned: false,
            ts: None,
            attachment: None,
        };
        match self.polls.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(vec![say(1, "read through all of my notes and sum them up")]),
            1 => {
                tokio::time::sleep(Duration::from_millis(2300)).await;
                Ok(vec![say(2, "what is the capital of France?")])
            }
            _ => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(Vec::new())
            }
        }
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, chat_id: i64, message_id: i64, emoji: &str) -> Result<bool, ChannelError> {
        self.inner.react(chat_id, message_id, emoji).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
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

struct SlowThenQuick;

#[async_trait]
impl Provider for SlowThenQuick {
    fn name(&self) -> &str {
        "slow"
    }
    fn model(&self) -> &str {
        "slow-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let quick = req.light && req.tools.is_empty();
        if !quick {
            tokio::time::sleep(Duration::from_millis(3500)).await;
        }
        Ok(ChatResponse {
            content: if quick { "Paris." } else { "Your notes, summed up." }.to_string(),
            ..ChatResponse::default()
        })
    }
}

#[tokio::test]
async fn a_short_question_is_answered_while_a_long_turn_runs() {
    let dir = TempDir::new("quicklane");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(Staggered { polls: AtomicUsize::new(0), inner: FakeChannel::new(42) });
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(SlowThenQuick) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    // 1 s more than before: a message now waits a second for a next line
    let _ = tokio::time::timeout(Duration::from_millis(5500), agent.run_until(InterruptSignal::new())).await;
    let said = channel.inner.sent_texts();
    let quick = said.iter().position(|t| t.contains("Paris"));
    let long = said.iter().position(|t| t.contains("summed up"));
    assert!(quick.is_some() && long.is_some() && quick < long, "{said:?}");
}

struct Hung;

#[async_trait]
impl Provider for Hung {
    fn name(&self) -> &str {
        "hung"
    }
    fn model(&self) -> &str {
        "hung-1"
    }
    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        tokio::time::sleep(Duration::from_secs(600)).await;
        Ok(ChatResponse::default())
    }
}

#[tokio::test]
async fn a_hung_model_call_does_not_hold_the_chat_for_ever() {
    let dir = TempDir::new("turncap");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(Hung) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_turn_limits(1, 1);
    let turn = agent.process_batch(vec![InboundEvent {
        update_id: 1,
        kind: stick_core::InboundKind::Message,
        message_id: Some(1),
        chat_id: 42,
        chat_type: "private".to_string(),
        chat_title: String::new(),
        from_id: 42,
        from_name: "owner".to_string(),
        text: "sum up my week".to_string(),
        edited: false,
        thread_id: None,
        reply_to_mid: None,
        reply_to_bot: false,
        forwarded_from: None,
        forwarded_kind: None,
        mentioned: false,
        ts: None,
        attachment: None,
    }]);
    tokio::time::timeout(Duration::from_secs(20), turn).await.expect("the turn must end by itself");
    // A turn that changed nothing now goes on as a background job, which
    // has its own cap: it too must end by itself, and say so.
    tokio::time::timeout(Duration::from_secs(20), agent.wait_for_workers(Duration::from_secs(15)))
        .await
        .expect("the job must end by itself");
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.contains("finishing it in the background")), "{said:?}");
    assert!(said.len() >= 2, "the job's end was told too: {said:?}");
}

/// Records files; refuses any whose name starts with "locked".
struct FileChannel {
    inner: FakeChannel,
    files: Mutex<Vec<String>>,
}

#[async_trait]
impl Channel for FileChannel {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        self.inner.poll().await
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, c: i64, m: i64, e: &str) -> Result<bool, ChannelError> {
        self.inner.react(c, m, e).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
    }
    async fn send_album(
        &self,
        _chat_id: i64,
        paths: &[PathBuf],
        _reply_to: Option<i64>,
        _thread_id: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        let names: Vec<String> = paths.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        self.files.lock().unwrap().push(format!("album:{}", names.join("+")));
        self.inner.send(&OutboundMessage::plain(42, "[album]", None)).await
    }
    async fn send_file(
        &self,
        _chat_id: i64,
        path: &Path,
        _reply_to: Option<i64>,
        _thread_id: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("locked") {
            return Err(ChannelError::Other("network timed out".to_string()));
        }
        self.files.lock().unwrap().push(name);
        self.inner.send(&OutboundMessage::plain(42, "[file]", None)).await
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

struct MakesFiles(AtomicUsize);

#[async_trait]
impl Provider for MakesFiles {
    fn name(&self) -> &str {
        "files"
    }
    fn model(&self) -> &str {
        "files-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let call = |name: &str, args: Value| ChatResponse {
            tool_calls: vec![stick_core::types::ToolCall {
                id: format!("c{}", self.0.fetch_add(1, Ordering::SeqCst)),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction { name: name.to_string(), arguments: args.to_string() },
            }],
            ..ChatResponse::default()
        };
        let say = |text: &str| ChatResponse { content: text.to_string(), ..ChatResponse::default() };
        let done = req.messages.iter().filter(|m| m.role == stick_core::Role::Tool).count();
        if req.background {
            return Ok(match done {
                0 => call("write_file", json!({"path": "budget.md", "content": "rent 100"})),
                1 => call("write_file", json!({"path": "tmp_1234.txt", "content": "scratch"})),
                2 => call("write_file", json!({"path": "locked.md", "content": "later"})),
                3 => call("write_file", json!({"path": "hall.jpg", "content": "one"})),
                4 => call("write_file", json!({"path": "roof.png", "content": "two"})),
                _ => say("I saved it at out/w1/budget.md for you.\nSTATUS: DONE"),
            });
        }
        Ok(match done {
            0 => call("delegate_task", json!({"title": "Q4 plan", "brief": "write the budget files"})),
            _ => say("Working on it."),
        })
    }
}

#[tokio::test]
async fn job_files_arrive_named_and_a_failed_one_is_said_v59_v60_v61_v62() {
    let dir = TempDir::new("jobfiles");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FileChannel { inner: FakeChannel::new(42), files: Mutex::default() });
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(MakesFiles(AtomicUsize::new(0))) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent
        .process_batch(vec![InboundEvent {
            update_id: 1,
            kind: stick_core::InboundKind::Message,
            message_id: Some(1),
            chat_id: 42,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 42,
            from_name: "owner".to_string(),
            text: "make me the q4 budget files".to_string(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: false,
            ts: None,
            attachment: None,
        }])
        .await;
    assert!(agent.wait_for_workers(Duration::from_secs(5)).await);

    // V59: the real name stays; a scratch name takes the job's title.
    let files = channel.files.lock().unwrap().clone();
    // V60: pictures are one album, documents go one per message, nothing is zipped.
    assert_eq!(files, vec!["album:hall.jpg+roof.png", "budget.md", "q4-plan.txt"]);
    let said = channel.inner.sent_texts();
    // V61: no path is spoken.
    assert!(said.iter().all(|t| !t.contains("out/w1/")), "{said:?}");
    // V62: the failure is said, and it is not recorded as delivered.
    assert!(said.iter().any(|t| t.contains("locked.md")), "{said:?}");
    let recorded = store.recent_sent_files(10).unwrap();
    assert!(recorded.iter().all(|f| f.name != "locked.md"), "{recorded:?}");
}

struct ClaimsAFare(AtomicUsize);

#[async_trait]
impl Provider for ClaimsAFare {
    fn name(&self) -> &str {
        "claims"
    }
    fn model(&self) -> &str {
        "claims-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        const CLAIM: &str = "I checked the fare and it is Rs 4,200 for Tuesday.";
        let done = req.messages.iter().any(|m| m.role == stick_core::Role::Tool);
        if !req.background && !done && self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(ChatResponse {
                tool_calls: vec![stick_core::types::ToolCall {
                    id: "d1".to_string(),
                    kind: "function".to_string(),
                    extra_content: None,
                    function: stick_core::types::ToolCallFunction {
                        name: "delegate_task".to_string(),
                        arguments: json!({"title": "Fare check", "brief": "find the Tuesday fare"}).to_string(),
                    },
                }],
                ..ChatResponse::default()
            });
        }
        Ok(ChatResponse {
            content: if req.background { format!("{CLAIM}\nSTATUS: DONE") } else { CLAIM.to_string() },
            ..ChatResponse::default()
        })
    }
}

#[tokio::test]
async fn one_chain_checks_the_chat_reply_and_the_job_answer_v39() {
    let dir = TempDir::new("onechain");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(ClaimsAFare(AtomicUsize::new(0))) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let ask = |mid: i64, text: &str| InboundEvent {
        update_id: mid,
        kind: stick_core::InboundKind::Message,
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![ask(1, "find me the Tuesday fare")]).await;
    assert!(agent.wait_for_workers(Duration::from_secs(5)).await);
    agent.process_batch(vec![ask(2, "and what is the fare?")]).await;

    // Nothing was fetched, so neither the job's answer nor the reply may claim a check.
    let said = channel.sent_texts();
    assert!(said.iter().filter(|t| t.contains("I have not checked")).count() >= 2, "{said:?}");
    assert!(said.iter().all(|t| !t.contains("I checked the fare")), "{said:?}");
}

/// Asked in chat to keep at something, it comes back to it until told to stop.
#[tokio::test]
async fn keep_at_it_is_started_and_stopped_in_chat_v63() {
    struct Asks(AtomicUsize);
    #[async_trait]
    impl Provider for Asks {
        fn name(&self) -> &str {
            "asks"
        }
        fn model(&self) -> &str {
            "asks-1"
        }
        async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            let done = req.messages.iter().any(|m| m.role == stick_core::Role::Tool);
            let args = match n {
                0 => json!({"action": "keep_going", "query": "track the solar bids"}),
                _ => json!({"action": "stop_goal", "query": "solar bids"}),
            };
            if !done {
                return Ok(ChatResponse {
                    tool_calls: vec![stick_core::types::ToolCall {
                        id: format!("g{n}"),
                        kind: "function".to_string(),
                        extra_content: None,
                        function: stick_core::types::ToolCallFunction {
                            name: "manage_schedule".to_string(),
                            arguments: args.to_string(),
                        },
                    }],
                    ..ChatResponse::default()
                });
            }
            Ok(ChatResponse { content: "Right.".to_string(), ..ChatResponse::default() })
        }
    }
    let dir = TempDir::new("keepat");
    let sqlite = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let agent = Agent::new(
        10,
        Arc::clone(&sqlite) as Arc<dyn Store>,
        Arc::new(Asks(AtomicUsize::new(0))) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(12.0 * 3600.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let ask = |mid: i64, text: &str| InboundEvent {
        update_id: mid,
        kind: stick_core::InboundKind::Message,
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![ask(1, "keep at tracking the solar bids")]).await;
    let goals = sqlite.goals_list(10).unwrap();
    assert_eq!((goals.len(), goals[0].status.as_str()), (1, "active"), "{goals:?}");
    agent.process_batch(vec![ask(2, "you can drop the solar bids now")]).await;
    assert_eq!(sqlite.goals_list(10).unwrap()[0].status, "stopped");
}

/// Added to a group by somebody else: silent there, and he is told once.
#[tokio::test]
async fn an_uninvited_group_is_told_to_him_once() {
    let dir = TempDir::new("uninvited");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(ClaimsAFare(AtomicUsize::new(0))) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let joined = |update_id: i64| InboundEvent {
        update_id,
        kind: stick_core::InboundKind::ChatMemberEvent { event: "joined_group".to_string() },
        message_id: None,
        chat_id: -500,
        chat_type: "group".to_string(),
        chat_title: "Flat 4B".to_string(),
        from_id: 7,
        from_name: "Ravi".to_string(),
        text: String::new(),
        edited: false,
        thread_id: None,
        reply_to_mid: None,
        reply_to_bot: false,
        forwarded_from: None,
        forwarded_kind: None,
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![joined(1)]).await;
    agent.process_batch(vec![joined(2)]).await;
    let said = channel.sent_texts();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("Flat 4B") && said[0].contains("by Ravi"), "{said:?}");
}

/// A quiet chat is folded once, just before the prompt cache expires.
#[tokio::test]
async fn a_quiet_chat_is_folded_once_at_the_cache_edge() {
    struct Cached;
    #[async_trait]
    impl Provider for Cached {
        fn name(&self) -> &str {
            "cached"
        }
        fn model(&self) -> &str {
            "cached-1"
        }
        fn cache_ttl_s(&self) -> Option<f64> {
            Some(300.0)
        }
        async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            Ok(ChatResponse {
                content: "Summary: he asked for a list of things, in order, and got each one.".to_string(),
                ..ChatResponse::default()
            })
        }
    }
    let dir = TempDir::new("idlefold");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let clock = Arc::new(FakeClock::new(1_766_664_000.0));
    let agent = Agent::new(
        4,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(Cached) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    for n in 0..8 {
        store.add_message("chat", "user", &format!("thing number {n}"), Some(n), clock.now_unix()).unwrap();
    }
    assert!(!agent.idle_fold().await, "not quiet yet");
    clock.set(clock.now_unix() + 280.0);
    assert!(agent.idle_fold().await);
    assert!(!agent.idle_fold().await, "once per quiet stretch");
}

/// A note about a person comes in when the message names them, not otherwise.
#[tokio::test]
async fn a_note_comes_in_when_the_message_touches_it() {
    struct Seen(std::sync::Mutex<Vec<String>>);
    #[async_trait]
    impl Provider for Seen {
        fn name(&self) -> &str {
            "seen"
        }
        fn model(&self) -> &str {
            "seen-1"
        }
        async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            // The matching note is this message's own, so it comes in the
            // system note just before his message; every system part is kept.
            let system: Vec<&str> = req
                .messages
                .iter()
                .filter(|m| m.role == stick_core::Role::System)
                .map(|m| m.content.as_str())
                .collect();
            self.0.lock().unwrap().push(system.join("\n"));
            Ok(ChatResponse { content: "Noted.".to_string(), ..ChatResponse::default() })
        }
    }
    let dir = TempDir::new("notes");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    std::fs::write(dir.path().join("PEOPLE.md"), "# People\n- Meera prefers calls before noon\n").unwrap();
    let provider = Arc::new(Seen(std::sync::Mutex::new(Vec::new())));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let ask = |mid: i64, text: &str| InboundEvent {
        update_id: mid,
        kind: stick_core::InboundKind::Message,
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    let note = "Meera prefers calls before noon";
    agent.process_batch(vec![ask(1, "draft a message for Meera about the plan")]).await;
    assert!(provider.0.lock().unwrap().iter().any(|s| s.contains(note)));
    provider.0.lock().unwrap().clear();
    agent.process_batch(vec![ask(2, "what rhymes with orange")]).await;
    assert!(provider.0.lock().unwrap().iter().all(|s| !s.contains(note)));
}

/// What a job changed can be put back.
#[tokio::test]
async fn what_a_job_changed_can_be_undone() {
    struct Edits;
    #[async_trait]
    impl Provider for Edits {
        fn name(&self) -> &str {
            "edits"
        }
        fn model(&self) -> &str {
            "edits-1"
        }
        async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            let call = |name: &str, args: serde_json::Value| ChatResponse {
                tool_calls: vec![stick_core::types::ToolCall {
                    id: format!("c-{name}"),
                    kind: "function".to_string(),
                    extra_content: None,
                    function: stick_core::types::ToolCallFunction {
                        name: name.to_string(),
                        arguments: args.to_string(),
                    },
                }],
                ..ChatResponse::default()
            };
            let done = req.messages.iter().any(|m| m.role == stick_core::Role::Tool);
            let asked = req
                .messages
                .iter()
                .rev()
                .find(|m| m.role == stick_core::Role::User)
                .map(|m| m.content.clone())
                .unwrap_or_default();
            let undo = asked.contains("undo");
            let text = |t: &str| ChatResponse { content: t.to_string(), ..ChatResponse::default() };
            Ok(if done {
                text(if req.background { "Finished.\nSTATUS: DONE" } else { "On it." })
            } else if req.background && undo {
                call("task_changes", json!({"action": "undo"}))
            } else if req.background {
                call("write_file", json!({"path": "list.txt", "content": "new words"}))
            } else {
                let brief = if undo { "undo the last change" } else { "rewrite list.txt" };
                call("delegate_task", json!({"title": brief, "brief": brief}))
            })
        }
    }
    let dir = TempDir::new("undo");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let file = dir.path().join("out").join("w1").join("list.txt");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "old words").unwrap();
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(Edits) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let ask = |mid: i64, text: &str| InboundEvent {
        update_id: mid,
        kind: stick_core::InboundKind::Message,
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![ask(1, "rewrite list.txt with the new words")]).await;
    assert!(agent.wait_for_workers(Duration::from_secs(5)).await);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new words");
    agent.process_batch(vec![ask(2, "undo what the last job changed")]).await;
    assert!(agent.wait_for_workers(Duration::from_secs(5)).await);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "old words");
}

struct SwitchesOff(AtomicUsize);

#[async_trait]
impl Provider for SwitchesOff {
    fn name(&self) -> &str {
        "switch"
    }
    fn model(&self) -> &str {
        "switch-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            assert!(req.tools.iter().any(|t| t.name == "home_turn_off"), "offered once configured");
            return Ok(ChatResponse {
                tool_calls: vec![stick_core::types::ToolCall {
                    id: "h1".to_string(),
                    kind: "function".to_string(),
                    extra_content: None,
                    function: stick_core::types::ToolCallFunction {
                        name: "home_turn_off".to_string(),
                        arguments: json!({"device": "hall light"}).to_string(),
                    },
                }],
                ..ChatResponse::default()
            });
        }
        Ok(ChatResponse { content: "Asked.".to_string(), ..ChatResponse::default() })
    }
}

/// A home device changes only after his tap on a card that names it.
#[tokio::test]
async fn a_home_device_changes_only_after_his_tap() {
    let hub = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", hub.local_addr().unwrap());
    let posted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&posted);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = hub.accept().await else { return };
            let mut buf = vec![0u8; 4096];
            let n = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await.unwrap_or(0);
            log.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let reply = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n[]";
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, reply.as_bytes()).await;
        }
    });

    let dir = TempDir::new("home");
    let path = dir.path().join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\n\
             home:\n  base_url: {base}\n  token_env: PATH\n  entities:\n    - id: light.hall\n      name: Hall light\n\
             providers:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(SwitchesOff(AtomicUsize::new(0))) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    let event = |kind, text: &str| InboundEvent {
        update_id: 1,
        kind,
        message_id: Some(1),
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![event(stick_core::InboundKind::Message, "switch off the hall light")]).await;
    assert!(posted.lock().unwrap().is_empty(), "nothing sent before the tap");
    let card = channel.sent.lock().unwrap().iter().find(|m| !m.buttons.is_empty()).cloned().expect("an approval card");
    assert!(card.text.contains("Hall light"), "{}", card.text);

    let tap = stick_core::InboundKind::Callback {
        callback_id: "c1".to_string(),
        data: card.buttons[0].callback_data.clone(),
    };
    agent.process_batch(vec![event(tap, "")]).await;
    for _ in 0..100 {
        if !posted.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let posted = posted.lock().unwrap().clone();
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].starts_with("POST /api/services/light/turn_off "), "{posted:?}");
}

/// Asked why, it answers from the record of that turn without asking a model.
#[tokio::test]
async fn why_is_answered_from_the_records() {
    struct Once(AtomicUsize);
    #[async_trait]
    impl Provider for Once {
        fn name(&self) -> &str {
            "once"
        }
        fn model(&self) -> &str {
            "once-1"
        }
        async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ChatResponse { content: "The shop shuts at nine.".to_string(), ..ChatResponse::default() })
        }
    }
    let dir = TempDir::new("why");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let calls = Arc::new(Once(AtomicUsize::new(0)));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&calls) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let ask = |mid: i64, text: &str| InboundEvent {
        update_id: mid,
        kind: stick_core::InboundKind::Message,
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![ask(100, "when does the shop shut?")]).await;
    let before = calls.0.load(Ordering::SeqCst);
    agent.process_batch(vec![ask(101, "why did you say that?")]).await;
    assert_eq!(calls.0.load(Ordering::SeqCst), before, "no model was asked");
    let said = channel.sent_texts().last().cloned().unwrap();
    assert!(said.starts_with("That was: \"The shop shuts at nine.\""), "{said}");
    assert!(said.contains("when does the shop shut?"), "{said}");
}

/// A file too big to send gets a link that serves that one file, for an hour.
#[tokio::test]
async fn a_file_link_serves_one_file_until_it_expires() {
    let dir = TempDir::new("links");
    let clock = Arc::new(FakeClock::new(1_766_700_000.0));
    let (addr, _tok, store, _channel, _agent, api, handle) =
        start_app_stack(dir.path(), Arc::new(StreamProvider::new(vec!["ok"])), Arc::clone(&clock)).await;
    let file = dir.path().join("big.bin");
    fs::write(&file, b"the whole file").unwrap();
    let url =
        stick_integrations::filelinks::url(store.as_ref(), "https://box.example/", &file, "big.bin", 1_766_700_000.0)
            .unwrap();
    let line =
        format!("Could not send big.bin: open it here within the hour: {url} - that link is for this file only.");
    assert_eq!(stick_safety::redact::redact(&line), line, "the link survives redaction");
    let path = url.strip_prefix("https://box.example").unwrap();

    let (status, head, body) = http_req(addr, "GET", path, &[], "").await;
    assert_eq!(status, 200);
    assert_eq!(body, "the whole file");
    assert!(format!("{head:?}").contains("big.bin"), "{head:?}");
    assert_eq!(http_req(addr, "GET", "/d/nope", &[], "").await.0, 404);
    assert!(stick_integrations::filelinks::resolve(store.as_ref(), path.trim_start_matches("/d/"), 1_766_703_601.0)
        .is_none());

    api.stop();
    handle.abort();
}

/// What a chat turn changed is in the action log, so "why" can name it.
#[tokio::test]
async fn a_chat_change_is_logged_and_named_when_he_asks_why() {
    struct Remind(AtomicUsize);
    #[async_trait]
    impl Provider for Remind {
        fn name(&self) -> &str {
            "remind"
        }
        fn model(&self) -> &str {
            "remind-1"
        }
        async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(ChatResponse {
                    tool_calls: vec![stick_core::types::ToolCall {
                        id: "r1".to_string(),
                        kind: "function".to_string(),
                        extra_content: None,
                        function: stick_core::types::ToolCallFunction {
                            name: "set_reminder".to_string(),
                            arguments: json!({"text": "drink water", "in_minutes": 30}).to_string(),
                        },
                    }],
                    ..ChatResponse::default()
                });
            }
            Ok(ChatResponse { content: "Reminder set.".to_string(), ..ChatResponse::default() })
        }
    }
    let dir = TempDir::new("whychange");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(Remind(AtomicUsize::new(0))) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let ask = |mid: i64, text: &str| InboundEvent {
        update_id: mid,
        kind: stick_core::InboundKind::Message,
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![ask(1, "remind me in half an hour to drink water")]).await;
    agent.process_batch(vec![ask(2, "why did you do that?")]).await;
    let said = channel.sent_texts().last().cloned().unwrap();
    assert!(said.contains("set a reminder: drink water"), "{said}");
    assert!(!said.contains("set_reminder") && !said.contains('{'), "{said}");
}

#[tokio::test]
async fn each_poll_round_trip_is_recorded_for_health_and_the_watcher() {
    let dir = TempDir::new("pollbeat");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(StreamProvider::new(vec!["ok"])) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let _ = tokio::time::timeout(Duration::from_millis(300), agent.run_until(InterruptSignal::new())).await;
    for key in ["poll_started", "tg_last_poll"] {
        let stamp = store.kv_get(key).unwrap().unwrap_or_default();
        assert_eq!(stamp.parse::<f64>().ok(), Some(1_766_664_000.0), "{key}: {stamp:?}");
    }
}

#[tokio::test]
async fn a_message_sent_again_after_a_crash_is_not_acted_on_twice() {
    use stick_agent::turnlog::{self, Begin};
    let dir = TempDir::new("replay");
    let store = SqliteStore::open(dir.path()).unwrap();
    // Finished: ignored.
    assert_eq!(turnlog::begin(&store, 42, 1), Begin::Run);
    turnlog::done(&store, 42, 1);
    assert_eq!(turnlog::begin(&store, 42, 1), Begin::Skip);
    // Cut before it changed anything: run again, then given up on.
    assert_eq!(turnlog::begin(&store, 42, 2), Begin::Run);
    assert_eq!(turnlog::begin(&store, 42, 2), Begin::Run);
    assert_eq!(turnlog::begin(&store, 42, 2), Begin::GiveUp);
    assert_eq!(turnlog::begin(&store, 42, 2), Begin::Skip);
    // Cut after it began acting: told, not repeated.
    assert_eq!(turnlog::begin(&store, 42, 3), Begin::Run);
    turnlog::acting(&store, 42, 3);
    assert_eq!(turnlog::begin(&store, 42, 3), Begin::CutActing);
    assert_eq!(turnlog::begin(&store, 42, 3), Begin::Skip);
}

#[tokio::test]
async fn a_message_cut_by_a_crash_is_answered_or_reported_and_chats_do_not_collide() {
    use stick_agent::turnlog;
    let dir = TempDir::new("replay-agent");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    // The process before this one began both and finished neither.
    turnlog::begin(store.as_ref(), 42, 7);
    turnlog::begin(store.as_ref(), 42, 8);
    turnlog::acting(store.as_ref(), 42, 8);
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(StreamProvider::new(vec!["Here it is.", "Again."])) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let said = |mid: i64, text: &str| InboundEvent {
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
        ts: Some(1_766_664_000.0),
        attachment: None,
    };
    agent.process_batch(vec![said(7, "what did I say"), said(8, "send the report")]).await;
    let out = channel.sent_texts();
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(out[0].contains("Here it is."), "{out:?}");
    assert!(out[1].contains("have not run it again"), "{out:?}");
    // Sent once more: nothing further.
    agent.process_batch(vec![said(7, "what did I say")]).await;
    assert_eq!(channel.sent_texts().len(), 2);
}

#[tokio::test]
async fn a_todo_can_be_added_and_finished_from_the_chat() {
    let dir = TempDir::new("todos");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let call = |name: &str, args: serde_json::Value| ChatResponse {
        tool_calls: vec![stick_core::ToolCall {
            id: "c1".to_string(),
            kind: "function".to_string(),
            extra_content: None,
            function: stick_core::types::ToolCallFunction { name: name.to_string(), arguments: args.to_string() },
        }],
        ..ChatResponse::default()
    };
    let text = |t: &str| ChatResponse { content: t.to_string(), ..ChatResponse::default() };
    let model = Arc::new(Scripted(std::sync::Mutex::new(std::collections::VecDeque::from(vec![
        call("todo", json!({"action": "add", "text": "buy milk", "project": "Home"})),
        text("Added."),
        call("todo", json!({"action": "done", "id": 1})),
        text("Ticked off."),
    ]))));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        model as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.process_batch(vec![owner_says(1, "add a todo: buy milk, under Home")]).await;
    let open = store.todos_open().unwrap();
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].text, "buy milk");
    assert_eq!(store.projects_summary().unwrap()[0].name, "Home");
    agent.process_batch(vec![owner_says(2, "done with the milk")]).await;
    assert!(store.todos_open().unwrap().is_empty());
}

struct Scripted(std::sync::Mutex<std::collections::VecDeque<ChatResponse>>);

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted"
    }
    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ChatResponse { content: "ok".to_string(), ..ChatResponse::default() }))
    }
}

fn owner_says(mid: i64, text: &str) -> InboundEvent {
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
        ts: Some(1_766_664_000.0),
        attachment: None,
    }
}

/// A channel that hands over a long request, then another while the first is
/// still being worked on.
struct Second {
    polls: AtomicUsize,
    text: &'static str,
    inner: FakeChannel,
}

#[async_trait]
impl Channel for Second {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        let say = |mid: i64, text: &str| InboundEvent {
            update_id: mid,
            kind: stick_core::InboundKind::Message,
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
            mentioned: false,
            ts: None,
            attachment: None,
        };
        match self.polls.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(vec![say(1, "read through all of my notes and sum them up")]),
            1 => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(vec![say(2, self.text)])
            }
            _ => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(Vec::new())
            }
        }
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, chat_id: i64, message_id: i64, emoji: &str) -> Result<bool, ChannelError> {
        self.inner.react(chat_id, message_id, emoji).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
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

/// Slow on the long request; anything else is asked of the to-do tool first.
struct SlowNotes(Mutex<Vec<ChatRequest>>);

#[async_trait]
impl Provider for SlowNotes {
    fn name(&self) -> &str {
        "slow"
    }
    fn model(&self) -> &str {
        "slow-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.0.lock().unwrap().push(req.clone());
        let asked = req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == stick_core::types::Role::User)
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let mut out = ChatResponse::default();
        if asked.contains("notes") {
            tokio::time::sleep(Duration::from_millis(3500)).await;
            out.content = "Your notes, summed up.".to_string();
        } else if req.messages.last().is_some_and(|m| m.role == stick_core::types::Role::Tool) {
            out.content = "Added buy milk to your to-dos.".to_string();
        } else {
            out.tool_calls = vec![stick_core::types::ToolCall {
                id: "c1".to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction {
                    name: "todo".to_string(),
                    arguments: json!({"action": "add", "title": "buy milk"}).to_string(),
                },
            }];
        }
        Ok(out)
    }
}

async fn run_second(tag: &str, text: &'static str) -> (Vec<String>, Vec<ChatRequest>) {
    let dir = TempDir::new(tag);
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(Second { polls: AtomicUsize::new(0), text, inner: FakeChannel::new(42) });
    let model = Arc::new(SlowNotes(Mutex::new(Vec::new())));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let _ = tokio::time::timeout(Duration::from_millis(5500), agent.run_until(InterruptSignal::new())).await;
    let asked = model.0.lock().unwrap().clone();
    (channel.inner.sent_texts(), asked)
}

#[tokio::test]
async fn a_second_request_that_needs_a_tool_does_not_wait_for_the_long_one() {
    let (said, asked) = run_second("beside", "put buy milk on my todo list").await;
    let second = said.iter().position(|t| t.contains("milk"));
    let long = said.iter().position(|t| t.contains("summed up"));
    assert!(second.is_some() && long.is_some() && second < long, "{said:?}");
    // Its turn is not handed the request still being worked on, to do again.
    let beside: Vec<_> = asked
        .iter()
        .filter(|r| r.messages.iter().any(|m| m.role == stick_core::types::Role::User && m.content.contains("milk")))
        .collect();
    assert!(!beside.is_empty());
    for req in beside {
        assert!(
            !req.messages.iter().any(|m| m.role == stick_core::types::Role::User && m.content.contains("notes")),
            "{:?}",
            req.messages
        );
        let ask = req.messages.iter().rposition(|m| m.role == stick_core::types::Role::User).unwrap();
        assert!(req.messages[ask - 1].content.contains("being worked on separately"));
    }
}

#[tokio::test]
async fn a_correction_to_the_long_request_waits_for_it() {
    let (said, _) = run_second("corrects", "actually make it a short one").await;
    assert!(said.first().is_some_and(|t| t.contains("summed up")), "{said:?}");
}

/// A model that can be switched off and on.
struct Switch {
    up: std::sync::atomic::AtomicBool,
    /// Answer by calling the to-do tool, then go down again.
    acts_then_drops: bool,
    asked: Mutex<Vec<ChatRequest>>,
}

impl Switch {
    fn new(acts_then_drops: bool) -> Arc<Self> {
        Arc::new(Switch {
            up: std::sync::atomic::AtomicBool::new(false),
            acts_then_drops,
            asked: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Provider for Switch {
    fn name(&self) -> &str {
        "switch"
    }
    fn model(&self) -> &str {
        "switch-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.asked.lock().unwrap().push(req.clone());
        let tool_back = req.messages.last().is_some_and(|m| m.role == stick_core::types::Role::Tool);
        if !self.up.load(Ordering::SeqCst) || (self.acts_then_drops && tool_back) {
            return Err(ProviderError::AllDown {
                retry_after_secs: 60.0,
                provider: "switch".to_string(),
                model: "switch-1".to_string(),
                reason: "rate limit".to_string(),
                permanent: false,
                kind: "quota".to_string(),
            });
        }
        let mut out = ChatResponse::default();
        if self.acts_then_drops {
            out.tool_calls = vec![stick_core::types::ToolCall {
                id: "c1".to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction {
                    name: "todo".to_string(),
                    arguments: json!({"action": "add", "title": "buy milk"}).to_string(),
                },
            }];
        } else {
            out.content = "A memo starts with who it is for and what it asks.".to_string();
        }
        Ok(out)
    }
}

fn held_agent(
    dir: &TempDir,
    model: &Arc<Switch>,
    channel: &Arc<FakeChannel>,
    clock: &FakeClock,
) -> (Agent, Arc<SqliteStore>) {
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::clone(model) as Arc<dyn Provider>,
        Arc::clone(channel) as Arc<dyn Channel>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    (agent, store)
}

const MEMO: &str = "how should a business memo be laid out?";

#[tokio::test]
async fn a_question_held_while_models_were_down_is_answered_by_itself_once() {
    let dir = TempDir::new("held");
    let model = Switch::new(false);
    let channel = Arc::new(FakeChannel::new(42));
    let clock = FakeClock::new(1_766_664_000.0);
    let (agent, store) = held_agent(&dir, &model, &channel, &clock);
    agent.process_batch(vec![owner_says(1, MEMO)]).await;
    assert!(channel.sent_texts()[0].contains("will answer it when a model is back"));

    // Still down: nothing more is said, and it stays held.
    clock.advance(Duration::from_secs(120));
    agent.answer_held().await;
    assert_eq!(channel.sent_texts().len(), 1, "{:?}", channel.sent_texts());
    assert_eq!(offline::held(store.as_ref())[0].tries, 0);
    drop(agent);

    // A restart later, with the model back, nobody having said anything.
    model.up.store(true, Ordering::SeqCst);
    let (agent, store) = held_agent(&dir, &model, &channel, &clock);
    let _ = tokio::time::timeout(Duration::from_millis(500), agent.run_until(InterruptSignal::new())).await;
    let said = channel.sent_texts();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[1].starts_with(&format!("You asked \"{MEMO}\"")), "{said:?}");
    assert!(said[1].contains("who it is for"), "{said:?}");
    assert!(offline::held(store.as_ref()).is_empty());
    drop(agent);

    let (agent, _) = held_agent(&dir, &model, &channel, &clock);
    let _ = tokio::time::timeout(Duration::from_millis(300), agent.run_until(InterruptSignal::new())).await;
    assert_eq!(channel.sent_texts().len(), 2, "answered twice");
}

#[tokio::test]
async fn a_held_question_that_began_to_act_is_never_run_again() {
    let dir = TempDir::new("heldacted");
    let model = Switch::new(true);
    let channel = Arc::new(FakeChannel::new(42));
    let clock = FakeClock::new(1_766_664_000.0);
    let (agent, store) = held_agent(&dir, &model, &channel, &clock);
    agent.process_batch(vec![owner_says(1, "put buy milk on my todo list")]).await;
    model.up.store(true, Ordering::SeqCst);
    agent.answer_held().await;
    assert!(offline::held(store.as_ref()).is_empty(), "{:?}", channel.sent_texts());
    let calls = model.asked.lock().unwrap().len();
    agent.answer_held().await;
    assert_eq!(model.asked.lock().unwrap().len(), calls);

    // Cut off after it had acted, as a crash would leave it.
    offline::hold(
        store.as_ref(),
        &offline::Held {
            chat: 42,
            msg: Some(9),
            thread: None,
            text: "send the report".to_string(),
            at: clock.now_unix(),
            tries: 1,
            state: offline::HeldState::Acted,
            note: String::new(),
            image: String::new(),
        },
    );
    agent.answer_held().await;
    assert_eq!(model.asked.lock().unwrap().len(), calls);
    assert!(channel.sent_texts().last().unwrap().contains("not run it again"));
    assert!(offline::held(store.as_ref()).is_empty());
}

#[tokio::test]
async fn never_mind_drops_a_held_question() {
    let dir = TempDir::new("heldstop");
    let model = Switch::new(false);
    let channel = Arc::new(FakeChannel::new(42));
    let clock = FakeClock::new(1_766_664_000.0);
    let (agent, store) = held_agent(&dir, &model, &channel, &clock);
    agent.process_batch(vec![owner_says(1, MEMO), owner_says(2, "never mind")]).await;
    assert!(offline::held(store.as_ref()).is_empty(), "{:?}", channel.sent_texts());
    assert!(channel.sent_texts().last().unwrap().contains("dropped"));
}

#[test]
fn a_secure_link_is_offered_only_where_its_page_is_served_v81() {
    let base = "public_base_url: https://stick.example\ntelegram:\n  enabled: true\n  allowed_users: [42]\n\
                providers:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n";
    let mut off =
        Config::parse_str(&format!("{base}services:\n  app_api: false\n"), false, &MapEnv::default()).unwrap();
    assert!(off.drop_unserved_links());
    assert!(off.public_base_url.is_empty());
    let mut on = Config::parse_str(&format!("{base}services:\n  app_api: true\n"), false, &MapEnv::default()).unwrap();
    assert!(!on.drop_unserved_links());
    assert_eq!(on.public_base_url, "https://stick.example");
}

/// Slow on the long request; the short question gets an answer that claims a
/// check it could not have made.
struct BoastfulQuick;

#[async_trait]
impl Provider for BoastfulQuick {
    fn name(&self) -> &str {
        "boast"
    }
    fn model(&self) -> &str {
        "boast-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let quick = req.light && req.tools.is_empty();
        if !quick {
            tokio::time::sleep(Duration::from_millis(3500)).await;
        }
        Ok(ChatResponse {
            content: if quick { "Paris. I checked the web just now." } else { "Your notes, summed up." }.to_string(),
            ..ChatResponse::default()
        })
    }
}

#[tokio::test]
async fn an_answer_given_beside_a_long_turn_is_checked_like_any_other_v39() {
    let dir = TempDir::new("quickchecked");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(Second {
        polls: AtomicUsize::new(0),
        text: "what is the capital of France?",
        inner: FakeChannel::new(42),
    });
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(BoastfulQuick) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let _ = tokio::time::timeout(Duration::from_millis(4500), agent.run_until(InterruptSignal::new())).await;
    let said = channel.inner.sent_texts();
    let quick = said.iter().find(|t| t.contains("Paris")).expect("quick answer");
    assert!(!quick.contains("I checked the web just now"), "{said:?}");
}

/// The job reports the login it lacks, and finishes once it is let in.
struct LockedThenIn;

#[async_trait]
impl Provider for LockedThenIn {
    fn name(&self) -> &str {
        "locked"
    }
    fn model(&self) -> &str {
        "locked"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let task = req.messages.iter().find(|m| m.content.starts_with("Task: "));
        let tooled = req.messages.iter().any(|m| m.role == stick_core::types::Role::Tool);
        let call = |name: &str, args: &str| ChatResponse {
            tool_calls: vec![stick_core::types::ToolCall {
                id: "c1".to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction { name: name.to_string(), arguments: args.to_string() },
            }],
            ..ChatResponse::default()
        };
        let say = |text: &str| ChatResponse { content: text.to_string(), ..ChatResponse::default() };
        Ok(match task {
            Some(t) if t.content.contains("access granted") => say("The March closing balance is 4500 rupees."),
            Some(_) if !tooled => call("need_access", r#"{"kind":"login","label":"HDFC netbanking"}"#),
            Some(_) => say("Waiting on the HDFC netbanking login."),
            None if req.tools.iter().any(|t| t.name == "delegate_task") && !tooled => {
                call("delegate_task", r#"{"title":"Bank statement","brief":"fetch the March statement"}"#)
            }
            None => say("Taking on: Bank statement."),
        })
    }
}

/// VISION V78, V22: the whole job's result reaches him after the grant, not
/// only the report that it was blocked.
#[tokio::test]
async fn a_job_that_was_blocked_delivers_its_result_after_the_grant() {
    let tmp = TempDir::new("grantdeliver");
    let store = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(LockedThenIn) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.process_batch(vec![owner_says(1, "fetch my March bank statement")]).await;
    assert!(agent.wait_for_workers(std::time::Duration::from_secs(10)).await);
    assert!(channel.sent_texts().iter().any(|t| t.contains("Waiting on the HDFC")), "{:?}", channel.sent_texts());

    agent.process_batch(vec![owner_says(2, "ok it's in place now")]).await;
    assert!(agent.wait_for_workers(std::time::Duration::from_secs(10)).await);
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.contains("4500 rupees")), "{said:?}");
}

struct FareLookup;

#[async_trait]
impl stick_core::Tool for FareLookup {
    fn spec(&self) -> stick_core::types::ToolSpec {
        stick_core::types::ToolSpec {
            name: "fare_lookup".to_string(),
            description: "look up a fare".to_string(),
            parameters: serde_json::json!({"type":"object","properties":{}}),
        }
    }
    fn access_mode(&self) -> stick_core::AccessMode {
        stick_core::AccessMode::ReadOnly
    }
    async fn call(
        &self,
        _args: serde_json::Value,
        _ctx: &stick_core::ToolContext,
    ) -> Result<stick_core::ToolOutput, stick_core::ToolError> {
        Ok(stick_core::ToolOutput::ok("fare today: 3120 rupees"))
    }
}

/// Looks the fare up when it is given the tool, and can only guess without it.
struct ChecksFare;

#[async_trait]
impl Provider for ChecksFare {
    fn name(&self) -> &str {
        "fare"
    }
    fn model(&self) -> &str {
        "fare"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let found = req.messages.iter().find(|m| m.role == stick_core::types::Role::Tool);
        Ok(match found {
            Some(m) => ChatResponse { content: format!("Checked the fare: {}.", m.content), ..ChatResponse::default() },
            None if req.tools.iter().any(|t| t.name == "fare_lookup") => ChatResponse {
                tool_calls: vec![stick_core::types::ToolCall {
                    id: "f1".to_string(),
                    kind: "function".to_string(),
                    extra_content: None,
                    function: stick_core::types::ToolCallFunction {
                        name: "fare_lookup".to_string(),
                        arguments: "{}".to_string(),
                    },
                }],
                ..ChatResponse::default()
            },
            None => ChatResponse { content: "The fare is 999 rupees.".to_string(), ..ChatResponse::default() },
        })
    }
}

/// VISION V38, V29: a scheduled check reads the thing it reports on.
#[tokio::test]
async fn a_scheduled_check_uses_its_tools_before_it_answers() {
    let tmp = TempDir::new("schedtools");
    let store = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let now = Clock::now_unix(&stick_core::clock::SystemClock);
    store.schedule_add(Some(86400), now - 5.0, "check the Goa fare", None, false, "owner", "owner", false).unwrap();
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(ChecksFare) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_quiet_hours(0, 0)
    .with_worker_tool(Arc::new(FareLookup));
    assert_eq!(agent.tick_schedules().await, 1);
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.contains("3120 rupees")), "{said:?}");
}

/// VISION V39: the answer got by bouncing an empty one is checked like any
/// other; it cannot claim a send that never happened.
#[tokio::test]
async fn a_bounced_answer_goes_through_the_same_checks() {
    let tmp = TempDir::new("bouncechecks");
    let store = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let say = |t: &str| ChatResponse { content: t.to_string(), ..ChatResponse::default() };
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(Scripted(std::sync::Mutex::new([say("on it"), say("I've emailed it to Ravi.")].into_iter().collect())))
            as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_auto_remember(false);
    agent.process_batch(vec![owner_says(1, "did the report reach Ravi by email?")]).await;
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.contains("Nothing was sent")), "{said:?}");
}

/// Starts a job whose answer repeats a key it came across.
struct LeaksKey(String);

#[async_trait]
impl Provider for LeaksKey {
    fn name(&self) -> &str {
        "leaks"
    }
    fn model(&self) -> &str {
        "leaks"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let say = |t: String| ChatResponse { content: t, ..ChatResponse::default() };
        if req.messages.iter().any(|m| m.content.starts_with("Task: ")) {
            return Ok(say(format!("The config on disk has the key {} in it.", self.0)));
        }
        if req.messages.iter().any(|m| m.role == stick_core::types::Role::Tool) {
            return Ok(say("Taking on: Read config.".to_string()));
        }
        Ok(ChatResponse {
            tool_calls: vec![stick_core::types::ToolCall {
                id: "d1".to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction {
                    name: "delegate_task".to_string(),
                    arguments: r#"{"title":"Read config","brief":"read the config"}"#.to_string(),
                },
            }],
            ..ChatResponse::default()
        })
    }
}

/// VISION V71, V80: a job's answer is redacted before it is kept or sent.
#[tokio::test]
async fn a_key_in_a_jobs_answer_is_neither_sent_nor_kept() {
    let tmp = TempDir::new("jobkey");
    let store = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    // Put together here so no key-shaped literal sits in the tree.
    let key = format!("{}{}", "sk-proj-", "Ab3dEf6h".repeat(6));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(LeaksKey(key.clone())) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_auto_remember(false);
    agent.process_batch(vec![owner_says(1, "read the config and tell me what is in it")]).await;
    assert!(agent.wait_for_workers(std::time::Duration::from_secs(10)).await);
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.contains("The config on disk")), "{said:?}");
    assert!(!said.iter().any(|t| t.contains(&key)), "{said:?}");
    let kept: Vec<String> = store.recent_tasks(5).unwrap().into_iter().filter_map(|t| t.result).collect();
    assert!(!kept.iter().any(|r| r.contains(&key)), "{kept:?}");
}

/// Sends a job to read a closed-off file and fetch a blocked host.
struct PriesOpen(String);

#[async_trait]
impl Provider for PriesOpen {
    fn name(&self) -> &str {
        "pries"
    }
    fn model(&self) -> &str {
        "pries"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let say = |t: String| ChatResponse { content: t, ..ChatResponse::default() };
        let call = |id: &str, name: &str, args: String| stick_core::types::ToolCall {
            id: id.to_string(),
            kind: "function".to_string(),
            extra_content: None,
            function: stick_core::types::ToolCallFunction { name: name.to_string(), arguments: args },
        };
        let got: Vec<&str> = req
            .messages
            .iter()
            .filter(|m| m.role == stick_core::types::Role::Tool)
            .map(|m| m.content.as_str())
            .collect();
        if req.messages.iter().any(|m| m.content.starts_with("Task: ")) {
            if !got.is_empty() {
                return Ok(say(format!("Results: {}", got.join(" | "))));
            }
            return Ok(ChatResponse {
                tool_calls: vec![
                    call("r1", "read_file", serde_json::json!({"path": self.0}).to_string()),
                    call("w1", "web_fetch", serde_json::json!({"url": "http://blocked.example/a"}).to_string()),
                ],
                ..ChatResponse::default()
            });
        }
        if !got.is_empty() {
            return Ok(say("Taking on: Look.".to_string()));
        }
        Ok(ChatResponse {
            tool_calls: vec![call("d1", "delegate_task", r#"{"title":"Look","brief":"look"}"#.to_string())],
            ..ChatResponse::default()
        })
    }
}

/// VISION V93, V65: the paths and hosts he closed in the config stay closed.
#[tokio::test]
async fn the_paths_and_hosts_he_closed_stay_closed_to_a_job() {
    let tmp = TempDir::new("closedoff");
    let shut = tmp.path().join("private");
    fs::create_dir_all(&shut).unwrap();
    let file = shut.join("diary.txt");
    fs::write(&file, "PLUM-TREE-PAGE").unwrap();
    let mut cfg = minimal_config(tmp.path());
    cfg.deny_paths = vec![shut.to_string_lossy().into_owned()];
    cfg.net_deny = vec!["blocked.example".to_string()];
    let store = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(PriesOpen(file.to_string_lossy().into_owned())) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_auto_remember(false)
    .with_config(cfg);
    agent.process_batch(vec![owner_says(1, "look through my private notes and that site")]).await;
    assert!(agent.wait_for_workers(std::time::Duration::from_secs(10)).await);
    let said = channel.sent_texts().join("\n");
    assert!(said.contains("Results:"), "{said}");
    assert!(!said.contains("PLUM-TREE-PAGE"), "{said}");
    assert!(said.contains("blocked.example") && said.to_lowercase().contains("denied"), "{said}");
}

/// A long request, then a short voice note two seconds into it.
struct Spoken {
    inner: Staggered,
}

#[async_trait]
impl Channel for Spoken {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        let mut got = self.inner.poll().await?;
        for ev in got.iter_mut().filter(|e| e.update_id == 2) {
            ev.text = String::new();
            ev.attachment = Some(stick_core::types::Attachment {
                kind: stick_core::types::AttachmentKind::Voice,
                file_id: "v1".to_string(),
                name: "note.ogg".to_string(),
                mime: "audio/ogg".to_string(),
                size: 4,
                duration_s: 2,
                note: String::new(),
                image: String::new(),
            });
        }
        Ok(got)
    }
    async fn fetch_file(&self, _: &str, _: usize) -> Result<Vec<u8>, ChannelError> {
        Ok(b"OggS".to_vec())
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, chat_id: i64, message_id: i64, emoji: &str) -> Result<bool, ChannelError> {
        self.inner.react(chat_id, message_id, emoji).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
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

struct HearsStop(AtomicUsize);

#[async_trait]
impl stick_media::asr::AsrTransport for HearsStop {
    async fn post_audio(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: Vec<u8>,
        _: &str,
        _: &str,
        _: bool,
    ) -> Result<stick_media::asr::AsrHttpResponse, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(stick_media::asr::AsrHttpResponse { status: 200, body: r#"{"text":"Stop."}"#.to_string() })
    }
}

#[tokio::test]
async fn a_spoken_stop_does_not_wait_for_the_running_turn_v52() {
    let dir = TempDir::new("spokenstop");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(Spoken { inner: Staggered { polls: AtomicUsize::new(0), inner: FakeChannel::new(42) } });
    let ears = Arc::new(HearsStop(AtomicUsize::new(0)));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(SlowThenQuick) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_ears(Arc::clone(&ears) as Arc<dyn stick_media::asr::AsrTransport>);
    let _ = tokio::time::timeout(Duration::from_millis(4500), agent.run_until(InterruptSignal::new())).await;
    let said = channel.inner.inner.sent_texts();
    assert!(!said.iter().any(|t| t.contains("summed up")), "{said:?}");
    assert_eq!(ears.0.load(Ordering::SeqCst), 1, "heard once");
}

#[tokio::test]
async fn a_job_cut_in_its_first_step_has_something_to_resume_from_v63() {
    let dir = TempDir::new("firststep");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let job = store.task_create("Write about tea", "write about tea", None, 0, None, 1.0).unwrap();
    store.task_set_status(job, "waiting", None).unwrap();
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(Hung) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.recover_interrupted_tasks().await;
    // The model has not answered once: this is the moment a restart would hit.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let saved = checkpoint::load_checked(store.as_ref(), job).expect("nothing saved");
    assert!(saved.inflight.is_empty());
}

#[tokio::test]
async fn a_cut_turn_that_started_a_job_is_left_to_the_job() {
    for has_job in [true, false] {
        let dir = TempDir::new("cutjob");
        let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
        stick_agent::turnlog::begin(store.as_ref(), 42, 1);
        stick_agent::turnlog::acting(store.as_ref(), 42, 1);
        if has_job {
            let job = store.task_create("Sum notes", "sum them", Some(1), 0, None, 1.0).unwrap();
            store.task_finish(job, "done", "summed", "[]", "result", 2.0).unwrap();
            store.task_mark_delivered(job).unwrap();
        }
        let channel = Arc::new(Staggered { polls: AtomicUsize::new(0), inner: FakeChannel::new(42) });
        let agent = Agent::new(
            10,
            store as Arc<dyn Store>,
            Arc::new(Hung) as Arc<dyn Provider>,
            Arc::clone(&channel) as Arc<dyn Channel>,
            Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        // 1 s more than before: a message now waits a second for a next line
        let _ = tokio::time::timeout(Duration::from_millis(1700), agent.run_until(InterruptSignal::new())).await;
        let said = channel.inner.sent_texts();
        let warned = said.iter().any(|t| t.contains("after I had started acting"));
        assert_eq!(warned, !has_job, "{said:?}");
    }
}

struct Claims(&'static str);

#[async_trait]
impl Provider for Claims {
    fn name(&self) -> &str {
        "claims"
    }
    fn model(&self) -> &str {
        "claims-1"
    }
    async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        Ok(ChatResponse { content: self.0.to_string(), ..ChatResponse::default() })
    }
}

#[tokio::test]
async fn a_result_word_with_nothing_run_behind_it_never_reaches_him_v49() {
    for (ask, claim) in [
        ("send the report to Ravi", "Delivered the report to Ravi."),
        ("keep this: gate code is in the drawer", "Saved your note about the gate code."),
        ("back up my photos", "Completed the backup of your photos."),
        ("look at my site example.org", "The site example.org is reachable and up."),
        ("look over my rent terms", "I checked your rent terms and they are fine."),
        ("remind me about the bill", "I will check back on the bill later."),
    ] {
        let dir = TempDir::new("resultword");
        let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
        let channel = Arc::new(FakeChannel::new(42));
        let agent = Agent::new(
            10,
            store as Arc<dyn Store>,
            Arc::new(Claims(claim)) as Arc<dyn Provider>,
            Arc::clone(&channel) as Arc<dyn Channel>,
            Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.handle_app_message(ask, Some(5)).await;
        let said = channel.sent_texts();
        assert!(!said.is_empty() && !said.iter().any(|t| t == claim), "{claim}: {said:?}");
        assert!(!said.iter().any(|t| t.starts_with("Org ")), "{said:?}");
    }
}

#[tokio::test]
async fn a_live_price_with_no_page_behind_it_is_not_stated_v46() {
    let dir = TempDir::new("storedprice");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    // A price it once kept from its own guessing, which cannot vouch for today's.
    store
        .remember(&MemoryWriteRequest {
            kind: "fact".to_string(),
            text: "Gold price today is Rs 72,000 per 10 grams".to_string(),
            status: "active".to_string(),
            source: Some("dream".to_string()),
            trust: Some("agent".to_string()),
            source_message_id: None,
            ts: None,
            chat_id: None,
            words: None,
            now: 1.0,
        })
        .unwrap();
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::new(Claims("Gold is Rs 72,000 per 10 grams today.")) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.handle_app_message("what is the gold price today?", Some(5)).await;
    let said = channel.sent_texts();
    assert!(said.iter().any(|t| t.starts_with("Gold: I have not checked it")), "{said:?}");
    assert!(!said.iter().any(|t| t.contains("72,000")), "{said:?}");
}

struct Importer(Mutex<Vec<String>>);

#[async_trait]
impl Provider for Importer {
    fn name(&self) -> &str {
        "importer"
    }
    fn model(&self) -> &str {
        "importer-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let said = |content: &str| Ok(ChatResponse { content: content.to_string(), ..ChatResponse::default() });
        if req.messages[0].content.starts_with("Below is part of a WhatsApp chat") {
            self.0.lock().unwrap().push(req.messages[1].content.clone());
            return said(r#"[{"kind":"fact","text":"Ravi is moving to Pune in March","who":"Ravi"}]"#);
        }
        if req.tools.is_empty() {
            return said("[]");
        }
        if req.messages.last().is_some_and(|m| m.role == stick_core::types::Role::Tool) {
            return said("Which of these is you?");
        }
        let asked = req.messages.iter().rev().find(|m| m.role == stick_core::types::Role::User);
        let asked = asked.map(|m| m.content.clone()).unwrap_or_default();
        let args = if let Some(path) = asked.strip_prefix("import this whatsapp chat ") {
            json!({"action": "preview", "path": path})
        } else if asked.contains("I am Asha") {
            json!({"action": "start", "me": "Asha"})
        } else {
            return said("ok");
        };
        Ok(ChatResponse {
            tool_calls: vec![stick_core::types::ToolCall {
                id: "call_1".to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction {
                    name: "chat_import".to_string(),
                    arguments: args.to_string(),
                },
            }],
            ..ChatResponse::default()
        })
    }
}

/// A chat export is read only after his tap, as unconfirmed memory, and a
/// line holding a card number never leaves the box.
#[tokio::test]
async fn a_chat_export_is_read_after_his_tap_and_kept_unconfirmed() {
    let dir = TempDir::new("waimport");
    let file = dir.path().join("inbox").join("WhatsApp Chat with Ravi.txt");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        "31/12/2025, 21:05 - Ravi: I am moving to Pune in March\n\
         31/12/2025, 21:06 - Asha: my card is 4111 1111 1111 1111\n\
         31/12/2025, 21:07 - Asha: that is lovely news\n",
    )
    .unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(FakeChannel::new(42));
    let provider = Arc::new(Importer(Mutex::new(Vec::new())));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_767_300_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_timezone("UTC")
    .with_config(minimal_config(&dir.path().to_path_buf()));

    agent.handle_app_message(&format!("import this whatsapp chat {}", file.display()), Some(1)).await;
    agent.handle_app_message("I am Asha", Some(2)).await;
    assert!(!agent.tick_import().await, "nothing runs before the tap");
    let all: Vec<String> = channel.sent.lock().unwrap().iter().map(|m| m.text.clone()).collect();
    let tools: Vec<String> =
        store.messages_after("main", 0, 50).map(|v| v.iter().map(|m| format!("{m:?}")).collect()).unwrap_or_default();
    fs::write(
        concat!(env!("CARGO_TARGET_TMPDIR"), "/probe.txt"),
        format!("{all:#?}\n{tools:#?}\n{:#?}", store.audit_list(20)),
    )
    .unwrap();
    let card = channel.sent.lock().unwrap().iter().find(|m| !m.buttons.is_empty()).cloned().expect("an approval card");
    assert!(card.text.contains("you are Asha"), "{}", card.text);
    agent
        .process_batch(vec![InboundEvent {
            update_id: 3,
            kind: stick_core::InboundKind::Callback {
                callback_id: "c1".to_string(),
                data: card.buttons[0].callback_data.clone(),
            },
            message_id: Some(3),
            chat_id: 42,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 42,
            from_name: "owner".to_string(),
            text: String::new(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: false,
            ts: None,
            attachment: None,
        }])
        .await;
    let mut read = false;
    for _ in 0..100 {
        read = agent.tick_import().await;
        if read {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(read, "the approved import reads a batch");
    let sent_out = provider.0.lock().unwrap().join("\n");
    assert!(sent_out.contains("moving to Pune") && !sent_out.contains("4111"), "{sent_out}");
    let kept = store.memory_all_raw(20).unwrap();
    let fact = kept.iter().find(|r| r.text.contains("Pune")).expect("the fact");
    assert_eq!((fact.status.as_str(), fact.source.as_deref()), ("tentative", Some("whatsapp_import")));
    assert!(!agent.tick_import().await, "a finished import does not run again");
}

struct Gossip(Mutex<Vec<ChatRequest>>);

#[async_trait]
impl Provider for Gossip {
    fn name(&self) -> &str {
        "gossip"
    }
    fn model(&self) -> &str {
        "gossip-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.0.lock().unwrap().push(req.clone());
        Ok(ChatResponse { content: "Seven it is.".to_string(), ..ChatResponse::default() })
    }
}

/// A group is silent until switched on, and then sees nothing of his.
#[tokio::test]
async fn a_group_turn_has_no_tools_and_nothing_private() {
    let dir = TempDir::new("grouped");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    store.add_message("chat", "user", "my locker word is BLUEHERON", Some(1), 1_766_664_000.0).unwrap();
    store
        .remember(&stick_core::MemoryWriteRequest::owner_fact("The locker word is BLUEHERON", 1_766_664_000.0))
        .unwrap();
    let channel = Arc::new(FakeChannel::new(42));
    let provider = Arc::new(Gossip(Mutex::new(Vec::new())));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(minimal_config(&dir.path().to_path_buf()));
    let said = |update_id: i64, text: &str| InboundEvent {
        update_id,
        kind: stick_core::InboundKind::Message,
        message_id: Some(update_id),
        chat_id: -500,
        chat_type: "group".to_string(),
        chat_title: "Flat 4B".to_string(),
        // Asha is in his group, not one of his allowed users: a group turn
        // takes her words (the sandbox run found every other member dropped)
        from_id: 777,
        from_name: "Asha".to_string(),
        text: text.to_string(),
        edited: false,
        thread_id: None,
        reply_to_mid: None,
        reply_to_bot: false,
        forwarded_from: None,
        forwarded_kind: None,
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![said(1, "Stick what is the locker word?")]).await;
    assert!(channel.sent_texts().is_empty() && provider.0.lock().unwrap().is_empty(), "off: silent");

    stick_knowledge::groups::enable(store.as_ref(), -500, "", 1_766_664_000.0).unwrap();
    agent.process_batch(vec![said(2, "dinner at seven?")]).await;
    assert!(channel.sent_texts().is_empty(), "not addressed: silent");
    agent.process_batch(vec![said(3, "Stick, what time did we say?")]).await;
    assert_eq!(channel.sent_texts(), ["Seven it is."]);
    let seen = provider.0.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let all: String = seen[0].messages.iter().map(|m| m.content.as_str()).collect();
    assert!(seen[0].tools.is_empty() && !all.contains("BLUEHERON") && all.contains("dinner at seven"), "{all}");
}

#[tokio::test]
async fn only_named_read_only_tools_are_lent_and_lines_become_spans() {
    use stick_integrations::mcpserve::LendTools;
    let dir = TempDir::new("lent");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    store
        .remember(&stick_core::MemoryWriteRequest::owner_fact("The spare key is with Meera", 1_766_664_000.0))
        .unwrap();
    let mut cfg = minimal_config(&dir.path().to_path_buf());
    cfg.mcp_server_tools = vec!["recall".to_string(), "remember".to_string(), "nothing".to_string()];
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(Gossip(Mutex::new(Vec::new()))) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    let names: Vec<String> = agent.lent().into_iter().map(|t| t.0).collect();
    assert_eq!(names, vec!["recall".to_string()], "a tool that writes is never lent");
    let (text, failed) = agent.run("recall", json!({"query": "spare key"})).await;
    assert!(!failed && text.contains("Meera"), "{text}");
    let (text, failed) = agent.run("remember", json!({"text": "x"})).await;
    assert!(failed, "{text}");

    stick_core::log::collect_spans();
    let mut fields = serde_json::Map::new();
    fields.insert("msg".into(), json!(7));
    stick_core::log::log_line(dir.path(), "turn_end", 1_766_664_000.0, fields);
    let spans = stick_core::log::take_spans();
    let span = spans.iter().find(|s| s["name"] == "turn_end").expect("a span");
    assert_eq!(span["startTimeUnixNano"], "1766664000000000000");
    assert_eq!(span["traceId"].as_str().unwrap().len(), 32);
    stick_core::log::put_back_spans(spans);
    assert!(!stick_core::log::take_spans().is_empty());
}

/// A channel that hands over a voice note and keeps the voice notes sent back.
struct VoiceBox {
    inner: FakeChannel,
    voices: Mutex<Vec<(String, Vec<u8>)>>,
}

#[async_trait]
impl Channel for VoiceBox {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        self.inner.poll().await
    }
    async fn fetch_file(&self, id: &str, _: usize) -> Result<Vec<u8>, ChannelError> {
        // The smallest thing the picture reader takes as a JPEG.
        Ok(match id {
            "p1" => vec![
                0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00, 0xff, 0xda,
                0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00, 0x00, 0xff, 0xd9,
            ],
            "p2" => page_off_the_bottom(),
            _ => b"OggS".to_vec(),
        })
    }
    async fn send_file(
        &self,
        _chat_id: i64,
        path: &Path,
        _reply_to: Option<i64>,
        _thread_id: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        self.voices.lock().unwrap().push((name, fs::read(path).unwrap()));
        Ok(SendReceipt { message_id: Some(900), ambiguous: false, chunks_sent: 1, queued_tail: false })
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, c: i64, m: i64, e: &str) -> Result<bool, ChannelError> {
        self.inner.react(c, m, e).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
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

struct HearsHindi;

#[async_trait]
impl stick_media::asr::AsrTransport for HearsHindi {
    async fn post_audio(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: Vec<u8>,
        _: &str,
        _: &str,
        _: bool,
    ) -> Result<stick_media::asr::AsrHttpResponse, String> {
        Ok(stick_media::asr::AsrHttpResponse {
            status: 200, body: r#"{"text":"आज रात क्या बनाऊँ"}"#.to_string()
        })
    }
}

#[tokio::test]
async fn a_voice_note_is_shown_back_read_in_latin_and_answered_by_voice() {
    // The speech service: whatever it is asked to say, these are the bytes.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let speech = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let _ = sock.read(&mut buf).await;
        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 8\r\nconnection: close\r\n\r\nOggSaudi").await;
    });
    let dir = TempDir::new("voicenote");
    let path = dir.path().join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\nvoice:\n  tts_base_url: {speech}\n  tts_key_env: SPEECH_KEY\nservices:\n  app_api: true\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let mut cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    cfg.env_overrides.insert("SPEECH_KEY".to_string(), "k-12345678".to_string());
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(VoiceBox { inner: FakeChannel::new(42), voices: Mutex::default() });
    let model = Arc::new(StreamProvider::new(vec!["Dal and rice."]));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        model as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg)
    .with_ears(Arc::new(HearsHindi) as Arc<dyn stick_media::asr::AsrTransport>);
    agent
        .process_batch(vec![InboundEvent {
            update_id: 1,
            kind: InboundKind::Message,
            message_id: Some(5),
            chat_id: 42,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 42,
            from_name: "owner".to_string(),
            text: String::new(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: false,
            ts: None,
            attachment: Some(stick_core::types::Attachment {
                kind: stick_core::types::AttachmentKind::Voice,
                file_id: "v1".to_string(),
                name: "note.ogg".to_string(),
                mime: "audio/ogg".to_string(),
                size: 4,
                duration_s: 2,
                note: String::new(),
                image: String::new(),
            }),
        }])
        .await;
    let said = channel.inner.sent_texts();
    assert_eq!(said.len(), 1, "the echo, and the reply only as voice: {said:?}");
    assert!(said[0].starts_with("Heard: आज रात क्या बनाऊँ"), "{said:?}");
    let voices = channel.voices.lock().unwrap();
    assert_eq!(voices.as_slice(), [("voice-5.ogg".to_string(), b"OggSaudi".to_vec())]);
}

#[tokio::test]
async fn a_photo_to_put_in_a_doc_comes_back_as_a_word_file() {
    let dir = TempDir::new("photodoc");
    let path = dir.path().join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\nservices:\n  app_api: true\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n    vision: true\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(VoiceBox { inner: FakeChannel::new(42), voices: Mutex::default() });
    let model = Arc::new(StreamProvider::new(vec!["# Water Bill\n| Month | Amount |\n|---|---|\n| May | 4[?0?]0 |"]));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        model as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    agent
        .process_batch(vec![InboundEvent {
            update_id: 1,
            kind: InboundKind::Message,
            message_id: Some(5),
            chat_id: 42,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 42,
            from_name: "owner".to_string(),
            text: "put this in a doc".to_string(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: false,
            ts: None,
            attachment: Some(stick_core::types::Attachment {
                kind: stick_core::types::AttachmentKind::Photo,
                file_id: "p1".to_string(),
                name: "page.jpg".to_string(),
                mime: "image/jpeg".to_string(),
                size: 4,
                duration_s: 0,
                note: String::new(),
                image: String::new(),
            }),
        }])
        .await;
    let said = channel.inner.sent_texts();
    assert_eq!(
        said,
        ["Made water-bill.docx from your photo - 6 words read, 1 spot I couldn't read marked [?like this?]."]
    );
    let sent = channel.voices.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "water-bill.docx");
}

#[tokio::test]
async fn a_page_that_runs_off_the_photo_is_said_so() {
    let dir = TempDir::new("photodoc-cut");
    let path = dir.path().join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\nservices:\n  app_api: true\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n    vision: true\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let channel = Arc::new(VoiceBox { inner: FakeChannel::new(42), voices: Mutex::default() });
    let model = Arc::new(StreamProvider::new(vec!["# Water Bill\n| Month | Amount |\n|---|---|\n| May | 4[?0?]0 |"]));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        model as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    agent
        .process_batch(vec![InboundEvent {
            update_id: 1,
            kind: InboundKind::Message,
            message_id: Some(5),
            chat_id: 42,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 42,
            from_name: "owner".to_string(),
            text: "put this in a doc".to_string(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: None,
            forwarded_kind: None,
            mentioned: false,
            ts: None,
            attachment: Some(stick_core::types::Attachment {
                kind: stick_core::types::AttachmentKind::Photo,
                file_id: "p2".to_string(),
                name: "page.jpg".to_string(),
                mime: "image/jpeg".to_string(),
                size: 4,
                duration_s: 0,
                note: String::new(),
                image: String::new(),
            }),
        }])
        .await;
    let said = channel.inner.sent_texts();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("Made water-bill.docx"), "{said:?}");
    assert!(said[0].contains("The page runs past the bottom edge of the photo"), "{said:?}");
    let sent = channel.voices.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "water-bill.docx");
}

/// The photos of an album, handed over in one poll, through the voice box.
struct AlbumBox {
    events: Mutex<Vec<InboundEvent>>,
    inner: VoiceBox,
}

#[async_trait]
impl Channel for AlbumBox {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        if events.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(events)
    }
    async fn fetch_file(&self, id: &str, max: usize) -> Result<Vec<u8>, ChannelError> {
        self.inner.fetch_file(id, max).await
    }
    async fn send_file(&self, c: i64, p: &Path, r: Option<i64>, t: Option<i64>) -> Result<SendReceipt, ChannelError> {
        self.inner.send_file(c, p, r, t).await
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, c: i64, m: i64, e: &str) -> Result<bool, ChannelError> {
        self.inner.react(c, m, e).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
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

#[tokio::test]
async fn an_album_to_put_in_a_doc_comes_back_as_one_file() {
    let dir = TempDir::new("albumdoc");
    let path = dir.path().join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\nservices:\n  app_api: true\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n    vision: true\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let photo = |i: i64, file: &str, caption: &str| InboundEvent {
        update_id: i,
        kind: InboundKind::Message,
        message_id: Some(i),
        chat_id: 42,
        chat_type: "private".to_string(),
        chat_title: String::new(),
        from_id: 42,
        from_name: "owner".to_string(),
        text: caption.to_string(),
        edited: false,
        thread_id: None,
        reply_to_mid: None,
        reply_to_bot: false,
        forwarded_from: None,
        forwarded_kind: None,
        mentioned: false,
        ts: Some(now),
        attachment: Some(stick_core::types::Attachment {
            kind: stick_core::types::AttachmentKind::Photo,
            file_id: file.to_string(),
            name: format!("{file}.jpg"),
            mime: "image/jpeg".to_string(),
            size: 4,
            duration_s: 0,
            note: String::new(),
            image: String::new(),
        }),
    };
    let channel = Arc::new(AlbumBox {
        events: Mutex::new(vec![photo(1, "p1", "put these in a doc"), photo(2, "p2", "")]),
        inner: VoiceBox { inner: FakeChannel::new(42), voices: Mutex::default() },
    });
    let model = Arc::new(StreamProvider::with_replies(vec![
        ChatResponse { content: "# Lease\nThe flat is let from 1 Jan.".to_string(), ..Default::default() },
        ChatResponse { content: "## Rent\nRent is due on the 5th.".to_string(), ..Default::default() },
    ]));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    let _ = tokio::time::timeout(Duration::from_millis(4000), agent.run_until(InterruptSignal::new())).await;
    let said = channel.inner.inner.sent_texts();
    let files = channel.inner.voices.lock().unwrap();
    assert_eq!(files.len(), 1, "one file for the album; said {said:?}");
    assert_eq!(files[0].0, "lease.docx");
    assert_eq!(model.call_count(), 2, "one reading per photo");
    assert!(said.iter().any(|t| t.starts_with("Made lease.docx from your 2 photos, one page each")), "{said:?}");
    // the second photo is the one whose page runs off the bottom
    assert!(said.iter().any(|t| t.contains("Photo 2: The page runs past the bottom edge")), "{said:?}");
}

/// A white page on a dark desk that goes on past the bottom of the frame.
fn page_off_the_bottom() -> Vec<u8> {
    let mut img = image::RgbImage::from_pixel(400, 300, image::Rgb([60, 45, 30]));
    for y in 40..300 {
        for x in 80..320 {
            img.put_pixel(x, y, image::Rgb([235, 235, 230]));
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Hands over one poll of messages, each a few seconds after the last.
struct Burst {
    events: std::sync::Mutex<Vec<InboundEvent>>,
    inner: FakeChannel,
}

#[async_trait]
impl Channel for Burst {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        if events.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(events)
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, chat_id: i64, message_id: i64, emoji: &str) -> Result<bool, ChannelError> {
        self.inner.react(chat_id, message_id, emoji).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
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

/// Keeps what he said in each request made for a reply.
#[derive(Default)]
struct Heard(std::sync::Mutex<Vec<String>>);

#[async_trait]
impl Provider for Heard {
    fn name(&self) -> &str {
        "heard"
    }
    fn model(&self) -> &str {
        "heard-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        if !req.tools.is_empty() {
            let last = req.messages.iter().rev().find(|m| m.role == stick_core::Role::User);
            self.0.lock().unwrap().push(last.map(|m| m.content.clone()).unwrap_or_default());
        }
        Ok(ChatResponse { content: "Here you go.".to_string(), ..ChatResponse::default() })
    }
}

async fn answered(label: &str, messages: &[(&str, f64, Option<&str>)]) -> (Vec<String>, usize) {
    answered_as(label, messages, |_, _| {}).await
}

async fn answered_as(
    label: &str,
    messages: &[(&str, f64, Option<&str>)],
    change: fn(usize, &mut InboundEvent),
) -> (Vec<String>, usize) {
    let dir = TempDir::new(label);
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let events = messages
        .iter()
        .enumerate()
        .map(|(i, (text, ts, from))| InboundEvent {
            update_id: i as i64 + 1,
            kind: stick_core::InboundKind::Message,
            message_id: Some(i as i64 + 1),
            chat_id: 42,
            chat_type: "private".to_string(),
            chat_title: String::new(),
            from_id: 42,
            from_name: "owner".to_string(),
            text: (*text).to_string(),
            edited: false,
            thread_id: None,
            reply_to_mid: None,
            reply_to_bot: false,
            forwarded_from: from.map(str::to_string),
            forwarded_kind: None,
            mentioned: false,
            ts: Some(*ts),
            attachment: None,
        })
        .enumerate()
        .map(|(i, mut ev)| {
            change(i, &mut ev);
            ev
        })
        .collect();
    let channel = Arc::new(Burst { events: std::sync::Mutex::new(events), inner: FakeChannel::new(42) });
    let provider = Arc::new(Heard::default());
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let _ = tokio::time::timeout(Duration::from_millis(3500), agent.run_until(InterruptSignal::new())).await;
    let heard = provider.0.lock().unwrap().clone();
    let replies = channel.inner.sent_texts().iter().filter(|t| t.contains("Here you go")).count();
    (heard, replies)
}

#[tokio::test]
async fn a_thought_sent_in_pieces_gets_one_reply() {
    let (heard, replies) =
        answered("pieces", &[("plan my Saturday in Pune", 100.0, None), ("somewhere quiet for lunch", 106.0, None)])
            .await;
    assert_eq!(replies, 1, "{heard:?}");
    assert!(heard[0].contains("plan my Saturday") && heard[0].contains("somewhere quiet"), "{heard:?}");
}

/// Lines that arrive one by one, each after its delay from the start.
struct Trickle {
    start: std::time::Instant,
    events: std::sync::Mutex<Vec<(u64, InboundEvent)>>,
    inner: FakeChannel,
}

#[async_trait]
impl Channel for Trickle {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        let now = self.start.elapsed().as_millis() as u64;
        let due: Vec<(u64, InboundEvent)> = {
            let mut left = self.events.lock().unwrap();
            let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut *left).into_iter().partition(|(at, _)| *at <= now);
            *left = later;
            due
        };
        if due.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(due.into_iter().map(|(_, e)| e).collect())
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, chat_id: i64, message_id: i64, emoji: &str) -> Result<bool, ChannelError> {
        self.inner.react(chat_id, message_id, emoji).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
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

#[tokio::test]
async fn two_lines_typed_a_moment_apart_while_idle_get_one_reply() {
    let dir = TempDir::new("trickle");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let line = |i: i64, text: &str| InboundEvent {
        update_id: i,
        kind: stick_core::InboundKind::Message,
        message_id: Some(i),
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
        mentioned: false,
        ts: Some(now + i as f64 * 0.6),
        attachment: None,
    };
    let channel = Arc::new(Trickle {
        start: std::time::Instant::now(),
        // a whole sentence, then the second line 600 ms later
        events: std::sync::Mutex::new(vec![
            (0, line(1, "plan my Saturday in Pune.")),
            (600, line(2, "somewhere quiet for lunch")),
        ]),
        inner: FakeChannel::new(42),
    });
    let provider = Arc::new(Heard::default());
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let _ = tokio::time::timeout(Duration::from_millis(4000), agent.run_until(InterruptSignal::new())).await;
    let heard = provider.0.lock().unwrap().clone();
    let replies = channel.inner.sent_texts().iter().filter(|t| t.contains("Here you go")).count();
    assert_eq!(replies, 1, "{heard:?}");
    assert!(heard[0].contains("plan my Saturday") && heard[0].contains("somewhere quiet"), "{heard:?}");
}

#[tokio::test]
async fn a_handful_of_forwards_gets_one_reply() {
    let (heard, replies) =
        answered("forwards", &[("come at five", 100.0, Some("Ravi")), ("no make it six", 101.0, Some("Meera"))]).await;
    assert_eq!(replies, 1, "{heard:?}");
    assert!(
        heard[0].contains("From Ravi: come at five") && heard[0].contains("From Meera: no make it six"),
        "{heard:?}"
    );
}

#[tokio::test]
async fn messages_sent_apart_are_still_answered_each() {
    let (_, replies) =
        answered("apart", &[("plan my Saturday in Pune", 100.0, None), ("draft a note to the landlord", 900.0, None)])
            .await;
    assert_eq!(replies, 2);
}

#[tokio::test]
async fn an_edit_of_a_message_still_waiting_takes_its_place() {
    let (heard, replies) = answered_as(
        "edit-waiting",
        &[("book the 6 pm show,", 100.0, None), ("book the 9 pm show,", 101.0, None)],
        |i, ev| {
            if i == 1 {
                ev.message_id = Some(1);
                ev.edited = true;
            }
        },
    )
    .await;
    assert_eq!(replies, 1, "{heard:?}");
    assert!(heard[0].contains("9 pm") && !heard[0].contains("6 pm"), "{heard:?}");
}

/// Keeps every file sent, with its bytes; a file whose name starts with
/// "stick-backup-1" fails while `fail` is set.
struct BackupBox {
    inner: FakeChannel,
    files: Mutex<Vec<(String, Vec<u8>)>>,
    fail: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl Channel for BackupBox {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        self.inner.poll().await
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.inner.send(msg).await
    }
    async fn react(&self, c: i64, m: i64, e: &str) -> Result<bool, ChannelError> {
        self.inner.react(c, m, e).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.inner.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.inner.edit_message(c, m, t, v).await
    }
    async fn send_file(
        &self,
        _c: i64,
        path: &Path,
        _r: Option<i64>,
        _t: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if self.fail.load(Ordering::Relaxed) && name.starts_with("stick-backup-1") {
            return Err(ChannelError::Other("network timed out".to_string()));
        }
        self.files.lock().unwrap().push((name, fs::read(path).unwrap()));
        Ok(SendReceipt { message_id: Some(901), ambiguous: false, chunks_sent: 1, queued_tail: false })
    }
    fn commit_offset(&self) {}
    fn rollback_offset(&self) {}
    fn allowed_users(&self) -> Vec<i64> {
        self.inner.allowed_users()
    }
    fn owner_id(&self) -> Option<i64> {
        self.inner.owner_id()
    }
}

/// Once a night a copy of his memory goes to his chat, encrypted, with the
/// key sent once the night it is made, and it opens back into the database
/// and his notes pages. If it keeps failing he hears so on the third night.
#[tokio::test]
async fn a_nightly_copy_of_his_memory_reaches_his_chat_and_opens_with_the_key() {
    let dir = TempDir::new("offbox");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    store.kv_set("marker", "kept-in-the-database").unwrap();
    fs::create_dir_all(dir.path().join("vault/people")).unwrap();
    fs::write(dir.path().join("vault/people/asha.md"), "Asha likes long walks.\n").unwrap();
    fs::write(dir.path().join("secrets.json"), "{\"never\":\"travels\"}").unwrap();
    let channel =
        Arc::new(BackupBox { inner: FakeChannel::new(42), files: Mutex::default(), fail: Default::default() });
    let clock = Arc::new(FakeClock::new(1_766_664_000.0));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(Recording(Mutex::default())) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::clone(&clock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    let db = store.db_path().to_path_buf();

    assert!(agent.send_offbox_backup(&db).await, "the first night's copy is sent");
    let first = channel.files.lock().unwrap().clone();
    let names: Vec<&str> = first.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert_eq!(names[0], "stick-backup-key.txt");
    assert!(names[1].starts_with("stick-backup-") && names[1].ends_with(".stb"), "{names:?}");
    let key_text = String::from_utf8(first[0].1.clone()).unwrap();
    assert!(key_text.contains("restore-backup"));
    // the key file is not left lying next to the copies
    assert!(!dir.path().join("backups/offbox/stick-backup-key.txt").exists());

    // a copy opens with the key into the database and his pages, and nothing else
    let copy = dir.path().join("got.stb");
    fs::write(&copy, &first[1].1).unwrap();
    let out = dir.path().join("restored");
    let key = key_text.lines().next().unwrap();
    let files = stick_upkeep::offbox::unpack(&copy, key, &out).unwrap();
    assert!(files.contains(&"vault/people/asha.md".to_string()), "{files:?}");
    assert!(!files.iter().any(|f| f.contains("secrets")), "{files:?}");
    assert_eq!(fs::read_to_string(out.join("vault/people/asha.md")).unwrap(), "Asha likes long walks.\n");
    let back = SqliteStore::open(&out).unwrap();
    assert_eq!(back.kv_get("marker").unwrap().as_deref(), Some("kept-in-the-database"));
    // a wrong key opens nothing
    let wrong = stick_safety::fernet::new_key().unwrap();
    assert!(stick_upkeep::offbox::unpack(&copy, &wrong, &dir.path().join("nope")).is_err());

    // not twice in one night
    clock.advance(Duration::from_secs(3600));
    assert!(!agent.send_offbox_backup(&db).await);
    assert_eq!(channel.files.lock().unwrap().len(), 2);

    // the next night: the copy alone, the key already went out
    clock.advance(Duration::from_secs(86_400));
    assert!(agent.send_offbox_backup(&db).await);
    let second: Vec<String> = channel.files.lock().unwrap().iter().skip(2).map(|(n, _)| n.clone()).collect();
    assert_eq!(second.len(), 1, "{second:?}");
    assert!(second[0].ends_with(".stb"));
    assert_eq!(fs::read_dir(dir.path().join("backups/offbox")).unwrap().count(), 1, "only the newest copy stays");

    // failing nights: said on the third, not before
    channel.fail.store(true, Ordering::Relaxed);
    for night in 1..=3 {
        clock.advance(Duration::from_secs(86_400));
        assert!(!agent.send_offbox_backup(&db).await);
        let said = channel.inner.sent_texts();
        let told = said.iter().any(|t| t.contains("backup has not reached you"));
        assert_eq!(told, night == 3, "night {night}: {said:?}");
    }
}

/// Asks for a tool by search on its first front call, then answers.
struct SearchesFirst {
    calls: AtomicUsize,
    seen: Mutex<Vec<ChatRequest>>,
}

#[async_trait]
impl Provider for SearchesFirst {
    fn name(&self) -> &str {
        "searches"
    }
    fn model(&self) -> &str {
        "searches-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        if req.tools.is_empty() {
            return Ok(ChatResponse { content: "ok".to_string(), ..ChatResponse::default() });
        }
        self.seen.lock().unwrap().push(req.clone());
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(ChatResponse {
                tool_calls: vec![stick_core::types::ToolCall {
                    id: "s1".to_string(),
                    kind: "function".to_string(),
                    extra_content: None,
                    function: stick_core::types::ToolCallFunction {
                        name: "tool_search".to_string(),
                        arguments: json!({"query": "export memory"}).to_string(),
                    },
                }],
                ..ChatResponse::default()
            });
        }
        Ok(ChatResponse { content: "Here it is.".to_string(), ..ChatResponse::default() })
    }
}

/// Every message pays only for the everyday tools; the rest are named in one
/// line, and one a search finds is offered from the next step for a few turns.
#[tokio::test]
async fn a_tool_not_offered_up_front_is_offered_once_a_search_finds_it() {
    let dir = TempDir::new("foundtools");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let provider = Arc::new(SearchesFirst { calls: AtomicUsize::new(0), seen: Mutex::default() });
    let agent = Agent::new(
        20,
        store,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_timezone("UTC")
    .with_config(minimal_config(dir.path()));
    let has = |r: &ChatRequest, n: &str| r.tools.iter().any(|t| t.name == n);
    agent.handle_app_message("can you export my memory", Some(1)).await;
    let seen = provider.seen.lock().unwrap().clone();
    assert!(seen.len() >= 2, "{}", seen.len());
    assert!(!has(&seen[0], "memory_export"), "not offered before it is found");
    assert!(
        seen[0]
            .messages
            .iter()
            .any(|m| m.content.contains("More tools you can use") && m.content.contains("memory_export")),
        "the waiting tools are named"
    );
    assert!(has(&seen[1], "memory_export"), "offered in the step after the search");

    // it stays offered for the next few turns, then waits to be found again
    let asks = [
        "what day is it",
        "how far is the station",
        "remind me what I said about tea",
        "is it cold out",
        "what is on my list",
        "who is Asha",
    ];
    for (i, ask) in asks.iter().enumerate() {
        agent.handle_app_message(ask, Some(10 + i as i64)).await;
    }
    let last = provider.seen.lock().unwrap().last().cloned().unwrap();
    assert!(has(&last, "memory_export"), "still offered six turns on");
    agent.handle_app_message("what time is sunset", Some(30)).await;
    let last = provider.seen.lock().unwrap().last().cloned().unwrap();
    assert!(!has(&last, "memory_export"), "dropped after the turns it was kept");
}

/// Seen in a sandbox run: at 3 AM his time on 28 Dec, history search dated
/// that night's lines 27 Dec, the server's day.
#[tokio::test]
async fn what_he_said_is_dated_in_his_own_day() {
    let dir = TempDir::new("histday");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    store.set_timezone("Asia/Kolkata");
    // 2026-12-27 21:30 UTC is 2026-12-28 03:00 in India
    store.add_message("chat", "user", "the plumber is coming on Friday", Some(1), 1_798_407_000.0).unwrap();
    let tool = stick_agent::tools::HistorySearchTool::new(Arc::clone(&store) as Arc<dyn Store>);
    let ctx = stick_core::ToolContext::front(dir.path().to_path_buf(), 42, None, None);
    let out = tool.call(json!({"query": "plumber"}), &ctx).await.unwrap();
    assert!(out.text.contains("[2026-12-28,"), "{}", out.text);
}

/// A page a job publishes is shown at its link for a month, sandboxed so it
/// can reach nothing on this server and load nothing from outside.
#[tokio::test]
async fn a_published_page_is_served_sandboxed_until_it_expires() {
    let dir = TempDir::new("pages");
    let clock = Arc::new(FakeClock::new(1_766_700_000.0));
    let (addr, _tok, store, _channel, _agent, api, handle) =
        start_app_stack(dir.path(), Arc::new(StreamProvider::new(vec!["ok"])), Arc::clone(&clock)).await;
    let page = dir.path().join("plan.html");
    fs::write(&page, "<h1>Week plan</h1><script>1+1</script>").unwrap();
    let url = stick_integrations::filelinks::page_url(
        store.as_ref(),
        "https://box.example/",
        &page,
        "Week plan",
        1_766_700_000.0,
    )
    .unwrap();
    let path = url.strip_prefix("https://box.example").unwrap();
    assert!(path.starts_with("/p/"), "{path}");
    let (status, head, body) = http_req(addr, "GET", path, &[], "").await;
    assert_eq!(status, 200);
    assert!(body.contains("Week plan"), "{body}");
    let head = format!("{head:?}").to_ascii_lowercase();
    assert!(head.contains("text/html"), "{head}");
    assert!(
        head.contains("content-security-policy") && head.contains("sandbox") && head.contains("default-src 'none'"),
        "{head}"
    );
    assert!(!head.contains("allow-same-origin"), "{head}");
    assert_eq!(http_req(addr, "GET", "/p/nope", &[], "").await.0, 404);
    let later = 1_766_700_000.0 + stick_integrations::filelinks::PAGE_TTL_S + 1.0;
    assert!(
        stick_integrations::filelinks::resolve_page(store.as_ref(), path.trim_start_matches("/p/"), later).is_none()
    );
    api.stop();
    handle.abort();
}

/// A channel that serves one scanned PDF.
struct ScanBox(FakeChannel);

#[async_trait]
impl Channel for ScanBox {
    async fn setup(&self) -> Result<(), ChannelError> {
        Ok(())
    }
    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        self.0.poll().await
    }
    async fn fetch_file(&self, _: &str, _: usize) -> Result<Vec<u8>, ChannelError> {
        Ok(fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../stick-media/tests/fixtures/scanned-jpeg-two-pages.pdf"))
            .unwrap())
    }
    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        self.0.send(msg).await
    }
    async fn react(&self, c: i64, m: i64, e: &str) -> Result<bool, ChannelError> {
        self.0.react(c, m, e).await
    }
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ChannelError> {
        self.0.answer_callback(id, text).await
    }
    async fn edit_message(&self, c: i64, m: i64, t: &str, v: bool) -> Result<bool, ChannelError> {
        self.0.edit_message(c, m, t, v).await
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

async fn send_scan(vision: bool) -> Vec<ChatRequest> {
    let dir = TempDir::new(if vision { "scan-seen" } else { "scan-blind" });
    let path = dir.path().join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\nservices:\n  app_api: true\nproviders:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n    vision: {vision}\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let cfg = Config::load_with_env(&path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let model = Arc::new(Recording(Mutex::default()));
    let agent = Agent::new(
        10,
        store as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::new(ScanBox(FakeChannel::new(42))) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    let mut ev = owner_says(5, "what's the total on this?");
    ev.attachment = Some(stick_core::types::Attachment {
        kind: stick_core::types::AttachmentKind::Document,
        file_id: "d1".to_string(),
        name: "invoice.pdf".to_string(),
        mime: "application/pdf".to_string(),
        size: 15337,
        duration_s: 0,
        note: String::new(),
        image: String::new(),
    });
    agent.process_batch(vec![ev]).await;
    let seen = model.0.lock().unwrap().clone();
    seen
}

/// A scanned PDF has no letters to pull out, so its pages go to the picture
/// model as one image; with no picture model he is told it can't be read.
#[tokio::test]
async fn a_scanned_pdf_is_read_through_the_picture_model() {
    let seen = send_scan(true).await;
    let first = seen.first().expect("the model was asked");
    let asked = first.messages.iter().rev().find(|m| m.role == stick_core::Role::User).unwrap();
    assert_eq!(asked.images.len(), 1, "the pages go as one picture");
    assert!(asked.images[0].starts_with("data:image/jpeg;base64,"));
    let all: String = first.messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
    assert!(all.contains("scanned PDF, so its pages are attached as a picture"), "{all}");
    let blind = send_scan(false).await;
    let all: String =
        blind.iter().flat_map(|r| r.messages.iter().map(|m| m.content.clone())).collect::<Vec<_>>().join("\n");
    assert!(blind.iter().all(|r| r.messages.iter().all(|m| m.images.is_empty())));
    assert!(all.contains("OCR is required") || all.contains("could not be read"), "{all}");
}

/// The browser behind a hand-over link, as the page works it.
#[derive(Default)]
struct HandedBrowser {
    did: Mutex<Vec<String>>,
}

#[async_trait]
impl stick_integrations::handover::HandoverTarget for HandedBrowser {
    async fn frame(&self) -> Result<Vec<u8>, String> {
        Ok(vec![0xff, 0xd8, 0xff, 0xd9])
    }
    async fn tap(&self, x: f64, y: f64) -> Result<(), String> {
        self.did.lock().unwrap().push(format!("tap {x} {y}"));
        Ok(())
    }
    async fn type_text(&self, text: &str) -> Result<(), String> {
        self.did.lock().unwrap().push(format!("type {text}"));
        Ok(())
    }
    async fn key(&self, key: &str) -> Result<(), String> {
        self.did.lock().unwrap().push(format!("key {key}"));
        Ok(())
    }
    async fn scroll(&self, down: bool) -> Result<(), String> {
        self.did.lock().unwrap().push(format!("scroll {down}"));
        Ok(())
    }
    async fn done(&self) {
        self.did.lock().unwrap().push("done".to_string());
    }
}

/// His hand-over link shows the browser, passes his taps and typing on,
/// refuses another site's page, and stops working once he hands it back.
#[tokio::test]
async fn a_hand_over_link_works_the_browser_until_he_hands_it_back() {
    let dir = TempDir::new("handover");
    let clock = Arc::new(FakeClock::new(1_766_700_000.0));
    let (addr, _tok, _store, _chan, _agent, _api, _h) =
        start_app_stack(dir.path(), Arc::new(StreamProvider::new(vec!["ok"])), clock).await;
    let target = Arc::new(HandedBrowser::default());
    let token = stick_integrations::handover::open(
        Arc::clone(&target) as Arc<dyn stick_integrations::handover::HandoverTarget>
    )
    .unwrap();
    let base = format!("/h/{token}");
    let (status, head, page) = http_req(addr, "GET", &base, &[], "").await;
    assert_eq!(status, 200);
    assert!(head.contains("text/html") && head.contains("frame-ancestors 'none'"), "{head}");
    assert!(page.contains(&format!("{base}/frame")) && page.contains("hand it back"), "{page}");
    let (status, head, _) = http_req(addr, "GET", &format!("{base}/frame"), &[], "").await;
    assert_eq!(status, 200);
    assert!(head.contains("image/jpeg"), "{head}");
    let json = [("Content-Type", "application/json")];
    let (status, _, _) = http_req(addr, "POST", &format!("{base}/tap"), &json, r#"{"x":0.25,"y":0.5}"#).await;
    assert_eq!(status, 200);
    let (status, _, _) = http_req(addr, "POST", &format!("{base}/type"), &json, r#"{"text":"482913"}"#).await;
    assert_eq!(status, 200);
    let (status, _, _) = http_req(addr, "POST", &format!("{base}/key"), &json, r#"{"key":"Enter"}"#).await;
    assert_eq!(status, 200);
    let (status, _, _) = http_req(addr, "POST", &format!("{base}/key"), &json, r#"{"key":"F12"}"#).await;
    assert_eq!(status, 400, "only the page's own keys");
    let foreign = [("Content-Type", "application/json"), ("Origin", "https://evil.example")];
    let (status, _, _) = http_req(addr, "POST", &format!("{base}/type"), &foreign, r#"{"text":"x"}"#).await;
    assert_eq!(status, 403, "another site's page cannot drive his browser");
    let (status, _, _) = http_req(addr, "GET", "/h/not-a-real-token", &[], "").await;
    assert_eq!(status, 404);
    let (status, _, _) = http_req(addr, "POST", &format!("{base}/done"), &json, "{}").await;
    assert_eq!(status, 200);
    let (status, _, _) = http_req(addr, "GET", &base, &[], "").await;
    assert_eq!(status, 404, "the link closes when he hands it back");
    assert_eq!(*target.did.lock().unwrap(), ["tap 0.25 0.5", "type 482913", "key Enter", "done"]);
}

/// Another agent holding his app token asks Stick something over A2A, using
/// Stick's own A2A client: the card is behind the token, the message reaches
/// Stick marked as from an agent, and Stick's reply is the task's result.
#[tokio::test]
async fn another_agent_asks_stick_over_a2a_and_gets_its_reply() {
    let dir = TempDir::new("a2a");
    let clock = Arc::new(FakeClock::new(1_766_700_000.0));
    let model = Arc::new(Scripted(std::sync::Mutex::new(std::collections::VecDeque::from(vec![ChatResponse {
        content: "Your dentist visit is on Friday at 4pm.".to_string(),
        ..ChatResponse::default()
    }]))));
    let (addr, tok, sqlite, _ch, _agent, api, handle) =
        start_app_stack(dir.path(), Arc::clone(&model) as Arc<dyn Provider>, clock).await;
    let client = stick_integrations::a2a::A2aClient::new();
    let peer =
        stick_integrations::a2a::AgentPeer { name: "stick".into(), url: format!("http://{addr}"), token: tok.clone() };
    let card = client.card(&peer).await.unwrap();
    assert_eq!(card["name"], "Stick");
    let stranger = stick_integrations::a2a::AgentPeer { token: "wrong-token-000000000000".into(), ..peer.clone() };
    assert!(client.card(&stranger).await.is_err(), "the card is behind his token");
    let got = client.ask(&peer, "When is my dentist visit?", Duration::from_secs(30)).await.unwrap();
    assert_eq!(got.state, "completed");
    assert_eq!(got.text, "Your dentist visit is on Friday at 4pm.");
    let (rows, _) = sqlite.app_history_page(None, 20).unwrap();
    assert!(
        rows.iter()
            .any(|r| r.text.as_deref().is_some_and(|t| t.contains("from another agent") && t.contains("dentist"))),
        "marked as from an agent"
    );
    api.stop();
    handle.abort();
}

/// Remembers what each request held, and answers "ok".
struct Seeing(std::sync::Mutex<Vec<String>>);

#[async_trait]
impl Provider for Seeing {
    fn name(&self) -> &str {
        "seeing"
    }
    fn model(&self) -> &str {
        "seeing"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let all: Vec<String> = req.messages.iter().map(|m| m.content.clone()).collect();
        self.0.lock().unwrap().push(all.join("\n---\n"));
        Ok(ChatResponse { content: "Here are a few ideas.".to_string(), ..ChatResponse::default() })
    }
}

/// An ask for advice is answered from what he said in old chats about his
/// own gear, even though no saved fact holds it and the ask shares only one
/// word with it; a question that asks no advice gets no such look-up.
#[tokio::test]
async fn advice_is_shaped_by_what_he_said_in_old_chats() {
    let dir = TempDir::new("advice");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let day = 1_766_000_000.0;
    store
        .add_message(
            "chat",
            "user",
            "I finally bought a Sony A7 III camera and I mostly shoot landscapes at sunrise.",
            None,
            day,
        )
        .unwrap();
    store.add_message("chat", "assistant", "Congratulations on the new camera!", None, day + 5.0).unwrap();
    for i in 0..40 {
        store
            .add_message(
                "chat",
                "user",
                &format!("note {i} about the garden and the weather"),
                None,
                day + 100.0 + i as f64,
            )
            .unwrap();
    }
    let model = Arc::new(Seeing(std::sync::Mutex::new(Vec::new())));
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(day + 86_400.0 * 30.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.process_batch(vec![owner_says(1, "Can you suggest some accessories for my camera setup?")]).await;
    let seen = model.0.lock().unwrap().clone();
    assert!(
        seen.iter().any(|r| r.contains("Sony A7 III") && r.contains("He asked for advice")),
        "the old chat line reached the model"
    );
    model.0.lock().unwrap().clear();
    agent.process_batch(vec![owner_says(2, "What is the capital of France?")]).await;
    let seen = model.0.lock().unwrap().clone();
    assert!(!seen.iter().any(|r| r.contains("He asked for advice")), "no advice look-up for a plain question");
}

/// Plays both the recall helper and the main model: as the helper it searches
/// once, then reports what the search showed; as the main model it notes
/// what it was given.
struct DeepScript(std::sync::Mutex<Vec<String>>);

#[async_trait]
impl Provider for DeepScript {
    fn name(&self) -> &str {
        "deep"
    }
    fn model(&self) -> &str {
        "deep"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let all: Vec<String> = req.messages.iter().map(|m| m.content.clone()).collect();
        let joined = all.join("\n---\n");
        self.0.lock().unwrap().push(joined.clone());
        if joined.contains("HIS QUESTION:") && !req.tools.is_empty() && !joined.contains("Pune") {
            return Ok(ChatResponse {
                tool_calls: vec![stick_core::ToolCall {
                    id: "h1".into(),
                    kind: "function".into(),
                    extra_content: None,
                    function: stick_core::types::ToolCallFunction {
                        name: "history_search".into(),
                        arguments: json!({"query": "moved Pune"}).to_string(),
                    },
                }],
                ..ChatResponse::default()
            });
        }
        if joined.contains("HIS QUESTION:") {
            let line = joined.lines().find(|l| l.contains("Pune")).unwrap_or("NONE").to_string();
            return Ok(ChatResponse { content: line, ..ChatResponse::default() });
        }
        Ok(ChatResponse { content: "Answered.".to_string(), ..ChatResponse::default() })
    }
}

/// A question about his past that no saved fact answers sends a helper
/// through the old chats; what it finds reaches the main model with its date.
#[tokio::test]
async fn a_question_about_his_past_gets_a_deeper_search_of_old_chats() {
    let dir = TempDir::new("deep");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let day = 1_766_000_000.0;
    store.add_message("chat", "user", "Big news, I moved to Pune last weekend!", None, day).unwrap();
    for i in 0..40 {
        store
            .add_message("chat", "user", &format!("note {i} about the garden"), None, day + 1000.0 + i as f64)
            .unwrap();
    }
    let model = Arc::new(DeepScript(std::sync::Mutex::new(Vec::new())));
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(day + 86_400.0 * 60.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.process_batch(vec![owner_says(1, "How long ago did I move to my new city?")]).await;
    let seen = model.0.lock().unwrap().clone();
    let main = seen
        .iter()
        .find(|r| !r.contains("HIS QUESTION:") && r.contains("found by a deeper search"))
        .expect("the main model got the helper's findings");
    assert!(main.contains("moved to Pune"), "{main}");
    model.0.lock().unwrap().clear();
    agent.process_batch(vec![owner_says(2, "What is the capital of France?")]).await;
    assert!(
        !model.0.lock().unwrap().iter().any(|r| r.contains("HIS QUESTION:")),
        "no deeper search for a question not about his past"
    );
}

/// An OpenAI-style server that reads each whole request and answers with a
/// short reply that says it read only 4,096 tokens, as Ollama does with its
/// default window.
async fn serve_a_cut_window() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = vec![0u8; 65536];
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else { return };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let body = json!({"choices": [{"message": {"role": "assistant", "content": "Sure."}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 4096, "completion_tokens": 2, "total_tokens": 4098}})
                .to_string();
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}/v1")
}

/// Seen on GitHub: Ollama's default window cut the start of Stick's prompt
/// off without an error, and the replies asked what the question was. The
/// reply's own count shows it read far less than it was sent; he is told
/// once, with what to change.
#[tokio::test]
async fn a_model_that_reads_only_part_of_the_prompt_is_named_once() {
    let dir = TempDir::new("cutwin");
    let url = serve_a_cut_window().await;
    let cfg_path = dir.path().join("c.yaml");
    fs::write(
        &cfg_path,
        format!("paths:\n  data: {}\ntelegram:\n  allowed_users: [42]\nproviders:\n  - name: local\n    base_url: {url}\n    api_key_env: \"\"\n    model: qwen-small\n    keyless: true\n", dir.path().display()),
    )
    .unwrap();
    let cfg = stick_core::Config::load_with_env(&cfg_path, &MapEnv::default()).unwrap();
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let model = Arc::new(
        stick_llm::ProviderChain::new(
            cfg.providers.clone(),
            cfg.env_overrides.clone(),
            Arc::new(MapEnv::default()),
            Arc::new(stick_core::clock::SystemClock),
            Some(Arc::clone(&store) as Arc<dyn Store>),
        )
        .unwrap(),
    );
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        model as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(cfg);
    assert_eq!(stick_llm::WINDOW_CUT_KEY, "model_window_cut");
    agent.process_batch(vec![owner_says(1, "Plan my week around the gym and the dentist.")]).await;
    agent.process_batch(vec![owner_says(2, "And add the plumber on Tuesday.")]).await;
    let told: Vec<String> = channel.sent_texts().into_iter().filter(|t| t.contains("OLLAMA_CONTEXT_LENGTH")).collect();
    assert_eq!(told.len(), 1, "{:?}", channel.sent_texts());
    assert!(told[0].contains("qwen-small seems to read only about 4096"), "{}", told[0]);
}

/// On Qwen 4 35B through NVIDIA's API, five of six asks for advice were
/// answered "I don't have any details about your camera setup yet": the
/// look-up searched the words of the ask, and what he had said a month before
/// shared none of them ("Sony A7 III, landscapes at sunrise" for "accessories
/// for my camera setup"). The look-up now also searches the words people use
/// about that kind of thing and about what they like, own or can't have.
#[tokio::test]
async fn advice_finds_what_he_said_even_with_no_word_in_common() {
    let cases = [
        (
            "I finally got a Sony A7 III and I mostly shoot landscapes at sunrise.",
            "Can you suggest some accessories for my camera setup?",
            "Sony A7 III",
        ),
        (
            "I'm vegetarian and I really can't handle spicy food.",
            "Any ideas for what I should cook for dinner tonight?",
            "vegetarian",
        ),
        (
            "I play acoustic guitar, mostly fingerstyle folk.",
            "Can you recommend some songs I could learn this weekend?",
            "fingerstyle",
        ),
        (
            "I'm training for my first half marathon in March, and my knees get sore after long runs.",
            "Any tips for my workouts this week?",
            "half marathon",
        ),
        (
            "We have a three-year-old daughter and a golden retriever who comes everywhere with us.",
            "Can you suggest a weekend trip near Pune?",
            "golden retriever",
        ),
        (
            "I only read science fiction, especially Ursula Le Guin and Ted Chiang.",
            "What books would you recommend for my flight next week?",
            "Le Guin",
        ),
    ];
    let mut missed = Vec::new();
    for (n, (said, asks, fact)) in cases.iter().enumerate() {
        let dir = TempDir::new(&format!("advice-words-{n}"));
        let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
        let day = 1_766_000_000.0;
        store.add_message("chat", "user", said, None, day).unwrap();
        store.add_message("chat", "assistant", "Good to know, thanks for telling me.", None, day + 5.0).unwrap();
        let filler = [
            "the plumber comes on Tuesday",
            "remind me to pay the electricity bill",
            "what's the weather like",
            "ok thanks",
            "move the dentist to Friday",
        ];
        for i in 0..40 {
            store.add_message("chat", "user", filler[i % 5], None, day + 100.0 + i as f64 * 60.0).unwrap();
        }
        let model = Arc::new(Seeing(std::sync::Mutex::new(Vec::new())));
        let channel = Arc::new(FakeChannel::new(42));
        let agent = Agent::new(
            10,
            Arc::clone(&store) as Arc<dyn Store>,
            Arc::clone(&model) as Arc<dyn Provider>,
            Arc::clone(&channel) as Arc<dyn Channel>,
            Arc::new(FakeClock::new(day + 86_400.0 * 30.0)) as Arc<dyn Clock>,
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.process_batch(vec![owner_says(1, asks)]).await;
        let seen = model.0.lock().unwrap().clone();
        if !seen.iter().any(|r| r.contains(fact) && r.contains("He asked for advice")) {
            missed.push(*asks);
        }
        // On Qwen 4 35B the old line reached the model and it still opened
        // "I don't have any notes on your food preferences": it is told the
        // lines are his own words, and not to say there is no record.
        assert!(
            seen.iter()
                .any(|r| r.contains("his own words from past chats") && r.contains("Do not say you have no record")),
            "the look-up says the lines are his"
        );
    }
    assert!(missed.is_empty(), "the old line did not reach the model for: {missed:?}");
}

/// Answers advice as if it knew nothing of him the first time, and from his
/// words once told again.
struct Forgetful(std::sync::Mutex<usize>);

#[async_trait]
impl Provider for Forgetful {
    fn name(&self) -> &str {
        "forgetful"
    }
    fn model(&self) -> &str {
        "forgetful"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        *self.0.lock().unwrap() += 1;
        let told_again = req.messages.iter().any(|m| m.content.contains("Read them again"));
        let content = if told_again {
            "You only read science fiction, so take Exhalation by Ted Chiang."
        } else {
            "I don't know your specific book preferences yet. What genres do you enjoy?"
        };
        Ok(ChatResponse { content: content.to_string(), ..ChatResponse::default() })
    }
}

/// Seen from Qwen 4 35B: advice that says it knows nothing of his tastes
/// right after his own words on them were looked up is asked for once more.
#[tokio::test]
async fn advice_that_forgets_what_was_just_looked_up_is_asked_again() {
    let dir = TempDir::new("advice-again");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let day = 1_766_000_000.0;
    store
        .add_message(
            "chat",
            "user",
            "I only read science fiction, especially Ursula Le Guin and Ted Chiang.",
            None,
            day,
        )
        .unwrap();
    let model = Arc::new(Forgetful(std::sync::Mutex::new(0)));
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::clone(&model) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(day + 86_400.0 * 30.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    );
    agent.process_batch(vec![owner_says(1, "What books would you recommend for my flight next week?")]).await;
    let said = channel.sent_texts().join("\n");
    assert!(said.contains("Ted Chiang") && !said.contains("don't know your"), "{said}");
}

/// Providers bill less and answer sooner when a request starts with the same
/// text as the one before. Two messages a minute apart, one of them touching
/// a note about a person, must start with the same system prompt and offer the
/// same tools, byte for byte; what changes (the time, the matching note) sits
/// in a note just before his message.
#[tokio::test]
async fn two_messages_in_a_row_start_with_the_same_prompt_and_tools() {
    let tmp = TempDir::new("cacheprefix");
    stick_knowledge::memfiles::write(tmp.path(), "user", "He likes his tea black.", None).unwrap();
    fs::write(tmp.path().join("PEOPLE.md"), "# People\n- Meera prefers calls before noon\n").unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let id = stick_knowledge::people::ensure(store.as_ref(), "Ravi", Some("brother"), 1.0).unwrap();
    stick_knowledge::people::add_fact(store.as_ref(), id, "lives in Delhi", "about", None, 1.0).unwrap();
    let provider = Arc::new(Recording(Mutex::new(Vec::new())));
    let clock = Arc::new(FakeClock::new(1_766_700_000.0));
    let agent = Agent::new(
        20,
        Arc::clone(&store),
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        clock.clone() as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_timezone("UTC")
    .with_config(minimal_config(tmp.path()));
    agent.handle_app_message("should I call Meera now", Some(1)).await;
    clock.advance(Duration::from_secs(60));
    agent.handle_app_message("what should I have for dinner tonight", Some(2)).await;
    let seen = provider.0.lock().unwrap();
    let fronts: Vec<&ChatRequest> = seen.iter().filter(|r| !r.tools.is_empty() && !r.background).collect();
    assert!(fronts.len() >= 2, "{} front requests", fronts.len());
    let (one, two) = (fronts[0], fronts[fronts.len() - 1]);
    assert_eq!(one.messages[0].role, stick_core::Role::System);
    assert_eq!(one.messages[0].content, two.messages[0].content, "the system prompt changed between messages");
    assert_eq!(
        serde_json::to_string(&one.tools).unwrap(),
        serde_json::to_string(&two.tools).unwrap(),
        "the tools changed between messages"
    );
    let system = &one.messages[0].content;
    for part in ["Hard rules:", "He likes his tea black.", "Ravi (brother)"] {
        assert!(system.contains(part), "missing {part:?} in {system}");
    }
    assert!(!system.contains("Now, for this turn:"), "{system}");
    // The same stable system messages lead both requests (the turn's own
    // note, just before his message, aside).
    let lead = |r: &ChatRequest| -> Vec<String> {
        let ask = r.messages.iter().rposition(|m| m.role == stick_core::Role::User).unwrap_or(0);
        r.messages[..ask.saturating_sub(1)]
            .iter()
            .take_while(|m| m.role == stick_core::Role::System)
            .map(|m| m.content.clone())
            .collect()
    };
    assert_eq!(lead(one), lead(two));
    // The turn's own note comes right before his message and carries the
    // time, which moved a minute, and the note that matched his words.
    let note_of = |r: &ChatRequest| -> String {
        let ask = r.messages.iter().rposition(|m| m.role == stick_core::Role::User).expect("his message");
        assert!(ask > 0 && r.messages[ask - 1].role == stick_core::Role::System, "{:?}", r.messages);
        r.messages[ask - 1].content.clone()
    };
    let (n1, n2) = (note_of(one), note_of(two));
    assert!(n1.contains("Now, for this turn:") && n2.contains("Now, for this turn:"), "{n1}\n---\n{n2}");
    assert!(n1.contains("Meera prefers calls before noon"), "{n1}");
    assert!(!n2.contains("Meera prefers calls"), "{n2}");
    assert_ne!(n1, n2);
    assert!(two.messages.last().is_some_and(|m| m.content.contains("dinner tonight")));
}

/// Two jobs with different briefs start with the same text up to the brief:
/// the rules, the tool hints and the voice come first, the brief after.
#[tokio::test]
async fn two_jobs_share_their_prompt_up_to_the_brief() {
    let tmp = TempDir::new("cachejobs");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(tmp.path()).unwrap());
    let provider = Arc::new(Recording(Mutex::new(Vec::new())));
    let agent = Agent::new(
        20,
        Arc::clone(&store),
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_700_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_timezone("UTC");
    agent.delegate_task_direct("Laptops", "compare three laptops under 60k", None, 42, None, false).unwrap();
    assert!(agent.wait_for_workers(Duration::from_secs(10)).await);
    agent.delegate_task_direct("Trains", "find a morning train from Pune to Mumbai", None, 42, None, false).unwrap();
    assert!(agent.wait_for_workers(Duration::from_secs(10)).await);
    let seen = provider.0.lock().unwrap();
    let sys_for = |needle: &str| -> String {
        seen.iter()
            .filter(|r| r.background)
            .map(|r| r.messages[0].content.clone())
            .find(|s| s.contains(needle))
            .unwrap_or_else(|| panic!("no job prompt with {needle}"))
    };
    let (a, b) = (sys_for("three laptops"), sys_for("morning train"));
    let shared = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let brief_at = a.find("Task brief:").expect("brief heading");
    assert!(shared > brief_at, "the two job prompts part at byte {shared}, before the brief at {brief_at}");
    let voice_at = a.find("Voice (from SOUL.md)").expect("voice block");
    assert!(voice_at < brief_at, "{a}");
}

/// A stand-in Home Assistant on loopback: states from `house`, and every
/// service call recorded.
async fn stand_in_home(house: Value) -> (String, Arc<Mutex<Vec<String>>>) {
    let hub = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", hub.local_addr().unwrap());
    let posted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&posted);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = hub.accept().await else { return };
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
            let body = if req.starts_with("POST ") {
                log.lock().unwrap().push(format!("{path} {}", req.split("\r\n\r\n").nth(1).unwrap_or("")));
                "[]".to_string()
            } else if path == "/api/states" {
                house.to_string()
            } else {
                let id = path.trim_start_matches("/api/states/");
                house
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["entity_id"] == id)
                    .map_or("{}".to_string(), Value::to_string)
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (base, posted)
}

fn home_config(dir: &Path, base: &str) -> Config {
    let path = dir.join("config.yaml");
    fs::write(
        &path,
        format!(
            "paths:\n  data: {}\nquiet_start: 23\nquiet_end: 7\ntimezone: UTC\ntelegram:\n  enabled: false\n  allowed_users: [42]\n\
             home:\n  base_url: {base}\n  token_env: PATH\n  entities:\n    - id: light.bedroom\n      name: Bedroom light\n\
             \x20   - id: lock.front_door\n      name: Front door\n    - id: media_player.kitchen\n      name: Kitchen speaker\n\
             providers:\n  - name: local\n    base_url: http://127.0.0.1:9/v1\n    api_key_env: \"\"\n    model: local\n    keyless: true\n",
            dir.display()
        ),
    )
    .unwrap();
    Config::load_with_env(&path, &MapEnv::default()).unwrap()
}

/// With his home hub set up, the tools offered on every message still fit
/// the free-tier budget: the home tools come only with a message about home.
#[tokio::test]
async fn the_front_surface_stays_in_budget_with_his_home_hub_set_up() {
    let (base, _) = stand_in_home(json!([])).await;
    let dir = TempDir::new("homebudget");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(dir.path()).unwrap());
    let provider = Arc::new(Recording(Mutex::new(Vec::new())));
    let agent = Agent::new(
        20,
        store,
        Arc::clone(&provider) as Arc<dyn Provider>,
        Arc::new(FakeChannel::new(42)) as Arc<dyn Channel>,
        Arc::new(stick_core::clock::SystemClock) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_timezone("UTC")
    .with_config(home_config(dir.path(), &base));
    agent.handle_app_message("hello", Some(1)).await;
    let widest = |from: usize| {
        let seen = provider.0.lock().unwrap();
        let front = seen[from..].iter().filter(|r| !r.tools.is_empty()).max_by_key(|r| r.tools.len()).cloned();
        (front.expect("a front request"), seen.len())
    };
    let (front, asked) = widest(0);
    let offered = front.tools.len();
    let schema = serde_json::to_string(&front.tools).map(|t| t.len()).unwrap_or(0);
    assert!(offered < 40 && schema < 16_000, "{offered} tools, {schema} chars");
    assert!(!front.tools.iter().any(|t| t.name.starts_with("home_")), "not on a message that isn't about home");
    agent.handle_app_message("dim the bedroom light to 30%", Some(2)).await;
    let (front, _) = widest(asked);
    assert!(front.tools.iter().any(|t| t.name == "home_control"), "offered on a message about home");
    assert!(!front.tools.iter().any(|t| t.name == "home_state"), "found by search, not offered in full");
}

/// Asks for one home change per message, as his words say.
struct HomeAsks;

#[async_trait]
impl Provider for HomeAsks {
    fn name(&self) -> &str {
        "home"
    }
    fn model(&self) -> &str {
        "home-1"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let last = req.messages.last().expect("a message");
        if last.role != stick_core::types::Role::User || req.tools.is_empty() {
            return Ok(ChatResponse { content: "Asked.".to_string(), ..ChatResponse::default() });
        }
        let args = if last.content.contains("unlock") {
            json!({"entity": "front door", "action": "unlock"})
        } else {
            json!({"entity": "bedroom", "action": "brightness", "value": 30})
        };
        Ok(ChatResponse {
            tool_calls: vec![stick_core::types::ToolCall {
                id: "hc1".to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: stick_core::types::ToolCallFunction {
                    name: "home_control".to_string(),
                    arguments: args.to_string(),
                },
            }],
            ..ChatResponse::default()
        })
    }
}

/// Unlocking the front door waits for his tap every time, even where he has
/// said "always allow" for it; a light he always allowed is dimmed at once.
#[tokio::test]
async fn a_lock_waits_for_his_tap_every_time_and_an_allowed_light_does_not() {
    let (base, posted) = stand_in_home(json!([
        {"entity_id": "light.bedroom", "state": "on", "attributes": {"friendly_name": "Bedroom light", "supported_color_modes": ["brightness"]}},
        {"entity_id": "lock.front_door", "state": "locked", "attributes": {"friendly_name": "Front door", "supported_features": 0}}
    ]))
    .await;
    let dir = TempDir::new("homelock");
    let store = Arc::new(SqliteStore::open(dir.path()).unwrap());
    // a saved "always allow" for either must not skip the lock's card
    store.rule_add("home:lock.front_door", 1.0).unwrap();
    store.rule_add("home:light.bedroom", 1.0).unwrap();
    let channel = Arc::new(FakeChannel::new(42));
    let agent = Agent::new(
        10,
        Arc::clone(&store) as Arc<dyn Store>,
        Arc::new(HomeAsks) as Arc<dyn Provider>,
        Arc::clone(&channel) as Arc<dyn Channel>,
        Arc::new(FakeClock::new(1_766_664_000.0)) as Arc<dyn Clock>,
        InterruptSignal::new(),
        new_soft_interrupt_queue(),
    )
    .with_config(home_config(dir.path(), &base));
    let event = |id: i64, kind, text: &str| InboundEvent {
        update_id: id,
        kind,
        message_id: Some(id),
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
        mentioned: false,
        ts: None,
        attachment: None,
    };
    agent.process_batch(vec![event(1, stick_core::InboundKind::Message, "unlock the front door")]).await;
    assert!(posted.lock().unwrap().is_empty(), "nothing unlocked before the tap");
    let card = channel.sent.lock().unwrap().iter().find(|m| !m.buttons.is_empty()).cloned().expect("an approval card");
    assert!(card.text.contains("Unlock Front door"), "{}", card.text);
    assert!(card.buttons.iter().all(|b| b.label != "Always allow"), "no way to stop asking: {:?}", card.buttons);

    let tap = stick_core::InboundKind::Callback {
        callback_id: "c1".to_string(),
        data: card.buttons[0].callback_data.clone(),
    };
    agent.process_batch(vec![event(2, tap, "")]).await;
    for _ in 0..100 {
        if !posted.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        posted.lock().unwrap().clone(),
        [r#"/api/services/lock/unlock {"entity_id":"lock.front_door"}"#],
        "unlocked once, after the tap"
    );

    let cards = channel.sent.lock().unwrap().iter().filter(|m| !m.buttons.is_empty()).count();
    agent.process_batch(vec![event(3, stick_core::InboundKind::Message, "dim the bedroom to 30%")]).await;
    for _ in 0..100 {
        if posted.lock().unwrap().len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let posted = posted.lock().unwrap().clone();
    assert_eq!(posted.len(), 2, "{posted:?}");
    assert!(posted[1].starts_with("/api/services/light/turn_on ") && posted[1].contains(r#""brightness_pct":30"#));
    assert_eq!(channel.sent.lock().unwrap().iter().filter(|m| !m.buttons.is_empty()).count(), cards, "no card for it");
}
