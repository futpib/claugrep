//! Stateful local-agent doubles. They write native stores independently of
//! claugrep's readers, so discovery, parsing, and live updates stay in the test.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use filetime::{set_file_mtime, FileTime};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Claude,
    Codex,
    Grok,
    OpenCode,
    Agy,
}

impl Backend {
    pub const ALL: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Grok,
        Self::OpenCode,
        Self::Agy,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::OpenCode => "opencode",
            Self::Agy => "agy",
        }
    }

    pub fn session_id(self, index: usize) -> String {
        match self {
            Self::Claude => format!("{index}{index}{index}{index}{index}{index}{index}{index}-{index}{index}{index}{index}-4{index}{index}{index}-8{index}{index}{index}-{index}{index}{index}{index}{index}{index}{index}{index}{index}{index}{index}{index}"),
            _ => format!("{}-mock-{index}", self.name()),
        }
    }
}

pub struct MockWorld {
    home: tempfile::TempDir,
    project: PathBuf,
}

impl MockWorld {
    pub fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        fs::create_dir(&project).unwrap();
        Self { home, project }
    }

    pub fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_claugrep"));
        cmd.env("HOME", self.home.path())
            .env("XDG_DATA_HOME", self.home.path().join(".local/share"))
            .env("XDG_CONFIG_HOME", self.home.path().join(".config"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("GROK_HOME")
            .env_remove("AGY_HOME")
            .args(["--color", "never"]);
        cmd
    }

    pub fn cmd_backend(&self, backend: &str) -> Command {
        let mut cmd = self.cmd();
        cmd.args(["--backend", backend]);
        cmd
    }

    pub fn project(&self) -> &str {
        self.project.to_str().unwrap()
    }

    pub fn home_str(&self) -> String {
        self.home.path().to_str().unwrap().to_string()
    }

    pub fn start(&self, backend: Backend, id: &str, timestamp: i64) -> Session {
        Session::start(self.home.path(), &self.project, backend, id, timestamp)
    }
}

pub struct Session {
    backend: Backend,
    id: String,
    path: PathBuf,
    database: Option<Connection>,
    timestamp: i64,
    sequence: i64,
}

pub struct ShellCall {
    session_id: String,
    id: String,
    sequence: i64,
    command: String,
    started: i64,
}

fn append(path: &Path, record: Value) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    serde_json::to_writer(&mut file, &record).unwrap();
    file.write_all(b"\n").unwrap();
    file.flush().unwrap();
}

fn iso(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp_millis(timestamp)
        .unwrap()
        .to_rfc3339()
}

