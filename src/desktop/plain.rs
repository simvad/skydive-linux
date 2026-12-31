//! The desktops without KWin that let a program look and act: X11 (`x11`), and the Wayland compositors of the wlroots kind (`wlr`).
//! What is the same on both is here; what each does in its own way is its `Ground`.
use super::{
    clipboard,
    keys,
    kwin::{covered, Cover, Covered, Curtain, Desktop, Frame, Picture, Screen, Seen, Window},
    wayland::CapturedFrame,
};
use crate::access::{self, UiElement, UiTreeSnapshot};
use std::{
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::sync::OnceCell;

type Done = Result<(), String>;

pub trait Ground: Send + Sync {
    fn name(&self) -> &'static str;
    fn is_there(&self) -> bool;
    /// The windows, the one in front first.
    fn desktop(&self) -> Result<Desktop, String>;
    /// Whether it can be known where the mouse is, and so given back.
    fn has_pointer(&self) -> bool;
    fn picture(&self, screen: &Screen) -> Result<Picture, String>;
    fn go(&self, x: f64, y: f64) -> Done;
    fn button(&self, code: i32, down: bool) -> Done;
    /// In clicks of the wheel.
    fn scroll(&self, dx: i32, dy: i32) -> Done;
    /// Keys held together: `["ctrl", "l"]`.
    fn press(&self, names: &[String]) -> Done;
    /// The strokes that write a text, or `None` when it must be pasted.
    fn strokes(&self, text: &str) -> Result<Option<Vec<Vec<u32>>>, String>;
    fn strike(&self, keys: &[u32]) -> Done;
    fn paste(&self, terminal: bool) -> Done;
    /// What is asked of a window, or of the desktop: see `WORK` in `kwin.js`, and `next`, `prev` and `overview`.
    fn work(&self, work: &str, window: Option<&Window>) -> Done;
    fn to_screen(&self, window: &Window, screen: &Screen) -> Done;
}

#[derive(Clone)]
pub struct Plain(Arc<Inner>);

struct Inner {
    ground: Box<dyn Ground>,
    bus: OnceCell<zbus::Connection>,
    seen: RwLock<Seen>,
    curtain: RwLock<Option<Curtain>>,
    /// The place of what was pressed last without the mouse.
    pressed: Mutex<Option<(i32, i32, i32, i32)>>,
}

/// A button of the mouse that is down. It goes up whatever happens, also when the person stops the work halfway.
struct Held<'a>(&'a Plain, i32);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let _ = self.0 .0.ground.button(self.1, false);
    }
}

/// The mouse of the person, on its way back to where it was.
struct Borrowed<'a>(&'a Plain, Option<(f64, f64)>);

impl Drop for Borrowed<'_> {
    fn drop(&mut self) {
        if let Some((x, y)) = self.1 {
            let _ = self.0 .0.ground.go(x, y);
        }
    }
}

/// Where the inside of a window begins, for a program that knows only that. On X11 programs know the whole screen.
fn origin(window: &Window) -> Option<(i32, i32)> {
    (!window.x11).then_some((window.surface.0 as i32, window.surface.1 as i32))
}

/// Some compositors tell which windows there are, but not where.
fn has_place(window: &Window) -> bool {
    window.pid > 0 && window.frame.2 > 0.0
}

impl Plain {
    pub fn new(ground: Box<dyn Ground>) -> Self {
        Self(Arc::new(Inner { ground, bus: OnceCell::new(), seen: RwLock::default(), curtain: RwLock::default(), pressed: Mutex::default() }))
    }

