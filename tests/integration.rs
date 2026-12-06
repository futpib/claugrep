//! Integration tests drive local backend doubles and invoke the real CLI.
//! The doubles own native persistence; tests describe sessions and turns.

mod support;

use support::{Backend, MockWorld};

const BACKENDS: [&str; 5] = ["claude", "codex", "grok", "opencode", "agy"];

fn seeded_world() -> MockWorld {
    let world = MockWorld::new();
    for backend in Backend::ALL {
        for (index, timestamp, prompt, reply) in [
            (1, 1_777_629_600_000,
             "Check how claugrep handles multi-backend searches.\nVerify line one before match.\nVerify line two after match.",
             "claugrep queries every enabled backend through the Source trait."),
            (2, 1_777_723_200_000,
             "Also verify claudex profile switching and regex filters.",
             "Confirmed: claudex accounts and regex alternation both work."),
        ] {
            let mut session = world.start(backend, &backend.session_id(index), timestamp);
            session.user(prompt);
            session.assistant(reply);
        }
    }
    world
}

fn assert_expected_backend_path(backend: &str, home: &str, path: &str) {
    assert!(
        path.starts_with(home),
        "[{backend}] expected path inside temp HOME ({home}), got: {path}"
    );
    match backend {
        "claude" => {
            assert!(
                path.ends_with(".jsonl"),
                "[claude] expected .jsonl, got: {path}"
            );
            assert!(
                path.contains(".claude/projects/"),
                "[claude] expected path in .claude/projects/, got: {path}"
            );
        }
        "codex" => {
            assert!(
                path.ends_with(".jsonl"),
                "[codex] expected .jsonl, got: {path}"
            );
            assert!(
                path.contains(".codex/sessions/"),
                "[codex] expected path in .codex/sessions/, got: {path}"
            );
        }
        "grok" => {
            assert!(
                path.ends_with("updates.jsonl"),
                "[grok] expected updates.jsonl, got: {path}"
            );
            assert!(
                path.contains(".grok/sessions/"),
                "[grok] expected path in .grok/sessions/, got: {path}"
            );
        }
        "opencode" => {
            assert!(
                path.ends_with("opencode.db"),
                "[opencode] expected opencode.db, got: {path}"
            );
        }
        "agy" => {
            assert!(
                path.ends_with("transcript_full.jsonl"),
                "[agy] expected transcript_full.jsonl, got: {path}"
            );
            assert!(
                path.contains(".gemini/antigravity-cli/brain/"),
                "[agy] expected path in .gemini/antigravity-cli/brain/, got: {path}"
            );
        }
        other => panic!("unexpected backend {other}"),
    }
}

// ── --before / --until date filter ────────────────────────────────────────────

#[test]
fn test_before_far_future_shows_all_sessions() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "--before",
                "2099-01-01",
                "sessions",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.trim().is_empty(),
            "[{backend}] --before far future should still show sessions"
        );
    }
}

#[test]
fn test_before_ancient_past_exits_nonzero() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "--before",
                "1971-01-01",
                "sessions",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            !out.status.success(),
            "[{backend}] --before ancient past should exit nonzero (no sessions)"
        );
    }
}

#[test]
fn test_until_alias_matches_before() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out_before = world
            .cmd_backend(backend)
            .args([
                "--before",
                "2099-01-01",
                "sessions",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");
        let out_until = world
            .cmd_backend(backend)
            .args([
                "--until",
                "2099-01-01",
                "sessions",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(out_before.status.success(), "[{backend}] --before failed");
        assert!(out_until.status.success(), "[{backend}] --until failed");
        assert_eq!(
            String::from_utf8_lossy(&out_before.stdout),
            String::from_utf8_lossy(&out_until.stdout),
            "[{backend}] --until should produce identical output to --before"
        );
    }
}

#[test]
fn test_before_search_far_future_finds_results() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "--before",
                "2099-01-01",
                "search",
                "claugrep",
                "-t",
                "user",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("claugrep"),
            "[{backend}] --before 2099 should not filter out mock sessions"
        );
    }
}

#[test]
fn test_after_and_before_combined_wide_window() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "--after",
                "1970-01-01",
                "--before",
                "2099-01-01",
                "sessions",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.trim().is_empty(),
            "[{backend}] wide window should include sessions"
        );
    }
}

