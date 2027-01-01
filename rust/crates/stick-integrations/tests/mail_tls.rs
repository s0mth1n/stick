//! The mailbox reaches a real mail server over checked TLS: IMAPS, and SMTP
//! by STARTTLS with the sign-in only inside TLS. The certificates are made
//! fresh for each run with the openssl tool, so no key is kept in the tree.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use stick_integrations::imap::{self, ImapTransport, PlainImapTransport, PlainSmtpTransport};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

struct Certs {
    _dir: PathBuf,
    client: Arc<rustls::ClientConfig>,
    server: Arc<rustls::ServerConfig>,
}

fn openssl(dir: &Path, args: &[&str]) {
    let ok = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("the openssl tool is needed for these tests");
    assert!(ok.status.success(), "openssl {args:?}: {}", String::from_utf8_lossy(&ok.stderr));
}

/// A throwaway CA and a certificate for localhost signed by it.
fn make_certs(tag: &str) -> Certs {
    let dir = std::env::temp_dir().join(format!("stick-mailtls-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    let mut a = vec!["req", "-x509"];
    a.extend(ec);
    a.extend(["-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Stick test CA"]);
    a.extend(["-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign"]);
    openssl(&dir, &a);
    let mut b = vec!["req"];
    b.extend(ec);
    b.extend(["-keyout", "leaf.key", "-out", "leaf.csr", "-subj", "/CN=localhost"]);
    openssl(&dir, &b);
    std::fs::write(
        dir.join("ext.cnf"),
        "subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n",
    )
    .unwrap();
    openssl(
        &dir,
        &[
            "x509",
            "-req",
            "-in",
            "leaf.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "leaf.pem",
            "-days",
            "2",
            "-extfile",
            "ext.cnf",
        ],
    );
    openssl(&dir, &["pkcs8", "-topk8", "-nocrypt", "-in", "leaf.key", "-out", "leaf8.key"]);

    let ca = CertificateDer::from_pem_file(dir.join("ca.pem")).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca).unwrap();
    let client = imap::tls_config_with_roots(roots);
    let chain = vec![CertificateDer::from_pem_file(dir.join("leaf.pem")).unwrap()];
    let key = PrivateKeyDer::from_pem_file(dir.join("leaf8.key")).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
    Certs { _dir: dir, client, server: Arc::new(server) }
}

#[tokio::test]
async fn the_mailbox_reads_a_remote_server_over_checked_tls() {
    let certs = make_certs("imap");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::clone(&certs.server));
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else { return };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else { return };
                let (r, mut w) = tokio::io::split(tls);
                let mut r = BufReader::new(r);
                w.write_all(b"* OK ready\r\n").await.unwrap();
                let mut line = String::new();
                while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let tag = line.split_whitespace().next().unwrap_or("").to_string();
                    let reply = if line.contains(" SEARCH") {
                        format!("* SEARCH 7\r\n{tag} OK done\r\n")
                    } else {
                        format!("{tag} OK done\r\n")
                    };
                    w.write_all(reply.as_bytes()).await.unwrap();
                    line.clear();
                }
            });
        }
    });

    let mut imap = PlainImapTransport::connect_tls("localhost", port, Arc::clone(&certs.client)).await.unwrap();
    imap.run_command("A1", "LOGIN \"me@example.com\" \"pw\"").await.unwrap();
    imap.run_command("A2", "EXAMINE \"INBOX\"").await.unwrap();
    let found = imap.run_command("A3", "SEARCH ALL").await.unwrap();
    assert!(found.iter().any(|l| l == "* SEARCH 7"), "{found:?}");

    // The certificate is checked: the public roots don't know this server.
    let err = PlainImapTransport::connect_tls("localhost", port, imap::default_tls_config()).await.err();
    assert!(err.as_deref().is_some_and(|e| e.contains("TLS")), "{err:?}");
    // And plain IMAP to a remote host is still refused.
    assert!(PlainImapTransport::connect("imap.example.com", 993).await.is_err());
}

