//! The desktop through KWin itself: its windows (a script inside it), the mouse and the keys (`hand`), and pictures.
//! Nothing here asks the person for permission each time: the desktop file of the program does, once and for all.
use super::{hand::Hand, keys, wayland::CapturedFrame};
use crate::access::{self, UiTreeSnapshot};
use futures::FutureExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Read,
    os::fd::AsFd,
    path::PathBuf,
    sync::{
        atomic::{AtomicI32, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, Notify, OnceCell};
use zbus::{
    zvariant::{OwnedValue, Value as Variant},
    Connection,
};

const KWIN: &str = "org.kde.KWin";
const PATH: &str = "/io/github/skydive_linux/KWin";
/// D-Bus gives up an answer after 25 s, and KWin then never calls back.
const IDLE: Duration = Duration::from_secs(15);
const PATIENCE: Duration = Duration::from_secs(3);
/// A script that was begun asks for work at once.
const BEGINS: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
pub struct Frame(pub f64, pub f64, pub f64, pub f64);

impl Frame {
    pub fn holds(&self, x: f64, y: f64) -> bool {
        x >= self.0 && y >= self.1 && x < self.0 + self.2 && y < self.1 + self.3
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Window {
    pub id: String,
    pub pid: i32,
    pub title: String,
    pub kind: u8,
    pub app: String,
    #[serde(rename = "wmClass")]
    pub class: String,
    pub frame: Frame,
    pub surface: Frame,
    pub focused: bool,
    pub shown: bool,
    pub x11: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Screen {
    pub name: String,
    pub frame: Frame,
    pub primary: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Desktop {
    pub windows: Vec<Window>,
    pub screens: Vec<Screen>,
    pub pointer: (f64, f64),
}

impl Desktop {
    pub fn front(&self) -> Option<&Window> {
        self.windows.iter().find(|w| w.focused && !w.is_own()).or_else(|| self.windows.iter().find(|w| w.is_program() && !w.is_own()))
    }

    /// Who gets the keys. Our own windows let go of the keyboard before anything is typed.
    pub fn keyboard(&self) -> super::Keyboard {
        match self.windows.iter().find(|w| w.focused && !w.is_own()) {
            Some(w) if keys::is_terminal_app(&w.class) || keys::is_terminal_app(&w.app) => super::Keyboard::Terminal,
            Some(_) => super::Keyboard::Window,
            None => super::Keyboard::Elsewhere,
        }
    }

    /// The window with these words in its title, the one in front first. A minimized one counts too.
    pub fn titled(&self, words: &str) -> Result<&Window, String> {
        let words = words.trim().to_lowercase();
        let is = |w: &&Window| matches!(w.kind, 0 | 3 | 4) && !w.is_own() && w.title.to_lowercase().contains(&words);
        self.windows.iter().find(is).filter(|_| !words.is_empty()).ok_or_else(|| format!("No window has this title: {words}"))
    }

    /// The one the person made the main one.
    pub fn main_screen(&self) -> Option<&Screen> {
        self.screens.iter().find(|s| s.primary).or(self.screens.first())
    }

    /// As they stand on the desk, from the left to the right.
    pub fn in_order(&self) -> Vec<&Screen> {
        let mut all: Vec<_> = self.screens.iter().collect();
        all.sort_by(|a, b| (a.frame.0, a.frame.1).partial_cmp(&(b.frame.0, b.frame.1)).unwrap_or(std::cmp::Ordering::Equal));
        all
    }

    pub fn screen_of(&self, w: &Window) -> Option<&Screen> {
        self.screens.iter().find(|s| s.frame.holds(w.frame.0 + w.frame.2 / 2.0, w.frame.1 + w.frame.3 / 2.0))
    }

    /// The window in front when it is on this screen, or else the first one there.
    pub fn front_on(&self, screen: &Screen) -> Option<&Window> {
        let is_there = |w: &&Window| self.screen_of(w).is_some_and(|s| s.name == screen.name);
        self.front().filter(is_there).or_else(|| self.windows.iter().filter(|w| w.is_program() && !w.is_own()).find(is_there))
    }

    /// The screen to look at, with its window: the one that was chosen, or else where the person is working.
    pub(super) fn looked_at(&self, chosen: Option<&str>) -> Option<(&Screen, Option<&Window>)> {
        match chosen.and_then(|name| self.screens.iter().find(|s| s.name == name)) {
            Some(screen) => Some((screen, self.front_on(screen))),
            None => Some((self.screen()?, self.front())),
        }
    }

    /// For the model. Nothing when there is only one.
    pub(super) fn tell_screens(&self, shown: &Screen) -> String {
        if self.screens.len() < 2 {
            return String::new();
        }
        let all = self.in_order().into_iter().enumerate().map(|(i, s)| {
            let main = if s.primary { ", main" } else { "" };
            let seen = if s.name == shown.name { ", IN THE PICTURE" } else { "" };
            format!("{}: {}x{}{main}{seen}", i + 1, s.frame.2, s.frame.3)
        });
        let mut text = format!("[Screens, left to right] {}\n", all.collect::<Vec<_>>().join(" · "));
        if let Some((number, front)) = self.front().and_then(|w| Some((self.in_order().iter().position(|s| Some(&s.name) == self.screen_of(w).map(|s| &s.name))? + 1, w))).filter(|(n, _)| self.in_order()[n - 1].name != shown.name) {
            text.push_str(&format!("[The keyboard is not on the screen in the picture: the front window \"{}\" is on screen {number}]\n", front.title.chars().take(60).collect::<String>()));
        }
        text
    }

    /// Where the person is working: the screen of the window in front, or else of the mouse.
    pub fn screen(&self) -> Option<&Screen> {
        let (x, y) = match self.front() {
            Some(w) => (w.frame.0 + w.frame.2 / 2.0, w.frame.1 + w.frame.3 / 2.0),
            None => self.pointer,
        };
        self.screens
            .iter()
            .find(|s| s.frame.holds(x, y))
            .or_else(|| self.screens.iter().find(|s| s.primary))
            .or_else(|| self.screens.first())
    }
}

/// The program that draws for this one (`cloud.rs`).
static CLOUD: AtomicI32 = AtomicI32::new(0);

pub fn set_cloud(pid: i32) {
    CLOUD.store(pid, Ordering::Relaxed);
}

impl Window {
    pub fn is_own(&self) -> bool {
        self.pid == std::process::id() as i32 || (self.pid != 0 && self.pid == CLOUD.load(Ordering::Relaxed))
    }

    pub fn is_program(&self) -> bool {
        self.shown && matches!(self.kind, 0 | 3 | 4)
    }

    /// The windows in which the system asks the person for a password are only for the person.
    pub(super) fn asks_for_password(&self) -> bool {
        let is = |name: &str| {
            let name = name.to_ascii_lowercase();
            !name.contains("kwalletmanager")
                && ["polkit", "policykit", "pinentry", "kwalletd", "ksecretd", "gcr-prompter", "askpass", "kdesu"].iter().any(|n| name.contains(n))
        };
        // A program may say any name of itself, but not run from another file.
        let file = std::fs::read_link(format!("/proc/{}/exe", self.pid)).ok();
        let file = file.as_deref().and_then(|f| f.file_name()).map(|f| f.to_string_lossy().into_owned());
        self.shown && (is(&self.app) || is(&self.class) || file.is_some_and(|f| is(&f)))
    }
}

struct Work {
    text: String,
}

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// What the script inside KWin calls.
struct Bridge {
    work: tokio::sync::Mutex<mpsc::UnboundedReceiver<Work>>,
    waiting: Waiting,
    newer: Notify,
    heard: Arc<Notify>,
    kwin: u32,
}

#[zbus::interface(name = "io.github.skydive_linux.KWin")]
impl Bridge {
    async fn next(&self, result: String, #[zbus(header)] header: zbus::message::Header<'_>, #[zbus(connection)] bus: &Connection) -> zbus::fdo::Result<String> {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        if process_of(bus, &sender).await != Some(self.kwin) {
            return Err(zbus::fdo::Error::AccessDenied("Only KWin gives answers here".into()));
        }
        self.heard.notify_one();
        if let Ok(answer) = serde_json::from_str::<Value>(&result) {
            let waiting = answer["id"].as_u64().and_then(|id| self.waiting.lock().unwrap().remove(&id));
            if let Some(waiting) = waiting {
                let _ = waiting.send(match answer["problem"].as_str() {
                    Some(problem) => Err(problem.to_owned()),
                    None => Ok(answer["value"].clone()),
                });
            }
        }
        // Two may ask for work for a moment, when the script was loaded again: the older one is let go.
        self.newer.notify_waiters();
        let newer = self.newer.notified();
        let mut work = self.work.lock().await;
        tokio::select! {
            work = work.recv() => Ok(work.map(|w| w.text).unwrap_or_default()),
            _ = newer => Ok(String::new()),
            _ = tokio::time::sleep(IDLE) => Ok(String::new()),
        }
    }
}

async fn process_of(bus: &Connection, name: &str) -> Option<u32> {
    bus.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &name)
        .await
        .ok()?
        .body()
        .deserialize()
        .ok()
}

struct Link {
    bus: Connection,
    work: mpsc::UnboundedSender<Work>,
    waiting: Waiting,
    script: PathBuf,
    /// The script has asked for work.
    heard: Arc<Notify>,
}

/// What the model was last shown: its coordinates are inside that screen.
#[derive(Clone, Default)]
pub(super) struct Seen {
    pub screen: Option<Frame>,
    pub tree: Option<UiTreeSnapshot>,
}

impl Seen {
    /// From the 0..1000 of the model to the desktop.
    pub fn place(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        let screen = self.screen.ok_or("Look at the screen first (observe_screen).")?;
        let (dx, dy) = keys::denormalize(x, y, screen.2 as u32, screen.3 as u32);
        Ok((screen.0 + dx, screen.1 + dy))
    }

    /// The smallest thing the program says is there, in the desktop.
    pub fn element_at(&self, x: f64, y: f64) -> Option<access::UiElement> {
        let (x, y) = self.place(x, y).ok()?;
        let there = self.tree.iter().flat_map(|t| &t.elements).filter(|e| Frame(e.x as f64, e.y as f64, e.w as f64, e.h as f64).holds(x, y));
        there.min_by_key(|e| e.w as i64 * e.h as i64).cloned()
    }
}

/// What the windows of this program do while the agent looks or acts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cover {
    /// They are not in the picture.
    Hidden,
    /// The mouse goes through them.
    Through,
    Back,
}

/// Answered when it is so on the screen.
pub type Curtain = Arc<dyn Fn(Cover) -> oneshot::Receiver<()> + Send + Sync>;

/// Puts them back, also when the work was stopped halfway.
pub(super) struct Covered(Option<Curtain>);

pub(super) async fn covered(curtain: Option<Curtain>, cover: Cover) -> Covered {
    let covered = Covered(curtain.clone());
    if let Some(curtain) = curtain {
        let _ = tokio::time::timeout(Duration::from_millis(400), curtain(cover)).await;
    }
    covered
}

impl Drop for Covered {
    fn drop(&mut self) {
        if let Some(curtain) = &self.0 {
            drop(curtain(Cover::Back));
        }
    }
}

/// A button of the mouse that is down. It goes up whatever happens, also when the person stops the work halfway.
struct Held<'a>(&'a Kwin, i32);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let _ = self.0.hand(|h| h.button(self.1, false));
    }
}

