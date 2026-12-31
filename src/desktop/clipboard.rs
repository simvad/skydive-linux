//! A text lent to the clipboard for one paste, and what was there given back. Wayland gives it to programs without a window only
//! through a protocol that GNOME does not have: there, and on X11, it is the clipboard of X11.
use std::{
    io::Read,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use wl_clipboard_rs::{
    copy::{self, MimeSource, MimeType, Options, Source},
    paste::{self, ClipboardType, Seat},
};

/// Leaves it out of the history of what was copied.
const HINT: &str = "x-kde-passwordManagerHint";
const LARGEST: u64 = 32 * 1024 * 1024;

pub struct Lent {
    text: String,
    before: Before,
}

enum Before {
    Wayland(Vec<(String, Vec<u8>)>),
    X11(OnX11),
}

enum OnX11 {
    Nothing,
    Text(String),
    Picture(arboard::ImageData<'static>),
}

/// It stays open for as long as the program: on X11 what was copied is with whoever copied it.
fn x11<T>(work: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>) -> Result<T, String> {
    static CLIPBOARD: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();
    let mut clipboard = CLIPBOARD.get_or_init(Mutex::default).lock().map_err(|e| e.to_string())?;
    let say = |e: arboard::Error| format!("Could not use the clipboard: {e}");
    if clipboard.is_none() {
        *clipboard = Some(arboard::Clipboard::new().map_err(say)?);
    }
    work(clipboard.as_mut().unwrap()).map_err(say)
}

fn lend_on_x11(text: &str) -> Result<Lent, String> {
    x11(|c| {
        let before = match (c.get_text(), c.get_image()) {
            (Ok(text), _) => OnX11::Text(text),
            (_, Ok(picture)) => OnX11::Picture(picture),
            _ => OnX11::Nothing,
        };
        c.set_text(text)?;
        Ok(Lent { text: text.to_owned(), before: Before::X11(before) })
    })
}

/// Lends a text for as long as `paste` needs it.
pub async fn pasting(text: &str, paste: impl std::future::Future<Output = Result<(), String>>) -> Result<(), String> {
    let text = text.to_owned();
    let lent = tokio::task::spawn_blocking(move || lend(&text)).await.map_err(|e| e.to_string())??;
    // The program in front is told about it before the keys arrive.
    tokio::time::sleep(Duration::from_millis(60)).await;
    let pasted = paste.await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let _ = tokio::task::spawn_blocking(move || lent.give_back()).await;
    pasted
}

fn read(kind: &str) -> Option<Vec<u8>> {
    let (pipe, _) = paste::get_contents(ClipboardType::Regular, Seat::Unspecified, paste::MimeType::Specific(kind)).ok()?;
    let mut bytes = Vec::new();
    pipe.take(LARGEST).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn put(sources: Vec<(String, Vec<u8>)>) -> Result<(), String> {
    let sources = sources.into_iter().map(|(kind, bytes)| MimeSource { source: Source::Bytes(bytes.into()), mime_type: MimeType::Specific(kind) });
    Options::new().copy_multi(sources.collect()).map_err(|e| format!("Could not use the clipboard: {e}"))
}

pub fn lend(text: &str) -> Result<Lent, String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return lend_on_x11(text);
    }
    lend_on_wayland(text).or_else(|e| lend_on_x11(text).map_err(|_| e))
}

fn lend_on_wayland(text: &str) -> Result<Lent, String> {
    let kinds = paste::get_mime_types_ordered(ClipboardType::Regular, Seat::Unspecified).unwrap_or_default();
    let before = kinds.into_iter().filter_map(|kind| read(&kind).map(|bytes| (kind, bytes))).collect();
    let mut sources: Vec<_> = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"]
        .iter()
        .map(|kind| (kind.to_string(), text.as_bytes().to_vec()))
        .collect();
    sources.push((HINT.into(), b"secret".to_vec()));
    put(sources)?;
    Ok(Lent { text: text.to_owned(), before: Before::Wayland(before) })
}

impl Lent {
    pub fn give_back(self) -> Result<(), String> {
        // The person may have copied something meanwhile, and that stays.
        let before = match self.before {
            Before::Wayland(before) => before,
            Before::X11(before) => {
                let own = self.text;
                return x11(|c| match before {
                    _ if c.get_text().ok().as_deref() != Some(&own) => Ok(()),
                    OnX11::Nothing => c.clear(),
                    OnX11::Text(text) => c.set_text(text),
                    OnX11::Picture(picture) => c.set_image(picture),
                });
            }
        };
        if read(HINT).as_deref() != Some(b"secret") || read("text/plain;charset=utf-8").as_deref() != Some(self.text.as_bytes()) {
            return Ok(());
        }
        if before.is_empty() {
            return copy::clear(copy::ClipboardType::Regular, copy::Seat::All).map_err(|e| e.to_string());
        }
        put(before)
    }
}
