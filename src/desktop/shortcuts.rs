//! The global shortcut. On Plasma through KGlobalAccel, which asks nothing and says when the keys are let go; on X11 the keys are taken
//! from the server; Sway and Hyprland are told to start `skydive-linux --talk`; elsewhere it is the portal, or the settings of GNOME.
use super::{wlr, x11};
use futures::StreamExt;
use gio::prelude::*;
use std::{collections::HashMap, os::fd::AsRawFd, time::Duration};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use zbus::{
    zvariant::{OwnedObjectPath, OwnedValue, Value},
    Connection, MatchRule, MessageStream,
};

const SERVICE: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";

const ACCEL: &str = "org.kde.kglobalaccel";
const COMPONENT: &str = "io.github.skydive_linux";
const TALK: &str = "talk";
const STOP: &str = "stop";
/// `Qt::Key_Escape`.
const ESCAPE: i32 = 0x0100_0000;

#[derive(Clone, Debug, PartialEq)]
pub enum ShortcutEvent {
    Pressed,
    Released,
    Escape,
    /// Another program has these keys, or nobody here can listen to them.
    Refused(String),
}

enum Order {
    Keys(String),
    Escape(bool),
}

#[derive(Clone)]
pub struct Shortcuts(UnboundedSender<Order>);

impl Shortcuts {
    pub fn spawn(tx: UnboundedSender<ShortcutEvent>, keys: String) -> Self {
        let (orders, receiver) = unbounded_channel();
        let _ = std::thread::Builder::new().name("global-shortcuts".into()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async {
                let done = if super::is_desktop("KDE") {
                    run_plasma(&tx, receiver, keys).await.map_err(|e| e.to_string())
                } else if !super::is_wayland() {
                    run_x11(&tx, receiver, keys).await
                } else if wlr::is_sway() || wlr::is_hyprland() {
                    run_told(&tx, receiver, keys).await
                } else if let Err(e) = run_portal(&tx, &keys).await {
                    eprintln!("shortcut portal: {e}");
                    run_gnome(&tx, receiver, keys).await
                } else {
                    Ok(())
                };
                if let Err(e) = done {
                    let _ = tx.send(ShortcutEvent::Refused(e));
                }
            });
        });
        Self(orders)
    }

    pub fn set(&self, keys: &str) {
        let _ = self.0.send(Order::Keys(keys.to_owned()));
    }

    /// Esc is taken from the programs only while there is something to stop.
    pub fn take_escape(&self, on: bool) {
        let _ = self.0.send(Order::Escape(on));
    }
}

/// "CTRL+ALT+space" as Qt counts it.
pub fn qt_key(keys: &str) -> Option<i32> {
    let mut number = 0;
    let mut parts = keys.split('+').map(str::trim).peekable();
    while let Some(part) = parts.next() {
        let lower = part.to_ascii_lowercase();
        if parts.peek().is_some() {
            number |= match lower.as_str() {
                "ctrl" | "control" => 0x0400_0000,
                "shift" => 0x0200_0000,
                "alt" => 0x0800_0000,
                "meta" | "super" | "logo" => 0x1000_0000,
                _ => return None,
            };
            continue;
        }
        let mut letters = part.chars();
        number |= match (letters.next()?, letters.next()) {
            (c, None) => c.to_uppercase().next()? as i32,
            _ if lower == "space" => 0x20,
            _ if lower.starts_with('f') => 0x0100_0030 + lower[1..].parse::<i32>().ok().filter(|n| (1..=24).contains(n))? - 1,
            _ => match lower.as_str() {
                "escape" => ESCAPE,
                "tab" => 0x0100_0001,
                "backspace" => 0x0100_0003,
                "return" | "enter" => 0x0100_0004,
                "insert" => 0x0100_0006,
                "pause" => 0x0100_0008,
                "print" => 0x0100_0009,
                "home" => 0x0100_0010,
                "end" => 0x0100_0011,
                "pageup" => 0x0100_0016,
                "pagedown" => 0x0100_0017,
                _ => return None,
            },
        };
    }
    (number != 0).then_some(number)
}

/// Up to four keys, one after the other.
type Sequence = (Vec<i32>,);

async fn set_keys(bus: &Connection, action: &[&str; 4], key: i32) -> zbus::Result<bool> {
    let keys: Vec<Sequence> = if key == 0 { Vec::new() } else { vec![(vec![key, 0, 0, 0],)] };
    accel(bus, "doRegister", &(action.to_vec(),)).await?;
    // Present, and these keys rather than the ones of last time.
    let given: Vec<Sequence> = accel(bus, "setShortcutKeys", &(action.to_vec(), keys, 2u32 | 4u32)).await?.body().deserialize()?;
    Ok(key == 0 || given.iter().any(|(k,)| k.first() == Some(&key)))
}

