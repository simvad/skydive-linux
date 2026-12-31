//! The Wayland compositors that give programs a mouse, a keyboard and pictures through the wlroots protocols: Sway, Hyprland, labwc
//! (which Xfce and LXQt use), Wayfire, river, niri… Where the windows are is only told by Sway and Hyprland, each in its own words.
use super::{
    hand::{push, read_keymap, LEFT_CTRL, LEFT_SHIFT, LONGEST_AS_KEYS},
    keymap::{Keymap, Stroke},
    keys,
    kwin::{Desktop, Frame, Picture, Screen, Window},
    plain::Ground,
};
use serde_json::Value;
use std::{
    io::Write,
    os::fd::{AsFd, FromRawFd, OwnedFd},
    process::Command,
    sync::Mutex,
    time::{Duration, Instant},
};
use wayland_client::{
    event_created_child,
    globals::{registry_queue_init, GlobalList, GlobalListContents},
    protocol::{
        wl_buffer, wl_keyboard,
        wl_output::{self, WlOutput},
        wl_pointer::{Axis, AxisSource, ButtonState},
        wl_registry, wl_seat,
        wl_shm::{self, WlShm},
        wl_shm_pool,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::{
    foreign_toplevel::v1::client::{
        zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
        zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
    },
    screencopy::v1::client::{
        zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
        zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    },
    virtual_pointer::v1::client::{zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1},
};

type Done = Result<(), String>;

/// How finely a place on a screen is told.
const FINE: f64 = 16.0;

struct Output {
    output: WlOutput,
    name: String,
    frame: Frame,
    is_turned: bool,
}

struct Toplevel {
    handle: ZwlrForeignToplevelHandleV1,
    title: String,
    app: String,
    focused: bool,
    hidden: bool,
}

#[derive(Default)]
struct Shot {
    /// The format, the width, the height and the bytes of a row.
    buffer: Option<(u32, u32, u32, u32)>,
    upside_down: bool,
    done: Option<bool>,
}

#[derive(Default)]
struct State {
    keymap: Option<Keymap>,
    text: Option<String>,
    has_keyboard: bool,
    outputs: Vec<Output>,
    windows: Vec<Toplevel>,
    shot: Shot,
}

struct Link {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    seat: wl_seat::WlSeat,
    pointers: ZwlrVirtualPointerManagerV1,
    keyboard: ZwpVirtualKeyboardV1,
    shm: Option<WlShm>,
    copy: Option<ZwlrScreencopyManagerV1>,
    since: Instant,
    /// The mouse on one of the screens, and where it was last.
    pointer: Option<(String, ZwlrVirtualPointerV1)>,
}

pub struct Wlr(Mutex<Option<Link>>);

fn say(e: impl std::fmt::Display) -> String {
    format!("Wayland: {e}")
}

/// A file in memory, for what the compositor reads or writes.
fn memory(size: usize) -> Result<std::fs::File, String> {
    unsafe {
        let fd = libc::memfd_create(c"skydive-linux".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(say(std::io::Error::last_os_error()));
        }
        let file = std::fs::File::from(OwnedFd::from_raw_fd(fd));
        file.set_len(size as u64).map_err(say)?;
        Ok(file)
    }
}

/// What xkb calls Shift, Control, Mod1, Mod4 and Mod5, for the keys that hold them.
fn modifier(key: u32) -> u32 {
    match key {
        42 | 54 => 1,
        29 | 97 => 1 << 2,
        56 => 1 << 3,
        125 | 126 => 1 << 6,
        100 => 1 << 7,
        _ => 0,
    }
}

impl Link {
    fn new() -> Option<Self> {
        let connection = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
        let q = queue.handle();
        let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&q, 1..=2, ()).ok()?;
        let keyboards: ZwpVirtualKeyboardManagerV1 = globals.bind(&q, 1..=1, ()).ok()?;
        let seat: wl_seat::WlSeat = globals.bind(&q, 1..=5, ()).ok()?;
        let mut state = State::default();
        outputs(&globals, &q, &mut state);
        // Tells of the windows by itself from now on.
        let _windows: Option<ZwlrForeignToplevelManagerV1> = globals.bind(&q, 1..=3, ()).ok();
        queue.roundtrip(&mut state).ok()?;
        if state.has_keyboard {
            seat.get_keyboard(&q, ());
        }
        for _ in 0..2 {
            queue.roundtrip(&mut state).ok()?;
        }
        let keyboard = keyboards.create_virtual_keyboard(&seat, &q, ());
        // The layout of the person: the names of the keys then mean the same to us and to the programs.
        let mut text = state.text.take().or_else(Keymap::usual)?;
        state.keymap = Keymap::parse(&text);
        text.push('\0');
        let mut file = memory(text.len()).ok()?;
        file.write_all(text.as_bytes()).ok()?;
        keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1 as u32, file.as_fd(), text.len() as u32);
        queue.roundtrip(&mut state).ok()?;
        Some(Self {
            shm: globals.bind(&q, 1..=1, ()).ok(),
            copy: globals.bind(&q, 1..=3, ()).ok(),
            connection,
            queue,
            state,
            seat,
            pointers,
            keyboard,
            since: Instant::now(),
            pointer: None,
        })
    }

    fn sync(&mut self) -> Done {
        self.queue.roundtrip(&mut self.state).map(drop).map_err(say)
    }

    fn time(&self) -> u32 {
        self.since.elapsed().as_millis() as u32
    }

    fn screens(&self) -> Vec<Screen> {
        self.state.outputs.iter().filter(|o| o.frame.2 > 0.0).map(|o| Screen { name: o.name.clone(), frame: o.frame, primary: false }).collect()
    }

    fn mouse(&mut self) -> Result<ZwlrVirtualPointerV1, String> {
        if self.pointer.is_none() {
            let name = self.screens().first().map(|s| s.name.clone()).ok_or("No screen was found.")?;
            self.choose(&name);
        }
        self.pointer.as_ref().map(|(_, p)| p.clone()).ok_or_else(|| "No screen was found.".into())
    }

    /// The mouse on that screen.
    fn choose(&mut self, name: &str) {
        if self.pointer.as_ref().is_some_and(|(on, _)| on == name) {
            return;
        }
        let q = self.queue.handle();
        let output = self.state.outputs.iter().find(|o| o.name == name).map(|o| o.output.clone());
        let pointer = if self.pointers.version() >= 2 {
            self.pointers.create_virtual_pointer_with_output(Some(&self.seat), output.as_ref(), &q, ())
        } else {
            self.pointers.create_virtual_pointer(Some(&self.seat), &q, ())
        };
        if let Some((_, old)) = self.pointer.replace((name.to_owned(), pointer)) {
            old.destroy();
        }
    }

    fn go(&mut self, x: f64, y: f64) -> Done {
        let screens = self.screens();
        let screen = screens.iter().find(|s| s.frame.holds(x, y)).or(screens.first()).ok_or("No screen was found.")?;
        self.choose(&screen.name);
        let area = if self.pointers.version() >= 2 {
            screen.frame
        } else {
            // It is told of all the screens together.
            let (left, top) = screens.iter().fold((f64::MAX, f64::MAX), |a, s| (a.0.min(s.frame.0), a.1.min(s.frame.1)));
            let (right, bottom) = screens.iter().fold((f64::MIN, f64::MIN), |a, s| (a.0.max(s.frame.0 + s.frame.2), a.1.max(s.frame.1 + s.frame.3)));
            Frame(left, top, right - left, bottom - top)
        };
        let (mouse, time) = (self.mouse()?, self.time());
        let part = |v: f64, from: f64, size: f64| ((v - from).clamp(0.0, size) * FINE) as u32;
        mouse.motion_absolute(time, part(x, area.0, area.2), part(y, area.1, area.3), (area.2 * FINE) as u32, (area.3 * FINE) as u32);
        mouse.frame();
        self.sync()
    }

    fn strike(&mut self, keys: &[u32]) -> Done {
        let mut held = 0;
        for key in keys {
            self.keyboard.key(self.time(), *key, 1);
            if modifier(*key) != 0 {
                held |= modifier(*key);
                self.keyboard.modifiers(held, 0, 0, 0);
            }
        }
        for key in keys.iter().rev() {
            self.keyboard.key(self.time(), *key, 0);
            if modifier(*key) != 0 {
                held &= !modifier(*key);
                self.keyboard.modifiers(held, 0, 0, 0);
            }
        }
        self.sync()
    }

    fn stroke(&self, letter: char, any_layout: bool) -> Option<Vec<u32>> {
        let mut keys = Vec::new();
        push(&mut keys, self.state.keymap.as_ref()?.stroke(letter, 0, any_layout)?);
        Some(keys)
    }

    fn picture(&mut self, name: &str) -> Result<Picture, String> {
        let output = self.state.outputs.iter().find(|o| o.name == name).ok_or("No screen was found.")?;
        let (Some(copy), Some(shm), false) = (self.copy.clone(), self.shm.clone(), output.is_turned) else {
            return with_grim(name);
        };
        let q = self.queue.handle();
        self.state.shot = Shot::default();
        // 0: without the mouse.
        let frame = copy.capture_output(0, &output.output, &q, ());
        self.wait(|s| s.shot.buffer.is_some() || s.shot.done.is_some())?;
        let Some((format, width, height, stride)) = self.state.shot.buffer else {
            frame.destroy();
            return with_grim(name);
        };
        // All that it offers comes before it can be used.
        self.sync()?;
        let size = stride as usize * height as usize;
        let file = memory(size)?;
        let pool = shm.create_pool(file.as_fd(), size as i32, &q, ());
        let Ok(kind) = wl_shm::Format::try_from(format) else { return with_grim(name) };
        let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, kind, &q, ());
        frame.copy(&buffer);
        let waited = self.wait(|s| s.shot.done.is_some());
        frame.destroy();
        buffer.destroy();
        pool.destroy();
        waited?;
        if self.state.shot.done != Some(true) {
            return with_grim(name);
        }
        let mut bytes = vec![0; size];
        std::os::unix::fs::FileExt::read_exact_at(&file, &mut bytes, 0).map_err(say)?;
        let rgb = colours(&bytes, format, width as usize, height as usize, stride as usize, self.state.shot.upside_down);
        rgb.map_or_else(|| with_grim(name), |rgb| Picture::of_rgb(width, height, rgb))
    }

    fn wait(&mut self, is_done: impl Fn(&State) -> bool) -> Done {
        let until = Instant::now() + Duration::from_secs(3);
        while !is_done(&self.state) {
            if Instant::now() > until {
                return Err("The picture of the screen was not finished.".into());
            }
            self.sync()?;
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }
}