#[test]
fn test_before_invalid_date_exits_nonzero() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "--before",
                "not-a-valid-date-xyz",
                "sessions",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            !out.status.success(),
            "[{backend}] invalid --before value should exit nonzero"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("cannot parse date") || stderr.contains("error"),
            "[{backend}] unexpected stderr: {stderr}"
        );
    }
}

// ── sessions command ──────────────────────────────────────────────────────────

#[test]
fn test_sessions_lists_mock_project() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args(["sessions", "--project", world.project()])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.trim().is_empty(),
            "[{backend}] expected at least one session"
        );
        let first_line = stdout.lines().next().unwrap();
        assert!(
            first_line.len() > 20,
            "[{backend}] expected timestamp + session ID, got: {first_line}"
        );
    }
}

#[test]
fn test_sessions_json_output() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args(["sessions", "--project", world.project(), "--json"])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let parsed: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("[{backend}] invalid JSON: {e}\n{stdout}"));
        let arr = parsed.as_array().expect("expected JSON array");
        assert_eq!(arr.len(), 2, "[{backend}] expected 2 mock sessions");
        let first = &arr[0];
        assert!(first["sessionId"].is_string(), "[{backend}] sessionId");
        assert!(first["filePath"].is_string(), "[{backend}] filePath");
        assert!(first["mtime"].is_number(), "[{backend}] mtime");
        assert!(first["isSubagent"].is_boolean(), "[{backend}] isSubagent");
    }
}

#[test]
fn test_sessions_missing_project_exits_nonzero() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args(["sessions", "--project", "/nonexistent/path/xyz"])
            .output()
            .expect("failed to run claugrep");
        assert!(
            !out.status.success(),
            "[{backend}] missing project should exit nonzero"
        );
    }
}

// ── search command ────────────────────────────────────────────────────────────

#[test]
fn test_search_finds_known_user_message() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "search",
                "claugrep",
                "-t",
                "user",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("claugrep"),
            "[{backend}] expected match in stdout:\n{stdout}"
        );
        assert!(
            stdout.contains("match"),
            "[{backend}] expected summary line:\n{stdout}"
        );
    }
}

#[test]
fn test_search_no_matches_exits_zero_with_message() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "search",
                "ZZZNOTFOUNDSTRING9876543210",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(out.status.success(), "[{backend}] should exit zero");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("No matches found"),
            "[{backend}] stdout: {stdout}"
        );
    }
}

#[test]
fn test_search_json_output_structure() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "search",
                "claugrep",
                "-t",
                "user",
                "--json",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert!(
            !lines.is_empty(),
            "[{backend}] should have at least one JSONL line"
        );
        let first: serde_json::Value = serde_json::from_str(lines[0])
            .unwrap_or_else(|e| panic!("[{backend}] invalid JSONL: {e}\n{}", lines[0]));
        assert_eq!(
            first["type"].as_str(),
            Some("user"),
            "[{backend}] normalized type should be user: {first}"
        );
        assert!(
            first["sessionId"].is_string(),
            "[{backend}] sessionId missing: {first}"
        );
    }
}

#[test]
fn test_search_case_insensitive() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out_sensitive = world
            .cmd_backend(backend)
            .args([
                "search",
                "CLAUGREP",
                "-t",
                "user",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");
        let out_insensitive = world
            .cmd_backend(backend)
            .args([
                "search",
                "CLAUGREP",
                "-t",
                "user",
                "--ignore-case",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out_sensitive.status.success(),
            "[{backend}] sensitive failed"
        );
        assert!(
            String::from_utf8_lossy(&out_sensitive.stdout).contains("No matches found"),
            "[{backend}] case-sensitive CLAUGREP should not match lowercase mock"
        );
        let stdout_insensitive = String::from_utf8_lossy(&out_insensitive.stdout);
        assert!(
            out_insensitive.status.success(),
            "[{backend}] insensitive failed"
        );
        assert!(
            !stdout_insensitive.contains("No matches found")
                && stdout_insensitive.contains("claugrep"),
            "[{backend}] case-insensitive search should find 'claugrep' when querying 'CLAUGREP'"
        );
    }
}

#[test]
fn test_search_sessions_with_matches_flag() {
    let world = seeded_world();
    let home = world.home_str();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "search",
                "claugrep",
                "-t",
                "user",
                "-l",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            lines.len(),
            1,
            "[{backend}] expected exactly 1 matching session path, got: {lines:?}"
        );
        assert_expected_backend_path(backend, &home, lines[0]);
    }
}

