//! Backups of his own folders (`pc_backup`): a folder inside `pc.folders`
//! copied to a disk he names (a second drive, a USB disk, a mounted share)
//! or to a folder on his Google Drive, on a schedule he chose.
//!
//! The approach follows restic's and rsync's: a manifest of every file's
//! size, change time and SHA-256, kept in Stick's store, so a run copies only
//! what changed, and a changed file's earlier copy is kept as a dated
//! version. On a disk the last `keep` versions are kept and older ones past
//! that are deleted; that is the only thing ever deleted at the target. On
//! Drive the earlier content stays as Drive's own version history. A file he
//! deletes stays in the backup. With a password he set through the secure
//! link, every copy is encrypted (Fernet: AES-128-CBC with HMAC-SHA256, the
//! key drawn from the password with PBKDF2).
//!
//! Setting one up and restoring wait for his tap. A restore never
//! overwrites: the file comes back under a new name next to the original.
//! The private places (keys, .env files, browser profiles, Stick's own
//! folder) are left out, as they are for the other file tools.

#![deny(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stick_core::clock::Clock;
use stick_core::{tz, AccessMode, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_integrations::google::auth::GoogleAuth;
use stick_integrations::google::gdrive;
use stick_safety::{crypto, deny, fernet, secrets};

use crate::tools::ApprovalBroker;
use crate::tools_approval::{str_arg, ApprovalNonces};
use crate::tools_pc::{plural, private_reason, size_words, tilde, walk, Folders, Seen};

/// The secret that holds his backup password, entered through the secure link.
pub(crate) const PASSWORD_SECRET: &str = "STICK_BACKUP_PASSWORD";
const ROUNDS: u32 = 200_000;
const DEFAULT_KEEP: u64 = 5;
const MAX_KEEP: u64 = 50;
/// What one Drive upload from here carries.
const DRIVE_MAX: u64 = 50 * 1024 * 1024;
/// An encrypted copy is made in memory.
const ENCRYPT_MAX: u64 = 256 * 1024 * 1024;
const MAX_FAILED_SHOWN: usize = 8;

/// One backup he set up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Job {
    pub(crate) id: i64,
    /// The folder, as it really is (links resolved).
    pub(crate) source: String,
    /// "disk" or "drive".
    pub(crate) target: String,
    /// The disk folder, or the Drive folder's name ("Backups/College").
    pub(crate) dest: String,
    pub(crate) keep: u64,
    pub(crate) encrypt: bool,
    #[serde(default)]
    pub(crate) salt: String,
    #[serde(default = "default_rounds")]
    pub(crate) rounds: u32,
    pub(crate) cadence: String,
    #[serde(default)]
    pub(crate) schedule_id: Option<i64>,
}

fn default_rounds() -> u32 {
    ROUNDS
}

/// What the store remembers of one file at the target.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Entry {
    size: u64,
    mtime: f64,
    hash: String,
    /// When the copy at the target was made.
    copied_at: f64,
    #[serde(default)]
    drive_id: String,
    /// Earlier copies kept on a disk: (when it was made, its file name).
    #[serde(default)]
    versions: Vec<(f64, String)>,
}

/// The last run of a backup.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct LastRun {
    pub(crate) at: f64,
    pub(crate) copied: usize,
    pub(crate) unchanged: usize,
    pub(crate) bytes: u64,
    pub(crate) failed: Vec<String>,
    /// Why the whole run could not happen, when it could not.
    #[serde(default)]
    pub(crate) error: String,
}

fn job_key(id: i64) -> String {
    format!("backup:job:{id}")
}
fn file_prefix(id: i64) -> String {
    format!("backup:file:{id}:")
}
fn dir_key(id: i64, rel_dir: &str) -> String {
    format!("backup:dir:{id}:{rel_dir}")
}
fn last_key(id: i64) -> String {
    format!("backup:last:{id}")
}

/// Set once a run has left its mark file on a disk target.
fn mark_key(id: i64) -> String {
    format!("backup:marked:{id}")
}

pub(crate) fn jobs(store: &dyn Store) -> Vec<Job> {
    let mut out: Vec<Job> = store
        .kv_prefix("backup:job:")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, v)| serde_json::from_str(&v).ok())
        .collect();
    out.sort_by_key(|j| j.id);
    out
}

fn job(store: &dyn Store, id: i64) -> Option<Job> {
    store.kv_get(&job_key(id)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

pub(crate) fn last_run(store: &dyn Store, id: i64) -> Option<LastRun> {
    store.kv_get(&last_key(id)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

fn manifest(store: &dyn Store, id: i64) -> std::collections::HashMap<String, Entry> {
    let prefix = file_prefix(id);
    store
        .kv_prefix(&prefix)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?.to_string(), serde_json::from_str(&v).ok()?)))
        .collect()
}

fn put_entry(store: &dyn Store, id: i64, rel: &str, e: &Entry) {
    if let Ok(v) = serde_json::to_string(e) {
        let _ = store.kv_set(&format!("{}{rel}", file_prefix(id)), &v);
    }
}

/// The backup job a schedule's words name, as setup writes them.
pub(crate) fn job_of(text: &str) -> Option<i64> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\(backup job (\d+)\)\s*$").unwrap());
    re.captures(text.trim())?.get(1)?.as_str().parse().ok()
}

