//! Speech-to-text (ASR) with retries on transient errors only, upload caps,
//! Hinglish prompt hints, noise filtering, OggS page-boundary splitting, and
//! seam deduplication mirroring `backend/stick/asr.py`.

use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

pub const DEFAULT_HINGLISH_PROMPT: &str =
    "Transcribe accurately in natural English or Hinglish (Roman or Devanagari as spoken).";
pub const RETRY_DELAYS_S: [u64; 3] = [1, 2, 4];

#[derive(Debug, Clone)]
pub struct AsrProvider {
    pub name: &'static str,
    pub url: &'static str,
    pub key_env: &'static str,
    pub model: &'static str,
}

pub const PROVIDERS: &[AsrProvider] = &[
    AsrProvider {
        name: "groq",
        url: "https://api.groq.com/openai/v1/audio/transcriptions",
        key_env: "GROQ_API_KEY",
        model: "whisper-large-v3-turbo",
    },
    AsrProvider {
        name: "openai",
        url: "https://api.openai.com/v1/audio/transcriptions",
        key_env: "OPENAI_API_KEY",
        model: "whisper-1",
    },
];

#[derive(Debug, Clone)]
pub struct AsrConfig {
    pub engine: String,
    /// His own server's transcription address; used before any cloud one.
    pub url: String,
    pub model: String,
    pub language: String,
    pub prompt: String,
    pub max_mb: u64,
    pub max_seconds: u64,
    pub env: HashMap<String, String>,
}

impl Default for AsrConfig {
    fn default() -> Self {
        Self {
            engine: String::new(),
            url: String::new(),
            model: String::new(),
            language: String::new(),
            prompt: DEFAULT_HINGLISH_PROMPT.to_string(),
            max_mb: 25,
            max_seconds: LONGEST_RECORDING_S,
            env: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AsrHttpResponse {
    pub status: u16,
    pub body: String,
}

#[async_trait]
pub trait AsrTransport: Send + Sync {
    async fn post_audio(
        &self,
        url: &str,
        bearer_key: &str,
        model: &str,
        filename: &str,
        mime: &str,
        audio: Vec<u8>,
        language: &str,
        prompt: &str,
        verbose: bool,
    ) -> Result<AsrHttpResponse, String>;
}

/// Production multipart uploader built without adding the `reqwest/multipart` feature.
pub struct ReqwestAsrTransport {
    client: reqwest::Client,
}

impl ReqwestAsrTransport {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }
}

impl Default for ReqwestAsrTransport {
    fn default() -> Self {
        Self::new()
    }
}

fn push_field(body: &mut Vec<u8>, boundary: &str, name: &str, val: &str) {
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n").as_bytes(),
    );
}

#[async_trait]
impl AsrTransport for ReqwestAsrTransport {
    async fn post_audio(
        &self,
        url: &str,
        bearer_key: &str,
        model: &str,
        filename: &str,
        mime: &str,
        audio: Vec<u8>,
        language: &str,
        prompt: &str,
        verbose: bool,
    ) -> Result<AsrHttpResponse, String> {
        let boundary = "----StickAsrBoundary7MA4YWxkTrZu0gW";
        let mut body = Vec::with_capacity(audio.len() + 1024);
        push_field(&mut body, boundary, "model", model);
        if !language.is_empty() {
            push_field(&mut body, boundary, "language", language);
        }
        if !prompt.is_empty() {
            push_field(&mut body, boundary, "prompt", prompt);
        }
        if verbose {
            push_field(&mut body, boundary, "response_format", "verbose_json");
        }
        let safe_name = filename.replace(['"', '\r', '\n'], "_");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{safe_name}\"\r\nContent-Type: {mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&audio);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let resp = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {bearer_key}"))
            .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
            .body(body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        Ok(AsrHttpResponse { status, body: text })
    }
}

pub fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "ogg" | "oga" | "opus" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" | "mp4" => "audio/mp4",
        "webm" => "audio/webm",
        "flac" => "audio/flac",
        _ => "application/octet-stream",
    }
}

pub fn looks_like_noise(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase().trim_matches(|c: char| !c.is_alphanumeric() && c != ' ').to_string();
    if low.is_empty() {
        return true;
    }
    matches!(
        low.as_str(),
        "thank you"
            | "thanks for watching"
            | "thank you for watching"
            | "subtitles by the amara org community"
            | "mbc"
            | "you"
            | "bye"
            | "music"
            | "applause"
            | "silence"
    )
}

