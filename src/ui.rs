//! What the person sees, as in Versailles: the bar where one speaks or types, the pill that says what is being done, and the
//! answer. The pages in `ui/` only draw it; everything is decided here.
use crate::{
    agent::{self, AgentCommand, AgentEvent, AgentRuntime, Runs, Told, Word},
    config::{AgentMode, Ask, ByVoice, Config, Pace, Provider, SafetyMode, VoiceInputMode, PRESET_MODELS},
    chatgpt,
    cloud::{self, How, Order},
    desktop::{
        kwin::Cover,
        shortcuts::{ShortcutEvent, Shortcuts},
        DesktopController,
    },
    hearing::{self, Said},
    outside,
    overlay::{Look, Overlay},
    person::{self, Deed, Watch},
    secrets,
    sound,
    shell::{self, Keyboard, Place},
    tray,
    tts::TtsPlayer,
    voice::{self, Speech, VoiceChunk, VoiceEvent},
};
use gtk::prelude::*;
use javascriptcore::ValueExt as _;
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender}, oneshot};
use webkit2gtk::{SettingsExt, UserContentManager, UserContentManagerExt, WebView, WebViewExt};

/// It never changes size: only what is drawn inside does.
const PANEL: (i32, i32) = (720, 620);
/// The time a thing takes to leave (`panel.html`).
const LEAVING: u64 = 180;
/// So long after the person last touched the mouse or the keyboard, it goes on.
const GIVES_WAY: Duration = Duration::from_millis(1500);
/// Longer than this, the shortcut is held to speak, and letting go of it sends.
const HOLD: Duration = Duration::from_millis(350);
const TO_APPROVE: u32 = 60;

/// Why there is a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Own,
    Demo,
    /// It only shows what is done through `--mcp` (`cloud.rs`), and thinks nothing itself.
    Cloud,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Done,
    Listening,
    Thinking,
    Acting,
    Asking,
    /// Until the person lets go of the mouse and the keyboard.
    Paused,
    Interrupted,
    Failed,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Listening => "listening",
            Self::Thinking => "thinking",
            Self::Acting => "acting",
            Self::Asking => "asking",
            Self::Paused => "paused",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Waiting {
    Nothing,
    Approval,
    Answer,
}

/// What the microphone is open for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ear {
    /// The person asked for it.
    Request,
    /// The request before ended, and there may be another.
    Next,
    /// While it works: only what stops it, or answers a question.
    Order,
    /// Its name.
    Name,
    /// Of Settings.
    Test,
}

/// How a request came.
#[derive(Clone, Copy, PartialEq)]
enum By {
    Keys,
    Voice,
    /// In the microphone that stayed open: it may have been for somebody else.
    Next,
}

struct Model {
    cfg: Config,
    /// The provider chosen in Settings and not saved yet.
    draft: Option<Config>,
    /// Settings greets the person.
    greets: bool,
    by: By,
    by_voice: ByVoice,
    /// It said the words were not for it.
    not_for_us: bool,
    ear: Ear,
    /// What is being written down while the microphone already listens on.
    late: HashMap<u64, Ear>,
    /// It was called, and is there until it is closed.
    open: bool,
    /// The person writes: the microphone is closed until they open it.
    muted: bool,
    /// Something was asked since it was called.
    asked: bool,
    /// The person took the mouse or the keyboard.
    paused: bool,
    /// When it closes by itself, if nothing is said.
    until: Option<Instant>,
    dark: bool,
    run: u64,
    running: bool,
    waiting: Waiting,
    left: u32,
    pill: Option<(State, String, String)>,
    answer: Option<String>,
    bar: bool,
    status: String,
    listening: bool,
    voice: u64,
    stop_voice: Arc<AtomicBool>,
    drop_voice: Arc<AtomicBool>,
}

struct App {
    kind: Kind,
    /// A place on the main screen, when the program that works says it.
    told_main: Cell<Option<(f64, f64)>>,
    app: gtk::Application,
    window: gtk::Window,
    view: WebView,
    overlay: Overlay,
    blur: Option<shell::Blur>,
    settings: RefCell<Option<(gtk::Window, WebView)>>,
    pending_section: RefCell<Option<String>>,
    model: RefCell<Model>,
    timers: RefCell<HashMap<&'static str, glib::SourceId>>,
    /// Of the shortcut, while it is held: since when, and when it was last told of.
    held: Cell<Option<(Instant, Instant)>>,
    /// When the person last clicked on something of ours.
    own_click: Cell<Option<Instant>>,
    escaped: Cell<Option<Instant>>,
    lets_through: Cell<bool>,
    knows_desktop: Cell<bool>,
    /// A place on the main screen, as the desktop last told.
    main: Cell<Option<(f64, f64)>>,
    /// A place on the screen the person pulled the cloud to. Until the program ends.
    pulled: Cell<Option<(f64, f64)>>,
    stands_on: Cell<crate::desktop::kwin::Frame>,
    hidden: Cell<bool>,
    places: RefCell<Vec<cairo::RectangleInt>>,
    glass: RefCell<Vec<(cairo::RectangleInt, i32)>>,
    commands: UnboundedSender<AgentCommand>,
    words: UnboundedSender<Word>,
    runs: Runs,
    desktop: DesktopController,
    watch: Watch,
    shortcuts: Option<Shortcuts>,
    refused_shortcut: RefCell<Option<String>>,
    /// The browser is open for the person to sign in.
    signing: RefCell<Option<tokio::task::AbortHandle>>,
    tts: TtsPlayer,
    voice_out: voice::Out,
    voice_work: std::sync::mpsc::Sender<VoiceChunk>,
    speech: Arc<RwLock<Speech>>,
    tray_look: tokio::sync::watch::Sender<tray::Look>,
    rt: tokio::runtime::Handle,
}

fn look_of(cfg: &Config) -> tray::Look {
    let key = |k: &str| match k.to_uppercase().as_str() {
        "CTRL" => "Ctrl".to_owned(),
        "ALT" => "Alt".to_owned(),
        "SHIFT" => "Shift".to_owned(),
        "META" => "Meta".to_owned(),
        "SPACE" => "Space".to_owned(),
        _ => k.to_uppercase(),
    };
    tray::Look { shortcut: cfg.global_shortcut.split('+').map(key).collect::<Vec<_>>().join("+") }
}

fn speech_of(cfg: &Config) -> Speech {
    Speech { words: cfg.expected_words(), kept: cfg.keep_voice || cfg.wake }
}

fn hears() -> bool {
    voice::path().is_file() && glib::find_program_in_path("parec").is_some()
}

/// Gives what comes through a channel to the program, in the thread that draws.
fn listen<T: 'static>(app: &Rc<App>, mut receiver: UnboundedReceiver<T>, work: impl Fn(&Rc<App>, T) + 'static) {
    let app: Weak<App> = Rc::downgrade(app);
    glib::MainContext::default().spawn_local(async move {
        while let Some(event) = receiver.recv().await {
            let Some(app) = app.upgrade() else { return };
            work(&app, event);
        }
    });
}

/// A page that may only talk to us: it loads nothing from anywhere.
fn page(html: &str) -> (WebView, UnboundedReceiver<Value>) {
    let (tell, told) = unbounded_channel();
    let content = UserContentManager::new();
    content.connect_script_message_received(Some("skydive"), move |_, result| {
        if let Some(message) = result.js_value().and_then(|v| serde_json::from_str(&v.to_str()).ok()) {
            let _ = tell.send(message);
        }
    });
    content.register_script_message_handler("skydive");
    let view = WebView::with_user_content_manager(&content);
    view.set_background_color(&gdk::RGBA::new(0.0, 0.0, 0.0, 0.0));
    if let Some(settings) = WebViewExt::settings(&view) {
        settings.set_enable_developer_extras(false);
        settings.set_enable_page_cache(false);
        settings.set_enable_webgl(false);
        settings.set_enable_media(false);
    }
    view.connect_context_menu(|_, _, _, _| true);
    view.load_html(html, None);
    (view, told)
}

fn run_script(view: &WebView, function: &str, value: &Value) {
    // What `</script>` or a line separator would mean in a page means nothing here: it is only a value.
    view.evaluate_javascript(&format!("window.{function}&&window.{function}({value})"), None, None, gio::Cancellable::NONE, |_| {});
}

