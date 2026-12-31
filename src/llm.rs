//! Multi-provider async LLM client supporting OpenRouter, OpenAI, Anthropic, Google, Ollama, and Custom APIs.

use crate::{
    config::{Config, Provider},
    redact,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug)]
pub enum ContentPart {
    Text(String),
    ImageJpeg(String),   // base64 JPEG
    InputAudioWav(Vec<u8>), // raw 16kHz mono WAV bytes
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<ContentPart>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            parts: vec![ContentPart::Text(text.into())],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            parts: vec![ContentPart::Text(text.into())],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn user_parts(parts: Vec<ContentPart>) -> Self {
        Self {
            role: Role::User,
            parts,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn assistant(text: String, tool_calls: Vec<ToolCall>) -> Self {
        let parts = if text.is_empty() {
            Vec::new()
        } else {
            vec![ContentPart::Text(text)]
        };
        Self {
            role: Role::Assistant,
            parts,
            tool_calls,
            tool_call_id: None,
        }
    }

    pub fn tool_result(id: String, text: String, image_b64: Option<String>) -> Self {
        let mut parts = vec![ContentPart::Text(text)];
        if let Some(b64) = image_b64 {
            parts.push(ContentPart::ImageJpeg(b64));
        }
        Self {
            role: Role::Tool,
            parts,
            tool_calls: Vec::new(),
            tool_call_id: Some(id),
        }
    }

    pub fn text_joined(&self) -> String {
        self.parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

#[derive(Clone, Debug)]
pub struct LlmResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
}

#[derive(Clone)]
pub struct LlmClient {
    http: reqwest::Client,
}

impl LlmClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(75))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { http }
    }

    pub async fn chat(
        &self,
        cfg: &Config,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> Result<LlmResponse, String> {
        if cfg.provider == Provider::ChatGpt {
            return crate::chatgpt::Plan::new(self.http.clone()).chat(cfg, messages, tools).await.inspect_err(|e| log_last_error(e));
        }
        if cfg.provider.is_program() {
            return Err("This provider works through its own program.".into());
        }
        if cfg.provider == Provider::Anthropic {
            return self.chat_anthropic(cfg, messages, tools).await;
        }
        self.chat_openai_compat(cfg, messages, tools).await
    }

    async fn chat_openai_compat(
        &self,
        cfg: &Config,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> Result<LlmResponse, String> {
        let base = cfg.effective_api_base();
        let url = format!("{base}/chat/completions");
        let payload = build_openai_payload(cfg, messages, tools);

        let mut req = self.http.post(&url).json(&payload);
        if let Some(key) = cfg.resolve_api_key() {
            req = req.bearer_auth(key);
        } else if cfg.provider != Provider::Ollama && cfg.provider != Provider::Custom {
            let env_name = cfg.provider.env_key_name().unwrap_or("API_KEY");
            return Err(format!(
                "{} needs the environment variable {} or a key in Settings.",
                cfg.provider.label(),
                env_name
            ));
        }
        if cfg.provider == Provider::OpenRouter {
            req = req
                .header("X-Title", "Skydive Linux");
        }

        let res = req.send().await.map_err(|e| {
            redact::scrub(&format!("Could not connect to {}: {e}", cfg.provider.label()))
        })?;
        let status = res.status();
        let raw_text = res
            .text()
            .await
            .map_err(|e| redact::scrub(&format!("Could not read the answer: {e}")))?;
        if !status.is_success() {
            return Err(friendly_http_error(status.as_u16(), &raw_text));
        }
        let body: Value =
            serde_json::from_str(&raw_text).map_err(|_| "The answer of the model is not JSON.")?;
        parse_openai_response(&body)
    }

    async fn chat_anthropic(
        &self,
        cfg: &Config,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> Result<LlmResponse, String> {
        let key = cfg.resolve_api_key().ok_or_else(|| {
            "Anthropic needs ANTHROPIC_API_KEY or an API key in Settings.".to_owned()
        })?;
        let base = cfg.effective_api_base();
        let url = format!("{base}/v1/messages");
        let payload = build_anthropic_payload(cfg, messages, tools);
        let res = self
            .http
            .post(&url)
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .json(&payload)
            .send()
            .await
            .map_err(|e| redact::scrub(&format!("Could not connect to Anthropic: {e}")))?;
        let status = res.status();
        let raw_text = res
            .text()
            .await
            .map_err(|e| redact::scrub(&format!("Could not read the answer: {e}")))?;
        if !status.is_success() {
            return Err(friendly_http_error(status.as_u16(), &raw_text));
        }
        let body: Value =
            serde_json::from_str(&raw_text).map_err(|_| "Could not read the answer of Anthropic.")?;
        parse_anthropic_response(&body)
    }
}

fn log_last_error(msg: &str) {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("skydive-linux");
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join("last-error.log"), redact::scrub(msg));
    }
}

fn friendly_http_error(code: u16, body: &str) -> String {
    let snippet = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or_else(|| v["message"].as_str())
                .map(|s| s.to_owned())
        })
        .unwrap_or_default();
    let msg = match code {
        401 | 403 => "The API refused access. Check the key and what it may use.".into(),
        402 => "API bakiyesi yetersiz.".into(),
        404 => format!("Model not found ({snippet}). Choose another one in Settings."),
        429 => "The request limit is reached. Try again in a while.".into(),
        _ => format!("Model error (HTTP {code}): {snippet}"),
    };
    let clean = redact::scrub(&msg);
    log_last_error(&clean);
    clean
}

