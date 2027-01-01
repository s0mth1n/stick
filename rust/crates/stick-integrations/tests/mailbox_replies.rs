//! Replies and files from his own mailbox: the message answered is read
//! without changing anything on the server, its thread headers are kept for
//! the reply, and files are found in any part of a mail. All addresses and
//! contents here are made up.

use async_trait::async_trait;
use stick_integrations::imap::{
    decode_message, fetched_message, imap_fetch_raw, message_attachments, send_gated_mail, ImapTransport, OutMail,
    PlainImapTransport, SmtpTransport,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const ORIGINAL: &str = "From: Asha Rao <asha@example.com>\r\n\
To: me@example.com\r\n\
Subject: Venue for Friday\r\n\
Message-ID: <venue-2@example.com>\r\n\
References: <venue-1@example.com>\r\n\
\x20<venue-1b@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Which hall works?\r\n\
* a line that starts with a star\r\n\
--outer\r\n\
Content-Type: application/pdf; name=\"floor plan.pdf\"\r\n\
Content-Disposition: attachment; filename=\"floor plan.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
bWFkZS11cCBmbG9vciBwbGFu\r\n\
--outer--\r\n";

/// A made-up IMAP server on loopback that serves one message and keeps every
/// command it was sent.
async fn imap_server(raw: &'static str) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let (r, mut w) = sock.into_split();
        let mut r = BufReader::new(r);
        let mut log = Vec::new();
        w.write_all(b"* OK fake\r\n").await.unwrap();
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let line = line.trim_end().to_string();
            let (tag, cmd) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            log.push(cmd.to_string());
            let reply = if cmd.starts_with("FETCH") {
                format!("* 1 FETCH (BODY[] {{{}}}\r\n{raw})\r\n{tag} OK done\r\n", raw.len())
            } else if cmd.starts_with("EXAMINE") {
                format!("* 1 EXISTS\r\n{tag} OK [READ-ONLY] done\r\n")
            } else {
                format!("{tag} OK done\r\n")
            };
            w.write_all(reply.as_bytes()).await.unwrap();
            if cmd.starts_with("LOGOUT") {
                break;
            }
        }
        log
    });
    (port, h)
}

#[tokio::test]
async fn the_message_answered_is_read_only_and_keeps_its_thread_headers() {
    let (port, server) = imap_server(ORIGINAL).await;
    let mut imap = PlainImapTransport::connect("127.0.0.1", port).await.unwrap();
    let raw = imap_fetch_raw(&mut imap, "me@example.com", "pw", "INBOX", "1").await.unwrap();
    let log = server.await.unwrap();
    assert!(log.iter().any(|c| c == "EXAMINE \"INBOX\""), "{log:?}");
    assert!(log.iter().any(|c| c == "FETCH 1 (BODY.PEEK[])"), "{log:?}");
    assert!(
        log.iter().all(|c| !c.starts_with("SELECT") && !c.contains("BODY[]") && !c.starts_with("STORE")),
        "{log:?}"
    );

    let msg = decode_message(&raw);
    assert_eq!(msg.message_id, "<venue-2@example.com>");
    assert_eq!(msg.references, "<venue-1@example.com> <venue-1b@example.com>");
    assert_eq!(msg.subject, "Venue for Friday");
    // A body line that starts with a star is part of the mail, not an IMAP answer.
    assert!(msg.body.contains("* a line that starts with a star"), "{}", msg.body);
    assert!(!raw.trim_end().ends_with(')'), "the closing parenthesis was kept: {raw}");

    // A number that is not a message number goes nowhere near the server.
    let mut quiet = Quiet(Vec::new());
    assert!(imap_fetch_raw(&mut quiet, "me@example.com", "pw", "INBOX", "1 STORE").await.is_err());
    assert!(quiet.0.is_empty(), "{:?}", quiet.0);
}

struct Quiet(Vec<String>);

#[async_trait]
impl ImapTransport for Quiet {
    async fn run_command(&mut self, _tag: &str, cmd: &str) -> Result<Vec<String>, String> {
        self.0.push(cmd.to_string());
        Ok(Vec::new())
    }
}

