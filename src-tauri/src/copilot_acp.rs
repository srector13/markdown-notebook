//! The Copilot CLI as an Agent Client Protocol server (`copilot --acp --stdio`).
//!
//! `copilot -p` prints its progress as terminal text in an undocumented
//! format, so the panel could only ever show the final answer. ACP is an open
//! protocol with a published schema (agentclientprotocol.com, protocol v1), and
//! over it the CLI streams exactly what the panel's cards are made of:
//!
//!   * `agent_thought_chunk`        → the reasoning card
//!   * `tool_call` / `tool_call_update` → one card per tool, with a `kind`
//!     (read, search, edit, execute…), a `status` and the files it touched
//!   * `agent_message_chunk`        → the answer, as it is written
//!   * `usage_update`               → context used, and cost when reported
//!
//! Framing is newline-delimited JSON-RPC 2.0 on stdio. The client advertises
//! no file-system or terminal capability, so the agent uses its own tools and
//! the client never has to implement `fs/*` or `terminal/*`.
//!
//! The one thing the agent asks of the client is permission
//! (`session/request_permission`). That is answered here by policy, never by a
//! dialog: deletes and web fetches are refused, edits only inside the notebook
//! and only while "Let Copilot change notes" is on, shell commands only when
//! they are not on the deny list, and reads only inside the notebook or the
//! attachments folder. Each decision is reported to the panel so a refused
//! step shows as refused rather than silently failing.
//!
//! ACP support in Copilot CLI is a public preview. When `--acp` fails to start,
//! the panel falls back to the older `copilot -p` path in `copilot.rs`.

use crate::copilot::{split_sources, resolve_citations, Citation, DENIED_COMMANDS};
use crate::copilot_files::PromptCaps;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const PROTOCOL_VERSION: u64 = 1;
const SETUP_TIMEOUT: Duration = Duration::from_secs(90);
/// A turn may read and edit many notes; this is a ceiling, not an estimate.
const TURN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Something to tell the panel. Boxed so tests can collect events without a
/// running app.
pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

// ===========================================================================
// Pure protocol logic
// ===========================================================================

/// One line from the agent.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    Response { id: u64, result: Result<Value, RpcError> },
    Notification { method: String, params: Value },
    Request { id: Value, method: String, params: Value },
    /// Not a JSON-RPC message. The spec forbids it on stdout; ignored.
    Junk,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

pub const AUTH_REQUIRED: i64 = -32000;
pub const METHOD_NOT_FOUND: i64 = -32601;

pub fn classify(line: &str) -> Incoming {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Incoming::Junk };
    let method = v.get("method").and_then(|m| m.as_str()).map(str::to_string);
    let id = v.get("id").cloned().filter(|i| !i.is_null());
    match (method, id) {
        (Some(method), Some(id)) => Incoming::Request { id, method, params: v.get("params").cloned().unwrap_or(Value::Null) },
        (Some(method), None) => Incoming::Notification { method, params: v.get("params").cloned().unwrap_or(Value::Null) },
        (None, Some(id)) => {
            let Some(id) = id.as_u64() else { return Incoming::Junk };
            let result = match v.get("error") {
                Some(e) => Err(RpcError {
                    code: e.get("code").and_then(|c| c.as_i64()).unwrap_or(0),
                    message: e.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string(),
                }),
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
            Incoming::Response { id, result }
        }
        (None, None) => Incoming::Junk,
    }
}

/// What is known about a tool call, merged across `tool_call`,
/// `tool_call_update` and the permission request's own copy.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    pub kind: Option<String>,
    pub title: Option<String>,
    pub paths: Vec<String>,
    pub raw_input: Option<Value>,
}

impl ToolInfo {
    /// Fields present on an update replace the old ones, as the spec says.
    pub fn merge(&mut self, v: &Value) {
        if let Some(k) = v.get("kind").and_then(|k| k.as_str()) {
            self.kind = Some(k.to_string());
        }
        if let Some(t) = v.get("title").and_then(|t| t.as_str()) {
            self.title = Some(t.to_string());
        }
        if let Some(locs) = v.get("locations").and_then(|l| l.as_array()) {
            self.paths = locs.iter().filter_map(|l| l.get("path").and_then(|p| p.as_str()).map(str::to_string)).collect();
        }
        // Diff content names the file being written even when no location does.
        if let Some(content) = v.get("content").and_then(|c| c.as_array()) {
            for item in content {
                if item.get("type").and_then(|t| t.as_str()) == Some("diff") {
                    if let Some(p) = item.get("path").and_then(|p| p.as_str()) {
                        if !self.paths.iter().any(|x| x == p) {
                            self.paths.push(p.to_string());
                        }
                    }
                }
            }
        }
        if let Some(raw) = v.get("rawInput").filter(|r| !r.is_null()) {
            self.raw_input = Some(raw.clone());
            // Tools often carry their target in rawInput rather than locations.
            for key in ["path", "file_path", "filePath", "file"] {
                if let Some(p) = raw.get(key).and_then(|p| p.as_str()) {
                    if !self.paths.iter().any(|x| x == p) {
                        self.paths.push(p.to_string());
                    }
                }
            }
        }
    }

    /// The command line of a shell tool call, however it was spelled.
    pub fn command(&self) -> Option<String> {
        if let Some(raw) = &self.raw_input {
            match raw.get("command") {
                Some(Value::String(s)) => return Some(s.clone()),
                Some(Value::Array(parts)) => {
                    return Some(parts.iter().filter_map(|p| p.as_str()).collect::<Vec<_>>().join(" "))
                }
                _ => {}
            }
        }
        self.title.clone()
    }
}