fn outputs(globals: &GlobalList, q: &QueueHandle<State>, state: &mut State) {
    let places: Option<ZxdgOutputManagerV1> = globals.bind(q, 1..=3, ()).ok();
    for global in globals.contents().clone_list().iter().filter(|g| g.interface == WlOutput::interface().name) {
        let output: WlOutput = globals.registry().bind(global.name, global.version.min(4), q, ());
        if let Some(places) = &places {
            places.get_xdg_output(&output, q, output.clone());
        }
        state.outputs.push(Output { output, name: format!("output-{}", global.name), frame: Frame::default(), is_turned: false });
    }
}

/// The formats of `wl_shm` that compositors use, as red, green and blue.
fn colours(bytes: &[u8], format: u32, width: usize, height: usize, stride: usize, upside_down: bool) -> Option<Vec<u8>> {
    let code = |name: &[u8; 4]| u32::from_le_bytes(*name);
    let ten = |v: u32, at: u32| (v >> at >> 2) as u8;
    let mut rgb = Vec::with_capacity(width * height * 3);
    let size = if format == code(b"BG24") || format == code(b"RG24") { 3 } else { 4 };
    if stride < width * size || bytes.len() < stride * height {
        return None;
    }
    for row in 0..height {
        let from = if upside_down { height - 1 - row } else { row } * stride;
        for p in bytes[from..from + width * size].chunks_exact(size) {
            let whole = |p: &[u8]| u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            rgb.extend(match format {
                0 | 1 => [p[2], p[1], p[0]],
                f if f == code(b"XB24") || f == code(b"AB24") => [p[0], p[1], p[2]],
                f if f == code(b"RG24") => [p[2], p[1], p[0]],
                f if f == code(b"BG24") => [p[0], p[1], p[2]],
                f if f == code(b"XR30") || f == code(b"AR30") => [ten(whole(p) & 0x3fff_ffff, 20), ten(whole(p) & 0xf_ffff, 10), ten(whole(p) & 0x3ff, 0)],
                f if f == code(b"XB30") || f == code(b"AB30") => [ten(whole(p) & 0x3ff, 0), ten(whole(p) & 0xf_ffff, 10), ten(whole(p) & 0x3fff_ffff, 20)],
                _ => return None,
            });
        }
    }
    Some(rgb)
}

