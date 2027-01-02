use super::*;
use crate::tools::ApprovalRequest;
use std::sync::Mutex;
use stick_core::FakeClock;
use stick_integrations::google::auth::{GoogleConfig, TokenRecord};
use stick_store::SqliteStore;
use stick_web::netpolicy::Policy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const IST: &str = "Asia/Kolkata";
/// Saturday 2 January 2027, 02:00 in India.
const T0: f64 = 1_798_835_400.0;

struct Cards(Mutex<Vec<ApprovalRequest>>);
#[async_trait]
impl ApprovalBroker for Cards {
    async fn ask_approval(&self, req: ApprovalRequest) -> Result<String, String> {
        self.0.lock().unwrap().push(req);
        Ok("Waiting on your tap on the approval card.".to_string())
    }
}
impl Cards {
    fn last(&self) -> ApprovalRequest {
        self.0.lock().unwrap().last().cloned().expect("a card")
    }
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// A made-up home: Documents is the folder he allowed, with a College folder
/// in it; `disk` stands for his external disk; `data` is Stick's own folder.
struct Home {
    base: PathBuf,
    docs: PathBuf,
    college: PathBuf,
    disk: PathBuf,
    data: PathBuf,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn home(tag: &str) -> Home {
    let base = std::env::temp_dir().join(format!("stick-backup-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let docs = base.join("home/Documents");
    let college = docs.join("College");
    let disk = base.join("media/ExtDisk");
    let data = base.join("data");
    for d in [&college.join("notes"), &disk, &data] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(college.join("notes/algebra.md"), "rings and fields").unwrap();
    fs::write(college.join("timetable.pdf"), "monday maths").unwrap();
    fs::write(docs.join("resume.docx"), "first draft").unwrap();
    Home {
        base: fs::canonicalize(&base).unwrap(),
        docs: fs::canonicalize(&docs).unwrap(),
        college: fs::canonicalize(&college).unwrap(),
        disk: fs::canonicalize(&disk).unwrap(),
        data: fs::canonicalize(&data).unwrap(),
    }
}

struct Kit {
    tool: PcBackupTool,
    cards: Arc<Cards>,
    clock: Arc<FakeClock>,
    store: Arc<dyn Store>,
}

fn kit(h: &Home, drive: Option<DriveKit>) -> Kit {
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&h.data).unwrap());
    let clock = Arc::new(FakeClock::new(T0));
    let cards = Arc::new(Cards(Mutex::new(Vec::new())));
    let tool = PcBackupTool::new(
        Folders::new(&[h.docs.to_string_lossy().into_owned()]),
        None,
        Arc::clone(&store),
        Arc::clone(&clock) as Arc<dyn Clock>,
        IST.to_string(),
        Arc::new(ApprovalNonces::new()),
        Arc::clone(&cards) as Arc<dyn ApprovalBroker>,
        drive,
    )
    .with_rounds(1000)
    .with_path(Vec::new());
    Kit { tool, cards, clock, store }
}

fn ctx(h: &Home) -> ToolContext {
    ToolContext::front(h.data.clone(), 1, None, None)
}

/// Sets up a backup and taps its card; returns the job id.
async fn set_up(k: &Kit, h: &Home, args: Value) -> i64 {
    let asked = k.tool.call(args, &ctx(h)).await.unwrap();
    assert!(asked.text.contains("tap"), "{}", asked.text);
    let done = k.tool.call(k.cards.last().args, &ctx(h)).await.unwrap();
    assert!(done.ok && done.text.starts_with("Set up: "), "{}", done.text);
    jobs(k.store.as_ref()).last().unwrap().id
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p.strip_prefix(dir).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn a_first_run_copies_all_and_the_next_only_what_changed() {
    let h = home("runs");
    let k = kit(&h, None);
    let id = set_up(&k, &h, json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy()})).await;
    let first = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(first.ok, "{}", first.text);
    assert!(first.text.starts_with("Backed up ~") || first.text.starts_with("Backed up /"), "{}", first.text);
    assert!(first.text.contains(": 2 files copied") && first.text.contains(", 0 unchanged."), "{}", first.text);
    assert_eq!(files_under(&h.disk.join("College")), ["notes/algebra.md", "timetable.pdf"]);
    assert_eq!(fs::read_to_string(h.disk.join("College/notes/algebra.md")).unwrap(), "rings and fields");

