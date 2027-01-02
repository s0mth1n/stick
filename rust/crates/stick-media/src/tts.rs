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

/// The language of a note or a reply, as a short code: "hi", "hinglish",
/// "en", or another language told by its script (Tamil "ta", Telugu "te",
/// Bengali "bn", Marathi "mr", Kannada "kn", Malayalam "ml", Gujarati "gu",
/// Punjabi "pa", Odia "or", Urdu "ur", Arabic "ar", Persian "fa", Hebrew "he",
/// Thai "th", Chinese "zh", Japanese "ja", Korean "ko", Russian "ru",
/// Ukrainian "uk", Greek "el") or, in the Latin script, by its common words
/// (French "fr", Spanish "es", German "de", Italian "it", Portuguese "pt",
/// Dutch "nl"). Hinglish is two or more romanized Hindi words that an English
/// sentence does not carry.
pub fn detect_language(text: &str) -> &'static str {
    if let Some(lang) = script_language(text) {
        return lang;
    }
    latin_language(text)
}

/// The language a non-Latin script says, when that script carries the text.
fn script_language(text: &str) -> Option<&'static str> {
    let mut counts: std::collections::HashMap<&'static str, usize> = std::collections::HashMap::new();
    let mut latin = 0usize;
    let mut kana = false;
    for c in text.chars() {
        let u = c as u32;
        let script = match u {
            0x0900..=0x097F => "deva",
            0x0980..=0x09FF => "bn",
            0x0A00..=0x0A7F => "pa",
            0x0A80..=0x0AFF => "gu",
            0x0B00..=0x0B7F => "or",
            0x0B80..=0x0BFF => "ta",
            0x0C00..=0x0C7F => "te",
            0x0C80..=0x0CFF => "kn",
            0x0D00..=0x0D7F => "ml",
            0x0D80..=0x0DFF => "si",
            0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => "arab",
            0x0590..=0x05FF => "he",
            0x0E00..=0x0E7F => "th",
            0x3040..=0x30FF => {
                kana = true;
                "cjk"
            }
            0x3400..=0x4DBF | 0x4E00..=0x9FFF => "cjk",
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => "ko",
            0x0400..=0x04FF => "cyrl",
            0x0370..=0x03FF => "el",
            _ => {
                if c.is_ascii_alphabetic() {
                    latin += 1;
                }
                continue;
            }
        };
        *counts.entry(script).or_default() += 1;
    }
    let (&script, &n) = counts.iter().max_by_key(|(k, n)| (**n, **k))?;
    // A word or two of another script in a long English reply is a quote.
    if n * 4 < latin {
        return None;
    }
    Some(match script {
        "deva" => devanagari_language(text),
        "arab" => {
            // Letters only Urdu uses, then those Persian adds to Arabic.
            if text.chars().any(|c| matches!(c, '\u{0679}' | '\u{0688}' | '\u{0691}' | '\u{06BA}' | '\u{06D2}')) {
                "ur"
            } else if text.chars().any(|c| matches!(c, '\u{067E}' | '\u{0686}' | '\u{0698}' | '\u{06AF}')) {
                "fa"
            } else {
                "ar"
            }
        }
        "cjk" if kana => "ja",
        "cjk" => "zh",
        "cyrl" if text.chars().any(|c| matches!(c, 'і' | 'ї' | 'є' | 'ґ' | 'І' | 'Ї' | 'Є' | 'Ґ')) => "uk",
        "cyrl" => "ru",
        other => other,
    })
}

/// Hindi or Marathi, which share the Devanagari script, by their common words.
fn devanagari_language(text: &str) -> &'static str {
    const MARATHI: &[&str] =
        &["आहे", "आहेत", "आणि", "नाही", "मला", "तुला", "आम्ही", "तुम्ही", "झाला", "झाली", "केले", "येथे", "होता", "आता"];
    const HINDI: &[&str] = &["है", "हैं", "और", "में", "नहीं", "का", "की", "के", "मैं", "आप", "यह", "था", "अब"];
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric() && !is_script_mark(c)).collect();
    let mr = words.iter().filter(|w| MARATHI.contains(w)).count();
    let hi = words.iter().filter(|w| HINDI.contains(w)).count();
    if mr > hi {
        "mr"
    } else {
        "hi"
    }
}