/// The usual program of these compositors knows more ways than we do.
fn with_grim(name: &str) -> Result<Picture, String> {
    let taken = Command::new("grim").args(["-o", name, "-"]).output().ok().filter(|o| o.status.success());
    let taken = taken.ok_or("Could not take a picture of the screen. grim must be installed.")?;
    let picture = image::load_from_memory(&taken.stdout).map_err(|e| e.to_string())?.to_rgb8();
    Picture::of_rgb(picture.width(), picture.height(), picture.into_raw())
}

fn ask(program: &str, words: &[&str]) -> Option<Value> {
    let answer = Command::new(program).args(words).output().ok().filter(|o| o.status.success())?;
    serde_json::from_slice(&answer.stdout).ok()
}

fn tell(program: &str, words: &[&str]) -> Done {
    let answer = Command::new(program).args(words).output().map_err(|e| format!("{program}: {e}"))?;
    let text = String::from_utf8_lossy(&answer.stdout);
    // `hyprctl` says "ok", `swaymsg` is only sorry when it could not.
    if answer.status.success() && (program != "hyprctl" || text.trim() == "ok") {
        return Ok(());
    }
    Err(format!("{program}: {}", text.trim()))
}

pub fn is_sway() -> bool {
    std::env::var_os("SWAYSOCK").is_some()
}

