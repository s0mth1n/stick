//! Generic read-only IMAP + approval-gated SMTP mailbox mirroring `backend/stick/mail.py`.
//! Improvements over Python:
//! - Enforces host-scoped credential lookup via `stick_safety::secrets::resolve`
//!   instead of calling raw vault loaders.
//! - Decodes RFC 2047 encoded-word full addresses (fixes `=?utf-8?...` sender names).
//! - Refuses mutating IMAP commands on read paths (`EXAMINE` + `BODY.PEEK[]` only).
//! - Speaks plaintext only to a loopback bridge (Proton Bridge, a local
//!   tunnel); any other server is reached over TLS with its certificate
//!   checked, IMAP on 993 and SMTP on 465 or by STARTTLS, and a password
//!   never goes out in the clear.

use crate::base64;
use crate::google::gmail::html_to_text;
use async_trait::async_trait;
use regex::Regex;
use std::sync::Arc;
use std::sync::OnceLock;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio_rustls::rustls;

/// A byte stream that may or may not be wrapped in TLS.
pub trait MailStream: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> MailStream for T {}
type Reader = BufReader<ReadHalf<Box<dyn MailStream>>>;
type Writer = WriteHalf<Box<dyn MailStream>>;

/// Checked TLS for mail servers: the public web roots, nothing skipped.
pub fn default_tls_config() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    Arc::clone(CFG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        tls_config_with_roots(roots)
    }))
}

/// A TLS client config that trusts exactly `roots`. ring is the one crypto
/// provider built into Stick; its default suite set is what mail servers speak.
#[allow(deprecated)]
pub fn tls_config_with_roots(roots: rustls::RootCertStore) -> Arc<rustls::ClientConfig> {
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(cfg)
}

async fn tls_wrap<S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static>(
    stream: S,
    host: &str,
    cfg: Arc<rustls::ClientConfig>,
) -> Result<Box<dyn MailStream>, String> {
    let name = rustls::pki_types::ServerName::try_from(host.trim().to_string())
        .map_err(|_| format!("not a valid server name for TLS: {host}"))?;
    let tls = tokio_rustls::TlsConnector::from(cfg)
        .connect(name, stream)
        .await
        .map_err(|e| format!("TLS with {host} failed: {e}"))?;
    Ok(Box::new(tls))
}

fn split_stream(stream: Box<dyn MailStream>) -> (Reader, Writer) {
    let (r, w) = tokio::io::split(stream);
    (BufReader::new(r), w)
}

pub const READ_ONLY_COMMANDS: &[&str] =
    &["LOGIN", "EXAMINE", "SEARCH", "FETCH", "NOOP", "LOGOUT", "CAPABILITY", "LIST"];
pub const MUTATING_COMMANDS: &[&str] =
    &["STORE", "COPY", "MOVE", "EXPUNGE", "APPEND", "DELETE", "SUBSCRIBE", "UNSUBSCRIBE", "CREATE", "RENAME"];

#[derive(Debug, Clone)]
pub struct MailAccount {
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub user: String,
    pub folder: String,
    pub secret_name: String,
}

pub fn check_read_only_command(cmd_line: &str) -> Result<(), String> {
    let verb = cmd_line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
    if MUTATING_COMMANDS.contains(&verb.as_str()) {
        return Err(format!("refused mutating IMAP command '{verb}' on read-only mailbox path"));
    }
    if verb == "SELECT" {
        return Err("refused SELECT on read-only mailbox path; use EXAMINE".to_string());
    }
    if !verb.is_empty() && !READ_ONLY_COMMANDS.contains(&verb.as_str()) {
        return Err(format!("command '{verb}' is not allowed on read-only mailbox path"));
    }
    if verb == "FETCH" && cmd_line.to_ascii_uppercase().contains("BODY[") {
        return Err("refused BODY[] without .PEEK[] on read-only mailbox path".to_string());
    }
    Ok(())
}

/// What the tidy path may send. Only these verbs, and after UID only these
/// commands; a bare STORE, COPY, MOVE or EXPUNGE (which act on sequence
/// numbers, or on every deleted message), CLOSE (which erases every deleted
/// message), DELETE, CREATE, RENAME and APPEND are all refused.
pub const TIDY_COMMANDS: &[&str] = &["LOGIN", "CAPABILITY", "LIST", "EXAMINE", "SELECT", "UID", "NOOP", "LOGOUT"];
pub const TIDY_UID_COMMANDS: &[&str] = &["SEARCH", "FETCH", "STORE", "MOVE", "COPY", "EXPUNGE"];
const TIDY_FLAGS: &[&str] = &["\\SEEN", "\\FLAGGED", "\\DELETED"];
const TIDY_STORE_ITEMS: &[&str] = &["+FLAGS", "+FLAGS.SILENT", "-FLAGS", "-FLAGS.SILENT"];

fn explicit_uid_set(set: &str) -> bool {
    !set.is_empty() && set.split(',').all(|u| !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()))
}

