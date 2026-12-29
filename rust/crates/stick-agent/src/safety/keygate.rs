//! Lets a command use an API key without ever holding it. A command that
//! needs the network gets `STICK_KEYS`, the address of a small gateway on
//! this box. It sends its request there, naming the real site in the path and
//! writing `{{secret:NAME}}` where the key goes:
//!
//!   curl "$STICK_KEYS/https/api.example.com/v1/items" \
//!        -H "Authorization: Bearer {{secret:EXAMPLE_KEY}}"
//!
//! The gateway puts the key in only if that secret is bound to that site,
//! sends the request through the same guarded web client as every fetch
//! (public addresses only, every hop checked), and hands back the answer
//! with any key value blanked out. The command's environment, its output and
//! its files never see the key. The address carries a random part, so other
//! programs on the box cannot use it by guessing the port.
//!
//! The idea is NanoClaw's credential gateway; this is Stick's own code.

use std::sync::OnceLock;
use std::time::Duration;
use stick_safety::{crypto, secrets};
use stick_web::egress::{Egress, GetOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const ENV_NAME: &str = "STICK_KEYS";
const MAX_BODY: usize = 4 * 1024 * 1024;
const DROP_HEADERS: &[&str] =
    &["host", "connection", "content-length", "transfer-encoding", "keep-alive", "proxy-connection", "accept-encoding"];

static GATE: OnceLock<String> = OnceLock::new();

/// The gateway's address, starting it the first time. `None` when it could
/// not start; commands then simply run without it.
pub async fn address(egress: impl FnOnce() -> Egress) -> Option<String> {
    if let Some(a) = GATE.get() {
        return Some(a.clone());
    }
    let addr = start(egress()).await?;
    Some(GATE.get_or_init(|| addr).clone())
}

/// Starts a gateway and returns its address (for tests, which want their
/// own client).
pub async fn start(egress: Egress) -> Option<String> {
    start_with(egress, Vec::new()).await
}

/// `allowed` lets a test name a loopback site; the real gateway names none,
/// so it reaches public addresses only.
async fn start_with(egress: Egress, allowed: Vec<String>) -> Option<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await.ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = crypto::random_urlsafe(18).ok()?;
    let base = format!("http://127.0.0.1:{port}/{token}");
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let egress = egress.clone();
            let token = token.clone();
            let allowed = allowed.clone();
            tokio::spawn(async move {
                let _ = serve_one(sock, &egress, &token, &allowed).await;
            });
        }
    });
    Some(base)
}

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let hdr_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(30), sock.read(&mut tmp)).await.ok()?.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buf[..hdr_end - 4]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let mut headers = Vec::new();
    let mut len = 0usize;
    for ln in lines {
        if let Some((k, v)) = ln.split_once(':') {
            let (k, v) = (k.trim().to_string(), v.trim().to_string());
            if k.eq_ignore_ascii_case("content-length") {
                len = v.parse().ok()?;
            }
            headers.push((k, v));
        }
    }
    if len > MAX_BODY {
        return None;
    }
    while buf.len() < hdr_end + len {
        let n = tokio::time::timeout(Duration::from_secs(30), sock.read(&mut tmp)).await.ok()?.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Some(Request { method, target, headers, body: buf[hdr_end..hdr_end + len].to_vec() })
}

async fn reply(sock: &mut tokio::net::TcpStream, status: u16, ctype: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        if status < 400 { "OK" } else { "Refused" },
        body.len()
    );
    let _ = sock.write_all(head.as_bytes()).await;
    let _ = sock.write_all(body).await;
}

/// "/<token>/https/host/path?q" -> "https://host/path?q"
fn real_url(path: &str, token: &str) -> Option<String> {
    let rest = path.strip_prefix('/')?.strip_prefix(token)?.strip_prefix('/')?;
    let (scheme, rest) = rest.split_once('/')?;
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let host = rest.split(['/', '?']).next().unwrap_or("");
    if host.is_empty() || host.contains('@') {
        return None;
    }
    Some(format!("{scheme}://{rest}"))
}

