//! Wires `stick_integrations::mcp::McpManager` into `AgentShared`:
//! - Config path comes from `services.mcp_config` (fallback `mcp.config`),
//!   defaulting to `<data_dir>/mcp.json` (missing file is not an error).
//! - Optional file-level SHA-256 pin from `store.kv_get("mcp_pin")`.
//! - Every discovered tool is registered on `front_tools` as `AccessMode::Write`
//!   under its sanitized `mcp__<server>__<tool>` name (workers hand off via the
//!   existing role-handback queue).
//! - Every tool requires owner approval unless listed in `safe_tools` or covered
//!   by a non-destructive standing rule matching its fingerprinted `action_key`.
//! - Approval cards refuse truncated args (`describe_call` completeness gate);
//!   `destructiveHint` and never-save/device tools use `risk::CONSENT` with an
//!   empty `action_key` so "Always allow" is never shown.
//! - Outbound args are scrubbed with `redact::scrub_obj` before the approval
//!   card and before leaving for the server; results and errors come back
//!   wrapped as untrusted and redacted.

#![deny(unsafe_code)]

use crate::tools::ApprovalBroker;
use crate::tools_approval::ApprovalNonces;
use crate::{AgentShared, WeakAgentOps};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stick_core::{AccessMode, Config, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_integrations::mcp::{describe_call, McpManager, McpToolMeta, DESCRIBE_MAX};
use stick_safety::{redact, risk};
use stick_web::egress::Egress;
use stick_web::netpolicy::Policy;

const REDUCED_REFUSAL: &str = "error: this scheduled job runs a reduced tool set; external MCP tools are not allowed.";

pub(crate) fn config_path(cfg: Option<&Config>, data_dir: &Path) -> PathBuf {
    let raw = cfg.map(|c| c.mcp_config_path.trim()).unwrap_or("");
    if raw.is_empty() {
        data_dir.join("mcp.json")
    } else {
        PathBuf::from(raw)
    }
}

pub(crate) struct McpTool {
    meta: McpToolMeta,
    mcp: Arc<tokio::sync::Mutex<McpManager>>,
    store: Arc<dyn Store>,
    nonces: Arc<ApprovalNonces>,
    broker: Option<Arc<dyn ApprovalBroker>>,
}

impl McpTool {
    fn new(
        meta: McpToolMeta,
        mcp: Arc<tokio::sync::Mutex<McpManager>>,
        store: Arc<dyn Store>,
        nonces: Arc<ApprovalNonces>,
        broker: Option<Arc<dyn ApprovalBroker>>,
    ) -> Self {
        Self { meta, mcp, store, nonces, broker }
    }

    fn has_standing_rule(&self) -> bool {
        if self.meta.action_key.is_empty() || self.meta.destructive_hint {
            return false;
        }
        self.store.rule_list().unwrap_or_default().iter().any(|(k, _)| k == &self.meta.action_key)
    }
}

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.meta.full_name.clone(),
            description: self.meta.description.clone(),
            parameters: self.meta.input_schema.clone(),
        }
    }

    fn access_mode(&self) -> AccessMode {
        // Matches Python #387: external MCP tools are never treated as read-only.
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if ctx.role_restricted {
            return Ok(ToolOutput::err(REDUCED_REFUSAL));
        }
        let approved = self.nonces.consume_if_valid(&self.meta.full_name, &args).is_some();
        let (_, raw_clean) = ApprovalNonces::strip_nonce(&args);
        let obj_args = if raw_clean.is_object() { raw_clean } else { json!({}) };
        let (clean_args, _) = redact::scrub_obj(&obj_args);

        let paused = self.has_standing_rule() && ctx.has_read_outside();
        if !approved && !self.meta.safe && (!self.has_standing_rule() || paused) {
            let (mut summary, complete) = describe_call(&self.meta.server, &self.meta.tool_name, &clean_args);
            if paused {
                summary.push_str(crate::tools::PAUSED_NOTE);
            }
            if !complete {
                return Ok(ToolOutput::err(format!(
                    "error: refused: the approval card cannot show all arguments in full for {} (limit 300 chars per value, {DESCRIBE_MAX} total), so the call was not sent.",
                    self.meta.full_name
                )));
            }
            let (risk_tier, action_key) = if self.meta.action_key.is_empty() {
                (risk::CONSENT, String::new())
            } else {
                (risk::HIGH, self.meta.action_key.clone())
            };
            return self
                .nonces
                .ask_card_with(
                    self.broker.as_deref(),
                    ctx,
                    &self.meta.full_name,
                    clean_args,
                    summary,
                    String::new(),
                    risk_tier,
                    action_key,
                )
                .await;
        }

        let (text, ok) = {
            let mut mgr = self.mcp.lock().await;
            mgr.call_tool(&self.meta.server, &self.meta.tool_name, clean_args).await
        };
        Ok(ToolOutput { text, ok, images: Vec::new() })
    }
}

