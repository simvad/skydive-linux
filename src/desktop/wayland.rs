//! GNOME, and any Wayland desktop that lets programs act only when the person allows it. Combined RemoteDesktop + ScreenCast portal driver (zbus 5) with PipeWire PNG streaming.
//! Self-framing PNG stream decoding adapted from lymvista/DeskDive (MIT OR Apache-2.0).

use crate::desktop::{
    clipboard, hand, keymap, keys,
    kwin::{covered, Cover, Covered, Curtain},
};
use base64::Engine;
use futures::StreamExt;
use image::{codecs::jpeg::JpegEncoder, DynamicImage, GenericImageView, ImageFormat};
use std::{
    collections::HashMap,
    io::Cursor,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt};
use zbus::{
    zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value},
    Connection, MatchRule, MessageStream,
};

const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const FRAME_LIMIT: usize = 64 * 1024 * 1024;
const MAX_SEND_WIDTH: u32 = 1280;

#[derive(Clone, Debug)]
pub struct CapturedFrame {
    pub jpeg_b64: String,
    pub orig_w: u32,
    pub orig_h: u32,
    pub logical_x: i32,
    pub logical_y: i32,
    pub logical_w: u32,
    pub logical_h: u32,
}

#[derive(Clone)]
struct RawPngFrame {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    captured_at: Instant,
}

#[derive(Clone, Debug)]
struct StreamInfo {
    node_id: u32,
    target_arg: String,
    logical_x: i32,
    logical_y: i32,
    logical_w: u32,
    logical_h: u32,
}

struct PortalSession {
    bus: Connection,
    session_path: OwnedObjectPath,
    stream: StreamInfo,
    gst_child: tokio::process::Child,
    stop: Arc<AtomicBool>,
}

pub type TokenCallback = Arc<dyn Fn(String) + Send + Sync + 'static>;

#[derive(Clone)]
pub struct WaylandPortal {
    inner: Arc<tokio::sync::Mutex<Option<PortalSession>>>,
    latest: Arc<RwLock<Option<RawPngFrame>>>,
    connected: Arc<AtomicBool>,
    restore_token: Arc<RwLock<Option<String>>>,
    on_token: TokenCallback,
    curtain: Arc<RwLock<Option<Curtain>>>,
}

impl WaylandPortal {
    pub fn new(initial_token: Option<String>, on_token: TokenCallback) -> Self {
        Self {
            inner: Arc::new(tokio::sync::Mutex::new(None)),
            latest: Arc::new(RwLock::new(None)),
            connected: Arc::new(AtomicBool::new(false)),
            restore_token: Arc::new(RwLock::new(initial_token)),
            on_token,
            curtain: Arc::default(),
        }
    }

    pub fn set_curtain(&self, curtain: Curtain) {
        *self.curtain.write().unwrap() = Some(curtain);
    }

    pub(super) async fn cover(&self, cover: Cover) -> Covered {
        let curtain = self.curtain.read().unwrap().clone();
        covered(curtain, cover).await
    }

    pub async fn is_free(&self) -> bool {
        match Connection::session().await {
            Ok(bus) => !super::is_locked(&bus).await,
            Err(_) => true,
        }
    }

