//! The mouse and the keys, given to KWin through `org_kde_kwin_fake_input`. KWin gives it only to the program whose desktop
//! file asks for it (`assets/skydive-linux.desktop`), so no window asks for permission each time.
use super::keymap::{Keymap, Stroke};
use std::os::fd::AsFd;
use wayland_client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_keyboard, wl_pointer::Axis, wl_registry, wl_seat},
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
};
use wayland_protocols_plasma::{
    fake_input::client::org_kde_kwin_fake_input::{self, OrgKdeKwinFakeInput},
    keystate::client::org_kde_kwin_keystate::{self, OrgKdeKwinKeystate},
};

pub(super) const LEFT_CTRL: u32 = 29;
pub(super) const LEFT_SHIFT: u32 = 42;
pub(super) const RIGHT_ALT: u32 = 100;
/// Longer than this, a text is pasted: as keys it would take long to appear.
pub(super) const LONGEST_AS_KEYS: usize = 400;

#[derive(Default)]
struct State {
    keymap: Option<Keymap>,
    caps_lock: bool,
}

pub struct Hand {
    connection: Connection,
    queue: EventQueue<State>,
    input: OrgKdeKwinFakeInput,
    state: State,
}

impl Hand {
    /// `None` when KWin does not let this program use them.
    pub fn new() -> Option<Self> {
        let connection = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
        let q = queue.handle();
        let input: OrgKdeKwinFakeInput = globals.bind(&q, 5..=5, ()).ok()?;
        input.authenticate("Skydive Linux".into(), "Does what the person asks for".into());
        if let Ok(seat) = globals.bind::<wl_seat::WlSeat, _, _>(&q, 1..=1, ()) {
            seat.get_keyboard(&q, ());
        }
        if let Ok(locks) = globals.bind::<OrgKdeKwinKeystate, _, _>(&q, 1..=1, ()) {
            locks.fetchStates();
        }
        let mut state = State::default();
        // What the seat has, then the map of its keys.
        for _ in 0..2 {
            queue.roundtrip(&mut state).ok()?;
        }
        Some(Self { connection, queue, input, state })
    }

    /// Whatever changed since: another layout, Caps Lock.
    fn sync(&mut self) -> Result<(), String> {
        self.queue.roundtrip(&mut self.state).map(|_| ()).map_err(|e| format!("Lost the connection to the compositor: {e}"))
    }

    fn flush(&self) -> Result<(), String> {
        self.connection.flush().map_err(|e| format!("Lost the connection to the compositor: {e}"))
    }

    pub fn go(&self, x: f64, y: f64) -> Result<(), String> {
        self.input.pointer_motion_absolute(x, y);
        self.flush()
    }

    pub fn button(&self, code: i32, down: bool) -> Result<(), String> {
        self.input.button(code as u32, down as u32);
        self.flush()
    }

    /// In clicks of the wheel.
    pub fn scroll(&self, dx: i32, dy: i32) -> Result<(), String> {
        if dy != 0 {
            self.input.axis(Axis::VerticalScroll as u32, dy as f64 * 15.0);
        }
        if dx != 0 {
            self.input.axis(Axis::HorizontalScroll as u32, dx as f64 * 15.0);
        }
        self.flush()
    }

    fn keys(&self, keys: &[u32]) -> Result<(), String> {
        for key in keys {
            self.input.keyboard_key(*key, 1);
        }
        for key in keys.iter().rev() {
            self.input.keyboard_key(*key, 0);
        }
        self.flush()
    }

    /// Keys held together: `["ctrl", "l"]`.
    pub fn press(&mut self, names: &[String], layout: u32) -> Result<(), String> {
        self.sync()?;
        let mut keys = Vec::new();
        for name in names {
            let mut letters = name.trim().chars();
            let stroke = match (letters.next(), letters.next()) {
                (Some(letter), None) => {
                    let letter = if names.len() > 1 { letter.to_ascii_lowercase() } else { letter };
                    self.state.keymap.as_ref().and_then(|m| m.stroke(letter, layout, true))
                }
                _ => None,
            };
            let stroke = stroke
                .or_else(|| super::keys::evdev_keycode(name).map(|key| Stroke { key: key as u32, shift: false, level3: false }))
                .ok_or_else(|| format!("There is no such key on the keyboard: {name}"))?;
            push(&mut keys, stroke);
        }
        self.keys(&keys)
    }

    /// The strokes that write a text, or `None` when it must be pasted.
    pub fn strokes(&mut self, text: &str, layout: u32) -> Result<Option<Vec<Vec<u32>>>, String> {
        self.sync()?;
        // A new line sent as a key could send a message; with Caps Lock on the text would come out the other way round.
        if self.state.caps_lock || text.chars().count() > LONGEST_AS_KEYS || text.chars().any(char::is_control) {
            return Ok(None);
        }
        let Some(map) = &self.state.keymap else { return Ok(None) };
        Ok(text
            .chars()
            .map(|c| {
                map.stroke(c, layout, false).map(|s| {
                    let mut keys = Vec::new();
                    push(&mut keys, s);
                    keys
                })
            })
            .collect())
    }

    pub fn strike(&self, keys: &[u32]) -> Result<(), String> {
        self.keys(keys)
    }

    pub fn paste(&mut self, terminal: bool, layout: u32) -> Result<(), String> {
        self.sync()?;
        let v = self.state.keymap.as_ref().and_then(|m| m.stroke('v', layout, true)).map_or(47, |s| s.key);
        if terminal { self.keys(&[LEFT_CTRL, LEFT_SHIFT, v]) } else { self.keys(&[LEFT_CTRL, v]) }
    }
}

pub(super) fn push(keys: &mut Vec<u32>, stroke: Stroke) {
    let wanted = [(stroke.shift, LEFT_SHIFT), (stroke.level3, RIGHT_ALT), (true, stroke.key)];
    for (_, key) in wanted.into_iter().filter(|(on, _)| *on) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
wayland_client::delegate_noop!(State: ignore wl_seat::WlSeat);

impl Dispatch<OrgKdeKwinFakeInput, ()> for State {
    fn event(_: &mut Self, _: &OrgKdeKwinFakeInput, _: org_kde_kwin_fake_input::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<OrgKdeKwinKeystate, ()> for State {
    fn event(state: &mut Self, _: &OrgKdeKwinKeystate, event: org_kde_kwin_keystate::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let org_kde_kwin_keystate::Event::StateChanged { key, state: now } = event {
            // The numbers of the protocol: `capslock` and `locked`.
            if key == 0 {
                state.caps_lock = now == 2;
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(state: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } = event else { return };
        if let Some(map) = read_keymap(fd, size as usize).as_deref().and_then(Keymap::parse) {
            state.keymap = Some(map);
        }
    }
}

/// The keys of the person as the compositor tells every program.
pub(super) fn keymap_of_person() -> Option<Keymap> {
    let connection = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
    let handle = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ()).ok()?;
    let mut state = State::default();
    seat.get_keyboard(&handle, ());
    // Twice: a compositor may answer the first question before it has read the second.
    for _ in 0..2 {
        queue.roundtrip(&mut state).ok()?;
    }
    state.keymap
}

pub(super) fn read_keymap(fd: impl AsFd, size: usize) -> Option<String> {
    use std::os::unix::fs::FileExt;
    let file = std::fs::File::from(fd.as_fd().try_clone_to_owned().ok()?);
    let mut bytes = vec![0; size];
    // By its place: the file is shared with every other program that got it.
    file.read_exact_at(&mut bytes, 0).ok()?;
    String::from_utf8(bytes).ok()
}
