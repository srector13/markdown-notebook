//! Files attached to a Copilot question.
//!
//! Everything attached is first copied into one staging folder. Two reasons:
//! a dropped file arrives as bytes with no path at all (the window has native
//! drag-and-drop turned off), and the permission policy can then allow Copilot
//! to read exactly two places — the notebook and this folder — instead of
//! wherever on the machine the original happened to live.
//!
//! What gets sent depends on what the agent says it can take
//! (`promptCapabilities` from ACP `initialize`):
//!
//! * text, and Office documents converted to Markdown with pandoc, travel as an
//!   embedded `resource` when the agent accepts embedded context, otherwise as
//!   a fenced block inside a `text` block, which every agent must accept;
//! * images travel as `image` blocks when the agent accepts images;
//! * anything else travels as a `resource_link` to the staged copy, which every
//!   agent must accept and which the policy lets it read.

use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Text beyond this is cut, with a note saying so. A whole pasted handbook
/// would otherwise fill the model's context before the question is read.
pub const MAX_TEXT_CHARS: usize = 300_000;
/// Images larger than this go as a link rather than inline.
pub const MAX_INLINE_IMAGE: u64 = 5 * 1024 * 1024;
/// Binaries larger than this go as a link rather than embedded.
pub const MAX_EMBEDDED_BLOB: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// Plain text the model can read as is.
    Text,
    /// An Office or similar document, converted to Markdown for the model.
    Document,
    Image,
    Pdf,
    /// Anything else: passed by reference.
    Other,
}

/// What the renderer shows on the chip and sends back at question time.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: String,
    pub name: String,
    /// The staged copy.
    pub path: String,
    pub size: u64,
    pub kind: String,
    pub mime: String,
    /// For documents: the Markdown pandoc produced, beside the staged copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted: Option<String>,
    /// Anything the user should know, e.g. that conversion failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What the agent said it can accept in a prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCaps {
    pub image: bool,
    pub embedded_context: bool,
}

pub fn classify(name: &str) -> (Kind, &'static str) {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" => (Kind::Text, "text/markdown"),
        "txt" | "text" | "log" => (Kind::Text, "text/plain"),
        "csv" => (Kind::Text, "text/csv"),
        "tsv" => (Kind::Text, "text/tab-separated-values"),
        "json" => (Kind::Text, "application/json"),
        "xml" => (Kind::Text, "application/xml"),
        "yaml" | "yml" => (Kind::Text, "application/yaml"),
        "eml" => (Kind::Text, "message/rfc822"),
        "docx" => (Kind::Document, "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "pptx" => (Kind::Document, "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "xlsx" => (Kind::Document, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "odt" => (Kind::Document, "application/vnd.oasis.opendocument.text"),
        "rtf" => (Kind::Document, "application/rtf"),
        "epub" => (Kind::Document, "application/epub+zip"),
        "html" | "htm" => (Kind::Document, "text/html"),
        "png" => (Kind::Image, "image/png"),
        "jpg" | "jpeg" => (Kind::Image, "image/jpeg"),
        "gif" => (Kind::Image, "image/gif"),
        "webp" => (Kind::Image, "image/webp"),
        "pdf" => (Kind::Pdf, "application/pdf"),
        _ => (Kind::Other, "application/octet-stream"),
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text",
        Kind::Document => "document",
        Kind::Image => "image",
        Kind::Pdf => "pdf",
        Kind::Other => "other",
    }
}

/// A file name safe to create on Windows: no separators, no reserved
/// characters, no trailing dots or spaces, never empty.
pub fn safe_name(name: &str) -> String {
    // Both separators, whatever the platform: a name can arrive from Windows
    // while the tests run on Linux, where `Path` treats `\` as a character.
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.') {
        "attachment".into()
    } else {
        trimmed
    }
}