/// The guard for the tidy path. Changes name their messages by UID, one by
/// one (no ranges, no `*`), a flag change adds or removes only \Seen,
/// \Flagged or \Deleted, and EXPUNGE is only ever UID EXPUNGE of named UIDs.
pub fn check_tidy_command(cmd_line: &str) -> Result<(), String> {
    if cmd_line.contains(['\r', '\n']) {
        return Err("refused a line break inside an IMAP command".to_string());
    }
    let mut words = cmd_line.split_whitespace();
    let verb = words.next().unwrap_or("").to_ascii_uppercase();
    if !TIDY_COMMANDS.contains(&verb.as_str()) {
        return Err(format!("command '{verb}' is not allowed when tidying mail"));
    }
    if verb != "UID" {
        return Ok(());
    }
    let sub = words.next().unwrap_or("").to_ascii_uppercase();
    if !TIDY_UID_COMMANDS.contains(&sub.as_str()) {
        return Err(format!("command 'UID {sub}' is not allowed when tidying mail"));
    }
    let set = words.next().unwrap_or("");
    match sub.as_str() {
        "FETCH" if cmd_line.to_ascii_uppercase().contains("BODY[") => {
            Err("refused BODY[] without .PEEK[] when tidying mail".to_string())
        }
        "STORE" | "MOVE" | "COPY" | "EXPUNGE" if !explicit_uid_set(set) => {
            Err(format!("refused UID {sub} without a list of named messages"))
        }
        "EXPUNGE" if words.next().is_some() => Err("refused UID EXPUNGE with more than a list of UIDs".to_string()),
        "STORE" => {
            let item = words.next().unwrap_or("").to_ascii_uppercase();
            if !TIDY_STORE_ITEMS.contains(&item.as_str()) {
                return Err(format!("refused UID STORE {item}: flags are only added or removed"));
            }
            let flags: String = words.collect::<Vec<_>>().join(" ");
            let inner = flags.trim().trim_start_matches('(').trim_end_matches(')');
            if inner.trim().is_empty() {
                return Err("refused UID STORE with no flag".to_string());
            }
            for f in inner.split_whitespace() {
                if !TIDY_FLAGS.contains(&f.to_ascii_uppercase().as_str()) {
                    return Err(format!("refused UID STORE of flag {f}"));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Resolve mailbox password strictly through host-scoped `stick_safety::secrets::resolve`.
pub fn resolve_password(account: &MailAccount, for_smtp: bool) -> Result<String, String> {
    let (scheme, host) =
        if for_smtp { ("smtp", account.smtp_host.as_str()) } else { ("imap", account.imap_host.as_str()) };
    let placeholder = format!("{{{{secret:{}}}}}", account.secret_name);
    let url = format!("{scheme}://{host}");
    stick_safety::secrets::resolve(&placeholder, &url).map_err(|e| e.to_string())
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Decode RFC 2047 encoded words (`=?UTF-8?B?...?=` and `=?UTF-8?Q?...?=`).
pub fn decode_rfc2047(input: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)=\?([^?]+)\?([BQ])\?([^?]+)\?=").unwrap());
    re.replace_all(input, |caps: &regex::Captures<'_>| {
        let enc = caps[2].to_ascii_uppercase();
        let payload = &caps[3];
        let bytes = if enc == "B" {
            base64::decode(payload).unwrap_or_else(|_| payload.as_bytes().to_vec())
        } else {
            decode_quoted_printable(&payload.replace('_', " "))
        };
        String::from_utf8_lossy(&bytes).into_owned()
    })
    .into_owned()
}

pub fn decode_quoted_printable(input: &str) -> Vec<u8> {
    let b = input.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'=' && i + 2 < b.len() {
            if b[i + 1] == b'\r' && i + 2 < b.len() && b[i + 2] == b'\n' {
                i += 3;
                continue;
            }
            if b[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedEmail {
    pub from: String,
    pub to: String,
    pub subject: String,
    pub date: String,
    pub body: String,
    /// The message's own Message-ID, angle brackets kept, for a reply's
    /// In-Reply-To.
    pub message_id: String,
    /// Its References chain, for a reply's References.
    pub references: String,
    /// Where the sender asks for replies to go, if anywhere.
    pub reply_to: String,
}

/// Decode a raw RFC 5322 email (headers with RFC 2047 encoded words, base64/QP,
/// simple multipart, and HTML-to-text fallback).
pub fn decode_message(raw: &str) -> DecodedEmail {
    let (hdr_block, body_block) = raw.split_once("\r\n\r\n").or_else(|| raw.split_once("\n\n")).unwrap_or((raw, ""));
    let mut from = String::new();
    let mut to = String::new();
    let mut subject = String::new();
    let mut date = String::new();
    let mut message_id = String::new();
    let mut references = String::new();
    let mut reply_to = String::new();
    let mut content_type = String::new();
    let mut cte = String::new();
    let mut unfolded: Vec<String> = Vec::new();
    for line in hdr_block.lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !unfolded.is_empty() {
            let last = unfolded.last_mut().unwrap();
            last.push(' ');
            last.push_str(line.trim());
        } else {
            unfolded.push(line.to_string());
        }
    }
    for ln in &unfolded {
        if let Some((k, v)) = ln.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim();
            match kl.as_str() {
                "from" => from = decode_rfc2047(vt),
                "to" => to = decode_rfc2047(vt),
                "subject" => subject = decode_rfc2047(vt),
                "date" => date = vt.to_string(),
                "message-id" => message_id = vt.to_string(),
                "references" => references = vt.split_whitespace().collect::<Vec<_>>().join(" "),
                "reply-to" => reply_to = decode_rfc2047(vt),
                "content-type" => content_type = vt.to_string(),
                "content-transfer-encoding" => cte = vt.to_ascii_lowercase(),
                _ => {}
            }
        }
    }
    let body = if let Some(boundary) = extract_boundary(&content_type) {
        let delim = format!("--{boundary}");
        let mut plain = None;
        let mut html = None;
        for part in body_block.split(&delim).skip(1) {
            if part.starts_with("--") {
                break;
            }
            let sub = decode_message(part.trim_start_matches(['\r', '\n']));
            let low = part.to_ascii_lowercase();
            if low.contains("text/plain") && plain.is_none() {
                plain = Some(sub.body);
            } else if low.contains("text/html") && html.is_none() {
                html = Some(sub.body);
            }
        }
        plain.or(html).unwrap_or_else(|| body_block.trim().to_string())
    } else {
        let bytes = match cte.trim() {
            "base64" => base64::decode(body_block).unwrap_or_else(|_| body_block.as_bytes().to_vec()),
            "quoted-printable" => decode_quoted_printable(body_block),
            _ => body_block.as_bytes().to_vec(),
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if content_type.to_ascii_lowercase().contains("text/html") {
            html_to_text(&text)
        } else {
            text.trim().to_string()
        }
    };
    DecodedEmail { from, to, subject, date, body, message_id, references, reply_to }
}

/// One file attached to a mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailFile {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

fn split_part(part: &str) -> (&str, &str) {
    if let Some(rest) = part.strip_prefix("\r\n").or_else(|| part.strip_prefix('\n')) {
        return ("", rest);
    }
    part.split_once("\r\n\r\n").or_else(|| part.split_once("\n\n")).unwrap_or((part, ""))
}

fn unfold_headers(block: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in block.lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            let last = out.last_mut().unwrap();
            last.1.push(' ');
            last.1.push_str(line.trim());
        } else if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    out
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// A parameter of a MIME header such as `filename` in Content-Disposition,
/// in any of its forms: quoted, RFC 2047 words, RFC 2231 `name*=utf-8''...`
/// and RFC 2231 continuations `name*0=`, `name*1*=`.
fn header_param(value: &str, key: &str) -> Option<String> {
    let mut params: Vec<(String, String)> = Vec::new();
    let (mut cur, mut quoted) = (String::new(), false);
    let mut pieces = Vec::new();
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => pieces.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    pieces.push(cur);
    for piece in pieces.iter().skip(1) {
        if let Some((k, v)) = piece.split_once('=') {
            let v = v.trim();
            let v = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(v);
            params.push((k.trim().to_ascii_lowercase(), v.replace("\\\"", "\"")));
        }
    }
    let key = key.to_ascii_lowercase();
    if let Some((_, v)) = params.iter().find(|(k, _)| *k == format!("{key}*")) {
        let enc = v.splitn(3, '\'').nth(2).unwrap_or(v);
        return Some(String::from_utf8_lossy(&percent_decode(enc)).into_owned());
    }
    let mut pieces: Vec<(usize, bool, &str)> = params
        .iter()
        .filter_map(|(k, v)| {
            let rest = k.strip_prefix(&format!("{key}*"))?;
            let (n, enc) = match rest.strip_suffix('*') {
                Some(n) => (n, true),
                None => (rest, false),
            };
            n.parse::<usize>().ok().map(|n| (n, enc, v.as_str()))
        })
        .collect();
    if !pieces.is_empty() {
        pieces.sort_by_key(|p| p.0);
        let mut bytes = Vec::new();
        for (n, enc, v) in pieces {
            if enc {
                let v = if n == 0 { v.splitn(3, '\'').nth(2).unwrap_or(v) } else { v };
                bytes.extend(percent_decode(v));
            } else {
                bytes.extend_from_slice(v.as_bytes());
            }
        }
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    params.iter().find(|(k, _)| *k == key).map(|(_, v)| decode_rfc2047(v))
}

/// The files attached to a raw mail, in the order they appear, looking inside
/// nested multiparts and forwarded messages.
pub fn message_attachments(raw: &str) -> Vec<MailFile> {
    let mut out = Vec::new();
    collect_files(raw, &mut out, 0);
    out
}

fn collect_files(part: &str, out: &mut Vec<MailFile>, depth: usize) {
    if depth > 8 {
        return;
    }
    let (hdr, body) = split_part(part);
    let headers = unfold_headers(hdr);
    let get = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or("");
    let ct = get("content-type");
    let disp = get("content-disposition");
    let cte = get("content-transfer-encoding").trim().to_ascii_lowercase();
    let ct_low = ct.to_ascii_lowercase();
    let is_attachment = disp.trim().to_ascii_lowercase().starts_with("attachment");
    if ct_low.starts_with("multipart/") {
        if let Some(boundary) = header_param(ct, "boundary").or_else(|| extract_boundary(ct)) {
            let delim = format!("--{boundary}");
            for sub in body.split(delim.as_str()).skip(1) {
                if sub.starts_with("--") {
                    break;
                }
                let sub = sub.strip_prefix("\r\n").or_else(|| sub.strip_prefix('\n')).unwrap_or(sub);
                collect_files(sub, out, depth + 1);
            }
        }
        return;
    }
    let name = header_param(disp, "filename").or_else(|| header_param(ct, "name")).unwrap_or_default();
    if ct_low.starts_with("message/rfc822") && !is_attachment && name.is_empty() {
        collect_files(body, out, depth + 1);
        return;
    }
    if name.trim().is_empty() && !is_attachment {
        return;
    }
    let body = body.strip_suffix("\r\n").or_else(|| body.strip_suffix('\n')).unwrap_or(body);
    let data = match cte.as_str() {
        "base64" => base64::decode(body).unwrap_or_else(|_| body.as_bytes().to_vec()),
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.as_bytes().to_vec(),
    };
    let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let mime = if mime.is_empty() { "application/octet-stream".to_string() } else { mime };
    let name = if name.trim().is_empty() { "attachment".to_string() } else { name.trim().to_string() };
    out.push(MailFile { name, mime, data });
}

/// The message itself out of a FETCH (BODY.PEEK[]) answer: the lines of the
/// literal, without the untagged FETCH line, the closing parenthesis and the
/// tagged status line.
pub fn fetched_message(lines: &[String], tag: &str) -> String {
    let mut body: Vec<&str> = Vec::new();
    let mut started = false;
    for l in lines {
        if l.starts_with(tag) && l[tag.len()..].starts_with(' ') {
            break;
        }
        if !started {
            if l.starts_with('*') && l.ends_with('}') {
                started = true;
            }
            continue;
        }
        body.push(l);
    }
    if !started {
        // No literal marker: keep the old reading of the answer.
        return lines
            .iter()
            .filter(|l| !l.starts_with('*') && !l.starts_with(tag))
            .cloned()
            .collect::<Vec<_>>()
            .join("\r\n");
    }
    if let Some(last) = body.last() {
        let t = last.trim();
        if t.starts_with(')') || (last.starts_with(' ') && t.ends_with(')')) {
            body.pop();
        }
    }
    body.join("\r\n")
}

/// One message from `folder`, read without changing anything on the server:
/// EXAMINE, never SELECT, and BODY.PEEK so it is not marked read.
pub async fn imap_fetch_raw(
    transport: &mut dyn ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
    id: &str,
) -> Result<String, String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err("uid must be numeric".to_string());
    }
    transport
        .run_command("R1", &format!("LOGIN \"{}\" \"{}\"", user.replace('"', ""), password.replace('"', "")))
        .await?;
    transport.run_command("R2", &format!("EXAMINE \"{}\"", folder.replace('"', ""))).await?;
    let resp = transport.run_command("R3", &format!("FETCH {id} (BODY.PEEK[])")).await;
    let _ = transport.run_command("R9", "LOGOUT").await;
    let raw = fetched_message(&resp?, "R3");
    if raw.trim().is_empty() {
        return Err(format!("there is no message {id} in {folder}"));
    }
    Ok(raw)
}

fn extract_boundary(ct: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?i)boundary="?([^";\s]+)"?"#).unwrap());
    re.captures(ct).map(|c| c[1].to_string())
}

#[async_trait]
pub trait ImapTransport: Send + Sync {
    async fn run_command(&mut self, tag: &str, cmd: &str) -> Result<Vec<String>, String>;
    /// A command on the tidy path, checked by `check_tidy_command` instead
    /// of the read-only guard. A connection that cannot tidy refuses it.
    async fn run_tidy_command(&mut self, tag: &str, cmd: &str) -> Result<Vec<String>, String> {
        let _ = (tag, cmd);
        Err("this mail connection cannot tidy mail; nothing was changed".to_string())
    }
}

#[async_trait]
pub trait SmtpTransport: Send + Sync {
    async fn send_mail(&mut self, from: &str, to: &str, raw_msg: &str) -> Result<(), String>;
    /// One message to every address in `rcpts`, each its own RCPT TO, so a
    /// blind copy reaches its reader without being written in the headers.
    async fn send_mail_rcpts(&mut self, from: &str, rcpts: &[String], raw_msg: &str) -> Result<(), String> {
        match rcpts {
            [one] => self.send_mail(from, one, raw_msg).await,
            _ => Err("this mail connection takes one recipient at a time; nothing was sent".to_string()),
        }
    }
    fn last_noop_code(&self) -> u16 {
        0
    }
}

/// IMAP over a line stream: plain to a loopback bridge, TLS to anything else.
pub struct PlainImapTransport {
    reader: Reader,
    writer: Writer,
}

impl PlainImapTransport {
    /// Plain TCP, for a loopback bridge only.
    pub async fn connect(host: &str, port: u16) -> Result<Self, String> {
        if !is_loopback_host(host) {
            return Err(format!("refusing plaintext IMAP to non-loopback host {host}; use connect_auto for TLS"));
        }
        let stream = TcpStream::connect((host, port)).await.map_err(|e| format!("imap connect failed: {e}"))?;
        Self::start(Box::new(stream)).await
    }

    /// Plain to a loopback bridge, checked TLS (IMAPS) to any other host.
    pub async fn connect_auto(host: &str, port: u16) -> Result<Self, String> {
        if is_loopback_host(host) {
            Self::connect(host, port).await
        } else {
            Self::connect_tls(host, port, default_tls_config()).await
        }
    }

    /// IMAP over TLS from the first byte, with the certificate checked
    /// against `cfg`'s roots.
    pub async fn connect_tls(host: &str, port: u16, cfg: Arc<rustls::ClientConfig>) -> Result<Self, String> {
        let tcp = TcpStream::connect((host, port)).await.map_err(|e| format!("imap connect failed: {e}"))?;
        Self::start(tls_wrap(tcp, host, cfg).await?).await
    }

    async fn start(stream: Box<dyn MailStream>) -> Result<Self, String> {
        let (mut reader, writer) = split_stream(stream);
        let mut greeting = String::new();
        let _ = reader.read_line(&mut greeting).await;
        Ok(Self { reader, writer })
    }
}

#[async_trait]
impl ImapTransport for PlainImapTransport {
    async fn run_command(&mut self, tag: &str, cmd: &str) -> Result<Vec<String>, String> {
        check_read_only_command(cmd)?;
        self.send_line(tag, cmd).await
    }

    async fn run_tidy_command(&mut self, tag: &str, cmd: &str) -> Result<Vec<String>, String> {
        check_tidy_command(cmd)?;
        self.send_line(tag, cmd).await
    }
}

impl PlainImapTransport {
    async fn send_line(&mut self, tag: &str, cmd: &str) -> Result<Vec<String>, String> {
        let line = format!("{tag} {cmd}\r\n");
        self.writer.write_all(line.as_bytes()).await.map_err(|e| format!("imap write failed: {e}"))?;
        self.writer.flush().await.map_err(|e| format!("imap flush failed: {e}"))?;
        let mut lines = Vec::new();
        let ok_pfx = format!("{tag} OK");
        let no_pfx = format!("{tag} NO");
        let bad_pfx = format!("{tag} BAD");
        loop {
            let mut buf = String::new();
            let n = self.reader.read_line(&mut buf).await.map_err(|e| format!("imap read failed: {e}"))?;
            if n == 0 {
                break;
            }
            let trimmed = buf.trim_end_matches(['\r', '\n']).to_string();
            if trimmed.starts_with(&ok_pfx) {
                lines.push(trimmed);
                return Ok(lines);
            }
            if trimmed.starts_with(&no_pfx) || trimmed.starts_with(&bad_pfx) {
                return Err(format!("imap error: {trimmed}"));
            }
            lines.push(trimmed);
        }
        Err("imap connection closed before tagged reply".to_string())
    }
}

/// SMTP: plain to a loopback relay, and to any other host over TLS, either
/// from the first byte (port 465) or after STARTTLS. A server that offers no
/// STARTTLS is refused before anything, a password included, is sent.
pub struct PlainSmtpTransport {
    reader: Reader,
    writer: Writer,
    last_noop: u16,
    login: Option<(String, String)>,
}

/// One SMTP reply, all its lines: `250-PIPELINING` ... `250 OK`.
async fn read_reply<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Result<String, String> {
    let mut all = String::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.map_err(|e| format!("smtp read failed: {e}"))?;
        if n == 0 {
            return if all.is_empty() { Err("smtp connection closed".to_string()) } else { Ok(all) };
        }
        let last = line.len() < 4 || line.as_bytes()[3] != b'-';
        all.push_str(&line);
        if last {
            return Ok(all);
        }
    }
}

/// The message with CRLF line ends and lines that start with a dot doubled,
/// so the body can never end the DATA early.
fn smtp_data(raw_msg: &str) -> String {
    raw_msg
        .replace("\r\n", "\n")
        .split('\n')
        .map(|l| if l.starts_with('.') { format!(".{l}") } else { l.to_string() })
        .collect::<Vec<_>>()
        .join("\r\n")
}

impl PlainSmtpTransport {
    /// Plain TCP, for a loopback relay only.
    pub async fn connect(host: &str, port: u16) -> Result<Self, String> {
        if !is_loopback_host(host) {
            return Err(format!("refusing plaintext SMTP to non-loopback host {host}; use connect_auto for TLS"));
        }
        let stream = TcpStream::connect((host, port)).await.map_err(|e| format!("smtp connect failed: {e}"))?;
        Self::start(Box::new(stream)).await
    }

    /// Plain to a loopback relay; otherwise TLS on 465 and STARTTLS on any
    /// other port, with the certificate checked.
    pub async fn connect_auto(host: &str, port: u16) -> Result<Self, String> {
        if is_loopback_host(host) {
            Self::connect(host, port).await
        } else {
            Self::connect_tls(host, port, default_tls_config()).await
        }
    }

    /// TLS from the first byte on 465, STARTTLS on any other port.
    pub async fn connect_tls(host: &str, port: u16, cfg: Arc<rustls::ClientConfig>) -> Result<Self, String> {
        let mut tcp = TcpStream::connect((host, port)).await.map_err(|e| format!("smtp connect failed: {e}"))?;
        if port == 465 {
            return Self::start(tls_wrap(tcp, host, cfg).await?).await;
        }
        {
            let mut r = BufReader::new(&mut tcp);
            read_reply(&mut r).await?;
            r.get_mut().write_all(b"EHLO stick.local\r\n").await.map_err(|e| e.to_string())?;
            let ehlo = read_reply(&mut r).await?;
            if !ehlo.to_ascii_uppercase().contains("STARTTLS") {
                return Err(format!("{host} does not offer STARTTLS; nothing was sent"));
            }
            r.get_mut().write_all(b"STARTTLS\r\n").await.map_err(|e| e.to_string())?;
            let go = read_reply(&mut r).await?;
            if !go.starts_with("220") {
                return Err(format!("{host} refused STARTTLS: {}", go.trim()));
            }
            if !r.buffer().is_empty() {
                return Err(format!("{host} sent data before TLS started"));
            }
        }
        let (reader, writer) = split_stream(tls_wrap(tcp, host, cfg).await?);
        Ok(Self { reader, writer, last_noop: 0, login: None })
    }

    async fn start(stream: Box<dyn MailStream>) -> Result<Self, String> {
        let (mut reader, writer) = split_stream(stream);
        read_reply(&mut reader).await?;
        Ok(Self { reader, writer, last_noop: 0, login: None })
    }

    /// Sign in with AUTH PLAIN after EHLO, when the server offers it.
    pub fn with_login(mut self, user: &str, password: &str) -> Self {
        if !password.is_empty() {
            self.login = Some((user.to_string(), password.to_string()));
        }
        self
    }

    async fn cmd(&mut self, line: &str) -> Result<String, String> {
        self.writer.write_all(format!("{line}\r\n").as_bytes()).await.map_err(|e| e.to_string())?;
        self.writer.flush().await.map_err(|e| e.to_string())?;
        read_reply(&mut self.reader).await
    }
}

#[async_trait]
impl SmtpTransport for PlainSmtpTransport {
    async fn send_mail(&mut self, from: &str, to: &str, raw_msg: &str) -> Result<(), String> {
        self.send_mail_rcpts(from, &[to.to_string()], raw_msg).await
    }

    async fn send_mail_rcpts(&mut self, from: &str, rcpts: &[String], raw_msg: &str) -> Result<(), String> {
        if rcpts.is_empty() {
            return Err("no recipient; nothing was sent".to_string());
        }
        let ehlo = self.cmd("EHLO stick.local").await?;
        if let Some((user, pass)) = self.login.clone() {
            if ehlo.to_ascii_uppercase().contains("AUTH") {
                let token = base64::encode(format!("\0{user}\0{pass}").as_bytes());
                let auth = self.cmd(&format!("AUTH PLAIN {token}")).await?;
                if !auth.starts_with("235") {
                    return Err(format!("smtp sign-in refused: {}", auth.lines().last().unwrap_or("").trim()));
                }
            }
        }
        let mf = self.cmd(&format!("MAIL FROM:<{from}>")).await?;
        if !mf.starts_with('2') {
            return Err(format!("smtp MAIL FROM rejected: {mf}"));
        }
        for to in rcpts {
            let rt = self.cmd(&format!("RCPT TO:<{to}>")).await?;
            if !rt.starts_with('2') {
                // Nothing goes to anyone when one address is refused: the
                // message he approved named them all.
                let _ = self.cmd("RSET").await;
                let _ = self.cmd("QUIT").await;
                return Err(format!("smtp RCPT TO <{to}> rejected, so nothing was sent: {}", rt.trim()));
            }
        }
        let dt = self.cmd("DATA").await?;
        if !dt.starts_with("354") {
            return Err(format!("smtp DATA rejected: {dt}"));
        }
        self.writer
            .write_all(format!("{}\r\n.\r\n", smtp_data(raw_msg)).as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        self.writer.flush().await.map_err(|e| e.to_string())?;
        let done = read_reply(&mut self.reader).await?;
        if !done.starts_with('2') {
            return Err(format!("smtp body rejected: {done}"));
        }
        if let Ok(noop) = self.cmd("NOOP").await {
            self.last_noop = noop.get(..3).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
        }
        let _ = self.cmd("QUIT").await;
        Ok(())
    }

    fn last_noop_code(&self) -> u16 {
        self.last_noop
    }
}

/// The folder that holds the mail he sent: the one his server marks `\Sent`
/// (RFC 6154), else the first with a usual name for it.
pub fn sent_folder_from_list(lines: &[String]) -> Option<String> {
    special_folder_from_list(
        lines,
        "\\sent",
        &["sent", "sent items", "sent messages", "sent mail", "[gmail]/sent mail", "inbox.sent"],
    )
}

/// The folder his server marks `\Archive` (RFC 6154), else the first with a
/// usual name for one.
pub fn archive_folder_from_list(lines: &[String]) -> Option<String> {
    special_folder_from_list(lines, "\\archive", &["archive", "archives", "[gmail]/all mail", "inbox.archive"])
}

/// The folder his server marks `\Trash` (RFC 6154), else the first with a
/// usual name for one.
pub fn trash_folder_from_list(lines: &[String]) -> Option<String> {
    special_folder_from_list(
        lines,
        "\\trash",
        &["trash", "deleted items", "deleted messages", "bin", "[gmail]/trash", "[gmail]/bin", "inbox.trash"],
    )
}

/// Every selectable folder name in a LIST answer.
pub fn folders_from_list(lines: &[String]) -> Vec<String> {
    lines.iter().filter_map(|l| list_entry(l)).filter(|(f, _)| !f.contains("\\noselect")).map(|(_, n)| n).collect()
}

/// `(flags in lower case, name)` of one `* LIST` line.
fn list_entry(ln: &str) -> Option<(String, String)> {
    let rest = ln.strip_prefix("* LIST ")?;
    let close = rest.find(')')?;
    let flags = rest[..close].to_ascii_lowercase();
    // after the flags: the delimiter ("/" or NIL), then the name
    let after = rest[close + 1..].trim_start();
    let after = if let Some(a) = after.strip_prefix("NIL") {
        a
    } else if after.starts_with('"') {
        after[1..].find('"').map(|i| &after[i + 2..]).unwrap_or("")
    } else {
        after
    };
    let name = after.trim().trim_matches('"').to_string();
    if name.is_empty() {
        return None;
    }
    Some((flags, name))
}

fn special_folder_from_list(lines: &[String], flag: &str, usual: &[&str]) -> Option<String> {
    let mut named = None;
    for ln in lines {
        let Some((flags, name)) = list_entry(ln) else { continue };
        if flags.contains("\\noselect") {
            continue;
        }
        if flags.trim_start_matches('(').split_whitespace().any(|f| f == flag) {
            return Some(name);
        }
        let low = name.to_ascii_lowercase();
        if named.is_none() && usual.contains(&low.as_str()) {
            named = Some(name);
        }
    }
    named
}

/// The bodies of the last `limit` mails in his Sent folder, read without
/// marking anything, for learning how he writes.
pub async fn imap_sent_bodies(
    transport: &mut dyn ImapTransport,
    user: &str,
    password: &str,
    limit: usize,
) -> Result<Vec<String>, String> {
    transport
        .run_command("S1", &format!("LOGIN \"{}\" \"{}\"", user.replace('"', ""), password.replace('"', "")))
        .await?;
    let listed = transport.run_command("S2", "LIST \"\" \"*\"").await?;
    let folder = sent_folder_from_list(&listed).ok_or_else(|| "no Sent folder found in the mailbox".to_string())?;
    transport.run_command("S3", &format!("EXAMINE \"{}\"", folder.replace('"', ""))).await?;
    let found = transport.run_command("S4", "SEARCH ALL").await?;
    let ids: Vec<String> = found
        .iter()
        .filter_map(|l| l.strip_prefix("* SEARCH"))
        .flat_map(|r| r.split_whitespace().map(ToString::to_string).collect::<Vec<_>>())
        .filter(|t| t.chars().all(|c| c.is_ascii_digit()))
        .collect();
    let mut out = Vec::new();
    for (i, id) in ids.iter().rev().take(limit).enumerate() {
        let tag = format!("SF{}", i + 1);
        if let Ok(lines) = transport.run_command(&tag, &format!("FETCH {id} (BODY.PEEK[])")).await {
            let raw = lines
                .iter()
                .filter(|l| !l.starts_with('*') && !l.starts_with(&tag))
                .cloned()
                .collect::<Vec<_>>()
                .join("\r\n");
            let body = decode_message(&raw).body;
            if !body.trim().is_empty() {
                out.push(body);
            }
        }
    }
    let _ = transport.run_command("S9", "LOGOUT").await;
    Ok(out)
}

/// The From, To and Cc lines of the last `limit` mails in his Sent folder,
/// as `(header, value)` with the header in lower case. Only those header
/// fields are fetched, never a message's text, and nothing is marked or
/// changed: EXAMINE and BODY.PEEK.
pub async fn imap_sent_recipients(
    transport: &mut dyn ImapTransport,
    user: &str,
    password: &str,
    limit: usize,
) -> Result<Vec<(String, String)>, String> {
    transport
        .run_command("C1", &format!("LOGIN \"{}\" \"{}\"", user.replace('"', ""), password.replace('"', "")))
        .await?;
    let listed = transport.run_command("C2", "LIST \"\" \"*\"").await?;
    let folder = sent_folder_from_list(&listed).ok_or_else(|| "no Sent folder found in the mailbox".to_string())?;
    transport.run_command("C3", &format!("EXAMINE \"{}\"", folder.replace('"', ""))).await?;
    let found = transport.run_command("C4", "SEARCH ALL").await?;
    let ids: Vec<&str> = found
        .iter()
        .filter_map(|l| l.strip_prefix("* SEARCH"))
        .flat_map(str::split_whitespace)
        .filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
        .collect();
    if ids.is_empty() {
        let _ = transport.run_command("C9", "LOGOUT").await;
        return Ok(Vec::new());
    }
    let newest: Vec<&str> = ids[ids.len().saturating_sub(limit.max(1))..].to_vec();
    let lines = transport
        .run_command("C5", &format!("FETCH {} (BODY.PEEK[HEADER.FIELDS (FROM TO CC)])", newest.join(",")))
        .await;
    let _ = transport.run_command("C9", "LOGOUT").await;
    Ok(header_fields(&lines?, &["from", "to", "cc"]))
}

/// The named header fields out of a FETCH answer holding one header block
/// per message, each a literal ended by an empty line. Folded lines are
/// joined.
pub fn header_fields(lines: &[String], wanted: &[&str]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut in_block = false;
    let mut last_wanted = false;
    for l in lines {
        if !in_block {
            in_block = l.starts_with('*') && l.ends_with('}');
            last_wanted = false;
            continue;
        }
        if l.is_empty() {
            in_block = false;
            continue;
        }
        if l.starts_with(' ') || l.starts_with('\t') {
            if last_wanted {
                if let Some(last) = out.last_mut() {
                    last.1.push(' ');
                    last.1.push_str(l.trim());
                }
            }
            continue;
        }
        last_wanted = false;
        if let Some((name, value)) = l.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            if wanted.contains(&name.as_str()) {
                out.push((name, value.trim().to_string()));
                last_wanted = true;
            }
        }
    }
    out
}

pub async fn imap_fetch_recent(
    transport: &mut dyn ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
) -> Result<Vec<DecodedEmail>, String> {
    let safe_user = user.replace('"', "");
    let safe_pass = password.replace('"', "");
    transport.run_command("A1", &format!("LOGIN \"{safe_user}\" \"{safe_pass}\"")).await?;
    let safe_folder = folder.replace('"', "");
    transport.run_command("A2", &format!("EXAMINE \"{safe_folder}\"")).await?;
    let search_lines = transport.run_command("A3", "SEARCH ALL").await?;
    let mut ids = Vec::new();
    for ln in &search_lines {
        if let Some(rest) = ln.strip_prefix("* SEARCH") {
            for tok in rest.split_whitespace() {
                if tok.chars().all(|c| c.is_ascii_digit()) {
                    ids.push(tok.to_string());
                }
            }
        }
    }
    let mut emails = Vec::new();
    for (idx, id) in ids.iter().rev().take(10).enumerate() {
        let tag = format!("F{}", idx + 1);
        let cmd = format!("FETCH {id} (BODY.PEEK[])");
        let lines = transport.run_command(&tag, &cmd).await?;
        let raw = lines
            .iter()
            .filter(|l| !l.starts_with('*') && !l.starts_with(&tag))
            .cloned()
            .collect::<Vec<_>>()
            .join("\r\n");
        if !raw.trim().is_empty() {
            emails.push(decode_message(&raw));
        }
    }
    let _ = transport.run_command("A9", "LOGOUT").await;
    Ok(emails)
}

/// Approval-gated send helper returning `(summary, smtp_noop_code)`: `approved`
/// MUST return `true` before anything touches SMTP.
pub async fn send_gated_code<F>(
    transport: &mut dyn SmtpTransport,
    from: &str,
    to: &str,
    subject: &str,
    body: &str,
    approved: F,
) -> Result<(String, u16), String>
where
    F: FnOnce() -> bool,
{
    if !approved() {
        return Err("Email send cancelled: owner approval is required.".to_string());
    }
    let raw = format!(
        "From: {}\r\nTo: {}\r\nSubject: {}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}",
        from.replace(['\r', '\n'], " "),
        to.replace(['\r', '\n'], " "),
        subject.replace(['\r', '\n'], " "),
        body
    );
    transport.send_mail(from, to, &raw).await?;
    Ok((format!("Email sent from {from} to {to} — \"{subject}\"."), transport.last_noop_code()))
}

/// The bare addresses in a header-style list such as
/// `"Rao, Asha" <asha@example.com>, ravi@example.org`. Anything that is not
/// one address is refused, so no one is silently left off.
pub fn bare_addresses(list: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let (mut cur, mut quoted, mut angle) = (String::new(), false, false);
    for c in list.chars() {
        match c {
            '"' if !angle => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' | ';' if !quoted && !angle => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    let mut out: Vec<String> = Vec::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let addr = match (part.rfind('<'), part.rfind('>')) {
            (Some(a), Some(b)) if a < b => part[a + 1..b].trim(),
            (None, None) => part,
            _ => return Err(format!("\"{part}\" is not an email address, so nothing was sent")),
        };
        let ok = addr.matches('@').count() == 1
            && !addr.starts_with('@')
            && !addr.ends_with('@')
            && addr.split('@').nth(1).is_some_and(|d| d.contains('.') && !d.starts_with('.') && !d.ends_with('.'))
            && !addr.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | ',' | ';'));
        if !ok {
            return Err(format!("\"{part}\" is not an email address, so nothing was sent"));
        }
        if !out.iter().any(|o| o.eq_ignore_ascii_case(addr)) {
            out.push(addr.to_string());
        }
    }
    Ok(out)
}

