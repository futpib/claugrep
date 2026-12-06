//! Antigravity CLI (`agy`) backend: reads conversation metadata from
//! `$AGY_HOME/conversation_summaries.db` (default `~/.gemini/antigravity-cli`)
//! and step transcripts from
//! `$AGY_HOME/brain/<conversation-id>/.system_generated/logs/transcript_full.jsonl`
//! (falling back to `transcript.jsonl`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

use crate::memory::{MemoryFile, MemorySource};
use crate::parser::{EditDiff, ExtractedContent, Target};
use crate::sessions::{get_worktree_paths, ProjectInfo, SessionFile};
use crate::source::Source;

pub const AGY: &str = "agy";

pub struct AgySource {
    pub home: PathBuf,
    sessions: OnceLock<Vec<AgySessionMeta>>,
}

#[derive(Clone)]
struct AgySessionMeta {
    id: String,
    workspaces: Vec<String>,
    transcript_path: PathBuf,
    mtime: SystemTime,
    is_subagent: bool,
    title: Option<String>,
    agent_name: Option<String>,
    last_modified_iso: String,
}

#[derive(Clone)]
struct CallInfo {
    name: String,
    shell: bool,
}

#[derive(Default)]
struct ExtractState {
    pending_calls: VecDeque<CallInfo>,
    background_tasks: HashMap<String, CallInfo>,
    warned_record_types: HashSet<String>,
}

impl AgySource {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            sessions: OnceLock::new(),
        }
    }

    pub fn default_home() -> PathBuf {
        std::env::var_os("AGY_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .expect("no home dir")
                    .join(".gemini")
                    .join("antigravity-cli")
            })
    }

    pub fn is_available(home: &Path) -> bool {
        home.join("conversation_summaries.db").is_file()
            || home.join("brain").is_dir()
            || agy_instruction_names()
                .iter()
                .any(|name| home.join(name).is_file())
            || home.join("rules").is_dir()
    }

    fn sessions(&self) -> &[AgySessionMeta] {
        self.sessions
            .get_or_init(|| discover_session_metadata(&self.home))
    }

    fn meta_for(&self, session: &SessionFile) -> Option<&AgySessionMeta> {
        self.sessions()
            .iter()
            .find(|meta| meta.id == session.session_id && meta.transcript_path == session.file_path)
    }
}

fn agy_instruction_names() -> [&'static str; 2] {
    ["GEMINI.md", "AGENTS.md"]
}

const AGY_PROJECT_RULE_DIRS: [&str; 4] = [
    ".agents/rules",
    ".agent/rules",
    "_agents/rules",
    "_agent/rules",
];

struct InstructionDiscovery<'a> {
    matcher: Option<&'a Gitignore>,
    git_root: &'a Path,
    seen: &'a mut HashSet<PathBuf>,
    out: &'a mut Vec<MemoryFile>,
}

fn git_root(cwd: &Path) -> PathBuf {
    Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (!path.is_empty()).then(|| PathBuf::from(path))
        })
        .unwrap_or_else(|| cwd.to_path_buf())
}

fn build_gitignore(root: &Path) -> Option<Gitignore> {
    let mut builder = GitignoreBuilder::new(root);
    let local = root.join(".gitignore");
    if local.is_file() {
        let _ = builder.add(local);
    }
    let global = Command::new("git")
        .args(["config", "--path", "--get", "core.excludesFile"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (!path.is_empty()).then(|| PathBuf::from(path))
        })
        .or_else(|| dirs::home_dir().map(|home| home.join(".gitignore")));
    if let Some(global) = global.filter(|path| path.is_file()) {
        let _ = builder.add(global);
    }
    builder.build().ok()
}

fn is_gitignored(path: &Path, matcher: Option<&Gitignore>, root: &Path) -> bool {
    let Some(matcher) = matcher else {
        return false;
    };
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    matcher
        .matched_path_or_any_parents(relative, path.is_dir())
        .is_ignore()
}

fn direct_markdown(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        })
        .collect();
    paths.sort();
    paths
}

fn add_instruction_root(
    dir: &Path,
    filenames: &[&str],
    rule_dirs: &[&str],
    source: MemorySource,
    discovery: &mut InstructionDiscovery<'_>,
) {
    let paths = filenames
        .iter()
        .map(|name| dir.join(name))
        .filter(|path| path.is_file())
        .chain(
            rule_dirs
                .iter()
                .flat_map(|rules| direct_markdown(&dir.join(rules))),
        );
    for path in paths {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
        if !is_gitignored(&path, discovery.matcher, discovery.git_root)
            && discovery.seen.insert(canonical)
        {
            discovery.out.push(MemoryFile {
                path,
                source,
                imported_by: None,
            });
        }
    }
}

fn is_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".cache"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".idea"
            | ".vscode"
    )
}

fn collect_nested_instructions(dir: &Path, discovery: &mut InstructionDiscovery<'_>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .collect();
    subdirs.sort_by_key(|entry| entry.file_name());
    for entry in subdirs {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_skipped_dir(&name) || is_gitignored(&path, discovery.matcher, discovery.git_root) {
            continue;
        }
        add_instruction_root(
            &path,
            &agy_instruction_names(),
            &AGY_PROJECT_RULE_DIRS,
            MemorySource::Subdir,
            discovery,
        );
        collect_nested_instructions(&path, discovery);
    }
}

