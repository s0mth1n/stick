//! His Microsoft account (Outlook.com or Microsoft 365) over Microsoft Graph.
//!
//! Connecting is OAuth's device code flow: Stick asks the sign-in service for
//! a short code, he types it at Microsoft's own page on any device, and Stick
//! polls for the token. No password ever passes through here. The app is his
//! own registration (`STICK_MS_CLIENT_ID`); Stick ships none.
//!
//! The token is kept like Google's: a JSON file in the data folder (0600),
//! its values registered with the redactor, refreshed before it runs out and
//! once more on a 401. Every request goes through the guarded web client,
//! declared for the one host it is meant for, with redirects refused so the
//! token is never carried to another address. Both base addresses can be
//! pointed at a stand-in on loopback for tests.

use crate::caldav::{check_url, host_of};
use crate::google::auth::{now_unix, TokenRecord};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use stick_web::egress::{Egress, GetOptions};
use tokio::sync::Mutex;

pub const DEFAULT_LOGIN_BASE: &str = "https://login.microsoftonline.com";
pub const DEFAULT_GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
pub const DEFAULT_TENANT: &str = "common";
/// What Stick asks for: mail it can read, tidy and send, his calendar, and
/// his contacts to read. `offline_access` keeps it working after an hour.
pub const SCOPES: &str = "offline_access Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.Read";
pub const CLIENT_ID_KEY: &str = "STICK_MS_CLIENT_ID";
pub const TENANT_KEY: &str = "STICK_MS_TENANT";
const MAX_BODY: usize = 8 << 20;

#[derive(Debug, Clone)]
pub struct MsConfig {
    pub client_id: String,
    pub tenant: String,
    pub token_path: PathBuf,
    pub login_base: String,
    pub graph_base: String,
}

impl MsConfig {
    /// `STICK_MS_CLIENT_ID` and `STICK_MS_TENANT` (default `common`; he may
    /// set `consumers` for a personal account only, or his work tenant).
    pub fn from_env(data_dir: &Path, env: &HashMap<String, String>) -> Self {
        let get = |k: &str| env.get(k).map(|s| s.trim().to_string()).unwrap_or_default();
        let tenant = get(TENANT_KEY);
        Self {
            client_id: get(CLIENT_ID_KEY),
            tenant: if tenant.is_empty() { DEFAULT_TENANT.to_string() } else { tenant },
            token_path: data_dir.join("microsoft_token.json"),
            login_base: DEFAULT_LOGIN_BASE.to_string(),
            graph_base: DEFAULT_GRAPH_BASE.to_string(),
        }
    }
}

/// A code he is to type at Microsoft's page, while Stick waits for it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceGrant {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at: f64,
    pub interval: u64,
    device_code: String,
    /// Each new code replaces the last; a poller of an older one stops.
    pub generation: u64,
}

/// What one look at the token endpoint found.
#[derive(Debug, Clone, PartialEq)]
pub enum Poll {
    /// He has not typed the code yet.
    Waiting,
    Connected,
    /// It is over: declined, expired or refused, in plain words.
    Over(String),
    /// No code was asked for (or it already finished).
    NoCode,
}

