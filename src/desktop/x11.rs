//! X11: Xfce, Cinnamon, MATE, LXQt, i3 and all the others, and Plasma or GNOME when they run on it. The windows through EWMH, which
//! every window manager speaks; the mouse and the keys through XTest; no other program is needed.
use super::{
    hand::LONGEST_AS_KEYS,
    keymap, keys,
    kwin::{Desktop, Frame, Picture, Screen, Window},
    plain::{inside, Ground},
};
use std::sync::{Arc, Mutex};
use x11rb::{
    connection::Connection,
    protocol::{
        randr,
        xproto::{self, Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, ImageFormat, KeyButMask, MapState},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

type Done = Result<(), String>;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_SUPPORTED, _NET_ACTIVE_WINDOW, _NET_CLIENT_LIST, _NET_CLIENT_LIST_STACKING, _NET_CLOSE_WINDOW, _NET_CURRENT_DESKTOP,
        _NET_FRAME_EXTENTS, _NET_MOVERESIZE_WINDOW, _NET_NUMBER_OF_DESKTOPS, _NET_SHOWING_DESKTOP, _NET_WORKAREA,
        _NET_WM_DESKTOP, _NET_WM_NAME, _NET_WM_PID, _NET_WM_STATE, _NET_WM_STATE_HIDDEN, _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_MAXIMIZED_VERT, _NET_WM_WINDOW_TYPE, _NET_WM_WINDOW_TYPE_DESKTOP, _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_DOCK, _NET_WM_WINDOW_TYPE_NORMAL, WM_CHANGE_STATE,
    }
}

const CANNOT: &str = "This window manager cannot do that.";
const EVERYWHERE: u32 = u32::MAX;
const CAPS_LOCK: u16 = 2;
/// `XK_ISO_Level3_Shift`, the AltGr of most layouts.
const LEVEL3: u32 = 0xfe03;

struct Link {
    x: RustConnection,
    root: u32,
    atoms: Atoms,
}

#[derive(Default)]
pub struct X11(Mutex<Option<Arc<Link>>>);

/// What each key gives: `per` symbols for each, the first of them the key `first`.
struct Keys {
    first: u8,
    per: usize,
    symbols: Vec<u32>,
    /// The layout that is on now.
    group: usize,
    caps_lock: bool,
}

fn say(e: impl std::fmt::Display) -> String {
    format!("X11: {e}")
}

impl Keys {
    /// The key and which shifts it needs. The core protocol tells of two layouts: two symbols of each, then what AltGr gives.
    fn stroke(&self, symbol: u32, group: usize) -> Option<(u8, bool, bool)> {
        let of = |row: &[u32], i: usize| row.get(i).copied().filter(|s| *s != 0);
        [(0, false, false), (1, true, false), (4, false, true), (5, true, true)].into_iter().find_map(|(level, shift, level3)| {
            let key = self.symbols.chunks_exact(self.per).position(|row| of(row, group * 2 + level) == Some(symbol))?;
            Some((self.first + key as u8, shift, level3))
        })
    }

    fn key(&self, symbol: u32) -> Option<u8> {
        self.symbols.chunks_exact(self.per).position(|row| row.first() == Some(&symbol)).map(|i| self.first + i as u8)
    }

    fn strokes(&self, letter: char, any_layout: bool) -> Option<Vec<u32>> {
        let symbol = keymap::keysym(letter);
        // Some layouts have the letter by its place in Unicode.
        let find = |group| self.stroke(symbol, group).or_else(|| self.stroke(0x0100_0000 | letter as u32, group));
        let (key, shift, level3) = find(self.group).or_else(|| (0..2).filter(|_| any_layout).find_map(find))?;
        let mut keys = Vec::new();
        if shift {
            keys.push(self.key(0xffe1)? as u32);
        }
        if level3 {
            keys.push(self.key(LEVEL3)? as u32);
        }
        keys.push(key as u32);
        Some(keys)
    }
}

impl Link {
    fn new() -> Result<Self, String> {
        let (x, number) = RustConnection::connect(None).map_err(|e| format!("No connection to X11: {e}"))?;
        let root = x.setup().roots[number].root;
        let atoms = Atoms::new(&x).map_err(say)?.reply().map_err(say)?;
        Ok(Self { x, root, atoms })
    }

    /// Waits until the server did it.
    fn done(&self) -> Done {
        self.x.get_input_focus().map_err(say)?.reply().map(drop).map_err(say)
    }

