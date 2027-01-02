//! Adding and removing apps from the chat: "connect my GitHub", "add
//! Notion", or a tool server address he types himself. A short built-in list
//! holds well-known hosted MCP servers and how each signs in. Adding writes
//! the server into `mcp.json` only after his tap on a card that names it and
//! its address (a typed address is marked as not from the list), then
//! connects it. A server that signs in with a key reads it from the secret
//! store, entered through a secure link: a key is never taken from the chat.
//! One that signs in through its own page gets the usual sign-in link
//! (`connect_tool_server`). Removing is carded too.

#![deny(unsafe_code)]

use crate::tools::ApprovalBroker;
use crate::tools_approval::{looks_secret, str_arg, ApprovalNonces};
use crate::AgentShared;
use async_trait::async_trait;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::{Arc, Weak};
use stick_core::{AccessMode, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

/// How a listed server lets him in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Auth {
    /// A key from the secret store, sent as a bearer header.
    Token { secret: String, hosts: Vec<String> },
    /// The server's own sign-in page (OAuth), through `connect_tool_server`.
    OAuth,
}

/// One server on the built-in list.
#[derive(Debug, Clone)]
pub(crate) struct App {
    pub name: String,
    pub title: String,
    pub url: String,
    pub auth: Auth,
    pub aliases: Vec<String>,
}

fn app(name: &str, title: &str, url: &str, auth: Auth, aliases: &[&str]) -> App {
    App {
        name: name.into(),
        title: title.into(),
        url: url.into(),
        auth,
        aliases: aliases.iter().map(|s| s.to_string()).collect(),
    }
}

/// The built-in list: each provider's own documented hosted MCP server.
pub(crate) fn catalog() -> Vec<App> {
    let gh = Auth::Token {
        secret: crate::tools_github::TOKEN_NAME.into(),
        hosts: crate::tools_github::TOKEN_HOSTS.iter().map(|s| s.to_string()).collect(),
    };
    vec![
        app("github", "GitHub", "https://api.githubcopilot.com/mcp/", gh, &["gh"]),
        app("notion", "Notion", "https://mcp.notion.com/mcp", Auth::OAuth, &[]),
        app("linear", "Linear", "https://mcp.linear.app/mcp", Auth::OAuth, &[]),
        app("todoist", "Todoist", "https://ai.todoist.net/mcp", Auth::OAuth, &[]),
    ]
}

/// Apps he may ask for that the list can't add, and why.
fn not_addable(name: &str) -> Option<&'static str> {
    match name {
        "slack" => Some("Slack's hosted MCP server only lets in apps Slack has registered, and Stick signs itself up with each server, so it can't be added from here"),
        _ => None,
    }
}

/// Said when a key shows up in the arguments: the model relays why.
const KEY_REFUSAL: &str = "error: refused: that looks like a key or token, and a key is never taken from the chat: it would stay in his chat history and pass through the model. Nothing was added. Tell him to delete that message and replace the key if it is real, and that the safe way is a secure link: call add_tool_server again with just the app, and it sends him one for the key.";

fn looks_like_key(args: &Value) -> bool {
    const KEY_WORDS: [&str; 9] =
        ["token", "key", "api_key", "apikey", "password", "secret", "pat", "authorization", "headers"];
    let Some(obj) = args.as_object() else { return false };
    obj.iter().any(|(k, v)| {
        let k = k.to_ascii_lowercase();
        let text = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        (KEY_WORDS.contains(&k.as_str()) && !text.trim().is_empty() && text != "null")
            || looks_secret(&text)
            || stick_safety::redact::scrub_ingest(&text).1 > 0
    })
}

/// What is being added: a listed app, or an address he typed.
#[derive(Debug, Clone)]
struct Target {
    name: String,
    title: String,
    url: String,
    auth: Option<Auth>,
    listed: bool,
}