/// A mail from his own mailbox: copies, blind copies and files.
pub struct OutMail<'a> {
    pub to: &'a str,
    pub cc: &'a str,
    pub bcc: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    /// `(file name, MIME type, bytes)`
    pub attachments: &'a [(String, String, Vec<u8>)],
    /// For a reply: the Message-ID it answers, and the References chain, so
    /// it stays in the same thread. Empty for a new mail.
    pub in_reply_to: &'a str,
    pub references: &'a str,
}

/// Approval-gated send of a full mail over SMTP, returning `(summary,
/// smtp_noop_code)`. Every address in To, Cc and Bcc gets its own RCPT TO;
/// the Bcc addresses are never written into the message itself, so the other
/// readers can't see them. `approved` MUST return `true` before anything
/// touches SMTP.
pub async fn send_gated_mail<F>(
    transport: &mut dyn SmtpTransport,
    from: &str,
    mail: &OutMail<'_>,
    approved: F,
) -> Result<(String, u16), String>
where
    F: FnOnce() -> bool,
{
    if !approved() {
        return Err("Email send cancelled: owner approval is required.".to_string());
    }
    let to = bare_addresses(mail.to)?;
    if to.is_empty() {
        return Err("no recipient in To; nothing was sent".to_string());
    }
    let cc = bare_addresses(mail.cc)?;
    let bcc = bare_addresses(mail.bcc)?;
    let mut rcpts: Vec<String> = Vec::new();
    for a in to.iter().chain(cc.iter()).chain(bcc.iter()) {
        if !rcpts.iter().any(|r| r.eq_ignore_ascii_case(a)) {
            rcpts.push(a.clone());
        }
    }
    let headers_and_body = crate::google::gmail::build_rfc822(
        mail.to,
        mail.cc,
        "",
        mail.subject,
        mail.body,
        Some(mail.in_reply_to).filter(|s| !s.trim().is_empty()),
        Some(mail.references).filter(|s| !s.trim().is_empty()),
        mail.attachments,
    );
    let raw = format!("From: {}\r\n{headers_and_body}", from.replace(['\r', '\n'], " "));
    transport.send_mail_rcpts(from, &rcpts, &raw).await?;
    let mut said = format!("Email sent from {from} to {}", to.join(", "));
    if !cc.is_empty() {
        said.push_str(&format!(", copying {}", cc.join(", ")));
    }
    if !bcc.is_empty() {
        said.push_str(&format!(", blind-copying {}", bcc.join(", ")));
    }
    said.push_str(&format!(" — \"{}\"", mail.subject));
    if !mail.in_reply_to.trim().is_empty() {
        said.push_str(", as a reply in the same thread");
    }
    if !mail.attachments.is_empty() {
        let names: Vec<&str> = mail.attachments.iter().map(|(n, _, _)| n.as_str()).collect();
        said.push_str(&format!(", with {}", names.join(", ")));
    }
    said.push('.');
    Ok((said, transport.last_noop_code()))
}