/// The tokens a misheard note gets wrong: a time, an amount, a name. Empty
/// means nothing in it can be misread into the wrong action.
pub fn words_that_matter(text: &str) -> Vec<String> {
    static RULES: std::sync::OnceLock<[regex::Regex; 3]> = std::sync::OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            r"(?i)\b\d{1,2}[:.]\d{2}\b|\b\d{1,2}\s?(?:am|pm)\b|\b\d{1,2}\s?(?:baje|bajkar)\b",
            r"(?i)(?:rs\.?|inr|\x{20b9}|\$)\s?\d[\d,]*|\b\d[\d,]*\s?(?:rupees?|rupaye|crore|lakh|thousand|hundred)\b",
            r"\b[A-Z][a-z]{2,}\b",
        ]
        .map(|p| stick_safety::re::new(p).expect("fixed pattern"))
    });
    const NOT_NAMES: &str = "the and for with that this from have will your you what when where which remind call send tomorrow today please done yes but not";
    let mut out: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, rule) in rules.iter().enumerate() {
        for found in rule.find_iter(text) {
            let word = found.as_str().trim();
            let low = word.to_lowercase();
            if (i < 2 || !NOT_NAMES.split(' ').any(|n| n == low)) && seen.insert(low) {
                out.push(word.to_string());
            }
        }
    }
    if text.chars().any(|c| ('\u{0900}'..='\u{097f}').contains(&c)) {
        out.push("hindi".to_string());
    }
    out
}

/// Split raw Ogg bytes into individual `OggS` page slices.
pub fn ogg_pages(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 27 <= data.len() && &data[pos..pos + 4] == b"OggS" {
        let segs = data[pos + 26] as usize;
        let table_end = pos + 27 + segs;
        if table_end > data.len() {
            break;
        }
        let body_len: usize = data[pos + 27..table_end].iter().map(|&b| b as usize).sum();
        let page_end = table_end + body_len;
        if page_end > data.len() {
            break;
        }
        out.push(&data[pos..page_end]);
        pos = page_end;
    }
    out
}

/// Group OggS pages into chunks up to `max_bytes`, preserving BOS/header pages
/// on each piece so every chunk stays playable/transcribable.
pub fn split_ogg(data: &[u8], max_bytes: usize) -> Vec<Vec<u8>> {
    let pages = ogg_pages(data);
    if pages.is_empty() || data.len() <= max_bytes {
        return vec![data.to_vec()];
    }
    let header_count = pages.len().min(2);
    let mut headers = Vec::new();
    for p in &pages[..header_count] {
        headers.extend_from_slice(p);
    }
    let mut pieces = Vec::new();
    let mut cur = headers.clone();
    for p in &pages[header_count..] {
        if cur.len() > headers.len() && cur.len() + p.len() > max_bytes {
            pieces.push(cur);
            cur = headers.clone();
        }
        cur.extend_from_slice(p);
    }
    if cur.len() > headers.len() {
        pieces.push(cur);
    }
    if pieces.is_empty() {
        vec![data.to_vec()]
    } else {
        pieces
    }
}

/// Deduplicate overlapping word seams when joining chunk transcripts.
pub fn join_seams(parts: &[String]) -> String {
    let mut out_words: Vec<String> = Vec::new();
    for part in parts {
        let words: Vec<String> = part.split_whitespace().map(ToString::to_string).collect();
        if words.is_empty() {
            continue;
        }
        let max_ov = out_words.len().min(words.len()).min(12);
        let mut overlap = 0usize;
        for k in (1..=max_ov).rev() {
            let tail = &out_words[out_words.len() - k..];
            let head = &words[..k];
            let eq = tail.iter().zip(head.iter()).all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase());
            if eq {
                overlap = k;
                break;
            }
        }
        out_words.extend_from_slice(&words[overlap..]);
    }
    out_words.join(" ")
}

fn is_transient_status(status: u16) -> bool {
    status == 408 || status == 429 || (500..600).contains(&status)
}

/// Where a note goes: his own server when one is set, else the first cloud
/// service with a key.
#[derive(Debug, Clone)]
pub struct AsrTarget {
    pub name: String,
    pub url: String,
    pub model: String,
    pub key: String,
}