async fn accel<B: serde::Serialize + zbus::zvariant::DynamicType>(bus: &Connection, method: &str, body: &B) -> zbus::Result<zbus::Message> {
    bus.call_method(Some(ACCEL), "/kglobalaccel", Some("org.kde.KGlobalAccel"), method, body).await
}

async fn run_plasma(tx: &UnboundedSender<ShortcutEvent>, mut orders: UnboundedReceiver<Order>, keys: String) -> zbus::Result<()> {
    let bus = Connection::session().await?;
    let talk = [COMPONENT, TALK, "Skydive Linux", "Talk to Skydive"];
    let stop = [COMPONENT, STOP, "Skydive Linux", "Durdur"];
    let rule = MatchRule::builder().msg_type(zbus::message::Type::Signal).interface("org.kde.kglobalaccel.Component")?.build();
    let mut signals = MessageStream::for_match_rule(rule, &bus, None).await?;
    if !set_keys(&bus, &talk, qt_key(&keys).unwrap_or(0)).await? {
        let _ = tx.send(refused(&keys));
    }
    loop {
        tokio::select! {
            order = orders.recv() => match order {
                Some(Order::Keys(keys)) => {
                    if !set_keys(&bus, &talk, qt_key(&keys).unwrap_or(0)).await.unwrap_or(false) {
                        let _ = tx.send(refused(&keys));
                    }
                }
                Some(Order::Escape(true)) => {
                    let _ = set_keys(&bus, &stop, ESCAPE).await;
                }
                Some(Order::Escape(false)) => {
                    let _ = accel(&bus, "unregister", &(COMPONENT, STOP)).await;
                }
                None => {
                    // The keys belong to the programs again.
                    let _ = accel(&bus, "setInactive", &(talk.to_vec(),)).await;
                    return Ok(());
                }
            },
            message = signals.next() => {
                let Some(Ok(message)) = message else { return Ok(()) };
                let Ok((component, action, _)) = message.body().deserialize::<(String, String, i64)>() else { continue };
                if component != COMPONENT {
                    continue;
                }
                let is_press = message.header().member().is_some_and(|m| m.as_str() == "globalShortcutPressed");
                let is_release = message.header().member().is_some_and(|m| m.as_str() == "globalShortcutReleased");
                let event = match action.as_str() {
                    TALK if is_press => ShortcutEvent::Pressed,
                    TALK if is_release => ShortcutEvent::Released,
                    STOP if is_press => ShortcutEvent::Escape,
                    _ => continue,
                };
                let _ = tx.send(event);
            }
        }
    }
}

fn refused(keys: &str) -> ShortcutEvent {
    ShortcutEvent::Refused(format!("The shortcut {keys} cannot be used. Choose another one in Settings."))
}

/// What a person ties to keys where no program can.
fn order(name: &str) -> String {
    let program = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "skydive-linux".into());
    format!("'{program}' --{name}")
}

mod grab {
    use super::x11;
    use x11rb::{
        connection::Connection,
        protocol::{
            xproto::{ConnectionExt as _, GrabMode, KeyButMask, ModMask},
            Event,
        },
        rust_connection::RustConnection,
    };

    /// Caps Lock and Num Lock are on or off, and mean nothing for a shortcut.
    const LOCKS: [u16; 4] = [0, 2, 16, 18];

    #[derive(Clone, Copy, PartialEq)]
    pub struct Taken {
        pub key: u8,
        held: u16,
    }

    pub struct Keys {
        pub x: RustConnection,
        root: u32,
    }

    impl Keys {
        pub fn new() -> Result<Self, String> {
            let (x, number) = RustConnection::connect(None).map_err(|e| e.to_string())?;
            let root = x.setup().roots[number].root;
            Ok(Self { x, root })
        }

        /// `None` when another program has them, or the keyboard does not.
        pub fn take(&self, keys: &str) -> Option<Taken> {
            let (key, held) = x11::grabbed(keys, &self.x)?;
            let taken = Taken { key, held: held.into() };
            let is_ours = LOCKS.iter().all(|lock| {
                let asked = self.x.grab_key(false, self.root, ModMask::from(taken.held | lock), key, GrabMode::ASYNC, GrabMode::ASYNC);
                asked.is_ok_and(|c| c.check().is_ok())
            });
            if !is_ours {
                self.give_back(taken);
            }
            is_ours.then_some(taken)
        }

