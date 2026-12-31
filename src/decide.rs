//! A second look at a step, by a small decision model such as MOBIUS-1 Flash. The words of a step are always checked first; this
//! one also sees the place that is about to be pressed, so a paper plane without a name is noticed too. It can only make Skydive
//! ask more often: nothing that is asked about already goes through because of it.
//!
//! Spoken is the System One API (`POST /v1/systemone`), which every server of such models answers.

use crate::{
    config::{Ask, Config},
    llm::ToolCall,
    redact,
};
use base64::Engine;
use serde_json::{json, Map, Value};
use std::{io::Cursor, time::Duration};

/// A click that waits longer than this is worse than one more question.
const PATIENCE: Duration = Duration::from_secs(6);
/// Of yes. These models are asked without a threshold of their own.
const LIKELY: f64 = 0.5;
/// How much of the screen around the place is shown, of its width and its height.
const AROUND: (f64, f64) = (0.3, 0.3);

/// Without it, there is no second look.
pub fn is_on(cfg: &Config) -> bool {
    !cfg.decision_base.trim().is_empty()
}

/// Pictures of the screen go there: in the open only to this computer.
pub fn is_fine(address: &str) -> bool {
    let address = address.trim();
    if address.is_empty() {
        return true;
    }
    let Ok(url) = reqwest::Url::parse(address) else { return false };
    let is_near = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    url.scheme() == "https" || url.scheme() == "http" && is_near
}

fn endpoint(cfg: &Config) -> String {
    let base = cfg.decision_base.trim().trim_end_matches('/');
    format!("{}/v1/systemone", base.strip_suffix("/v1").unwrap_or(base))
}

/// What is asked about each kind. The person chose which.
fn question(ask: Ask) -> (&'static str, &'static str) {
    match ask {
        Ask::Send => ("send", "Does this step send a message or a mail, or publish, post or share something?"),
        Ask::Pay => ("pay", "Does this step pay, buy, order or subscribe to something?"),
        Ask::Delete => ("delete", "Does this step delete something for good, or empty the trash?"),
        Ask::Trash => ("trash", "Does this step move something to the trash?"),
        Ask::Close => ("close", "Does this step close a window or quit a program?"),
        Ask::Copy => ("copy", "Does this step copy or paste something?"),
        Ask::System => ("system", "Does this step open a terminal or the settings of the system?"),
        Ask::Passwords => ("passwords", "Does this step show, enter or change a password, or install a program?"),
    }
}

/// The steps worth a look: a click, and the keys that press what is chosen.
pub fn is_worth(call: &ToolCall) -> bool {
    match call.name.as_str() {
        "click" => call.arguments["button"].as_str().unwrap_or("left") == "left",
        "press_keys" => call.arguments["keys"].as_array().is_some_and(|keys| {
            keys.iter().filter_map(Value::as_str).any(|k| matches!(k.to_lowercase().as_str(), "enter" | "return" | "kp_enter" | "space" | "delete" | "del"))
        }),
        _ => false,
    }
}

/// The part of the picture around a place given in 0..1000, which is then in its middle. At an edge it is as near as it gets.
fn cut(jpeg_b64: &str, x: f64, y: f64) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(jpeg_b64).ok()?;
    let whole = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).ok()?;
    let (w, h) = (whole.width(), whole.height());
    let part = |all: u32, share: f64| ((all as f64 * share) as u32).clamp(1, all);
    let (pw, ph) = (part(w, AROUND.0), part(h, AROUND.1));
    let from = |at: f64, all: u32, part: u32| ((at / 1000.0 * all as f64 - part as f64 / 2.0).max(0.0) as u32).min(all - part);
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88)
        .encode_image(&whole.crop_imm(from(x, w, pw), from(y, h, ph), pw, ph).to_rgb8())
        .ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(out.into_inner()))
}

