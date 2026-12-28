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