/// A Latin-script text: one of the main European languages by its common
/// words, Hinglish, or English.
fn latin_language(text: &str) -> &'static str {
    static WORDS: OnceLock<Regex> = OnceLock::new();
    let words = WORDS.get_or_init(|| {
        Regex::new(
            r"(?i)\b(hai|hain|nahi|nahin|haan|kya|kyun|kaise|kab|karna|karo|kar|kal|aaj|abhi|phir|baje|bhej|bata|batana|theek|thik|accha|acha|mera|meri|mujhe|tum|aap|yaar|bhai|chahiye|samajh|dena|dedo|de|raha|rahi|gaya|gayi|kuch|bahut|matlab|bhi|hoga|hogi|chalega|chalta)\b",
        )
        .expect("fixed pattern")
    });
    const STOP: &[(&str, &[&str])] = &[
        (
            "en",
            &[
                "the", "and", "is", "are", "you", "to", "of", "it", "that", "for", "in", "with", "this", "will", "i",
                "a",
            ],
        ),
        (
            "fr",
            &[
                "le", "la", "les", "est", "et", "je", "vous", "nous", "une", "des", "pas", "pour", "avec", "dans",
                "qui", "sur", "mais", "très", "bonjour", "merci", "oui", "c'est", "il", "elle",
            ],
        ),
        (
            "es",
            &[
                "el", "los", "las", "es", "y", "yo", "usted", "una", "por", "para", "con", "pero", "muy", "qué",
                "está", "hola", "gracias", "sí", "del", "como", "tu", "mañana",
            ],
        ),
        (
            "de",
            &[
                "der", "die", "das", "und", "ist", "ich", "nicht", "ein", "eine", "mit", "für", "auf", "sie", "wir",
                "zu", "auch", "danke", "ja", "bitte", "guten", "morgen", "heute", "du",
            ],
        ),
        (
            "it",
            &[
                "il", "lo", "gli", "è", "sono", "non", "una", "per", "con", "che", "della", "ciao", "grazie", "molto",
                "questo", "domani", "oggi",
            ],
        ),
        (
            "pt",
            &[
                "os", "é", "eu", "você", "não", "uma", "para", "com", "muito", "obrigado", "obrigada", "olá", "está",
                "amanhã", "hoje", "do", "da",
            ],
        ),
        (
            "nl",
            &[
                "het", "een", "en", "is", "ik", "niet", "van", "voor", "met", "dat", "wij", "dank", "hallo", "ook",
                "morgen", "vandaag",
            ],
        ),
    ];
    let lower = text.to_lowercase();
    let tokens: HashSet<&str> =
        lower.split(|c: char| !(c.is_alphabetic() || c == '\'')).filter(|w| !w.is_empty()).collect();
    let score = |list: &[&str]| list.iter().filter(|w| tokens.contains(*w)).count();
    let en = score(STOP[0].1);
    let hinglish: HashSet<String> = words.find_iter(text).map(|m| m.as_str().to_lowercase()).collect();
    let mut best = ("en", en);
    if hinglish.len() >= 2 && hinglish.len() > en {
        best = ("hinglish", hinglish.len());
    }
    for (lang, list) in &STOP[1..] {
        let n = score(list);
        if n >= 2 && n > en && n > best.1 {
            best = (lang, n);
        }
    }
    best.0
}

/// The language's name, for a line to him.
pub fn language_name(code: &str) -> &'static str {
    match code {
        "hi" => "Hindi",
        "hinglish" => "Hinglish",
        "en" => "English",
        "ta" => "Tamil",
        "te" => "Telugu",
        "bn" => "Bengali",
        "mr" => "Marathi",
        "kn" => "Kannada",
        "ml" => "Malayalam",
        "gu" => "Gujarati",
        "pa" => "Punjabi",
        "or" => "Odia",
        "si" => "Sinhala",
        "ur" => "Urdu",
        "ar" => "Arabic",
        "fa" => "Persian",
        "he" => "Hebrew",
        "th" => "Thai",
        "zh" => "Chinese",
        "ja" => "Japanese",
        "ko" => "Korean",
        "ru" => "Russian",
        "uk" => "Ukrainian",
        "el" => "Greek",
        "fr" => "French",
        "es" => "Spanish",
        "de" => "German",
        "it" => "Italian",
        "pt" => "Portuguese",
        "nl" => "Dutch",
        _ => "that language's",
    }
}

/// espeak-ng's voice for a language, from the voices it ships with; "" is its
/// default English voice. `None` when it has none for that language.
pub fn espeak_voice(lang: &str) -> Option<&'static str> {
    Some(match lang {
        "en" | "hinglish" => "",
        "hi" => "hi",
        "ta" => "ta",
        "te" => "te",
        "bn" => "bn",
        "mr" => "mr",
        "kn" => "kn",
        "ml" => "ml",
        "gu" => "gu",
        "pa" => "pa",
        "or" => "or",
        "si" => "si",
        "ur" => "ur",
        "ar" => "ar",
        "fa" => "fa",
        "he" => "he",
        "zh" => "cmn",
        "ja" => "ja",
        "ko" => "ko",
        "ru" => "ru",
        "uk" => "uk",
        "el" => "el",
        "fr" => "fr",
        "es" => "es",
        "de" => "de",
        "it" => "it",
        "pt" => "pt",
        "nl" => "nl",
        _ => return None,
    })
}

