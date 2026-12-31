#![recursion_limit = "256"]
mod access;
mod agent;
#[allow(non_camel_case_types, non_upper_case_globals, dead_code)]
mod at;
mod chatgpt;
mod cloud;
mod commands;
mod config;
mod decide;
mod desktop;
#[allow(non_camel_case_types, non_upper_case_globals, dead_code)]
mod ffi;
mod fast;
mod llm;
mod media;
mod mcp;
mod hearing;
mod outside;
mod overlay;
mod person;
mod redact;
mod secrets;
mod shell;
mod sound;
mod theme;
mod tray;
mod tts;
mod ui;
mod voice;

use gtk::prelude::*;
use std::{env, path::PathBuf};

pub fn runtime() -> PathBuf {
    if let Some(root) = env::var_os("SKYDIVE_LINUX_RUNTIME") {
        return PathBuf::from(root);
    }
    let exe = env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    if dir.ends_with("target/release") || dir.ends_with("target/debug") {
        return dir.parent().unwrap().parent().unwrap().join(".runtime");
    }
    dir.join(".runtime")
}

fn has_portal(iface: &str) -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return false };
    let asked = bus.call_sync(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&(iface, "version").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        gio::Cancellable::NONE,
    );
    asked.is_ok()
}

fn run_doctor() -> Result<(), String> {
    let cfg = config::Config::load();
    let model = voice::path().is_file();
    let parec = glib::find_program_in_path("parec").is_some();
    let gst = glib::find_program_in_path("gst-launch-1.0").is_some();
    let spd_say = glib::find_program_in_path("spd-say").is_some();
    let layer = runtime().join("libgtk-layer-shell.so.0").exists()
        || unsafe { libloading::Library::new("libgtk-layer-shell.so.0") }.is_ok();
    let accessible = access::is_reachable();
    let portal_rd = has_portal("org.freedesktop.portal.RemoteDesktop");
    let portal_sc = has_portal("org.freedesktop.portal.ScreenCast");
    let portal_gs = has_portal("org.freedesktop.portal.GlobalShortcuts");

    let report = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "session": env::var("XDG_SESSION_TYPE").unwrap_or_default(),
        "desktop": env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        "provider": cfg.provider,
        "model": cfg.model,
        "ready": cfg.is_ready(),
        "whisper_model": model,
        "parec": parec,
        "layer_shell": layer,
        "gst_launch": gst,
        "spd_say": spd_say,
        "portal_remote_desktop": portal_rd,
        "portal_screen_cast": portal_sc,
        "portal_global_shortcuts": portal_gs,
        "way": desktop::DesktopController::new(None, std::sync::Arc::new(|_| {})).name(),
        "sees_mouse_and_keyboard": person::is_seen(),
        "accessibility": accessible,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if !model || !parec {
        return Err("The voice is incomplete: the speech model or parec is missing.".into());
    }
    if !accessible {
        return Err("The accessibility service does not answer, so password fields cannot be recognised and nothing is done. Try: systemctl --user restart at-spi-dbus-bus".into());
    }
    Ok(())
}

static IS_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const APP: &str = "io.github.skydive_linux.Studio";

/// Tells the one that runs. False when none does.
fn tell_running(order: &str) -> bool {
    let app = gio::Application::new(Some(APP), gio::ApplicationFlags::empty());
    if app.register(gio::Cancellable::NONE).is_err() || !app.is_remote() {
        return false;
    }
    app.activate_action(order, None);
    // It is only written when somebody waits for it.
    app.dbus_connection().is_some_and(|bus| bus.flush_sync(gio::Cancellable::NONE).is_ok())
}

fn launch_gui(kind: ui::Kind) {
    shell::choose_backend();
    glib::set_prgname(Some("skydive-linux"));
    glib::set_application_name("Skydive Linux");
    let app = gtk::Application::new(
        Some(APP),
        if kind != ui::Kind::Own || env::var_os("SKYDIVE_TEST_UI").is_some() {
            gio::ApplicationFlags::NON_UNIQUE
        } else {
            Default::default()
        },
    );
    for name in ["talk", "stop"] {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| ui::order(name));
        app.add_action(&action);
    }
    app.connect_activate(move |a| {
        if a.active_window().is_none() && !IS_OPEN.swap(true, std::sync::atomic::Ordering::SeqCst) {
            ui::open(a, kind);
        } else {
            // It was started again: the person looks for it.
            ui::show_settings();
        }
    });
    app.run_with_args(&["skydive-linux"]);
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("--inspect-ui") => access::inspect_worker(&args.collect::<Vec<_>>()),
        Some("--mcp") => mcp::run_stdio()?,
        // Only started by the one above.
        Some("--mcp-cloud") => launch_gui(ui::Kind::Cloud),
        Some("--mcp-bridge") => outside::bridge(&args.next().unwrap_or_default())?,
        Some("--demo") => launch_gui(ui::Kind::Demo),
        Some("--settings") => {
            if let Some(section) = args.next() {
                env::set_var("SKYDIVE_SETTINGS_SECTION", section);
            }
            launch_gui(ui::Kind::Own);
        }
        Some(order @ ("--talk" | "--stop")) => {
            if !tell_running(&order[2..]) && order == "--talk" {
                launch_gui(ui::Kind::Own);
            }
        }
        Some("--quiet") => launch_gui(ui::Kind::Own),
        Some("--version") => println!("{}", env!("CARGO_PKG_VERSION")),
        Some("--doctor") => run_doctor()?,
        Some("--plan") => {
            for a in commands::plan(&args.next().unwrap_or_default())? {
                println!("{}", a.label());
            }
        }
        Some("--wav") => {
            let mut m = voice::Engine::load()?;
            let cfg = config::Config::load();
            for f in args {
                let t = std::time::Instant::now();
                let s = m.infer(&voice::wav(&f)?, false, &cfg.expected_words())?;
                println!("{s}");
                eprintln!("decode {:?}", t.elapsed());
            }
        }
        Some(_) => {
            return Err(
                "skydive-linux [--quiet | --talk | --stop | --demo | --settings | --mcp | --doctor | --version | --plan TEXT | --wav FILE…]"
                    .into(),
            );
        }
        None => launch_gui(ui::Kind::Own),
    }
    Ok(())
}

fn main() {
    if let Err(msg) = run() {
        eprintln!("{msg}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_format_rejects_non_wav() {
        assert!(voice::wav("Cargo.toml").is_err());
    }
}
