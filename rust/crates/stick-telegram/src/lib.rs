//! Telegram Bot API client: long polling in, whole messages out, strict
//! allowlist filtering, offset committed only after handling, durable delivery
//! obligation rows, and `may_have_landed` vs `never_left` error classification.

#![deny(unsafe_code)]

pub mod msgshape;
pub mod pairing;

use async_trait::async_trait;
use msgshape::{escape_html, outgoing_text, split_utf16, TG_SAFE_CHUNK_UTF16};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stick_core::clock::{Clock, SystemClock};
use stick_core::env::EnvSource;
use stick_core::redact::redact_literals;
use stick_core::types::{Attachment, AttachmentKind};
use stick_core::{Channel, ChannelError, Config, InboundEvent, InboundKind, OutboundMessage, SendReceipt, Store};

pub const DEFAULT_TG_API: &str = "https://api.telegram.org";
pub const POLL_CONFLICT_GRACE: u32 = 4;

#[derive(Debug, Default)]
struct TgState {
    offset: i64,
    chat_id: Option<i64>,
    chats: BTreeMap<i64, i64>,
    bot_username: String,
    conflicts: u32,
    fails: u32,
}

pub struct TelegramClient {
    api_base: String,
    token: String,
    allowed: Vec<i64>,
    unknown_senders: String,
    poll_timeout_s: u64,
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    client: reqwest::Client,
    state: Mutex<TgState>,
}