pub fn resolve_target(cfg: &AsrConfig) -> Option<AsrTarget> {
    let url = cfg.url.trim();
    if url.starts_with("http://") || url.starts_with("https://") {
        let url = if url.ends_with("/audio/transcriptions") {
            url.to_string()
        } else {
            format!("{}/audio/transcriptions", url.trim_end_matches('/'))
        };
        let model = if cfg.model.trim().is_empty() { "whisper-1".to_string() } else { cfg.model.trim().to_string() };
        let key = cfg.env.get("STICK_ASR_KEY").cloned().unwrap_or_default();
        return Some(AsrTarget { name: "own".to_string(), url, model, key });
    }
    resolve_provider(cfg).map(|(p, key)| AsrTarget {
        name: p.name.to_string(),
        url: p.url.to_string(),
        model: p.model.to_string(),
        key,
    })
}

/// True when Stick has some way to hear a voice note: on this computer, his
/// own server, or a cloud service with a key.
pub fn can_hear(cfg: &AsrConfig) -> bool {
    cfg.engine.trim().eq_ignore_ascii_case("local") || resolve_target(cfg).is_some()
}

pub fn resolve_provider(cfg: &AsrConfig) -> Option<(&'static AsrProvider, String)> {
    let want = cfg.engine.trim().to_ascii_lowercase();
    for p in PROVIDERS {
        if !want.is_empty() && p.name != want {
            continue;
        }
        if let Some(k) = cfg.env.get(p.key_env) {
            if !k.trim().is_empty() {
                return Some((p, k.trim().to_string()));
            }
        }
        if let Ok(k) = std::env::var(p.key_env) {
            if !k.trim().is_empty() {
                return Some((p, k.trim().to_string()));
            }
        }
    }
    None
}

/// Transcribe raw audio bytes with size cap and retry policy (3 retries, 1/2/4s
/// backoff on 408/429/5xx/transport ONLY; never retries other 4xx errors).
/// Above this one upload loses words; cut into pieces of this length.
pub const SPLIT_AFTER_S: f64 = 120.0;
pub const SPLIT_PIECE_S: f64 = 60.0;
/// The length of each piece ffmpeg cuts, and how far each runs into the
/// next, so a word cut at a seam is heard whole in one of the two. The
/// repeated words are taken out again when the pieces are joined.
pub const FFMPEG_PIECE_S: f64 = 75.0;
pub const PIECE_OVERLAP_S: f64 = 2.0;
/// The longest recording taken: a long lecture or a meeting.
pub const LONGEST_RECORDING_S: u64 = 3 * 3600;
/// The largest recording file taken. Each piece sent to be heard is still
/// held to `max_mb`.
pub const LARGEST_RECORDING_MB: u64 = 500;
/// With no length known, a file bigger than this is taken to run past
/// `SPLIT_AFTER_S` (about two minutes of phone-quality speech).
pub const UNKNOWN_LONG_BYTES: usize = 2 * 1024 * 1024;

/// What a recording came to: its words, how many pieces it was heard in and
/// how many of those came back.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Heard {
    pub text: String,
    pub pieces: usize,
    pub heard: usize,
    /// Seconds, when known.
    pub seconds: Option<f64>,
}

impl Heard {
    /// The words, with the gap said when a piece could not be heard.
    pub fn with_gap_note(&self) -> String {
        let mut out = self.text.clone();
        if self.heard < self.pieces {
            out.push_str(&format!(
                "\n[Only {} of {} parts of this recording could be heard. Say that part is missing.]",
                self.heard, self.pieces
            ));
        }
        out
    }
}

/// How long, in plain words.
pub fn spoken_length(seconds: f64) -> String {
    let mins = (seconds / 60.0).round() as u64;
    if seconds < 90.0 {
        format!("{} seconds", seconds.round() as u64)
    } else if mins < 90 {
        format!("{mins} minutes")
    } else {
        format!("{} h {:02} min", mins / 60, mins % 60)
    }
}

/// Said when a recording cannot be taken at all, before anything is sent.
pub fn refusal(cfg: &AsrConfig, bytes: usize, duration_s: Option<f64>) -> Option<String> {
    let longest = cfg.max_seconds.min(LONGEST_RECORDING_S).max(1);
    if let Some(d) = duration_s.filter(|d| *d > longest as f64) {
        return Some(format!(
            "That recording is {} long, and the longest I take is {}. Cut it into parts and send them one by one?",
            spoken_length(d),
            spoken_length(longest as f64)
        ));
    }
    if bytes as u64 > LARGEST_RECORDING_MB * 1024 * 1024 {
        return Some(format!(
            "That recording is over {LARGEST_RECORDING_MB} MB, the most I take. A smaller copy (lower quality is fine for speech) would work."
        ));
    }
    None
}

