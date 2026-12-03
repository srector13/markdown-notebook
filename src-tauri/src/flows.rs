//! Prompts and agents for the Copilot chat ("flows").
//!
//! A **prompt** is a one-off instruction: chosen from the chat, it is either
//! sent straight away or put in the chat box to edit first. It may refer to
//! the open note with placeholders such as `{{note}}`, filled in by the panel.
//!
//! An **agent** is a standing set of instructions: chosen from the chat, it
//! stays on for the conversation and goes with every question until it is
//! switched off.
//!
//! Each flow is a Markdown file in `.flows/` inside the notebook, so flows
//! travel and sync with the notebook like templates do. The leading dot keeps
//! the folder out of the notebook tree, which skips dot-folders, and means a
//! flow can never collide with a section of the same name.
//!
//! ```text
//! ---
//! name: TL;DR at the top
//! kind: prompt
//! description: Summarise the open note in a callout at the top
//! run: now
//! ---
//! Add a "> **TL;DR:**" callout at the top of {{note}} …
//! ```

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FOLDER: &str = ".flows";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Flow {
    /// The file name without `.md`. Stable across renames, so a flow keeps
    /// its file when its display name changes.
    pub id: String,
    /// "prompt" or "agent".
    pub kind: String,
    pub name: String,
    pub description: String,
    /// Prompts only: "now" sends at once, "edit" fills the chat box.
    pub run: String,
    pub body: String,
}

/// What the manager sends to save. No id means a new flow.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowInput {
    #[serde(default)]
    pub id: Option<String>,
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub run: String,
    pub body: String,
}

pub fn dir(root: &Path) -> PathBuf {
    root.join(FOLDER)
}

fn normalise_kind(k: &str) -> String {
    if k.trim().eq_ignore_ascii_case("agent") { "agent".into() } else { "prompt".into() }
}

fn normalise_run(r: &str) -> String {
    if r.trim().eq_ignore_ascii_case("edit") { "edit".into() } else { "now".into() }
}

/// One line, for a frontmatter value: no newlines, and quoted when YAML
/// would otherwise read it as something else.
fn yaml_value(v: &str) -> String {
    let one_line = v.replace(['\r', '\n'], " ").trim().to_string();
    let needs_quotes = one_line.is_empty()
        || one_line.contains(": ")
        || one_line.contains(" #")
        || one_line.starts_with(|c: char| "\"'[]{}>|*&!%@`#,?-:".contains(c));
    if needs_quotes {
        format!("\"{}\"", one_line.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        one_line
    }
}

fn unquote(v: &str) -> String {
    let t = v.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(n) = chars.next() { out.push(n); }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return t[1..t.len() - 1].replace("''", "'");
    }
    t.to_string()
}

pub fn serialize(f: &Flow) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("name: {}\n", yaml_value(&f.name)));
    out.push_str(&format!("kind: {}\n", f.kind));
    if !f.description.trim().is_empty() {
        out.push_str(&format!("description: {}\n", yaml_value(&f.description)));
    }
    if f.kind == "prompt" {
        out.push_str(&format!("run: {}\n", f.run));
    }
    out.push_str("---\n");
    out.push_str(f.body.trim_end());
    out.push('\n');
    out
}

/// Read a flow file. Anything unrecognised falls back to a sensible default
/// rather than failing, so a hand-edited file still shows up.
pub fn parse(id: &str, text: &str) -> Flow {
    let text = text.replace("\r\n", "\n");
    let mut flow = Flow {
        id: id.to_string(),
        kind: "prompt".into(),
        name: id.replace('-', " "),
        description: String::new(),
        run: "now".into(),
        body: text.trim().to_string(),
    };
    if let Some(rest) = text.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            let head = &rest[..end];
            let after = &rest[end + 4..];
            flow.body = after.trim_start_matches(|c| c == '\n' || c == '-').trim().to_string();
            for line in head.lines() {
                let Some((k, v)) = line.split_once(':') else { continue };
                let v = unquote(v);
                match k.trim() {
                    "name" if !v.is_empty() => flow.name = v,
                    "kind" => flow.kind = normalise_kind(&v),
                    "description" => flow.description = v,
                    "run" => flow.run = normalise_run(&v),
                    _ => {}
                }
            }
        }
    }
    flow
}