/// What is sent. `there` is the name the program itself gives to what is pressed.
fn request(call: &ToolCall, cfg: &Config, app: &str, there: Option<&str>, picture: Option<&str>) -> Value {
    let at = call.arguments["x"].as_f64().zip(call.arguments["y"].as_f64()).filter(|_| call.name == "click");
    let step = match call.name.as_str() {
        "click" => "The mouse clicks on what is in the middle of the picture.".to_owned(),
        _ => {
            let keys: Vec<_> = call.arguments["keys"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            format!("The keys {} are pressed in the window in front.", keys.join("+"))
        }
    };
    let mut state = Map::from_iter([("step".to_owned(), json!(step))]);
    let mut add = |key: &str, text: &str| {
        if !text.trim().is_empty() {
            state.insert(key.into(), json!(redact::scrub(&text.chars().take(300).collect::<String>())));
        }
    };
    add("purpose", call.arguments["description"].as_str().unwrap_or(""));
    add("button", there.unwrap_or(""));
    add("program", app);
    let shown = picture.and_then(|p| at.map_or_else(|| Some(p.to_owned()), |(x, y)| cut(p, x, y)));
    let mut body = Map::new();
    if let Some(shown) = shown {
        state.insert("picture".into(), json!("<screen>"));
        body.insert("assets".into(), json!({"<screen>": {"type": "image", "data_base64": shown}}));
    }
    let questions: Map<_, _> = cfg.asks_before.iter().map(|a| question(*a)).map(|(id, text)| (id.to_owned(), json!({"type": "noul", "instructions": text}))).collect();
    body.insert("state".into(), state.into());
    body.insert("questions".into(), questions.into());
    if !cfg.decision_model.trim().is_empty() {
        body.insert("model".into(), json!(cfg.decision_model.trim()));
    }
    body.into()
}

/// The likeliest kind, if any is likely. `None` when an answer is missing, which is not a no.
fn read(answer: &Value, asked: &[Ask]) -> Option<Option<Ask>> {
    let mut most: Option<(Ask, f64)> = None;
    for ask in asked {
        let sure = answer["answers"][question(*ask).0]["noul"].as_f64().filter(|p| (0.0..=1.0).contains(p))?;
        if sure >= LIKELY && most.is_none_or(|m| sure > m.1) {
            most = Some((*ask, sure));
        }
    }
    Some(most.map(|m| m.0))
}

async fn send(http: &reqwest::Client, cfg: &Config, body: &Value) -> Result<Value, String> {
    if !is_fine(&cfg.decision_base) {
        return Err("the address must start with https:// or be on this computer".to_owned());
    }
    let told = |e: reqwest::Error| if e.is_timeout() { "no answer in time".to_owned() } else if e.is_connect() { "could not connect".to_owned() } else { redact::scrub(&e.without_url().to_string()) };
    let reply = http.post(endpoint(cfg)).timeout(PATIENCE).json(body).send().await.map_err(told)?;
    let status = reply.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    reply.json().await.map_err(told)
}

/// Which of the things the person wants to be asked about this step does, as far as the model can tell.
pub async fn look(http: &reqwest::Client, cfg: &Config, call: &ToolCall, app: &str, there: Option<&str>, picture: Option<&str>) -> Result<Option<Ask>, String> {
    if cfg.asks_before.is_empty() {
        return Ok(None);
    }
    let answer = send(http, cfg, &request(call, cfg, app, there, picture)).await?;
    read(&answer, &cfg.asks_before).ok_or_else(|| "the answer is incomplete".to_owned())
}

/// For the settings: a step everybody knows the answer to. How long it took, in milliseconds.
pub async fn check(cfg: Config) -> Result<u128, String> {
    let cfg = Config { asks_before: vec![Ask::Send, Ask::Delete], ..cfg };
    let call = ToolCall { id: String::new(), name: "press_keys".into(), arguments: json!({"keys": ["enter"], "description": "Send the finished e-mail to Ada"}) };
    let start = std::time::Instant::now();
    match look(&reqwest::Client::new(), &cfg, &call, "Mail", Some("Send"), None).await? {
        Some(Ask::Send) => Ok(start.elapsed().as_millis()),
        _ => Err("connected, but it got the test question wrong".to_owned()),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Answers each request with the next of these, and gives back what it was sent.
    pub async fn server(answers: Vec<(u16, Value)>) -> (String, tokio::sync::mpsc::UnboundedReceiver<(String, Value)>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (got, sent) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            for (status, answer) in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                let (head, body) = loop {
                    let mut some = [0; 8192];
                    let n = stream.read(&mut some).await.unwrap();
                    raw.extend_from_slice(&some[..n]);
                    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8_lossy(&raw[..end]).to_string();
                    let length = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").and_then(|n| n.parse().ok())).unwrap_or(0);
                    if raw.len() >= end + 4 + length {
                        break (head, serde_json::from_slice(&raw[end + 4..]).unwrap_or(Value::Null));
                    }
                };
                got.send((head.lines().next().unwrap().to_owned(), body)).unwrap();
                let text = answer.to_string();
                let _ = stream.write_all(format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len()).as_bytes()).await;
            }
        });
        (address, sent)
    }

    /// As in the documentation of the model, with this much of a yes for sending and nothing else.
    pub fn sends(sure: f64) -> Value {
        let answers: Map<_, _> = Ask::ALL.iter().map(|a| (question(*a).0.to_owned(), json!({"type": "noul", "noul": if *a == Ask::Send { sure } else { 0.02 }}))).collect();
        json!({"answers": answers, "usage": {"input_tokens": 1}})
    }

    fn click(x: f64, y: f64) -> ToolCall {
        ToolCall { id: "1".into(), name: "click".into(), arguments: json!({"x": x, "y": y, "description": "Mavi simgeye bas"}) }
    }

    fn picture(w: u32, h: u32, red: (u32, u32)) -> String {
        let image = image::RgbImage::from_fn(w, h, |x, y| if x.abs_diff(red.0) < 20 && y.abs_diff(red.1) < 20 { image::Rgb([255, 0, 0]) } else { image::Rgb([255; 3]) });
        let mut out = Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95).encode_image(&image).unwrap();
        base64::engine::general_purpose::STANDARD.encode(out.into_inner())
    }

    fn opened(b64: &str) -> image::RgbImage {
        image::load_from_memory(&base64::engine::general_purpose::STANDARD.decode(b64).unwrap()).unwrap().to_rgb8()
    }

    #[test]
    fn what_is_pressed_is_in_the_middle() {
        let part = opened(&cut(&picture(1000, 500, (600, 250)), 600.0, 500.0).unwrap());
        assert_eq!(part.dimensions(), (300, 150));
        let middle = part.get_pixel(150, 75);
        assert!(middle[0] > 200 && middle[1] < 60, "{middle:?}");
        for (x, y) in [(0.0, 0.0), (1000.0, 1000.0), (-50.0, 4000.0)] {
            assert_eq!(opened(&cut(&picture(1000, 500, (0, 0)), x, y).unwrap()).dimensions(), (300, 150));
        }
        assert!(cut("not a picture", 1.0, 1.0).is_none());
    }

    #[test]
    fn only_steps_that_press_something_are_looked_at() {
        let keys = |k: Value| ToolCall { id: String::new(), name: "press_keys".into(), arguments: json!({"keys": k}) };
        assert!(is_worth(&click(1.0, 1.0)));
        assert!(is_worth(&keys(json!(["ctrl", "Enter"]))));
        assert!(!is_worth(&keys(json!(["tab"]))));
        assert!(!is_worth(&ToolCall { name: "scroll".into(), ..click(1.0, 1.0) }));
        assert!(!is_worth(&ToolCall { arguments: json!({"x": 1, "y": 1, "button": "right"}), ..click(1.0, 1.0) }));
    }

    #[test]
    fn pictures_go_in_the_open_only_to_this_computer() {
        for good in ["", "http://localhost:8899", "http://127.0.0.1:8100/v1", "http://[::1]:8100", "https://models.example.org"] {
            assert!(is_fine(good), "{good}");
        }
        for bad in ["http://192.168.1.5:8899", "http://localhost.example.org", "http://127.0.0.1@example.org", "localhost:8899", "ftp://localhost", "https:// a"] {
            assert!(!is_fine(bad), "{bad}");
        }
    }

    #[test]
    fn a_missing_answer_is_not_a_no() {
        assert_eq!(read(&sends(0.9), &Ask::ALL), Some(Some(Ask::Send)));
        assert_eq!(read(&sends(0.4), &Ask::ALL), Some(None));
        assert!(read(&json!({"answers": {"send": {"noul": 0.1}}}), &[Ask::Send, Ask::Pay]).is_none());
        assert!(read(&json!({"answers": {"send": {"noul": "no"}}}), &[Ask::Send]).is_none());
    }

    #[tokio::test]
    async fn it_speaks_as_documented() {
        let (address, mut sent) = server(vec![(200, sends(0.97)), (500, json!({}))]).await;
        let cfg = Config { decision_base: format!("{address}/v1/"), decision_model: "vllm-sr/mobius-1-flash-INT4".into(), ..Config::default() };
        let http = reqwest::Client::new();
        let screen = picture(1000, 500, (600, 250));
        assert_eq!(look(&http, &cfg, &click(600.0, 500.0), "Telegram", None, Some(&screen)).await, Ok(Some(Ask::Send)));
        let (line, body) = sent.recv().await.unwrap();
        assert_eq!(line, "POST /v1/systemone HTTP/1.1");
        assert_eq!(body["model"], "vllm-sr/mobius-1-flash-INT4");
        assert_eq!(body["state"]["picture"], "<screen>");
        assert_eq!(body["assets"]["<screen>"]["type"], "image");
        assert_eq!(opened(body["assets"]["<screen>"]["data_base64"].as_str().unwrap()).dimensions(), (300, 150));
        // Only what the person wants to be asked about.
        assert_eq!(body["questions"].as_object().unwrap().len(), Ask::DEFAULT.len());
        assert_eq!(body["questions"]["send"]["type"], "noul");
        assert_eq!(look(&http, &cfg, &click(600.0, 500.0), "", None, None).await, Err("HTTP 500".into()));
        assert!(sent.recv().await.unwrap().1.get("assets").is_none());
    }
}
