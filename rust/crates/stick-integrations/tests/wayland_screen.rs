//! Working a Wayland desktop through its own tools. The tools here are
//! stand-in scripts that answer as niri, sway, Hyprland, grim and ydotool do
//! and keep what they were asked; no real desktop is started.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use stick_integrations::wayland::{Compositor, WaylandDesktop};

fn tools(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stick-wl-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn script(dir: &Path, name: &str, body: &str) {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A stand-in that answers each argument list from a file named after it,
/// and logs every call.
fn answering(dir: &Path, name: &str, answers: &[(&str, &str)]) {
    let mut cases = String::new();
    for (i, (args, json)) in answers.iter().enumerate() {
        let f = dir.join(format!("{name}-{i}.json"));
        std::fs::write(&f, json).unwrap();
        cases.push_str(&format!("  \"{args}\") cat '{}' ;;\n", f.display()));
    }
    let log = dir.join("calls.log");
    script(dir, name, &format!("echo \"{name} $*\" >> '{}'\ncase \"$*\" in\n{cases}  *) ;;\nesac", log.display()));
}

fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default().lines().map(ToString::to_string).collect()
}

const NIRI_WINDOWS: &str = r#"[
 {"id": 13, "title": "Bank", "app_id": "org.gnome.Nautilus", "workspace_id": 2, "is_focused": false, "is_floating": false,
  "layout": {"tile_pos_in_workspace_view": [0.0, 0.0], "tile_size": [1920.0, 1080.0]}},
 {"id": 11, "title": "Inbox - Mozilla Firefox", "app_id": "firefox", "workspace_id": 1, "is_focused": true, "is_floating": false,
  "layout": {"tile_pos_in_workspace_view": [0.0, 0.0], "tile_size": [960.0, 1080.0]}},
 {"id": 12, "title": "~", "app_id": "foot", "workspace_id": 1, "is_focused": false, "is_floating": false,
  "layout": {"tile_pos_in_workspace_view": [960.0, 0.0], "tile_size": [960.0, 1080.0]}}
]"#;

