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
    for _ in 0..100 {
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
        .call("Runtime.evaluate", json!({"expression": "document.getElementById('t').textContent", "returnByValue": true}))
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
