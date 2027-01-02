use super::*;
use crate::tools::ApprovalRequest;
use std::net::IpAddr;
use std::sync::Mutex;
use stick_web::egress::{Egress, StaticResolver};
use stick_web::netpolicy::Policy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Cards(Mutex<Vec<ApprovalRequest>>);
#[async_trait]
impl ApprovalBroker for Cards {
    async fn ask_approval(&self, req: ApprovalRequest) -> Result<String, String> {
        self.0.lock().unwrap().push(req);
        Ok("Waiting on your tap on the approval card.".to_string())
    }
}

fn local_egress() -> Egress {
    let resolver = StaticResolver::new([("127.0.0.1", vec!["127.0.0.1".parse::<IpAddr>().unwrap()])]);
    Egress::new(Policy::default(), Arc::new(resolver))
}

type Log = Arc<Mutex<Vec<(String, String)>>>;

/// A stand-in for Spotify's Web API: his playlists Gym Mix and Chill, a song
/// playing on his laptop, and a search that finds lofi. With `premium` off,
/// playback answers the 403 Spotify gives a free account.
async fn stand_in(premium: bool) -> (String, Log) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else { return };
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = vec![0u8; 8192];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|h| {
                                h.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let first = text.lines().next().unwrap_or("").to_string();
                let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                seen.lock().unwrap().push((format!("{method} {path}"), body));
                let authed = text.contains("Bearer made-up-access");
                let (status, answer) = if path == "/api/token" {
                    (
                        200,
                        r#"{"access_token":"made-up-access-9","refresh_token":"made-up-refresh-9","expires_in":3600}"#
                            .to_string(),
                    )
                } else if !authed {
                    (401, r#"{"error":{"status":401,"message":"No token provided"}}"#.to_string())
                } else if path.starts_with("/search") && path.contains("type=track") {
                    (
                        200,
                        r#"{"tracks":{"items":[
                        {"name":"Rainy Study","uri":"spotify:track:lofi1","artists":[{"name":"Made Up Beats"}]},
                        {"name":"Night Desk","uri":"spotify:track:lofi2","artists":[{"name":"Other Made Up"}]}]}}"#
                            .to_string(),
                    )
                } else if path.starts_with("/me/player/play") || path == "/me/player/pause" || path == "/me/player/next"
                {
                    if premium {
                        (204, String::new())
                    } else {
                        (403, r#"{"error":{"status":403,"message":"Player command failed: Premium required","reason":"PREMIUM_REQUIRED"}}"#.to_string())
                    }
                } else if path == "/me/player" {
                    (
                        200,
                        r#"{"is_playing":true,"progress_ms":83000,"device":{"name":"Made Up Laptop"},
                        "item":{"name":"Rainy Study","uri":"spotify:track:lofi1","duration_ms":225000,
                        "artists":[{"name":"Made Up Beats"}],"album":{"name":"Quiet Hours"}}}"#
                            .to_string(),
                    )
                } else if path.starts_with("/me/playlists") {
                    (
                        200,
                        r#"{"items":[{"id":"plgym","name":"Gym Mix"},{"id":"plchill","name":"Chill"}],"next":null}"#
                            .to_string(),
                    )
                } else if path.starts_with("/playlists/") && method == "POST" {
                    (201, r#"{"snapshot_id":"s1"}"#.to_string())
                } else if path == "/me" {
                    (200, r#"{"id":"madeupuser"}"#.to_string())
                } else if path.starts_with("/users/") && method == "POST" {
                    (201, r#"{"id":"plnew"}"#.to_string())
                } else {
                    (404, r#"{"error":{"status":404,"message":"not here"}}"#.to_string())
                };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), log)
}

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("stick-spotify-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn connected(base: &str, d: &std::path::Path) -> Spotify {
    let sp = Spotify::new("made-up-client", d, local_egress()).with_bases(base, base);
    sp.set_token_for_test("made-up-access", "made-up-refresh", now() + 3600.0);
    sp
}

fn tool(sp: Spotify, cards: &Arc<Cards>) -> SpotifyTool {
    SpotifyTool::new(sp, Arc::new(ApprovalNonces::new()), Arc::clone(cards) as Arc<dyn ApprovalBroker>)
}

fn calls(log: &Log) -> Vec<(String, Value)> {
    log.lock().unwrap().iter().map(|(l, b)| (l.clone(), serde_json::from_str(b).unwrap_or(Value::Null))).collect()
}

#[tokio::test]
async fn with_no_client_id_he_is_told_what_to_set_and_where() {
    let d = dir("noid");
    let hooked = Arc::new(Mutex::new(0));
    let h = Arc::clone(&hooked);
    let t = SpotifyConnectTool::new(Spotify::new("", &d, local_egress()), Arc::new(move || *h.lock().unwrap() += 1));
    let ctx = ToolContext::front(d.clone(), 1, None, None);
    let out = t.call(json!({"action": "start"}), &ctx).await.unwrap();
    assert!(!out.ok, "{}", out.text);
    assert!(out.text.contains("STICK_SPOTIFY_CLIENT_ID") && out.text.contains("stick.env"), "{}", out.text);
    assert!(out.text.contains("developer.spotify.com"), "{}", out.text);
    assert_eq!(*hooked.lock().unwrap(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn the_sign_in_link_then_the_pasted_address_connects_and_the_tool_comes_on() {
    // the token trade itself is checked against a stand-in in the integration;
    // here the link goes to him and a wrong address connects nothing
    let d = dir("connect");
    let (base, _log) = stand_in(true).await;
    let hooked = Arc::new(Mutex::new(0));
    let h = Arc::clone(&hooked);
    let sp = Spotify::new("made-up-client", &d, local_egress()).with_bases(&base, &base);
    let t = SpotifyConnectTool::new(sp, Arc::new(move || *h.lock().unwrap() += 1));
    let ctx = ToolContext::front(d.clone(), 1, None, None);
    let out = t.call(json!({}), &ctx).await.unwrap();
    assert!(out.ok && out.text.contains(&format!("{base}/authorize?")), "{}", out.text);
    let bad = t
        .call(json!({"action": "finish", "address": "http://127.0.0.1:8977/callback?code=c&state=nope"}), &ctx)
        .await
        .unwrap();
    assert!(!bad.ok && bad.text.contains("another sign-in"), "{}", bad.text);
    assert_eq!(*hooked.lock().unwrap(), 0);
    // the address his browser landed on connects him, and the tool comes on
    let state = out.text.split("state=").nth(1).unwrap().split(['&', '\n', ' ']).next().unwrap().to_string();
    let good = t
        .call(json!({"action": "finish", "address": format!("http://127.0.0.1:8977/callback?code=made-up-code&state={state}")}), &ctx)
        .await
        .unwrap();
    assert!(good.ok && good.text.starts_with("Spotify is connected"), "{}", good.text);
    assert_eq!(*hooked.lock().unwrap(), 1);
    assert!(!good.text.contains("made-up-code"));
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn search_then_play_on_his_device() {
    let d = dir("play");
    let (base, log) = stand_in(true).await;
    let cards = Arc::new(Cards(Mutex::new(Vec::new())));
    let t = tool(connected(&base, &d), &cards);
    let ctx = ToolContext::front(d.clone(), 1, None, None);
    let found = t.call(json!({"action": "search", "query": "lofi"}), &ctx).await.unwrap();
    assert!(found.ok, "{}", found.text);
    assert!(found.text.contains("1. Rainy Study by Made Up Beats [spotify:track:lofi1]"), "{}", found.text);
    let played = t.call(json!({"action": "play", "uri": "spotify:track:lofi2"}), &ctx).await.unwrap();
    assert!(played.ok && played.text.starts_with("Playing "), "{}", played.text);
    let puts: Vec<(String, Value)> =
        calls(&log).into_iter().filter(|(l, _)| l.starts_with("PUT /me/player/play")).collect();
    assert_eq!(puts.last().unwrap().1, json!({"uris": ["spotify:track:lofi2"]}));
    // "play some lofi": the best match is played
    let some = t.call(json!({"action": "play", "query": "lofi"}), &ctx).await.unwrap();
    assert_eq!(some.text, "Playing Rainy Study by Made Up Beats.");
    let all = calls(&log);
    assert!(all.iter().any(|(l, _)| l.starts_with("GET /search?q=lofi&type=track&limit=1")), "{all:?}");
    assert_eq!(all.last().unwrap().1, json!({"uris": ["spotify:track:lofi1"]}));
    // a playlist of his by name is played as a whole
    let gym = t.call(json!({"action": "play", "playlist": "gym"}), &ctx).await.unwrap();
    assert_eq!(gym.text, "Playing Gym Mix.");
    assert_eq!(calls(&log).last().unwrap().1, json!({"context_uri": "spotify:playlist:plgym"}));
    for (action, said) in [("pause", "Paused."), ("next", "Skipped to the next song.")] {
        let out = t.call(json!({"action": action}), &ctx).await.unwrap();
        assert_eq!(out.text, said);
    }
    assert!(cards.0.lock().unwrap().is_empty(), "playing needs no card");
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn what_is_playing_is_said_with_the_song_the_artist_and_the_device() {
    let d = dir("now");
    let (base, _log) = stand_in(true).await;
    let cards = Arc::new(Cards(Mutex::new(Vec::new())));
    let t = tool(connected(&base, &d), &cards);
    let ctx = ToolContext::front(d.clone(), 1, None, None);
    let out = t.call(json!({"action": "now_playing"}), &ctx).await.unwrap();
    assert!(out.ok, "{}", out.text);
    assert!(
        out.text
            .starts_with("Now playing: Rainy Study by Made Up Beats (Quiet Hours), 1:23 of 3:45, on Made Up Laptop"),
        "{}",
        out.text
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_free_account_is_told_plainly_that_playback_needs_premium() {
    let d = dir("free");
    let (base, _log) = stand_in(false).await;
    let cards = Arc::new(Cards(Mutex::new(Vec::new())));
    let t = tool(connected(&base, &d), &cards);
    let ctx = ToolContext::front(d.clone(), 1, None, None);
    for args in [json!({"action": "play", "uri": "spotify:track:lofi1"}), json!({"action": "pause"})] {
        let out = t.call(args, &ctx).await.unwrap();
        assert!(!out.ok, "{}", out.text);
        assert!(out.text.contains("need Spotify Premium"), "{}", out.text);
    }
    // what he can still do works
    let now_on = t.call(json!({"action": "now_playing"}), &ctx).await.unwrap();
    assert!(now_on.ok, "{}", now_on.text);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn the_playing_song_goes_into_his_playlist_by_name() {
    let d = dir("add");
    let (base, log) = stand_in(true).await;
    let cards = Arc::new(Cards(Mutex::new(Vec::new())));
    let t = tool(connected(&base, &d), &cards);
    let ctx = ToolContext::front(d.clone(), 1, None, None);
    let out = t.call(json!({"action": "add", "playlist": "gym"}), &ctx).await.unwrap();
    assert_eq!(out.text, "Added Rainy Study by Made Up Beats to his playlist Gym Mix.");
    let posted = calls(&log).into_iter().find(|(l, _)| l.starts_with("POST /playlists/")).unwrap();
    assert_eq!(posted.0, "POST /playlists/plgym/tracks");
    assert_eq!(posted.1, json!({"uris": ["spotify:track:lofi1"]}));
    assert!(cards.0.lock().unwrap().is_empty(), "adding to a playlist needs no card");
    // a playlist he doesn't have is not made without asking
    let none = t.call(json!({"action": "add", "playlist": "Road Trip"}), &ctx).await.unwrap();
    assert!(!none.ok && none.text.contains("no playlist named"), "{}", none.text);
    assert!(!calls(&log).iter().any(|(l, _)| l.starts_with("POST /users/")));
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_new_playlist_waits_for_his_tap() {
    let d = dir("make");
    let (base, log) = stand_in(true).await;
    let cards = Arc::new(Cards(Mutex::new(Vec::new())));
    let t = tool(connected(&base, &d), &cards);
    let ctx = ToolContext::front(d.clone(), 1, None, None);
    let asked = t.call(json!({"action": "create_playlist", "name": "Road Trip"}), &ctx).await.unwrap();
    assert!(asked.text.contains("tap"), "{}", asked.text);
    assert!(!calls(&log).iter().any(|(l, _)| l.starts_with("POST /users/")), "nothing made before the tap");
    let card = cards.0.lock().unwrap().last().cloned().unwrap();
    assert_eq!(card.tool_name, "spotify");
    assert!(card.summary.contains("Road Trip"), "{}", card.summary);
    let made = t.call(card.args.clone(), &ctx).await.unwrap();
    assert_eq!(made.text, "Made his private playlist Road Trip.");
    let post = calls(&log).into_iter().find(|(l, _)| l.starts_with("POST /users/")).unwrap();
    assert_eq!(post.0, "POST /users/madeupuser/playlists");
    assert_eq!(post.1, json!({"name": "Road Trip", "public": false}));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn links_and_uris_are_both_taken() {
    assert_eq!(as_uri("spotify:track:abc").as_deref(), Some("spotify:track:abc"));
    assert_eq!(as_uri("https://open.spotify.com/intl-de/playlist/xyz?si=1").as_deref(), Some("spotify:playlist:xyz"));
    assert!(as_uri("https://example.com/track/abc").is_none());
}
