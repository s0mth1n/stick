//! Tidying his own mailbox over IMAP: what matched is found without changing
//! anything, and the change itself touches exactly the carded UIDs, by UID
//! commands, with no bare EXPUNGE or CLOSE. A made-up IMAP server on
//! loopback keeps every command. All addresses here are made up.

use std::sync::{Arc, Mutex};
use stick_integrations::imap::{
    check_read_only_command, check_tidy_command, imap_tidy_apply, imap_tidy_find, imap_tidy_headers,
    parse_list_unsubscribe, parse_mailto, ImapTransport, PlainImapTransport, TidyAction, TidyPick,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

type Log = Arc<Mutex<Vec<String>>>;

struct Server {
    caps: &'static str,
    validity: &'static str,
    /// UIDs in the folder, oldest first.
    uids: Vec<u32>,
}

fn headers(uid: u32) -> String {
    if uid == 7 {
        "From: =?utf-8?B?TmV3cyBEZXNr?= <news@example.com>\r\nSubject: Weekly digest\r\nList-Unsubscribe: <mailto:leave@example.com?subject=stop>, <https://lists.example.com/u/abc>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\n".to_string()
    } else {
        format!("From: Shop <deals{uid}@example.org>\r\nSubject: Sale {uid}\r\n\r\n")
    }
}

fn set_of(s: &str) -> Vec<u32> {
    s.split(',').filter_map(|u| u.parse().ok()).collect()
}

async fn serve(srv: Server) -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let keep = Arc::clone(&log);
    let srv = Arc::new(srv);
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let (keep, srv) = (Arc::clone(&keep), Arc::clone(&srv));
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut r = BufReader::new(r);
                let _ = w.write_all(b"* OK fake\r\n").await;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let line = line.trim_end().to_string();
                    let (tag, cmd) = line.split_once(' ').unwrap_or((line.as_str(), ""));
                    keep.lock().unwrap().push(cmd.to_string());
                    let up = cmd.to_ascii_uppercase();
                    let mut reply = String::new();
                    if up.starts_with("CAPABILITY") {
                        reply.push_str(&format!("* CAPABILITY IMAP4rev1 {}\r\n", srv.caps));
                    } else if up.starts_with("LIST") {
                        reply.push_str("* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n");
                        reply.push_str("* LIST (\\HasNoChildren \\Archive) \"/\" \"Old Mail\"\r\n");
                        reply.push_str("* LIST (\\HasNoChildren \\Trash) \"/\" \"Bin\"\r\n");
                        reply.push_str("* LIST (\\HasNoChildren) \"/\" \"Receipts\"\r\n");
                        reply.push_str("* LIST (\\Noselect) \"/\" \"[Gmail]\"\r\n");
                    } else if up.starts_with("EXAMINE") || up.starts_with("SELECT") {
                        reply.push_str(&format!(
                            "* {} EXISTS\r\n* OK [UIDVALIDITY {}] ok\r\n",
                            srv.uids.len(),
                            srv.validity
                        ));
                    } else if let Some(rest) = up.strip_prefix("UID SEARCH UID ") {
                        let hits: Vec<String> =
                            set_of(rest).into_iter().filter(|u| srv.uids.contains(u)).map(|u| u.to_string()).collect();
                        reply.push_str(&format!("* SEARCH {}\r\n", hits.join(" ")));
                    } else if let Some(rest) = up.strip_prefix("UID SEARCH ") {
                        let rest = rest.trim();
                        let hits: Vec<String> = if rest.bytes().all(|b| b.is_ascii_digit() || b == b',') {
                            // message numbers: the n-th message's UID
                            set_of(rest)
                                .into_iter()
                                .filter_map(|n| srv.uids.get(n as usize - 1))
                                .map(|u| u.to_string())
                                .collect()
                        } else {
                            srv.uids.iter().map(|u| u.to_string()).collect()
                        };
                        reply.push_str(&format!("* SEARCH {}\r\n", hits.join(" ")));
                    } else if let Some(rest) = up.strip_prefix("UID FETCH ") {
                        let set = rest.split_whitespace().next().unwrap_or("");
                        for u in set_of(set) {
                            if let Some(seq) = srv.uids.iter().position(|x| *x == u) {
                                let h = headers(u);
                                reply.push_str(&format!(
                                    "* {} FETCH (UID {u} BODY[HEADER.FIELDS (FROM SUBJECT)] {{{}}}\r\n{h})\r\n",
                                    seq + 1,
                                    h.len()
                                ));
                            }
                        }
                    }
                    reply.push_str(&format!("{tag} OK done\r\n"));
                    let _ = w.write_all(reply.as_bytes()).await;
                    if up.starts_with("LOGOUT") {
                        break;
                    }
                }
            });
        }
    });
    (port, log)
}

