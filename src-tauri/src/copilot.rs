//! GitHub Copilot CLI, driven as a subprocess.
//!
//! The CLI (`copilot`, from `@github/copilot`) is an agentic tool with its own
//! file and shell tools, so it is pointed at the notebook folder and left to do
//! the reading and writing itself. That is what makes both halves of the feature
//! work with one mechanism: "where did we talk about X" is the agent searching
//! the notes, and "file this into my meetings notebook" is the agent writing one.
//!
//! What the documentation pins down, and what it does not:
//!
//!   * `-p/--prompt` runs one prompt and exits. Documented.
//!   * `--allow-tool`, `--deny-tool`, `--allow-all-tools` control permissions,
//!     and deny takes precedence over allow. Documented.
//!   * Authentication reads `GH_TOKEN`, then `GITHUB_TOKEN`. Documented.
//!   * **The output format in `-p` mode is not documented at all** — not plain
//!     text, not JSON, nothing. So the output is treated as hostile: ANSI
//!     sequences, spinner frames and banner lines are stripped before anything
//!     looks at it, rather than assuming a shape.
//!   * There is no `--cwd` flag; the working directory is simply where the
//!     process is launched, so the child is spawned in the notebook root.
//!   * The first run in a folder asks whether the folder is trusted. Whether
//!     that prompt appears under `-p` is **not** documented, so stdin is closed
//!     and a timeout applies — a prompt gets EOF instead of hanging forever.
//!     `check()` exists to tell the user when this is what went wrong.

use crate::settings::AppSettings;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::Serialize;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Keep a console window from flashing up behind every question.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// An agentic turn can legitimately take a while — it may read a dozen notes.
const ASK_TIMEOUT: Duration = Duration::from_secs(300);
/// A connection check should fail fast rather than make the user wait.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CopilotReply {
    fn ok(text: String) -> Self {
        Self { ok: true, text: Some(text), error: None }
    }
    fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, text: None, error: Some(msg.into()) }
    }
}

// ---------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------

/// Shell commands never worth letting an agent run over someone's notes.
///
/// Deny takes precedence over every allow, including `--allow-all-tools`, so
/// these hold however permissive the rest of the configuration is. The list is
/// deliberately about destruction and exfiltration rather than tidiness: the
/// agent is pointed at a folder of the user's own writing.
pub const DENIED_COMMANDS: &[&str] = &[
    "rm", "rmdir", "del", "erase", "Remove-Item", "ri", "format",
    "git push", "git reset", "git clean",
    "curl", "wget", "Invoke-WebRequest", "iwr",
];

pub fn binary(settings: &AppSettings) -> String {
    let configured = settings.copilot.binary_path.trim();
    if configured.is_empty() { "copilot".to_string() } else { configured.to_string() }
}

/// The argument list for one programmatic prompt.
///
/// Kept separate from running it so the permission set is checkable without a
/// Copilot licence, a token, or Windows.
pub fn build_args(settings: &AppSettings, prompt: &str) -> Vec<String> {
    build_args_with(settings, prompt, &[], None)
}

/// As `build_args`, plus files to attach (`--attachment`, CLI 1.0.41 and later)
/// and the folder they were staged in (`--add-dir`), which must exist.
pub fn build_args_with(settings: &AppSettings, prompt: &str, attachments: &[String], inbox: Option<&Path>) -> Vec<String> {
    let mut args: Vec<String> = vec!["-p".into(), prompt.to_string()];
    if let Some(dir) = inbox.filter(|_| !attachments.is_empty()) {
        args.push(format!("--add-dir={}", dir.display()));
    }
    for path in attachments {
        args.push(format!("--attachment={path}"));
    }

    if !settings.copilot.model.trim().is_empty() {
        args.push(format!("--model={}", settings.copilot.model.trim()));
    }

    // Reading and searching the notebook is the whole point, so shell access is
    // granted; `write` is what lets it file a new note, and is separately
    // switchable because it is the half that changes the notebook.
    args.push("--allow-tool=shell".into());
    if settings.copilot.allow_writes {
        args.push("--allow-tool=write".into());
    }
    for command in DENIED_COMMANDS {
        args.push(format!("--deny-tool=shell({command})"));
    }
    args
}