pub fn open(gtk_app: &gtk::Application, kind: Kind) {
    let cfg = Config::load();
    let icon_stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(include_bytes!("../assets/icon.png")));
    if let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_stream(&icon_stream, gio::Cancellable::NONE) {
        gtk::Window::set_default_icon(&pixbuf);
    }
    let (told_sender, told) = unbounded_channel::<Told>();
    let (words, words_receiver) = unbounded_channel::<Word>();
    let (commands, command_receiver) = unbounded_channel::<AgentCommand>();
    let (deed_sender, deeds) = unbounded_channel::<Deed>();
    let (cover_sender, covers) = unbounded_channel::<(Cover, oneshot::Sender<()>)>();
    let (voice_sender, voices) = unbounded_channel::<VoiceEvent>();
    let (key_sender, keys) = unbounded_channel::<ShortcutEvent>();
    let (tray_sender, tray_orders) = unbounded_channel::<tray::Order>();
    let (dark_sender, darks) = unbounded_channel::<bool>();

    let token_cfg = Arc::new(|token: String| {
        let mut cfg = Config::load();
        cfg.portal_restore_token = Some(token);
        let _ = cfg.save();
    });
    let desktop = DesktopController::new(cfg.portal_restore_token.clone(), token_cfg);
    desktop.set_curtain(Arc::new(move |cover| {
        let (done, wait) = oneshot::channel();
        let _ = cover_sender.send((cover, done));
        wait
    }));

    let runs = Runs::default();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("threads");
    let rt = runtime.handle().clone();
    let agent = AgentRuntime::new(desktop.clone(), told_sender.clone(), words_receiver, runs.clone());
    std::thread::Builder::new().name("skydive-agent".into()).spawn(move || runtime.block_on(agent.serve(command_receiver))).expect("agent thread");

    let (tray_look, looks) = tokio::sync::watch::channel(look_of(&cfg));
    let icon = tray::icon();
    if kind == Kind::Own {
        rt.spawn(tray::run(looks, icon, Arc::new(move |order| { let _ = tray_sender.send(order); })));
    }
    rt.spawn(crate::access::wake());
    rt.spawn(crate::theme::follow(move |dark| { let _ = dark_sender.send(dark); }));

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("Skydive Linux");
    window.set_size_request(PANEL.0, PANEL.1);
    shell::prepare(&window, c"skydive-linux", Place::Top);
    if !shell::is_layered() {
        // It is as large as an answer may get. Until the page has said what of it is used, it must not stand under the mouse: where the
        // keyboard follows the mouse, it would go back to the window behind when this one shrinks.
        window.input_shape_combine_region(Some(&cairo::Region::create()));
    }
    let (view, messages) = page(&include_str!("../ui/panel.html").replace("@CLOUD@", &glib::base64_encode(include_bytes!("../assets/cloud.png"))).replace("@DART@", &glib::base64_encode(include_bytes!("../assets/dart.png"))));
    window.add(&view);
    view.show();
    gtk_app.add_window(&window);

    let speech = Arc::new(RwLock::new(speech_of(&cfg)));
    // Of a run that ended badly.
    if kind != Kind::Cloud {
        std::thread::spawn(sound::give_back);
    }
    let voice_out = voice::Out(Arc::new(move |event| { let _ = voice_sender.send(event); }));
    let app = Rc::new(App {
        kind,
        told_main: Cell::default(),
        app: gtk_app.clone(),
        overlay: Overlay::new(),
        blur: shell::Blur::new(),
        settings: RefCell::default(),
        pending_section: RefCell::default(),
        timers: RefCell::default(),
        held: Cell::default(),
        own_click: Cell::default(),
        escaped: Cell::default(),
        lets_through: Cell::default(),
        knows_desktop: Cell::default(),
        main: Cell::default(),
        pulled: Cell::default(),
        stands_on: Cell::default(),
        hidden: Cell::default(),
        places: RefCell::default(),
        glass: RefCell::default(),
        commands,
        words,
        runs,
        desktop,
        watch: Watch::new(move |deed| { let _ = deed_sender.send(deed); }),
        shortcuts: (kind == Kind::Own).then(|| Shortcuts::spawn(key_sender, cfg.global_shortcut.clone())),
        refused_shortcut: RefCell::default(),
        signing: RefCell::default(),
        tts: TtsPlayer::new(),
        voice_work: voice::spawn_worker(voice_out.clone(), speech.clone()),
        voice_out,
        speech,
        tray_look,
        rt,
        window,
        view,
        model: RefCell::new(Model {
            cfg,
            draft: None,
            greets: false,
            by: By::Keys,
            by_voice: ByVoice::No,
            not_for_us: false,
            ear: Ear::Request,
            late: HashMap::new(),
            open: false,
            muted: false,
            asked: false,
            paused: false,
            until: None,
            dark: true,
            run: 0,
            running: false,
            waiting: Waiting::Nothing,
            left: 0,
            pill: None,
            answer: None,
            bar: false,
            status: String::new(),
            listening: false,
            voice: 0,
            stop_voice: Arc::default(),
            drop_voice: Arc::default(),
        }),
    });
    CURRENT.set(Rc::downgrade(&app));
    app.connect_window();
    listen(&app, told, |app, (run, event)| app.told(run, event));
    listen(&app, deeds, |app, deed| app.did(deed));
    listen(&app, covers, |app, (cover, done)| app.cover(cover, done));
    listen(&app, voices, |app, event| app.heard(event));
    listen(&app, keys, |app, event| app.key(event));
    listen(&app, tray_orders, |app, order| app.tray(order));
    listen(&app, messages, |app, message| app.message(&message));
    listen(&app, darks, |app, dark| {
        app.model.borrow_mut().dark = dark;
        app.draw();
        app.draw_settings();
    });

    // It has no window most of the time.
    let hold = gtk_app.hold();
    let kept = app.clone();
    gtk_app.connect_shutdown(move |_| {
        let _ = (&hold, kept.watch.stop());
        kept.tts.stop();
        if kind != Kind::Cloud {
            sound::give_back();
        }
    });

    if kind == Kind::Cloud {
        let (sender, orders) = unbounded_channel::<Option<Order>>();
        cloud::orders(move |order| { let _ = sender.send(order); });
        listen(&app, orders, |app, order| app.ordered(order));
    } else if kind == Kind::Demo {
        let run = app.runs.next();
        app.begin(run);
        let screen = shell::monitor_at(None).map(|m| shell::frame_of(&m)).unwrap_or_default();
        agent::spawn_demo(told_sender, run, screen);
        // In between the person takes the keyboard, and it waits.
        glib::timeout_add_local_once(Duration::from_millis(1900), move || app.did(Deed::Key));
    } else {
        app.welcome();
    }
}

