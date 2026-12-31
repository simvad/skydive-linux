//! What the person sees while another program works through `--mcp`: the same cloud, words and arrow as when they ask Skydive itself, and
//! the same ways to stop it. It is drawn by this program started once more (`--mcp-cloud`, `ui.rs`): what a page or a toolkit prints cannot
//! get between the answers, without a screen the tools work as before, and after a while without work the memory is given back.
use crate::{
    agent::Runs,
    desktop::kwin::{Cover, Curtain},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

/// Between two calls the other program thinks. After this long it is taken to have finished.
const LEAVES: Duration = Duration::from_secs(20);
/// Then its memory is given back.
const CLOSES: Duration = Duration::from_secs(120);
/// The first step waits for it to be there, but not for long.
const TO_OPEN: Duration = Duration::from_millis(2500);
/// How long the last step can be read.
const READ: Duration = Duration::from_millis(900);
/// After the person stopped it, whoever just tries again is refused. A new request of the person comes later than this.
const STAYS_STOPPED: Duration = Duration::from_secs(10);

/// What the one that works tells the one that draws, a line each.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Hidden,
    Through,
    Back,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Order {
    /// What it does now, and a place on the main screen, where the cloud opens.
    Step { title: String, main: Option<(f64, f64)> },
    Mark { x: f64, y: f64, click: bool },
    Rest,
    Cover { how: How, id: u64 },
    Leave,
}

/// What it hears back.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub enum Told {
    Ready,
    Covered { id: u64 },
    /// The person stopped it.
    Stopped,
    /// The person uses the mouse or the keyboard, for so many milliseconds more.
    Busy { ms: u64 },
}

struct Drawn {
    child: Child,
    orders: ChildStdin,
    ready: bool,
    /// The cloud is on the screen.
    shown: bool,
}

struct Inner {
    runs: Runs,
    drawn: Mutex<Option<Drawn>>,
    /// It could not be opened: there is no screen for it. It is not tried again.
    refused: Mutex<bool>,
    covers: Mutex<HashMap<u64, oneshot::Sender<()>>>,
    next: AtomicU64,
    /// The number of the last thing it was told, and when.
    told: Mutex<(u64, Instant)>,
    stopped: Mutex<Option<Instant>>,
}

#[derive(Clone)]
pub struct Cloud(Arc<Inner>);

impl Cloud {
    pub fn new(runs: Runs) -> Self {
        Self(Arc::new(Inner {
            runs,
            drawn: Mutex::default(),
            refused: Mutex::default(),
            covers: Mutex::default(),
            next: AtomicU64::default(),
            told: Mutex::new((0, Instant::now())),
            stopped: Mutex::default(),
        }))
    }

    /// Whether the person said no a moment ago. Asking again makes it last.
    pub fn is_stopped(&self) -> bool {
        let mut stopped = self.0.stopped.lock().unwrap();
        *stopped = stopped.filter(|at| at.elapsed() < STAYS_STOPPED).map(|_| Instant::now());
        stopped.is_some()
    }

    pub fn is_shown(&self) -> bool {
        self.0.drawn.lock().unwrap().as_ref().is_some_and(|d| d.shown)
    }

    fn is_ready(&self) -> bool {
        self.0.drawn.lock().unwrap().as_ref().is_some_and(|d| d.ready)
    }

    /// Starts it when it is not there, and says what is being done.
    pub async fn step(&self, title: String, main: Option<(f64, f64)>) {
        if !self.open() {
            return;
        }
        let until = Instant::now() + TO_OPEN;
        while !self.is_ready() && Instant::now() < until && self.0.drawn.lock().unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        self.tell(&Order::Step { title, main });
    }

    pub fn mark(&self, (x, y): (f64, f64), click: bool) {
        self.tell(&Order::Mark { x, y, click });
    }

    /// The step is over. Its words stay long enough to be read, unless the next one comes.
    pub fn rest(&self) {
        let (own, number) = (self.clone(), self.touch());
        tokio::spawn(async move {
            tokio::time::sleep(READ).await;
            if own.is_last(number) {
                own.write(&Order::Rest);
            }
            tokio::time::sleep(LEAVES - READ).await;
            if own.is_last(number) {
                own.write(&Order::Leave);
            }
            tokio::time::sleep(CLOSES).await;
            if own.is_last(number) {
                own.close();
            }
        });
    }

    pub fn leave(&self) {
        let (own, number) = (self.clone(), self.touch());
        self.write(&Order::Leave);
        tokio::spawn(async move {
            tokio::time::sleep(CLOSES).await;
            if own.is_last(number) {
                own.close();
            }
        });
    }

    /// For the desktop: nothing of the cloud is in the picture or under the mouse.
    pub fn curtain(&self) -> Curtain {
        let own = self.clone();
        Arc::new(move |cover| {
            let (done, wait) = oneshot::channel();
            let how = match cover {
                Cover::Hidden => How::Hidden,
                Cover::Through => How::Through,
                Cover::Back => How::Back,
            };
            if !own.is_ready() {
                let _ = done.send(());
                return wait;
            }
            let id = own.0.next.fetch_add(1, Ordering::Relaxed);
            if how != How::Back {
                own.0.covers.lock().unwrap().insert(id, done);
            }
            own.write(&Order::Cover { how, id });
            wait
        })
    }

    fn touch(&self) -> u64 {
        let mut told = self.0.told.lock().unwrap();
        *told = (told.0 + 1, Instant::now());
        told.0
    }

    fn is_last(&self, number: u64) -> bool {
        self.0.told.lock().unwrap().0 == number
    }

