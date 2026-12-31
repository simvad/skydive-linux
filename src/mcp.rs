//! Minimal stdio JSON-RPC 2.0 MCP server (`skydive-linux --mcp`).

use crate::{
    agent::{call_summary, Runs},
    cloud::Cloud,
    config::Config,
    desktop::{wayland::CapturedFrame, DesktopController, Keyboard},
    llm::ToolCall,
};
use serde_json::{json, Value};
use std::{
    future::Future,
    io::{self, BufRead, Write},
    sync::Arc,
    time::Duration,
};

/// The program that asks waits no longer than this for a person who goes on typing.
const PATIENCE: Duration = Duration::from_secs(20);
const STOPPED: &str = "The person stopped this from the screen. Do not try again: tell them, and wait until they ask for more.";
const BUSY: &str = "The person is using the mouse or the keyboard, so nothing was done. Look at the screen again before going on.";

pub struct Host {
    desktop: DesktopController,
    runs: Runs,
    cloud: Cloud,
}

impl Host {
    pub fn new(desktop: DesktopController) -> Self {
        let runs = Runs::default();
        let cloud = Cloud::new(runs.clone());
        desktop.set_curtain(cloud.curtain());
        Self { desktop, runs, cloud }
    }

    /// Whatever is done on the screen, the person sees it, goes first, and can stop it.
    async fn work<T>(&self, work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
        if self.cloud.is_stopped() {
            return Err(STOPPED.into());
        }
        let run = self.runs.next_after_person(PATIENCE).await.ok_or(BUSY)?;
        let done = tokio::select! {
            done = work => done,
            _ = self.runs.stopped(run) => Err(STOPPED.into()),
        };
        self.cloud.rest();
        done
    }

    async fn show(&self, title: String) {
        let main = if self.cloud.is_shown() { None } else { self.desktop.main_screen().await };
        self.cloud.step(title, main).await;
    }

    async fn look(&self) -> Result<(CapturedFrame, String, String), String> {
        let title = summary("observe_screen", &json!({}));
        // The first look does not wait for the cloud to open.
        let was_shown = self.cloud.is_shown();
        if was_shown {
            self.show(title.clone()).await;
        }
        let seen = self.desktop.observe(true).await;
        if !was_shown && seen.is_ok() {
            self.show(title).await;
        }
        seen
    }

