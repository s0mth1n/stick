//! The computer Stick runs on, through the small programs every Linux desktop
//! has: the processes (read from /proc), stopping one (`kill`), the sound
//! volume (`wpctl`, else `pactl`, else `amixer`), locking the screen
//! (`loginctl`, else `xdg-screensaver`), a desktop notice (`notify-send`),
//! opening a link or file (`xdg-open`), the clipboard (`wl-paste`/`wl-copy`,
//! else `xclip`, else `xsel`), free disk space (`df`), the battery (from
//! /sys), and putting a file in the trash the way file managers do (the
//! freedesktop trash: `files/` plus `info/<name>.trashinfo`). Programs are
//! looked up on PATH; tests give a PATH of stand-ins and their own /proc and
//! /sys. Every call is blocking; run it off the async threads.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// One running process.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub cmd: String,
    /// Share of one CPU over the sample, in percent.
    pub cpu: f64,
    pub mem_kb: u64,
    /// The process has ended and only waits to be collected.
    pub zombie: bool,
}

/// A change to the sound volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Volume {
    Set(u8),
    Up(u8),
    Down(u8),
    Mute,
    Unmute,
    ToggleMute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub mount: String,
    pub total_kb: u64,
    pub used_kb: u64,
    pub free_kb: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Battery {
    pub name: String,
    pub percent: Option<u8>,
    pub status: String,
}

pub struct Pc {
    /// Where programs are looked up; `None` uses $PATH.
    path: Option<Vec<PathBuf>>,
    proc_root: PathBuf,
    sys_root: PathBuf,
}

impl Default for Pc {
    fn default() -> Self {
        Self::new()
    }
}

const SYSTEM_BIN: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

impl Pc {
    pub fn new() -> Self {
        Self { path: None, proc_root: PathBuf::from("/proc"), sys_root: PathBuf::from("/sys") }
    }

    /// Look programs up in these folders only, in place of $PATH.
    pub fn with_path(mut self, dirs: Vec<PathBuf>) -> Self {
        self.path = Some(dirs);
        self
    }

    /// Read processes and the battery from these folders, in place of /proc and /sys.
    pub fn with_roots(mut self, proc_root: PathBuf, sys_root: PathBuf) -> Self {
        self.proc_root = proc_root;
        self.sys_root = sys_root;
        self
    }

    pub fn proc_root(&self) -> &Path {
        &self.proc_root
    }

    fn dirs(&self) -> Vec<PathBuf> {
        match &self.path {
            Some(d) => d.clone(),
            None => std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default(),
        }
    }

    /// Where `program` is on PATH.
    pub fn which(&self, program: &str) -> Option<PathBuf> {
        self.dirs().into_iter().map(|d| d.join(program)).find(|p| p.is_file())
    }

    /// `kill` and `df` come with the system itself, so they are also looked
    /// for where the system keeps them.
    fn system_program(&self, program: &str) -> Option<PathBuf> {
        self.which(program).or_else(|| SYSTEM_BIN.iter().map(|d| Path::new(d).join(program)).find(|p| p.is_file()))
    }