pub fn is_hyprland() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// A rectangle as Sway writes it.
fn rect(v: &Value) -> Frame {
    let n = |name: &str| v[name].as_f64().unwrap_or(0.0);
    Frame(n("x"), n("y"), n("width"), n("height"))
}

/// The windows in the tree of Sway, those on a workspace that is shown first.
fn sway_windows(node: &Value, all: &mut Vec<Window>) {
    for child in ["floating_nodes", "nodes"].iter().flat_map(|k| node[*k].as_array().into_iter().flatten()) {
        sway_windows(child, all);
    }
    let Some(pid) = node["pid"].as_i64() else { return };
    let (frame, inside, own) = (rect(&node["rect"]), rect(&node["window_rect"]), rect(&node["geometry"]));
    let is_x11 = node["shell"] == "xwayland";
    // A program counts from its surface, with the shadow it draws around itself.
    let from = if is_x11 { (0.0, 0.0) } else { (own.0, own.1) };
    let app = Some(text(&node["app_id"])).filter(|a| !a.is_empty()).unwrap_or_else(|| text(&node["window_properties"]["class"]));
    all.push(Window {
        id: node["id"].to_string(),
        pid: pid as i32,
        title: text(&node["name"]),
        // One that floats is not beside the others.
        kind: if node["type"] == "floating_con" { 3 } else { 0 },
        class: app.clone(),
        app,
        frame,
        surface: Frame(frame.0 + inside.0 - from.0, frame.1 + inside.1 - from.1, inside.2, inside.3),
        focused: node["focused"] == true,
        shown: node["visible"] == true,
        x11: is_x11,
    });
}

fn hyprland_windows(clients: &Value, active: &str, workspaces: &[i64]) -> Vec<Window> {
    let mut all: Vec<&Value> = clients.as_array().into_iter().flatten().filter(|c| c["mapped"] != false).collect();
    all.sort_by_key(|c| c["focusHistoryID"].as_i64().unwrap_or(i64::MAX));
    all.into_iter()
        .map(|c| {
            let n = |name: &str, i: usize| c[name][i].as_f64().unwrap_or(0.0);
            let frame = Frame(n("at", 0), n("at", 1), n("size", 0), n("size", 1));
            Window {
                id: text(&c["address"]),
                pid: c["pid"].as_i64().unwrap_or(0) as i32,
                title: text(&c["title"]),
                kind: 0,
                app: text(&c["class"]),
                class: text(&c["class"]),
                frame,
                surface: frame,
                focused: text(&c["address"]) == active,
                shown: c["hidden"] != true && c["workspace"]["id"].as_i64().is_some_and(|w| workspaces.contains(&w)),
                x11: c["xwayland"] == true,
            }
        })
        .collect()
}