pub struct Policy {
    pub allow_writes: bool,
    /// The notebook, then the attachments folder.
    pub readable: Vec<PathBuf>,
    pub writable: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Decision {
    pub allow: bool,
    pub reason: String,
}

fn allow() -> Decision {
    Decision { allow: true, reason: String::new() }
}
fn deny(reason: impl Into<String>) -> Decision {
    Decision { allow: false, reason: reason.into() }
}

/// Lexically normalise a path: resolve `.` and `..` without touching the disk,
/// because the file an edit will create does not exist yet.
pub fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => { out.pop(); }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn inside(path: &str, base: &Path, cwd: &Path) -> bool {
    let p = Path::new(path);
    let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    let abs = normalise(&abs);
    let base = normalise(base);
    // Windows paths compare case-insensitively.
    let (a, b) = (abs.to_string_lossy().to_lowercase().replace('\\', "/"), base.to_string_lossy().to_lowercase().replace('\\', "/"));
    let b = b.trim_end_matches('/');
    a == b || a.starts_with(&format!("{b}/"))
}

/// Does this command line invoke a denied command as a command, not as text?
pub fn denied_command(command: &str) -> Option<&'static str> {
    let lower = command.to_lowercase();
    for &cmd in DENIED_COMMANDS {
        let c = cmd.to_lowercase();
        let mut start = 0;
        while let Some(pos) = lower[start..].find(&c) {
            let at = start + pos;
            let before_ok = at == 0 || lower[..at].ends_with(|ch: char| ch.is_whitespace() || ";&|(`$".contains(ch));
            let end = at + c.len();
            let after_ok = end == lower.len() || lower[end..].starts_with(|ch: char| ch.is_whitespace() || ";&|)".contains(ch));
            if before_ok && after_ok {
                return Some(cmd);
            }
            start = at + 1;
        }
    }
    None
}

pub fn decide(policy: &Policy, tool: &ToolInfo) -> Decision {
    let cwd = &policy.writable;
    let kind = tool.kind.as_deref().unwrap_or("other");
    match kind {
        "delete" => deny("Deleting files isn't allowed from the chat."),
        "fetch" => deny("Copilot can't fetch web pages from the notebook."),
        "edit" | "move" => {
            if !policy.allow_writes {
                return deny("Changing notes is turned off in Settings.");
            }
            if let Some(out) = tool.paths.iter().find(|p| !inside(p, &policy.writable, cwd)) {
                return deny(format!("{out} is outside your notebook."));
            }
            allow()
        }
        "execute" => {
            if !policy.allow_writes {
                return deny("Running commands is off while Copilot is read-only.");
            }
            match tool.command().as_deref().and_then(denied_command) {
                Some(cmd) => deny(format!("`{cmd}` isn't allowed from the chat.")),
                None => allow(),
            }
        }
        _ => {
            // read, search, think, other: fine, but only inside the notebook
            // and the attachments folder. This is what keeps the rest of the
            // machine out of what gets sent to GitHub.
            if let Some(out) = tool.paths.iter().find(|p| !policy.readable.iter().any(|base| inside(p, base, cwd))) {
                return deny(format!("{out} is outside your notebook."));
            }
            allow()
        }
    }
}

