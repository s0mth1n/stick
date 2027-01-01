//! Mail from his own mailbox with copies, blind copies and files: every
//! reader gets their own RCPT TO, a blind copy is never written into the
//! message, and one refused address stops the whole send.

use async_trait::async_trait;
use stick_integrations::imap::{bare_addresses, send_gated_mail, OutMail, PlainSmtpTransport, SmtpTransport};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[derive(Default)]
struct Capture {
    rcpts: Vec<String>,
    raw: String,
}

#[async_trait]
impl SmtpTransport for Capture {
    async fn send_mail(&mut self, _from: &str, _to: &str, _raw: &str) -> Result<(), String> {
        Err("the one-recipient path must not be used for a mail with copies".to_string())
    }
    async fn send_mail_rcpts(&mut self, _from: &str, rcpts: &[String], raw: &str) -> Result<(), String> {
        self.rcpts = rcpts.to_vec();
        self.raw = raw.to_string();
        Ok(())
    }
}

#[test]
fn addresses_are_read_from_a_header_style_list_and_bad_ones_refused() {
    let got = bare_addresses("\"Rao, Asha\" <asha@example.com>; ravi@example.org, ASHA@example.com").unwrap();
    assert_eq!(got, vec!["asha@example.com".to_string(), "ravi@example.org".to_string()]);
    assert!(bare_addresses("").unwrap().is_empty());
    for bad in ["asha", "asha@", "a b@example.com", "x@localhost", "<asha@example.com", "a@@example.com"] {
        assert!(bare_addresses(bad).is_err(), "{bad} was taken as an address");
    }
}

#[tokio::test]
async fn copies_and_blind_copies_each_get_the_mail_and_the_blind_copy_stays_hidden() {
    let mut t = Capture::default();
    let files = vec![("notes.txt".to_string(), "text/plain".to_string(), b"made-up notes".to_vec())];
    let mail = OutMail {
        to: "Asha <asha@example.com>",
        cc: "ravi@example.org",
        bcc: "hidden@example.net",
        subject: "Plan",
        body: "See the notes.",
        attachments: &files,
        in_reply_to: "",
        references: "",
    };
    let (said, _) = send_gated_mail(&mut t, "me@example.com", &mail, || true).await.unwrap();
    assert_eq!(t.rcpts, vec!["asha@example.com", "ravi@example.org", "hidden@example.net"]);
    assert!(t.raw.starts_with("From: me@example.com\r\n"), "{}", t.raw);
    assert!(t.raw.contains("\r\nCc: ravi@example.org\r\n"), "{}", t.raw);
    assert!(!t.raw.to_ascii_lowercase().contains("bcc"), "the blind copy was written into the mail: {}", t.raw);
    assert!(!t.raw.contains("hidden@example.net"), "{}", t.raw);
    assert!(t.raw.contains("multipart/mixed") && t.raw.contains("filename=\"notes.txt\""), "{}", t.raw);
    assert!(said.contains("blind-copying hidden@example.net") && said.contains("notes.txt"), "{said}");
}

#[tokio::test]
async fn nothing_is_sent_without_approval_or_with_a_bad_address() {
    let mut t = Capture::default();
    let mail = OutMail {
        to: "asha@example.com",
        cc: "not an address",
        bcc: "",
        subject: "",
        body: "x",
        attachments: &[],
        in_reply_to: "",
        references: "",
    };
    assert!(send_gated_mail(&mut t, "me@example.com", &mail, || true).await.is_err());
    let ok = OutMail { cc: "", ..mail };
    assert!(send_gated_mail(&mut t, "me@example.com", &ok, || false).await.is_err());
    assert!(t.rcpts.is_empty() && t.raw.is_empty());
}

/// A made-up SMTP server on loopback that refuses `refuse` and records what
/// it was told.
async fn fake_server(refuse: &'static str) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let (r, mut w) = sock.into_split();
        let mut r = BufReader::new(r);
        let mut log = Vec::new();
        w.write_all(b"220 fake\r\n").await.unwrap();
        let mut in_data = false;
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let l = line.trim_end().to_string();
            if in_data {
                if l == "." {
                    in_data = false;
                    log.push("END DATA".to_string());
                    w.write_all(b"250 queued\r\n").await.unwrap();
                }
                continue;
            }
            log.push(l.clone());
            let up = l.to_ascii_uppercase();
            let reply: &[u8] = if up.starts_with("RCPT") && l.contains(refuse) {
                b"550 no such user\r\n"
            } else if up.starts_with("DATA") {
                in_data = true;
                b"354 go\r\n"
            } else if up.starts_with("QUIT") {
                w.write_all(b"221 bye\r\n").await.unwrap();
                break;
            } else {
                b"250 ok\r\n"
            };
            w.write_all(reply).await.unwrap();
        }
        log
    });
    (port, h)
}

#[tokio::test]
async fn the_real_connection_names_every_reader_and_stops_when_one_is_refused() {
    let (port, h) = fake_server("nobody-refused").await;
    let mut smtp = PlainSmtpTransport::connect("127.0.0.1", port).await.unwrap();
    let mail = OutMail {
        to: "asha@example.com",
        cc: "ravi@example.org",
        bcc: "hidden@example.net",
        subject: "Hi",
        body: "Hello",
        attachments: &[],
        in_reply_to: "",
        references: "",
    };
    send_gated_mail(&mut smtp, "me@example.com", &mail, || true).await.unwrap();
    let log = h.await.unwrap();
    let rcpt: Vec<&String> = log.iter().filter(|l| l.starts_with("RCPT")).collect();
    assert_eq!(rcpt, ["RCPT TO:<asha@example.com>", "RCPT TO:<ravi@example.org>", "RCPT TO:<hidden@example.net>"]);
    assert!(log.iter().any(|l| l == "END DATA"), "{log:?}");

    let (port, h) = fake_server("ravi@example.org").await;
    let mut smtp = PlainSmtpTransport::connect("127.0.0.1", port).await.unwrap();
    let err = send_gated_mail(&mut smtp, "me@example.com", &mail, || true).await.unwrap_err();
    assert!(err.contains("ravi@example.org") && err.contains("nothing was sent"), "{err}");
    let log = h.await.unwrap();
    assert!(!log.iter().any(|l| l == "DATA" || l == "END DATA"), "the mail went out anyway: {log:?}");
    assert!(!log.iter().any(|l| l.contains("hidden@example.net")), "{log:?}");
}