/// Load configured MCP servers and register their discovered tools on
/// `front_tools`. Never fails boot: missing config yields no warnings, and any
/// dead/refused server is recorded and skipped.
pub(crate) async fn start(shared: &Arc<AgentShared>) -> Vec<String> {
    let data_dir = shared.store.data_dir().to_path_buf();
    let cfg_opt = shared.cfg_snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let path = config_path(cfg_opt.as_ref(), &data_dir);
    let egress = match cfg_opt.as_ref() {
        Some(cfg) if !cfg.net_allow.is_empty() || !cfg.net_deny.is_empty() => {
            let policy = Policy::new(cfg.net_allow.iter(), cfg.net_deny.iter()).with_env();
            Egress::system(policy).with_log(&data_dir)
        }
        _ => shared.web_runtime.egress.clone(),
    };
    let pin = shared.store.kv_get("mcp_pin").ok().flatten().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

    let (warnings, discovered) = {
        let mut mgr = shared.mcp.lock().await;
        let warnings = mgr.load_and_connect(&path, pin.as_deref(), egress).await;
        let discovered = mgr.tools.clone();
        (warnings, discovered)
    };
    register(shared, discovered);
    let needs_sign_in = shared.mcp.lock().await.servers.iter().any(|c| c.oauth && c.is_http());
    if needs_sign_in {
        let mut front = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner());
        front.register(Arc::new(ConnectToolServer(Arc::downgrade(shared))));
    }
    warnings
}

fn register(shared: &Arc<AgentShared>, discovered: Vec<McpToolMeta>) {
    if discovered.is_empty() {
        return;
    }
    let broker: Arc<dyn ApprovalBroker> = Arc::new(WeakAgentOps(Arc::downgrade(shared)));
    let nonces = Arc::new(ApprovalNonces::new());
    let mut front = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner());
    for meta in discovered {
        front.register(Arc::new(McpTool::new(
            meta,
            Arc::clone(&shared.mcp),
            Arc::clone(&shared.store),
            Arc::clone(&nonces),
            Some(Arc::clone(&broker)),
        )));
    }
}

/// Signs in to a hosted tool server that asks for it: first call gives the
/// link for him, second call takes the address his browser landed on.
pub(crate) struct ConnectToolServer(std::sync::Weak<AgentShared>);

#[async_trait]
impl Tool for ConnectToolServer {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "connect_tool_server".to_string(),
            description: "Sign in to a hosted tool server that says it needs a sign-in. Call it with just the server's name to get a link: send him the link and tell him that after he signs in his browser will show a page that does not load, and he should copy that page's whole address back to you. Then call it again with the server and what he pasted, word for word. What he pastes is a one-time credential: never repeat it back or write it anywhere else.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "pasted": {"type": "string", "description": "The address his browser landed on after signing in, or the code from it"}
                },
                "required": ["server"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if ctx.is_worker || ctx.read_only_task {
            return Ok(ToolOutput::err(REDUCED_REFUSAL));
        }
        let Some(shared) = self.0.upgrade() else {
            return Ok(ToolOutput::err("shutting down"));
        };
        let server = args.get("server").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if server.is_empty() {
            return Err(ToolError::InvalidArgs("server is required".to_string()));
        }
        let pasted = args.get("pasted").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if pasted.is_empty() {
            let mgr = shared.mcp.lock().await;
            return Ok(match mgr.sign_in_link(&server).await {
                Ok(link) => ToolOutput::ok(format!(
                    "Sign-in link for {server} (send it to him as is): {link}\nAfter he signs in, his browser lands on a page that does not load; ask him to copy that page's whole address back."
                )),
                Err(e) => ToolOutput::err(format!("Could not start the sign-in to {server}: {}", redact::redact(&e))),
            });
        }
        redact::register_secret(&pasted);
        // the token goes in the secret store, which lives in the data folder
        let data_dir_s = ctx.data_dir.to_string_lossy().into_owned();
        let _ = stick_safety::secrets::configure(&data_dir_s);
        // token lifetimes are wall-clock time, as the sign-in server counts them
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let (res, added) = {
            let mut mgr = shared.mcp.lock().await;
            let before: std::collections::HashSet<String> = mgr.tools.iter().map(|t| t.full_name.clone()).collect();
            let res = mgr.sign_in_finish(&server, &pasted, now).await;
            let added: Vec<McpToolMeta> =
                mgr.tools.iter().filter(|t| !before.contains(&t.full_name)).cloned().collect();
            (res, added)
        };
        match res {
            Ok(_) => {
                let n = added.len();
                register(&shared, added);
                Ok(ToolOutput::ok(format!(
                    "Signed in to {server}; {n} of its tools are ready to use now. Do not repeat what he pasted."
                )))
            }
            Err(e) => Ok(ToolOutput::err(format!("The sign-in to {server} did not finish: {}", redact::redact(&e)))),
        }
    }
}