    fn numbers(&self, window: u32, name: Atom) -> Vec<u32> {
        let reply = self.x.get_property(false, window, name, AtomEnum::ANY, 0, 4096).ok().and_then(|c| c.reply().ok());
        reply.and_then(|r| r.value32().map(|v| v.collect())).unwrap_or_default()
    }

    fn number(&self, window: u32, name: Atom) -> Option<u32> {
        self.numbers(window, name).first().copied()
    }

    fn text(&self, window: u32, name: Atom) -> String {
        let reply = self.x.get_property(false, window, name, AtomEnum::ANY, 0, 1024).ok().and_then(|c| c.reply().ok());
        reply.map(|r| String::from_utf8_lossy(&r.value).into_owned()).unwrap_or_default()
    }

    fn supports(&self, name: Atom) -> bool {
        self.numbers(self.root, self.atoms._NET_SUPPORTED).contains(&name)
    }

    fn state(&self) -> Result<xproto::QueryPointerReply, String> {
        self.x.query_pointer(self.root).map_err(say)?.reply().map_err(say)
    }

    fn screens(&self) -> Result<Vec<Screen>, String> {
        let all = randr::get_monitors(&self.x, self.root, true).ok().and_then(|c| c.reply().ok()).map(|r| r.monitors).unwrap_or_default();
        let whole = self.x.get_geometry(self.root).map_err(say)?.reply().map_err(say)?;
        // No further than there is something: a server may tell of a larger monitor, and refuses a picture of what is not there.
        let within = |at: i16, long: u16, whole: u16| (at.max(0) as f64, (at as i32 + long as i32).min(whole as i32) - at.max(0) as i32);
        let mut screens: Vec<Screen> = all
            .iter()
            .map(|m| (m, within(m.x, m.width, whole.width), within(m.y, m.height, whole.height)))
            .filter(|(_, (_, w), (_, h))| *w > 0 && *h > 0)
            .map(|(m, (x, w), (y, h))| Screen {
                name: self.x.get_atom_name(m.name).ok().and_then(|c| c.reply().ok()).map(|r| String::from_utf8_lossy(&r.name).into_owned()).unwrap_or_default(),
                frame: Frame(x, y, w as f64, h as f64),
                primary: m.primary,
            })
            .collect();
        if screens.is_empty() {
            screens.push(Screen { name: "X11".into(), frame: Frame(0.0, 0.0, whole.width as f64, whole.height as f64), primary: true });
        }
        Ok(screens)
    }

    /// From the bottom to the top. A window manager that does not tell has all the children of the root for its windows.
    fn all_windows(&self) -> Vec<u32> {
        for list in [self.atoms._NET_CLIENT_LIST_STACKING, self.atoms._NET_CLIENT_LIST] {
            let all = self.numbers(self.root, list);
            if !all.is_empty() {
                return all;
            }
        }
        if self.supports(self.atoms._NET_CLIENT_LIST) {
            return Vec::new();
        }
        self.x.query_tree(self.root).ok().and_then(|c| c.reply().ok()).map(|r| r.children).unwrap_or_default()
    }

