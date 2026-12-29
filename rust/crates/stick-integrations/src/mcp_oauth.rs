//! Sign-in for hosted MCP servers (OAuth 2.1 with PKCE), done the way the
//! Google grant is done here: he gets a link in the chat, signs in in his own
//! browser, and pastes back the address the browser lands on. Nothing listens
//! on the box for the redirect.
//!
//! The steps are the MCP authorization spec's: the server's protected-resource
//! metadata (RFC 9728) names its authorization server, whose metadata (RFC
//! 8414) gives the endpoints; the client registers itself (RFC 7591) and the
//! code is traded with a PKCE verifier (RFC 7636). The shape of the host's part
//! (a token store, a link handed out, a pasted code taken back) follows the
//! Python version, which used the MCP SDK's provider; this is our own code.
//!
//! The token lives in the secret store, bound to the server's and the
//! authorization server's hosts, and is never shown to the model.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use stick_safety::crypto::{base64url_encode_nopad, random_urlsafe, sha256};
use stick_safety::{redact, secrets};
use stick_web::egress::{Egress, GetOptions};

/// Where his browser is sent after he signs in. Nothing answers there: the
/// page fails to load and he copies its address back into the chat.
pub const REDIRECT_URI: &str = "http://127.0.0.1:8976/callback";

#[derive(Debug, Clone, PartialEq)]
pub struct AuthMeta {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
}

#[derive(Debug, Clone)]
struct Pending {
    verifier: String,
    state: String,
    client_id: String,
    token_endpoint: String,
    resource: String,
    allowed: Vec<String>,
}

fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static P: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The secret that holds a server's token.
pub fn secret_name(server: &str) -> String {
    let safe: String =
        server.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).take(24).collect();
    format!("MCP_OAUTH_{safe}")
}

fn origin(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    format!("{scheme}://{host}")
}

fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let path = rest.find('/').map_or("", |i| &rest[i..]);
    path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/').to_string()
}

fn opts(allowed: &[String]) -> GetOptions {
    GetOptions {
        allowed: allowed.to_vec(),
        timeout: Duration::from_secs(15),
        headers: vec![("Accept".to_string(), "application/json".to_string())],
        max_hops: 0,
        max_bytes: Some(256 * 1024),
    }
}

async fn get_json(egress: &Egress, url: &str, allowed: &[String]) -> Option<Value> {
    let resp = egress.guarded_get(url, &opts(allowed)).await.ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    serde_json::from_slice(&resp.body).ok()
}

/// The authorization server's endpoints for an MCP server.
pub async fn discover(egress: &Egress, server_url: &str, allowed: &[String]) -> Result<AuthMeta, String> {
    let (o, p) = (origin(server_url), path_of(server_url));
    let mut auth_server = o.clone();
    for url in
        [format!("{o}/.well-known/oauth-protected-resource{p}"), format!("{o}/.well-known/oauth-protected-resource")]
    {
        if let Some(meta) = get_json(egress, &url, allowed).await {
            if let Some(first) = meta
                .get("authorization_servers")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
            {
                auth_server = first.trim_end_matches('/').to_string();
            }
            break;
        }
    }
    let (ao, ap) = (origin(&auth_server), path_of(&auth_server));
    for url in [
        format!("{ao}/.well-known/oauth-authorization-server{ap}"),
        format!("{ao}/.well-known/openid-configuration{ap}"),
        format!("{auth_server}/.well-known/openid-configuration"),
    ] {
        if let Some(meta) = get_json(egress, &url, allowed).await {
            let field = |k: &str| meta.get(k).and_then(Value::as_str).map(str::to_string);
            if let (Some(a), Some(t)) = (field("authorization_endpoint"), field("token_endpoint")) {
                return Ok(AuthMeta {
                    authorization_endpoint: a,
                    token_endpoint: t,
                    registration_endpoint: field("registration_endpoint"),
                });
            }
        }
    }
    Err(format!("{} does not say where to sign in (no OAuth metadata found)", stick_web::host_of(server_url)))
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form(pairs: &[(&str, &str)]) -> Vec<u8> {
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&").into_bytes()
}

/// Registers Stick with the authorization server and returns the link he
/// opens to sign in. The link carries no secret of his.
pub async fn begin(egress: &Egress, server: &str, server_url: &str, allowed: &[String]) -> Result<String, String> {
    let meta = discover(egress, server_url, allowed).await?;
    let mut allowed = allowed.to_vec();
    for u in [&meta.authorization_endpoint, &meta.token_endpoint] {
        let h = stick_web::host_of(u);
        if !allowed.is_empty() && !allowed.iter().any(|a| a.eq_ignore_ascii_case(&h)) {
            allowed.push(h);
        }
    }
    let Some(reg) = meta.registration_endpoint.clone() else {
        return Err(format!(
            "{} does not let a new app register itself, so it needs a client id from its owner",
            stick_web::host_of(server_url)
        ));
    };
    let body = json!({
        "client_name": "Stick",
        "redirect_uris": [REDIRECT_URI],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    })
    .to_string()
    .into_bytes();
    let mut o = opts(&allowed);
    o.headers.push(("Content-Type".to_string(), "application/json".to_string()));
    let resp = egress.guarded_post_json(&reg, body, &o).await.map_err(|e| e.text)?;
    let reg_reply: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    let client_id = reg_reply.get("client_id").and_then(Value::as_str).unwrap_or("").to_string();
    if !(200..300).contains(&resp.status) || client_id.is_empty() {
        return Err(format!("registering with {} failed (HTTP {})", stick_web::host_of(&reg), resp.status));
    }
    let verifier = random_urlsafe(32).map_err(|e| e.to_string())?;
    let state = random_urlsafe(16).map_err(|e| e.to_string())?;
    let challenge = base64url_encode_nopad(&sha256(verifier.as_bytes()));
    let sep = if meta.authorization_endpoint.contains('?') { '&' } else { '?' };
    let link = format!(
        "{}{sep}response_type=code&client_id={}&redirect_uri={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&resource={}",
        meta.authorization_endpoint,
        enc(&client_id),
        enc(REDIRECT_URI),
        enc(server_url)
    );
    pending().lock().unwrap_or_else(|e| e.into_inner()).insert(
        server.to_string(),
        Pending {
            verifier,
            state,
            client_id,
            token_endpoint: meta.token_endpoint,
            resource: server_url.to_string(),
            allowed,
        },
    );
    Ok(link)
}

fn query_value(pasted: &str, key: &str) -> Option<String> {
    let q = pasted.split_once('?').map_or(pasted, |(_, q)| q);
    q.split(['&', '#']).find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.trim() == key).then(|| dec(v.trim()))
    })
}

