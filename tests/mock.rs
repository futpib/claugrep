//! Hermetic end-to-end tests using a self-contained mock world.
//!
//! Each test builds synthetic Claude session JSONL files in a temporary HOME
//! directory and invokes the real `claugrep` binary against them.  No real
//! Claude session data is required — every test is fully deterministic.

use std::fs;
use std::io::{Read as IoRead, Write as IoWrite};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, Duration};

extern crate filetime;

// ── Mock world ────────────────────────────────────────────────────────────────

/// Owns a temporary HOME directory.  All `claugrep` commands spawned via
/// `world.cmd()` see this directory as `$HOME`.
struct MockWorld {
    home: tempfile::TempDir,
}

impl MockWorld {
    fn new() -> Self {
        MockWorld {
            home: tempfile::TempDir::new().unwrap(),
        }
    }

    /// Return a `Command` for the claugrep binary with `HOME` overridden.
    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_claugrep"));
        cmd.env("HOME", self.home.path());
        // Also set XDG_CONFIG_HOME so dirs::config_dir() uses our mock home's .config
        cmd.env("XDG_CONFIG_HOME", self.home.path().join(".config"));
        // Clear CLAUDE_CONFIG_DIR so it doesn't bleed between tests
        cmd.env_remove("CLAUDE_CONFIG_DIR");
        // Keep the other auto-detected backends inside this mock HOME too.
        cmd.env_remove("CODEX_HOME");
        cmd.env_remove("GROK_HOME");
        cmd.env_remove("AGY_HOME");
        cmd.env("XDG_DATA_HOME", self.home.path().join(".local/share"));
        cmd
    }

    /// Create a named mock project and return a handle for adding sessions.
    ///
    /// The project path `/claugrep-mock/<name>` is non-existent on the real
    /// filesystem, so `canonicalize()` falls back to the raw string — which
    /// is exactly what `resolve_project` does.
    fn project(&self, name: &str) -> MockProject {
        let project_path = format!("/claugrep-mock/{}", name);
        let encoded = project_path.replace(['/', '.'], "-");
        let session_dir = self
            .home
            .path()
            .join(".claude")
            .join("projects")
            .join(&encoded);
        fs::create_dir_all(&session_dir).unwrap();
        MockProject {
            project_path,
            session_dir,
        }
    }

    /// Create a named mock project under a claudex account.
    ///
    /// Sessions are stored at `$HOME/.config/claudex/accounts/<account>/claude/projects/<encoded>/`.
    fn account_project(&self, account: &str, name: &str) -> MockProject {
        let project_path = format!("/claugrep-mock/{}", name);
        let encoded = project_path.replace(['/', '.'], "-");
        let account_dir = self.home.path()
            .join(".config").join("claudex").join("accounts").join(account).join("claude");
        let session_dir = account_dir.join("projects").join(&encoded);
        fs::create_dir_all(&session_dir).unwrap();
        MockProject { project_path, session_dir }
    }

    /// Create a real on-disk directory under the mock HOME and return its
    /// canonicalized path. Used by `memory` tests, where `discover_memory_files`
    /// walks the actual filesystem looking for CLAUDE.md ancestors.
    fn real_project(&self, name: &str) -> PathBuf {
        let path = self.home.path().join("real-projects").join(name);
        fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    }
}

struct MockProject {
    project_path: String,
    session_dir: PathBuf,
}

impl MockProject {
    fn path(&self) -> &str {
        &self.project_path
    }

    /// Return the path where a session file would be stored.
    fn session_path(&self, id: &str) -> PathBuf {
        self.session_dir.join(format!("{}.jsonl", id))
    }

    /// Create a normal (non-subagent) session file.
    fn session(&self, id: &str) -> SessionBuilder {
        let path = self.session_dir.join(format!("{}.jsonl", id));
        SessionBuilder::new(id.to_string(), path)
    }

    /// Create a subagent session stored in `<parent_id>/subagents/agent-<name>.jsonl`.
    fn subagent_session(&self, parent_id: &str, agent_name: &str) -> SessionBuilder {
        let dir = self.session_dir.join(parent_id).join("subagents");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("agent-{}.jsonl", agent_name));
        // Also ensure the parent session file exists (even empty) so
        // discover_sessions finds the parent and loads its subagents.
        let parent_path = self.session_dir.join(format!("{}.jsonl", parent_id));
        if !parent_path.exists() {
            fs::File::create(&parent_path).unwrap();
        }
        SessionBuilder::new(parent_id.to_string(), path)
    }
}

// ── Session builder ───────────────────────────────────────────────────────────

struct SessionBuilder {
    session_id: String,
    file: fs::File,
    tool_counter: u32,
    ts_secs: u32,
}

impl SessionBuilder {
    fn new(session_id: String, path: PathBuf) -> Self {
        SessionBuilder {
            session_id,
            file: fs::File::create(path).unwrap(),
            tool_counter: 0,
            ts_secs: 0,
        }
    }

    /// Set the internal clock offset so the next timestamp starts from a given second.
    fn with_ts_offset(mut self, secs: u32) -> Self {
        self.ts_secs = secs;
        self
    }

    /// Advance the internal clock and return an ISO-8601 timestamp string.
    fn next_ts(&mut self) -> String {
        self.ts_secs += 1;
        let h = self.ts_secs / 3600;
        let m = (self.ts_secs % 3600) / 60;
        let s = self.ts_secs % 60;
        format!("2024-01-01T{:02}:{:02}:{:02}Z", h, m, s)
    }

    fn write(&mut self, v: serde_json::Value) {
        writeln!(self.file, "{}", v).unwrap();
    }

