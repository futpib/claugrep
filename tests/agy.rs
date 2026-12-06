use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

struct AgyWorld {
    home: TempDir,
    agy_home: PathBuf,
    project: TempDir,
}

impl AgyWorld {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let agy_home = home.path().join(".gemini").join("antigravity-cli");
        fs::create_dir_all(&agy_home).unwrap();
        let project = tempfile::tempdir().unwrap();
        let world = Self {
            home,
            agy_home,
            project,
        };
        world.init_db();
        world
    }

    fn init_db(&self) {
        let conn = Connection::open(self.agy_home.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                step_count INTEGER NOT NULL DEFAULT 0,
                last_modified_time DATETIME NOT NULL,
                workspace_uris TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                project_id TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                last_user_input_time DATETIME NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS conversation_parents (
                conversation_id TEXT PRIMARY KEY,
                parent_id TEXT NOT NULL
            ) WITHOUT ROWID;",
        )
        .unwrap();
    }

    fn cmd(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_claugrep"));
        command
            .env("HOME", self.home.path())
            .env("XDG_DATA_HOME", self.home.path().join(".local/share"))
            .env("XDG_CONFIG_HOME", self.home.path().join(".config"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("GROK_HOME")
            .env_remove("AGY_HOME")
            .args(["--backend", "agy", "--agy-home"])
            .arg(&self.agy_home)
            .arg("--project")
            .arg(self.project.path())
            .arg("--color")
            .arg("never");
        command
    }

    fn project_uri(&self) -> String {
        let canon = self.project.path().canonicalize().unwrap();
        format!("file://{}", canon.to_string_lossy())
    }

    #[allow(clippy::too_many_arguments)]
    fn add_session(
        &self,
        id: &str,
        title: &str,
        last_modified: &str,
        workspaces: &[String],
        parent_id: &str,
        nesting_depth: i64,
        agent_name: &str,
        filename: &str,
        entries: &[Value],
    ) -> PathBuf {
        let conn = Connection::open(self.agy_home.join("conversation_summaries.db")).unwrap();
        let uris_json = serde_json::to_string(workspaces).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO conversation_summaries \
             (conversation_id, title, last_modified_time, workspace_uris, parent_conversation_id, nesting_depth, agent_name) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![id, title, last_modified, uris_json, parent_id, nesting_depth, agent_name],
        )
        .unwrap();

        let logs_dir = self
            .agy_home
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        let path = logs_dir.join(filename);
        let body = entries
            .iter()
            .map(|entry| serde_json::to_string(entry).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&path, format!("{}\n", body)).unwrap();
        path
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn seed_full(world: &AgyWorld) {
    let uri = world.project_uri();
    world.add_session(
        "agy-main-1111",
        "Inspect Nebula Drive",
        "2026-11-30 16:29:06.483563288+00:00",
        std::slice::from_ref(&uri),
        "",
        0,
        "antigravity-coder",
        "transcript_full.jsonl",
        &[
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:00Z",
                "content": "<USER_REQUEST>\nplease inspect the nebula drive\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-30T20:00:00+04:00.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nModel switched to Gemini 4 Neon\n</USER_SETTINGS_CHANGE>"
            }),
            json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:01Z",
                "thinking": "reasoning about the nebula drive",
                "tool_calls": [
                    {
                        "name": "run_command",
                        "args": {
                            "CommandLine": "printf nebula-output",
                            "WaitMsBeforeAsync": 5000,
                            "toolSummary": "Print nebula output"
                        }
                    },
                    {
                        "name": "edit_file",
                        "args": {
                            "Path": "/repo/src/drive.rs",
                            "Target": "let power = 1;",
                            "Replacement": "let power = 9001;"
                        }
                    },
                    {
                        "name": "update_steps",
                        "args": {
                            "steps": [
                                {"status": "done", "title": "Inspect nebula drive"},
                                {"status": "in_progress", "title": "Tune power output"}
                            ]
                        }
                    },
                    {
                        "name": "run_command",
                        "args": {
                            "CommandLine": "cargo test --release",
                            "WaitMsBeforeAsync": 500
                        }
                    }
                ]
            }),
            json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:02Z",
                "content": "Created At: 2026-11-30T20:00:02+04:00\nCompleted At: 2026-11-30T20:00:02+04:00\nCreated At: 2026-11-30T20:00:02+04:00\nCompleted At: 2026-11-30T20:00:02+04:00\nCommand exited with code 0.\n\nCommand output:\nnebula-output"
            }),
            json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:03Z",
                "content": "Created At: 2026-11-30T20:00:03+04:00\nCompleted At: 2026-11-30T20:00:03+04:00\nMade 1 replacement in /repo/src/drive.rs"
            }),
            json!({
                "step_index": 4,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:04Z",
                "content": "Created At: 2026-11-30T20:00:04+04:00\nOK"
            }),
            json!({
                "step_index": 5,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-11-30T16:00:05Z",
                "content": "Created At: 2026-11-30T20:00:05+04:00\nTool is running as a background task with task id: agy-main-1111/task-5\n"
            }),
            json!({
                "step_index": 6,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:06Z",
                "content": "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-30T16:00:06Z sender=agy-main-1111/task-5 priority=MESSAGE_PRIORITY_HIGH content=Task id \"agy-main-1111/task-5\" finished with result:\nCommand exited with code 0.\n\nCommand output:\nbackground-test-ok\n</SYSTEM_MESSAGE>"
            }),
            json!({
                "step_index": 7,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:07Z",
                "content": "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-11-30T16:00:07Z sender=system priority=MESSAGE_PRIORITY_LOW content=[Notice] Server restarted cleanly.\n</SYSTEM_MESSAGE>"
            }),
            json!({
                "step_index": 8,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-11-30T16:00:08Z",
                "content": "the nebula drive is ready"
            }),
        ],
    );

    world.add_session(
        "agy-sub-2222",
        "Subagent Exploration",
        "2026-11-30 16:28:00+00:00",
        &[uri],
        "agy-main-1111",
        1,
        "",
        "transcript_full.jsonl",
        &[
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "created_at": "2026-11-30T16:01:00Z",
                "content": "<USER_REQUEST>\ndelegated subagent exploration\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-11-30T16:01:01Z",
                "content": "subagent finished scanning"
            }),
        ],
    );
}

