//! Text-to-speech planning, voice-vs-text policy, Devanagari-safe chunking,
//! and synthesis client mirroring `backend/stick/tts.py`.

use async_trait::async_trait;
use regex::Regex;
use serde_json::json;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyMode {
    Text,
    Voice,
    VoiceAndText,
}

#[derive(Debug, Clone)]
pub struct TtsConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub chunk_chars: usize,
    pub max_notes: usize,
    /// Where to look for programs that speak on this computer (Piper,
    /// espeak-ng, ffmpeg); the process's PATH when empty.
    pub path: String,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            api_key: String::new(),
            model: "tts-1".to_string(),
            chunk_chars: 600,
            max_notes: 3,
            path: String::new(),
        }
    }
}

/// The language of a note or a reply: "hi", "hinglish" or "en". Hinglish is
/// two or more romanized Hindi words that an English sentence does not carry.
pub fn detect_language(text: &str) -> &'static str {
    static WORDS: OnceLock<Regex> = OnceLock::new();
    let words = WORDS.get_or_init(|| {
        Regex::new(
            r"(?i)\b(hai|hain|nahi|nahin|haan|kya|kyun|kaise|kab|karna|karo|kar|kal|aaj|abhi|phir|baje|bhej|bata|batana|theek|thik|accha|acha|mera|meri|mujhe|tum|aap|yaar|bhai|chahiye|samajh|dena|dedo|de|raha|rahi|gaya|gayi|kuch|bahut|matlab|bhi|hoga|hogi|chalega|chalta)\b",
        )
        .expect("fixed pattern")
    });
    if text.chars().any(|c| ('\u{0900}'..='\u{097f}').contains(&c)) {
        return "hi";
    }
    let hits: HashSet<String> = words.find_iter(text).map(|m| m.as_str().to_lowercase()).collect();
    if hits.len() >= 2 {
        "hinglish"
    } else {
        "en"
    }
}

pub fn asks_for_voice(user_text: &str) -> bool {
    let low = user_text.to_ascii_lowercase();
    [
        "voice note",
        "voice reply",
        "reply in voice",
        "speak it",
        "say it out loud",
        "read it aloud",
        "audio reply",
        "send audio",
    ]
    .iter()
    .any(|p| low.contains(p))
}

pub fn is_ack(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase().trim_end_matches(['.', '!', '?']).to_string();
    matches!(low.as_str(), "ok" | "okay" | "done" | "got it" | "sure" | "on it" | "yes" | "no")
}

pub fn carries_copy(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("http://")
        || low.contains("https://")
        || low.contains("```")
        || text.lines().any(|l| {
            let t = l.trim();
            t.starts_with("- ") && t.contains(':')
        })
}

pub fn needs_text(text: &str) -> bool {
    carries_copy(text) || is_ack(text) || text.chars().count() > 1200
}

/// Ordered candidate TTS engines for `lang`. Ensures `engine()` matches `voice_plan("en")[0]`.
pub fn voice_plan(lang: &str, cfg: &TtsConfig) -> Vec<&'static str> {
    let _ = lang;
    let mut plan = Vec::new();
    if has_remote(cfg) {
        plan.push("remote");
    }
    if piper_model(cfg).is_some() && find(cfg, "piper").is_some() {
        plan.push("piper");
    }
    plan.push("espeak-ng");
    plan
}

fn has_remote(cfg: &TtsConfig) -> bool {
    !cfg.base_url.trim().is_empty() && !cfg.api_key.trim().is_empty()
}

/// A Piper voice: `tts_model` naming an .onnx file that is there.
fn piper_model(cfg: &TtsConfig) -> Option<&str> {
    let m = cfg.model.trim();
    (m.ends_with(".onnx") && std::path::Path::new(m).is_file()).then_some(m)
}