/// The mouse of the person, on its way back to where it was.
struct Borrowed<'a>(&'a Kwin, (f64, f64));

impl Drop for Borrowed<'_> {
    fn drop(&mut self) {
        let (x, y) = self.1;
        let _ = self.0.hand(|h| h.go(x, y));
    }
}

#[derive(Clone)]
pub struct Kwin(Arc<Inner>);

struct Inner {
    link: OnceCell<Link>,
    hand: Mutex<Option<Hand>>,
    seen: RwLock<Seen>,
    last: AtomicU64,
    curtain: RwLock<Option<Curtain>>,
    /// The place of what was pressed last without the mouse.
    pressed: Mutex<Option<(i32, i32, i32, i32)>>,
}

impl Drop for Link {
    /// KWin keeps a script until it is told. The file stays when that failed: the next Skydive then knows what to take out.
    fn drop(&mut self) {
        let script = self.script.clone();
        // Of its own, for what ran the rest may be gone by now.
        let (done, is_done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let told = tokio::runtime::Builder::new_current_thread().enable_all().build().map(|rt| {
                rt.block_on(async {
                    let bus = Connection::session().await?;
                    scripting(&bus, "unloadScript", &plugin(std::process::id())).await
                })
            });
            if matches!(told, Ok(Ok(_))) {
                let _ = std::fs::remove_file(script);
            }
            let _ = done.send(());
        });
        let _ = is_done.recv_timeout(Duration::from_secs(1));
    }
}