#[test]
fn discovers_projects_sessions_titles_and_subagents() {
    let world = AgyWorld::new();
    seed_full(&world);

    let proj_out = world.cmd().args(["projects", "--json"]).output().unwrap();
    assert!(proj_out.status.success(), "{}", stderr(&proj_out));
    let projects: Vec<Value> = serde_json::from_str(&stdout(&proj_out)).unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["backend"], "agy");
    assert_eq!(projects[0]["sessionCount"], 2);
    assert_eq!(
        projects[0]["path"],
        world
            .project
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );

    // Without --subagents: only main session
    let sess_out = world.cmd().args(["sessions", "--json"]).output().unwrap();
    assert!(sess_out.status.success(), "{}", stderr(&sess_out));
    let sessions: Vec<Value> = serde_json::from_str(&stdout(&sess_out)).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionId"], "agy-main-1111");
    assert_eq!(sessions[0]["title"], "Inspect Nebula Drive");
    assert_eq!(sessions[0]["backend"], "agy");
    assert_eq!(sessions[0]["isSubagent"], false);

    // With --subagents: main + subagent
    let sub_out = world
        .cmd()
        .args(["--subagents", "sessions", "--json"])
        .output()
        .unwrap();
    assert!(sub_out.status.success(), "{}", stderr(&sub_out));
    let all_sessions: Vec<Value> = serde_json::from_str(&stdout(&sub_out)).unwrap();
    assert_eq!(all_sessions.len(), 2);
    assert!(all_sessions
        .iter()
        .any(|s| s["sessionId"] == "agy-sub-2222" && s["isSubagent"] == true));
}