/// Saves a token reply in the secret store; the refresh token is kept when
/// the server sends no new one.
fn keep(
    server: &str,
    reply: &Value,
    client_id: &str,
    token_endpoint: &str,
    resource: &str,
    allowed: &[String],
    old_refresh: Option<&str>,
    now: f64,
) -> Result<String, String> {
    let access = reply.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
    if access.is_empty() {
        return Err("the server sent no access token".to_string());
    }
    let refresh = reply.get("refresh_token").and_then(Value::as_str).or(old_refresh).unwrap_or("");
    let expires = reply.get("expires_in").and_then(Value::as_f64).map(|s| now + s);
    let kept = json!({"access": access, "refresh": refresh, "expires_at": expires, "client_id": client_id, "token_endpoint": token_endpoint, "resource": resource});
    redact::register_secret(&access);
    if !refresh.is_empty() {
        redact::register_secret(refresh);
    }
    let mut hosts: Vec<String> = vec![stick_web::host_of(resource), stick_web::host_of(token_endpoint)];
    hosts.extend(allowed.iter().cloned());
    hosts.sort();
    hosts.dedup();
    secrets::save(&secret_name(server), &kept.to_string(), &hosts, None).map_err(|e| e.0)?;
    Ok(access)
}

async fn token_call(egress: &Egress, endpoint: &str, allowed: &[String], body: Vec<u8>) -> Result<Value, String> {
    let mut o = opts(allowed);
    o.headers.push(("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()));
    let resp = egress.guarded_post_json(endpoint, body, &o).await.map_err(|e| e.text)?;
    let reply: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    if !(200..300).contains(&resp.status) {
        let why = reply.get("error").and_then(Value::as_str).unwrap_or("refused");
        return Err(format!("the sign-in server said {why} (HTTP {})", resp.status));
    }
    Ok(reply)
}

/// Trades what he pasted (the whole address, or just the code) for a token.
pub async fn finish(egress: &Egress, server: &str, pasted: &str, now: f64) -> Result<(), String> {
    let p = pending()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(server)
        .cloned()
        .ok_or_else(|| format!("no sign-in to {server} is waiting; start one first"))?;
    let pasted = pasted.trim();
    let code = if pasted.contains("code=") { query_value(pasted, "code") } else { Some(pasted.to_string()) }
        .filter(|c| !c.is_empty())
        .ok_or("that has no code in it")?;
    redact::register_secret(&code);
    if let Some(state) = query_value(pasted, "state") {
        if state != p.state {
            return Err("that address is from another sign-in, not this one".to_string());
        }
    }
    let body = form(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", REDIRECT_URI),
        ("client_id", &p.client_id),
        ("code_verifier", &p.verifier),
        ("resource", &p.resource),
    ]);
    let reply = token_call(egress, &p.token_endpoint, &p.allowed, body).await?;
    keep(server, &reply, &p.client_id, &p.token_endpoint, &p.resource, &p.allowed, None, now)?;
    pending().lock().unwrap_or_else(|e| e.into_inner()).remove(server);
    Ok(())
}

/// The token to send to this server, refreshed when it is about to run out.
/// `None` when he has not signed in, or the refresh was refused.
pub async fn bearer(egress: &Egress, server: &str, allowed: &[String], now: f64) -> Option<String> {
    let raw = secrets::approved_value(&secret_name(server)).ok()?;
    let kept: Value = serde_json::from_str(&raw).ok()?;
    let s = |k: &str| kept.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let fresh = kept.get("expires_at").and_then(Value::as_f64).is_none_or(|t| t - 60.0 > now);
    if fresh {
        return Some(s("access")).filter(|a| !a.is_empty());
    }
    let refresh = s("refresh");
    if refresh.is_empty() {
        return None;
    }
    let body = form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", &refresh),
        ("client_id", &s("client_id")),
        ("resource", &s("resource")),
    ]);
    let reply = token_call(egress, &s("token_endpoint"), allowed, body).await.ok()?;
    keep(server, &reply, &s("client_id"), &s("token_endpoint"), &s("resource"), allowed, Some(&refresh), now).ok()
}

/// He signed out, or the server refused the token for good.
pub fn forget(server: &str) {
    let _ = secrets::delete(&secret_name(server));
}