/// The brief's lines: one for each backup whose last run, in the last day
/// and a bit, had a failure. Nothing when every run went through.
pub(crate) fn brief_lines(store: &dyn Store, now: f64) -> Vec<String> {
    jobs(store)
        .iter()
        .filter_map(|j| {
            let last = last_run(store, j.id)?;
            if now - last.at > 30.0 * 3600.0 || (last.failed.is_empty() && last.error.is_empty()) {
                return None;
            }
            let what = if last.error.is_empty() {
                format!("{} not copied", plural(last.failed.len(), "file"))
            } else {
                "it did not run".to_string()
            };
            Some(format!(
                "Backup of {} {}: {what}. Say \"list my backups\" for why.",
                tilde(Path::new(&j.source)),
                where_words(j)
            ))
        })
        .collect()
}

fn where_words(j: &Job) -> String {
    if j.target == "drive" {
        format!("to Drive ({})", j.dest)
    } else {
        format!("to {}", tilde(Path::new(&j.dest)))
    }
}

/// Backups running now, by Stick's folder and job.
fn running() -> &'static Mutex<HashSet<String>> {
    static R: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashSet::new()))
}

fn secs(t: SystemTime) -> f64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Google Drive, when his account is connected.
#[derive(Clone)]
pub(crate) struct DriveKit {
    pub(crate) auth: GoogleAuth,
    pub(crate) base: String,
    pub(crate) upload: String,
}

impl DriveKit {
    pub(crate) fn new(auth: GoogleAuth) -> Self {
        Self { auth, base: gdrive::DEFAULT_BASE_URL.to_string(), upload: gdrive::DEFAULT_UPLOAD_URL.to_string() }
    }
}

pub(crate) struct PcBackupTool {
    folders: Folders,
    deny_cfg: Option<deny::DenyConfig>,
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    tz: String,
    nonces: Arc<ApprovalNonces>,
    broker: Arc<dyn ApprovalBroker>,
    drive: Option<DriveKit>,
    rounds: u32,
    /// Programs on PATH that do this job too, named once on the setup reply.
    path_dirs: Option<Vec<PathBuf>>,
}

/// One file that changed since the last run.
struct Change {
    rel: String,
    path: PathBuf,
    size: u64,
    mtime: f64,
    hash: String,
}