#[test]
fn searches_targets_diffs_background_tasks_titles_and_json_envelope() {
    let world = AgyWorld::new();
    seed_full(&world);

    // User request extracted cleanly (metadata boilerplate excluded)
    let user_out = world
        .cmd()
        .args(["-t", "user", "search", "nebula drive"])
        .output()
        .unwrap();
    assert!(user_out.status.success(), "{}", stderr(&user_out));
    assert!(stdout(&user_out).contains("please inspect the nebula drive"));

    let meta_out = world
        .cmd()
        .args(["-t", "user", "search", "current local time"])
        .output()
        .unwrap();
    assert!(
        !stdout(&meta_out).contains("1 match"),
        "metadata should be stripped from user target"
    );

    // Edit file renders as unified diff by default, raw with --no-diff
    let diff_out = world
        .cmd()
        .args(["-t", "tool-use.edit_file", "search", "9001"])
        .output()
        .unwrap();
    assert!(diff_out.status.success(), "{}", stderr(&diff_out));
    let diff_text = stdout(&diff_out);
    assert!(
        diff_text.contains("--- a/repo/src/drive.rs"),
        "{}",
        diff_text
    );
    assert!(diff_text.contains("-let power = 1;"), "{}", diff_text);
    assert!(diff_text.contains("+let power = 9001;"), "{}", diff_text);

    let nodiff_out = world
        .cmd()
        .args(["--no-diff", "-t", "tool-use.edit_file", "search", "9001"])
        .output()
        .unwrap();
    assert!(nodiff_out.status.success(), "{}", stderr(&nodiff_out));
    assert!(stdout(&nodiff_out).contains("Replacement: let power = 9001;"));

    // Bash command and synchronous + background bash outputs
    let bash_cmd = world
        .cmd()
        .args(["-t", "bash-command", "search", "printf nebula-output"])
        .output()
        .unwrap();
    assert!(stdout(&bash_cmd).contains("printf nebula-output"));

    let bash_sync = world
        .cmd()
        .args(["-t", "bash-output", "search", "nebula-output"])
        .output()
        .unwrap();
    assert!(stdout(&bash_sync).contains("nebula-output"));

    let bash_bg = world
        .cmd()
        .args(["-t", "bash-output", "search", "background-test-ok"])
        .output()
        .unwrap();
    assert!(stdout(&bash_bg).contains("background-test-ok"));

    // Non-shell tool result (edit_file)
    let tool_res = world
        .cmd()
        .args([
            "-t",
            "tool-result.edit_file",
            "search",
            "Made 1 replacement",
        ])
        .output()
        .unwrap();
    assert!(stdout(&tool_res).contains("Made 1 replacement"));

    // Thinking, Assistant, SubagentPrompt, Title, AgentName, Progress, System, Mode
    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "thinking", "search", "reasoning about"])
            .output()
            .unwrap()
    )
    .contains("reasoning about the nebula drive"));

    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "assistant", "search", "drive is ready"])
            .output()
            .unwrap()
    )
    .contains("the nebula drive is ready"));

    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "subagent-prompt", "search", "delegated subagent"])
            .output()
            .unwrap()
    )
    .contains("delegated subagent exploration"));

    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "ai-title", "search", "Inspect Nebula Drive"])
            .output()
            .unwrap()
    )
    .contains("Inspect Nebula Drive"));

    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "agent-name", "search", "antigravity-coder"])
            .output()
            .unwrap()
    )
    .contains("antigravity-coder"));

    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "progress.plan", "search", "Tune power output"])
            .output()
            .unwrap()
    )
    .contains("[in_progress] Tune power output"));

    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "system.notice", "search", "Server restarted"])
            .output()
            .unwrap()
    )
    .contains("Server restarted cleanly"));

    assert!(stdout(
        &world
            .cmd()
            .args(["-t", "mode", "search", "Gemini 4 Neon"])
            .output()
            .unwrap()
    )
    .contains("Model switched to Gemini 4 Neon"));

    // JSON normalized envelope
    let json_out = world
        .cmd()
        .args(["--json", "-t", "user", "search", "nebula drive"])
        .output()
        .unwrap();
    assert!(json_out.status.success(), "{}", stderr(&json_out));
    let line = stdout(&json_out);
    let rec: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
    assert_eq!(rec["sessionId"], "agy-main-1111");
    assert_eq!(rec["type"], "user");
    assert_eq!(rec["itemType"], "USER_INPUT");
    assert_eq!(rec["timestamp"], "2026-11-30T16:00:00Z");
}