    // one file changes, one is only saved again with the same words
    k.clock.set(T0 + 86_400.0);
    fs::write(h.college.join("notes/algebra.md"), "rings, fields and groups").unwrap();
    fs::write(h.college.join("timetable.pdf"), "monday maths").unwrap();
    let second = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(second.text.contains(": 1 file copied") && second.text.contains(", 1 unchanged."), "{}", second.text);
    assert_eq!(fs::read_to_string(h.disk.join("College/notes/algebra.md")).unwrap(), "rings, fields and groups");
    // and with nothing changed, nothing is copied
    let third = k.tool.call(json!({"action": "run"}), &ctx(&h)).await.unwrap();
    assert!(third.text.contains(": 0 files copied") && third.text.contains(", 2 unchanged."), "{}", third.text);
    let listed = k.tool.call(json!({"action": "list"}), &ctx(&h)).await.unwrap();
    assert!(
        listed.text.contains("every day at 02:00") && listed.text.contains("0 files copied, 2 unchanged"),
        "{}",
        listed.text
    );
}

#[tokio::test]
async fn keys_env_files_and_browser_profiles_stay_out() {
    let h = home("deny");
    for (p, body) in [
        (".env", "TOKEN=made-up"),
        ("notes/.env.local", "KEY=made-up"),
        ("vault.kdbx", "made-up"),
        ("google-chrome/Default/Cookies", "made-up"),
        ("keys/.ssh/id_ed25519", "made-up"),
    ] {
        let path = h.college.join(p);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let k = kit(&h, None);
    let id = set_up(&k, &h, json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy()})).await;
    let out = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(out.text.contains(": 2 files copied"), "{}", out.text);
    assert_eq!(files_under(&h.disk.join("College")), ["notes/algebra.md", "timetable.pdf"]);
    // a private folder can't be backed up, and Stick's own folder can't be the target
    let refused = k
        .tool
        .call(json!({"action": "setup", "folder": "College/google-chrome", "to": h.disk.to_string_lossy()}), &ctx(&h))
        .await
        .unwrap();
    assert!(!refused.ok && refused.text.contains("refused"), "{}", refused.text);
    let into_data = k
        .tool
        .call(json!({"action": "setup", "folder": "College", "to": h.data.to_string_lossy()}), &ctx(&h))
        .await
        .unwrap();
    assert!(!into_data.ok && into_data.text.contains("Stick's own folder"), "{}", into_data.text);
    // and nothing outside his folders
    let outside = k
        .tool
        .call(json!({"action": "setup", "folder": h.base.join("media").to_string_lossy(), "to": "drive:x"}), &ctx(&h))
        .await
        .unwrap();
    assert!(!outside.ok && outside.text.contains("outside the folders"), "{}", outside.text);
}

#[tokio::test]
async fn a_changed_file_keeps_dated_versions_up_to_the_count() {
    let h = home("versions");
    let k = kit(&h, None);
    let id = set_up(&k, &h, json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy(), "keep": 2}))
        .await;
    for (day, words) in ["v1", "v2 longer", "v3 longer still", "v4 the longest of all"].iter().enumerate() {
        k.clock.set(T0 + 86_400.0 * day as f64);
        fs::write(h.college.join("timetable.pdf"), words).unwrap();
        let out = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
        assert!(out.ok, "{}", out.text);
    }
    let versions = files_under(&h.disk.join("College.versions"));
    // the copies made on 3 and 4 January are kept; the one from 2 January is gone
    assert_eq!(versions, ["timetable.pdf~2027-01-03_020000", "timetable.pdf~2027-01-04_020000"], "{versions:?}");
    assert_eq!(
        fs::read_to_string(h.disk.join("College.versions/timetable.pdf~2027-01-03_020000")).unwrap(),
        "v2 longer"
    );
    assert_eq!(fs::read_to_string(h.disk.join("College/timetable.pdf")).unwrap(), "v4 the longest of all");
}