impl TelegramClient {
    async fn upload(&self, method: &str, form: reqwest::multipart::Form) -> Result<SendReceipt, ChannelError> {
        let failed = |e: reqwest::Error| ChannelError::Transport {
            never_left: e.is_connect(),
            message: redact_literals(&e.without_url().to_string()),
        };
        let resp = self
            .client
            .post(self.url(method))
            .timeout(std::time::Duration::from_secs(180))
            .multipart(form)
            .send()
            .await
            .map_err(failed)?;
        let status = resp.status().as_u16();
        let data: Value = resp.json().await.map_err(failed)?;
        if !data.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            let why = data.get("description").and_then(Value::as_str).unwrap_or("refused");
            return Err(ChannelError::Api { code: Some(status), message: redact_literals(why) });
        }
        // An album answers with a list of messages.
        Ok(SendReceipt {
            message_id: data
                .pointer("/result/message_id")
                .or_else(|| data.pointer("/result/0/message_id"))
                .and_then(Value::as_i64),
            ambiguous: false,
            chunks_sent: 1,
            queued_tail: false,
        })
    }

    pub fn new(
        api_base: impl Into<String>,
        token: impl Into<String>,
        allowed_users: Vec<i64>,
        unknown_senders: impl Into<String>,
        poll_timeout_s: u64,
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ChannelError> {
        let http_timeout = Duration::from_secs(poll_timeout_s.saturating_add(15).max(30));
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(http_timeout)
            .build()
            .map_err(|e| ChannelError::Other(e.to_string()))?;

        let offset = store.kv_get("tg_offset").ok().flatten().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
        let mut chat_id = store.kv_get("tg_chat_id").ok().flatten().and_then(|s| s.trim().parse::<i64>().ok());
        let chats: BTreeMap<i64, i64> = store
            .kv_get("tg_chat_ids")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, i64>>(&raw).ok())
            .map(|m| m.into_iter().filter_map(|(k, v)| k.parse::<i64>().ok().map(|id| (id, v))).collect())
            .unwrap_or_default();
        if chat_id.is_none() && allowed_users.len() == 1 {
            chat_id = Some(allowed_users[0]);
        }

        let api_base = api_base.into().trim_end_matches('/').to_string();
        Ok(Self {
            api_base,
            token: token.into(),
            allowed: allowed_users,
            unknown_senders: unknown_senders.into(),
            poll_timeout_s,
            store,
            clock,
            client,
            state: Mutex::new(TgState { offset, chat_id, chats, ..Default::default() }),
        })
    }

    /// Build from `Config` + environment, honouring `STICK_TG_API`.
    pub fn from_config(
        cfg: &Config,
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        env: &dyn EnvSource,
    ) -> Result<Self, ChannelError> {
        let api_base =
            env.get("STICK_TG_API").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| DEFAULT_TG_API.to_string());
        let token = cfg.telegram_token(env);
        if token.trim().is_empty() {
            return Err(ChannelError::Unauthorized { status: 401 });
        }
        Self::new(api_base, token, cfg.allowed_users.clone(), cfg.telegram_unknown_senders.clone(), 30, store, clock)
    }

    pub fn from_config_system(cfg: &Config, store: Arc<dyn Store>, env: &dyn EnvSource) -> Result<Self, ChannelError> {
        Self::from_config(cfg, store, Arc::new(SystemClock), env)
    }

    pub fn current_offset(&self) -> i64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).offset
    }

    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.token)
    }

    async fn post(&self, method: &str, payload: &Value) -> Result<Value, ChannelError> {
        let resp = self.client.post(self.url(method)).json(payload).send().await.map_err(|e| {
            ChannelError::Transport { message: redact_literals(&e.to_string()), never_left: e.is_connect() }
        })?;

        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| ChannelError::Transport { message: redact_literals(&e.to_string()), never_left: false })?;
        let data: Value = serde_json::from_str(&text).map_err(|_| ChannelError::Api {
            code: Some(status),
            message: format!("telegram {method} failed: HTTP {status}, answer was not JSON"),
        })?;
        if !data.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            let code = data.get("error_code").and_then(Value::as_u64).map(|c| c as u16).or(Some(status));
            let desc = data.get("description").and_then(Value::as_str).unwrap_or(&text);
            return Err(ChannelError::Api {
                code,
                message: redact_literals(&desc.chars().take(200).collect::<String>()),
            });
        }
        Ok(data.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn get_updates(&self, allowed_updates: Value) -> Result<Value, ChannelError> {
        let payload = json!({
            "offset": self.current_offset(),
            "timeout": self.poll_timeout_s,
            "allowed_updates": allowed_updates
        });
        match self.post("getUpdates", &payload).await {
            Ok(v) => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.fails = 0;
                st.conflicts = 0;
                Ok(v)
            }
            Err(err) => {
                let code = match &err {
                    ChannelError::Api { code, .. } => *code,
                    _ => None,
                };
                if matches!(code, Some(401) | Some(404)) {
                    return Err(ChannelError::Unauthorized { status: code.unwrap_or(401) });
                }
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.fails += 1;
                if code == Some(409) {
                    st.conflicts += 1;
                    if st.conflicts > POLL_CONFLICT_GRACE {
                        return Err(ChannelError::Conflict);
                    }
                } else {
                    st.conflicts = 0;
                }
                Err(err)
            }
        }
    }

    fn remember_chat(&self, user_id: i64, chat_id: i64, is_owner: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.chats.insert(user_id, chat_id);
        let serialized: BTreeMap<String, i64> = st.chats.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        if let Ok(json) = serde_json::to_string(&serialized) {
            let _ = self.store.kv_set("tg_chat_ids", &json);
        }
        if is_owner {
            st.chat_id = Some(chat_id);
            let _ = self.store.kv_set("tg_chat_id", &chat_id.to_string());
        }
    }

    fn is_allowed(&self, user_id: i64) -> bool {
        self.allowed.contains(&user_id)
    }

    /// Someone not allowed wrote in private. Nothing they said is read or
    /// kept: only their id, the first name Telegram shows and when, so that
    /// when he says "my sister Meera just messaged you" a message to her can
    /// be offered on a card he taps (a sandbox run had no way to reach her).
    fn note_knock(&self, user_id: i64, first_name: &str) {
        let now = self.clock.now_unix();
        let mut list: Vec<Value> = self
            .store
            .kv_get("tg_knocks")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        list.retain(|k| {
            k.get("id").and_then(Value::as_i64) != Some(user_id)
                && k.get("ts").and_then(Value::as_f64).is_some_and(|t| now - t < 7.0 * 86_400.0)
        });
        let name: String = first_name.chars().filter(|c| !c.is_control()).take(40).collect();
        list.push(json!({"id": user_id, "name": name, "ts": now}));
        let keep = list.len().saturating_sub(20);
        let list: Vec<Value> = list.into_iter().skip(keep).collect();
        if let Ok(js) = serde_json::to_string(&list) {
            let _ = self.store.kv_set("tg_knocks", &js);
        }
    }

    fn note_stranger(&self, user_id: i64) {
        // Log only id and timestamp, never message text.
        let mut fields = serde_json::Map::new();
        fields.insert("from_id".to_string(), json!(user_id));
        stick_core::log::log_line(self.store.data_dir(), "telegram_stranger_ignored", self.clock.now_unix(), fields);
    }

    async fn send_chunk(&self, payload: &Value) -> Result<Option<i64>, ChannelError> {
        let res = self.post("sendMessage", payload).await?;
        Ok(res.get("message_id").and_then(Value::as_i64))
    }
}

