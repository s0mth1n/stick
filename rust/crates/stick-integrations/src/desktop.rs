//! Seeing and working the screen of the computer Stick runs on, over X11: a
//! picture of the screen, mouse moves, clicks and scrolls, typing and key
//! presses through the XTEST extension, the open windows, and bringing one
//! to the front. On a Wayland desktop this reaches X apps only (through
//! XWayland). Every call is blocking; run it off the async threads.

use std::io::Cursor;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask, ImageFormat, StackMode, Window,
    BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::CURRENT_TIME;

/// One open window: its id, its title and its app (the WM_CLASS class, lower case).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
}

pub struct Desktop {
    conn: RustConnection,
    root: Window,
    width: u16,
    height: u16,
    min_keycode: u8,
    per_code: usize,
    keysyms: Vec<u32>,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

const SHIFT_L: u32 = 0xffe1;

impl Desktop {
    /// Connect to `display` (such as ":0"). Fails plainly when there is no
    /// screen, or the screen cannot take clicks and keys.
    pub fn connect(display: &str) -> Result<Self, String> {
        let (conn, screen) =
            x11rb::connect(Some(display)).map_err(|e| format!("cannot reach the screen {display}: {e}"))?;
        let s = &conn.setup().roots[screen];
        let (root, width, height) = (s.root, s.width_in_pixels, s.height_in_pixels);
        conn.xtest_get_version(2, 2)
            .map_err(err)?
            .reply()
            .map_err(|_| "this screen does not take made-up clicks and keys (no XTEST)".to_string())?;
        let min = conn.setup().min_keycode;
        let max = conn.setup().max_keycode;
        let km = conn.get_keyboard_mapping(min, max - min + 1).map_err(err)?.reply().map_err(err)?;
        Ok(Self {
            per_code: usize::from(km.keysyms_per_keycode.max(1)),
            keysyms: km.keysyms,
            conn,
            root,
            width,
            height,
            min_keycode: min,
        })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// The whole screen as a picture.
    pub fn screenshot(&self) -> Result<image::RgbImage, String> {
        let img = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, self.width, self.height, !0)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        let (w, h) = (u32::from(self.width), u32::from(self.height));
        let need = (w * h * 4) as usize;
        if img.data.len() < need {
            return Err(format!("this screen uses {} bits a pixel, which I can't read yet", img.depth));
        }
        let mut out = image::RgbImage::new(w, h);
        for (i, px) in out.pixels_mut().enumerate() {
            let b = &img.data[i * 4..i * 4 + 3];
            *px = image::Rgb([b[2], b[1], b[0]]);
        }
        Ok(out)
    }

    /// The screen as PNG bytes, shrunk to at most `max_width` across, with the
    /// factor that turns picture pixels back into screen pixels.
    pub fn screenshot_png(&self, max_width: u32) -> Result<(Vec<u8>, f64), String> {
        png_of(self.screenshot()?, max_width)
    }

    fn flush(&self) -> Result<(), String> {
        self.conn.flush().map_err(err)?;
        // A round trip makes sure the server has acted before we return.
        self.conn.get_input_focus().map_err(err)?.reply().map_err(err)?;
        Ok(())
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.conn.xtest_fake_input(kind, detail, CURRENT_TIME, self.root, x, y, 0).map_err(err)?;
        Ok(())
    }

    pub fn move_to(&self, x: i32, y: i32) -> Result<(), String> {
        let (x, y) = self.clamp(x, y);
        self.fake(MOTION_NOTIFY_EVENT, 0, x, y)?;
        self.flush()
    }

    fn clamp(&self, x: i32, y: i32) -> (i16, i16) {
        let x = x.clamp(0, i32::from(self.width) - 1);
        let y = y.clamp(0, i32::from(self.height) - 1);
        (x as i16, y as i16)
    }

    /// Click `count` times with `button` (1 left, 2 middle, 3 right) at x, y.
    pub fn click(&self, x: i32, y: i32, button: u8, count: u8) -> Result<(), String> {
        let (x, y) = self.clamp(x, y);
        self.fake(MOTION_NOTIFY_EVENT, 0, x, y)?;
        for _ in 0..count.max(1) {
            self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
            self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
        }
        self.flush()
    }

    /// Scroll at x, y: positive steps go down, negative up.
    pub fn scroll(&self, x: i32, y: i32, steps: i32) -> Result<(), String> {
        let (x, y) = self.clamp(x, y);
        self.fake(MOTION_NOTIFY_EVENT, 0, x, y)?;
        let button = if steps < 0 { 4 } else { 5 };
        for _ in 0..steps.unsigned_abs().min(50) {
            self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
            self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
        }
        self.flush()
    }