fn niri(dir: &Path, windows: &str, scale: f64) {
    answering(
        dir,
        "niri",
        &[
            ("msg --json windows", windows),
            ("msg --json workspaces", r#"[{"id": 1, "is_active": true}, {"id": 2, "is_active": false}]"#),
            ("msg --json outputs", &format!(r#"{{"eDP-1": {{"logical": {{"scale": {scale}}}}}}}"#)),
        ],
    );
    answering(dir, "ydotool", &[]);
}

#[test]
fn on_niri_the_window_under_a_point_and_the_focused_one_are_named() {
    let dir = tools("niri");
    niri(&dir, NIRI_WINDOWS, 1.0);
    let wl = WaylandDesktop::new(Compositor::Niri).with_tools_dir(dir.clone());
    let wins = wl.windows().unwrap();
    assert_eq!(wins.len(), 3);
    assert_eq!(wl.focused_app().as_deref(), Some("firefox"));
    assert_eq!(wl.app_at(100, 500).as_deref(), Some("firefox"));
    assert_eq!(wl.app_at(1500, 500).as_deref(), Some("foot"));
    // the file manager sits on a workspace out of view: never named at a point
    assert!(wins.iter().any(|w| w.app == "org.gnome.nautilus"));
    assert!(wl.knows_places());

    wl.click(1500, 500, 1, 2).unwrap();
    wl.key("ctrl+t").unwrap();
    wl.type_text("hello").unwrap();
    wl.focus(12).unwrap();
    let c = calls(&dir);
    assert!(c.contains(&"ydotool mousemove --absolute -x 1500 -y 500".to_string()), "{c:?}");
    assert!(c.contains(&"ydotool click --repeat 2 0xC0".to_string()), "{c:?}");
    assert!(c.contains(&"ydotool key 29:1 20:1 20:0 29:0".to_string()), "{c:?}");
    assert!(c.contains(&"ydotool type -- hello".to_string()), "{c:?}");
    assert!(c.contains(&"niri msg action focus-window --id 12".to_string()), "{c:?}");
}

#[test]
fn a_scaled_screen_turns_picture_pixels_into_desktop_points() {
    let dir = tools("scale");
    niri(&dir, NIRI_WINDOWS, 2.0);
    let wl = WaylandDesktop::new(Compositor::Niri).with_tools_dir(dir.clone());
    // 1500 picture pixels is 750 points on a 200% screen: the browser, not the terminal
    assert_eq!(wl.app_at(1500, 500).as_deref(), Some("firefox"));
    wl.move_to(3000, 1000).unwrap();
    assert!(calls(&dir).contains(&"ydotool mousemove --absolute -x 1500 -y 500".to_string()));
}

#[test]
fn without_places_no_window_is_named_at_a_point() {
    let dir = tools("noplace");
    niri(&dir, r#"[{"id": 11, "title": "Inbox", "app_id": "firefox", "workspace_id": 1, "is_focused": true}]"#, 1.0);
    let wl = WaylandDesktop::new(Compositor::Niri).with_tools_dir(dir);
    assert_eq!(wl.app_at(100, 100), None);
    assert!(!wl.knows_places());
    assert_eq!(wl.focused_app().as_deref(), Some("firefox"));
}

#[test]
fn sway_and_hyprland_windows_are_read_and_the_pointer_moved_by_the_compositor() {
    let dir = tools("sway");
    let tree = r#"{"type": "root", "nodes": [{"type": "output", "nodes": [{"type": "workspace", "nodes": [
        {"type": "con", "id": 4, "pid": 100, "app_id": "foot", "name": "~", "focused": true, "rect": {"x": 0, "y": 0, "width": 800, "height": 600}},
        {"type": "con", "id": 5, "pid": 101, "app_id": null, "window_properties": {"class": "Slack"}, "name": "Slack", "focused": false, "rect": {"x": 800, "y": 0, "width": 800, "height": 600}}
    ], "floating_nodes": []}]}]}"#;
    answering(&dir, "swaymsg", &[("-t get_tree", tree), ("-t get_outputs", r#"[{"active": true, "scale": 1.0}]"#)]);
    answering(&dir, "ydotool", &[]);
    let sway = WaylandDesktop::new(Compositor::Sway).with_tools_dir(dir.clone());
    assert_eq!(sway.focused_app().as_deref(), Some("foot"));
    assert_eq!(sway.app_at(900, 10).as_deref(), Some("slack"));
    sway.click(900, 10, 3, 1).unwrap();
    let c = calls(&dir);
    assert!(c.contains(&"swaymsg seat - cursor set 900 10".to_string()), "{c:?}");
    assert!(c.contains(&"ydotool click --repeat 1 0xC1".to_string()), "{c:?}");

    let dir = tools("hypr");
    let clients = r#"[{"address": "0x5a1", "mapped": true, "at": [0, 0], "size": [1280, 720], "class": "kitty", "title": "zsh"},
                      {"address": "0x5b2", "mapped": true, "at": [1280, 0], "size": [640, 720], "class": "firefox", "title": "Docs"}]"#;
    answering(
        &dir,
        "hyprctl",
        &[
            ("clients -j", clients),
            ("activewindow -j", r#"{"address": "0x5b2"}"#),
            ("monitors -j", r#"[{"focused": true, "scale": 1.0}]"#),
        ],
    );
    let hypr = WaylandDesktop::new(Compositor::Hyprland).with_tools_dir(dir.clone());
    assert_eq!(hypr.focused_app().as_deref(), Some("firefox"));
    assert_eq!(hypr.app_at(10, 10).as_deref(), Some("kitty"));
    let id = hypr.windows().unwrap().into_iter().find(|w| w.app == "kitty").unwrap().id;
    hypr.focus(id).unwrap();
    assert!(calls(&dir).contains(&"hyprctl dispatch focuswindow address:0x5a1".to_string()));
}

#[test]
fn a_picture_of_a_wayland_screen_comes_from_grim() {
    let dir = tools("grim");
    let img = image::RgbImage::from_pixel(64, 48, image::Rgb([10, 200, 30]));
    let png = dir.join("shot.png");
    img.save(&png).unwrap();
    script(&dir, "grim", &format!("cat '{}'", png.display()));
    let wl = WaylandDesktop::new(Compositor::Sway).with_tools_dir(dir);
    let shot = wl.screenshot().unwrap();
    assert_eq!((shot.width(), shot.height()), (64, 48));
    assert_eq!(shot.get_pixel(5, 5).0, [10, 200, 30]);
    let (bytes, scale) = wl.screenshot_png(32).unwrap();
    assert!(bytes.starts_with(b"\x89PNG") && (scale - 2.0).abs() < 1e-9);
}