impl Wlr {
    /// `None` when the compositor does not let programs have a mouse and a keyboard this way.
    pub fn new() -> Option<Self> {
        Link::new().map(|link| Self(Mutex::new(Some(link))))
    }

    fn with<T>(&self, work: impl FnOnce(&mut Link) -> Result<T, String>) -> Result<T, String> {
        let mut link = self.0.lock().map_err(say)?;
        if link.is_none() {
            *link = Link::new();
        }
        let own = link.as_mut().ok_or("The desktop did not allow the mouse and the keyboard.")?;
        let done = work(own);
        // A connection with an error is of no more use, and the next one starts again.
        if done.is_err() && own.connection.protocol_error().is_some() || own.sync().is_err() {
            *link = None;
        }
        done
    }
}

impl Ground for Wlr {
    fn name(&self) -> &'static str {
        "wlr"
    }

    fn is_there(&self) -> bool {
        self.with(|l| l.sync()).is_ok()
    }

    fn has_pointer(&self) -> bool {
        is_hyprland()
    }

    fn desktop(&self) -> Result<Desktop, String> {
        let mut screens = self.with(|l| l.sync().map(|_| l.screens()))?;
        let (mut windows, mut pointer) = (Vec::new(), None);
        if is_sway() {
            sway_windows(&ask("swaymsg", &["-r", "-t", "get_tree"]).ok_or("Sway does not answer.")?, &mut windows);
            windows.sort_by_key(|w| (!w.focused, !w.shown));
            let outputs = ask("swaymsg", &["-r", "-t", "get_outputs"]).unwrap_or_default();
            let active = outputs.as_array().into_iter().flatten().find(|o| o["focused"] == true).map(|o| text(&o["name"]));
            screens.iter_mut().for_each(|s| s.primary = active.as_ref() == Some(&s.name));
        } else if is_hyprland() {
            let monitors = ask("hyprctl", &["-j", "monitors"]).unwrap_or_default();
            let shown: Vec<i64> = monitors.as_array().into_iter().flatten().filter_map(|m| m["activeWorkspace"]["id"].as_i64()).collect();
            let active = ask("hyprctl", &["-j", "activewindow"]).map(|w| text(&w["address"])).unwrap_or_default();
            windows = hyprland_windows(&ask("hyprctl", &["-j", "clients"]).ok_or("Hyprland does not answer.")?, &active, &shown);
            pointer = ask("hyprctl", &["-j", "cursorpos"]).and_then(|p| p["x"].as_f64().zip(p["y"].as_f64()));
            let active = monitors.as_array().into_iter().flatten().find(|o| o["focused"] == true).map(|o| text(&o["name"]));
            screens.iter_mut().for_each(|s| s.primary = active.as_ref() == Some(&s.name));
        } else {
            windows = self.with(|l| {
                Ok(l.state.windows.iter().map(|w| Window {
                    id: w.handle.id().to_string(),
                    pid: 0,
                    title: w.title.clone(),
                    kind: 0,
                    app: w.app.clone(),
                    class: w.app.clone(),
                    frame: Frame::default(),
                    surface: Frame::default(),
                    focused: w.focused,
                    shown: !w.hidden,
                    x11: false,
                }).collect())
            })?;
            windows.sort_by_key(|w| !w.focused);
        }
        let middle = screens.iter().find(|s| s.primary).or(screens.first()).map(|s| (s.frame.0 + s.frame.2 / 2.0, s.frame.1 + s.frame.3 / 2.0));
        Ok(Desktop { windows, screens, pointer: pointer.or(middle).ok_or("No screen was found.")? })
    }

    fn picture(&self, screen: &Screen) -> Result<Picture, String> {
        self.with(|l| l.picture(&screen.name))
    }

    fn go(&self, x: f64, y: f64) -> Done {
        self.with(|l| l.go(x, y))
    }

    fn button(&self, code: i32, down: bool) -> Done {
        self.with(|l| {
            let (mouse, time) = (l.mouse()?, l.time());
            mouse.button(time, code as u32, if down { ButtonState::Pressed } else { ButtonState::Released });
            mouse.frame();
            l.sync()
        })
    }

    fn scroll(&self, dx: i32, dy: i32) -> Done {
        self.with(|l| {
            let (mouse, time) = (l.mouse()?, l.time());
            for (axis, count) in [(Axis::VerticalScroll, dy), (Axis::HorizontalScroll, dx)] {
                if count != 0 {
                    mouse.axis_source(AxisSource::Wheel);
                    mouse.axis_discrete(time, axis, count as f64 * 15.0, count);
                    mouse.frame();
                }
            }
            l.sync()
        })
    }

    fn press(&self, names: &[String]) -> Done {
        self.with(|l| {
            let mut all = Vec::new();
            for name in names {
                let mut letters = name.chars();
                let own = match (letters.next(), letters.next()) {
                    (Some(letter), None) => l.stroke(if names.len() > 1 { letter.to_ascii_lowercase() } else { letter }, true),
                    _ => None,
                };
                let own = own.or_else(|| keys::evdev_keycode(name).map(|k| vec![k as u32])).ok_or_else(|| format!("There is no such key on the keyboard: {name}"))?;
                for key in own {
                    push(&mut all, Stroke { key, shift: false, level3: false });
                }
            }
            if all.is_empty() {
                return Err("No key was given.".into());
            }
            l.strike(&all)
        })
    }

    fn strokes(&self, text: &str) -> Result<Option<Vec<Vec<u32>>>, String> {
        // A new line sent as a key could send a message.
        if text.chars().count() > LONGEST_AS_KEYS || text.chars().any(char::is_control) {
            return Ok(None);
        }
        self.with(|l| Ok(text.chars().map(|c| l.stroke(c, false)).collect()))
    }

    fn strike(&self, keys: &[u32]) -> Done {
        self.with(|l| l.strike(keys))
    }

    fn paste(&self, terminal: bool) -> Done {
        self.with(|l| {
            let v = l.stroke('v', true).and_then(|k| k.last().copied()).unwrap_or(47);
            if terminal { l.strike(&[LEFT_CTRL, LEFT_SHIFT, v]) } else { l.strike(&[LEFT_CTRL, v]) }
        })
    }

    fn to_screen(&self, window: &Window, screen: &Screen) -> Done {
        if is_sway() {
            return tell("swaymsg", &["-q", "--", &format!("[con_id={0}] move container to output \"{1}\"; [con_id={0}] focus", window.id, screen.name)]);
        }
        if is_hyprland() {
            tell("hyprctl", &["dispatch", "focuswindow", &format!("address:{}", window.id)])?;
            return tell("hyprctl", &["dispatch", "movewindow", &format!("mon:{}", screen.name)]);
        }
        Err("This desktop does not let a window be moved to another screen.".into())
    }

    fn work(&self, work: &str, window: Option<&Window>) -> Done {
        const CANNOT: &str = "This desktop does not have that command.";
        let id = || window.map(|w| w.id.clone()).ok_or("There is no open window.");
        if is_sway() {
            let order = match work {
                "activate" => format!("[con_id={}] focus", id()?),
                "close" => format!("[con_id={}] kill", id()?),
                "minimize" => format!("[con_id={}] move scratchpad", id()?),
                "maximize" => format!("[con_id={}] fullscreen enable", id()?),
                "halfLeft" | "halfRight" if window.is_some_and(|w| w.kind == 3) => {
                    let (id, left) = (id()?, if work == "halfLeft" { 0 } else { 50 });
                    format!("[con_id={id}] fullscreen disable, resize set width 50 ppt height 100 ppt, move position {left} ppt 0 ppt")
                }
                "halfLeft" => format!("[con_id={}] fullscreen disable, move left", id()?),
                "halfRight" => format!("[con_id={}] fullscreen disable, move right", id()?),
                "next" => "workspace next_on_output".into(),
                "prev" => "workspace prev_on_output".into(),
                _ => return Err(CANNOT.into()),
            };
            return tell("swaymsg", &["-q", "--", &order]);
        }
        if is_hyprland() {
            let window = || id().map(|id| format!("address:{id}"));
            let (order, about) = match work {
                "activate" => ("focuswindow", window()?),
                "close" => ("closewindow", window()?),
                "minimize" => ("movetoworkspacesilent", format!("special:skydive,{}", window()?)),
                "maximize" => ("fullscreen", "1".into()),
                "halfLeft" => ("movewindow", "l".into()),
                "halfRight" => ("movewindow", "r".into()),
                "next" => ("workspace", "e+1".into()),
                "prev" => ("workspace", "e-1".into()),
                _ => return Err(CANNOT.into()),
            };
            return tell("hyprctl", &["dispatch", order, &about]);
        }
        let id = id()?;
        self.with(|l| {
            let window = l.state.windows.iter().find(|w| w.handle.id().to_string() == id).ok_or("The window is gone.")?;
            match work {
                "activate" => window.handle.activate(&l.seat),
                "close" => window.handle.close(),
                "minimize" => window.handle.set_minimized(),
                "maximize" => window.handle.set_maximized(),
                _ => return Err(CANNOT.into()),
            }
            l.sync()
        })
    }
}