/// The option to send back for a decision. `*_once` is preferred so every
/// call is judged on its own; `*_always` only if nothing else is offered.
pub fn pick_option(options: &[Value], allow: bool) -> Option<String> {
    let prefs: [&str; 2] = if allow { ["allow_once", "allow_always"] } else { ["reject_once", "reject_always"] };
    for want in prefs {
        if let Some(o) = options.iter().find(|o| o.get("kind").and_then(|k| k.as_str()) == Some(want)) {
            return o.get("optionId").and_then(|i| i.as_str()).map(str::to_string);
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    pub value: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    /// The config option's id, for `session/set_config_option`.
    pub config_id: String,
    pub current: String,
    pub choices: Vec<ModelChoice>,
}

/// The model list, if the agent advertises one as a config option. ACP has no
/// model-list method; a `select` option with category `model` is the list.
pub fn model_option(config_options: &[Value]) -> Option<ModelOption> {
    let opt = config_options.iter().find(|o| o.get("category").and_then(|c| c.as_str()) == Some("model"))
        .or_else(|| config_options.iter().find(|o| o.get("id").and_then(|i| i.as_str()).map(|i| i.eq_ignore_ascii_case("model")).unwrap_or(false)))?;
    if opt.get("type").and_then(|t| t.as_str()) != Some("select") {
        return None;
    }
    let mut choices = Vec::new();
    for item in opt.get("options").and_then(|o| o.as_array()).into_iter().flatten() {
        // Options may be grouped: {group, name, options: [...]}.
        if let Some(inner) = item.get("options").and_then(|o| o.as_array()) {
            for i in inner {
                if let Some(c) = choice(i) { choices.push(c); }
            }
        } else if let Some(c) = choice(item) {
            choices.push(c);
        }
    }
    Some(ModelOption {
        config_id: opt.get("id").and_then(|i| i.as_str()).unwrap_or("model").to_string(),
        current: opt.get("currentValue").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        choices,
    })
}

fn choice(v: &Value) -> Option<ModelChoice> {
    let value = v.get("value").and_then(|x| x.as_str())?.to_string();
    let name = v.get("name").and_then(|x| x.as_str()).unwrap_or(&value).to_string();
    Some(ModelChoice { value, name })
}

/// What the CLI's own docs list for `--model`, for agents that advertise no
/// model option. From GitHub's CLI command reference as of December 2026.
pub const DOCUMENTED_MODELS: &[&str] = &[
    "auto", "claude-sonnet-5.5", "claude-opus-5.5", "claude-haiku-5.5",
    "gpt-5.4", "gpt-6.2-sol", "gpt-6-luna", "gemini-3.8-flash",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub questions: u32,
    /// Tokens of context in use, from the last `usage_update`.
    pub used: Option<u64>,
    pub size: Option<u64>,
    pub cost: Option<Value>,
}

/// One turn's accumulated state, built from `session/update` notifications.
#[derive(Debug, Default)]
pub struct Turn {
    pub message: String,
    pub tools: HashMap<String, ToolInfo>,
    /// A tool ran since the last words of the answer, so the next words start
    /// a new paragraph rather than running on from "Let me check…".
    gap: bool,
}

impl Turn {
    pub fn apply(&mut self, update: &Value, usage: &mut Usage) {
        match update.get("sessionUpdate").and_then(|s| s.as_str()) {
            Some("agent_message_chunk") => {
                if let Some(t) = update.pointer("/content/text").and_then(|t| t.as_str()) {
                    if self.gap && !self.message.is_empty() {
                        self.message.push_str("\n\n");
                    }
                    self.gap = false;
                    self.message.push_str(t);
                }
            }
            Some("tool_call") | Some("tool_call_update") => {
                if update.get("sessionUpdate").and_then(|s| s.as_str()) == Some("tool_call") {
                    self.gap = true;
                }
                if let Some(id) = update.get("toolCallId").and_then(|i| i.as_str()) {
                    self.tools.entry(id.to_string()).or_default().merge(update);
                }
            }
            Some("usage_update") => {
                usage.used = update.get("used").and_then(|u| u.as_u64());
                usage.size = update.get("size").and_then(|u| u.as_u64());
                usage.cost = update.get("cost").cloned().filter(|c| !c.is_null());
            }
            _ => {}
        }
    }
}

pub fn friendly_error(e: &RpcError) -> String {
    match e.code {
        AUTH_REQUIRED => "Copilot needs you to sign in. Open a terminal, run `copilot`, and use /login — then try again.".into(),
        _ if e.message.is_empty() => format!("Copilot returned error {}.", e.code),
        _ => e.message.clone(),
    }
}

// ===========================================================================
// The running client
// ===========================================================================

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, RpcError>>>>>;
type Stdin = Arc<Mutex<ChildStdin>>;

pub struct Client {
    child: Mutex<Child>,
    stdin: Stdin,
    next_id: AtomicU64,
    pending: Pending,
    alive: Arc<AtomicBool>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    session_id: Mutex<String>,
    caps: Mutex<PromptCaps>,
    config_options: Mutex<Vec<Value>>,
    turn: Arc<Mutex<Turn>>,
    usage: Arc<Mutex<Usage>>,
    root: PathBuf,
    /// The agent's name and version from `initialize`, for the check.
    pub agent_info: Mutex<Option<Value>>,
}

pub struct StartOptions {
    pub binary: String,
    pub root: PathBuf,
    pub inbox: PathBuf,
    pub model: String,
    pub allow_writes: bool,
    pub app_version: String,
}

/// The arguments `--acp` runs with. Deny flags are passed too, as a second
/// line behind the permission policy: a deny beats any allow inside the CLI.
pub fn acp_args(opts: &StartOptions) -> Vec<String> {
    let mut args = vec!["--acp".to_string(), "--stdio".to_string()];
    if !opts.model.trim().is_empty() {
        args.push(format!("--model={}", opts.model.trim()));
    }
    for cmd in DENIED_COMMANDS {
        args.push(format!("--deny-tool=shell({cmd})"));
    }
    args
}

fn send_line(stdin: &Stdin, v: &Value) -> Result<(), String> {
    let mut w = stdin.lock().unwrap();
    // serde_json never emits a raw newline inside a value, so one value is one line.
    writeln!(w, "{v}").and_then(|_| w.flush()).map_err(|e| format!("Copilot stopped accepting input: {e}"))
}

/// Handle one line from the agent. Split out of the reader loop so tests can
/// drive it without a process.
fn handle_line(
    line: &str,
    pending: &Pending,
    turn: &Arc<Mutex<Turn>>,
    usage: &Arc<Mutex<Usage>>,
    policy: &Policy,
    stdin: &Stdin,
    emit: &Emit,
) {
    match classify(line) {
        Incoming::Response { id, result } => {
            if let Some(tx) = pending.lock().unwrap().remove(&id) {
                let _ = tx.send(result);
            }
        }
        Incoming::Notification { method, params } if method == "session/update" => {
            if let Some(update) = params.get("update") {
                turn.lock().unwrap().apply(update, &mut usage.lock().unwrap());
                emit(json!({ "type": "update", "update": update }));
            }
        }
        Incoming::Request { id, method, params } => {
            let reply = if method == "session/request_permission" {
                let call = params.get("toolCall").cloned().unwrap_or(Value::Null);
                let call_id = call.get("toolCallId").and_then(|i| i.as_str()).unwrap_or("").to_string();
                let mut info = turn.lock().unwrap().tools.get(&call_id).cloned().unwrap_or_default();
                info.merge(&call);
                let decision = decide(policy, &info);
                let options = params.get("options").and_then(|o| o.as_array()).cloned().unwrap_or_default();
                emit(json!({ "type": "permission", "toolCallId": call_id, "allow": decision.allow, "reason": decision.reason }));
                match pick_option(&options, decision.allow) {
                    Some(option_id) => json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "selected", "optionId": option_id } } }),
                    // Told to refuse but offered no way to: cancelling is the only safe answer.
                    None => json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "cancelled" } } }),
                }
            } else {
                // fs/* and terminal/* were never advertised.
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": METHOD_NOT_FOUND, "message": format!("{method} is not supported by this client") } })
            };
            let _ = send_line(stdin, &reply);
        }
        _ => {}
    }
}