impl PcBackupTool {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        folders: Folders,
        deny_cfg: Option<deny::DenyConfig>,
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        tz: String,
        nonces: Arc<ApprovalNonces>,
        broker: Arc<dyn ApprovalBroker>,
        drive: Option<DriveKit>,
    ) -> Self {
        Self { folders, deny_cfg, store, clock, tz, nonces, broker, drive, rounds: ROUNDS, path_dirs: None }
    }

    #[cfg(test)]
    fn with_rounds(mut self, rounds: u32) -> Self {
        self.rounds = rounds;
        self
    }

    #[cfg(test)]
    fn with_path(mut self, dirs: Vec<PathBuf>) -> Self {
        self.path_dirs = Some(dirs);
        self
    }

    fn when(&self, t: f64) -> String {
        tz::fmt_in(&self.tz, t, "%a %d %b %H:%M").unwrap_or_else(|_| format!("{t:.0}"))
    }

    fn stamp(&self, t: f64) -> String {
        tz::fmt_in(&self.tz, t, "%Y-%m-%d_%H%M%S").unwrap_or_else(|_| format!("{t:.0}"))
    }

    /// restic or rclone, when one is installed: a line saying it could do this too.
    fn other_programs(&self) -> String {
        let dirs: Vec<PathBuf> = self.path_dirs.clone().unwrap_or_else(|| {
            std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default()
        });
        let found: Vec<&str> =
            ["restic", "rclone"].into_iter().filter(|p| dirs.iter().any(|d| d.join(p).is_file())).collect();
        if found.is_empty() {
            String::new()
        } else {
            format!(
                " ({} is installed on this computer too, if he'd rather it did this job; this backup doesn't need it.)",
                found.join(" and ")
            )
        }
    }

    fn password_key(&self, j: &Job, data_dir: &Path) -> Result<Option<String>, String> {
        if !j.encrypt {
            return Ok(None);
        }
        let pw = secrets::value_in(data_dir, PASSWORD_SECRET).ok_or_else(|| {
            "the backup password isn't saved any more, so nothing was copied; set it again through the secure link"
                .to_string()
        })?;
        let salt = crate::tools_backup::unhex(&j.salt).ok_or("the backup's salt is damaged")?;
        Ok(Some(fernet::key_from_password(&pw, &salt, j.rounds)))
    }

    // ---------------- setup ----------------

    async fn setup(&self, args: &Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let approved = self.nonces.consume_if_valid("pc_backup", args).is_some();
        let (_, clean) = ApprovalNonces::strip_nonce(args);
        let fail = |e: String| Ok(ToolOutput::err(format!("{e}. Nothing was set up.")));
        let source = match self.folders.resolve(str_arg(&clean, "folder"), true, &ctx.data_dir, self.deny_cfg.as_ref())
        {
            Ok(p) if p.is_dir() => p,
            Ok(p) => return fail(format!("error: {} is a file; name the folder to back up", tilde(&p))),
            Err(e) => return fail(e),
        };
        let to = str_arg(&clean, "to");
        let (target, dest) = if let Some(name) = to.strip_prefix("drive:").or((to == "drive").then_some("")) {
            let name = name.trim().trim_matches('/');
            let name = if name.is_empty() {
                format!(
                    "Stick backup of {}",
                    source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                )
            } else {
                name.to_string()
            };
            if self.drive.is_none() {
                return fail(
                    "error: his Google account isn't connected, so there is no Drive to back up to".to_string(),
                );
            }
            if name.split('/').any(|p| p.trim().is_empty() || p.len() > 200) {
                return fail("error: give the Drive folder as a plain name, like drive:College backup".to_string());
            }
            ("drive".to_string(), name)
        } else {
            if to.is_empty() {
                return fail(
                    "error: say where it goes in to: a folder on a disk (/media/him/Backup) or drive:FolderName"
                        .to_string(),
                );
            }
            if to.split('/').any(|c| c == "..") {
                return fail(format!("refused: {to} climbs out with '..'"));
            }
            let expanded = PathBuf::from(stick_safety::pathutil::expanduser(to));
            if !expanded.is_absolute() {
                return fail(format!("error: give the disk folder in full, like /media/him/Backup, not {to}"));
            }
            let Ok(real) = fs::canonicalize(&expanded) else {
                return fail(format!("error: {} isn't there; is the disk plugged in and mounted?", tilde(&expanded)));
            };
            if !real.is_dir() {
                return fail(format!("error: {} is a file, not a folder", tilde(&real)));
            }
            if let Some(why) = private_reason(&real, &ctx.data_dir, self.deny_cfg.as_ref()) {
                return fail(why);
            }
            if real.starts_with(&source) || source.starts_with(&real) {
                return fail(
                    "error: the backup can't go inside the folder it backs up, or the other way round".to_string(),
                );
            }
            ("disk".to_string(), real.to_string_lossy().into_owned())
        };
        let every = match str_arg(&clean, "every") {
            "" | "daily" | "day" | "nightly" | "every night" | "every day" => "daily",
            "hourly" | "hour" => "hourly",
            "weekly" | "week" => "weekly",
            other => return fail(format!("error: every is daily, hourly or weekly, not {other}")),
        };
        let at = match str_arg(&clean, "at") {
            "" => "02:00".to_string(),
            t => match stick_core::dates::parse_clock_hm(t) {
                Some((h, m)) => format!("{h:02}:{m:02}"),
                None => return fail(format!("error: {t} is not a time of day")),
            },
        };
        let keep = clean.get("keep").and_then(Value::as_u64).unwrap_or(DEFAULT_KEEP).clamp(1, MAX_KEEP);
        let encrypt = clean.get("encrypt").and_then(Value::as_bool).unwrap_or(false);
        let source_s = source.to_string_lossy().into_owned();
        if jobs(self.store.as_ref()).iter().any(|j| j.source == source_s && j.target == target && j.dest == dest) {
            return Ok(ToolOutput::ok(format!(
                "That backup is already set up ({} {}); nothing changed.",
                tilde(&source),
                if target == "drive" {
                    format!("to Drive ({dest})")
                } else {
                    format!("to {}", tilde(Path::new(&dest)))
                }
            )));
        }
        if encrypt && !secrets::saved_in(&ctx.data_dir, PASSWORD_SECRET) {
            return Ok(ToolOutput::err(format!(
                "The backup password isn't set yet, so nothing was set up. Call request_secret with name {PASSWORD_SECRET} and hosts [\"localhost\"] so he types it in the secure form (never in the chat), then call setup again once he says it's in. He must keep it safe: without it the backup can't be opened."
            )));
        }
        let cadence = match every {
            "hourly" => "every hour".to_string(),
            "weekly" => format!("every Sunday at {at}"),
            _ => format!("every day at {at}"),
        };
        let where_ =
            if target == "drive" { format!("the Google Drive folder \"{dest}\"") } else { tilde(Path::new(&dest)) };
        if !approved {
            let card = json!({
                "action": "setup", "folder": source_s, "to": if target == "drive" { format!("drive:{dest}") } else { dest.clone() },
                "every": every, "at": at, "keep": keep, "encrypt": encrypt,
            });
            let kept = if target == "drive" {
                "Drive keeps a changed file's earlier content in its own version history. Nothing is deleted there."
                    .to_string()
            } else {
                format!("The last {keep} earlier versions of a changed file are kept; older versions past that are deleted at the target, and nothing else is.")
            };
            let title = format!("Back up {} to {where_}, {cadence}?", tilde(&source));
            let detail = format!(
                "{title}\nOnly files that changed since the last run are copied. {kept} A file you delete stays in the backup. Keys, .env files and browser profiles are left out.{}",
                if encrypt { " Every copy is encrypted with your backup password." } else { "" }
            );
            return self.nonces.ask_card(Some(self.broker.as_ref()), ctx, "pc_backup", card, title, detail).await;
        }
        // his tap: the job, and its schedule
        let now = self.clock.now_unix();
        let id = self.store.kv_get("backup:next_id").ok().flatten().and_then(|v| v.parse::<i64>().ok()).unwrap_or(1);
        let _ = self.store.kv_set("backup:next_id", &(id + 1).to_string());
        let salt = if encrypt {
            match crypto::random_bytes(16) {
                Ok(b) => crypto::hex_encode(&b),
                Err(e) => return fail(format!("error: {e}")),
            }
        } else {
            String::new()
        };
        let (hh, mm) =
            at.split_once(':').map_or((2, 0), |(h, m)| (h.parse::<u32>().unwrap_or(2), m.parse::<u32>().unwrap_or(0)));
        let (every_s, cron) = match every {
            "hourly" => (Some(3600), None),
            "weekly" => (None, Some(format!("{mm} {hh} * * 0"))),
            _ => (None, Some(format!("{mm} {hh} * * *"))),
        };
        let next_due = match (&cron, every_s) {
            (Some(c), _) => match crate::cron::cron_next(c, now, &self.tz) {
                Ok(t) => t,
                Err(e) => return fail(format!("error: {e}")),
            },
            (None, Some(s)) => now + s as f64,
            _ => now + 86_400.0,
        };
        let text = format!(
            "Back up {} {} (backup job {id})",
            tilde(&source),
            if target == "drive" { format!("to Drive ({dest})") } else { format!("to {}", tilde(Path::new(&dest))) }
        );
        let sid =
            match self.store.schedule_add(every_s, next_due, &text, cron.as_deref(), false, "owner", "owner", false) {
                Ok(s) => s,
                Err(e) => return fail(format!("error: could not set the schedule: {e}")),
            };
        let j = Job {
            id,
            source: source_s,
            target,
            dest,
            keep,
            encrypt,
            salt,
            rounds: self.rounds,
            cadence: cadence.clone(),
            schedule_id: Some(sid),
        };
        let _ = self.store.kv_set(&job_key(id), &serde_json::to_string(&j).unwrap_or_default());
        Ok(ToolOutput::ok(format!(
            "Set up: {} goes to {where_} {cadence}; the first run is {}. Say \"back up now\" to run it straight away.{}",
            tilde(&source),
            self.when(next_due),
            self.other_programs()
        )))
    }

    // ---------------- run ----------------

    /// The files that changed since the last run, with their hashes; a file
    /// only touched (same content) has its time noted and is not copied.
    fn changes(
        store: &dyn Store,
        deny_cfg: Option<&deny::DenyConfig>,
        j: &Job,
        data_dir: &Path,
    ) -> (Vec<Change>, usize) {
        let source = PathBuf::from(&j.source);
        let mut seen: Vec<Seen> = Vec::new();
        walk(&source, data_dir, deny_cfg, &mut seen);
        let known = manifest(store, j.id);
        let mut out = Vec::new();
        let mut unchanged = 0usize;
        for s in seen.into_iter().filter(|s| !s.is_dir) {
            let Ok(rel) = s.path.strip_prefix(&source) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            let mtime = secs(s.modified);
            if let Some(e) = known.get(&rel) {
                if e.size == s.size && (e.mtime - mtime).abs() < 0.001 {
                    unchanged += 1;
                    continue;
                }
            }
            let hash = match crypto::sha256_file(&s.path) {
                Ok(h) => crypto::hex_encode(&h),
                Err(_) => String::new(),
            };
            if let Some(e) = known.get(&rel) {
                if !hash.is_empty() && e.hash == hash {
                    let mut e = e.clone();
                    e.mtime = mtime;
                    e.size = s.size;
                    put_entry(store, j.id, &rel, &e);
                    unchanged += 1;
                    continue;
                }
            }
            out.push(Change { rel, path: s.path, size: s.size, mtime, hash });
        }
        (out, unchanged)
    }

    fn bytes_for(&self, c: &Change, key: Option<&str>, cap: Option<u64>) -> Result<Vec<u8>, String> {
        if let Some(cap) = cap {
            if c.size > cap {
                return Err(format!(
                    "it is {}, more than the {} a backup copy from here takes",
                    size_words(c.size),
                    size_words(cap)
                ));
            }
        }
        if key.is_some() && c.size > ENCRYPT_MAX {
            return Err(format!("it is {}, too big to encrypt here", size_words(c.size)));
        }
        let data = fs::read(&c.path).map_err(|e| e.to_string())?;
        match key {
            Some(k) => fernet::encrypt(k.as_bytes(), &data, self.clock.now_unix() as u64)
                .map(String::into_bytes)
                .ok_or_else(|| "it could not be encrypted".to_string()),
            None => Ok(data),
        }
    }

    /// One changed file onto the disk: the earlier copy becomes a dated
    /// version, and versions past `keep` are deleted.
    fn to_disk(&self, j: &Job, c: &Change, key: Option<&str>, now: f64) -> Result<(), String> {
        let name = Path::new(&j.source).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let base = Path::new(&j.dest).join(&name);
        let suffix = if key.is_some() { ".enc" } else { "" };
        let target = base.join(format!("{}{suffix}", c.rel));
        let vdir = Path::new(&j.dest).join(format!("{name}.versions"));
        let mut e = manifest_entry(self.store.as_ref(), j.id, &c.rel).unwrap_or_default();
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if target.exists() && e.copied_at > 0.0 {
            let vname = format!("{}{suffix}~{}", c.rel, self.stamp(e.copied_at));
            let vpath = vdir.join(&vname);
            if let Some(parent) = vpath.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::rename(&target, &vpath)
                .or_else(|_| fs::copy(&target, &vpath).map(|_| ()))
                .map_err(|e| e.to_string())?;
            e.versions.push((e.copied_at, vname));
            e.versions.sort_by(|a, b| a.0.total_cmp(&b.0));
            while e.versions.len() as u64 > j.keep {
                let (_, old) = e.versions.remove(0);
                let _ = fs::remove_file(vdir.join(old));
            }
        }
        let tmp = target.with_file_name(format!(
            ".{}.stick-part",
            target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        ));
        if key.is_some() {
            let data = self.bytes_for(c, key, None)?;
            fs::write(&tmp, data).map_err(|e| e.to_string())?;
        } else {
            fs::copy(&c.path, &tmp).map_err(|e| e.to_string())?;
        }
        fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
        e.size = c.size;
        e.mtime = c.mtime;
        e.hash = c.hash.clone();
        e.copied_at = now;
        put_entry(self.store.as_ref(), j.id, &c.rel, &e);
        Ok(())
    }

    async fn drive_dir(&self, kit: &DriveKit, j: &Job, rel_dir: &str) -> Result<String, String> {
        if let Some(id) = self.store.kv_get(&dir_key(j.id, rel_dir)).ok().flatten() {
            return Ok(id);
        }
        let (parent, name) = match rel_dir.rsplit_once('/') {
            Some((p, n)) => (Box::pin(self.drive_dir(kit, j, p)).await?, n.to_string()),
            None if rel_dir.is_empty() => {
                let mut parent: Option<String> = None;
                for part in j.dest.split('/').filter(|p| !p.trim().is_empty()) {
                    parent = Some(gdrive::folder_in(&kit.auth, &kit.base, part.trim(), parent.as_deref()).await?);
                }
                let id = parent.ok_or("no Drive folder name")?;
                let _ = self.store.kv_set(&dir_key(j.id, ""), &id);
                return Ok(id);
            }
            None => (Box::pin(self.drive_dir(kit, j, "")).await?, rel_dir.to_string()),
        };
        let id = gdrive::folder_in(&kit.auth, &kit.base, &name, Some(&parent)).await?;
        let _ = self.store.kv_set(&dir_key(j.id, rel_dir), &id);
        Ok(id)
    }

    async fn to_drive(&self, kit: &DriveKit, j: &Job, c: &Change, key: Option<&str>, now: f64) -> Result<u64, String> {
        let data = self.bytes_for(c, key, Some(DRIVE_MAX))?;
        let sent = data.len() as u64;
        let mut e = manifest_entry(self.store.as_ref(), j.id, &c.rel).unwrap_or_default();
        if !e.drive_id.is_empty() {
            gdrive::replace_content(&kit.auth, &kit.upload, &e.drive_id, data).await?;
        } else {
            let (rel_dir, file) = c.rel.rsplit_once('/').unwrap_or(("", &c.rel));
            let parent = self.drive_dir(kit, j, rel_dir).await?;
            let name = if key.is_some() { format!("{file}.enc") } else { file.to_string() };
            e.drive_id = gdrive::upload_into(&kit.auth, &kit.upload, &parent, &name, data).await?;
        }
        e.size = c.size;
        e.mtime = c.mtime;
        e.hash = c.hash.clone();
        e.copied_at = now;
        put_entry(self.store.as_ref(), j.id, &c.rel, &e);
        Ok(sent)
    }

    /// Runs one backup and says how it went.
    pub(crate) async fn run_job(&self, id: i64, data_dir: &Path) -> ToolOutput {
        let Some(j) = job(self.store.as_ref(), id) else {
            return ToolOutput::err(format!("error: there is no backup {id}; list them to see which there are"));
        };
        let key = format!("{}:{id}", self.store.data_dir().display());
        if !running().lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone()) {
            return ToolOutput::err(format!("The backup of {} is already running.", tilde(Path::new(&j.source))));
        }
        let out = self.run_inner(&j, data_dir).await;
        running().lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        out
    }

    async fn run_inner(&self, j: &Job, data_dir: &Path) -> ToolOutput {
        let now = self.clock.now_unix();
        let shown = tilde(Path::new(&j.source));
        let stop = |why: String| {
            let last = LastRun { at: now, error: why.clone(), ..Default::default() };
            let _ = self.store.kv_set(&last_key(j.id), &serde_json::to_string(&last).unwrap_or_default());
            ToolOutput::err(format!("The backup of {shown} {} didn't run: {why}.", where_words(j)))
        };
        if !Path::new(&j.source).is_dir() {
            return stop(format!("{shown} isn't there any more"));
        }
        if j.target == "disk" && !Path::new(&j.dest).is_dir() {
            return stop(format!("{} isn't there; is the disk plugged in and mounted?", tilde(Path::new(&j.dest))));
        }
        // An unplugged disk can leave its empty mount folder behind, and a run
        // would then fill the computer's own drive. Once a run has left its
        // mark on the disk, a folder without the mark is not the backup disk.
        let mark = Path::new(&j.dest).join(format!(".stick-backup-{}", j.id));
        if j.target == "disk" && self.store.kv_get(&mark_key(j.id)).ok().flatten().is_some() && !mark.exists() {
            return stop(format!(
                "{} doesn't look like the backup disk (the mark the last run left there is missing); is the disk plugged in and mounted?",
                tilde(Path::new(&j.dest))
            ));
        }
        let kit = match (&j.target[..], &self.drive) {
            ("drive", Some(k)) => Some(k.clone()),
            ("drive", None) => return stop("his Google account isn't connected any more".to_string()),
            _ => None,
        };
        let key = match self.password_key(j, data_dir) {
            Ok(k) => k,
            Err(e) => return stop(e),
        };
        // the walk and the hashing are plain file work, off the async threads
        let (changes, unchanged) = {
            let (store, deny_cfg, jj, dd) =
                (Arc::clone(&self.store), self.deny_cfg.clone(), j.clone(), data_dir.to_path_buf());
            match tokio::task::spawn_blocking(move || Self::changes(store.as_ref(), deny_cfg.as_ref(), &jj, &dd)).await
            {
                Ok(r) => r,
                Err(e) => return stop(e.to_string()),
            }
        };
        let mut copied = 0usize;
        let mut bytes = 0u64;
        let mut failed: Vec<String> = Vec::new();
        for c in &changes {
            let r = match &kit {
                Some(k) => self.to_drive(k, j, c, key.as_deref(), now).await,
                None => self.to_disk(j, c, key.as_deref(), now).map(|_| c.size),
            };
            match r {
                Ok(n) => {
                    copied += 1;
                    bytes += n;
                }
                Err(e) => failed.push(format!("{} ({e})", c.rel)),
            }
        }
        if j.target == "disk" && fs::write(&mark, b"This folder holds a backup made by Stick.\n").is_ok() {
            let _ = self.store.kv_set(&mark_key(j.id), "1");
        }
        let last = LastRun { at: now, copied, unchanged, bytes, failed: failed.clone(), error: String::new() };
        let _ = self.store.kv_set(&last_key(j.id), &serde_json::to_string(&last).unwrap_or_default());
        let mut text = format!(
            "Backed up {shown} {}: {} copied ({}), {} unchanged",
            where_words(j),
            plural(copied, "file"),
            size_words(bytes),
            unchanged
        );
        if failed.is_empty() {
            text.push('.');
        } else {
            let mut list: Vec<String> = failed.iter().take(MAX_FAILED_SHOWN).cloned().collect();
            if failed.len() > MAX_FAILED_SHOWN {
                list.push(format!("and {} more", failed.len() - MAX_FAILED_SHOWN));
            }
            text.push_str(&format!(", {} not copied: {}.", plural(failed.len(), "file"), list.join("; ")));
        }
        if copied == 0 && !failed.is_empty() {
            ToolOutput::err(text)
        } else {
            ToolOutput::ok(text)
        }
    }

    // ---------------- list ----------------

    fn list(&self) -> String {
        let all = jobs(self.store.as_ref());
        if all.is_empty() {
            return "No backups are set up yet.".to_string();
        }
        let lines: Vec<String> = all
            .iter()
            .map(|j| {
                let last = match last_run(self.store.as_ref(), j.id) {
                    None => "not run yet".to_string(),
                    Some(l) if !l.error.is_empty() => format!("last run {}: didn't run ({})", self.when(l.at), l.error),
                    Some(l) => {
                        let mut s = format!(
                            "last run {}: {} copied, {} unchanged",
                            self.when(l.at),
                            plural(l.copied, "file"),
                            l.unchanged
                        );
                        if !l.failed.is_empty() {
                            s.push_str(&format!(
                                ", not copied: {}",
                                l.failed.iter().take(MAX_FAILED_SHOWN).cloned().collect::<Vec<_>>().join("; ")
                            ));
                        }
                        s
                    }
                };
                let next = j
                    .schedule_id
                    .and_then(|sid| self.store.schedule_get(sid).ok().flatten())
                    .filter(|s| s.active)
                    .map(|s| format!(", next {}", self.when(s.next_due)))
                    .unwrap_or_else(|| ", paused".to_string());
                format!(
                    "{}. {} {}, {}{}{}; {last}",
                    j.id,
                    tilde(Path::new(&j.source)),
                    where_words(j),
                    j.cadence,
                    if j.encrypt { ", encrypted" } else { "" },
                    next
                )
            })
            .collect();
        format!("His backups:\n{}", lines.join("\n"))
    }

    // ---------------- restore ----------------

    /// The cutoff "as it was on that day" asks for: the end of that day.
    fn cutoff(&self, when: &str) -> Result<Option<f64>, String> {
        let now = self.clock.now_unix();
        let low = when.trim().to_lowercase();
        let day_end = |t: f64| tz::end_of_day_unix(&self.tz, t).map_err(|e| e.to_string());
        if low.is_empty() || low == "latest" || low == "last" {
            return Ok(None);
        }
        if low == "today" {
            return Ok(Some(day_end(now)?));
        }
        if low == "yesterday" || low.contains("yesterday") {
            return Ok(Some(day_end(now - 86_400.0)?));
        }
        if let Some(n) = low.strip_suffix(" days ago").and_then(|n| n.trim().parse::<u32>().ok()) {
            return Ok(Some(day_end(now - 86_400.0 * f64::from(n))?));
        }
        let parts: Vec<&str> = low.split('-').collect();
        if let [y, m, d] = parts[..] {
            if let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i64>(), m.parse::<u32>(), d.parse::<u32>()) {
                let zone = tz::resolve_zone(&self.tz).map_err(|e| e.to_string())?;
                return Ok(Some(zone.to_unix(y, m, d, 23, 59, 59)));
            }
        }
        Err(format!("error: say when as yesterday, today, N days ago or a date like 2027-01-01, not {when}"))
    }

    /// Which backup and file he means: a path in his folders, or a name
    /// matched against what the backups hold.
    fn find_file(&self, raw: &str, job_id: Option<i64>, ctx: &ToolContext) -> Result<(Job, String), String> {
        let all: Vec<Job> =
            jobs(self.store.as_ref()).into_iter().filter(|j| job_id.is_none_or(|id| j.id == id)).collect();
        if all.is_empty() {
            return Err("error: no backups are set up yet, so there is nothing to restore from".to_string());
        }
        if let Ok(p) = self.folders.resolve(raw, false, &ctx.data_dir, self.deny_cfg.as_ref()) {
            for j in &all {
                if let Ok(rel) = p.strip_prefix(&j.source) {
                    let rel = rel.to_string_lossy().replace('\\', "/");
                    if manifest_entry(self.store.as_ref(), j.id, &rel).is_some() {
                        return Ok((j.clone(), rel));
                    }
                }
            }
        }
        let want = raw.trim().trim_start_matches("./").to_lowercase();
        let mut hits: Vec<(Job, String)> = Vec::new();
        for j in &all {
            for rel in manifest(self.store.as_ref(), j.id).into_keys() {
                let low = rel.to_lowercase();
                if low == want || low.ends_with(&format!("/{want}")) {
                    hits.push((j.clone(), rel));
                }
            }
        }
        match hits.len() {
            0 => Err(format!("error: no backup holds {raw}")),
            1 => Ok(hits.remove(0)),
            _ => Err(format!(
                "error: more than one backed-up file fits {raw}: {}. Name it with its folder.",
                hits.iter()
                    .take(10)
                    .map(|(j, r)| format!("{}/{r}", tilde(Path::new(&j.source))))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// The copy to bring back: (what identifies it, when it was made).
    async fn pick_copy(&self, j: &Job, rel: &str, cutoff: Option<f64>) -> Result<(String, f64), String> {
        let e = manifest_entry(self.store.as_ref(), j.id, rel).ok_or("that file isn't in the backup")?;
        if j.target == "drive" {
            let kit = self.drive.as_ref().ok_or("his Google account isn't connected any more")?;
            let revs = gdrive::revisions(&kit.auth, &kit.base, &e.drive_id).await?;
            let mut best: Option<(String, f64)> = None;
            for (id, when) in revs {
                let Some(t) = crate::tools_google::rfc3339_to_unix(&when) else { continue };
                if cutoff.is_none_or(|c| t <= c) && best.as_ref().is_none_or(|(_, b)| t >= *b) {
                    best = Some((id, t));
                }
            }
            return match best {
                Some(b) => Ok(b),
                None if cutoff.is_none() => Ok((String::new(), e.copied_at)),
                None => Err("the backup has no copy of it from that day or before".to_string()),
            };
        }
        let mut copies: Vec<(String, f64)> = e.versions.iter().map(|(t, n)| (n.clone(), *t)).collect();
        copies.push((String::new(), e.copied_at));
        copies
            .into_iter()
            .filter(|(_, t)| cutoff.is_none_or(|c| *t <= c))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .ok_or_else(|| "the backup has no copy of it from that day or before".to_string())
    }

    async fn copy_bytes(&self, j: &Job, rel: &str, copy: &str) -> Result<Vec<u8>, String> {
        let e = manifest_entry(self.store.as_ref(), j.id, rel).ok_or("that file isn't in the backup")?;
        if j.target == "drive" {
            let kit = self.drive.as_ref().ok_or("his Google account isn't connected any more")?;
            return gdrive::content(&kit.auth, &kit.base, &e.drive_id, (!copy.is_empty()).then_some(copy)).await;
        }
        let name = Path::new(&j.source).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let suffix = if j.encrypt { ".enc" } else { "" };
        let path = if copy.is_empty() {
            Path::new(&j.dest).join(&name).join(format!("{rel}{suffix}"))
        } else {
            if !e.versions.iter().any(|(_, n)| n == copy) {
                return Err("that version isn't in the backup".to_string());
            }
            Path::new(&j.dest).join(format!("{name}.versions")).join(copy)
        };
        fs::read(&path).map_err(|err| format!("could not read the backup copy: {err}"))
    }

    async fn restore(&self, args: &Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let approved = self.nonces.consume_if_valid("pc_backup", args).is_some();
        let (_, clean) = ApprovalNonces::strip_nonce(args);
        let fail = |e: String| Ok(ToolOutput::err(format!("{e}. Nothing was restored.")));
        let raw = str_arg(&clean, "file");
        if raw.is_empty() {
            return fail("error: name the file to restore in file".to_string());
        }
        let (j, rel) = match self.find_file(raw, clean.get("job").and_then(Value::as_i64), ctx) {
            Ok(f) => f,
            Err(e) => return fail(e),
        };
        let (copy, made) = match clean.get("copy").and_then(Value::as_str) {
            Some(c) if approved => (c.to_string(), clean.get("made").and_then(Value::as_f64).unwrap_or(0.0)),
            _ => {
                let cutoff = match self.cutoff(str_arg(&clean, "when")) {
                    Ok(c) => c,
                    Err(e) => return fail(e),
                };
                match self.pick_copy(&j, &rel, cutoff).await {
                    Ok(p) => p,
                    Err(e) => return fail(format!("error: {e}")),
                }
            }
        };
        let original = Path::new(&j.source).join(&rel);
        let dir = original.parent().unwrap_or(Path::new(&j.source)).to_path_buf();
        let stem = original.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = original.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let day = tz::fmt_in(&self.tz, made, "%Y-%m-%d").unwrap_or_default();
        let mut target = dir.join(format!("{stem} (restored {day}){ext}"));
        let mut n = 2;
        while target.symlink_metadata().is_ok() {
            target = dir.join(format!("{stem} (restored {day} {n}){ext}"));
            n += 1;
        }
        if let Some(why) = private_reason(&target, &ctx.data_dir, self.deny_cfg.as_ref()) {
            return fail(why);
        }
        if !approved {
            let card = json!({"action": "restore", "job": j.id, "file": rel, "copy": copy, "made": made});
            let title = format!("Restore {} as backed up {} to {}?", rel, self.when(made), tilde(&target));
            let detail = format!("{title}\nIt comes back under this new name; the file there now is left as it is.");
            return self.nonces.ask_card(Some(self.broker.as_ref()), ctx, "pc_backup", card, title, detail).await;
        }
        let data = match self.copy_bytes(&j, &rel, &copy).await {
            Ok(d) => d,
            Err(e) => return fail(format!("error: {e}")),
        };
        let data = match self.password_key(&j, &ctx.data_dir) {
            Ok(Some(k)) => match fernet::decrypt(k.as_bytes(), &String::from_utf8_lossy(&data)) {
                Some(p) => p,
                None => return fail("error: the backup password doesn't open this copy".to_string()),
            },
            Ok(None) => data,
            Err(e) => return fail(format!("error: {e}")),
        };
        if let Err(e) = fs::create_dir_all(&dir) {
            return fail(format!("error: {e}"));
        }
        // a new file only: never over one that is there
        let written = fs::OpenOptions::new().write(true).create_new(true).open(&target).and_then(|mut f| {
            use std::io::Write;
            f.write_all(&data)
        });
        match written {
            Ok(()) => Ok(ToolOutput::ok(format!(
                "Restored {rel} as backed up {} to {} ({}). The original was left as it is.",
                self.when(made),
                tilde(&target),
                size_words(data.len() as u64)
            ))),
            Err(e) => fail(format!("error: could not write {}: {e}", tilde(&target))),
        }
    }
}

fn manifest_entry(store: &dyn Store, id: i64, rel: &str) -> Option<Entry> {
    store.kv_get(&format!("{}{rel}", file_prefix(id))).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// A backup that came due: run through the registered tool, with no model.
pub(crate) async fn run_due(shared: &crate::AgentShared, id: i64) -> String {
    let tool = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).get("pc_backup");
    let Some(tool) = tool else {
        return format!("Backup {id} didn't run: pc.folders is no longer set in the config.");
    };
    let ctx =
        ToolContext::front(shared.store.data_dir().to_path_buf(), shared.channel.owner_id().unwrap_or(0), None, None);
    match tool.call(json!({"action": "run", "job": id}), &ctx).await {
        Ok(o) => o.text,
        Err(e) => format!("Backup {id} didn't run: {e}"),
    }
}

#[async_trait]
impl Tool for PcBackupTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "pc_backup".to_string(),
            description: format!(
                "Backups of his folders (only inside {}) to a disk folder or his Google Drive, copying only what changed. \
action setup (folder, to: a full disk path or drive:FolderName, every daily/hourly/weekly, at HH:MM, keep versions, encrypt: needs his password set first through request_secret), \
run (job: back up now), list (his backups and their last run), restore (file, when: yesterday/a date/empty for the latest; comes back under a new name). Setup and restore wait for his tap.",
                self.folders.named()
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["setup", "run", "list", "restore"]},
                    "folder": {"type": "string"},
                    "to": {"type": "string"},
                    "every": {"type": "string", "enum": ["daily", "hourly", "weekly"]},
                    "at": {"type": "string"},
                    "keep": {"type": "integer"},
                    "encrypt": {"type": "boolean"},
                    "job": {"type": "integer"},
                    "file": {"type": "string"},
                    "when": {"type": "string"}
                },
                "required": ["action"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        match str_arg(&args, "action").to_lowercase().as_str() {
            "setup" => self.setup(&args, ctx).await,
            "restore" => self.restore(&args, ctx).await,
            "list" | "status" => Ok(ToolOutput::ok(self.list())),
            "run" | "now" => {
                let all = jobs(self.store.as_ref());
                let id = match args.get("job").and_then(Value::as_i64) {
                    Some(id) => id,
                    None if all.len() == 1 => all[0].id,
                    None if all.is_empty() => return Ok(ToolOutput::err("No backups are set up yet.")),
                    None => return Ok(ToolOutput::err(format!("Say which backup to run (job):\n{}", self.list()))),
                };
                Ok(self.run_job(id, &ctx.data_dir).await)
            }
            other => Ok(ToolOutput::err(format!("error: unknown action '{other}'; use setup, run, list or restore"))),
        }
    }
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