#[tokio::test]
async fn a_restore_goes_to_a_new_name_only_after_the_tap() {
    let h = home("restore");
    let k = kit(&h, None);
    let id = set_up(&k, &h, json!({"action": "setup", "folder": "Documents", "to": h.disk.to_string_lossy()})).await;
    k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    k.clock.set(T0 + 86_400.0);
    fs::write(h.docs.join("resume.docx"), "second draft, worse").unwrap();
    k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();

    let before = k.cards.count();
    let asked =
        k.tool.call(json!({"action": "restore", "file": "resume.docx", "when": "yesterday"}), &ctx(&h)).await.unwrap();
    assert!(asked.text.contains("tap"), "{}", asked.text);
    assert_eq!(k.cards.count(), before + 1);
    let card = k.cards.last();
    assert!(card.summary.contains("resume (restored 2027-01-02).docx"), "{}", card.summary);
    assert!(!h.docs.join("resume (restored 2027-01-02).docx").exists(), "nothing before the tap");

    let done = k.tool.call(card.args.clone(), &ctx(&h)).await.unwrap();
    assert!(done.ok, "{}", done.text);
    assert_eq!(fs::read_to_string(h.docs.join("resume (restored 2027-01-02).docx")).unwrap(), "first draft");
    assert_eq!(fs::read_to_string(h.docs.join("resume.docx")).unwrap(), "second draft, worse", "the original stays");
    // the same tap can't be used twice, and a second restore never overwrites the first
    let again = k.tool.call(card.args.clone(), &ctx(&h)).await.unwrap();
    assert!(again.text.contains("tap"), "{}", again.text);
    let latest = k.tool.call(json!({"action": "restore", "file": "resume.docx"}), &ctx(&h)).await.unwrap();
    assert!(latest.text.contains("tap"), "{}", latest.text);
    let done2 = k.tool.call(k.cards.last().args, &ctx(&h)).await.unwrap();
    assert!(done2.ok, "{}", done2.text);
    assert_eq!(fs::read_to_string(h.docs.join("resume (restored 2027-01-03).docx")).unwrap(), "second draft, worse");
    assert_eq!(fs::read_to_string(h.docs.join("resume (restored 2027-01-02).docx")).unwrap(), "first draft");
}

#[tokio::test]
async fn the_schedule_is_set_only_after_the_tap() {
    let h = home("sched");
    let k = kit(&h, None);
    let asked = k
        .tool
        .call(json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy(), "at": "11pm"}), &ctx(&h))
        .await
        .unwrap();
    assert!(asked.text.contains("tap"), "{}", asked.text);
    let card = k.cards.last();
    assert!(card.summary.contains("every day at 23:00"), "{}", card.summary);
    assert!(
        card.command.contains("older versions past that are deleted at the target, and nothing else is"),
        "{}",
        card.command
    );
    assert!(k.store.schedules_active().unwrap().is_empty(), "no schedule before the tap");
    assert!(jobs(k.store.as_ref()).is_empty());
    k.tool.call(card.args, &ctx(&h)).await.unwrap();
    let s = k.store.schedules_active().unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].cron.as_deref(), Some("0 23 * * *"));
    assert_eq!(s[0].time_from, "owner", "a time he chose runs then, quiet hours or not");
    assert_eq!(job_of(&s[0].text), jobs(k.store.as_ref()).first().map(|j| j.id));
    // 23:00 in India on the same day
    assert_eq!(s[0].next_due, T0 + 21.0 * 3600.0);
}

#[tokio::test]
async fn a_failed_run_puts_one_line_in_the_brief_and_a_good_one_none() {
    let h = home("brief");
    let k = kit(&h, None);
    let id = set_up(&k, &h, json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy()})).await;
    k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(brief_lines(k.store.as_ref(), T0 + 3600.0).is_empty(), "a good run adds nothing");
    // the disk is unplugged
    fs::remove_dir_all(&h.disk).unwrap();
    k.clock.set(T0 + 86_400.0);
    let out = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(!out.ok && out.text.contains("is the disk plugged in"), "{}", out.text);
    let lines = brief_lines(k.store.as_ref(), T0 + 86_400.0 + 3600.0);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("Backup of ") && lines[0].contains("it did not run"), "{}", lines[0]);
    // a day and more later it is old news
    assert!(brief_lines(k.store.as_ref(), T0 + 4.0 * 86_400.0).is_empty());
}

