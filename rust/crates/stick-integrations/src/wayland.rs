//! The screen of a Wayland desktop (niri, sway, Hyprland), worked through the
//! tools such desktops use: `grim` for a picture, `ydotool` for the mouse and
//! keys, and the compositor's own command (`niri msg`, `swaymsg`, `hyprctl`)
//! for the open windows, which one has the keyboard, and bringing one forward.
//! Where the compositor can't say which window is under a point, `app_at`
//! says so and the caller asks before each click.

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use crate::desktop::{parse_combo, png_of, WindowInfo};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compositor {
    Niri,
    Sway,
    Hyprland,
}

impl Compositor {
    /// Which compositor this session runs under, from the variables each one sets.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let set = |k: &str| get(k).is_some_and(|v| !v.trim().is_empty());
        if set("NIRI_SOCKET") {
            Some(Self::Niri)
        } else if set("SWAYSOCK") {
            Some(Self::Sway)
        } else if set("HYPRLAND_INSTANCE_SIGNATURE") {
            Some(Self::Hyprland)
        } else {
            None
        }
    }
}

/// One window with where it sits on the screen, when the compositor says.
#[derive(Debug, Clone)]
struct Placed {
    info: WindowInfo,
    rect: Option<(i64, i64, i64, i64)>,
    focused: bool,
    /// The compositor's own id, for bringing it forward.
    handle: String,
}

pub struct WaylandDesktop {
    compositor: Compositor,
    /// Where the helper programs are looked up first (tests put stand-ins here).
    tools_dir: Option<PathBuf>,
}

fn lower(s: &str) -> String {
    s.trim().to_lowercase()
}

impl WaylandDesktop {
    pub fn new(compositor: Compositor) -> Self {
        Self { compositor, tools_dir: None }
    }

    pub fn with_tools_dir(mut self, dir: PathBuf) -> Self {
        self.tools_dir = Some(dir);
        self
    }