fn find(cfg: &TtsConfig, name: &str) -> Option<std::path::PathBuf> {
    let path = if cfg.path.is_empty() { std::env::var("PATH").unwrap_or_default() } else { cfg.path.clone() };
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// True when Stick can answer in voice: a speech service with a key, or
/// Piper or espeak-ng with ffmpeg on this computer.
pub fn can_speak(cfg: &TtsConfig) -> bool {
    has_remote(cfg)
        || (find(cfg, "ffmpeg").is_some()
            && ((piper_model(cfg).is_some() && find(cfg, "piper").is_some()) || find(cfg, "espeak-ng").is_some()))
}

/// Speech made on this computer, with no service and no key: Piper with his
/// chosen voice when there is one, otherwise espeak-ng (Hindi voice for Hindi),
/// then ffmpeg makes it an Opus voice note.
pub async fn synthesize_locally(cfg: &TtsConfig, text: &str) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncWriteExt;
    let ffmpeg = find(cfg, "ffmpeg").ok_or("speaking on this computer needs ffmpeg")?;
    let dir = std::env::temp_dir().join(format!(
        "stick-tts-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let wav = dir.join("say.wav");
    let ogg = dir.join("say.ogg");
    let result = async {
        let mut cmd = match (piper_model(cfg), find(cfg, "piper"), find(cfg, "espeak-ng")) {
            (Some(model), Some(piper), _) => {
                let mut c = tokio::process::Command::new(piper);
                c.arg("--model").arg(model).arg("--output_file").arg(&wav);
                c
            }
            (_, _, Some(espeak)) => {
                let mut c = tokio::process::Command::new(espeak);
                if detect_language(text) == "hi" {
                    c.args(["-v", "hi"]);
                }
                c.args(["-s", "160", "--stdin", "-w"]).arg(&wav);
                c
            }
            _ => return Err("speaking on this computer needs Piper or espeak-ng".to_string()),
        };
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("could not start the voice: {e}"))?;
        if let Some(mut w) = child.stdin.take() {
            let _ = w.write_all(text.as_bytes()).await;
            let _ = w.shutdown().await;
        }
        let ok = tokio::time::timeout(std::time::Duration::from_secs(120), child.wait()).await;
        if !matches!(ok, Ok(Ok(s)) if s.success()) || !wav.is_file() {
            return Err("the voice made no sound".to_string());
        }
        let conv = tokio::process::Command::new(ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
            .arg(&wav)
            .args(["-c:a", "libopus", "-b:a", "32k"])
            .arg(&ogg)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| e.to_string())?;
        if !conv.status.success() {
            return Err("ffmpeg could not make the voice note".to_string());
        }
        std::fs::read(&ogg).map_err(|e| e.to_string())
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

pub fn primary_engine(cfg: &TtsConfig) -> &'static str {
    voice_plan("en", cfg).first().copied().unwrap_or("none")
}

/// Policy matrix: returns whether the reply goes out as text, voice, or both.
pub fn policy(reply: &str, user_text: &str, user_sent_voice: bool) -> ReplyMode {
    let wanted = user_sent_voice || asks_for_voice(user_text);
    if !wanted {
        return ReplyMode::Text;
    }
    if is_ack(reply) {
        return ReplyMode::Text;
    }
    if needs_text(reply) {
        return ReplyMode::VoiceAndText;
    }
    ReplyMode::Voice
}

/// Keep letters, digits, basic punctuation, and Devanagari combining marks intact.
pub fn speakable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let is_deva = ('\u{0900}'..='\u{097f}').contains(&ch);
        if ch.is_alphanumeric()
            || is_deva
            || ch.is_whitespace()
            || matches!(ch, '.' | ',' | '!' | '?' | ';' | ':' | '\'' | '-' | '\u{0964}')
        {
            out.push(ch);
        } else if matches!(ch, '*' | '_' | '`' | '#' | '[' | ']') {
            // drop markdown syntax
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Split spoken text into chunks bounded by `max_chars` and `max_notes`.
pub fn chunks(text: &str, max_chars: usize, max_notes: usize) -> Vec<String> {
    let clean = speakable(text);
    if clean.is_empty() {
        return Vec::new();
    }
    let limit = max_chars.max(80);
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in clean.split_whitespace() {
        if cur.is_empty() {
            cur = word.to_string();
        } else if cur.chars().count() + 1 + word.chars().count() <= limit {
            cur.push(' ');
            cur.push_str(word);
        } else {
            out.push(std::mem::take(&mut cur));
            if out.len() >= max_notes.max(1) {
                return out;
            }
            cur = word.to_string();
        }
    }
    if !cur.is_empty() && out.len() < max_notes.max(1) {
        out.push(cur);
    }
    out
}

#[async_trait]
pub trait TtsTransport: Send + Sync {
    async fn post_speech(
        &self,
        url: &str,
        bearer_key: &str,
        model: &str,
        voice: &str,
        input: &str,
    ) -> Result<(u16, Vec<u8>), String>;
}

pub struct ReqwestTtsTransport {
    client: reqwest::Client,
}

impl ReqwestTtsTransport {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }
}

impl Default for ReqwestTtsTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TtsTransport for ReqwestTtsTransport {
    async fn post_speech(
        &self,
        url: &str,
        bearer_key: &str,
        model: &str,
        voice: &str,
        input: &str,
    ) -> Result<(u16, Vec<u8>), String> {
        let payload = json!({
            "model": model,
            "voice": voice,
            "input": input,
            "response_format": "opus"
        });
        let resp = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {bearer_key}"))
            .json(&payload)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
        Ok((status, bytes))
    }
}

pub async fn synthesize(
    cfg: &TtsConfig,
    transport: &dyn TtsTransport,
    text: &str,
    voice: &str,
) -> Result<Vec<u8>, String> {
    let spoken = speakable(text);
    if spoken.is_empty() {
        return Err("nothing speakable to synthesize".to_string());
    }
    if !has_remote(cfg) {
        return synthesize_locally(cfg, &spoken).await;
    }
    let url = format!("{}/audio/speech", cfg.base_url.trim_end_matches('/'));
    let (status, bytes) = transport.post_speech(&url, &cfg.api_key, &cfg.model, voice, &spoken).await?;
    if !(200..300).contains(&status) {
        return Err(format!("TTS endpoint returned HTTP {status}"));
    }
    if bytes.is_empty() {
        return Err("TTS endpoint returned empty audio".to_string());
    }
    Ok(bytes)
}

#[cfg(test)]
mod local_voice_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A folder with a stand-in espeak-ng (it makes a tone with ffmpeg and
    /// notes how it was called) and a link to the real ffmpeg.
    fn rig(tag: &str) -> Option<(std::path::PathBuf, TtsConfig)> {
        let ffmpeg = std::env::split_paths(&std::env::var("PATH").unwrap_or_default())
            .map(|d| d.join("ffmpeg"))
            .find(|p| p.is_file())?;
        let dir = std::env::temp_dir().join(format!("stick-local-voice-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&ffmpeg, dir.join("ffmpeg")).unwrap();
        let espeak = dir.join("espeak-ng");
        std::fs::write(&espeak, format!("#!/bin/sh\necho \"$@\" > {d}/args.txt\ncat > {d}/said.txt\nwhile [ $# -gt 0 ]; do [ \"$1\" = -w ] && out=\"$2\"; shift; done\n{f} -nostdin -loglevel error -y -f lavfi -i sine=duration=0.5 \"$out\"\n", d = dir.display(), f = ffmpeg.display())).unwrap();
        std::fs::set_permissions(&espeak, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = TtsConfig { path: dir.to_string_lossy().into(), ..TtsConfig::default() };
        Some((dir, cfg))
    }

    #[tokio::test]
    async fn a_reply_is_spoken_on_this_computer_with_no_service_or_key() {
        let Some((dir, cfg)) = rig("en") else {
            eprintln!("skipped: ffmpeg is not installed");
            return;
        };
        assert!(can_speak(&cfg));
        assert_eq!(primary_engine(&cfg), "espeak-ng");
        let audio = synthesize(&cfg, &ReqwestTtsTransport::new(), "I will call Ravi at seven.", "alloy").await.unwrap();
        assert_eq!(&audio[..4], b"OggS", "a voice note, not raw audio");
        assert_eq!(std::fs::read_to_string(dir.join("said.txt")).unwrap(), "I will call Ravi at seven.");
        assert!(!std::fs::read_to_string(dir.join("args.txt")).unwrap().contains("-v hi"));
        let _ = synthesize(&cfg, &ReqwestTtsTransport::new(), "नमस्ते, मैं सात बजे फ़ोन करूँगा।", "alloy").await.unwrap();
        assert!(std::fs::read_to_string(dir.join("args.txt")).unwrap().contains("-v hi"), "Hindi gets the Hindi voice");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_no_voice_program_and_no_service_it_cannot_speak() {
        let dir = std::env::temp_dir().join(format!("stick-no-voice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = TtsConfig { path: dir.to_string_lossy().into(), ..TtsConfig::default() };
        assert!(!can_speak(&cfg));
        let with_service = TtsConfig { base_url: "https://tts.example/v1".into(), api_key: "k".into(), ..cfg };
        assert!(can_speak(&with_service));
    }
}