fn transcript_path_for(home: &Path, conversation_id: &str) -> Option<PathBuf> {
    let logs = home
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs");
    let full = logs.join("transcript_full.jsonl");
    if full.is_file() {
        return Some(full);
    }
    let compact = logs.join("transcript.jsonl");
    if compact.is_file() {
        return Some(compact);
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn uri_to_path(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw = if let Some(rest) = trimmed.strip_prefix("file://localhost/") {
        format!("/{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        rest.to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        return None;
    };
    let decoded = percent_decode(&raw);
    let normalized = if decoded.len() > 1 {
        decoded.trim_end_matches('/').to_string()
    } else {
        decoded
    };
    (!normalized.is_empty()).then_some(normalized)
}

fn parse_workspace_uris(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let push_uri = |uri: &str, seen: &mut HashSet<String>, out: &mut Vec<String>| {
        if let Some(path) = uri_to_path(uri) {
            if seen.insert(path.clone()) {
                out.push(path);
            }
        }
    };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(items)) => {
            for item in items {
                if let Some(uri) = item.as_str() {
                    push_uri(uri, &mut seen, &mut out);
                }
            }
        }
        Ok(Value::String(uri)) => push_uri(&uri, &mut seen, &mut out),
        _ => push_uri(raw, &mut seen, &mut out),
    }
    out
}

/// Normalize Go/SQLite datetime strings like `2026-11-30 16:29:06.483563288+00:00`
/// into RFC 3339 (`2026-11-30T16:29:06.483563288+00:00`) and parse into `SystemTime`.
fn normalize_timestamp(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 19 && trimmed.as_bytes()[10] == b' ' {
        let mut s = trimmed.to_string();
        s.replace_range(10..11, "T");
        s
    } else {
        trimmed.to_string()
    }
}

fn parse_system_time(value: &str) -> Option<SystemTime> {
    let normalized = normalize_timestamp(value);
    let dt = chrono::DateTime::parse_from_rfc3339(&normalized).ok()?;
    let secs = dt.timestamp();
    if secs < 0 {
        return None;
    }
    let nanos = dt.timestamp_subsec_nanos();
    Some(UNIX_EPOCH + Duration::new(secs as u64, nanos))
}

fn format_systime_iso(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Utc> = t.into();
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Fallback workspace mapping from `$AGY_HOME/history.jsonl` for any conversation
/// whose transcript exists under `brain/` without a row in `conversation_summaries.db`.
fn load_history_workspaces(home: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(file) = fs::File::open(home.join("history.jsonl")) else {
        return map;
    };
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = entry["conversationId"].as_str() else {
            continue;
        };
        let Some(workspace) = entry["workspace"].as_str() else {
            continue;
        };
        if let Some(path) = uri_to_path(workspace) {
            map.insert(id.to_string(), path);
        }
    }
    map
}

fn discover_session_metadata(home: &Path) -> Vec<AgySessionMeta> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();

    let db_path = home.join("conversation_summaries.db");
    if db_path.is_file() {
        match Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let mut parents: HashMap<String, String> = HashMap::new();
                if let Ok(mut stmt) =
                    conn.prepare("SELECT conversation_id, parent_id FROM conversation_parents")
                {
                    if let Ok(rows) = stmt.query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    }) {
                        for (child, parent) in rows.flatten() {
                            if !parent.is_empty() {
                                parents.insert(child, parent);
                            }
                        }
                    }
                }

                let query = "SELECT conversation_id, title, last_modified_time, workspace_uris, \
                             parent_conversation_id, nesting_depth, agent_name \
                             FROM conversation_summaries";
                match conn.prepare(query) {
                    Ok(mut stmt) => {
                        let rows = stmt.query_map([], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1).unwrap_or_default(),
                                row.get::<_, String>(2).unwrap_or_default(),
                                row.get::<_, String>(3).unwrap_or_default(),
                                row.get::<_, String>(4).unwrap_or_default(),
                                row.get::<_, i64>(5).unwrap_or(0),
                                row.get::<_, String>(6).unwrap_or_default(),
                            ))
                        });
                        match rows {
                            Ok(rows) => {
                                for (
                                    id,
                                    title,
                                    last_modified,
                                    workspace_uris,
                                    parent_id,
                                    nesting_depth,
                                    agent_name,
                                ) in rows.flatten()
                                {
                                    let Some(transcript_path) = transcript_path_for(home, &id)
                                    else {
                                        continue;
                                    };
                                    let workspaces = parse_workspace_uris(&workspace_uris);
                                    if workspaces.is_empty() {
                                        continue;
                                    }
                                    let is_subagent = !parent_id.trim().is_empty()
                                        || nesting_depth > 0
                                        || parents.contains_key(&id);
                                    let mtime = parse_system_time(&last_modified)
                                        .or_else(|| {
                                            fs::metadata(&transcript_path).ok()?.modified().ok()
                                        })
                                        .unwrap_or(UNIX_EPOCH);
                                    let last_modified_iso =
                                        if let Some(dt) = parse_system_time(&last_modified) {
                                            format_systime_iso(dt)
                                        } else {
                                            format_systime_iso(mtime)
                                        };
                                    let title = {
                                        let t = title.trim();
                                        (!t.is_empty()).then(|| t.to_string())
                                    };
                                    let agent_name = {
                                        let a = agent_name.trim();
                                        (!a.is_empty()).then(|| a.to_string())
                                    };
                                    seen_ids.insert(id.clone());
                                    out.push(AgySessionMeta {
                                        id,
                                        workspaces,
                                        transcript_path,
                                        mtime,
                                        is_subagent,
                                        title,
                                        agent_name,
                                        last_modified_iso,
                                    });
                                }
                            }
                            Err(e) => eprintln!("warning: agy summaries query failed: {}", e),
                        }
                    }
                    Err(e) => eprintln!("warning: agy summaries prepare failed: {}", e),
                }
            }
            Err(e) => eprintln!(
                "warning: failed to open agy db {}: {}",
                db_path.display(),
                e
            ),
        }
    }

    // Fallback: pick up any brain/<id> transcripts not yet indexed in conversation_summaries.db
    // if history.jsonl provides a workspace path.
    let brain_dir = home.join("brain");
    if let Ok(entries) = fs::read_dir(&brain_dir) {
        let mut history_workspaces: Option<HashMap<String, String>> = None;
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if seen_ids.contains(&id) {
                continue;
            }
            let Some(transcript_path) = transcript_path_for(home, &id) else {
                continue;
            };
            let ws_map = history_workspaces.get_or_insert_with(|| load_history_workspaces(home));
            let Some(workspace) = ws_map.get(&id).cloned() else {
                continue;
            };
            let mtime = fs::metadata(&transcript_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(UNIX_EPOCH);
            out.push(AgySessionMeta {
                id,
                workspaces: vec![workspace],
                transcript_path,
                mtime,
                is_subagent: false,
                title: None,
                agent_name: None,
                last_modified_iso: format_systime_iso(mtime),
            });
        }
    }

    out
}