    fn run(&self, prog: &str, args: &[&str]) -> Result<Vec<u8>, String> {
        let path = self.tools_dir.as_ref().map(|d| d.join(prog)).filter(|p| p.is_file()).unwrap_or_else(|| prog.into());
        let out = Command::new(&path).args(args).output().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{prog} is not installed; it is needed to work a Wayland screen"),
            _ => format!("{prog} failed to start: {e}"),
        })?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect::<String>();
            return Err(format!("{prog} failed: {why}"));
        }
        Ok(out.stdout)
    }

    fn json(&self, prog: &str, args: &[&str]) -> Result<Value, String> {
        serde_json::from_slice(&self.run(prog, args)?).map_err(|e| format!("{prog} gave an answer I can't read: {e}"))
    }

    /// The whole screen as a picture.
    pub fn screenshot(&self) -> Result<image::RgbImage, String> {
        let png = self.run("grim", &["-t", "png", "-"])?;
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        Ok(img.to_rgb8())
    }

    pub fn screenshot_png(&self, max_width: u32) -> Result<(Vec<u8>, f64), String> {
        png_of(self.screenshot()?, max_width)
    }

    pub fn size(&self) -> (u16, u16) {
        self.screenshot().map(|s| (s.width().min(65535) as u16, s.height().min(65535) as u16)).unwrap_or((0, 0))
    }

    fn placed(&self) -> Result<Vec<Placed>, String> {
        match self.compositor {
            Compositor::Niri => {
                let v = self.json("niri", &["msg", "--json", "windows"])?;
                // Only windows on the workspace in view have a place on the
                // screen, and only with one screen are places unambiguous.
                let active: Vec<u64> = self
                    .json("niri", &["msg", "--json", "workspaces"])
                    .ok()
                    .and_then(|w| w.as_array().cloned())
                    .unwrap_or_default()
                    .iter()
                    .filter(|w| w.get("is_active").and_then(Value::as_bool).unwrap_or(false))
                    .filter_map(|w| w.get("id").and_then(Value::as_u64))
                    .collect();
                Ok(v.as_array()
                    .into_iter()
                    .flatten()
                    .map(|w| {
                        let in_view = active.len() == 1
                            && w.get("workspace_id").and_then(Value::as_u64).is_some_and(|id| id == active[0])
                            && !w.get("is_floating").and_then(Value::as_bool).unwrap_or(false);
                        let id = w.get("id").and_then(Value::as_u64).unwrap_or(0);
                        // Newer niri gives each tile's place in the workspace view.
                        let layout = w.get("layout");
                        let pos = layout.and_then(|l| l.get("tile_pos_in_workspace_view")).and_then(Value::as_array);
                        let size = layout.and_then(|l| l.get("tile_size")).and_then(Value::as_array);
                        let num = |a: Option<&Vec<Value>>, i: usize| a.and_then(|a| a.get(i)).and_then(Value::as_f64);
                        let rect = match (num(pos, 0), num(pos, 1), num(size, 0), num(size, 1)) {
                            (Some(x), Some(y), Some(w), Some(h)) if in_view => {
                                Some((x as i64, y as i64, w as i64, h as i64))
                            }
                            _ => None,
                        };
                        Placed {
                            info: WindowInfo {
                                id: id as u32,
                                title: w.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                                app: lower(w.get("app_id").and_then(Value::as_str).unwrap_or("")),
                            },
                            rect,
                            focused: w.get("is_focused").and_then(Value::as_bool).unwrap_or(false),
                            handle: id.to_string(),
                        }
                    })
                    .collect())
            }
            Compositor::Sway => {
                let tree = self.json("swaymsg", &["-t", "get_tree"])?;
                let mut out = Vec::new();
                sway_walk(&tree, &mut out);
                Ok(out)
            }
            Compositor::Hyprland => {
                let v = self.json("hyprctl", &["clients", "-j"])?;
                let active = self
                    .json("hyprctl", &["activewindow", "-j"])
                    .ok()
                    .and_then(|a| a.get("address").and_then(Value::as_str).map(ToString::to_string))
                    .unwrap_or_default();
                Ok(v.as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| c.get("mapped").and_then(Value::as_bool).unwrap_or(true))
                    .map(|c| {
                        let addr = c.get("address").and_then(Value::as_str).unwrap_or("").to_string();
                        let pair = |k: &str| {
                            c.get(k)
                                .and_then(Value::as_array)
                                .and_then(|a| Some((a.first()?.as_i64()?, a.get(1)?.as_i64()?)))
                        };
                        let rect = match (pair("at"), pair("size")) {
                            (Some((x, y)), Some((w, h))) => Some((x, y, w, h)),
                            _ => None,
                        };
                        let id = u64::from_str_radix(addr.trim_start_matches("0x"), 16).unwrap_or(0) as u32;
                        Placed {
                            info: WindowInfo {
                                id,
                                title: c.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                                app: lower(c.get("class").and_then(Value::as_str).unwrap_or("")),
                            },
                            rect,
                            focused: !addr.is_empty() && addr == active,
                            handle: addr,
                        }
                    })
                    .collect())
            }
        }
    }

    /// Screen pixels (as in the picture) per desktop point: 2 on a screen
    /// scaled to 200%. Only one screen is read.
    pub fn scale(&self) -> f64 {
        let v = match self.compositor {
            Compositor::Niri => self
                .json("niri", &["msg", "--json", "outputs"])
                .ok()
                .and_then(|o| o.as_object()?.values().find_map(|out| out.get("logical")?.get("scale")?.as_f64())),
            Compositor::Sway => self.json("swaymsg", &["-t", "get_outputs"]).ok().and_then(|o| {
                o.as_array()?
                    .iter()
                    .find(|out| out.get("active").and_then(Value::as_bool).unwrap_or(false))?
                    .get("scale")?
                    .as_f64()
            }),
            Compositor::Hyprland => self.json("hyprctl", &["monitors", "-j"]).ok().and_then(|o| {
                let mons = o.as_array()?;
                let m =
                    mons.iter().find(|m| m.get("focused").and_then(Value::as_bool).unwrap_or(false)).or(mons.first())?;
                m.get("scale")?.as_f64()
            }),
        };
        v.filter(|s| *s > 0.0).unwrap_or(1.0)
    }

    fn to_points(&self, x: i32, y: i32) -> (i64, i64) {
        let s = self.scale();
        ((f64::from(x) / s).round() as i64, (f64::from(y) / s).round() as i64)
    }

    pub fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        Ok(self.placed()?.into_iter().map(|p| p.info).collect())
    }

    /// The app of the window under a point, when the compositor says where
    /// windows are; `None` when it can't tell.
    pub fn app_at(&self, x: i32, y: i32) -> Option<String> {
        let (x, y) = self.to_points(x, y);
        let wins = self.placed().ok()?;
        // The focused window is on top where windows overlap.
        let mut hits: Vec<&Placed> = wins
            .iter()
            .filter(|p| p.rect.is_some_and(|(wx, wy, ww, wh)| x >= wx && y >= wy && x < wx + ww && y < wy + wh))
            .collect();
        hits.sort_by_key(|p| !p.focused);
        hits.first().map(|p| p.info.app.clone()).filter(|a| !a.is_empty())
    }

    /// Whether `app_at` can name a window at all on this desktop.
    pub fn knows_places(&self) -> bool {
        self.placed().is_ok_and(|w| w.iter().any(|p| p.rect.is_some()))
    }

    pub fn focused_app(&self) -> Option<String> {
        self.placed().ok()?.into_iter().find(|p| p.focused).map(|p| p.info.app).filter(|a| !a.is_empty())
    }

    pub fn focus(&self, id: u32) -> Result<(), String> {
        let w = self.placed()?.into_iter().find(|p| p.info.id == id).ok_or_else(|| format!("no open window {id}"))?;
        match self.compositor {
            Compositor::Niri => self.run("niri", &["msg", "action", "focus-window", "--id", &w.handle]).map(|_| ()),
            Compositor::Sway => self.run("swaymsg", &[&format!("[con_id={}]", w.handle), "focus"]).map(|_| ()),
            Compositor::Hyprland => {
                self.run("hyprctl", &["dispatch", "focuswindow", &format!("address:{}", w.handle)]).map(|_| ())
            }
        }
    }

    /// Move the pointer to a point in the picture's pixels.
    pub fn move_to(&self, x: i32, y: i32) -> Result<(), String> {
        let (x, y) = self.to_points(x, y);
        let (xs, ys) = (x.max(0).to_string(), y.max(0).to_string());
        match self.compositor {
            Compositor::Sway => self.run("swaymsg", &["seat", "-", "cursor", "set", &xs, &ys]).map(|_| ()),
            Compositor::Hyprland => self.run("hyprctl", &["dispatch", "movecursor", &xs, &ys]).map(|_| ()),
            Compositor::Niri => self.run("ydotool", &["mousemove", "--absolute", "-x", &xs, "-y", &ys]).map(|_| ()),
        }
    }

    pub fn click(&self, x: i32, y: i32, button: u8, count: u8) -> Result<(), String> {
        self.move_to(x, y)?;
        let code = match button {
            3 => "0xC1",
            2 => "0xC2",
            _ => "0xC0",
        };
        let repeat = count.max(1).to_string();
        self.run("ydotool", &["click", "--repeat", &repeat, code]).map(|_| ())
    }

    pub fn scroll(&self, x: i32, y: i32, steps: i32) -> Result<(), String> {
        self.move_to(x, y)?;
        self.run("ydotool", &["mousemove", "--wheel", "-x", "0", "-y", &(-steps).to_string()]).map(|_| ())
    }

    pub fn type_text(&self, text: &str) -> Result<(), String> {
        self.run("ydotool", &["type", "--", text]).map(|_| ())
    }

    /// A key combination like "ctrl+shift+t", pressed and let go.
    pub fn key(&self, combo: &str) -> Result<(), String> {
        let (mods, key) = parse_combo(combo)?;
        let mut codes = Vec::new();
        for ks in mods.iter().chain(std::iter::once(&key)) {
            codes.push(evdev_code(*ks).ok_or_else(|| format!("I can't press {combo} on this screen yet"))?);
        }
        let mut seq: Vec<String> = codes.iter().map(|c| format!("{c}:1")).collect();
        seq.extend(codes.iter().rev().map(|c| format!("{c}:0")));
        let mut args = vec!["key"];
        args.extend(seq.iter().map(String::as_str));
        self.run("ydotool", &args).map(|_| ())
    }
}