    fn user_message(mut self, text: &str) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "timestamp": ts,
            "sessionId": sid,
        }));
        self
    }

    fn assistant_message(mut self, text: &str) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
            "timestamp": ts,
            "sessionId": sid,
        }));
        self
    }

    fn thinking(mut self, text: &str) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": text}]},
            "timestamp": ts,
            "sessionId": sid,
        }));
        self
    }

    /// Write a Bash tool-use + tool-result pair (bash-command + bash-output).
    fn bash(mut self, cmd: &str, output: &str) -> Self {
        self.tool_counter += 1;
        let id = format!("toolu_{:04}", self.tool_counter);
        let ts1 = self.next_ts();
        let ts2 = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "assistant",
            "message": {"content": [{
                "type": "tool_use", "id": id, "name": "Bash",
                "input": {"command": cmd}
            }]},
            "timestamp": ts1,
            "sessionId": sid,
        }));
        let id2 = id.clone();
        self.write(serde_json::json!({
            "type": "user",
            "message": {"content": [{
                "type": "tool_result", "tool_use_id": id2, "content": output
            }]},
            "timestamp": ts2,
            "sessionId": sid,
        }));
        self
    }

    /// Write a non-Bash tool-use + tool-result pair (tool-use + tool-result).
    fn tool(mut self, name: &str, input_key: &str, input_val: &str, output: &str) -> Self {
        self.tool_counter += 1;
        let id = format!("toolu_{:04}", self.tool_counter);
        let ts1 = self.next_ts();
        let ts2 = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "assistant",
            "message": {"content": [{
                "type": "tool_use", "id": id, "name": name,
                "input": {input_key: input_val}
            }]},
            "timestamp": ts1,
            "sessionId": sid,
        }));
        let id2 = id.clone();
        self.write(serde_json::json!({
            "type": "user",
            "message": {"content": [{
                "type": "tool_result", "tool_use_id": id2, "content": output
            }]},
            "timestamp": ts2,
            "sessionId": sid,
        }));
        self
    }

    /// Write an Edit tool-use entry (file_path, old_string, new_string) + a
    /// minimal tool-result so the tool-use map is properly populated.
    fn edit(mut self, file_path: &str, old_string: &str, new_string: &str) -> Self {
        self.tool_counter += 1;
        let id = format!("toolu_{:04}", self.tool_counter);
        let ts1 = self.next_ts();
        let ts2 = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "assistant",
            "message": {"content": [{
                "type": "tool_use", "id": id, "name": "Edit",
                "input": {
                    "file_path": file_path,
                    "old_string": old_string,
                    "new_string": new_string,
                }
            }]},
            "timestamp": ts1,
            "sessionId": sid,
        }));
        let id2 = id.clone();
        self.write(serde_json::json!({
            "type": "user",
            "message": {"content": [{
                "type": "tool_result", "tool_use_id": id2, "content": ""
            }]},
            "timestamp": ts2,
            "sessionId": sid,
        }));
        self
    }

    fn compact_summary(mut self, text: &str) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "user",
            "isCompactSummary": true,
            "message": {"role": "user", "content": text},
            "timestamp": ts,
            "sessionId": sid,
        }));
        self
    }

    /// Write a system record with a subtype and optional content.
    fn system_record(mut self, subtype: &str, content: Option<&str>) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        let mut v = serde_json::json!({
            "type": "system",
            "subtype": subtype,
            "timestamp": ts,
            "sessionId": sid,
        });
        if let Some(c) = content {
            v["content"] = serde_json::json!(c);
        }
        self.write(v);
        self
    }

    /// Write a file-history-snapshot record with tracked file backups.
    fn file_history_snapshot(mut self, files: &[&str]) -> Self {
        let ts = self.next_ts();
        let mid = format!("msg-{:04}", self.ts_secs);
        let mut backups = serde_json::Map::new();
        for (i, file) in files.iter().enumerate() {
            backups.insert(file.to_string(), serde_json::json!({
                "backupFileName": format!("abcdef{}@v{}", i, i + 1),
                "version": i + 1,
                "backupTime": ts,
            }));
        }
        self.write(serde_json::json!({
            "type": "file-history-snapshot",
            "messageId": mid,
            "isSnapshotUpdate": false,
            "snapshot": {
                "messageId": mid,
                "trackedFileBackups": backups,
                "timestamp": ts,
            },
        }));
        self
    }

    /// Write a file-history-delta record for one tracked file update.
    fn file_history_delta(mut self, path: &str, backup_file_name: Option<&str>) -> Self {
        let ts = self.next_ts();
        let mid = format!("msg-{:04}", self.ts_secs);
        self.write(serde_json::json!({
            "type": "file-history-delta",
            "messageId": mid,
            "snapshotMessageId": "snapshot-0001",
            "trackingPath": path,
            "backup": {
                "backupFileName": backup_file_name,
                "version": 1,
                "backupTime": ts,
            },
            "timestamp": ts,
        }));
        self
    }

    /// Write a queue-operation record.
    fn queue_operation(mut self, operation: &str, content: Option<&str>) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        let mut v = serde_json::json!({
            "type": "queue-operation",
            "operation": operation,
            "timestamp": ts,
            "sessionId": sid,
        });
        if let Some(c) = content {
            v["content"] = serde_json::json!(c);
        }
        self.write(v);
        self
    }

    /// Write a last-prompt record.
    fn last_prompt(mut self, text: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "last-prompt",
            "lastPrompt": text,
            "sessionId": sid,
        }));
        self
    }

    /// Write an agent-name record.
    fn agent_name(mut self, name: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "agent-name",
            "agentName": name,
            "sessionId": sid,
        }));
        self
    }

    /// Write a custom-title record.
    fn custom_title(mut self, title: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "custom-title",
            "customTitle": title,
            "sessionId": sid,
        }));
        self
    }

    /// Write an ai-title record.
    fn ai_title(mut self, title: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "ai-title",
            "aiTitle": title,
            "sessionId": sid,
        }));
        self
    }

    /// Write a permission-mode record.
    fn permission_mode(mut self, mode: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "permission-mode",
            "permissionMode": mode,
            "sessionId": sid,
        }));
        self
    }

    /// Write a bridge-session record (local↔cloud session linkage metadata).
    fn bridge_session(mut self, bridge_session_id: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "bridge-session",
            "sessionId": sid,
            "bridgeSessionId": bridge_session_id,
            "lastSequenceNum": 0,
        }));
        self
    }

    /// Write a mode record (session input-mode telemetry).
    fn mode(mut self, mode: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "mode",
            "mode": mode,
            "sessionId": sid,
        }));
        self
    }

    /// Write an atis-latch record (opaque per-session latch token).
    fn atis_latch(mut self, atis: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "atis-latch",
            "atis": atis,
            "sessionId": sid,
        }));
        self
    }

    /// Write a cost-state record (session cost/usage rollup).
    fn cost_state(mut self, model: &str, total_cost_usd: f64) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "cost-state",
            "sessionId": sid,
            "totalCostUSD": total_cost_usd,
            "totalAPIDuration": 3615,
            "totalAPIDurationWithoutRetries": 3553,
            "totalToolDuration": 0,
            "totalLinesAdded": 0,
            "totalLinesRemoved": 0,
            "totalDuration": 158326,
            "startTime": 1789392127710i64,
            "modelUsage": {
                model: {
                    "inputTokens": 2,
                    "outputTokens": 5,
                    "thinkingTokens": 0,
                    "cacheReadInputTokens": 33341,
                    "cacheCreationInputTokens": 12329,
                    "webSearchRequests": 0,
                    "costUSD": total_cost_usd,
                }
            },
            "hasUnknownModelCost": false,
        }));
        self
    }

    /// Write an empty attachment record with the given inner type.
    /// Used for the "not warned" tests — the record has no searchable content,
    /// but should still be recognized and silently consumed.
    fn attachment(mut self, inner_type: &str) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "attachment",
            "attachment": {
                "type": inner_type,
                "addedNames": [],
                "addedLines": [],
                "removedNames": [],
            },
            "sessionId": sid,
        }));
        self
    }

    /// Write a `deferred_tools_delta` attachment with the given added/removed
    /// tool names.
    fn attachment_tools(mut self, added: &[&str], removed: &[&str]) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "attachment",
            "attachment": {
                "type": "deferred_tools_delta",
                "addedNames": added,
                "addedLines": added,
                "removedNames": removed,
            },
            "sessionId": sid,
        }));
        self
    }

    /// Write an `mcp_server_delta` attachment with the given added server
    /// names and corresponding description blocks.
    fn attachment_mcp(mut self, added: &[&str], blocks: &[&str]) -> Self {
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "attachment",
            "attachment": {
                "type": "mcp_server_delta",
                "addedNames": added,
                "addedBlocks": blocks,
                "removedNames": [],
            },
            "sessionId": sid,
        }));
        self
    }

    /// Write a user message whose content is a single image block — e.g. a
    /// pasted screenshot. Images surface as a short `[image: ...]` marker in
    /// extracted output rather than triggering an unrecognized-block warning.
    fn user_image(mut self) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{
                "type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="},
            }]},
            "timestamp": ts,
            "sessionId": sid,
        }));
        self
    }

    /// Write a user message whose content is a single document block — e.g. a
    /// PDF attached by the user. Documents surface as a short `[document: ...]`
    /// marker in extracted output rather than triggering an unrecognized-block
    /// warning.
    fn user_document(mut self) -> Self {
        let ts = self.next_ts();
        let sid = self.session_id.clone();
        self.write(serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{
                "type": "document",
                "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="},
            }]},
            "timestamp": ts,
            "sessionId": sid,
        }));
        self
    }

    /// Write a pull-request metadata record. These records have no `type`
    /// field; they're written when a session is associated with a GitHub PR.
    fn pull_request(mut self, repository: &str, number: u64) -> Self {
        let sid = self.session_id.clone();
        let url = format!("https://github.com/{}/pull/{}", repository, number);
        self.write(serde_json::json!({
            "prNumber": number,
            "prRepository": repository,
            "prUrl": url,
            "sessionId": sid,
        }));
        self
    }

    fn done(mut self) {
        self.file.flush().unwrap();
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn stdout(out: &std::process::Output) -> &str {
    std::str::from_utf8(&out.stdout).unwrap()
}

// Strip ANSI escape sequences for plain-text assertions.
fn strip_ansi(s: &str) -> String {
    let re = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    re.replace_all(s, "").to_string()
}

// ═════════════════════════════════════════════════════════════════════════════
// last subcommand
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_last_basic() {
    let world = MockWorld::new();
    let proj = world.project("alpha");
    proj.session("sess-aaa")
        .user_message("LAST_USER_HELLO")
        .assistant_message("LAST_ASST_WORLD")
        .done();

    let out = world
        .cmd()
        .args(["last", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("LAST_USER_HELLO"), "expected user message in output");
    assert!(text.contains("LAST_ASST_WORLD"), "expected assistant message in output");
}

#[test]
fn test_last_n_count() {
    let world = MockWorld::new();
    let proj = world.project("count-test");
    // Write 5 user messages; request only 2.
    let mut builder = proj.session("sess-cnt");
    for i in 0..5 {
        builder = builder.user_message(&format!("COUNT_MSG_{}", i));
    }
    builder.done();

    let out = world
        .cmd()
        .args(["last", "-n", "2", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    // Last 2 messages should be COUNT_MSG_3 and COUNT_MSG_4.
    assert!(text.contains("COUNT_MSG_3") || text.contains("COUNT_MSG_4"),
        "expected recent messages");
    assert!(!text.contains("COUNT_MSG_0"),
        "should not show early message when -n 2");
}

#[test]
fn test_last_project_scoped() {
    let world = MockWorld::new();
    let proj_a = world.project("scope-a");
    let proj_b = world.project("scope-b");
    proj_a.session("sess-a").user_message("ONLY_IN_PROJECT_A").done();
    proj_b.session("sess-b").user_message("ONLY_IN_PROJECT_B").done();

    // --project should scope to proj_a only.
    let out = world
        .cmd()
        .args(["last", "--project", proj_a.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("ONLY_IN_PROJECT_A"));
    assert!(!text.contains("ONLY_IN_PROJECT_B"),
        "scoped project should not show other project's messages");
}

#[test]
fn test_last_json_output() {
    let world = MockWorld::new();
    let proj = world.project("last-json");
    proj.session("sess-lj")
        .user_message("LAST_JSON_CONTENT")
        .done();

    let out = world
        .cmd()
        .args(["last", "--json", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "should have at least one JSONL line");
    let first: serde_json::Value = serde_json::from_str(lines[0])
        .expect("each line must be valid JSON");
    assert!(first["type"].is_string(), "raw entry should have a type field");
    assert!(first["sessionId"].is_string());
    assert!(text.contains("LAST_JSON_CONTENT"));
}

#[test]
fn test_last_missing_project_exits_nonzero() {
    let world = MockWorld::new();
    // Project exists in path string but has no sessions in mock home.
    let out = world
        .cmd()
        .args(["last", "--project", "/claugrep-mock/no-such-project"])
        .output()
        .unwrap();

    assert!(!out.status.success(), "should exit nonzero when no sessions found");
}

// ═════════════════════════════════════════════════════════════════════════════
// warning on unrecognized record types
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_warning_printed_for_unrecognized_record_type() {
    let world = MockWorld::new();
    let proj = world.project("unrecognized-record");

    // Write a raw session file with a truly unknown record type followed by a user message.
    let session_path = proj.session_dir.join("sess-ur.jsonl");
    let mut f = fs::File::create(&session_path).unwrap();
    writeln!(f, r#"{{"type":"totally_unknown","content":"something","timestamp":"2024-01-01T00:00:00Z","sessionId":"sess-ur"}}"#).unwrap();
    writeln!(f, r#"{{"type":"user","message":{{"content":"hello"}},"timestamp":"2024-01-01T00:00:01Z","sessionId":"sess-ur"}}"#).unwrap();

    let out = world.cmd()
        .args(["search", "hello", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("warning") && err.contains("skipping"),
        "stderr should warn about the unrecognized record, got: {}",
        err
    );
    // The record preview (first 120 chars) should appear in the warning.
    assert!(
        err.contains("totally_unknown"),
        "warning should include a preview of the record, got: {}",
        err
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// no spurious warnings when subagents directory is absent (issue #19)
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_no_warning_when_subagents_dir_absent() {
    let world = MockWorld::new();
    let proj = world.project("no-subagents");
    // A plain session with no subagents directory.
    proj.session("sess-ns")
        .user_message("HELLO_NO_SUBAGENTS")
        .done();

    for subcommand in &[
        vec!["last", "--project", proj.path()],
        vec!["search", "HELLO_NO_SUBAGENTS", "--project", proj.path()],
    ] {
        let out = world.cmd().args(subcommand).output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !err.contains("warning"),
            "subcommand {:?} should not print warnings when subagents dir is absent, got: {}",
            subcommand, err
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// no spurious warnings when a project directory no longer exists (worktrees)
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_no_warning_when_project_dir_missing() {
    let world = MockWorld::new();

    // Point --project at a path whose encoded project dir does not exist in
    // the mock HOME.  This exercises `discover_sessions` → `try_read_dir` on
    // a NotFound directory — it should exit cleanly with no warning.
    let out = world.cmd()
        .args(["search", "anything", "--project", "/claugrep-mock/gone-worktree"])
        .output().unwrap();
    // Exit code is non-zero (no sessions found), but stderr must not contain a warning.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.contains("warning"),
        "search should not warn about missing project dirs, got: {}",
        err
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// search — target flags (--targets / -t)
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_targets_assistant() {
    let world = MockWorld::new();
    let proj = world.project("asst-flag");
    proj.session("sess-af")
        .user_message("USER_ONLY_TEXT_AF")
        .assistant_message("ASST_UNIQUE_TEXT_AF")
        .done();

    // --targets assistant finds assistant text.
    let found = world
        .cmd()
        .args(["search", "ASST_UNIQUE_TEXT_AF", "--targets", "assistant", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"));

    // --targets user does NOT find it.
    let miss = world
        .cmd()
        .args(["search", "ASST_UNIQUE_TEXT_AF", "--targets", "user", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"));
}

#[test]
fn test_search_targets_bash_command() {
    let world = MockWorld::new();
    let proj = world.project("bash-cmd-flag");
    proj.session("sess-bc")
        .bash("BASH_CMD_UNIQUE_XYZ", "some output")
        .done();

    let out = world
        .cmd()
        .args(["search", "BASH_CMD_UNIQUE_XYZ", "-t", "bash-command", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    assert!(!strip_ansi(stdout(&out)).contains("No matches found"),
        "-t bash-command should find the command text");
}

#[test]
fn test_search_targets_bash_output() {
    let world = MockWorld::new();
    let proj = world.project("bash-out-flag");
    proj.session("sess-bo")
        .bash("ls", "BASH_OUTPUT_UNIQUE_QRS")
        .done();

    let out = world
        .cmd()
        .args(["search", "BASH_OUTPUT_UNIQUE_QRS", "-t", "bash-output", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    assert!(!strip_ansi(stdout(&out)).contains("No matches found"),
        "-t bash-output should find the command output");
}

#[test]
fn test_search_targets_tool_use() {
    let world = MockWorld::new();
    let proj = world.project("tool-use-flag");
    proj.session("sess-tu")
        .tool("Read", "file_path", "TOOL_USE_UNIQUE_PATH_ABC", "file contents")
        .done();

    let out = world
        .cmd()
        .args(["search", "TOOL_USE_UNIQUE_PATH_ABC", "--targets", "tool-use", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    assert!(!strip_ansi(stdout(&out)).contains("No matches found"),
        "--targets tool-use should find the tool input");
}

#[test]
fn test_search_targets_tool_result() {
    let world = MockWorld::new();
    let proj = world.project("tool-result-flag");
    proj.session("sess-tr")
        .tool("Read", "file_path", "/some/path", "TOOL_RESULT_UNIQUE_DEF")
        .done();

    let out = world
        .cmd()
        .args(["search", "TOOL_RESULT_UNIQUE_DEF", "-t", "tool-result", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    assert!(!strip_ansi(stdout(&out)).contains("No matches found"),
        "-t tool-result should find the tool output");
}

#[test]
fn test_search_targets_subagent_prompt() {
    let world = MockWorld::new();
    let proj = world.project("subagent-flag");
    // Parent session (regular, so its messages are "user" type).
    proj.session("parent-sess-sp").user_message("PARENT_MSG").done();
    // Subagent session — its messages become "subagent-prompt".
    proj.subagent_session("parent-sess-sp", "agent-01")
        .user_message("SUBAGENT_UNIQUE_PROMPT_GHI")
        .done();

    // -t subagent-prompt finds the subagent's user message.
    let found = world
        .cmd()
        .args(["search", "SUBAGENT_UNIQUE_PROMPT_GHI", "-t", "subagent-prompt",
               "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t subagent-prompt should find subagent messages");

    // -t user does NOT find subagent messages.
    let miss = world
        .cmd()
        .args(["search", "SUBAGENT_UNIQUE_PROMPT_GHI", "-t", "user", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "-t user should not match subagent prompts");
}

#[test]
fn test_search_targets_compact_summary() {
    let world = MockWorld::new();
    let proj = world.project("compact-flag");
    proj.session("sess-cs")
        .compact_summary("COMPACT_SUM_UNIQUE_JKL")
        .done();

    // -t compact-summary finds the summary.
    let found = world
        .cmd()
        .args(["search", "COMPACT_SUM_UNIQUE_JKL", "-t", "compact-summary",
               "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t compact-summary should find summaries");

    // -t user does NOT find compact summaries.
    let miss = world
        .cmd()
        .args(["search", "COMPACT_SUM_UNIQUE_JKL", "-t", "user", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "-t user should not match compact summaries");
}

#[test]
fn test_search_targets_all() {
    let world = MockWorld::new();
    let proj = world.project("targets-all");
    proj.session("sess-all")
        .user_message("USER_MSG_ALL_TEST")
        .assistant_message("ASST_MSG_ALL_TEST")
        .bash("BASH_CMD_ALL_TEST", "BASH_OUT_ALL_TEST")
        .compact_summary("COMPACT_ALL_TEST")
        .done();

    // -t all finds everything
    let out = world
        .cmd()
        .args(["search", "ALL_TEST", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("USER_MSG_ALL_TEST"), "-t all should find user messages");
    assert!(text.contains("ASST_MSG_ALL_TEST"), "-t all should find assistant messages");
    assert!(text.contains("BASH_CMD_ALL_TEST"), "-t all should find bash commands");
    assert!(text.contains("BASH_OUT_ALL_TEST"), "-t all should find bash output");
    assert!(text.contains("COMPACT_ALL_TEST"), "-t all should find compact summaries");
}

#[test]
fn test_search_targets_comma_separated() {
    let world = MockWorld::new();
    let proj = world.project("targets-comma");
    proj.session("sess-comma")
        .user_message("USER_COMMA_TEST")
        .assistant_message("ASST_COMMA_TEST")
        .bash("BASH_CMD_COMMA_TEST", "BASH_OUT_COMMA_TEST")
        .done();

    // -t user,assistant finds both user and assistant but not bash
    let out = world
        .cmd()
        .args(["search", "COMMA_TEST", "-t", "user,assistant", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("USER_COMMA_TEST"), "should find user messages");
    assert!(text.contains("ASST_COMMA_TEST"), "should find assistant messages");
    assert!(!text.contains("BASH_CMD_COMMA_TEST"), "should not find bash commands");
}

#[test]
fn test_search_targets_default_plus_extra() {
    // `-t default,progress` should mean "the default target set PLUS progress" —
    // i.e. comma composition works alongside the "default" / "all" shortcuts.
    let world = MockWorld::new();
    let proj = world.project("targets-default-plus");

    // Write a session with a default-covered record (user) + a progress record
    // that is normally excluded from `default`.
    proj.session("sess-dp").user_message("USER_DP_DEFAULT").done();
    let session_path = proj.session_path("sess-dp");
    let mut f = fs::OpenOptions::new().append(true).open(&session_path).unwrap();
    writeln!(
        f,
        r#"{{"type":"progress","data":{{"type":"hook_progress","hookEvent":"PreToolUse","hookName":"UNIQUE_DP_HOOK","command":"run"}},"timestamp":"2024-01-01T00:00:02Z","sessionId":"sess-dp"}}"#
    ).unwrap();
    drop(f);

    // `default` alone: finds user, misses progress
    let def_only = world
        .cmd()
        .args(["search", "DP_", "-t", "default", "--project", proj.path()])
        .output().unwrap();
    assert!(def_only.status.success());
    let def_text = strip_ansi(stdout(&def_only));
    assert!(def_text.contains("USER_DP_DEFAULT"), "default should find user messages");
    assert!(!def_text.contains("UNIQUE_DP_HOOK"),
        "default should not include progress, got: {}", def_text);

    // `default,progress`: finds both
    let combined = world
        .cmd()
        .args(["search", "DP_", "-t", "default,progress", "--project", proj.path()])
        .output().unwrap();
    assert!(combined.status.success(), "stderr: {}", String::from_utf8_lossy(&combined.stderr));
    let combined_text = strip_ansi(stdout(&combined));
    assert!(combined_text.contains("USER_DP_DEFAULT"),
        "default,progress should still include user messages");
    assert!(combined_text.contains("UNIQUE_DP_HOOK"),
        "default,progress should include progress records");
}

#[test]
fn test_dump_targets_shorthand() {
    let world = MockWorld::new();
    let proj = world.project("dump-t-short");
    proj.session("sess-dt")
        .user_message("USER_DUMP_T_SHORT")
        .assistant_message("ASST_DUMP_T_SHORT")
        .done();

    // -t user only shows user
    let out = world
        .cmd()
        .args(["dump", "0", "-t", "user", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("USER_DUMP_T_SHORT"), "-t user should show user messages");
    assert!(!text.contains("ASST_DUMP_T_SHORT"), "-t user should not show assistant messages");
}

#[test]
fn test_last_targets_shorthand() {
    let world = MockWorld::new();
    let proj = world.project("last-t-short");
    proj.session("sess-lt")
        .user_message("USER_LAST_T_SHORT")
        .assistant_message("ASST_LAST_T_SHORT")
        .done();

    // -t assistant only shows assistant
    let out = world
        .cmd()
        .args(["last", "-t", "assistant", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("ASST_LAST_T_SHORT"), "-t assistant should show assistant messages");
    assert!(!text.contains("USER_LAST_T_SHORT"), "-t assistant should not show user messages");
}

// ═════════════════════════════════════════════════════════════════════════════
// search — TYPE.SUBTYPE qualifier syntax
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_targets_subtype_system_away_summary() {
    let world = MockWorld::new();
    let proj = world.project("subtype-system");
    proj.session("sess-sub-sys")
        .system_record("away_summary", Some("RECAP_TEXT_SUB_SYS"))
        .system_record("api_error", Some("ERROR_TEXT_SUB_SYS"))
        .system_record("turn_duration", Some("TURN_TEXT_SUB_SYS"))
        .done();

    let out = world.cmd()
        .args(["search", "TEXT_SUB_SYS", "-t", "system.away_summary", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("RECAP_TEXT_SUB_SYS"), "should match away_summary");
    assert!(!text.contains("ERROR_TEXT_SUB_SYS"), "should not match api_error");
    assert!(!text.contains("TURN_TEXT_SUB_SYS"), "should not match turn_duration");
}

#[test]
fn test_search_targets_subtype_tool_use_edit() {
    let world = MockWorld::new();
    let proj = world.project("subtype-tool-use");
    proj.session("sess-sub-tu")
        .edit("/file.rs", "OLD_TEXT_SUB_TU", "NEW_TEXT_SUB_TU")
        .tool("Read", "file_path", "/path/UNIQUE_READ_SUB_TU", "")
        .done();

    // SUB_TU appears in both Edit (old_string) and Read (file_path)
    let out = world.cmd()
        .args(["search", "SUB_TU", "-t", "tool-use.Edit", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("OLD_TEXT_SUB_TU"), "should match Edit input");
    assert!(!text.contains("UNIQUE_READ_SUB_TU"), "should not match Read input");
}

#[test]
fn test_search_targets_subtype_pull_request_repo() {
    let world = MockWorld::new();
    let proj = world.project("subtype-pr");
    proj.session("sess-sub-pr-1").pull_request("futpib/wanted-repo", 11).done();
    proj.session("sess-sub-pr-2").pull_request("futpib/other-repo", 22).done();

    let out = world.cmd()
        .args(["search", "github.com", "-t", "pull-request.futpib/wanted-repo", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("futpib/wanted-repo"), "should match wanted repo");
    assert!(!text.contains("futpib/other-repo"), "should not match other repo");
}

#[test]
fn test_search_targets_subtype_multiple_same_target() {
    let world = MockWorld::new();
    let proj = world.project("subtype-multi");
    proj.session("sess-sub-multi")
        .system_record("away_summary", Some("RECAP_SUB_MULTI"))
        .system_record("api_error", Some("ERROR_SUB_MULTI"))
        .system_record("turn_duration", Some("TURN_SUB_MULTI"))
        .done();

    let out = world.cmd()
        .args(["search", "SUB_MULTI", "-t", "system.away_summary,system.api_error", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("RECAP_SUB_MULTI"), "should match away_summary");
    assert!(text.contains("ERROR_SUB_MULTI"), "should match api_error");
    assert!(!text.contains("TURN_SUB_MULTI"), "should not match turn_duration");
}

#[test]
fn test_search_targets_subtype_bare_wins() {
    let world = MockWorld::new();
    let proj = world.project("subtype-bare-wins");
    proj.session("sess-sub-bare")
        .system_record("away_summary", Some("RECAP_BARE_WINS"))
        .system_record("api_error", Some("ERROR_BARE_WINS"))
        .done();

    // Bare `system` should override the qualified `system.away_summary`.
    let out = world.cmd()
        .args(["search", "BARE_WINS", "-t", "system,system.away_summary", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("RECAP_BARE_WINS"), "bare system should match recap");
    assert!(text.contains("ERROR_BARE_WINS"), "bare system should match api_error too");
}

#[test]
fn test_search_targets_subtype_bare_wins_via_all() {
    let world = MockWorld::new();
    let proj = world.project("subtype-bare-via-all");
    proj.session("sess-sub-all")
        .system_record("away_summary", Some("RECAP_VIA_ALL"))
        .system_record("api_error", Some("ERROR_VIA_ALL"))
        .done();

    // `all` includes bare system, which beats the qualifier.
    let out = world.cmd()
        .args(["search", "VIA_ALL", "-t", "all,system.away_summary", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("RECAP_VIA_ALL"), "all should match recap");
    assert!(text.contains("ERROR_VIA_ALL"), "all should still match api_error");
}

#[test]
fn test_search_targets_subtype_unknown_value_no_match() {
    let world = MockWorld::new();
    let proj = world.project("subtype-unknown-value");
    proj.session("sess-sub-unk")
        .system_record("away_summary", Some("RECAP_UNK_VAL"))
        .done();

    // Unknown subtype value: silent, just no match.
    let out = world.cmd()
        .args(["search", "UNK_VAL", "-t", "system.totally_made_up", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(!text.contains("RECAP_UNK_VAL"), "unknown subtype should not match anything");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("warning"), "unknown subtype should not warn, got stderr: {}", stderr);
}

#[test]
fn test_search_default_includes_away_summary_but_not_other_system_subtypes() {
    let world = MockWorld::new();
    let proj = world.project("default-recaps");
    proj.session("sess-def-recap")
        .system_record("away_summary", Some("RECAP_DEFAULT_INC"))
        .system_record("api_error", Some("ERROR_DEFAULT_INC"))
        .system_record("stop_hook_summary", Some("HOOK_DEFAULT_INC"))
        .done();

    // Default targets (no -t flag) should find the recap...
    let out = world.cmd()
        .args(["search", "DEFAULT_INC", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("RECAP_DEFAULT_INC"),
        "default should match away_summary, got: {}", text);
    assert!(!text.contains("ERROR_DEFAULT_INC"),
        "default should NOT match api_error, got: {}", text);
    assert!(!text.contains("HOOK_DEFAULT_INC"),
        "default should NOT match stop_hook_summary, got: {}", text);
}

#[test]
fn test_search_default_plus_bare_system_disables_subtype_filter() {
    // Adding bare `system` to defaults should pull in ALL system subtypes,
    // overriding the implicit away_summary filter.
    let world = MockWorld::new();
    let proj = world.project("default-plus-bare-sys");
    proj.session("sess-def-bare")
        .system_record("away_summary", Some("RECAP_DEF_BARE"))
        .system_record("api_error", Some("ERROR_DEF_BARE"))
        .done();

    let out = world.cmd()
        .args(["search", "DEF_BARE", "-t", "default,system", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("RECAP_DEF_BARE"), "should match recap");
    assert!(text.contains("ERROR_DEF_BARE"), "bare system should expand the implicit filter");
}

#[test]
fn test_search_targets_unknown_type_is_fatal() {
    // A completely unknown TYPE (typo) should exit nonzero with an error,
    // not silently warn-and-fall-back.
    let world = MockWorld::new();
    let proj = world.project("targets-unknown");
    proj.session("sess-tu").user_message("BODY_TU").done();

    let out = world.cmd()
        .args(["search", "BODY_TU", "-t", "tool-uses", "--project", proj.path()])
        .output().unwrap();
    assert!(!out.status.success(), "unknown -t TYPE should not succeed");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("error:") && err.contains("tool-uses"),
        "stderr should report unknown target type, got: {}", err);
}

#[test]
fn test_search_targets_subtype_on_typeless_target_warns_keeps_bare() {
    let world = MockWorld::new();
    let proj = world.project("subtype-typeless");
    proj.session("sess-sub-typeless")
        .user_message("USER_TYPELESS_QUAL")
        .done();

    // `user` doesn't have subtypes — qualifier is dropped with a warning.
    let out = world.cmd()
        .args(["search", "TYPELESS_QUAL", "-t", "user.foo", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("USER_TYPELESS_QUAL"), "bare user should still match");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("does not have subtypes"),
        "should warn about typeless qualifier, got stderr: {}", stderr);
}

// ═════════════════════════════════════════════════════════════════════════════
// search — other untested flags
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_session_flag_scopes_to_one_session() {
    let world = MockWorld::new();
    let proj = world.project("session-scope");
    proj.session("aaaa1111-0000-0000-0000-000000000000")
        .user_message("ONLY_IN_SESSION_AAAA")
        .done();
    proj.session("bbbb2222-0000-0000-0000-000000000000")
        .user_message("ONLY_IN_SESSION_BBBB")
        .done();

    // Scoped to "aaaa" prefix: finds AAAA text, not BBBB.
    let out_aaaa = world
        .cmd()
        .args(["search", "ONLY_IN_SESSION", "-t", "user",
               "--session", "aaaa", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out_aaaa.status.success());
    let text_aaaa = strip_ansi(stdout(&out_aaaa));
    assert!(text_aaaa.contains("ONLY_IN_SESSION_AAAA"));
    assert!(!text_aaaa.contains("ONLY_IN_SESSION_BBBB"),
        "--session should restrict to matching session only");
}

#[test]
fn test_search_before_context() {
    let world = MockWorld::new();
    let proj = world.project("before-ctx");
    // Multi-line user message: the parser extracts the whole text as one block.
    // find_matches splits on '\n', so context works within the text.
    proj.session("sess-bctx")
        .user_message("line_alpha\nline_beta\nTARGET_LINE_BCTX\nline_delta")
        .done();

    let no_ctx = world
        .cmd()
        .args(["search", "TARGET_LINE_BCTX", "-t", "user", "--project", proj.path()])
        .output()
        .unwrap();
    let with_b = world
        .cmd()
        .args(["search", "TARGET_LINE_BCTX", "-t", "user", "-B", "1", "--project", proj.path()])
        .output()
        .unwrap();

    let lines_no_ctx = strip_ansi(stdout(&no_ctx)).lines().count();
    let lines_with_b = strip_ansi(stdout(&with_b)).lines().count();
    assert!(lines_with_b >= lines_no_ctx,
        "-B 1 should produce at least as many lines as no context");
    assert!(strip_ansi(stdout(&with_b)).contains("line_beta"),
        "-B 1 should show the line before the match");
}

#[test]
fn test_search_after_context() {
    let world = MockWorld::new();
    let proj = world.project("after-ctx");
    proj.session("sess-actx")
        .user_message("line_one\nTARGET_LINE_ACTX\nline_three\nline_four")
        .done();

    let no_ctx = world
        .cmd()
        .args(["search", "TARGET_LINE_ACTX", "-t", "user", "--project", proj.path()])
        .output()
        .unwrap();
    let with_a = world
        .cmd()
        .args(["search", "TARGET_LINE_ACTX", "-t", "user", "-A", "1", "--project", proj.path()])
        .output()
        .unwrap();

    let lines_no_ctx = strip_ansi(stdout(&no_ctx)).lines().count();
    let lines_with_a = strip_ansi(stdout(&with_a)).lines().count();
    assert!(lines_with_a >= lines_no_ctx,
        "-A 1 should produce at least as many lines as no context");
    assert!(strip_ansi(stdout(&with_a)).contains("line_three"),
        "-A 1 should show the line after the match");
}

#[test]
fn test_search_max_line_width_unlimited() {
    let world = MockWorld::new();
    let proj = world.project("line-width");
    // Build a 300-char message: search term at the start, unique tail at the end.
    let tail = "UNIQUE_TAIL_MNO";
    let padding = "x".repeat(300 - "LINEWIDTH_SEARCH ".len() - tail.len());
    let long_msg = format!("LINEWIDTH_SEARCH {}{}", padding, tail);
    assert!(long_msg.len() > 200);

    proj.session("sess-lw").user_message(&long_msg).done();

    // Default max_line_width=200: tail should be truncated away.
    let default_out = world
        .cmd()
        .args(["search", "LINEWIDTH_SEARCH", "-t", "user", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(default_out.status.success());
    let default_text = strip_ansi(stdout(&default_out));
    assert!(!default_text.contains(tail),
        "default max-line-width should truncate the tail");

    // --max-line-width 0: full line visible.
    let unlimited_out = world
        .cmd()
        .args(["search", "LINEWIDTH_SEARCH", "-t", "user",
               "--max-line-width", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(unlimited_out.status.success());
    let unlimited_text = strip_ansi(stdout(&unlimited_out));
    assert!(unlimited_text.contains(tail),
        "--max-line-width 0 should show the full line including tail");
}

#[test]
fn test_search_missing_project_exits_nonzero() {
    let world = MockWorld::new();
    let out = world
        .cmd()
        .args(["search", "anything", "--project", "/claugrep-mock/no-such-project"])
        .output()
        .unwrap();
    assert!(!out.status.success(),
        "search with no sessions should exit nonzero");
}

// ═════════════════════════════════════════════════════════════════════════════
// --max-results limit hint in summary
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_summary_shows_limit_hint_when_max_results_hit() {
    // Create more messages than the limit so the limit is definitely hit.
    let world = MockWorld::new();
    let proj = world.project("max-results-hint");
    let mut s = proj.session("sess-mr");
    for i in 0..5 {
        s = s.user_message(&format!("LIMIT_MATCH_{}", i));
    }
    s.done();

    // Request only 3 results — limit will be hit.
    let out = world.cmd()
        .args(["search", "LIMIT_MATCH", "--max-results", "3", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let err = strip_ansi(stderr(&out));
    assert!(
        err.contains("--max-results") || err.contains("limit"),
        "stderr should mention the limit when it is hit, got: {}",
        err
    );
}

#[test]
fn test_summary_no_limit_hint_when_fewer_results_than_max() {
    // Only 2 messages, limit is 5 — limit is NOT hit.
    let world = MockWorld::new();
    let proj = world.project("max-results-no-hint");
    proj.session("sess-mrn")
        .user_message("UNDER_LIMIT_MATCH_0")
        .user_message("UNDER_LIMIT_MATCH_1")
        .done();

    let out = world.cmd()
        .args(["search", "UNDER_LIMIT_MATCH", "--max-results", "5", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let err = strip_ansi(stderr(&out));
    assert!(
        !err.contains("--max-results"),
        "stderr should NOT mention --max-results when limit was not hit, got: {}",
        err
    );
}

#[test]
fn test_max_results_warns_on_irrelevant_subcommand() {
    // last/tail/dump/projects/sessions do not honor --max-results;
    // setting it should produce a warning so the user knows.
    let world = MockWorld::new();
    let proj = world.project("max-results-warn");
    proj.session("sess-mrw").user_message("BODY_MRW").done();

    for subcmd in ["last", "sessions", "projects", "dump", "tail"] {
        let mut args: Vec<&str> = vec![subcmd, "--max-results", "5", "--project", proj.path()];
        // dump/tail accept a positional session arg with a sensible default; nothing else is required.
        if subcmd == "projects" {
            // `projects` ignores --project; that's fine, the flag is still recognized.
            args = vec![subcmd, "--max-results", "5"];
        }
        let out = world.cmd().args(&args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("--max-results has no effect"),
            "subcommand '{}' should warn that --max-results is ignored, got stderr: {}",
            subcmd, err
        );
    }
}

#[test]
fn test_max_results_no_warning_when_not_set() {
    // Sanity: no warning when --max-results is not passed.
    let world = MockWorld::new();
    let proj = world.project("max-results-no-warn");
    proj.session("sess-mrnw").user_message("BODY_MRNW").done();

    let out = world.cmd()
        .args(["sessions", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.contains("--max-results has no effect"),
        "no warning expected when --max-results is not set, got: {}", err
    );
}

#[test]
fn test_search_max_results_zero_is_unlimited() {
    // With more matches than the default cap (50), --max-results 0 should
    // return all of them and suppress the limit hint.
    let world = MockWorld::new();
    let proj = world.project("max-results-unlimited");
    let mut s = proj.session("sess-mru");
    for i in 0..120 {
        s = s.user_message(&format!("UNLIMITED_MATCH_{}", i));
    }
    s.done();

    let out = world.cmd()
        .args(["search", "UNLIMITED_MATCH", "--max-results", "0", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let out_text = strip_ansi(stdout(&out));
    let hits = out_text.matches("UNLIMITED_MATCH_").count();
    assert!(hits >= 120, "expected >=120 matches with --max-results 0, got {}", hits);

    let err = strip_ansi(stderr(&out));
    assert!(
        !err.contains("Result limit reached"),
        "stderr should NOT show the limit hint with --max-results 0, got: {}",
        err
    );
}

#[test]
fn test_summary_no_limit_hint_when_exact_match_count_equals_max() {
    // Exactly 3 messages, limit is also 3 — the search finishes naturally
    // without breaking at the cap, so the hint should NOT fire.
    let world = MockWorld::new();
    let proj = world.project("max-results-exact");
    proj.session("sess-mre")
        .user_message("EXACT_MATCH_0")
        .user_message("EXACT_MATCH_1")
        .user_message("EXACT_MATCH_2")
        .done();

    let out = world.cmd()
        .args(["search", "EXACT_MATCH", "--max-results", "3", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let err = strip_ansi(stderr(&out));
    assert!(
        !err.contains("Result limit reached"),
        "stderr should NOT show the limit hint when count == max and no more matches exist, got: {}",
        err
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// -F/--fixed-strings and -E/--extended-regexp flags
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_fixed_strings_matches_literal_dot() {
    // "a.b" as a regex matches "axb", but with -F it must only match the literal "a.b".
    let world = MockWorld::new();
    let proj = world.project("fixed-strings");
    proj.session("sess-fs")
        .user_message("literal a.b here")
        .user_message("should not match axb")
        .done();

    let out = world.cmd()
        .args(["search", "a.b", "-F", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("literal a.b here"), "-F should match literal dot");
    assert!(!text.contains("should not match axb"), "-F should not match regex wildcard");
}

#[test]
fn test_search_fixed_strings_long_flag() {
    // Same as above but using --fixed-strings instead of -F.
    let world = MockWorld::new();
    let proj = world.project("fixed-strings-long");
    proj.session("sess-fsl")
        .user_message("literal a.b here")
        .user_message("should not match axb")
        .done();

    let out = world.cmd()
        .args(["search", "a.b", "--fixed-strings", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("literal a.b here"), "--fixed-strings should match literal dot");
    assert!(!text.contains("should not match axb"), "--fixed-strings should not match regex wildcard");
}

#[test]
fn test_search_extended_regexp_matches_regex_not_literal() {
    // "a.b" as -E is pure regex: matches "axb" but also "a.b".
    // Without -E the default also matches both, so this test verifies
    // that -E does NOT suppress regex matching (it still works as regex).
    let world = MockWorld::new();
    let proj = world.project("extended-regexp");
    proj.session("sess-er")
        .user_message("regex match axb here")
        .user_message("also literal a.b here")
        .done();

    let out = world.cmd()
        .args(["search", "a.b", "-E", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("regex match axb here"), "-E should match via regex wildcard");
    assert!(text.contains("also literal a.b here"), "-E should also match literal dot");
}

#[test]
fn test_search_extended_regexp_long_flag() {
    let world = MockWorld::new();
    let proj = world.project("extended-regexp-long");
    proj.session("sess-erl")
        .user_message("regex match axb here")
        .done();

    let out = world.cmd()
        .args(["search", "a.b", "--extended-regexp", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("regex match axb here"), "--extended-regexp should match via regex");
}

#[test]
fn test_search_fixed_strings_does_not_match_regex_special_chars() {
    // With -F, "^hello" is a literal string not an anchor.
    let world = MockWorld::new();
    let proj = world.project("fixed-special");
    proj.session("sess-fsp")
        .user_message("prefix ^hello suffix")   // contains literal "^hello"
        .user_message("hello at start")          // would match regex ^hello
        .done();

    let out = world.cmd()
        .args(["search", "^hello", "-F", "--project", proj.path()])
        .output().unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("prefix ^hello suffix"), "-F should match literal ^hello");
    assert!(!text.contains("hello at start"), "-F should not treat ^ as regex anchor");
}

#[test]
fn test_search_extended_regexp_only_uses_regex_no_literal_fallback() {
    // With -E, an invalid regex should fail rather than fall back to literal matching.
    // "[unclosed" is an invalid regex — without -E the literal fallback finds it;
    // with -E there is no fallback so it should exit nonzero with an error.
    let world = MockWorld::new();
    let proj = world.project("extended-no-fallback");
    proj.session("sess-enf")
        .user_message("contains [unclosed bracket")
        .done();

    let out = world.cmd()
        .args(["search", "[unclosed", "-E", "--project", proj.path()])
        .output().unwrap();

    assert!(!out.status.success(), "-E with invalid regex should exit nonzero");
}

// ═════════════════════════════════════════════════════════════════════════════
// dump subcommand
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_dump_all_sessions() {
    let world = MockWorld::new();
    let proj = world.project("dump-all");
    proj.session("sess-da1").user_message("DUMP_ALL_SESSION_ONE").done();
    proj.session("sess-da2").user_message("DUMP_ALL_SESSION_TWO").done();

    let out = world
        .cmd()
        .args(["dump", "all", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("DUMP_ALL_SESSION_ONE"), "expected session 1 content");
    assert!(text.contains("DUMP_ALL_SESSION_TWO"), "expected session 2 content");
}

#[test]
fn test_dump_uuid_prefix_positive_match() {
    let world = MockWorld::new();
    let proj = world.project("dump-prefix");
    proj.session("aaaa-prefix-sess-001").user_message("DUMP_PREFIX_AAAA_CONTENT").done();
    proj.session("bbbb-prefix-sess-002").user_message("DUMP_PREFIX_BBBB_CONTENT").done();

    let out = world
        .cmd()
        .args(["dump", "aaaa-prefix", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("DUMP_PREFIX_AAAA_CONTENT"),
        "expected session matching prefix");
    assert!(!text.contains("DUMP_PREFIX_BBBB_CONTENT"),
        "should not dump non-matching session");
}

#[test]
fn test_dump_offset_zero_latest_session() {
    let world = MockWorld::new();
    let proj = world.project("dump-offset");
    // One session is enough to verify offset 0 works without crashing.
    proj.session("sess-offset-zero")
        .user_message("DUMP_OFFSET_ZERO_TEXT")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("DUMP_OFFSET_ZERO_TEXT"),
        "dump 0 should return the session content");
}

#[test]
fn test_dump_multi_targets() {
    let world = MockWorld::new();
    let proj = world.project("dump-multi-tgt");
    proj.session("sess-mt")
        .user_message("DUMP_MT_USER_TEXT")
        .bash("DUMP_MT_BASH_CMD", "DUMP_MT_BASH_OUT")
        .done();

    // user,bash-command: user message and bash command appear; bash output does not.
    let out = world
        .cmd()
        .args(["dump", "1", "--targets", "user,bash-command", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("DUMP_MT_USER_TEXT"),   "expected user text");
    assert!(text.contains("DUMP_MT_BASH_CMD"),    "expected bash command");
    assert!(!text.contains("DUMP_MT_BASH_OUT"),   "bash output should be excluded");

    // bash-output only: neither user nor bash-command appear.
    let out2 = world
        .cmd()
        .args(["dump", "1", "--targets", "bash-output", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out2.status.success());
    let text2 = strip_ansi(stdout(&out2));
    assert!(text2.contains("DUMP_MT_BASH_OUT"),  "expected bash output");
    assert!(!text2.contains("DUMP_MT_USER_TEXT"), "user text should be excluded");
}

#[test]
fn test_dump_no_session_defaults_to_latest() {
    // Without a session argument, dump should default to the latest session (offset 0),
    // matching journalctl's behaviour of defaulting to the current boot.
    let world = MockWorld::new();
    let proj = world.project("dump-default");
    proj.session("sess-older")
        .user_message("DUMP_DEFAULT_OLDER")
        .done();
    proj.session("sess-newer")
        .user_message("DUMP_DEFAULT_NEWER")
        .done();

    // Stagger mtimes explicitly: on some filesystems sequential writes can share
    // a single mtime tick, which makes session-order resolution ambiguous.
    let now = SystemTime::now();
    set_mtime(&proj.session_path("sess-older"), now - Duration::from_secs(10));
    set_mtime(&proj.session_path("sess-newer"), now);

    let out = world
        .cmd()
        .args(["dump", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("DUMP_DEFAULT_NEWER"),
        "dump with no session arg should show the latest session");
    assert!(!text.contains("DUMP_DEFAULT_OLDER"),
        "dump with no session arg should not show older sessions");
}

#[test]
fn test_dump_broken_pipe_does_not_segfault() {
    // Reproduce: piping `claugrep dump` output to `head` causes a broken pipe.
    // Rust's default SIGPIPE handling panics, which manifests as a segfault/abort
    // instead of a clean exit. The process must exit without a signal.
    let world = MockWorld::new();
    let proj = world.project("dump-broken-pipe");
    // Write enough content that claugrep won't finish before we close the pipe.
    let mut s = proj.session("sess-bp");
    for i in 0..50 {
        s = s.user_message(&format!("BROKEN_PIPE_LINE_{}", i));
    }
    s.done();

    let mut child = world.cmd()
        .args(["dump", "--project", proj.path()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Read a few bytes then drop the pipe, simulating `head`.
    {
        let mut buf = [0u8; 64];
        let stdout = child.stdout.as_mut().unwrap();
        let _ = stdout.read(&mut buf);
        // stdout is dropped here, closing the read end of the pipe.
    }
    drop(child.stdout.take());

    let status = child.wait().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // Must not have panicked (Rust panic = exit code 101).
        assert_ne!(
            status.code(),
            Some(101),
            "process panicked on broken pipe (exit 101); should handle EPIPE gracefully"
        );
        // Must not have crashed with segfault (11) or abort (6).
        // Signal 13 (SIGPIPE) is acceptable — it means the kernel terminated the
        // process cleanly when the pipe broke, which is the desired behaviour.
        let sig = status.signal();
        assert!(
            sig.is_none() || sig == Some(13),
            "process was killed by unexpected signal {:?}",
            sig
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// projects subcommand
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_projects_lists_all_projects() {
    let world = MockWorld::new();
    // Use names without '-' so the lossy decode is perfect
    let proj_a = world.project("projalpha");
    let proj_b = world.project("projbeta");
    proj_a.session("sess-pa").user_message("hello from alpha").done();
    proj_b.session("sess-pb").user_message("hello from beta").done();

    let out = world.cmd().args(["projects"]).output().unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    assert!(text.contains("projalpha"), "expected projalpha in output");
    assert!(text.contains("projbeta"),  "expected projbeta in output");
}

#[test]
fn test_projects_shows_session_count() {
    let world = MockWorld::new();
    let proj = world.project("threecount");
    proj.session("sess-tc1").user_message("msg1").done();
    proj.session("sess-tc2").user_message("msg2").done();
    proj.session("sess-tc3").user_message("msg3").done();

    let out = world.cmd().args(["projects"]).output().unwrap();

    assert!(out.status.success());
    let text = stdout(&out);
    // The output line for this project should mention 3 sessions
    assert!(text.contains("3 session"), "expected '3 session' in output, got: {}", text);
}

#[test]
fn test_projects_json_output() {
    let world = MockWorld::new();
    let proj = world.project("jsonproj");
    proj.session("sess-jp").user_message("test content").done();

    let out = world.cmd().args(["projects", "--json"]).output().unwrap();

    assert!(out.status.success());
    let parsed: serde_json::Value = serde_json::from_str(stdout(&out))
        .expect("--json must produce valid JSON");
    let arr = parsed.as_array().expect("expected JSON array");
    assert!(!arr.is_empty());

    // Find the entry for our project
    let entry = arr.iter().find(|v| {
        v["path"].as_str().unwrap_or("").contains("jsonproj")
    }).expect("expected jsonproj entry in JSON output");

    assert!(entry["path"].is_string(),        "expected path field");
    assert!(entry["encodedPath"].is_string(),  "expected encodedPath field");
    assert!(entry["sessionCount"].is_number(), "expected sessionCount field");
    assert_eq!(entry["sessionCount"].as_u64().unwrap(), 1, "expected sessionCount == 1");
    assert!(entry["latestMtime"].is_number(),  "expected latestMtime field");
}

#[test]
fn test_projects_empty_exits_nonzero() {
    let world = MockWorld::new();
    // No projects created in mock home

    let out = world.cmd().args(["projects"]).output().unwrap();

    assert!(!out.status.success(), "should exit nonzero when no projects exist");
}

#[test]
fn test_sessions_json_output() {
    let world = MockWorld::new();
    let proj = world.project("sess-json");
    proj.session("sess-sj1").user_message("first").done();
    proj.session("sess-sj2").user_message("second").done();

    let out = world
        .cmd()
        .args(["sessions", "--json", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    let parsed: serde_json::Value = serde_json::from_str(stdout(&out))
        .expect("--json must produce valid JSON");
    let arr = parsed.as_array().expect("expected JSON array");
    assert_eq!(arr.len(), 2, "expected 2 sessions");
    let first = &arr[0];
    assert!(first["sessionId"].is_string());
    assert!(first["filePath"].is_string());
    assert!(first["mtime"].is_number());
    assert!(first["title"].is_null(), "untitled session should have a null title");
}

#[test]
fn test_projects_shows_timestamp() {
    let world = MockWorld::new();
    let proj = world.project("tscheck");
    proj.session("sess-ts").user_message("timestamped").done();

    let out = world.cmd().args(["projects"]).output().unwrap();

    assert!(out.status.success());
    let text = stdout(&out);
    // Should contain a date-like pattern (YYYY-MM-DD)
    let has_date = text.lines().any(|l| l.contains("tscheck") && l.contains('-'));
    assert!(has_date, "expected timestamp in project listing, got: {}", text);
}

#[test]
fn test_projects_encoded_path_in_json() {
    let world = MockWorld::new();
    let proj = world.project("enctest");
    proj.session("sess-enc").user_message("enc").done();

    let out = world.cmd().args(["projects", "--json"]).output().unwrap();

    assert!(out.status.success());
    let parsed: serde_json::Value = serde_json::from_str(stdout(&out)).unwrap();
    let arr = parsed.as_array().unwrap();

    let entry = arr.iter().find(|v| {
        v["encodedPath"].as_str().unwrap_or("").contains("enctest")
    }).expect("expected enctest entry");

    // encodedPath should use '-' separators (the raw stored form)
    let ep = entry["encodedPath"].as_str().unwrap();
    assert!(ep.contains('-'), "encodedPath should contain '-' separators");
    assert!(ep.contains("enctest"), "encodedPath should contain project name");
}

#[test]
fn test_projects_sessions_flag() {
    let world = MockWorld::new();
    let proj = world.project("nested");
    proj.session("sess-n1").user_message("first").done();
    proj.session("sess-n2").user_message("second").done();

    let out = world.cmd().args(["projects", "--sessions"]).output().unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    // Project line should appear
    assert!(text.contains("nested"), "expected project name in output");
    // Session IDs should appear indented
    assert!(text.contains("sess-n1"), "expected sess-n1 in output, got: {}", text);
    assert!(text.contains("sess-n2"), "expected sess-n2 in output, got: {}", text);
}

#[test]
fn test_projects_sessions_json() {
    let world = MockWorld::new();
    let proj = world.project("nestedjson");
    proj.session("sess-nj1").user_message("first").done();
    proj.session("sess-nj2").user_message("second").done();

    let out = world.cmd().args(["projects", "--json", "--sessions"]).output().unwrap();

    assert!(out.status.success());
    let parsed: serde_json::Value = serde_json::from_str(stdout(&out))
        .expect("--json must produce valid JSON");
    let arr = parsed.as_array().expect("expected JSON array");

    let entry = arr.iter().find(|v| {
        v["path"].as_str().unwrap_or("").contains("nestedjson")
    }).expect("expected nestedjson entry");

    let sessions = entry["sessions"].as_array().expect("expected sessions array");
    assert_eq!(sessions.len(), 2, "expected 2 sessions");
    assert!(sessions[0]["sessionId"].is_string());
    assert!(sessions[0]["mtime"].is_number());
}

#[test]
fn test_projects_no_unverified_label() {
    let world = MockWorld::new();
    // Mock project paths don't exist on real filesystem, so they would have been [unverified]
    let proj = world.project("fakepath");
    proj.session("sess-fp").user_message("msg").done();

    let out = world.cmd().args(["projects"]).output().unwrap();

    assert!(out.status.success());
    let text = stdout(&out);
    assert!(!text.contains("[unverified]"), "output should not contain [unverified], got: {}", text);
}

// =============================================================================
// error handling — incorrect invocations exit nonzero with clap's default output
// =============================================================================

fn stderr(out: &std::process::Output) -> &str {
    std::str::from_utf8(&out.stderr).unwrap()
}

#[test]
fn test_unknown_subcommand_exits_nonzero_with_error() {
    let world = MockWorld::new();

    let out = world.cmd().args(["foobar"]).output().unwrap();

    assert!(!out.status.success(), "unknown subcommand should exit nonzero");
    let err = strip_ansi(stderr(&out));
    assert!(err.contains("foobar"), "stderr should mention the unrecognized subcommand");
    // clap's default output should not repeat Usage/help section more than once
    let usage_count = err.matches("Usage:").count();
    assert!(usage_count <= 1, "Usage: should appear at most once, got {} times:\n{}", usage_count, err);
}

#[test]
fn test_search_missing_required_arg_shows_usage_and_exits_nonzero() {
    let world = MockWorld::new();

    // 'search' requires a PATTERN argument — omitting it is an error.
    let out = world.cmd().args(["search"]).output().unwrap();

    assert!(!out.status.success(), "missing required arg should exit nonzero");
    let err = strip_ansi(stderr(&out));
    // The error output should mention usage / the missing argument
    assert!(
        err.contains("PATTERN") || err.contains("required") || err.contains("Usage"),
        "stderr should mention missing pattern or usage, got: {}",
        err
    );
}

// =============================================================================
// truncate_line — multibyte character boundary safety
// =============================================================================

#[test]
fn test_search_truncation_does_not_panic_on_multibyte_boundary() {
    // Reproduce: byte index falls inside a multi-byte char (e.g. em dash U+2014,
    // encoded as 3 bytes 0xE2 0x80 0x94) when truncating around a match.
    // Build a line where the match keyword sits at ~byte 95 and an em-dash
    // straddles the computed start/end boundary at max_line_width=100.
    let world = MockWorld::new();
    let proj = world.project("multibyte-trunc");

    // Construct a line where the computed `start` offset lands inside an em dash
    // (U+2014, 3 UTF-8 bytes: 0xE2 0x80 0x94).
    //
    // With --max-line-width 100:
    //   match_start = 100 (KEYWORD starts at byte 100)
    //   match_len   = 7
    //   budget      = 100 - 7 = 93
    //   before      = 93 / 2 = 46
    //   start       = 100 - 46 = 54
    //
    // If byte 54 is the second byte of a 3-byte em dash the slice panics.
    // Place em dash at bytes 53..56 (i.e. 53 ASCII chars then '—').
    let prefix_ascii = "x".repeat(53); // bytes 0..53
    // em dash occupies bytes 53, 54, 55
    // then enough ASCII to reach byte 100 for KEYWORD: 100 - 56 = 44 chars
    let filler = "y".repeat(44);
    let suffix = " rest of the line goes on and on and on and on and on";
    let msg = format!("{}—{}KEYWORD{}", prefix_ascii, filler, suffix);

    proj.session("sess-mb")
        .user_message(&msg)
        .done();

    let out = world
        .cmd()
        .args([
            "search", "KEYWORD",
            "--project", proj.path(),
            "--max-line-width", "100",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "should not panic; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("KEYWORD"), "output should contain the match");
}

// =============================================================================
// claudex account and --config-dir tests
// =============================================================================

#[test]
fn test_config_dir_env_var() {
    // Sessions stored in a custom dir pointed to by CLAUDE_CONFIG_DIR should be found.
    let world = MockWorld::new();
    let custom_dir = world.home.path().join("custom-claude");
    let project_path = "/claugrep-mock/env-var-proj";
    let encoded = project_path.replace(['/', '.'], "-");
    let session_dir = custom_dir.join("projects").join(&encoded);
    fs::create_dir_all(&session_dir).unwrap();
    let mut sb = SessionBuilder::new(
        "env-var-sess".to_string(),
        session_dir.join("env-var-sess.jsonl"),
    );
    sb = sb.user_message("ENV_VAR_CONFIG_DIR_CONTENT");
    sb.done();

    let out = world
        .cmd()
        .env("CLAUDE_CONFIG_DIR", &custom_dir)
        .args(["last", "--project", project_path])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("ENV_VAR_CONFIG_DIR_CONTENT"),
        "CLAUDE_CONFIG_DIR env var should point discovery to custom dir");
}

#[test]
fn test_config_dir_flag() {
    // Sessions stored in a custom dir pointed to by --config-dir flag should be found.
    let world = MockWorld::new();
    let custom_dir = world.home.path().join("flag-claude");
    let project_path = "/claugrep-mock/flag-dir-proj";
    let encoded = project_path.replace(['/', '.'], "-");
    let session_dir = custom_dir.join("projects").join(&encoded);
    fs::create_dir_all(&session_dir).unwrap();
    let mut sb = SessionBuilder::new(
        "flag-dir-sess".to_string(),
        session_dir.join("flag-dir-sess.jsonl"),
    );
    sb = sb.user_message("FLAG_CONFIG_DIR_CONTENT");
    sb.done();

    let out = world
        .cmd()
        .args([
            "--config-dir", custom_dir.to_str().unwrap(),
            "last", "--project", project_path,
        ])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("FLAG_CONFIG_DIR_CONTENT"),
        "--config-dir flag should point discovery to the specified dir");
}

#[test]
fn test_claudex_account_auto_discover() {
    // Sessions under a claudex account dir should be found automatically by `last
    // --all-projects` (auto-discovery of accounts).
    let world = MockWorld::new();
    let proj = world.account_project("myaccount", "auto-disc");
    proj.session("auto-disc-sess")
        .user_message("CLAUDEX_AUTO_DISCOVER_CONTENT")
        .done();

    let out = world
        .cmd()
        .args(["last", "--all-projects"])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("CLAUDEX_AUTO_DISCOVER_CONTENT"),
        "sessions under claudex account should be found automatically");
}

#[test]
fn test_account_flag_filters() {
    // With --account foo, only sessions from that account should appear.
    let world = MockWorld::new();

    // Session in default ~/.claude
    let default_proj = world.project("acct-filter-default");
    default_proj.session("default-sess")
        .user_message("ACCOUNT_FILTER_DEFAULT_CONTENT")
        .done();

    // Session in claudex account "foo"
    let acct_proj = world.account_project("foo", "acct-filter-foo");
    acct_proj.session("foo-sess")
        .user_message("ACCOUNT_FILTER_FOO_CONTENT")
        .done();

    // Without --account: both should appear (use --all-projects to scope across projects)
    let out_all = world.cmd().args(["last", "--all-projects"]).output().unwrap();
    assert!(out_all.status.success(), "stderr: {}", String::from_utf8_lossy(&out_all.stderr));
    let text_all = strip_ansi(stdout(&out_all));
    assert!(text_all.contains("ACCOUNT_FILTER_DEFAULT_CONTENT"), "default sessions should appear without --account");
    assert!(text_all.contains("ACCOUNT_FILTER_FOO_CONTENT"), "account sessions should appear without --account");

    // With --account foo: only foo sessions
    let out_foo = world.cmd().args(["--account", "foo", "last", "--all-projects"]).output().unwrap();
    assert!(out_foo.status.success(), "stderr: {}", String::from_utf8_lossy(&out_foo.stderr));
    let text_foo = strip_ansi(stdout(&out_foo));
    assert!(text_foo.contains("ACCOUNT_FILTER_FOO_CONTENT"), "foo account session should appear with --account foo");
    assert!(!text_foo.contains("ACCOUNT_FILTER_DEFAULT_CONTENT"),
        "--account foo should not show default sessions");
}

#[test]
fn test_account_flag_search() {
    // search with --account should scope to that account's sessions only.
    let world = MockWorld::new();

    let default_proj = world.project("acct-search-default");
    default_proj.session("dsess")
        .user_message("ACCT_SEARCH_DEFAULT_ONLY")
        .done();

    let acct_proj = world.account_project("bar", "acct-search-bar");
    acct_proj.session("bsess")
        .user_message("ACCT_SEARCH_BAR_ONLY")
        .done();

    // Search for bar content with --account bar: should find it
    let out_found = world
        .cmd()
        .args(["--account", "bar", "search", "ACCT_SEARCH_BAR_ONLY",
               "--project", acct_proj.path()])
        .output()
        .unwrap();
    assert!(out_found.status.success(), "stderr: {}", String::from_utf8_lossy(&out_found.stderr));
    let text_found = strip_ansi(stdout(&out_found));
    assert!(text_found.contains("ACCT_SEARCH_BAR_ONLY"), "should find bar session with --account bar");

    // Search for default content with --account bar: should not find it (wrong account)
    let out_miss = world
        .cmd()
        .args(["--account", "bar", "search", "ACCT_SEARCH_DEFAULT_ONLY",
               "--project", default_proj.path()])
        .output()
        .unwrap();
    // Either exits nonzero (no sessions in that path under bar account) or finds no matches
    let text_miss = strip_ansi(stdout(&out_miss));
    assert!(!text_miss.contains("ACCT_SEARCH_DEFAULT_ONLY"),
        "--account bar should not find default sessions");
}

// ═════════════════════════════════════════════════════════════════════════════
// --after / --since date filter
// ═════════════════════════════════════════════════════════════════════════════

/// Set a file's mtime to the given SystemTime.
fn set_mtime(path: &PathBuf, t: SystemTime) {
    let ft = filetime::FileTime::from_system_time(t);
    filetime::set_file_mtime(path, ft).expect("failed to set file mtime");
}

#[test]
fn test_since_sessions_filters_old_session() {
    let world = MockWorld::new();
    let proj = world.project("since-sessions");

    // Old session: 5 days ago
    proj.session("aaaa-old").user_message("OLD_SESSION_CONTENT").done();
    let old_path = proj.session_dir.join("aaaa-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(5 * 24 * 3600));

    // Recent session: 1 hour ago (definitely after "yesterday")
    proj.session("bbbb-new").user_message("NEW_SESSION_CONTENT").done();
    // file mtime is already current (just created)

    // --after yesterday: only new session should appear in sessions list
    let out = world
        .cmd()
        .args(["--after", "yesterday", "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    assert!(text.contains("bbbb-new"), "recent session should appear");
    assert!(!text.contains("aaaa-old"), "old session should be filtered out by --after yesterday");
}

#[test]
fn test_since_alias_for_after() {
    let world = MockWorld::new();
    let proj = world.project("since-alias");

    proj.session("cccc-old").user_message("ALIAS_OLD").done();
    let old_path = proj.session_dir.join("cccc-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(5 * 24 * 3600));

    proj.session("dddd-new").user_message("ALIAS_NEW").done();

    // --since is an alias for --after
    let out = world
        .cmd()
        .args(["--since", "yesterday", "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    assert!(text.contains("dddd-new"), "recent session should appear with --since");
    assert!(!text.contains("cccc-old"), "old session should be filtered out by --since");
}

#[test]
fn test_since_search_filters_sessions() {
    let world = MockWorld::new();
    let proj = world.project("since-search");

    // Both sessions contain the same keyword, but only the new one should match after filtering
    proj.session("eeee-old").user_message("SINCE_SEARCH_KEYWORD").done();
    let old_path = proj.session_dir.join("eeee-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(5 * 24 * 3600));

    proj.session("ffff-new").user_message("SINCE_SEARCH_KEYWORD").done();

    let out = world
        .cmd()
        .args(["--after", "yesterday", "search", "SINCE_SEARCH_KEYWORD",
               "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("ffff-new"), "recent session match should appear");
    assert!(!text.contains("eeee-old"), "old session should be filtered out by --after");
}

#[test]
fn test_since_iso_date_format() {
    let world = MockWorld::new();
    let proj = world.project("since-iso");

    proj.session("gggg-old").user_message("ISO_OLD").done();
    let old_path = proj.session_dir.join("gggg-old.jsonl");
    // Set to 10 days ago
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(10 * 24 * 3600));

    proj.session("hhhh-new").user_message("ISO_NEW").done();

    // Use a date 3 days ago in ISO format: compute it
    let cutoff = {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let secs = now - 3 * 24 * 3600;
        // Format as YYYY-MM-DD
        let dt = chrono::DateTime::<chrono::Utc>::from(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs),
        );
        dt.format("%Y-%m-%d").to_string()
    };

    let out = world
        .cmd()
        .args(["--after", &cutoff, "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    assert!(text.contains("hhhh-new"), "recent session should appear with ISO date");
    assert!(!text.contains("gggg-old"), "old session (10 days ago) should be filtered out");
}

#[test]
fn test_since_no_filter_shows_all() {
    let world = MockWorld::new();
    let proj = world.project("since-nofilter");

    proj.session("iiii-old").user_message("NO_FILTER_OLD").done();
    let old_path = proj.session_dir.join("iiii-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(5 * 24 * 3600));

    proj.session("jjjj-new").user_message("NO_FILTER_NEW").done();

    // Without --after, both sessions should appear
    let out = world
        .cmd()
        .args(["sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("iiii-old"), "old session should appear without date filter");
    assert!(text.contains("jjjj-new"), "new session should appear without date filter");
}

#[test]
fn test_since_relative_days_ago() {
    let world = MockWorld::new();
    let proj = world.project("since-reldays");

    proj.session("kkkk-old").user_message("REL_DAYS_OLD").done();
    let old_path = proj.session_dir.join("kkkk-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(10 * 24 * 3600));

    proj.session("llll-new").user_message("REL_DAYS_NEW").done();

    let out = world
        .cmd()
        .args(["--after", "5 days ago", "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    assert!(text.contains("llll-new"), "recent session should appear with '5 days ago'");
    assert!(!text.contains("kkkk-old"), "10-day-old session should be filtered with '5 days ago'");
}

#[test]
fn test_since_invalid_date_exits_nonzero() {
    let world = MockWorld::new();
    let proj = world.project("since-invalid");
    proj.session("mmmm").user_message("INVALID_DATE_TEST").done();

    let out = world
        .cmd()
        .args(["--after", "not-a-date-at-all-xyz", "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(!out.status.success(), "invalid --after value should exit nonzero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot parse date") || stderr.contains("error"),
        "should print an error about the bad date");
}

// --before / --until date filter
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_before_sessions_filters_new_session() {
    let world = MockWorld::new();
    let proj = world.project("before-sessions");

    // Old session: 10 days ago
    proj.session("aaaa-old").user_message("OLD_BEFORE_CONTENT").done();
    let old_path = proj.session_dir.join("aaaa-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(10 * 24 * 3600));

    // Recent session: 1 hour ago
    proj.session("bbbb-new").user_message("NEW_BEFORE_CONTENT").done();
    // mtime is already current (just created)

    // --before yesterday: only the old session should appear (new is after yesterday)
    let out = world
        .cmd()
        .args(["--before", "yesterday", "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "should exit 0: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("aaaa-old"), "10-day-old session should appear before yesterday");
    assert!(!text.contains("bbbb-new"), "recent session should be filtered out");
}

#[test]
fn test_until_alias_for_before() {
    let world = MockWorld::new();
    let proj = world.project("until-alias");

    proj.session("cccc-old").user_message("UNTIL_ALIAS_CONTENT").done();
    let old_path = proj.session_dir.join("cccc-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(10 * 24 * 3600));

    proj.session("dddd-new").user_message("UNTIL_ALIAS_NEW").done();

    // --until should behave identically to --before
    let out = world
        .cmd()
        .args(["--until", "yesterday", "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "should exit 0: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("cccc-old"), "--until should include old session");
    assert!(!text.contains("dddd-new"), "--until should filter recent session");
}

#[test]
fn test_before_search_filters_sessions() {
    let world = MockWorld::new();
    let proj = world.project("before-search");

    // Both sessions contain the keyword; only the old one should match after filtering
    proj.session("bsrc-old").user_message("BEFORE_SEARCH_KEYWORD").done();
    let old_path = proj.session_dir.join("bsrc-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(10 * 24 * 3600));

    proj.session("bsrc-new").user_message("BEFORE_SEARCH_KEYWORD").done();

    let out = world
        .cmd()
        .args(["--before", "yesterday", "search", "BEFORE_SEARCH_KEYWORD", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "should exit 0: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("bsrc-old"), "old session should appear in matches");
    assert!(!text.contains("bsrc-new"), "new session should be filtered out by --before");
}

#[test]
fn test_before_iso_date_format() {
    let world = MockWorld::new();
    let proj = world.project("before-iso");

    // Session 20 days old
    proj.session("gggg-old").user_message("BEFORE_ISO_OLD").done();
    let old_path = proj.session_dir.join("gggg-old.jsonl");
    set_mtime(&old_path, SystemTime::now() - Duration::from_secs(20 * 24 * 3600));

    // Session 5 days old
    proj.session("hhhh-mid").user_message("BEFORE_ISO_MID").done();
    let mid_path = proj.session_dir.join("hhhh-mid.jsonl");
    set_mtime(&mid_path, SystemTime::now() - Duration::from_secs(5 * 24 * 3600));

    // Cutoff: 10 days ago as ISO date
    let cutoff = {
        let d = chrono::Utc::now() - chrono::Duration::days(10);
        d.format("%Y-%m-%d").to_string()
    };

    let out = world
        .cmd()
        .args(["--before", &cutoff, "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "should exit 0");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("gggg-old"), "20-day-old session should appear before 10-day cutoff");
    assert!(!text.contains("hhhh-mid"), "5-day-old session should be filtered out");
}

#[test]
fn test_before_and_after_combined() {
    let world = MockWorld::new();
    let proj = world.project("before-after-combined");

    // 15 days old — outside both windows
    proj.session("iiii-ancient").user_message("COMBINED_ANCIENT").done();
    let ancient_path = proj.session_dir.join("iiii-ancient.jsonl");
    set_mtime(&ancient_path, SystemTime::now() - Duration::from_secs(15 * 24 * 3600));

    // 5 days old — inside the window (after 10 days ago, before 2 days ago)
    proj.session("jjjj-mid").user_message("COMBINED_MID").done();
    let mid_path = proj.session_dir.join("jjjj-mid.jsonl");
    set_mtime(&mid_path, SystemTime::now() - Duration::from_secs(5 * 24 * 3600));

    // 1 hour old — outside window (after "2 days ago" cutoff)
    proj.session("kkkk-recent").user_message("COMBINED_RECENT").done();
    // mtime is already current

    let out = world
        .cmd()
        .args(["--after", "10 days ago", "--before", "2 days ago",
               "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "should exit 0");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("jjjj-mid"), "5-day-old session should be in window");
    assert!(!text.contains("iiii-ancient"), "15-day-old session should be filtered by --after");
    assert!(!text.contains("kkkk-recent"), "recent session should be filtered by --before");
}

#[test]
fn test_before_invalid_date_exits_nonzero() {
    let world = MockWorld::new();
    let proj = world.project("before-invalid");
    proj.session("llll").user_message("BEFORE_INVALID_TEST").done();

    let out = world
        .cmd()
        .args(["--before", "not-a-date-xyz", "sessions", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(!out.status.success(), "invalid --before value should exit nonzero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot parse date") || stderr.contains("error"),
        "should print an error about the bad date");
}

// ── Edit tool diff view (default) / --no-diff ─────────────────────────────────

#[test]
fn test_diff_shows_unified_diff_for_edit_tool() {
    let world = MockWorld::new();
    let proj = world.project("diff-basic");
    proj.session("aaaa")
        .edit("/src/main.rs", "fn old_name() {}\n", "fn new_name() {}\n")
        .done();

    // Diff is the default — no flag needed
    let out = world
        .cmd()
        .args(["search", "old_name", "-t", "tool-use", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("--- a/src/main.rs"), "should have --- header");
    assert!(text.contains("+++ b/src/main.rs"), "should have +++ header");
    assert!(text.contains("-fn old_name() {}"), "should show removed line");
    assert!(text.contains("+fn new_name() {}"), "should show added line");
}

#[test]
fn test_diff_hunk_header_present() {
    let world = MockWorld::new();
    let proj = world.project("diff-hunk");
    proj.session("bbbb")
        .edit("/foo.rs", "line1\nline2\n", "line1\nchanged\n")
        .done();

    let out = world
        .cmd()
        .args(["search", "line", "-t", "tool-use", "--project", proj.path()])
        .output()
        .unwrap();

    let text = strip_ansi(stdout(&out));
    assert!(text.contains("@@"), "diff output should contain @@ hunk header");
}

#[test]
fn test_no_diff_flag_shows_raw_format() {
    let world = MockWorld::new();
    let proj = world.project("diff-raw");
    proj.session("cccc")
        .edit("/bar.rs", "old content\n", "new content\n")
        .done();

    let out = world
        .cmd()
        .args(["search", "old_string", "-t", "tool-use", "--no-diff", "--project", proj.path()])
        .output()
        .unwrap();

    // With --no-diff, output should NOT contain unified diff markers
    let text = strip_ansi(stdout(&out));
    assert!(!text.contains("--- a/"), "--no-diff should not show unified diff header");
    assert!(!text.contains("+++ b/"), "--no-diff should not show unified diff header");
    assert!(text.contains("old_string"), "--no-diff should show raw key/value format");
}

#[test]
fn test_diff_non_edit_tool_unaffected() {
    let world = MockWorld::new();
    let proj = world.project("diff-non-edit");
    proj.session("dddd")
        .tool("Read", "file_path", "/some/file.rs", "file content here")
        .done();

    let out = world
        .cmd()
        .args(["search", "file_path", "-t", "tool-use", "--project", proj.path()])
        .output()
        .unwrap();

    // Non-Edit tool-use should still render normally (not as a diff)
    let text = strip_ansi(stdout(&out));
    assert!(!text.contains("--- a/"), "non-Edit tool should not be rendered as diff");
    assert!(text.contains("file_path"), "should still match the content");
}

#[test]
fn test_diff_file_path_in_header() {
    let world = MockWorld::new();
    let proj = world.project("diff-filepath");
    proj.session("eeee")
        .edit("/deep/nested/path/module.rs", "x = 1\n", "x = 2\n")
        .done();

    let out = world
        .cmd()
        .args(["search", "x = ", "-t", "tool-use", "--project", proj.path()])
        .output()
        .unwrap();

    let text = strip_ansi(stdout(&out));
    assert!(text.contains("/deep/nested/path/module.rs"),
        "file path should appear in diff header");
}

#[test]
fn test_diff_multiline_old_and_new_strings() {
    let world = MockWorld::new();
    let proj = world.project("diff-multiline");
    proj.session("ffff")
        .edit(
            "/lib.rs",
            "fn alpha() {\n    let x = 1;\n    x\n}\n",
            "fn alpha() {\n    let y = 2;\n    y\n}\n",
        )
        .done();

    let out = world
        .cmd()
        .args(["search", "alpha", "-t", "tool-use", "--project", proj.path()])
        .output()
        .unwrap();

    let text = strip_ansi(stdout(&out));
    // fn alpha() { is unchanged — appears as context (space prefix), not deleted/added
    assert!(text.contains(" fn alpha() {"), "fn header should appear as context line");
    assert!(!text.contains("-fn alpha() {"), "fn header should not appear as removed (it's equal)");
    assert!(!text.contains("+fn alpha() {"), "fn header should not appear as added (it's equal)");
    // changed body lines
    assert!(text.contains("-    let x = 1;"), "should show removed body line");
    assert!(text.contains("+    let y = 2;"), "should show added body line");
}

#[test]
fn test_diff_edit_tool_name_in_header() {
    let world = MockWorld::new();
    let proj = world.project("diff-toolname");
    proj.session("gggg")
        .edit("/x.rs", "old\n", "new\n")
        .done();

    let out = world
        .cmd()
        .args(["search", "old", "-t", "tool-use", "--project", proj.path()])
        .output()
        .unwrap();

    let text = strip_ansi(stdout(&out));
    assert!(text.contains("tool: Edit"), "should show tool name in header");
}

#[test]
fn test_diff_json_output_unaffected() {
    let world = MockWorld::new();
    let proj = world.project("diff-json");
    proj.session("hhhh")
        .edit("/y.rs", "before\n", "after\n")
        .done();

    // --json output prints raw JSONL records
    let out = world
        .cmd()
        .args(["search", "before", "-t", "tool-use", "--json", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success());
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "should have at least one JSONL line");
    let first: serde_json::Value = serde_json::from_str(lines[0])
        .expect("each line must be valid JSON");
    assert!(first["type"].is_string(), "raw entry should have a type field");
}

// ═════════════════════════════════════════════════════════════════════════════
// system records (#21)
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_system_record_with_content() {
    let world = MockWorld::new();
    let proj = world.project("sys-content");
    proj.session("sess-sc")
        .user_message("hello")
        .system_record("compact_boundary", Some("Conversation compacted UNIQUE_COMPACT_XYZ"))
        .done();

    // -t system finds the content
    let found = world
        .cmd()
        .args(["search", "UNIQUE_COMPACT_XYZ", "-t", "system", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t system should find system records by content");

    // default targets should NOT find system records
    let miss = world
        .cmd()
        .args(["search", "UNIQUE_COMPACT_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "system records should not appear in default targets");
}

#[test]
fn test_search_system_record_without_content() {
    let world = MockWorld::new();
    let proj = world.project("sys-nocontent");
    proj.session("sess-sn")
        .user_message("hello")
        .system_record("turn_duration", None)
        .done();

    // -t system finds records without content (by matching the subtype)
    let found = world
        .cmd()
        .args(["search", "turn_duration", "-t", "system", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t system should find system records by subtype when no content");
}

#[test]
fn test_dump_system_record() {
    let world = MockWorld::new();
    let proj = world.project("sys-dump");
    proj.session("sess-sd")
        .user_message("hello user")
        .system_record("compact_boundary", Some("Conversation compacted"))
        .system_record("turn_duration", None)
        .assistant_message("hello assistant")
        .done();

    // -t system shows system records
    let out = world
        .cmd()
        .args(["dump", "0", "-t", "system", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("compact_boundary"), "dump should show subtype");
    assert!(text.contains("Conversation compacted"), "dump should show content");
    assert!(text.contains("turn_duration"), "dump should show subtype for content-less records");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_system_not_in_default_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("sys-nowarn");
    proj.session("sess-sw")
        .user_message("hello")
        .system_record("stop_hook_summary", None)
        .done();

    // default dump should not warn about system records
    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "system records should not trigger unrecognized record warnings");
}

// ═════════════════════════════════════════════════════════════════════════════
// file-history-snapshot target
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_file_history_snapshot() {
    let world = MockWorld::new();
    let proj = world.project("fhs-search");
    proj.session("sess-fhs")
        .user_message("hello")
        .file_history_snapshot(&["src/main.rs", "src/lib.rs"])
        .done();

    // -t file-history-snapshot finds the record
    let found = world
        .cmd()
        .args(["search", "src/main.rs", "-t", "file-history-snapshot", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t file-history-snapshot should find snapshot records");

    // default targets should NOT find file-history-snapshot records
    let miss = world
        .cmd()
        .args(["search", "src/main.rs", "-t", "default", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "file-history-snapshot records should not appear in default targets");
}

#[test]
fn test_search_file_history_snapshot_via_all() {
    let world = MockWorld::new();
    let proj = world.project("fhs-all");
    proj.session("sess-fhsa")
        .user_message("hello")
        .file_history_snapshot(&["UNIQUE_FHS_FILE.rs"])
        .done();

    // -t all should include file-history-snapshot records
    let found = world
        .cmd()
        .args(["search", "UNIQUE_FHS_FILE", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include file-history-snapshot records");
}

#[test]
fn test_dump_file_history_snapshot() {
    let world = MockWorld::new();
    let proj = world.project("fhs-dump");
    proj.session("sess-fhsd")
        .user_message("hello user")
        .file_history_snapshot(&["src/parser.rs", "tests/e2e.rs"])
        .assistant_message("hello assistant")
        .done();

    // -t file-history-snapshot shows only snapshot records
    let out = world
        .cmd()
        .args(["dump", "0", "-t", "file-history-snapshot", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("src/parser.rs (v"), "dump should show tracked file paths with version");
    assert!(text.contains("tests/e2e.rs (v"), "dump should show tracked file paths with version");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_file_history_snapshot_empty_snapshot() {
    let world = MockWorld::new();
    let proj = world.project("fhs-empty");
    proj.session("sess-fhse")
        .user_message("hello")
        .file_history_snapshot(&[])
        .done();

    // Empty snapshot should still be extractable (no tracked files text)
    let out = world
        .cmd()
        .args(["dump", "0", "-t", "file-history-snapshot", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(!text.contains("hello"), "should not show user messages");
}

#[test]
fn test_file_history_snapshot_not_in_default_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("fhs-nowarn");
    proj.session("sess-fhsw")
        .user_message("hello")
        .file_history_snapshot(&["src/main.rs"])
        .done();

    // default dump should not warn about file-history-snapshot records
    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "file-history-snapshot records should not trigger unrecognized record warnings");
}

// ═════════════════════════════════════════════════════════════════════════════
// file-history-delta target
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_file_history_delta() {
    let world = MockWorld::new();
    let proj = world.project("fhd-search");
    proj.session("sess-fhd")
        .user_message("hello")
        .file_history_delta("src/UNIQUE_DELTA_FILE.rs", Some("abcdef@v1"))
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_DELTA_FILE", "-t", "file-history-delta", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t file-history-delta should find delta records");
}

#[test]
fn test_file_history_delta_via_all() {
    let world = MockWorld::new();
    let proj = world.project("fhd-all");
    proj.session("sess-fhda")
        .file_history_delta("src/UNIQUE_DELTA_ALL.rs", None)
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_DELTA_ALL", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include file-history-delta records");
}

#[test]
fn test_file_history_delta_not_in_default_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("fhd-nowarn");
    proj.session("sess-fhdw")
        .user_message("hello")
        .file_history_delta("src/main.rs", None)
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(!text.contains("src/main.rs"),
        "file-history-delta records should not appear in default targets");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "file-history-delta records should not trigger unrecognized record warnings");
}

// ═══════════════════════════════════════════════════════════════════════════
// queue-operation target
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_queue_operation_with_content() {
    let world = MockWorld::new();
    let proj = world.project("qo-content");
    proj.session("sess-qo")
        .user_message("hello")
        .queue_operation("enqueue", Some("UNIQUE_QUEUED_MSG"))
        .done();

    // -t queue-operation finds the content
    let found = world
        .cmd()
        .args(["search", "UNIQUE_QUEUED_MSG", "-t", "queue-operation", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t queue-operation should find enqueued messages by content");

    // default targets should also find queue-operation records
    let hit = world
        .cmd()
        .args(["search", "UNIQUE_QUEUED_MSG", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(!strip_ansi(stdout(&hit)).contains("No matches found"),
        "queue-operation records should appear in default targets");
}

#[test]
fn test_search_queue_operation_without_content() {
    let world = MockWorld::new();
    let proj = world.project("qo-nocontent");
    proj.session("sess-qon")
        .user_message("hello")
        .queue_operation("dequeue", None)
        .done();

    // -t queue-operation finds records without content (by matching the operation)
    let found = world
        .cmd()
        .args(["search", "dequeue", "-t", "queue-operation", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t queue-operation should find records by operation when no content");
}

#[test]
fn test_search_queue_operation_via_all() {
    let world = MockWorld::new();
    let proj = world.project("qo-all");
    proj.session("sess-qoa")
        .user_message("hello")
        .queue_operation("enqueue", Some("UNIQUE_QUEUE_ALL"))
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_QUEUE_ALL", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include queue-operation records");
}

#[test]
fn test_dump_queue_operation() {
    let world = MockWorld::new();
    let proj = world.project("qo-dump");
    proj.session("sess-qod")
        .user_message("hello user")
        .queue_operation("enqueue", Some("queued message text"))
        .queue_operation("dequeue", None)
        .assistant_message("hello assistant")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "queue-operation", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("enqueue"), "dump should show operation type");
    assert!(text.contains("queued message text"), "dump should show enqueued content");
    assert!(text.contains("dequeue"), "dump should show dequeue operation");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_queue_operation_not_in_default_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("qo-nowarn");
    proj.session("sess-qow")
        .user_message("hello")
        .queue_operation("enqueue", Some("some queued msg"))
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "queue-operation records should not trigger unrecognized record warnings");
}

// ═════════════════════════════════════════════════════════════════════════════
// last-prompt target
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_last_prompt() {
    let world = MockWorld::new();
    let proj = world.project("lp-search");
    proj.session("sess-lp")
        .user_message("hello")
        .assistant_message("hi")
        .last_prompt("UNIQUE_LAST_PROMPT_XYZ")
        .done();

    // -t last-prompt finds the record
    let found = world
        .cmd()
        .args(["search", "UNIQUE_LAST_PROMPT_XYZ", "-t", "last-prompt", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t last-prompt should find last-prompt records");

    // default targets should NOT find last-prompt records
    let miss = world
        .cmd()
        .args(["search", "UNIQUE_LAST_PROMPT_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "last-prompt records should not appear in default targets");
}

#[test]
fn test_search_last_prompt_via_all() {
    let world = MockWorld::new();
    let proj = world.project("lp-all");
    proj.session("sess-lpa")
        .user_message("hello")
        .last_prompt("UNIQUE_LP_ALL_SEARCH")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_LP_ALL_SEARCH", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include last-prompt records");
}

#[test]
fn test_dump_last_prompt() {
    let world = MockWorld::new();
    let proj = world.project("lp-dump");
    proj.session("sess-lpd")
        .user_message("hello user")
        .last_prompt("the last prompt text")
        .assistant_message("hello assistant")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "last-prompt", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("the last prompt text"), "dump should show last prompt text");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_last_prompt_not_in_default_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("lp-nowarn");
    proj.session("sess-lpw")
        .user_message("hello")
        .last_prompt("some prompt")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "last-prompt records should not trigger unrecognized record warnings");
}

// ═════════════════════════════════════════════════════════════════════════════
// agent-name target
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_agent_name() {
    let world = MockWorld::new();
    let proj = world.project("an-search");
    proj.session("sess-an")
        .user_message("hello")
        .agent_name("UNIQUE_AGENT_NAME_XYZ")
        .assistant_message("hi")
        .done();

    // -t agent-name finds the record
    let found = world
        .cmd()
        .args(["search", "UNIQUE_AGENT_NAME_XYZ", "-t", "agent-name", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t agent-name should find agent-name records");

    // default targets should NOT find agent-name records
    let miss = world
        .cmd()
        .args(["search", "UNIQUE_AGENT_NAME_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "agent-name records should not appear in default targets");
}

#[test]
fn test_search_agent_name_via_all() {
    let world = MockWorld::new();
    let proj = world.project("an-all");
    proj.session("sess-ana")
        .user_message("hello")
        .agent_name("UNIQUE_AN_ALL_SEARCH")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_AN_ALL_SEARCH", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include agent-name records");
}

#[test]
fn test_dump_agent_name() {
    let world = MockWorld::new();
    let proj = world.project("an-dump");
    proj.session("sess-and")
        .user_message("hello user")
        .agent_name("my-cool-agent")
        .assistant_message("hello assistant")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "agent-name", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("my-cool-agent"), "dump should show agent name");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_agent_name_not_in_default_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("an-nowarn");
    proj.session("sess-anw")
        .user_message("hello")
        .agent_name("some-agent")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "agent-name records should not trigger unrecognized record warnings");
}

// ═════════════════════════════════════════════════════════════════════════════
// custom-title target
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_custom_title() {
    let world = MockWorld::new();
    let proj = world.project("ct-search");
    proj.session("sess-ct")
        .user_message("hello")
        .custom_title("UNIQUE_CUSTOM_TITLE_XYZ")
        .assistant_message("hi")
        .done();

    // -t custom-title finds the record
    let found = world
        .cmd()
        .args(["search", "UNIQUE_CUSTOM_TITLE_XYZ", "-t", "custom-title", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t custom-title should find custom-title records");

    // default targets now include titles, so a plain search finds them too
    let dflt = world
        .cmd()
        .args(["search", "UNIQUE_CUSTOM_TITLE_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(dflt.status.success());
    assert!(!strip_ansi(stdout(&dflt)).contains("No matches found"),
        "custom-title records should appear in default targets");
}

#[test]
fn test_search_custom_title_via_all() {
    let world = MockWorld::new();
    let proj = world.project("ct-all");
    proj.session("sess-cta")
        .user_message("hello")
        .custom_title("UNIQUE_CT_ALL_SEARCH")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_CT_ALL_SEARCH", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include custom-title records");
}

#[test]
fn test_dump_custom_title() {
    let world = MockWorld::new();
    let proj = world.project("ct-dump");
    proj.session("sess-ctd")
        .user_message("hello user")
        .custom_title("my-custom-title")
        .assistant_message("hello assistant")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "custom-title", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("my-custom-title"), "dump should show custom title");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_custom_title_record_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("ct-nowarn");
    proj.session("sess-ctw")
        .user_message("hello")
        .custom_title("some-title")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "custom-title records should not trigger unrecognized record warnings");
}

// ═════════════════════════════════════════════════════════════════════════════
// ai-title target
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_ai_title() {
    let world = MockWorld::new();
    let proj = world.project("at-search");
    proj.session("sess-at")
        .user_message("hello")
        .ai_title("UNIQUE_AI_TITLE_XYZ")
        .assistant_message("hi")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_AI_TITLE_XYZ", "-t", "ai-title", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t ai-title should find ai-title records");

    let dflt = world
        .cmd()
        .args(["search", "UNIQUE_AI_TITLE_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(dflt.status.success());
    assert!(!strip_ansi(stdout(&dflt)).contains("No matches found"),
        "ai-title records should appear in default targets");
}

#[test]
fn test_search_ai_title_via_all() {
    let world = MockWorld::new();
    let proj = world.project("at-all");
    proj.session("sess-ata")
        .user_message("hello")
        .ai_title("UNIQUE_AT_ALL_SEARCH")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_AT_ALL_SEARCH", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include ai-title records");
}

#[test]
fn test_dump_ai_title() {
    let world = MockWorld::new();
    let proj = world.project("at-dump");
    proj.session("sess-atd")
        .user_message("hello user")
        .ai_title("my-ai-title")
        .assistant_message("hello assistant")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "ai-title", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("my-ai-title"), "dump should show ai title");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_ai_title_record_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("at-nowarn");
    proj.session("sess-atw")
        .user_message("hello")
        .ai_title("some-title")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "ai-title records should not trigger unrecognized record warnings");
}

// ═════════════════════════════════════════════════════════════════════════════
// title dedupe and the sessions title column
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_default_search_dedupes_repeated_title() {
    let world = MockWorld::new();
    let proj = world.project("ct-dedupe");
    let mut s = proj.session("sess-dedupe").user_message("hello");
    for _ in 0..5 {
        s = s.custom_title("REPEATED_TITLE_ABC");
    }
    s.done();

    let out = world
        .cmd()
        .args(["search", "REPEATED_TITLE_ABC", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    let count = text.matches("REPEATED_TITLE_ABC").count();
    assert_eq!(count, 1,
        "identical repeated title should be deduped to a single match, got {count}:\n{text}");
}

#[test]
fn test_sessions_shows_title() {
    let world = MockWorld::new();
    let proj = world.project("sess-title");
    proj.session("sess-titled")
        .user_message("hello")
        .custom_title("MY_SESSION_NAME")
        .done();

    let out = world
        .cmd()
        .args(["sessions", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("MY_SESSION_NAME"),
        "sessions listing should show the session title:\n{text}");
    assert!(text.contains("sess-titled"), "should still show the session id:\n{text}");
}

#[test]
fn test_sessions_title_prefers_custom_over_ai() {
    let world = MockWorld::new();
    let proj = world.project("sess-title-pref");
    proj.session("sess-pref")
        .user_message("hello")
        .ai_title("AI_GENERATED_NAME")
        .custom_title("USER_SET_NAME")
        .done();

    let out = world
        .cmd()
        .args(["sessions", "--project", proj.path()])
        .output()
        .unwrap();
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("USER_SET_NAME"),
        "should prefer the user-set custom title:\n{text}");
    assert!(!text.contains("AI_GENERATED_NAME"),
        "should not show the ai title when a custom title exists:\n{text}");
}

#[test]
fn test_sessions_falls_back_to_ai_title() {
    let world = MockWorld::new();
    let proj = world.project("sess-ai-title");
    proj.session("sess-ai")
        .user_message("hello")
        .ai_title("AI_ONLY_NAME")
        .done();

    let out = world
        .cmd()
        .args(["sessions", "--project", proj.path()])
        .output()
        .unwrap();
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("AI_ONLY_NAME"),
        "sessions listing should fall back to the ai title:\n{text}");
}

#[test]
fn test_sessions_json_includes_title() {
    let world = MockWorld::new();
    let proj = world.project("sess-json-title");
    proj.session("sess-jt")
        .user_message("hi")
        .custom_title("JSON_TITLE_NAME")
        .done();

    let out = world
        .cmd()
        .args(["sessions", "--json", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let parsed: serde_json::Value = serde_json::from_str(stdout(&out)).unwrap();
    let arr = parsed.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["title"].as_str(), Some("JSON_TITLE_NAME"));
}

// ═════════════════════════════════════════════════════════════════════════════
// permission-mode and attachment records are silently recognized
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_permission_mode_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("pm-nowarn");
    proj.session("sess-pmw")
        .permission_mode("bypassPermissions")
        .user_message("hello")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "permission-mode records should not trigger unrecognized record warnings, got: {}", err);
}

#[test]
fn test_bridge_session_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("bs-nowarn");
    proj.session("sess-bsw")
        .bridge_session("cse_01CgP1GYmBFp4958JrMXo395")
        .user_message("hello")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "bridge-session records should not trigger unrecognized record warnings, got: {}", err);
}

#[test]
fn test_atis_latch_and_cost_state_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("atis-cost-nowarn");
    proj.session("sess-atiscost")
        .atis_latch("5ddd0466fd524dad")
        .cost_state("claude-opus-5[1m]", 0.14)
        .user_message("hello")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "atis-latch / cost-state records should not trigger unrecognized record warnings, got: {}", err);
}

#[test]
fn test_mode_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("mode-nowarn");
    proj.session("sess-modew")
        .mode("normal")
        .user_message("hello")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "mode records should not trigger unrecognized record warnings, got: {}", err);
}

#[test]
fn test_attachment_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("att-nowarn");
    proj.session("sess-attw")
        .attachment("deferred_tools_delta")
        .attachment("mcp_server_delta")
        .user_message("hello")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "attachment records should not trigger unrecognized record warnings, got: {}", err);
}

#[test]
fn test_image_block_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("img-nowarn");
    proj.session("sess-imgw")
        .user_image()
        .user_message("UNIQUE_TEXT_AFTER_IMAGE")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("unrecognized user content block type 'image'"),
        "image content blocks should not trigger unrecognized block warnings, got: {}", err);
    // The image should surface as a searchable placeholder marker, and the
    // sibling text message must still come through untouched.
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("[image: image/png"),
        "dump should show an image placeholder marker, got: {}", text);
    assert!(text.contains("UNIQUE_TEXT_AFTER_IMAGE"),
        "text messages in the same session should still be extracted");
}

#[test]
fn test_document_block_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("doc-nowarn");
    proj.session("sess-docw")
        .user_document()
        .user_message("UNIQUE_TEXT_AFTER_DOCUMENT")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("unrecognized user content block type 'document'"),
        "document content blocks should not trigger unrecognized block warnings, got: {}", err);
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("[document: application/pdf"),
        "dump should show a document placeholder marker, got: {}", text);
    assert!(text.contains("UNIQUE_TEXT_AFTER_DOCUMENT"),
        "text messages in the same session should still be extracted");
}

#[test]
fn test_pull_request_not_warned() {
    let world = MockWorld::new();
    let proj = world.project("pr-nowarn");
    proj.session("sess-prw")
        .user_message("hello")
        .pull_request("futpib/slopd", 13)
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("warning: skipping unrecognized record"),
        "pull-request records should not trigger unrecognized record warnings, got: {}", err);
}

#[test]
fn test_search_pull_request() {
    // With -t pull-request, searching for the repo slug should find the record.
    // Default targets must NOT include pull-request records.
    let world = MockWorld::new();
    let proj = world.project("pr-search");
    proj.session("sess-prs")
        .user_message("hello")
        .pull_request("aljazceru/awesome-nostr", 643)
        .assistant_message("hi")
        .done();

    let found = world
        .cmd()
        .args(["search", "awesome-nostr", "-t", "pull-request", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t pull-request should find records by repo slug");

    let miss = world
        .cmd()
        .args(["search", "awesome-nostr", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "pull-request records should not appear in default targets");
}

#[test]
fn test_search_pull_request_via_all() {
    let world = MockWorld::new();
    let proj = world.project("pr-all");
    proj.session("sess-pra")
        .user_message("hello")
        .pull_request("futpib/attach", 2)
        .done();

    let found = world
        .cmd()
        .args(["search", "futpib/attach", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include pull-request records");
}

#[test]
fn test_dump_pull_request_shows_number_and_url() {
    let world = MockWorld::new();
    let proj = world.project("pr-dump");
    proj.session("sess-prd")
        .user_message("hello user")
        .pull_request("futpib/slopd", 11)
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "pull-request", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("futpib/slopd#11"),
        "dump should show the repo#number form, got: {}", text);
    assert!(!text.contains("hello user"),
        "only pull-request records should be shown when -t pull-request");
}

#[test]
fn test_search_permission_mode() {
    let world = MockWorld::new();
    let proj = world.project("pm-search");
    proj.session("sess-pms")
        .user_message("hello")
        .permission_mode("UNIQUE_PM_MODE_XYZ")
        .assistant_message("hi")
        .done();

    // -t permission-mode finds the record
    let found = world
        .cmd()
        .args(["search", "UNIQUE_PM_MODE_XYZ", "-t", "permission-mode", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t permission-mode should find permission-mode records");

    // default targets should NOT find permission-mode records
    let miss = world
        .cmd()
        .args(["search", "UNIQUE_PM_MODE_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "permission-mode records should not appear in default targets");
}

#[test]
fn test_search_permission_mode_via_all() {
    let world = MockWorld::new();
    let proj = world.project("pm-all");
    proj.session("sess-pma")
        .user_message("hello")
        .permission_mode("UNIQUE_PM_ALL_SEARCH")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_PM_ALL_SEARCH", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include permission-mode records");
}

#[test]
fn test_dump_permission_mode() {
    let world = MockWorld::new();
    let proj = world.project("pm-dump");
    proj.session("sess-pmd")
        .user_message("hello user")
        .permission_mode("bypassPermissions")
        .assistant_message("hello assistant")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "permission-mode", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("bypassPermissions"), "dump should show permission mode value");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

#[test]
fn test_search_mode() {
    let world = MockWorld::new();
    let proj = world.project("mode-search");
    proj.session("sess-modes")
        .user_message("hello")
        .mode("UNIQUE_MODE_XYZ")
        .assistant_message("hi")
        .done();

    // -t mode finds the record
    let found = world
        .cmd()
        .args(["search", "UNIQUE_MODE_XYZ", "-t", "mode", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t mode should find mode records");

    // default targets should NOT find mode records
    let miss = world
        .cmd()
        .args(["search", "UNIQUE_MODE_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "mode records should not appear in default targets");
}

#[test]
fn test_search_cost_state() {
    let world = MockWorld::new();
    let proj = world.project("cost-search");
    proj.session("sess-costs")
        .user_message("hello")
        .cost_state("UNIQUE_COST_MODEL_XYZ", 0.42)
        .assistant_message("hi")
        .done();

    // -t cost-state finds the record
    let found = world
        .cmd()
        .args(["search", "UNIQUE_COST_MODEL_XYZ", "-t", "cost-state", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    let text = strip_ansi(stdout(&found));
    assert!(!text.contains("No matches found"), "-t cost-state should find cost-state records");
    assert!(text.contains("cost=$0.4200"), "should render the per-model cost, got: {}", text);

    // default targets should NOT find cost-state records
    let miss = world
        .cmd()
        .args(["search", "UNIQUE_COST_MODEL_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "cost-state records should not appear in default targets");
}

#[test]
fn test_search_atis_latch() {
    let world = MockWorld::new();
    let proj = world.project("atis-search");
    proj.session("sess-atiss")
        .user_message("hello")
        .atis_latch("UNIQUE_ATIS_XYZ")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_ATIS_XYZ", "-t", "atis-latch", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t atis-latch should find atis-latch records");

    let miss = world
        .cmd()
        .args(["search", "UNIQUE_ATIS_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "atis-latch records should not appear in default targets");
}

#[test]
fn test_search_mode_via_all() {
    let world = MockWorld::new();
    let proj = world.project("mode-all");
    proj.session("sess-modea")
        .user_message("hello")
        .mode("UNIQUE_MODE_ALL_SEARCH")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_MODE_ALL_SEARCH", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include mode records");
}

#[test]
fn test_search_attachment_tool_name() {
    // A deferred_tools_delta attachment adds a distinctively named tool —
    // searching for that tool name should find the attachment record.
    let world = MockWorld::new();
    let proj = world.project("att-search-tool");
    proj.session("sess-atts")
        .user_message("hello")
        .attachment_tools(&["UNIQUE_ATT_TOOL_XYZ"], &[])
        .assistant_message("hi")
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_ATT_TOOL_XYZ", "-t", "attachment", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t attachment should find deferred_tools_delta records by tool name");

    // default targets should NOT find attachment records
    let miss = world
        .cmd()
        .args(["search", "UNIQUE_ATT_TOOL_XYZ", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(strip_ansi(stdout(&miss)).contains("No matches found"),
        "attachment records should not appear in default targets");
}

#[test]
fn test_search_attachment_mcp_block_prose() {
    // The most useful searchable content in attachment records is the
    // `addedBlocks` prose of mcp_server_delta records, which describe MCP
    // servers and their capabilities.
    let world = MockWorld::new();
    let proj = world.project("att-search-mcp");
    proj.session("sess-attmcp")
        .user_message("hello")
        .attachment_mcp(
            &["Example MCP"],
            &["## Example MCP\nUNIQUE_MCP_DESCRIPTION_PROSE for recruiting workflows"],
        )
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_MCP_DESCRIPTION_PROSE", "-t", "attachment", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t attachment should find mcp_server_delta records by addedBlocks content");
}

#[test]
fn test_search_attachment_via_all() {
    let world = MockWorld::new();
    let proj = world.project("att-all");
    proj.session("sess-atta")
        .user_message("hello")
        .attachment_tools(&["UNIQUE_ATT_ALL_NAME"], &[])
        .done();

    let found = world
        .cmd()
        .args(["search", "UNIQUE_ATT_ALL_NAME", "-t", "all", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(!strip_ansi(stdout(&found)).contains("No matches found"),
        "-t all should include attachment records");
}

#[test]
fn test_dump_attachment() {
    let world = MockWorld::new();
    let proj = world.project("att-dump");
    proj.session("sess-attd")
        .user_message("hello user")
        .attachment_tools(&["NewTool"], &["OldTool"])
        .assistant_message("hello assistant")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "-t", "attachment", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("NewTool"), "dump should show added tool name");
    assert!(text.contains("OldTool"), "dump should show removed tool name");
    assert!(!text.contains("hello user"), "should not show user messages");
    assert!(!text.contains("hello assistant"), "should not show assistant messages");
}

// ── tail tests ───────────────────────────────────────────────────────────────

#[test]
fn test_tail_shows_last_n_records() {
    let world = MockWorld::new();
    let proj = world.project("tail-basic");
    proj.session("sess-tail-1")
        .user_message("TAIL_MSG_1")
        .assistant_message("TAIL_MSG_2")
        .user_message("TAIL_MSG_3")
        .assistant_message("TAIL_MSG_4")
        .user_message("TAIL_MSG_5")
        .done();

    let out = world
        .cmd()
        .args(["tail", "-n", "2", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(!text.contains("TAIL_MSG_3"), "should not contain earlier records");
    assert!(text.contains("TAIL_MSG_4"), "should contain second-to-last record");
    assert!(text.contains("TAIL_MSG_5"), "should contain last record");
}

#[test]
fn test_tail_defaults_to_ten() {
    let world = MockWorld::new();
    let proj = world.project("tail-default");
    let mut builder = proj.session("sess-tail-def");
    for i in 1..=15 {
        builder = builder.user_message(&format!("TAIL_DEF_{}", i));
    }
    builder.done();

    let out = world
        .cmd()
        .args(["tail", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    // Messages 1-5 should be excluded (15 - 10 = 5)
    assert!(!text.contains("TAIL_DEF_5"), "should not contain 5th record");
    assert!(text.contains("TAIL_DEF_6"), "should contain 6th record (first of last 10)");
    assert!(text.contains("TAIL_DEF_15"), "should contain last record");
}

#[test]
fn test_tail_more_than_available() {
    let world = MockWorld::new();
    let proj = world.project("tail-over");
    proj.session("sess-tail-over")
        .user_message("TAIL_OVER_1")
        .assistant_message("TAIL_OVER_2")
        .done();

    let out = world
        .cmd()
        .args(["tail", "-n", "100", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("TAIL_OVER_1"), "should contain all records");
    assert!(text.contains("TAIL_OVER_2"), "should contain all records");
}

#[test]
fn test_tail_with_targets() {
    let world = MockWorld::new();
    let proj = world.project("tail-targets");
    proj.session("sess-tail-tgt")
        .user_message("TAIL_TGT_USER_1")
        .assistant_message("TAIL_TGT_ASST_1")
        .user_message("TAIL_TGT_USER_2")
        .assistant_message("TAIL_TGT_ASST_2")
        .user_message("TAIL_TGT_USER_3")
        .done();

    let out = world
        .cmd()
        .args(["tail", "-n", "2", "-t", "user", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    // Only user messages, last 2: USER_2, USER_3
    assert!(!text.contains("TAIL_TGT_USER_1"), "should not contain earlier user records");
    assert!(!text.contains("TAIL_TGT_ASST"), "should not contain assistant records");
    assert!(text.contains("TAIL_TGT_USER_2"), "should contain second-to-last user record");
    assert!(text.contains("TAIL_TGT_USER_3"), "should contain last user record");
}

#[test]
fn test_tail_specific_session() {
    let world = MockWorld::new();
    let proj = world.project("tail-session");
    proj.session("sess-tail-s1")
        .user_message("TAIL_SESS_S1_MSG")
        .done();
    proj.session("sess-tail-s2")
        .user_message("TAIL_SESS_S2_MSG")
        .done();

    let out = world
        .cmd()
        .args(["tail", "sess-tail-s1", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("TAIL_SESS_S1_MSG"), "should contain specified session content");
    assert!(!text.contains("TAIL_SESS_S2_MSG"), "should not contain other session content");
}

#[test]
fn test_tail_defaults_to_latest_session() {
    let world = MockWorld::new();
    let proj = world.project("tail-latest");
    proj.session("sess-tail-old")
        .user_message("TAIL_OLD_MSG")
        .done();
    proj.session("sess-tail-new")
        .user_message("TAIL_NEW_MSG")
        .done();

    // Ensure distinct mtimes so "latest" is deterministic
    let old_path = proj.session_path("sess-tail-old");
    let new_path = proj.session_path("sess-tail-new");
    set_mtime(&old_path, SystemTime::UNIX_EPOCH + Duration::from_secs(1000));
    set_mtime(&new_path, SystemTime::UNIX_EPOCH + Duration::from_secs(2000));

    let out = world
        .cmd()
        .args(["tail", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("TAIL_NEW_MSG"), "should show latest session");
    assert!(!text.contains("TAIL_OLD_MSG"), "should not show older session");
}

#[test]
fn test_tail_output_format_matches_dump() {
    let world = MockWorld::new();
    let proj = world.project("tail-format");
    proj.session("sess-tail-fmt")
        .user_message("TAIL_FMT_MSG")
        .bash("echo hello", "hello")
        .done();

    let out = world
        .cmd()
        .args(["tail", "-n", "100", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("[user]"), "should have [user] label");
    assert!(text.contains("[bash-command.Bash]"), "should have [bash-command.Bash] label");
    assert!(text.contains("[bash-output.Bash]"), "should have [bash-output.Bash] label");
}

#[test]
fn test_tail_sorts_by_timestamp_across_subagents() {
    let world = MockWorld::new();
    let proj = world.project("tail-subagent-sort");
    // Main session: messages at t=1..4, then t=100..101
    proj.session("sess-tail-sort")
        .user_message("TAIL_SORT_MAIN_EARLY_1")
        .assistant_message("TAIL_SORT_MAIN_EARLY_2")
        .user_message("TAIL_SORT_MAIN_EARLY_3")
        .assistant_message("TAIL_SORT_MAIN_EARLY_4")
        .with_ts_offset(99)
        .user_message("TAIL_SORT_MAIN_LATE_1")
        .assistant_message("TAIL_SORT_MAIN_LATE_2")
        .done();
    // Subagent: messages at t=50..51 (between main early and late)
    proj.subagent_session("sess-tail-sort", "explorer")
        .with_ts_offset(49)
        .user_message("TAIL_SORT_SUB_1")
        .assistant_message("TAIL_SORT_SUB_2")
        .done();

    // tail -n 1 should return the chronologically last record (main late 2),
    // not the last record from the last file processed (subagent 2)
    let out = world
        .cmd()
        .args(["tail", "-n", "1", "sess-tail-sort", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("TAIL_SORT_MAIN_LATE_2"),
        "tail -n 1 should return the chronologically last record, got: {}", text.trim());
    assert!(!text.contains("TAIL_SORT_SUB"),
        "should not contain subagent records");

    // tail -n 3 --subagents should return the last 3 chronologically:
    // subagent 2 (t=51), main late 1 (t=100), main late 2 (t=101)
    let out = world
        .cmd()
        .args(["tail", "-n", "3", "--subagents", "sess-tail-sort", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("TAIL_SORT_SUB_2"), "should contain subagent record at t=51");
    assert!(text.contains("TAIL_SORT_MAIN_LATE_1"), "should contain main late 1 at t=100");
    assert!(text.contains("TAIL_SORT_MAIN_LATE_2"), "should contain main late 2 at t=101");
    assert!(!text.contains("TAIL_SORT_MAIN_EARLY"), "should not contain early main records");
    assert!(!text.contains("TAIL_SORT_SUB_1"), "should not contain subagent record at t=50");
}

// ── tail -f tests ────────────────────────────────────────────────────────────

#[test]
fn test_tail_follow_picks_up_new_records() {
    let world = MockWorld::new();
    let proj = world.project("tail-follow");
    proj.session("sess-tail-f")
        .user_message("TAIL_F_INITIAL")
        .done();

    // Start `claugrep tail -f -n 1` as a child process
    let mut child = world
        .cmd()
        .args(["tail", "-f", "-n", "1", "sess-tail-f", "--project", proj.path()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Give it time to start and print the initial tail
    std::thread::sleep(Duration::from_millis(500));

    // Append a new record to the session file
    let session_path = proj.session_path("sess-tail-f");
    {
        use std::fs::OpenOptions;
        let mut f = OpenOptions::new().append(true).open(&session_path).unwrap();
        let record = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "TAIL_F_APPENDED"},
            "timestamp": "2024-01-01T01:00:00Z",
            "sessionId": "sess-tail-f",
        });
        writeln!(f, "{}", record).unwrap();
    }

    // Wait for the follow loop to pick it up
    std::thread::sleep(Duration::from_millis(500));

    // Kill the process and read output
    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    let text = strip_ansi(std::str::from_utf8(&output.stdout).unwrap());

    assert!(text.contains("TAIL_F_INITIAL"), "should contain initial record");
    assert!(text.contains("TAIL_F_APPENDED"), "should contain appended record");
}

#[test]
fn test_tail_follow_respects_targets() {
    let world = MockWorld::new();
    let proj = world.project("tail-follow-tgt");
    proj.session("sess-tail-ft")
        .user_message("TAIL_FT_INIT")
        .done();

    // Follow only assistant messages
    let mut child = world
        .cmd()
        .args(["tail", "-f", "-n", "0", "-t", "assistant", "sess-tail-ft", "--project", proj.path()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    std::thread::sleep(Duration::from_millis(500));

    // Append a user record (should be filtered) and an assistant record (should appear)
    let session_path = proj.session_path("sess-tail-ft");
    {
        use std::fs::OpenOptions;
        let mut f = OpenOptions::new().append(true).open(&session_path).unwrap();
        let user_rec = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "TAIL_FT_USER_HIDDEN"},
            "timestamp": "2024-01-01T01:00:00Z",
            "sessionId": "sess-tail-ft",
        });
        writeln!(f, "{}", user_rec).unwrap();
        let asst_rec = serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "TAIL_FT_ASST_VISIBLE"}]},
            "timestamp": "2024-01-01T01:00:01Z",
            "sessionId": "sess-tail-ft",
        });
        writeln!(f, "{}", asst_rec).unwrap();
    }

    std::thread::sleep(Duration::from_millis(500));

    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    let text = strip_ansi(std::str::from_utf8(&output.stdout).unwrap());

    assert!(!text.contains("TAIL_FT_USER_HIDDEN"), "should not contain user record");
    assert!(!text.contains("TAIL_FT_INIT"), "should not contain initial record (n=0)");
    assert!(text.contains("TAIL_FT_ASST_VISIBLE"), "should contain appended assistant record");
}

// ── unified diff in dump/tail/last ───────────────────────────────────────────

#[test]
fn test_dump_shows_unified_diff_for_edit() {
    let world = MockWorld::new();
    let proj = world.project("dump-diff");
    proj.session("sess-dd")
        .edit("src/main.rs", "old_fn()", "new_fn()")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("--- a/src/main.rs"), "should show --- file header");
    assert!(text.contains("+++ b/src/main.rs"), "should show +++ file header");
    assert!(text.contains("-old_fn()"), "should show removed line");
    assert!(text.contains("+new_fn()"), "should show added line");
}

#[test]
fn test_dump_no_diff_shows_raw_format() {
    let world = MockWorld::new();
    let proj = world.project("dump-nodiff");
    proj.session("sess-dnd")
        .edit("src/main.rs", "old_fn()", "new_fn()")
        .done();

    let out = world
        .cmd()
        .args(["dump", "0", "--no-diff", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(!text.contains("--- a/"), "should not show unified diff headers");
    assert!(text.contains("old_fn()"), "should show raw old_string");
    assert!(text.contains("new_fn()"), "should show raw new_string");
}

#[test]
fn test_tail_shows_unified_diff_for_edit() {
    let world = MockWorld::new();
    let proj = world.project("tail-diff");
    proj.session("sess-td")
        .edit("lib.rs", "before", "after")
        .done();

    let out = world
        .cmd()
        .args(["tail", "-n", "100", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("--- a/lib.rs"), "should show --- file header");
    assert!(text.contains("+++ b/lib.rs"), "should show +++ file header");
    assert!(text.contains("-before"), "should show removed line");
    assert!(text.contains("+after"), "should show added line");
}

#[test]
fn test_tail_no_diff_shows_raw_format() {
    let world = MockWorld::new();
    let proj = world.project("tail-nodiff");
    proj.session("sess-tnd")
        .edit("lib.rs", "before", "after")
        .done();

    let out = world
        .cmd()
        .args(["tail", "-n", "100", "--no-diff", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(!text.contains("--- a/"), "should not show unified diff headers");
    assert!(text.contains("before"), "should show raw old_string");
    assert!(text.contains("after"), "should show raw new_string");
}

#[test]
fn test_last_shows_unified_diff_for_edit() {
    let world = MockWorld::new();
    let proj = world.project("last-diff");
    proj.session("sess-ld")
        .edit("app.rs", "removed_line", "added_line")
        .done();

    let out = world
        .cmd()
        .args(["last", "-n", "100", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("--- a/app.rs"), "should show --- file header");
    assert!(text.contains("+++ b/app.rs"), "should show +++ file header");
    assert!(text.contains("-removed_line"), "should show removed line");
    assert!(text.contains("+added_line"), "should show added line");
}

#[test]
fn test_last_no_diff_shows_raw_format() {
    let world = MockWorld::new();
    let proj = world.project("last-nodiff");
    proj.session("sess-lnd")
        .edit("app.rs", "removed_line", "added_line")
        .done();

    let out = world
        .cmd()
        .args(["last", "-n", "100", "--no-diff", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(!text.contains("--- a/"), "should not show unified diff headers");
    assert!(!text.contains("+++ b/"), "should not show unified diff headers");
    // last shows first-line-only summary, so raw key/value text is truncated
    assert!(text.contains("file_path:"), "should show raw key/value format");
}

// ═════════════════════════════════════════════════════════════════════════════
// --json raw JSONL output
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_dump_json_output() {
    let world = MockWorld::new();
    let proj = world.project("dump-json");
    proj.session("sess-dj")
        .user_message("DUMP_JSON_TEST")
        .assistant_message("reply here")
        .done();

    let out = world
        .cmd()
        .args(["dump", "--json", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() >= 2, "should have at least 2 JSONL lines (user + assistant)");

    for line in &lines {
        let entry: serde_json::Value = serde_json::from_str(line)
            .expect("each line must be valid JSON");
        assert!(entry["type"].is_string(), "raw entry should have a type field");
    }

    assert!(text.contains("DUMP_JSON_TEST"), "should contain user message text");
}

#[test]
fn test_tail_json_output() {
    let world = MockWorld::new();
    let proj = world.project("tail-json");
    proj.session("sess-tj")
        .user_message("TAIL_JSON_TEST")
        .assistant_message("tail reply")
        .done();

    let out = world
        .cmd()
        .args(["tail", "--json", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "should have at least one JSONL line");

    for line in &lines {
        let entry: serde_json::Value = serde_json::from_str(line)
            .expect("each line must be valid JSON");
        assert!(entry["type"].is_string(), "raw entry should have a type field");
    }

    assert!(text.contains("TAIL_JSON_TEST"), "should contain user message text");
}

#[test]
fn test_search_json_outputs_raw_entries() {
    let world = MockWorld::new();
    let proj = world.project("search-json-raw");
    proj.session("sess-sjr")
        .user_message("SEARCH_RAW_JSON_MARKER")
        .done();

    let out = world
        .cmd()
        .args(["search", "SEARCH_RAW_JSON_MARKER", "--json", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "should have at least one JSONL line");

    let first: serde_json::Value = serde_json::from_str(lines[0])
        .expect("each line must be valid JSON");
    assert_eq!(first["type"].as_str(), Some("user"), "raw entry should preserve original type");
    assert!(first["message"].is_object(), "raw entry should have message field");
}

// ── dump: chronological ordering with subagents ─────────────────────────────

#[test]
fn test_dump_sorts_by_timestamp_across_subagents() {
    let world = MockWorld::new();
    let proj = world.project("dump-subagent-sort");
    // Main session: messages at t=1..2, then t=100..101
    proj.session("sess-dump-sort")
        .user_message("DUMP_SORT_MAIN_EARLY")
        .assistant_message("DUMP_SORT_MAIN_EARLY_REPLY")
        .with_ts_offset(99)
        .user_message("DUMP_SORT_MAIN_LATE")
        .assistant_message("DUMP_SORT_MAIN_LATE_REPLY")
        .done();
    // Subagent: messages at t=50..51 (between main early and late)
    proj.subagent_session("sess-dump-sort", "explorer")
        .with_ts_offset(49)
        .user_message("DUMP_SORT_SUB_PROMPT")
        .assistant_message("DUMP_SORT_SUB_REPLY")
        .done();

    // Without --subagents, subagent content should be hidden
    let out = world
        .cmd()
        .args(["dump", "sess-dump-sort", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("DUMP_SORT_MAIN_EARLY"), "should contain early main message");
    assert!(text.contains("DUMP_SORT_MAIN_LATE"), "should contain late main message");
    assert!(!text.contains("DUMP_SORT_SUB_PROMPT"), "should NOT contain subagent message without --subagents");

    // With --subagents, all messages should be present and chronologically ordered
    let out = world
        .cmd()
        .args(["dump", "sess-dump-sort", "--subagents", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));

    assert!(text.contains("DUMP_SORT_MAIN_EARLY"), "should contain early main message");
    assert!(text.contains("DUMP_SORT_SUB_PROMPT"), "should contain subagent message");
    assert!(text.contains("DUMP_SORT_MAIN_LATE"), "should contain late main message");

    // Verify chronological order: early main < subagent < late main
    let pos_early = text.find("DUMP_SORT_MAIN_EARLY").unwrap();
    let pos_sub = text.find("DUMP_SORT_SUB_PROMPT").unwrap();
    let pos_late = text.find("DUMP_SORT_MAIN_LATE").unwrap();
    assert!(pos_early < pos_sub,
        "early main message should appear before subagent message in chronological order");
    assert!(pos_sub < pos_late,
        "subagent message should appear before late main message in chronological order");
}

#[test]
fn test_search_alias_s() {
    let world = MockWorld::new();
    let proj = world.project("alias-s");
    proj.session("sess-alias-s")
        .user_message("ALIAS_S_NEEDLE")
        .done();

    // "s" alias should behave identically to "search"
    let out = world
        .cmd()
        .args(["s", "ALIAS_S_NEEDLE", "--project", proj.path()])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!strip_ansi(stdout(&out)).contains("No matches found"));
    assert!(strip_ansi(stdout(&out)).contains("ALIAS_S_NEEDLE"));
}

// `console::style(_).dim()` emits `\x1b[2m` as the opening escape.  Both
// `dump` and `tail` wrap their `[target]` / `[target.tool]` labels in dim
// so they fade next to the content; tests pass `--color=always` since stdout
// is piped (which would otherwise disable colors).
#[test]
fn test_dump_label_is_dim_with_color_always() {
    let world = MockWorld::new();
    let proj = world.project("dim-label-dump");
    proj.session("sess-dim-d")
        .thinking("THINK_DUMP_PAYLOAD")
        .done();

    let out = world
        .cmd()
        .args([
            "--color=always",
            "dump", "--targets", "thinking", "--project", proj.path(),
        ])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    assert!(raw.contains("\x1b[2m[thinking]"),
        "expected dim ANSI sequence wrapping [thinking] label, got: {:?}", raw);
    // Content itself should not be wrapped in dim.
    assert!(raw.contains("THINK_DUMP_PAYLOAD"),
        "payload text should appear in output");
}

#[test]
fn test_tail_label_is_dim_with_color_always() {
    let world = MockWorld::new();
    let proj = world.project("dim-label-tail");
    proj.session("sess-dim-t")
        .thinking("THINK_TAIL_PAYLOAD")
        .done();

    let out = world
        .cmd()
        .args([
            "--color=always",
            "tail", "--targets", "thinking", "--project", proj.path(),
        ])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    assert!(raw.contains("\x1b[2m[thinking]"),
        "expected dim ANSI sequence wrapping [thinking] label, got: {:?}", raw);
}

// For multi-line content (file reads, stdout, etc.) the label should sit on
// its own line so the first line of content isn't crammed next to it.
#[test]
fn test_dump_multiline_content_starts_on_new_line() {
    let world = MockWorld::new();
    let proj = world.project("multiline-dump");
    proj.session("sess-ml-d")
        .bash("cat file", "ML_LINE_1\nML_LINE_2\nML_LINE_3")
        .done();

    let out = world
        .cmd()
        .args([
            "dump", "--targets", "bash-output", "--project", proj.path(),
        ])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("[bash-output.Bash]\nML_LINE_1"),
        "label should be on its own line before multi-line content, got: {:?}", text);
}

#[test]
fn test_tail_multiline_content_starts_on_new_line() {
    let world = MockWorld::new();
    let proj = world.project("multiline-tail");
    proj.session("sess-ml-t")
        .bash("cat file", "ML_LINE_A\nML_LINE_B")
        .done();

    let out = world
        .cmd()
        .args([
            "tail", "--targets", "bash-output", "--project", proj.path(),
        ])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("[bash-output.Bash]\nML_LINE_A"),
        "label should be on its own line before multi-line content, got: {:?}", text);
}

// Single-line content keeps the label on the same line (unchanged behaviour).
#[test]
fn test_dump_singleline_content_stays_on_same_line() {
    let world = MockWorld::new();
    let proj = world.project("singleline-dump");
    proj.session("sess-sl-d")
        .user_message("SINGLE_LINE_MSG")
        .done();

    let out = world
        .cmd()
        .args(["dump", "--targets", "user", "--project", proj.path()])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("[user] SINGLE_LINE_MSG"),
        "single-line content should stay on the label line, got: {:?}", text);
}

// With `--color=never`, no ANSI codes should appear at all — the label
// should be plain `[thinking]`.
#[test]
fn test_dump_label_plain_with_color_never() {
    let world = MockWorld::new();
    let proj = world.project("plain-label-dump");
    proj.session("sess-plain-d")
        .thinking("THINK_PLAIN_PAYLOAD")
        .done();

    let out = world
        .cmd()
        .args([
            "--color=never",
            "dump", "--targets", "thinking", "--project", proj.path(),
        ])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    assert!(!raw.contains("\x1b["),
        "expected no ANSI codes with --color=never, got: {:?}", raw);
    assert!(raw.contains("[thinking]"),
        "expected literal [thinking] label, got: {:?}", raw);
}

// ═════════════════════════════════════════════════════════════════════════════
// Record-level context (--around-records / --before-records / --after-records /
// --records / --records-type)
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_search_around_records_shows_adjacent_records() {
    let world = MockWorld::new();
    let proj = world.project("around-rec");
    proj.session("sess-around")
        .user_message("user_before_MATCH_UNIQUE_AR")
        .assistant_message("assistant_reply_TARGET_AR")
        .user_message("user_after_MATCH_UNIQUE_AR")
        .done();

    let out = world
        .cmd()
        .args(["search", "TARGET_AR", "-t", "assistant", "--around-records", "1",
            "--project", proj.path(), "--color", "never"])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    assert!(raw.contains("Match"), "should have a match header: {:?}", raw);
    assert!(raw.contains("Context -1"), "should show previous record: {:?}", raw);
    assert!(raw.contains("Context +1"), "should show next record: {:?}", raw);
    assert!(raw.contains("user_before"), "should contain previous user text: {:?}", raw);
    assert!(raw.contains("user_after"), "should contain next user text: {:?}", raw);
}

#[test]
fn test_search_records_type_filter_hides_intermediates() {
    // With --records-type=user, offsets advance only over user records.
    // The assistant/bash records between should NOT be shown as context.
    let world = MockWorld::new();
    let proj = world.project("records-type");
    proj.session("sess-rt")
        .user_message("user_first_UTF")
        .assistant_message("TARGET_RT_assistant_reply")   // match
        .bash("echo filler", "bash_filler_output_UTF")
        .user_message("user_second_UTF")
        .done();

    let out = world
        .cmd()
        .args(["search", "TARGET_RT", "-t", "assistant",
            "--records", "1", "--records-type", "user",
            "--project", proj.path(), "--color", "never"])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    assert!(raw.contains("Context +1"), "should have context: {:?}", raw);
    assert!(raw.contains("user_second_UTF"),
        "context should be the next user record, got: {:?}", raw);
    assert!(!raw.contains("bash_filler"),
        "intermediate bash record should be hidden, got: {:?}", raw);
}

#[test]
fn test_search_records_spec_negative_offset() {
    // "the previous user message" via --records=-1 --records-type=user
    let world = MockWorld::new();
    let proj = world.project("records-neg");
    proj.session("sess-neg")
        .user_message("user_before_UB")
        .assistant_message("filler_assistant_FA")
        .user_message("user_pivot_UP")
        .assistant_message("TARGET_NEG_assistant")
        .done();

    let out = world
        .cmd()
        .args(["search", "TARGET_NEG", "-t", "assistant",
            "--records", "-1", "--records-type", "user",
            "--project", proj.path(), "--color", "never"])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    assert!(raw.contains("Context -1"), "should show the previous-user context: {:?}", raw);
    assert!(raw.contains("user_pivot_UP"),
        "--records=-1 --records-type=user should pick the immediately-previous user record, got: {:?}", raw);
    assert!(!raw.contains("filler_assistant_FA"),
        "intermediate assistant record should be hidden, got: {:?}", raw);
}

#[test]
fn test_search_records_invalid_spec_exits_nonzero() {
    let world = MockWorld::new();
    let proj = world.project("records-err");
    proj.session("sess-err")
        .user_message("whatever")
        .done();

    let out = world
        .cmd()
        .args(["search", "whatever", "--records", "3..1",
            "--project", proj.path()])
        .output()
        .unwrap();

    assert!(!out.status.success(), "reversed range should exit non-zero");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("reversed") || err.contains("start must be <= end"),
        "error should mention reversed range, got: {:?}", err);
}

#[test]
fn test_search_records_json_output_wraps_match_and_context() {
    let world = MockWorld::new();
    let proj = world.project("records-json");
    proj.session("sess-json")
        .user_message("user_before_JSN")
        .assistant_message("TARGET_JSN_match")
        .user_message("user_after_JSN")
        .done();

    let out = world
        .cmd()
        .args(["search", "TARGET_JSN", "-t", "assistant",
            "--around-records", "1", "--records-type", "user",
            "--project", proj.path(), "--json"])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    let line = raw.lines().next().expect("at least one JSON line");
    let obj: serde_json::Value = serde_json::from_str(line)
        .unwrap_or_else(|e| panic!("expected JSON, got {:?} ({})", line, e));
    assert!(obj.get("match").is_some(), "JSON should have 'match' field: {:?}", obj);
    let ctx = obj.get("context").and_then(|v| v.as_array())
        .expect("JSON should have 'context' array");
    assert_eq!(ctx.len(), 2, "expected 2 context entries, got: {:?}", ctx);
    let offsets: Vec<i64> = ctx.iter()
        .filter_map(|c| c.get("offset").and_then(|o| o.as_i64()))
        .collect();
    assert_eq!(offsets, vec![-1, 1],
        "context offsets should be [-1, 1] in order, got {:?}", offsets);
}

#[test]
fn test_search_json_without_records_is_unchanged() {
    // Existing --json behavior (one raw entry per line) must be preserved when
    // no record-context flags are used, so downstream consumers aren't broken.
    let world = MockWorld::new();
    let proj = world.project("records-json-compat");
    proj.session("sess-compat")
        .user_message("TARGET_COMPAT")
        .done();

    let out = world
        .cmd()
        .args(["search", "TARGET_COMPAT", "-t", "user",
            "--project", proj.path(), "--json"])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    let line = raw.lines().next().expect("expected one JSON line");
    let obj: serde_json::Value = serde_json::from_str(line).unwrap();
    // Legacy format = the raw entry itself. It has a "type" field, not "match".
    assert!(obj.get("type").is_some(),
        "legacy JSON should carry the raw 'type' field, got {:?}", obj);
    assert!(obj.get("match").is_none(),
        "legacy JSON should not be wrapped when --records isn't used, got {:?}", obj);
}

#[test]
fn test_search_records_clamps_at_session_boundary() {
    // Asking for a wider window than the session has should silently clip,
    // not error.
    let world = MockWorld::new();
    let proj = world.project("records-clamp");
    proj.session("sess-clamp")
        .user_message("TARGET_CLAMP_only")   // single record in the whole session
        .done();

    let out = world
        .cmd()
        .args(["search", "TARGET_CLAMP", "-t", "user", "--around-records", "5",
            "--project", proj.path(), "--color", "never"])
        .output()
        .unwrap();

    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let raw = stdout(&out);
    assert!(raw.contains("Match"), "should still produce a match: {:?}", raw);
    assert!(!raw.contains("Context -"), "no records before, no Context - line: {:?}", raw);
    assert!(!raw.contains("Context +"), "no records after, no Context + line: {:?}", raw);
}

// ═════════════════════════════════════════════════════════════════════════════
// global-flag uniformity: --all-projects / -P / --session / --subagents are
// rejected on commands that don't make sense for them, and shared across the
// commands that do.
// ═════════════════════════════════════════════════════════════════════════════

/// Multi-project flags must error with a clear message on dump/tail/memory.
#[test]
fn test_dump_rejects_all_projects() {
    let world = MockWorld::new();
    let out = world.cmd().args(["dump", "--all-projects"]).output().unwrap();
    assert!(!out.status.success(), "dump --all-projects should error");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not supported"), "expected rejection message, got: {}", err);
}

#[test]
fn test_dump_rejects_project_regexp() {
    let world = MockWorld::new();
    let out = world.cmd().args(["dump", "-P", "anything"]).output().unwrap();
    assert!(!out.status.success(), "dump -P should error");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not supported"), "expected rejection message, got: {}", err);
}

#[test]
fn test_tail_rejects_all_projects() {
    let world = MockWorld::new();
    let out = world.cmd().args(["tail", "--all-projects"]).output().unwrap();
    assert!(!out.status.success(), "tail --all-projects should error");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not supported"), "expected rejection message, got: {}", err);
}

#[test]
fn test_tail_follow_rejects_all_projects() {
    // -f + --all-projects is blocked transitively by the tail rejection.
    let world = MockWorld::new();
    let out = world.cmd().args(["tail", "-f", "--all-projects"]).output().unwrap();
    assert!(!out.status.success(), "tail -f --all-projects should error");
}

#[test]
fn test_memory_dump_rejects_all_projects() {
    let world = MockWorld::new();
    let out = world.cmd().args(["memory", "dump", "--all-projects"]).output().unwrap();
    assert!(!out.status.success(), "memory dump --all-projects should error");
}

#[test]
fn test_memory_search_rejects_all_projects() {
    let world = MockWorld::new();
    let out = world.cmd().args(["memory", "search", "anything", "--all-projects"]).output().unwrap();
    assert!(!out.status.success(), "memory search --all-projects should error");
}

/// `dump --session 0` and `dump 0` produce the same output.
#[test]
fn test_dump_session_flag_matches_positional() {
    let world = MockWorld::new();
    let proj = world.project("dump-session-parity");
    proj.session("only-sess")
        .user_message("DUMP_PARITY_BODY")
        .done();

    let out_pos = world.cmd()
        .args(["dump", "0", "--project", proj.path()])
        .output().unwrap();
    let out_flag = world.cmd()
        .args(["dump", "--session", "0", "--project", proj.path()])
        .output().unwrap();

    assert!(out_pos.status.success(), "positional: {}", String::from_utf8_lossy(&out_pos.stderr));
    assert!(out_flag.status.success(), "flag: {}", String::from_utf8_lossy(&out_flag.stderr));
    assert_eq!(strip_ansi(stdout(&out_pos)), strip_ansi(stdout(&out_flag)));
}

#[test]
fn test_dump_session_flag_with_non_default_positional_errors() {
    let world = MockWorld::new();
    let proj = world.project("dump-session-conflict");
    proj.session("sess-x").user_message("X").done();

    // Both --session and a non-default positional are conflicting.
    let out = world.cmd()
        .args(["dump", "abcd", "--session", "ef", "--project", proj.path()])
        .output().unwrap();
    assert!(!out.status.success(), "should error when both forms supplied");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--session") && err.contains("positional"),
        "expected conflict message, got: {}", err);
}

#[test]
fn test_tail_session_flag_matches_positional() {
    let world = MockWorld::new();
    let proj = world.project("tail-session-parity");
    proj.session("only-sess").user_message("TAIL_PARITY_BODY").done();

    let out_pos = world.cmd()
        .args(["tail", "0", "--project", proj.path()])
        .output().unwrap();
    let out_flag = world.cmd()
        .args(["tail", "--session", "0", "--project", proj.path()])
        .output().unwrap();

    assert!(out_pos.status.success(), "positional: {}", String::from_utf8_lossy(&out_pos.stderr));
    assert!(out_flag.status.success(), "flag: {}", String::from_utf8_lossy(&out_flag.stderr));
    assert_eq!(strip_ansi(stdout(&out_pos)), strip_ansi(stdout(&out_flag)));
}

/// Subagent uniformity: the global --subagents flag toggles whether sessions/
/// last/projects show subagent rows; default hides them.
#[test]
fn test_sessions_subagents_flag_toggles_visibility() {
    let world = MockWorld::new();
    let proj = world.project("sessions-subagents");
    proj.session("parent").user_message("hello").done();
    proj.subagent_session("parent", "agent01").user_message("subagent body").done();

    let out_default = world.cmd().args(["sessions", "--project", proj.path()]).output().unwrap();
    assert!(out_default.status.success());
    let text_default = strip_ansi(stdout(&out_default));
    assert!(!text_default.contains("[subagent]"),
        "default should hide subagent rows: {}", text_default);

    let out_sub = world.cmd().args(["sessions", "--subagents", "--project", proj.path()]).output().unwrap();
    assert!(out_sub.status.success());
    let text_sub = strip_ansi(stdout(&out_sub));
    assert!(text_sub.contains("[subagent]"),
        "--subagents should reveal subagent rows: {}", text_sub);
}

#[test]
fn test_last_subagents_default_hidden() {
    let world = MockWorld::new();
    let proj = world.project("last-subagents-hide");
    proj.session("parent").user_message("PARENT_LAST_BODY").done();
    proj.subagent_session("parent", "agent01")
        .user_message("SUBAGENT_LAST_BODY").done();

    // Default: subagent records hidden.
    let out_default = world.cmd().args(["last", "--project", proj.path()]).output().unwrap();
    assert!(out_default.status.success());
    let text_default = strip_ansi(stdout(&out_default));
    assert!(text_default.contains("PARENT_LAST_BODY"));
    assert!(!text_default.contains("SUBAGENT_LAST_BODY"),
        "default last should hide subagent records: {}", text_default);

    // With --subagents: subagent records appear.
    let out_sub = world.cmd().args(["last", "--subagents", "--project", proj.path()]).output().unwrap();
    assert!(out_sub.status.success());
    let text_sub = strip_ansi(stdout(&out_sub));
    assert!(text_sub.contains("SUBAGENT_LAST_BODY"),
        "--subagents should include subagent records: {}", text_sub);
}

#[test]
fn test_projects_sessions_subagents_flag() {
    let world = MockWorld::new();
    let proj = world.project("proj-sessions-sub");
    proj.session("parent").user_message("hi").done();
    proj.subagent_session("parent", "ag").user_message("sub").done();

    // Without --subagents: subagent rows are hidden in the projects --sessions list.
    let out_default = world.cmd().args(["projects", "--sessions"]).output().unwrap();
    assert!(out_default.status.success());
    let text_default = strip_ansi(stdout(&out_default));
    assert!(!text_default.contains("[subagent]"),
        "default projects --sessions should hide subagents: {}", text_default);

    let out_sub = world.cmd().args(["projects", "--sessions", "--subagents"]).output().unwrap();
    assert!(out_sub.status.success());
    let text_sub = strip_ansi(stdout(&out_sub));
    assert!(text_sub.contains("[subagent]"),
        "--subagents should mark subagent rows: {}", text_sub);
}

/// `claugrep sessions --all-projects` should list sessions across every project
/// with a per-project header.
#[test]
fn test_sessions_all_projects_lists_all() {
    let world = MockWorld::new();
    let pa = world.project("sess-all-a");
    let pb = world.project("sess-all-b");
    pa.session("aaa").user_message("a-content").done();
    pb.session("bbb").user_message("b-content").done();

    let out = world.cmd().args(["sessions", "--all-projects"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("aaa"), "expected session aaa in output: {}", text);
    assert!(text.contains("bbb"), "expected session bbb in output: {}", text);
    assert!(text.contains("sess-all-a"), "expected project header for sess-all-a: {}", text);
    assert!(text.contains("sess-all-b"), "expected project header for sess-all-b: {}", text);
}

#[test]
fn test_sessions_project_regexp_filters() {
    let world = MockWorld::new();
    let pa = world.project("sess-reg-only-a");
    let pb = world.project("sess-reg-only-b");
    pa.session("aaa").user_message("a").done();
    pb.session("bbb").user_message("b").done();

    let out = world.cmd().args(["sessions", "-P", "only-a"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("aaa"), "should include matching project: {}", text);
    assert!(!text.contains("bbb"), "should exclude non-matching project: {}", text);
}

#[test]
fn test_sessions_all_projects_json() {
    let world = MockWorld::new();
    let pa = world.project("sess-json-multi-a");
    let pb = world.project("sess-json-multi-b");
    pa.session("aaa").user_message("a").done();
    pb.session("bbb").user_message("b").done();

    let out = world.cmd().args(["sessions", "--all-projects", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let parsed: serde_json::Value = serde_json::from_str(stdout(&out)).expect("must be JSON");
    let arr = parsed.as_array().expect("multi mode should return array");
    let projects: Vec<&str> = arr.iter()
        .map(|e| e["project"].as_str().unwrap_or(""))
        .collect();
    assert!(projects.iter().any(|p| p.contains("sess-json-multi-a")),
        "expected project a in: {:?}", projects);
    assert!(projects.iter().any(|p| p.contains("sess-json-multi-b")),
        "expected project b in: {:?}", projects);
}

/// `last` defaults to current project (after the silent flip from cross-project).
/// To get the old "all projects" behavior pass --all-projects.
#[test]
fn test_last_default_scopes_to_current_project_only() {
    let world = MockWorld::new();
    let pa = world.project("last-flip-a");
    let pb = world.project("last-flip-b");
    pa.session("aaa").user_message("FLIP_BODY_A").done();
    pb.session("bbb").user_message("FLIP_BODY_B").done();

    // --project pa: shows only A.
    let out = world.cmd()
        .args(["last", "--project", pa.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("FLIP_BODY_A"));
    assert!(!text.contains("FLIP_BODY_B"),
        "default-scoped last should not cross projects: {}", text);

    // --all-projects: shows both.
    let out_all = world.cmd().args(["last", "--all-projects"]).output().unwrap();
    assert!(out_all.status.success(), "stderr: {}", String::from_utf8_lossy(&out_all.stderr));
    let text_all = strip_ansi(stdout(&out_all));
    assert!(text_all.contains("FLIP_BODY_A"));
    assert!(text_all.contains("FLIP_BODY_B"));
}

/// `dump --max-line-width N` truncates long lines to N chars (with "...").
#[test]
fn test_dump_max_line_width_truncates() {
    let world = MockWorld::new();
    let proj = world.project("dump-mlw");
    let long = "x".repeat(300);
    proj.session("dump-mlw-sess").user_message(&long).done();

    let out = world.cmd()
        .args(["dump", "--max-line-width", "50", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    // The long line should be truncated. The label adds "[user] " (7 chars) so the
    // actual user-visible line will be longer than 50; what matters is the original
    // body of 300 'x' chars must not appear in full.
    let x_count = text.chars().filter(|&c| c == 'x').count();
    assert!(x_count < 100, "expected x's truncated below 100 (got {}): {}", x_count, text);
    assert!(text.contains("..."), "truncated output should contain '...': {}", text);
}

#[test]
fn test_dump_max_line_width_zero_unlimited() {
    let world = MockWorld::new();
    let proj = world.project("dump-mlw-zero");
    let long = "y".repeat(300);
    proj.session("dump-mlw-zero-sess").user_message(&long).done();

    let out = world.cmd()
        .args(["dump", "--max-line-width", "0", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    let y_count = text.chars().filter(|&c| c == 'y').count();
    assert_eq!(y_count, 300, "with --max-line-width 0 all 300 y's should be present");
}

// ═════════════════════════════════════════════════════════════════════════════
// memory dump / search hermetic tests
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_memory_dump_finds_project_claude_md() {
    let world = MockWorld::new();
    let proj = world.real_project("mem-basic");
    fs::write(proj.join("CLAUDE.md"), "MEMORY_BASIC_CONTENT\n").unwrap();

    let out = world.cmd()
        .args(["memory", "dump", "--project", proj.to_str().unwrap()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("MEMORY_BASIC_CONTENT"),
        "expected CLAUDE.md content in dump: {}", text);
}

#[test]
fn test_memory_dump_no_subdirs_excludes_deeper() {
    let world = MockWorld::new();
    let proj = world.real_project("mem-no-subdirs");
    fs::write(proj.join("CLAUDE.md"), "ROOT_CLAUDE\n").unwrap();
    let sub = proj.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("CLAUDE.md"), "SUBDIR_CLAUDE\n").unwrap();

    let out = world.cmd()
        .args(["memory", "dump", "--no-subdirs", "--project", proj.to_str().unwrap()])
        .output().unwrap();
    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("ROOT_CLAUDE"));
    assert!(!text.contains("SUBDIR_CLAUDE"),
        "--no-subdirs should hide deeper CLAUDE.md: {}", text);
}

#[test]
fn test_memory_dump_files_only_lists_paths() {
    let world = MockWorld::new();
    let proj = world.real_project("mem-files-only");
    fs::write(proj.join("CLAUDE.md"), "BODY_THAT_SHOULD_NOT_APPEAR\n").unwrap();

    let out = world.cmd()
        .args(["memory", "dump", "-l", "--project", proj.to_str().unwrap()])
        .output().unwrap();
    assert!(out.status.success());
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("CLAUDE.md"), "should list path: {}", text);
    assert!(!text.contains("BODY_THAT_SHOULD_NOT_APPEAR"),
        "-l should not print contents: {}", text);
}

#[test]
fn test_memory_search_finds_match() {
    let world = MockWorld::new();
    let proj = world.real_project("mem-search-basic");
    fs::write(proj.join("CLAUDE.md"),
        "Some line\nFINDME_NEEDLE here\nAnother line\n").unwrap();

    let out = world.cmd()
        .args(["memory", "search", "FINDME_NEEDLE", "--project", proj.to_str().unwrap()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = strip_ansi(stdout(&out));
    assert!(text.contains("FINDME_NEEDLE"), "should find the needle: {}", text);
}

#[test]
fn test_memory_search_list_alias_matches_files_with_matches() {
    let world = MockWorld::new();
    let proj = world.real_project("mem-search-list");
    fs::write(proj.join("CLAUDE.md"),
        "this contains LISTNEEDLE inside\n").unwrap();

    let out_alias = world.cmd()
        .args(["memory", "search", "LISTNEEDLE", "--list",
               "--project", proj.to_str().unwrap()])
        .output().unwrap();
    let out_full = world.cmd()
        .args(["memory", "search", "LISTNEEDLE", "--files-with-matches",
               "--project", proj.to_str().unwrap()])
        .output().unwrap();

    assert!(out_alias.status.success(), "alias: {}", String::from_utf8_lossy(&out_alias.stderr));
    assert!(out_full.status.success(), "full: {}", String::from_utf8_lossy(&out_full.stderr));
    assert_eq!(strip_ansi(stdout(&out_alias)), strip_ansi(stdout(&out_full)));
}

#[test]
fn test_search_list_alias_matches_sessions_with_matches() {
    let world = MockWorld::new();
    let proj = world.project("search-list-alias");
    proj.session("sess-x").user_message("LIST_ALIAS_NEEDLE").done();

    let out_alias = world.cmd()
        .args(["search", "LIST_ALIAS_NEEDLE", "--list", "--project", proj.path()])
        .output().unwrap();
    let out_full = world.cmd()
        .args(["search", "LIST_ALIAS_NEEDLE", "--sessions-with-matches",
               "--project", proj.path()])
        .output().unwrap();

    assert!(out_alias.status.success(), "alias: {}", String::from_utf8_lossy(&out_alias.stderr));
    assert!(out_full.status.success(), "full: {}", String::from_utf8_lossy(&out_full.stderr));
    assert_eq!(strip_ansi(stdout(&out_alias)), strip_ansi(stdout(&out_full)));
}

#[test]
fn test_memory_search_max_results_caps() {
    let world = MockWorld::new();
    let proj = world.real_project("mem-search-cap");
    fs::write(proj.join("CLAUDE.md"), "CAPNEEDLE root\n").unwrap();
    let sub = proj.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("CLAUDE.md"), "CAPNEEDLE sub\n").unwrap();

    // Without cap: both files should appear.
    let out_full = world.cmd()
        .args(["memory", "search", "CAPNEEDLE", "-l",
               "--project", proj.to_str().unwrap()])
        .output().unwrap();
    assert!(out_full.status.success());
    let lines_full = strip_ansi(stdout(&out_full)).lines().count();
    assert!(lines_full >= 2, "expected at least 2 matched files: {}", lines_full);

    // With --max-results 1: only one file path appears.
    let out_cap = world.cmd()
        .args(["memory", "search", "CAPNEEDLE", "-l", "--max-results", "1",
               "--project", proj.to_str().unwrap()])
        .output().unwrap();
    assert!(out_cap.status.success());
    let lines_cap = strip_ansi(stdout(&out_cap)).lines().count();
    assert_eq!(lines_cap, 1, "with --max-results 1 only 1 file should print");

    // With --max-results 0: unlimited — should match the uncapped run.
    let out_zero = world.cmd()
        .args(["memory", "search", "CAPNEEDLE", "-l", "--max-results", "0",
               "--project", proj.to_str().unwrap()])
        .output().unwrap();
    assert!(out_zero.status.success());
    let lines_zero = strip_ansi(stdout(&out_zero)).lines().count();
    assert_eq!(lines_zero, lines_full,
        "--max-results 0 should be unlimited (got {}, uncapped {})", lines_zero, lines_full);
}

// ═════════════════════════════════════════════════════════════════════════════
// global flag placement: globals must work both before and after the
// subcommand name (clap's `global = true` semantics).
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_global_project_flag_after_subcommand() {
    let world = MockWorld::new();
    let proj = world.project("flag-after");
    proj.session("a").user_message("FLAG_AFTER_BODY").done();

    let out = world.cmd()
        .args(["sessions", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_global_project_flag_before_subcommand() {
    let world = MockWorld::new();
    let proj = world.project("flag-before");
    proj.session("a").user_message("FLAG_BEFORE_BODY").done();

    let out = world.cmd()
        .args(["--project", proj.path(), "sessions"])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_global_json_flag_on_sessions() {
    let world = MockWorld::new();
    let proj = world.project("global-json");
    proj.session("a").user_message("body").done();

    let out = world.cmd()
        .args(["--json", "sessions", "--project", proj.path()])
        .output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let parsed: serde_json::Value = serde_json::from_str(stdout(&out)).expect("must be JSON");
    assert!(parsed.is_array(), "global --json should still produce array on sessions");
}