    /// `None` when it is gone meanwhile.
    fn window(&self, id: u32, focused: u32, desktop: Option<u32>) -> Option<Window> {
        let about = self.x.get_window_attributes(id).ok()?.reply().ok()?;
        let size = self.x.get_geometry(id).ok()?.reply().ok()?;
        let place = self.x.translate_coordinates(id, self.root, 0, 0).ok()?.reply().ok()?;
        let surface = Frame(place.dst_x as f64, place.dst_y as f64, size.width as f64, size.height as f64);
        let a = &self.atoms;
        let around = self.numbers(id, a._NET_FRAME_EXTENTS);
        let frame = match around[..] {
            [left, right, top, bottom, ..] => Frame(surface.0 - left as f64, surface.1 - top as f64, surface.2 + (left + right) as f64, surface.3 + (top + bottom) as f64),
            _ => surface,
        };
        let types = self.numbers(id, a._NET_WM_WINDOW_TYPE);
        let is_child = self.number(id, AtomEnum::WM_TRANSIENT_FOR.into()).is_some_and(|w| w != 0);
        let kind = match types.first() {
            Some(t) if *t == a._NET_WM_WINDOW_TYPE_DESKTOP => 1,
            Some(t) if *t == a._NET_WM_WINDOW_TYPE_DOCK => 2,
            Some(t) if *t == a._NET_WM_WINDOW_TYPE_DIALOG => 3,
            Some(t) if *t != a._NET_WM_WINDOW_TYPE_NORMAL => 15,
            _ if is_child => 3,
            _ if about.override_redirect => 15,
            _ => 0,
        };
        let is_hidden = self.numbers(id, a._NET_WM_STATE).contains(&a._NET_WM_STATE_HIDDEN);
        let is_here = match (self.number(id, a._NET_WM_DESKTOP), desktop) {
            (Some(own), Some(now)) => own == now || own == EVERYWHERE,
            _ => true,
        };
        let title = Some(self.text(id, a._NET_WM_NAME)).filter(|t| !t.is_empty()).unwrap_or_else(|| self.text(id, AtomEnum::WM_NAME.into()));
        // "instance\0class\0"
        let class = self.text(id, AtomEnum::WM_CLASS.into()).split('\0').filter(|t| !t.is_empty()).last().unwrap_or_default().to_owned();
        Some(Window {
            id: id.to_string(),
            pid: self.number(id, a._NET_WM_PID).unwrap_or(0) as i32,
            title,
            kind,
            app: class.clone(),
            class,
            frame,
            surface,
            focused: id == focused,
            shown: about.map_state == MapState::VIEWABLE && !is_hidden && is_here && size.width > 1 && size.height > 1,
            x11: true,
        })
    }

    /// The window the keyboard is in: some window managers do not tell, and then the server knows.
    fn focused(&self) -> u32 {
        self.number(self.root, self.atoms._NET_ACTIVE_WINDOW)
            .filter(|w| *w != 0)
            .or_else(|| self.x.get_input_focus().ok()?.reply().ok().map(|r| r.focus))
            .unwrap_or(0)
    }

    fn desktop(&self) -> Result<Desktop, String> {
        let (focused, now) = (self.focused(), self.number(self.root, self.atoms._NET_CURRENT_DESKTOP));
        let windows = self.all_windows().into_iter().rev().filter_map(|id| self.window(id, focused, now)).collect();
        let pointer = self.state()?;
        Ok(Desktop { windows, screens: self.screens()?, pointer: (pointer.root_x as f64, pointer.root_y as f64) })
    }

    fn picture(&self, screen: &Screen) -> Result<Picture, String> {
        let Frame(x, y, w, h) = screen.frame;
        let picture = self.x.get_image(ImageFormat::Z_PIXMAP, self.root, x as i16, y as i16, w as u16, h as u16, !0).map_err(say)?.reply().map_err(say)?;
        let setup = self.x.setup();
        let bits = setup.pixmap_formats.iter().find(|f| f.depth == picture.depth).map_or(0, |f| f.bits_per_pixel);
        let colours = setup.roots.iter().flat_map(|r| &r.allowed_depths).flat_map(|d| &d.visuals).find(|v| v.visual_id == picture.visual);
        let Some(colours) = colours.filter(|_| bits == 32) else { return Err(format!("The colour depth of the screen is not supported: {}", picture.depth)) };
        let most_first = setup.image_byte_order == xproto::ImageOrder::MSB_FIRST;
        // The eight highest bits of each colour, wherever they are: a screen may have ten.
        let part = |pixel: u32, mask: u32| ((pixel & mask) as u64 * 255 / mask.max(1) as u64) as u8;
        let masks = [colours.red_mask, colours.green_mask, colours.blue_mask];
        let is_usual = masks == [0xff0000, 0xff00, 0xff] && !most_first;
        let mut rgb = Vec::with_capacity(picture.data.len() / 4 * 3);
        for p in picture.data.chunks_exact(4) {
            if is_usual {
                rgb.extend([p[2], p[1], p[0]]);
                continue;
            }
            let p = [p[0], p[1], p[2], p[3]];
            let pixel = if most_first { u32::from_be_bytes(p) } else { u32::from_le_bytes(p) };
            rgb.extend(masks.map(|m| part(pixel, m)));
        }
        Picture::of_rgb(w as u32, h as u32, rgb)
    }

    fn keys(&self) -> Result<Keys, String> {
        let setup = self.x.setup();
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let map = self.x.get_keyboard_mapping(first, last - first + 1).map_err(say)?.reply().map_err(say)?;
        let state = u16::from(self.state()?.mask);
        Ok(Keys { first, per: (map.keysyms_per_keycode as usize).max(1), symbols: map.keysyms, group: (state >> 13) as usize & 3, caps_lock: state & CAPS_LOCK != 0 })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Done {
        self.x.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).map(drop).map_err(say)
    }

