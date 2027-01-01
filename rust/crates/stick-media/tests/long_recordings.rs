//! A lecture or meeting recording in any format is cut with ffmpeg into
//! short overlapping pieces, each heard on its own and joined back in order.
//! Recordings are made at test time with ffmpeg; the speech service is a
//! stand-in that keeps every piece it was sent.

use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use stick_media::asr::{self, AsrConfig, AsrHttpResponse, AsrTransport};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("stick-longrec-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Keeps each piece (file name, type, bytes) and answers with the next of
/// `texts`.
struct Ears {
    texts: Vec<&'static str>,
    pieces: Mutex<Vec<(String, String, Vec<u8>)>>,
}

#[async_trait]
impl AsrTransport for Ears {
    async fn post_audio(
        &self,
        _: &str,
        _: &str,
        _: &str,
        filename: &str,
        mime: &str,
        audio: Vec<u8>,
        _: &str,
        _: &str,
        _: bool,
    ) -> Result<AsrHttpResponse, String> {
        let mut pieces = self.pieces.lock().unwrap();
        let text = self.texts.get(pieces.len()).copied().unwrap_or("");
        pieces.push((filename.to_string(), mime.to_string(), audio));
        Ok(AsrHttpResponse { status: 200, body: serde_json::json!({ "text": text }).to_string() })
    }
}

fn ears(texts: Vec<&'static str>) -> Ears {
    Ears { texts, pieces: Mutex::new(Vec::new()) }
}

fn cfg() -> AsrConfig {
    let mut cfg = AsrConfig::default();
    cfg.env.insert("GROQ_API_KEY".into(), "test-key".into());
    cfg
}

/// A recording of `seconds` of quiet noise in the format `ext` names, or
/// `None` when ffmpeg is missing or cannot make it here.
fn recording(dir: &Path, seconds: u32, ext: &str, codec: &str) -> Option<Vec<u8>> {
    stick_media::video::ffmpeg(&HashMap::new())?;
    let out = dir.join(format!("lecture.{ext}"));
    let ok = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("anoisesrc=d={seconds}:c=pink:r=16000:a=0.05"))
        .args(["-ac", "1", "-c:a", codec, "-b:a", "32k"])
        .arg(&out)
        .status()
        .is_ok_and(|s| s.success());
    ok.then(|| std::fs::read(&out).unwrap())
}

/// How long a piece is, read back with ffmpeg.
fn seconds_of(dir: &Path, piece: &[u8], n: usize) -> f64 {
    let p = dir.join(format!("back{n}.ogg"));
    std::fs::write(&p, piece).unwrap();
    let out = std::process::Command::new("ffmpeg").args(["-hide_banner", "-nostdin", "-i"]).arg(&p).output().unwrap();
    stick_media::video::probe_text(&String::from_utf8_lossy(&out.stderr)).0
}

#[tokio::test]
async fn a_long_m4a_is_heard_in_overlapping_pieces_joined_in_order() {
    let dir = TempDir::new("m4a");
    let Some(audio) = recording(&dir.0, 200, "m4a", "aac") else {
        eprintln!("skipped: ffmpeg is not installed or cannot make an m4a here");
        return;
    };
    // Each piece repeats the last words of the one before: the overlap.
    let fake = ears(vec![
        "today we cover sorting and then",
        "and then merge sort splits the list",
        "splits the list in half. Homework is due Friday.",
    ]);
    let heard = asr::transcribe_recording(&cfg(), &fake, "lecture.m4a", "audio/mp4", audio, None, &[], &|_, _| true)
        .await
        .unwrap();
    assert_eq!(
        heard.text,
        "today we cover sorting and then merge sort splits the list in half. Homework is due Friday."
    );
    assert_eq!((heard.pieces, heard.heard), (3, 3));
    assert!(heard.seconds.is_some_and(|s| (s - 200.0).abs() < 1.0), "{:?}", heard.seconds);
    let pieces = fake.pieces.lock().unwrap().clone();
    assert_eq!(pieces.len(), 3, "a 200 s recording goes up in three pieces, not one");
    let lengths: Vec<f64> = pieces.iter().enumerate().map(|(i, p)| seconds_of(&dir.0, &p.2, i)).collect();
    // 75 s each plus 2 s running into the next; the last runs to the end.
    for (got, want) in lengths.iter().zip([77.0, 77.0, 50.0]) {
        assert!((got - want).abs() < 0.6, "piece lengths {lengths:?}");
    }
    for (name, mime, bytes) in &pieces {
        assert!(bytes.starts_with(b"OggS") || bytes.starts_with(b"RIFF"), "{name} is not a short mono piece");
        assert!(mime == "audio/ogg" || mime == "audio/wav", "{mime}");
    }
}

