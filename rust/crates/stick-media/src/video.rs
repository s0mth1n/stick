//! A video he sends, taken apart with ffmpeg: its sound for speech to text,
//! and a few frames spread through it for the picture model. Nothing here
//! reads what is said or shown; the agent does, as data.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How many frames are taken from a video, spread evenly through it.
pub const FRAMES: usize = 4;
/// The widest a frame is kept, so four of them stay small.
const FRAME_WIDTH: u32 = 768;

/// ffmpeg on this machine, if there is one. `STICK_FFMPEG_BIN` names it when
/// it is not on the PATH.
pub fn ffmpeg(env: &HashMap<String, String>) -> Option<PathBuf> {
    match env.get("STICK_FFMPEG_BIN").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(named) => crate::asr::on_path(named, env),
        None => crate::asr::on_path("ffmpeg", env),
    }
}

/// What a video holds once taken apart.
#[derive(Debug, Clone, Default)]
pub struct Parts {
    /// Seconds, or 0 when ffmpeg could not tell.
    pub duration_s: f64,
    /// The sound as (bytes, mime, file name), when the video has any.
    pub audio: Option<(Vec<u8>, &'static str, &'static str)>,
    /// JPEG frames in the order they appear.
    pub frames: Vec<Vec<u8>>,
}

/// What ffmpeg says about its input: (seconds, has a picture, has sound).
pub fn probe_text(stderr: &str) -> (f64, bool, bool) {
    let mut secs = 0.0;
    if let Some(at) = stderr.find("Duration: ") {
        let rest = &stderr[at + 10..];
        let stamp = rest.split(',').next().unwrap_or("").trim();
        let parts: Vec<f64> = stamp.split(':').filter_map(|p| p.trim().parse::<f64>().ok()).collect();
        if parts.len() == 3 {
            secs = parts[0] * 3600.0 + parts[1] * 60.0 + parts[2];
        }
    }
    let streams = |kind: &str| stderr.lines().any(|l| l.contains("Stream #") && l.contains(kind));
    (secs, streams(": Video:"), streams(": Audio:"))
}

/// When each frame is taken: the middle of each of `n` equal parts.
pub fn frame_times(duration_s: f64, n: usize) -> Vec<f64> {
    if duration_s <= 0.0 || n == 0 {
        return vec![0.0];
    }
    (0..n).map(|i| duration_s * (2 * i + 1) as f64 / (2 * n) as f64).collect()
}