    /// The first of `programs` that is installed.
    fn first_of<'a>(&self, programs: &[&'a str]) -> Option<&'a str> {
        programs.iter().copied().find(|p| self.which(p).is_some())
    }

    fn run_at(&self, exe: &Path, shown: &str, args: &[&str], input: Option<&[u8]>) -> Result<String, String> {
        let mut cmd = Command::new(exe);
        cmd.args(args).stderr(Stdio::piped());
        if input.is_some() {
            // a clipboard program stays behind to hold the text; with its output
            // left open, waiting for it would never end
            cmd.stdin(Stdio::piped()).stdout(Stdio::null());
        } else {
            cmd.stdin(Stdio::null()).stdout(Stdio::piped());
        }
        let mut child = cmd.spawn().map_err(|e| format!("{shown} failed to start: {e}"))?;
        if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(bytes).map_err(|e| format!("{shown}: {e}"))?;
        }
        let out = child.wait_with_output().map_err(|e| format!("{shown}: {e}"))?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect::<String>();
            return Err(if why.is_empty() { format!("{shown} failed") } else { format!("{shown} failed: {why}") });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn run(&self, program: &str, args: &[&str], input: Option<&[u8]>) -> Result<String, String> {
        let exe = self.which(program).ok_or_else(|| missing(program))?;
        self.run_at(&exe, program, args, input)
    }

    // ---------------- processes ----------------

    fn read_stat(&self, pid: u32) -> Option<(String, char, u32, u64, u64)> {
        let stat = fs::read_to_string(self.proc_root.join(pid.to_string()).join("stat")).ok()?;
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        let name = stat.get(open + 1..close)?.to_string();
        let rest: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
        let state = rest.first()?.chars().next()?;
        let ppid = rest.get(1)?.parse().ok()?;
        let utime: u64 = rest.get(11)?.parse().ok()?;
        let stime: u64 = rest.get(12)?.parse().ok()?;
        let rss_pages: u64 = rest.get(21).and_then(|r| r.parse().ok()).unwrap_or(0);
        Some((name, state, ppid, utime + stime, rss_pages))
    }

    fn pids(&self) -> Vec<u32> {
        let Ok(rd) = fs::read_dir(&self.proc_root) else {
            return Vec::new();
        };
        rd.flatten().filter_map(|e| e.file_name().to_str().and_then(|s| s.parse().ok())).collect()
    }

    /// One process by its id, or `None` when there is none.
    pub fn process(&self, pid: u32) -> Option<ProcInfo> {
        let (name, state, ppid, _, rss) = self.read_stat(pid)?;
        let base = self.proc_root.join(pid.to_string());
        let comm = fs::read_to_string(base.join("comm")).map(|c| c.trim().to_string()).unwrap_or(name);
        let cmd = fs::read(base.join("cmdline"))
            .map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().to_string())
            .unwrap_or_default();
        Some(ProcInfo { pid, ppid, name: comm, cmd, cpu: 0.0, mem_kb: rss * 4, zombie: matches!(state, 'Z' | 'X') })
    }

    /// The busiest processes, by CPU over a short sample, then by memory.
    pub fn processes(&self, limit: usize) -> Result<Vec<ProcInfo>, String> {
        let first: std::collections::HashMap<u32, u64> =
            self.pids().into_iter().filter_map(|p| self.read_stat(p).map(|s| (p, s.3))).collect();
        if first.is_empty() {
            return Err(format!("could not read the processes from {}", self.proc_root.display()));
        }
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(250));
        let secs = start.elapsed().as_secs_f64().max(0.001);
        let mut out: Vec<ProcInfo> = Vec::new();
        for pid in self.pids() {
            let Some(mut p) = self.process(pid) else { continue };
            if p.zombie {
                continue;
            }
            let now = self.read_stat(pid).map(|s| s.3).unwrap_or(0);
            let before = first.get(&pid).copied().unwrap_or(now);
            // the kernel counts in ticks of 1/100 s on Linux
            p.cpu = (now.saturating_sub(before) as f64 / 100.0) / secs * 100.0;
            out.push(p);
        }
        out.sort_by(|a, b| {
            b.cpu.partial_cmp(&a.cpu).unwrap_or(std::cmp::Ordering::Equal).then(b.mem_kb.cmp(&a.mem_kb))
        });
        out.truncate(limit.max(1));
        Ok(out)
    }

    /// Processes whose name is `name` (any case), or whose program file is.
    pub fn pids_named(&self, name: &str) -> Vec<u32> {
        let want = name.trim().to_lowercase();
        if want.is_empty() {
            return Vec::new();
        }
        let mut v: Vec<u32> = self
            .pids()
            .into_iter()
            .filter(|pid| {
                self.process(*pid).is_some_and(|p| {
                    let exe = p.cmd.split(' ').next().unwrap_or("").rsplit('/').next().unwrap_or("").to_lowercase();
                    !p.zombie && (p.name.to_lowercase() == want || exe == want)
                })
            })
            .collect();
        v.sort_unstable();
        v
    }

    /// Ask a process to stop (SIGTERM), or make it (SIGKILL), and wait a
    /// moment to see it go. `Ok(true)` when it is gone.
    pub fn kill(&self, pid: u32, force: bool) -> Result<bool, String> {
        let exe = self.system_program("kill").ok_or_else(|| missing("kill"))?;
        let sig = if force { "-KILL" } else { "-TERM" };
        self.run_at(&exe, "kill", &[sig, &pid.to_string()], None)?;
        let gone = || self.process(pid).is_none_or(|p| p.zombie);
        for _ in 0..30 {
            if gone() {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(gone())
    }

    // ---------------- sound ----------------

    /// The volume now, in words ("40%", "40%, muted").
    pub fn volume(&self) -> Result<String, String> {
        match self.first_of(&["wpctl", "pactl", "amixer"]) {
            Some("wpctl") => {
                let out = self.run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"], None)?;
                let level = out
                    .split_whitespace()
                    .find_map(|w| w.parse::<f64>().ok())
                    .map(|v| format!("{}%", (v * 100.0).round() as i64))
                    .unwrap_or_else(|| out.trim().to_string());
                Ok(if out.contains("MUTED") { format!("{level}, muted") } else { level })
            }
            Some("pactl") => {
                let out = self.run("pactl", &["get-sink-volume", "@DEFAULT_SINK@"], None)?;
                let level = first_percent(&out).unwrap_or_else(|| out.trim().to_string());
                let muted = self
                    .run("pactl", &["get-sink-mute", "@DEFAULT_SINK@"], None)
                    .map(|m| m.to_lowercase().contains("yes"))
                    .unwrap_or(false);
                Ok(if muted { format!("{level}, muted") } else { level })
            }
            Some(_) => {
                let out = self.run("amixer", &["get", "Master"], None)?;
                let level = first_percent(&out).unwrap_or_else(|| out.trim().to_string());
                Ok(if out.contains("[off]") { format!("{level}, muted") } else { level })
            }
            None => Err(missing("wpctl (PipeWire), pactl (PulseAudio) or amixer (ALSA)")),
        }
    }

    /// Change the volume; answers the volume after.
    pub fn set_volume(&self, change: Volume) -> Result<String, String> {
        let pct = |n: u8| format!("{}%", n.min(150));
        match self.first_of(&["wpctl", "pactl", "amixer"]) {
            Some("wpctl") => {
                let sink = "@DEFAULT_AUDIO_SINK@";
                match change {
                    Volume::Set(n) => self.run("wpctl", &["set-volume", sink, &pct(n.min(100))], None)?,
                    Volume::Up(n) => {
                        self.run("wpctl", &["set-volume", "-l", "1.0", sink, &format!("{}+", pct(n))], None)?
                    }
                    Volume::Down(n) => self.run("wpctl", &["set-volume", sink, &format!("{}-", pct(n))], None)?,
                    Volume::Mute => self.run("wpctl", &["set-mute", sink, "1"], None)?,
                    Volume::Unmute => self.run("wpctl", &["set-mute", sink, "0"], None)?,
                    Volume::ToggleMute => self.run("wpctl", &["set-mute", sink, "toggle"], None)?,
                };
            }
            Some("pactl") => {
                let sink = "@DEFAULT_SINK@";
                match change {
                    Volume::Set(n) => self.run("pactl", &["set-sink-volume", sink, &pct(n.min(100))], None)?,
                    Volume::Up(n) => self.run("pactl", &["set-sink-volume", sink, &format!("+{}", pct(n))], None)?,
                    Volume::Down(n) => self.run("pactl", &["set-sink-volume", sink, &format!("-{}", pct(n))], None)?,
                    Volume::Mute => self.run("pactl", &["set-sink-mute", sink, "1"], None)?,
                    Volume::Unmute => self.run("pactl", &["set-sink-mute", sink, "0"], None)?,
                    Volume::ToggleMute => self.run("pactl", &["set-sink-mute", sink, "toggle"], None)?,
                };
            }
            Some(_) => {
                let arg = match change {
                    Volume::Set(n) => pct(n.min(100)),
                    Volume::Up(n) => format!("{}+", pct(n)),
                    Volume::Down(n) => format!("{}-", pct(n)),
                    Volume::Mute => "mute".to_string(),
                    Volume::Unmute => "unmute".to_string(),
                    Volume::ToggleMute => "toggle".to_string(),
                };
                self.run("amixer", &["set", "Master", &arg], None)?;
            }
            None => return Err(missing("wpctl (PipeWire), pactl (PulseAudio) or amixer (ALSA)")),
        }
        self.volume()
    }

    // ---------------- screen, notices, opening ----------------

    /// Lock the screen; answers which program did it.
    pub fn lock(&self) -> Result<&'static str, String> {
        if self.which("loginctl").is_some() {
            self.run("loginctl", &["lock-session"], None)?;
            return Ok("loginctl");
        }
        if self.which("xdg-screensaver").is_some() {
            self.run("xdg-screensaver", &["lock"], None)?;
            return Ok("xdg-screensaver");
        }
        Err(missing("loginctl (systemd) or xdg-screensaver (xdg-utils)"))
    }

    pub fn notify(&self, title: &str, body: &str) -> Result<(), String> {
        let mut args = vec!["-a", "Stick", "--", title];
        if !body.is_empty() {
            args.push(body);
        }
        self.run("notify-send", &args, None).map(|_| ())
    }

    /// Open a link or file in its usual app. The app keeps running after.
    pub fn open(&self, target: &str) -> Result<(), String> {
        let exe = self.which("xdg-open").ok_or_else(|| missing("xdg-open (xdg-utils)"))?;
        let mut child = Command::new(exe)
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("xdg-open failed to start: {e}"))?;
        for _ in 0..30 {
            match child.try_wait() {
                Ok(Some(st)) if st.success() => return Ok(()),
                Ok(Some(_)) => return Err("xdg-open could not open it (no app for that kind of thing?)".to_string()),
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(format!("xdg-open: {e}")),
            }
        }
        Ok(())
    }

    // ---------------- clipboard ----------------

    pub fn clipboard_read(&self) -> Result<String, String> {
        match self.first_of(&["wl-paste", "xclip", "xsel"]) {
            Some("wl-paste") => self.run("wl-paste", &["--no-newline"], None),
            Some("xclip") => self.run("xclip", &["-selection", "clipboard", "-o"], None),
            Some(_) => self.run("xsel", &["--clipboard", "--output"], None),
            None => Err(missing("wl-clipboard (Wayland), xclip or xsel")),
        }
    }

    pub fn clipboard_write(&self, text: &str) -> Result<(), String> {
        let input = Some(text.as_bytes());
        match self.first_of(&["wl-copy", "xclip", "xsel"]) {
            Some("wl-copy") => self.run("wl-copy", &[], input),
            Some("xclip") => self.run("xclip", &["-selection", "clipboard", "-i"], input),
            Some(_) => self.run("xsel", &["--clipboard", "--input"], input),
            None => Err(missing("wl-clipboard (Wayland), xclip or xsel")),
        }
        .map(|_| ())
    }

    // ---------------- disk and battery ----------------

    /// Space on the drives holding `paths`, one line per drive.
    pub fn disk(&self, paths: &[PathBuf]) -> Result<Vec<DiskInfo>, String> {
        let exe = self.system_program("df").ok_or_else(|| missing("df (coreutils)"))?;
        let mut args: Vec<String> = vec!["-P".into(), "-k".into()];
        args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run_at(&exe, "df", &refs, None)?;
        let mut seen: Vec<DiskInfo> = Vec::new();
        for line in out.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 6 {
                continue;
            }
            let num = |i: usize| cols[i].parse::<u64>().unwrap_or(0);
            let d = DiskInfo { mount: cols[5..].join(" "), total_kb: num(1), used_kb: num(2), free_kb: num(3) };
            if !seen.iter().any(|s| s.mount == d.mount) {
                seen.push(d);
            }
        }
        if seen.is_empty() {
            return Err("df gave no answer I can read".to_string());
        }
        Ok(seen)
    }

    /// The batteries, from /sys/class/power_supply. Empty on a computer with none.
    pub fn batteries(&self) -> (Vec<Battery>, Option<bool>) {
        let dir = self.sys_root.join("class/power_supply");
        let mut out = Vec::new();
        let mut on_power = None;
        let Ok(rd) = fs::read_dir(&dir) else {
            return (out, on_power);
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            let read = |f: &str| fs::read_to_string(p.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
            match read("type").as_str() {
                "Battery" => out.push(Battery {
                    name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    percent: read("capacity").parse::<u8>().ok().or_else(|| {
                        let now: f64 = read("energy_now").parse().or_else(|_| read("charge_now").parse()).ok()?;
                        let full: f64 = read("energy_full").parse().or_else(|_| read("charge_full").parse()).ok()?;
                        (full > 0.0).then(|| ((now / full) * 100.0).round().min(100.0) as u8)
                    }),
                    status: read("status"),
                }),
                "Mains" | "USB" => {
                    if read("online") == "1" {
                        on_power = Some(true);
                    } else if on_power.is_none() {
                        on_power = Some(false);
                    }
                }
                _ => {}
            }
        }
        (out, on_power)
    }
}