    fn strike(&self, keys: &[u32]) -> Done {
        let downs = keys.iter().map(|k| (xproto::KEY_PRESS_EVENT, *k));
        let ups = keys.iter().rev().map(|k| (xproto::KEY_RELEASE_EVENT, *k));
        // All of them, whatever happens: a key must not stay down.
        let sent: Vec<Done> = downs.chain(ups).map(|(kind, key)| self.fake(kind, key as u8, 0, 0)).collect();
        self.done()?;
        sent.into_iter().collect()
    }

    fn tell(&self, window: u32, what: Atom, about: [u32; 5]) -> Done {
        let event = ClientMessageEvent::new(32, window, what, about);
        self.x.send_event(false, self.root, EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT, event).map_err(say)?;
        self.done()
    }

    fn ask(&self, window: u32, what: Atom, about: [u32; 5]) -> Done {
        if !self.supports(what) {
            return Err(CANNOT.into());
        }
        self.tell(window, what, about)
    }

    /// Beside each other, each on half of the screen.
    fn half(&self, window: &Window, id: u32, right: bool) -> Done {
        let desktop = self.desktop()?;
        let (x, y) = (window.frame.0 + window.frame.2 / 2.0, window.frame.1 + window.frame.3 / 2.0);
        let screen = desktop.screens.iter().find(|s| s.frame.holds(x, y)).or(desktop.screens.first()).ok_or("No screen was found.")?.frame;
        let area = match self.numbers(self.root, self.atoms._NET_WORKAREA)[..] {
            [x, y, w, h, ..] => inside(screen, Frame(x as i32 as f64, y as i32 as f64, w as f64, h as f64)),
            _ => screen,
        };
        let a = &self.atoms;
        self.ask(id, a._NET_WM_STATE, [0, a._NET_WM_STATE_MAXIMIZED_VERT, a._NET_WM_STATE_MAXIMIZED_HORZ, 2, 0])?;
        let half = (area.2 / 2.0).floor();
        let around = (window.frame.2 - window.surface.2, window.frame.3 - window.surface.3);
        let place = [area.0 + if right { half } else { 0.0 }, area.1, half - around.0, area.3 - around.1].map(|v| v as i32 as u32);
        // From its upper left corner; all four of them; asked by the person.
        self.ask(id, a._NET_MOVERESIZE_WINDOW, [1 | 0xf << 8 | 2 << 12, place[0], place[1], place[2], place[3]])
    }

    /// In the middle of it and no larger, and as large as it can be when it was so before.
    fn to_screen(&self, window: &Window, to: &Screen) -> Done {
        let id = window.id.parse::<u32>().map_err(say)?;
        let a = &self.atoms;
        let states = self.numbers(id, a._NET_WM_STATE);
        let is_large = states.contains(&a._NET_WM_STATE_MAXIMIZED_VERT) && states.contains(&a._NET_WM_STATE_MAXIMIZED_HORZ);
        let large = |on: u32| self.ask(id, a._NET_WM_STATE, [on, a._NET_WM_STATE_MAXIMIZED_VERT, a._NET_WM_STATE_MAXIMIZED_HORZ, 2, 0]);
        if is_large {
            large(0)?;
        }
        let around = (window.frame.2 - window.surface.2, window.frame.3 - window.surface.3);
        let (w, h) = (window.frame.2.min(to.frame.2 * 0.9), window.frame.3.min(to.frame.3 * 0.85));
        let place = [to.frame.0 + (to.frame.2 - w) / 2.0, to.frame.1 + (to.frame.3 - h) / 2.0, w - around.0, h - around.1].map(|v| v as i32 as u32);
        self.ask(id, a._NET_MOVERESIZE_WINDOW, [1 | 0xf << 8 | 2 << 12, place[0], place[1], place[2], place[3]])?;
        if is_large { large(1) } else { Ok(()) }
    }