    /// The keycode that makes `keysym`, and whether Shift is needed.
    fn code_for(&self, keysym: u32) -> Option<(u8, bool)> {
        let per = self.per_code;
        for (i, row) in self.keysyms.chunks(per).enumerate() {
            for (col, sym) in row.iter().enumerate().take(2) {
                if *sym == keysym {
                    return Some((self.min_keycode + i as u8, col == 1));
                }
            }
        }
        None
    }

    /// A keycode with nothing on it, to lend to a letter the keyboard lacks.
    fn spare_code(&self) -> Option<u8> {
        self.keysyms
            .chunks(self.per_code)
            .enumerate()
            .rev()
            .find(|(_, row)| row.iter().all(|s| *s == 0))
            .map(|(i, _)| self.min_keycode + i as u8)
    }

    fn tap_keysym(&self, keysym: u32, held: &[u8]) -> Result<(), String> {
        let (code, shift, lent) = match self.code_for(keysym) {
            Some((c, s)) => (c, s, false),
            None => {
                let spare = self.spare_code().ok_or("the keyboard has no free key to type that letter")?;
                let row = vec![keysym; self.per_code];
                self.conn.change_keyboard_mapping(1, spare, self.per_code as u8, &row).map_err(err)?;
                self.flush()?;
                (spare, false, true)
            }
        };
        let shift_code = if shift { self.code_for(SHIFT_L).map(|(c, _)| c) } else { None };
        for c in held.iter().chain(shift_code.iter()) {
            self.fake(KEY_PRESS_EVENT, *c, 0, 0)?;
        }
        self.fake(KEY_PRESS_EVENT, code, 0, 0)?;
        self.fake(KEY_RELEASE_EVENT, code, 0, 0)?;
        for c in shift_code.iter().chain(held.iter().rev()) {
            self.fake(KEY_RELEASE_EVENT, *c, 0, 0)?;
        }
        self.flush()?;
        if lent {
            let row = vec![0u32; self.per_code];
            self.conn.change_keyboard_mapping(1, code, self.per_code as u8, &row).map_err(err)?;
            self.flush()?;
        }
        Ok(())
    }

    /// Type `text` into whatever window has the keyboard.
    pub fn type_text(&self, text: &str) -> Result<(), String> {
        for ch in text.chars() {
            self.tap_keysym(char_keysym(ch), &[])?;
        }
        Ok(())
    }

    /// Press a key or a combination such as "ctrl+s", "alt+F4" or "Return".
    pub fn key(&self, combo: &str) -> Result<(), String> {
        let (mods, key) = parse_combo(combo)?;
        let mut held = Vec::new();
        for m in mods {
            let (c, _) = self.code_for(m).ok_or_else(|| format!("the keyboard has no key for {combo}"))?;
            held.push(c);
        }
        self.tap_keysym(key, &held)
    }

    fn atom(&self, name: &str) -> Result<u32, String> {
        Ok(self.conn.intern_atom(false, name.as_bytes()).map_err(err)?.reply().map_err(err)?.atom)
    }

    fn text_prop(&self, w: Window, prop: u32, kind: u32) -> Option<Vec<u8>> {
        let r = self.conn.get_property(false, w, prop, kind, 0, 1024).ok()?.reply().ok()?;
        (!r.value.is_empty()).then_some(r.value)
    }

    /// The app a window belongs to: its WM_CLASS class, lower case.
    pub fn app_of(&self, w: Window) -> Option<String> {
        let raw = self.text_prop(w, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into())?;
        let mut parts = raw.split(|b| *b == 0).filter(|p| !p.is_empty());
        let instance = parts.next().map(|p| String::from_utf8_lossy(p).into_owned());
        let class = parts.next().map(|p| String::from_utf8_lossy(p).into_owned());
        class.or(instance).map(|c| c.to_lowercase())
    }

    fn title_of(&self, w: Window) -> String {
        let utf8 = self.atom("UTF8_STRING").ok();
        let net_name = self.atom("_NET_WM_NAME").ok();
        if let (Some(u), Some(n)) = (utf8, net_name) {
            if let Some(v) = self.text_prop(w, n, u) {
                return String::from_utf8_lossy(&v).into_owned();
            }
        }
        self.text_prop(w, AtomEnum::WM_NAME.into(), AtomEnum::STRING.into())
            .map(|v| String::from_utf8_lossy(&v).into_owned())
            .unwrap_or_default()
    }

