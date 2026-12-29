//! Drives a real Chromium through Stick's own CDP client, where one is
//! installed (GitHub's runners have Google Chrome; the dev sandbox has none,
//! so there it says so and passes). The browser tools sit on this client,
//! hand-written over a raw WebSocket, so this is the check that it can talk
//! to a real browser at all: open a page, type into a field, read it back.

use serde_json::json;
use std::time::Duration;
use stick_integrations::browser::{cdp_new_page, cdp_version, find_chromium, launch_chromium_proc, CdpClient};

#[tokio::test]
async fn a_real_browser_opens_a_page_takes_typing_and_reads_it_back() {
    let Some(exe) = find_chromium() else {
        eprintln!("no Chromium or Chrome on PATH: real browser not tested here");
        return;
    };
    let port = 9300 + (std::process::id() % 500) as u16;
    let profile = std::env::temp_dir().join(format!("stick-real-browser-{}", std::process::id()));
    let mut chrome = launch_chromium_proc(&exe, port, Some(&profile)).expect("launch");
    let endpoint = format!("http://127.0.0.1:{port}");
    let mut up = false;
    // A busy CI runner has taken over 20 seconds to bring Chromium up while
    // the other browser test starts beside it; a minute is the limit.
    for _ in 0..300 {
        if cdp_version(&endpoint).await.is_ok() {
            up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(up, "the browser never answered on its debugging port");
    let page = cdp_new_page(&endpoint).await.expect("new page");
    let ws = page["webSocketDebuggerUrl"].as_str().expect("page websocket").to_string();
    let cdp = CdpClient::connect(&ws).await.expect("connect");
    cdp.call("Page.enable", json!({})).await.expect("enable");
    let html = "<html><body><h1 id=t>Stick test page</h1><input id=pw type=password></body></html>";
    let loaded = cdp.expect_event("Page.loadEventFired").await;
    cdp.call("Page.navigate", json!({"url": format!("data:text/html,{}", html.replace('#', "%23"))}))
        .await
        .expect("navigate");
    let _ = tokio::time::timeout(Duration::from_secs(15), loaded).await;
    let title = cdp
        .call(
            "Runtime.evaluate",
            json!({"expression": "document.getElementById('t').textContent", "returnByValue": true}),
        )
        .await
        .expect("evaluate");
    assert_eq!(title["result"]["value"], json!("Stick test page"), "{title}");
    cdp.call("Runtime.evaluate", json!({"expression": "document.getElementById('pw').focus()"})).await.expect("focus");
    cdp.call("Input.insertText", json!({"text": "FAKE-pw-123"})).await.expect("type");
    let typed = cdp
        .call("Runtime.evaluate", json!({"expression": "document.getElementById('pw').value", "returnByValue": true}))
        .await
        .expect("read back");
    assert_eq!(typed["result"]["value"], json!("FAKE-pw-123"), "{typed}");
    cdp.close().await;
    chrome.stop().await;
    let _ = std::fs::remove_dir_all(&profile);
}

/// His hand-over page drives a real browser: a tap focuses the field, his
/// typing lands in it, and the page comes back as a JPEG.
#[tokio::test]
async fn a_hand_over_tap_and_typing_reach_a_real_page() {
    let Some(exe) = find_chromium() else {
        eprintln!("no Chromium or Chrome on PATH: real browser not tested here");
        return;
    };
    let port = 9900 + (std::process::id() % 90) as u16;
    let profile = std::env::temp_dir().join(format!("stick-handover-browser-{}", std::process::id()));
    let mut chrome = launch_chromium_proc(&exe, port, Some(&profile)).expect("launch");
    let endpoint = format!("http://127.0.0.1:{port}");
    for _ in 0..300 {
        if cdp_version(&endpoint).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let page = cdp_new_page(&endpoint).await.expect("new page");
    let ws = page["webSocketDebuggerUrl"].as_str().expect("page websocket").to_string();
    // One field that fills the whole page, so a tap in the middle lands on it.
    // The page is loaded before Stick's driver attaches, as a page he is
    // handed over to already is.
    let html =
        "<html><body style='margin:0'><input id=code style='width:100vw;height:100vh;font-size:40px'></body></html>";
    let cdp = CdpClient::connect(&ws).await.expect("connect");
    cdp.call("Page.navigate", json!({"url": format!("data:text/html,{html}")})).await.expect("navigate");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let policy = stick_web::netpolicy::Policy::new(Vec::<String>::new().iter(), Vec::<String>::new().iter());
    let egress = stick_web::egress::Egress::new(policy, std::sync::Arc::new(stick_web::egress::SystemResolver));
    let browser = stick_integrations::browser::Browser::attach(&ws, egress, Vec::new()).await.expect("attach");
    browser.tap_at(0.5, 0.5).await.expect("tap");
    browser.insert_text("482913").await.expect("type");
    let typed = browser.eval_js("document.getElementById('code').value").await.expect("read back");
    assert_eq!(typed, json!("482913"), "a tap then typing fills the field");
    let frame = browser.frame_jpeg().await.expect("frame");
    assert!(frame.starts_with(&[0xff, 0xd8]), "the page comes back as a JPEG");
    browser.wheel(true).await.expect("scroll");
    cdp.close().await;
    chrome.stop().await;
    let _ = std::fs::remove_dir_all(&profile);
}