type Log = Arc<Mutex<Vec<String>>>;

/// A mail server that offers STARTTLS (or not), then takes one message.
async fn smtp_server(certs: &Certs, offer_starttls: bool) -> (u16, Log, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let plain: Log = Arc::default();
    let secure: Log = Arc::default();
    let (p, s) = (Arc::clone(&plain), Arc::clone(&secure));
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::clone(&certs.server));
    tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        tcp.write_all(b"220 mail.test ready\r\n").await.unwrap();
        let mut buf = Vec::new();
        loop {
            let mut byte = [0u8; 1];
            if tcp.read(&mut byte).await.unwrap_or(0) == 0 {
                return;
            }
            buf.push(byte[0]);
            if !buf.ends_with(b"\r\n") {
                continue;
            }
            let line = String::from_utf8_lossy(&buf).trim_end().to_string();
            buf.clear();
            p.lock().unwrap().push(line.clone());
            if line.starts_with("EHLO") {
                let ext = if offer_starttls { "250-STARTTLS\r\n" } else { "" };
                tcp.write_all(format!("250-mail.test\r\n{ext}250 AUTH PLAIN\r\n").as_bytes()).await.unwrap();
            } else if line == "STARTTLS" {
                tcp.write_all(b"220 go ahead\r\n").await.unwrap();
                break;
            } else {
                tcp.write_all(b"502 no\r\n").await.unwrap();
            }
        }
        let tls = acceptor.accept(tcp).await.unwrap();
        let (r, mut w) = tokio::io::split(tls);
        let mut r = BufReader::new(r);
        let mut line = String::new();
        let mut in_data = false;
        let mut body = String::new();
        while r.read_line(&mut line).await.unwrap_or(0) > 0 {
            if in_data {
                if line == ".\r\n" {
                    in_data = false;
                    s.lock().unwrap().push(format!("BODY:{body}"));
                    w.write_all(b"250 queued\r\n").await.unwrap();
                } else {
                    body.push_str(&line);
                }
                line.clear();
                continue;
            }
            let cmd = line.trim_end().to_string();
            s.lock().unwrap().push(cmd.clone());
            let reply: &[u8] = if cmd.starts_with("EHLO") {
                b"250-mail.test\r\n250-PIPELINING\r\n250 AUTH PLAIN LOGIN\r\n"
            } else if cmd.starts_with("AUTH PLAIN") {
                b"235 signed in\r\n"
            } else if cmd == "DATA" {
                in_data = true;
                b"354 go\r\n"
            } else if cmd == "QUIT" {
                b"221 bye\r\n"
            } else {
                b"250 ok\r\n"
            };
            w.write_all(reply).await.unwrap();
            line.clear();
        }
    });
    (port, plain, secure)
}

#[tokio::test]
async fn mail_goes_out_by_starttls_and_the_password_only_inside_tls() {
    let certs = make_certs("smtp");
    let (port, plain, secure) = smtp_server(&certs, true).await;
    let mut smtp = PlainSmtpTransport::connect_tls("localhost", port, Arc::clone(&certs.client))
        .await
        .unwrap()
        .with_login("me@example.com", "pw-made-up");
    let sent = imap::send_gated(
        &mut smtp,
        "me@example.com",
        "you@example.com",
        "Hi",
        ".a line with a dot\nsecond line",
        || true,
    )
    .await;
    assert!(sent.is_ok(), "{sent:?}");

    let plain = plain.lock().unwrap().clone();
    assert_eq!(plain, vec!["EHLO stick.local".to_string(), "STARTTLS".to_string()]);
    let secure = secure.lock().unwrap().clone();
    let auth = secure.iter().find_map(|l| l.strip_prefix("AUTH PLAIN ")).expect("signed in inside TLS");
    let decoded = stick_integrations::base64::decode(auth).unwrap();
    assert_eq!(decoded, b"\0me@example.com\0pw-made-up");
    assert!(secure.iter().any(|l| l == "RCPT TO:<you@example.com>"), "{secure:?}");
    let body = secure.iter().find_map(|l| l.strip_prefix("BODY:")).unwrap();
    assert!(body.contains("\r\n..a line with a dot\r\nsecond line\r\n"), "{body:?}");
}

