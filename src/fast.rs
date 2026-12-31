//! What is done at once on this computer, without a model. Only what is certain: anything else is for the model.
use crate::commands::{self, plain, Action};
use gio::prelude::*;
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug)]
pub enum Job {
    Steps(Vec<Action>),
    OpenApp { id: String, name: String },
    OpenUrl { url: String, name: String },
    /// A thing the desktop does to the window in front.
    Window { work: &'static str, done: &'static str },
    CloseWindow,
    Media { method: &'static str, done: &'static str },
    Answer(String),
}

/// How it is said, its name, its address, and where it searches.
const SITES: &[(&str, &str, &str, Option<&str>)] = &[
    ("youtube", "YouTube", "https://www.youtube.com", Some("https://www.youtube.com/results?search_query=")),
    ("google", "Google", "https://www.google.com", Some("https://www.google.com/search?q=")),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com", Some("https://duckduckgo.com/?q=")),
    ("wikipedia", "Wikipedia", "https://en.wikipedia.org", Some("https://en.wikipedia.org/w/index.php?search=")),
    ("github", "GitHub", "https://github.com", Some("https://github.com/search?q=")),
    ("reddit", "Reddit", "https://www.reddit.com", Some("https://www.reddit.com/search/?q=")),
    ("gmail", "Gmail", "https://mail.google.com", None),
    ("twitter", "X", "https://x.com", None),
    ("instagram", "Instagram", "https://www.instagram.com", None),
    ("whatsapp", "WhatsApp", "https://web.whatsapp.com", None),
    ("twitch", "Twitch", "https://www.twitch.tv", None),
    ("netflix", "Netflix", "https://www.netflix.com", None),
    ("chatgpt", "ChatGPT", "https://chatgpt.com", None),
    ("claude", "Claude", "https://claude.ai", None),
];

/// The ways to say it, what the desktop calls it, and what is answered.
const WINDOW: &[(&str, &str, &str)] = &[
    ("minimize|minimize window|minimize this window", "minimize", "Minimized the window."),
    ("maximize|maximize window|maximize this window", "maximize", "Maximized the window."),
    ("snap left|snap window left|move window left", "halfLeft", "Moved the window to the left."),
    ("snap right|snap window right|move window right", "halfRight", "Moved the window to the right."),
    ("show desktop", "showDesktop", "Showing the desktop."),
];

const MEDIA: &[(&str, &str, &str)] = &[
    ("pause|pause music|pause video|stop music|stop video", "Pause", "Paused."),
    ("play|play music|resume|resume music|resume video|continue music|continue video", "Play", "Playing."),
    ("next song|next track|skip song|skip this song", "Next", "Next track."),
    ("previous song|previous track|last song", "Previous", "Previous track."),
];

/// The request without the name and the politeness around it.
fn without_courtesy(text: &str) -> &str {
    static LEAD: OnceLock<Regex> = OnceLock::new();
    static TAIL: OnceLock<Regex> = OnceLock::new();
    let lead = LEAD.get_or_init(|| Regex::new(r"(?i)^(?:(?:hey skydive|skydive|please|can you|could you|would you)[ ,!.]+)+").unwrap());
    let tail = TAIL.get_or_init(|| Regex::new(r"(?i)(?:,? (?:please|for me|thanks|thank you))*[.!? ]*$").unwrap());
    let text = text.trim();
    let text = &text[lead.find(text).map_or(0, |m| m.end())..];
    &text[..tail.find(text).map_or(text.len(), |m| m.start())]
}

fn pick(said: &str, list: &[(&str, &'static str, &'static str)]) -> Option<(&'static str, &'static str)> {
    list.iter().find(|(forms, ..)| forms.split('|').any(|f| f == said)).map(|(_, a, b)| (*a, *b))
}

fn opened(said: &str) -> Option<Job> {
    let name = ["open ", "launch ", "start ", "go to "].iter().find_map(|lead| said.strip_prefix(lead))?;
    let name = name.trim_end_matches(" app").trim_end_matches(" website");
    // Two programs of the same name are a question for someone who sees them.
    let mut same = gio::AppInfo::all().into_iter().filter(|a| a.should_show() && (plain(&a.name()) == name || plain(&a.display_name()) == name));
    if let (Some(app), None) = (same.next(), same.next()) {
        return Some(Job::OpenApp { id: app.id()?.to_string(), name: app.display_name().to_string() });
    }
    SITES.iter().find(|s| s.0 == name).map(|(_, name, url, _)| Job::OpenUrl { url: url.to_string(), name: name.to_string() })
}

/// "search YouTube for lofi", "search for lofi on YouTube" and "google lofi".
fn searched(text: &str) -> Option<Job> {
    static FORMS: OnceLock<[Regex; 3]> = OnceLock::new();
    let forms = FORMS.get_or_init(|| {
        [r"(?i)^search (?:on )?(?P<site>\w+) for (?P<words>.+)$", r"(?i)^search for (?P<words>.+) on (?P<site>\w+)$", r"(?i)^(?P<site>google) (?P<words>.+)$"].map(|f| Regex::new(f).unwrap())
    });
    let found = forms.iter().find_map(|f| f.captures(text))?;
    let (site, words) = (found["site"].to_lowercase(), found["words"].trim());
    let (_, name, _, search) = SITES.iter().find(|s| s.0 == site)?;
    let query: String = url::form_urlencoded::byte_serialize(words.as_bytes()).collect();
    Some(Job::OpenUrl { url: format!("{}{query}", (*search)?), name: format!("{name}: {words}") })
}