fn valid_name(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 24
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

fn is_loopback(url: &str) -> bool {
    matches!(stick_web::host_of(url).as_str(), "127.0.0.1" | "localhost" | "::1")
}

/// An address he typed: https (or http on this computer), no user, query or fragment.
fn check_url(url: &str) -> Result<String, String> {
    let u = url.trim();
    let low = u.to_ascii_lowercase();
    let rest = if let Some(r) = low.strip_prefix("https://") {
        r
    } else if let Some(r) = low.strip_prefix("http://") {
        if !is_loopback(u) {
            return Err("a tool server address must start with https:// (plain http only on this computer)".into());
        }
        r
    } else {
        return Err("a tool server address must start with https://".into());
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || u.contains('?') || u.contains('#') || u.contains(' ') {
        return Err("give the server's plain address, with no name, password, query or #part in it".into());
    }
    Ok(u.to_string())
}

fn name_from_host(url: &str) -> String {
    let host = stick_web::host_of(url);
    let labels: Vec<&str> =
        host.split('.').filter(|l| !l.is_empty() && !matches!(*l, "mcp" | "www" | "api" | "ai")).collect();
    let pick = if labels.len() >= 2 { labels[labels.len() - 2] } else { labels.first().copied().unwrap_or("server") };
    let slug: String = pick
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .take(24)
        .collect();
    let slug = slug.trim_matches('-').to_string();
    if valid_name(&slug) {
        slug
    } else {
        "server".to_string()
    }
}

fn target_of(catalog: &[App], args: &Value) -> Result<Target, String> {
    let app_arg = str_arg(args, "app").to_ascii_lowercase();
    let url_arg = str_arg(args, "url");
    let listed = |a: &App| Target {
        name: a.name.clone(),
        title: a.title.clone(),
        url: a.url.clone(),
        auth: Some(a.auth.clone()),
        listed: true,
    };
    if !app_arg.is_empty() {
        let key = app_arg.trim().trim_end_matches(" mcp").to_string();
        if let Some(a) =
            catalog.iter().find(|a| a.name == key || a.title.to_ascii_lowercase() == key || a.aliases.contains(&key))
        {
            return Ok(listed(a));
        }
        if let Some(why) = not_addable(&key) {
            return Err(format!("{why}. If he has another address for it, he can give that."));
        }
        if url_arg.is_empty() {
            let names: Vec<&str> = catalog.iter().map(|a| a.title.as_str()).collect();
            return Err(format!(
                "'{key}' is not on the built-in list ({}). If it has a hosted MCP server, ask him for its address and pass it as url.",
                names.join(", ")
            ));
        }
    }
    if url_arg.is_empty() {
        return Err("say which app (app) or give the server's address (url)".into());
    }
    let url = check_url(url_arg)?;
    if let Some(a) = catalog.iter().find(|a| a.url.trim_end_matches('/') == url.trim_end_matches('/')) {
        return Ok(listed(a));
    }
    let name = str_arg(args, "name").to_ascii_lowercase();
    let name = if name.is_empty() { name_from_host(&url) } else { name };
    if !valid_name(&name) {
        return Err("name must be short: lowercase letters, digits, - or _, up to 24".into());
    }
    if catalog.iter().any(|a| a.name == name) {
        return Err(format!("'{name}' is the name of a listed app; pick another name for this address"));
    }
    Ok(Target { title: name.clone(), name, url, auth: None, listed: false })
}

fn entry_of(t: &Target) -> Value {
    let mut e = Map::new();
    e.insert("transport".into(), json!("http"));
    e.insert("url".into(), json!(t.url));
    if let Some(Auth::Token { secret, .. }) = &t.auth {
        e.insert("headers".into(), json!({"Authorization": format!("Bearer {{{{secret:{secret}}}}}")}));
    }
    if t.auth == Some(Auth::OAuth) {
        e.insert("oauth".into(), json!(true));
    }
    if is_loopback(&t.url) {
        e.insert("allow_local".into(), json!(true));
    }
    Value::Object(e)
}

/// `mcp.json` as a JSON object, with the name of its servers map.
fn read_config(path: &Path) -> Result<(Value, &'static str), String> {
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return Ok((json!({"servers": {}}), "servers")),
    };
    let v: Value = serde_json::from_slice(&raw).map_err(|_| "mcp.json is not valid JSON, so it was left alone")?;
    if v.get("mcpServers").is_some_and(Value::is_object) {
        Ok((v, "mcpServers"))
    } else if v.get("servers").is_some_and(Value::is_object) || v.get("servers").is_none() {
        let mut v = v;
        if v.get("servers").is_none() {
            v["servers"] = json!({});
        }
        Ok((v, "servers"))
    } else {
        Err("mcp.json has no servers map, so it was left alone".into())
    }
}

/// Writes `mcp.json` (0600, whole file at once). When it was approved as it
/// stood (its pin matched), his tap approves the new one, so the pin follows.
fn write_config(shared: &AgentShared, path: &Path, v: &Value) -> Result<(), String> {
    let old_hash = std::fs::read(path).ok().map(|b| stick_integrations::mcp::config_hash(&b));
    let bytes = serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| format!("could not write mcp.json: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("could not write mcp.json: {e}"))?;
    let pin = shared.store.kv_get("mcp_pin").ok().flatten().unwrap_or_default();
    if !pin.trim().is_empty() && old_hash.is_some_and(|h| h.eq_ignore_ascii_case(pin.trim())) {
        let _ = shared.store.kv_set("mcp_pin", &stick_integrations::mcp::config_hash(&bytes));
    }
    Ok(())
}

fn config_path(shared: &AgentShared) -> std::path::PathBuf {
    let cfg = shared.cfg_snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    crate::tools_mcp::config_path(cfg.as_ref(), shared.store.data_dir())
}

fn server_url(v: &Value) -> String {
    v.get("url").and_then(Value::as_str).unwrap_or("").to_string()
}

/// Adds a tool server, after his tap.
pub(crate) struct AddToolServer {
    shared: Weak<AgentShared>,
    catalog: Vec<App>,
    nonces: Arc<ApprovalNonces>,
    broker: Option<Arc<dyn ApprovalBroker>>,
}

impl AddToolServer {
    pub(crate) fn new(shared: Weak<AgentShared>, broker: Option<Arc<dyn ApprovalBroker>>) -> Self {
        Self { shared, catalog: catalog(), nonces: Arc::new(ApprovalNonces::new()), broker }
    }

    #[cfg(test)]
    pub(crate) fn with_catalog(mut self, catalog: Vec<App>) -> Self {
        self.catalog = catalog;
        self
    }
}

#[async_trait]
impl Tool for AddToolServer {
    fn spec(&self) -> ToolSpec {
        let names: Vec<&str> = self.catalog.iter().map(|a| a.name.as_str()).collect();
        ToolSpec {
            name: "add_tool_server".to_string(),
            description: format!(
                "Add an app (a hosted MCP tool server) so its tools can be used: app is one of {} (\"connect my GitHub\", \"add Notion\"), or url is a server address he typed himself. Shown to him on a card first; nothing is added before his tap. Never pass a key or token: a server that needs one gets a secure link instead.",
                names.join(", ")
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "app": {"type": "string"},
                    "url": {"type": "string", "description": "only an address he typed"},
                    "name": {"type": "string", "description": "short name for a typed address"}
                }
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if ctx.is_worker || ctx.read_only_task || ctx.role_restricted {
            return Ok(ToolOutput::err("error: only he can add an app, from the chat."));
        }
        let approved = self.nonces.consume_if_valid("add_tool_server", &args).is_some();
        let (_, clean) = ApprovalNonces::strip_nonce(&args);
        if looks_like_key(&clean) {
            return Ok(ToolOutput::err(KEY_REFUSAL));
        }
        let Some(shared) = self.shared.upgrade() else {
            return Ok(ToolOutput::err("shutting down"));
        };
        let t = match target_of(&self.catalog, &clean) {
            Ok(t) => t,
            Err(e) => return Ok(ToolOutput::err(format!("error: {e}. Nothing was added."))),
        };
        let path = config_path(&shared);
        let (mut cfg, key) = match read_config(&path) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("error: {e}. Nothing was added."))),
        };
        if let Some(have) = cfg[key].get(&t.name) {
            if server_url(have).trim_end_matches('/') == t.url.trim_end_matches('/') {
                return Ok(ToolOutput::ok(format!("{} is already added ({}); nothing changed.", t.title, t.url)));
            }
            return Ok(ToolOutput::err(format!(
                "error: a tool server named \"{}\" is already there at another address ({}). Remove it first or pick another name. Nothing was added.",
                t.name,
                server_url(have)
            )));
        }
        // A key is entered through a secure link, never the chat.
        if let Some(Auth::Token { secret, hosts }) = &t.auth {
            if !stick_safety::secrets::saved_in(shared.store.data_dir(), secret) {
                let link = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).get("request_secret");
                let Some(link) = link else {
                    return Ok(ToolOutput::err(format!(
                        "error: {} signs in with a key, and no secure link can be sent here (no public address is set up). The key must not be pasted into the chat. Nothing was added.",
                        t.title
                    )));
                };
                let why = format!("the key {} signs in with", t.title);
                let sent = link.call(json!({"name": secret, "hosts": hosts, "why": why}), ctx).await;
                return Ok(match sent {
                    Ok(o) if o.ok => ToolOutput::ok(format!(
                        "{} signs in with a key, which is not saved yet, so nothing was added. Sent him a one-time secure link for {secret} in its own message: the key goes there, never in the chat, so it stays out of his chat history and out of the model's sight. Once he says it's in, call add_tool_server again.",
                        t.title
                    )),
                    Ok(o) => ToolOutput::err(format!("error: could not send the secure link: {}", o.text)),
                    Err(e) => ToolOutput::err(format!("error: could not send the secure link: {e}")),
                });
            }
        }
        if !approved {
            let how = match &t.auth {
                Some(Auth::Token { secret, .. }) => format!(", signing in with your saved key {secret}"),
                Some(Auth::OAuth) => ", then you sign in on its own page".to_string(),
                None => String::new(),
            };
            let (summary, card) = if t.listed {
                (
                    format!("add the app \"{}\" (from the built-in list) at {}{how}", t.title, t.url),
                    json!({"app": t.name}),
                )
            } else {
                (
                    format!(
                        "add the tool server \"{}\" at {} (NOT from the built-in list: an address you typed; add it only if you trust it)",
                        t.name, t.url
                    ),
                    json!({"url": t.url, "name": t.name}),
                )
            };
            return self
                .nonces
                .ask_card(self.broker.as_deref(), ctx, "add_tool_server", card, summary, String::new())
                .await;
        }
        cfg[key][t.name.as_str()] = entry_of(&t);
        if let Err(e) = write_config(&shared, &path, &cfg) {
            return Ok(ToolOutput::err(format!("error: {e}. Nothing was added.")));
        }
        let _ = crate::tools_mcp::start(&shared).await;
        if t.name == "github" {
            crate::tools_github::register(&shared);
        }
        let (n, state) = {
            let mgr = shared.mcp.lock().await;
            let n = mgr.tools.iter().filter(|m| m.server == t.name).count();
            let st = mgr.state.get(&t.name).map(|s| (s.state.clone(), s.error.clone())).unwrap_or_default();
            (n, st)
        };
        let head = format!("Added {} ({}) to his tool servers", t.title, t.url);
        Ok(if t.auth == Some(Auth::OAuth) && n == 0 {
            ToolOutput::ok(format!(
                "{head}. It needs him to sign in: call connect_tool_server with server \"{}\" to get his link.",
                t.name
            ))
        } else if state.0 == "ready" || n > 0 {
            ToolOutput::ok(format!("{head}; {n} of its tools are ready now."))
        } else {
            ToolOutput::ok(format!(
                "{head}, but it did not connect yet: {}",
                if state.1.is_empty() { "no answer from the server" } else { state.1.as_str() }
            ))
        })
    }
}

