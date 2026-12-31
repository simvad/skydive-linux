//! The commands that are carried out without a model: opening the usual programs, the time, the sound and the desktop.
use crate::desktop;
use gio::prelude::*;
use regex::Regex;
use std::{process::Command, sync::OnceLock};

pub type Reply = Result<String, String>;
/// The answer of a command that has nothing to tell.
pub const DONE: &str = "Done.";
const MOST_STEPS: usize = 5;

/// Its key, what the person sees, and the ways to say it as `plain` gives them.
const LIST: &[(&str, &str, &str)] = &[
    ("calc", "Open the calculator", "open calculator"),
    ("editor", "Open the text editor", "open text editor|open editor|open notepad"),
    ("files", "Open the files", "open files|open file manager|open folders"),
    ("settings", "Open the settings", "open settings|open system settings"),
    ("browser", "Open the browser", "open browser|open web browser"),
    ("time", "Tell the time", "what time is it|whats time|what is time|tell me time"),
    ("date", "Tell the date", "what date is it|whats date|what is date|whats todays date|what is todays date|what day is it|tell me date"),
    ("mute", "Turn the sound off", "mute|mute sound|mute volume|turn sound off|turn off sound"),
    ("unmute", "Turn the sound on", "unmute|unmute sound|unmute volume|turn sound on|turn on sound"),
    ("overview", "Show the windows", "show windows|show all windows|show overview"),
    ("next", "Go to the next workspace", "next workspace|next desktop|go to next workspace|go to next desktop"),
    ("prev", "Go to the previous workspace", "previous workspace|previous desktop|go to previous workspace|go to previous desktop"),
    ("screenshot", "Take a screenshot", "screenshot|take screenshot"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Basic(usize),
    Volume(u8),
}

impl Action {
    pub fn label(&self) -> String {
        match self {
            Self::Basic(i) => LIST[*i].1.into(),
            Self::Volume(v) => format!("Set the volume to {v}%"),
        }
    }

    /// What is done by the desktop itself where it is not Plasma.
    pub fn desktop_work(&self) -> Option<&'static str> {
        let Self::Basic(i) = self else { return None };
        ["next", "prev", "overview"].into_iter().find(|w| *w == LIST[*i].0)
    }

    pub fn run(&self) -> Reply {
        let key = match self {
            Self::Volume(v) => return run("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &format!("{v}%")]),
            Self::Basic(i) => LIST[*i].0,
        };
        match key {
            "calc" => open(desktop::CALCULATORS),
            "editor" => open(desktop::EDITORS),
            "files" => open(desktop::FILES),
            "settings" => open(desktop::SETTINGS),
            "browser" => open(desktop::BROWSERS),
            "time" => run("date", &["+It is %H:%M"]),
            "date" => run("date", &["+Today is %A, %-d %B %Y"]),
            "mute" => run("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "1"]),
            "unmute" => run("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "0"]),
            "next" => plasma("/component/kwin", "Switch to Next Desktop"),
            "prev" => plasma("/component/kwin", "Switch to Previous Desktop"),
            "overview" => plasma("/component/kwin", "Overview"),
            "screenshot" if desktop::is_desktop("KDE") => plasma("/component/org_kde_spectacle_desktop", "RectangularRegionScreenShot"),
            "screenshot" => screenshot(),
            _ => Err(format!("Unknown command: {key}")),
        }
    }
}

fn open(ids: &[&str]) -> Reply {
    let app = desktop::first_of(ids).ok_or("App not found.")?;
    app.launch(&[], gio::AppLaunchContext::NONE).map_err(|e| format!("Could not start the app: {e}"))?;
    Ok(DONE.into())
}

/// A shortcut of Plasma, by its name. The mappings are adapted from Utter, see NOTICE.
/// The names of `qdbus` differ from one system to the next, so the bus is asked directly.
fn plasma(path: &str, shortcut: &str) -> Reply {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).map_err(|e| e.to_string())?;
    bus.call_sync(Some("org.kde.kglobalaccel"), path, "org.kde.kglobalaccel.Component", "invokeShortcut", Some(&(shortcut,).to_variant()), None, gio::DBusCallFlags::NONE, 5000, gio::Cancellable::NONE)
        .map(|_| DONE.into())
        .map_err(|e| format!("Plasma did not do it: {e}"))
}

/// The person chooses the part of the screen, with what their desktop has for it.
fn screenshot() -> Reply {
    let known: [&[&str]; 4] = [&["xfce4-screenshooter", "-r"], &["mate-screenshot", "-a"], &["gnome-screenshot", "-a"], &["cinnamon-screenshot", "-a"]];
    if let Some(command) = known.iter().find(|c| glib::find_program_in_path(c[0]).is_some()) {
        return Command::new(command[0]).args(&command[1..]).spawn().map(|_| DONE.into()).map_err(|e| e.to_string());
    }
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).map_err(|e| e.to_string())?;
    let options = glib::VariantDict::new(None);
    options.insert("interactive", true);
    let args = glib::Variant::tuple_from_iter(["".to_variant(), options.end()]);
    bus.call_sync(Some("org.freedesktop.portal.Desktop"), "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Screenshot", "Screenshot", Some(&args), None, gio::DBusCallFlags::NONE, 5000, gio::Cancellable::NONE)
        .map(|_| DONE.into())
        .map_err(|_| "This desktop has no tool for screenshots.".into())
}

fn run(name: &str, args: &[&str]) -> Reply {
    let out = Command::new(name).args(args).output().map_err(|e| format!("Could not run {name}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{name} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok(if said.is_empty() { DONE.into() } else { said })
}

/// For comparing: lower case, without apostrophes and the marks at the ends.
pub fn norm(t: &str) -> String {
    let t = t.to_lowercase().replace(['’', '\''], "");
    t.trim_matches([' ', '.', ',', '?', '!']).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// As `norm`, and without the words that change nothing: "Open the calculator" is "open calculator".
pub fn plain(t: &str) -> String {
    let words: Vec<_> = norm(t).split(' ').filter(|w| !matches!(*w, "the" | "a" | "an" | "my")).map(str::to_owned).collect();
    words.join(" ")
}

/// The steps of a request that is nothing but commands from the list, as "open the files and then mute".
pub fn plan(t: &str) -> Result<Vec<Action>, String> {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    static VOLUME: OnceLock<Regex> = OnceLock::new();
    let split = SPLIT.get_or_init(|| Regex::new(",? (?:and then|and|then) ").unwrap());
    let volume = VOLUME.get_or_init(|| Regex::new("^(?:set |turn )?volume (?:up |down )?(?:to |at )?([0-9]{1,3}) ?(?:%|percent)?$").unwrap());

    let said = plain(t);
    let mut steps = Vec::new();
    for part in split.split(&said) {
        if steps.len() == MOST_STEPS {
            return Err(format!("At most {MOST_STEPS} steps."));
        }
        if let Some(i) = LIST.iter().position(|(_, _, forms)| forms.split('|').any(|f| f == part)) {
            steps.push(Action::Basic(i));
        } else if let Some(found) = volume.captures(part) {
            let level = found[1].parse().ok().filter(|v| *v <= 100).ok_or("The volume goes from 0 to 100.")?;
            steps.push(Action::Volume(level));
        } else {
            return Err("That is not one of the built-in commands.".into());
        }
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_may_be_said_in_several_ways() {
        for (said, label) in [
            ("OPEN THE CALCULATOR.", "Open the calculator"),
            ("What’s the time?", "Tell the time"),
            ("Turn the sound off!", "Turn the sound off"),
            ("Set the volume to 40%", "Set the volume to 40%"),
            ("volume 40 percent", "Set the volume to 40%"),
        ] {
            let steps = plan(said).unwrap();
            assert_eq!(steps.iter().map(Action::label).collect::<Vec<_>>(), [label], "{said}");
        }
    }

    #[test]
    fn commands_may_follow_each_other() {
        assert_eq!(plan("Open the files and then what time is it").unwrap().len(), 2);
        assert_eq!(plan("mute, then open settings").unwrap().len(), 2);
    }

    #[test]
    fn anything_else_is_refused() {
        for said in ["", "Open the files and delete them", "open calculator; ls", "Set the volume to 101%", "volume -1", "mute and mute and mute and mute and mute and mute"] {
            assert!(plan(said).is_err(), "{said}");
        }
    }
}