#[test]
fn falls_back_to_compact_transcript_and_history_jsonl() {
    let world = AgyWorld::new();
    let uri = world.project_uri();

    // Session with only compact transcript.jsonl (double-encoded args)
    world.add_session(
        "agy-compact-1",
        "Compact Fallback",
        "2026-11-30 16:10:00+00:00",
        &[uri],
        "",
        0,
        "",
        "transcript.jsonl",
        &[
            json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-30T16:10:01Z",
                "tool_calls": [
                    {
                        "name": "run_command",
                        "args": {
                            "CommandLine": "\"echo compact-arg-ok\"",
                            "WaitMsBeforeAsync": "5000"
                        }
                    }
                ]
            }),
            json!({
                "step_index": 1,
                "type": "GENERIC",
                "created_at": "2026-11-30T16:10:02Z",
                "content": "Created At: 2026-11-30T20:10:02+04:00\ncompact-arg-ok"
            }),
        ],
    );

    // Unindexed brain/<id> discovered via history.jsonl fallback
    let hist_id = "agy-history-only";
    let hist_logs = world
        .agy_home
        .join("brain")
        .join(hist_id)
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&hist_logs).unwrap();
    fs::write(
        hist_logs.join("transcript_full.jsonl"),
        format!(
            "{}\n",
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-11-30T16:11:00Z",
                "content": "<USER_REQUEST>\nhistory fallback needle\n</USER_REQUEST>"
            })
        ),
    )
    .unwrap();
    fs::write(
        world.agy_home.join("history.jsonl"),
        format!(
            "{}\n",
            json!({
                "display": "/model",
                "timestamp": 1796035380047_i64,
                "workspace": world.project.path().canonicalize().unwrap(),
                "conversationId": hist_id,
                "type": "slash_command"
            })
        ),
    )
    .unwrap();

    let cmd_out = world
        .cmd()
        .args(["-t", "bash-command", "search", "echo compact-arg-ok"])
        .output()
        .unwrap();
    assert!(stdout(&cmd_out).contains("echo compact-arg-ok"));

    let hist_out = world
        .cmd()
        .args(["-t", "user", "search", "history fallback needle"])
        .output()
        .unwrap();
    assert!(stdout(&hist_out).contains("history fallback needle"));
}