/// Approval-gated send helper: `approved` MUST return `true` before anything touches SMTP.
pub async fn send_gated<F>(
    transport: &mut dyn SmtpTransport,
    from: &str,
    to: &str,
    subject: &str,
    body: &str,
    approved: F,
) -> Result<String, String>
where
    F: FnOnce() -> bool,
{
    send_gated_code(transport, from, to, subject, body, approved).await.map(|(msg, _)| msg)
}

// ---------------- tidying his mailbox ----------------

/// At most this many messages on one tidy card.
pub const TIDY_MAX: usize = 500;
/// Moves and deletes go to the server this many at a time.
pub const TIDY_BATCH: usize = 50;

/// What a tidy does to the messages on the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TidyAction {
    Read,
    Unread,
    Flag,
    Move,
    Archive,
    Delete,
}

impl TidyAction {
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word.trim().to_ascii_lowercase().replace([' ', '-'], "_").as_str() {
            "read" | "mark_read" | "seen" => Self::Read,
            "unread" | "mark_unread" | "unseen" => Self::Unread,
            "flag" | "star" | "flagged" => Self::Flag,
            "move" => Self::Move,
            "archive" => Self::Archive,
            "delete" | "trash" => Self::Delete,
            _ => return None,
        })
    }

    /// Whether the messages leave the folder.
    pub fn moves(self) -> bool {
        matches!(self, Self::Move | Self::Archive | Self::Delete)
    }
}