    pub(super) async fn may_act(&self) -> Result<(), String> {
        match Connection::session().await {
            Ok(bus) => super::may_act(&bus).await,
            Err(_) => Ok(()),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn has_frame(&self) -> bool {
        self.latest.read().map(|g| g.is_some()).unwrap_or(false)
    }

    pub async fn connect(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        if let Some(sess) = guard.as_ref() {
            if !sess.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
        }
        *guard = None;
        self.connected.store(false, Ordering::Relaxed);

        let token = self.restore_token.read().ok().and_then(|g| g.clone());
        let (session, new_token) = open_combined_session(token, self.latest.clone()).await?;
        if let Some(tok) = new_token {
            if let Ok(mut w) = self.restore_token.write() {
                *w = Some(tok.clone());
            }
            (self.on_token)(tok);
        }
        // GNOME makes the mouse and the keyboard of the session when they are first used, and programs that hear of them only then miss
        // what comes right after. So first a movement to nowhere, and Shift alone, which writes nothing.
        let nothing: HashMap<&str, Value<'_>> = HashMap::new();
        let (bus, path) = (&session.bus, &session.session_path);
        let _ = bus.call_method(Some(PORTAL_SERVICE), PORTAL_PATH, Some(REMOTE_DESKTOP), "NotifyPointerMotion", &(path, &nothing, 0f64, 0f64)).await;
        for state in [1u32, 0] {
            let _ = bus.call_method(Some(PORTAL_SERVICE), PORTAL_PATH, Some(REMOTE_DESKTOP), "NotifyKeyboardKeycode", &(path, &nothing, hand::LEFT_SHIFT as i32, state)).await;
        }
        *guard = Some(session);
        self.connected.store(true, Ordering::Relaxed);

        // Wait briefly for the first PipeWire frame to arrive.
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if self.has_frame() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        Ok(())
    }

    pub async fn disconnect(&self) {
        let mut guard = self.inner.lock().await;
        if let Some(mut sess) = guard.take() {
            sess.stop.store(true, Ordering::Relaxed);
            let _ = sess.gst_child.kill().await;
            let _ = sess
                .bus
                .call_method(
                    Some(PORTAL_SERVICE),
                    &sess.session_path,
                    Some(SESSION_IFACE),
                    "Close",
                    &(),
                )
                .await;
        }
        if let Ok(mut f) = self.latest.write() {
            *f = None;
        }
        self.connected.store(false, Ordering::Relaxed);
    }

    pub async fn reset(&self) -> Result<(), String> {
        self.disconnect().await;
        if let Ok(mut w) = self.restore_token.write() {
            *w = None;
        }
        self.connect().await
    }

    pub async fn capture_frame(&self, allow_portal_prompt: bool) -> Result<CapturedFrame, String> {
        if allow_portal_prompt && !self.is_connected() {
            self.connect().await?;
        }
        if self.is_connected() {
            let _covered = self.cover(Cover::Hidden).await;
            // Without our own windows: a picture that began before they were gone may still come.
            let wanted = Instant::now() + Duration::from_millis(180);
            let latest = || self.latest.read().ok().and_then(|g| g.clone());
            let raw = loop {
                match latest() {
                    Some(frame) if frame.captured_at >= wanted => break Some(frame),
                    // Where nothing moves, nothing new comes.
                    last if wanted.elapsed() > Duration::from_millis(500) => break last,
                    _ => tokio::time::sleep(Duration::from_millis(30)).await,
                }
            };
            if let Some(frame) = raw {
                let geom = self
                    .inner
                    .lock()
                    .await
                    .as_ref()
                    .map(|s| {
                        (
                            s.stream.logical_x,
                            s.stream.logical_y,
                            s.stream.logical_w,
                            s.stream.logical_h,
                        )
                    })
                    .unwrap_or((0, 0, frame.width, frame.height));
                return encode_jpeg_frame(&frame.bytes, geom);
            }
        }
        // Fallback capture-only snapshot (KDE spectacle or wlroots grim) without opening a portal dialog.
        tokio::task::spawn_blocking(fallback_capture_png)
            .await
            .map_err(|e| e.to_string())?
            .and_then(|bytes| {
                let (w, h) = image::ImageReader::with_format(Cursor::new(&bytes), ImageFormat::Png).into_dimensions().map_err(|e| e.to_string())?;
                encode_jpeg_frame(&bytes, (0, 0, w, h))
            })
    }

    pub async fn move_mouse(&self, nx: f64, ny: f64) -> Result<(), String> {
        self.connect().await?;
        let (bus, session, stream) = self.session_tuple().await?;
        let (x, y) = keys::denormalize(nx, ny, stream.logical_w, stream.logical_h);
        let opts: HashMap<&str, Value<'_>> = HashMap::new();
        bus.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "NotifyPointerMotionAbsolute",
            &(&session, opts, stream.node_id, x, y),
        )
        .await
        .map_err(|e| format!("Could not move the mouse: {e}"))?;
        Ok(())
    }

    pub async fn click(&self, nx: f64, ny: f64, button: &str, double: bool) -> Result<(), String> {
        self.may_act().await?;
        self.connect().await?;
        let (bus, session, stream) = self.session_tuple().await?;
        let (x, y) = keys::denormalize(nx, ny, stream.logical_w, stream.logical_h);
        let btn = keys::mouse_button_evdev(button);
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        bus.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "NotifyPointerMotionAbsolute",
            &(&session, empty.clone(), stream.node_id, x, y),
        )
        .await
        .map_err(|e| format!("Could not place the mouse: {e}"))?;
        tokio::time::sleep(Duration::from_millis(28)).await;

        let count = if double { 2 } else { 1 };
        for i in 0..count {
            bus.call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP),
                "NotifyPointerButton",
                &(&session, empty.clone(), btn, 1u32),
            )
            .await
            .map_err(|e| format!("Could not click: {e}"))?;
            tokio::time::sleep(Duration::from_millis(25)).await;
            bus.call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP),
                "NotifyPointerButton",
                &(&session, empty.clone(), btn, 0u32),
            )
            .await
            .map_err(|e| format!("Could not let go of the button: {e}"))?;
            if i + 1 < count {
                tokio::time::sleep(Duration::from_millis(55)).await;
            }
        }
        Ok(())
    }

    pub async fn drag(&self, x1: f64, y1: f64, x2: f64, y2: f64) -> Result<(), String> {
        self.may_act().await?;
        self.connect().await?;
        let (bus, session, stream) = self.session_tuple().await?;
        let (sx, sy) = keys::denormalize(x1, y1, stream.logical_w, stream.logical_h);
        let (ex, ey) = keys::denormalize(x2, y2, stream.logical_w, stream.logical_h);
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        bus.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "NotifyPointerMotionAbsolute",
            &(&session, empty.clone(), stream.node_id, sx, sy),
        )
        .await
        .map_err(|e| format!("Could not start dragging: {e}"))?;
        tokio::time::sleep(Duration::from_millis(25)).await;
        bus.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "NotifyPointerButton",
            &(&session, empty.clone(), keys::BTN_LEFT, 1u32),
        )
        .await
        .map_err(|e| format!("Could not press to drag: {e}"))?;
        let steps = 12;
        for step in 1..=steps {
            let t = step as f64 / steps as f64;
            let cx = sx + (ex - sx) * t;
            let cy = sy + (ey - sy) * t;
            let _ = bus
                .call_method(
                    Some(PORTAL_SERVICE),
                    PORTAL_PATH,
                    Some(REMOTE_DESKTOP),
                    "NotifyPointerMotionAbsolute",
                    &(&session, empty.clone(), stream.node_id, cx, cy),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(16)).await;
        }
        bus.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "NotifyPointerButton",
            &(&session, empty, keys::BTN_LEFT, 0u32),
        )
        .await
        .map_err(|e| format!("Could not drop: {e}"))?;
        Ok(())
    }

    pub async fn scroll(&self, nx: f64, ny: f64, dx: i32, dy: i32) -> Result<(), String> {
        self.may_act().await?;
        self.connect().await?;
        let (bus, session, stream) = self.session_tuple().await?;
        let (x, y) = keys::denormalize(nx, ny, stream.logical_w, stream.logical_h);
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let _ = bus
            .call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP),
                "NotifyPointerMotionAbsolute",
                &(&session, empty.clone(), stream.node_id, x, y),
            )
            .await;
        if dy != 0 {
            bus.call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP),
                "NotifyPointerAxisDiscrete",
                &(&session, empty.clone(), 0u32, dy),
            )
            .await
            .map_err(|e| format!("Could not scroll vertically: {e}"))?;
        }
        if dx != 0 {
            bus.call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP),
                "NotifyPointerAxisDiscrete",
                &(&session, empty, 1u32, dx),
            )
            .await
            .map_err(|e| format!("Could not scroll horizontally: {e}"))?;
        }
        Ok(())
    }

    pub async fn press_keys(&self, raw_keys: &[String]) -> Result<(), String> {
        self.may_act().await?;
        self.connect().await?;
        let tokens = keys::expand_key_tokens(raw_keys);
        if tokens.is_empty() {
            return Err("No key was given.".into());
        }
        let (bus, session, _) = self.session_tuple().await?;
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let mut codes = Vec::with_capacity(tokens.len());
        for t in &tokens {
            if let Some(code) = keys::evdev_keycode(t) {
                codes.push((true, code));
            } else if let Some(sym) = keys::x11_keysym(t) {
                codes.push((false, sym));
            } else {
                return Err(format!("Unknown key: {t}"));
            }
        }
        for &(is_code, val) in &codes {
            let method = if is_code {
                "NotifyKeyboardKeycode"
            } else {
                "NotifyKeyboardKeysym"
            };
            bus.call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP),
                method,
                &(&session, empty.clone(), val, 1u32),
            )
            .await
            .map_err(|e| format!("Could not press the key: {e}"))?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        for &(is_code, val) in codes.iter().rev() {
            let method = if is_code {
                "NotifyKeyboardKeycode"
            } else {
                "NotifyKeyboardKeysym"
            };
            let _ = bus
                .call_method(
                    Some(PORTAL_SERVICE),
                    PORTAL_PATH,
                    Some(REMOTE_DESKTOP),
                    method,
                    &(&session, empty.clone(), val, 0u32),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    pub async fn type_text(&self, text: &str, active_app: &str, paste: bool) -> Result<(), String> {
        self.may_act().await?;
        self.connect().await?;
        if text.is_empty() {
            return Ok(());
        }
        // GNOME leaves out, without a word, the letters that the layout that is on does not have.
        let letters = text.to_owned();
        let has_keys = !text.chars().any(char::is_control)
            && tokio::task::spawn_blocking(move || hand::keymap_of_person().is_some_and(|m| m.has_everywhere(&letters))).await.unwrap_or(false);
        if has_keys && !paste && text.chars().count() <= 60 {
            return self.type_via_keysyms(text).await;
        }
        let combo = if keys::is_terminal_app(active_app) { "ctrl+shift+v" } else { "ctrl+v" };
        let pasted = clipboard::pasting(text, self.press_keys(&[combo.into()])).await;
        // Without a clipboard; but a new line sent as a key could send a message.
        if pasted.is_err() && has_keys {
            return self.type_via_keysyms(text).await;
        }
        pasted
    }

    async fn type_via_keysyms(&self, text: &str) -> Result<(), String> {
        let (bus, session, _) = self.session_tuple().await?;
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        for ch in text.chars() {
            // By the name the layouts use: "ş" of the Turkish keyboard is not the one of Unicode.
            let sym = keymap::keysym(ch) as i32;
            bus.call_method(
                Some(PORTAL_SERVICE),
                PORTAL_PATH,
                Some(REMOTE_DESKTOP),
                "NotifyKeyboardKeysym",
                &(&session, empty.clone(), sym, 1u32),
            )
            .await
            .map_err(|e| format!("Could not type: {e}"))?;
            tokio::time::sleep(Duration::from_millis(6)).await;
            let _ = bus
                .call_method(
                    Some(PORTAL_SERVICE),
                    PORTAL_PATH,
                    Some(REMOTE_DESKTOP),
                    "NotifyKeyboardKeysym",
                    &(&session, empty.clone(), sym, 0u32),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(6)).await;
        }
        Ok(())
    }

    async fn session_tuple(&self) -> Result<(Connection, OwnedObjectPath, StreamInfo), String> {
        let guard = self.inner.lock().await;
        let sess = guard
            .as_ref()
            .ok_or("The Wayland screen session is not connected.")?;
        Ok((sess.bus.clone(), sess.session_path.clone(), sess.stream.clone()))
    }
}

/// Tells the portal which program this is, so that it asks by name and remembers the answer. Older ones do not listen.
pub(super) async fn introduce(bus: &Connection) {
    let nothing: HashMap<&str, Value<'_>> = HashMap::new();
    let _ = bus.call_method(Some(PORTAL_SERVICE), PORTAL_PATH, Some("org.freedesktop.host.portal.Registry"), "Register", &("skydive-linux", nothing)).await;
}

async fn signals(
    bus: &Connection,
    interface: &str,
    member: &str,
) -> Result<MessageStream, String> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL_SERVICE)
        .map_err(|e| e.to_string())?
        .interface(interface)
        .map_err(|e| e.to_string())?
        .member(member)
        .map_err(|e| e.to_string())?
        .build();
    MessageStream::for_match_rule(rule, bus, None)
        .await
        .map_err(|e| e.to_string())
}