#[derive(Clone)]
pub struct MsAccount {
    cfg: Arc<MsConfig>,
    egress: Egress,
    token: Arc<Mutex<Option<TokenRecord>>>,
    pending: Arc<Mutex<Option<DeviceGrant>>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn register(tok: &TokenRecord) {
    for v in [&tok.access_token, &tok.refresh_token] {
        if !v.is_empty() {
            stick_safety::redact::register_secret(v);
        }
    }
}

impl MsAccount {
    pub fn new(cfg: MsConfig, egress: Egress) -> Self {
        let initial =
            fs::read_to_string(&cfg.token_path).ok().and_then(|s| serde_json::from_str::<TokenRecord>(&s).ok());
        if let Some(t) = &initial {
            register(t);
        }
        Self {
            cfg: Arc::new(cfg),
            egress,
            token: Arc::new(Mutex::new(initial)),
            pending: Arc::new(Mutex::new(None)),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    pub fn config(&self) -> &MsConfig {
        &self.cfg
    }

    pub fn has_client(&self) -> bool {
        !self.cfg.client_id.trim().is_empty()
    }

    /// A token is saved (it may still need a refresh).
    pub fn is_connected(&self) -> bool {
        self.token
            .try_lock()
            .map(|g| g.as_ref().is_some_and(|t| !t.access_token.is_empty() || !t.refresh_token.is_empty()))
            .unwrap_or(false)
    }

    /// What he has to do before anything here works, in plain words.
    pub fn setup_hint(&self) -> String {
        if !self.has_client() {
            format!(
                "Outlook is not set up: Stick needs the id of his own Microsoft app. He registers one at entra.microsoft.com (App registrations, New registration, any name; supported accounts: personal and work, or personal only), turns on \"Allow public client flows\" under Authentication, adds the delegated Microsoft Graph permissions offline_access, Mail.ReadWrite, Mail.Send, Calendars.ReadWrite and Contacts.Read, then puts the Application (client) ID in {CLIENT_ID_KEY} (in stick.env or under env: in config.yaml) and restarts Stick. No password or secret is needed."
            )
        } else {
            "Outlook is not connected yet: call outlook_connect to get the code for him to type.".to_string()
        }
    }

    fn login_url(&self, what: &str) -> String {
        format!("{}/{}/oauth2/v2.0/{what}", self.cfg.login_base.trim_end_matches('/'), enc(&self.cfg.tenant))
    }

    fn opts(url: &str, headers: Vec<(String, String)>) -> GetOptions {
        GetOptions {
            allowed: vec![host_of(url)],
            timeout: Duration::from_secs(15),
            headers,
            // A redirect would carry the token to an address nobody named.
            max_hops: 0,
            max_bytes: Some(MAX_BODY),
        }
    }

    async fn post_form(&self, url: &str, form: String) -> Result<(u16, Value), String> {
        check_url(url)?;
        let opts = Self::opts(url, vec![("Content-Type".into(), "application/x-www-form-urlencoded".into())]);
        let r = self.egress.guarded_request("POST", url, Some(form.into_bytes()), &opts).await.map_err(|e| e.text)?;
        let body = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        Ok((r.status, body))
    }

    fn save(&self, tok: &TokenRecord) {
        register(tok);
        if let Ok(json) = serde_json::to_string_pretty(tok) {
            if stick_media::zip_pure::write_bytes_atomic(&self.cfg.token_path, json.as_bytes()).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&self.cfg.token_path, fs::Permissions::from_mode(0o600));
                }
            }
        }
    }

    fn record_from(body: &Value, keep_refresh: &str) -> Option<TokenRecord> {
        let access_token = body.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
        if access_token.is_empty() {
            return None;
        }
        let refresh = body.get("refresh_token").and_then(Value::as_str).unwrap_or("");
        Some(TokenRecord {
            access_token,
            // Microsoft hands a new refresh token with each refresh; when it
            // does not, the old one still works.
            refresh_token: if refresh.is_empty() { keep_refresh.to_string() } else { refresh.to_string() },
            expires_at: now_unix() + body.get("expires_in").and_then(Value::as_f64).unwrap_or(3600.0),
            scopes: body
                .get("scope")
                .and_then(Value::as_str)
                .map(|s| s.split_whitespace().map(ToString::to_string).collect())
                .unwrap_or_default(),
        })
    }

