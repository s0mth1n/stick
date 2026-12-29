//! A real speech model hears a real spoken clip through Stick's own upload.
//! Runs only where `STICK_REAL_ASR_URL` (an OpenAI-shaped transcription
//! server) and `STICK_REAL_ASR_CLIP` (an .ogg of someone saying "remind me
//! tomorrow at seven to call Ravi") are set, as GitHub's real-models job does.

use stick_media::asr::{transcribe_note, AsrConfig, ReqwestAsrTransport};

#[tokio::test]
async fn a_real_speech_model_hears_a_spoken_reminder() {
    let (Ok(url), Ok(clip)) = (std::env::var("STICK_REAL_ASR_URL"), std::env::var("STICK_REAL_ASR_CLIP")) else {
        eprintln!("skipped: no real speech server here");
        return;
    };
    let mut cfg = AsrConfig::default();
    cfg.url = url;
    cfg.model = std::env::var("STICK_REAL_ASR_MODEL").unwrap_or_else(|_| "whisper-tiny".to_string());
    cfg.prompt = String::new();
    let bytes = std::fs::read(&clip).unwrap();
    let heard = transcribe_note(&cfg, &ReqwestAsrTransport::new(), "note.ogg", "audio/ogg", bytes, Some(4.0), &[1])
        .await
        .unwrap();
    let low = heard.to_lowercase();
    println!("heard: {heard}");
    assert!(low.contains("remind") && (low.contains("seven") || low.contains("7")), "heard: {heard}");
}

/// whisper.cpp on the runner itself, with its smallest English model: no
/// server, no service, no key.
#[tokio::test]
async fn a_local_whisper_hears_a_spoken_reminder() {
    let (Ok(model), Ok(clip)) = (std::env::var("STICK_LOCAL_WHISPER_MODEL"), std::env::var("STICK_REAL_ASR_CLIP"))
    else {
        eprintln!("skipped: no whisper.cpp model here");
        return;
    };
    let mut cfg = AsrConfig::default();
    cfg.engine = "local".to_string();
    cfg.model = model;
    cfg.prompt = String::new();
    cfg.env = std::env::vars().collect();
    let bytes = std::fs::read(&clip).unwrap();
    let heard = transcribe_note(&cfg, &ReqwestAsrTransport::new(), "note.ogg", "audio/ogg", bytes, Some(4.0), &[])
        .await
        .unwrap();
    let low = heard.to_lowercase();
    println!("heard on this computer: {heard}");
    assert!(low.contains("remind") && (low.contains("seven") || low.contains("7")), "heard: {heard}");
}

/// The real espeak-ng speaks a reply on the runner, and the real whisper.cpp
/// hears it back: voice out and voice in with nothing but this computer.
#[tokio::test]
async fn a_reply_spoken_on_this_computer_is_heard_back() {
    let Ok(model) = std::env::var("STICK_LOCAL_WHISPER_MODEL") else {
        eprintln!("skipped: no whisper.cpp model here");
        return;
    };
    let tts = stick_media::tts::TtsConfig::default();
    assert!(stick_media::tts::can_speak(&tts), "espeak-ng and ffmpeg should be on the runner");
    let audio = stick_media::tts::synthesize(
        &tts,
        &stick_media::tts::ReqwestTtsTransport::new(),
        "Your parcel arrives on Friday morning.",
        "alloy",
    )
    .await
    .unwrap();
    let mut cfg = AsrConfig::default();
    cfg.engine = "local".to_string();
    cfg.model = model;
    cfg.prompt = String::new();
    cfg.env = std::env::vars().collect();
    let heard = transcribe_note(&cfg, &ReqwestAsrTransport::new(), "reply.ogg", "audio/ogg", audio, Some(3.0), &[])
        .await
        .unwrap();
    println!("spoken and heard back: {heard}");
    let low = heard.to_lowercase();
    assert!(low.contains("parcel") && low.contains("friday"), "heard: {heard}");
}