fn extracted(
    target: Target,
    text: String,
    tool_name: Option<String>,
    timestamp: &str,
    session_id: &str,
    raw_entry: Option<Value>,
) -> ExtractedContent {
    ExtractedContent {
        target,
        text,
        tool_name,
        timestamp: timestamp.to_string(),
        session_id: session_id.to_string(),
        edit_diff: None,
        raw_entry,
    }
}

fn normalized_raw(entry: &Value, target: &Target, session_id: &str, timestamp: &str) -> Value {
    let mut raw = entry.clone();
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("sessionId".into(), Value::String(session_id.into()));
        obj.insert(
            "itemType".into(),
            entry.get("type").cloned().unwrap_or(Value::Null),
        );
        obj.insert("timestamp".into(), Value::String(timestamp.into()));
        obj.insert("type".into(), Value::String(target.to_string()));
    }
    raw
}

/// Extract text inside `<TAG>...</TAG>` if both opening and closing tags exist.
fn extract_xml_tag(content: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = content.find(&open)? + open.len();
    let end = content[start..].find(&close)? + start;
    let inner = content[start..end].trim();
    (!inner.is_empty()).then(|| inner.to_string())
}

/// Extract the human-authored prompt from an `agy` `USER_INPUT` content string.
/// `agy` wraps prompts in `<USER_REQUEST>...</USER_REQUEST>` followed by
/// `<ADDITIONAL_METADATA>` and optional `<USER_SETTINGS_CHANGE>` blocks.
fn extract_user_text(content: &str) -> String {
    if let Some(req) = extract_xml_tag(content, "USER_REQUEST") {
        return req;
    }
    content.trim().to_string()
}

/// Strip leading `Created At:` and `Completed At:` boilerplate lines that `agy`
/// prepends (often twice) to every `GENERIC` tool result.
fn strip_generic_timestamps(content: &str) -> &str {
    let mut rest = content;
    loop {
        if rest.starts_with("Created At:") || rest.starts_with("Completed At:") {
            if let Some(nl) = rest.find('\n') {
                rest = &rest[nl + 1..];
                continue;
            }
            return "";
        }
        break;
    }
    rest
}

/// Normalize a single tool argument value. `transcript_full.jsonl` stores native
/// JSON values, whereas `transcript.jsonl` (compact fallback) JSON-encodes each
/// argument value as a string (e.g. `"\"ls -la\""` or `"5000"`).
fn normalize_args(args: &Value, compact: bool) -> Value {
    if !compact {
        return args.clone();
    }
    let decode = |value: &Value| match value {
        Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| value.clone()),
        other => other.clone(),
    };
    match args {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), decode(value)))
                .collect(),
        ),
        other => decode(other),
    }
}