#[test]
fn dump_tail_and_live_follow_stream_new_records() {
    let world = AgyWorld::new();
    let uri = world.project_uri();
    let transcript = world.add_session(
        "agy-live-1",
        "Live Session",
        "2026-11-30 16:20:00+00:00",
        &[uri],
        "",
        0,
        "",
        "transcript_full.jsonl",
        &[
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-11-30T16:20:00Z",
                "content": "<USER_REQUEST>\ninitial live prompt\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-30T16:20:01Z",
                "tool_calls": [
                    {"name": "run_command", "args": {"CommandLine": "echo live-step"}}
                ]
            }),
        ],
    );

    let dump_out = world.cmd().args(["dump", "0"]).output().unwrap();
    assert!(dump_out.status.success(), "{}", stderr(&dump_out));
    assert!(stdout(&dump_out).contains("initial live prompt"));
    assert!(stdout(&dump_out).contains("echo live-step"));

    let mut child = world
        .cmd()
        .args(["-t", "bash-output,assistant", "tail", "-f", "-n", "1", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    std::thread::sleep(Duration::from_millis(350));

    // Append the result of the already-in-flight run_command + an assistant reply.
    // First write a partial line, then finish it to exercise partial-line rewind.
    {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        let res_line = serde_json::to_string(&json!({
            "step_index": 2,
            "type": "GENERIC",
            "created_at": "2026-11-30T16:20:02Z",
            "content": "Created At: 2026-11-30T20:20:02+04:00\nlive-bash-result-marker"
        }))
        .unwrap();
        let split = res_line.len() / 2;
        f.write_all(&res_line.as_bytes()[..split]).unwrap();
        f.flush().unwrap();
        std::thread::sleep(Duration::from_millis(250));
        f.write_all(&res_line.as_bytes()[split..]).unwrap();
        f.write_all(b"\n").unwrap();

        let reply_line = serde_json::to_string(&json!({
            "step_index": 3,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-30T16:20:03Z",
            "content": "live-assistant-marker"
        }))
        .unwrap();
        writeln!(f, "{}", reply_line).unwrap();
        f.flush().unwrap();
    }

    std::thread::sleep(Duration::from_millis(600));
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    let text = stdout(&out);
    assert!(
        text.contains("[bash-output.run_command] live-bash-result-marker"),
        "expected correlated bash-output in follow stream, got:\n{}",
        text
    );
    assert!(
        text.contains("[assistant] live-assistant-marker"),
        "expected assistant record in follow stream, got:\n{}",
        text
    );
}

#[test]
fn discovers_agy_memory_and_rule_files() {
    let world = AgyWorld::new();
    let project = world.project.path();

    // Global rules under ~/.gemini/config
    let global_cfg = world.home.path().join(".gemini").join("config");
    fs::create_dir_all(global_cfg.join("rules")).unwrap();
    fs::write(global_cfg.join("GEMINI.md"), "global gemini rule\n").unwrap();
    fs::write(global_cfg.join("rules/style.md"), "global style rule\n").unwrap();

    // Workspace rules + subdir rules + gitignored rule
    fs::create_dir_all(project.join(".agents/rules")).unwrap();
    fs::create_dir_all(project.join("nested")).unwrap();
    fs::write(project.join("GEMINI.md"), "project gemini rule\n").unwrap();
    fs::write(project.join("AGENTS.md"), "project agents rule\n").unwrap();
    fs::write(
        project.join(".agents/rules/security.md"),
        "workspace security rule\n",
    )
    .unwrap();
    fs::write(project.join("nested/GEMINI.md"), "nested gemini rule\n").unwrap();

    let dump_all = world.cmd().args(["memory", "dump", "-l"]).output().unwrap();
    assert!(dump_all.status.success(), "{}", stderr(&dump_all));
    let list = stdout(&dump_all);
    assert!(list.contains("config/GEMINI.md"), "{}", list);
    assert!(list.contains("config/rules/style.md"), "{}", list);
    assert!(list.contains("GEMINI.md"), "{}", list);
    assert!(list.contains("AGENTS.md"), "{}", list);
    assert!(list.contains(".agents/rules/security.md"), "{}", list);
    assert!(list.contains("nested/GEMINI.md"), "{}", list);

    let dump_no_subdirs = world
        .cmd()
        .args(["memory", "dump", "--no-subdirs", "-l"])
        .output()
        .unwrap();
    assert!(!stdout(&dump_no_subdirs).contains("nested/GEMINI.md"));

    let search = world
        .cmd()
        .args(["memory", "search", "workspace security rule"])
        .output()
        .unwrap();
    assert!(search.status.success(), "{}", stderr(&search));
    assert!(stdout(&search).contains("workspace security rule"));
}

#[test]
fn errors_clearly_when_explicit_agy_home_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("nope");
    let out = Command::new(env!("CARGO_BIN_EXE_claugrep"))
        .env("HOME", tmp.path())
        .env("XDG_DATA_HOME", tmp.path().join(".local/share"))
        .env("XDG_CONFIG_HOME", tmp.path().join(".config"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("AGY_HOME")
        .args(["--backend", "agy", "--agy-home"])
        .arg(&missing)
        .args(["projects"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--backend agy selected"));
}

#[test]
fn warns_on_unknown_record_type_and_malformed_line_without_failing() {
    let world = AgyWorld::new();
    let uri = world.project_uri();
    let transcript = world.add_session(
        "agy-drift-1",
        "Drift Test",
        "2026-11-30 16:30:00+00:00",
        &[uri],
        "",
        0,
        "",
        "transcript_full.jsonl",
        &[
            json!({
                "step_index": 0,
                "type": "FUTURE_STEP_TYPE",
                "created_at": "2026-11-30T16:30:00Z",
                "content": "future payload"
            }),
            json!({
                "step_index": 1,
                "type": "USER_INPUT",
                "created_at": "2026-11-30T16:30:01Z",
                "content": "<USER_REQUEST>\nsurvived drift\n</USER_REQUEST>"
            }),
        ],
    );
    // Append a malformed JSON line
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap();
    writeln!(f, "{{not-json").unwrap();

    let out = world
        .cmd()
        .args(["-t", "user", "search", "survived drift"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("survived drift"));
    let err = stderr(&out);
    assert!(err.contains("FUTURE_STEP_TYPE"), "{}", err);
    assert!(err.contains("line 3"), "{}", err);
}

#[test]
fn supports_percent_encoded_workspace_paths() {
    let home = tempfile::tempdir().unwrap();
    let agy_home = home.path().join(".gemini").join("antigravity-cli");
    fs::create_dir_all(&agy_home).unwrap();
    let project_root = tempfile::tempdir().unwrap();
    let spaced_dir = project_root.path().join("my spaced repo");
    fs::create_dir_all(&spaced_dir).unwrap();
    let canon = spaced_dir.canonicalize().unwrap();
    let encoded_uri = format!("file://{}", canon.to_string_lossy().replace(' ', "%20"));

    let conn = Connection::open(agy_home.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            last_modified_time DATETIME NOT NULL,
            workspace_uris TEXT NOT NULL,
            parent_conversation_id TEXT NOT NULL DEFAULT '',
            nesting_depth INTEGER NOT NULL DEFAULT 0,
            agent_name TEXT NOT NULL DEFAULT ''
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries VALUES ('agy-space-1', 'Spaced Repo', '2026-11-30 16:00:00+00:00', ?1, '', 0, '')",
        rusqlite::params![serde_json::to_string(&[encoded_uri]).unwrap()],
    )
    .unwrap();
    let logs = agy_home.join("brain/agy-space-1/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("transcript_full.jsonl"),
        format!(
            "{}\n",
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-11-30T16:00:00Z",
                "content": "<USER_REQUEST>\nspaced path match\n</USER_REQUEST>"
            })
        ),
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_claugrep"))
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", home.path().join(".local/share"))
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("AGY_HOME")
        .args(["--backend", "agy", "--agy-home"])
        .arg(&agy_home)
        .arg("--project")
        .arg(Path::new(&spaced_dir))
        .args([
            "--color",
            "never",
            "-t",
            "user",
            "search",
            "spaced path match",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("spaced path match"));
}

#[test]
fn full_and_compact_edits_preserve_literal_json_text() {
    for filename in ["transcript_full.jsonl", "transcript.jsonl"] {
        for (old, new) in [
            (r#""old""#, r#""new""#),
            (r#"{ "enabled": true }"#, r#"{ "enabled": false }"#),
            ("[ 1, 2 ]", "[ 3, 4 ]"),
        ] {
            let world = AgyWorld::new();
            let mut args = json!({"Path": "/repo/config.json", "Target": old, "Replacement": new});
            if filename == "transcript.jsonl" {
                for value in args.as_object_mut().unwrap().values_mut() {
                    *value = Value::String(serde_json::to_string(value).unwrap());
                }
            }
            world.add_session(
                "literal-edit",
                "Edit JSON",
                "2026-11-30T16:00:00Z",
                &[world.project_uri()],
                "",
                0,
                "",
                filename,
                &[
                    json!({"type": "PLANNER_RESPONSE", "created_at": "2026-11-30T16:00:00Z",
                    "tool_calls": [{"name": "edit_file", "args": args}]}),
                ],
            );
            let out = world
                .cmd()
                .args(["-t", "tool-use.edit_file", "dump", "0"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", stderr(&out));
            let text = stdout(&out);
            assert!(
                text.contains("--- a/repo/config.json"),
                "{filename}: {text}"
            );
            assert!(
                text.contains(&format!("\n-{old}\n+{new}\n")),
                "{filename}: {text}"
            );
        }
    }
}