fn is_ogg(mime: &str, audio: &[u8]) -> bool {
    mime.contains("ogg") || mime.contains("opus") || audio.starts_with(b"OggS")
}

/// A long note is heard a piece at a time, so it comes through whole. A piece
/// that fails does not lose the others, and the gap is said.
pub async fn transcribe_note(
    cfg: &AsrConfig,
    transport: &dyn AsrTransport,
    filename: &str,
    mime: &str,
    audio: Vec<u8>,
    duration_s: Option<f64>,
    retry_delays: &[u64],
) -> Result<String, String> {
    let heard =
        transcribe_recording(cfg, transport, filename, mime, audio, duration_s, retry_delays, &|_, _| true).await?;
    Ok(heard.with_gap_note())
}

/// A recording of any length and kind, up to `LONGEST_RECORDING_S`. A long
/// one is cut with ffmpeg into short mono pieces that overlap a little, each
/// heard on its own and joined in order. With no ffmpeg an Ogg note is split
/// at its page boundaries; any other long recording is refused plainly,
/// since sent whole a long one comes back with words missing.
/// `keep_going(done, total)` is asked before each piece; false stops there.
#[allow(clippy::too_many_arguments)]
pub async fn transcribe_recording(
    cfg: &AsrConfig,
    transport: &dyn AsrTransport,
    filename: &str,
    mime: &str,
    audio: Vec<u8>,
    duration_s: Option<f64>,
    retry_delays: &[u64],
    keep_going: &(dyn Fn(usize, usize) -> bool + Send + Sync),
) -> Result<Heard, String> {
    if audio.is_empty() {
        return Err("audio file is empty".to_string());
    }
    if let Some(why) = refusal(cfg, audio.len(), duration_s) {
        return Err(why);
    }
    let ffmpeg = crate::video::ffmpeg(&cfg.env);
    // A file sent as a document says nothing of its length: ffmpeg reads it.
    let duration_s = match (duration_s, &ffmpeg) {
        (None, Some(bin)) => probe_seconds(bin, &audio).await,
        (known, _) => known,
    };
    if let Some(why) = refusal(cfg, audio.len(), duration_s) {
        return Err(why);
    }
    let max_bytes = cfg.max_mb.saturating_mul(1024 * 1024) as usize;
    let long = duration_s.map_or(audio.len() > UNKNOWN_LONG_BYTES.min(max_bytes), |d| d > SPLIT_AFTER_S);
    let single = |audio: Vec<u8>| async move {
        let text = transcribe_bytes(cfg, transport, filename, mime, audio, duration_s, retry_delays).await?;
        Ok::<Heard, String>(Heard { heard: 1, pieces: 1, text, seconds: duration_s })
    };
    // whisper.cpp reads a long file in windows of its own.
    if !long || cfg.engine.trim().eq_ignore_ascii_case("local") {
        return single(audio).await;
    }
    let ogg = is_ogg(mime, &audio);
    let cut = match &ffmpeg {
        Some(bin) => cut_with_ffmpeg(bin, &audio, duration_s, FFMPEG_PIECE_S, PIECE_OVERLAP_S).await,
        None if ogg => Err(String::new()),
        None => {
            return Err(
                "long recordings need ffmpeg on this machine to be cut into pieces, and it isn't installed. Install ffmpeg, or send it as a voice note"
                    .to_string(),
            )
        }
    };
    let (pieces, seconds) = match cut {
        Ok((pieces, secs)) => (pieces, secs.or(duration_s)),
        // A voice note ffmpeg could not read is still split at its pages.
        Err(_) if ogg => {
            let Some(seconds) = duration_s else { return single(audio).await };
            let wanted = (seconds / SPLIT_PIECE_S).ceil().max(2.0) as usize;
            let parts = split_ogg(&audio, audio.len().div_ceil(wanted));
            if parts.len() < 2 {
                return single(audio).await;
            }
            let each = seconds / parts.len() as f64;
            let pieces = parts.into_iter().map(|p| (p, "audio/ogg", "piece.ogg", each)).collect();
            (pieces, Some(seconds))
        }
        Err(e) => return Err(format!("ffmpeg could not read that recording: {e}")),
    };
    if let Some(why) = refusal(cfg, audio.len(), seconds) {
        return Err(why);
    }
    drop(audio);
    let total = pieces.len();
    let mut texts = Vec::new();
    let mut failed = None;
    let mut heard = 0usize;
    for (i, (part, piece_mime, piece_name, each)) in pieces.into_iter().enumerate() {
        if !keep_going(i, total) {
            return Err("stopped".to_string());
        }
        match transcribe_bytes(cfg, transport, piece_name, piece_mime, part, Some(each), retry_delays).await {
            Ok(text) => {
                heard += 1;
                if !text.is_empty() {
                    texts.push(text);
                }
            }
            Err(e) => failed = Some(e),
        }
    }
    let joined = join_seams(&texts);
    match failed {
        Some(e) if joined.is_empty() => Err(e),
        _ => Ok(Heard { text: joined, pieces: total, heard, seconds }),
    }
}