/// `dir/name`, or `dir/name (2).ext` and so on if that is taken.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = Path::new(name).extension().and_then(|e| e.to_str());
    for n in 2.. {
        let candidate = match ext {
            Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
            None => dir.join(format!("{stem} ({n})")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("att-{now}-{}", SEQ.fetch_add(1, Ordering::Relaxed))
}

/// Copy a file the user picked into the staging folder.
pub fn stage_path(dir: &Path, source: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create the attachments folder: {e}"))?;
    let name = safe_name(&source.file_name().and_then(|n| n.to_str()).unwrap_or("attachment").to_string());
    let target = unique_path(dir, &name);
    std::fs::copy(source, &target).map_err(|e| format!("Could not read {}: {e}", source.display()))?;
    Ok(target)
}

/// Write the bytes of a dropped file into the staging folder.
pub fn stage_bytes(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create the attachments folder: {e}"))?;
    let target = unique_path(dir, &safe_name(name));
    std::fs::write(&target, bytes).map_err(|e| format!("Could not save {name}: {e}"))?;
    Ok(target)
}

/// Describe a staged file, converting it first if it is a document.
///
/// `convert` is pandoc in the app and a stub in tests. A failed conversion is
/// not an error: the original still travels, by link, with a note saying why.
pub fn describe(
    staged: &Path,
    display_name: &str,
    convert: impl Fn(&Path, &str) -> Result<String, String>,
) -> Attachment {
    let (kind, mime) = classify(display_name);
    let size = std::fs::metadata(staged).map(|m| m.len()).unwrap_or(0);
    let mut att = Attachment {
        id: new_id(),
        name: display_name.to_string(),
        path: staged.to_string_lossy().into_owned(),
        size,
        kind: kind_name(kind).into(),
        mime: mime.into(),
        converted: None,
        note: None,
    };
    if kind == Kind::Document {
        let ext = Path::new(display_name).extension().and_then(|e| e.to_str()).unwrap_or("");
        match convert(staged, ext) {
            Ok(markdown) => {
                let md_path = staged.with_extension(format!("{ext}.md"));
                match std::fs::write(&md_path, markdown) {
                    Ok(()) => att.converted = Some(md_path.to_string_lossy().into_owned()),
                    Err(e) => att.note = Some(format!("Could not save the converted text: {e}")),
                }
            }
            Err(why) => {
                att.kind = "other".into();
                att.note = Some(format!("Sent as a file, not as text: {why}"));
            }
        }
    }
    att
}

/// A `file:` URI for a path, on Windows or Unix.
pub fn file_uri(path: &str) -> String {
    let forward = path.replace('\\', "/");
    let encoded: String = forward
        .split('/')
        .map(|seg| {
            // Keep a drive letter's colon readable: C:/...
            if seg.len() == 2 && seg.ends_with(':') && seg.as_bytes()[0].is_ascii_alphabetic() {
                seg.to_string()
            } else {
                urlencoding::encode(seg).into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Fence text in more backticks than it contains, so a code block inside an
/// attachment cannot close the fence early.
pub fn fence(text: &str, info: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let ticks = "`".repeat((longest + 1).max(3));
    format!("{ticks}{info}\n{text}\n{ticks}")
}

fn clip_text(text: String) -> (String, bool) {
    if text.chars().count() <= MAX_TEXT_CHARS {
        return (text, false);
    }
    (text.chars().take(MAX_TEXT_CHARS).collect(), true)
}

/// The ACP content blocks for one attachment.
pub fn to_blocks(att: &Attachment, caps: PromptCaps) -> Vec<Value> {
    let link = || {
        json!({
            "type": "resource_link",
            "uri": file_uri(&att.path),
            "name": att.name,
            "mimeType": att.mime,
            "size": att.size,
        })
    };

    // Text, including a document's converted Markdown.
    let text_source = match att.kind.as_str() {
        "text" => Some((att.path.clone(), att.mime.clone())),
        "document" => att.converted.clone().map(|p| (p, "text/markdown".to_string())),
        _ => None,
    };
    if let Some((path, mime)) = text_source {
        let Ok(raw) = std::fs::read(&path) else { return vec![link()] };
        let (text, cut) = clip_text(String::from_utf8_lossy(&raw).into_owned());
        let cut_note = if cut { format!("\n\n[Truncated after {MAX_TEXT_CHARS} characters]") } else { String::new() };
        let label = if att.kind == "document" {
            format!("Attached file `{}` (converted to Markdown)", att.name)
        } else {
            format!("Attached file `{}`", att.name)
        };
        return if caps.embedded_context {
            vec![
                json!({ "type": "text", "text": format!("{label}:") }),
                json!({ "type": "resource", "resource": { "uri": file_uri(&att.path), "text": format!("{text}{cut_note}"), "mimeType": mime } }),
            ]
        } else {
            let info = if mime == "text/markdown" { "markdown" } else { "" };
            vec![json!({ "type": "text", "text": format!("{label}:\n\n{}{cut_note}", fence(&text, info)) })]
        };
    }

    if att.kind == "image" && caps.image && att.size <= MAX_INLINE_IMAGE {
        if let Ok(bytes) = std::fs::read(&att.path) {
            return vec![json!({
                "type": "image",
                "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                "mimeType": att.mime,
                "uri": file_uri(&att.path),
            })];
        }
    }

    if att.kind == "pdf" && caps.embedded_context && att.size <= MAX_EMBEDDED_BLOB {
        if let Ok(bytes) = std::fs::read(&att.path) {
            return vec![json!({
                "type": "resource",
                "resource": {
                    "uri": file_uri(&att.path),
                    "blob": base64::engine::general_purpose::STANDARD.encode(bytes),
                    "mimeType": att.mime,
                }
            })];
        }
    }

    vec![link()]
}

/// Remove everything staged. Called for a new conversation and at startup.
pub fn clear(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cpf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    const NO_CONVERT: fn(&Path, &str) -> Result<String, String> = |_, _| Err("no pandoc".into());

    #[test]
    fn files_are_classified_by_extension() {
        assert_eq!(classify("notes.MD").0, Kind::Text);
        assert_eq!(classify("call.docx").0, Kind::Document);
        assert_eq!(classify("budget.xlsx").0, Kind::Document);
        assert_eq!(classify("shot.PNG"), (Kind::Image, "image/png"));
        assert_eq!(classify("spec.pdf").0, Kind::Pdf);
        assert_eq!(classify("archive.zip").0, Kind::Other);
        assert_eq!(classify("no-extension").0, Kind::Other);
    }

    #[test]
    fn a_dropped_name_cannot_escape_or_break_the_staging_folder() {
        assert_eq!(safe_name("..\\..\\evil.txt"), "evil.txt");
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(safe_name("trailing. "), "trailing");
        assert_eq!(safe_name(""), "attachment");
        assert_eq!(safe_name(".."), "attachment");
    }

    #[test]
    fn two_files_with_the_same_name_both_survive() {
        let d = tmp("dupe");
        let a = stage_bytes(&d, "notes.txt", b"one").unwrap();
        let b = stage_bytes(&d, "notes.txt", b"two").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"one");
        assert_eq!(std::fs::read(&b).unwrap(), b"two");
        assert!(b.file_name().unwrap().to_str().unwrap().contains("(2)"));
    }

    #[test]
    fn a_picked_file_is_copied_not_moved() {
        let d = tmp("pick");
        let src = d.join("orig.txt");
        std::fs::write(&src, "x").unwrap();
        let staged = stage_path(&d.join("inbox"), &src).unwrap();
        assert!(src.exists(), "the original must stay where it was");
        assert!(staged.starts_with(d.join("inbox")));
    }

    #[test]
    fn a_document_is_converted_and_the_markdown_kept_beside_it() {
        let d = tmp("doc");
        let staged = stage_bytes(&d, "call.docx", b"PK..").unwrap();
        let att = describe(&staged, "call.docx", |_, ext| {
            assert_eq!(ext, "docx");
            Ok("# Call\n\nWe agreed Mar 14.".into())
        });
        assert_eq!(att.kind, "document");
        let md = att.converted.as_ref().expect("converted path");
        assert!(md.ends_with("call.docx.md"));
        assert!(std::fs::read_to_string(md).unwrap().contains("Mar 14"));
    }

    #[test]
    fn a_document_that_will_not_convert_still_travels_with_a_reason() {
        let d = tmp("noconv");
        let staged = stage_bytes(&d, "call.docx", b"PK..").unwrap();
        let att = describe(&staged, "call.docx", NO_CONVERT);
        assert_eq!(att.kind, "other");
        assert!(att.note.as_deref().unwrap().contains("no pandoc"));
        let blocks = to_blocks(&att, PromptCaps { image: true, embedded_context: true });
        assert_eq!(blocks[0]["type"], "resource_link");
    }

    #[test]
    fn text_is_embedded_when_the_agent_accepts_embedded_context() {
        let d = tmp("emb");
        let staged = stage_bytes(&d, "notes.md", b"# Hi").unwrap();
        let att = describe(&staged, "notes.md", NO_CONVERT);
        let blocks = to_blocks(&att, PromptCaps { image: false, embedded_context: true });
        assert_eq!(blocks[1]["type"], "resource");
        assert_eq!(blocks[1]["resource"]["text"], "# Hi");
        assert_eq!(blocks[1]["resource"]["mimeType"], "text/markdown");
    }

    #[test]
    fn text_is_inlined_when_it_cannot_be_embedded() {
        // `text` is the one block type every agent must accept.
        let d = tmp("inl");
        let staged = stage_bytes(&d, "data.csv", b"a,b\n1,2").unwrap();
        let att = describe(&staged, "data.csv", NO_CONVERT);
        let blocks = to_blocks(&att, PromptCaps::default());
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["type"], "text");
        assert!(blocks[0]["text"].as_str().unwrap().contains("a,b\n1,2"));
    }

    #[test]
    fn a_code_block_inside_an_attachment_cannot_close_the_fence() {
        let fenced = fence("before\n```\ninside\n```\nafter", "");
        assert!(fenced.starts_with("````\n"));
        assert!(fenced.ends_with("\n````"));
    }

    #[test]
    fn a_huge_text_file_is_cut_and_says_so() {
        let d = tmp("huge");
        let staged = stage_bytes(&d, "big.txt", "x".repeat(MAX_TEXT_CHARS + 50).as_bytes()).unwrap();
        let att = describe(&staged, "big.txt", NO_CONVERT);
        let text = to_blocks(&att, PromptCaps::default())[0]["text"].as_str().unwrap().to_string();
        assert!(text.contains("[Truncated after"));
        assert!(text.len() < MAX_TEXT_CHARS + 500);
    }

    #[test]
    fn an_image_goes_inline_only_when_the_agent_can_see_images() {
        let d = tmp("img");
        let staged = stage_bytes(&d, "shot.png", &[137, 80, 78, 71]).unwrap();
        let att = describe(&staged, "shot.png", NO_CONVERT);
        let seen = to_blocks(&att, PromptCaps { image: true, embedded_context: false });
        assert_eq!(seen[0]["type"], "image");
        assert_eq!(seen[0]["mimeType"], "image/png");
        assert_eq!(seen[0]["data"], "iVBORw==");
        let blind = to_blocks(&att, PromptCaps::default());
        assert_eq!(blind[0]["type"], "resource_link");
    }

    #[test]
    fn a_pdf_is_embedded_as_a_blob_or_linked() {
        let d = tmp("pdf");
        let staged = stage_bytes(&d, "spec.pdf", b"%PDF-1.7").unwrap();
        let att = describe(&staged, "spec.pdf", NO_CONVERT);
        let emb = to_blocks(&att, PromptCaps { image: false, embedded_context: true });
        assert_eq!(emb[0]["resource"]["mimeType"], "application/pdf");
        assert!(emb[0]["resource"]["blob"].is_string());
        assert_eq!(to_blocks(&att, PromptCaps::default())[0]["type"], "resource_link");
    }

    #[test]
    fn file_uris_are_well_formed_on_both_systems() {
        assert_eq!(file_uri(r"C:\Users\me\My Notes\a b.md"), "file:///C:/Users/me/My%20Notes/a%20b.md");
        assert_eq!(file_uri("/home/me/a#b.md"), "file:///home/me/a%23b.md");
    }

    #[test]
    fn clearing_empties_the_staging_folder() {
        let d = tmp("clear");
        stage_bytes(&d, "a.txt", b"1").unwrap();
        std::fs::create_dir_all(d.join("sub")).unwrap();
        clear(&d);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);
    }
}