#[test]
fn test_search_sessions_with_matches_no_results_exits_nonzero() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "search",
                "ZZZNOTFOUNDSTRING9876543210",
                "-l",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");
        assert!(
            !out.status.success(),
            "[{backend}] should exit nonzero when no sessions match"
        );
    }
}

#[test]
fn test_search_context_lines() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out_no_ctx = world
            .cmd_backend(backend)
            .args([
                "search",
                "claugrep",
                "-t",
                "user",
                "--max-results",
                "1",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");
        let out_with_ctx = world
            .cmd_backend(backend)
            .args([
                "search",
                "claugrep",
                "-t",
                "user",
                "-C",
                "2",
                "--max-results",
                "1",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(out_no_ctx.status.success(), "[{backend}] no-ctx failed");
        assert!(out_with_ctx.status.success(), "[{backend}] with-ctx failed");
        let no_ctx_lines = String::from_utf8_lossy(&out_no_ctx.stdout).lines().count();
        let ctx_lines = String::from_utf8_lossy(&out_with_ctx.stdout)
            .lines()
            .count();
        assert!(
            ctx_lines >= no_ctx_lines,
            "[{backend}] context should produce >= lines ({ctx_lines} vs {no_ctx_lines})"
        );
    }
}

#[test]
fn test_search_regex_pattern() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "search",
                "clau(grep|dex)",
                "-t",
                "user",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("claugrep") && stdout.contains("claudex"),
            "[{backend}] regex alternation should match both claugrep and claudex:\n{stdout}"
        );
    }
}

#[test]
fn test_auto_backend_discovers_all_mock_backends() {
    let world = seeded_world();
    let out = world
        .cmd()
        .args([
            "search",
            "claugrep",
            "-t",
            "user",
            "--json",
            "--project",
            world.project(),
        ])
        .output()
        .expect("failed to run claugrep");

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let session_ids: std::collections::HashSet<String> = stdout
        .lines()
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            v["sessionId"].as_str().unwrap().to_string()
        })
        .collect();
    for expected in [
        "11111111-1111-4111-8111-111111111111",
        "codex-mock-1",
        "grok-mock-1",
        "opencode-mock-1",
        "agy-mock-1",
    ] {
        assert!(
            session_ids.contains(expected),
            "expected --backend auto to match {expected}, got: {session_ids:?}"
        );
    }
    assert_eq!(
        session_ids.len(),
        5,
        "temp HOME should only see the 5 local mock backends: {session_ids:?}"
    );
}

// ── dump command ──────────────────────────────────────────────────────────────

#[test]
fn test_dump_first_session() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args(["dump", "1", "--project", world.project()])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.trim().is_empty(),
            "[{backend}] dump should produce output"
        );
    }
}

#[test]
fn test_dump_negative_offset() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args(["dump", "-1", "--project", world.project()])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("claugrep"),
            "[{backend}] -1 should dump the older mock session:\n{stdout}"
        );
    }
}

#[test]
fn test_dump_targets_filter() {
    let world = seeded_world();
    let prefix = regex::Regex::new(r"^\[[a-z-]+\]").unwrap();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "dump",
                "1",
                "--targets",
                "assistant",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");

        assert!(
            out.status.success(),
            "[{backend}] stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut saw_assistant_prefix = false;
        for line in stdout.lines() {
            if prefix.is_match(line) {
                assert!(
                    line.starts_with("[assistant]"),
                    "[{backend}] non-assistant prefix leaked through --targets assistant: {line}"
                );
                saw_assistant_prefix = true;
            }
        }
        assert!(
            saw_assistant_prefix,
            "[{backend}] expected at least one [assistant] block in dump output"
        );
    }
}