/// What the model thinks before it answers counts too.
const MOST_TOKENS: u32 = 8000;

pub fn build_openai_payload(cfg: &Config, messages: &[Message], tools: &[ToolDef]) -> Value {
    let mut wire_msgs: Vec<Value> = Vec::with_capacity(messages.len() + 2);
    for msg in messages {
        match msg.role {
            Role::System => {
                wire_msgs.push(json!({"role": "system", "content": msg.text_joined()}));
            }
            Role::User => {
                wire_msgs.push(json!({"role": "user", "content": encode_openai_parts(&msg.parts)}));
            }
            Role::Assistant => {
                let mut obj = json!({"role": "assistant"});
                let txt = msg.text_joined();
                if !txt.is_empty() {
                    obj["content"] = Value::String(txt);
                } else {
                    obj["content"] = Value::Null;
                }
                if !msg.tool_calls.is_empty() {
                    let tcs: Vec<Value> = msg
                        .tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {
                                    "name": tc.name,
                                    "arguments": serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".into()),
                                }
                            })
                        })
                        .collect();
                    obj["tool_calls"] = Value::Array(tcs);
                }
                wire_msgs.push(obj);
            }
            Role::Tool => {
                let id = msg.tool_call_id.clone().unwrap_or_default();
                let txt = msg.text_joined();
                wire_msgs.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "content": txt,
                }));
                // OpenAI-compatible tool messages are text-only; attach returned screenshots right after as user image frame.
                let images: Vec<Value> = msg
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::ImageJpeg(b64) => Some(json!({
                            "type": "image_url",
                            "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}
                        })),
                        _ => None,
                    })
                    .collect();
                if !images.is_empty() {
                    let mut content = vec![json!({"type": "text", "text": "[The screen now]"})];
                    content.extend(images);
                    wire_msgs.push(json!({"role": "user", "content": content}));
                }
            }
        }
    }

    let mut payload = json!({
        "model": cfg.wire_model(),
        "messages": wire_msgs,
    });
    // OpenAI itself takes only the new name; the others know the old one.
    payload[if cfg.provider == Provider::OpenAI { "max_completion_tokens" } else { "max_tokens" }] = json!(MOST_TOKENS);
    if !tools.is_empty() {
        let tool_list: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        payload["tools"] = Value::Array(tool_list);
        payload["tool_choice"] = json!("auto");
    }
    payload
}

fn encode_openai_parts(parts: &[ContentPart]) -> Value {
    if parts.len() == 1 {
        if let ContentPart::Text(t) = &parts[0] {
            return Value::String(redact::scrub(t));
        }
    }
    let arr: Vec<Value> = parts
        .iter()
        .map(|p| match p {
            ContentPart::Text(t) => json!({"type": "text", "text": redact::scrub(t)}),
            ContentPart::ImageJpeg(b64) => json!({
                "type": "image_url",
                "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}
            }),
            ContentPart::InputAudioWav(wav) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(wav);
                json!({
                    "type": "input_audio",
                    "input_audio": {
                        "data": b64,
                        "format": "wav"
                    }
                })
            }
        })
        .collect();
    Value::Array(arr)
}