/// How the messages to tidy were named.
#[derive(Debug, Clone)]
pub enum TidyPick {
    /// IMAP SEARCH words, as mailbox_search takes them.
    Query(String),
    /// The numbers mailbox_search printed (message numbers in the folder).
    Numbers(Vec<u32>),
}

/// The headers of one message that a tidy card and an unsubscribe need.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TidyHeaders {
    pub uid: String,
    pub from: String,
    pub subject: String,
    pub list_unsubscribe: String,
    pub list_unsubscribe_post: String,
}

/// What a tidy search found, before anything changes.
#[derive(Debug, Clone, Default)]
pub struct TidyFound {
    pub uidvalidity: String,
    /// The UIDs to act on, oldest first, at most `TIDY_MAX` (the newest).
    pub uids: Vec<String>,
    /// How many matched in all.
    pub total: usize,
    /// Headers of the newest few, newest first.
    pub newest: Vec<TidyHeaders>,
    pub folders: Vec<String>,
    pub archive: Option<String>,
    pub trash: Option<String>,
}

/// What a tidy changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TidyDone {
    /// Messages changed.
    pub changed: usize,
    /// Carded messages no longer in the folder.
    pub gone: usize,
    /// Copied away and marked \Deleted, but left in the folder, because the
    /// server offers neither MOVE nor UIDPLUS.
    pub left_marked: usize,
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace(['"', '\r', '\n'], ""))
}

