mod clipboard;
mod hand;
mod keymap;
pub mod keys;
pub mod kwin;
pub mod plain;
pub mod shortcuts;
pub mod wayland;
pub mod wlr;
pub mod x11;

use crate::{access, commands::norm};
use gio::prelude::*;
use kwin::{Cover, Curtain, Kwin};
use plain::Plain;
use std::{
    process::Command,
    sync::{Arc, RwLock},
};
use wayland::{CapturedFrame, TokenCallback, WaylandPortal};

/// How the desktop is reached: KWin itself on Plasma; X11, or the protocols of wlroots, where there are any; and the portal, which asks
/// the person first, on GNOME.
#[derive(Clone)]
enum Way {
    Kwin(Kwin),
    Plain(Plain),
    Portal(WaylandPortal),
}

/// Whether the session is on Wayland, whatever the windows of this program are on.
pub fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var("XDG_SESSION_TYPE").unwrap_or_default().eq_ignore_ascii_case("wayland")
}

pub fn is_desktop(name: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_uppercase().contains(name)
}

const UNSEEN: &str = "[This window has a password field. This desktop does not tell where it is, so the picture is blacked out. The user must enter the password; look again once the field is gone.]\n";

/// Without it a password would be in the picture like anything else, so nothing is looked at or typed.
async fn knows_passwords() -> Result<(), String> {
    if tokio::task::spawn_blocking(access::is_reachable).await.unwrap_or(false) {
        return Ok(());
    }
    Err("The accessibility service does not answer, so password fields cannot be hidden. Restart it with: systemctl --user restart at-spi-dbus-bus. Then start Skydive and your other programs again.".into())
}

/// Whether there is something now that only the person may answer: the lock of the screen, or a password asked for by the desktop
/// itself, which on GNOME and Cinnamon is no window of its own.
pub(crate) async fn may_act(bus: &zbus::Connection) -> Result<(), String> {
    if is_locked(bus).await {
        return Err("The screen is locked.".into());
    }
    if ["GNOME", "CINNAMON", "BUDGIE"].iter().any(|d| is_desktop(d)) && tokio::task::spawn_blocking(access::shell_asks_password).await.unwrap_or(false) {
        return Err("The system is asking for a password. Only you can answer that.".into());
    }
    Ok(())
}

/// Lockers that tell nobody on the bus, as those of Sway and Hyprland. They run only while the screen is locked.
const LOCKERS: [&str; 7] = ["swaylock", "hyprlock", "gtklock", "waylock", "i3lock", "xsecurelock", "slock"];

fn runs_a_locker() -> bool {
    let running = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    running.filter_map(|p| std::fs::read_to_string(p.path().join("comm")).ok()).any(|name| LOCKERS.contains(&name.trim_end()))
}

/// Whether the person has locked the screen. Each desktop has its own name for who knows; nobody is started only to be asked.
pub(crate) async fn is_locked(bus: &zbus::Connection) -> bool {
    if runs_a_locker() {
        return true;
    }
    const KNOW: [(&str, &str); 5] = [
        ("org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver"),
        ("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"),
        ("org.cinnamon.ScreenSaver", "/org/cinnamon/ScreenSaver"),
        ("org.mate.ScreenSaver", "/org/mate/ScreenSaver"),
        ("org.xfce.ScreenSaver", "/org/xfce/ScreenSaver"),
    ];
    for (name, path) in KNOW {
        let there = bus.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &name).await;
        if !there.is_ok_and(|m| m.body().deserialize::<bool>().unwrap_or(false)) {
            continue;
        }
        let asked = tokio::time::timeout(std::time::Duration::from_millis(400), bus.call_method(Some(name), path, Some(name), "GetActive", &())).await;
        if asked.is_ok_and(|m| m.is_ok_and(|m| m.body().deserialize::<bool>().unwrap_or(false))) {
            return true;
        }
    }
    false
}

/// Who gets the keys that are pressed now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Keyboard {
    Window,
    /// What is typed there is a command.
    Terminal,
    /// No window: a launcher, a panel or a question of the system, which may also start whatever is typed.
    Elsewhere,
}

