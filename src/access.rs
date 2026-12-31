//! The AT-SPI client lives in a short-lived child, isolated from GTK's event loop.
// The names the C library gives them.
#![allow(non_upper_case_globals)]

use crate::{
    at::*,
    commands::norm,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    ffi::CStr,
    process::{Command, Stdio},
    ptr::null_mut,
    time::{Duration, Instant},
};

#[repr(C)]
struct AtspiComponent {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct AtspiRect {
    x: gint,
    y: gint,
    width: gint,
    height: gint,
}

unsafe extern "C" {
    fn atspi_accessible_get_component_iface(obj: *mut AtspiAccessible) -> *mut AtspiComponent;
    fn atspi_component_get_extents(
        obj: *mut AtspiComponent,
        ctype: gint,
        error: *mut *mut GError,
    ) -> *mut AtspiRect;
    fn atspi_component_grab_focus(obj: *mut AtspiComponent, error: *mut *mut GError) -> gboolean;
    fn atspi_accessible_clear_cache(obj: *mut AtspiAccessible);
    fn atspi_accessible_get_role_name(
        obj: *mut AtspiAccessible,
        error: *mut *mut GError,
    ) -> *mut gchar;
}

const ATSPI_COORD_TYPE_SCREEN: gint = 0;
const ATSPI_COORD_TYPE_WINDOW: gint = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UiElement {
    pub role: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// A password goes there.
    pub secret: bool,
    pub focused: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UiTreeSnapshot {
    pub app: String,
    pub window: String,
    pub elements: Vec<UiElement>,
    /// The other open windows.
    #[serde(default)]
    pub others: Vec<String>,
}

/// Programs say what they show only when somebody wants to know.
pub async fn wake() {
    let set = async {
        let bus = zbus::Connection::session().await?;
        let body = ("org.a11y.Status", "IsEnabled", zbus::zvariant::Value::from(true));
        bus.call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.freedesktop.DBus.Properties"), "Set", &body).await
    };
    if let Err(e) = set.await {
        eprintln!("accessibility: {e}");
    }
}

impl UiTreeSnapshot {
    /// There is a field for a password, and nobody knows where: then no picture may leave the computer.
    pub fn hides_nowhere(&self) -> bool {
        self.elements.iter().any(|e| e.secret && e.w == 0)
    }

    /// Where nobody knows where the windows are, what a program says of its places means nothing.
    pub fn without_places(mut self) -> Self {
        for e in &mut self.elements {
            (e.x, e.y, e.w, e.h) = (0, 0, 0, 0);
        }
        self
    }

    /// For the model, in the 0..1000 of the screen it sees, when that screen is known.
    pub fn format_compact(&self, screen: Option<(i32, i32, u32, u32)>) -> String {
        if self.app.is_empty() && self.elements.is_empty() && self.others.is_empty() {
            return String::new();
        }
        let mut out = format!("Active app: {} | Window: {}\n", self.app, self.window);
        for el in &self.elements {
            let (x, y) = (el.x + el.w / 2, el.y + el.h / 2);
            let place = match screen {
                _ if el.w == 0 => "place: see the picture".into(),
                Some((left, top, w, h)) if w > 0 && h > 0 => {
                    let at = |v: i32, from: i32, size: u32| (v - from) as f64 * 1000.0 / size as f64;
                    let (x, y) = (at(x, left, w), at(y, top, h));
                    if !(0.0..=1000.0).contains(&x) || !(0.0..=1000.0).contains(&y) {
                        continue;
                    }
                    format!("{x:.0},{y:.0}")
                }
                _ => format!("{x}px,{y}px"),
            };
            let note = if el.secret { " (password field)" } else if el.focused { " (focused)" } else { "" };
            out.push_str(&format!("- [{}] \"{}\" @ {place}{note}\n", el.role, el.name));
        }
        if !self.others.is_empty() {
            out.push_str(&format!("Other open windows: {}\n", self.others.join(" · ")));
        }
        out
    }
}

pub fn inspect_active_ui() -> Option<UiTreeSnapshot> {
    run_inspector(&[])
}

/// The window of a program. On Wayland a program only knows the places inside its own window: `origin` is where that begins.
pub fn inspect(pid: i32, title: &str, origin: Option<(i32, i32)>) -> Option<UiTreeSnapshot> {
    let mut args = vec![pid.to_string(), title.to_owned()];
    if let Some((x, y)) = origin {
        args.extend([x.to_string(), y.to_string()]);
    }
    run_inspector(&args)
}

/// Presses what `inspect` found, without the mouse of the person.
pub fn press(pid: i32, title: &str, origin: Option<(i32, i32)>, element: &UiElement) -> bool {
    let Ok(element) = serde_json::to_string(element) else { return false };
    let (x, y) = origin.map(|(x, y)| (x.to_string(), y.to_string())).unwrap_or_default();
    run_inspector(&[pid.to_string(), title.to_owned(), x, y, element]) == Some(true)
}

/// Whether the bus the programs tell of themselves on answers. It may be gone while the desktop still names it, and then nothing
/// tells a password field from any other.
pub fn is_reachable() -> bool {
    let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .and_then(|bus| bus.call_sync(Some("org.a11y.Bus"), "/org/a11y/bus", "org.a11y.Bus", "GetAddress", None, None, gio::DBusCallFlags::NONE, 2000, gio::Cancellable::NONE))
        .ok()
        .and_then(|told| told.child_value(0).get::<String>())
        .is_some_and(|address| gio::DBusConnection::for_address_sync(&address, flags, None, gio::Cancellable::NONE).is_ok())
}

/// The desktop itself asks for a password: an authentication, a Wi-Fi key or a keyring, drawn by the shell and not in a window.
pub fn shell_asks_password() -> bool {
    run_inspector(&["prompt".into()]) == Some(true)
}

unsafe fn find_prompt() -> bool {
    atspi_init();
    atspi_set_timeout(250, 500);
    let root = atspi_get_desktop(0);
    if root.is_null() {
        return false;
    }
    let apps = (0..atspi_accessible_get_child_count(root, null_mut()).clamp(0, 60)).map(|i| atspi_accessible_get_child_at_index(root, i, null_mut()));
    let (mut stack, mut silent) = (Vec::new(), Vec::new());
    for app in apps.filter(|app| !app.is_null()) {
        match name_at_once(app) {
            Some(name) if is_shell(&name) => stack.push(app),
            Some(_) => {}
            None => silent.push(app),
        }
    }
    let start = Instant::now();
    // The shell itself may be the one that is busy.
    if stack.is_empty() {
        let patient = |app: &*mut AtspiAccessible| start.elapsed() < Duration::from_millis(1500) && is_shell(&read_c_string(atspi_accessible_get_name(*app, null_mut())));
        stack.extend(silent.into_iter().find(patient));
    }
    let start = Instant::now();
    let shells = stack.len();
    let mut seen = 0;
    while let Some(node) = stack.pop() {
        seen += 1;
        if seen > 3000 || start.elapsed() > Duration::from_millis(1500) {
            break;
        }
        let states = atspi_accessible_get_state_set(node);
        // The program itself is nowhere; what is in it is shown or not.
        if seen > shells && (states.is_null() || atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_SHOWING) == 0) {
            continue;
        }
        if atspi_accessible_get_role(node, null_mut()) == AtspiRole_ATSPI_ROLE_PASSWORD_TEXT {
            return true;
        }
        let children = (0..atspi_accessible_get_child_count(node, null_mut()).clamp(0, 400)).map(|i| atspi_accessible_get_child_at_index(node, i, null_mut()));
        stack.extend(children.filter(|c| !c.is_null()));
    }
    false
}

/// The name of a program, or nothing when it does not answer at once. Of one that hangs libatspi waits half a second for each
/// question, and a few of those would use up the time before the one that is wanted has its turn.
unsafe fn name_at_once(app: *mut AtspiAccessible) -> Option<String> {
    atspi_set_timeout(80, 0);
    let name = read_c_string(atspi_accessible_get_name(app, null_mut()));
    atspi_set_timeout(250, 500);
    Some(name).filter(|n| !n.is_empty())
}

/// Whether a field of this name is for what nobody else may read.
fn names_a_secret(name: &str) -> bool {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    let is_search = has(&["search", "filter", "find", "søg"]);
    !is_search
        && (has(&["password", "passwd", "passphrase", "passcode", "adgangskode", "kodeord", "passwort", "lösenord", "contraseña", "mot de passe", "şifre", "parola", "security code", "api key", "secret key", "private key", "recovery key"])
            || name.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "pin" | "cvv" | "cvc")))
}

