//! Shared Google OAuth2 + HTTP client mirroring `backend/stick/gauth.py`.
//! Improvement over Python: reuses one pooled `reqwest::Client` (lower RAM/TLS
//! cost on a 1 core / 2 GB VPS), enforces `stick_web::netpolicy::Policy`, and
//! supports injectable API base URLs for offline loopback tests.

use regex::Regex;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use stick_web::netpolicy::Policy;
use tokio::sync::Mutex;

pub const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:8765/callback";

pub const READ_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/gmail.readonly",
    "https://www.googleapis.com/auth/calendar.readonly",
    "https://www.googleapis.com/auth/drive.readonly",
    "https://www.googleapis.com/auth/documents.readonly",
    "https://www.googleapis.com/auth/spreadsheets.readonly",
    CONTACTS_READ_SCOPE,
];

/// Reads his Google Contacts (names, addresses, numbers, birthdays).
pub const CONTACTS_READ_SCOPE: &str = "https://www.googleapis.com/auth/contacts.readonly";
/// The full contacts scope also covers reading them.
pub const CONTACTS_SCOPE: &str = "https://www.googleapis.com/auth/contacts";
/// His Google Tasks: listing, adding, completing and deleting.
pub const TASKS_SCOPE: &str = "https://www.googleapis.com/auth/tasks";
/// Sharing any of his Drive files (drive.file reaches only files Stick made).
pub const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";
/// Changing a Google Doc's text.
pub const DOCS_SCOPE: &str = "https://www.googleapis.com/auth/documents";

/// Marks, labels, archives and moves mail to the bin (never erases it).
pub const MODIFY_SCOPE: &str = "https://www.googleapis.com/auth/gmail.modify";
/// The full-mail scope also covers tidying.
pub const FULL_MAIL_SCOPE: &str = "https://mail.google.com/";