async fn run(bin: &Path, args: &[String], limit: Duration) -> Result<String, String> {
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

fn path_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Take a video apart: its length, its sound, and `n` frames spread through
/// it. Works in a folder of its own that is removed afterwards.
pub async fn split(ffmpeg: &Path, video: &[u8], n: usize) -> Result<Parts, String> {
    let dir = std::env::temp_dir().join(format!("stick-video-{}-{}", std::process::id(), stamp()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not make a work folder: {e}"))?;
    let result = split_in(ffmpeg, video, n, &dir).await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

async fn split_in(ffmpeg: &Path, video: &[u8], n: usize, dir: &Path) -> Result<Parts, String> {
    let input = dir.join("in.video");
    std::fs::write(&input, video).map_err(|e| format!("could not save the video: {e}"))?;
    let inp = path_arg(&input);
    let s = |x: &str| x.to_string();
    // With no output ffmpeg exits with an error, but it has said what it read.
    let told =
        match run(ffmpeg, &[s("-hide_banner"), s("-nostdin"), s("-i"), inp.clone()], Duration::from_secs(30)).await {
            Ok(t) | Err(t) => t,
        };
    let (duration_s, has_picture, has_sound) = probe_text(&told);
    if !has_picture && !has_sound {
        let why = told.lines().last().unwrap_or("").trim().to_string();
        return Err(if why.is_empty() { "ffmpeg could not read it as a video".to_string() } else { why });
    }
    let limit = Duration::from_secs(60 + duration_s.max(0.0) as u64);
    let mut frames = Vec::new();
    if has_picture {
        for (i, t) in frame_times(duration_s, n).into_iter().enumerate() {
            let out = dir.join(format!("frame{i}.jpg"));
            let args = vec![
                s("-nostdin"),
                s("-loglevel"),
                s("error"),
                s("-y"),
                s("-ss"),
                format!("{t:.3}"),
                s("-i"),
                inp.clone(),
                s("-frames:v"),
                s("1"),
                s("-vf"),
                format!("scale='min({FRAME_WIDTH},iw)':-2"),
                s("-q:v"),
                s("5"),
                path_arg(&out),
            ];
            if run(ffmpeg, &args, limit).await.is_ok() {
                if let Ok(bytes) = std::fs::read(&out) {
                    if !bytes.is_empty() {
                        frames.push(bytes);
                    }
                }
            }
        }
    }
    let mut audio = None;
    if has_sound {
        let tries: [(&str, &[&str], &'static str, &'static str); 2] = [
            ("sound.ogg", &["-c:a", "libopus", "-b:a", "32k"], "audio/ogg", "video-sound.ogg"),
            ("sound.wav", &["-c:a", "pcm_s16le"], "audio/wav", "video-sound.wav"),
        ];
        for (file, codec, mime, name) in tries {
            let out = dir.join(file);
            let mut args = vec![s("-nostdin"), s("-loglevel"), s("error"), s("-y"), s("-i"), inp.clone()];
            args.extend(["-vn", "-ac", "1", "-ar", "16000"].iter().map(|x| s(x)));
            args.extend(codec.iter().map(|x| s(x)));
            args.push(path_arg(&out));
            if run(ffmpeg, &args, limit).await.is_ok() {
                if let Ok(bytes) = std::fs::read(&out) {
                    if !bytes.is_empty() {
                        audio = Some((bytes, mime, name));
                        break;
                    }
                }
            }
        }
    }
    if frames.is_empty() && audio.is_none() {
        return Err("ffmpeg could take neither a frame nor the sound out of it".to_string());
    }
    Ok(Parts { duration_s, audio, frames })
}

fn stamp() -> u128 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    t ^ (N.fetch_add(1, Ordering::Relaxed) as u128)
}

/// Make a short test video with ffmpeg: a moving test picture and a tone.
/// `None` when ffmpeg is not installed.
pub fn make_test_video(dir: &Path, seconds: u32, with_sound: bool) -> Option<Vec<u8>> {
    let out = dir.join(format!("test-{seconds}.mp4"));
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=duration={seconds}:size=320x240:rate=10"));
    if with_sound {
        cmd.args(["-f", "lavfi", "-i"]).arg(format!("sine=frequency=440:duration={seconds}"));
    }
    cmd.args(["-pix_fmt", "yuv420p", "-c:v", "mpeg4"]);
    if with_sound {
        cmd.args(["-c:a", "aac", "-shortest"]);
    }
    cmd.arg(&out);
    let ok = cmd.status().is_ok_and(|s| s.success());
    ok.then(|| std::fs::read(&out).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_says_the_length_and_what_streams_there_are() {
        let told = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'in.video':\n  Duration: 00:01:04.50, start: 0.000000, bitrate: 512 kb/s\n  Stream #0:0[0x1](und): Video: mpeg4 (Simple Profile), yuv420p, 320x240\n  Stream #0:1[0x2](und): Audio: aac (LC), 44100 Hz, mono\nAt least one output file must be specified\n";
        assert_eq!(probe_text(told), (64.5, true, true));
        let silent = "  Duration: 00:00:03.00, start: 0\n  Stream #0:0: Video: h264, yuv420p\n";
        assert_eq!(probe_text(silent), (3.0, true, false));
        assert_eq!(probe_text("in.video: Invalid data found when processing input"), (0.0, false, false));
    }

    #[test]
    fn frames_are_spread_through_the_whole_video() {
        assert_eq!(frame_times(8.0, 4), vec![1.0, 3.0, 5.0, 7.0]);
        assert_eq!(frame_times(0.0, 4), vec![0.0], "an unknown length gives the first frame");
    }

    #[tokio::test]
    async fn a_video_made_here_gives_four_frames_and_its_sound() {
        let dir = std::env::temp_dir().join(format!("stick-video-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let Some(bin) = ffmpeg(&HashMap::new()) else {
            eprintln!("skipped: ffmpeg is not installed");
            return;
        };
        let Some(clip) = make_test_video(&dir, 4, true) else {
            eprintln!("skipped: ffmpeg could not make a test video here");
            return;
        };
        let parts = split(&bin, &clip, FRAMES).await.unwrap();
        assert!((parts.duration_s - 4.0).abs() < 0.3, "{}", parts.duration_s);
        assert_eq!(parts.frames.len(), 4);
        for f in &parts.frames {
            assert_eq!(crate::vision::sniff(f).map(|i| i.mime), Some("image/jpeg"));
        }
        // The frames differ: they come from different moments.
        assert_ne!(parts.frames[0], parts.frames[3]);
        let (sound, mime, _) = parts.audio.expect("the tone was not taken out");
        assert!(!sound.is_empty() && mime.starts_with("audio/"));

        let silent = make_test_video(&dir, 2, false).unwrap();
        let parts = split(&bin, &silent, FRAMES).await.unwrap();
        assert!(parts.audio.is_none() && parts.frames.len() == 4);

        let e = split(&bin, b"not a video at all", FRAMES).await.unwrap_err();
        assert!(!e.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