async fn serve_one(mut sock: tokio::net::TcpStream, egress: &Egress, token: &str, allowed: &[String]) -> Option<()> {
    let req = read_request(&mut sock).await?;
    let Some(url) = real_url(&req.target, token) else {
        reply(&mut sock, 404, "text/plain", b"not found").await;
        return Some(());
    };
    if req.method != "GET" && req.method != "POST" {
        reply(&mut sock, 405, "text/plain", b"the key gateway forwards GET and POST only").await;
        return Some(());
    }
    if secrets::has_placeholder(&url) {
        reply(&mut sock, 400, "text/plain", b"a key goes in a header or the body, never the address").await;
        return Some(());
    }
    let mut headers = Vec::new();
    for (k, v) in &req.headers {
        let lk = k.to_ascii_lowercase();
        if DROP_HEADERS.contains(&lk.as_str()) {
            continue;
        }
        match secrets::resolve(v, &url) {
            Ok(v) => {
                headers.push((k.clone(), v));
            }
            Err(e) => {
                reply(&mut sock, 403, "text/plain", format!("{}; nothing was sent", e.0).as_bytes()).await;
                return Some(());
            }
        }
    }
    let body = if req.body.is_empty() {
        None
    } else {
        let text = String::from_utf8_lossy(&req.body).into_owned();
        match secrets::resolve(&text, &url) {
            Ok(t) if t != text => Some(t.into_bytes()),
            Ok(_) => Some(req.body.clone()),
            Err(e) => {
                reply(&mut sock, 403, "text/plain", format!("{}; nothing was sent", e.0).as_bytes()).await;
                return Some(());
            }
        }
    };
    let opts = GetOptions {
        allowed: allowed.to_vec(),
        timeout: Duration::from_secs(60),
        headers,
        max_hops: 3,
        max_bytes: Some(MAX_BODY),
    };
    let res = match (req.method.as_str(), body) {
        ("POST", b) => egress.guarded_post_json(&url, b.unwrap_or_default(), &opts).await,
        (_, _) => egress.guarded_get(&url, &opts).await,
    };
    match res {
        Ok(resp) => {
            let ctype = resp.content_type();
            let ctype = if ctype.is_empty() { "application/octet-stream".to_string() } else { ctype };
            // a site that echoes the key back does not hand it to the command
            let out = match String::from_utf8(resp.body.clone()) {
                Ok(t) => secrets::scrub(&t).into_bytes(),
                Err(_) => resp.body.clone(),
            };
            reply(&mut sock, resp.status, &ctype, &out).await;
        }
        Err(e) => reply(&mut sock, 502, "text/plain", secrets::scrub(&e.text).as_bytes()).await,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;
    use std::sync::{Arc, Mutex};
    use stick_web::egress::StaticResolver;
    use stick_web::netpolicy::Policy;

    fn egress() -> Egress {
        let r = StaticResolver::new([("127.0.0.1", vec!["127.0.0.1".parse::<IpAddr>().unwrap()])]);
        Egress::new(Policy::default(), Arc::new(r))
    }

    /// A stand-in API that keeps the Authorization header and body it got
    /// and echoes the header back.
    async fn api() -> (u16, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = l.accept().await {
                let seen = Arc::clone(&s2);
                tokio::spawn(async move {
                    let Some(req) = read_request(&mut sock).await else { return };
                    let auth = req
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    seen.lock().unwrap().push(format!(
                        "{} {} auth={auth} body={}",
                        req.method,
                        req.target,
                        String::from_utf8_lossy(&req.body)
                    ));
                    reply(
                        &mut sock,
                        200,
                        "application/json",
                        format!("{{\"you_sent\":\"{auth}\",\"items\":3}}").as_bytes(),
                    )
                    .await;
                });
            }
        });
        (port, seen)
    }

    async fn call(url: &str, method: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
        let rest = url.strip_prefix("http://").unwrap();
        let (hostport, path) = rest.split_once('/').unwrap();
        let mut sock = tokio::net::TcpStream::connect(hostport).await.unwrap();
        let mut req = format!("{method} /{path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Length: {}\r\n", body.len());
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        sock.write_all(req.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        sock.read_to_end(&mut out).await.unwrap();
        let text = String::from_utf8_lossy(&out).into_owned();
        let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
        (status, body)
    }

    #[tokio::test]
    async fn a_command_uses_a_key_through_the_gateway_without_ever_seeing_it() {
        let _g = crate::secret_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("stick-keygate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        secrets::configure(dir.to_str().unwrap()).unwrap();
        let key = "sk-gateway-test-value-778899";
        secrets::save("TRACKER_KEY", key, &["127.0.0.1".to_string()], None).unwrap();
        secrets::save("OTHER_KEY", "sk-other-site-value-112233", &["api.other.example".to_string()], None).unwrap();
        let (port, seen) = api().await;
        let gate = start_with(egress(), vec!["127.0.0.1".to_string()]).await.unwrap();
        let site = format!("{gate}/http/127.0.0.1:{port}");

        // the key is put in on the way out, and blanked out of the answer
        let (status, body) =
            call(&format!("{site}/v1/items?open=1"), "GET", &[("Authorization", "Bearer {{secret:TRACKER_KEY}}")], "")
                .await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("\"items\":3"), "{body}");
        assert!(!body.contains(key), "{body}");
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("GET /v1/items?open=1") && l.contains(&format!("auth=Bearer {key}"))));

        // in a body too
        let (status, _) = call(
            &format!("{site}/v1/items"),
            "POST",
            &[("Content-Type", "application/json")],
            "{\"token\":\"{{secret:TRACKER_KEY}}\"}",
        )
        .await;
        assert_eq!(status, 200);
        assert!(seen.lock().unwrap().iter().any(|l| l.starts_with("POST /v1/items") && l.contains(key)));

        // a key saved for another site is refused and nothing goes out
        let before = seen.lock().unwrap().len();
        let (status, body) =
            call(&format!("{site}/v1/items"), "GET", &[("Authorization", "Bearer {{secret:OTHER_KEY}}")], "").await;
        assert_eq!(status, 403, "{body}");
        assert!(body.contains("not allowed on this site"), "{body}");
        assert_eq!(seen.lock().unwrap().len(), before);

        // without the random part of the address, nothing
        let bare = gate.rsplit_once('/').unwrap().0.to_string();
        let (status, _) = call(&format!("{bare}/wrong/http/127.0.0.1:{port}/v1/items"), "GET", &[], "").await;
        assert_eq!(status, 404);

        // the real gateway reaches public sites only, so this box's own services stay out of reach
        let public = start(egress()).await.unwrap();
        let (status, _) = call(&format!("{public}/http/127.0.0.1:{port}/v1/items"), "GET", &[], "").await;
        assert_eq!(status, 502);
        assert_eq!(seen.lock().unwrap().len(), before);

        secrets::reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_command_with_the_network_is_told_where_the_gateway_is_and_one_without_is_not() {
        let dir = std::env::temp_dir().join(format!("stick-keygate-sh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::tools::ShellConfig {
            sandbox: false,
            network_unsandboxed: Some(true),
            unconfined_refuse: false,
            ..Default::default()
        };
        let with =
            crate::tools::run_shell_raw("printf 'gate=%s' \"$STICK_KEYS\"", &dir, &dir, &cfg, "t", true, 10).await;
        assert!(with.text.contains("gate=http://127.0.0.1:"), "{}", with.text);
        let without =
            crate::tools::run_shell_raw("printf 'gate=%s' \"$STICK_KEYS\"", &dir, &dir, &cfg, "t", false, 10).await;
        assert!(without.text.contains("gate=") && !without.text.contains("gate=http"), "{}", without.text);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
