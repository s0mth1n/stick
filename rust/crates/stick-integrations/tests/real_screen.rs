//! Stick works a real X screen: a virtual one (Xvfb) with a small window of
//! its own. Skips where Xvfb is not installed.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use stick_integrations::desktop::Desktop;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass};
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;

struct Screen(Child, String);
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let n = self.1.trim_start_matches(':');
        let _ = std::fs::remove_file(format!("/tmp/.X{n}-lock"));
        let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{n}"));
    }
}

fn start_screen() -> Option<Screen> {
    if Command::new("Xvfb").arg("-help").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err() {
        eprintln!("skipped: no Xvfb here");
        return None;
    }
    let start = 90 + (std::process::id() % 400);
    let n = (start..start + 200).find(|n| !std::path::Path::new(&format!("/tmp/.X{n}-lock")).exists())?;
    let display = format!(":{n}");
    let child = Command::new("Xvfb")
        .args([display.as_str(), "-screen", "0", "800x600x24", "-nolisten", "tcp", "-noreset"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let screen = Screen(child, display.clone());
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if x11rb::connect(Some(&display)).is_ok() {
            return Some(screen);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("Xvfb did not start");
}

#[test]
fn stick_sees_clicks_and_types_on_a_real_screen() {
    let Some(screen) = start_screen() else { return };
    // A red window of an app called "Notes", at 100,100, 300 by 200.
    let (conn, n) = x11rb::connect(Some(&screen.1)).unwrap();
    let s = &conn.setup().roots[n];
    let win = conn.generate_id().unwrap();
    let aux = CreateWindowAux::new()
        .background_pixel(0x00ff_0000)
        .event_mask(EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::EXPOSURE);
    conn.create_window(s.root_depth, win, s.root, 100, 100, 300, 200, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"notes\0Notes\0").unwrap();
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"Shopping list").unwrap();
    conn.map_window(win).unwrap();
    conn.flush().unwrap();
    std::thread::sleep(Duration::from_millis(300));

    let desk = Desktop::connect(&screen.1).unwrap();
    assert_eq!(desk.size(), (800, 600));
    let shot = desk.screenshot().unwrap();
    assert_eq!(shot.get_pixel(250, 200).0, [255, 0, 0], "the red window shows in the picture");
    assert_eq!(shot.get_pixel(20, 20).0, [0, 0, 0], "the bare screen around it is black");
    let wins = desk.windows().unwrap();
    assert!(wins.iter().any(|w| w.app == "notes" && w.title == "Shopping list"), "{wins:?}");
    assert_eq!(desk.app_at(250, 200).as_deref(), Some("notes"));
    assert_eq!(desk.app_at(20, 20), None);

    desk.click(150, 160, 1, 1).unwrap();
    desk.focus(win).unwrap();
    assert_eq!(desk.focused_app().as_deref(), Some("notes"));
    desk.type_text("Hi milk").unwrap();
    desk.key("ctrl+s").unwrap();
    desk.type_text("न").unwrap();

    // What the window received: the click where it was put, then the keys.
    let km = conn
        .get_keyboard_mapping(conn.setup().min_keycode, conn.setup().max_keycode - conn.setup().min_keycode + 1)
        .unwrap()
        .reply()
        .unwrap();
    let per = usize::from(km.keysyms_per_keycode);
    let mut click = None;
    let mut typed = String::new();
    let mut ctrl_s = false;
    let mut presses = 0;
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        match conn.poll_for_event().unwrap() {
            Some(Event::ButtonPress(b)) => click = Some((b.event_x, b.event_y, b.detail)),
            Some(Event::KeyPress(k)) => {
                presses += 1;
                let i = usize::from(k.detail - conn.setup().min_keycode) * per;
                let shift = u16::from(k.state) & 1 != 0;
                let ctrl = u16::from(k.state) & 4 != 0;
                let sym = km.keysyms[i + usize::from(shift)];
                if ctrl && sym == u32::from(b's') {
                    ctrl_s = true;
                } else if (0x20..0x7f).contains(&sym) {
                    typed.push(char::from_u32(sym).unwrap());
                }
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    assert_eq!(click, Some((50, 60, 1)), "a left click 50,60 inside the window");
    assert_eq!(typed, "Hi milk");
    assert!(ctrl_s, "ctrl+s arrived as one combination");
    assert_eq!(
        presses,
        7 + 1 + 2 + 1,
        "seven letters, Shift for the H, Ctrl and s, and the Hindi letter on a lent key"
    );
}

/// On a computer with no screen, Stick starts one of its own and works it.
#[test]
fn a_computer_with_no_screen_gets_one_of_stick_s_own() {
    if Command::new("Xvfb").arg("-help").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err() {
        eprintln!("skipped: no Xvfb here");
        return;
    }
    let name = stick_integrations::desktop::start_virtual().unwrap();
    assert_eq!(stick_integrations::desktop::start_virtual().unwrap(), name, "one screen, started once");
    let desk = Desktop::connect(&name).unwrap();
    assert_eq!(desk.size(), (1280, 800));
    desk.click(10, 10, 1, 1).unwrap();
    assert!(desk.windows().unwrap().is_empty());
    let pid = stick_integrations::desktop::our_screen_pid(&name).expect("it is ours");
    let _ = Command::new("kill").arg(pid.to_string()).status();
}