        pub fn give_back(&self, taken: Taken) {
            for lock in LOCKS {
                let _ = self.x.ungrab_key(taken.key, self.root, ModMask::from(taken.held | lock));
            }
            let _ = self.x.flush();
        }

        pub fn next(&self) -> Result<Option<Event>, String> {
            self.x.poll_for_event().map_err(|e| e.to_string())
        }
    }

    pub fn is_held(taken: Taken, state: KeyButMask) -> bool {
        u16::from(state) & 0xff & !18 == taken.held
    }
}

async fn run_x11(tx: &UnboundedSender<ShortcutEvent>, mut orders: UnboundedReceiver<Order>, mut keys: String) -> Result<(), String> {
    use x11rb::protocol::Event;
    let own = grab::Keys::new()?;
    // Its number stays the same socket: `own` lives longer.
    let socket = unsafe { tokio::io::unix::AsyncFd::register(own.x.stream().as_raw_fd()) }.map_err(|e| e.to_string())?;
    let mut talk = own.take(&keys);
    if talk.is_none() {
        let _ = tx.send(refused(&keys));
    }
    let mut stop: Option<grab::Taken> = None;
    // A key that is held is let go and pressed again at the same instant.
    let mut let_go: Option<u32> = None;
    loop {
        while let Some(event) = own.next()? {
            match event {
                Event::KeyPress(e) if talk.is_some_and(|t| t.key == e.detail && grab::is_held(t, e.state)) => {
                    let_go = None;
                    let _ = tx.send(ShortcutEvent::Pressed);
                }
                Event::KeyPress(e) if stop.is_some_and(|t| t.key == e.detail) => {
                    let _ = tx.send(ShortcutEvent::Escape);
                }
                Event::KeyRelease(e) if talk.is_some_and(|t| t.key == e.detail) => let_go = Some(e.time),
                // Another layout: the same letter may be on another key.
                Event::MappingNotify(_) => {
                    if let Some(old) = talk.take() {
                        own.give_back(old);
                    }
                    talk = own.take(&keys);
                }
                _ => {}
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(12)), if let_go.is_some() => {
                if own.next()?.is_none() {
                    let _ = tx.send(ShortcutEvent::Released);
                }
                let_go = None;
            }
            ready = socket.readable() => ready.map_err(|e| e.to_string())?.clear_ready(),
            order = orders.recv() => match order {
                Some(Order::Keys(new)) => {
                    if let Some(old) = talk.take() {
                        own.give_back(old);
                    }
                    talk = own.take(&new);
                    if talk.is_none() {
                        let _ = tx.send(refused(&new));
                    }
                    keys = new;
                }
                Some(Order::Escape(on)) => {
                    if let Some(old) = stop.take() {
                        own.give_back(old);
                    }
                    stop = if on { own.take("escape") } else { None };
                }
                None => return Ok(()),
            },
        }
    }
}

/// "CTRL+ALT+space" as Sway ("Control+Mod1+space") or Hyprland ("CTRL ALT,space") writes it.
fn as_told(keys: &str, sway: bool) -> Option<String> {
    let mut parts: Vec<&str> = keys.split('+').map(str::trim).collect();
    let key = parts.pop().filter(|k| !k.is_empty())?;
    let key = match key.to_ascii_lowercase().as_str() {
        k @ ("escape" | "return" | "tab" | "print" | "home" | "end" | "insert" | "pause") => k[..1].to_uppercase() + &k[1..],
        "enter" => "Return".into(),
        "backspace" => "BackSpace".into(),
        "pageup" => "Prior".into(),
        "pagedown" => "Next".into(),
        k if k.starts_with('f') && k.len() > 1 => k.to_uppercase(),
        k => k.to_owned(),
    };
    let held = parts.into_iter().map(|p| {
        Some(match (p.to_ascii_lowercase().as_str(), sway) {
            ("ctrl" | "control", true) => "Control",
            ("ctrl" | "control", false) => "CTRL",
            ("shift", true) => "Shift",
            ("shift", false) => "SHIFT",
            ("alt", true) => "Mod1",
            ("alt", false) => "ALT",
            ("meta" | "super" | "logo", true) => "Mod4",
            ("meta" | "super" | "logo", false) => "SUPER",
            _ => return None,
        })
    });
    let held: Vec<&str> = held.collect::<Option<_>>()?;
    Some(if sway { held.into_iter().chain([key.as_str()]).collect::<Vec<_>>().join("+") } else { format!("{},{key}", held.join(" ")) })
}