// ---------------------------------------------------------------------------
// Prompt
// ---------------------------------------------------------------------------

/// One earlier exchange, replayed so the agent has the thread.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub role: String,
    pub text: String,
}

/// The prompt travels as one command-line argument, and Windows caps a whole
/// command line at 32,767 characters. The budget leaves room for the flags and
/// for the fact that the limit counts UTF-16 units, not characters.
const MAX_PROMPT_CHARS: usize = 20_000;
/// A single replayed turn can be a pasted note; no one turn gets the lot.
const MAX_TURN_CHARS: usize = 1_500;

/// Keep the first `limit` characters, on a character boundary, marking the cut.
fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{kept}… [truncated]")
}

/// Build the prompt: how the notebook is laid out, how to cite, the thread so
/// far, and the question.
///
/// The conversation is replayed in the prompt rather than relying on `--resume`
/// or `--continue`, whose semantics the documentation does not state. Replaying
/// costs tokens but is predictable, and predictable is worth more here.
///
/// Because it all has to fit on a command line, the thread is trimmed from the
/// oldest end until it does. The framing and the current question are never
/// dropped — a prompt without them is not a smaller answer, it is a wrong one.
/// How the notebook is laid out and how to cite. Shared by the `-p` path,
/// which sends it every time, and the ACP path, which sends it once per session.
pub fn framing(root: &str) -> String {
    format!(
        "You are answering questions about, and editing, a personal Markdown notebook.\n\n\
         The notebook is the folder you are running in. Every note is a .md file; \
         folders are sections. Notes may start with YAML frontmatter holding title, \
         created and tags. Search and read the notes to answer; do not guess.\n\n\
         When your answer draws on a note, cite it. Put a `Sources:` section at the \
         very end, one note per line, written as a path relative to the notebook root \
         followed by a colon and the line number, like:\n\n\
         Sources:\n\
         Meetings/2026-01-14.md:12\n\
         Projects/Apollo/kickoff.md:3\n\n\
         Use the real relative path and a real line number. Cite only notes you \
         actually read. If no note was relevant, say so and omit the Sources section.\n\n\
         Notebook root: {root}\n\n"
    )
}

/// The content blocks for one ACP question, in the order the agent reads
/// them: how the notebook works, then the active agent's standing
/// instructions, then the attached files, then the question itself.
pub fn prompt_blocks(
    lead: &str,
    agent: Option<&str>,
    attachments: &[crate::copilot_files::Attachment],
    caps: crate::copilot_files::PromptCaps,
    question: &str,
) -> Vec<serde_json::Value> {
    let mut blocks = vec![serde_json::json!({ "type": "text", "text": lead })];
    if let Some(a) = agent.filter(|a| !a.trim().is_empty()) {
        blocks.push(serde_json::json!({ "type": "text", "text": a }));
    }
    for a in attachments {
        blocks.extend(crate::copilot_files::to_blocks(a, caps));
    }
    blocks.push(serde_json::json!({ "type": "text", "text": question }));
    blocks
}

/// A one-line reminder for later questions in an ACP session, which already
/// has the full framing from its first question.
pub const CITE_REMINDER: &str =
    "(Remember: if you used any notes, end with a `Sources:` section of `relative/path.md:line` entries.)";