impl App {
    /// One timer of each kind: a new one takes the place of the last.
    fn after(self: &Rc<Self>, name: &'static str, ms: u64, work: impl FnOnce(&Rc<App>) + 'static) {
        self.cancel(name);
        let app = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(app) = app.upgrade() {
                app.timers.borrow_mut().remove(name);
                work(&app);
            }
        });
        self.timers.borrow_mut().insert(name, timer);
    }

    fn cancel(&self, name: &str) {
        if let Some(timer) = self.timers.borrow_mut().remove(name) {
            timer.remove();
        }
    }

    // MARK: The window

    fn connect_window(self: &Rc<Self>) {
        let app = Rc::downgrade(self);
        self.window.connect_draw(move |_, c| {
            c.set_operator(cairo::Operator::Source);
            c.set_source_rgba(0.0, 0.0, 0.0, 0.0);
            let _ = c.paint();
            // Out of the picture the model gets: nothing more is drawn.
            if app.upgrade().is_some_and(|a| a.hidden.get()) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        let app = Rc::downgrade(self);
        self.window.connect_size_allocate(move |_, _| {
            if let Some(app) = app.upgrade() {
                app.apply_region();
            }
        });
        let app = Rc::downgrade(self);
        self.window.connect_map(move |_| {
            if let Some(app) = app.upgrade() {
                app.apply_region();
            }
        });
        let app = Rc::downgrade(self);
        self.window.connect_unmap(move |_| {
            if let Some(app) = app.upgrade() {
                if let Some(blur) = &app.blur {
                    blur.clear();
                }
            }
        });
        let app = Rc::downgrade(self);
        self.view.connect_button_press_event(move |_, _| {
            if let Some(app) = app.upgrade() {
                app.own_click.set(Some(Instant::now()));
            }
            glib::Propagation::Proceed
        });
        let app = Rc::downgrade(self);
        self.window.connect_focus_out_event(move |_, _| {
            // A click elsewhere closes the bar.
            if let Some(app) = app.upgrade().filter(|a| a.model.borrow().bar) {
                app.after("focus", 60, |app| {
                    if !app.window.is_active() && app.model.borrow().waiting != Waiting::Answer {
                        app.close_bar();
                    }
                });
            }
            glib::Propagation::Proceed
        });
        let app = Rc::downgrade(self);
        self.window.connect_delete_event(move |_, _| {
            if let Some(app) = app.upgrade() {
                app.window.hide();
            }
            glib::Propagation::Stop
        });
    }

    fn is_shown(&self) -> bool {
        let m = self.model.borrow();
        m.bar || m.pill.is_some() || m.answer.is_some()
    }

    fn draw(self: &Rc<Self>) {
        // What it says at the end stands there instead of "done".
        let has_answered = { let m = self.model.borrow(); m.answer.is_some() && !m.running && !m.bar };
        let state = {
            let m = self.model.borrow();
            let (state, title, detail) = m.pill.as_ref().map(|(s, t, d)| (s.name(), t.as_str(), d.as_str())).unwrap_or_default();
            json!({
                "dark": match m.cfg.theme.as_str() { "light" => false, "dark" => true, _ => m.dark },
                "blurred": self.blur.is_some(),
                "bar": m.bar, "status": m.status, "listening": m.listening,
                "pill": m.pill.is_some(), "state": state, "title": title, "detail": detail,
                "running": m.running, "left": m.left, "away": self.overlay.is_out(),
                "answer": m.answer, "finished": has_answered,
            })
        };
        run_script(&self.view, "draw", &state);
        let (look, word) = match &self.model.borrow().pill {
            Some((State::Thinking, title, _)) => (Look::Thinking, title.clone()),
            Some((State::Acting, title, _)) => (Look::Working, title.clone()),
            Some((State::Paused, title, _)) => (Look::Paused, title.clone()),
            // Why is said under the cloud.
            Some((State::Failed, ..)) => (Look::Failed, "It did not work".to_owned()),
            Some((State::Done, ..)) => (Look::Done, String::new()),
            _ if has_answered => (Look::Done, String::new()),
            _ => (Look::Plain, String::new()),
        };
        self.overlay.set_look(look, &word);
        if self.is_shown() {
            self.cancel("leaving");
            if !self.window.is_visible() {
                self.window.show();
            }
        } else if self.window.is_visible() {
            shell::set_keyboard(&self.window, Keyboard::None);
            self.after("leaving", LEAVING, |app| app.window.hide());
        }
    }

    fn apply_region(&self) {
        // Nothing would mean everything.
        let region = if self.lets_through.get() { cairo::Region::create() } else { cairo::Region::create_rectangles(&self.places.borrow()) };
        self.window.input_shape_combine_region(Some(&region));
        // Without a compositor all that is transparent would be black: the window has the shape of what is in it.
        let shape = (!shell::is_composited(&self.window)).then(|| {
            let shape = cairo::Region::create();
            if !self.hidden.get() {
                let glass = self.glass.borrow();
                for rect in self.places.borrow().iter() {
                    let radius = glass.iter().find(|(r, _)| r == rect).map_or(0, |(_, radius)| *radius);
                    for (x, y, w, h) in shell::rounded_spans(rect.x(), rect.y(), rect.width(), rect.height(), radius) {
                        let _ = shape.union_rectangle(&cairo::RectangleInt::new(x, y, w, h));
                    }
                }
            }
            shape
        });
        self.window.shape_combine_region(shape.as_ref());
        if let Some(blur) = &self.blur {
            if self.hidden.get() {
                blur.set(&self.window, &[]);
            } else {
                blur.set(&self.window, &self.glass.borrow());
            }
        }
        self.window.queue_draw();
    }

    /// Lets the agent see and touch what is behind.
    fn cover(self: &Rc<Self>, cover: Cover, done: oneshot::Sender<()>) {
        self.hidden.set(cover == Cover::Hidden);
        self.lets_through.set(cover == Cover::Through);
        self.overlay.set_hidden(cover == Cover::Hidden);
        self.apply_region();
        let is_there = self.window.is_visible() || self.overlay.is_shown();
        if cover == Cover::Back || !is_there {
            let _ = done.send(());
            return;
        }
        // The next frame, and the one of the compositor after it. Without one, the programs behind draw themselves again.
        let wait = match self.desktop.name() {
            "kwin" => 25,
            _ if shell::is_composited(&self.window) => 45,
            _ => 90,
        };
        glib::timeout_add_local_once(Duration::from_millis(wait), move || { let _ = done.send(()); });
    }

    /// On the main screen, or where the person has pulled it.
    fn go_to_screen(&self) {
        if self.window.is_visible() {
            return;
        }
        let place = self.pulled.get().or_else(|| {
            // The one that works knows the desktop already.
            if self.kind == Kind::Cloud {
                return self.told_main.get().map(shell::to_gtk).or(self.main.get());
            }
            // Wayland does not say which one is the main one: the desktop is asked.
            let (desktop, (done, wait)) = (self.desktop.clone(), std::sync::mpsc::channel());
            self.rt.spawn(async move { let _ = done.send(desktop.main_screen().await); });
            // The first time it has to get to know the desktop. Better late than on another screen.
            let patience = if self.knows_desktop.replace(true) { 150 } else { 2000 };
            wait.recv_timeout(Duration::from_millis(patience)).ok().flatten().map(shell::to_gtk).or(self.main.get())
        });
        if self.pulled.get().is_none() {
            self.main.set(place);
        }
        if let Some(monitor) = shell::monitor_at(place) {
            self.stands_on.set(shell::frame_of(&monitor));
            shell::set_monitor(&self.window, &monitor, Place::Top);
        }
    }

    /// Pulled by the cloud: to the screen where it was let go, or else to a corner of this one.
    fn pull(&self, by: (f64, f64)) {
        let (here, home) = (self.stands_on.get(), self.overlay.offset());
        let to = (here.0 + here.2 / 2.0 + home.0 + by.0, here.1 + home.1 + by.1);
        match shell::monitor_at(Some(to)).filter(|m| shell::frame_of(m) != here && shell::frame_of(m).holds(to.0, to.1)) {
            Some(monitor) => {
                let frame = shell::frame_of(&monitor);
                self.pulled.set(Some((frame.0 + 1.0, frame.1 + 1.0)));
                self.stands_on.set(frame);
                shell::set_monitor(&self.window, &monitor, Place::Top);
                run_script(&self.view, "toSide", &json!(0));
            }
            None if by.0.abs() >= 60.0 => run_script(&self.view, "toSide", &json!(by.0.signum())),
            None => {}
        }
    }

    // MARK: The bar

    fn open_bar(self: &Rc<Self>) {
        self.go_to_screen();
        self.cancel("pill");
        {
            let mut m = self.model.borrow_mut();
            m.bar = true;
            if !m.running {
                m.pill = None;
                m.answer = None;
            }
        }
        let status = "Ready. Speak or type.".to_owned();
        self.model.borrow_mut().status = status;
        // It has to take the keyboard to open; from then on, a click elsewhere takes it away.
        shell::set_keyboard(&self.window, Keyboard::Exclusive);
        self.draw();
        shell::present(&self.window);
        self.view.grab_focus();
        run_script(&self.view, "focusBar", &json!(null));
        self.after("keyboard", 250, |app| {
            // Sway and its kind would give the keyboard to the window behind at once.
            if app.model.borrow().bar && app.desktop.name() != "wlr" {
                shell::set_keyboard(&app.window, Keyboard::OnDemand);
            }
        });
    }

    /// It is there, and listens until it is closed.
    fn call(self: &Rc<Self>) {
        let types = self.model.borrow().cfg.opens_typing || !hears();
        self.go_to_screen();
        {
            let mut m = self.model.borrow_mut();
            (m.open, m.muted, m.asked, m.answer) = (true, types, false, None);
        }
        self.renew();
        if types {
            self.open_bar();
        } else {
            self.listen("");
        }
    }

    fn renew(&self) {
        let mut m = self.model.borrow_mut();
        let seconds = m.cfg.follow_up_seconds;
        m.until = (seconds > 0).then(|| Instant::now() + Duration::from_secs(seconds));
    }

    /// Whatever is asked first after a call is for it. Later, others may be speaking.
    fn listen(self: &Rc<Self>, hint: &str) {
        if !self.model.borrow().bar {
            let title = "Listening".to_owned();
            self.pill(State::Listening, title, hint.to_owned());
        }
        let ear = if self.model.borrow().asked { Ear::Next } else { Ear::Request };
        self.open_ear(ear);
    }

    fn can_listen_on(&self) -> bool {
        let m = self.model.borrow();
        m.open && !m.muted && m.until.is_none_or(|u| u > Instant::now() + Duration::from_millis(500))
    }

    /// Nothing was said for this long.
    fn listen_on_or_close(self: &Rc<Self>, hint: &str) {
        let (open, until) = { let m = self.model.borrow(); (m.open, m.until) };
        if open && until.is_none_or(|u| u > Instant::now() + Duration::from_millis(500)) {
            self.listen(hint);
        } else {
            self.close();
        }
    }

    /// Nothing of it is left on the screen.
    fn close(self: &Rc<Self>) {
        self.end_voice();
        self.tts.stop();
        for timer in ["next", "pill", "answer", "guide"] {
            self.cancel(timer);
        }
        if !self.model.borrow().running {
            self.overlay.show(None);
        }
        {
            let mut m = self.model.borrow_mut();
            (m.open, m.pill, m.answer) = (false, None, None);
        }
        self.leave_bar();
        self.rest();
    }

    fn close_bar(self: &Rc<Self>) {
        self.end_voice();
        self.leave_bar();
    }

    /// What is being said goes on.
    fn leave_bar(self: &Rc<Self>) {
        self.cancel("keyboard");
        self.model.borrow_mut().bar = false;
        // At once: what is asked must not be typed into us.
        let had_it = self.window.is_active();
        shell::let_go(&self.window, self.is_shown());
        self.draw();
        if had_it {
            let desktop = self.desktop.clone();
            self.rt.spawn(async move { desktop.return_focus().await });
        }
    }

    // MARK: Voice

    fn open_ear(self: &Rc<Self>, ear: Ear) {
        self.end_voice();
        let is_called = matches!(ear, Ear::Request | Ear::Next | Ear::Test);
        if matches!(ear, Ear::Request | Ear::Test) {
            self.tts.stop();
        }
        let status = "Listening. Speak or type.".to_owned();
        let heard = {
            let mut m = self.model.borrow_mut();
            m.voice += 1;
            m.stop_voice = Arc::default();
            m.drop_voice = Arc::default();
            m.ear = ear;
            m.listening = matches!(ear, Ear::Request | Ear::Next);
            if matches!(ear, Ear::Request | Ear::Next) {
                m.status = status;
            }
            let seconds = Duration::from_secs;
            let (patience, longest) = match ear {
                Ear::Request | Ear::Next => (m.until.map_or(seconds(60), |u| u.saturating_duration_since(Instant::now()).min(seconds(60))), seconds(30)),
                Ear::Order => (seconds(60), seconds(20)),
                Ear::Name => (seconds(60), seconds(20)),
                Ear::Test => (seconds(5), seconds(8)),
            };
            voice::Ear {
                id: m.voice,
                stop: m.stop_voice.clone(),
                cancel: m.drop_voice.clone(),
                direct_audio_only: ear == Ear::Request && m.cfg.voice_input == VoiceInputMode::DirectAudio && m.cfg.model_supports_audio(),
                patience,
                longest,
                is_called,
                may_stop: ear == Ear::Order,
            }
        };
        voice::listen(heard, self.voice_out.clone(), self.voice_work.clone());
        if ear == Ear::Request {
            self.lower_sound();
        }
        self.draw();
    }

    /// What was being said is forgotten.
    fn end_voice(&self) {
        {
            let mut m = self.model.borrow_mut();
            m.voice += 1;
            m.late.clear();
            m.listening = false;
            m.drop_voice.store(true, Ordering::Relaxed);
            m.stop_voice.store(true, Ordering::Relaxed);
        }
        self.give_sound_back();
    }

    fn lower_sound(&self) {
        if self.model.borrow().cfg.lower_sound {
            self.rt.spawn_blocking(sound::lower);
        }
    }

    fn give_sound_back(&self) {
        self.rt.spawn_blocking(sound::give_back);
    }

    /// Nothing is asked: it listens for its name, if the person wants that and is there.
    fn rest(self: &Rc<Self>) {
        self.after("rest", 300, |app| {
            let is_free = |app: &App| {
                let m = app.model.borrow();
                m.cfg.wake && !m.running && !m.bar && !m.open && !m.listening
            };
            if !is_free(app) || !hears() {
                return;
            }
            let desktop = app.desktop.clone();
            let is_open = async move { desktop.is_free().await };
            app.later(is_open, move |app, open| {
                if !is_free(app) {
                } else if open {
                    app.open_ear(Ear::Name);
                } else {
                    // The screen is locked: the microphone is closed too.
                    app.after("rest", 3000, |app| app.rest());
                }
            });
        });
    }

    fn heard(self: &Rc<Self>, event: VoiceEvent) {
        let (current, ear) = (self.model.borrow().voice, self.model.borrow().ear);
        let is_shown = matches!(ear, Ear::Request | Ear::Next);
        match event {
            VoiceEvent::Level(id, level) if id == current && is_shown => run_script(&self.view, "level", &json!(level)),
            VoiceEvent::Began(id) if id == current => {
                let (bar, answers) = (self.model.borrow().bar, self.model.borrow().waiting == Waiting::Answer);
                match ear {
                    // It leaves, so that the program of the person is in front. What was typed would have closed the microphone.
                    Ear::Request | Ear::Next => {
                        if bar && !answers {
                            self.model.borrow_mut().bar = false;
                            let title = "Listening".to_owned();
                            self.pill(State::Listening, title, String::new());
                            self.leave_bar();
                        }
                        if ear == Ear::Next {
                            self.lower_sound();
                        }
                    }
                    _ => {}
                }
            }
            VoiceEvent::Draft(id, text) if id == current && is_shown => {
                let mut m = self.model.borrow_mut();
                let bar = m.bar;
                match &mut m.pill {
                    Some((State::Listening, _, detail)) if !bar => *detail = text,
                    _ => m.status = text,
                }
                drop(m);
                self.draw();
            }
            VoiceEvent::Silence(id) if id == current => {
                self.give_sound_back();
                match ear {
                    Ear::Order => self.open_ear(Ear::Order),
                    Ear::Name => self.rest(),
                    Ear::Next | Ear::Request => self.listen_on_or_close(""),
                    Ear::Test => {
                        self.model.borrow_mut().listening = false;
                        let nothing = "I heard nothing. Check which microphone the system uses, and its volume.".to_owned();
                        self.notice("microphone", false, &nothing);
                        self.rest();
                    }
                }
            }
            VoiceEvent::Finishing(id) if id == current => {
                self.give_sound_back();
                match ear {
                    Ear::Order | Ear::Name => {
                        self.model.borrow_mut().late.insert(id, ear);
                        self.listen_on(ear);
                    }
                    Ear::Request => {
                        let text = "Writing it down…".to_owned();
                        self.model.borrow_mut().listening = false;
                        if self.model.borrow().bar {
                            self.model.borrow_mut().status = text;
                            self.draw();
                        } else {
                            self.pill(State::Thinking, text, String::new());
                        }
                    }
                    Ear::Next => {
                        if self.can_listen_on() {
                            self.model.borrow_mut().late.insert(id, ear);
                            self.listen_on(ear);
                        }
                    }
                    Ear::Test => {}
                }
            }
            VoiceEvent::Done { id, transcript, wav_bytes } => {
                let late = self.model.borrow_mut().late.remove(&id);
                match late {
                    Some(ear) => self.said(ear, transcript.unwrap_or_default()),
                    None if id != current => {}
                    None if ear == Ear::Request => {
                        self.model.borrow_mut().listening = false;
                        let direct = {
                            let m = self.model.borrow();
                            m.cfg.voice_input == VoiceInputMode::DirectAudio && m.cfg.model_supports_audio() && !wav_bytes.is_empty()
                        };
                        match transcript {
                            _ if direct => self.ask(String::new(), Some(wav_bytes), By::Voice),
                            Ok(text) if !hearing::is_noise(&text) || hearing::said(&text).is_some() => {
                                // The name may be said here too, and is no part of what is asked.
                                let names = self.model.borrow().cfg.names();
                                let asked = hearing::after_name(&text, &names).filter(|t| !t.is_empty()).unwrap_or(text);
                                self.submit(asked, By::Voice);
                            }
                            other => self.not_heard(other.err().unwrap_or_default()),
                        }
                    }
                    None => self.said(ear, transcript.unwrap_or_default()),
                }
            }
            _ => {}
        }
    }

    /// The same microphone again, without what waits to be written down being forgotten.
    fn listen_on(self: &Rc<Self>, ear: Ear) {
        let late = std::mem::take(&mut self.model.borrow_mut().late);
        // It is the listening that ends, not what it heard.
        self.model.borrow_mut().drop_voice = Arc::default();
        self.open_ear(ear);
        self.model.borrow_mut().late = late;
    }

    fn not_heard(self: &Rc<Self>, why: String) {
        self.model.borrow_mut().listening = false;
        if why.is_empty() {
            return self.listen_on_or_close("");
        }
        self.model.borrow_mut().muted = true;
        if self.model.borrow().bar {
            self.model.borrow_mut().status = why;
            self.draw();
        } else {
            self.model.borrow_mut().open = false;
            self.pill(State::Failed, why, String::new());
            self.hide_pill_after(6000);
        }
    }

    /// Words of a microphone that nobody opened for them.
    fn said(self: &Rc<Self>, ear: Ear, text: String) {
        let names = self.model.borrow().cfg.names();
        let after_name = hearing::after_name(&text, &names);
        let rest = after_name.clone().unwrap_or_else(|| text.clone());
        match ear {
            Ear::Test => {
                let (good, words) = if text.is_empty() { (false, "There was sound, but no words.".to_owned()) } else { (true, format!("I heard: “{text}”")) };
                self.notice("microphone", good, &words);
                self.rest();
            }
            Ear::Name => match after_name {
                Some(asked) if asked.is_empty() => {
                    self.go_to_screen();
                    let mut m = self.model.borrow_mut();
                    (m.open, m.muted, m.asked) = (true, false, false);
                    drop(m);
                    self.renew();
                    self.listen("");
                }
                Some(asked) => {
                    (self.model.borrow_mut().open, self.model.borrow_mut().muted) = (true, false);
                    self.submit(asked, By::Voice);
                }
                None => {}
            },
            Ear::Next => {
                if !self.model.borrow().open || self.model.borrow().running {
                    return;
                }
                let keeps_listening = { let m = self.model.borrow(); m.listening && m.ear == Ear::Next };
                let is_ours = after_name.is_some() || !sound::is_playing();
                if hearing::said(&rest).is_some_and(|s| s != Said::Yes) {
                    self.close();
                } else if hearing::is_noise(&rest) {
                    if keeps_listening {
                        let cleared = {
                            let mut m = self.model.borrow_mut();
                            match &mut m.pill {
                                Some((State::Listening, _, detail)) if !detail.is_empty() => {
                                    detail.clear();
                                    true
                                }
                                _ => false,
                            }
                        };
                        if cleared {
                            self.draw();
                        }
                    } else {
                        self.listen_on_or_close("");
                    }
                } else if is_ours {
                    let by = if after_name.is_some() { By::Voice } else { By::Next };
                    self.submit(rest, by);
                } else {
                    let hint = "While sound is playing, say “Skydive” first".to_owned();
                    if keeps_listening {
                        if !self.model.borrow().bar {
                            let title = "Listening".to_owned();
                            self.pill(State::Listening, title, hint);
                        }
                    } else {
                        self.listen_on_or_close(&hint);
                    }
                }
            }
            Ear::Order => {
                let (running, waiting, by_voice) = { let m = self.model.borrow(); (m.running, m.waiting, m.by_voice) };
                if !running {
                    return;
                }
                let said = match hearing::said(&rest) {
                    None if waiting == Waiting::Approval && by_voice == ByVoice::ToSend && hearing::says_send(&rest) => Some(Said::Yes),
                    said => said,
                };
                match (waiting, said) {
                    (Waiting::Approval, Some(Said::Yes)) => {
                        // A film can say yes too.
                        let is_theirs = after_name.is_some() || (by_voice == ByVoice::Yes && !sound::is_playing());
                        if by_voice != ByVoice::No && is_theirs {
                            self.approve(true);
                        }
                    }
                    (Waiting::Approval, Some(Said::No)) => self.approve(false),
                    (_, Some(Said::Stop | Said::No)) => {
                        let by = "You said stop".to_owned();
                        self.interrupt(&by);
                    }
                    // Another thing said while it works changes what it does.
                    (_, None) if !hearing::is_noise(&rest) && rest.split_whitespace().count() > 1 && (after_name.is_some() || !sound::is_playing()) => self.submit(rest, By::Voice),
                    _ => {}
                }
            }
            Ear::Request => {}
        }
    }

    /// It goes on listening after a request, or leaves when it was only for that one.
    fn listen_for_next(self: &Rc<Self>, after: u64) {
        self.after("next", after, move |app| {
            if app.model.borrow().running || app.model.borrow().bar {
                return;
            }
            // It would hear itself.
            if app.tts.is_speaking() {
                return app.listen_for_next(300);
            }
            let goes_on = { let m = app.model.borrow(); m.open && !m.muted && m.cfg.follow_up };
            if goes_on && hears() {
                app.renew();
                app.listen("");
            } else {
                app.model.borrow_mut().open = false;
                app.rest();
            }
        });
    }

    // MARK: Requests

    fn submit(self: &Rc<Self>, text: String, by: By) {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        if self.model.borrow().waiting == Waiting::Answer {
            self.model.borrow_mut().waiting = Waiting::Nothing;
            self.model.borrow_mut().answer = None;
            self.close_bar();
            let _ = self.words.send(Word::Answer(text));
            self.model.borrow_mut().by = by;
            self.listen_for_orders();
            return;
        }
        self.ask(text, None, by);
    }

    /// What was asked by voice is stopped and answered by voice.
    fn listen_for_orders(self: &Rc<Self>) {
        let hears_orders = { let m = self.model.borrow(); m.open && !m.muted };
        if hears_orders && hears() {
            self.open_ear(Ear::Order);
        }
    }

    fn ask(self: &Rc<Self>, prompt: String, audio_wav: Option<Vec<u8>>, by: By) {
        self.close_bar();
        // The one before is not forgotten: the model still knows it.
        let was_running = self.model.borrow().running;
        let prompt = if was_running { format!("{prompt}\n\n{}", agent::CHANGED).trim().to_owned() } else { prompt };
        let run = self.runs.next();
        {
            let mut m = self.model.borrow_mut();
            m.by = by;
            m.not_for_us = false;
            m.asked = true;
            m.paused = false;
        }
        self.begin(run);
        self.listen_for_orders();
        let cfg = Box::new(self.model.borrow().cfg.clone());
        let _ = self.commands.send(AgentCommand::Start { run, prompt, audio_wav, overheard: by == By::Next, cfg });
    }

    fn begin(self: &Rc<Self>, run: u64) {
        self.go_to_screen();
        self.tts.stop();
        self.cancel("answer");
        self.cancel("guide");
        self.cancel("next");
        self.cancel("rest");
        self.cancel("resume");
        self.overlay.show(None);
        {
            let mut m = self.model.borrow_mut();
            m.run = run;
            m.running = true;
            m.paused = false;
            m.waiting = Waiting::Nothing;
            m.answer = None;
        }
        self.watch.start();
        if let Some(shortcuts) = self.shortcuts.as_ref().filter(|_| !person::is_seen()) {
            shortcuts.take_escape(true);
        }
        let title = "Thinking".to_owned();
        self.pill(State::Thinking, title, String::new());
    }

    /// Whatever the end was.
    fn end(self: &Rc<Self>, keeps_mark: bool) {
        self.watch.stop();
        self.end_voice();
        if let Some(shortcuts) = &self.shortcuts {
            shortcuts.take_escape(false);
        }
        self.cancel("approval");
        self.cancel("guide");
        if !keeps_mark {
            self.overlay.show(None);
        }
        self.overlay.set_hidden(false);
        self.hidden.set(false);
        self.lets_through.set(false);
        self.apply_region();
        let mut m = self.model.borrow_mut();
        m.running = false;
        m.waiting = Waiting::Nothing;
    }

    fn interrupt(self: &Rc<Self>, by: &str) {
        if self.kind == Kind::Cloud {
            cloud::tell(cloud::Told::Stopped);
        }
        self.runs.next();
        self.end_voice();
        self.tts.stop();
        let had_bar = self.model.borrow().bar;
        self.end(false);
        if had_bar {
            self.close_bar();
        }
        self.cancel("resume");
        (self.model.borrow_mut().answer, self.model.borrow_mut().paused) = (None, false);
        let title = "Interrupted".to_owned();
        self.pill(State::Interrupted, title, by.to_owned());
        self.hide_pill_after(3000);
        self.listen_for_next(1600);
    }

    fn pill(self: &Rc<Self>, state: State, title: String, detail: String) {
        // What it was about to do waits too.
        if self.model.borrow().paused && matches!(state, State::Thinking | State::Acting) {
            return;
        }
        self.cancel("pill");
        self.model.borrow_mut().pill = Some((state, title, detail));
        self.draw();
    }

    fn hide_pill_after(self: &Rc<Self>, ms: u64) {
        self.after("pill", ms, |app| {
            app.model.borrow_mut().pill = None;
            app.draw();
        });
    }

    fn told(self: &Rc<Self>, run: u64, event: AgentEvent) {
        if let AgentEvent::Connected = event {
            self.draw_settings();
            return;
        }
        // Of one that was stopped.
        if run != self.model.borrow().run || !self.model.borrow().running {
            return;
        }
        match event {
            AgentEvent::Connected => {}
            AgentEvent::Thinking => {
                // What it shows the person stays until they have seen it.
                if !self.overlay.is_guiding() {
                    self.overlay.rest();
                }
                let title = "Thinking".to_owned();
                self.pill(State::Thinking, title, String::new());
            }
            AgentEvent::Doing { title, dry } => {
                let detail = if dry { "Preview: nothing is done".to_owned() } else { String::new() };
                self.pill(State::Acting, title, detail);
            }
            AgentEvent::Mark(mark) => {
                let shows = self.model.borrow().cfg.show_marks || mark.as_ref().is_some_and(|m| m.label.is_some());
                self.overlay.show(mark.filter(|_| shows));
                self.draw();
            }
            AgentEvent::NeedApproval { summary, reason, by_voice } => {
                {
                    let mut m = self.model.borrow_mut();
                    m.waiting = Waiting::Approval;
                    m.left = TO_APPROVE;
                    m.by_voice = by_voice;
                }
                let hint = match by_voice {
                    _ if !self.model.borrow().open || self.model.borrow().muted || !hears() => String::new(),
                    ByVoice::Yes => " You can say “confirm” or “cancel”.".to_owned(),
                    ByVoice::WithName => " You can say “Skydive, confirm” or “cancel”.".to_owned(),
                    ByVoice::ToSend => " You can say “Skydive, send it” or “cancel”.".to_owned(),
                    ByVoice::No => " Click to confirm.".to_owned(),
                };
                let end = if hint.is_empty() || reason.ends_with('.') { "" } else { "." };
                let reason = format!("{reason}{end}{hint}");
                self.pill(State::Asking, summary, reason);
                self.count_down();
            }
            AgentEvent::NeedAnswer { question } => {
                self.overlay.show(None);
                {
                    let mut m = self.model.borrow_mut();
                    m.waiting = Waiting::Answer;
                    m.answer = Some(question.clone());
                    m.pill = None;
                }
                self.speak(&question);
                self.open_bar();
                let status = "Type or say your answer.".to_owned();
                self.model.borrow_mut().status = status;
                self.draw();
                let listens = { let m = self.model.borrow(); m.open && !m.muted };
                if listens {
                    self.hear_answer();
                }
            }
            AgentEvent::Reply { text } if self.model.borrow().by == By::Next && text.trim().trim_matches(['.', '"', '“', '”']) == agent::NOT_FOR_US => {
                self.model.borrow_mut().not_for_us = true;
            }
            AgentEvent::Reply { text } => {
                self.speak(&text);
                let ms = (60 * text.chars().count() as u64).clamp(6000, 60_000);
                self.model.borrow_mut().answer = Some(text);
                self.draw();
                self.after("answer", ms, |app| {
                    app.model.borrow_mut().answer = None;
                    app.draw();
                });
            }
            AgentEvent::Failed { message } => {
                self.end(false);
                // It says it all by itself.
                let reading = (45 * message.chars().count() as u64).clamp(6000, 12_000);
                self.pill(State::Failed, message, String::new());
                self.hide_pill_after(reading);
                self.listen_for_next(reading.min(6000));
            }
            AgentEvent::Done { summary } => {
                let guides = self.overlay.is_guiding();
                self.end(guides);
                if std::mem::take(&mut self.model.borrow_mut().not_for_us) {
                    self.model.borrow_mut().pill = None;
                    self.draw();
                    return self.listen_for_next(0);
                }
                if guides {
                    self.after("guide", 12_000, |app| app.overlay.show(None));
                }
                if self.model.borrow().answer.is_some() {
                    self.cancel("pill");
                    self.model.borrow_mut().pill = None;
                    self.draw();
                } else {
                    self.pill(State::Done, summary, String::new());
                    self.hide_pill_after(2600);
                }
                let has_answer = self.model.borrow().answer.is_some();
                self.listen_for_next(if has_answer { 300 } else { 1500 });
            }
        }
    }

    /// What the program behind `--mcp` does (`cloud.rs`), shown as if it were done here.
    fn ordered(self: &Rc<Self>, order: Option<Order>) {
        let run = self.model.borrow().run;
        match order {
            None => self.quit(),
            Some(Order::Step { title, main }) => {
                if !self.model.borrow().running {
                    self.told_main.set(main);
                    self.begin(self.runs.next());
                }
                let run = self.model.borrow().run;
                self.told(run, AgentEvent::Doing { title, dry: false });
            }
            Some(Order::Mark { x, y, click }) => {
                let picture = if click { "click" } else { "moving" };
                self.told(run, AgentEvent::Mark(Some(agent::Mark { pointer: Some((x, y)), picture, ..Default::default() })));
            }
            Some(Order::Rest) => self.told(run, AgentEvent::Thinking),
            Some(Order::Cover { how, id }) => {
                let cover = match how {
                    How::Hidden => Cover::Hidden,
                    How::Through => Cover::Through,
                    How::Back => Cover::Back,
                };
                let (done, wait) = oneshot::channel();
                self.cover(cover, done);
                glib::MainContext::default().spawn_local(async move {
                    if wait.await.is_ok() && cover != Cover::Back {
                        cloud::tell(cloud::Told::Covered { id });
                    }
                });
            }
            Some(Order::Leave) if self.model.borrow().running => {
                self.end(false);
                self.cancel("resume");
                self.model.borrow_mut().paused = false;
                // The arrow goes into the cloud before that goes.
                self.hide_pill_after(500);
            }
            Some(Order::Leave) => {}
        }
    }

    fn speak(&self, text: &str) {
        let m = self.model.borrow();
        if m.cfg.voice_reply {
            self.tts.speak(text);
        }
    }

    /// Once the question was read out.
    fn hear_answer(self: &Rc<Self>) {
        self.after("next", 300, |app| {
            if app.model.borrow().waiting != Waiting::Answer {
            } else if app.tts.is_speaking() {
                app.hear_answer();
            } else if hears() {
                app.open_ear(Ear::Request);
            }
        });
    }

    /// Nobody there is a no.
    fn count_down(self: &Rc<Self>) {
        self.after("approval", 1000, |app| {
            let left = {
                let mut m = app.model.borrow_mut();
                if m.waiting != Waiting::Approval {
                    return;
                }
                m.left -= 1;
                m.left
            };
            if left == 0 {
                app.approve(false);
            } else {
                app.draw();
                app.count_down();
            }
        });
    }

    fn approve(self: &Rc<Self>, yes: bool) {
        if self.model.borrow().waiting != Waiting::Approval {
            return;
        }
        self.model.borrow_mut().waiting = Waiting::Nothing;
        self.cancel("approval");
        let _ = self.words.send(Word::Approve(yes));
        let title = "Thinking".to_owned();
        self.pill(State::Thinking, title, String::new());
    }

    // MARK: The person

    fn did(self: &Rc<Self>, deed: Deed) {
        if !self.model.borrow().running {
            return;
        }
        let is_waiting = self.model.borrow().waiting != Waiting::Nothing;
        match deed {
            // Once may be meant for the program in front.
            Deed::Escape => {
                let twice = self.escaped.replace(Some(Instant::now())).is_some_and(|t| t.elapsed() < Duration::from_secs(1));
                if twice || !person::is_seen() {
                    self.escaped.set(None);
                    self.interrupt("");
                }
            }
            _ if is_waiting => {}
            Deed::Key => self.give_way(),
            // Our own buttons are told of it a little later.
            Deed::Click => self.after("click", 90, |app| {
                let is_own = app.own_click.get().is_some_and(|t| t.elapsed() < Duration::from_millis(400));
                if !is_own && app.model.borrow().running && app.model.borrow().waiting == Waiting::Nothing {
                    app.give_way();
                }
            }),
        }
    }

    /// The person uses the computer too: it waits until they let go, and goes on.
    fn give_way(self: &Rc<Self>) {
        if self.model.borrow().bar {
            return;
        }
        self.runs.give_way(GIVES_WAY);
        if self.kind == Kind::Cloud {
            cloud::tell(cloud::Told::Busy { ms: GIVES_WAY.as_millis() as u64 });
        }
        if !std::mem::replace(&mut self.model.borrow_mut().paused, true) {
            let title = "Paused".to_owned();
            let detail = "Goes on when you let go. Esc twice to stop.".to_owned();
            self.pill(State::Paused, title, detail);
        }
        self.after("resume", GIVES_WAY.as_millis() as u64, |app| {
            app.model.borrow_mut().paused = false;
            let is_paused = matches!(app.model.borrow().pill, Some((State::Paused, ..)));
            if app.model.borrow().running && is_paused {
                let title = "Working".to_owned();
                app.pill(State::Thinking, title, String::new());
            }
        });
    }

    fn key(self: &Rc<Self>, event: ShortcutEvent) {
        match event {
            ShortcutEvent::Escape => self.did(Deed::Escape),
            ShortcutEvent::Refused(why) => {
                eprintln!("{why}");
                self.refused_shortcut.replace(Some(why.clone()));
                self.draw_settings();
                let title = "Shortcut".to_owned();
                self.pill(State::Failed, title, why);
                self.hide_pill_after(8000);
            }
            ShortcutEvent::Pressed => {
                // A key that is held is pressed again and again.
                let now = Instant::now();
                if let Some((since, _)) = self.held.get().filter(|h| h.1.elapsed() < Duration::from_millis(700)) {
                    return self.held.set(Some((since, now)));
                }
                self.held.set(Some((now, now)));
                self.toggle();
            }
            ShortcutEvent::Released => {
                let was_held = self.held.take().is_some_and(|h| h.0.elapsed() > HOLD);
                let mut m = self.model.borrow_mut();
                if was_held && m.listening && m.ear == Ear::Request {
                    // Held to say one thing: it leaves after that.
                    m.open = false;
                    m.stop_voice.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    /// The shortcut also closes what it opened, and stops what is being done.
    fn toggle(self: &Rc<Self>) {
        let (running, is_there) = { let m = self.model.borrow(); (m.running, m.open || m.bar) };
        if running {
            self.interrupt("");
        }
        if running || is_there {
            self.close();
        } else {
            self.call();
        }
    }

    fn tray(self: &Rc<Self>, order: tray::Order) {
        match order {
            tray::Order::Talk => self.toggle(),
            tray::Order::Welcome => self.greet(),
            tray::Order::Settings => self.open_settings(None),
            tray::Order::Stop if self.model.borrow().running => self.interrupt(""),
            tray::Order::Stop => self.tts.stop(),
            tray::Order::Quit => self.quit(),
        }
    }

    pub fn quit(&self) {
        self.runs.next();
        self.end_voice();
        self.app.quit();
    }

    fn message(self: &Rc<Self>, message: &Value) {
        match message["type"].as_str().unwrap_or("") {
            "ready" => {
                self.draw();
                if self.kind == Kind::Cloud {
                    cloud::tell(cloud::Told::Ready);
                }
            }
            // Nobody here would do what is asked: that is for the program that works.
            "write" | "submit" | "speak" if self.kind == Kind::Cloud => {}
            "places" => {
                let number = |v: &Value| v.as_f64().unwrap_or(0.0).round() as i32;
                let mut places = Vec::new();
                let mut glass = Vec::new();
                for p in message["places"].as_array().into_iter().flatten() {
                    let rect = cairo::RectangleInt::new(number(&p[0]), number(&p[1]), number(&p[2]), number(&p[3]));
                    if message["mark"].as_bool().unwrap_or(false) && places.is_empty() {
                        let (x, y) = (rect.x() + rect.width() / 2, rect.y() + rect.height() / 2);
                        self.overlay.set_home((f64::from(x - PANEL.0 / 2), f64::from(y + 4)));
                    }
                    places.push(rect);
                    if p[5].as_bool().unwrap_or(false) {
                        glass.push((rect, number(&p[4])));
                    }
                }
                self.places.replace(places);
                self.glass.replace(glass);
                self.apply_region();
            }
            "pulled" => self.pull((message["x"].as_f64().unwrap_or(0.0), message["y"].as_f64().unwrap_or(0.0))),
            "submit" => self.submit(message["text"].as_str().unwrap_or("").to_owned(), By::Keys),
            "typed" if !self.model.borrow().muted => {
                self.model.borrow_mut().muted = true;
                self.end_voice();
                self.model.borrow_mut().status = "Ready. Speak or type.".to_owned();
                self.draw();
            }
            "speak" => {
                if self.model.borrow().listening {
                    self.model.borrow_mut().muted = true;
                    self.end_voice();
                    self.draw();
                } else if hears() {
                    {
                        let mut m = self.model.borrow_mut();
                        (m.open, m.muted, m.asked) = (true, false, false);
                    }
                    self.renew();
                    self.listen("");
                } else {
                    self.model.borrow_mut().status = "The microphone needs the speech model and parec.".to_owned();
                    self.draw();
                }
            }
            // The mark or its words were clicked: the person wants to write.
            "write" => {
                let m = self.model.borrow();
                let may = !m.bar && m.waiting != Waiting::Approval;
                drop(m);
                if may {
                    self.open_bar();
                }
            }
            // The cross on the mark: it is gone, and so is what it was doing.
            "close" => {
                if self.model.borrow().running {
                    self.interrupt("");
                }
                self.close();
            }
            "close_bar" => {
                if self.model.borrow().waiting == Waiting::Answer {
                    self.interrupt("");
                } else if self.model.borrow().running {
                    self.close_bar();
                    self.listen_for_orders();
                } else {
                    self.close();
                }
            }
            "stop" => {
                if self.model.borrow().running {
                    self.interrupt("");
                } else {
                    self.close();
                }
            }
            "approve" => self.approve(true),
            "deny" => self.approve(false),
            // It is being read.
            "reading" => self.cancel("answer"),
            "close_answer" => {
                self.cancel("answer");
                if self.overlay.is_guiding() && !self.model.borrow().running {
                    self.overlay.show(None);
                }
                self.tts.stop();
                self.model.borrow_mut().answer = None;
                self.draw();
            }
            _ => {}
        }
    }

    // MARK: Settings

    /// The first time, there is nobody to think yet.
    fn welcome(self: &Rc<Self>) {
        let provider = self.model.borrow().cfg.provider;
        if std::env::args().any(|a| a == "--settings") {
            let section = std::env::var("SKYDIVE_SETTINGS_SECTION").ok().filter(|s| !s.is_empty());
            self.open_settings(section.as_deref());
        }
        let app = Rc::downgrade(self);
        let (done, wait) = oneshot::channel();
        self.rt.spawn(async move {
            secrets::load(provider.id()).await;
            let _ = done.send(());
        });
        glib::MainContext::default().spawn_local(async move {
            let _ = wait.await;
            let Some(app) = app.upgrade() else { return };
            let is_ready = app.model.borrow().cfg.is_ready();
            if !is_ready {
                app.greet();
            } else {
                app.draw_settings();
                // Who starts it wants it. With the computer it starts in silence.
                if !std::env::args().any(|a| a == "--quiet" || a == "--settings") && !app.model.borrow().open {
                    app.call();
                }
            }
            app.rest();
        });
    }

    /// The first settings, one after the other.
    fn greet(self: &Rc<Self>) {
        self.model.borrow_mut().greets = true;
        self.open_settings(Some("provider"));
        self.draw_settings();
    }

    /// The one that Settings shows: chosen, and maybe not saved yet.
    fn shown(&self) -> Config {
        let m = self.model.borrow();
        m.draft.as_ref().unwrap_or(&m.cfg).clone()
    }

    /// Changes only what Settings shows, until it is saved.
    fn edit(&self, change: impl FnOnce(&mut Config)) {
        let mut shown = self.shown();
        change(&mut shown);
        let mut m = self.model.borrow_mut();
        let about = |c: &Config| (c.provider, c.model.clone(), c.api_base.clone(), c.agent_command.clone());
        m.draft = (about(&shown) != about(&m.cfg)).then_some(shown);
    }

    fn keep_draft(&self) -> Result<(), String> {
        let mut m = self.model.borrow_mut();
        if let Some(draft) = m.draft.take() {
            m.cfg = Config { provider: draft.provider, model: draft.model, api_base: draft.api_base, agent_command: draft.agent_command, api_key_override: draft.api_key_override, ..m.cfg.clone() };
        }
        m.cfg.save()
    }

    pub fn open_settings(self: &Rc<Self>, section: Option<&str>) {
        if let Some((window, view)) = self.settings.borrow().as_ref() {
            window.present();
            if let Some(section) = section {
                run_script(view, "go", &json!(section));
            }
            return;
        }
        self.load_models();
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("Skydive Linux Settings");
        // The page has its own title; with one of ours, though empty, the system adds none, and the edges still resize it.
        let title = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        title.set_size_request(0, 0);
        title.show();
        window.set_titlebar(Some(&title));
        window.set_default_size(860, 640);
        window.set_size_request(640, 460);
        if let Some(screen) = gtk::prelude::WidgetExt::screen(&window) {
            window.set_visual(screen.rgba_visual().as_ref());
        }
        let look = gtk::CssProvider::new();
        let _ = look.load_from_data(b"window.skydive { background: transparent; } window.skydive decoration { background: transparent; border: 0; border-radius: 14px; } window.skydive .titlebar, window.skydive headerbar { min-height: 0; padding: 0; margin: 0; border: 0; background: transparent; box-shadow: none; }");
        window.style_context().add_class("skydive");
        if let Some(screen) = gtk::prelude::WidgetExt::screen(&window) {
            gtk::StyleContext::add_provider_for_screen(&screen, &look, gtk::STYLE_PROVIDER_PRIORITY_USER);
        }
        let (view, messages) = page(include_str!("../ui/settings.html"));
        window.add(&view);
        self.app.add_window(&window);
        listen(self, messages, |app, message| app.set(&message));
        let app = Rc::downgrade(self);
        window.connect_destroy(move |_| {
            if let Some(app) = app.upgrade() {
                app.settings.replace(None);
                let mut m = app.model.borrow_mut();
                (m.draft, m.greets) = (None, false);
            }
        });
        let first = section.unwrap_or("provider").to_owned();
        self.pending_section.replace(Some(first));
        self.settings.replace(Some((window.clone(), view)));
        window.show_all();
        window.present();
    }

    fn draw_settings(&self) {
        let Some((_, view)) = &*self.settings.borrow() else { return };
        let m = self.model.borrow();
        let c = m.draft.as_ref().unwrap_or(&m.cfg);
        let of_plan = chatgpt::models();
        let mut presets: Vec<_> = PRESET_MODELS
            .iter()
            .filter(|p| p.provider != Provider::ChatGpt || of_plan.is_empty())
            .map(|p| json!({"id": p.id, "label": p.label, "provider": p.provider.id()}))
            .collect();
        presets.extend(of_plan.iter().map(|(id, label)| json!({"id": id, "label": label, "provider": chatgpt::SLOT})));
        let of_program = outside::models(c.provider);
        presets.extend(of_program.iter().map(|(id, label)| json!({"id": id, "label": label, "provider": c.provider.id()})));
        let (signed_in, email) = chatgpt::who();
        let program = outside::program(c);
        let providers: Vec<_> = Provider::all().iter().map(|p| json!({"id": p.id(), "label": p.label(), "needsKey": p.env_key_name().is_some(), "isPlan": p.is_plan()})).collect();
        let state = json!({
            "dark": match c.theme.as_str() { "light" => false, "dark" => true, _ => m.dark },
            "providers": providers, "presets": presets,
            "provider": c.provider.id(), "model": c.wire_model(), "api_base": c.api_base, "default_base": Config { api_base: String::new(), ..c.clone() }.effective_api_base(),
            "has_key": c.resolve_api_key().is_some(),
            "plan": {"in": signed_in, "email": email, "waits": self.signing.borrow().is_some()},
            "program": program.map(|p| json!({"name": p.run.first(), "sign_in": p.sign_in, "is_there": outside::is_installed(c), "command": c.agent_command})),
            "unsaved": m.draft.is_some(), "greets": m.greets,
            "asks": Ask::ALL.map(|a| json!({"id": a, "on": c.asks_before.contains(&a)})), "every_step": c.safety == SafetyMode::AskEveryStep,
            "decision_base": c.decision_base, "decision_model": c.decision_model,
            "asks_changed": c.asks_before.len() != Ask::DEFAULT.len() || Ask::DEFAULT.iter().any(|a| !c.asks_before.contains(a)),
            "opens_typing": c.opens_typing, "pace": c.pace, "instructions": c.instructions, "paste": c.paste, "follow_up": c.follow_up, "follow_up_seconds": c.follow_up_seconds,
            "lower_sound": c.lower_sound, "keep_voice": c.keep_voice, "words": c.words, "wake": c.wake, "wake_names": c.wake_names,
            "voice_size": std::fs::metadata(voice::path()).map_or(0, |f| f.len() / 1_000_000), "computer": computer(),
            "default_shortcut": Config::default().global_shortcut, "tests_microphone": m.ear == Ear::Test && !m.stop_voice.load(Ordering::Relaxed),
            "mode": c.mode, "voice_input": c.voice_input, "hears": c.model_supports_audio(),
            "voice_reply": c.voice_reply, "max_steps": c.max_steps,
            "shortcut": c.global_shortcut, "refused": *self.refused_shortcut.borrow(),
            "theme": c.theme, "show_marks": c.show_marks,
            "way": self.desktop.name(), "connected": self.desktop.is_connected(), "sees_person": person::is_seen(), "accessible": crate::access::is_reachable(),
            "voice_model": voice::model(), "has_voice": voice::path().is_file(), "has_microphone": glib::find_program_in_path("parec").is_some(),
            "autostart": autostart().is_some_and(|f| f.exists()), "version": env!("CARGO_PKG_VERSION"),
            "myself": std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
        });
        run_script(view, "draw", &state);
    }

    fn notice(&self, about: &str, good: bool, text: &str) {
        if let Some((_, view)) = &*self.settings.borrow() {
            run_script(view, "notice", &json!({"about": about, "good": good, "text": text}));
        }
    }

    fn set(self: &Rc<Self>, message: &Value) {
        let text = message["value"].as_str().unwrap_or("").trim().to_owned();
        let on = message["value"].as_bool().unwrap_or(false);
        let kind = message["type"].as_str().unwrap_or("");
        match kind {
            "ready" => {
                if let Some(section) = self.pending_section.borrow_mut().take() {
                    if let Some((_, view)) = &*self.settings.borrow() {
                        run_script(view, "go", &json!(section));
                    }
                }
                return self.draw_settings();
            }
            "close" => {
                let window = self.settings.borrow().as_ref().map(|s| s.0.clone());
                if let Some(window) = window {
                    window.close();
                }
                return;
            }
            "drag" => {
                if let Some((window, _)) = &*self.settings.borrow() {
                    let at = |i: usize| message["at"][i].as_f64().unwrap_or(0.0) as i32;
                    window.begin_move_drag(1, at(0), at(1), gtk::current_event_time());
                }
                return;
            }
            "connect" => return drop(self.commands.send(AgentCommand::Connect)),
            "reset" => {
                self.model.borrow_mut().cfg.portal_restore_token = None;
                let _ = self.commands.send(AgentCommand::Reset);
            }
            "forget" => {
                let _ = self.commands.send(AgentCommand::ClearHistory);
                let done = "The conversation was forgotten.".to_owned();
                return self.notice("forget", true, &done);
            }
            "quit" => return self.quit(),
            "key" => return self.save_provider(text),
            "greet" => return self.greet(),
            "sound_settings" => return self.open_sound_settings(),
            "test_microphone" => {
                if self.model.borrow().running || !hears() {
                    return;
                }
                let speak = "Say something…".to_owned();
                self.notice("microphone", true, &speak);
                self.open_ear(Ear::Test);
                return self.draw_settings();
            }
            "sign_in" => return self.sign_in(on),
            "sign_out" => return self.sign_out(),
            "usage" => return drop(crate::desktop::browse("https://chatgpt.com/settings/usage")),
            "stay_out" => {
                if let Some(attempt) = self.signing.take() {
                    attempt.abort();
                }
                return self.draw_settings();
            }
            "autostart" => {
                if let Err(e) = set_autostart(on) {
                    self.notice("autostart", false, &e);
                }
            }
            _ => {}
        }
        if kind == "decision_base" && !crate::decide::is_fine(&text) {
            return self.notice("decision", false, "Address not accepted. Use https://. http:// only works for this computer.");
        }
        if kind == "test_decision" {
            let cfg = self.model.borrow().cfg.clone();
            self.notice("decision", true, "Testing…");
            return self.later(crate::decide::check(cfg), |app, done| match done {
                Ok(ms) => app.notice("decision", true, &format!("It works, {ms} ms.")),
                Err(e) => app.notice("decision", false, &format!("It did not work: {e}.")),
            });
        }
        if matches!(kind, "provider" | "model" | "api_base" | "agent_command") {
            self.edit(|c| match kind {
                "model" => c.model = text.clone(),
                "api_base" => c.api_base = text.clone(),
                "agent_command" => c.agent_command = text.clone(),
                _ => {
                    if let Some(provider) = Provider::from_id(&text).filter(|p| *p != c.provider) {
                        c.provider = provider;
                        c.api_base.clear();
                        c.api_key_override = None;
                        c.model = PRESET_MODELS.iter().find(|p| p.provider == provider).map_or(String::new(), |p| p.id.into());
                    }
                }
            });
            // Back at the saved one, all of it is as it was saved.
            if kind == "provider" && self.shown().provider == self.model.borrow().cfg.provider {
                self.model.borrow_mut().draft = None;
            }
            if kind == "provider" {
                self.notice("key", true, "");
                // It may already have a key in the keyring.
                let provider = self.shown().provider;
                self.later(async move { secrets::load(provider.id()).await }, |app, ()| {
                    app.draw_settings();
                    app.load_models();
                });
            }
            return self.draw_settings();
        }
        {
            let mut m = self.model.borrow_mut();
            let c = &mut m.cfg;
            let from_json = |v: &Value| v.clone();
            match kind {
                "mode" => c.mode = serde_json::from_value(from_json(&message["value"])).unwrap_or(AgentMode::Act),
                "every_step" => c.safety = if on { SafetyMode::AskEveryStep } else { SafetyMode::AskRisky },
                "asks_default" => c.asks_before = Ask::DEFAULT.to_vec(),
                "ask" => {
                    if let Ok(ask) = serde_json::from_value::<Ask>(message["about"].clone()) {
                        c.asks_before.retain(|a| *a != ask);
                        if on {
                            c.asks_before.push(ask);
                        }
                    }
                }
                "opens_typing" => c.opens_typing = text == "typing",
                "decision_base" => c.decision_base = text.clone(),
                "decision_model" => c.decision_model = text.chars().take(200).collect(),
                "pace" => c.pace = serde_json::from_value(message["value"].clone()).unwrap_or(Pace::Balanced),
                "instructions" => c.instructions = text.chars().take(4000).collect(),
                "paste" => c.paste = text == "paste",
                "follow_up" => c.follow_up = on,
                "follow_up_seconds" => c.follow_up_seconds = text.parse().unwrap_or(0).min(3600),
                "lower_sound" => c.lower_sound = on,
                "keep_voice" => c.keep_voice = on,
                "words" => c.words = text.chars().take(400).collect(),
                "wake" => c.wake = on,
                // With none left there is nothing to call it by.
                "wake_names" => c.wake_names = if text.is_empty() { crate::config::NAMES.into() } else { text.chars().take(200).collect() },
                "voice_input" => c.voice_input = serde_json::from_value(from_json(&message["value"])).unwrap_or(VoiceInputMode::LocalWhisper),
                "voice_reply" => c.voice_reply = on,
                "show_marks" => c.show_marks = on,
                "theme" => c.theme = text.clone(),
                "max_steps" => c.max_steps = message["value"].as_u64().unwrap_or(25).clamp(1, 100) as usize,
                "shortcut" if crate::desktop::shortcuts::qt_key(&text).is_some() => {
                    c.global_shortcut = text.clone();
                    self.refused_shortcut.replace(None);
                    if let Some(shortcuts) = &self.shortcuts {
                        shortcuts.set(&text);
                    }
                }
                _ => {}
            }
        }
        let saved = self.model.borrow().cfg.save();
        if let Err(e) = saved {
            self.notice("save", false, &e);
        }
        let (speech, look) = { let m = self.model.borrow(); (speech_of(&m.cfg), look_of(&m.cfg)) };
        if let Ok(mut now) = self.speech.write() {
            *now = speech;
        }
        self.tray_look.send_if_modified(|now| { let is_new = *now != look; *now = look; is_new });
        if matches!(kind, "wake" | "wake_names") {
            let m = self.model.borrow();
            let listens = m.ear == Ear::Name;
            drop(m);
            if listens {
                self.end_voice();
            }
            self.rest();
        }
        self.draw_settings();
        self.draw();
    }

    /// Out of the thread that draws, and back.
    fn later<T: Send + 'static>(self: &Rc<Self>, work: impl std::future::Future<Output = T> + Send + 'static, then: impl FnOnce(&Rc<App>, T) + 'static) {
        let app = Rc::downgrade(self);
        let (done, wait) = oneshot::channel();
        self.rt.spawn(async move { drop(done.send(work.await)) });
        glib::MainContext::default().spawn_local(async move {
            if let (Ok(result), Some(app)) = (wait.await, app.upgrade()) {
                then(&app, result);
            }
        });
    }

    /// The models of the account that is signed in.
    fn load_models(self: &Rc<Self>) {
        if self.shown().provider != Provider::ChatGpt || !chatgpt::who().0 || !chatgpt::models().is_empty() {
            return;
        }
        self.later(chatgpt_plan(|plan| async move { plan.load_models().await }), |app, loaded| {
            if let Err(e) = loaded {
                app.notice("key", false, &e);
            }
            // The one that was chosen may not be in this plan.
            let models = chatgpt::models();
            let chosen = app.shown().wire_model();
            if !models.is_empty() && !models.iter().any(|m| m.0 == chosen) {
                let quick = models.iter().find(|m| m.0.contains("luna")).unwrap_or(&models[0]);
                let is_saved = app.model.borrow().draft.is_none();
                app.edit(|c| c.model = quick.0.clone());
                if is_saved {
                    let _ = app.keep_draft();
                }
            }
            app.draw_settings();
        });
    }

    /// The person signs in and agrees in the browser; nothing of it is seen here.
    fn sign_in(self: &Rc<Self>, other_account: bool) {
        let attempt = self.rt.spawn(chatgpt_plan(move |plan| async move { plan.sign_in(other_account, crate::desktop::browse).await }));
        if let Some(before) = self.signing.replace(Some(attempt.abort_handle())) {
            before.abort();
        }
        let waiting = "Waiting for you to agree in the browser…".to_owned();
        self.notice("key", true, &waiting);
        self.draw_settings();
        self.later(attempt, |app, ended| {
            // Given up, or begun again.
            let Ok(ended) = ended else { return };
            app.signing.replace(None);
            match ended {
                Ok(_) => {
                    // Signing in to it is choosing it.
                    app.edit(|c| c.provider = Provider::ChatGpt);
                    let _ = app.keep_draft();
                    let text = "Requests now use your ChatGPT plan.".to_owned();
                    app.notice("key", true, &text);
                    app.load_models();
                }
                Err(e) => app.notice("key", false, &e),
            }
            app.draw_settings();
            if let Some((window, _)) = &*app.settings.borrow() {
                window.present();
            }
        });
    }

    fn sign_out(self: &Rc<Self>) {
        self.later(chatgpt_plan(|plan| async move { plan.sign_out().await }), |app, out| {
            match out {
                Ok(true) => app.notice("key", true, "Signed out."),
                Ok(false) => app.notice("key", false, "Signed out here, but OpenAI did not confirm it. You can also remove it in the ChatGPT settings."),
                Err(e) => app.notice("key", false, &e),
            }
            app.draw_settings();
        });
    }

    /// All of it or nothing, and then the test.
    fn save_provider(self: &Rc<Self>, key: String) {
        let shown = self.shown();
        let provider = shown.provider;
        let is_near = ["http://localhost", "http://127.0.0.1", "http://[::1]"].iter().any(|h| shown.api_base.starts_with(h));
        let refusal = if shown.model.trim().is_empty() && !provider.is_program() {
            "Choose or enter the model before saving.".to_owned()
        } else if !(shown.api_base.is_empty() || shown.api_base.starts_with("https://") || is_near) || shown.api_base.contains(' ') {
            "Address not accepted. Use https://, without spaces. http:// only works for this computer.".to_owned()
        } else if provider == Provider::OtherAgent && shown.agent_command.trim().is_empty() {
            "Enter the command of the program.".to_owned()
        } else if key.is_empty() && provider.env_key_name().is_some() && provider != Provider::Custom && shown.resolve_api_key().is_none() {
            "Paste the key first.".to_owned()
        } else {
            String::new()
        };
        if !refusal.is_empty() {
            return self.notice("key", false, &refusal);
        }
        let given = key.clone();
        let save = async move { if given.is_empty() { Ok(()) } else { secrets::save(provider.id(), provider.label(), &given).await.map_err(|e| e.to_string()) } };
        self.later(save, move |app, saved| {
            // Another one was chosen meanwhile.
            if app.shown().provider != provider {
                return;
            }
            // Without a keyring it is kept in the file of the settings, which only this person can read.
            if !key.is_empty() {
                let mut m = app.model.borrow_mut();
                let kept = saved.is_err().then_some(key);
                match &mut m.draft {
                    Some(draft) => draft.api_key_override = kept,
                    None => m.cfg.api_key_override = kept,
                }
            }
            if let Err(e) = app.keep_draft() {
                return app.notice("key", false, &e);
            }
            app.draw_settings();
            app.test();
        });
    }

    fn open_sound_settings(&self) {
        // Plasma and GNOME may both be installed: the one that is running, then whatever there is.
        let known: [(&str, &[&str]); 9] = [
            ("KDE", &["systemsettings", "kcm_pulseaudio"]),
            ("KDE", &["systemsettings5", "kcm_pulseaudio"]),
            ("GNOME", &["gnome-control-center", "sound"]),
            ("CINNAMON", &["cinnamon-settings", "sound"]),
            ("MATE", &["mate-volume-control"]),
            ("", &["pavucontrol"]),
            ("", &["pavucontrol-qt"]),
            ("", &["pwvucontrol"]),
            ("", &["gnome-control-center", "sound"]),
        ];
        let is_there = |c: &&(&str, &[&str])| crate::desktop::is_desktop(c.0) && glib::find_program_in_path(c.1[0]).is_some();
        if let Some((_, command)) = known.iter().find(is_there) {
            let _ = std::process::Command::new(command[0]).args(&command[1..]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        }
    }

    fn test(self: &Rc<Self>) {
        let cfg = self.model.borrow().cfg.clone();
        let trying = "Trying…".to_owned();
        self.notice("key", true, &trying);
        let ask = async move {
            if cfg.provider.is_program() {
                return outside::try_it(&cfg).await.map(|_| cfg.short_model_name());
            }
            secrets::load(cfg.provider.id()).await;
            let message = crate::llm::Message::user_text("Reply with the single word: ok");
            crate::llm::LlmClient::new().chat(&cfg, &[message], &[]).await.map(|_| cfg.short_model_name())
        };
        self.later(ask, |app, answer| match answer {
            Ok(model) => {
                let text = "works. You are ready.".to_owned();
                app.notice("key", true, &format!("{model} {text}"));
                app.draw_settings();
            }
            Err(e) => app.notice("key", false, &e),
        });
    }
}

async fn chatgpt_plan<F: std::future::Future>(work: impl FnOnce(chatgpt::Plan) -> F) -> F::Output {
    work(chatgpt::Plan::new(reqwest::Client::new())).await
}

thread_local! {
    static CURRENT: RefCell<Weak<App>> = const { RefCell::new(Weak::new()) };
}

/// What `skydive-linux --talk` and `--stop` ask of the one that runs, for the desktops where the person ties the keys themselves.
pub fn order(name: &str) {
    if let Some(app) = CURRENT.with_borrow(Weak::upgrade) {
        match name {
            "talk" => app.toggle(),
            _ => app.key(ShortcutEvent::Escape),
        }
    }
}

pub fn show_settings() {
    if let Some(app) = CURRENT.with_borrow(Weak::upgrade) {
        app.open_settings(None);
    }
}

/// Its processor, its memory and its system.
fn computer() -> String {
    let read = |file: &str| std::fs::read_to_string(file).unwrap_or_default();
    let value = |text: &str, name: &str| text.lines().find_map(|l| l.strip_prefix(name)).map(|v| v.trim_matches([' ', '\t', ':', '=', '"']).to_owned()).unwrap_or_default();
    let memory = value(&read("/proc/meminfo"), "MemTotal").trim_end_matches(" kB").parse::<f64>().unwrap_or(0.0) / 1_048_576.0;
    format!("{}, {:.0} GB, {}", value(&read("/proc/cpuinfo"), "model name"), memory, value(&read("/etc/os-release"), "PRETTY_NAME"))
}

fn autostart() -> Option<std::path::PathBuf> {
    Some(glib::user_config_dir().join("autostart/skydive-linux.desktop"))
}

fn set_autostart(on: bool) -> Result<(), String> {
    let file = autostart().ok_or("HOME is not set.")?;
    if !on {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let entry = format!("[Desktop Entry]\nType=Application\nName=Skydive Linux\nExec=\"{}\" --quiet\nIcon=skydive-linux\n", program.display());
    std::fs::write(file, entry).map_err(|e| e.to_string())
}