#[tokio::test]
async fn an_encrypted_backup_holds_no_plain_words_and_restores_with_the_password() {
    let h = home("enc");
    let k = kit(&h, None);
    let none = k
        .tool
        .call(
            json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy(), "encrypt": true}),
            &ctx(&h),
        )
        .await
        .unwrap();
    assert!(!none.ok && none.text.contains("request_secret") && none.text.contains(PASSWORD_SECRET), "{}", none.text);
    assert_eq!(k.cards.count(), 0);
    fs::write(
        h.data.join("secrets.json"),
        format!(r#"{{"{PASSWORD_SECRET}": {{"value": "made-up words", "hosts": ["localhost"]}}}}"#),
    )
    .unwrap();
    let id = set_up(
        &k,
        &h,
        json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy(), "encrypt": true}),
    )
    .await;
    k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    let stored = fs::read_to_string(h.disk.join("College/timetable.pdf.enc")).unwrap();
    assert!(!stored.contains("monday"), "{stored}");
    k.tool.call(json!({"action": "restore", "file": "timetable.pdf"}), &ctx(&h)).await.unwrap();
    let done = k.tool.call(k.cards.last().args, &ctx(&h)).await.unwrap();
    assert!(done.ok, "{}", done.text);
    assert_eq!(fs::read_to_string(h.college.join("timetable (restored 2027-01-02).pdf")).unwrap(), "monday maths");
}

#[tokio::test]
async fn restic_or_rclone_on_the_path_is_named_and_not_needed() {
    let h = home("others");
    let bin = h.base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("rclone"), "#!/bin/sh\n").unwrap();
    let mut k = kit(&h, None);
    k.tool = k.tool.with_path(vec![bin]);
    k.tool
        .call(json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy()}), &ctx(&h))
        .await
        .unwrap();
    let done = k.tool.call(k.cards.last().args, &ctx(&h)).await.unwrap();
    assert!(done.text.contains("rclone is installed") && !done.text.contains("restic"), "{}", done.text);
}

// ---------------- Drive, against a stand-in ----------------

type Log = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