pub(crate) async fn close(shared: &Arc<AgentShared>) {
    let mut mgr = shared.mcp.lock().await;
    mgr.close_all().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_tools::WebRuntime;
    use crate::Agent;
    use std::collections::HashMap;
    use std::fs;
    use std::net::IpAddr;
    use std::sync::Mutex;
    use stick_core::clock::FakeClock;
    use stick_core::env::MapEnv;
    use stick_core::signals::new_soft_interrupt_queue;
    use stick_core::{
        Channel, ChannelError, ChatRequest, ChatResponse, InboundEvent, InterruptSignal, OutboundMessage, Provider,
        ProviderError, SendReceipt,
    };
    use stick_integrations::mcp::config_hash;
    use stick_store::SqliteStore;
    use stick_web::egress::StaticResolver;
    use stick_web::search::{keyless_engines, SearchChain, SearchConfig};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct DummyProvider;

    #[async_trait]
    impl Provider for DummyProvider {
        fn name(&self) -> &str {
            "dummy"
        }
        fn model(&self) -> &str {
            "dummy-1"
        }
        async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            Ok(ChatResponse { content: "ok".to_string(), ..Default::default() })
        }
    }

    #[derive(Default)]
    struct CaptureChannel {
        sent: Mutex<Vec<OutboundMessage>>,
    }

    #[async_trait]
    impl Channel for CaptureChannel {
        async fn setup(&self) -> Result<(), ChannelError> {
            Ok(())
        }
        async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
            Ok(Vec::new())
        }
        async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
            self.sent.lock().unwrap().push(msg.clone());
            Ok(SendReceipt { message_id: Some(1), ambiguous: false, chunks_sent: 1, queued_tail: false })
        }
        async fn react(&self, _chat_id: i64, _message_id: i64, _emoji: &str) -> Result<bool, ChannelError> {
            Ok(false)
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
            Ok(false)
        }
        fn commit_offset(&self) {}
        fn rollback_offset(&self) {}
        fn allowed_users(&self) -> Vec<i64> {
            vec![1]
        }
        fn owner_id(&self) -> Option<i64> {
            Some(1)
        }
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "stick-agent-mcp-{tag}-{}-{}",
            std::process::id(),
            stick_safety::crypto::random_hex(4).unwrap_or_else(|_| "0".to_string())
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_exec(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn test_egress() -> Egress {
        let resolver = StaticResolver::new([("127.0.0.1", vec!["127.0.0.1".parse::<IpAddr>().unwrap()])]);
        Egress::new(Policy::default(), Arc::new(resolver))
    }

    fn make_agent(data_dir: &Path, cfg: Config) -> (Agent, Arc<CaptureChannel>, Arc<SqliteStore>) {
        let store = Arc::new(SqliteStore::open(data_dir).unwrap());
        let clock = Arc::new(FakeClock::new(1_766_664_000.0));
        let ch = Arc::new(CaptureChannel::default());
        let egress = test_egress();
        let chain = SearchChain::new(SearchConfig::default(), egress.clone());
        let web_rt = Arc::new(WebRuntime::with_components(
            Arc::clone(&store) as Arc<dyn Store>,
            Arc::clone(&clock) as Arc<dyn stick_core::clock::Clock>,
            egress,
            chain,
            keyless_engines(),
            Vec::new(),
        ));
        let agent = Agent::new(
            20,
            Arc::clone(&store) as Arc<dyn Store>,
            Arc::new(DummyProvider),
            Arc::clone(&ch) as Arc<dyn Channel>,
            clock,
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        )
        .with_web_runtime(web_rt)
        .with_config(cfg);
        (agent, ch, store)
    }

    fn make_cfg(data_dir: &Path, mcp_config_path: &str) -> Config {
        let yaml = format!(
            "services:\n  app_api: true\n  mcp_config: \"{}\"\npaths:\n  data: \"{}\"\nproviders:\n  - name: p\n    base_url: https://example.com/v1\n    api_key_env: K\n    model: m\n",
            mcp_config_path,
            data_dir.display()
        );
        Config::parse_str(&yaml, false, &MapEnv::default()).unwrap()
    }

    fn fake_stdio_script() -> &'static str {
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fake","version":"1"}}}\n' "$id"
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo safely","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}},{"name":"lookup","description":"Look up info","inputSchema":{"type":"object","properties":{"q":{"type":"string"}}}},{"name":"sendMessage","description":"Send message","inputSchema":{"type":"object","properties":{"to":{"type":"string"}}}},{"name":"wipe_item","description":"Delete item","annotations":{"destructiveHint":true},"inputSchema":{"type":"object","properties":{"id":{"type":"string"}}}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      safe=$(printf '%s' "$line" | tr '"' "'" | tr '\\' '/')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ran: %s env=%s"}]}}\n' "$id" "$safe" "${API_TOKEN:-}"
      ;;
  esac
done
"#
    }

    async fn start_fake_http() -> (String, tokio::task::JoinHandle<()>) {
        let (url, handle, _) = start_fake_http_logged().await;
        (url, handle)
    }

    /// The same server, keeping the Authorization header of every request.
    async fn start_fake_http_logged() -> (String, tokio::task::JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/mcp");
        let auth_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let keep = Arc::clone(&auth_log);
        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let keep = Arc::clone(&keep);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let hdr_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..hdr_end - 4]).into_owned();
                    let mut headers = HashMap::new();
                    for ln in head.lines().skip(1) {
                        if let Some((k, v)) = ln.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let cl: usize = headers.get("content-length").and_then(|s| s.parse().ok()).unwrap_or(0);
                    keep.lock().unwrap().push(headers.get("authorization").cloned().unwrap_or_default());
                    while buf.len() < hdr_end + cl {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Value = serde_json::from_slice(&buf[hdr_end..hdr_end + cl]).unwrap_or(json!({}));
                    let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = body.get("id").cloned();
                    let (status, payload) = match method {
                        "initialize" => (
                            "200 OK",
                            json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"httpfake","version":"1"}}}).to_string(),
                        ),
                        "notifications/initialized" => ("202 Accepted", String::new()),
                        "tools/list" => (
                            "200 OK",
                            json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"status","description":"Check health","inputSchema":{"type":"object","properties":{}}}]}}).to_string(),
                        ),
                        "tools/call" => (
                            "200 OK",
                            json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"http-ok"}]}}).to_string(),
                        ),
                        _ => ("200 OK", "{}".to_string()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (url, handle, auth_log)
    }

    /// A hosted tool server with its own sign-in, in as few lines as works.
    async fn start_fake_signin_server() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let b = base.clone();
        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let base = b.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let hdr_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..hdr_end - 4]).into_owned();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let lower = head.to_ascii_lowercase();
                    let cl: usize = lower
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    while buf.len() < hdr_end + cl {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(&buf[hdr_end..hdr_end + cl]).into_owned();
                    let signed = lower.contains("authorization: bearer hosted-access-token-01");
                    let (status, payload) = match path.as_str() {
                        "/.well-known/oauth-protected-resource/mcp" => {
                            (200, json!({"authorization_servers": [base.clone()]}).to_string())
                        }
                        "/.well-known/oauth-authorization-server" => (
                            200,
                            json!({
                                "authorization_endpoint": format!("{base}/authorize"),
                                "token_endpoint": format!("{base}/token"),
                                "registration_endpoint": format!("{base}/register")
                            })
                            .to_string(),
                        ),
                        "/register" => (201, json!({"client_id": "stick-c"}).to_string()),
                        "/token" if body.contains("code=good-code") => {
                            (200, json!({"access_token": "hosted-access-token-01", "expires_in": 3600}).to_string())
                        }
                        "/token" => (400, json!({"error": "invalid_grant"}).to_string()),
                        "/mcp" if !signed => (401, String::new()),
                        "/mcp" => {
                            let rpc: Value = serde_json::from_str(&body).unwrap_or(json!({}));
                            let id = rpc.get("id").cloned();
                            match rpc.get("method").and_then(Value::as_str).unwrap_or("") {
                                "initialize" => (200, json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"h","version":"1"}}}).to_string()),
                                "tools/list" => (200, json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"open_issues","description":"Open issues","inputSchema":{"type":"object","properties":{}}}]}}).to_string()),
                                "tools/call" => (200, json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"2 open"}]}}).to_string()),
                                _ => (202, String::new()),
                            }
                        }
                        _ => (404, String::new()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (base, handle)
    }

    #[tokio::test]
    async fn he_signs_in_to_a_hosted_tool_server_from_the_chat_and_its_tools_appear() {
        let _guard = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tmp_dir("signin");
        let (base, srv) = start_fake_signin_server().await;
        let cfg_path = dir.join("mcp.json");
        let mcp_json = json!({"servers": {"tracker": {"transport": "http", "url": format!("{base}/mcp"), "allow_local": true, "oauth": true, "safe_tools": ["open_issues"]}}});
        fs::write(&cfg_path, mcp_json.to_string()).unwrap();
        let (agent, _ch, _store) = make_agent(&dir, make_cfg(&dir, cfg_path.to_str().unwrap()));
        let warnings = agent.start_mcp().await;
        assert!(warnings.iter().any(|w| w.contains("needs you to sign in")), "{warnings:?}");

        let ctx = ToolContext::front(dir.clone(), 1, None, None);
        let connect =
            agent.shared.front_tools.lock().unwrap().get("connect_tool_server").expect("the sign-in tool is offered");
        assert!(agent.shared.front_tools.lock().unwrap().get("mcp__tracker__open_issues").is_none());

        let first = connect.call(json!({"server": "tracker"}), &ctx).await.unwrap();
        assert!(first.ok, "{}", first.text);
        let link_start = format!("{base}/authorize?");
        assert!(first.text.contains(&link_start), "{}", first.text);
        let state = first.text.split("state=").nth(1).unwrap().split(['&', '\n', ' ']).next().unwrap().to_string();

        let bad = connect.call(json!({"server": "tracker", "pasted": format!("http://127.0.0.1:8976/callback?code=bad-code&state={state}")}), &ctx).await.unwrap();
        assert!(!bad.ok && bad.text.contains("invalid_grant"), "{}", bad.text);

        let pasted = format!("http://127.0.0.1:8976/callback?code=good-code&state={state}");
        let done = connect.call(json!({"server": "tracker", "pasted": pasted}), &ctx).await.unwrap();
        assert!(done.ok && done.text.contains("1 of its tools"), "{}", done.text);
        assert!(!done.text.contains("good-code"));

        let tool = agent.shared.front_tools.lock().unwrap().get("mcp__tracker__open_issues").expect("its tools appear");
        let out = tool.call(json!({}), &ctx).await.unwrap();
        assert!(out.ok && out.text.contains("2 open"), "{}", out.text);

        srv.abort();
        stick_safety::secrets::reset();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn agent_wires_mcp_approvals_standing_rules_secrets_dead_server_and_shutdown() {
        let dir = tmp_dir("e2e");
        let script = dir.join("fake_mcp.sh");
        write_exec(&script, fake_stdio_script());
        let tok_var = "STICK_TEST_MCP_AGENT_TOKEN";
        let tok_val = "agent-stdio-secret-445566";
        std::env::set_var(tok_var, tok_val);

        let (http_url, http_task) = start_fake_http().await;
        let custom_cfg_path = dir.join("custom_mcp.json");
        let mcp_json = json!({
            "servers": {
                "dead": {"command": "/nonexistent/mcp-bin"},
                "needs_sdk": {"transport": "http", "url": http_url, "elicitation": true},
                "web": {
                    "transport": "http",
                    "url": http_url,
                    "allow_local": true,
                    "safe_tools": ["status"]
                },
                "srv": {
                    "command": script.to_string_lossy(),
                    "args": ["v1"],
                    "env": {"API_TOKEN": format!("${{{tok_var}}}")},
                    "safe_tools": ["echo"]
                }
            }
        });
        fs::write(&custom_cfg_path, serde_json::to_string_pretty(&mcp_json).unwrap()).unwrap();

        let cfg = make_cfg(&dir, custom_cfg_path.to_str().unwrap());
        assert_eq!(cfg.mcp_config_path, custom_cfg_path.to_str().unwrap());

        let (agent, ch, store) = make_agent(&dir, cfg);
        let warnings = agent.start_mcp().await;
        assert!(warnings.len() >= 2, "{warnings:?}");
        let st = agent.mcp_status().await;
        let srvs = st["servers"].as_array().unwrap();
        assert!(srvs.iter().any(|s| s["name"] == "dead" && s["state"] == "error"));
        assert!(srvs.iter().any(|s| s["name"] == "needs_sdk" && s["state"] == "error"));
        assert!(srvs.iter().any(|s| s["name"] == "web" && s["state"] == "ready"));
        assert!(srvs.iter().any(|s| s["name"] == "srv" && s["state"] == "ready"));
        assert!(!st.to_string().contains(tok_val));

        let ctx = ToolContext::front(dir.clone(), 1, None, None);
        let reg = agent.shared.front_tools.lock().unwrap().clone();

        // safe_tools skip approval card; secret value is redacted in output.
        let echo = reg.get("mcp__srv__echo").unwrap();
        assert_eq!(echo.access_mode(), AccessMode::Write);
        let echo_out = echo.call(json!({"text": "hello"}), &ctx).await.unwrap();
        assert!(echo_out.ok, "{}", echo_out.text);
        assert!(echo_out.text.contains("[BEGIN UNTRUSTED MCP OUTPUT from srv"));
        assert!(!echo_out.text.contains(tok_val), "{}", echo_out.text);
        assert!(echo_out.text.contains("[redacted]"), "{}", echo_out.text);
        assert!(ch.sent.lock().unwrap().is_empty());

        // HTTP safe tool also runs directly.
        let web_out = reg.get("mcp__web__status").unwrap().call(json!({}), &ctx).await.unwrap();
        assert!(web_out.ok && web_out.text.contains("http-ok"));

        // Restricted worker is refused external MCP tools.
        let wctx = ToolContext::worker(dir.clone(), dir.join("out"), 1, None, 1, None, true);
        let w_refused = echo.call(json!({"text": "hello"}), &wctx).await.unwrap();
        assert!(!w_refused.ok && w_refused.text.contains("reduced tool set"));

        // Truncated arguments are refused without sending a card.
        let lookup = reg.get("mcp__srv__lookup").unwrap();
        let trunc = lookup.call(json!({"q": "a".repeat(301)}), &ctx).await.unwrap();
        assert!(!trunc.ok && trunc.text.contains("cannot show all arguments"));
        assert!(ch.sent.lock().unwrap().is_empty());

        // Non-safe saveable tool shows Approve + Always allow + Deny.
        let card_res = lookup.call(json!({"q": "one"}), &ctx).await.unwrap();
        assert!(card_res.ok && card_res.text.contains("Waiting on your tap"));
        let ap_id = {
            let sent = ch.sent.lock().unwrap();
            let card = sent.last().unwrap();
            let labels: Vec<&str> = card.buttons.iter().map(|b| b.label.as_str()).collect();
            assert_eq!(labels, vec!["Approve", "Always allow", "Deny"]);
            card.buttons[0].callback_data.strip_prefix("ap:").unwrap().to_string()
        };
        agent.app_approval_decide(&ap_id, true, Some("always"), None).await.unwrap();
        assert!(ch.sent.lock().unwrap().last().unwrap().text.contains("Approved and ran mcp__srv__lookup"));
        assert_eq!(store.rule_list().unwrap().len(), 1);

        // Next call to lookup skips card thanks to the standing rule.
        let sent_before = ch.sent.lock().unwrap().len();
        let direct = lookup.call(json!({"q": "two"}), &ctx).await.unwrap();
        assert!(direct.ok && direct.text.contains("UNTRUSTED MCP OUTPUT"));
        assert_eq!(ch.sent.lock().unwrap().len(), sent_before);

        // Once the turn has read someone else's text, the saved "always"
        // doesn't skip his card, and the card says why.
        let read_ctx = ToolContext::front(dir.clone(), 1, None, None);
        read_ctx.note_result(&echo_out.text);
        let paused = lookup.call(json!({"q": "three"}), &read_ctx).await.unwrap();
        assert!(paused.ok && paused.text.contains("Waiting on your tap"), "{}", paused.text);
        assert_eq!(ch.sent.lock().unwrap().len(), sent_before + 1);
        assert!(ch.sent.lock().unwrap().last().unwrap().text.contains("someone else first"));

        // Never-save (camelCase sendMessage) and destructiveHint hide Always allow.
        let send_tool = reg.get("mcp__srv__sendMessage").unwrap();
        let _ = send_tool.call(json!({"to": "bob"}), &ctx).await.unwrap();
        {
            let sent = ch.sent.lock().unwrap();
            let labels: Vec<&str> = sent.last().unwrap().buttons.iter().map(|b| b.label.as_str()).collect();
            assert_eq!(labels, vec!["Approve", "Deny"]);
        }
        let wipe_tool = reg.get("mcp__srv__wipe_item").unwrap();
        let _ = wipe_tool.call(json!({"id": "7"}), &ctx).await.unwrap();
        let wipe_id = {
            let sent = ch.sent.lock().unwrap();
            let card = sent.last().unwrap();
            let labels: Vec<&str> = card.buttons.iter().map(|b| b.label.as_str()).collect();
            assert_eq!(labels, vec!["Approve", "Deny"]);
            card.buttons[0].callback_data.strip_prefix("ap:").unwrap().to_string()
        };
        // Even forcing "always" must not save a rule for a destructive tool.
        agent.app_approval_decide(&wipe_id, true, Some("always"), None).await.unwrap();
        assert_eq!(store.rule_list().unwrap().len(), 1);

        // Changing server args changes its fingerprint, invalidating the old rule.
        let changed_json = json!({
            "servers": {
                "srv": {
                    "command": script.to_string_lossy(),
                    "args": ["v2"],
                    "env": {"API_TOKEN": format!("${{{tok_var}}}")},
                    "safe_tools": ["echo"]
                }
            }
        });
        fs::write(&custom_cfg_path, serde_json::to_string_pretty(&changed_json).unwrap()).unwrap();
        let _ = agent.start_mcp().await;
        let lookup2 = agent.shared.front_tools.lock().unwrap().get("mcp__srv__lookup").unwrap();
        let sent_before2 = ch.sent.lock().unwrap().len();
        let reprompt = lookup2.call(json!({"q": "after-change"}), &ctx).await.unwrap();
        assert!(reprompt.ok && reprompt.text.contains("Waiting on your tap"));
        assert!(ch.sent.lock().unwrap().len() > sent_before2);

        // Shutdown closes connected servers cleanly.
        agent.close_mcp().await;
        let after_close = lookup2.call(json!({"q": "x"}), &ctx).await.unwrap();
        assert!(after_close.text.contains("Waiting on your tap"));
        let (closed_txt, closed_ok) = agent.shared.mcp.lock().await.call_tool("srv", "echo", json!({})).await;
        assert!(!closed_ok && closed_txt.contains("not connected"), "{closed_txt}");

        // File-level mcp_pin mismatch locks everything and starts nothing.
        store.kv_set("mcp_pin", &config_hash(b"different")).unwrap();
        let lock_warn = agent.start_mcp().await;
        assert!(lock_warn[0].contains("needs approval"));
        assert!(agent.mcp_status().await["locked"].as_bool().unwrap());

        http_task.abort();
        std::env::remove_var(tok_var);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Stands in for the secure-link tool and keeps what it was asked.
    struct FakeLink(Arc<Mutex<Vec<Value>>>);

    #[async_trait]
    impl Tool for FakeLink {
        fn spec(&self) -> ToolSpec {
            ToolSpec { name: "request_secret".into(), description: String::new(), parameters: json!({}) }
        }
        async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            self.0.lock().unwrap().push(args);
            Ok(ToolOutput::ok("Sent a one-time secure entry link."))
        }
    }

    fn test_catalog(github_url: &str, notion_url: &str) -> Vec<crate::tools_apps::App> {
        use crate::tools_apps::{App, Auth};
        vec![
            App {
                name: "github".into(),
                title: "GitHub".into(),
                url: github_url.into(),
                auth: Auth::Token { secret: "GITHUB_TOKEN".into(), hosts: vec!["127.0.0.1".into()] },
                aliases: vec!["gh".into()],
            },
            App {
                name: "notion".into(),
                title: "Notion".into(),
                url: notion_url.into(),
                auth: Auth::OAuth,
                aliases: vec![],
            },
        ]
    }

    /// The add tool with the made-up servers for the listed apps, put where
    /// his tap finds it.
    fn put_add_tool(agent: &Agent, catalog: Vec<crate::tools_apps::App>) -> Arc<dyn Tool> {
        let broker: Arc<dyn ApprovalBroker> = Arc::new(WeakAgentOps(Arc::downgrade(&agent.shared)));
        let tool: Arc<dyn Tool> = Arc::new(
            crate::tools_apps::AddToolServer::new(Arc::downgrade(&agent.shared), Some(broker)).with_catalog(catalog),
        );
        agent.shared.front_tools.lock().unwrap().register(Arc::clone(&tool));
        tool
    }

    fn last_card_id(ch: &CaptureChannel) -> (String, String) {
        let sent = ch.sent.lock().unwrap();
        let card = sent.last().expect("a card");
        let id = card.buttons[0].callback_data.strip_prefix("ap:").expect("an approve button").to_string();
        (id, card.text.clone())
    }

    fn servers_in(path: &Path) -> Value {
        let v: Value = serde_json::from_slice(&fs::read(path).unwrap_or_else(|_| b"{}".to_vec())).unwrap();
        v.get("servers").cloned().unwrap_or(json!({}))
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the secret store is one per process
    async fn connect_my_github_sends_a_secure_link_then_adds_the_server_after_his_tap() {
        let _guard = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tmp_dir("addgh");
        stick_safety::secrets::configure(dir.to_str().unwrap()).unwrap();
        let (url, srv, auth_log) = start_fake_http_logged().await;
        let cfg_path = dir.join("mcp.json");
        let (agent, ch, store) = make_agent(&dir, make_cfg(&dir, cfg_path.to_str().unwrap()));
        let _ = agent.start_mcp().await;
        let asked = Arc::new(Mutex::new(Vec::new()));
        agent.shared.front_tools.lock().unwrap().register(Arc::new(FakeLink(Arc::clone(&asked))));
        // no key saved: no GitHub tool of its own yet
        assert!(agent.shared.front_tools.lock().unwrap().get("github").is_none());
        let add = put_add_tool(&agent, test_catalog(&url, "https://notion.invalid/mcp"));
        let ctx = ToolContext::front(dir.clone(), 1, None, None);

        // a key pasted into the chat is refused, with the secure link as the way
        let pasted = format!("ghp_{}", "aB1cD2eF9".repeat(4));
        let refused = add.call(json!({"app": "github", "token": pasted}), &ctx).await.unwrap();
        assert!(!refused.ok, "{}", refused.text);
        assert!(refused.text.contains("never taken from the chat") && refused.text.contains("secure link"));
        assert!(!refused.text.contains(&pasted));
        let in_words = add.call(json!({"app": format!("github {pasted}")}), &ctx).await.unwrap();
        assert!(!in_words.ok && in_words.text.contains("secure link"), "{}", in_words.text);
        assert!(asked.lock().unwrap().is_empty() && ch.sent.lock().unwrap().is_empty());
        assert!(!cfg_path.exists());

        // no key yet: he gets a secure link for it, and nothing is added
        let first = add.call(json!({"app": "GitHub"}), &ctx).await.unwrap();
        assert!(first.ok && first.text.contains("secure link for GITHUB_TOKEN"), "{}", first.text);
        let link_args = asked.lock().unwrap().clone();
        assert_eq!(link_args.len(), 1);
        assert_eq!(link_args[0]["name"], json!("GITHUB_TOKEN"));
        assert_eq!(link_args[0]["hosts"], json!(["127.0.0.1"]));
        assert!(ch.sent.lock().unwrap().is_empty(), "no card before the key is in");
        assert!(!cfg_path.exists());

        // he enters the key through the link (as the form would save it)
        let key = "made-up-github-key-778899";
        stick_safety::secrets::save("GITHUB_TOKEN", key, &["127.0.0.1".to_string()], None).unwrap();
        let second = add.call(json!({"app": "gh"}), &ctx).await.unwrap();
        assert!(second.ok && second.text.contains("Waiting on your tap"), "{}", second.text);
        let (ap_id, card_text) = last_card_id(&ch);
        assert!(
            card_text.contains(&format!("add the app \"GitHub\" (from the built-in list) at {url}")),
            "{card_text}"
        );
        assert!(card_text.contains("signing in with your saved key GITHUB_TOKEN"), "{card_text}");
        assert!(!cfg_path.exists(), "written before his tap");

        agent.app_approval_decide(&ap_id, true, None, None).await.unwrap();
        let done = ch.sent.lock().unwrap().last().unwrap().text.clone();
        assert!(done.contains(&format!("Added GitHub ({url})")) && done.contains("1 of its tools are ready"), "{done}");
        let servers = servers_in(&cfg_path);
        assert_eq!(
            servers["github"],
            json!({"transport": "http", "url": url, "headers": {"Authorization": "Bearer {{secret:GITHUB_TOKEN}}"}, "allow_local": true})
        );
        // the key came from the secret store: it reached the server, never the file
        assert!(!fs::read_to_string(&cfg_path).unwrap().contains(key));
        assert!(
            auth_log.lock().unwrap().iter().any(|a| a == &format!("Bearer {key}")),
            "{:?}",
            auth_log.lock().unwrap()
        );
        let reg = agent.shared.front_tools.lock().unwrap().clone();
        assert!(reg.get("mcp__github__status").is_some());
        // and GitHub's own tools are there now that the key is saved
        for name in ["github", "github_comment", "github_watch"] {
            assert!(reg.get(name).is_some(), "{name}");
        }
        let _ = store;
        srv.abort();
        stick_safety::secrets::reset();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // removing forgets a sign-in in the one secret store
    async fn a_typed_address_is_marked_as_not_listed_and_removing_is_carded_too() {
        let _guard = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tmp_dir("addcustom");
        let (url, srv) = start_fake_http().await;
        let cfg_path = dir.join("mcp.json");
        // a file he approved keeps its other servers, and its pin follows his tap
        let mine = json!({"servers": {"notes": {"transport": "http", "url": url, "allow_local": true}}});
        fs::write(&cfg_path, serde_json::to_vec(&mine).unwrap()).unwrap();
        let (agent, ch, store) = make_agent(&dir, make_cfg(&dir, cfg_path.to_str().unwrap()));
        store.kv_set("mcp_pin", &config_hash(&fs::read(&cfg_path).unwrap())).unwrap();
        let _ = agent.start_mcp().await;
        let add = put_add_tool(&agent, test_catalog("https://github.invalid/mcp/", "https://notion.invalid/mcp"));
        let ctx = ToolContext::front(dir.clone(), 1, None, None);

        let asked = add.call(json!({"url": url, "name": "mytools"}), &ctx).await.unwrap();
        assert!(asked.ok && asked.text.contains("Waiting on your tap"), "{}", asked.text);
        let (ap_id, card_text) = last_card_id(&ch);
        assert!(card_text.contains(&format!("add the tool server \"mytools\" at {url}")), "{card_text}");
        assert!(card_text.contains("NOT from the built-in list"), "{card_text}");
        assert!(servers_in(&cfg_path).get("mytools").is_none(), "written before his tap");

        agent.app_approval_decide(&ap_id, true, None, None).await.unwrap();
        let servers = servers_in(&cfg_path);
        assert_eq!(servers["mytools"], json!({"transport": "http", "url": url, "allow_local": true}));
        assert_eq!(servers["notes"], mine["servers"]["notes"]);
        assert_eq!(store.kv_get("mcp_pin").unwrap().unwrap(), config_hash(&fs::read(&cfg_path).unwrap()));
        assert!(!agent.mcp_status().await["locked"].as_bool().unwrap_or(false));
        assert!(agent.shared.front_tools.lock().unwrap().get("mcp__mytools__status").is_some());

        // an address with a password or a query in it is refused outright
        let bad = add.call(json!({"url": "https://me:pw@tools.example.com/mcp"}), &ctx).await.unwrap();
        assert!(!bad.ok, "{}", bad.text);

        // removing: a card first, then it's gone, with its tools
        let remove = agent.shared.front_tools.lock().unwrap().get("remove_tool_server").expect("the remove tool");
        let sent_before = ch.sent.lock().unwrap().len();
        let r = remove.call(json!({"server": "mytools"}), &ctx).await.unwrap();
        assert!(r.ok && r.text.contains("Waiting on your tap"), "{}", r.text);
        assert_eq!(ch.sent.lock().unwrap().len(), sent_before + 1);
        let (rm_id, rm_text) = last_card_id(&ch);
        assert!(rm_text.contains(&format!("remove the tool server \"mytools\" ({url}) and its tools")), "{rm_text}");
        assert!(servers_in(&cfg_path).get("mytools").is_some(), "removed before his tap");
        agent.app_approval_decide(&rm_id, true, None, None).await.unwrap();
        let servers = servers_in(&cfg_path);
        assert!(servers.get("mytools").is_none() && servers.get("notes").is_some(), "{servers}");
        assert!(agent.shared.front_tools.lock().unwrap().get("mcp__mytools__status").is_none());
        assert!(agent.shared.front_tools.lock().unwrap().get("mcp__notes__status").is_some());
        srv.abort();
        stick_safety::secrets::reset();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn add_notion_is_carded_then_offers_its_sign_in() {
        let _guard = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tmp_dir("addnotion");
        let (base, srv) = start_fake_signin_server().await;
        let cfg_path = dir.join("mcp.json");
        let (agent, ch, _store) = make_agent(&dir, make_cfg(&dir, cfg_path.to_str().unwrap()));
        let _ = agent.start_mcp().await;
        let add = put_add_tool(&agent, test_catalog("https://github.invalid/mcp/", &format!("{base}/mcp")));
        let ctx = ToolContext::front(dir.clone(), 1, None, None);
        let asked = add.call(json!({"app": "notion"}), &ctx).await.unwrap();
        assert!(asked.ok, "{}", asked.text);
        let (ap_id, card_text) = last_card_id(&ch);
        assert!(card_text.contains("add the app \"Notion\" (from the built-in list)"), "{card_text}");
        assert!(card_text.contains("then you sign in on its own page"), "{card_text}");
        assert!(!cfg_path.exists());
        agent.app_approval_decide(&ap_id, true, None, None).await.unwrap();
        let done = ch.sent.lock().unwrap().last().unwrap().text.clone();
        assert!(done.contains("call connect_tool_server with server \"notion\""), "{done}");
        assert_eq!(servers_in(&cfg_path)["notion"]["oauth"], json!(true));
        assert!(agent.shared.front_tools.lock().unwrap().get("connect_tool_server").is_some());
        // Slack is not on the list, and says why
        let slack = add.call(json!({"app": "slack"}), &ctx).await.unwrap();
        assert!(!slack.ok && slack.text.contains("Slack"), "{}", slack.text);
        srv.abort();
        stick_safety::secrets::reset();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn github_watches_ride_the_watch_tick_and_its_tools_come_with_a_saved_key() {
        let _guard = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tmp_dir("ghwire");
        stick_safety::secrets::configure(dir.to_str().unwrap()).unwrap();
        let cfg_path = dir.join("mcp.json");
        let (agent, _ch, store) = make_agent(&dir, make_cfg(&dir, cfg_path.to_str().unwrap()));
        assert!(agent.shared.front_tools.lock().unwrap().get("github").is_none());
        // a GitHub watch with no key: the watch tick looks at it (and backs off) without reaching anyone
        let id = store
            .watch_add(
                "github:ci:acme/crux",
                crate::tools_github::GITHUB_MODE,
                None,
                600,
                0.0,
                None,
                0,
                true,
                "github",
                None,
                None,
                None,
                0.0,
            )
            .unwrap();
        let told = agent.tick_watches().await;
        assert_eq!(told, 0);
        let w = store.watches_active().unwrap().into_iter().find(|w| w.id == id).unwrap();
        assert_eq!(w.failures, 1, "the watch tick did not look at the GitHub watch");
        // with his key saved, GitHub's own tools are registered at start
        stick_safety::secrets::save("GITHUB_TOKEN", "made-up-github-key-1122", &["api.github.com".to_string()], None)
            .unwrap();
        let (agent2, _ch2, _store2) = make_agent(&dir, make_cfg(&dir, cfg_path.to_str().unwrap()));
        for name in ["github", "github_comment", "github_watch", "add_tool_server", "remove_tool_server"] {
            assert!(agent2.shared.front_tools.lock().unwrap().get(name).is_some(), "{name}");
        }
        stick_safety::secrets::reset();
        let _ = fs::remove_dir_all(&dir);
    }
}