/// Only for as long as this program runs: the settings of the person are not touched.
fn tie(keys: &str, order: Option<&str>) -> bool {
    let sway = wlr::is_sway();
    let Some(keys) = as_told(keys, sway) else { return false };
    let done = match (sway, order) {
        (true, Some(order)) => std::process::Command::new("swaymsg").args(["-q", "--", &format!("bindsym --no-warn {keys} exec {order}")]).output(),
        (true, None) => std::process::Command::new("swaymsg").args(["-q", "--", &format!("unbindsym {keys}")]).output(),
        (false, Some(order)) => std::process::Command::new("hyprctl").args(["keyword", "bind", &format!("{keys},exec,{order}")]).output(),
        (false, None) => std::process::Command::new("hyprctl").args(["keyword", "unbind", &keys]).output(),
    };
    done.is_ok_and(|o| o.status.success() && (sway || String::from_utf8_lossy(&o.stdout).trim() == "ok"))
}

async fn run_told(tx: &UnboundedSender<ShortcutEvent>, mut orders: UnboundedReceiver<Order>, mut keys: String) -> Result<(), String> {
    if !tie(&keys, Some(&order("talk"))) {
        let _ = tx.send(refused(&keys));
    }
    let mut has_escape = false;
    while let Some(asked) = orders.recv().await {
        match asked {
            Order::Keys(new) => {
                tie(&keys, None);
                if !tie(&new, Some(&order("talk"))) {
                    let _ = tx.send(refused(&new));
                }
                keys = new;
            }
            Order::Escape(on) if on != has_escape => {
                tie("escape", on.then(|| order("stop")).as_deref());
                has_escape = on;
            }
            Order::Escape(_) => {}
        }
    }
    tie(&keys, None);
    if has_escape {
        tie("escape", None);
    }
    Ok(())
}

/// "CTRL+ALT+space" as GTK writes it: "<Control><Alt>space".
fn as_gtk(keys: &str) -> Option<String> {
    let told = as_told(keys, true)?;
    let (held, key) = told.rsplit_once('+').unwrap_or(("", &told));
    let held: String = held.split('+').filter(|h| !h.is_empty()).map(|h| match h { "Mod1" => "<Alt>", "Mod4" => "<Super>", "Shift" => "<Shift>", _ => "<Control>" }).collect();
    Some(held + key)
}

/// GNOME before 48 has no portal for it: it is one of the shortcuts the person sees in the settings, and starts `--talk`.
async fn run_gnome(tx: &UnboundedSender<ShortcutEvent>, mut orders: UnboundedReceiver<Order>, keys: String) -> Result<(), String> {
    const ALL: &str = "org.gnome.settings-daemon.plugins.media-keys";
    const OWN: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/skydive-linux/";
    let by_hand = || format!("This desktop does not let programs set shortcuts. Add this command for {keys} in the keyboard settings: {}", order("talk"));
    let one = format!("{ALL}.custom-keybinding");
    let has = |name: &str| gio::SettingsSchemaSource::default().is_some_and(|s| s.lookup(name, true).is_some());
    if !super::is_desktop("GNOME") || !has(ALL) || !has(&one) {
        return Err(by_hand());
    }
    let set = |keys: &str| -> Option<()> {
        let own = gio::Settings::with_path(&one, OWN);
        own.set_string("name", "Skydive Linux").ok()?;
        own.set_string("command", &order("talk")).ok()?;
        own.set_string("binding", &as_gtk(keys)?).ok()?;
        let all = gio::Settings::new(ALL);
        let mut paths: Vec<String> = all.strv("custom-keybindings").iter().map(|p| p.to_string()).collect();
        if !paths.iter().any(|p| p == OWN) {
            paths.push(OWN.into());
            all.set_strv("custom-keybindings", paths.as_slice()).ok()?;
        }
        gio::Settings::sync();
        Some(())
    };
    set(&keys).ok_or_else(by_hand)?;
    while let Some(asked) = orders.recv().await {
        match asked {
            Order::Keys(new) if set(&new).is_none() => drop(tx.send(refused(&new))),
            _ => {}
        }
    }
    Ok(())
}