    /// Ask for a new code for him to type. Any earlier code is dropped.
    pub async fn start_device(&self) -> Result<DeviceGrant, String> {
        if !self.has_client() {
            return Err(self.setup_hint());
        }
        let form = format!("client_id={}&scope={}", enc(&self.cfg.client_id), enc(SCOPES));
        let (status, body) = self.post_form(&self.login_url("devicecode"), form).await?;
        if !(200..300).contains(&status) {
            let why = body.get("error_description").and_then(Value::as_str).unwrap_or("");
            let why = why.lines().next().unwrap_or("");
            return Err(format!("Microsoft would not give a sign-in code (HTTP {status}). {why}").trim().to_string());
        }
        let s = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let (device_code, user_code, verification_uri) = (s("device_code"), s("user_code"), s("verification_uri"));
        if device_code.is_empty() || user_code.is_empty() || verification_uri.is_empty() {
            return Err("Microsoft's answer had no sign-in code in it.".to_string());
        }
        let generation = self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let grant = DeviceGrant {
            user_code,
            verification_uri,
            expires_at: now_unix() + body.get("expires_in").and_then(Value::as_f64).unwrap_or(900.0),
            interval: body.get("interval").and_then(Value::as_u64).unwrap_or(5).clamp(1, 30),
            device_code,
            generation,
        };
        *self.pending.lock().await = Some(grant.clone());
        Ok(grant)
    }

    pub async fn pending(&self) -> Option<DeviceGrant> {
        self.pending.lock().await.clone()
    }

    /// One look at the token endpoint for the code he was given.
    pub async fn poll_once(&self) -> Poll {
        let Some(grant) = self.pending.lock().await.clone() else {
            return Poll::NoCode;
        };
        if now_unix() > grant.expires_at {
            self.finish(grant.generation).await;
            return Poll::Over("the code ran out before it was typed; ask for a new one".to_string());
        }
        let form = format!(
            "grant_type={}&client_id={}&device_code={}",
            enc("urn:ietf:params:oauth:grant-type:device_code"),
            enc(&self.cfg.client_id),
            enc(&grant.device_code)
        );
        let (status, body) = match self.post_form(&self.login_url("token"), form).await {
            Ok(x) => x,
            // A network hiccup: keep waiting, the code is still good.
            Err(_) => return Poll::Waiting,
        };
        if (200..300).contains(&status) {
            let Some(rec) = Self::record_from(&body, "") else {
                return Poll::Over("Microsoft's answer had no token in it".to_string());
            };
            self.save(&rec);
            *self.token.lock().await = Some(rec);
            self.finish(grant.generation).await;
            return Poll::Connected;
        }
        match body.get("error").and_then(Value::as_str).unwrap_or("") {
            "authorization_pending" => Poll::Waiting,
            "slow_down" => {
                if let Some(g) = self.pending.lock().await.as_mut() {
                    g.interval = (g.interval + 5).min(30);
                }
                Poll::Waiting
            }
            "authorization_declined" => {
                self.finish(grant.generation).await;
                Poll::Over("he declined it on Microsoft's page".to_string())
            }
            "expired_token" => {
                self.finish(grant.generation).await;
                Poll::Over("the code ran out before it was typed; ask for a new one".to_string())
            }
            other => {
                self.finish(grant.generation).await;
                Poll::Over(format!("Microsoft refused the sign-in (HTTP {status} {other})"))
            }
        }
    }

    async fn finish(&self, generation: u64) {
        let mut g = self.pending.lock().await;
        if g.as_ref().is_some_and(|p| p.generation == generation) {
            *g = None;
        }
    }