#[test]
fn the_literal_is_taken_whole_from_a_fetch_answer() {
    let lines: Vec<String> = ["* 3 FETCH (BODY[] {20}", "Subject: x", "", "*bold* line", " UID 9)", "R3 OK done"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(fetched_message(&lines, "R3"), "Subject: x\r\n\r\n*bold* line");
}

#[derive(Default)]
struct Capture {
    raw: String,
}

#[async_trait]
impl SmtpTransport for Capture {
    async fn send_mail(&mut self, _from: &str, _to: &str, _raw: &str) -> Result<(), String> {
        Err("unused".to_string())
    }
    async fn send_mail_rcpts(&mut self, _from: &str, _rcpts: &[String], raw: &str) -> Result<(), String> {
        self.raw = raw.to_string();
        Ok(())
    }
}

#[tokio::test]
async fn a_reply_carries_in_reply_to_and_references() {
    let mut t = Capture::default();
    let mail = OutMail {
        to: "asha@example.com",
        cc: "",
        bcc: "",
        subject: "Re: Venue for Friday",
        body: "Hall B.",
        attachments: &[],
        in_reply_to: "<venue-2@example.com>",
        references: "<venue-1@example.com> <venue-2@example.com>",
    };
    let (said, _) = send_gated_mail(&mut t, "me@example.com", &mail, || true).await.unwrap();
    assert!(t.raw.contains("\r\nIn-Reply-To: <venue-2@example.com>\r\n"), "{}", t.raw);
    assert!(t.raw.contains("\r\nReferences: <venue-1@example.com> <venue-2@example.com>\r\n"), "{}", t.raw);
    assert!(said.contains("as a reply in the same thread"), "{said}");

    // A new mail has neither header.
    let mut t2 = Capture::default();
    let fresh = OutMail { in_reply_to: "", references: "", ..mail };
    send_gated_mail(&mut t2, "me@example.com", &fresh, || true).await.unwrap();
    assert!(!t2.raw.contains("In-Reply-To") && !t2.raw.contains("References"), "{}", t2.raw);
}

#[test]
fn files_are_found_in_nested_parts_and_in_every_name_form() {
    let files = message_attachments(ORIGINAL);
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].name, "floor plan.pdf");
    assert_eq!(files[0].mime, "application/pdf");
    assert_eq!(files[0].data, b"made-up floor plan");

    let nested = "Content-Type: multipart/mixed; boundary=a\r\n\r\n--a\r\n\
Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\n\
Content-Type: text/plain\r\n\r\nhello\r\n--b\r\n\
Content-Type: text/html\r\n\r\n<p>hello</p>\r\n--b--\r\n\
--a\r\n\
Content-Type: text/plain\r\nContent-Disposition: attachment;\r\n filename*=utf-8''r%C3%A9sum%C3%A9.txt\r\n\r\nline one\r\n\
--a\r\n\
Content-Type: text/csv; name=\"=?utf-8?B?bGlzdC5jc3Y=?=\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\na=3Db\r\n\
--a\r\n\
Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename*0=\"long-\"; filename*1=\"name.bin\"\r\n\r\nxyz\r\n\
--a\r\n\
Content-Type: message/rfc822\r\n\r\n\
Content-Type: multipart/mixed; boundary=c\r\n\r\n--c\r\n\
Content-Type: text/plain\r\n\r\nforwarded\r\n--c\r\n\
Content-Type: image/png\r\nContent-Disposition: attachment; filename=\"inner.png\"\r\nContent-Transfer-Encoding: base64\r\n\r\naW5uZXI=\r\n--c--\r\n\
--a--\r\n";
    let files = message_attachments(nested);
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["résumé.txt", "list.csv", "long-name.bin", "inner.png"], "{files:?}");
    assert_eq!(files[0].data, b"line one");
    assert_eq!(files[1].data, b"a=b");
    assert_eq!(files[3].data, b"inner");
    // The plain and HTML bodies are not files.
    assert!(message_attachments("Content-Type: text/plain\r\n\r\njust text").is_empty());
}
