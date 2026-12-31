//! The icon by the clock.
use ksni::{menu::StandardItem, Icon, MenuItem, TrayMethods};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub enum Order {
    Talk,
    Settings,
    Welcome,
    Stop,
    Quit,
}

/// What its words depend on.
#[derive(Clone, PartialEq)]
pub struct Look {
    pub shortcut: String,
}

struct Tray {
    look: Look,
    icon: Vec<Icon>,
    tell: Arc<dyn Fn(Order) + Send + Sync>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "skydive-linux".into()
    }

    fn title(&self) -> String {
        "Skydive Linux".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icon.clone()
    }

    fn activate(&mut self, _: i32, _: i32, _: Option<String>) {
        (self.tell)(Order::Talk);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, order: Order| {
            StandardItem { label: label.into(), activate: Box::new(move |tray: &mut Self, _| (tray.tell)(order)), ..Default::default() }.into()
        };
        let keys = &self.look.shortcut;
        vec![
            item(&format!("Speak now  ({keys})"), Order::Talk),
            MenuItem::Separator,
            item("Settings…", Order::Settings),
            item("Welcome guide…", Order::Welcome),
            MenuItem::Separator,
            item("Stop agent", Order::Stop),
            item("Quit Skydive", Order::Quit),
        ]
    }
}

/// The icon as the bus wants it: alpha first.
pub fn icon() -> Vec<Icon> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(include_bytes!("../assets/icon.png")));
    let Ok(picture) = gdk_pixbuf::Pixbuf::from_stream_at_scale(&stream, 64, 64, true, gio::Cancellable::NONE) else { return Vec::new() };
    let Some(picture) = picture.add_alpha(false, 0, 0, 0).ok() else { return Vec::new() };
    let (width, height, stride) = (picture.width(), picture.height(), picture.rowstride() as usize);
    let bytes = picture.read_pixel_bytes();
    let data = bytes.chunks(stride).take(height as usize).flat_map(|row| row[..width as usize * 4].chunks_exact(4)).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
    vec![Icon { width, height, data }]
}

/// It stays for as long as the program runs. A desktop without a place for it is no problem: the shortcut is still there.
pub async fn run(mut looks: tokio::sync::watch::Receiver<Look>, icon: Vec<Icon>, tell: Arc<dyn Fn(Order) + Send + Sync>) {
    let look = looks.borrow_and_update().clone();
    match (Tray { look, icon, tell }).spawn().await {
        Ok(handle) => {
            while looks.changed().await.is_ok() {
                let look = looks.borrow_and_update().clone();
                handle.update(|tray| tray.look = look).await;
            }
        }
        Err(e) => eprintln!("tray: {e}"),
    }
}