    async fn act(&self, action: String, a: Value) -> Result<String, String> {
        let cfg = Config::load();
        let desktop = &self.desktop;
        let number = |name: &str| a[name].as_f64().unwrap_or(500.0);
        let words = |name: &str| a[name].as_str().unwrap_or("");
        self.show(summary(&action, &a)).await;
        let at = match action.as_str() {
            "click" | "move_mouse" | "scroll" => Some((number("x"), number("y"))),
            "drag" => Some((number("x2"), number("y2"))),
            _ => None,
        };
        if let Some(place) = at.filter(|_| cfg.show_marks).and_then(|(x, y)| desktop.place(x, y)) {
            self.cloud.mark(place, action == "click");
        }
        tokio::time::sleep(cfg.pace.pause()).await;
        if self.runs.was_touched() {
            return Err(BUSY.into());
        }
        // Nobody can be asked here, so what would run a command is not typed at all.
        if matches!(action.as_str(), "type_text" | "press_keys") && desktop.keyboard(words("app")).await != Keyboard::Window {
            return Err("The keyboard is in a terminal or outside the windows. Nothing is typed there through MCP.".into());
        }
        match action.as_str() {
            "click" => {
                let button = a["button"].as_str().unwrap_or("left");
                desktop.click(number("x"), number("y"), button, a["double"].as_bool().unwrap_or(false)).await.map(|_| "Clicked.".into())
            }
            "move_mouse" => desktop.move_mouse(number("x"), number("y")).await.map(|_| "Moved.".into()),
            "type_text" => desktop.type_text(words("text"), words("app"), false).await.map(|_| "Typed.".into()),
            "press_keys" => {
                let keys: Vec<String> = a["keys"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
                desktop.press_keys(&keys).await.map(|_| "Pressed.".into())
            }
            "drag" => desktop.drag(number("x1"), number("y1"), number("x2"), number("y2")).await.map(|_| "Dragged.".into()),
            "scroll" => {
                let clicks = |name: &str| a[name].as_i64().unwrap_or(0).clamp(-30, 30) as i32;
                desktop.scroll(number("x"), number("y"), clicks("dx"), clicks("dy")).await.map(|_| "Scrolled.".into())
            }
            "window" if words("work") == "front" => desktop.bring(words("title")).await.map(|title| format!("In front: {title}")),
            "window" => {
                const WORKS: [&str; 6] = ["close", "minimize", "maximize", "halfLeft", "halfRight", "showDesktop"];
                match WORKS.into_iter().find(|w| *w == words("work")) {
                    Some(work) => desktop.window_work(work).await.map(|_| "Done.".into()),
                    None => Err(format!("work: front, {}", WORKS.join(", "))),
                }
            }
            "open_app" => desktop.open_app(words("name")),
            "open_url" => desktop.open_url(words("url")),
            other => Err(format!("Unsupported action: {other}")),
        }
    }
}

/// What the cloud says.
fn summary(action: &str, a: &Value) -> String {
    match (action, a["work"].as_str()) {
        ("window", Some("front")) => format!("Bringing to the front: {}", a["title"].as_str().unwrap_or("")),
        ("window", _) => "Arranging the window".into(),
        _ => call_summary(&ToolCall { id: String::new(), name: action.to_owned(), arguments: a.clone() }),
    }
}

pub fn handle_jsonrpc_line(line: &str, host: &Host, rt: &tokio::runtime::Runtime) -> Option<Value> {
    let desktop = &host.desktop;
    let req: Value = serde_json::from_str(line).ok()?;
    let method = req["method"].as_str()?;
    let id = req.get("id").cloned();

    // Notifications have no id and expect no reply.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "skydive-linux",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "tools/list" => Ok(json!({
            "tools": [
                {
                    "name": "observe_screen",
                    "description": "Capture current desktop screenshot (JPEG base64) and active AT-SPI UI tree.",
                    "inputSchema": {"type": "object", "properties": {}}
                },
                {
                    "name": "desktop_act",
                    "description": "Perform a desktop action. Places are 0..1000 of the last observed screen. click {x, y, button?, double?}; move_mouse {x, y}; drag {x1, y1, x2, y2}; scroll {x, y, dx?, dy?} in wheel clicks; type_text {text}; press_keys {keys: [\"ctrl\", \"a\"]}; window {work: front, title} brings the window with these words in its title to the front, other work: close, minimize, maximize, halfLeft, halfRight, showDesktop; open_app {name}; open_url {url}. The person sees each step on the screen and may stop it.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "action": {"type": "string"},
                            "args": {"type": "object"}
                        },
                        "required": ["action"]
                    }
                },
                {
                    "name": "task_status",
                    "description": "Return Skydive Linux runtime status and active model configuration.",
                    "inputSchema": {"type": "object", "properties": {}}
                },
                {
                    "name": "stop_task",
                    "description": "Stop any active desktop automation session.",
                    "inputSchema": {"type": "object", "properties": {}}
                }
            ]
        })),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let args = req["params"].get("arguments").cloned().unwrap_or_else(|| json!({}));
            match name {
                "task_status" => {
                    let cfg = Config::load();
                    Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": json!({
                                "version": env!("CARGO_PKG_VERSION"),
                                "way": desktop.name(),
                                "wayland": desktop.is_wayland(),
                                "portal_connected": desktop.is_connected(),
                                "model": cfg.model,
                                "provider": cfg.provider,
                                "mode": cfg.mode
                            }).to_string()
                        }]
                    }))
                }
                "stop_task" => {
                    rt.block_on(async { host.cloud.leave() });
                    Ok(json!({
                        "content": [{"type": "text", "text": "Stopped."}]
                    }))
                }
                "observe_screen" => match rt.block_on(host.work(host.look())) {
                    Ok((frame, ui, _)) => {
                        Ok(json!({
                            "content": [
                                {"type": "text", "text": format!("{}x{}\n{}", frame.orig_w, frame.orig_h, ui)},
                                {"type": "image", "data": frame.jpeg_b64, "mimeType": "image/jpeg"}
                            ]
                        }))
                    }
                    Err(e) => Err((-32000, e)),
                },
                "desktop_act" => {
                    let action = args["action"].as_str().unwrap_or("").to_owned();
                    let a = args.get("args").cloned().unwrap_or_else(|| json!({}));
                    match rt.block_on(host.work(host.act(action, a))) {
                        Ok(txt) => Ok(json!({"content": [{"type": "text", "text": txt}]})),
                        Err(e) => Err((-32000, e)),
                    }
                }
                other => Err((-32601, format!("Unknown tool: {other}"))),
            }
        }
        other => Err((-32601, format!("Unknown method: {other}"))),
    };

    match result {
        Ok(res) => Some(json!({"jsonrpc": "2.0", "id": id, "result": res})),
        Err((code, msg)) => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": msg}
        })),
    }
}

pub fn run_stdio() -> Result<(), String> {
    let cfg = Config::load();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .map_err(|e| e.to_string())?;
    let on_tok = Arc::new(|tok: String| {
        let mut c = Config::load();
        c.portal_restore_token = Some(tok);
        let _ = c.save();
    });
    let desktop = DesktopController::new(cfg.portal_restore_token, on_tok);
    let host = Host::new(desktop);
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle_jsonrpc_line(&line, &host, &rt) {
            writeln!(stdout, "{reply}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_and_tools_list() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let host = Host::new(DesktopController::none());

        let init = handle_jsonrpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            &host,
            &rt,
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "skydive-linux");

        let tools = handle_jsonrpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            &host,
            &rt,
        )
        .unwrap();
        let list = tools["result"]["tools"].as_array().unwrap();
        assert!(list.len() >= 4);

        let notif = handle_jsonrpc_line(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &host,
            &rt,
        );
        assert!(notif.is_none());
    }
}