#[async_trait]
impl Channel for TelegramClient {
    async fn setup(&self) -> Result<(), ChannelError> {
        let me = self.post("getMe", &json!({})).await?;
        if let Some(username) = me.get("username").and_then(Value::as_str) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).bot_username = username.to_string();
        }
        // VISION rule 1: Telegram keeps exactly two commands (/start and /help).
        let _ = self
            .post(
                "setMyCommands",
                &json!({
                    "commands": [
                        {"command": "start", "description": "Start here"},
                        {"command": "help", "description": "What I can do, in plain words"}
                    ]
                }),
            )
            .await?;
        Ok(())
    }

    async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
        let offset = self.current_offset();
        let result = self
            .get_updates(json!(["message", "edited_message", "callback_query", "inline_query", "my_chat_member"]))
            .await?;

        let Some(updates) = result.as_array() else {
            return Ok(Vec::new());
        };
        let bot_username = self.state.lock().unwrap_or_else(|e| e.into_inner()).bot_username.clone();
        let owner_id = self.owner_id();
        let mut max_offset = offset;
        let mut out = Vec::new();

        for u in updates {
            if let Some(uid) = u.get("update_id").and_then(Value::as_i64) {
                max_offset = max_offset.max(uid + 1);
            }
            let update_id = u.get("update_id").and_then(Value::as_i64).unwrap_or(0);

            if let Some(cb) = u.get("callback_query") {
                let from_id = cb.pointer("/from/id").and_then(Value::as_i64).unwrap_or(0);
                let cb_id = cb.get("id").and_then(Value::as_str).unwrap_or("");
                if !self.is_allowed(from_id) {
                    self.note_stranger(from_id);
                    if self.unknown_senders == "pair" && !cb_id.is_empty() {
                        let _ = self.answer_callback(cb_id, "This bot is private.").await;
                    }
                    continue;
                }
                let msg = cb.get("message").unwrap_or(&Value::Null);
                let chat_id = msg.pointer("/chat/id").and_then(Value::as_i64).unwrap_or(0);
                let chat_type = msg.pointer("/chat/type").and_then(Value::as_str).unwrap_or("private").to_string();
                out.push(InboundEvent {
                    update_id,
                    kind: InboundKind::Callback {
                        callback_id: cb_id.to_string(),
                        data: cb.get("data").and_then(Value::as_str).unwrap_or("").to_string(),
                    },
                    message_id: msg.get("message_id").and_then(Value::as_i64),
                    chat_id,
                    chat_type,
                    chat_title: String::new(),
                    from_id,
                    from_name: sender_name(cb.get("from")),
                    text: String::new(),
                    edited: false,
                    thread_id: msg.get("message_thread_id").and_then(Value::as_i64),
                    reply_to_mid: None,
                    reply_to_bot: false,
                    forwarded_from: None,
                    forwarded_kind: None,
                    mentioned: false,
                    ts: None,
                    attachment: None,
                });
                continue;
            }

            // Added to a group, or taken out of one. Who did it may be a
            // stranger, so this comes before the sender check.
            if let Some(mc) = u.get("my_chat_member") {
                let from_id = mc.pointer("/from/id").and_then(Value::as_i64).unwrap_or(0);
                let chat_type = mc.pointer("/chat/type").and_then(Value::as_str).unwrap_or("group");
                let status = mc.pointer("/new_chat_member/status").and_then(Value::as_str);
                let event = match status {
                    Some("left" | "kicked") if owner_id == Some(from_id) => "left_group",
                    Some("member" | "administrator") if chat_type == "group" || chat_type == "supergroup" => {
                        "joined_group"
                    }
                    _ => continue,
                };
                out.push(InboundEvent {
                    update_id,
                    kind: InboundKind::ChatMemberEvent { event: event.to_string() },
                    message_id: None,
                    chat_id: mc.pointer("/chat/id").and_then(Value::as_i64).unwrap_or(0),
                    chat_type: chat_type.to_string(),
                    chat_title: mc.pointer("/chat/title").and_then(Value::as_str).unwrap_or("").to_string(),
                    from_id,
                    from_name: sender_name(mc.get("from")),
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
                });
                continue;
            }

            let (m, edited) = if let Some(msg) = u.get("message") {
                (msg, false)
            } else if let Some(msg) = u.get("edited_message") {
                (msg, true)
            } else {
                continue;
            };

            let from_id = m.pointer("/from/id").and_then(Value::as_i64).unwrap_or(0);
            let chat_id = m.pointer("/chat/id").and_then(Value::as_i64).unwrap_or(0);
            let chat_type = m.pointer("/chat/type").and_then(Value::as_str).unwrap_or("private").to_string();
            let in_group = chat_type == "group" || chat_type == "supergroup";
            // In a group anyone may speak: whether Stick listens there is the
            // agent's call (only a group he switched on, with no tools and
            // nothing of his). Anywhere else, strangers are ignored.
            if !in_group && !self.is_allowed(from_id) {
                self.note_stranger(from_id);
                if chat_type == "private" && from_id > 0 {
                    let first = m.pointer("/from/first_name").and_then(Value::as_str).unwrap_or("");
                    self.note_knock(from_id, first);
                }
                continue;
            }
            let chat_title = m.pointer("/chat/title").and_then(Value::as_str).unwrap_or("").to_string();
            if chat_type == "private" {
                self.remember_chat(from_id, chat_id, owner_id == Some(from_id));
            }

            // A live location sends its moves as edits: it was taken once,
            // where it was when shared, and its moves are not followed.
            if edited && m.get("location").is_some() {
                continue;
            }
            let mut text = m.get("text").or_else(|| m.get("caption")).and_then(Value::as_str).unwrap_or("").to_string();
            let rtm = m.get("reply_to_message").unwrap_or(&Value::Null);
            let reply_to_bot = rtm.pointer("/from/is_bot").and_then(Value::as_bool).unwrap_or(false);
            let mut mentioned = false;

            if chat_type == "group" || chat_type == "supergroup" {
                let mention = if bot_username.is_empty() { String::new() } else { format!("@{bot_username}") };
                if !mention.is_empty() && text.contains(&mention) {
                    mentioned = true;
                    text = text.replace(&mention, "").trim().to_string();
                }
                // the rest is kept as what was said in the group, if he
                // switched it on; whether Stick answers is decided there
            }

            let fwd = forward_origin(m, owner_id);
            let fwd_kind = fwd.as_ref().map(|_| {
                if m.get("voice").is_some() {
                    "voice note".to_string()
                } else {
                    "message".to_string()
                }
            });

            if text.is_empty() {
                if let Some(line) = place_line(m, fwd.is_some()) {
                    text = line;
                }
            }
            let attachment = inbound_attachment(m);
            // Said rather than dropped. A service notice has none of these.
            let unreadable = (chat_type == "private" && !edited && text.is_empty() && attachment.is_none())
                .then(|| UNREADABLE.iter().find(|(key, _)| m.get(*key).is_some()))
                .flatten();
            let kind = match unreadable {
                Some((_, what)) => InboundKind::Unreadable { what: (*what).to_string() },
                None => InboundKind::Message,
            };

            out.push(InboundEvent {
                update_id,
                kind,
                message_id: m.get("message_id").and_then(Value::as_i64),
                chat_id,
                chat_type,
                chat_title,
                from_id,
                from_name: sender_name(m.get("from")),
                text,
                edited,
                thread_id: m.get("message_thread_id").and_then(Value::as_i64),
                reply_to_mid: rtm.get("message_id").and_then(Value::as_i64),
                reply_to_bot,
                forwarded_from: fwd,
                forwarded_kind: fwd_kind,
                mentioned,
                ts: m.get("date").and_then(Value::as_f64),
                attachment,
            });
        }

        self.state.lock().unwrap_or_else(|e| e.into_inner()).offset = max_offset;
        Ok(out)
    }

    async fn fetch_file(&self, file_id: &str, max_bytes: usize) -> Result<Vec<u8>, ChannelError> {
        let info = self.post("getFile", &json!({ "file_id": file_id })).await?;
        let path = info.get("file_path").and_then(Value::as_str).unwrap_or("");
        if path.is_empty() || path.contains("..") {
            return Err(ChannelError::Api { code: None, message: "telegram gave no file path".to_string() });
        }
        let url = format!("{}/file/bot{}/{path}", self.api_base, self.token);
        let failed = |e: reqwest::Error| ChannelError::Transport {
            // The URL carries the token, so it never reaches the message.
            message: redact_literals(&e.without_url().to_string()),
            never_left: false,
        };
        let mut resp = self.client.get(url).send().await.map_err(failed)?;
        if !resp.status().is_success() {
            return Err(ChannelError::Api {
                code: Some(resp.status().as_u16()),
                message: "telegram would not hand over the file".to_string(),
            });
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(failed)? {
            if out.len() + chunk.len() > max_bytes {
                return Err(ChannelError::Api { code: None, message: "the file is too large".to_string() });
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    async fn send_place(
        &self,
        chat_id: i64,
        lat: f64,
        lon: f64,
        title: &str,
        address: &str,
        reply_to: Option<i64>,
        thread_id: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        let mut payload = json!({"chat_id": chat_id, "latitude": lat, "longitude": lon});
        let method = if title.trim().is_empty() {
            "sendLocation"
        } else {
            payload["title"] = json!(redact_literals(title));
            payload["address"] = json!(redact_literals(address));
            "sendVenue"
        };
        if let Some(mid) = reply_to {
            payload["reply_parameters"] = json!({"message_id": mid, "allow_sending_without_reply": true});
        }
        if let Some(thread) = thread_id {
            payload["message_thread_id"] = json!(thread);
        }
        let res = self.post(method, &payload).await?;
        Ok(SendReceipt {
            message_id: res.get("message_id").and_then(Value::as_i64),
            ambiguous: false,
            chunks_sent: 1,
            queued_tail: false,
        })
    }

    async fn send_file(
        &self,
        chat_id: i64,
        path: &std::path::Path,
        reply_to: Option<i64>,
        thread_id: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".to_string());
        let bytes = std::fs::read(path)
            .map_err(|e| ChannelError::Api { code: None, message: format!("could not read {name}: {e}") })?;
        let (method, field) = if name.starts_with("voice-") && name.ends_with(".ogg") {
            ("sendVoice", "voice")
        } else {
            ("sendDocument", "document")
        };
        // A file message carries its own text: the name he reads (VISION V60).
        let caption = (method == "sendDocument").then(|| name.clone());
        let quiet = name.starts_with("stick-backup-");
        let part = reqwest::multipart::Part::bytes(bytes).file_name(name);
        let mut form = reqwest::multipart::Form::new().text("chat_id", chat_id.to_string()).part(field, part);
        if let Some(caption) = caption {
            form = form.text("caption", redact_literals(&caption));
        }
        // the nightly backup arrives without a sound
        if quiet {
            form = form.text("disable_notification", "true");
        }
        if let Some(mid) = reply_to {
            let value = json!({ "message_id": mid, "allow_sending_without_reply": true });
            form = form.text("reply_parameters", value.to_string());
        }
        if let Some(thread) = thread_id {
            form = form.text("message_thread_id", thread.to_string());
        }
        let _failed = |e: reqwest::Error| ChannelError::Transport {
            never_left: e.is_connect(),
            message: redact_literals(&e.without_url().to_string()),
        };
        self.upload(method, form).await
    }

    async fn send_album(
        &self,
        chat_id: i64,
        paths: &[std::path::PathBuf],
        reply_to: Option<i64>,
        thread_id: Option<i64>,
    ) -> Result<SendReceipt, ChannelError> {
        let mut form = reqwest::multipart::Form::new().text("chat_id", chat_id.to_string());
        let mut media = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            let name =
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| format!("photo{i}"));
            let bytes = std::fs::read(path)
                .map_err(|e| ChannelError::Api { code: None, message: format!("could not read {name}: {e}") })?;
            let field = format!("f{i}");
            media.push(json!({"type": "photo", "media": format!("attach://{field}")}));
            form = form.part(field, reqwest::multipart::Part::bytes(bytes).file_name(name));
        }
        // The album carries its own text: the names he reads (VISION V60).
        if let Some(first) = media.first_mut() {
            let names: Vec<String> =
                paths.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
            first["caption"] = Value::String(redact_literals(&names.join(", ")));
        }
        form = form.text("media", Value::Array(media).to_string());
        if let Some(mid) = reply_to {
            let value = json!({ "message_id": mid, "allow_sending_without_reply": true });
            form = form.text("reply_parameters", value.to_string());
        }
        if let Some(thread) = thread_id {
            form = form.text("message_thread_id", thread.to_string());
        }
        self.upload("sendMediaGroup", form).await
    }

    async fn typing(&self, chat_id: i64, thread_id: Option<i64>) {
        let mut payload = json!({ "chat_id": chat_id, "action": "typing" });
        if let Some(thread) = thread_id {
            payload["message_thread_id"] = json!(thread);
        }
        let _ = self.post("sendChatAction", &payload).await;
    }

    async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
        let has_buttons = !msg.buttons.is_empty();
        let body = if has_buttons {
            redact_literals(&msg.text.replace('\0', ""))
        } else {
            redact_literals(&outgoing_text(&msg.text))
        };
        if !has_buttons && !body.chars().any(|c| c.is_alphanumeric() || c == '?') {
            return Ok(SendReceipt { message_id: None, ambiguous: false, chunks_sent: 0, queued_tail: false });
        }

        let summary: String = body.lines().next().unwrap_or("").chars().take(120).collect();
        let obligation = self.store.delivery_add("telegram", "text", &summary, self.clock.now_unix()).ok();
        let chunks = split_utf16(&body, TG_SAFE_CHUNK_UTF16);
        let mut last_mid = None;
        let mut sent_count = 0usize;
        let mut ambiguous = false;
        let mut reply_to = msg.reply_to;
        let mut last_err: Option<ChannelError> = None;

        for (idx, chunk) in chunks.iter().enumerate() {
            let mut payload = json!({
                "chat_id": msg.chat_id,
                "text": if has_buttons { chunk.clone() } else { escape_html(chunk) },
            });
            if !has_buttons {
                payload["parse_mode"] = Value::String("HTML".to_string());
            }
            if let Some(tid) = msg.thread_id {
                payload["message_thread_id"] = json!(tid);
            }
            if let Some(rt) = reply_to {
                payload["reply_to_message_id"] = json!(rt);
            }
            if has_buttons && idx == chunks.len() - 1 {
                let row: Vec<Value> =
                    msg.buttons.iter().map(|b| json!({"text": b.label, "callback_data": b.callback_data})).collect();
                payload["reply_markup"] = json!({"inline_keyboard": [row]});
            }

            let mut res = self.send_chunk(&payload).await;
            if !has_buttons {
                if let Err(ref e) = res {
                    let is_markup = e.to_string().to_ascii_lowercase().contains("can't parse");
                    if is_markup {
                        let mut plain = payload.clone();
                        plain["text"] = Value::String(chunk.clone());
                        if let Some(obj) = plain.as_object_mut() {
                            obj.remove("parse_mode");
                        }
                        res = self.send_chunk(&plain).await;
                    }
                }
            }

            match res {
                Ok(mid) => {
                    last_mid = mid;
                    sent_count += 1;
                    reply_to = None;
                }
                Err(e) => {
                    ambiguous = may_have_landed(&e);
                    let (kind, wait_s) = classify_send_error(&e.to_string());
                    if let Some(did) = obligation {
                        let _ = self.store.delivery_attempt(did, &e.to_string(), kind, wait_s, self.clock.now_unix());
                    }
                    last_err = Some(e);
                    break;
                }
            }
        }

        if let Some(err) = last_err {
            if sent_count > 0 && !ambiguous {
                return Ok(SendReceipt {
                    message_id: last_mid,
                    ambiguous: false,
                    chunks_sent: sent_count,
                    queued_tail: true,
                });
            }
            if ambiguous {
                // Never blindly retry a send that may have reached the user.
                return Ok(SendReceipt {
                    message_id: last_mid,
                    ambiguous: true,
                    chunks_sent: sent_count,
                    queued_tail: false,
                });
            }
            return Err(err);
        }

        if let Some(did) = obligation {
            let _ = self.store.delivery_sent(did, self.clock.now_unix());
        }
        Ok(SendReceipt { message_id: last_mid, ambiguous: false, chunks_sent: sent_count, queued_tail: false })
    }

    async fn react(&self, chat_id: i64, message_id: i64, emoji: &str) -> Result<bool, ChannelError> {
        let payload = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "reaction": [{"type": "emoji", "emoji": emoji}],
        });
        Ok(self.post("setMessageReaction", &payload).await.is_ok())
    }

    async fn answer_callback(&self, callback_id: &str, text: &str) -> Result<(), ChannelError> {
        let _ = self.post("answerCallbackQuery", &json!({"callback_query_id": callback_id, "text": text})).await?;
        Ok(())
    }

    async fn edit_message(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        verbatim: bool,
    ) -> Result<bool, ChannelError> {
        let body =
            if verbatim { redact_literals(&text.replace('\0', "")) } else { redact_literals(&outgoing_text(text)) };
        if body.is_empty() {
            return Ok(false);
        }
        let payload = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": body.chars().take(4000).collect::<String>(),
        });
        Ok(self.post("editMessageText", &payload).await.is_ok())
    }

    fn commit_offset(&self) {
        let off = self.current_offset();
        let _ = self.store.kv_set("tg_offset", &off.to_string());
    }

    fn rollback_offset(&self) {
        let saved =
            self.store.kv_get("tg_offset").ok().flatten().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
        self.state.lock().unwrap_or_else(|e| e.into_inner()).offset = saved;
    }

    fn allowed_users(&self) -> Vec<i64> {
        self.allowed.clone()
    }

    fn owner_id(&self) -> Option<i64> {
        self.allowed.first().copied()
    }
}