pub fn list(root: &Path) -> Vec<Flow> {
    let Ok(entries) = std::fs::read_dir(dir(root)) else { return Vec::new() };
    let mut flows: Vec<Flow> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".md")?.to_string();
            if !e.file_type().ok()?.is_file() { return None; }
            let text = std::fs::read_to_string(e.path()).ok()?;
            Some(parse(&id, &text))
        })
        .collect();
    // Prompts, then agents; each alphabetically, ignoring case.
    flows.sort_by(|a, b| (a.kind != "prompt", a.name.to_lowercase()).cmp(&(b.kind != "prompt", b.name.to_lowercase())));
    flows
}

/// A file-name-safe id from a display name.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.chars().flat_map(|c| c.to_lowercase()) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "flow".into() } else { out.chars().take(60).collect() }
}

/// An id is only ever a slug: no separators, no dots, so it cannot name a
/// file outside the flows folder.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 80 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn save(root: &Path, input: FlowInput) -> Result<Flow, String> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("Give it a name.".into());
    }
    if input.body.trim().is_empty() {
        return Err("Write the instructions.".into());
    }
    let folder = dir(root);
    std::fs::create_dir_all(&folder).map_err(|e| format!("Could not create {}: {e}", folder.display()))?;

    let id = match input.id.filter(|i| !i.is_empty()) {
        Some(id) if valid_id(&id) => id,
        Some(_) => return Err("That flow's file name is not valid.".into()),
        None => {
            let base = slug(&name);
            let mut candidate = base.clone();
            let mut n = 2;
            while folder.join(format!("{candidate}.md")).exists() {
                candidate = format!("{base}-{n}");
                n += 1;
            }
            candidate
        }
    };
    let flow = Flow {
        id: id.clone(),
        kind: normalise_kind(&input.kind),
        name,
        description: input.description.trim().to_string(),
        run: normalise_run(&input.run),
        body: input.body.trim().to_string(),
    };
    std::fs::write(folder.join(format!("{id}.md")), serialize(&flow)).map_err(|e| format!("Could not save: {e}"))?;
    Ok(flow)
}

pub fn delete(root: &Path, id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err("That flow's file name is not valid.".into());
    }
    let path = dir(root).join(format!("{id}.md"));
    std::fs::remove_file(&path).map_err(|e| format!("Could not delete: {e}"))
}