/// How long a recording is, as ffmpeg reads it.
pub async fn probe_seconds(ffmpeg: &Path, audio: &[u8]) -> Option<f64> {
    let dir = std::env::temp_dir().join(format!("stick-probe-{}-{}", std::process::id(), rand_suffix()));
    std::fs::create_dir_all(&dir).ok()?;
    let input = dir.join("in.audio");
    let told = match std::fs::write(&input, audio) {
        Ok(()) => {
            let args = [
                "-hide_banner".to_string(),
                "-nostdin".to_string(),
                "-i".to_string(),
                input.to_string_lossy().into_owned(),
            ];
            match ffmpeg_run(ffmpeg, &args, Duration::from_secs(60)).await {
                Ok(t) | Err(t) => t,
            }
        }
        Err(_) => String::new(),
    };
    let _ = std::fs::remove_dir_all(&dir);
    let (secs, _, sound) = crate::video::probe_text(&told);
    (sound && secs > 0.0).then_some(secs)
}

/// One piece of a recording: its bytes, type, file name and seconds.
pub type Piece = (Vec<u8>, &'static str, &'static str, f64);

/// Where each piece starts and how long it runs, the last one to the end.
pub fn piece_plan(seconds: f64, piece_s: f64, overlap_s: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut start = 0.0;
    while start < seconds - 0.5 || out.is_empty() {
        let run = (piece_s + overlap_s).min(seconds - start).max(0.1);
        out.push((start, run));
        start += piece_s;
    }
    out
}