impl Client {
    /// Spawn the agent, `initialize`, and open a session in the notebook.
    pub fn start(opts: StartOptions, emit: Emit) -> Result<Arc<Client>, String> {
        let mut command = Command::new(&opts.binary);
        command
            .args(acp_args(&opts))
            .current_dir(&opts.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("'{}' was not found. Install the GitHub Copilot CLI, or set its full path in Settings › Copilot.", opts.binary)
            } else {
                format!("Could not start {}: {e}", opts.binary)
            }
        })?;
        let stdin: Stdin = Arc::new(Mutex::new(child.stdin.take().ok_or("No stdin")?));
        let stdout = child.stdout.take().ok_or("No stdout")?;
        let stderr = child.stderr.take().ok_or("No stderr")?;

        let client = Arc::new(Client {
            child: Mutex::new(child),
            stdin: stdin.clone(),
            next_id: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
            alive: Arc::new(AtomicBool::new(true)),
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            session_id: Mutex::new(String::new()),
            caps: Mutex::new(PromptCaps::default()),
            config_options: Mutex::new(Vec::new()),
            turn: Arc::new(Mutex::new(Turn::default())),
            usage: Arc::new(Mutex::new(Usage::default())),
            root: opts.root.clone(),
            agent_info: Mutex::new(None),
        });

        {
            let tail = client.stderr_tail.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut t = tail.lock().unwrap();
                    t.push_back(line);
                    if t.len() > 40 {
                        t.pop_front();
                    }
                }
            });
        }
        {
            let (pending, alive, turn, usage) = (client.pending.clone(), client.alive.clone(), client.turn.clone(), client.usage.clone());
            let policy = Policy {
                allow_writes: opts.allow_writes,
                readable: vec![opts.root.clone(), opts.inbox.clone()],
                writable: opts.root.clone(),
            };
            let emit = emit.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    handle_line(&line, &pending, &turn, &usage, &policy, &stdin, &emit);
                }
                alive.store(false, Ordering::SeqCst);
                for (_, tx) in pending.lock().unwrap().drain() {
                    let _ = tx.send(Err(RpcError { code: -1, message: "Copilot stopped running.".into() }));
                }
                emit(json!({ "type": "stopped" }));
            });
        }

        client.handshake(&opts.app_version).map_err(|e| client.explain(e))?;
        client.new_session().map_err(|e| client.explain(e))?;
        Ok(client)
    }

    /// Add what the agent printed to stderr, which is usually the real reason.
    fn explain(&self, error: String) -> String {
        // Give a dying process a moment to finish writing.
        std::thread::sleep(Duration::from_millis(150));
        let tail: Vec<String> = self.stderr_tail.lock().unwrap().iter().cloned().collect();
        let tail = tail.join("\n");
        let tail = crate::copilot::clean_output(&tail);
        if tail.is_empty() { error } else { format!("{error}\n\n{tail}") }
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err("Copilot stopped running.".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        send_line(&self.stdin, &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        match rx.recv_timeout(timeout) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(friendly_error(&e)),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("Copilot did not answer {method} within {}s.", timeout.as_secs()))
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        send_line(&self.stdin, &json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    fn handshake(&self, version: &str) -> Result<(), String> {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "markdown-notebook", "title": "Markdown Notebook", "version": version },
            }),
            SETUP_TIMEOUT,
        )?;
        let agreed = result.get("protocolVersion").and_then(|v| v.as_u64()).unwrap_or(0);
        if agreed != PROTOCOL_VERSION {
            return Err(format!("This Copilot CLI speaks ACP version {agreed}; Markdown Notebook speaks version {PROTOCOL_VERSION}."));
        }
        let pc = result.pointer("/agentCapabilities/promptCapabilities");
        *self.caps.lock().unwrap() = PromptCaps {
            image: pc.and_then(|p| p.get("image")).and_then(|b| b.as_bool()).unwrap_or(false),
            embedded_context: pc.and_then(|p| p.get("embeddedContext")).and_then(|b| b.as_bool()).unwrap_or(false),
        };
        *self.agent_info.lock().unwrap() = result.get("agentInfo").cloned();
        Ok(())
    }

    /// Open a fresh session in the notebook. Also how "New conversation" works.
    pub fn new_session(&self) -> Result<(), String> {
        let cwd = self.root.canonicalize().unwrap_or_else(|_| self.root.clone());
        // canonicalize on Windows yields \\?\C:\..., which is not what an agent expects.
        let cwd = cwd.to_string_lossy().trim_start_matches(r"\\?\").to_string();
        let result = self.request("session/new", json!({ "cwd": cwd, "mcpServers": [] }), SETUP_TIMEOUT)?;
        let id = result.get("sessionId").and_then(|s| s.as_str()).ok_or("Copilot did not return a session.")?;
        *self.session_id.lock().unwrap() = id.to_string();
        *self.config_options.lock().unwrap() = result.get("configOptions").and_then(|c| c.as_array()).cloned().unwrap_or_default();
        *self.usage.lock().unwrap() = Usage::default();
        Ok(())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn caps(&self) -> PromptCaps {
        *self.caps.lock().unwrap()
    }

    pub fn models(&self) -> Option<ModelOption> {
        model_option(&self.config_options.lock().unwrap())
    }

    pub fn usage(&self) -> Usage {
        self.usage.lock().unwrap().clone()
    }

    pub fn set_model(&self, value: &str) -> Result<Option<ModelOption>, String> {
        let Some(opt) = self.models() else { return Err("This Copilot CLI doesn't offer a model choice over ACP.".into()) };
        let session = self.session_id.lock().unwrap().clone();
        let result = self.request(
            "session/set_config_option",
            json!({ "sessionId": session, "configId": opt.config_id, "value": value }),
            SETUP_TIMEOUT,
        )?;
        if let Some(list) = result.get("configOptions").and_then(|c| c.as_array()) {
            *self.config_options.lock().unwrap() = list.clone();
        }
        Ok(self.models())
    }

    /// Run one question to completion. Progress arrives as events meanwhile.
    pub fn prompt(&self, blocks: Vec<Value>) -> Result<TurnResult, String> {
        *self.turn.lock().unwrap() = Turn::default();
        self.usage.lock().unwrap().questions += 1;
        let session = self.session_id.lock().unwrap().clone();
        let result = self.request("session/prompt", json!({ "sessionId": session, "prompt": blocks }), TURN_TIMEOUT)?;
        let stop_reason = result.get("stopReason").and_then(|s| s.as_str()).unwrap_or("end_turn").to_string();
        let message = self.turn.lock().unwrap().message.clone();
        let (body, cited) = split_sources(&message);
        Ok(TurnResult {
            text: body,
            sources: resolve_citations(&self.root, cited),
            stop_reason,
            usage: self.usage(),
        })
    }

    /// Stop the current turn. The agent still answers the prompt request,
    /// with stopReason "cancelled".
    pub fn cancel(&self) -> Result<(), String> {
        let session = self.session_id.lock().unwrap().clone();
        self.notify("session/cancel", json!({ "sessionId": session }))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnResult {
    pub text: String,
    pub sources: Vec<Citation>,
    pub stop_reason: String,
    pub usage: Usage,
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(writes: bool) -> Policy {
        Policy {
            allow_writes: writes,
            readable: vec![PathBuf::from("/nb"), PathBuf::from("/data/copilot-inbox")],
            writable: PathBuf::from("/nb"),
        }
    }
    fn tool(kind: &str, paths: &[&str], raw: Option<Value>) -> ToolInfo {
        ToolInfo { kind: Some(kind.into()), title: None, paths: paths.iter().map(|s| s.to_string()).collect(), raw_input: raw }
    }

    // --- framing -----------------------------------------------------------

    #[test]
    fn responses_notifications_and_requests_are_told_apart() {
        assert_eq!(classify(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#),
            Incoming::Response { id: 3, result: Ok(json!({"ok": true})) });
        assert!(matches!(classify(r#"{"jsonrpc":"2.0","method":"session/update","params":{}}"#), Incoming::Notification { .. }));
        assert!(matches!(classify(r#"{"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{}}"#), Incoming::Request { .. }));
        assert_eq!(classify("not json"), Incoming::Junk);
        assert_eq!(classify(r#"{"jsonrpc":"2.0"}"#), Incoming::Junk);
    }

    #[test]
    fn an_error_response_carries_its_code() {
        match classify(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"auth"}}"#) {
            Incoming::Response { result: Err(e), .. } => assert_eq!(e.code, AUTH_REQUIRED),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sign_in_errors_say_how_to_sign_in() {
        assert!(friendly_error(&RpcError { code: AUTH_REQUIRED, message: String::new() }).contains("/login"));
    }

    // --- the permission policy ---------------------------------------------

    #[test]
    fn deleting_is_never_allowed() {
        assert!(!decide(&policy(true), &tool("delete", &["/nb/a.md"], None)).allow);
    }

    #[test]
    fn fetching_the_web_is_never_allowed() {
        assert!(!decide(&policy(true), &tool("fetch", &[], None)).allow);
    }

    #[test]
    fn edits_inside_the_notebook_follow_the_setting() {
        let t = tool("edit", &["/nb/Meetings/x.md"], None);
        assert!(decide(&policy(true), &t).allow);
        let off = decide(&policy(false), &t);
        assert!(!off.allow);
        assert!(off.reason.contains("turned off"));
    }

    #[test]
    fn an_edit_outside_the_notebook_is_refused_even_when_writes_are_on() {
        assert!(!decide(&policy(true), &tool("edit", &["/etc/hosts"], None)).allow);
        assert!(!decide(&policy(true), &tool("edit", &["/nb/../outside.md"], None)).allow, "`..` must not climb out");
        assert!(!decide(&policy(true), &tool("move", &["/nb-other/x.md"], None)).allow, "a sibling with a shared prefix is not inside");
    }

    #[test]
    fn a_relative_path_is_judged_from_the_notebook() {
        assert!(decide(&policy(true), &tool("edit", &["Meetings/x.md"], None)).allow);
        assert!(!decide(&policy(true), &tool("edit", &["../x.md"], None)).allow);
    }

    #[test]
    fn reads_are_limited_to_the_notebook_and_the_attachments() {
        // This is what keeps the rest of the machine out of what is sent to GitHub.
        assert!(decide(&policy(false), &tool("read", &["/nb/a.md"], None)).allow);
        assert!(decide(&policy(false), &tool("read", &["/data/copilot-inbox/call.docx.md"], None)).allow);
        assert!(!decide(&policy(false), &tool("read", &["/home/me/.ssh/id_rsa"], None)).allow);
        assert!(decide(&policy(false), &tool("search", &[], None)).allow, "a search with no paths is fine");
    }

    #[test]
    fn windows_paths_compare_without_case() {
        let p = Policy { allow_writes: true, readable: vec![PathBuf::from(r"C:\Notes")], writable: PathBuf::from(r"C:\Notes") };
        let t = ToolInfo { kind: Some("read".into()), paths: vec![r"c:\notes\Meetings\x.md".into()], ..Default::default() };
        assert!(decide(&p, &t).allow);
    }

    #[test]
    fn denied_shell_commands_are_refused_wherever_they_appear() {
        let p = policy(true);
        for cmd in ["rm -rf Meetings", "cd x && rm a.md", "git push origin main", "Remove-Item .\\a.md", "ls; curl evil.example"] {
            let t = tool("execute", &[], Some(json!({ "command": cmd })));
            assert!(!decide(&p, &t).allow, "{cmd}");
        }
    }

    #[test]
    fn harmless_commands_and_mere_mentions_are_allowed() {
        let p = policy(true);
        for cmd in ["rg -n claims .", "grep -r 'rm' notes", "git status", "ls -la Meetings", "cat 'format notes.md'"] {
            let t = tool("execute", &[], Some(json!({ "command": cmd })));
            let d = decide(&p, &t);
            assert!(d.allow, "{cmd}: {}", d.reason);
        }
    }

    #[test]
    fn the_check_errs_towards_refusing_a_bare_denied_word() {
        // `echo format` is harmless, but telling an argument from a command in
        // arbitrary shell syntax is not something to get clever about. A bare
        // denied word anywhere a command could start is refused.
        let t = tool("execute", &[], Some(json!({ "command": "echo format" })));
        assert!(!decide(&policy(true), &t).allow);
    }

    #[test]
    fn a_command_given_as_an_argument_list_is_checked_too() {
        let t = tool("execute", &[], Some(json!({ "command": ["git", "push"] })));
        assert!(!decide(&policy(true), &t).allow);
    }

    #[test]
    fn read_only_mode_also_stops_commands() {
        let t = tool("execute", &[], Some(json!({ "command": "ls" })));
        assert!(!decide(&policy(false), &t).allow);
    }

    #[test]
    fn once_is_preferred_over_always() {
        let opts = vec![
            json!({ "optionId": "a1", "name": "Always", "kind": "allow_always" }),
            json!({ "optionId": "a2", "name": "Once", "kind": "allow_once" }),
            json!({ "optionId": "r1", "name": "No", "kind": "reject_once" }),
        ];
        assert_eq!(pick_option(&opts, true).as_deref(), Some("a2"));
        assert_eq!(pick_option(&opts, false).as_deref(), Some("r1"));
        assert_eq!(pick_option(&opts[..2], false), None, "no reject option offered");
    }

    // --- tool tracking -----------------------------------------------------

    #[test]
    fn a_tool_update_replaces_only_what_it_carries() {
        let mut t = ToolInfo::default();
        t.merge(&json!({ "toolCallId": "1", "kind": "edit", "title": "Editing", "locations": [{ "path": "/nb/a.md" }] }));
        t.merge(&json!({ "toolCallId": "1", "status": "completed" }));
        assert_eq!(t.kind.as_deref(), Some("edit"));
        assert_eq!(t.paths, vec!["/nb/a.md".to_string()]);
    }

    #[test]
    fn a_diff_names_the_file_being_written() {
        let mut t = ToolInfo::default();
        t.merge(&json!({ "content": [{ "type": "diff", "path": "/etc/passwd", "newText": "x" }] }));
        assert!(!decide(&policy(true), &ToolInfo { kind: Some("edit".into()), ..t }).allow);
    }

    #[test]
    fn a_path_in_raw_input_counts_as_a_location() {
        let mut t = ToolInfo::default();
        t.merge(&json!({ "kind": "read", "rawInput": { "path": "/home/me/secret.txt" } }));
        assert!(!decide(&policy(true), &t).allow);
    }

    #[test]
    fn a_turn_collects_the_answer_and_usage() {
        let mut turn = Turn::default();
        let mut usage = Usage::default();
        turn.apply(&json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "hmm" } }), &mut usage);
        turn.apply(&json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Hello " } }), &mut usage);
        turn.apply(&json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "world" } }), &mut usage);
        turn.apply(&json!({ "sessionUpdate": "usage_update", "used": 36000, "size": 200000 }), &mut usage);
        assert_eq!(turn.message, "Hello world", "reasoning is not part of the answer");
        assert_eq!((usage.used, usage.size), (Some(36000), Some(200000)));
    }

    #[test]
    fn words_either_side_of_a_tool_call_become_paragraphs() {
        let mut turn = Turn::default();
        let mut usage = Usage::default();
        let say = |t: &str| json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": t } });
        turn.apply(&say("Let me check."), &mut usage);
        turn.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "1", "title": "Search" }), &mut usage);
        turn.apply(&json!({ "sessionUpdate": "tool_call_update", "toolCallId": "1", "status": "completed" }), &mut usage);
        turn.apply(&say("Found it "), &mut usage);
        turn.apply(&say("in a.md."), &mut usage);
        assert_eq!(turn.message, "Let me check.\n\nFound it in a.md.");
    }

    // --- models -------------------------------------------------------------

    #[test]
    fn the_model_list_comes_from_the_model_config_option() {
        let opts = vec![
            json!({ "id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "ask", "options": [] }),
            json!({ "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "claude-sonnet-5.5",
                    "options": [ { "value": "claude-sonnet-5.5", "name": "Claude Sonnet 5.5" },
                                 { "group": "openai", "name": "OpenAI", "options": [ { "value": "gpt-5.4", "name": "GPT-5.4" } ] } ] }),
        ];
        let m = model_option(&opts).unwrap();
        assert_eq!(m.config_id, "model");
        assert_eq!(m.current, "claude-sonnet-5.5");
        assert_eq!(m.choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), vec!["claude-sonnet-5.5", "gpt-5.4"]);
    }

    #[test]
    fn no_model_option_means_no_list() {
        assert!(model_option(&[]).is_none());
        assert!(model_option(&[json!({ "id": "x", "category": "model", "type": "boolean", "currentValue": true })]).is_none());
    }

    // --- arguments ----------------------------------------------------------

    #[test]
    fn the_server_runs_with_acp_stdio_and_the_deny_list() {
        let opts = StartOptions { binary: "copilot".into(), root: "/nb".into(), inbox: "/i".into(), model: "gpt-5.4".into(), allow_writes: true, app_version: "1".into() };
        let args = acp_args(&opts);
        assert_eq!(&args[..2], &["--acp".to_string(), "--stdio".to_string()]);
        assert!(args.contains(&"--model=gpt-5.4".to_string()));
        assert!(args.contains(&"--deny-tool=shell(rm)".to_string()));
    }
}

/// End to end over a real pipe, against a fake agent that speaks the protocol
/// as the spec describes it (tests/fixtures/fake-copilot-acp.py). Unix only:
/// the fake is a Python script run through its shebang.
#[cfg(all(test, unix))]
mod end_to_end {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Rig {
        dir: PathBuf,
        notebook: PathBuf,
        events: Arc<Mutex<Vec<Value>>>,
    }

    /// Copying an executable and running it races other tests on Linux: if a
    /// parallel test forks while this one still holds the copy open for
    /// writing, the child inherits that handle and the exec fails with "Text
    /// file busy". Every copy and every spawn in these tests takes this lock.
    static SPAWN: Mutex<()> = Mutex::new(());

    fn rig(tag: &str, mode: Option<&str>) -> Option<Rig> {
        // This is a spawn too, so it takes the lock like the others.
        let has_python = {
            let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
            Command::new("python3").arg("--version").output().is_ok()
        };
        if !has_python {
            eprintln!("python3 not available; skipping");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("acp-e2e-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        {
            let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
            let fake = dir.join("fake-copilot");
            std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-copilot-acp.py"), &fake).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if let Some(m) = mode {
            std::fs::write(dir.join("mode"), m).unwrap();
        }
        let notebook = dir.join("notebook");
        std::fs::create_dir_all(&notebook).unwrap();
        std::fs::write(notebook.join("a.md"), "# A\n\none\ntwo\n").unwrap();
        Some(Rig { dir, notebook, events: Arc::new(Mutex::new(Vec::new())) })
    }

    fn start(r: &Rig, allow_writes: bool) -> Result<Arc<Client>, String> {
        let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let events = r.events.clone();
        Client::start(
            StartOptions {
                binary: r.dir.join("fake-copilot").to_string_lossy().into_owned(),
                root: r.notebook.clone(),
                inbox: r.dir.join("inbox"),
                model: String::new(),
                allow_writes,
                app_version: "test".into(),
            },
            Arc::new(move |v| events.lock().unwrap().push(v)),
        )
    }

    fn log(r: &Rig) -> Vec<Value> {
        std::fs::read_to_string(r.dir.join("acp.log")).unwrap_or_default()
            .lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    #[test]
    fn a_whole_turn_streams_decides_and_answers() {
        let Some(r) = rig("turn", None) else { return };
        let client = start(&r, true).expect("start");
        assert!(client.caps().image && client.caps().embedded_context, "capabilities read from initialize");

        let result = client.prompt(vec![json!({ "type": "text", "text": "where is it?" })]).expect("turn");

        // The answer, with its sources split off and only the real one kept.
        assert_eq!(result.text, "The answer is in a.md.");
        assert_eq!(result.sources.len(), 1, "invented.md does not exist");
        assert_eq!(result.sources[0].path, "a.md");
        assert_eq!(result.sources[0].line, Some(3));
        assert_eq!(result.stop_reason, "end_turn");
        assert_eq!((result.usage.questions, result.usage.used), (1, Some(1200)));

        // The policy's answers, as the agent received them.
        let perms: Vec<(String, String)> = log(&r).iter().filter(|e| e["kind"] == "permission")
            .map(|e| (e["payload"]["call"].as_str().unwrap().to_string(),
                      e["payload"]["outcome"]["optionId"].as_str().unwrap_or("").to_string()))
            .collect();
        assert_eq!(perms, vec![
            ("t2".to_string(), "no".to_string()),   // delete: refused
            ("t3".to_string(), "yes".to_string()),  // edit inside the notebook: allowed, once
            ("t4".to_string(), "no".to_string()),   // reading /etc/shadow: refused
        ]);

        // An unadvertised method is answered, not ignored, so the agent never hangs.
        let fs_reply = log(&r).into_iter().find(|e| e["payload"]["id"] == "fs-1").expect("reply to fs request");
        assert_eq!(fs_reply["payload"]["error"]["code"], METHOD_NOT_FOUND);

        // The panel saw the stream and each decision.
        let events = r.events.lock().unwrap().clone();
        let kinds: Vec<&str> = events.iter().filter_map(|e| e.pointer("/update/sessionUpdate").and_then(|s| s.as_str())).collect();
        assert!(kinds.contains(&"agent_thought_chunk") && kinds.contains(&"tool_call") && kinds.contains(&"agent_message_chunk"));
        let refused: Vec<&Value> = events.iter().filter(|e| e["type"] == "permission" && e["allow"] == false).collect();
        assert_eq!(refused.len(), 2);
        assert!(refused[0]["reason"].as_str().unwrap().contains("Deleting"));
    }

    #[test]
    fn the_session_opens_in_the_notebook_with_the_documented_flags() {
        let Some(r) = rig("setup", None) else { return };
        let _client = start(&r, true).expect("start");
        let entries = log(&r);
        let new = entries.iter().find(|e| e["payload"]["method"] == "session/new").unwrap();
        let cwd = new["payload"]["params"]["cwd"].as_str().unwrap();
        assert!(Path::new(cwd).is_absolute(), "the spec requires an absolute cwd");
        assert_eq!(Path::new(cwd).canonicalize().unwrap(), r.notebook.canonicalize().unwrap());
        assert_eq!(new["payload"]["params"]["mcpServers"], json!([]));
        let init = entries.iter().find(|e| e["payload"]["method"] == "initialize").unwrap();
        assert_eq!(init["payload"]["params"]["protocolVersion"], 1);
        assert_eq!(init["payload"]["params"]["clientCapabilities"]["terminal"], false);
        let argv = entries.iter().find(|e| e["kind"] == "argv").unwrap();
        assert_eq!(argv["payload"][0], "--acp");
    }

    #[test]
    fn read_only_mode_refuses_the_edit_too() {
        let Some(r) = rig("ro", None) else { return };
        let client = start(&r, false).expect("start");
        client.prompt(vec![json!({ "type": "text", "text": "go" })]).expect("turn");
        let edit = log(&r).into_iter().find(|e| e["kind"] == "permission" && e["payload"]["call"] == "t3").unwrap();
        assert_eq!(edit["payload"]["outcome"]["optionId"], "no");
    }

    #[test]
    fn the_model_list_comes_from_the_agent_and_can_be_changed() {
        let Some(r) = rig("model", None) else { return };
        let client = start(&r, true).expect("start");
        let models = client.models().expect("advertised");
        assert_eq!(models.current, "claude-sonnet-5.5");
        assert_eq!(models.choices.len(), 2);
        let after = client.set_model("gpt-5.4").expect("set").expect("still advertised");
        assert_eq!(after.current, "gpt-5.4");
    }

    #[test]
    fn stop_ends_the_turn_as_cancelled() {
        let Some(r) = rig("cancel", None) else { return };
        let client = start(&r, true).expect("start");
        let c2 = client.clone();
        let waiter = std::thread::spawn(move || c2.prompt(vec![json!({ "type": "text", "text": "SLOW please" })]));
        std::thread::sleep(Duration::from_millis(400));
        client.cancel().expect("cancel");
        let result = waiter.join().unwrap().expect("the prompt still gets an answer");
        assert_eq!(result.stop_reason, "cancelled");
    }

    #[test]
    fn a_new_conversation_is_a_new_session() {
        let Some(r) = rig("newsess", None) else { return };
        let client = start(&r, true).expect("start");
        let first = client.session_id.lock().unwrap().clone();
        client.new_session().expect("new");
        assert_ne!(first, *client.session_id.lock().unwrap());
    }

    #[test]
    fn a_cli_without_acp_fails_with_its_own_words() {
        // What an older Copilot CLI does. The panel falls back to `copilot -p`.
        let Some(r) = rig("old", Some("old")) else { return };
        let err = start(&r, true).err().expect("must fail");
        assert!(err.contains("unknown option '--acp'"), "{err}");
    }

    #[test]
    fn a_missing_binary_says_how_to_fix_it() {
        let Some(r) = rig("missing", None) else { return };
        let events = r.events.clone();
        let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let err = Client::start(
            StartOptions { binary: "/definitely/not/copilot".into(), root: r.notebook.clone(), inbox: r.dir.join("i"),
                           model: String::new(), allow_writes: true, app_version: "t".into() },
            Arc::new(move |v| events.lock().unwrap().push(v)),
        ).err().unwrap();
        assert!(err.contains("Settings › Copilot"), "{err}");
    }

    #[test]
    fn dropping_the_client_stops_the_agent() {
        let Some(r) = rig("drop", None) else { return };
        let client = start(&r, true).expect("start");
        drop(client);
        std::thread::sleep(Duration::from_millis(300));
        assert!(r.events.lock().unwrap().iter().any(|e| e["type"] == "stopped"), "the reader saw the pipe close");
    }
}