fn plugin(pid: u32) -> String {
    format!("skydive-linux-{pid}")
}

fn folder() -> Result<PathBuf, String> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set.")?;
    let folder = PathBuf::from(base).join("skydive-linux");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    Ok(folder)
}

impl Kwin {
    /// `None` when this is not Plasma, or when KWin does not let this program act: the portal then does it.
    pub fn new() -> Option<Self> {
        if !std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_uppercase().contains("KDE") {
            return None;
        }
        let hand = Hand::new()?;
        Some(Self(Arc::new(Inner { link: OnceCell::new(), hand: Mutex::new(Some(hand)), seen: RwLock::default(), last: AtomicU64::new(0), curtain: RwLock::default(), pressed: Mutex::default() })))
    }

    pub fn set_curtain(&self, curtain: Curtain) {
        *self.0.curtain.write().unwrap() = Some(curtain);
    }

    async fn cover(&self, cover: Cover) -> Covered {
        let curtain = self.0.curtain.read().unwrap().clone();
        covered(curtain, cover).await
    }

    async fn link(&self) -> Result<&Link, String> {
        self.0.link.get_or_try_init(Self::connect).await
    }

    async fn connect() -> Result<Link, String> {
        let say = |e: zbus::Error| format!("D-Bus: {e}");
        let bus = Connection::session().await.map_err(say)?;
        let kwin = process_of(&bus, KWIN).await.ok_or("KWin is not running.")?;
        let (work, receiver) = mpsc::unbounded_channel();
        let waiting = Waiting::default();
        let heard = Arc::new(Notify::new());
        let bridge = Bridge { work: tokio::sync::Mutex::new(receiver), waiting: waiting.clone(), newer: Notify::new(), heard: heard.clone(), kwin };
        bus.object_server().at(PATH, bridge).await.map_err(say)?;
        let name = bus.unique_name().map(|n| n.to_string()).unwrap_or_default();
        let folder = folder()?;
        // Those of programs that ended badly.
        for file in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let pid = file.file_name().to_string_lossy().strip_prefix("kwin-").and_then(|n| n.strip_suffix(".js")).and_then(|n| n.parse().ok());
            if let Some(pid) = pid.filter(|p: &u32| !std::path::Path::new(&format!("/proc/{p}")).exists()) {
                let _ = scripting(&bus, "unloadScript", &plugin(pid)).await;
                let _ = std::fs::remove_file(file.path());
            }
        }
        let script = folder.join(format!("kwin-{}.js", std::process::id()));
        std::fs::write(&script, include_str!("kwin.js").replace("@NAME@", &name)).map_err(|e| e.to_string())?;
        let link = Link { bus, work, waiting, script, heard };
        link.load().await?;
        Ok(link)
    }

    async fn ask(&self, work: &str, with: Value) -> Result<Value, String> {
        let link = self.link().await?;
        for attempt in 0..2 {
            let id = self.0.last.fetch_add(1, Ordering::Relaxed) + 1;
            let (sender, answer) = oneshot::channel();
            link.waiting.lock().unwrap().insert(id, sender);
            let _ = link.work.send(Work { text: json!({"id": id, "work": work, "with": with}).to_string() });
            match tokio::time::timeout(PATIENCE, answer).await {
                Ok(Ok(answer)) => return answer,
                _ => {
                    link.waiting.lock().unwrap().remove(&id);
                    // KWin was started again, or the person turned the script off.
                    if attempt == 0 {
                        link.load().await?;
                    }
                }
            }
        }
        Err("KWin does not answer.".into())
    }

    pub async fn desktop(&self) -> Result<Desktop, String> {
        serde_json::from_value(self.ask("windows", json!({})).await?).map_err(|e| format!("Could not read the answer of KWin: {e}"))
    }

    /// The desktop as it is now, unless this is no moment to touch it.
    pub async fn free_desktop(&self) -> Result<Desktop, String> {
        let desktop = self.desktop().await?;
        if desktop.windows.iter().any(Window::asks_for_password) {
            return Err("The system is asking for a password. Only you can answer that.".into());
        }
        if super::is_locked(&self.link().await?.bus).await {
            return Err("The screen is locked.".into());
        }
        Ok(desktop)
    }

    /// The keyboard goes back to the window the person was in: KWin leaves it with our bar, also when the bar wants it no more.
    pub async fn return_focus(&self) {
        let Ok(desktop) = self.desktop().await else { return };
        if desktop.windows.iter().any(|w| w.focused && !w.is_own()) {
            return;
        }
        if let Some(front) = desktop.front() {
            let _ = self.window_work("activate", json!({"id": front.id})).await;
        }
    }

    pub async fn window_work(&self, work: &str, with: Value) -> Result<(), String> {
        self.free_desktop().await?;
        self.ask(work, with).await.map(|_| ())
    }

    pub async fn bring(&self, words: &str) -> Result<String, String> {
        let desktop = self.free_desktop().await?;
        let window = desktop.titled(words)?;
        self.window_work("activate", json!({"id": window.id})).await.map(|_| window.title.clone())
    }

    /// The screen of the person and what its front window says is on it.
    pub async fn observe(&self, chosen: Option<&str>) -> Result<(CapturedFrame, Option<UiTreeSnapshot>, String), String> {
        let desktop = self.free_desktop().await?;
        let (screen, front) = desktop.looked_at(chosen).ok_or("No screen was found.")?;
        let (screen, front, screens) = (screen.clone(), front.cloned(), desktop.tell_screens(screen));
        let others = desktop.windows.iter().filter(|w| !w.focused && !w.is_own() && !w.title.is_empty() && w.kind == 0).take(12).map(|w| w.title.chars().take(60).collect()).collect();
        // KWin knows the name of the program even when the program itself says nothing.
        let known = UiTreeSnapshot {
            app: front.as_ref().map(|w| w.app.clone()).unwrap_or_default(),
            window: front.as_ref().map(|w| w.title.clone()).unwrap_or_default(),
            elements: Vec::new(),
            others,
        };
        let tree = async {
            let window = front?;
            tokio::task::spawn_blocking(move || {
                let origin = (!window.x11).then_some((window.surface.0 as i32, window.surface.1 as i32));
                access::inspect(window.pid, &window.title, origin)
            })
            .await
            .ok()
            .flatten()
        };
        let (picture, tree) = tokio::join!(self.capture(&screen), tree);
        let mut picture = picture?;
        let tree = Some(match tree {
            Some(tree) => UiTreeSnapshot { others: known.others, ..tree },
            None => known,
        });
        let at = screen.frame;
        // What is typed in a password field never leaves the computer.
        for e in tree.iter().flat_map(|t| &t.elements).filter(|e| e.secret) {
            picture.black_out((e.x as f64 - at.0) / at.2, (e.y as f64 - at.1) / at.3, e.w as f64 / at.2, e.h as f64 / at.3);
        }
        let frame = tokio::task::spawn_blocking(move || picture.encode((at.0 as i32, at.1 as i32, at.2 as u32, at.3 as u32)))
            .await
            .map_err(|e| e.to_string())??;
        *self.0.seen.write().unwrap() = Seen { screen: Some(at), tree: tree.clone() };
        Ok((frame, tree, screens))
    }

    async fn capture(&self, screen: &Screen) -> Result<Picture, String> {
        let bus = &self.link().await?.bus;
        let covered = self.cover(Cover::Hidden).await;
        let (mut reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
        let options: HashMap<&str, Variant<'_>> = HashMap::from([("include-cursor", Variant::from(false)), ("native-resolution", Variant::from(true))]);
        let about: HashMap<String, OwnedValue> = bus
            .call_method(
                Some(KWIN),
                "/org/kde/KWin/ScreenShot2",
                Some("org.kde.KWin.ScreenShot2"),
                "CaptureScreen",
                &(screen.name.as_str(), options, zbus::zvariant::Fd::from(writer.as_fd())),
            )
            .await
            .map_err(|e| format!("Could not take a picture of the screen: {e}"))?
            .body()
            .deserialize()
            .map_err(|e| e.to_string())?;
        // Ours is closed as soon as KWin has its own: otherwise the end would never come.
        drop(writer);
        drop(covered);
        let number = |name: &str| about.get(name).and_then(|v| u32::try_from(v).ok()).unwrap_or(0) as usize;
        let (width, height, stride, format) = (number("width"), number("height"), number("stride"), number("format"));
        if width == 0 || height == 0 || stride < width * 4 {
            return Err("KWin gave an unexpected picture.".into());
        }
        let read = tokio::task::spawn_blocking(move || {
            let mut bytes = Vec::with_capacity(stride * height);
            reader.read_to_end(&mut bytes).map(|_| bytes)
        });
        let mut bytes = tokio::time::timeout(Duration::from_secs(4), read)
            .await
            .map_err(|_| "The picture of the screen was not finished.")?
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        fill_end(&mut bytes, stride * height);
        Picture::new(&bytes, width, height, stride, format)
    }

    fn place(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        self.0.seen.read().unwrap().place(x, y)
    }

    pub fn element_at(&self, x: f64, y: f64) -> Option<access::UiElement> {
        self.0.seen.read().unwrap().element_at(x, y)
    }

    fn hand<T>(&self, work: impl FnOnce(&mut Hand) -> Result<T, String>) -> Result<T, String> {
        let mut hand = self.0.hand.lock().unwrap();
        if hand.is_none() {
            *hand = Hand::new();
        }
        let done = work(hand.as_mut().ok_or("KWin fare ve klavye iznini vermedi.")?);
        // The next one connects again.
        if done.is_err() {
            *hand = None;
        }
        done
    }

    /// Moves as a hand does, so that what reacts to the mouse on its way does.
    async fn glide(&self, to: (f64, f64)) -> Result<(), String> {
        let from = self.free_desktop().await?.pointer;
        let steps = (((to.0 - from.0).hypot(to.1 - from.1) / 90.0) as u32).clamp(1, 8);
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let t = t * t * (3.0 - 2.0 * t);
            self.hand(|h| h.go(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t))?;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    /// The mouse is the person's: it is there and back in a moment, and not seen on its way.
    async fn borrow_mouse(&self, x: f64, y: f64) -> Result<Borrowed<'_>, String> {
        let (x, y) = self.place(x, y)?;
        let was = self.free_desktop().await?.pointer;
        let back = Borrowed(self, was);
        self.hand(|h| h.go(x, y))?;
        Ok(back)
    }

    /// As a screen reader presses it. Asked for the same place again, it did nothing the first time, and the mouse does it.
    async fn press_without_mouse(&self, x: f64, y: f64) -> bool {
        let Some(element) = self.element_at(x, y) else { return false };
        let place = (element.x, element.y, element.w, element.h);
        let last = self.0.pressed.lock().unwrap().take();
        if last == Some(place) {
            return false;
        }
        let Some(front) = self.free_desktop().await.ok().and_then(|d| d.front().cloned()) else { return false };
        if front.x11 {
            return false;
        }
        let origin = (front.surface.0 as i32, front.surface.1 as i32);
        let done = tokio::task::spawn_blocking(move || access::press(front.pid, &front.title, Some(origin), &element)).await.unwrap_or(false);
        if done {
            *self.0.pressed.lock().unwrap() = Some(place);
        }
        done
    }

    pub async fn move_mouse(&self, x: f64, y: f64) -> Result<(), String> {
        self.glide(self.place(x, y)?).await
    }

    fn hold(&self, button: i32) -> Result<Held<'_>, String> {
        self.hand(|h| h.button(button, true))?;
        Ok(Held(self, button))
    }

    pub async fn click(&self, x: f64, y: f64, button: &str, double: bool) -> Result<(), String> {
        if button == "left" && !double && self.press_without_mouse(x, y).await {
            return Ok(());
        }
        let _covered = self.cover(Cover::Through).await;
        let _back = self.borrow_mouse(x, y).await?;
        let code = keys::mouse_button_evdev(button);
        for i in 0..if double { 2 } else { 1 } {
            tokio::time::sleep(Duration::from_millis(if i == 0 { 8 } else { 45 })).await;
            let _held = self.hold(code)?;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The program must have it before the mouse is gone again.
        tokio::time::sleep(Duration::from_millis(6)).await;
        Ok(())
    }

    pub async fn drag(&self, from: (f64, f64), to: (f64, f64)) -> Result<(), String> {
        let _covered = self.cover(Cover::Through).await;
        let _back = self.borrow_mouse(from.0, from.1).await?;
        let (from, to) = (self.place(from.0, from.1)?, self.place(to.0, to.1)?);
        let _held = self.hold(keys::BTN_LEFT)?;
        for i in 1..=10 {
            tokio::time::sleep(Duration::from_millis(6)).await;
            let t = i as f64 / 10.0;
            self.hand(|h| h.go(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t))?;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok(())
    }

    pub async fn scroll(&self, x: f64, y: f64, dx: i32, dy: i32) -> Result<(), String> {
        let _covered = self.cover(Cover::Through).await;
        let _back = self.borrow_mouse(x, y).await?;
        let clicks = |n: i32| (n.signum(), n.unsigned_abs().min(30));
        let ((sx, nx), (sy, ny)) = (clicks(dx), clicks(dy));
        for i in 0..nx.max(ny) {
            self.hand(|h| h.scroll(if i < nx { sx } else { 0 }, if i < ny { sy } else { 0 }))?;
            tokio::time::sleep(Duration::from_millis(6)).await;
        }
        Ok(())
    }

    async fn layout(&self) -> u32 {
        let Ok(link) = self.link().await else { return 0 };
        // Nobody answers when there is only one.
        link.bus
            .call_method(Some("org.kde.keyboard"), "/Layouts", Some("org.kde.KeyboardLayouts"), "getLayout", &())
            .await
            .ok()
            .and_then(|m| m.body().deserialize().ok())
            .unwrap_or(0)
    }

    pub async fn press_keys(&self, names: &[String]) -> Result<(), String> {
        self.free_desktop().await?;
        let layout = self.layout().await;
        self.hand(|h| h.press(names, layout))
    }

    pub async fn type_text(&self, text: &str, paste: bool) -> Result<(), String> {
        let desktop = self.free_desktop().await?;
        let front = desktop.front().ok_or("There is no window to type in.")?;
        let origin = (!front.x11).then_some((front.surface.0 as i32, front.surface.1 as i32));
        let (pid, title, terminal) = (front.pid, front.title.clone(), keys::is_terminal_app(&front.class));
        let tree = tokio::task::spawn_blocking(move || access::inspect(pid, &title, origin)).await.ok().flatten();
        if tree.iter().flat_map(|t| &t.elements).any(|e| e.secret && e.focused) {
            return Err("I do not type in password fields. Enter the password yourself.".into());
        }
        let layout = self.layout().await;
        if let Some(strokes) = if paste { None } else { self.hand(|h| h.strokes(text, layout))? } {
            for (i, stroke) in strokes.iter().enumerate() {
                self.hand(|h| h.strike(stroke))?;
                // So that a slow program is not given more than it can keep.
                if i % 20 == 19 {
                    tokio::time::sleep(Duration::from_millis(8)).await;
                }
            }
            return Ok(());
        }
        super::clipboard::pasting(text, async { self.hand(|h| h.paste(terminal, layout)) }).await
    }
}

async fn scripting(bus: &Connection, method: &str, name: &str) -> zbus::Result<zbus::Message> {
    bus.call_method(Some(KWIN), "/Scripting", Some("org.kde.kwin.Scripting"), method, &name).await
}

impl Link {
    async fn load(&self) -> Result<(), String> {
        let plugin = plugin(std::process::id());
        for i in 0..20 {
            // KWin lets go of the last one only a little after it says so, and until then takes no other of the same name.
            let _ = scripting(&self.bus, "unloadScript", &plugin).await;
            tokio::time::sleep(Duration::from_millis(if i == 0 { 0 } else { 100 })).await;
            let file = self.script.to_string_lossy();
            let number: i32 = self
                .bus
                .call_method(Some(KWIN), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(file.as_ref(), plugin.as_str()))
                .await
                .ok()
                .and_then(|m| m.body().deserialize().ok())
                .unwrap_or(-1);
            if number < 0 {
                continue;
            }
            let path = format!("/Scripting/Script{number}");
            // What the last one had still said does not count.
            let _ = self.heard.notified().now_or_never();
            let _ = self.bus.call_method(Some(KWIN), path.as_str(), Some("org.kde.kwin.Script"), "run", &()).await;
            // KWin numbers a script by how many there are, so once another program has taken one out, the number may be that of a
            // script of somebody else, and ours has not begun. `start` begins all that wait, and leaves alone those that run.
            if tokio::time::timeout(BEGINS, self.heard.notified()).await.is_err() {
                self.bus.call_method(Some(KWIN), "/Scripting", Some("org.kde.kwin.Scripting"), "start", &()).await.map_err(|e| e.to_string())?;
                let _ = tokio::time::timeout(PATIENCE, self.heard.notified()).await;
            }
            return Ok(());
        }
        Err("KWin did not accept the window script.".into())
    }
}

/// KWin loses the end of a picture when the pipe is full as it closes it: what is still in the buffer of its QFile, of 16 KiB.
/// These are the lowest few lines of the screen, which stay black. A picture that lacks more is left as it is, and refused.
fn fill_end(bytes: &mut Vec<u8>, whole: usize) {
    if bytes.len() < whole && whole - bytes.len() <= 16 * 1024 {
        bytes.resize(whole, 0);
    }
}

/// What KWin gives, as red, green and blue.
pub struct Picture(image::RgbImage);

impl Picture {
    pub fn new(bytes: &[u8], width: usize, height: usize, stride: usize, format: usize) -> Result<Self, String> {
        if bytes.len() < stride * height {
            return Err("The picture of the screen came in half.".into());
        }
        // The numbers of `QImage::Format`: 4 to 6 are blue first, 16 to 18 red first.
        let order = match format {
            4..=6 => [2, 1, 0],
            16..=18 => [0, 1, 2],
            _ => return Err(format!("Unknown picture format: {format}")),
        };
        let mut rgb = Vec::with_capacity(width * height * 3);
        for row in bytes.chunks_exact(stride).take(height) {
            for p in row[..width * 4].chunks_exact(4) {
                rgb.extend(order.map(|i| p[i]));
            }
        }
        Self::of_rgb(width as u32, height as u32, rgb)
    }

    pub fn of_rgb(width: u32, height: u32, rgb: Vec<u8>) -> Result<Self, String> {
        image::RgbImage::from_raw(width, height, rgb).map(Self).ok_or_else(|| "Could not read the picture.".into())
    }

    /// In parts of the whole.
    pub fn black_out(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let (width, height) = self.0.dimensions();
        let at = |part: f64, all: u32| (part * all as f64).clamp(0.0, all as f64) as u32;
        for py in at(y, height)..at(y + h, height) {
            for px in at(x, width)..at(x + w, width) {
                self.0.put_pixel(px, py, image::Rgb([24, 24, 28]));
            }
        }
    }

    pub fn encode(self, logical: (i32, i32, u32, u32)) -> Result<CapturedFrame, String> {
        super::wayland::encode_rgb(image::DynamicImage::ImageRgb8(self.0), logical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_very_end_of_a_picture_may_lack() {
        let (stride, height) = (1280 * 4, 800);
        for (lacks, good) in [(0, true), (8192, true), (16 * 1024, true), (16 * 1024 + 1, false), (stride * height / 2, false)] {
            let mut bytes = vec![200; stride * height - lacks];
            fill_end(&mut bytes, stride * height);
            assert_eq!(Picture::new(&bytes, 1280, height, stride, 4).is_ok(), good, "{lacks}");
        }
    }

    #[test]
    fn picture_reads_both_orders_and_hides_secrets() {
        let blue_first = [3u8, 2, 1, 255, 3, 2, 1, 255];
        let mut picture = Picture::new(&blue_first, 2, 1, 8, 6).unwrap();
        assert_eq!(picture.0.get_pixel(0, 0).0, [1, 2, 3]);
        assert_eq!(Picture::new(&[1, 2, 3, 255], 1, 1, 4, 17).unwrap().0.get_pixel(0, 0).0, [1, 2, 3]);
        picture.black_out(0.5, 0.0, 0.5, 1.0);
        assert_eq!(picture.0.get_pixel(0, 0).0, [1, 2, 3]);
        assert_eq!(picture.0.get_pixel(1, 0).0, [24, 24, 28]);
        assert!(Picture::new(&[0; 4], 2, 2, 8, 6).is_err());
        assert!(Picture::new(&[0; 4], 1, 1, 4, 99).is_err());
    }

    #[test]
    fn screens_are_counted_from_the_left_and_the_chosen_one_is_looked_at() {
        let screen = |name: &str, x: f64, primary: bool| Screen { name: name.into(), frame: Frame(x, 0.0, 100.0, 100.0), primary };
        let window = |id: &str, x: f64, focused: bool| Window {
            id: id.into(), pid: -1, title: id.into(), kind: 0, app: id.into(), class: String::new(),
            frame: Frame(x, 10.0, 50.0, 50.0), surface: Frame::default(), focused, shown: true, x11: false,
        };
        let all = Desktop {
            windows: vec![window("mail", 110.0, true), window("notes", 210.0, false)],
            screens: vec![screen("right", 200.0, false), screen("left", 0.0, false), screen("middle", 100.0, true)],
            pointer: (0.0, 0.0),
        };
        assert_eq!(all.in_order().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["left", "middle", "right"]);
        assert_eq!(all.main_screen().unwrap().name, "middle");
        let seen = |chosen: Option<&str>| all.looked_at(chosen).map(|(s, w)| (s.name.clone(), w.map(|w| w.id.clone()))).unwrap();
        assert_eq!(seen(None), ("middle".into(), Some("mail".into())));
        assert_eq!(seen(Some("right")), ("right".into(), Some("notes".into())));
        assert_eq!(seen(Some("left")), ("left".into(), None));
        // It may have been unplugged since.
        assert_eq!(seen(Some("gone")).0, "middle");
        let told = all.tell_screens(all.in_order()[2]);
        assert!(told.contains("2: 100x100, main · 3: 100x100, IN THE PICTURE") && told.contains("\"mail\" is on screen 2"), "{told}");
        assert!(!all.tell_screens(all.in_order()[1]).contains("Klavye"));
        assert_eq!(Desktop { screens: vec![screen("only", 0.0, true)], ..all }.tell_screens(&screen("only", 0.0, true)), "");
    }

    /// The hand of the person in `tests/right-screen`, which reaches from one screen to the next.
    #[test]
    #[ignore]
    fn pulls() {
        let at = |name: &str| std::env::var(name).unwrap().split_once(',').map(|(x, y)| (x.parse::<f64>().unwrap(), y.parse::<f64>().unwrap())).unwrap();
        let (from, to, hand) = (at("PULL_FROM"), at("PULL_TO"), Hand::new().unwrap());
        let rest = || std::thread::sleep(Duration::from_millis(30));
        hand.go(from.0, from.1).unwrap();
        rest();
        hand.button(272, true).unwrap();
        for i in 1..=20 {
            rest();
            hand.go(from.0 + (to.0 - from.0) * i as f64 / 20.0, from.1 + (to.1 - from.1) * i as f64 / 20.0).unwrap();
        }
        rest();
        hand.button(272, false).unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }

    #[test]
    fn password_windows_are_known_by_name() {
        let window = |app: &str| Window {
            id: String::new(), pid: -1, title: String::new(), kind: 0, app: app.into(), class: String::new(),
            frame: Frame::default(), surface: Frame::default(), focused: false, shown: true, x11: false,
        };
        assert!(window("org.kde.polkit-kde-authentication-agent-1").asks_for_password());
        assert!(!window("org.kde.kwalletmanager5").asks_for_password());
        assert!(!window("firefox").asks_for_password());
    }
}