async fn drive_stand_in() -> (String, Log) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    tokio::spawn(async move {
        let mut made = 0;
        loop {
            let Ok((mut sock, _)) = l.accept().await else { return };
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 65536];
            loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|h| {
                            h.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&buf).to_string();
            let first = text.lines().next().unwrap_or("").to_string();
            let body_at = text.find("\r\n\r\n").map_or(buf.len(), |i| i + 4);
            seen.lock().unwrap().push((first.clone(), buf[body_at.min(buf.len())..].to_vec()));
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let (status, answer): (u16, Vec<u8>) = if first.starts_with("GET /drive/files?") {
                (200, br#"{"files":[]}"#.to_vec())
            } else if first.starts_with("POST /drive/files") || first.starts_with("POST /upload") {
                made += 1;
                (200, format!(r#"{{"id":"made{made}"}}"#).into_bytes())
            } else if first.starts_with("PATCH /upload/") {
                (200, b"{}".to_vec())
            } else if path.contains("/revisions/r1?alt=media") {
                (200, b"as it was on the first".to_vec())
            } else if path.contains("/revisions?") {
                (200, br#"{"revisions":[{"id":"r1","modifiedTime":"2027-01-01T20:30:00Z"},{"id":"r2","modifiedTime":"2027-01-02T20:30:00Z"}]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            };
            let mut reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                answer.len()
            )
            .into_bytes();
            reply.extend_from_slice(&answer);
            let _ = sock.write_all(&reply).await;
        }
    });
    (format!("http://127.0.0.1:{port}"), log)
}

fn drive_kit(base: &str) -> DriveKit {
    let auth = GoogleAuth::new(GoogleConfig {
        client_id: "cid-made-up".into(),
        client_secret: "csec-made-up".into(),
        token_path: PathBuf::from("/tmp/stick-no-write-token-backup.json"),
        token_url: format!("{base}/token"),
        auth_url: format!("{base}/auth"),
        redirect_uri: "http://127.0.0.1:8765/callback".into(),
        write_enabled: true,
        policy: Policy::default(),
    });
    auth.set_token_for_test(TokenRecord {
        access_token: "tok-made-up".into(),
        refresh_token: String::new(),
        expires_at: 9_999_999_999.0,
        scopes: vec![],
    });
    DriveKit { auth, base: format!("{base}/drive"), upload: format!("{base}/upload") }
}

#[tokio::test]
async fn a_drive_backup_makes_its_folders_uploads_then_updates_and_restores_a_version() {
    let h = home("drive");
    let (base, log) = drive_stand_in().await;
    let k = kit(&h, Some(drive_kit(&base)));
    let asked = k
        .tool
        .call(json!({"action": "setup", "folder": "College", "to": "drive:College backup"}), &ctx(&h))
        .await
        .unwrap();
    assert!(asked.text.contains("tap"));
    assert!(
        k.cards.last().command.contains("Drive keeps a changed file's earlier content"),
        "{}",
        k.cards.last().command
    );
    k.tool.call(k.cards.last().args, &ctx(&h)).await.unwrap();
    let id = jobs(k.store.as_ref())[0].id;
    let first = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(first.ok && first.text.contains("to Drive (College backup): 2 files copied"), "{}", first.text);
    let calls = log.lock().unwrap().clone();
    let folders: Vec<Value> = calls
        .iter()
        .filter(|(l, _)| l.starts_with("POST /drive/files"))
        .map(|(_, b)| serde_json::from_slice(b).unwrap())
        .collect();
    let names: Vec<&str> = folders.iter().filter_map(|f| f["name"].as_str()).collect();
    assert_eq!(names, ["College backup", "notes"], "{folders:?}");
    assert_eq!(folders[1]["parents"], json!(["made1"]), "notes sits inside the backup folder");
    let uploads: Vec<String> = calls
        .iter()
        .filter(|(l, _)| l.starts_with("POST /upload"))
        .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
        .collect();
    assert_eq!(uploads.len(), 2);
    assert!(
        uploads.iter().any(|u| u.contains("\"name\":\"algebra.md\"") && u.contains("rings and fields")),
        "{uploads:?}"
    );

    // a changed file replaces the content of the same Drive file
    k.clock.set(T0 + 86_400.0);
    fs::write(h.college.join("timetable.pdf"), "tuesday physics").unwrap();
    let second = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(second.text.contains("1 file copied"), "{}", second.text);
    let patch = log.lock().unwrap().iter().find(|(l, _)| l.starts_with("PATCH /upload/")).cloned().unwrap();
    assert!(patch.0.starts_with("PATCH /upload/made") && patch.1 == b"tuesday physics", "{patch:?}");
    assert_eq!(log.lock().unwrap().iter().filter(|(l, _)| l.starts_with("POST /upload")).count(), 2, "no new file");

    // "restore the timetable from yesterday": Drive's version from that day
    k.tool.call(json!({"action": "restore", "file": "timetable.pdf", "when": "yesterday"}), &ctx(&h)).await.unwrap();
    let done = k.tool.call(k.cards.last().args, &ctx(&h)).await.unwrap();
    assert!(done.ok, "{}", done.text);
    assert_eq!(
        fs::read_to_string(h.college.join("timetable (restored 2027-01-02).pdf")).unwrap(),
        "as it was on the first"
    );
}

#[test]
fn a_schedule_names_its_backup_job() {
    assert_eq!(job_of("Back up ~/Documents/College to Drive (College) (backup job 7)"), Some(7));
    assert_eq!(job_of("check the Goa fare"), None);
    assert_eq!(unhex("00ff10"), Some(vec![0, 255, 16]));
}

/// An unplugged disk can leave its empty mount folder behind: a run then
/// stops instead of filling the computer's own drive.
#[tokio::test]
async fn an_empty_folder_where_the_disk_was_is_not_taken_for_the_disk() {
    let h = home("unplugged");
    let k = kit(&h, None);
    let id = set_up(&k, &h, json!({"action": "setup", "folder": "College", "to": h.disk.to_string_lossy()})).await;
    let first = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(first.ok, "{}", first.text);
    assert!(h.disk.join(format!(".stick-backup-{id}")).exists());
    // the disk goes away and its mount folder is left empty
    fs::remove_dir_all(&h.disk).unwrap();
    fs::create_dir_all(&h.disk).unwrap();
    let second = k.tool.call(json!({"action": "run", "job": id}), &ctx(&h)).await.unwrap();
    assert!(!second.ok && second.text.contains("doesn't look like the backup disk"), "{}", second.text);
    assert!(files_under(&h.disk).is_empty(), "{:?}", files_under(&h.disk));
}
