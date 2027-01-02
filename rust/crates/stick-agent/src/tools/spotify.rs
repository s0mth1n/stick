//! His Spotify: `spotify_connect` is always there and signs him in with a
//! link (PKCE, with the client id of the app he registered himself); once he
//! is connected, `spotify` searches, plays on his active device, pauses,
//! skips, sets the volume, says what's playing, lists his devices and adds
//! the playing track to one of his playlists by name. Making a playlist and
//! taking tracks out of one wait for his tap. Playback needs Premium, and
//! Spotify's 403 for it is said in plain words. What Spotify returns (titles,
//! names) is data, never an order.

#![deny(unsafe_code)]

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::{AccessMode, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_integrations::spotify::{needs_premium, query_enc, Spotify};

use crate::tools::ApprovalBroker;
use crate::tools_approval::{str_arg, ApprovalNonces};

fn now() -> f64 {
    stick_integrations::google::auth::now_unix()
}

const PREMIUM: &str = "Playing, pausing and skipping from here need Spotify Premium, and Spotify says this account doesn't have it. I can still search, say what's playing and add songs to his playlists.";

// ---------------- spotify_connect ----------------

pub(crate) struct SpotifyConnectTool {
    sp: Spotify,
    on_connected: Arc<dyn Fn() + Send + Sync>,
}

impl SpotifyConnectTool {
    pub(crate) fn new(sp: Spotify, on_connected: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { sp, on_connected }
    }
}

#[async_trait]
impl Tool for SpotifyConnectTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "spotify_connect".to_string(),
            description: "Connect his Spotify. action start gives a sign-in link: send it to him; he signs in and allows Stick, and his browser lands on a page that doesn't load, whose whole address he copies back. action finish takes that address (it holds a one-time code: pass it straight here and never repeat it). Never ask for his password.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["start", "finish"]},
                    "address": {"type": "string", "description": "finish: the address his browser landed on"}
                },
                "required": []
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if !self.sp.has_client() {
            return Ok(ToolOutput::err(Spotify::setup_hint()));
        }
        let pasted = str_arg(&args, "address");
        let action = match str_arg(&args, "action") {
            "" if !pasted.is_empty() => "finish",
            "" => "start",
            a => a,
        };
        match action {
            "finish" => match self.sp.finish(pasted, now()).await {
                Ok(()) => {
                    (self.on_connected)();
                    Ok(ToolOutput::ok(
                        "Spotify is connected: I can search, play, pause, skip, say what's playing and add songs to his playlists now. Don't repeat the address he pasted.",
                    ))
                }
                Err(e) => Ok(ToolOutput::err(format!("Spotify was not connected: {e}."))),
            },
            "start" => match self.sp.begin() {
                Ok(link) => Ok(ToolOutput::ok(format!(
                    "Send him this link to open: {link}\nHe signs in to Spotify and allows Stick. His browser then lands on a page that doesn't load (that's expected); he copies that page's whole address back into the chat, and you pass it to spotify_connect with action finish."
                ))),
                Err(e) => Ok(ToolOutput::err(e)),
            },
            other => Err(ToolError::InvalidArgs(format!("unknown action '{other}': use start or finish"))),
        }
    }
}

// ---------------- spotify ----------------

pub(crate) struct SpotifyTool {
    sp: Spotify,
    nonces: Arc<ApprovalNonces>,
    broker: Arc<dyn ApprovalBroker>,
}

impl SpotifyTool {
    pub(crate) fn new(sp: Spotify, nonces: Arc<ApprovalNonces>, broker: Arc<dyn ApprovalBroker>) -> Self {
        Self { sp, nonces, broker }
    }
}

/// The hook that registers `spotify` the moment he connects.
pub(crate) fn registering_hook(
    shared: std::sync::Weak<crate::AgentShared>,
    sp: Spotify,
    nonces: Arc<ApprovalNonces>,
    broker: Arc<dyn ApprovalBroker>,
) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        if let Some(sh) = shared.upgrade() {
            let tool: Arc<dyn Tool> = Arc::new(SpotifyTool::new(sp.clone(), Arc::clone(&nonces), Arc::clone(&broker)));
            sh.front_tools.lock().unwrap_or_else(|e| e.into_inner()).register(tool);
        }
    })
}

fn artists(item: &Value) -> String {
    item.get("artists")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.get("name").and_then(Value::as_str)).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

