//! His Spotify account over the Spotify Web API, signed in with PKCE (RFC
//! 7636) the way the Google and hosted-app sign-ins are done here: he gets a
//! link in the chat, signs in in his own browser, and pastes back the address
//! the browser lands on. Nothing listens on the box for the redirect.
//!
//! Stick ships no Spotify app: he registers his own at Spotify's developer
//! dashboard and sets its client id (`STICK_SPOTIFY_CLIENT_ID`). PKCE needs
//! no client secret. The token is kept in a private file in Stick's folder,
//! like the Google and Microsoft ones, refreshed when it runs out, and never
//! shown to the model. Every request goes through the guarded web client.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stick_safety::crypto::{base64url_encode_nopad, random_urlsafe, sha256};
use stick_safety::redact;
use stick_web::egress::{Egress, GetOptions};

pub const ACCOUNTS_BASE: &str = "https://accounts.spotify.com";
pub const API_BASE: &str = "https://api.spotify.com/v1";
/// Where his browser is sent after he signs in. He adds this exact address
/// to his app's redirect URIs. Nothing answers there: he copies the address
/// of the page that fails to load back into the chat.
pub const REDIRECT_URI: &str = "http://127.0.0.1:8977/callback";
pub const CLIENT_ID_ENV: &str = "STICK_SPOTIFY_CLIENT_ID";
/// Playback (reading and changing it) and his playlists. Nothing else.
pub const SCOPES: &str = "user-read-playback-state user-modify-playback-state user-read-currently-playing playlist-read-private playlist-modify-private playlist-modify-public";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Kept {
    access: String,
    #[serde(default)]
    refresh: String,
    #[serde(default)]
    expires_at: f64,
}

#[derive(Debug, Clone)]
struct Pending {
    verifier: String,
    state: String,
}

/// His Spotify account: the app's client id, where to reach Spotify, and the
/// token file.
#[derive(Clone)]
pub struct Spotify {
    client_id: String,
    accounts: String,
    api: String,
    token_path: PathBuf,
    egress: Egress,
    pending: Arc<Mutex<Option<Pending>>>,
    kept: Arc<tokio::sync::Mutex<()>>,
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

/// A value as one part of a query string.
pub fn query_enc(s: &str) -> String {
    enc(s)
}

fn form(pairs: &[(&str, &str)]) -> Vec<u8> {
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&").into_bytes()
}

fn query_value(pasted: &str, key: &str) -> Option<String> {
    let q = pasted.split_once('?').map_or(pasted, |(_, q)| q);
    q.split(['&', '#']).find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.trim() == key).then(|| dec(v.trim()))
    })
}

