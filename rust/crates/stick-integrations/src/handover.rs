//! Handing him Stick's browser live: a one-time link opens a page that shows
//! the browser as it is and passes his taps and typing straight to it, so he
//! can sign in or finish a step himself. Stick keeps its hands off the
//! browser until he hands it back. A link lives 15 minutes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;

pub const PREFIX: &str = "/h/";
const LIVES_FOR: Duration = Duration::from_secs(15 * 60);

/// What a hand-over page works: the browser Stick is using.
#[async_trait]
pub trait HandoverTarget: Send + Sync {
    /// The page as he sees it, as JPEG.
    async fn frame(&self) -> Result<Vec<u8>, String>;
    /// A tap at a point given as fractions of the picture's width and height.
    async fn tap(&self, fx: f64, fy: f64) -> Result<(), String>;
    async fn type_text(&self, text: &str) -> Result<(), String>;
    /// One of Enter, Tab, Backspace, Escape, ArrowUp, ArrowDown, ArrowLeft, ArrowRight.
    async fn key(&self, key: &str) -> Result<(), String>;
    async fn scroll(&self, down: bool) -> Result<(), String>;
    /// He handed it back.
    async fn done(&self);
}

type Entry = (Arc<dyn HandoverTarget>, Instant);

fn links() -> &'static Mutex<HashMap<String, Entry>> {
    static LINKS: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    LINKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A new link token for `target`; any older link to a browser is closed.
pub fn open(target: Arc<dyn HandoverTarget>) -> Result<String, String> {
    let token = stick_safety::crypto::random_hex(24).map_err(|e| e.to_string())?;
    let mut g = links().lock().unwrap_or_else(|e| e.into_inner());
    g.clear();
    g.insert(token.clone(), (target, Instant::now() + LIVES_FOR));
    Ok(token)
}

/// The browser behind a live link.
pub fn get(token: &str) -> Option<Arc<dyn HandoverTarget>> {
    let mut g = links().lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|_, (_, until)| *until > Instant::now());
    g.get(token).map(|(t, _)| Arc::clone(t))
}

/// Close a link; it opens nothing after this.
pub fn close(token: &str) -> Option<Arc<dyn HandoverTarget>> {
    links().lock().unwrap_or_else(|e| e.into_inner()).remove(token).map(|(t, _)| t)
}

/// Whether any hand-over link is open now.
pub fn any_open() -> bool {
    let mut g = links().lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|_, (_, until)| *until > Instant::now());
    !g.is_empty()
}

/// The page he opens: the browser as a picture that refreshes, taps on it go
/// to the browser, a box to type into, a few keys, and the hand-back button.
pub fn page_html(token: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Stick's browser</title>
<style>body{{font-family:system-ui,sans-serif;margin:0;padding:8px;background:#f6f6f6}}img{{width:100%;border:1px solid #ccc;background:#fff;touch-action:manipulation}}
.row{{display:flex;gap:6px;margin:6px 0;flex-wrap:wrap}}input{{flex:1;padding:10px;font-size:16px}}button{{padding:10px 12px;font-size:15px}}#done{{background:#1a7f37;color:#fff;border:0;width:100%}}p{{margin:4px 0;color:#444}}</style></head>
<body><p>This is Stick's browser, live. Tap the page to click; type below and press Send. Stick does nothing in it until you hand it back.</p>
<img id="s" alt="the browser" src="{PREFIX}{token}/frame">
<div class="row"><input id="t" placeholder="Type here" autocomplete="off" autocapitalize="off"><button id="send">Send</button></div>
<div class="row"><button data-k="Enter">Enter</button><button data-k="Tab">Tab</button><button data-k="Backspace">Delete</button><button data-s="up">Scroll up</button><button data-s="down">Scroll down</button></div>
<button id="done">Done, hand it back to Stick</button>
<script>
const base="{PREFIX}{token}";const img=document.getElementById("s");let busy=false;
function post(p,b){{return fetch(base+"/"+p,{{method:"POST",headers:{{"Content-Type":"application/json"}},body:JSON.stringify(b||{{}})}}).then(r=>{{if(r.status==404){{document.body.innerHTML="<p>This link has closed.</p>";}}return r;}});}}
function refresh(){{if(busy)return;busy=true;const n=new Image();n.onload=()=>{{img.src=n.src;busy=false;}};n.onerror=()=>{{busy=false;}};n.src=base+"/frame?"+Date.now();}}
setInterval(refresh,800);
img.addEventListener("click",e=>{{const r=img.getBoundingClientRect();post("tap",{{x:(e.clientX-r.left)/r.width,y:(e.clientY-r.top)/r.height}}).then(refresh);}});
document.getElementById("send").onclick=()=>{{const t=document.getElementById("t");if(t.value){{post("type",{{text:t.value}}).then(refresh);t.value="";}}}};
document.querySelectorAll("[data-k]").forEach(b=>b.onclick=()=>post("key",{{key:b.dataset.k}}).then(refresh));
document.querySelectorAll("[data-s]").forEach(b=>b.onclick=()=>post("scroll",{{down:b.dataset.s=="down"}}).then(refresh));
document.getElementById("done").onclick=()=>post("done").then(()=>{{document.body.innerHTML="<p>Handed back to Stick. You can close this page.</p>";}});
</script></body></html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;
    #[async_trait]
    impl HandoverTarget for Nothing {
        async fn frame(&self) -> Result<Vec<u8>, String> {
            Ok(vec![0xff, 0xd8])
        }
        async fn tap(&self, _: f64, _: f64) -> Result<(), String> {
            Ok(())
        }
        async fn type_text(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        async fn key(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        async fn scroll(&self, _: bool) -> Result<(), String> {
            Ok(())
        }
        async fn done(&self) {}
    }

    #[test]
    fn one_link_at_a_time_and_closed_links_open_nothing() {
        let first = open(Arc::new(Nothing)).unwrap();
        let second = open(Arc::new(Nothing)).unwrap();
        assert!(get(&first).is_none(), "a new link closes the old one");
        assert!(get(&second).is_some() && any_open());
        assert!(close(&second).is_some());
        assert!(get(&second).is_none() && !any_open());
        assert!(page_html("abc").contains("/h/abc/frame"));
    }
}