async fn conn(port: u16) -> PlainImapTransport {
    PlainImapTransport::connect("127.0.0.1", port).await.unwrap()
}

fn changes(log: &[String]) -> Vec<String> {
    log.iter()
        .filter(|c| {
            let u = c.to_ascii_uppercase();
            u.starts_with("SELECT")
                || u.starts_with("UID STORE")
                || u.starts_with("UID MOVE")
                || u.starts_with("UID COPY")
                || u.contains("EXPUNGE")
                || u.starts_with("CLOSE")
                || u.starts_with("STORE")
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn finding_what_to_tidy_changes_nothing_and_names_the_folders() {
    let (port, log) = serve(Server { caps: "MOVE UIDPLUS", validity: "777", uids: vec![3, 5, 7] }).await;
    let found =
        imap_tidy_find(&mut conn(port).await, "me@example.com", "pw", "INBOX", &TidyPick::Query("FROM news".into()), 5)
            .await
            .unwrap();
    assert_eq!(found.uidvalidity, "777");
    assert_eq!(found.uids, ["3", "5", "7"]);
    assert_eq!(found.total, 3);
    assert_eq!(found.archive.as_deref(), Some("Old Mail"));
    assert_eq!(found.trash.as_deref(), Some("Bin"));
    assert!(found.folders.contains(&"Receipts".to_string()) && !found.folders.contains(&"[Gmail]".to_string()));
    // newest first, the sender's encoded name read, the list headers kept
    assert_eq!(found.newest[0].uid, "7");
    assert_eq!(found.newest[0].from, "News Desk <news@example.com>");
    assert!(found.newest[0].list_unsubscribe.contains("https://lists.example.com/u/abc"));
    assert_eq!(found.newest[2].subject, "Sale 3");
    let log = log.lock().unwrap().clone();
    assert!(log.iter().any(|c| c == "EXAMINE \"INBOX\""), "{log:?}");
    assert!(log.iter().any(|c| c == "UID SEARCH FROM news"), "{log:?}");
    assert!(log.iter().any(|c| c.starts_with("UID FETCH 3,5,7 (UID BODY.PEEK[HEADER.FIELDS")), "{log:?}");
    assert!(changes(&log).is_empty(), "something changed before his tap: {log:?}");

    // the numbers mailbox_search printed become the UIDs of those messages
    let (port, _) = serve(Server { caps: "", validity: "9", uids: vec![40, 41, 42, 43] }).await;
    let found =
        imap_tidy_find(&mut conn(port).await, "me@example.com", "pw", "INBOX", &TidyPick::Numbers(vec![2, 4]), 5)
            .await
            .unwrap();
    assert_eq!(found.uids, ["41", "43"]);
}

#[tokio::test]
async fn a_tap_moves_exactly_the_carded_uids_in_batches_of_fifty() {
    let uids: Vec<u32> = (1..=130).collect();
    let (port, log) = serve(Server { caps: "MOVE UIDPLUS", validity: "777", uids }).await;
    // 120 carded, of which 118 still there; 125..130 are in the folder but not carded
    let carded: Vec<String> = (1..=118).chain([500, 501]).map(|u| u.to_string()).collect();
    let done = imap_tidy_apply(
        &mut conn(port).await,
        "me@example.com",
        "pw",
        "INBOX",
        "777",
        &carded,
        TidyAction::Archive,
        Some("Old Mail"),
    )
    .await
    .unwrap();
    assert_eq!((done.changed, done.gone, done.left_marked), (118, 2, 0));
    let log = log.lock().unwrap().clone();
    let ch = changes(&log);
    assert_eq!(ch[0], "SELECT \"INBOX\"");
    let moves: Vec<&String> = ch.iter().filter(|c| c.starts_with("UID MOVE")).collect();
    assert_eq!(moves.len(), 3, "{ch:?}");
    let mut moved: Vec<u32> = Vec::new();
    for m in &moves {
        assert!(m.ends_with(" \"Old Mail\""), "{m}");
        let set = set_of(m.split_whitespace().nth(2).unwrap());
        assert!(set.len() <= 50, "{m}");
        moved.extend(set);
    }
    assert_eq!(moved, (1..=118).collect::<Vec<u32>>());
    assert!(!ch.iter().any(|c| c.contains("EXPUNGE") || c.starts_with("CLOSE")), "{ch:?}");
}

#[tokio::test]
async fn without_move_the_originals_are_expunged_by_uid_only_with_uidplus() {
    let (port, log) = serve(Server { caps: "UIDPLUS", validity: "777", uids: vec![3, 5, 7, 9] }).await;
    let carded = ["5".to_string(), "7".to_string()];
    let done = imap_tidy_apply(
        &mut conn(port).await,
        "me@example.com",
        "pw",
        "INBOX",
        "777",
        &carded,
        TidyAction::Delete,
        Some("Bin"),
    )
    .await
    .unwrap();
    assert_eq!(done.changed, 2);
    let ch = changes(&log.lock().unwrap());
    assert_eq!(
        ch,
        ["SELECT \"INBOX\"", "UID COPY 5,7 \"Bin\"", "UID STORE 5,7 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 5,7"]
    );

    // No UIDPLUS: left marked, nothing expunged at all, and it says so.
    let (port, log) = serve(Server { caps: "", validity: "777", uids: vec![3, 5, 7, 9] }).await;
    let done = imap_tidy_apply(
        &mut conn(port).await,
        "me@example.com",
        "pw",
        "INBOX",
        "777",
        &carded,
        TidyAction::Delete,
        Some("Bin"),
    )
    .await
    .unwrap();
    assert_eq!((done.changed, done.left_marked), (2, 2));
    let ch = changes(&log.lock().unwrap());
    assert!(!ch.iter().any(|c| c.contains("EXPUNGE")), "{ch:?}");
}

#[tokio::test]
async fn flags_change_only_on_carded_uids_and_a_renumbered_folder_stops_it() {
    let (port, log) = serve(Server { caps: "MOVE", validity: "777", uids: vec![3, 5, 7] }).await;
    let carded = ["3".to_string(), "7".to_string()];
    imap_tidy_apply(&mut conn(port).await, "me@example.com", "pw", "INBOX", "777", &carded, TidyAction::Read, None)
        .await
        .unwrap();
    let ch = changes(&log.lock().unwrap());
    assert_eq!(ch, ["SELECT \"INBOX\"", "UID STORE 3,7 +FLAGS.SILENT (\\Seen)"]);

    let (port, log) = serve(Server { caps: "MOVE", validity: "778", uids: vec![3, 5, 7] }).await;
    let err =
        imap_tidy_apply(&mut conn(port).await, "me@example.com", "pw", "INBOX", "777", &carded, TidyAction::Read, None)
            .await
            .unwrap_err();
    assert!(err.contains("renumbered") && err.contains("nothing was changed"), "{err}");
    let ch = changes(&log.lock().unwrap());
    assert_eq!(ch, ["SELECT \"INBOX\""], "{ch:?}");

    // the headers read again for an unsubscribe are checked the same way
    let (port, _) = serve(Server { caps: "", validity: "778", uids: vec![7] }).await;
    let err = imap_tidy_headers(&mut conn(port).await, "me@example.com", "pw", "INBOX", "777", &["7".to_string()])
        .await
        .unwrap_err();
    assert!(err.contains("renumbered"), "{err}");
}

#[tokio::test]
async fn the_tidy_guard_refuses_what_could_erase_or_touch_other_mail() {
    for bad in [
        "EXPUNGE",
        "CLOSE",
        "STORE 1 +FLAGS (\\Deleted)",
        "COPY 1 \"Bin\"",
        "MOVE 1 \"Bin\"",
        "DELETE \"INBOX\"",
        "CREATE \"X\"",
        "APPEND \"INBOX\" {3}",
        "UID EXPUNGE",
        "UID EXPUNGE 1:*",
        "UID EXPUNGE 5 6",
        "UID STORE 1:* +FLAGS.SILENT (\\Seen)",
        "UID STORE 5 FLAGS (\\Seen)",
        "UID STORE 5 +FLAGS.SILENT (\\Answered)",
        "UID STORE 5 +FLAGS.SILENT ()",
        "UID MOVE * \"Bin\"",
        "UID FETCH 5 (BODY[])",
        "UID THREAD REFS UTF-8 ALL",
        "NOOP\r\nEXPUNGE",
    ] {
        assert!(check_tidy_command(bad).is_err(), "{bad}");
    }
    for ok in [
        "LOGIN \"me\" \"pw\"",
        "SELECT \"INBOX\"",
        "UID SEARCH FROM news SINCE 1-Dec-2026",
        "UID FETCH 5,7 (UID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)])",
        "UID STORE 5,7 -FLAGS.SILENT (\\Seen)",
        "UID MOVE 5,7 \"Old Mail\"",
        "UID EXPUNGE 5,7",
    ] {
        assert!(check_tidy_command(ok).is_ok(), "{ok}");
    }
    // the read tools' guard is unchanged: no SELECT, no UID STORE there
    assert!(check_read_only_command("SELECT \"INBOX\"").is_err());
    assert!(check_read_only_command("UID STORE 5 +FLAGS (\\Seen)").is_err());

    // a refused line never reaches the server
    let (port, log) = serve(Server { caps: "", validity: "1", uids: vec![1] }).await;
    let mut t = conn(port).await;
    assert!(t.run_tidy_command("X1", "EXPUNGE").await.is_err());
    assert!(t.run_command("X2", "UID MOVE 1 \"Bin\"").await.is_err());
    let _ = t.run_tidy_command("X9", "LOGOUT").await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(log.lock().unwrap().clone(), ["LOGOUT"]);
}

#[test]
fn list_unsubscribe_is_read_from_its_header_only() {
    let u = parse_list_unsubscribe(
        "<mailto:leave@example.com?subject=stop%20please>, <https://lists.example.com/u/abc>",
        "List-Unsubscribe=One-Click",
        false,
    );
    assert_eq!(u.one_click.as_deref(), Some("https://lists.example.com/u/abc"));
    assert_eq!(u.mailto.as_deref(), Some("mailto:leave@example.com?subject=stop%20please"));
    // no one-click asked: the page is never posted to
    let page = parse_list_unsubscribe("<https://lists.example.com/u/abc>", "", false);
    assert_eq!((page.one_click, page.web_only.as_deref()), (None, Some("https://lists.example.com/u/abc")));
    // plain http is never one-click, and odd entries are dropped
    let odd = parse_list_unsubscribe(
        "<http://lists.example.com/u>, <https://x.example.com/a b>",
        "List-Unsubscribe=One-Click",
        false,
    );
    assert_eq!(odd, Default::default());

    assert_eq!(
        parse_mailto("mailto:leave@example.com?subject=stop%20please"),
        Some(("leave@example.com".into(), "stop please".into(), "unsubscribe".into()))
    );
    assert_eq!(parse_mailto("mailto:a@example.com,b@example.com"), None);
    assert_eq!(parse_mailto("https://example.com"), None);
}