#[derive(Clone)]
pub struct DesktopController {
    way: Way,
    /// The screen the model saw last: left, top, width and height.
    screen: Arc<RwLock<Option<(i32, i32, u32, u32)>>>,
    /// The name of the screen the model chose to work on.
    chosen: Arc<RwLock<Option<String>>>,
}

/// What each desktop calls its own programs. Debian and Fedora do not always agree on the names either.
pub const CALCULATORS: &[&str] = &["org.kde.kcalc", "org.gnome.Calculator", "kcalc", "mate-calc", "galculator", "qalculate-gtk", "io.github.Qalculate.qalculate-qt", "xcalc"];
pub const FILES: &[&str] = &["org.kde.dolphin", "org.gnome.Nautilus", "thunar", "nemo", "caja-browser", "caja", "pcmanfm-qt", "pcmanfm", "io.elementary.files", "com.system76.CosmicFiles"];
pub const BROWSERS: &[&str] = &["firefox-esr", "firefox", "org.mozilla.firefox", "firefox_firefox", "chromium", "chromium-browser", "google-chrome"];
pub const TERMINALS: &[&str] = &["org.kde.konsole", "konsole", "org.gnome.Ptyxis", "org.gnome.Console", "org.gnome.Terminal", "xfce4-terminal", "mate-terminal", "qterminal", "com.system76.CosmicTerm", "Alacritty", "kitty", "foot", "xterm"];
pub const SETTINGS: &[&str] = &["systemsettings", "org.kde.systemsettings", "org.gnome.Settings", "gnome-control-center", "xfce-settings-manager", "cinnamon-settings", "matecc", "lxqt-config", "org.buddiesofbudgie.BudgieControlCenter", "com.system76.CosmicSettings"];
pub const EDITORS: &[&str] = &["org.kde.kwrite", "org.kde.kate", "org.gnome.TextEditor", "org.gnome.gedit", "org.xfce.mousepad", "xed", "org.x.editor", "pluma", "featherpad", "l3afpad", "com.system76.CosmicEdit"];
pub const SCREENSHOTS: &[&str] = &["org.kde.spectacle", "org.gnome.Screenshot", "xfce4-screenshooter", "mate-screenshot", "lximage-qt-screenshot"];

/// The first that is installed. Where the person has chosen a program for these, it is that one.
pub fn first_of(ids: &[&str]) -> Option<gio::AppInfo> {
    let installed = || ids.iter().find_map(|id| gio::DesktopAppInfo::new(&format!("{id}.desktop"))).map(|a| a.upcast());
    let chosen = match ids {
        _ if ids == FILES => gio::AppInfo::default_for_type("inode/directory", false),
        _ if ids == EDITORS => gio::AppInfo::default_for_type("text/plain", false),
        _ => None,
    };
    let is_known = |a: &gio::AppInfo| a.id().is_some_and(|id| ids.iter().any(|i| id.eq_ignore_ascii_case(&format!("{i}.desktop"))));
    chosen.filter(is_known).or_else(installed).or_else(|| (ids == BROWSERS).then(|| gio::AppInfo::default_for_uri_scheme("https")).flatten())
}

/// By the name of its desktop file.
pub fn launch(id: &str) -> Result<(), String> {
    let app = gio::DesktopAppInfo::new(id).ok_or_else(|| format!("App not found: {id}"))?;
    app.launch(&[], gio::AppLaunchContext::NONE).map_err(|e| format!("Could not start the app: {e}"))
}

impl DesktopController {
    pub fn new(restore_token: Option<String>, on_token: TokenCallback) -> Self {
        let way = if let Some(kwin) = Kwin::new() {
            Way::Kwin(kwin)
        } else if !is_wayland() {
            Way::Plain(Plain::new(Box::<x11::X11>::default()))
        } else if let Some(wlr) = wlr::Wlr::new() {
            Way::Plain(Plain::new(Box::new(wlr)))
        } else {
            Way::Portal(WaylandPortal::new(restore_token, on_token))
        };
        Self { way, screen: Arc::default(), chosen: Arc::default() }
    }

