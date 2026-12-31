//! What was said into an open microphone: the name, a word that stops, an answer to a question, or nothing for us.
use crate::commands::norm;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Said {
    Stop,
    Yes,
    No,
}

fn words(text: &str) -> Vec<String> {
    norm(text).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// How many letters are other ones.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut before = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let here = row[j + 1];
            row[j + 1] = (before + usize::from(x != *y)).min(here + 1).min(row[j] + 1);
            before = here;
        }
    }
    row[b.len()]
}

/// What follows the name, empty when only the name was said. The name counts only at the start: talking about it is not calling it.
pub fn after_name(text: &str, names: &[String]) -> Option<String> {
    let heard = words(text);
    let spoken = names.iter().map(|n| words(n).concat());
    let mut best: Option<(usize, usize)> = None;
    for name in spoken.filter(|n| n.chars().count() >= 4) {
        let allowed = if name.chars().count() >= 7 { 2 } else { 1 };
        for count in 1..=heard.len().min(4) {
            let far = distance(&heard[..count].concat(), &name);
            // Of two as near, the longer: "Hey Skydive".
            if far <= allowed && best.is_none_or(|(d, c)| (far, usize::MAX - count) < (d, usize::MAX - c)) {
                best = Some((far, count));
            }
        }
    }
    let (_, count) = best?;
    let mut left = count;
    let mut inside = false;
    for (i, c) in text.char_indices() {
        if c.is_alphanumeric() {
            if !inside && left == 0 {
                return Some(text[i..].trim().to_owned());
            }
            inside = true;
        } else if inside && !matches!(c, '\'' | '’') {
            inside = false;
            left -= 1;
        }
    }
    Some(String::new())
}

/// Only words that are nothing but that: "stop the music" is a request.
pub fn said(text: &str) -> Option<Said> {
    match words(text).join(" ").as_str() {
        "stop" | "stop it" | "stop that" | "stop now" | "please stop" | "ok stop" | "okay stop" | "halt" => Some(Said::Stop),
        "yes" | "yes please" | "yes confirm" | "confirm" | "confirmed" | "approve" => Some(Said::Yes),
        "no" | "no cancel" | "no dont" | "dont" | "cancel" | "cancel it" | "cancel that" | "never mind" | "nevermind" => Some(Said::No),
        // To stop for nothing does no harm, so one letter may be wrong there. To agree for nothing does.
        one if distance(one, "cancel") == 1 => Some(Said::No),
        _ => None,
    }
}

/// A yes to the question whether to send, and to no other.
pub fn says_send(text: &str) -> bool {
    matches!(words(text).join(" ").as_str(), "send" | "send it" | "yes send" | "yes send it")
}

/// What the recognizer makes up out of a noise.
pub fn is_noise(text: &str) -> bool {
    let words = words(text).join(" ");
    let made_up = ["thanks for watching", "thank you for watching", "subtitles by", "blank audio", "please subscribe"];
    words.chars().count() < 3 || matches!(words.as_str(), "you" | "thank you" | "bye") || made_up.iter().any(|m| words.contains(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_heard_at_the_start_only() {
        let names = ["Skydive".to_owned(), "Hey Skydive".to_owned()];
        for (text, rest) in [
            ("Skydive, open YouTube.", "open YouTube."),
            ("Sky dive open YouTube", "open YouTube"),
            ("Hey Skydive! What's the time?", "What's the time?"),
            ("Skydive.", ""),
        ] {
            assert_eq!(after_name(text, &names).as_deref(), Some(rest), "{text}");
        }
        for text in ["I tried Skydive yesterday", "Open YouTube", "Sky", "What are we doing tonight", ""] {
            assert_eq!(after_name(text, &names), None, "{text}");
        }
    }

    #[test]
    fn only_a_whole_answer_is_one() {
        assert_eq!(said("Stop!"), Some(Said::Stop));
        assert_eq!(said("Yes, confirm."), Some(Said::Yes));
        assert_eq!(said("Cancel"), Some(Said::No));
        assert_eq!(said("Cancer."), Some(Said::No));
        assert_eq!(said("Yet"), None);
        for text in ["Stop the music", "Yes but save it first", "Press the confirm button", ""] {
            assert_eq!(said(text), None, "{text}");
        }
        for text in ["Send it.", "Yes, send it"] {
            assert!(says_send(text) && said(text).is_none(), "{text}");
        }
        for text in ["Don't send it", "Send it tomorrow", "Send this to Anna", ""] {
            assert!(!says_send(text), "{text}");
        }
        assert!(is_noise("Thanks for watching!") && is_noise("Hm") && !is_noise("What time is it?"));
    }
}