/// The panels and the desktop itself, which say at all times that they are in front.
fn is_shell(app: &str) -> bool {
    matches!(app, "gnome-shell" | "cinnamon" | "Cinnamon" | "budgie-wm" | "xfwm4")
}

fn run_inspector<T: serde::de::DeserializeOwned>(args: &[String]) -> Option<T> {
    let exe = std::env::current_exe().ok()?;
    let output = Command::new("timeout")
        .args(["4s"])
        .arg(exe)
        .arg("--inspect-ui")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

pub fn inspect_worker(args: &[String]) {
    if args.first().is_some_and(|a| a == "prompt") {
        return println!("{}", unsafe { find_prompt() });
    }
    let number = |i: usize| args.get(i).and_then(|a| a.parse::<i32>().ok());
    let wanted = number(0).map(|pid| (pid, args.get(1).cloned().unwrap_or_default()));
    let origin = number(2).zip(number(3));
    let press = args.get(4).and_then(|a| serde_json::from_str::<UiElement>(a).ok());
    let is_pressing = press.is_some();
    if let Some((snap, pressed)) = unsafe { inspect_tree(wanted, origin, press) } {
        if is_pressing {
            return println!("{pressed}");
        }
        if let Ok(text) = serde_json::to_string(&snap) {
            println!("{text}");
        }
    }
}

unsafe fn read_c_string(p: *const gchar) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// Presses it as a screen reader would. False when it cannot be, and the mouse has to.
unsafe fn press_node(node: *mut AtspiAccessible, role: AtspiRole) -> bool {
    let is_field = role == AtspiRole_ATSPI_ROLE_ENTRY || role == AtspiRole_ATSPI_ROLE_TEXT;
    if is_field && !atspi_accessible_get_editable_text_iface(node).is_null() {
        // With words in it, where the mouse puts the caret counts.
        let text = atspi_accessible_get_text_iface(node);
        let comp = atspi_accessible_get_component_iface(node);
        if text.is_null() || comp.is_null() || atspi_text_get_character_count(text, null_mut()) != 0 || atspi_component_grab_focus(comp, null_mut()) == 0 {
            return false;
        }
        std::thread::sleep(Duration::from_millis(60));
        atspi_accessible_clear_cache(node);
        let states = atspi_accessible_get_state_set(node);
        return !states.is_null() && atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_FOCUSED) != 0;
    }
    let is_pressed = matches!(
        role,
        AtspiRole_ATSPI_ROLE_PUSH_BUTTON
            | AtspiRole_ATSPI_ROLE_TOGGLE_BUTTON
            | AtspiRole_ATSPI_ROLE_RADIO_BUTTON
            | AtspiRole_ATSPI_ROLE_CHECK_BOX
            | AtspiRole_ATSPI_ROLE_LINK
            | AtspiRole_ATSPI_ROLE_MENU_ITEM
            | AtspiRole_ATSPI_ROLE_PAGE_TAB
    );
    let action = atspi_accessible_get_action_iface(node);
    if !is_pressed || action.is_null() {
        return false;
    }
    let names: Vec<_> = (0..atspi_action_get_n_actions(action, null_mut()).min(8)).map(|i| read_c_string(atspi_action_get_action_name(action, i, null_mut())).to_lowercase()).collect();
    let Some(index) = ["press", "click", "activate", "jump", "toggle", "check", "uncheck", "select", "switch"].iter().find_map(|w| names.iter().position(|n| n == w)) else { return false };
    let mut error: *mut GError = null_mut();
    let done = atspi_action_do_action(action, index as i32, &mut error) != 0;
    // A button that opens a question may answer only once that is closed: it was pressed all the same.
    done || (!error.is_null() && { let why = read_c_string((*error).message).to_lowercase(); why.contains("timeout") || why.contains("timed out") || why.contains("did not receive a reply") })
}

