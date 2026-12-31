//! The plans that may only be used through the program of who sells them: Claude Code, Copilot, Kimi and others. The
//! program is run as it is, signed in by the person, and it thinks; what it sees and does goes through here (`agent.rs`),
//! with the same questions and the same stop. No password and no token of it is ever read.
//!
//! Claude Code has its own lines (https://code.claude.com/docs/en/headless); the others speak the Agent Client Protocol
//! (https://agentclientprotocol.com). Both take the tools from an MCP server, which is this program again (`bridge`).
use crate::{
    config::{Config, Provider},
    llm::ToolDef,
    redact,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ffi::OsString,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixStream,
    },
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    process::{Child, ChildStdin, Command},
    sync::{mpsc, oneshot},
};

/// How the tools are called in the program.
const SERVER: &str = "skydive";
const TO_START: Duration = Duration::from_secs(60);
/// Kept that long for the next request: it takes hundreds of megabytes.
pub const KEPT: Duration = Duration::from_secs(300);

/// How a program is run and, when it has a word for it, how the person signs in.
pub struct Program {
    pub run: Vec<String>,
    pub sign_in: &'static str,
}

/// None for the providers that are asked directly.
pub fn program(cfg: &Config) -> Option<Program> {
    let (run, sign_in) = match cfg.provider {
        Provider::ClaudeCode => ("claude", "claude auth login"),
        Provider::Copilot => ("copilot --acp --stdio --deny-tool=shell,write", "copilot login"),
        Provider::Kimi => ("kimi acp", "kimi login"),
        Provider::Grok => ("grok --no-auto-update agent stdio", "grok login"),
        Provider::Qwen => ("qwen --acp", "qwen"),
        Provider::Mistral => ("vibe-acp", "vibe"),
        Provider::OpenCode => ("opencode acp", "opencode auth login"),
        Provider::OtherAgent => (cfg.agent_command.as_str(), ""),
        _ => return None,
    };
    Some(Program { run: run.split_whitespace().map(str::to_owned).collect(), sign_in })
}

/// Where programs are, also when the session was started without the PATH of the terminal.
fn path() -> OsString {
    let home = glib::home_dir();
    let usual = [".local/bin", ".npm-global/bin", ".kimi-code/bin", ".grok/bin", ".opencode/bin", ".bun/bin", ".cargo/bin", "bin"].map(|d| home.join(d));
    let known = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::env::split_paths(&known).chain(usual)).unwrap_or(known)
}

fn find(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_program = |f: &PathBuf| f.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    std::env::split_paths(&path()).map(|d| d.join(name)).find(is_program)
}

pub fn is_installed(cfg: &Config) -> bool {
    program(cfg).and_then(|p| find(p.run.first()?)).is_some()
}

static MODELS: RwLock<Option<HashMap<&'static str, Vec<(String, String)>>>> = RwLock::new(None);

/// Name and label of the models a program said it has.
pub fn models(provider: Provider) -> Vec<(String, String)> {
    MODELS.read().ok().and_then(|m| m.as_ref()?.get(provider.id()).cloned()).unwrap_or_default()
}

/// What a tool gave back: words and a picture.
pub type Given = (String, Option<String>);

/// A tool the program wants used, and where the answer goes.
pub struct Wish {
    pub name: String,
    pub arguments: Value,
    pub answer: oneshot::Sender<Given>,
}

pub enum Event {
    Wish(Wish),
    /// All it had to say.
    End(String),
}

/// A program that runs, with what was said in it so far. Dropped, it is stopped.
pub struct Outside {
    /// What it was started with: anything else needs another.
    key: String,
    program: Program,
    is_claude: bool,
    child: Child,
    input: ChildStdin,
    lines: mpsc::UnboundedReceiver<Value>,
    wishes: mpsc::UnboundedReceiver<Wish>,
    server: tokio::task::JoinHandle<()>,
    socket: PathBuf,
    errors: Arc<Mutex<String>>,
    session: String,
    sees: bool,
    asked: u64,
    said: String,
}

