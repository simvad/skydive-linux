//! Key name to Linux evdev keycode and X11 keysym mapping.

pub const BTN_LEFT: i32 = 272;
pub const BTN_RIGHT: i32 = 273;
pub const BTN_MIDDLE: i32 = 274;

pub fn is_terminal_app(app: &str) -> bool {
    // "org.kde.konsole", "gnome-terminal-server", "com.mitchellh.ghostty": one of the parts is the name.
    app.to_ascii_lowercase().split(['.', '-', '_', ' ']).any(|part| {
        part.ends_with("term") || part.ends_with("terminal") || matches!(part, "konsole" | "alacritty" | "kitty" | "ghostty" | "tilix" | "foot" | "footclient" | "terminator" | "urxvt" | "rxvt" | "st" | "stterm" | "rio" | "warp" | "yakuake" | "guake" | "tilda" | "ptyxis" | "kgx" | "terminology" | "hyper" | "tabby" | "termite" | "sakura" | "contour" | "blackbox")
    }) || app.eq_ignore_ascii_case("org.gnome.Console")
}

pub fn mouse_button_evdev(name: &str) -> i32 {
    match name.trim().to_ascii_lowercase().as_str() {
        "right" | "secondary" => BTN_RIGHT,
        "middle" => BTN_MIDDLE,
        _ => BTN_LEFT,
    }
}

/// Normalize normalized 0..1000 coordinates into absolute coordinates inside a rectangle.
pub fn denormalize(nx: f64, ny: f64, width: u32, height: u32) -> (f64, f64) {
    let x = (nx.clamp(0.0, 1000.0) / 1000.0) * (width.max(1) as f64 - 1.0);
    let y = (ny.clamp(0.0, 1000.0) / 1000.0) * (height.max(1) as f64 - 1.0);
    (x, y)
}

/// Returns Linux evdev keycode (from linux/input-event-codes.h).
pub fn evdev_keycode(key: &str) -> Option<i32> {
    let k = key.trim().to_ascii_lowercase();
    let code = match k.as_str() {
        "esc" | "escape" => 1,
        "1" => 2,
        "2" => 3,
        "3" => 4,
        "4" => 5,
        "5" => 6,
        "6" => 7,
        "7" => 8,
        "8" => 9,
        "9" => 10,
        "0" => 11,
        "-" | "minus" => 12,
        "=" | "equal" | "equals" => 13,
        "backspace" | "bs" => 14,
        "tab" => 15,
        "q" => 16,
        "w" => 17,
        "e" => 18,
        "r" => 19,
        "t" => 20,
        "y" => 21,
        "u" => 22,
        "i" => 23,
        "o" => 24,
        "p" => 25,
        "[" | "bracketleft" => 26,
        "]" | "bracketright" => 27,
        "enter" | "return" | "kp_enter" => 28,
        "ctrl" | "control" | "ctrl_l" | "control_l" | "lctrl" => 29,
        "a" => 30,
        "s" => 31,
        "d" => 32,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        ";" | "semicolon" => 39,
        "'" | "apostrophe" | "quote" => 40,
        "`" | "grave" | "backtick" => 41,
        "shift" | "shift_l" | "lshift" => 42,
        "\\" | "backslash" => 43,
        "z" => 44,
        "x" => 45,
        "c" => 46,
        "v" => 47,
        "b" => 48,
        "n" => 49,
        "m" => 50,
        "," | "comma" => 51,
        "." | "period" | "dot" => 52,
        "/" | "slash" => 53,
        "shift_r" | "rshift" => 54,
        "alt" | "alt_l" | "lalt" | "option" => 56,
        "space" | " " => 57,
        "capslock" | "caps_lock" => 58,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "numlock" => 69,
        "f11" => 87,
        "f12" => 88,
        "ctrl_r" | "control_r" | "rctrl" => 97,
        "alt_r" | "ralt" | "altgr" => 100,
        "home" => 102,
        "up" | "arrowup" => 103,
        "pageup" | "page_up" | "pgup" => 104,
        "left" | "arrowleft" => 105,
        "right" | "arrowright" => 106,
        "end" => 107,
        "down" | "arrowdown" => 108,
        "pagedown" | "page_down" | "pgdn" => 109,
        "insert" | "ins" => 110,
        "delete" | "del" => 111,
        "mute" | "audiomute" => 113,
        "volumedown" | "audiovolumedown" => 114,
        "volumeup" | "audiovolumeup" => 115,
        "super" | "meta" | "win" | "cmd" | "command" | "super_l" | "meta_l" => 125,
        "super_r" | "meta_r" => 126,
        "menu" => 139,
        _ => return None,
    };
    Some(code)
}