pub fn build_prompt(root: &str, history: &[Turn], question: &str) -> String {
    let framing = framing(root);
    let tail = format!("User: {}\n", clip(question.trim(), MAX_PROMPT_CHARS / 2));

    // Fill the space left over with as much of the thread as fits, newest first.
    let spare = MAX_PROMPT_CHARS.saturating_sub(framing.chars().count() + tail.chars().count() + 20);
    let mut lines: Vec<String> = Vec::new();
    let mut used = 0usize;
    for turn in history.iter().rev() {
        let who = if turn.role == "user" { "User" } else { "Assistant" };
        let line = format!("{who}: {}\n", clip(turn.text.trim(), MAX_TURN_CHARS));
        let cost = line.chars().count();
        if used + cost > spare {
            break;
        }
        used += cost;
        lines.push(line);
    }
    lines.reverse();

    let mut out = framing;
    if !lines.is_empty() {
        out.push_str("Conversation so far:\n");
        out.push_str(&lines.concat());
        out.push('\n');
    }
    out.push_str(&tail);
    out
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// Strip terminal dressing from whatever the CLI wrote.
///
/// The output format under `-p` is undocumented, so this assumes nothing beyond
/// "it is meant for a terminal": CSI and OSC escape sequences, carriage-return
/// overwrites from spinners, spinner glyphs, and the first-launch banner all go.
/// Anything it does not recognise is left alone, because dropping real content
/// is worse than leaving a stray character.
pub fn clean_output(raw: &str) -> String {
    static CSI: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap());
    static OSC: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").unwrap());
    static OTHER_ESC: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b[@-Z\\-_]").unwrap());

    let mut text = CSI.replace_all(raw, "").into_owned();
    text = OSC.replace_all(&text, "").into_owned();
    text = OTHER_ESC.replace_all(&text, "").into_owned();

    // A spinner repaints one line with \r; keep only what it settled on.
    text = text
        .split('\n')
        .map(|line| line.rsplit('\r').next().unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");

    let kept: Vec<&str> = text
        .lines()
        .filter(|line| {
            let t = line.trim();
            t.is_empty() || !is_chrome(t)
        })
        .collect();

    kept.join("\n").trim().to_string()
}

/// Spinner frames, as braille and as the ASCII fallback.
const SPINNER: &[char] = &[
    '⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏', '◐', '◓', '◑', '◒',
];

/// Terminal chrome rather than part of the answer.
///
/// Deliberately narrow. Over-matching here throws away content, which is the
/// worse failure: a wrong-looking answer with a stray spinner frame in it can
/// be read, an answer with its first sentence silently deleted cannot. So this
/// recognises only lines that cannot plausibly be prose — it does not, for
/// instance, drop a line merely for starting with "Working" or "Thinking",
/// because "Working through your notes, I found…" is a real answer.
fn is_chrome(line: &str) -> bool {
    // The rules a banner is framed in.
    if line.chars().all(|c| {
        matches!(c, '─' | '━' | '═' | '│' | '┌' | '┐' | '└' | '┘' | '├' | '┤'
            | '╭' | '╮' | '╰' | '╯' | ' ')
    }) {
        return true;
    }
    // A status line the spinner was painting: "⠹ Thinking…".
    if line.starts_with(SPINNER) {
        return true;
    }
    // Nothing but spinner frames.
    if line.chars().all(|c| SPINNER.contains(&c) || c.is_whitespace()) {
        return true;
    }
    // A bare status word, with or without its ellipsis — but only the whole
    // line, never a prefix of a sentence.
    let bare = line.trim_end_matches(['.', '…', ' ']);
    if ["Thinking", "Working", "Loading"].contains(&bare) {
        return true;
    }
    line.starts_with("Welcome to GitHub Copilot") || line.starts_with("/help for help")
}

/// Split an answer into its prose and the notes it cited.
///
/// The `Sources:` convention is the prompt's, so this is parsing our own
/// instruction coming back — which is why it is forgiving about the exact shape
/// and silently keeps the prose when the model omits or mangles the section.
pub fn split_sources(answer: &str) -> (String, Vec<Citation>) {
    // The last `Sources:` line wins, so a heading quoted inside the prose does
    // not swallow the answer.
    let mut split_at = None;
    let mut cursor = 0usize;
    for line in answer.split_inclusive('\n') {
        if is_sources_heading(line) {
            split_at = Some((cursor, cursor + line.len()));
        }
        cursor += line.len();
    }

    let Some((start, end)) = split_at else {
        return (answer.trim().to_string(), Vec::new());
    };
    let body = answer[..start].trim_end().to_string();
    let citations = answer[end..].lines().filter_map(parse_citation).collect();
    (body, citations)
}

/// A line that is the word "sources", however the model dressed it up:
/// `Sources:`, `**Sources:**`, `## Sources`, `### **Sources**`.
fn is_sources_heading(line: &str) -> bool {
    let bare: String = line
        .chars()
        .filter(|c| !matches!(c, '#' | '*' | '_' | ':' | ' ' | '\t' | '\r' | '\n'))
        .collect();
    bare.eq_ignore_ascii_case("sources")
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Citation {
    /// Relative to the notebook root, with forward slashes.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Filled in by `resolve_citations`; absent for a note that is not there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_path: Option<String>,
}

/// One `path.md:12` line, however the model decorated it.
pub fn parse_citation(line: &str) -> Option<Citation> {
    let trimmed = line
        .trim()
        .trim_start_matches(['-', '*', '+', '•'])
        .trim()
        .trim_start_matches('`')
        .trim_end_matches('`')
        .trim_matches(|c| c == '"' || c == '\'')
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    // Numbered lists: "1. Meetings/x.md:4"
    let trimmed = Regex::new(r"^\d+[.)]\s*")
        .ok()
        .map(|re| re.replace(trimmed, "").into_owned())
        .unwrap_or_else(|| trimmed.to_string());

    let (path, line_no) = match trimmed.rsplit_once(':') {
        Some((head, tail)) if tail.chars().all(|c| c.is_ascii_digit()) && !tail.is_empty() => {
            (head.to_string(), tail.parse::<u32>().ok())
        }
        _ => (trimmed.clone(), None),
    };

    let path = path.trim().trim_end_matches(':').trim().replace('\\', "/");
    // Only ever a note, and never one reaching outside the notebook.
    if !path.to_ascii_lowercase().ends_with(".md") {
        return None;
    }
    if path.starts_with('/') || path.contains("..") || path.contains(':') {
        return None;
    }
    Some(Citation { path, line: line_no, fs_path: None })
}

/// Turn cited relative paths into real files inside the notebook, dropping any
/// that do not resolve.
///
/// The model writes these, so a citation is a claim, not a fact: a note that is
/// not there would be a link to nothing, and a path that climbs out of the
/// notebook would be worse. Both are dropped rather than shown.
pub fn resolve_citations(root: &Path, citations: Vec<Citation>) -> Vec<Citation> {
    let base = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();

    for mut cite in citations {
        if !seen.insert((cite.path.clone(), cite.line)) {
            continue;
        }
        let candidate = base.join(&cite.path);
        let Ok(real) = candidate.canonicalize() else { continue };
        if !real.starts_with(&base) || !real.is_file() {
            continue;
        }
        cite.fs_path = Some(real.to_string_lossy().into_owned());
        out.push(cite);
    }
    out
}

// ---------------------------------------------------------------------------
// Running it
// ---------------------------------------------------------------------------

fn run(
    settings: &AppSettings,
    root: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    use std::process::{Command, Stdio};

    let mut command = Command::new(binary(settings));
    command
        .args(args)
        .current_dir(root)
        // Closed, so a prompt the docs do not mention gets EOF rather than
        // leaving the app waiting on a question nobody can see.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let mut child = command.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!(
                "'{}' was not found. Install the GitHub Copilot CLI, or set its full path in \
                 Settings › Copilot.",
                binary(settings)
            )
        } else {
            format!("Could not start {}: {e}", binary(settings))
        }
    })?;

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|e| e.to_string()),
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    return Err(format!(
                        "Copilot did not answer within {}s. If this is the first time it has run \
                         in this folder, open a terminal there and run `copilot` once to approve \
                         the folder, then try again.",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Ask a question about the notebook.
pub fn ask(settings: &AppSettings, history: &[Turn], question: &str) -> CopilotReply {
    ask_with(settings, history, question, &[], None)
}

pub fn ask_with(settings: &AppSettings, history: &[Turn], question: &str, attachments: &[String], inbox: Option<&Path>) -> CopilotReply {
    if settings.notebook_root.trim().is_empty() {
        return CopilotReply::err("Open a notebook first.");
    }
    let root = Path::new(&settings.notebook_root);
    if !root.is_dir() {
        return CopilotReply::err("The notebook folder no longer exists.");
    }

    let prompt = build_prompt(&settings.notebook_root, history, question);
    let args = build_args_with(settings, &prompt, attachments, inbox);

    match run(settings, root, &args, ASK_TIMEOUT) {
        Err(why) => CopilotReply::err(why),
        Ok(output) => {
            let text = clean_output(&String::from_utf8_lossy(&output.stdout));
            if output.status.success() && !text.is_empty() {
                return CopilotReply::ok(text);
            }
            let stderr = clean_output(&String::from_utf8_lossy(&output.stderr));
            if !output.status.success() {
                let detail = if stderr.is_empty() { text } else { stderr };
                return CopilotReply::err(if detail.is_empty() {
                    format!("Copilot exited with {}.", output.status)
                } else {
                    detail
                });
            }
            // Exited cleanly having said nothing: report what little there is
            // rather than an empty bubble.
            CopilotReply::err(if stderr.is_empty() {
                "Copilot returned an empty answer.".to_string()
            } else {
                stderr
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub label: String,
    pub value: String,
    pub problem: bool,
}

fn finding(label: &str, value: impl Into<String>, problem: bool) -> Finding {
    Finding { label: label.into(), value: value.into(), problem }
}

/// Everything worth knowing about whether this will work, in one pass.
///
/// Built before the feature was finished rather than after it had failed three
/// times, which is the lesson the OneNote import taught this codebase.
pub fn check(settings: &AppSettings) -> Vec<Finding> {
    let mut out = check_basics(settings);
    if out.iter().any(|f| f.problem) {
        return out;
    }
    out.push(probe(settings));
    out
}

/// Everything that can be known without starting Copilot.
pub fn check_basics(settings: &AppSettings) -> Vec<Finding> {
    let mut out = Vec::new();
    out.push(finding("Command", binary(settings), false));

    let has_token = ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .find(|name| std::env::var(name).map(|v| !v.trim().is_empty()).unwrap_or(false))
        .copied();
    out.push(match has_token {
        Some(name) => finding("Token", format!("{name} is set"), false),
        None => finding(
            "Token",
            "Neither GH_TOKEN nor GITHUB_TOKEN is set. That is fine if you have run \
             `copilot` and signed in with /login; otherwise the CLI has no credentials.",
            false,
        ),
    });

    if settings.notebook_root.trim().is_empty() {
        out.push(finding("Notebook", "No notebook is open.", true));
        return out;
    }
    out.push(finding("Notebook folder", settings.notebook_root.clone(), false));
    out.push(finding(
        "Can change notes",
        if settings.copilot.allow_writes { "yes" } else { "no — questions only" },
        false,
    ));

    out
}

/// The real test for the older `-p` path: does a trivial prompt come back?
/// This costs a premium request, so it only runs when ACP is unavailable.
pub fn probe(settings: &AppSettings) -> Finding {
    let root = Path::new(&settings.notebook_root);
    let args = build_args(settings, "Reply with exactly: ready");
    match run(settings, root, &args, CHECK_TIMEOUT) {
        Err(why) => finding("Test question", why, true),
        Ok(output) => {
            let text = clean_output(&String::from_utf8_lossy(&output.stdout));
            let stderr = clean_output(&String::from_utf8_lossy(&output.stderr));
            if !output.status.success() {
                let detail = if stderr.is_empty() { text } else { stderr };
                finding("Test question", format!("exited with {} — {detail}", output.status), true)
            } else if text.is_empty() {
                finding("Test question", "answered, but with nothing in it", true)
            } else {
                finding("Test question", text, false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> AppSettings {
        let mut s = AppSettings::default();
        s.notebook_root = "/nb".into();
        s
    }

    // --- the command line --------------------------------------------------

    #[test]
    fn the_prompt_is_passed_programmatically() {
        let args = build_args(&settings(), "hello");
        assert_eq!(args[0], "-p");
        assert_eq!(args[1], "hello");
    }

    #[test]
    fn destructive_commands_are_denied_whatever_else_is_allowed() {
        // Deny takes precedence over every allow, so these hold regardless.
        let args = build_args(&settings(), "x").join(" ");
        for command in ["rm", "del", "Remove-Item", "git push"] {
            assert!(args.contains(&format!("--deny-tool=shell({command})")), "{command} in {args}");
        }
    }

    #[test]
    fn a_question_is_framing_then_agent_then_files_then_the_question() {
        let dir = std::env::temp_dir().join(format!("cp-blocks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let staged = crate::copilot_files::stage_bytes(&dir, "notes.txt", b"attached").unwrap();
        let att = crate::copilot_files::describe(&staged, "notes.txt", |_, _| Err("n/a".into()));
        let blocks = prompt_blocks("FRAMING", Some("AGENT"), &[att], Default::default(), "QUESTION");
        let texts: Vec<String> = blocks.iter().map(|b| b["text"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(texts[0], "FRAMING");
        assert_eq!(texts[1], "AGENT");
        assert!(texts[2].contains("attached"));
        assert_eq!(texts.last().unwrap(), "QUESTION");
        // No agent, no agent block.
        assert_eq!(prompt_blocks("F", None, &[], Default::default(), "Q").len(), 2);
        assert_eq!(prompt_blocks("F", Some("  "), &[], Default::default(), "Q").len(), 2);
    }

    #[test]
    fn attachments_travel_with_the_staging_folder_added() {
        let args = build_args_with(&settings(), "q", &["/inbox/a.md".into()], Some(Path::new("/inbox")));
        assert!(args.contains(&"--add-dir=/inbox".to_string()));
        assert!(args.contains(&"--attachment=/inbox/a.md".to_string()));
        // No attachments, no extra directory.
        let bare = build_args_with(&settings(), "q", &[], Some(Path::new("/inbox")));
        assert!(!bare.iter().any(|a| a.starts_with("--add-dir")));
    }

    #[test]
    fn writing_is_off_until_it_is_asked_for() {
        let mut s = settings();
        s.copilot.allow_writes = false;
        assert!(!build_args(&s, "x").iter().any(|a| a == "--allow-tool=write"));

        s.copilot.allow_writes = true;
        assert!(build_args(&s, "x").iter().any(|a| a == "--allow-tool=write"));
    }

    #[test]
    fn reading_the_notebook_is_always_allowed() {
        // Without shell access it cannot search the notes, which is half the point.
        assert!(build_args(&settings(), "x").iter().any(|a| a == "--allow-tool=shell"));
    }

    #[test]
    fn a_model_is_only_passed_when_one_is_chosen() {
        let mut s = settings();
        assert!(!build_args(&s, "x").iter().any(|a| a.starts_with("--model")));
        s.copilot.model = "claude-sonnet-4.5".into();
        assert!(build_args(&s, "x").contains(&"--model=claude-sonnet-4.5".to_string()));
    }

    #[test]
    fn the_binary_defaults_but_can_be_pointed_anywhere() {
        let mut s = settings();
        assert_eq!(binary(&s), "copilot");
        s.copilot.binary_path = r"C:\tools\copilot.exe".into();
        assert_eq!(binary(&s), r"C:\tools\copilot.exe");
        s.copilot.binary_path = "   ".into();
        assert_eq!(binary(&s), "copilot");
    }

    // --- the prompt --------------------------------------------------------

    #[test]
    fn the_prompt_asks_for_citations_in_the_shape_we_parse() {
        let p = build_prompt("/nb", &[], "where did we discuss claims?");
        assert!(p.contains("Sources:"));
        assert!(p.contains(".md:"));
        assert!(p.ends_with("User: where did we discuss claims?\n"));
    }

    #[test]
    fn the_prompt_stays_inside_a_windows_command_line() {
        // One argument on a command line capped at 32,767 characters.
        let history: Vec<Turn> = (0..200)
            .map(|i| Turn { role: "user".into(), text: "x".repeat(400) + &i.to_string() })
            .collect();
        let prompt = build_prompt("/nb", &history, &"q".repeat(50_000));
        assert!(prompt.chars().count() < 32_000, "{} chars", prompt.chars().count());
    }

    #[test]
    fn the_question_and_the_framing_survive_a_long_thread() {
        // Trimming the thread is fine; trimming these would change the answer.
        let history: Vec<Turn> = (0..200)
            .map(|_| Turn { role: "user".into(), text: "x".repeat(400) })
            .collect();
        let prompt = build_prompt("/nb", &history, "the real question");
        assert!(prompt.contains("Sources:"), "framing dropped");
        assert!(prompt.ends_with("User: the real question\n"), "question dropped");
    }

    #[test]
    fn a_trimmed_thread_keeps_the_most_recent_turns() {
        let mut history: Vec<Turn> = (0..100)
            .map(|_| Turn { role: "assistant".into(), text: "ancient".repeat(200) })
            .collect();
        history.push(Turn { role: "user".into(), text: "the newest thing said".into() });
        let prompt = build_prompt("/nb", &history, "next");
        assert!(prompt.contains("the newest thing said"));
    }

    #[test]
    fn earlier_turns_are_replayed_in_order() {
        let history = vec![
            Turn { role: "user".into(), text: "first question".into() },
            Turn { role: "assistant".into(), text: "first answer".into() },
        ];
        let p = build_prompt("/nb", &history, "follow up");
        let user = p.find("User: first question").unwrap();
        let bot = p.find("Assistant: first answer").unwrap();
        let last = p.rfind("User: follow up").unwrap();
        assert!(user < bot && bot < last, "{p}");
    }

    // --- output ------------------------------------------------------------

    #[test]
    fn ansi_colour_is_stripped() {
        assert_eq!(clean_output("\x1b[32mgreen\x1b[0m text"), "green text");
    }

    #[test]
    fn a_spinner_line_leaves_only_what_it_settled_on() {
        assert_eq!(clean_output("⠋ Thinking\r⠙ Thinking\rDone thinking"), "Done thinking");
    }

    #[test]
    fn spinner_only_lines_are_dropped() {
        assert_eq!(clean_output("⠋\n⠙\nThe answer"), "The answer");
    }

    #[test]
    fn the_first_launch_banner_goes() {
        let raw = "╭──────────────╮\nWelcome to GitHub Copilot CLI\n╰──────────────╯\nThe answer";
        assert_eq!(clean_output(raw), "The answer");
    }

    #[test]
    fn an_osc_title_sequence_goes() {
        assert_eq!(clean_output("\x1b]0;a title\x07answer"), "answer");
    }

    #[test]
    fn prose_that_begins_like_a_status_line_survives() {
        // Over-matching deletes content, which is worse than leaving chrome in:
        // these are answers, not spinners.
        for line in [
            "Working through your notes, I found three mentions.",
            "Thinking about it, the decision was made in March.",
            "Tip: you already have a note for this.",
            "Copilot CLI was mentioned in your setup note.",
        ] {
            assert_eq!(clean_output(line), line);
        }
    }

    #[test]
    fn a_bare_status_word_on_its_own_line_goes() {
        assert_eq!(clean_output("Thinking…\nThe answer"), "The answer");
        assert_eq!(clean_output("⠹ Thinking…\nThe answer"), "The answer");
    }

    #[test]
    fn ordinary_prose_is_untouched() {
        // Dropping real content is worse than leaving a stray character.
        let text = "Here is the answer.\n\n- a bullet\n- another\n\n| a | b |";
        assert_eq!(clean_output(text), text);
    }

    // --- citations ---------------------------------------------------------

    #[test]
    fn sources_are_split_off_the_answer() {
        let answer = "We discussed it in January.\n\nSources:\nMeetings/2026-01-14.md:12\n";
        let (body, cites) = split_sources(answer);
        assert_eq!(body, "We discussed it in January.");
        assert_eq!(
            cites,
            vec![Citation {
                path: "Meetings/2026-01-14.md".into(),
                line: Some(12),
                fs_path: None
            }]
        );
    }

    #[test]
    fn an_answer_with_no_sources_keeps_all_its_prose() {
        let (body, cites) = split_sources("Nothing in the notebook covers that.");
        assert_eq!(body, "Nothing in the notebook covers that.");
        assert!(cites.is_empty());
    }

    #[test]
    fn a_decorated_sources_heading_is_still_recognised() {
        for heading in ["Sources:", "**Sources:**", "## Sources", "sources:"] {
            let answer = format!("Body.\n\n{heading}\nA/b.md:1\n");
            let (body, cites) = split_sources(&answer);
            assert_eq!(body, "Body.", "{heading}");
            assert_eq!(cites.len(), 1, "{heading}");
        }
    }

    #[test]
    fn citations_survive_bullets_backticks_and_numbering() {
        for line in ["- A/b.md:3", "* `A/b.md:3`", "1. A/b.md:3", "  \"A/b.md:3\"  "] {
            assert_eq!(
                parse_citation(line),
                Some(Citation { path: "A/b.md".into(), line: Some(3), fs_path: None }),
                "{line}"
            );
        }
    }

    #[test]
    fn a_citation_without_a_line_number_still_counts() {
        assert_eq!(
            parse_citation("Meetings/standup.md"),
            Some(Citation { path: "Meetings/standup.md".into(), line: None, fs_path: None })
        );
    }

    #[test]
    fn backslashes_are_normalised_so_the_path_matches_the_tree() {
        assert_eq!(
            parse_citation(r"Meetings\standup.md:7"),
            Some(Citation { path: "Meetings/standup.md".into(), line: Some(7), fs_path: None })
        );
    }

    #[test]
    fn a_citation_cannot_point_outside_the_notebook() {
        // The model writes these, so they are input, not fact.
        assert_eq!(parse_citation("../../../etc/passwd.md"), None);
        assert_eq!(parse_citation("/etc/secrets.md"), None);
        assert_eq!(parse_citation(r"C:\Windows\system.md"), None);
    }

    #[test]
    fn a_cited_note_that_is_not_there_is_dropped() {
        // A citation is a claim the model made, not a fact.
        let dir = std::env::temp_dir().join(format!("cp-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Meetings")).unwrap();
        std::fs::write(dir.join("Meetings/real.md"), "x").unwrap();

        let resolved = resolve_citations(
            &dir,
            vec![
                Citation { path: "Meetings/real.md".into(), line: Some(2), fs_path: None },
                Citation { path: "Meetings/invented.md".into(), line: Some(9), fs_path: None },
            ],
        );
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].path, "Meetings/real.md");
        assert!(resolved[0].fs_path.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_same_note_is_not_listed_twice() {
        let dir = std::env::temp_dir().join(format!("cp-dup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "x").unwrap();
        let cite = Citation { path: "a.md".into(), line: Some(1), fs_path: None };
        assert_eq!(resolve_citations(&dir, vec![cite.clone(), cite]).len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_notes_are_cited() {
        assert_eq!(parse_citation("Meetings/photo.png"), None);
        assert_eq!(parse_citation("prose that is not a path at all"), None);
        assert_eq!(parse_citation(""), None);
    }

    #[test]
    fn a_trailing_colon_with_no_line_number_is_just_decoration() {
        assert_eq!(
            parse_citation("Notes/a.md:"),
            Some(Citation { path: "Notes/a.md".into(), line: None, fs_path: None })
        );
    }

    #[test]
    fn a_sources_heading_quoted_in_the_prose_does_not_eat_the_answer() {
        // The LAST heading wins.
        let answer = "I looked under Sources:\nand found it.\n\nSources:\nA/b.md:1\n";
        let (body, cites) = split_sources(answer);
        assert_eq!(body, "I looked under Sources:\nand found it.");
        assert_eq!(cites.len(), 1);
    }
}