impl Drop for Outside {
    fn drop(&mut self) {
        self.server.abort();
        if let Some(pid) = self.child.id() {
            // It is the first of its group: what it started goes with it.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// What would make Claude Code send the requests, and the pictures of the screen, somewhere else than to the plan.
const NOT_THE_PLAN: [&str; 7] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY", "CLAUDECODE"];

fn key(cfg: &Config, rules: &str) -> String {
    format!("{:?} {} {} {rules}", cfg.provider, cfg.model, cfg.agent_command)
}

fn private_dir(dir: PathBuf) -> Result<PathBuf, String> {
    let made = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    // One that was already there keeps its own mode.
    made.and_then(|_| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

impl Outside {
    /// Whether it still runs and is the one to ask.
    pub fn fits(&mut self, cfg: &Config, rules: &str) -> bool {
        self.key == key(cfg, rules) && matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn start(cfg: &Config, rules: &str, tools: Vec<ToolDef>) -> Result<Self, String> {
        let program = program(cfg).ok_or("This provider has no program.")?;
        let name = program.run.first().ok_or("Enter the command of the program in Settings.")?;
        let file = find(name).ok_or_else(|| format!("“{name}” is not installed. Install it, sign in, and try again."))?;
        let is_claude = cfg.provider == Provider::ClaudeCode;

        // An empty folder of its own: there is nothing in it to read, and no project whose settings would count.
        let place = private_dir(glib::user_cache_dir().join("skydive-linux/agent"))?;
        // OpenCode does what it wants with files and the terminal unless it is told not to.
        let limits = json!({"permissions": [
            {"action": "*", "resource": "*", "effect": "deny"},
            {"action": format!("{SERVER}_*"), "resource": "*", "effect": "allow"},
        ]});
        std::fs::write(place.join("opencode.json"), limits.to_string()).map_err(|e| e.to_string())?;
        let socket = private_dir(glib::user_runtime_dir().join("skydive-linux"))?.join(uuid::Uuid::new_v4().to_string());
        let listener = UnixListener::bind(&socket).map_err(|e| format!("Could not open the tools: {e}"))?;
        let (wish, wishes) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve(listener, Arc::new(tools), wish));

        let bridge = (this_program()?, vec!["--mcp-bridge".to_owned(), socket.display().to_string()]);
        let mut command = Command::new(file);
        command.args(&program.run[1..]);
        if is_claude {
            let servers = json!({"mcpServers": {SERVER: {"command": bridge.0, "args": bridge.1}}});
            command
                .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
                // Nothing of its own: no terminal, no files, no settings of a project.
                .args(["--tools", "", "--strict-mcp-config", "--setting-sources", "", "--disable-slash-commands", "--no-session-persistence"])
                .args(["--permission-mode", "dontAsk", "--allowedTools", &format!("mcp__{SERVER}__*"), "--mcp-config", &servers.to_string()])
                .args(["--effort", "low", "--system-prompt", rules]);
            if !cfg.model.is_empty() {
                command.args(["--model", &cfg.model]);
            }
            // The plan is what was chosen: with a key it would be billed to the key.
            for name in NOT_THE_PLAN {
                command.env_remove(name);
            }
        }
        command.env("PATH", path()).current_dir(&place).process_group(0).kill_on_drop(true);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start “{name}”: {e}"))?;
        let (input, output, problems) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());

        let (line, lines) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut output = BufReader::new(output).lines();
            while let Ok(Some(text)) = output.next_line().await {
                if let Ok(value) = serde_json::from_str(&text) {
                    if line.send(value).is_err() {
                        return;
                    }
                }
            }
        });
        let errors = Arc::new(Mutex::new(String::new()));
        let last = errors.clone();
        tokio::spawn(async move {
            let mut problems = BufReader::new(problems).lines();
            while let Ok(Some(text)) = problems.next_line().await {
                if let Ok(mut last) = last.lock().map_err(drop) {
                    if !text.trim().is_empty() {
                        *last = text.chars().take(300).collect();
                    }
                }
            }
        });

        let mut it = Self {
            key: key(cfg, rules),
            program,
            is_claude,
            child,
            input,
            lines,
            wishes,
            server,
            socket,
            errors,
            session: String::new(),
            sees: true,
            asked: 0,
            said: String::new(),
        };
        if !is_claude {
            tokio::time::timeout(TO_START, it.open_session(cfg, &place, bridge)).await.map_err(|_| it.broken("did not answer"))??;
        }
        Ok(it)
    }

    async fn open_session(&mut self, cfg: &Config, place: &std::path::Path, bridge: (String, Vec<String>)) -> Result<(), String> {
        let hello = self
            .request("initialize", json!({"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "skydive-linux", "version": env!("CARGO_PKG_VERSION")}}))
            .await?;
        self.sees = hello["agentCapabilities"]["promptCapabilities"]["image"] == true;
        let servers = json!([{"name": SERVER, "command": bridge.0, "args": bridge.1, "env": []}]);
        let new = self.request("session/new", json!({"cwd": place, "mcpServers": servers})).await?;
        self.session = new["sessionId"].as_str().unwrap_or("").to_owned();

        // The models are an option of the session; before there were options, a list by itself.
        let option = new["configOptions"].as_array().into_iter().flatten().find(|o| o["category"] == "model" || o["id"] == "model");
        let pairs = |list: &Value, id: &str| -> Vec<(String, String)> {
            // Options may be in groups.
            let flat = list.as_array().into_iter().flatten().flat_map(|o| o["options"].as_array().cloned().unwrap_or_else(|| vec![o.clone()]));
            flat.filter_map(|m| Some((m[id].as_str()?.to_owned(), m["name"].as_str().or(m[id].as_str())?.to_owned()))).collect()
        };
        let found = option.map_or_else(|| pairs(&new["models"]["availableModels"], "modelId"), |o| pairs(&o["options"], "value"));
        if let Ok(mut models) = MODELS.write() {
            models.get_or_insert_with(HashMap::new).insert(cfg.provider.id(), found);
        }
        if !cfg.model.is_empty() {
            let session = self.session.clone();
            match option {
                Some(option) => self.request("session/set_config_option", json!({"sessionId": session, "configId": option["id"], "value": cfg.model})).await?,
                None => self.request("session/set_model", json!({"sessionId": session, "modelId": cfg.model})).await?,
            };
        }
        Ok(())
    }

    /// Why it does not go on, with its own last words.
    fn broken(&self, what: &str) -> String {
        let last = self.errors.lock().map(|e| e.clone()).unwrap_or_default();
        self.explained(if last.is_empty() { what } else { &last })
    }

    fn explained(&self, why: &str) -> String {
        let name = self.program.run.first().map_or("", String::as_str);
        let low = why.to_lowercase();
        let is_out = ["log in", "login", "logged in", "sign in", "authenticat", "auth_required", "unauthorized"].iter().any(|w| low.contains(w));
        if is_out && !self.program.sign_in.is_empty() {
            return format!("Not signed in to “{name}”. Run this in a terminal: {}", self.program.sign_in);
        }
        redact::scrub(&format!("{name}: {why}"))
    }

    async fn send(&mut self, line: Value) -> Result<(), String> {
        let sent = async {
            self.input.write_all(format!("{line}\n").as_bytes()).await?;
            self.input.flush().await
        };
        let sent: std::io::Result<()> = sent.await;
        if sent.is_err() {
            return Err(self.ended().await);
        }
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.asked += 1;
        let id = self.asked;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        loop {
            let Some(line) = self.lines.recv().await else { return Err(self.ended().await) };
            if line["id"] == id && line["method"].is_null() {
                return self.result(line);
            }
            self.other(&line).await?;
        }
    }

    fn result(&self, mut line: Value) -> Result<Value, String> {
        let error = &line["error"];
        if error.is_null() {
            return Ok(line["result"].take());
        }
        if error["code"] == -32000 {
            return Err(self.explained("auth_required"));
        }
        let detail = error["data"]["message"].as_str().or(error["data"].as_str()).or(error["message"].as_str());
        Err(self.explained(detail.unwrap_or("error")))
    }

    async fn ended(&mut self) -> String {
        // What it wrote last may still be on its way.
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.broken("closed unexpectedly")
    }

    /// What it asks for or tells by the way.
    async fn other(&mut self, line: &Value) -> Result<(), String> {
        let update = &line["params"]["update"];
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => self.said += update["content"]["text"].as_str().unwrap_or(""),
            // What came before a deed was not the answer.
            Some("tool_call") => self.said.clear(),
            _ => {}
        }
        if line["method"].is_null() || line["id"].is_null() {
            return Ok(());
        }
        let answer = if line["method"] == "session/request_permission" {
            let wanted = if is_ours(&line["params"]["toolCall"]) { ["allow_once", "allow_always"] } else { ["reject_once", "reject_always"] };
            let options = line["params"]["options"].as_array();
            let option = wanted.iter().find_map(|kind| options?.iter().find(|o| o["kind"] == *kind));
            let outcome = option.map_or_else(|| json!({"outcome": "cancelled"}), |o| json!({"outcome": "selected", "optionId": o["optionId"]}));
            json!({"jsonrpc": "2.0", "id": line["id"], "result": {"outcome": outcome}})
        } else {
            json!({"jsonrpc": "2.0", "id": line["id"], "error": {"code": -32601, "message": "Method not found"}})
        };
        self.send(answer).await
    }

    /// Asks it; `next` tells what comes of it.
    pub async fn ask(&mut self, rules: Option<&str>, words: &str, picture: Option<&str>) -> Result<(), String> {
        self.said.clear();
        while self.wishes.try_recv().is_ok() {}
        let mut parts = Vec::new();
        if let Some(rules) = rules.filter(|_| !self.is_claude) {
            parts.push(json!({"type": "text", "text": rules}));
        }
        parts.push(json!({"type": "text", "text": redact::scrub(words)}));
        if let Some(data) = picture.filter(|_| self.sees) {
            parts.push(if self.is_claude {
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": data}})
            } else {
                json!({"type": "image", "mimeType": "image/jpeg", "data": data})
            });
        }
        if self.is_claude {
            return self.send(json!({"type": "user", "message": {"role": "user", "content": parts}})).await;
        }
        self.asked += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.asked, "method": "session/prompt", "params": {"sessionId": self.session, "prompt": parts}})).await
    }

    pub async fn next(&mut self) -> Result<Event, String> {
        loop {
            let line = tokio::select! {
                Some(wish) = self.wishes.recv() => return Ok(Event::Wish(wish)),
                line = self.lines.recv() => line,
            };
            let Some(line) = line else { return Err(self.ended().await) };
            if self.is_claude {
                if line["type"] == "result" {
                    let said = line["result"].as_str().unwrap_or("");
                    let why = line["errors"][0].as_str().or(line["subtype"].as_str()).unwrap_or("error");
                    return if line["is_error"] == true || !line["result"].is_string() { Err(self.explained(if said.is_empty() { why } else { said })) } else { Ok(Event::End(said.to_owned())) };
                }
            } else if line["id"] == self.asked && line["method"].is_null() {
                let done = self.result(line)?;
                if done["stopReason"] == "refusal" {
                    return Err("The model refused to answer this request.".into());
                }
                return Ok(Event::End(std::mem::take(&mut self.said)));
            } else {
                self.other(&line).await?;
            }
        }
    }
}

/// Whether a permission is for one of the tools given here, which ask the person themselves; any other is refused.
fn is_ours(call: &Value) -> bool {
    if ["execute", "edit", "delete", "move", "read", "search", "fetch"].iter().any(|k| call["kind"] == *k) {
        return false;
    }
    let is_tool = |name: &str| crate::agent::skydive_tools().iter().any(|t| t.name == name);
    ["title", "name"].iter().filter_map(|k| call[*k].as_str()).any(|text| {
        // "mcp__skydive__click", "skydive_click: …", "click (skydive MCP Server)"
        let text = text.trim_start_matches("mcp__");
        let word = |t: &str| t.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or("").to_owned();
        match text.strip_prefix(SERVER) {
            Some(rest) => is_tool(&word(rest.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()))),
            None => is_tool(&word(text)) && text[word(text).len()..].trim_start().starts_with(&format!("({SERVER}")),
        }
    })
}