pub const WRITE_SCOPES: &[&str] = &[
    MODIFY_SCOPE,
    "https://www.googleapis.com/auth/gmail.send",
    "https://www.googleapis.com/auth/gmail.compose",
    "https://www.googleapis.com/auth/calendar.events",
    "https://www.googleapis.com/auth/drive.file",
    DOCS_SCOPE,
    "https://www.googleapis.com/auth/spreadsheets",
    DRIVE_SCOPE,
    TASKS_SCOPE,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRecord {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_at: f64,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GoogleConfig {
    pub client_id: String,
    pub client_secret: String,
    pub token_path: PathBuf,
    pub token_url: String,
    pub auth_url: String,
    pub redirect_uri: String,
    pub write_enabled: bool,
    pub policy: Policy,
}

impl GoogleConfig {
    pub fn from_env(data_dir: &Path, env: &HashMap<String, String>) -> Self {
        let get = |k: &str| env.get(k).cloned().or_else(|| std::env::var(k).ok()).unwrap_or_default();
        let write_flag = get("STICK_GOOGLE_WRITE").to_ascii_lowercase();
        let write_enabled = matches!(write_flag.as_str(), "1" | "true" | "yes" | "on");
        Self {
            client_id: get("GOOGLE_CLIENT_ID"),
            client_secret: get("GOOGLE_CLIENT_SECRET"),
            token_path: data_dir.join("google_token.json"),
            token_url: DEFAULT_TOKEN_URL.to_string(),
            auth_url: DEFAULT_AUTH_URL.to_string(),
            redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
            write_enabled,
            policy: Policy::default(),
        }
    }
}

/// Google's answer when the token lacks the scope a call needs.
pub fn scope_refused(status: u16, body: &Value) -> bool {
    let text = body.to_string();
    status == 403 && (text.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") || text.contains("insufficientPermissions"))
}

pub fn now_unix() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn find_code(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[?&]code=([^&\s]+)").unwrap());
    if let Some(c) = re.captures(text) {
        return Some(c[1].to_string());
    }
    let t = text.trim();
    if t.starts_with("4/") && !t.contains(' ') {
        return Some(t.to_string());
    }
    None
}

pub fn strip_code(text: &str) -> String {
    if let Some(code) = find_code(text) {
        text.replace(&code, "[oauth-code]")
    } else {
        text.to_string()
    }
}

pub fn split_code(raw: &str) -> (String, Option<String>) {
    let code = find_code(raw).unwrap_or_else(|| raw.trim().to_string());
    let state =
        stick_safety::re::new(r"[?&]state=([^&\s]+)").ok().and_then(|r| r.captures(raw)).map(|c| c[1].to_string());
    (code, state)
}

#[derive(Clone)]
pub struct GoogleAuth {
    cfg: GoogleConfig,
    client: reqwest::Client,
    token: Arc<Mutex<Option<TokenRecord>>>,
}

impl GoogleAuth {
    pub fn new(cfg: GoogleConfig) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let initial =
            fs::read_to_string(&cfg.token_path).ok().and_then(|s| serde_json::from_str::<TokenRecord>(&s).ok());
        if let Some(ref t) = initial {
            if !t.access_token.is_empty() {
                stick_safety::redact::register_secret(&t.access_token);
            }
            if !t.refresh_token.is_empty() {
                stick_safety::redact::register_secret(&t.refresh_token);
            }
        }
        Self { cfg, client, token: Arc::new(Mutex::new(initial)) }
    }

    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if self.cfg.client_id.trim().is_empty() {
            m.push("GOOGLE_CLIENT_ID");
        }
        if self.cfg.client_secret.trim().is_empty() {
            m.push("GOOGLE_CLIENT_SECRET");
        }
        m
    }

    pub fn setup_hint(&self) -> String {
        let miss = self.missing();
        if !miss.is_empty() {
            format!("Missing Google OAuth credentials: {}.", miss.join(", "))
        } else {
            "Google account is not connected yet. Complete the OAuth consent link first.".to_string()
        }
    }

    /// The consent page a new connection opens: every read and write scope
    /// Stick uses, tidying included, with offline access so it keeps working.
    pub fn consent_url(&self, state: &str) -> String {
        let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
        let scopes: Vec<&str> = READ_SCOPES.iter().chain(WRITE_SCOPES).copied().collect();
        format!(
            "{}?client_id={}&redirect_uri={}&response_type=code&access_type=offline&prompt=consent&scope={}&state={}",
            self.cfg.auth_url,
            enc(&self.cfg.client_id),
            enc(&self.cfg.redirect_uri),
            enc(&scopes.join(" ")),
            enc(state)
        )
    }

    /// The scopes the saved token carries, as Google reported them; empty
    /// when it never said.
    pub async fn granted_scopes(&self) -> Vec<String> {
        self.token.lock().await.as_ref().map(|t| t.scopes.clone()).unwrap_or_default()
    }

    /// Whether the token allows tidying mail: `Some(false)` when its scopes
    /// are known and lack it, `None` when they are not known.
    pub async fn may_tidy_mail(&self) -> Option<bool> {
        let scopes = self.granted_scopes().await;
        if scopes.is_empty() {
            return None;
        }
        Some(scopes.iter().any(|s| s == MODIFY_SCOPE || s == FULL_MAIL_SCOPE))
    }

    /// Whether the token carries one of `any_of`: `Some(false)` when its
    /// scopes are known and lack them all, `None` when they are not known.
    pub async fn has_any_scope(&self, any_of: &[&str]) -> Option<bool> {
        let scopes = self.granted_scopes().await;
        if scopes.is_empty() {
            return None;
        }
        Some(scopes.iter().any(|s| any_of.contains(&s.as_str())))
    }

    /// The plain "connect Google again" message for a permission the token
    /// lacks: what it is for, its short name, that nothing changed and that
    /// the rest keeps working, with the link to connect again when the
    /// client is set up.
    pub fn reconnect_message(&self, what: &str, scope_name: &str) -> String {
        let mut text = format!(
            "To {what} I need one more Google permission ({scope_name}). He needs to connect Google again and allow it; everything that works now keeps working meanwhile. Nothing was changed."
        );
        if self.missing().is_empty() {
            let state = stick_safety::crypto::random_hex(8).unwrap_or_default();
            text.push_str(&format!(
                "\nThe link to connect again (he opens it, allows access, then pastes the address the page lands on so google_connect finishes it): {}",
                self.consent_url(&state)
            ));
        }
        text
    }

    pub fn write_refusal(&self, action: &str) -> Option<String> {
        if self.cfg.write_enabled {
            None
        } else {
            Some(format!("Google write access is turned off, so I did not {action}."))
        }
    }

    fn save_token(&self, tok: &TokenRecord) {
        if !tok.access_token.is_empty() {
            stick_safety::redact::register_secret(&tok.access_token);
        }
        if !tok.refresh_token.is_empty() {
            stick_safety::redact::register_secret(&tok.refresh_token);
        }
        if let Some(parent) = self.cfg.token_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(tok) {
            let _ = stick_media::zip_pure::write_bytes_atomic(&self.cfg.token_path, json.as_bytes());
        }
    }

    pub async fn exchange_code(&self, raw_code: &str) -> Result<TokenRecord, String> {
        let (code, _) = split_code(raw_code);
        let form = format!(
            "code={}&client_id={}&client_secret={}&redirect_uri={}&grant_type=authorization_code",
            url::form_urlencoded::byte_serialize(code.as_bytes()).collect::<String>(),
            url::form_urlencoded::byte_serialize(self.cfg.client_id.as_bytes()).collect::<String>(),
            url::form_urlencoded::byte_serialize(self.cfg.client_secret.as_bytes()).collect::<String>(),
            url::form_urlencoded::byte_serialize(self.cfg.redirect_uri.as_bytes()).collect::<String>(),
        );
        let resp = self
            .client
            .post(&self.cfg.token_url)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await
            .map_err(|e| format!("token exchange failed: {e}"))?;
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.map_err(|e| format!("bad token response: {e}"))?;
        if !(200..300).contains(&status) {
            return Err(format!("token exchange rejected (HTTP {status})"));
        }
        let access_token = body.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
        if access_token.is_empty() {
            return Err("token response missing access_token".to_string());
        }
        let refresh_token = body.get("refresh_token").and_then(Value::as_str).unwrap_or("").to_string();
        let expires_in = body.get("expires_in").and_then(Value::as_f64).unwrap_or(3600.0);
        let rec = TokenRecord {
            access_token,
            refresh_token,
            expires_at: now_unix() + expires_in,
            scopes: body
                .get("scope")
                .and_then(Value::as_str)
                .map(|s| s.split_whitespace().map(ToString::to_string).collect())
                .unwrap_or_default(),
        };
        self.save_token(&rec);
        *self.token.lock().await = Some(rec.clone());
        Ok(rec)
    }

    pub async fn require(&self) -> Result<String, String> {
        let mut g = self.token.lock().await;
        let cur = g.clone().ok_or_else(|| self.setup_hint())?;
        if cur.expires_at > now_unix() + 60.0 || cur.refresh_token.is_empty() {
            return Ok(cur.access_token);
        }
        let refreshed = self.refresh_locked(&cur).await?;
        *g = Some(refreshed.clone());
        Ok(refreshed.access_token)
    }

    async fn refresh_locked(&self, cur: &TokenRecord) -> Result<TokenRecord, String> {
        let refresh_token = cur.refresh_token.as_str();
        let form = format!(
            "refresh_token={}&client_id={}&client_secret={}&grant_type=refresh_token",
            url::form_urlencoded::byte_serialize(refresh_token.as_bytes()).collect::<String>(),
            url::form_urlencoded::byte_serialize(self.cfg.client_id.as_bytes()).collect::<String>(),
            url::form_urlencoded::byte_serialize(self.cfg.client_secret.as_bytes()).collect::<String>(),
        );
        let resp = self
            .client
            .post(&self.cfg.token_url)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await
            .map_err(|e| format!("token refresh failed: {e}"))?;
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.map_err(|e| format!("bad refresh response: {e}"))?;
        if !(200..300).contains(&status) {
            return Err(format!("token refresh rejected (HTTP {status})"));
        }
        let access_token = body.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
        if access_token.is_empty() {
            return Err("refresh response missing access_token".to_string());
        }
        let expires_in = body.get("expires_in").and_then(Value::as_f64).unwrap_or(3600.0);
        let rec = TokenRecord {
            access_token,
            refresh_token: refresh_token.to_string(),
            expires_at: now_unix() + expires_in,
            // Google names the scopes on a refresh too; when it does not,
            // the grant is unchanged, so what was known is kept.
            scopes: body
                .get("scope")
                .and_then(Value::as_str)
                .map(|s| s.split_whitespace().map(ToString::to_string).collect::<Vec<_>>())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| cur.scopes.clone()),
        };
        self.save_token(&rec);
        Ok(rec)
    }

    pub fn set_token_for_test(&self, rec: TokenRecord) {
        if let Ok(mut g) = self.token.try_lock() {
            *g = Some(rec);
        }
    }

    fn parse_retry_after(headers: &HeaderMap) -> Duration {
        headers
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|s| Duration::from_secs(s.min(5)))
            .unwrap_or(Duration::from_millis(200))
    }

    /// Perform an authenticated JSON request with 1 refresh on 401 and bounded
    /// retry on 429/5xx respecting `Retry-After`.
    pub async fn call(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), String> {
        let (status, bytes) = self
            .fetch_bytes(method, url, body.map(|v| ("application/json", v.to_string().into_bytes())), timeout)
            .await?;
        let val = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        Ok((status, val))
    }

    pub async fn fetch_bytes(
        &self,
        method: &str,
        url: &str,
        payload: Option<(&str, Vec<u8>)>,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), String> {
        let blocked = self.cfg.policy.blocked(url);
        if !blocked.is_empty() {
            return Err(format!("blocked by domain policy: {blocked}"));
        }
        let mut refreshed_once = false;
        let mut retries = 0usize;
        loop {
            let tok = self.require().await?;
            let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| format!("bad http method: {e}"))?;
            let mut req = self.client.request(m, url).timeout(timeout);
            let auth_val =
                HeaderValue::from_str(&format!("Bearer {tok}")).map_err(|e| format!("bad token header: {e}"))?;
            req = req.header(AUTHORIZATION, auth_val);
            if let Some((ct, ref bytes)) = payload {
                req = req.header(CONTENT_TYPE, ct).body(bytes.clone());
            }
            let resp = req.send().await.map_err(|e| format!("google request failed: {e}"))?;
            let status = resp.status().as_u16();
            if status == 401 && !refreshed_once {
                refreshed_once = true;
                let mut g = self.token.lock().await;
                if let Some(cur) = g.clone() {
                    if !cur.refresh_token.is_empty() {
                        if let Ok(new_tok) = self.refresh_locked(&cur).await {
                            *g = Some(new_tok);
                            continue;
                        }
                    }
                }
            }
            if (status == 429 || (500..600).contains(&status)) && retries < 2 {
                retries += 1;
                let wait = Self::parse_retry_after(resp.headers());
                tokio::time::sleep(wait).await;
                continue;
            }
            let bytes = resp.bytes().await.map_err(|e| format!("google body read failed: {e}"))?.to_vec();
            return Ok((status, bytes));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A made-up token endpoint on loopback answering every request with `body`.
    async fn token_server(body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://127.0.0.1:{port}/token")
    }

    fn auth_with(token_url: String, scopes: &[&str]) -> GoogleAuth {
        let dir = std::env::temp_dir().join(format!("stick-gauth-{}-{}", std::process::id(), scopes.len()));
        let auth = GoogleAuth::new(GoogleConfig {
            client_id: "cid-made-up".into(),
            client_secret: "csec-made-up".into(),
            token_path: dir.join("google_token.json"),
            token_url,
            auth_url: "https://accounts.example.com/auth".into(),
            redirect_uri: DEFAULT_REDIRECT_URI.into(),
            write_enabled: true,
            policy: Policy::default(),
        });
        auth.set_token_for_test(TokenRecord {
            access_token: "old-made-up".into(),
            refresh_token: "ref-made-up".into(),
            expires_at: 0.0,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        });
        auth
    }

    #[test]
    fn a_new_connection_asks_for_tidying_too() {
        let auth = auth_with("http://127.0.0.1:1/token".into(), &[]);
        let url = auth.consent_url("st1");
        assert!(url.starts_with("https://accounts.example.com/auth?client_id=cid-made-up&"), "{url}");
        assert!(url.contains("access_type=offline") && url.contains("state=st1"), "{url}");
        assert!(url.contains("gmail.modify"), "{url}");
        assert!(url.contains("gmail.readonly") && url.contains("gmail.send"), "{url}");
    }

    #[tokio::test]
    async fn a_refresh_keeps_what_is_known_of_the_grant() {
        let read = "https://www.googleapis.com/auth/gmail.readonly";
        // Google left the scope out: the grant is unchanged, so it is kept.
        let auth = auth_with(token_server(r#"{"access_token":"new-made-up","expires_in":3600}"#).await, &[read]);
        assert_eq!(auth.require().await.unwrap(), "new-made-up");
        assert_eq!(auth.granted_scopes().await, [read]);
        assert_eq!(auth.may_tidy_mail().await, Some(false));
        // Google named them: they replace what was known.
        let auth = auth_with(
            token_server(r#"{"access_token":"n2","expires_in":3600,"scope":"https://www.googleapis.com/auth/gmail.modify openid"}"#)
                .await,
            &[read, "x", "y"],
        );
        auth.require().await.unwrap();
        assert_eq!(auth.granted_scopes().await, [MODIFY_SCOPE, "openid"]);
        assert_eq!(auth.may_tidy_mail().await, Some(true));
        // Never told: not known either way.
        assert_eq!(auth_with("http://127.0.0.1:1/token".into(), &[]).may_tidy_mail().await, None);
    }
}