/// Cut a recording into mono pieces with ffmpeg: Opus in Ogg, small to
/// send, or 16 kHz WAV where this ffmpeg has no Opus. Returns the pieces and
/// the length ffmpeg read. Works in a folder of its own that is removed.
pub async fn cut_with_ffmpeg(
    ffmpeg: &Path,
    audio: &[u8],
    duration_s: Option<f64>,
    piece_s: f64,
    overlap_s: f64,
) -> Result<(Vec<Piece>, Option<f64>), String> {
    let dir = std::env::temp_dir().join(format!("stick-cut-{}-{}", std::process::id(), rand_suffix()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not make a work folder: {e}"))?;
    let result = cut_in(ffmpeg, audio, duration_s, piece_s, overlap_s, &dir).await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

async fn ffmpeg_run(bin: &Path, args: &[String], limit: Duration) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    match tokio::time::timeout(limit, cmd.output()).await {
        Err(_) => Err("took too long".to_string()),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(o)) => {
            let err = String::from_utf8_lossy(&o.stderr).into_owned();
            if o.status.success() {
                Ok(err)
            } else {
                Err(err)
            }
        }
    }
}

async fn cut_in(
    ffmpeg: &Path,
    audio: &[u8],
    duration_s: Option<f64>,
    piece_s: f64,
    overlap_s: f64,
    dir: &Path,
) -> Result<(Vec<Piece>, Option<f64>), String> {
    let input = dir.join("in.audio");
    std::fs::write(&input, audio).map_err(|e| format!("could not save the recording: {e}"))?;
    let inp = input.to_string_lossy().into_owned();
    let s = |x: &str| x.to_string();
    // With no output ffmpeg exits with an error, but it has said what it read.
    let told =
        match ffmpeg_run(ffmpeg, &[s("-hide_banner"), s("-nostdin"), s("-i"), inp.clone()], Duration::from_secs(60))
            .await
        {
            Ok(t) | Err(t) => t,
        };
    let (probed, _, has_sound) = crate::video::probe_text(&told);
    if !has_sound {
        let why = told.lines().last().unwrap_or("").trim().to_string();
        return Err(if why.is_empty() { "it has no sound ffmpeg can read".to_string() } else { why });
    }
    let seconds = if probed > 0.0 { probed } else { duration_s.unwrap_or(0.0) };
    if seconds <= 0.0 {
        return Err("ffmpeg could not tell how long it is".to_string());
    }
    let mut opus = true;
    let mut pieces = Vec::new();
    for (i, (start, run)) in piece_plan(seconds, piece_s, overlap_s).into_iter().enumerate() {
        loop {
            let out = dir.join(format!("piece{i}.{}", if opus { "ogg" } else { "wav" }));
            let mut args = vec![
                s("-nostdin"),
                s("-loglevel"),
                s("error"),
                s("-y"),
                s("-ss"),
                format!("{start:.3}"),
                s("-t"),
                format!("{run:.3}"),
                s("-i"),
                inp.clone(),
                s("-vn"),
                s("-ac"),
                s("1"),
                s("-ar"),
                s("16000"),
            ];
            if opus {
                args.extend([s("-c:a"), s("libopus"), s("-b:a"), s("24k"), s("-f"), s("ogg")]);
            } else {
                args.extend([s("-c:a"), s("pcm_s16le"), s("-f"), s("wav")]);
            }
            args.push(out.to_string_lossy().into_owned());
            match ffmpeg_run(ffmpeg, &args, Duration::from_secs(120)).await {
                Ok(_) => {
                    let bytes = std::fs::read(&out).map_err(|e| format!("could not read a piece back: {e}"))?;
                    let _ = std::fs::remove_file(&out);
                    let (mime, name) = if opus { ("audio/ogg", "piece.ogg") } else { ("audio/wav", "piece.wav") };
                    pieces.push((bytes, mime, name, run));
                    break;
                }
                Err(_) if opus => opus = false,
                Err(e) => return Err(e.lines().last().unwrap_or("").trim().to_string()),
            }
        }
    }
    Ok((pieces, Some(seconds)))
}

/// The words of an answer, without the segments the model itself disowns:
/// both "probably no speech" and "not confident", which is Whisper's own rule.
/// Dropping on one alone would lose words he said.
fn heard_in(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return body.trim().to_string();
    };
    let whole = value.get("text").and_then(Value::as_str);
    let mut kept = Vec::new();
    let mut seen = false;
    for seg in value.get("segments").and_then(Value::as_array).into_iter().flatten() {
        let said = seg.get("text").and_then(Value::as_str).unwrap_or("");
        let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
        if said.is_empty() {
            continue;
        }
        seen = true;
        let number = |key: &str| seg.get(key).and_then(Value::as_f64);
        let disowned =
            number("no_speech_prob").is_some_and(|p| p > 0.6) && number("avg_logprob").is_some_and(|p| p < -1.0);
        if !disowned {
            kept.push(said);
        }
    }
    if seen {
        kept.join(" ")
    } else {
        whole.unwrap_or(body).trim().to_string()
    }
}

pub async fn transcribe_bytes(
    cfg: &AsrConfig,
    transport: &dyn AsrTransport,
    filename: &str,
    mime: &str,
    audio: Vec<u8>,
    duration_s: Option<f64>,
    retry_delays: &[u64],
) -> Result<String, String> {
    let max_bytes = cfg.max_mb.saturating_mul(1024 * 1024) as usize;
    if audio.is_empty() {
        return Err("audio file is empty".to_string());
    }
    if audio.len() > max_bytes {
        return Err(format!("voice note exceeds {} MB limit", cfg.max_mb));
    }
    if let Some(d) = duration_s {
        if d > cfg.max_seconds as f64 {
            return Err(format!("voice note exceeds {}s limit", cfg.max_seconds));
        }
    }
    if cfg.engine.trim().eq_ignore_ascii_case("local") {
        return transcribe_locally(cfg, audio, duration_s).await;
    }
    let target = resolve_target(cfg).ok_or_else(|| "no speech-to-text API key configured".to_string())?;
    let key = target.key.clone();
    let mut last_err = String::new();
    // Whisper says how sure it was of each part; ask where that is offered.
    let mut verbose = matches!(target.name.as_str(), "groq" | "openai" | "own") && target.model.contains("whisper");
    let mut attempt = 0;
    while attempt <= retry_delays.len() {
        let res = transport
            .post_audio(
                &target.url,
                &key,
                &target.model,
                filename,
                mime,
                audio.clone(),
                &cfg.language,
                &cfg.prompt,
                verbose,
            )
            .await;
        match res {
            Ok(resp) if (200..300).contains(&resp.status) => {
                let text = heard_in(&resp.body);
                return Ok(if looks_like_noise(&text) { String::new() } else { text });
            }
            // An endpoint that does not know the format refuses it; ask plainly
            // rather than lose the note.
            Ok(resp)
                if resp.status == 400
                    && verbose
                    && (resp.body.contains("response_format") || resp.body.contains("verbose_json")) =>
            {
                verbose = false;
                continue;
            }
            Ok(resp) if !is_transient_status(resp.status) => {
                return Err(format!(
                    "{} rejected audio (HTTP {}): {}",
                    target.name,
                    resp.status,
                    resp.body.chars().take(160).collect::<String>()
                ));
            }
            Ok(resp) => {
                last_err = format!("{} transient HTTP {}", target.name, resp.status);
            }
            Err(e) => {
                last_err = format!("{} transport error: {e}", target.name);
            }
        }
        if attempt < retry_delays.len() {
            tokio::time::sleep(Duration::from_secs(retry_delays[attempt])).await;
        }
        attempt += 1;
    }
    Err(last_err)
}