fn this_program() -> Result<String, String> {
    if cfg!(test) {
        // Check ancestor directories so both `deps/` and `build/<pkg>/<hash>/out/` layouts find the built binary.
        let tests = std::env::current_exe().map_err(|e| e.to_string())?;
        if let Some(bin) = tests.ancestors().skip(1).map(|d| d.join("skydive-linux")).find(|p| p.is_file()) {
            return Ok(bin.display().to_string());
        }
        return Ok(tests.with_file_name("../skydive-linux").display().to_string());
    }
    std::env::current_exe().map(|p| p.display().to_string()).map_err(|e| e.to_string())
}

/// `--mcp-bridge`: what the program starts. It only carries the lines to the Skydive that runs, and back.
pub fn bridge(socket: &str) -> Result<(), String> {
    let there = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    let mut back = there.try_clone().map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut &there);
        // The program is gone.
        std::process::exit(0);
    });
    let mut out = std::io::stdout().lock();
    let mut buffer = [0; 65536];
    loop {
        use std::io::{Read, Write};
        match back.read(&mut buffer) {
            Ok(0) | Err(_) => return Ok(()),
            Ok(n) => out.write_all(&buffer[..n]).and_then(|_| out.flush()).map_err(|e| e.to_string())?,
        }
    }
}