fn sender_name(from: Option<&Value>) -> String {
    let Some(f) = from else { return String::new() };
    f.get("first_name").or_else(|| f.get("username")).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Detect forwarded messages (Bot API 7+ `forward_origin` and legacy fields),
/// returning `None` for non-forwards or the owner's own message forwarded back.
pub fn forward_origin(m: &Value, owner_id: Option<i64>) -> Option<String> {
    if let Some(fo) = m.get("forward_origin").and_then(Value::as_object) {
        let typ = fo.get("type").and_then(Value::as_str).unwrap_or("");
        return match typ {
            "user" => {
                let u = fo.get("sender_user").unwrap_or(&Value::Null);
                if owner_id.is_some() && u.get("id").and_then(Value::as_i64) == owner_id {
                    return None;
                }
                Some(sender_name(Some(u)))
            }
            "hidden_user" => Some(fo.get("sender_user_name").and_then(Value::as_str).unwrap_or("").to_string()),
            _ => {
                let chat = fo.get("sender_chat").or_else(|| fo.get("chat")).unwrap_or(&Value::Null);
                Some(
                    chat.get("title")
                        .or_else(|| chat.get("username"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                )
            }
        };
    }
    if let Some(u) = m.get("forward_from") {
        if owner_id.is_some() && u.get("id").and_then(Value::as_i64) == owner_id {
            return None;
        }
        return Some(sender_name(Some(u)));
    }
    if let Some(c) = m.get("forward_from_chat") {
        return Some(c.get("title").or_else(|| c.get("username")).and_then(Value::as_str).unwrap_or("").to_string());
    }
    if let Some(name) = m.get("forward_sender_name").and_then(Value::as_str) {
        return Some(name.to_string());
    }
    if m.get("forward_date").is_some() || m.get("is_automatic_forward").and_then(Value::as_bool).unwrap_or(false) {
        return Some(String::new());
    }
    None
}

/// True when a failed send may still have reached Telegram (never auto-retry).
pub fn may_have_landed(err: &ChannelError) -> bool {
    match err {
        ChannelError::Transport { never_left: true, .. } => false,
        ChannelError::Api { code: Some(400 | 403 | 404 | 429), .. } => false,
        _ => true,
    }
}

pub fn classify_send_error(error: &str) -> (&'static str, Option<f64>) {
    let low = error.to_ascii_lowercase();
    if low.contains("429") || low.contains("too many requests") || low.contains("flood") {
        return ("flood", None);
    }
    if low.contains("connection reset") || low.contains("broken pipe") || low.contains("disconnected") {
        return ("reconnect", None);
    }
    if low.contains("chat not found")
        || low.contains("blocked by the user")
        || low.contains("bot was blocked")
        || low.contains("deactivated")
        || low.contains("403")
    {
        return ("dead", None);
    }
    ("unknown", None)
}

/// The file a message carries, if any. Nothing is downloaded here.
const UNREADABLE: &[(&str, &str)] = &[("sticker", "a sticker"), ("poll", "a poll"), ("dice", "a dice throw")];

/// Names and addresses a shared place carries, kept to one short line.
fn one_line(raw: &str, max: usize) -> String {
    let flat: String =
        raw.chars().map(|c| if c.is_control() || c == '[' || c == ']' { ' ' } else { c }).collect::<String>();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(max).collect()
}

/// A pin or a place shared in the chat, as words the model can use ("near
/// me", "weather here"). A live location is taken where it was when shared;
/// its later moves are not followed.
pub fn place_line(m: &Value, forwarded: bool) -> Option<String> {
    let venue = m.get("venue");
    let loc = venue.and_then(|v| v.get("location")).or_else(|| m.get("location"))?;
    let lat = loc.get("latitude").and_then(Value::as_f64)?;
    let lon = loc.get("longitude").and_then(Value::as_f64)?;
    if !(lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0) {
        return None;
    }
    let at = format!("{lat:.5}, {lon:.5}");
    let who = if forwarded { "A location was forwarded to him" } else { "He shared a location" };
    if let Some(v) = venue {
        let title = one_line(v.get("title").and_then(Value::as_str).unwrap_or(""), 100);
        let address = one_line(v.get("address").and_then(Value::as_str).unwrap_or(""), 160);
        let named = [title, address].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
        let who = if forwarded { "A place was forwarded to him" } else { "He shared a place" };
        return Some(if named.is_empty() { format!("[{who}: {at}]") } else { format!("[{who}: {named} ({at})]") });
    }
    if loc.get("live_period").is_some() && !forwarded {
        return Some(format!(
            "[He shared his live location: {at} (where he was when he shared it; later moves are not followed)]"
        ));
    }
    Some(format!("[{who}: {at}]"))
}

fn vcard_text(value: &str) -> String {
    value.replace('\\', "\\\\").replace(',', "\\,").replace(';', "\\;").replace(['\r', '\n'], " ")
}

/// A contact card as a vCard: the one the card carries, or one made from its
/// name and number.
fn contact_card(c: &Value) -> String {
    let given = c.get("vcard").and_then(Value::as_str).unwrap_or("");
    if given.to_ascii_uppercase().contains("BEGIN:VCARD") {
        return given.chars().take(8_000).collect();
    }
    let first = c.get("first_name").and_then(Value::as_str).unwrap_or("").trim();
    let last = c.get("last_name").and_then(Value::as_str).unwrap_or("").trim();
    let phone = c.get("phone_number").and_then(Value::as_str).unwrap_or("").trim();
    let full = [first, last].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    let mut card = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{}\r\nN:{};{};;;\r\n",
        vcard_text(&full),
        vcard_text(last),
        vcard_text(first)
    );
    if !phone.is_empty() {
        card.push_str(&format!("TEL:{}\r\n", vcard_text(phone)));
    }
    card.push_str("END:VCARD\r\n");
    card
}

/// Kinds of file read as a recording when sent as a document.
fn is_audio_file(mime: &str, name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    mime.starts_with("audio/")
        || [".m4a", ".mp3", ".wav", ".ogg", ".oga", ".opus", ".aac", ".flac", ".amr"]
            .iter()
            .any(|ext| low.ends_with(ext))
}

/// Kinds of file read as a video when sent as a document.
fn is_video_file(mime: &str, name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    mime.starts_with("video/")
        || [".mp4", ".mov", ".m4v", ".webm", ".mkv", ".avi", ".3gp"].iter().any(|ext| low.ends_with(ext))
}

fn inbound_attachment(m: &Value) -> Option<Attachment> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let number = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64).unwrap_or(0);
    let make = |kind, v: &Value, fallback: &str| {
        let name = text(v, "file_name");
        Some(Attachment {
            kind,
            file_id: text(v, "file_id"),
            name: if name.is_empty() { fallback.to_string() } else { name },
            mime: text(v, "mime_type").to_ascii_lowercase(),
            size: number(v, "file_size"),
            duration_s: number(v, "duration"),
            note: String::new(),
            image: String::new(),
        })
    };
    if let Some(v) = m.get("voice") {
        return make(AttachmentKind::Voice, v, "voice.ogg");
    }
    // A music or recording file: someone's recording, not a voice note.
    if let Some(v) = m.get("audio") {
        return make(AttachmentKind::Audio, v, "audio.mp3");
    }
    if let Some(v) = m.get("photo").and_then(Value::as_array).and_then(|a| a.last()) {
        return make(AttachmentKind::Photo, v, "photo.jpg");
    }
    // A round video message has no name or type of its own.
    for (key, fallback) in [("video", "video.mp4"), ("video_note", "video_note.mp4")] {
        if let Some(v) = m.get(key) {
            return make(AttachmentKind::Video, v, fallback).map(|mut a| {
                if a.mime.is_empty() {
                    a.mime = "video/mp4".to_string();
                }
                a
            });
        }
    }
    if let Some(c) = m.get("contact") {
        let name = [text(c, "first_name"), text(c, "last_name")]
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        return Some(Attachment {
            kind: AttachmentKind::Contact,
            file_id: String::new(),
            name: if name.trim().is_empty() { "contact".to_string() } else { one_line(&name, 100) },
            mime: "text/vcard".to_string(),
            size: 0,
            duration_s: 0,
            note: contact_card(c),
            image: String::new(),
        });
    }
    let doc = m.get("document")?;
    // A picture sent "without compression" is still a picture; an mp4 sent
    // as a file is still a video, and an m4a or mp3 a recording.
    let mime = text(doc, "mime_type").to_ascii_lowercase();
    let kind = if mime.starts_with("image/") {
        AttachmentKind::Photo
    } else if is_video_file(&mime, &text(doc, "file_name")) {
        AttachmentKind::Video
    } else if is_audio_file(&mime, &text(doc, "file_name")) {
        AttachmentKind::Audio
    } else {
        AttachmentKind::Document
    };
    make(kind, doc, "file")
}