fn login_line(user: &str, password: &str) -> String {
    format!("LOGIN \"{}\" \"{}\"", user.replace('"', ""), password.replace('"', ""))
}

/// The `[UIDVALIDITY n]` of an EXAMINE or SELECT answer.
pub fn uidvalidity_of(lines: &[String]) -> Option<String> {
    lines.iter().find_map(|l| {
        let up = l.to_ascii_uppercase();
        let at = up.find("[UIDVALIDITY ")?;
        let rest = &l[at + 13..];
        let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
        (!n.is_empty()).then_some(n)
    })
}

fn search_numbers(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("* SEARCH"))
        .flat_map(str::split_whitespace)
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
        .map(ToString::to_string)
        .collect();
    out.sort_by_key(|u| u.parse::<u64>().unwrap_or(0));
    out.dedup();
    out
}

fn capabilities(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| l.strip_prefix("* CAPABILITY"))
        .flat_map(str::split_whitespace)
        .map(str::to_ascii_uppercase)
        .collect()
}

fn uid_in(line: &str) -> Option<String> {
    let up = line.to_ascii_uppercase();
    let mut from = 0;
    while let Some(i) = up[from..].find("UID ") {
        let at = from + i;
        let before_ok = at == 0 || !up.as_bytes()[at - 1].is_ascii_alphanumeric();
        let n: String = line[at + 4..].chars().take_while(char::is_ascii_digit).collect();
        if before_ok && !n.is_empty() {
            return Some(n);
        }
        from = at + 4;
    }
    None
}