#[tokio::test]
async fn a_recording_over_the_cap_is_refused_before_anything_is_sent() {
    let fake = ears(vec!["unused"]);
    let four_hours = Some(4.0 * 3600.0);
    let e =
        asr::transcribe_recording(&cfg(), &fake, "day.mp3", "audio/mpeg", vec![1; 64], four_hours, &[], &|_, _| true)
            .await
            .unwrap_err();
    assert!(e.contains("That recording is 4 h 00 min long, and the longest I take is 3 h 00 min."), "{e}");
    assert!(fake.pieces.lock().unwrap().is_empty());

    // With no length given, the length ffmpeg reads is held to the cap too.
    let dir = TempDir::new("cap");
    let Some(audio) = recording(&dir.0, 200, "mp3", "libmp3lame") else {
        eprintln!("skipped: ffmpeg is not installed or cannot make an mp3 here");
        return;
    };
    let mut short_cap = cfg();
    short_cap.max_seconds = 150;
    let e = asr::transcribe_recording(&short_cap, &fake, "talk.mp3", "audio/mpeg", audio, None, &[], &|_, _| true)
        .await
        .unwrap_err();
    assert!(e.contains("the longest I take is 150 seconds") || e.contains("the longest I take is 3 minutes"), "{e}");
    assert!(fake.pieces.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_ffmpeg_a_long_mp3_says_so_and_an_ogg_note_is_still_split() {
    let mut no_ffmpeg = cfg();
    no_ffmpeg.env.insert("STICK_FFMPEG_BIN".into(), "/no/such/ffmpeg".into());
    let fake = ears(vec!["unused"]);
    let e = asr::transcribe_recording(
        &no_ffmpeg,
        &fake,
        "talk.mp3",
        "audio/mpeg",
        vec![7; 4096],
        Some(1200.0),
        &[],
        &|_, _| true,
    )
    .await
    .unwrap_err();
    assert!(e.contains("long recordings need ffmpeg"), "{e}");
    assert!(fake.pieces.lock().unwrap().is_empty(), "a long one sent whole loses words");

    // An Ogg voice note is split at its pages, as before.
    fn page(body: &[u8]) -> Vec<u8> {
        let mut p = b"OggS".to_vec();
        p.extend_from_slice(&[0u8; 22]);
        p.push(1);
        p.push(body.len() as u8);
        p.extend_from_slice(body);
        p
    }
    let mut note = [page(b"OpusHead"), page(b"OpusTags")].concat();
    for _ in 0..30 {
        note.extend(page(&[7u8; 200]));
    }
    let fake = ears(vec!["first bit", "second bit", "third bit", "last bit"]);
    let heard = asr::transcribe_note(&no_ffmpeg, &fake, "note.ogg", "audio/ogg", note, Some(180.0), &[]).await.unwrap();
    assert_eq!(heard, "first bit second bit third bit last bit");
    assert_eq!(fake.pieces.lock().unwrap().len(), 4);
}

#[test]
fn pieces_cover_the_whole_recording_with_a_small_overlap() {
    let plan = asr::piece_plan(200.0, 75.0, 2.0);
    assert_eq!(plan, vec![(0.0, 77.0), (75.0, 77.0), (150.0, 50.0)]);
    assert_eq!(asr::piece_plan(30.0, 75.0, 2.0), vec![(0.0, 30.0)]);
    // Three hours is 144 pieces, the last one ending at the end.
    let long = asr::piece_plan(10_800.0, 75.0, 2.0);
    assert_eq!(long.len(), 144);
    let (start, run) = long[143];
    assert!((start + run - 10_800.0).abs() < 1e-6);
    assert_eq!(asr::spoken_length(2460.0), "41 minutes");
    assert_eq!(asr::spoken_length(10_800.0), "3 h 00 min");
}