impl Spotify {
    pub fn new(client_id: &str, data_dir: &Path, egress: Egress) -> Self {
        Self {
            client_id: client_id.trim().to_string(),
            accounts: ACCOUNTS_BASE.to_string(),
            api: API_BASE.to_string(),
            token_path: data_dir.join("spotify_token.json"),
            egress,
            pending: Arc::new(Mutex::new(None)),
            kept: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Other addresses for Spotify's two hosts (a stand-in in tests).
    pub fn with_bases(mut self, accounts: &str, api: &str) -> Self {
        self.accounts = accounts.trim_end_matches('/').to_string();
        self.api = api.trim_end_matches('/').to_string();
        self
    }

    pub fn has_client(&self) -> bool {
        !self.client_id.is_empty()
    }

    /// What to set, and where, when no client id is there.
    pub fn setup_hint() -> String {
        format!(
            "Spotify isn't set up: Stick ships no Spotify app. Register one at developer.spotify.com (Dashboard > Create app, Web API), add {REDIRECT_URI} as its redirect URI, and put its client id in {CLIENT_ID_ENV} in stick.env (or under env: in config.yaml), then restart Stick. No client secret is needed."
        )
    }

    pub fn is_connected(&self) -> bool {
        self.read_kept().is_some_and(|k| !k.access.is_empty() || !k.refresh.is_empty())
    }

    fn read_kept(&self) -> Option<Kept> {
        let raw = std::fs::read_to_string(&self.token_path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    fn write_kept(&self, k: &Kept) -> Result<(), String> {
        redact::register_secret(&k.access);
        if !k.refresh.is_empty() {
            redact::register_secret(&k.refresh);
        }
        let body = serde_json::to_vec(k).map_err(|e| e.to_string())?;
        stick_safety::privatefs::private_write(&self.token_path, &body)
            .map_err(|e| format!("could not keep the Spotify sign-in: {e}"))
    }

    /// A sign-in already made, for tests of what comes after it.
    #[doc(hidden)]
    pub fn set_token_for_test(&self, access: &str, refresh: &str, expires_at: f64) {
        let _ = self.write_kept(&Kept { access: access.to_string(), refresh: refresh.to_string(), expires_at });
    }

    /// He signed out.
    pub fn forget(&self) {
        let _ = std::fs::remove_file(&self.token_path);
    }

    fn allowed(&self) -> Vec<String> {
        let mut hosts = vec![stick_web::host_of(&self.accounts), stick_web::host_of(&self.api)];
        hosts.dedup();
        hosts
    }

    fn opts(&self, headers: Vec<(String, String)>) -> GetOptions {
        GetOptions {
            allowed: self.allowed(),
            timeout: Duration::from_secs(20),
            headers,
            max_hops: 0,
            max_bytes: Some(2 * 1024 * 1024),
        }
    }

    /// The link he opens to sign in. It carries no secret of his.
    pub fn begin(&self) -> Result<String, String> {
        if !self.has_client() {
            return Err(Self::setup_hint());
        }
        let verifier = random_urlsafe(48).map_err(|e| e.to_string())?;
        let state = random_urlsafe(16).map_err(|e| e.to_string())?;
        let challenge = base64url_encode_nopad(&sha256(verifier.as_bytes()));
        let link = format!(
            "{}/authorize?response_type=code&client_id={}&scope={}&redirect_uri={}&code_challenge_method=S256&code_challenge={challenge}&state={state}",
            self.accounts,
            enc(&self.client_id),
            enc(SCOPES),
            enc(REDIRECT_URI)
        );
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { verifier, state });
        Ok(link)
    }

    async fn token_call(&self, body: Vec<u8>) -> Result<Value, String> {
        let o = self.opts(vec![
            ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ]);
        let url = format!("{}/api/token", self.accounts);
        let resp = self.egress.guarded_post_json(&url, body, &o).await.map_err(|e| e.text)?;
        let reply: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        if !(200..300).contains(&resp.status) {
            let why = reply.get("error").and_then(Value::as_str).unwrap_or("refused");
            return Err(format!("Spotify's sign-in said {why} (HTTP {})", resp.status));
        }
        Ok(reply)
    }

    fn keep(&self, reply: &Value, old_refresh: Option<&str>, now: f64) -> Result<String, String> {
        let access = reply.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
        if access.is_empty() {
            return Err("Spotify sent no access token".to_string());
        }
        let refresh = reply.get("refresh_token").and_then(Value::as_str).or(old_refresh).unwrap_or("").to_string();
        let expires_at = now + reply.get("expires_in").and_then(Value::as_f64).unwrap_or(3600.0);
        self.write_kept(&Kept { access: access.clone(), refresh, expires_at })?;
        Ok(access)
    }

    /// Trades what he pasted (the whole address, or just the code) for a token.
    pub async fn finish(&self, pasted: &str, now: f64) -> Result<(), String> {
        let p = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or("no Spotify sign-in is waiting; start one first")?;
        let pasted = pasted.trim();
        if let Some(err) = query_value(pasted, "error") {
            return Err(format!("Spotify said {err}; nothing was connected"));
        }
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
            ("client_id", &self.client_id),
            ("code_verifier", &p.verifier),
        ]);
        let reply = self.token_call(body).await?;
        self.keep(&reply, None, now)?;
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    /// The token to send, refreshed when it is about to run out (or `force`).
    async fn bearer(&self, now: f64, force: bool) -> Result<String, String> {
        let _g = self.kept.lock().await;
        let k = self.read_kept().ok_or("Spotify isn't connected; say \"connect Spotify\" first")?;
        if !force && !k.access.is_empty() && k.expires_at - 60.0 > now {
            return Ok(k.access);
        }
        if k.refresh.is_empty() {
            return Err("the Spotify sign-in ran out; connect Spotify again".to_string());
        }
        let body =
            form(&[("grant_type", "refresh_token"), ("refresh_token", &k.refresh), ("client_id", &self.client_id)]);
        let reply = self.token_call(body).await.map_err(|e| format!("{e}; connect Spotify again"))?;
        self.keep(&reply, Some(&k.refresh), now)
    }

    /// One Web API call: `path` is what follows /v1 (with its query). A 401
    /// is answered with one refresh and one more try. Returns the status and
    /// the body as JSON (`Null` when empty).
    pub async fn api(&self, method: &str, path: &str, body: Option<&Value>, now: f64) -> Result<(u16, Value), String> {
        let url = format!("{}{}", self.api, path);
        let mut force = false;
        loop {
            let token = self.bearer(now, force).await?;
            let mut headers = vec![
                ("Authorization".to_string(), format!("Bearer {token}")),
                ("Accept".to_string(), "application/json".to_string()),
            ];
            if body.is_some() {
                headers.push(("Content-Type".to_string(), "application/json".to_string()));
            }
            let o = self.opts(headers);
            let bytes = body.map(|b| b.to_string().into_bytes());
            let resp = match method {
                "GET" => self.egress.guarded_get(&url, &o).await,
                "POST" => self.egress.guarded_post_json(&url, bytes.unwrap_or_default(), &o).await,
                m => self.egress.guarded_request(m, &url, Some(bytes.unwrap_or_default()), &o).await,
            }
            .map_err(|e| e.text)?;
            if resp.status == 401 && !force {
                force = true;
                continue;
            }
            let v = if resp.body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&resp.body)
                    .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&resp.body).into_owned()))
            };
            return Ok((resp.status, v));
        }
    }
}