    fn tell(&self, order: &Order) {
        self.touch();
        self.write(order);
    }

    fn write(&self, order: &Order) {
        let mut drawn = self.0.drawn.lock().unwrap();
        let Some(it) = drawn.as_mut() else { return };
        match order {
            Order::Step { .. } => it.shown = true,
            Order::Leave => it.shown = false,
            _ => {}
        }
        let line = serde_json::to_string(order).unwrap_or_default();
        if writeln!(it.orders, "{line}").and_then(|_| it.orders.flush()).is_err() {
            drop(drawn);
            self.close();
        }
    }

    /// False when there is none, and will be none.
    fn open(&self) -> bool {
        let mut drawn = self.0.drawn.lock().unwrap();
        if drawn.is_some() {
            return true;
        }
        if *self.0.refused.lock().unwrap() {
            return false;
        }
        let started = std::env::current_exe().and_then(|exe| Command::new(exe).arg("--mcp-cloud").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn());
        let Some((mut child, orders, answers)) = started.ok().and_then(|mut c| Some((c.stdin.take()?, c.stdout.take()?)).map(|(i, o)| (c, i, o))) else {
            *self.0.refused.lock().unwrap() = true;
            return false;
        };
        let (own, id) = (Arc::downgrade(&self.0), child.id());
        let heard = std::thread::Builder::new().name("skydive-cloud".into()).spawn(move || {
            for line in BufReader::new(answers).lines().map_while(Result::ok) {
                let Some(own) = own.upgrade() else { return };
                // Anything else is what a library printed.
                if let Ok(told) = serde_json::from_str(&line) {
                    Self(own).heard(id, told);
                }
            }
            if let Some(own) = own.upgrade() {
                Self(own).gone(id);
            }
        });
        if heard.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            *self.0.refused.lock().unwrap() = true;
            return false;
        }
        crate::desktop::kwin::set_cloud(id as i32);
        *drawn = Some(Drawn { child, orders, ready: false, shown: false });
        true
    }

    fn heard(&self, id: u32, told: Told) {
        match told {
            Told::Ready => {
                if let Some(it) = self.0.drawn.lock().unwrap().as_mut().filter(|d| d.child.id() == id) {
                    it.ready = true;
                }
            }
            Told::Covered { id } => {
                if let Some(done) = self.0.covers.lock().unwrap().remove(&id) {
                    let _ = done.send(());
                }
            }
            Told::Stopped => {
                *self.0.stopped.lock().unwrap() = Some(Instant::now());
                if let Some(it) = self.0.drawn.lock().unwrap().as_mut() {
                    it.shown = false;
                }
                self.0.runs.next();
            }
            Told::Busy { ms } => self.0.runs.give_way(Duration::from_millis(ms.min(10_000))),
        }
    }

    /// It ended by itself.
    fn gone(&self, id: u32) {
        let mut drawn = self.0.drawn.lock().unwrap();
        if drawn.as_ref().is_none_or(|d| d.child.id() != id) {
            return;
        }
        if let Some(mut it) = drawn.take() {
            if !it.ready {
                *self.0.refused.lock().unwrap() = true;
            }
            let _ = it.child.wait();
        }
        drop(drawn);
        self.0.covers.lock().unwrap().clear();
    }

    fn close(&self) {
        let taken = self.0.drawn.lock().unwrap().take();
        self.0.covers.lock().unwrap().clear();
        if let Some(it) = taken {
            // It leaves when nobody can tell it anything any more.
            std::thread::spawn(move || it.end());
        }
    }
}

impl Drawn {
    fn end(self) {
        let Self { mut child, orders, .. } = self;
        drop(orders);
        for _ in 0..40 {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(it) = self.drawn.get_mut().unwrap().take() {
            it.end();
        }
    }
}

/// The orders, for the one that draws. `None` once nobody gives any more.
pub fn orders(give: impl Fn(Option<Order>) + Send + 'static) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if let Ok(order) = serde_json::from_str(&line) {
                give(Some(order));
            }
        }
        give(None);
    });
}

/// From the one that draws.
pub fn tell(told: Told) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_value(told).unwrap_or(Value::Null)).and_then(|_| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_speak_the_same() {
        for order in [
            Order::Step { title: "Clicking".into(), main: Some((1.0, 2.0)) },
            Order::Step { title: String::new(), main: None },
            Order::Mark { x: 1.5, y: 2.5, click: true },
            Order::Rest,
            Order::Cover { how: How::Hidden, id: 7 },
            Order::Leave,
        ] {
            let line = serde_json::to_string(&order).unwrap();
            assert!(!line.contains('\n'));
            assert_eq!(serde_json::from_str::<Order>(&line).unwrap(), order);
        }
        for told in [Told::Ready, Told::Covered { id: 3 }, Told::Stopped, Told::Busy { ms: 1500 }] {
            assert_eq!(serde_json::from_str::<Told>(&serde_json::to_string(&told).unwrap()).unwrap(), told);
        }
    }

    #[test]
    fn a_stop_holds_while_it_is_tried_again() {
        let cloud = Cloud::new(Runs::default());
        assert!(!cloud.is_stopped());
        cloud.heard(0, Told::Stopped);
        assert!(cloud.is_stopped() && cloud.is_stopped());
        *cloud.0.stopped.lock().unwrap() = Instant::now().checked_sub(STAYS_STOPPED);
        assert!(!cloud.is_stopped());
    }

    #[test]
    fn without_a_cloud_nobody_waits_for_it() {
        let cloud = Cloud::new(Runs::default());
        assert!(cloud.curtain()(Cover::Hidden).try_recv().is_ok());
    }
}