fn format_object_fields(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return match value {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
    };
    object
        .iter()
        .filter(|(_, val)| !val.is_null())
        .map(|(key, val)| match val.as_str() {
            Some(text) if text.contains('\n') => format!("{}:\n{}", key, text),
            Some(text) => format!("{}: {}", key, text),
            None => format!("{}: {}", key, val),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn arg_string<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = args.get(*key).and_then(Value::as_str) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn is_shell_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "run_command" | "bash" | "shell" | "exec" | "exec_command" | "run_terminal_command"
    )
}

fn edit_diff(name: &str, args: &Value) -> Option<EditDiff> {
    if !matches!(
        name.to_ascii_lowercase().as_str(),
        "edit_file" | "edit" | "replace_file_content" | "search_replace"
    ) {
        return None;
    }
    let file_path = arg_string(args, &["Path", "TargetFile", "file_path", "filePath"])?;
    let old_string = args
        .get("Target")
        .or_else(|| args.get("TargetContent"))
        .or_else(|| args.get("old_string"))
        .or_else(|| args.get("oldString"))
        .and_then(Value::as_str)?;
    let new_string = args
        .get("Replacement")
        .or_else(|| args.get("ReplacementContent"))
        .or_else(|| args.get("new_string"))
        .or_else(|| args.get("newString"))
        .and_then(Value::as_str)?;
    Some(EditDiff {
        file_path: file_path.to_string(),
        old_string: old_string.to_string(),
        new_string: new_string.to_string(),
    })
}

fn format_update_steps(args: &Value) -> String {
    args.get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|step| {
            let title = step.get("title").and_then(Value::as_str)?;
            let status = step
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            Some(format!("[{}] {}", status, title))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Detect `Tool is running as a background task with task id: <id>` in a `GENERIC`
/// result and return `<id>`.
fn extract_background_task_id(text: &str) -> Option<String> {
    const PREFIX: &str = "Tool is running as a background task with task id:";
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix(PREFIX) {
            let id = rest.trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// Parse an `agy` `SYSTEM_MESSAGE` body. Returns `(sender, inner_content)`.
/// Note: the preamble itself mentions `<SYSTEM_MESSAGE>` ("The following is a
/// <SYSTEM_MESSAGE> not actually sent by the user..."), so we locate the last
/// opening `<SYSTEM_MESSAGE>` tag before `</SYSTEM_MESSAGE>`.
fn parse_system_message(raw_content: &str) -> (Option<String>, String) {
    let body = {
        let before_close = raw_content
            .rfind("</SYSTEM_MESSAGE>")
            .map(|end| &raw_content[..end])
            .unwrap_or(raw_content);
        if let Some(start) = before_close.rfind("<SYSTEM_MESSAGE>") {
            before_close[start + "<SYSTEM_MESSAGE>".len()..]
                .trim()
                .to_string()
        } else {
            raw_content.trim().to_string()
        }
    };
    if let Some(rest) = body.strip_prefix("[Message]") {
        let sender = rest.split_whitespace().find_map(|tok| {
            tok.strip_prefix("sender=")
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        if let Some(idx) = rest.find(" content=") {
            let msg = rest[idx + " content=".len()..].trim().to_string();
            return (sender, msg);
        }
        return (sender, body);
    }
    (None, body)
}

/// If a `SYSTEM_MESSAGE` content is a background task completion notice like
/// `Task id "<id>" finished with result:\n<output>`, return `(task_id, output)`.
fn parse_task_completion(msg: &str) -> Option<(String, String)> {
    let rest = msg.strip_prefix("Task id \"")?;
    let end_quote = rest.find('"')?;
    let task_id = &rest[..end_quote];
    let after_id = &rest[end_quote + 1..];
    let output = after_id
        .strip_prefix("\" finished with result:")
        .or_else(|| after_id.strip_prefix(" finished with result:"))?
        .trim_start_matches(['\r', '\n']);
    Some((task_id.to_string(), output.to_string()))
}

#[allow(clippy::too_many_arguments)]
fn extract_entry(
    entry: &Value,
    source_path: &Path,
    targets: &HashSet<Target>,
    session_id: &str,
    is_subagent: bool,
    keep_raw: bool,
    state: &mut ExtractState,
    out: &mut Vec<ExtractedContent>,
) {
    let kind = entry["type"].as_str().unwrap_or("");
    let timestamp = entry["created_at"].as_str().unwrap_or("");
    let raw =
        |target: &Target| keep_raw.then(|| normalized_raw(entry, target, session_id, timestamp));

    match kind {
        "USER_INPUT" => {
            // A new user turn resets any unfulfilled pending tool calls (e.g. cancelled runs).
            state.pending_calls.clear();
            let content = entry["content"].as_str().unwrap_or("");
            let target = if is_subagent {
                Target::SubagentPrompt
            } else {
                Target::User
            };
            if targets.contains(&target) {
                let text = extract_user_text(content);
                if !text.is_empty() {
                    out.push(extracted(
                        target.clone(),
                        text,
                        None,
                        timestamp,
                        session_id,
                        raw(&target),
                    ));
                }
            }
            if targets.contains(&Target::Mode) {
                if let Some(settings) = extract_xml_tag(content, "USER_SETTINGS_CHANGE") {
                    out.push(extracted(
                        Target::Mode,
                        settings,
                        None,
                        timestamp,
                        session_id,
                        raw(&Target::Mode),
                    ));
                }
            }
        }
        "PLANNER_RESPONSE" => {
            if let Some(thinking) = entry["thinking"].as_str() {
                let trimmed = thinking.trim();
                if !trimmed.is_empty() && targets.contains(&Target::Thinking) {
                    out.push(extracted(
                        Target::Thinking,
                        trimmed.to_string(),
                        None,
                        timestamp,
                        session_id,
                        raw(&Target::Thinking),
                    ));
                }
            }

            if let Some(content) = entry["content"].as_str() {
                if !content.is_empty() && targets.contains(&Target::Assistant) {
                    out.push(extracted(
                        Target::Assistant,
                        content.to_string(),
                        None,
                        timestamp,
                        session_id,
                        raw(&Target::Assistant),
                    ));
                }
            }

            if let Some(tool_calls) = entry["tool_calls"].as_array() {
                if !tool_calls.is_empty() {
                    // Any pending calls from a previous planner turn that never received
                    // a GENERIC response (e.g. interrupted turn) should not shift alignment.
                    state.pending_calls.clear();
                }
                for tc in tool_calls {
                    let name = tc["name"].as_str().unwrap_or("unknown").to_string();
                    let compact = source_path
                        .file_name()
                        .is_some_and(|name| name == "transcript.jsonl");
                    let args = normalize_args(&tc["args"], compact);
                    let shell = is_shell_tool(&name);
                    state.pending_calls.push_back(CallInfo {
                        name: name.clone(),
                        shell,
                    });

                    if targets.contains(&Target::ToolUse) {
                        let mut record = extracted(
                            Target::ToolUse,
                            format_object_fields(&args),
                            Some(name.clone()),
                            timestamp,
                            session_id,
                            raw(&Target::ToolUse),
                        );
                        record.edit_diff = edit_diff(&name, &args);
                        out.push(record);
                    }

                    if shell && targets.contains(&Target::BashCommand) {
                        if let Some(cmd) =
                            arg_string(&args, &["CommandLine", "command", "cmd", "script"])
                        {
                            out.push(extracted(
                                Target::BashCommand,
                                cmd.to_string(),
                                Some(name.clone()),
                                timestamp,
                                session_id,
                                raw(&Target::BashCommand),
                            ));
                        }
                    }

                    if name == "update_steps" && targets.contains(&Target::Progress) {
                        let checklist = format_update_steps(&args);
                        if !checklist.is_empty() {
                            out.push(extracted(
                                Target::Progress,
                                checklist,
                                Some("plan".to_string()),
                                timestamp,
                                session_id,
                                raw(&Target::Progress),
                            ));
                        }
                    }
                }
            }
        }
        "GENERIC" => {
            let call = state.pending_calls.pop_front();
            let raw_content = entry["content"].as_str().unwrap_or("");
            let stripped = strip_generic_timestamps(raw_content).trim();
            let error = entry["error"].as_str().unwrap_or("").trim();
            let text = if !stripped.is_empty() {
                stripped.to_string()
            } else {
                error.to_string()
            };

            if let Some(task_id) = extract_background_task_id(&text) {
                let info = call.clone().unwrap_or(CallInfo {
                    name: "background_task".to_string(),
                    shell: false,
                });
                state.background_tasks.insert(task_id, info);
            }

            let is_shell = call.as_ref().map(|c| c.shell).unwrap_or(false);
            let tool_name = call.map(|c| c.name);
            let target = if is_shell {
                Target::BashOutput
            } else {
                Target::ToolResult
            };
            if targets.contains(&target) && !text.is_empty() {
                out.push(extracted(
                    target.clone(),
                    text,
                    tool_name,
                    timestamp,
                    session_id,
                    raw(&target),
                ));
            }
        }
        "SYSTEM_MESSAGE" => {
            let raw_content = entry["content"].as_str().unwrap_or("");
            let (sender, msg) = parse_system_message(raw_content);
            if msg.is_empty() {
                return;
            }
            if let Some((task_id, output)) = parse_task_completion(&msg) {
                let info = state.background_tasks.get(&task_id).cloned();
                let is_shell = info.as_ref().map(|c| c.shell).unwrap_or(false)
                    || output.contains("Command exited with code ")
                    || output.contains("Command output:");
                let result_target = if is_shell {
                    Target::BashOutput
                } else {
                    Target::ToolResult
                };
                let tool_name = info
                    .map(|c| c.name)
                    .or_else(|| Some("background_task".to_string()));
                if targets.contains(&result_target) && !output.is_empty() {
                    out.push(extracted(
                        result_target.clone(),
                        output,
                        tool_name,
                        timestamp,
                        session_id,
                        raw(&result_target),
                    ));
                }
                if targets.contains(&Target::System) {
                    out.push(extracted(
                        Target::System,
                        msg,
                        Some("task_completed".to_string()),
                        timestamp,
                        session_id,
                        raw(&Target::System),
                    ));
                }
            } else if targets.contains(&Target::System) {
                let subtype = match sender.as_deref() {
                    Some("system") => "notice",
                    Some(_) => "message",
                    None => "system_message",
                };
                out.push(extracted(
                    Target::System,
                    msg,
                    Some(subtype.to_string()),
                    timestamp,
                    session_id,
                    raw(&Target::System),
                ));
            }
        }
        "CHECKPOINT" | "COMPACT_SUMMARY" | "SUMMARY" => {
            if targets.contains(&Target::CompactSummary) {
                let text = entry["content"]
                    .as_str()
                    .or_else(|| entry["summary"].as_str())
                    .unwrap_or("")
                    .trim();
                if !text.is_empty() {
                    out.push(extracted(
                        Target::CompactSummary,
                        text.to_string(),
                        None,
                        timestamp,
                        session_id,
                        raw(&Target::CompactSummary),
                    ));
                }
            }
        }
        _ => {
            let warning_key = if kind.is_empty() { "<missing>" } else { kind };
            if state.warned_record_types.insert(warning_key.to_string()) {
                let serialized = entry.to_string();
                let preview: String = serialized.chars().take(120).collect();
                let ellipsis = if serialized.chars().count() > 120 {
                    "..."
                } else {
                    ""
                };
                eprintln!(
                    "warning: {}: skipping unrecognized agy transcript record '{}': {}{}",
                    source_path.display(),
                    warning_key,
                    preview,
                    ellipsis
                );
            }
        }
    }
}

fn push_summary_record(
    target: Target,
    item_type: &str,
    text: &str,
    timestamp: &str,
    session_id: &str,
    keep_raw: bool,
    out: &mut Vec<ExtractedContent>,
) {
    if text.is_empty() {
        return;
    }
    let raw = keep_raw.then(|| {
        json!({
            "sessionId": session_id,
            "timestamp": timestamp,
            "type": target.to_string(),
            "itemType": item_type,
            "value": text,
        })
    });
    out.push(extracted(
        target,
        text.to_string(),
        None,
        timestamp,
        session_id,
        raw,
    ));
}

impl Source for AgySource {
    fn name(&self) -> &'static str {
        AGY
    }

    fn discover_projects(&self) -> Vec<ProjectInfo> {
        let mut grouped: HashMap<String, (usize, SystemTime)> = HashMap::new();
        for session in self.sessions() {
            for cwd in &session.workspaces {
                let entry = grouped.entry(cwd.clone()).or_insert((0, UNIX_EPOCH));
                entry.0 += 1;
                entry.1 = entry.1.max(session.mtime);
            }
        }
        let mut out: Vec<_> = grouped
            .into_iter()
            .map(|(cwd, (session_count, latest))| ProjectInfo {
                encoded_path: cwd.clone(),
                decoded_path: cwd.clone(),
                verified: Path::new(&cwd).exists(),
                session_count,
                latest_mtime: Some(latest),
                account: None,
                backend: AGY,
            })
            .collect();
        out.sort_by_key(|project| std::cmp::Reverse(project.latest_mtime));
        out
    }

    fn discover_sessions(&self, project_path: &str) -> Vec<SessionFile> {
        let mut paths: HashSet<String> = get_worktree_paths(project_path).into_iter().collect();
        paths.insert(project_path.to_string());
        let mut out: Vec<_> = self
            .sessions()
            .iter()
            .filter(|session| session.workspaces.iter().any(|ws| paths.contains(ws)))
            .map(|session| SessionFile {
                session_id: session.id.clone(),
                file_path: session.transcript_path.clone(),
                mtime: session.mtime,
                is_subagent: session.is_subagent,
                backend: AGY,
            })
            .collect();
        out.sort_by_key(|session| std::cmp::Reverse(session.mtime));
        out
    }

    fn extract_content(
        &self,
        session: &SessionFile,
        targets: &HashSet<Target>,
        keep_raw: bool,
    ) -> Vec<ExtractedContent> {
        let Ok(file) = fs::File::open(&session.file_path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut state = ExtractState::default();
        for (line_number, line) in BufReader::new(file).lines().enumerate() {
            let Ok(line) = line else {
                continue;
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(entry) => extract_entry(
                    &entry,
                    &session.file_path,
                    targets,
                    &session.session_id,
                    session.is_subagent,
                    keep_raw,
                    &mut state,
                    &mut out,
                ),
                Err(error) => eprintln!(
                    "warning: {}: line {}: {}",
                    session.file_path.display(),
                    line_number + 1,
                    error
                ),
            }
        }
        if let Some(meta) = self.meta_for(session) {
            if let Some(ref title) = meta.title {
                if targets.contains(&Target::AiTitle) {
                    push_summary_record(
                        Target::AiTitle,
                        "summary-title",
                        title,
                        &meta.last_modified_iso,
                        &session.session_id,
                        keep_raw,
                        &mut out,
                    );
                }
            }
            if let Some(ref agent_name) = meta.agent_name {
                if targets.contains(&Target::AgentName) {
                    push_summary_record(
                        Target::AgentName,
                        "summary-agent-name",
                        agent_name,
                        &meta.last_modified_iso,
                        &session.session_id,
                        keep_raw,
                        &mut out,
                    );
                }
            }
        }
        out
    }

    fn follow(
        &self,
        session: &SessionFile,
        targets: &HashSet<Target>,
        on_records: &mut dyn FnMut(&[ExtractedContent]),
    ) -> Result<(), String> {
        // Seed call & background-task correlation from the existing transcript so
        // an in-flight tool result arriving right after follow starts still knows
        // its tool name and shell classification.
        let mut state = ExtractState::default();
        if let Ok(seed) = fs::File::open(&session.file_path) {
            let none = HashSet::new();
            let mut ignored = Vec::new();
            for line in BufReader::new(seed).lines().map_while(Result::ok) {
                if let Ok(entry) = serde_json::from_str::<Value>(&line) {
                    extract_entry(
                        &entry,
                        &session.file_path,
                        &none,
                        &session.session_id,
                        session.is_subagent,
                        false,
                        &mut state,
                        &mut ignored,
                    );
                }
            }
        }

        let mut file = fs::File::open(&session.file_path).map_err(|error| error.to_string())?;
        file.seek(SeekFrom::End(0))
            .map_err(|error| error.to_string())?;
        let mut reader = BufReader::new(file);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => std::thread::sleep(Duration::from_millis(200)),
                Ok(_) => {
                    if line.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(&line) {
                        Ok(entry) => {
                            let mut out = Vec::new();
                            extract_entry(
                                &entry,
                                &session.file_path,
                                targets,
                                &session.session_id,
                                session.is_subagent,
                                false,
                                &mut state,
                                &mut out,
                            );
                            if !out.is_empty() {
                                on_records(&out);
                            }
                        }
                        Err(error) if line.ends_with('\n') => {
                            eprintln!(
                                "warning: {}: malformed appended agy record: {}",
                                session.file_path.display(),
                                error
                            );
                        }
                        Err(_) => {
                            let bytes = line.len() as i64;
                            let inner = reader.get_mut();
                            let _ = inner.seek(SeekFrom::Current(-bytes));
                            reader = BufReader::new(reader.into_inner());
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    }

    fn discover_memory_files(&self, cwd: &Path, include_subdirs: bool) -> Vec<MemoryFile> {
        let root = git_root(cwd);
        let matcher = build_gitignore(&root);
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        // 1. Global Antigravity configuration (`~/.gemini/config/` and `$AGY_HOME`).
        {
            let mut discovery = InstructionDiscovery {
                matcher: None,
                git_root: &root,
                seen: &mut seen,
                out: &mut out,
            };
            if let Some(home) = dirs::home_dir() {
                add_instruction_root(
                    &home.join(".gemini").join("config"),
                    &agy_instruction_names(),
                    &["rules"],
                    MemorySource::UserGlobal,
                    &mut discovery,
                );
            }
            add_instruction_root(
                &self.home,
                &agy_instruction_names(),
                &["rules"],
                MemorySource::UserGlobal,
                &mut discovery,
            );
        }

        // 2. Hierarchical workspace rules walking from repo root down to cwd.
        let mut chain = Vec::new();
        let mut current = Some(cwd);
        while let Some(dir) = current {
            chain.push(dir);
            if dir == root {
                break;
            }
            current = dir.parent();
        }
        chain.reverse();
        {
            let mut discovery = InstructionDiscovery {
                matcher: matcher.as_ref(),
                git_root: &root,
                seen: &mut seen,
                out: &mut out,
            };
            for dir in chain {
                add_instruction_root(
                    dir,
                    &agy_instruction_names(),
                    &AGY_PROJECT_RULE_DIRS,
                    MemorySource::Ancestor,
                    &mut discovery,
                );
            }
            if include_subdirs {
                collect_nested_instructions(cwd, &mut discovery);
            }
        }

        out
    }

    fn session_title(&self, session: &SessionFile) -> Option<String> {
        self.meta_for(session).and_then(|meta| meta.title.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_uris_with_percent_encoding_and_trailing_slash() {
        assert_eq!(
            parse_workspace_uris(r#"["file:///home/claude/my%20repo/","file:///home/claude"]"#),
            vec![
                "/home/claude/my repo".to_string(),
                "/home/claude".to_string()
            ]
        );
        assert_eq!(
            parse_workspace_uris(r#"["file://localhost/tmp/work"]"#),
            vec!["/tmp/work".to_string()]
        );
    }

    #[test]
    fn parses_go_sqlite_and_rfc3339_timestamps() {
        assert!(parse_system_time("2026-11-30 16:29:06.483563288+00:00").is_some());
        assert!(parse_system_time("2026-11-30T16:29:06Z").is_some());
    }

    #[test]
    fn extracts_user_request_and_strips_metadata_envelope() {
        let content = "<USER_REQUEST>\nhello agy\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-30.\n</ADDITIONAL_METADATA>";
        assert_eq!(extract_user_text(content), "hello agy");
        assert_eq!(extract_user_text("plain prompt"), "plain prompt");
    }

    #[test]
    fn strips_duplicated_generic_timestamps() {
        let content = "Created At: 2026-11-30T18:58:57+04:00\nCompleted At: 2026-11-30T18:58:59+04:00\nCreated At: 2026-11-30T18:58:57+04:00\nCompleted At: 2026-11-30T18:58:59+04:00\nCommand exited with code 0.\n\nCommand output:\nok";
        assert_eq!(
            strip_generic_timestamps(content),
            "Command exited with code 0.\n\nCommand output:\nok"
        );
    }

    #[test]
    fn decodes_compact_transcript_stringified_args() {
        let args = json!({
            "CommandLine": "\"ls -la /tmp\"",
            "WaitMsBeforeAsync": "5000",
            "Path": "\"/work/a.rs\"",
            "Target": "\"old\"",
            "Replacement": "\"new\""
        });
        let norm = normalize_args(&args, true);
        assert_eq!(norm["CommandLine"], "ls -la /tmp");
        let diff = edit_diff("edit_file", &norm).unwrap();
        assert_eq!(diff.file_path, "/work/a.rs");
        assert_eq!(diff.old_string, "old");
        assert_eq!(diff.new_string, "new");
    }

    #[test]
    fn extracts_planner_tools_results_diffs_and_background_tasks() {
        let targets: HashSet<Target> = [
            Target::User,
            Target::Assistant,
            Target::Thinking,
            Target::ToolUse,
            Target::ToolResult,
            Target::BashCommand,
            Target::BashOutput,
            Target::System,
            Target::Progress,
            Target::Mode,
        ]
        .into_iter()
        .collect();
        let mut state = ExtractState::default();
        let mut out = Vec::new();
        let path = Path::new("/tmp/transcript_full.jsonl");

        let entries = [
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-11-30T15:00:00Z",
                "content": "<USER_REQUEST>\nfix the build\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nModel changed\n</USER_SETTINGS_CHANGE>"
            }),
            json!({
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-30T15:00:01Z",
                "thinking": "checking cargo build",
                "tool_calls": [
                    {"name": "run_command", "args": {"CommandLine": "cargo test"}},
                    {"name": "edit_file", "args": {"Path": "/repo/src/lib.rs", "Target": "old()", "Replacement": "new()"}},
                    {"name": "update_steps", "args": {"steps": [{"status": "in_progress", "title": "Fix build"}]}}
                ]
            }),
            json!({
                "step_index": 2,
                "type": "GENERIC",
                "created_at": "2026-11-30T15:00:02Z",
                "content": "Created At: 2026-11-30T15:00:02Z\nTool is running as a background task with task id: sess-1/task-2\n"
            }),
            json!({
                "step_index": 3,
                "type": "GENERIC",
                "created_at": "2026-11-30T15:00:03Z",
                "content": "Created At: 2026-11-30T15:00:03Z\nCompleted At: 2026-11-30T15:00:03Z\nMade 1 replacement"
            }),
            json!({
                "step_index": 4,
                "type": "GENERIC",
                "created_at": "2026-11-30T15:00:04Z",
                "content": "Created At: 2026-11-30T15:00:04Z\nOK"
            }),
            json!({
                "step_index": 5,
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-11-30T15:00:05Z",
                "content": "The following is a <SYSTEM_MESSAGE>\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-30T15:00:05Z sender=sess-1/task-2 priority=MESSAGE_PRIORITY_HIGH content=Task id \"sess-1/task-2\" finished with result:\nCommand exited with code 0.\n\nCommand output:\ntest result: ok.\n</SYSTEM_MESSAGE>"
            }),
            json!({
                "step_index": 6,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-30T15:00:06Z",
                "content": "All tests pass."
            }),
        ];

        for entry in &entries {
            extract_entry(
                entry, path, &targets, "sess-1", false, true, &mut state, &mut out,
            );
        }

        assert!(out
            .iter()
            .any(|r| r.target == Target::User && r.text == "fix the build"));
        assert!(out
            .iter()
            .any(|r| r.target == Target::Mode && r.text == "Model changed"));
        assert!(out
            .iter()
            .any(|r| r.target == Target::Thinking && r.text == "checking cargo build"));
        assert!(out.iter().any(|r| r.target == Target::BashCommand
            && r.text == "cargo test"
            && r.tool_name.as_deref() == Some("run_command")));
        assert!(out.iter().any(|r| r.target == Target::ToolUse
            && r.tool_name.as_deref() == Some("edit_file")
            && r.edit_diff.is_some()));
        assert!(out.iter().any(|r| r.target == Target::Progress
            && r.tool_name.as_deref() == Some("plan")
            && r.text == "[in_progress] Fix build"));
        assert!(out.iter().any(|r| r.target == Target::ToolResult
            && r.tool_name.as_deref() == Some("edit_file")
            && r.text == "Made 1 replacement"));
        assert!(out.iter().any(|r| r.target == Target::BashOutput
            && r.tool_name.as_deref() == Some("run_command")
            && r.text.contains("test result: ok.")));
        assert!(out.iter().any(
            |r| r.target == Target::System && r.tool_name.as_deref() == Some("task_completed")
        ));
        assert!(out
            .iter()
            .any(|r| r.target == Target::Assistant && r.text == "All tests pass."));

        // Normalized JSON envelope check
        let first_raw = out[0].raw_entry.as_ref().unwrap();
        assert_eq!(first_raw["sessionId"], "sess-1");
        assert_eq!(first_raw["type"], "user");
        assert_eq!(first_raw["itemType"], "USER_INPUT");
        assert_eq!(first_raw["timestamp"], "2026-11-30T15:00:00Z");
    }
}