    /// The window holding an app under `w`: `w` itself or a child, for window
    /// managers that wrap each app in a frame.
    fn app_window(&self, w: Window, depth: u8) -> Option<Window> {
        if self.app_of(w).is_some() {
            return Some(w);
        }
        if depth == 0 {
            return None;
        }
        let tree = self.conn.query_tree(w).ok()?.reply().ok()?;
        tree.children.iter().rev().find_map(|c| self.app_window(*c, depth - 1))
    }

    /// The open app windows, front-most last.
    pub fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        let mut ids = Vec::new();
        if let Ok(list) = self.atom("_NET_CLIENT_LIST_STACKING") {
            if let Some(v) = self.text_prop(self.root, list, AtomEnum::WINDOW.into()) {
                ids = v.chunks(4).map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect();
            }
        }
        if ids.is_empty() {
            let tree = self.conn.query_tree(self.root).map_err(err)?.reply().map_err(err)?;
            for c in tree.children {
                let mapped = self
                    .conn
                    .get_window_attributes(c)
                    .ok()
                    .and_then(|r| r.reply().ok())
                    .is_some_and(|a| a.map_state == x11rb::protocol::xproto::MapState::VIEWABLE);
                if let Some(w) = mapped.then(|| self.app_window(c, 2)).flatten() {
                    ids.push(w);
                }
            }
        }
        Ok(ids
            .into_iter()
            .filter_map(|id| Some(WindowInfo { id, title: self.title_of(id), app: self.app_of(id)? }))
            .collect())
    }

    /// The app under the point x, y, if any.
    pub fn app_at(&self, x: i32, y: i32) -> Option<String> {
        let (x, y) = self.clamp(x, y);
        let mut w = self.root;
        for _ in 0..8 {
            let r = self.conn.translate_coordinates(self.root, w, x, y).ok()?.reply().ok()?;
            if r.child == 0 {
                break;
            }
            w = r.child;
            if let Some(app) = self.app_of(w) {
                return Some(app);
            }
        }
        if w == self.root {
            return None;
        }
        self.app_window(w, 2).and_then(|w| self.app_of(w))
    }

    /// The app that has the keyboard now, if any.
    pub fn focused_app(&self) -> Option<String> {
        if let Ok(active) = self.atom("_NET_ACTIVE_WINDOW") {
            if let Some(v) = self.text_prop(self.root, active, AtomEnum::WINDOW.into()) {
                let id = u32::from_ne_bytes([v[0], v[1], v[2], v[3]]);
                if id != 0 {
                    if let Some(app) = self.app_window(id, 2).and_then(|w| self.app_of(w)) {
                        return Some(app);
                    }
                }
            }
        }
        let mut w = self.conn.get_input_focus().ok()?.reply().ok()?.focus;
        for _ in 0..8 {
            if w == 0 || w == 1 || w == self.root {
                return None;
            }
            if let Some(app) = self.app_window(w, 2).and_then(|x| self.app_of(x)) {
                return Some(app);
            }
            w = self.conn.query_tree(w).ok()?.reply().ok()?.parent;
        }
        None
    }

    /// Bring a window to the front and give it the keyboard.
    pub fn focus(&self, id: u32) -> Result<(), String> {
        if let Ok(active) = self.atom("_NET_ACTIVE_WINDOW") {
            let ev = ClientMessageEvent::new(32, id, active, [1u32, 0, 0, 0, 0]);
            let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            let _ = self.conn.send_event(false, self.root, mask, ev);
        }
        let _ = self.conn.configure_window(id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        self.conn.set_input_focus(x11rb::protocol::xproto::InputFocus::PARENT, id, CURRENT_TIME).map_err(err)?;
        self.flush()
    }
}

/// Start a screen of Stick's own (Xvfb, 1280x800) on a computer that has
/// none, and give its name, such as ":601". The screen lives as long as
/// Stick does. Fails plainly when Xvfb is not installed.
/// A screen picture as PNG bytes, shrunk to at most `max_width` across, with
/// the factor that turns picture pixels back into screen pixels.
pub fn png_of(shot: image::RgbImage, max_width: u32) -> Result<(Vec<u8>, f64), String> {
    let (pic, scale) = if shot.width() > max_width {
        let s = f64::from(shot.width()) / f64::from(max_width);
        let h = (f64::from(shot.height()) / s).round() as u32;
        (image::imageops::resize(&shot, max_width, h.max(1), image::imageops::FilterType::Triangle), s)
    } else {
        (shot, 1.0)
    };
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(pic).write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png).map_err(err)?;
    Ok((bytes, scale))
}