/// The whisper.cpp programs Stick looks for, newest name first.
const LOCAL_WHISPER: &[&str] = &["whisper-cli", "whisper-cpp", "whisper"];

pub fn on_path(name: &str, env: &HashMap<String, String>) -> Option<std::path::PathBuf> {
    if name.contains('/') {
        let p = std::path::PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    let path = env.get("PATH").cloned().or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// Speech to text on this computer, with no service and no key: the note is
/// turned into 16 kHz mono WAV by ffmpeg, then read by whisper.cpp with the
/// model file named in `asr_model`. `STICK_WHISPER_BIN` names the program
/// when it is not one of the usual names on the PATH.
pub async fn transcribe_locally(cfg: &AsrConfig, audio: Vec<u8>, duration_s: Option<f64>) -> Result<String, String> {
    let model = cfg.model.trim();
    if model.is_empty() || !std::path::Path::new(model).is_file() {
        return Err(
            "local speech needs asr_model set to a whisper.cpp model file (for example ggml-base.bin)".to_string()
        );
    }
    let wanted = cfg.env.get("STICK_WHISPER_BIN").map(String::as_str).filter(|s| !s.trim().is_empty());
    let bin = match wanted {
        Some(w) => on_path(w.trim(), &cfg.env),
        None => LOCAL_WHISPER.iter().find_map(|n| on_path(n, &cfg.env)),
    }
    .ok_or_else(|| "local speech needs whisper.cpp installed (whisper-cli)".to_string())?;
    let ffmpeg = on_path("ffmpeg", &cfg.env).ok_or_else(|| "local speech needs ffmpeg installed".to_string())?;
    let dir = std::env::temp_dir().join(format!("stick-asr-{}-{}", std::process::id(), rand_suffix()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("local speech: {e}"))?;
    let result = async {
        let input = dir.join("note.audio");
        let wav = dir.join("note.wav");
        std::fs::write(&input, &audio).map_err(|e| format!("local speech: {e}"))?;
        let limit = Duration::from_secs(60 + duration_s.unwrap_or(60.0).max(0.0) as u64 * 4);
        let run = |mut cmd: tokio::process::Command| async move {
            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(limit, cmd.output()).await {
                Err(_) => Err("took too long".to_string()),
                Ok(Err(e)) => Err(e.to_string()),
                Ok(Ok(o)) if o.status.success() => Ok(()),
                Ok(Ok(o)) => Err(String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("").to_string()),
            }
        };
        let mut conv = tokio::process::Command::new(&ffmpeg);
        conv.args(["-nostdin", "-loglevel", "error", "-y", "-i"])
            .arg(&input)
            .args(["-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le"])
            .arg(&wav);
        run(conv).await.map_err(|e| format!("ffmpeg could not read the voice note: {e}"))?;
        let out_base = dir.join("heard");
        let mut w = tokio::process::Command::new(&bin);
        w.arg("-m").arg(model).arg("-f").arg(&wav).args(["-nt", "-np", "-otxt", "-of"]).arg(&out_base);
        let lang = cfg.language.trim();
        w.args(["-l", if lang.is_empty() { "auto" } else { lang }]);
        if !cfg.prompt.trim().is_empty() {
            w.arg("--prompt").arg(cfg.prompt.trim());
        }
        run(w).await.map_err(|e| format!("whisper.cpp could not read the voice note: {e}"))?;
        let text = std::fs::read_to_string(out_base.with_extension("txt"))
            .map_err(|e| format!("whisper.cpp wrote nothing: {e}"))?;
        Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    t ^ (N.fetch_add(1, Ordering::Relaxed) << 32)
}

#[cfg(test)]
mod own_server_tests {
    fn local_rig(tag: &str) -> (std::path::PathBuf, AsrConfig) {
        let dir = std::env::temp_dir().join(format!("stick-local-asr-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("whisper-cli");
        std::fs::write(&bin, "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/args.txt\"\nwhile [ $# -gt 0 ]; do case \"$1\" in -of) shift; out=\"$1\";; -f) shift; wav=\"$1\";; esac; shift; done\n[ -s \"$wav\" ] || { echo no audio >&2; exit 1; }\nprintf ' Remind me tomorrow\\n at seven.\\n' > \"$out.txt\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let model = dir.join("ggml-tiny.bin");
        std::fs::write(&model, b"stand-in model").unwrap();
        let mut cfg = AsrConfig {
            engine: "local".into(),
            model: model.to_string_lossy().into(),
            prompt: String::new(),
            ..AsrConfig::default()
        };
        cfg.env.insert("PATH".into(), format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default()));
        (dir, cfg)
    }

    fn a_clip(dir: &std::path::Path) -> Option<Vec<u8>> {
        let out = dir.join("clip.ogg");
        let ok = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:a",
                "libopus",
            ])
            .arg(&out)
            .status()
            .is_ok_and(|s| s.success());
        ok.then(|| std::fs::read(&out).unwrap())
    }

    #[tokio::test]
    async fn a_voice_note_is_heard_on_this_computer_with_no_service_or_key() {
        let (dir, cfg) = local_rig("ok");
        assert!(can_hear(&cfg), "a local engine needs no key");
        let Some(clip) = a_clip(&dir) else {
            eprintln!("skipped: ffmpeg is not installed");
            return;
        };
        let heard = transcribe_bytes(&cfg, &ReqwestAsrTransport::new(), "note.ogg", "audio/ogg", clip, Some(1.0), &[])
            .await
            .unwrap();
        assert_eq!(heard, "Remind me tomorrow at seven.");
        let args = std::fs::read_to_string(dir.join("args.txt")).unwrap();
        assert!(args.contains("-m ") && args.contains("ggml-tiny.bin") && args.contains("-l auto"), "{args}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn local_speech_says_plainly_what_is_missing() {
        let (dir, mut cfg) = local_rig("missing");
        let clip = b"OggS stand-in".to_vec();
        let mut no_model = cfg.clone();
        no_model.model = dir.join("nope.bin").to_string_lossy().into();
        let e = transcribe_bytes(
            &no_model,
            &ReqwestAsrTransport::new(),
            "n.ogg",
            "audio/ogg",
            clip.clone(),
            Some(1.0),
            &[],
        )
        .await
        .unwrap_err();
        assert!(e.contains("asr_model"), "{e}");
        cfg.env.insert("STICK_WHISPER_BIN".into(), "/no/such/whisper".into());
        let e = transcribe_bytes(&cfg, &ReqwestAsrTransport::new(), "n.ogg", "audio/ogg", clip, Some(1.0), &[])
            .await
            .unwrap_err();
        assert!(e.contains("whisper.cpp installed"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    /// A speech server of his own needs no key and comes before any cloud one.
    #[test]
    fn his_own_speech_server_is_used_with_no_key() {
        let mut cfg = AsrConfig::default();
        assert!(resolve_target(&cfg).is_none(), "nothing set, no key: no target");
        cfg.url = "http://127.0.0.1:8000/v1".to_string();
        let t = resolve_target(&cfg).unwrap();
        assert_eq!(t.url, "http://127.0.0.1:8000/v1/audio/transcriptions");
        assert_eq!(t.name, "own");
        cfg.env.insert("GROQ_API_KEY".to_string(), "gsk-made-up".to_string());
        assert_eq!(resolve_target(&cfg).unwrap().name, "own", "his own server wins over a cloud key");
        cfg.url = "not a url".to_string();
        assert_eq!(resolve_target(&cfg).unwrap().name, "groq");
    }
}