    /// Keep polling in the background at the pace Microsoft asked for, until
    /// the code is typed, refused, runs out or is replaced by a newer one.
    /// `on_connected` runs once, after the token is saved.
    pub fn spawn_poller(&self, generation: u64, on_connected: Arc<dyn Fn() + Send + Sync>) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let wait = match me.pending.lock().await.as_ref() {
                    Some(g) if g.generation == generation => g.interval,
                    _ => return,
                };
                tokio::time::sleep(Duration::from_secs(wait)).await;
                if me.pending.lock().await.as_ref().map(|g| g.generation) != Some(generation) {
                    // Finished by a check in the meantime, or replaced.
                    return;
                }
                match me.poll_once().await {
                    Poll::Waiting => continue,
                    Poll::Connected => {
                        on_connected();
                        return;
                    }
                    Poll::Over(_) | Poll::NoCode => return,
                }
            }
        });
    }

    /// A token good for the next minute, refreshed when it is not.
    pub async fn require(&self) -> Result<String, String> {
        let mut g = self.token.lock().await;
        let cur = g.clone().ok_or_else(|| self.setup_hint())?;
        if cur.expires_at > now_unix() + 60.0 || cur.refresh_token.is_empty() {
            return Ok(cur.access_token);
        }
        let rec = self.refresh(&cur).await?;
        *g = Some(rec.clone());
        Ok(rec.access_token)
    }

    async fn refresh(&self, cur: &TokenRecord) -> Result<TokenRecord, String> {
        if !self.has_client() {
            return Err(self.setup_hint());
        }
        let form = format!(
            "grant_type=refresh_token&client_id={}&refresh_token={}&scope={}",
            enc(&self.cfg.client_id),
            enc(&cur.refresh_token),
            enc(SCOPES)
        );
        let (status, body) = self.post_form(&self.login_url("token"), form).await?;
        if !(200..300).contains(&status) {
            return Err(format!(
                "Microsoft refused to renew the sign-in (HTTP {status}); he may need to connect Outlook again with outlook_connect"
            ));
        }
        let mut rec = Self::record_from(&body, &cur.refresh_token)
            .ok_or_else(|| "Microsoft's renewal had no token in it".to_string())?;
        if rec.scopes.is_empty() {
            rec.scopes = cur.scopes.clone();
        }
        self.save(&rec);
        Ok(rec)
    }

    /// The full address for a Graph path (`/me/messages`), or the address
    /// itself when it is one of Graph's own next-page links.
    pub fn graph_url(&self, path: &str) -> String {
        if path.starts_with(&self.cfg.graph_base) {
            return path.to_string();
        }
        format!("{}{}", self.cfg.graph_base.trim_end_matches('/'), path)
    }

    /// One Graph call: bearer token, one refresh on a 401, two short retries
    /// on 429 or a 5xx. Returns the status, the answer as JSON (Null when
    /// empty) and the response headers.
    pub async fn graph(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        extra: &[(&str, &str)],
    ) -> Result<(u16, Value, reqwest::header::HeaderMap), String> {
        let url = self.graph_url(path);
        check_url(&url)?;
        let mut refreshed = false;
        let mut retries = 0;
        loop {
            let tok = self.require().await?;
            let mut headers: Vec<(String, String)> = vec![("Authorization".into(), format!("Bearer {tok}"))];
            if body.is_some() {
                headers.push(("Content-Type".into(), "application/json".into()));
            }
            for (k, v) in extra {
                headers.push((k.to_string(), v.to_string()));
            }
            let opts = Self::opts(&url, headers);
            let payload = body.map(|b| b.to_string().into_bytes());
            let r = self.egress.guarded_request(method, &url, payload, &opts).await.map_err(|e| e.text)?;
            if r.status == 401 && !refreshed {
                refreshed = true;
                let mut g = self.token.lock().await;
                if let Some(cur) = g.clone().filter(|c| !c.refresh_token.is_empty()) {
                    if let Ok(rec) = self.refresh(&cur).await {
                        *g = Some(rec);
                        continue;
                    }
                }
            }
            if (r.status == 429 || (500..600).contains(&r.status)) && retries < 2 {
                retries += 1;
                let wait = r
                    .headers
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .map(|s| Duration::from_secs(s.min(5)))
                    .unwrap_or(Duration::from_millis(200));
                tokio::time::sleep(wait).await;
                continue;
            }
            let val = if r.body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&r.body).unwrap_or_else(|_| Value::String(r.text()))
            };
            return Ok((r.status, val, r.headers));
        }
    }

    pub fn set_token_for_test(&self, rec: TokenRecord) {
        if let Ok(mut g) = self.token.try_lock() {
            *g = Some(rec);
        }
    }
}