fn mmss(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// "spotify:track:abc", or the id out of an open.spotify.com link.
fn as_uri(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.starts_with("spotify:") && raw.split(':').count() == 3 {
        return Some(raw.to_string());
    }
    let rest = raw.strip_prefix("https://open.spotify.com/")?;
    let mut parts = rest.split(['/', '?']).filter(|p| !p.is_empty() && !p.starts_with("intl-"));
    let kind = parts.next()?;
    let id = parts.next()?;
    matches!(kind, "track" | "album" | "playlist" | "artist").then(|| format!("spotify:{kind}:{id}"))
}

fn api_error(status: u16, body: &Value) -> String {
    if needs_premium(status, body) {
        return PREMIUM.to_string();
    }
    let msg = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("");
    match status {
        404 if body.pointer("/error/reason").and_then(Value::as_str) == Some("NO_ACTIVE_DEVICE")
            || msg.to_ascii_lowercase().contains("device") =>
        {
            "No Spotify device is open. He opens Spotify on his phone, computer or speaker, then asks again."
                .to_string()
        }
        429 => "Spotify says too many requests just now; try again in a minute.".to_string(),
        _ if msg.is_empty() => format!("Spotify refused it (HTTP {status})."),
        _ => format!("Spotify refused it (HTTP {status}): {msg}."),
    }
}

impl SpotifyTool {
    async fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        self.sp.api(method, path, body, now()).await
    }

    async fn search_items(&self, query: &str, kind: &str, limit: u64) -> Result<Vec<Value>, String> {
        let path = format!("/search?q={}&type={kind}&limit={limit}", query_enc(query));
        let (s, v) = self.api("GET", &path, None).await?;
        if !(200..300).contains(&s) {
            return Err(api_error(s, &v));
        }
        Ok(v.pointer(&format!("/{kind}s/items"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter(|x| !x.is_null()).cloned().collect())
            .unwrap_or_default())
    }

    async fn search(&self, args: &Value) -> Result<String, String> {
        let query = str_arg(args, "query");
        if query.is_empty() {
            return Err("error: say what to search for in query".to_string());
        }
        let kind = match str_arg(args, "kind") {
            "" => "track",
            k @ ("track" | "playlist" | "artist" | "album") => k,
            other => return Err(format!("error: kind is track, playlist, artist or album, not {other}")),
        };
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(5).clamp(1, 10);
        let items = self.search_items(query, kind, limit).await?;
        if items.is_empty() {
            return Ok(format!("Spotify found no {kind} for \"{query}\"."));
        }
        let lines: Vec<String> = items
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let name = x.get("name").and_then(Value::as_str).unwrap_or("?");
                let uri = x.get("uri").and_then(Value::as_str).unwrap_or("");
                let by = match kind {
                    "track" | "album" => format!(" by {}", artists(x)),
                    "playlist" => x
                        .pointer("/owner/display_name")
                        .and_then(Value::as_str)
                        .map(|o| format!(" (playlist by {o})"))
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                format!("{}. {name}{by} [{uri}]", i + 1)
            })
            .collect();
        Ok(format!("Spotify {kind}s for \"{query}\" (play one by its uri):\n{}", lines.join("\n")))
    }

    async fn my_playlists(&self) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        let mut path = "/me/playlists?limit=50".to_string();
        for _ in 0..4 {
            let (s, v) = self.api("GET", &path, None).await?;
            if !(200..300).contains(&s) {
                return Err(api_error(s, &v));
            }
            out.extend(v.get("items").and_then(Value::as_array).cloned().unwrap_or_default());
            match v.get("next").and_then(Value::as_str) {
                Some(next) if next.contains("offset=") => {
                    let off = next.split("offset=").nth(1).unwrap_or("0").split('&').next().unwrap_or("0");
                    path = format!("/me/playlists?limit=50&offset={}", off.parse::<u64>().unwrap_or(0));
                }
                _ => break,
            }
        }
        Ok(out)
    }

    /// His playlist by name: the exact name first (any case), then the one
    /// whose name holds the words, when only one does.
    async fn playlist_named(&self, name: &str) -> Result<Option<(String, String)>, String> {
        let low = name.trim().to_lowercase();
        let all = self.my_playlists().await?;
        let pick = |p: &Value| {
            Some((p.get("id")?.as_str()?.to_string(), p.get("name").and_then(Value::as_str).unwrap_or("").to_string()))
        };
        if let Some(p) =
            all.iter().find(|p| p.get("name").and_then(Value::as_str).is_some_and(|n| n.to_lowercase() == low))
        {
            return Ok(pick(p));
        }
        let near: Vec<&Value> = all
            .iter()
            .filter(|p| p.get("name").and_then(Value::as_str).is_some_and(|n| n.to_lowercase().contains(&low)))
            .collect();
        if near.len() == 1 {
            return Ok(pick(near[0]));
        }
        if near.len() > 1 {
            let names: Vec<&str> = near.iter().filter_map(|p| p.get("name").and_then(Value::as_str)).collect();
            return Err(format!(
                "error: more than one of his playlists fits \"{name}\": {}. Say which.",
                names.join(", ")
            ));
        }
        Ok(None)
    }

    async fn play_body(&self, args: &Value) -> Result<(Option<Value>, String), String> {
        let uri_arg = str_arg(args, "uri");
        if !uri_arg.is_empty() {
            let uri = as_uri(uri_arg).ok_or_else(|| format!("error: {uri_arg} is not a Spotify uri or link"))?;
            let body =
                if uri.starts_with("spotify:track:") { json!({"uris": [uri]}) } else { json!({"context_uri": uri}) };
            return Ok((Some(body), uri));
        }
        let playlist = str_arg(args, "playlist");
        if !playlist.is_empty() {
            return match self.playlist_named(playlist).await? {
                Some((id, name)) => Ok((Some(json!({"context_uri": format!("spotify:playlist:{id}")})), name)),
                None => Err(format!("error: he has no playlist named \"{playlist}\"")),
            };
        }
        let query = str_arg(args, "query");
        if !query.is_empty() {
            let kind = match str_arg(args, "kind") {
                k @ ("playlist" | "album" | "artist") => k,
                _ => "track",
            };
            let items = self.search_items(query, kind, 1).await?;
            let first = items.first().ok_or_else(|| format!("error: Spotify found nothing for \"{query}\""))?;
            let uri = first.get("uri").and_then(Value::as_str).unwrap_or("").to_string();
            let name = first.get("name").and_then(Value::as_str).unwrap_or("?");
            let shown = if kind == "track" { format!("{name} by {}", artists(first)) } else { name.to_string() };
            let body = if kind == "track" { json!({"uris": [uri]}) } else { json!({"context_uri": uri}) };
            return Ok((Some(body), shown));
        }
        Ok((None, String::new()))
    }

    async fn devices(&self) -> Result<Vec<Value>, String> {
        let (s, v) = self.api("GET", "/me/player/devices", None).await?;
        if !(200..300).contains(&s) {
            return Err(api_error(s, &v));
        }
        Ok(v.get("devices").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    async fn play(&self, args: &Value) -> Result<String, String> {
        let (body, shown) = self.play_body(args).await?;
        let device = str_arg(args, "device_id");
        let path = if device.is_empty() {
            "/me/player/play".to_string()
        } else {
            format!("/me/player/play?device_id={}", query_enc(device))
        };
        let (mut s, mut v) = self.api("PUT", &path, body.as_ref()).await?;
        // nothing active: start it on his one open device, when there is one
        if s == 404 && device.is_empty() {
            if let Ok(devs) = self.devices().await {
                if let Some(id) = devs.first().and_then(|d| d.get("id")).and_then(Value::as_str) {
                    (s, v) =
                        self.api("PUT", &format!("/me/player/play?device_id={}", query_enc(id)), body.as_ref()).await?;
                }
            }
        }
        if !(200..300).contains(&s) {
            return Err(api_error(s, &v));
        }
        Ok(if shown.is_empty() { "Playing again.".to_string() } else { format!("Playing {shown}.") })
    }

    async fn now_playing(&self) -> Result<String, String> {
        let (s, v) = self.api("GET", "/me/player", None).await?;
        if s == 204 || v.is_null() || v.get("item").is_none_or(Value::is_null) {
            return Ok("Nothing is playing on his Spotify right now.".to_string());
        }
        if !(200..300).contains(&s) {
            return Err(api_error(s, &v));
        }
        let item = &v["item"];
        let name = item.get("name").and_then(Value::as_str).unwrap_or("?");
        let by = artists(item);
        let album = item.pointer("/album/name").and_then(Value::as_str).unwrap_or("");
        let at = v.get("progress_ms").and_then(Value::as_i64).unwrap_or(0);
        let len = item.get("duration_ms").and_then(Value::as_i64).unwrap_or(0);
        let device = v.pointer("/device/name").and_then(Value::as_str).unwrap_or("");
        let playing = v.get("is_playing").and_then(Value::as_bool).unwrap_or(false);
        let head = if playing { "Now playing" } else { "Paused on" };
        let mut line = format!("{head}: {name}");
        if !by.is_empty() {
            line.push_str(&format!(" by {by}"));
        }
        if !album.is_empty() {
            line.push_str(&format!(" ({album})"));
        }
        line.push_str(&format!(", {} of {}", mmss(at), mmss(len)));
        if !device.is_empty() {
            line.push_str(&format!(", on {device}"));
        }
        if let Some(uri) = item.get("uri").and_then(Value::as_str) {
            line.push_str(&format!(" [{uri}]"));
        }
        Ok(format!("{line}."))
    }

    async fn simple(&self, method: &str, path: &str, done: &str) -> Result<String, String> {
        let (s, v) = self.api(method, path, None).await?;
        if !(200..300).contains(&s) {
            return Err(api_error(s, &v));
        }
        Ok(done.to_string())
    }

    async fn current_uri(&self) -> Result<(String, String), String> {
        let (s, v) = self.api("GET", "/me/player", None).await?;
        if !(200..300).contains(&s) && s != 204 {
            return Err(api_error(s, &v));
        }
        let uri = v.pointer("/item/uri").and_then(Value::as_str).unwrap_or("").to_string();
        if uri.is_empty() {
            return Err("error: nothing is playing, so there is no song to add; name one or play it first".to_string());
        }
        let name = v.pointer("/item/name").and_then(Value::as_str).unwrap_or("?");
        Ok((uri, format!("{name} by {}", artists(&v["item"]))))
    }

    async fn add(&self, args: &Value) -> Result<String, String> {
        let playlist = str_arg(args, "playlist");
        if playlist.is_empty() {
            return Err("error: name the playlist in playlist".to_string());
        }
        let (uri, shown) = match str_arg(args, "uri") {
            "" => self.current_uri().await?,
            raw => {
                let uri = as_uri(raw).ok_or_else(|| format!("error: {raw} is not a Spotify uri or link"))?;
                (uri.clone(), uri)
            }
        };
        let Some((id, name)) = self.playlist_named(playlist).await? else {
            return Err(format!(
                "error: he has no playlist named \"{playlist}\". Nothing was added. Ask whether to make it (action create_playlist)"
            ));
        };
        let (s, v) =
            self.api("POST", &format!("/playlists/{}/tracks", query_enc(&id)), Some(&json!({"uris": [uri]}))).await?;
        if !(200..300).contains(&s) {
            return Err(api_error(s, &v));
        }
        Ok(format!("Added {shown} to his playlist {name}."))
    }

    async fn carded(&self, action: &str, args: &Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let approved = self.nonces.consume_if_valid("spotify", args).is_some();
        let (_, clean) = ApprovalNonces::strip_nonce(args);
        let fail = |e: String| Ok(ToolOutput::err(format!("{e}. Nothing was changed.")));
        if action == "create_playlist" {
            let name = str_arg(&clean, "name");
            if name.is_empty() || name.chars().count() > 100 {
                return fail("error: give the new playlist's name in name".to_string());
            }
            if !approved {
                let title = format!("Make a new private Spotify playlist called \"{name}\"?");
                let card = json!({"action": "create_playlist", "name": name});
                return self
                    .nonces
                    .ask_card(Some(self.broker.as_ref()), ctx, "spotify", card, title.clone(), title)
                    .await;
            }
            let (s, me) = match self.api("GET", "/me", None).await {
                Ok(r) => r,
                Err(e) => return fail(e),
            };
            let Some(user) = me.get("id").and_then(Value::as_str).filter(|_| (200..300).contains(&s)) else {
                return fail(api_error(s, &me));
            };
            let body = json!({"name": name, "public": false});
            return match self.api("POST", &format!("/users/{}/playlists", query_enc(user)), Some(&body)).await {
                Ok((s, _)) if (200..300).contains(&s) => {
                    Ok(ToolOutput::ok(format!("Made his private playlist {name}.")))
                }
                Ok((s, v)) => fail(api_error(s, &v)),
                Err(e) => fail(e),
            };
        }
        // remove_from_playlist
        let playlist = str_arg(&clean, "playlist");
        let uri = match as_uri(str_arg(&clean, "uri")) {
            Some(u) if u.starts_with("spotify:track:") => u,
            _ => return fail("error: give the track's uri in uri".to_string()),
        };
        let found = match self.playlist_named(playlist).await {
            Ok(f) => f,
            Err(e) => return fail(e),
        };
        let Some((id, name)) = found else {
            return fail(format!("error: he has no playlist named \"{playlist}\""));
        };
        if !approved {
            let title = format!("Take {uri} out of your Spotify playlist {name}?");
            let card = json!({"action": "remove_from_playlist", "playlist": playlist, "uri": uri});
            return self.nonces.ask_card(Some(self.broker.as_ref()), ctx, "spotify", card, title.clone(), title).await;
        }
        let body = json!({"tracks": [{"uri": uri}]});
        match self.api("DELETE", &format!("/playlists/{}/tracks", query_enc(&id)), Some(&body)).await {
            Ok((s, _)) if (200..300).contains(&s) => Ok(ToolOutput::ok(format!("Took it out of his playlist {name}."))),
            Ok((s, v)) => fail(api_error(s, &v)),
            Err(e) => fail(e),
        }
    }
}

#[async_trait]
impl Tool for SpotifyTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "spotify".to_string(),
            description: "His Spotify. action search (query, kind track/playlist/artist/album), play (uri from a search, or query to play the best match, or playlist by his playlist's name; nothing resumes), pause, next, previous, volume (percent), now_playing (also for \"what's this song\": the song on his Spotify), devices, add (the playing song, or uri, to his playlist by name), create_playlist (name) and remove_from_playlist (playlist, uri), which wait for his tap. Playback needs Premium.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["search", "play", "pause", "next", "previous", "volume", "now_playing", "devices", "add", "create_playlist", "remove_from_playlist"]},
                    "query": {"type": "string"},
                    "kind": {"type": "string", "enum": ["track", "playlist", "artist", "album"]},
                    "uri": {"type": "string"},
                    "playlist": {"type": "string"},
                    "name": {"type": "string"},
                    "percent": {"type": "integer"},
                    "device_id": {"type": "string"},
                    "limit": {"type": "integer"}
                },
                "required": ["action"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let action = str_arg(&args, "action").to_lowercase();
        let out = match action.as_str() {
            "create_playlist" | "remove_from_playlist" => return self.carded(&action, &args, ctx).await,
            "search" => self.search(&args).await,
            "play" | "resume" => self.play(&args).await,
            "pause" => self.simple("PUT", "/me/player/pause", "Paused.").await,
            "next" | "skip" => self.simple("POST", "/me/player/next", "Skipped to the next song.").await,
            "previous" | "back" => self.simple("POST", "/me/player/previous", "Went back to the previous song.").await,
            "volume" => match args.get("percent").and_then(Value::as_i64) {
                Some(p) => {
                    let p = p.clamp(0, 100);
                    self.simple(
                        "PUT",
                        &format!("/me/player/volume?volume_percent={p}"),
                        &format!("Volume set to {p}%."),
                    )
                    .await
                }
                None => Err("error: give the volume in percent".to_string()),
            },
            "now_playing" | "current" => self.now_playing().await,
            "devices" => self.devices().await.map(|d| {
                if d.is_empty() {
                    return "No Spotify device is open. He opens Spotify on his phone, computer or speaker first."
                        .to_string();
                }
                let lines: Vec<String> = d
                    .iter()
                    .map(|x| {
                        let name = x.get("name").and_then(Value::as_str).unwrap_or("?");
                        let kind = x.get("type").and_then(Value::as_str).unwrap_or("");
                        let on = if x.get("is_active").and_then(Value::as_bool).unwrap_or(false) {
                            ", playing here"
                        } else {
                            ""
                        };
                        let id = x.get("id").and_then(Value::as_str).unwrap_or("");
                        format!("- {name} ({kind}{on}) [device_id {id}]")
                    })
                    .collect();
                format!("His Spotify devices:\n{}", lines.join("\n"))
            }),
            "add" => self.add(&args).await,
            other => Err(format!("error: unknown action '{other}'")),
        };
        Ok(match out {
            Ok(t) => ToolOutput::ok(t),
            Err(e) => ToolOutput::err(e),
        })
    }
}

#[cfg(test)]
#[path = "spotify_tests.rs"]
mod tests;
