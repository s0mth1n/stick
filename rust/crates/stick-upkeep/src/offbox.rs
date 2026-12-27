//! A copy of his memory that lives off the box: once a night the database and
//! his notes pages are packed, compressed and encrypted, and sent to him in
//! his own chat. A dead disk then loses nothing that matters.
//!
//! The key is made on the first night and kept in the data folder. It is sent
//! to him once, as its own file, the night it is made, so the key outlives the
//! disk too. The secret store (his API keys) is left out on purpose: those he
//! can enter again, and they should not travel even encrypted.
//!
//! The encryption is Fernet (AES-128-CBC with HMAC-SHA256), the same format
//! the secret store uses, so a copy can be opened without Stick if need be.
//! Inside is a plain list of files: a JSON header line, then that many bytes.

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use stick_core::Store;
use stick_safety::fernet;

pub const KEY_FILE: &str = "offbox.key";
/// Telegram takes files up to 50 MB from a bot; leave room.
pub const MAX_BYTES: u64 = 45 * 1024 * 1024;
const KV_LAST: &str = "offbox_last";
const KV_KEY_SENT: &str = "offbox_key_sent";
const KV_FAILS: &str = "offbox_fails";
const DAY_S: f64 = 86_400.0;

#[derive(Debug)]
pub struct Packed {
    pub path: PathBuf,
    pub bytes: u64,
    pub files: usize,
}

fn io<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// The key, made on first use and readable by Stick's user only.
pub fn key(data_dir: &Path) -> Result<String, String> {
    let path = data_dir.join(KEY_FILE);
    if let Ok(k) = fs::read_to_string(&path) {
        let k = k.trim().to_string();
        if !k.is_empty() {
            return Ok(k);
        }
    }
    let k = fernet::new_key().ok_or("could not make a backup key")?;
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&path).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    f.write_all(k.as_bytes()).map_err(io)?;
    Ok(k)
}

/// A short tag of the key, so the key is sent once per key, not per night.
fn key_tag(key: &str) -> String {
    stick_safety::crypto::hex_encode(&stick_safety::crypto::sha256(key.as_bytes())[..6])
}

fn stamp(now: f64) -> String {
    // seconds are enough to tell nights apart
    format!("{}", now as i64)
}

fn add(out: &mut Vec<u8>, name: &str, data: &[u8]) {
    out.extend_from_slice(json!({"path": name, "len": data.len()}).to_string().as_bytes());
    out.push(b'\n');
    out.extend_from_slice(data);
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk(&p, base, out);
        } else if ft.is_file() {
            if let Ok(rel) = p.strip_prefix(base) {
                out.push((rel.to_string_lossy().replace('\\', "/"), p.clone()));
            }
        }
    }
}