/// Header blocks of a `UID FETCH ... BODY.PEEK[HEADER.FIELDS (...)]` answer,
/// one per message, with the UID each came under. Folded lines are joined.
pub fn fetched_header_blocks(lines: &[String]) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut in_block = false;
    let mut waiting_uid = false;
    for l in lines {
        if !in_block {
            if l.starts_with('*') && l.ends_with('}') && l.to_ascii_uppercase().contains(" FETCH ") {
                let uid = uid_in(l);
                waiting_uid = uid.is_none();
                out.push((uid.unwrap_or_default(), Vec::new()));
                in_block = true;
            } else if waiting_uid {
                // the UID can come after the literal: ` UID 42)`
                if let (Some(uid), Some(last)) = (uid_in(l), out.last_mut()) {
                    last.0 = uid;
                }
                waiting_uid = false;
            }
            continue;
        }
        if l.is_empty() {
            in_block = false;
            continue;
        }
        let Some(last) = out.last_mut() else { continue };
        if l.starts_with(' ') || l.starts_with('\t') {
            if let Some(h) = last.1.last_mut() {
                h.1.push(' ');
                h.1.push_str(l.trim());
            }
            continue;
        }
        if let Some((name, value)) = l.split_once(':') {
            last.1.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    out.retain(|(uid, _)| !uid.is_empty());
    out
}

fn headers_of(uid: &str, fields: &[(String, String)]) -> TidyHeaders {
    let get = |n: &str| fields.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default();
    TidyHeaders {
        uid: uid.to_string(),
        from: decode_rfc2047(&get("from")),
        subject: decode_rfc2047(&get("subject")),
        list_unsubscribe: get("list-unsubscribe"),
        list_unsubscribe_post: get("list-unsubscribe-post"),
    }
}

async fn tidy_fetch_headers(t: &mut dyn ImapTransport, tag: &str, uids: &[String]) -> Result<Vec<TidyHeaders>, String> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let lines = t
        .run_tidy_command(
            tag,
            &format!(
                "UID FETCH {} (UID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST)])",
                uids.join(",")
            ),
        )
        .await?;
    let blocks = fetched_header_blocks(&lines);
    // newest (highest UID) first
    let mut out: Vec<TidyHeaders> =
        uids.iter().filter_map(|u| blocks.iter().find(|(b, _)| b == u).map(|(_, f)| headers_of(u, f))).collect();
    out.reverse();
    Ok(out)
}

/// Finds what a tidy would touch, without changing anything: the folder is
/// opened with EXAMINE, the messages are found by UID SEARCH and only the
/// headers of the newest `sample` are read, with BODY.PEEK.
pub async fn imap_tidy_find(
    t: &mut dyn ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
    pick: &TidyPick,
    sample: usize,
) -> Result<TidyFound, String> {
    t.run_tidy_command("T1", &login_line(user, password)).await?;
    let listed = t.run_tidy_command("T2", "LIST \"\" \"*\"").await?;
    let opened = t.run_tidy_command("T3", &format!("EXAMINE {}", quoted(folder))).await?;
    let search = match pick {
        TidyPick::Query(q) => {
            let q = q.replace(['\r', '\n'], " ");
            let q = if q.trim().is_empty() { "ALL".to_string() } else { q.trim().to_string() };
            format!("UID SEARCH {q}")
        }
        TidyPick::Numbers(n) if n.is_empty() => return Err("no message numbers were given".to_string()),
        // A bare number set in SEARCH is message numbers; UID SEARCH answers
        // with the UIDs of those messages, which stay put while he decides.
        TidyPick::Numbers(n) => {
            format!("UID SEARCH {}", n.iter().map(ToString::to_string).collect::<Vec<_>>().join(","))
        }
    };
    let found = search_numbers(&t.run_tidy_command("T4", &search).await?);
    let total = found.len();
    let uids: Vec<String> = found[total.saturating_sub(TIDY_MAX)..].to_vec();
    let newest: Vec<String> = uids[uids.len().saturating_sub(sample)..].to_vec();
    let newest = tidy_fetch_headers(t, "T5", &newest).await;
    let _ = t.run_tidy_command("T9", "LOGOUT").await;
    Ok(TidyFound {
        uidvalidity: uidvalidity_of(&opened).unwrap_or_default(),
        uids,
        total,
        newest: newest?,
        folders: folders_from_list(&listed),
        archive: archive_folder_from_list(&listed),
        trash: trash_folder_from_list(&listed),
    })
}