/// Returns X11 keysym for a key name or single character (supports Unicode via 0x01000000 | cp).
pub fn x11_keysym(key: &str) -> Option<i32> {
    let k = key.trim();
    if k.chars().count() == 1 {
        let ch = k.chars().next()?;
        return Some(char_to_keysym(ch));
    }
    let sym = match k.to_ascii_lowercase().as_str() {
        "esc" | "escape" => 0xff1b,
        "enter" | "return" => 0xff0d,
        "tab" => 0xff09,
        "backspace" | "bs" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" | "ins" => 0xff63,
        "space" => 0x0020,
        "home" => 0xff50,
        "left" | "arrowleft" => 0xff51,
        "up" | "arrowup" => 0xff52,
        "right" | "arrowright" => 0xff53,
        "down" | "arrowdown" => 0xff54,
        "pageup" | "page_up" | "pgup" => 0xff55,
        "pagedown" | "page_down" | "pgdn" => 0xff56,
        "end" => 0xff57,
        "ctrl" | "control" | "ctrl_l" | "control_l" | "lctrl" => 0xffe3,
        "ctrl_r" | "control_r" | "rctrl" => 0xffe4,
        "shift" | "shift_l" | "lshift" => 0xffe1,
        "shift_r" | "rshift" => 0xffe2,
        "alt" | "alt_l" | "lalt" | "option" => 0xffe9,
        "alt_r" | "ralt" | "altgr" => 0xffea,
        "super" | "meta" | "win" | "cmd" | "command" | "super_l" | "meta_l" => 0xffeb,
        "super_r" | "meta_r" => 0xffec,
        "f1" => 0xffbe,
        "f2" => 0xffbf,
        "f3" => 0xffc0,
        "f4" => 0xffc1,
        "f5" => 0xffc2,
        "f6" => 0xffc3,
        "f7" => 0xffc4,
        "f8" => 0xffc5,
        "f9" => 0xffc6,
        "f10" => 0xffc7,
        "f11" => 0xffc8,
        "f12" => 0xffc9,
        "minus" => 0x002d,
        "equal" | "equals" => 0x003d,
        "comma" => 0x002c,
        "period" | "dot" => 0x002e,
        "slash" => 0x002f,
        "backslash" => 0x005c,
        "semicolon" => 0x003b,
        "apostrophe" | "quote" => 0x0027,
        "grave" | "backtick" => 0x0060,
        "bracketleft" => 0x005b,
        "bracketright" => 0x005d,
        _ => return None,
    };
    Some(sym)
}

pub fn char_to_keysym(ch: char) -> i32 {
    match ch {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        '\x08' => 0xff08,
        c if (0x20..=0x7e).contains(&(c as u32)) => c as i32,
        c if (0xa0..=0xff).contains(&(c as u32)) => c as i32,
        c => (0x0100_0000 | (c as u32)) as i32,
    }
}

/// Normalize combo strings like ["ctrl", "shift", "t"] or ["Ctrl+C"] into individual key tokens.
pub fn expand_key_tokens(keys: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in keys {
        for part in raw.split('+') {
            let t = part.trim();
            if !t.is_empty() {
                out.push(t.to_owned());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_keys_and_turkish_unicode() {
        assert_eq!(evdev_keycode("ctrl"), Some(29));
        assert_eq!(evdev_keycode("Enter"), Some(28));
        assert_eq!(evdev_keycode("Super"), Some(125));
        assert_eq!(evdev_keycode("v"), Some(47));
        assert_eq!(x11_keysym("esc"), Some(0xff1b));
        assert_eq!(char_to_keysym('ş'), 0x0100_015f);
        assert_eq!(char_to_keysym('ğ'), 0x0100_011f);
        assert_eq!(char_to_keysym('İ'), 0x0100_0130);
    }

    #[test]
    fn denormalizes_and_detects_terminals() {
        assert_eq!(denormalize(0.0, 0.0, 1920, 1080), (0.0, 0.0));
        let (x, y) = denormalize(500.0, 500.0, 1920, 1080);
        assert!((x - 959.5).abs() < 1.0);
        assert!((y - 539.5).abs() < 1.0);
        for app in ["Konsole", "org.kde.konsole", "Alacritty", "kitty", "foot", "footclient", "gnome-terminal-server", "xfce4-terminal", "org.gnome.Ptyxis", "org.wezfurlong.wezterm", "XTerm", "URxvt", "st-256color", "com.system76.CosmicTerm", "org.gnome.Console"] {
            assert!(is_terminal_app(app), "{app}");
        }
        for app in ["Mozilla Firefox", "firefox-esr", "steam", "Postman", "org.gnome.TextEditor", "libreoffice-startcenter", "scenario", ""] {
            assert!(!is_terminal_app(app), "{app}");
        }
    }

    #[test]
    fn expands_key_combos() {
        assert_eq!(
            expand_key_tokens(&["Ctrl+Shift+V".into()]),
            vec!["Ctrl", "Shift", "V"]
        );
    }
}