/// The MCP server behind the bridge.
async fn serve(listener: UnixListener, tools: Arc<Vec<ToolDef>>, wishes: mpsc::UnboundedSender<Wish>) {
    // Dropped with this, so nothing answers once the program is stopped.
    let mut visits = tokio::task::JoinSet::new();
    while let Ok((stream, _)) = listener.accept().await {
        let (tools, wishes) = (tools.clone(), wishes.clone());
        visits.spawn(async move {
            let (input, mut output) = stream.into_split();
            let mut lines = BufReader::new(input).lines();
            let (reply, mut replies) = mpsc::unbounded_channel::<Value>();
            let writing = async move {
                while let Some(value) = replies.recv().await {
                    if output.write_all(format!("{value}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
            };
            let reading = async move {
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                    if message["id"].is_null() {
                        continue;
                    }
                    if message["method"] == "tools/call" {
                        let (answer, given) = oneshot::channel();
                        let name = message["params"]["name"].as_str().unwrap_or("").to_owned();
                        let arguments = message["params"].get("arguments").cloned().unwrap_or_else(|| json!({}));
                        let _ = wishes.send(Wish { name, arguments, answer });
                        // Meanwhile it may say more.
                        let reply = reply.clone();
                        tokio::spawn(async move {
                            let (words, picture) = given.await.unwrap_or_else(|_| ("Not done.".into(), None));
                            let mut content = vec![json!({"type": "text", "text": words})];
                            content.extend(picture.map(|data| json!({"type": "image", "data": data, "mimeType": "image/jpeg"})));
                            let _ = reply.send(json!({"jsonrpc": "2.0", "id": message["id"], "result": {"content": content}}));
                        });
                    } else {
                        let _ = reply.send(plain(&message, &tools));
                    }
                }
            };
            tokio::join!(reading, writing);
        });
    }
}

fn plain(message: &Value, tools: &[ToolDef]) -> Value {
    let result = match message["method"].as_str() {
        Some("initialize") => json!({
            "protocolVersion": message["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
        }),
        Some("tools/list") => {
            let tools: Vec<_> = tools.iter().map(|t| json!({"name": t.name, "description": t.description, "inputSchema": t.parameters})).collect();
            json!({"tools": tools})
        }
        Some("ping") => json!({}),
        _ => return json!({"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601, "message": "Method not found"}}),
    };
    json!({"jsonrpc": "2.0", "id": message["id"], "result": result})
}

/// Whether it answers; also asks which models it has.
pub async fn try_it(cfg: &Config) -> Result<(), String> {
    let mut it = Outside::start(cfg, "", Vec::new()).await?;
    it.ask(None, "Reply with the single word: ok", None).await?;
    let answer = async {
        loop {
            if let Event::End(_) = it.next().await? {
                return Ok(());
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(75), answer).await.map_err(|_| "No answer came. Try again.")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_tools_given_here_are_allowed() {
        for title in ["skydive_click", "mcp__skydive__type_text", "skydive.scroll", "click (skydive MCP Server)", "skydive: click"] {
            assert!(is_ours(&json!({"title": title})), "{title}");
        }
        for call in [
            json!({"title": "skydive_click", "kind": "execute"}),
            json!({"title": "bash"}),
            json!({"title": "echo skydive_click"}),
            json!({"title": "click"}),
            json!({"title": "skydive_other"}),
            json!({"title": "Write file", "rawInput": {"path": "skydive_click"}}),
        ] {
            assert!(!is_ours(&call), "{call}");
        }
    }
}