    #[cfg(test)]
    pub fn none() -> Self {
        Self { way: Way::Plain(Plain::new(Box::<x11::X11>::default())), screen: Arc::default(), chosen: Arc::default() }
    }

    /// From the 0..1000 of the model to the desktop.
    pub fn place(&self, nx: f64, ny: f64) -> Option<(f64, f64)> {
        let (left, top, w, h) = (*self.screen.read().ok()?)?;
        let (x, y) = keys::denormalize(nx, ny, w, h);
        Some((left as f64 + x, top as f64 + y))
    }

    pub fn name(&self) -> &'static str {
        match &self.way {
            Way::Kwin(_) => "kwin",
            Way::Plain(plain) => plain.name(),
            Way::Portal(_) => "portal",
        }
    }

    pub fn is_wayland(&self) -> bool {
        self.name() != "x11"
    }

    /// The windows of this program get out of the way while the agent looks or acts.
    pub fn set_curtain(&self, curtain: Curtain) {
        match &self.way {
            Way::Kwin(kwin) => kwin.set_curtain(curtain),
            Way::Plain(plain) => plain.set_curtain(curtain),
            Way::Portal(portal) => portal.set_curtain(curtain),
        }
    }

    /// Whether it can act without asking the person first.
    pub fn is_connected(&self) -> bool {
        match &self.way {
            Way::Kwin(_) => true,
            Way::Plain(plain) => plain.is_there(),
            Way::Portal(portal) => portal.is_connected(),
        }
    }

    pub async fn connect_portal(&self) -> Result<(), String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.desktop().await.map(drop),
            Way::Plain(plain) => plain.desktop().await.map(drop),
            Way::Portal(portal) => portal.connect().await,
        }
    }

    pub async fn reset_portal(&self) -> Result<(), String> {
        match &self.way {
            Way::Portal(portal) => portal.reset().await,
            _ => Ok(()),
        }
    }

    async fn desktop(&self) -> Result<kwin::Desktop, String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.desktop().await,
            Way::Plain(plain) => plain.desktop().await,
            Way::Portal(_) => Err("On GNOME you choose the screen: reset the sharing in Settings and share the other screen.".into()),
        }
    }

    /// A place on the main screen, when the desktop tells which that is.
    pub async fn main_screen(&self) -> Option<(f64, f64)> {
        self.desktop().await.ok()?.main_screen().map(|s| (s.frame.0 + 1.0, s.frame.1 + 1.0))
    }

    /// Every request begins where the person is working.
    pub fn choose_no_screen(&self) {
        *self.chosen.write().unwrap() = None;
    }

    fn chosen(&self) -> Option<String> {
        self.chosen.read().unwrap().clone()
    }

    async fn to_screen(&self, window: &kwin::Window, screen: &kwin::Screen) -> Result<(), String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.window_work("toScreen", serde_json::json!({"id": window.id, "screen": screen.name})).await,
            Way::Plain(plain) => plain.to_screen(window.clone(), screen.clone()).await,
            Way::Portal(_) => Ok(()),
        }
    }

    /// From now on it looks and acts on this one, counted from the left, and what it opens goes there.
    pub async fn use_screen(&self, number: usize, with_window: bool) -> Result<String, String> {
        let desktop = self.desktop().await?;
        let all = desktop.in_order();
        let screen = *number.checked_sub(1).and_then(|i| all.get(i)).ok_or_else(|| format!("There are {} screens.", all.len()))?;
        let mut done = format!("Now on screen {number}.");
        if with_window {
            let front = desktop.front().ok_or("There is no window to move.")?;
            self.to_screen(front, screen).await?;
            done = format!("Moved \"{}\" to screen {number}.", front.title);
        } else if let Some(window) = desktop.front_on(screen).filter(|w| !w.focused) {
            // What is typed goes to the window with the keyboard.
            match &self.way {
                Way::Kwin(kwin) => kwin.window_work("activate", serde_json::json!({"id": window.id})).await?,
                Way::Plain(plain) => plain.activate(window.clone()).await?,
                Way::Portal(_) => {}
            }
        }
        *self.chosen.write().unwrap() = Some(screen.name.clone());
        Ok(done)
    }

    /// The window in front, before something is opened that belongs on the chosen screen.
    pub async fn before_opening(&self) -> Option<String> {
        self.chosen()?;
        Some(self.desktop().await.ok()?.front().map(|w| w.id.clone()).unwrap_or_default())
    }

    /// What came to the front since then is taken to the chosen screen. It may take a while to appear.
    pub async fn bring_opened(&self, before: Option<String>) {
        let Some((before, name)) = before.zip(self.chosen()) else { return };
        for _ in 0..16 {
            let Ok(desktop) = self.desktop().await else { return };
            if let Some(front) = desktop.front().filter(|w| w.id != before) {
                let is_there = desktop.screen_of(front).is_some_and(|s| s.name == name);
                if let Some(screen) = desktop.screens.iter().find(|s| s.name == name).filter(|_| !is_there) {
                    let _ = self.to_screen(front, screen).await;
                }
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    /// The keys go to the window in front. Once a screen was chosen they must not end up on another, where they are not seen.
    async fn keys_are_seen(&self) -> Result<(), String> {
        let Some(name) = self.chosen() else { return Ok(()) };
        let desktop = self.desktop().await?;
        match desktop.front().filter(|w| w.focused).and_then(|w| desktop.screen_of(w)) {
            Some(screen) if screen.name != name => Err("The keyboard is in a window on another screen. First click the window to type in on this screen, or move it here.".into()),
            _ => Ok(()),
        }
    }

    /// Whether this is a moment to listen and act: the screen is not locked and the system asks for no password.
    pub async fn is_free(&self) -> bool {
        match &self.way {
            Way::Kwin(kwin) => kwin.free_desktop().await.is_ok(),
            Way::Plain(plain) => plain.free_desktop().await.is_ok(),
            Way::Portal(portal) => portal.is_free().await,
        }
    }

    /// The keyboard goes back to the window the person was in.
    pub async fn return_focus(&self) {
        match &self.way {
            Way::Kwin(kwin) => kwin.return_focus().await,
            Way::Plain(plain) => plain.return_focus().await,
            // Our window lets go of it by itself.
            Way::Portal(_) => {}
        }
    }

    /// Something done to the window in front, or to the desktop. Gives the title of the window.
    pub async fn window_work(&self, work: &'static str) -> Result<String, String> {
        match &self.way {
            Way::Kwin(kwin) => {
                let mut with = serde_json::json!({});
                let mut title = String::new();
                if work == "close" {
                    let desktop = kwin.desktop().await?;
                    let front = desktop.front().ok_or("There is no open window.")?;
                    with = serde_json::json!({"id": front.id});
                    title = front.title.clone();
                }
                kwin.window_work(work, with).await.map(|_| title)
            }
            Way::Plain(plain) => plain.window_work(work).await,
            Way::Portal(portal) => {
                // What the keys do on GNOME when nobody changed them.
                let keys = match work {
                    "close" => "alt+f4",
                    "minimize" => "super+h",
                    "maximize" => "super+up",
                    "halfLeft" => "super+left",
                    "halfRight" => "super+right",
                    "showDesktop" => "super+d",
                    "next" => "super+pagedown",
                    "prev" => "super+pageup",
                    "overview" => "super",
                    _ => return Err("This desktop does not have that command.".into()),
                };
                portal.press_keys(&[keys.into()]).await.map(|_| String::new())
            }
        }
    }

    /// Brings the window with these words in its title to the front. Gives its whole title.
    pub async fn bring(&self, words: &str) -> Result<String, String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.bring(words).await,
            Way::Plain(plain) => plain.bring(words).await,
            Way::Portal(_) => Err("This desktop does not tell other programs about its windows.".into()),
        }
    }

    /// The screen, and in words what is in the window in front.
    pub async fn observe(&self, may_ask: bool) -> Result<(CapturedFrame, String, String), String> {
        knows_passwords().await?;
        let chosen = self.chosen();
        let (frame, tree, screens) = match &self.way {
            Way::Kwin(kwin) => kwin.observe(chosen.as_deref()).await?,
            Way::Plain(plain) => plain.observe(chosen.as_deref()).await?,
            Way::Portal(portal) => {
                portal.may_act().await?;
                let frame = portal.capture_frame(may_ask).await?;
                let tree = tokio::task::spawn_blocking(access::inspect_active_ui).await.ok().flatten();
                // On Wayland a program knows only the places inside its own window, and GNOME does not say where that is.
                (frame, tree.map(access::UiTreeSnapshot::without_places), String::new())
            }
        };
        let screen = (frame.logical_x, frame.logical_y, frame.logical_w, frame.logical_h);
        if let Ok(mut seen) = self.screen.write() {
            *seen = Some(screen);
        }
        let (frame, note) = if tree.as_ref().is_some_and(access::UiTreeSnapshot::hides_nowhere) { (frame.blank()?, UNSEEN) } else { (frame, "") };
        let app = tree.as_ref().map(|t| t.app.clone()).unwrap_or_default();
        let words = note.to_owned() + &screens + &tree.map(|t| t.format_compact(Some(screen))).unwrap_or_default();
        Ok((frame, words, app))
    }

    pub async fn move_mouse(&self, nx: f64, ny: f64) -> Result<(), String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.move_mouse(nx, ny).await,
            Way::Plain(plain) => plain.move_mouse(nx, ny).await,
            Way::Portal(portal) => portal.move_mouse(nx, ny).await,
        }
    }

    pub async fn click(&self, nx: f64, ny: f64, button: &str, double: bool) -> Result<(), String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.click(nx, ny, button, double).await,
            Way::Plain(plain) => plain.click(nx, ny, button, double).await,
            Way::Portal(portal) => {
                let _covered = portal.cover(Cover::Through).await;
                portal.click(nx, ny, button, double).await
            }
        }
    }

    pub async fn drag(&self, x1: f64, y1: f64, x2: f64, y2: f64) -> Result<(), String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.drag((x1, y1), (x2, y2)).await,
            Way::Plain(plain) => plain.drag((x1, y1), (x2, y2)).await,
            Way::Portal(portal) => {
                let _covered = portal.cover(Cover::Through).await;
                portal.drag(x1, y1, x2, y2).await
            }
        }
    }

    pub async fn scroll(&self, nx: f64, ny: f64, dx: i32, dy: i32) -> Result<(), String> {
        match &self.way {
            Way::Kwin(kwin) => kwin.scroll(nx, ny, dx, dy).await,
            Way::Plain(plain) => plain.scroll(nx, ny, dx, dy).await,
            Way::Portal(portal) => {
                let _covered = portal.cover(Cover::Through).await;
                portal.scroll(nx, ny, dx, dy).await
            }
        }
    }

    pub async fn press_keys(&self, keys: &[String]) -> Result<(), String> {
        self.keys_are_seen().await?;
        match &self.way {
            Way::Kwin(kwin) => kwin.press_keys(keys).await,
            Way::Plain(plain) => plain.press_keys(keys).await,
            Way::Portal(portal) => portal.press_keys(keys).await,
        }
    }

    pub async fn keyboard(&self, active_app: &str) -> Keyboard {
        let desktop = match &self.way {
            Way::Kwin(kwin) => kwin.desktop().await,
            Way::Plain(plain) => plain.desktop().await,
            // The portal tells nothing of the windows: only the program itself does.
            Way::Portal(_) if keys::is_terminal_app(active_app) => return Keyboard::Terminal,
            Way::Portal(_) => return Keyboard::Window,
        };
        // Who cannot be seen is not taken to be harmless.
        desktop.map_or(Keyboard::Elsewhere, |d| d.keyboard())
    }

    /// `paste`: at once, through the clipboard, which is given back.
    pub async fn type_text(&self, text: &str, active_app: &str, paste: bool) -> Result<(), String> {
        knows_passwords().await?;
        self.keys_are_seen().await?;
        match &self.way {
            Way::Kwin(kwin) => kwin.type_text(text, paste).await,
            Way::Plain(plain) => plain.type_text(text, paste).await,
            Way::Portal(portal) => {
                let tree = tokio::task::spawn_blocking(access::inspect_active_ui).await.ok().flatten();
                if tree.iter().flat_map(|t| &t.elements).any(|e| e.secret && e.focused) {
                    return Err("I do not type in password fields. Enter the password yourself.".into());
                }
                portal.type_text(text, active_app, paste).await
            }
        }
    }

    /// What the program says is under a point of the model's.
    pub fn element_at(&self, nx: f64, ny: f64) -> Option<access::UiElement> {
        match &self.way {
            Way::Kwin(kwin) => kwin.element_at(nx, ny),
            Way::Plain(plain) => plain.element_at(nx, ny),
            Way::Portal(_) => None,
        }
    }

    pub fn open_app(&self, query: &str) -> Result<String, String> {
        let q = norm(query);
        if q.is_empty() {
            return Err("The name of the app is empty.".into());
        }
        // What everybody calls them, for programs that each desktop names otherwise.
        let alias_candidates: &[&str] = match q.as_str() {
            "calculator" | "calc" => CALCULATORS,
            "files" | "file manager" | "dolphin" => FILES,
            "browser" | "web browser" | "firefox" | "web" | "internet" => BROWSERS,
            "chrome" | "google chrome" | "chromium" => {
                &["google-chrome", "chromium", "chromium-browser", "com.google.Chrome"]
            }
            "terminal" | "console" | "konsole" => TERMINALS,
            "settings" | "system settings" => SETTINGS,
            "text editor" | "notepad" | "editor" | "kate" | "kwrite" => EDITORS,
            "spectacle" | "screenshot" => SCREENSHOTS,
            "vscode" | "vs code" | "code" => &["code", "codium"],
            "discord" | "vesktop" => &["vesktop", "discord"],
            _ => &[],
        };

        if let Some(app) = first_of(alias_candidates) {
            app.launch(&[], gio::AppLaunchContext::NONE).map_err(|e| format!("Could not start the app: {e}"))?;
            return Ok(format!("Opened {}.", app.name()));
        }

        // Fuzzy search all installed desktop apps.
        let mut best: Option<(i32, gio::AppInfo)> = None;
        for app in gio::AppInfo::all() {
            if !app.should_show() {
                continue;
            }
            let name = norm(&app.name());
            let id = norm(app.id().as_deref().unwrap_or(""));
            let score = if name == q || id == format!("{q}.desktop") {
                100
            } else if name.starts_with(&q) || id.starts_with(&q) {
                80
            } else if name.contains(&q) || id.contains(&q) {
                60
            } else {
                0
            };
            if score > 0 && best.as_ref().map(|b| score > b.0).unwrap_or(true) {
                best = Some((score, app));
            }
        }

        if let Some((_, app)) = best {
            app.launch(&[], gio::AppLaunchContext::NONE)
                .map_err(|e| format!("Could not start the app: {e}"))?;
            return Ok(format!("Opened {}.", app.name()));
        }

        // Not whatever is on the PATH: "poweroff" is there too. That is for `run_command`, which asks.
        Err(format!("App not found: {query}"))
    }

    pub fn open_url(&self, url: &str) -> Result<String, String> {
        let trimmed = url.trim();
        if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
            return Err("Only http:// and https:// links can be opened.".into());
        }
        browse(trimmed).map_err(|e| format!("Could not open the link: {e}"))?;
        Ok(format!("Opened in the browser: {trimmed}"))
    }
}

/// Opens an address in the browser of the person.
pub fn browse(url: &str) -> std::io::Result<()> {
    Command::new("xdg-open").arg(url).spawn().map(drop)
}