impl Session {
    fn start(home: &Path, project: &Path, backend: Backend, id: &str, timestamp: i64) -> Self {
        let path = match backend {
            Backend::Claude => home
                .join(".claude/projects")
                .join(project.to_str().unwrap().replace(['/', '.'], "-"))
                .join(format!("{id}.jsonl")),
            Backend::Codex => home
                .join(".codex/sessions/2026/05/01")
                .join(format!("rollout-{id}.jsonl")),
            Backend::Grok => home
                .join(".grok/sessions/project")
                .join(id)
                .join("updates.jsonl"),
            Backend::OpenCode => home.join(".local/share/opencode/opencode.db"),
            Backend::Agy => home
                .join(".gemini/antigravity-cli/brain")
                .join(id)
                .join(".system_generated/logs/transcript_full.jsonl"),
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let database = match backend {
            Backend::OpenCode => {
                let conn = Connection::open(&path).unwrap();
                conn.execute_batch(
                    "PRAGMA journal_mode=WAL;
                    CREATE TABLE IF NOT EXISTS session_v2 (
                        id TEXT PRIMARY KEY, directory TEXT NOT NULL, parent_id TEXT,
                        title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
                    CREATE TABLE IF NOT EXISTS session_message (
                        id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL,
                        seq INTEGER NOT NULL, data TEXT NOT NULL,
                        time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
                    CREATE UNIQUE INDEX IF NOT EXISTS session_message_session_seq_idx
                        ON session_message(session_id, seq);",
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO session_v2 VALUES (?1,?2,NULL,'Mock session',?3,?3)",
                    params![id, project.to_str().unwrap(), timestamp],
                )
                .unwrap();
                Some(conn)
            }
            Backend::Agy => {
                let conn = Connection::open(
                    home.join(".gemini/antigravity-cli/conversation_summaries.db"),
                )
                .unwrap();
                conn.execute_batch(
                    "PRAGMA journal_mode=WAL;
                    CREATE TABLE IF NOT EXISTS conversation_summaries (
                        conversation_id TEXT PRIMARY KEY, title TEXT, last_modified_time TEXT,
                        workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER,
                        agent_name TEXT);",
                )
                .unwrap();
                let uri = format!(
                    "file://{}",
                    project
                        .to_str()
                        .unwrap()
                        .replace('%', "%25")
                        .replace(' ', "%20")
                );
                conn.execute("INSERT INTO conversation_summaries VALUES (?1,'Mock session',?2,?3,'',0,'mock-agent')",
                    params![id, iso(timestamp), json!([uri]).to_string()]).unwrap();
                Some(conn)
            }
            _ => None,
        };
        if backend != Backend::OpenCode {
            // A backend opens a fresh log when a session is created.
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
        }
        if backend == Backend::Codex {
            append(
                &path,
                json!({"type":"session_meta", "timestamp":iso(timestamp),
                "payload":{"id":id, "cwd":project, "thread_source":"user"}}),
            );
        }
        if backend == Backend::Grok {
            fs::write(
                path.with_file_name("summary.json"),
                serde_json::to_vec(&json!({
                    "info":{"id":id,"cwd":project}, "generated_title":"Mock session",
                    "updated_at":iso(timestamp)
                }))
                .unwrap(),
            )
            .unwrap();
        }
        let session = Self {
            backend,
            id: id.into(),
            path,
            database,
            timestamp,
            sequence: 0,
        };
        session.touch();
        session
    }

    fn tick(&mut self) {
        self.timestamp += 1000;
        self.sequence += 1;
    }

    fn touch(&self) {
        match self.backend {
            Backend::OpenCode => {
                self.database
                    .as_ref()
                    .unwrap()
                    .execute(
                        "UPDATE session_v2 SET time_updated=?1 WHERE id=?2",
                        params![self.timestamp, self.id],
                    )
                    .unwrap();
            }
            Backend::Agy => {
                self.database.as_ref().unwrap().execute(
                    "UPDATE conversation_summaries SET last_modified_time=?1 WHERE conversation_id=?2",
                    params![iso(self.timestamp), self.id]).unwrap();
            }
            Backend::Grok => {
                let path = self.path.with_file_name("summary.json");
                let mut summary: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                summary["updated_at"] = json!(iso(self.timestamp));
                fs::write(path, serde_json::to_vec(&summary).unwrap()).unwrap();
            }
            _ => {}
        }
        if self.backend != Backend::OpenCode {
            set_file_mtime(
                &self.path,
                FileTime::from_unix_time(self.timestamp / 1000, 0),
            )
            .unwrap();
        }
    }

    fn claude(&self, role: &str, content: Value) {
        append(
            &self.path,
            json!({"type":role,"sessionId":self.id,
            "uuid":format!("{}-{}",self.id,self.sequence), "timestamp":iso(self.timestamp),
            "message":{"role":role,"content":content}}),
        );
    }

    fn codex(&self, payload: Value) {
        append(
            &self.path,
            json!({"type":"response_item","timestamp":iso(self.timestamp),"payload":payload}),
        );
    }

    fn grok(&self, update: Value) {
        append(
            &self.path,
            json!({"method":"session/update","timestamp":self.timestamp / 1000,
            "params":{"sessionId":self.id,"update":update}}),
        );
    }

    fn agy(&self, kind: &str, mut fields: Value) {
        let record = fields.as_object_mut().unwrap();
        record.insert("type".into(), json!(kind));
        record.insert("step_index".into(), json!(self.sequence));
        record.insert("created_at".into(), json!(iso(self.timestamp)));
        record.insert("status".into(), json!("DONE"));
        append(&self.path, fields);
    }

    fn opencode(&self, kind: &str, data: Value, sequence: i64, created: i64) {
        self.database
            .as_ref()
            .unwrap()
            .execute(
                "INSERT INTO session_message VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(id) DO UPDATE SET data=excluded.data, time_updated=excluded.time_updated",
                params![
                    format!("{}-{sequence}", self.id),
                    self.id,
                    kind,
                    sequence,
                    data.to_string(),
                    created,
                    self.timestamp
                ],
            )
            .unwrap();
    }

    pub fn user(&mut self, text: &str) {
        self.message(true, text);
    }

    pub fn assistant(&mut self, text: &str) {
        self.message(false, text);
    }

    fn message(&mut self, user: bool, text: &str) {
        self.tick();
        let role = if user { "user" } else { "assistant" };
        match self.backend {
            Backend::Claude => self.claude(role, json!([{"type":"text","text":text}])),
            Backend::Codex => {
                if user {
                    append(&self.path, json!({"type":"event_msg","timestamp":iso(self.timestamp),
                        "payload":{"type":"user_message","message":text}}));
                }
                self.codex(json!({"type":"message","role":role,"content":[{
                    "type":if user {"input_text"} else {"output_text"},"text":text}]}));
            }
            Backend::Grok => self.grok(json!({"sessionUpdate":if user {"user_message_chunk"} else {"agent_message_chunk"},
                "content":{"type":"text","text":text}})),
            Backend::OpenCode => {
                let data = if user { json!({"text":text,"time":{"created":self.timestamp}}) }
                    else {json!({"time":{"created":self.timestamp,"completed":self.timestamp},
                        "content":[{"type":"text","text":text}]})};
                self.opencode(role, data, self.sequence, self.timestamp);
            }
            Backend::Agy => self.agy(if user {"USER_INPUT"} else {"PLANNER_RESPONSE"},
                json!({"content":if user { format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>") } else {text.into()}})),
        }
        self.touch();
    }

    pub fn start_shell(&mut self, command: &str) -> ShellCall {
        self.tick();
        let call = ShellCall {
            session_id: self.id.clone(),
            id: format!("call-{}", self.sequence),
            sequence: self.sequence,
            command: command.into(),
            started: self.timestamp,
        };
        match self.backend {
            Backend::Claude => self.claude("assistant", json!([{"type":"tool_use","id":call.id,
                "name":"Bash","input":{"command":command}}])),
            Backend::Codex => self.codex(json!({"type":"function_call","call_id":call.id,"name":"exec_command",
                "arguments":json!({"cmd":command}).to_string()})),
            Backend::Grok => self.grok(json!({"sessionUpdate":"tool_call","toolCallId":call.id,
                "title":"run_terminal_command","status":"in_progress","rawInput":{"command":command},
                "_meta":{"x.ai/tool":{"name":"run_terminal_command","kind":"execute"}}})),
            Backend::OpenCode => self.opencode("assistant", self.shell_message(&call, None), call.sequence, call.started),
            Backend::Agy => self.agy("PLANNER_RESPONSE", json!({"tool_calls":[{
                "name":"run_command","args":{"CommandLine":command}}]})),
        }
        self.touch();
        call
    }

    fn shell_message(&self, call: &ShellCall, output: Option<&str>) -> Value {
        let mut tool = json!({"type":"tool","id":call.id,"name":"shell","time":{"created":call.started},
            "state":{"status":"running","input":{"command":call.command}}});
        if let Some(output) = output {
            tool["time"]["completed"] = json!(self.timestamp);
            tool["state"]["status"] = json!("completed");
            tool["state"]["content"] = json!([{"type":"text","text":output}]);
        }
        json!({"time":{"created":call.started},"content":[tool]})
    }

    pub fn finish_shell(&mut self, call: ShellCall, output: &str) {
        assert_eq!(
            call.session_id, self.id,
            "tool results belong to their originating session"
        );
        self.tick();
        match self.backend {
            Backend::Claude => self.claude(
                "user",
                json!([{"type":"tool_result","tool_use_id":call.id,"content":output}]),
            ),
            Backend::Codex => {
                self.codex(json!({"type":"function_call_output","call_id":call.id,"output":output}))
            }
            Backend::Grok => self.grok(
                json!({"sessionUpdate":"tool_call_update","toolCallId":call.id,"status":"completed",
                "rawOutput":{"type":"Bash","output_for_prompt":output}}),
            ),
            Backend::OpenCode => self.opencode(
                "assistant",
                self.shell_message(&call, Some(output)),
                call.sequence,
                call.started,
            ),
            Backend::Agy => self.agy(
                "GENERIC",
                json!({"content":format!("Created At: {}\n{output}",iso(call.started))}),
            ),
        }
        self.touch();
    }
}