async fn run_portal(tx: &UnboundedSender<ShortcutEvent>, keys: &str) -> zbus::Result<()> {
    let bus = Connection::session().await?;
    super::wayland::introduce(&bus).await;
    let rule_resp = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(SERVICE)?
        .interface("org.freedesktop.portal.Request")?
        .member("Response")?
        .build();
    let mut responses = MessageStream::for_match_rule(rule_resp, &bus, None).await?;

    let rule_act = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(SERVICE)?
        .interface(IFACE)?
        .build();
    let mut activated = MessageStream::for_match_rule(rule_act, &bus, None).await?;

    let tok = || format!("skydive_{}", uuid::Uuid::new_v4().simple());
    let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
    let h1 = tok();
    let s1 = tok();
    create_opts.insert("handle_token", Value::from(h1.as_str()));
    create_opts.insert("session_handle_token", Value::from(s1.as_str()));

    let reply = bus
        .call_method(Some(SERVICE), ROOT, Some(IFACE), "CreateSession", &create_opts)
        .await?;
    let req_path: OwnedObjectPath = reply.body().deserialize()?;
    let session_path = wait_session_handle(&mut responses, &req_path).await?;

    let mut about: HashMap<&str, Value<'_>> = HashMap::new();
    about.insert("description", Value::from("Talk to Skydive Linux"));
    about.insert("preferred_trigger", Value::from(keys));
    let shortcuts: Vec<(&str, HashMap<&str, Value<'_>>)> = vec![(TALK, about)];

    let mut bind_opts: HashMap<&str, Value<'_>> = HashMap::new();
    let h2 = tok();
    bind_opts.insert("handle_token", Value::from(h2.as_str()));

    let bind_reply = bus
        .call_method(
            Some(SERVICE),
            ROOT,
            Some(IFACE),
            "BindShortcuts",
            &(&session_path, shortcuts, "", bind_opts),
        )
        .await?;
    let bind_req: OwnedObjectPath = bind_reply.body().deserialize()?;
    // The person may be asked, and take their time.
    match wait_response(&mut responses, &bind_req).await {
        Some((0, _)) => {}
        _ => return Err(zbus::Error::Failure("BindShortcuts".into())),
    }

    while let Some(Ok(msg)) = activated.next().await {
        if let Ok((sess, id, _ts, _opts)) =
            msg.body()
                .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
        {
            if sess != session_path {
                continue;
            }
            let member = msg.header().member().map(|m| m.to_string()).unwrap_or_default();
            match member.as_str() {
                "Activated" if id == TALK => drop(tx.send(ShortcutEvent::Pressed)),
                "Deactivated" if id == TALK => drop(tx.send(ShortcutEvent::Released)),
                _ => {}
            }
        }
    }
    Ok(())
}

async fn wait_response(
    stream: &mut MessageStream,
    expected_path: &OwnedObjectPath,
) -> Option<(u32, HashMap<String, OwnedValue>)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let msg = tokio::time::timeout_at(deadline, stream.next()).await.ok()??.ok()?;
        let header = msg.header();
        if header.path() == Some(expected_path) {
            return msg.body().deserialize().ok();
        }
    }
}

async fn wait_session_handle(
    stream: &mut MessageStream,
    expected_path: &OwnedObjectPath,
) -> zbus::Result<OwnedObjectPath> {
    let (code, mut props) = wait_response(stream, expected_path)
        .await
        .ok_or_else(|| zbus::Error::Failure("no answer from GlobalShortcuts".into()))?;
    if code != 0 {
        return Err(zbus::Error::Failure("GlobalShortcuts was refused".into()));
    }
    let handle_val = props
        .remove("session_handle")
        .ok_or_else(|| zbus::Error::Failure("session_handle is missing".into()))?;
    let handle_str: String = handle_val
        .try_into()
        .map_err(|_| zbus::Error::Failure("invalid session_handle".into()))?;
    OwnedObjectPath::try_from(handle_str)
        .map_err(|_| zbus::Error::Failure("invalid ObjectPath".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_as_others_write_them() {
        assert_eq!(as_told("CTRL+ALT+space", true).as_deref(), Some("Control+Mod1+space"));
        assert_eq!(as_told("CTRL+ALT+space", false).as_deref(), Some("CTRL ALT,space"));
        assert_eq!(as_told("escape", true).as_deref(), Some("Escape"));
        assert_eq!(as_told("escape", false).as_deref(), Some(",Escape"));
        assert_eq!(as_told("Hyper+x", true), None);
        assert_eq!(as_gtk("CTRL+ALT+space").as_deref(), Some("<Control><Alt>space"));
        assert_eq!(as_gtk("Meta+F5").as_deref(), Some("<Super>F5"));
    }

    #[test]
    fn keys_as_qt_counts_them() {
        assert_eq!(qt_key("CTRL+ALT+space"), Some(0x0c00_0020));
        assert_eq!(qt_key("CTRL+SHIFT+v"), Some(0x0600_0056));
        assert_eq!(qt_key("Meta+F5"), Some(0x1100_0034));
        assert_eq!(qt_key("escape"), Some(ESCAPE));
        assert_eq!(qt_key(""), None);
        assert_eq!(qt_key("Hyper+x"), None);
        assert_eq!(qt_key("CTRL+nothing"), None);
    }
}