/// Removes a tool server, after his tap.
pub(crate) struct RemoveToolServer {
    shared: Weak<AgentShared>,
    nonces: Arc<ApprovalNonces>,
    broker: Option<Arc<dyn ApprovalBroker>>,
}

impl RemoveToolServer {
    pub(crate) fn new(shared: Weak<AgentShared>, broker: Option<Arc<dyn ApprovalBroker>>) -> Self {
        Self { shared, nonces: Arc::new(ApprovalNonces::new()), broker }
    }
}

#[async_trait]
impl Tool for RemoveToolServer {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "remove_tool_server".to_string(),
            description: "Remove an app (tool server) he added, by its name (\"disconnect Notion\"). Shown to him on a card first; nothing is removed before his tap.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": ["server"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if ctx.is_worker || ctx.read_only_task || ctx.role_restricted {
            return Ok(ToolOutput::err("error: only he can remove an app, from the chat."));
        }
        let approved = self.nonces.consume_if_valid("remove_tool_server", &args).is_some();
        let (_, clean) = ApprovalNonces::strip_nonce(&args);
        let Some(shared) = self.shared.upgrade() else {
            return Ok(ToolOutput::err("shutting down"));
        };
        let asked = str_arg(&clean, "server").to_ascii_lowercase();
        let path = config_path(&shared);
        let (mut cfg, key) = match read_config(&path) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("error: {e}. Nothing was removed."))),
        };
        let names: Vec<String> = cfg[key].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
        let name = names
            .iter()
            .find(|n| **n == asked)
            .cloned()
            .or_else(|| catalog().iter().find(|a| a.title.to_ascii_lowercase() == asked).map(|a| a.name.clone()));
        let Some(name) = name.filter(|n| names.contains(n)) else {
            return Ok(ToolOutput::err(format!(
                "error: no tool server named '{asked}'. He has: {}. Nothing was removed.",
                if names.is_empty() { "none".to_string() } else { names.join(", ") }
            )));
        };
        let url = server_url(&cfg[key][name.as_str()]);
        if !approved {
            let summary = format!("remove the tool server \"{name}\" ({url}) and its tools");
            let card = json!({"server": name});
            return self
                .nonces
                .ask_card(self.broker.as_deref(), ctx, "remove_tool_server", card, summary, String::new())
                .await;
        }
        if let Some(m) = cfg[key].as_object_mut() {
            m.remove(&name);
        }
        if let Err(e) = write_config(&shared, &path, &cfg) {
            return Ok(ToolOutput::err(format!("error: {e}. Nothing was removed.")));
        }
        let data_dir = shared.store.data_dir().to_string_lossy().into_owned();
        let _ = stick_safety::secrets::configure(&data_dir);
        stick_integrations::mcp_oauth::forget(&name);
        let prefix = format!("{}{}__", stick_integrations::mcp::PREFIX, stick_integrations::mcp::slug(&name, 24));
        shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).remove_prefixed(&prefix);
        let _ = crate::tools_mcp::start(&shared).await;
        Ok(ToolOutput::ok(format!("Removed the tool server \"{name}\" ({url}); its tools are gone.")))
    }
}

/// Registers the add and remove tools on the front.
pub(crate) fn register(shared: &Arc<AgentShared>) {
    let broker: Arc<dyn ApprovalBroker> = Arc::new(crate::WeakAgentOps(Arc::downgrade(shared)));
    let mut front = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner());
    front.register(Arc::new(AddToolServer::new(Arc::downgrade(shared), Some(Arc::clone(&broker)))));
    front.register(Arc::new(RemoveToolServer::new(Arc::downgrade(shared), Some(broker))));
}