/// Packs tonight's copy into `data_dir/backups/offbox/`, keeping only the
/// newest one there.
pub fn pack(db_path: &Path, data_dir: &Path, now: f64) -> Result<Packed, String> {
    let key = key(data_dir)?;
    let odir = data_dir.join("backups").join("offbox");
    fs::create_dir_all(&odir).map_err(io)?;
    let snap = odir.join(".snapshot.db");
    let _ = fs::remove_file(&snap);
    {
        let src = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(io)?;
        let mut dst = Connection::open(&snap).map_err(io)?;
        let b = Backup::new(&src, &mut dst).map_err(io)?;
        b.run_to_completion(200, Duration::from_millis(5), None).map_err(io)?;
    }
    let mut plain = Vec::new();
    add(&mut plain, "stick.db", &fs::read(&snap).map_err(io)?);
    let _ = fs::remove_file(&snap);
    let mut files = 1;
    for top in ["vault", "memory"] {
        let mut found = Vec::new();
        walk(&data_dir.join(top), data_dir, &mut found);
        for (rel, p) in found {
            if let Ok(data) = fs::read(&p) {
                add(&mut plain, &rel, &data);
                files += 1;
            }
        }
    }
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&plain).map_err(io)?;
    let packed = gz.finish().map_err(io)?;
    let token = fernet::encrypt(key.as_bytes(), &packed, now as u64).ok_or("could not encrypt the backup")?;
    if token.len() as u64 > MAX_BYTES {
        return Err(format!(
            "tonight's backup is {} MB, more than Telegram takes from a bot",
            token.len() / (1024 * 1024)
        ));
    }
    let path = odir.join(format!("stick-backup-{}.stb", stamp(now)));
    fs::write(&path, token.as_bytes()).map_err(io)?;
    if let Ok(rd) = fs::read_dir(&odir) {
        for e in rd.flatten() {
            if e.path() != path && e.file_name().to_string_lossy().starts_with("stick-backup-") {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    Ok(Packed { bytes: token.len() as u64, path, files })
}

/// Opens a copy into `out_dir`, which must be empty or missing. Returns the
/// files written.
pub fn unpack(file: &Path, key: &str, out_dir: &Path) -> Result<Vec<String>, String> {
    let token = fs::read_to_string(file).map_err(io)?;
    let packed = fernet::decrypt(key.trim().as_bytes(), &token).ok_or("wrong key, or the file was changed")?;
    let mut plain = Vec::new();
    GzDecoder::new(&packed[..]).read_to_end(&mut plain).map_err(io)?;
    if out_dir.exists() && fs::read_dir(out_dir).map_err(io)?.next().is_some() {
        return Err(format!("{} is not empty", out_dir.display()));
    }
    fs::create_dir_all(out_dir).map_err(io)?;
    let mut at = 0;
    let mut written = Vec::new();
    while at < plain.len() {
        let nl = plain[at..].iter().position(|b| *b == b'\n').ok_or("the copy is cut short")? + at;
        let head: serde_json::Value = serde_json::from_slice(&plain[at..nl]).map_err(io)?;
        let name = head["path"].as_str().unwrap_or("").to_string();
        let len = head["len"].as_u64().ok_or("the copy is damaged")? as usize;
        let start = nl + 1;
        let end = start.checked_add(len).filter(|e| *e <= plain.len()).ok_or("the copy is cut short")?;
        let rel = Path::new(&name);
        if name.is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(format!("the copy names a file outside its folder: {name}"));
        }
        let dst = out_dir.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        fs::write(&dst, &plain[start..end]).map_err(io)?;
        written.push(name);
        at = end;
    }
    Ok(written)
}

/// Is a copy due tonight? Once a day.
pub fn due(store: &dyn Store, now: f64) -> bool {
    let last: f64 = store.kv_get(KV_LAST).ok().flatten().and_then(|s| s.trim().parse().ok()).unwrap_or(0.0);
    now - last >= DAY_S - 3600.0
}

/// Has the key gone out with this copy? `Some(key)` when it still has to.
pub fn key_to_send(store: &dyn Store, data_dir: &Path) -> Option<String> {
    let key = key(data_dir).ok()?;
    let sent = store.kv_get(KV_KEY_SENT).ok().flatten().unwrap_or_default();
    (sent != key_tag(&key)).then_some(key)
}

pub fn key_sent(store: &dyn Store, key: &str) {
    let _ = store.kv_set(KV_KEY_SENT, &key_tag(key));
}

/// The copy reached him.
pub fn sent(store: &dyn Store, now: f64) {
    let _ = store.kv_set(KV_LAST, &format!("{now}"));
    let _ = store.kv_set(KV_FAILS, "0");
}

/// It did not. Returns a line for him on the third night in a row, and
/// every seventh after, never on the nights between.
pub fn failed(store: &dyn Store, now: f64, why: &str) -> Option<String> {
    let n: u64 = store.kv_get(KV_FAILS).ok().flatten().and_then(|s| s.trim().parse().ok()).unwrap_or(0) + 1;
    let _ = store.kv_set(KV_FAILS, &n.to_string());
    // a failed night still counts as tonight's try
    let _ = store.kv_set(KV_LAST, &format!("{now}"));
    (n == 3 || (n > 3 && (n - 3) % 7 == 0)).then(|| {
        format!("Your nightly backup has not reached you for {n} nights: {why}. The copies on the server are still being made.")
    })
}

/// The note sent with the key, the one night it goes out.
pub fn key_note() -> &'static str {
    "This file is the key to your nightly backups. Keep it somewhere besides this chat, like a password manager. To open a backup: stick restore-backup <backup file> <this key file> <empty folder>"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_that_names_a_file_outside_its_folder_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("stick-offbox-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let key = fernet::new_key().unwrap();
        let mut plain = Vec::new();
        add(&mut plain, "../escaped.txt", b"x");
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&plain).unwrap();
        let token = fernet::encrypt(key.as_bytes(), &gz.finish().unwrap(), 1).unwrap();
        let file = dir.join("bad.stb");
        fs::write(&file, token).unwrap();
        let err = unpack(&file, &key, &dir.join("out")).unwrap_err();
        assert!(err.contains("outside"), "{err}");
        assert!(!dir.join("escaped.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