/// The two examples from the request that started this feature, offered when
/// there are no flows yet.
pub fn examples() -> Vec<FlowInput> {
    vec![
        FlowInput {
            id: None,
            kind: "prompt".into(),
            name: "TL;DR at the top".into(),
            description: "Summarise the open note in a callout at its top".into(),
            run: "now".into(),
            body: "Read {{note}}. Add a TL;DR callout at the very top of its body, \
                   after any frontmatter and the title line, written as a Markdown \
                   blockquote that starts with \"**TL;DR:**\" and is one to three \
                   sentences long. If the note already has a TL;DR, replace it. \
                   Change nothing else in the note."
                .into(),
        },
        FlowInput {
            id: None,
            kind: "agent".into(),
            name: "Meeting importer".into(),
            description: "Files meeting overviews you attach into Meetings".into(),
            run: "now".into(),
            body: "You file meeting overviews into this notebook.\n\n\
                   When I attach one or more meeting overviews, create one note per \
                   meeting in the Meetings section (create the section if it does \
                   not exist). Name each note \"YYYY-MM-DD Meeting title\" using the \
                   meeting's own date. Give it frontmatter with title, created (the \
                   meeting date) and tags, then keep the overview's content, with \
                   any action items as \"- [ ]\" tasks under an \"## Action items\" \
                   heading. Do not change existing notes unless I ask.\n\n\
                   When you are done, list the notes you created."
                .into(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("flows-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn input(name: &str, kind: &str) -> FlowInput {
        FlowInput { id: None, kind: kind.into(), name: name.into(), description: "d".into(), run: "now".into(), body: "Do {{note}}.".into() }
    }

    #[test]
    fn a_flow_round_trips_through_its_file() {
        let root = tmp("rt");
        let saved = save(&root, input("TL;DR at the top", "prompt")).unwrap();
        assert_eq!(saved.id, "tl-dr-at-the-top");
        let listed = list(&root);
        assert_eq!(listed, vec![saved]);
    }

    #[test]
    fn names_with_yaml_specials_survive() {
        // A colon-space, a leading dash and quotes would all mislead a YAML reader.
        let root = tmp("yaml");
        for name in ["Meeting: weekly", "- dash first", "She said \"hi\"", "# hash", "C:\\path"] {
            let saved = save(&root, input(name, "agent")).unwrap();
            let back = list(&root).into_iter().find(|f| f.id == saved.id).unwrap();
            assert_eq!(back.name, name, "{name}");
        }
    }

    #[test]
    fn newlines_in_a_name_cannot_inject_frontmatter() {
        let root = tmp("inject");
        let saved = save(&root, input("Evil\nkind: agent", "prompt")).unwrap();
        let back = list(&root).into_iter().find(|f| f.id == saved.id).unwrap();
        assert_eq!(back.kind, "prompt");
        assert_eq!(back.name, "Evil kind: agent");
    }

    #[test]
    fn two_flows_with_the_same_name_get_separate_files() {
        let root = tmp("dupe");
        let a = save(&root, input("Daily", "prompt")).unwrap();
        let b = save(&root, input("Daily", "prompt")).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(list(&root).len(), 2);
    }

    #[test]
    fn renaming_keeps_the_file() {
        let root = tmp("rename");
        let a = save(&root, input("First", "prompt")).unwrap();
        let mut again = input("Second", "prompt");
        again.id = Some(a.id.clone());
        let b = save(&root, again).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(list(&root).len(), 1);
        assert_eq!(list(&root)[0].name, "Second");
    }

    #[test]
    fn an_id_cannot_reach_outside_the_flows_folder() {
        let root = tmp("escape");
        let mut bad = input("x", "prompt");
        bad.id = Some("../../outside".into());
        assert!(save(&root, bad).is_err());
        assert!(delete(&root, "../notes").is_err());
        assert!(!valid_id("a.b") && !valid_id("a/b") && !valid_id(""));
    }

    #[test]
    fn empty_names_and_bodies_are_refused() {
        let root = tmp("empty");
        let mut a = input("  ", "prompt");
        assert!(save(&root, a.clone()).is_err());
        a.name = "ok".into();
        a.body = "  ".into();
        assert!(save(&root, a).is_err());
    }

    #[test]
    fn prompts_list_before_agents_alphabetically() {
        let root = tmp("order");
        for (n, k) in [("zeta", "prompt"), ("Alpha", "agent"), ("beta", "prompt")] {
            save(&root, input(n, k)).unwrap();
        }
        let names: Vec<String> = list(&root).into_iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["beta", "zeta", "Alpha"]);
    }

    #[test]
    fn a_hand_written_file_still_loads() {
        let f = parse("notes", "Just instructions, no frontmatter.");
        assert_eq!((f.kind.as_str(), f.run.as_str(), f.name.as_str()), ("prompt", "now", "notes"));
        assert_eq!(f.body, "Just instructions, no frontmatter.");
        let g = parse("x", "---\r\nname: 'It''s mine'\r\nkind: AGENT\r\nrun: weird\r\n---\r\nBody\r\n");
        assert_eq!((g.name.as_str(), g.kind.as_str(), g.run.as_str(), g.body.as_str()), ("It's mine", "agent", "now", "Body"));
    }

    #[test]
    fn deleting_removes_the_file() {
        let root = tmp("del");
        let a = save(&root, input("Gone", "prompt")).unwrap();
        delete(&root, &a.id).unwrap();
        assert!(list(&root).is_empty());
    }

    #[test]
    fn the_folder_is_hidden_from_the_notebook_tree() {
        // The tree skips dot-folders; the flows folder relies on that.
        assert!(FOLDER.starts_with('.'));
    }

    #[test]
    fn the_examples_are_one_prompt_and_one_agent_and_save_cleanly() {
        let root = tmp("examples");
        for e in examples() { save(&root, e).unwrap(); }
        let kinds: Vec<String> = list(&root).into_iter().map(|f| f.kind).collect();
        assert_eq!(kinds, vec!["prompt", "agent"]);
    }
}