#[test]
fn test_dump_missing_session_exits_nonzero() {
    let world = seeded_world();
    for backend in BACKENDS {
        let out = world
            .cmd_backend(backend)
            .args([
                "dump",
                "nonexistent-session-id",
                "--project",
                world.project(),
            ])
            .output()
            .expect("failed to run claugrep");
        assert!(
            !out.status.success(),
            "[{backend}] missing session should exit nonzero"
        );
    }
}

fn json_records(output: std::process::Output) -> Vec<serde_json::Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn backend_doubles_produce_new_turns_and_completed_tools() {
    for backend in Backend::ALL {
        let world = MockWorld::new();
        let id = backend.session_id(1);
        let mut session = world.start(backend, &id, 1_777_629_600_000);
        session.user("Inspect the \"quoted\" path: Δ\\files");
        let call = session.start_shell("printf live-command-marker");
        let search = |target: &str, text: &str| {
            json_records(
                world
                    .cmd()
                    .args([
                        "--project",
                        world.project(),
                        "search",
                        text,
                        "-t",
                        target,
                        "--json",
                    ])
                    .output()
                    .unwrap(),
            )
        };
        let commands = search("bash-command", "live-command-marker");
        assert_eq!(commands.len(), 1, "{backend:?}: {commands:?}");
        assert_eq!(commands[0]["sessionId"], id);
        assert!(search("bash-output", "completed-output-marker").is_empty());
        session.finish_shell(call, "completed-output-marker");
        session.assistant("new-turn-marker");
        assert_eq!(
            search("bash-output", "completed-output-marker").len(),
            1,
            "{backend:?}"
        );
        assert_eq!(
            search("assistant", "new-turn-marker").len(),
            1,
            "{backend:?}"
        );
        assert_eq!(search("user", "quoted").len(), 1, "{backend:?}");
        let projects: serde_json::Value = serde_json::from_slice(
            &world
                .cmd()
                .args(["projects", "--json"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(
            projects.as_array().unwrap().len(),
            1,
            "{backend:?}: {projects}"
        );
    }
}

struct Follower {
    child: std::process::Child,
    lines: std::sync::mpsc::Receiver<String>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Follower {
    fn start(world: &MockWorld, id: &str) -> Self {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;
        let mut child = world
            .cmd()
            .args([
                "--project",
                world.project(),
                "-t",
                "assistant,bash-command,bash-output",
                "tail",
                "-f",
                "-n",
                "0",
                id,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            reader: Some(reader),
        }
    }

    fn until(&self, marker: &str) -> Vec<String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut lines = Vec::new();
        loop {
            let line = self
                .lines
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap_or_else(|error| {
                    panic!("waiting for {marker}: {error}; received {lines:?}")
                });
            let found = line.contains(marker);
            lines.push(line);
            if found {
                return lines;
            }
        }
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            reader.join().unwrap();
        }
    }
}

#[test]
fn live_follow_reads_backend_writes_and_tool_completion_once() {
    use std::time::{Duration, Instant};
    for backend in Backend::ALL {
        let world = MockWorld::new();
        let id = backend.session_id(1);
        let mut session = world.start(backend, &id, 1_777_629_600_000);
        session.user("historical-user-marker");
        session.assistant("historical-assistant-marker");
        let follower = Follower::start(&world, &id);

        // Synchronize through observable writes, without assuming process startup
        // completes within a fixed sleep or adding a test-only hook to claugrep.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                Instant::now() < deadline,
                "{backend:?}: follower never became ready"
            );
            session.assistant("follow-ready-marker");
            match follower.lines.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    assert!(line.contains("follow-ready-marker"), "{backend:?}: {line}");
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => panic!("{backend:?}: follower exited: {error}"),
            }
        }
        let call = session.start_shell("printf live-command-marker");
        let mut lines = follower.until("live-command-marker");
        // Completion can update an older SQLite row after a newer turn arrives.
        session.assistant("intervening-turn-marker");
        lines.extend(follower.until("intervening-turn-marker"));
        session.finish_shell(call, "completed-output-marker");
        lines.extend(follower.until("completed-output-marker"));
        session.assistant("final-turn-marker");
        lines.extend(follower.until("final-turn-marker"));
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("live-command-marker"))
                .count(),
            1,
            "{backend:?}: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("completed-output-marker"))
                .count(),
            1,
            "{backend:?}: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("historical-")),
            "{backend:?}: {lines:?}"
        );
    }
}