/// Graph's plain reason for a failed call, for the line he reads.
pub fn refused(status: u16, body: &Value, what: &str) -> String {
    let code = body.pointer("/error/code").and_then(Value::as_str).unwrap_or("");
    match status {
        401 | 403 => {
            format!("Microsoft refused it ({status} {code}), so nothing was {what}; Outlook may need connecting again")
        }
        404 => format!("Outlook has no such item (404), so nothing was {what}"),
        412 => format!("it changed in Outlook since it was read (412), so nothing was {what}; read it again"),
        413 => format!("that is too big for Outlook to take in one go (413), so nothing was {what}"),
        _ => format!("Outlook answered {status} {code}, so nothing was {what}"),
    }
}

/// `"Ana Ruiz <ana@example.com>"` from a Graph `recipient`.
pub fn recipient_text(r: &Value) -> String {
    let name = r.pointer("/emailAddress/name").and_then(Value::as_str).unwrap_or("").trim();
    let addr = r.pointer("/emailAddress/address").and_then(Value::as_str).unwrap_or("").trim();
    match (name.is_empty() || name.eq_ignore_ascii_case(addr), addr.is_empty()) {
        (_, true) => name.to_string(),
        (true, false) => addr.to_string(),
        (false, false) => format!("{name} <{addr}>"),
    }
}

/// Graph's recipient list for bare addresses.
pub fn recipients(addrs: &[String]) -> Value {
    Value::Array(addrs.iter().map(|a| serde_json::json!({"emailAddress": {"address": a}})).collect())
}

/// A Graph time with no zone (`2027-01-08T03:30:00.0000000`, given in UTC)
/// as a unix time.
pub fn graph_utc_to_unix(raw: &str) -> Option<f64> {
    let head: String = raw.trim().chars().take(19).collect();
    if head.len() != 19 {
        return None;
    }
    let (date, time) = head.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, dd) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&dd) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let days = stick_core::dates::days_from_civil(y, m as u32, dd as u32);
    Some((days * 86_400 + hh * 3600 + mm * 60 + ss) as f64)
}

/// A unix time as Graph's zone-less UTC form.
pub fn unix_to_graph_utc(t: f64) -> String {
    let secs = t.floor() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = stick_core::dates::civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", rem / 3600, (rem % 3600) / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_times_read_as_utc_and_write_back_the_same() {
        let t = graph_utc_to_unix("2027-01-08T03:30:00.0000000").unwrap();
        assert_eq!(unix_to_graph_utc(t), "2027-01-08T03:30:00");
        assert!(graph_utc_to_unix("2027-13-08T03:30:00").is_none());
        assert!(graph_utc_to_unix("soon").is_none());
    }

    #[test]
    fn the_client_id_and_tenant_come_from_settings_and_the_hint_says_where() {
        let dir = std::env::temp_dir().join("stick-ms-cfg");
        let mut env = HashMap::new();
        let cfg = MsConfig::from_env(&dir, &env);
        assert_eq!(cfg.tenant, "common");
        assert!(cfg.client_id.is_empty());
        let acct = MsAccount::new(cfg, Egress::system(stick_web::netpolicy::Policy::default()));
        let hint = acct.setup_hint();
        assert!(hint.contains(CLIENT_ID_KEY) && hint.contains("Allow public client flows"), "{hint}");
        env.insert(CLIENT_ID_KEY.to_string(), " 11111111-2222-3333-4444-555555555555 ".to_string());
        env.insert(TENANT_KEY.to_string(), "consumers".to_string());
        let cfg = MsConfig::from_env(&dir, &env);
        assert_eq!(cfg.client_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(cfg.tenant, "consumers");
    }
}