    pub fn name(&self) -> &'static str {
        self.0.ground.name()
    }

    pub fn is_there(&self) -> bool {
        self.0.ground.is_there()
    }

    pub fn set_curtain(&self, curtain: Curtain) {
        *self.0.curtain.write().unwrap() = Some(curtain);
    }

    async fn cover(&self, cover: Cover) -> Covered {
        let curtain = self.0.curtain.read().unwrap().clone();
        covered(curtain, cover).await
    }

    /// Out of the threads that must not wait.
    async fn on<T: Send + 'static>(&self, work: impl FnOnce(&dyn Ground) -> Result<T, String> + Send + 'static) -> Result<T, String> {
        let inner = self.0.clone();
        tokio::task::spawn_blocking(move || work(&*inner.ground)).await.map_err(|e| e.to_string())?
    }

    pub async fn desktop(&self) -> Result<Desktop, String> {
        self.on(|g| g.desktop()).await
    }

    /// The desktop as it is now, unless this is no moment to touch it.
    pub async fn free_desktop(&self) -> Result<Desktop, String> {
        let desktop = self.desktop().await?;
        if desktop.windows.iter().any(Window::asks_for_password) {
            return Err("The system is asking for a password. Only you can answer that.".into());
        }
        let bus = self.0.bus.get_or_try_init(zbus::Connection::session).await;
        if let Ok(bus) = bus {
            super::may_act(bus).await?;
        }
        Ok(desktop)
    }

    /// The keyboard goes back to the window the person was in.
    pub async fn return_focus(&self) {
        let Ok(desktop) = self.desktop().await else { return };
        if desktop.windows.iter().any(|w| w.focused && !w.is_own()) {
            return;
        }
        if let Some(front) = desktop.front().cloned() {
            let _ = self.on(move |g| g.work("activate", Some(&front))).await;
        }
    }

    pub async fn activate(&self, window: Window) -> Done {
        self.free_desktop().await?;
        self.on(move |g| g.work("activate", Some(&window))).await
    }

    pub async fn to_screen(&self, window: Window, screen: Screen) -> Done {
        self.free_desktop().await?;
        self.on(move |g| g.to_screen(&window, &screen)).await
    }

    /// The first window with these words in its title comes to the front.
    pub async fn bring(&self, words: &str) -> Result<String, String> {
        let desktop = self.free_desktop().await?;
        let window = desktop.titled(words)?.clone();
        let title = window.title.clone();
        self.on(move |g| g.work("activate", Some(&window))).await?;
        Ok(title)
    }

    /// Gives the title of the window it was done to.
    pub async fn window_work(&self, work: &'static str) -> Result<String, String> {
        let front = self.free_desktop().await?.front().cloned();
        let title = front.as_ref().map(|w| w.title.clone()).unwrap_or_default();
        if front.is_none() && matches!(work, "close" | "minimize" | "maximize" | "halfLeft" | "halfRight") {
            return Err("There is no open window.".into());
        }
        self.on(move |g| g.work(work, front.as_ref())).await?;
        Ok(title)
    }

    /// The screen of the person and what its front window says is on it.
    pub async fn observe(&self, chosen: Option<&str>) -> Result<(CapturedFrame, Option<UiTreeSnapshot>, String), String> {
        let desktop = self.free_desktop().await?;
        let (screen, front) = desktop.looked_at(chosen).ok_or("No screen was found.")?;
        let (screen, front, screens) = (screen.clone(), front.cloned(), desktop.tell_screens(screen));
        let others = desktop.windows.iter().filter(|w| !w.focused && !w.is_own() && !w.title.is_empty() && w.kind == 0).take(12).map(|w| w.title.chars().take(60).collect()).collect();
        let known = UiTreeSnapshot {
            app: front.as_ref().map(|w| w.app.clone()).unwrap_or_default(),
            window: front.as_ref().map(|w| w.title.clone()).unwrap_or_default(),
            elements: Vec::new(),
            others,
        };
        let tree = async {
            tokio::task::spawn_blocking(move || match front.filter(has_place) {
                Some(window) => access::inspect(window.pid, &window.title, origin(&window)),
                None => access::inspect_active_ui().map(UiTreeSnapshot::without_places),
            })
            .await
            .ok()
            .flatten()
        };
        let looked = async {
            let _covered = self.cover(Cover::Hidden).await;
            let screen = screen.clone();
            self.on(move |g| g.picture(&screen)).await
        };
        let (picture, tree) = tokio::join!(looked, tree);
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
        let frame = tokio::task::spawn_blocking(move || picture.encode((at.0 as i32, at.1 as i32, at.2 as u32, at.3 as u32))).await.map_err(|e| e.to_string())??;
        *self.0.seen.write().unwrap() = Seen { screen: Some(at), tree: tree.clone() };
        Ok((frame, tree, screens))
    }

    fn place(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        self.0.seen.read().unwrap().place(x, y)
    }

    pub fn element_at(&self, x: f64, y: f64) -> Option<UiElement> {
        self.0.seen.read().unwrap().element_at(x, y)
    }

    async fn go(&self, x: f64, y: f64) -> Done {
        self.on(move |g| g.go(x, y)).await
    }

    /// Moves as a hand does, so that what reacts to the mouse on its way does.
    async fn glide(&self, to: (f64, f64)) -> Done {
        let from = self.free_desktop().await?.pointer;
        let steps = (((to.0 - from.0).hypot(to.1 - from.1) / 90.0) as u32).clamp(1, 8);
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let t = t * t * (3.0 - 2.0 * t);
            self.go(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t).await?;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    /// The mouse is the person's: it is there and back in a moment.
    async fn borrow_mouse(&self, x: f64, y: f64) -> Result<Borrowed<'_>, String> {
        let (x, y) = self.place(x, y)?;
        let was = self.free_desktop().await?.pointer;
        let back = Borrowed(self, self.0.ground.has_pointer().then_some(was));
        self.go(x, y).await?;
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
        let Some(front) = self.free_desktop().await.ok().and_then(|d| d.front().cloned()).filter(has_place) else { return false };
        let done = tokio::task::spawn_blocking(move || access::press(front.pid, &front.title, origin(&front), &element)).await.unwrap_or(false);
        if done {
            *self.0.pressed.lock().unwrap() = Some(place);
        }
        done
    }

    pub async fn move_mouse(&self, x: f64, y: f64) -> Done {
        self.glide(self.place(x, y)?).await
    }

    fn hold(&self, button: i32) -> Result<Held<'_>, String> {
        self.0.ground.button(button, true)?;
        Ok(Held(self, button))
    }

    pub async fn click(&self, x: f64, y: f64, button: &str, double: bool) -> Done {
        if button == "left" && !double && self.press_without_mouse(x, y).await {
            return Ok(());
        }
        let _covered = self.cover(Cover::Through).await;
        let _back = self.borrow_mouse(x, y).await?;
        let code = keys::mouse_button_evdev(button);
        for i in 0..if double { 2 } else { 1 } {
            tokio::time::sleep(Duration::from_millis(if i == 0 { 20 } else { 45 })).await;
            let _held = self.hold(code)?;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        // The program must have it before the mouse is gone again.
        tokio::time::sleep(Duration::from_millis(15)).await;
        Ok(())
    }

    pub async fn drag(&self, from: (f64, f64), to: (f64, f64)) -> Done {
        let _covered = self.cover(Cover::Through).await;
        let _back = self.borrow_mouse(from.0, from.1).await?;
        let (from, to) = (self.place(from.0, from.1)?, self.place(to.0, to.1)?);
        tokio::time::sleep(Duration::from_millis(15)).await;
        let _held = self.hold(keys::BTN_LEFT)?;
        for i in 1..=10 {
            tokio::time::sleep(Duration::from_millis(8)).await;
            let t = i as f64 / 10.0;
            self.go(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t).await?;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        Ok(())
    }

    pub async fn scroll(&self, x: f64, y: f64, dx: i32, dy: i32) -> Done {
        let _covered = self.cover(Cover::Through).await;
        let _back = self.borrow_mouse(x, y).await?;
        let clicks = |n: i32| (n.signum(), n.unsigned_abs().min(30));
        let ((sx, nx), (sy, ny)) = (clicks(dx), clicks(dy));
        for i in 0..nx.max(ny) {
            self.on(move |g| g.scroll(if i < nx { sx } else { 0 }, if i < ny { sy } else { 0 })).await?;
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
        Ok(())
    }

    pub async fn press_keys(&self, names: &[String]) -> Done {
        self.free_desktop().await?;
        let names = keys::expand_key_tokens(names);
        self.on(move |g| g.press(&names)).await
    }

    pub async fn type_text(&self, text: &str, paste: bool) -> Done {
        let desktop = self.free_desktop().await?;
        let front = desktop.front().ok_or("There is no window to type in.")?.clone();
        let terminal = keys::is_terminal_app(&front.class);
        let tree = tokio::task::spawn_blocking(move || if has_place(&front) { access::inspect(front.pid, &front.title, origin(&front)) } else { access::inspect_active_ui() }).await.ok().flatten();
        if tree.iter().flat_map(|t| &t.elements).any(|e| e.secret && e.focused) {
            return Err("I do not type in password fields. Enter the password yourself.".into());
        }
        let (wanted, own) = (text.to_owned(), self.0.clone());
        if !paste {
            if let Some(strokes) = tokio::task::spawn_blocking(move || own.ground.strokes(&wanted)).await.map_err(|e| e.to_string())?? {
                for (i, stroke) in strokes.into_iter().enumerate() {
                    self.on(move |g| g.strike(&stroke)).await?;
                    // So that a slow program is not given more than it can keep.
                    if i % 20 == 19 {
                        tokio::time::sleep(Duration::from_millis(8)).await;
                    }
                }
                return Ok(());
            }
        }
        let ground = self.clone();
        clipboard::pasting(text, async move { ground.on(move |g| g.paste(terminal)).await }).await
    }
}

/// The part of a screen that is not under the panels, as far as `area` tells.
pub fn inside(screen: Frame, area: Frame) -> Frame {
    let (left, top) = (screen.0.max(area.0), screen.1.max(area.1));
    let (right, bottom) = ((screen.0 + screen.2).min(area.0 + area.2), (screen.1 + screen.3).min(area.1 + area.3));
    if right - left < 1.0 || bottom - top < 1.0 { screen } else { Frame(left, top, right - left, bottom - top) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_without_its_panels() {
        let screen = Frame(1920.0, 0.0, 1920.0, 1080.0);
        assert_eq!(inside(screen, Frame(0.0, 30.0, 3840.0, 1050.0)), Frame(1920.0, 30.0, 1920.0, 1050.0));
        assert_eq!(inside(screen, Frame(0.0, 0.0, 100.0, 100.0)), screen);
    }
}