/// The language of a Piper voice, from its file name (`ta_IN-...onnx`,
/// `fr_FR-siwis-medium.onnx`); English when the name does not say.
fn piper_language(model: &str) -> String {
    let file = std::path::Path::new(model).file_name().and_then(|f| f.to_str()).unwrap_or("");
    let head: String = file.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_lowercase();
    let next = file.chars().nth(head.len());
    if (head.len() == 2 || head.len() == 3) && matches!(next, Some('_') | Some('-')) {
        head
    } else {
        "en".to_string()
    }
}

/// Which voice reads a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Voice {
    /// The speech service, whose voices read the languages its model knows.
    Remote,
    /// His Piper voice, when it is in the reply's language.
    Piper(String),
    /// espeak-ng with this voice ("" for its English one).
    Espeak(&'static str),
}

/// The voice for a reply in `lang`, or the line to tell him when none here
/// speaks it, so a Tamil reply is never read out by an English voice.
pub fn voice_for(cfg: &TtsConfig, lang: &str) -> Result<Voice, String> {
    if has_remote(cfg) {
        return Ok(Voice::Remote);
    }
    let spoken_as = if lang == "hinglish" { "en" } else { lang };
    if let (Some(model), Some(_)) = (piper_model(cfg), find(cfg, "piper")) {
        if piper_language(model) == spoken_as {
            return Ok(Voice::Piper(model.to_string()));
        }
    }
    if find(cfg, "espeak-ng").is_some() {
        if let Some(v) = espeak_voice(lang) {
            return Ok(Voice::Espeak(v));
        }
    }
    Err(format!("(No {} voice is set up here, so this reply is text only.)", language_name(lang)))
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
        if piper_model(cfg).is_none() && find(cfg, "espeak-ng").is_none() {
            return Err("speaking on this computer needs Piper or espeak-ng".to_string());
        }
        let mut cmd = match voice_for(cfg, detect_language(text))? {
            Voice::Piper(model) => {
                let mut c = tokio::process::Command::new(find(cfg, "piper").ok_or("Piper is gone")?);
                c.arg("--model").arg(model).arg("--output_file").arg(&wav);
                c
            }
            Voice::Espeak(voice) => {
                let mut c = tokio::process::Command::new(find(cfg, "espeak-ng").ok_or("espeak-ng is gone")?);
                if !voice.is_empty() {
                    c.args(["-v", voice]);
                }
                c.args(["-s", "160", "--stdin", "-w"]).arg(&wav);
                c
            }
            Voice::Remote => return Err("the speech service is not used on this computer".to_string()),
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
        if ch.is_alphanumeric()
            || is_script_mark(ch)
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

/// The vowel signs and other marks of the scripts Stick speaks (Indic,
/// Arabic, Hebrew, Thai and the accents of the Latin ones), which are not
/// letters on their own but are part of the word.
fn is_script_mark(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036F | 0x0590..=0x06FF | 0x0900..=0x0DFF | 0x0E00..=0x0E7F | 0x3099..=0x309C)
        || ch == '\u{0964}'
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
        let _ = synthesize(&cfg, &ReqwestTtsTransport::new(), "நாளை காலை ஏழு மணிக்கு அழைக்கிறேன்.", "alloy").await.unwrap();
        assert!(std::fs::read_to_string(dir.join("args.txt")).unwrap().contains("-v ta"), "Tamil gets the Tamil voice");
        assert_eq!(std::fs::read_to_string(dir.join("said.txt")).unwrap(), "நாளை காலை ஏழு மணிக்கு அழைக்கிறேன்.");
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

#[cfg(test)]
mod language_tests {
    use super::*;

    #[test]
    fn the_language_is_told_by_its_script_and_common_words() {
        for (text, lang) in [
            ("நாளை காலை ஏழு மணிக்கு அழைக்கிறேன்.", "ta"),
            ("రేపు ఉదయం ఏడు గంటలకు కాల్ చేస్తాను.", "te"),
            ("আমি কাল সকালে ফোন করব।", "bn"),
            ("मी उद्या सकाळी फोन करणार आहे आणि नंतर भेटू.", "mr"),
            ("मैं कल सुबह फ़ोन करूँगा और फिर मिलेंगे।", "hi"),
            ("ನಾಳೆ ಬೆಳಿಗ್ಗೆ ಕರೆ ಮಾಡುತ್ತೇನೆ.", "kn"),
            ("നാളെ രാവിലെ വിളിക്കാം.", "ml"),
            ("હું કાલે સવારે ફોન કરીશ.", "gu"),
            ("ਮੈਂ ਕੱਲ੍ਹ ਸਵੇਰੇ ਫ਼ੋਨ ਕਰਾਂਗਾ।", "pa"),
            ("میں کل صبح فون کروں گا۔ ٹھیک ہے", "ur"),
            ("سأتصل بك غدا صباحا", "ar"),
            ("明日の朝に電話します。", "ja"),
            ("我明天早上给你打电话。", "zh"),
            ("내일 아침에 전화할게요.", "ko"),
            ("Я позвоню тебе завтра утром.", "ru"),
            ("Θα σε πάρω τηλέφωνο αύριο το πρωί.", "el"),
            ("Je vous appelle demain matin, c'est pour la réunion.", "fr"),
            ("Te llamo mañana por la mañana para la reunión, gracias.", "es"),
            ("Ich rufe dich morgen früh an, danke und bis dann.", "de"),
            ("kal subah call karna hai bhai", "hinglish"),
            ("I will call you tomorrow morning about the meeting.", "en"),
        ] {
            assert_eq!(detect_language(text), lang, "{text}");
        }
        // one quoted word of Tamil in a long English reply is still English
        assert_eq!(
            detect_language("The word you asked about is வணக்கம், and it is how people greet each other in the south."),
            "en"
        );
    }

    fn folder(tag: &str, files: &[&str]) -> (std::path::PathBuf, TtsConfig) {
        let dir = std::env::temp_dir().join(format!("stick-voices-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in files {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let cfg = TtsConfig { path: dir.to_string_lossy().into(), ..TtsConfig::default() };
        (dir, cfg)
    }

    #[test]
    fn tamil_and_french_get_their_own_voices() {
        let (dir, cfg) = folder("espeak", &["espeak-ng"]);
        assert_eq!(voice_for(&cfg, detect_language("நாளை காலை அழைக்கிறேன்.")), Ok(Voice::Espeak("ta")));
        assert_eq!(
            voice_for(&cfg, detect_language("Je vous appelle demain, c'est pour la réunion.")),
            Ok(Voice::Espeak("fr"))
        );
        assert_eq!(voice_for(&cfg, "en"), Ok(Voice::Espeak("")));
        // his Piper voice reads its own language and leaves the rest to espeak-ng
        let model = dir.join("fr_FR-siwis-medium.onnx");
        std::fs::write(&model, "").unwrap();
        std::fs::write(dir.join("piper"), "").unwrap();
        let with_piper = TtsConfig { model: model.to_string_lossy().into(), ..cfg.clone() };
        assert_eq!(voice_for(&with_piper, "fr"), Ok(Voice::Piper(model.to_string_lossy().into())));
        assert_eq!(voice_for(&with_piper, "ta"), Ok(Voice::Espeak("ta")));
        // a speech service reads any language
        let remote = TtsConfig { base_url: "https://tts.example/v1".into(), api_key: "k".into(), ..cfg };
        assert_eq!(voice_for(&remote, "ta"), Ok(Voice::Remote));
        let _ = std::fs::remove_dir_all(&dir);
        // the vowel signs of a script survive being made speakable
        assert_eq!(speakable("வணக்கம் *நாளை*"), "வணக்கம் நாளை", "the Tamil virama is kept");
        assert_eq!(speakable("میں ٹھیک ہوں"), "میں ٹھیک ہوں");
    }

    #[test]
    fn with_no_voice_for_the_language_it_says_so_instead_of_reading_it_in_english() {
        let (dir, cfg) = folder("piper-en", &["piper"]);
        let model = dir.join("en_US-lessac-medium.onnx");
        std::fs::write(&model, "").unwrap();
        let cfg = TtsConfig { model: model.to_string_lossy().into(), ..cfg };
        assert_eq!(voice_for(&cfg, "en"), Ok(Voice::Piper(model.to_string_lossy().into())));
        let said = voice_for(&cfg, detect_language("நாளை காலை அழைக்கிறேன்.")).unwrap_err();
        assert_eq!(said, "(No Tamil voice is set up here, so this reply is text only.)");
        // espeak-ng has no Thai voice
        let (dir2, espeak) = folder("espeak-th", &["espeak-ng"]);
        assert!(voice_for(&espeak, detect_language("พรุ่งนี้เช้าจะโทรหา")).unwrap_err().contains("No Thai voice"));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }
}