async fn wait_portal_reply(
    responses: &mut MessageStream,
    expected: &OwnedObjectPath,
    timeout: Duration,
) -> Result<HashMap<String, OwnedValue>, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let msg = tokio::time::timeout_at(deadline, responses.next())
            .await
            .map_err(|_| "The Wayland permission window timed out.")?
            .ok_or("The portal connection was closed.")?
            .map_err(|e| e.to_string())?;
        if msg.header().path() != Some(expected) {
            continue;
        }
        let (code, props): (u32, HashMap<String, OwnedValue>) = msg
            .body()
            .deserialize()
            .map_err(|e| format!("Could not read the answer of the portal: {e}"))?;
        return match code {
            0 => Ok(props),
            1 => Err("You did not allow sharing the screen and the control.".into()),
            _ => Err(format!("The portal refused the request (code {code}).")),
        };
    }
}

async fn open_combined_session(
    saved_token: Option<String>,
    latest: Arc<RwLock<Option<RawPngFrame>>>,
) -> Result<(PortalSession, Option<String>), String> {
    let bus = Connection::session()
        .await
        .map_err(|e| format!("Could not connect to the session bus: {e}"))?;
    introduce(&bus).await;
    let mut responses = signals(&bus, REQUEST_IFACE, "Response").await?;
    let mut closed = signals(&bus, SESSION_IFACE, "Closed").await?;

    let mk_tok = || format!("skydive_{}", uuid::Uuid::new_v4().simple());

    // 1. Create combined RemoteDesktop session.
    let h1 = mk_tok();
    let s1 = mk_tok();
    let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
    create_opts.insert("handle_token", Value::from(h1.as_str()));
    create_opts.insert("session_handle_token", Value::from(s1.as_str()));
    let reply = bus
        .call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "CreateSession",
            &create_opts,
        )
        .await
        .map_err(|e| format!("RemoteDesktop CreateSession failed: {e}"))?;
    let req1: OwnedObjectPath = reply.body().deserialize().map_err(|e| e.to_string())?;
    let mut created = wait_portal_reply(&mut responses, &req1, Duration::from_secs(20)).await?;
    let session_str: String = created
        .remove("session_handle")
        .ok_or("session_handle is missing.")?
        .try_into()
        .map_err(|_| "session_handle is invalid.")?;
    let session_path =
        OwnedObjectPath::try_from(session_str).map_err(|e| format!("session path: {e}"))?;

    // 2. Select keyboard + pointer devices (types: 1=keyboard, 2=pointer => 3).
    let h2 = mk_tok();
    let mut dev_opts: HashMap<&str, Value<'_>> = HashMap::new();
    dev_opts.insert("handle_token", Value::from(h2.as_str()));
    dev_opts.insert("types", Value::from(3u32));
    dev_opts.insert("persist_mode", Value::from(2u32));
    if let Some(tok) = saved_token.as_deref().filter(|t| !t.is_empty()) {
        dev_opts.insert("restore_token", Value::from(tok));
    }
    let reply = bus
        .call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "SelectDevices",
            &(&session_path, dev_opts),
        )
        .await
        .map_err(|e| format!("RemoteDesktop SelectDevices failed: {e}"))?;
    let req2: OwnedObjectPath = reply.body().deserialize().map_err(|e| e.to_string())?;
    wait_portal_reply(&mut responses, &req2, Duration::from_secs(20)).await?;

    // 3. Attach ScreenCast monitor stream to the exact same session.
    let h3 = mk_tok();
    let mut src_opts: HashMap<&str, Value<'_>> = HashMap::new();
    src_opts.insert("handle_token", Value::from(h3.as_str()));
    src_opts.insert("types", Value::from(1u32)); // MONITOR
    src_opts.insert("multiple", Value::from(false));
    src_opts.insert("cursor_mode", Value::from(2u32)); // Embedded cursor
    // Nothing of keeping it: the portal refuses that here, the devices above carry it for the whole session.
    let reply = bus
        .call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(SCREEN_CAST),
            "SelectSources",
            &(&session_path, src_opts),
        )
        .await
        .map_err(|e| format!("ScreenCast SelectSources failed: {e}"))?;
    let req3: OwnedObjectPath = reply.body().deserialize().map_err(|e| e.to_string())?;
    wait_portal_reply(&mut responses, &req3, Duration::from_secs(20)).await?;

    // 4. Start the combined session (prompts user once unless restore_token succeeds silently).
    let h4 = mk_tok();
    let mut start_opts: HashMap<&str, Value<'_>> = HashMap::new();
    start_opts.insert("handle_token", Value::from(h4.as_str()));
    let reply = bus
        .call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(REMOTE_DESKTOP),
            "Start",
            &(&session_path, "", start_opts),
        )
        .await
        .map_err(|e| format!("RemoteDesktop Start failed: {e}"))?;
    let req4: OwnedObjectPath = reply.body().deserialize().map_err(|e| e.to_string())?;
    let mut started = wait_portal_reply(&mut responses, &req4, Duration::from_secs(120)).await?;

    let new_token = started
        .remove("restore_token")
        .and_then(|v| String::try_from(v).ok())
        .filter(|s| !s.is_empty());

    let stream = parse_stream_info(started.remove("streams"))?;

    // 5. Open PipeWire FD for live video stream.
    let empty_props: HashMap<String, Value<'_>> = HashMap::new();
    let reply = bus
        .call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(SCREEN_CAST),
            "OpenPipeWireRemote",
            &(&session_path, empty_props),
        )
        .await
        .map_err(|e| format!("OpenPipeWireRemote failed: {e}"))?;
    let remote_fd: OwnedFd = reply
        .body()
        .deserialize()
        .map_err(|e| format!("Could not get the PipeWire descriptor: {e}"))?;
    let std_fd: std::os::fd::OwnedFd = remote_fd.into();

    // 6. Launch GStreamer PipeWire -> self-framing PNG stream.
    let mut gst_child = tokio::process::Command::new("gst-launch-1.0")
        .args([
            "-q",
            "pipewiresrc",
            "fd=0",
            &stream.target_arg,
            "keepalive-time=250",
            "!",
            "videorate",
            "drop-only=true",
            "max-rate=6",
            "!",
            "videoconvert",
            "!",
            "video/x-raw,format=RGB,framerate=6/1",
            "!",
            "pngenc",
            "compression-level=1",
            "!",
            "fdsink",
            "fd=1",
            "sync=false",
        ])
        .stdin(Stdio::from(std_fd))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Could not start gst-launch-1.0: {e}"))?;

    let mut stdout = gst_child
        .stdout
        .take()
        .ok_or("Could not open the output of GStreamer.")?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_reader = stop.clone();
    let latest_writer = latest.clone();
    let session_watch = session_path.clone();

    tokio::spawn(async move {
        loop {
            if stop_reader.load(Ordering::Relaxed) {
                break;
            }
            tokio::select! {
                _ = async {
                    while let Some(Ok(msg)) = closed.next().await {
                        if msg.header().path() == Some(&session_watch) {
                            break;
                        }
                    }
                } => {
                    stop_reader.store(true, Ordering::Relaxed);
                    break;
                }
                res = read_png_frame(&mut stdout) => {
                    match res {
                        Ok(frame) => {
                            if let Ok(mut w) = latest_writer.write() {
                                *w = Some(frame);
                            }
                        }
                        Err(_) => {
                            stop_reader.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
        }
    });

    Ok((
        PortalSession {
            bus,
            session_path,
            stream,
            gst_child,
            stop,
        },
        new_token,
    ))
}

fn parse_stream_info(val: Option<OwnedValue>) -> Result<StreamInfo, String> {
    let streams_val = val.ok_or("No screen stream came back.")?;
    let mut streams: Vec<(u32, HashMap<String, OwnedValue>)> = streams_val
        .try_into()
        .map_err(|_| "Could not read the format of the screen stream.")?;
    let (node_id, mut props) = streams
        .pop()
        .ok_or("The shared monitor was not found.")?;

    let serial = props
        .remove("pipewire-serial")
        .and_then(|v| u64::try_from(v).ok());
    let target_arg = serial
        .map(|s| format!("target-object={s}"))
        .unwrap_or_else(|| format!("path={node_id}"));

    let (lx, ly) = props
        .remove("position")
        .and_then(|v| <(i32, i32)>::try_from(v).ok())
        .unwrap_or((0, 0));
    let (lw, lh) = props
        .remove("size")
        .and_then(|v| <(i32, i32)>::try_from(v).ok())
        .unwrap_or((1920, 1080));

    Ok(StreamInfo {
        node_id,
        target_arg,
        logical_x: lx,
        logical_y: ly,
        logical_w: lw.max(1) as u32,
        logical_h: lh.max(1) as u32,
    })
}

async fn read_png_frame(input: &mut (impl AsyncRead + Unpin)) -> Result<RawPngFrame, String> {
    let mut bytes = vec![0u8; 8];
    input
        .read_exact(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    if bytes != b"\x89PNG\r\n\x1a\n" {
        return Err("Invalid PNG header.".into());
    }
    let (mut width, mut height) = (0u32, 0u32);
    loop {
        let mut chunk = [0u8; 8];
        input
            .read_exact(&mut chunk)
            .await
            .map_err(|e| e.to_string())?;
        let length = u32::from_be_bytes(chunk[..4].try_into().unwrap()) as usize;
        let end = bytes
            .len()
            .checked_add(length)
            .and_then(|n| n.checked_add(12))
            .filter(|n| *n <= FRAME_LIMIT)
            .ok_or("The PNG frame is too large.")?;
        let tag = &chunk[4..];
        bytes.extend_from_slice(&chunk);
        let start = bytes.len();
        bytes.resize(end, 0);
        input
            .read_exact(&mut bytes[start..])
            .await
            .map_err(|e| e.to_string())?;
        if tag == b"IHDR" && length >= 8 {
            width = u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap());
            height = u32::from_be_bytes(bytes[start + 4..start + 8].try_into().unwrap());
        }
        if tag == b"IEND" {
            return Ok(RawPngFrame {
                bytes,
                width,
                height,
                captured_at: Instant::now(),
            });
        }
    }
}

fn fallback_capture_png() -> Result<Vec<u8>, String> {
    let path = std::env::temp_dir().join(format!("skydive_cap_{}.png", uuid::Uuid::new_v4().simple()));
    let is_kde = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .contains("kde");
    let ok = if is_kde {
        Command::new("spectacle")
            .args(["-b", "-n", "-m", "-o"])
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else if glib::find_program_in_path("grim").is_some() {
        Command::new("grim")
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        false
    };
    if !ok {
        let _ = std::fs::remove_file(&path);
        return Err("Could not take a picture of the screen (allow it in Settings › Permissions).".into());
    }
    let data = std::fs::read(&path).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&path);
    data
}

pub fn encode_jpeg_frame(
    png_bytes: &[u8],
    logical: (i32, i32, u32, u32),
) -> Result<CapturedFrame, String> {
    let img = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .map_err(|e| format!("Could not decode the PNG: {e}"))?;
    encode_rgb(img, logical)
}

impl CapturedFrame {
    /// As large, with nothing to be seen on it.
    pub fn blank(self) -> Result<Self, String> {
        let dark = image::RgbImage::from_pixel(self.orig_w.max(1), self.orig_h.max(1), image::Rgb([24, 24, 28]));
        encode_rgb(DynamicImage::ImageRgb8(dark), (self.logical_x, self.logical_y, self.logical_w, self.logical_h))
    }
}

pub fn encode_rgb(img: DynamicImage, logical: (i32, i32, u32, u32)) -> Result<CapturedFrame, String> {
    let (orig_w, orig_h) = img.dimensions();
    let resized = if orig_w > MAX_SEND_WIDTH {
        let new_h = ((orig_h as u64 * MAX_SEND_WIDTH as u64) / orig_w as u64).max(1) as u32;
        img.resize_exact(MAX_SEND_WIDTH, new_h, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgb = DynamicImage::ImageRgb8(resized.to_rgb8());
    let mut out = Cursor::new(Vec::new());
    let mut enc = JpegEncoder::new_with_quality(&mut out, 82);
    enc.encode_image(&rgb)
        .map_err(|e| format!("Could not encode the JPEG: {e}"))?;
    let jpeg_b64 = base64::engine::general_purpose::STANDARD.encode(out.into_inner());
    Ok(CapturedFrame {
        jpeg_b64,
        orig_w,
        orig_h,
        logical_x: logical.0,
        logical_y: logical.1,
        logical_w: logical.2,
        logical_h: logical.3,
    })
}