#[tokio::test]
async fn a_server_without_starttls_is_refused_before_any_password() {
    let certs = make_certs("nostarttls");
    let (port, plain, _secure) = smtp_server(&certs, false).await;
    let err = PlainSmtpTransport::connect_tls("localhost", port, Arc::clone(&certs.client)).await.err();
    assert!(err.as_deref().is_some_and(|e| e.contains("does not offer STARTTLS")), "{err:?}");
    assert!(plain.lock().unwrap().iter().all(|l| !l.starts_with("AUTH")));
}

/// A mailbox that answers from a script and keeps what it was asked.
struct ScriptedImap {
    list: Vec<String>,
    asked: Vec<String>,
}

#[async_trait::async_trait]
impl ImapTransport for ScriptedImap {
    async fn run_command(&mut self, tag: &str, cmd: &str) -> Result<Vec<String>, String> {
        imap::check_read_only_command(cmd)?;
        self.asked.push(cmd.to_string());
        let ok = format!("{tag} OK");
        Ok(if cmd.starts_with("LIST") {
            let mut l = self.list.clone();
            l.push(ok);
            l
        } else if cmd.starts_with("SEARCH") {
            vec!["* SEARCH 1 2 3".to_string(), ok]
        } else if cmd.starts_with("FETCH") {
            let n = cmd.split_whitespace().nth(1).unwrap_or("0");
            vec![
                format!("* {n} FETCH (BODY[] {{80}}"),
                "From: me@example.com".to_string(),
                "Subject: note".to_string(),
                String::new(),
                format!("Hi Priya,\r\nSent note number {n}.\r\nThanks,\r\nSri"),
                ")".to_string(),
                ok,
            ]
        } else {
            vec![ok]
        })
    }
}

/// With no Gmail, how he writes is learned from the Sent folder of his own
/// mailbox: the one the server marks as Sent, or the usual name for it.
#[tokio::test]
async fn his_writing_is_learned_from_the_sent_folder_of_his_mailbox() {
    let mut imap = ScriptedImap {
        list: vec![
            "* LIST (\\HasNoChildren) \"/\" \"INBOX\"".to_string(),
            "* LIST (\\HasNoChildren \\Sent) \"/\" \"Envoyés\"".to_string(),
            "* LIST (\\HasNoChildren) \"/\" \"Drafts\"".to_string(),
        ],
        asked: Vec::new(),
    };
    let bodies = imap::imap_sent_bodies(&mut imap, "me@example.com", "pw", 30).await.unwrap();
    assert_eq!(bodies.len(), 3, "{bodies:?}");
    assert!(bodies.iter().all(|b| b.contains("Hi Priya")), "{bodies:?}");
    assert!(imap.asked.iter().any(|c| c == "EXAMINE \"Envoyés\""), "{:?}", imap.asked);
    assert!(imap.asked.iter().all(|c| !c.starts_with("SELECT") && !c.contains("BODY[]")), "{:?}", imap.asked);

    let gmail_style = [
        "* LIST (\\HasChildren \\Noselect) \"/\" \"[Gmail]\"".to_string(),
        "* LIST (\\HasNoChildren) \"/\" \"[Gmail]/Sent Mail\"".to_string(),
    ];
    assert_eq!(imap::sent_folder_from_list(&gmail_style).as_deref(), Some("[Gmail]/Sent Mail"));
    assert_eq!(imap::sent_folder_from_list(&["* LIST () NIL INBOX".to_string()]), None);
}