pub fn parse_openai_response(body: &Value) -> Result<LlmResponse, String> {
    let message = &body["choices"][0]["message"];
    if message.is_null() {
        return Err("The model gave an empty answer.".into());
    }
    let raw_text = match &message["content"] {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let mut tool_calls = Vec::new();
    if let Some(arr) = message["tool_calls"].as_array() {
        for (idx, tc) in arr.iter().enumerate() {
            let id = tc["id"]
                .as_str()
                .map(|s| s.to_owned())
                .unwrap_or_else(|| format!("call_{idx}"));
            let name = tc["function"]["name"].as_str().unwrap_or("").to_owned();
            if name.is_empty() {
                continue;
            }
            let args_val = match &tc["function"]["arguments"] {
                Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                Value::Object(_) => tc["function"]["arguments"].clone(),
                _ => json!({}),
            };
            tool_calls.push(ToolCall {
                id,
                name,
                arguments: args_val,
            });
        }
    }

    // Fallback for models that emit JSON tool call inside plain text.
    let mut text = redact::scrub(raw_text.trim());
    if tool_calls.is_empty() && text.starts_with('{') && text.ends_with('}') {
        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
            if let Some(name) = parsed["tool"].as_str().or_else(|| parsed["name"].as_str()) {
                let args = parsed
                    .get("arguments")
                    .or_else(|| parsed.get("args"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                tool_calls.push(ToolCall {
                    id: "fallback_0".into(),
                    name: name.to_owned(),
                    arguments: args,
                });
                text.clear();
            }
        }
    }

    Ok(LlmResponse { text, tool_calls })
}

pub fn build_anthropic_payload(cfg: &Config, messages: &[Message], tools: &[ToolDef]) -> Value {
    let mut system_parts = Vec::new();
    let mut wire_msgs: Vec<Value> = Vec::new();
    for msg in messages {
        match msg.role {
            Role::System => system_parts.push(msg.text_joined()),
            Role::User => {
                let content: Vec<Value> = msg
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::Text(t) => Some(json!({"type": "text", "text": redact::scrub(t)})),
                        ContentPart::ImageJpeg(b64) => Some(json!({
                            "type": "image",
                            "source": {"type": "base64", "media_type": "image/jpeg", "data": b64}
                        })),
                        ContentPart::InputAudioWav(_) => None,
                    })
                    .collect();
                wire_msgs.push(json!({"role": "user", "content": content}));
            }
            Role::Assistant => {
                let mut content = Vec::new();
                let txt = msg.text_joined();
                if !txt.is_empty() {
                    content.push(json!({"type": "text", "text": txt}));
                }
                for tc in &msg.tool_calls {
                    content.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": tc.arguments,
                    }));
                }
                wire_msgs.push(json!({"role": "assistant", "content": content}));
            }
            Role::Tool => {
                let mut inner = vec![json!({"type": "text", "text": msg.text_joined()})];
                for p in &msg.parts {
                    if let ContentPart::ImageJpeg(b64) = p {
                        inner.push(json!({
                            "type": "image",
                            "source": {"type": "base64", "media_type": "image/jpeg", "data": b64}
                        }));
                    }
                }
                wire_msgs.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
                        "content": inner,
                    }]
                }));
            }
        }
    }
    let mut payload = json!({
        "model": cfg.wire_model(),
        "max_tokens": MOST_TOKENS,
        "system": system_parts.join("\n"),
        "messages": wire_msgs,
    });
    if !tools.is_empty() {
        payload["tools"] = Value::Array(
            tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters,
                    })
                })
                .collect(),
        );
    }
    payload
}

pub fn parse_anthropic_response(body: &Value) -> Result<LlmResponse, String> {
    if body["stop_reason"] == "refusal" {
        return Err("The model refused to answer this request.".into());
    }
    // Its thinking is left out, and never sent back: old pictures are taken out of the history, and thinking may only
    // go back with a history that did not change.
    let content = body["content"]
        .as_array()
        .ok_or("Anthropic gave an empty answer.")?;
    let mut texts = Vec::new();
    let mut tool_calls = Vec::new();
    for block in content {
        match block["type"].as_str() {
            Some("text") => {
                if let Some(t) = block["text"].as_str() {
                    texts.push(t.to_owned());
                }
            }
            Some("tool_use") => {
                let id = block["id"].as_str().unwrap_or("tool_0").to_owned();
                let name = block["name"].as_str().unwrap_or("").to_owned();
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                if !name.is_empty() {
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        arguments: input,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(LlmResponse {
        text: redact::scrub(texts.join("\n").trim()),
        tool_calls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_MODEL;

    #[test]
    fn builds_openai_multimodal_payload_with_audio_and_image() {
        let cfg = Config { provider: Provider::OpenRouter, model: DEFAULT_MODEL.into(), ..Config::default() };
        let msgs = vec![
            Message::system("System"),
            Message::user_parts(vec![
                ContentPart::Text("Look at this".into()),
                ContentPart::ImageJpeg("AAAA".into()),
                ContentPart::InputAudioWav(vec![1, 2, 3, 4]),
            ]),
        ];
        let payload = build_openai_payload(&cfg, &msgs, &[]);
        assert_eq!(payload["model"], DEFAULT_MODEL);
        assert!(payload.get("temperature").is_none());
        let content = payload["messages"][1]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[2]["type"], "input_audio");
        assert_eq!(content[2]["input_audio"]["format"], "wav");
    }

    #[test]
    fn parses_tool_calls_and_scrubs_secrets() {
        let raw = json!({
            "choices": [{
                "message": {
                    "content": "Right, sk-12345678901234567890",
                    "tool_calls": [{
                        "id": "call_1",
                        "function": {
                            "name": "click",
                            "arguments": "{\"x\":500,\"y\":300,\"description\":\"The OK button\"}"
                        }
                    }]
                }
            }]
        });
        let resp = parse_openai_response(&raw).unwrap();
        assert_eq!(resp.text, "Right, [redacted]");
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "click");
        assert_eq!(resp.tool_calls[0].arguments["x"], 500);
    }

    #[test]
    fn parses_anthropic_tool_use() {
        let raw = json!({
            "content": [
                {"type": "text", "text": "I am clicking"},
                {"type": "tool_use", "id": "tu_1", "name": "open_app", "input": {"name": "Firefox"}}
            ]
        });
        let resp = parse_anthropic_response(&raw).unwrap();
        assert_eq!(resp.text, "I am clicking");
        assert_eq!(resp.tool_calls[0].name, "open_app");
        assert_eq!(resp.tool_calls[0].arguments["name"], "Firefox");
    }
}