    fn work(&self, work: &str, window: Option<&Window>) -> Done {
        let a = &self.atoms;
        let front = || {
            let window = window.ok_or("There is no open window.")?;
            window.id.parse::<u32>().map(|id| (window, id)).map_err(say)
        };
        match work {
            "activate" => {
                let id = front()?.1;
                if self.supports(a._NET_ACTIVE_WINDOW) {
                    return self.tell(id, a._NET_ACTIVE_WINDOW, [2, 0, 0, 0, 0]);
                }
                self.x.set_input_focus(xproto::InputFocus::PARENT, id, x11rb::CURRENT_TIME).map_err(say)?;
                self.done()
            }
            "close" => self.ask(front()?.1, a._NET_CLOSE_WINDOW, [0, 2, 0, 0, 0]),
            // To the state "iconic", which is older than EWMH.
            "minimize" => self.tell(front()?.1, a.WM_CHANGE_STATE, [3, 0, 0, 0, 0]),
            "maximize" if !self.supports(a._NET_WM_STATE_MAXIMIZED_VERT) => Err(CANNOT.into()),
            "maximize" => self.ask(front()?.1, a._NET_WM_STATE, [1, a._NET_WM_STATE_MAXIMIZED_VERT, a._NET_WM_STATE_MAXIMIZED_HORZ, 2, 0]),
            "halfLeft" | "halfRight" => {
                let (window, id) = front()?;
                self.half(window, id, work == "halfRight")
            }
            "showDesktop" => {
                let is_on = self.number(self.root, a._NET_SHOWING_DESKTOP) == Some(1);
                self.ask(self.root, a._NET_SHOWING_DESKTOP, [!is_on as u32, 0, 0, 0, 0])
            }
            "next" | "prev" => {
                let count = self.number(self.root, a._NET_NUMBER_OF_DESKTOPS).unwrap_or(1);
                let now = self.number(self.root, a._NET_CURRENT_DESKTOP).unwrap_or(0);
                if count < 2 {
                    return Err("There is no other workspace.".into());
                }
                let to = if work == "next" { (now + 1) % count } else { (now + count - 1) % count };
                self.ask(self.root, a._NET_CURRENT_DESKTOP, [to, 0, 0, 0, 0])
            }
            _ => Err("This desktop does not have that command.".into()),
        }
    }
}

impl X11 {
    fn with<T>(&self, work: impl FnOnce(&Link) -> Result<T, String>) -> Result<T, String> {
        let link = {
            let mut link = self.0.lock().map_err(say)?;
            // The server is gone, or was started again.
            if link.as_ref().is_none_or(|l| l.done().is_err()) {
                *link = Some(Arc::new(Link::new()?));
            }
            link.clone().unwrap()
        };
        work(&link)
    }
}

impl Ground for X11 {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn is_there(&self) -> bool {
        self.with(|_| Ok(())).is_ok()
    }

    fn has_pointer(&self) -> bool {
        true
    }

    fn desktop(&self) -> Result<Desktop, String> {
        self.with(Link::desktop)
    }

    fn picture(&self, screen: &Screen) -> Result<Picture, String> {
        self.with(|l| l.picture(screen))
    }

    fn go(&self, x: f64, y: f64) -> Done {
        self.with(|l| {
            l.fake(xproto::MOTION_NOTIFY_EVENT, 0, x.round() as i16, y.round() as i16)?;
            l.done()
        })
    }

    fn button(&self, code: i32, down: bool) -> Done {
        let button = match code {
            keys::BTN_RIGHT => 3,
            keys::BTN_MIDDLE => 2,
            _ => 1,
        };
        self.with(|l| {
            l.fake(if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT }, button, 0, 0)?;
            l.done()
        })
    }

    fn scroll(&self, dx: i32, dy: i32) -> Done {
        self.with(|l| {
            for (count, less, more) in [(dy, 4, 5), (dx, 6, 7)] {
                let button = if count < 0 { less } else { more };
                for _ in 0..count.unsigned_abs() {
                    l.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0)?;
                    l.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0)?;
                }
            }
            l.done()
        })
    }

    fn press(&self, names: &[String]) -> Done {
        self.with(|l| {
            let map = l.keys()?;
            let mut all: Vec<u32> = Vec::new();
            for name in names {
                let mut letters = name.chars();
                let own = match (letters.next(), letters.next()) {
                    (Some(letter), None) => map.strokes(if names.len() > 1 { letter.to_ascii_lowercase() } else { letter }, true),
                    _ => None,
                };
                let own = own
                    .or_else(|| keys::x11_keysym(name).and_then(|s| map.key(s as u32)).map(|k| vec![k as u32]))
                    // The keys of X11 are those of the kernel, eight further on.
                    .or_else(|| keys::evdev_keycode(name).map(|k| vec![k as u32 + 8]))
                    .ok_or_else(|| format!("There is no such key on the keyboard: {name}"))?;
                all.extend(own.into_iter().filter(|k| !all.contains(k)).collect::<Vec<_>>());
            }
            if all.is_empty() {
                return Err("No key was given.".into());
            }
            l.strike(&all)
        })
    }

    fn strokes(&self, text: &str) -> Result<Option<Vec<Vec<u32>>>, String> {
        // A new line sent as a key could send a message; with Caps Lock on the text would come out the other way round.
        if text.chars().count() > LONGEST_AS_KEYS || text.chars().any(char::is_control) {
            return Ok(None);
        }
        let map = self.with(Link::keys)?;
        if map.caps_lock {
            return Ok(None);
        }
        Ok(text.chars().map(|c| map.strokes(c, false)).collect())
    }

    fn strike(&self, keys: &[u32]) -> Done {
        self.with(|l| l.strike(keys))
    }

    fn paste(&self, terminal: bool) -> Done {
        let names: &[&str] = if terminal { &["ctrl", "shift", "v"] } else { &["ctrl", "v"] };
        self.press(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
    }

    fn to_screen(&self, window: &Window, screen: &Screen) -> Done {
        self.with(|l| l.to_screen(window, screen))
    }

    fn work(&self, work: &str, window: Option<&Window>) -> Done {
        self.with(|l| l.work(work, window))
    }
}