pub fn start_virtual() -> Result<String, String> {
    use std::process::{Command, Stdio};
    static SCREEN: std::sync::OnceLock<std::sync::Mutex<Option<(std::process::Child, String)>>> =
        std::sync::OnceLock::new();
    let slot = SCREEN.get_or_init(|| std::sync::Mutex::new(None));
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((child, name)) = slot.as_mut() {
        if child.try_wait().ok().flatten().is_none() {
            return Ok(name.clone());
        }
    }
    // A screen of ours left from before a restart is used again.
    if let Some(name) = (600..800).map(|n| format!(":{n}")).find(|name| our_screen_pid(name).is_some()) {
        if x11rb::connect(Some(&name)).is_ok() {
            return Ok(name);
        }
    }
    let n = (600..800)
        .find(|n| !std::path::Path::new(&format!("/tmp/.X{n}-lock")).exists())
        .ok_or("no free screen number")?;
    let name = format!(":{n}");
    let child = Command::new("Xvfb")
        .args([name.as_str(), "-screen", "0", "1280x800x24", "-nolisten", "tcp", "-noreset"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start a screen of my own (is Xvfb installed?): {e}"))?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < until {
        if x11rb::connect(Some(&name)).is_ok() {
            *slot = Some((child, name.clone()));
            return Ok(name);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Err("the screen of my own did not start".to_string())
}

/// The process id of a running 1280x800 Xvfb on `name`, the size Stick
/// starts its own at, from the screen's lock file.
pub fn our_screen_pid(name: &str) -> Option<u32> {
    let n = name.trim_start_matches(':');
    let pid: u32 = std::fs::read_to_string(format!("/tmp/.X{n}-lock")).ok()?.trim().parse().ok()?;
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let cmd = String::from_utf8_lossy(&cmd).replace('\0', " ");
    (cmd.starts_with("Xvfb ") && cmd.contains("1280x800x24") && cmd.contains(&format!(":{n} "))).then_some(pid)
}

/// The X keysym that types `ch`.
pub fn char_keysym(ch: char) -> u32 {
    match ch {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        c if (' '..='~').contains(&c) || ('\u{a0}'..='\u{ff}').contains(&c) => c as u32,
        c => 0x0100_0000 + c as u32,
    }
}

/// "ctrl+shift+t" into its modifier keysyms and the key's keysym.
pub fn parse_combo(combo: &str) -> Result<(Vec<u32>, u32), String> {
    let parts: Vec<&str> = combo.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    let (last, mods) = parts.split_last().ok_or_else(|| "no key named".to_string())?;
    let mut out = Vec::new();
    for m in mods {
        out.push(match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => 0xffe3,
            "shift" => SHIFT_L,
            "alt" | "option" => 0xffe9,
            "super" | "win" | "meta" | "cmd" => 0xffeb,
            other => return Err(format!("unknown modifier {other}")),
        });
    }
    let key = match last.to_ascii_lowercase().as_str() {
        "return" | "enter" => 0xff0d,
        "tab" => 0xff09,
        "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" | "page_up" => 0xff55,
        "pagedown" | "page_down" => 0xff56,
        "end" => 0xff57,
        "insert" => 0xff63,
        "space" => 0x20,
        f if f.len() > 1 && f.starts_with('f') && f[1..].parse::<u32>().is_ok_and(|n| (1..=12).contains(&n)) => {
            0xffbe + f[1..].parse::<u32>().unwrap_or(1) - 1
        }
        _ => {
            let mut chars = last.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => char_keysym(c.to_ascii_lowercase()),
                _ => return Err(format!("unknown key {last}")),
            }
        }
    };
    Ok((out, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_letters_map_to_the_right_keysyms() {
        assert_eq!(parse_combo("ctrl+s").unwrap(), (vec![0xffe3], 's' as u32));
        assert_eq!(parse_combo("Alt+F4").unwrap(), (vec![0xffe9], 0xffc1));
        assert_eq!(parse_combo("Return").unwrap(), (vec![], 0xff0d));
        assert_eq!(parse_combo("ctrl+shift+T").unwrap().1, 't' as u32);
        assert!(parse_combo("hyper+x").is_err() && parse_combo("ctrl+nope").is_err());
        assert_eq!(char_keysym('A'), 0x41);
        assert_eq!(char_keysym('\n'), 0xff0d);
        assert_eq!(char_keysym('न'), 0x0100_0928);
    }
}