/// Spotify's answer when playback needs Premium: a 403 whose reason is
/// PREMIUM_REQUIRED (older answers only say so in the message).
pub fn needs_premium(status: u16, body: &Value) -> bool {
    if status != 403 {
        return false;
    }
    let reason = body.pointer("/error/reason").and_then(Value::as_str).unwrap_or("");
    let msg = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    reason == "PREMIUM_REQUIRED" || msg.contains("premium")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::IpAddr;
    use stick_web::egress::StaticResolver;
    use stick_web::netpolicy::Policy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub(crate) fn local_egress() -> Egress {
        let resolver = StaticResolver::new([("127.0.0.1", vec!["127.0.0.1".parse::<IpAddr>().unwrap()])]);
        Egress::new(Policy::default(), Arc::new(resolver))
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A stand-in for Spotify's accounts host: hands out a first token, then
    /// a second one for a refresh.
    async fn accounts() -> (String, Log) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&log);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                let mut buf = vec![0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                seen.lock().unwrap().push(req.clone());
                let body = if req.contains("grant_type=refresh_token") {
                    r#"{"access_token":"made-up-access-2","expires_in":3600}"#
                } else {
                    r#"{"access_token":"made-up-access-1","refresh_token":"made-up-refresh-1","expires_in":3600}"#
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        (format!("http://127.0.0.1:{port}"), log)
    }

    #[tokio::test]
    async fn the_pkce_sign_in_and_the_refresh() {
        let dir = std::env::temp_dir().join(format!("stick-spotify-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (base, log) = accounts().await;
        let none = Spotify::new("", &dir, local_egress());
        assert!(none.begin().unwrap_err().contains(CLIENT_ID_ENV));

        let sp = Spotify::new("made-up-client", &dir, local_egress()).with_bases(&base, &base);
        assert!(!sp.is_connected());
        let link = sp.begin().unwrap();
        assert!(link.starts_with(&format!("{base}/authorize?")), "{link}");
        assert!(link.contains("client_id=made-up-client") && link.contains("code_challenge_method=S256"), "{link}");
        assert!(link.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8977%2Fcallback"), "{link}");
        let state = link.split("state=").nth(1).unwrap().split('&').next().unwrap().to_string();
        let challenge = link.split("code_challenge=").nth(1).unwrap().split('&').next().unwrap().to_string();
        // an address from another sign-in is refused
        let wrong = sp.finish("http://127.0.0.1:8977/callback?code=c1&state=other", 1000.0).await;
        assert!(wrong.unwrap_err().contains("another sign-in"));
        sp.finish(&format!("http://127.0.0.1:8977/callback?code=made-up-code&state={state}"), 1000.0).await.unwrap();
        assert!(sp.is_connected());
        let calls = log.lock().unwrap().clone();
        let trade = calls.iter().find(|c| c.contains("grant_type=authorization_code")).unwrap();
        let verifier = trade.split("code_verifier=").nth(1).unwrap().split(['&', ' ', '\r']).next().unwrap();
        assert_eq!(base64url_encode_nopad(&sha256(verifier.as_bytes())), challenge);
        assert!(trade.contains("client_id=made-up-client") && !trade.contains("client_secret"));
        // the token file is private to Stick
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("spotify_token.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        assert_eq!(sp.bearer(1000.0, false).await.unwrap(), "made-up-access-1");
        // an hour on, it is refreshed and the refresh token kept
        assert_eq!(sp.bearer(1000.0 + 3600.0, false).await.unwrap(), "made-up-access-2");
        let kept = std::fs::read_to_string(dir.join("spotify_token.json")).unwrap();
        assert!(kept.contains("made-up-refresh-1"), "{kept}");
        assert!(log.lock().unwrap().iter().any(|c| c.contains("refresh_token=made-up-refresh-1")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn premium_is_read_from_the_reason_or_the_message() {
        let by_reason = serde_json::json!({"error": {"status": 403, "message": "Player command failed", "reason": "PREMIUM_REQUIRED"}});
        assert!(needs_premium(403, &by_reason));
        assert!(needs_premium(403, &serde_json::json!({"error": {"message": "Premium required"}})));
        assert!(!needs_premium(404, &by_reason));
        assert!(!needs_premium(403, &serde_json::json!({"error": {"message": "Forbidden"}})));
    }
}