fn sway_walk(node: &Value, out: &mut Vec<Placed>) {
    let is_window = node.get("pid").and_then(Value::as_i64).is_some()
        && matches!(node.get("type").and_then(Value::as_str), Some("con" | "floating_con"));
    if is_window {
        let app = node
            .get("app_id")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
            .or_else(|| node.get("window_properties").and_then(|p| p.get("class")).and_then(Value::as_str))
            .unwrap_or("");
        let id = node.get("id").and_then(Value::as_u64).unwrap_or(0);
        let r = node.get("rect");
        let n = |k: &str| r.and_then(|r| r.get(k)).and_then(Value::as_i64);
        let rect = match (n("x"), n("y"), n("width"), n("height")) {
            (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => Some((x, y, w, h)),
            _ => None,
        };
        out.push(Placed {
            info: WindowInfo {
                id: id as u32,
                title: node.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                app: lower(app),
            },
            rect,
            focused: node.get("focused").and_then(Value::as_bool).unwrap_or(false),
            handle: id.to_string(),
        });
    }
    for k in ["nodes", "floating_nodes"] {
        for child in node.get(k).and_then(Value::as_array).into_iter().flatten() {
            sway_walk(child, out);
        }
    }
}

/// The Linux input code for a key, as ydotool takes it.
pub fn evdev_code(keysym: u32) -> Option<u16> {
    const LETTERS: [u16; 26] =
        [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    Some(match keysym {
        0x61..=0x7a => LETTERS[(keysym - 0x61) as usize],
        0x41..=0x5a => LETTERS[(keysym - 0x41) as usize],
        0x31..=0x39 => (keysym - 0x31 + 2) as u16,
        0x30 => 11,
        0x20 => 57,
        0x2d => 12,
        0x3d => 13,
        0x5b => 26,
        0x5d => 27,
        0x3b => 39,
        0x27 => 40,
        0x60 => 41,
        0x5c => 43,
        0x2c => 51,
        0x2e => 52,
        0x2f => 53,
        0xff0d => 28,
        0xff1b => 1,
        0xff09 => 15,
        0xff08 => 14,
        0xffff => 111,
        0xff50 => 102,
        0xff51 => 105,
        0xff52 => 103,
        0xff53 => 106,
        0xff54 => 108,
        0xff55 => 104,
        0xff56 => 109,
        0xff57 => 107,
        0xff63 => 110,
        0xffbe..=0xffc7 => (keysym - 0xffbe + 59) as u16,
        0xffc8 => 87,
        0xffc9 => 88,
        0xffe1 => 42,
        0xffe3 => 29,
        0xffe9 => 56,
        0xffeb => 125,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_linux_input_codes() {
        assert_eq!(evdev_code(u32::from(b'a')), Some(30));
        assert_eq!(evdev_code(u32::from(b't')), Some(20));
        assert_eq!(evdev_code(u32::from(b'z')), Some(44));
        assert_eq!(evdev_code(u32::from(b'1')), Some(2));
        assert_eq!(evdev_code(u32::from(b'0')), Some(11));
        assert_eq!(evdev_code(0xff0d), Some(28));
        assert_eq!(evdev_code(0xffbe), Some(59));
        assert_eq!(evdev_code(0xffc9), Some(88));
        assert_eq!(evdev_code(0xffe3), Some(29));
    }
}

/// The screen Stick works: an X11 display, or a Wayland desktop.
pub enum Screen {
    X11(crate::desktop::Desktop),
    Wayland(WaylandDesktop),
}

/// The name a Wayland desktop goes by in settings: "wayland:niri".
pub fn wayland_name(c: Compositor) -> &'static str {
    match c {
        Compositor::Niri => "wayland:niri",
        Compositor::Sway => "wayland:sway",
        Compositor::Hyprland => "wayland:hyprland",
    }
}

impl Screen {
    /// "wayland:niri", "wayland:sway" or "wayland:hyprland" for a Wayland
    /// desktop; anything else is an X11 display like ":0".
    pub fn connect(display: &str) -> Result<Self, String> {
        let c = match display {
            "wayland:niri" => Compositor::Niri,
            "wayland:sway" => Compositor::Sway,
            "wayland:hyprland" => Compositor::Hyprland,
            d if d.starts_with("wayland") => return Err(format!("I don't know the Wayland desktop {d:?}")),
            d => return crate::desktop::Desktop::connect(d).map(Self::X11),
        };
        Ok(Self::Wayland(WaylandDesktop::new(c)))
    }

    pub fn size(&self) -> (u16, u16) {
        match self {
            Self::X11(d) => d.size(),
            Self::Wayland(w) => w.size(),
        }
    }
    pub fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        match self {
            Self::X11(d) => d.windows(),
            Self::Wayland(w) => w.windows(),
        }
    }
    pub fn screenshot_png(&self, max_width: u32) -> Result<(Vec<u8>, f64), String> {
        match self {
            Self::X11(d) => d.screenshot_png(max_width),
            Self::Wayland(w) => w.screenshot_png(max_width),
        }
    }
    pub fn move_to(&self, x: i32, y: i32) -> Result<(), String> {
        match self {
            Self::X11(d) => d.move_to(x, y),
            Self::Wayland(w) => w.move_to(x, y),
        }
    }
    pub fn click(&self, x: i32, y: i32, button: u8, count: u8) -> Result<(), String> {
        match self {
            Self::X11(d) => d.click(x, y, button, count),
            Self::Wayland(w) => w.click(x, y, button, count),
        }
    }
    pub fn scroll(&self, x: i32, y: i32, steps: i32) -> Result<(), String> {
        match self {
            Self::X11(d) => d.scroll(x, y, steps),
            Self::Wayland(w) => w.scroll(x, y, steps),
        }
    }
    pub fn type_text(&self, text: &str) -> Result<(), String> {
        match self {
            Self::X11(d) => d.type_text(text),
            Self::Wayland(w) => w.type_text(text),
        }
    }
    pub fn key(&self, combo: &str) -> Result<(), String> {
        match self {
            Self::X11(d) => d.key(combo),
            Self::Wayland(w) => w.key(combo),
        }
    }
    pub fn app_at(&self, x: i32, y: i32) -> Option<String> {
        match self {
            Self::X11(d) => d.app_at(x, y),
            Self::Wayland(w) => w.app_at(x, y),
        }
    }
    /// Whether a point can be traced to its window here. X11 always can.
    pub fn knows_places(&self) -> bool {
        match self {
            Self::X11(_) => true,
            Self::Wayland(w) => w.knows_places(),
        }
    }
    pub fn focused_app(&self) -> Option<String> {
        match self {
            Self::X11(d) => d.focused_app(),
            Self::Wayland(w) => w.focused_app(),
        }
    }
    pub fn focus(&self, id: u32) -> Result<(), String> {
        match self {
            Self::X11(d) => d.focus(id),
            Self::Wayland(w) => w.focus(id),
        }
    }
}