/// The headers of messages he already saw on a card, read again without
/// changing anything, after checking the folder's UIDs still mean the same
/// messages.
pub async fn imap_tidy_headers(
    t: &mut dyn ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
    uidvalidity: &str,
    uids: &[String],
) -> Result<Vec<TidyHeaders>, String> {
    t.run_tidy_command("H1", &login_line(user, password)).await?;
    let opened = t.run_tidy_command("H2", &format!("EXAMINE {}", quoted(folder))).await?;
    if uidvalidity_of(&opened).unwrap_or_default() != uidvalidity {
        let _ = t.run_tidy_command("H9", "LOGOUT").await;
        return Err(format!("{folder} was renumbered on the server since the card"));
    }
    let out = tidy_fetch_headers(t, "H3", uids).await;
    let _ = t.run_tidy_command("H9", "LOGOUT").await;
    out
}

/// Does `action` to exactly the carded `uids` and nothing else. The folder
/// is opened with SELECT only here; its UIDVALIDITY must still be the one
/// on the card. Moves go `TIDY_BATCH` at a time by UID MOVE, or by UID COPY
/// and \Deleted on the originals where MOVE is not offered, erased by UID
/// EXPUNGE of those UIDs only when UIDPLUS is offered. Never a bare
/// EXPUNGE, never CLOSE.
#[allow(clippy::too_many_arguments)]
pub async fn imap_tidy_apply(
    t: &mut dyn ImapTransport,
    user: &str,
    password: &str,
    folder: &str,
    uidvalidity: &str,
    uids: &[String],
    action: TidyAction,
    target: Option<&str>,
) -> Result<TidyDone, String> {
    if uids.is_empty() || !explicit_uid_set(&uids.join(",")) {
        return Err("the card named no messages".to_string());
    }
    let target = match (action.moves(), target.map(str::trim)) {
        (true, Some(f)) if !f.is_empty() => Some(f),
        (true, _) => return Err("there is no folder to move them to".to_string()),
        (false, _) => None,
    };
    t.run_tidy_command("U1", &login_line(user, password)).await?;
    let caps = capabilities(&t.run_tidy_command("U2", "CAPABILITY").await?);
    let opened = t.run_tidy_command("U3", &format!("SELECT {}", quoted(folder))).await?;
    if uidvalidity.is_empty() || uidvalidity_of(&opened).unwrap_or_default() != uidvalidity {
        let _ = t.run_tidy_command("U9", "LOGOUT").await;
        return Err(format!("{folder} was renumbered on the server since the card, so nothing was changed"));
    }
    let present = search_numbers(&t.run_tidy_command("U4", &format!("UID SEARCH UID {}", uids.join(","))).await?);
    let present: Vec<String> = uids.iter().filter(|u| present.contains(u)).cloned().collect();
    let mut done = TidyDone { gone: uids.len() - present.len(), ..TidyDone::default() };
    let has_move = caps.iter().any(|c| c == "MOVE");
    let has_uidplus = caps.iter().any(|c| c == "UIDPLUS");
    let mut n = 0usize;
    let mut result = Ok(());
    for batch in present.chunks(TIDY_BATCH) {
        let set = batch.join(",");
        let mut tag = || {
            n += 1;
            format!("U{}", 10 + n)
        };
        let step: Result<(), String> = async {
            match (action, target) {
                (TidyAction::Read, _) => {
                    t.run_tidy_command(&tag(), &format!("UID STORE {set} +FLAGS.SILENT (\\Seen)")).await?;
                }
                (TidyAction::Unread, _) => {
                    t.run_tidy_command(&tag(), &format!("UID STORE {set} -FLAGS.SILENT (\\Seen)")).await?;
                }
                (TidyAction::Flag, _) => {
                    t.run_tidy_command(&tag(), &format!("UID STORE {set} +FLAGS.SILENT (\\Flagged)")).await?;
                }
                (_, Some(to)) if has_move => {
                    t.run_tidy_command(&tag(), &format!("UID MOVE {set} {}", quoted(to))).await?;
                }
                (_, Some(to)) => {
                    t.run_tidy_command(&tag(), &format!("UID COPY {set} {}", quoted(to))).await?;
                    t.run_tidy_command(&tag(), &format!("UID STORE {set} +FLAGS.SILENT (\\Deleted)")).await?;
                    if has_uidplus {
                        t.run_tidy_command(&tag(), &format!("UID EXPUNGE {set}")).await?;
                    } else {
                        done.left_marked += batch.len();
                    }
                }
                (_, None) => return Err("there is no folder to move them to".to_string()),
            }
            Ok(())
        }
        .await;
        if let Err(e) = step {
            result = Err(e);
            break;
        }
        done.changed += batch.len();
    }
    let _ = t.run_tidy_command("U9", "LOGOUT").await;
    match result {
        Ok(()) => Ok(done),
        Err(e) if done.changed > 0 => {
            Err(format!("{e} (after {} of {} messages were already done)", done.changed, present.len()))
        }
        Err(e) => Err(e),
    }
}

/// What a List-Unsubscribe header offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unsubscribe {
    /// An https address to POST to, only when List-Unsubscribe-Post asks for
    /// one-click (RFC 8058).
    pub one_click: Option<String>,
    /// An https page to visit by hand; never opened.
    pub web_only: Option<String>,
    pub mailto: Option<String>,
}

/// Reads List-Unsubscribe (RFC 2369) and List-Unsubscribe-Post (RFC 8058).
/// Only the `<...>` entries of the header count; an address with spaces or
/// control characters in it is ignored. `allow_http` is for tests only.
pub fn parse_list_unsubscribe(value: &str, post: &str, allow_http: bool) -> Unsubscribe {
    let one_click_asked = post.to_ascii_lowercase().replace(' ', "").contains("list-unsubscribe=one-click");
    let mut out = Unsubscribe::default();
    let mut rest = value;
    while let Some(open) = rest.find('<') {
        let Some(close) = rest[open..].find('>') else { break };
        let entry = rest[open + 1..open + close].trim();
        rest = &rest[open + close + 1..];
        if entry.is_empty() || entry.chars().any(|c| c.is_whitespace() || c.is_control()) {
            continue;
        }
        let low = entry.to_ascii_lowercase();
        let web = low.starts_with("https://") || (allow_http && low.starts_with("http://"));
        if web {
            if one_click_asked && out.one_click.is_none() {
                out.one_click = Some(entry.to_string());
            } else if out.web_only.is_none() {
                out.web_only = Some(entry.to_string());
            }
        } else if low.starts_with("mailto:") && out.mailto.is_none() {
            out.mailto = Some(entry.to_string());
        }
    }
    out
}

/// `(address, subject, body)` of a `mailto:` unsubscribe entry. The subject
/// and body default to "unsubscribe"; a body is kept short.
pub fn parse_mailto(entry: &str) -> Option<(String, String, String)> {
    let rest = entry.get(7..).filter(|_| entry.to_ascii_lowercase().starts_with("mailto:"))?;
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let addr = String::from_utf8_lossy(&percent_decode(addr)).trim().to_string();
    let addrs = bare_addresses(&addr).ok()?;
    let [one] = addrs.as_slice() else { return None };
    let mut subject = String::new();
    let mut body = String::new();
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = String::from_utf8_lossy(&percent_decode(v)).replace(['\r', '\n'], " ");
        match k.to_ascii_lowercase().as_str() {
            "subject" => subject = v.trim().chars().take(120).collect(),
            "body" => body = v.trim().chars().take(300).collect(),
            _ => {}
        }
    }
    if subject.is_empty() {
        subject = "unsubscribe".to_string();
    }
    if body.is_empty() {
        body = "unsubscribe".to_string();
    }
    Some((one.clone(), subject, body))
}