fn missing(what: &str) -> String {
    format!("{what} is not installed on this computer; install it and ask again")
}

fn first_percent(text: &str) -> Option<String> {
    let i = text.find('%')?;
    let start = text[..i].rfind(|c: char| !c.is_ascii_digit()).map_or(0, |j| j + 1);
    let n = &text[start..i];
    (!n.is_empty()).then(|| format!("{n}%"))
}

// ---------------- the trash ----------------

/// The trash folder of the freedesktop spec: $XDG_DATA_HOME/Trash, else
/// ~/.local/share/Trash.
pub fn home_trash() -> PathBuf {
    if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("Trash");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
    home.join(".local/share/Trash")
}

fn trash_encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Put `file` (an absolute path) in the trash at `trash`: the info file is
/// made first, with a name no other item has, then the file is moved in under
/// the same name. Nothing is ever deleted. Answers the name it has in the trash.
pub fn trash_file(file: &Path, trash: &Path) -> Result<String, String> {
    let files = trash.join("files");
    let info = trash.join("info");
    fs::create_dir_all(&files).map_err(|e| format!("could not make the trash folder: {e}"))?;
    fs::create_dir_all(&info).map_err(|e| format!("could not make the trash folder: {e}"))?;
    let base = file.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("that has no file name")?;
    let when = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let body = format!("[Trash Info]\nPath={}\nDeletionDate={when}\n", trash_encode(&file.to_string_lossy()));
    for n in 1..10_000u32 {
        let name = if n == 1 { base.clone() } else { format!("{base}.{n}") };
        if files.join(&name).symlink_metadata().is_ok() {
            continue;
        }
        let info_path = info.join(format!("{name}.trashinfo"));
        let mut f = match fs::OpenOptions::new().write(true).create_new(true).open(&info_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("could not write to the trash: {e}")),
        };
        if let Err(e) = f.write_all(body.as_bytes()) {
            let _ = fs::remove_file(&info_path);
            return Err(format!("could not write to the trash: {e}"));
        }
        drop(f);
        return match fs::rename(file, files.join(&name)) {
            Ok(()) => Ok(name),
            Err(e) => {
                let _ = fs::remove_file(&info_path);
                if e.raw_os_error() == Some(18) {
                    Err("it is on another drive than the trash, so I left it where it is".to_string())
                } else {
                    Err(format!("could not move it to the trash: {e}"))
                }
            }
        };
    }
    Err("the trash already holds too many files of that name".to_string())
}

/// A file time as the local date and time ("2026-12-30 14:05").
pub fn local_time(t: std::time::SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%Y-%m-%d %H:%M").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_percent_is_read_out_of_mixer_answers() {
        assert_eq!(first_percent("Volume: front-left: 26214 /  40% / -23.88 dB").as_deref(), Some("40%"));
        assert_eq!(first_percent("Mono: Playback 52 [81%] [-12.00dB] [on]").as_deref(), Some("81%"));
        assert_eq!(first_percent("no number"), None);
    }

    #[test]
    fn a_trash_path_is_written_as_the_spec_says() {
        assert_eq!(trash_encode("/home/a/My File#1.pdf"), "/home/a/My%20File%231.pdf");
    }
}