/// Whether the compositor lets a window be put over the others at a place of its choosing.
pub fn has_layers() -> bool {
    let Ok(connection) = Connection::connect_to_env() else { return false };
    registry_queue_init::<State>(&connection).is_ok_and(|(globals, _)| globals.contents().clone_list().iter().any(|g| g.interface == "zwlr_layer_shell_v1"))
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
wayland_client::delegate_noop!(State: ignore WlShm);
wayland_client::delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(State: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(State: ignore ZxdgOutputManagerV1);
wayland_client::delegate_noop!(State: ignore ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(State: ignore ZwlrVirtualPointerV1);
wayland_client::delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
wayland_client::delegate_noop!(State: ignore ZwpVirtualKeyboardV1);
wayland_client::delegate_noop!(State: ignore ZwlrScreencopyManagerV1);

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(state: &mut Self, _: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(has) } = event {
            state.has_keyboard = has.contains(wl_seat::Capability::Keyboard);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(state: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        // Only the first one: those after it are our own.
        if let (wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size }, None) = (event, &state.keymap) {
            state.text = read_keymap(fd, size as usize).map(|t| t.trim_end_matches('\0').to_owned()).or(state.text.take());
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(state: &mut Self, output: &WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some(own) = state.outputs.iter_mut().find(|o| o.output == *output) else { return };
        match event {
            wl_output::Event::Name { name } => own.name = name,
            wl_output::Event::Geometry { transform, .. } => own.is_turned = transform != WEnum::Value(wl_output::Transform::Normal),
            // Until the logical size comes, if it does.
            wl_output::Event::Mode { width, height, .. } if own.frame.2 == 0.0 => (own.frame.2, own.frame.3) = (width as f64, height as f64),
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, WlOutput> for State {
    fn event(state: &mut Self, _: &ZxdgOutputV1, event: zxdg_output_v1::Event, output: &WlOutput, _: &Connection, _: &QueueHandle<Self>) {
        let Some(own) = state.outputs.iter_mut().find(|o| o.output == *output) else { return };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => (own.frame.0, own.frame.1) = (x as f64, y as f64),
            zxdg_output_v1::Event::LogicalSize { width, height } => (own.frame.2, own.frame.3) = (width as f64, height as f64),
            zxdg_output_v1::Event::Name { name } => own.name = name,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(state: &mut Self, _: &ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_screencopy_frame_v1::{Event, Flags};
        match event {
            Event::Buffer { format, width, height, stride } if state.shot.buffer.is_none() => {
                let format = match format {
                    WEnum::Value(f) => f as u32,
                    WEnum::Unknown(f) => f,
                };
                state.shot.buffer = Some((format, width, height, stride));
            }
            Event::Flags { flags: WEnum::Value(flags) } => state.shot.upside_down = flags.contains(Flags::YInvert),
            Event::Ready { .. } => state.shot.done = Some(true),
            Event::Failed => state.shot.done = Some(false),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(state: &mut Self, _: &ZwlrForeignToplevelManagerV1, event: zwlr_foreign_toplevel_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.windows.push(Toplevel { handle: toplevel, title: String::new(), app: String::new(), focused: false, hidden: false });
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(state: &mut Self, handle: &ZwlrForeignToplevelHandleV1, event: zwlr_foreign_toplevel_handle_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_foreign_toplevel_handle_v1::Event;
        if let Event::Closed = event {
            state.windows.retain(|w| w.handle != *handle);
            return handle.destroy();
        }
        let Some(own) = state.windows.iter_mut().find(|w| w.handle == *handle) else { return };
        match event {
            Event::Title { title } => own.title = title,
            Event::AppId { app_id } => own.app = app_id,
            Event::State { state } => {
                // The numbers of the protocol: 1 minimized, 2 activated.
                let states: Vec<u32> = state.chunks_exact(4).map(|s| u32::from_ne_bytes([s[0], s[1], s[2], s[3]])).collect();
                (own.hidden, own.focused) = (states.contains(&1), states.contains(&2));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn windows_as_sway_tells_them() {
        let tree = json!({"nodes": [{"nodes": [
            {"id": 4, "pid": 10, "name": "Notes", "app_id": "notes", "focused": false, "visible": true, "shell": "xdg_shell",
             "rect": {"x": 100, "y": 50, "width": 400, "height": 300}, "window_rect": {"x": 2, "y": 24, "width": 396, "height": 274}, "geometry": {"x": 26, "y": 23, "width": 396, "height": 274}},
        ], "floating_nodes": [
            {"id": 5, "pid": 11, "name": "Old", "app_id": null, "window_properties": {"class": "XOld"}, "focused": true, "visible": true, "shell": "xwayland",
             "rect": {"x": 0, "y": 0, "width": 10, "height": 10}, "window_rect": {"x": 0, "y": 0, "width": 10, "height": 10}, "geometry": {"x": 0, "y": 0, "width": 10, "height": 10}},
        ]}]});
        let mut all = Vec::new();
        sway_windows(&tree, &mut all);
        let notes = all.iter().find(|w| w.id == "4").unwrap();
        assert_eq!((notes.surface.0, notes.surface.1), (76.0, 51.0));
        let old = all.iter().find(|w| w.id == "5").unwrap();
        assert!(old.x11 && old.focused && old.class == "XOld");
    }

    #[test]
    fn windows_as_hyprland_tells_them() {
        let clients = json!([
            {"address": "0x1", "mapped": true, "hidden": false, "at": [5, 6], "size": [70, 80], "workspace": {"id": 2}, "class": "b", "title": "B", "pid": 2, "xwayland": false, "focusHistoryID": 1},
            {"address": "0x2", "mapped": true, "hidden": false, "at": [1, 2], "size": [30, 40], "workspace": {"id": 1}, "class": "a", "title": "A", "pid": 1, "xwayland": true, "focusHistoryID": 0},
        ]);
        let all = hyprland_windows(&clients, "0x2", &[1]);
        assert!(all[0].focused && all[0].shown && all[0].x11 && all[0].frame == Frame(1.0, 2.0, 30.0, 40.0));
        assert!(!all[1].shown);
    }

    #[test]
    fn colours_of_each_format() {
        let code = |n: &[u8; 4]| u32::from_le_bytes(*n);
        assert_eq!(colours(&[3, 2, 1, 0], 1, 1, 1, 4, false).unwrap(), [1, 2, 3]);
        assert_eq!(colours(&[1, 2, 3, 0], code(b"XB24"), 1, 1, 4, false).unwrap(), [1, 2, 3]);
        assert_eq!(colours(&[1, 2, 3, 0], code(b"BG24"), 1, 1, 4, false).unwrap(), [1, 2, 3]);
        let white = (0x3ffu32 << 20 | 0x200 << 10 | 0x004).to_le_bytes();
        assert_eq!(colours(&white, code(b"XR30"), 1, 1, 4, false).unwrap(), [255, 128, 1]);
        assert_eq!(colours(&[1, 1, 1, 0, 2, 2, 2, 0], 1, 1, 2, 4, true).unwrap(), [2, 2, 2, 1, 1, 1]);
        assert!(colours(&[0; 4], 1, 2, 2, 8, false).is_none());
    }
}