/// Gives the keyboard to a window of this program, as when the person chose it in a list of windows.
pub fn take_keyboard(id: u32, time: u32, by_force: bool) {
    let Ok(link) = Link::new() else { return };
    let a = &link.atoms;
    let _ = if !by_force && link.supports(a._NET_ACTIVE_WINDOW) {
        link.tell(id, a._NET_ACTIVE_WINDOW, [2, time, 0, 0, 0])
    } else {
        link.x.set_input_focus(xproto::InputFocus::PARENT, id, time).map_err(say).and_then(|_| link.done())
    };
}

/// The key of a shortcut such as "CTRL+ALT+space" and what is held with it, for `shortcuts`.
pub fn grabbed(keys: &str, x: &RustConnection) -> Option<(u8, KeyButMask)> {
    let setup = x.setup();
    let map = x.get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1).ok()?.reply().ok()?;
    let map = Keys { first: setup.min_keycode, per: (map.keysyms_per_keycode as usize).max(1), symbols: map.keysyms, group: 0, caps_lock: false };
    let mut held = KeyButMask::default();
    let mut parts = keys.split('+').map(str::trim).peekable();
    while let Some(part) = parts.next() {
        let lower = part.to_ascii_lowercase();
        if parts.peek().is_none() {
            let symbol = if lower == "print" { 0xff61 } else if lower == "pause" { 0xff13 } else { keys::x11_keysym(&lower)? as u32 };
            return Some((map.key(symbol)?, held));
        }
        held = held | match lower.as_str() {
            "ctrl" | "control" => KeyButMask::CONTROL,
            "shift" => KeyButMask::SHIFT,
            "alt" => KeyButMask::MOD1,
            "meta" | "super" | "logo" => KeyButMask::MOD4,
            _ => return None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_of_two_layouts() {
        // The key 24 is q, and @ with AltGr; 25 is ş on the second layout; 50 and 108 are Shift and AltGr.
        let mut symbols = vec![0; 6 * 248];
        let mut set = |key: usize, row: [u32; 6]| symbols[(key - 8) * 6..(key - 7) * 6].copy_from_slice(&row);
        set(24, [0x71, 0x51, 0x71, 0x51, 0x40, 0]);
        set(25, [0x3b, 0x3a, 0x1ba, 0x1aa, 0, 0]);
        set(50, [0xffe1, 0, 0xffe1, 0, 0, 0]);
        set(108, [LEVEL3, 0, LEVEL3, 0, 0, 0]);
        let mut keys = Keys { first: 8, per: 6, symbols, group: 0, caps_lock: false };
        assert_eq!(keys.strokes('q', false), Some(vec![24]));
        assert_eq!(keys.strokes('Q', false), Some(vec![50, 24]));
        assert_eq!(keys.strokes('@', false), Some(vec![108, 24]));
        assert_eq!(keys.strokes('ş', false), None);
        assert_eq!(keys.strokes('ş', true), Some(vec![25]));
        keys.group = 1;
        assert_eq!(keys.strokes('Ş', false), Some(vec![50, 25]));
        assert_eq!(keys.strokes('ß', true), None);
    }
}