pub fn decide(text: &str) -> Option<Job> {
    let text = without_courtesy(text);
    if text.is_empty() || text.chars().count() > 160 {
        return None;
    }
    let said = plain(text);
    if let Some(sum) = sum(&said) {
        return Some(Job::Answer(sum));
    }
    if let Ok(steps) = commands::plan(text) {
        return Some(Job::Steps(steps));
    }
    if let Some((work, done)) = pick(&said, WINDOW) {
        return Some(Job::Window { work, done });
    }
    if matches!(said.as_str(), "close window" | "close this window") {
        return Some(Job::CloseWindow);
    }
    if let Some((method, done)) = pick(&said, MEDIA) {
        return Some(Job::Media { method, done });
    }
    searched(text).or_else(|| opened(&said))
}

/// "what is 12 times (3 + 4)"
fn sum(said: &str) -> Option<String> {
    let said = ["what is ", "whats ", "how much is ", "calculate "].iter().find_map(|lead| said.strip_prefix(lead)).unwrap_or(said);
    let mut said = said.trim_end_matches([' ', '=']).to_owned();
    for (word, sign) in [("multiplied by", "*"), ("divided by", "/"), ("times", "*"), ("plus", "+"), ("minus", "-"), ("over", "/"), ("×", "*"), ("x", "*"), ("÷", "/")] {
        said = said.replace(word, sign);
    }
    let is_sum = said.chars().all(|c| c.is_ascii_digit() || " .+-*/()".contains(c)) && said.trim_start_matches(['-', ' ']).contains(['+', '-', '*', '/']);
    if !is_sum || !said.contains(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let letters: Vec<char> = said.chars().filter(|c| !c.is_whitespace()).collect();
    let mut at = 0;
    let value = terms(&letters, &mut at).filter(|v| v.is_finite() && at == letters.len())?;
    let text = format!("{value:.6}");
    Some(text.trim_end_matches('0').trim_end_matches('.').to_owned())
}

fn terms(s: &[char], at: &mut usize) -> Option<f64> {
    let mut value = factors(s, at)?;
    while let Some(sign) = s.get(*at).filter(|c| "+-".contains(**c)) {
        *at += 1;
        let next = factors(s, at)?;
        value = if *sign == '+' { value + next } else { value - next };
    }
    Some(value)
}

fn factors(s: &[char], at: &mut usize) -> Option<f64> {
    let mut value = atom(s, at)?;
    while let Some(sign) = s.get(*at).filter(|c| "*/".contains(**c)) {
        *at += 1;
        let next = atom(s, at)?;
        value = if *sign == '*' { value * next } else { value / next };
    }
    Some(value)
}

fn atom(s: &[char], at: &mut usize) -> Option<f64> {
    match s.get(*at)? {
        '-' => {
            *at += 1;
            Some(-atom(s, at)?)
        }
        '(' => {
            *at += 1;
            let value = terms(s, at)?;
            (s.get(*at) == Some(&')')).then(|| *at += 1)?;
            Some(value)
        }
        _ => {
            let from = *at;
            while s.get(*at).is_some_and(|c| c.is_ascii_digit() || *c == '.') {
                *at += 1;
            }
            s[from..*at].iter().collect::<String>().parse().ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums() {
        assert_eq!(sum("what is 12*(3+4)").as_deref(), Some("84"));
        assert_eq!(sum("10 / 4").as_deref(), Some("2.5"));
        assert_eq!(sum("5 times 6").as_deref(), Some("30"));
        assert_eq!(sum("100 divided by 8").as_deref(), Some("12.5"));
        assert_eq!(sum("-3 + 5").as_deref(), Some("2"));
        // A date and a phone number are no sums, and neither is what has none.
        for no in ["1/0", "12", "-7", "2024", "(3+4", "3++", "what is"] {
            assert_eq!(sum(no), None, "{no}");
        }
        assert_eq!(sum(&format!("{}1+1", "(".repeat(100))), None);
    }

    #[test]
    fn searches_and_sites() {
        let url = |t: &str| match decide(t) {
            Some(Job::OpenUrl { url, .. }) => url,
            other => panic!("{t}: {other:?}"),
        };
        assert_eq!(url("Search YouTube for Lofi music."), "https://www.youtube.com/results?search_query=Lofi+music");
        assert_eq!(url("please google weather in Århus"), "https://www.google.com/search?q=weather+in+%C3%85rhus");
        assert_eq!(url("search for rust gtk on GitHub"), "https://github.com/search?q=rust+gtk");
        assert_eq!(url("Hey Skydive, open Wikipedia, please."), "https://en.wikipedia.org");
    }

    #[test]
    fn windows_and_media() {
        assert!(matches!(decide("Minimize the window"), Some(Job::Window { work: "minimize", .. })));
        assert!(matches!(decide("next song please"), Some(Job::Media { method: "Next", .. })));
        assert!(matches!(decide("Close this window."), Some(Job::CloseWindow)));
    }

    #[test]
    fn the_rest_is_for_the_model() {
        for t in ["how are you", "open the github page and summarize my last repo", "open the first video on youtube", "write me a poem", "", "delete this", "search my mail for invoices"] {
            assert!(decide(t).is_none(), "{t}: {:?}", decide(t));
        }
    }
}