/// `press`: only that one is looked for, and pressed.
unsafe fn inspect_tree(wanted: Option<(i32, String)>, origin: Option<(i32, i32)>, press: Option<UiElement>) -> Option<(UiTreeSnapshot, bool)> {
    if atspi_init() != 0 {
        // libatspi returns 0 on fresh init, 1 if already initialized, 2 on failure
    }
    atspi_set_timeout(250, 500);
    let root = atspi_get_desktop(0);
    if root.is_null() {
        return None;
    }
    let start = Instant::now();
    let app_count = atspi_accessible_get_child_count(root, null_mut()).max(0).min(60);
    let mut active_app = String::new();
    let mut active_window = String::new();
    let mut active_win_node: *mut AtspiAccessible = null_mut();
    let mut fallback_app = String::new();
    let mut fallback_window = String::new();
    let mut fallback_win_node: *mut AtspiAccessible = null_mut();
    let mut fallback_is_shell = false;

    // Those that do not answer at once are asked again after the others, with more patience.
    let mut apps: VecDeque<_> = (0..app_count).map(|i| (atspi_accessible_get_child_at_index(root, i, null_mut()), false)).collect();
    while let Some((app_node, again)) = apps.pop_front() {
        if start.elapsed() > Duration::from_millis(1500) {
            break;
        }
        if app_node.is_null() {
            continue;
        }
        // The bus knows whose it is. Every question to a program that hangs costs a quarter of a second, so others are not asked.
        if let Some((pid, _)) = &wanted {
            if atspi_accessible_get_process_id(app_node, null_mut()) as i32 != *pid {
                continue;
            }
        }
        let app_name = if again { read_c_string(atspi_accessible_get_name(app_node, null_mut())) } else { name_at_once(app_node).unwrap_or_default() };
        if app_name.is_empty() && !again {
            apps.push_back((app_node, true));
        }
        if norm(&app_name) == "skydive linux" || app_name.is_empty() {
            continue;
        }
        let win_count = atspi_accessible_get_child_count(app_node, null_mut())
            .max(0)
            .min(20);
        for w in 0..win_count {
            let win_node = atspi_accessible_get_child_at_index(app_node, w, null_mut());
            if win_node.is_null() {
                continue;
            }
            let states = atspi_accessible_get_state_set(win_node);
            if states.is_null()
                || atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_SHOWING) == 0
            {
                continue;
            }
            let title = read_c_string(atspi_accessible_get_name(win_node, null_mut()));
            let is_wanted = wanted.as_ref().is_some_and(|(_, t)| !t.is_empty() && title == *t);
            let is_shell = is_shell(&app_name);
            if is_wanted || (!is_shell && atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_ACTIVE) != 0) {
                active_app = app_name.clone();
                active_window = title;
                active_win_node = win_node;
                break;
            }
            // Of a shell only when there is nothing else.
            if (fallback_win_node.is_null() && !title.is_empty()) || (!is_shell && !title.is_empty() && fallback_is_shell) {
                fallback_is_shell = is_shell;
                fallback_app = app_name.clone();
                fallback_window = title;
                fallback_win_node = win_node;
            }
        }
        if !active_win_node.is_null() {
            break;
        }
    }

    let (target_app, target_window, start_node) = if !active_win_node.is_null() {
        (active_app, active_window, active_win_node)
    } else if !fallback_win_node.is_null() {
        (fallback_app, fallback_window, fallback_win_node)
    } else {
        return None;
    };

    let mut elements = Vec::new();
    let mut pressed = false;
    let start = Instant::now();
    let mut stack = vec![start_node];
    let mut seen = 0usize;
    while let Some(node) = stack.pop() {
        seen += 1;
        if seen > 1500 || elements.len() >= 120 || start.elapsed() > Duration::from_millis(1500) {
            break;
        }
        if node.is_null() {
            continue;
        }
        let states = atspi_accessible_get_state_set(node);
        if states.is_null()
            || atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_SHOWING) == 0
        {
            continue;
        }
        let role = atspi_accessible_get_role(node, null_mut());
        let name = read_c_string(atspi_accessible_get_name(node, null_mut()));
        // "Show the password" makes an ordinary field of it: then only its name tells.
        let is_line = matches!(role, AtspiRole_ATSPI_ROLE_ENTRY | AtspiRole_ATSPI_ROLE_TEXT) && atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_MULTI_LINE) == 0;
        let secret = role == AtspiRole_ATSPI_ROLE_PASSWORD_TEXT || (is_line && names_a_secret(&name));
        let interesting = secret || matches!(
            role,
            AtspiRole_ATSPI_ROLE_PUSH_BUTTON
                | AtspiRole_ATSPI_ROLE_TOGGLE_BUTTON
                | AtspiRole_ATSPI_ROLE_RADIO_BUTTON
                | AtspiRole_ATSPI_ROLE_CHECK_BOX
                | AtspiRole_ATSPI_ROLE_ENTRY
                | AtspiRole_ATSPI_ROLE_TEXT
                | AtspiRole_ATSPI_ROLE_LINK
                | AtspiRole_ATSPI_ROLE_MENU_ITEM
                | AtspiRole_ATSPI_ROLE_PAGE_TAB
                | AtspiRole_ATSPI_ROLE_COMBO_BOX
                | AtspiRole_ATSPI_ROLE_LIST_ITEM
                | AtspiRole_ATSPI_ROLE_DOCUMENT_WEB
        );
        let focused = atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_FOCUSED) != 0;
        if interesting && (secret || focused || !name.trim().is_empty()) {
            let comp = atspi_accessible_get_component_iface(node);
            if !comp.is_null() {
                let kind = if origin.is_some() { ATSPI_COORD_TYPE_WINDOW } else { ATSPI_COORD_TYPE_SCREEN };
                let rect_ptr = atspi_component_get_extents(comp, kind, null_mut());
                if !rect_ptr.is_null() {
                    let rect = *rect_ptr;
                    if rect.width > 4 && rect.height > 4 && rect.width < 10000 && rect.height < 10000
                    {
                        let role_name =
                            read_c_string(atspi_accessible_get_role_name(node, null_mut()));
                        let element = UiElement {
                            role: role_name,
                            name: name.chars().take(80).collect(),
                            x: rect.x + origin.map_or(0, |o| o.0),
                            y: rect.y + origin.map_or(0, |o| o.1),
                            w: rect.width,
                            h: rect.height,
                            secret,
                            focused,
                        };
                        if let Some(p) = &press {
                            let is_it = (&p.role, &p.name, p.x, p.y, p.w, p.h) == (&element.role, &element.name, element.x, element.y, element.w, element.h);
                            if is_it && !secret && atspi_state_set_contains(states, AtspiStateType_ATSPI_STATE_ENABLED) != 0 {
                                pressed = press_node(node, role);
                                break;
                            }
                        }
                        elements.push(element);
                    }
                }
            }
        }
        let count = atspi_accessible_get_child_count(node, null_mut());
        if count > 0 && count < 200 && stack.len() + (count as usize) < 600 {
            for i in (0..count).rev() {
                let child = atspi_accessible_get_child_at_index(node, i, null_mut());
                if !child.is_null() {
                    stack.push(child);
                }
            }
        }
    }

    Some((UiTreeSnapshot { others: Vec::new(), app: target_app, window: target_window, elements }, pressed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_that_is_shown_is_known_by_its_name() {
        for name in ["Password", "Confirm password", "Adgangskode", "ADGANGSKODE (igen)", "Mot de passe", "PIN", "Card CVV", "OpenAI API key"] {
            assert!(names_a_secret(name), "{name}");
        }
        for name in ["", "E-mail", "Shipping address", "Opinion", "Search passwords", "Søg i adgangskoder", "Message"] {
            assert!(!names_a_secret(name), "{name}");
        }
    }

    #[test]
    fn a_password_nobody_can_place_takes_the_whole_picture() {
        let field = |secret| UiElement { role: "text".into(), name: "Code".into(), x: 10, y: 10, w: 80, h: 30, secret, focused: false };
        let tree = |secret| UiTreeSnapshot { app: "a".into(), window: "b".into(), elements: vec![field(secret)], others: Vec::new() };
        assert!(!tree(true).hides_nowhere());
        assert!(tree(true).without_places().hides_nowhere());
        assert!(!tree(false).without_places().hides_nowhere());
    }
}
