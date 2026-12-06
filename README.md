# claugrep

[![Coverage Status](https://coveralls.io/repos/github/futpib-bot/claugrep/badge.svg?branch=master)](https://coveralls.io/github/futpib-bot/claugrep?branch=master)

Browse, search, and export AI coding-agent conversation transcripts from the command line.

`claugrep` reads transcripts from multiple backends — [Claude Code](https://claude.ai/code)'s per-session `.jsonl` files under `~/.claude/projects/`, Codex rollout files under both `$CODEX_HOME/sessions` and `~/.codex/sessions`, [Grok Build](https://github.com/xai-org/grok-build) session updates under `$GROK_HOME/sessions` (normally `~/.grok/sessions`), [opencode](https://opencode.ai)'s SQLite store at `~/.local/share/opencode/opencode.db`, and Antigravity CLI (`agy`) transcripts under `$AGY_HOME/brain` (normally `~/.gemini/antigravity-cli`) — and lets you grep across them, list sessions, or dump their content as plain text. By default every available backend is searched; pass `--backend agy`, `--backend claude`, `--backend codex`, `--backend grok`, or `--backend opencode` to select one.

## Installation

### From source

```sh
cargo install --path .
```

### AUR (Arch Linux)

```sh
yay -S claugrep-git
# or
paru -S claugrep-git
```

## Usage

```
claugrep [OPTIONS] <COMMAND>

Commands:
  search    Search coding-agent conversation transcripts
  sessions  List sessions for a project
  last      Show the last N records across all sessions, sorted by time
  projects  List all known projects
  dump      Dump a session's content as plain text
  tail      Show the last N records of a session (like tail)
```

## Backends

`claugrep` talks to transcript stores through a `Source` trait (`src/source.rs`). Each backend is one self-contained implementation; a `MultiSource` composes them so the rest of the program is unaware more than one store exists. Adding a backend (codex, …) means dropping one module into `src/backends/` and registering it in `main` — nothing else changes.

| Backend | Storage | Selection |
|---------|---------|-----------|
| `agy` | `conversation_summaries.db` + `brain/<id>/.system_generated/logs/transcript_full.jsonl` (fallback `transcript.jsonl`) under `$AGY_HOME` | auto-detected or `--backend agy`; override root with `--agy-home` |
| `claude` | per-session `.jsonl` under `~/.claude/projects/` (+ claudex accounts) | `auto` or `--backend claude` |
| `codex` | rollout `.jsonl` under `$CODEX_HOME/sessions` and `~/.codex/sessions`; native memory under `$CODEX_HOME/memories` | auto-detected or `--backend codex`; restrict to one root with `--codex-home` |
| `grok` | ACP `updates.jsonl` + `summary.json` under `$GROK_HOME/sessions`; native memory under `$GROK_HOME/memory` | auto-detected or `--backend grok`; override root with `--grok-home` |
| `opencode` | SQLite at `$XDG_DATA_HOME/opencode/opencode.db`: v1 `session`/`message`/`part`, v2 `session_v2`/`session_message` | auto-detected or `--backend opencode`; override path with `--opencode-db` |

`auto` (the default) enables every backend whose store is present, so a single `claugrep search` spans all of them. `projects`/`sessions` listings annotate each row with its `[backend]` when more than one is active (and `[account]` for multi-account Claude).

OpenCode 1 and 2 use the same `--backend opencode` option. Schema detection supports v1-only, v2-only, and migrated databases; when both versions contain a session ID, its v2 transcript and metadata take precedence. V2 messages are read in sequence order, including all assistant content blocks, synthetic prompts, tool calls/results, shell messages, and stored compaction summaries. `tail -f` emits completed text and results once per content block, including tools that finish after newer messages arrive. It waits for streamed text to finish before emitting that text.

**Content-type coverage.** The `-t/--targets` filters work uniformly, but backends differ in what they can populate:

- Codex searches the active `$CODEX_HOME` and the conventional `~/.codex` transcript store together, deduplicating shared paths. An explicit `--codex-home` restricts discovery to that directory. Memory discovery stays scoped to the active home. Searches without record-level context stream records and stop at the result limit.
- Codex populates `user`, `assistant`, `thinking`, `bash-command`, `bash-output`, `tool-use`, `tool-result`, `subagent-prompt`, and `compact-summary`. Calls/results are correlated by call ID, wrapped shell/apply-patch calls are normalized to their underlying tool, and direct edit calls use the shared unified-diff renderer. Developer/system context and encrypted reasoning payloads are intentionally not exposed.
- Claude, Grok, and opencode populate `user`, `assistant`, `thinking`, `bash-command`, `bash-output`, `tool-use`, `tool-result`, and `compact-summary`. Grok searches both recap prose and the complete summary stored by compaction checkpoints; background-task completions are surfaced as final tool or shell output.
- Grok also maps its native plans, hooks, retries, memory/compaction lifecycle, tasks, subagents, scheduled tasks, image events, model changes, turn metadata, titles, agent name, and sandbox profile to `progress`, `system`, `attachment`, `queue-operation`, `mode`, `subagent-prompt`, `ai-title`, `agent-name`, and `permission-mode` as appropriate. Unknown future update kinds and malformed offline records produce path-specific warnings instead of disappearing silently.
- Grok does not synthesize Claude-only data that its store does not have: `file-history-snapshot`, `file-history-delta`, `pull-request`, `bridge-session`, `atis-latch`, and `cost-state` remain empty.
- Antigravity CLI (`agy`) populates `user`, `assistant`, `thinking`, `bash-command`, `bash-output`, `tool-use`, `tool-result`, `subagent-prompt`, `ai-title`, `agent-name`, `progress`, `system`, `mode`, and `compact-summary`. It prefers `transcript_full.jsonl` (falling back to compact `transcript.jsonl`), strips `<USER_REQUEST>`/`<ADDITIONAL_METADATA>` envelopes and leading `Created At:`/`Completed At:` step headers, correlates `PLANNER_RESPONSE` tool calls with subsequent `GENERIC` results and background-task `SYSTEM_MESSAGE` completions, renders `edit_file` calls as unified diffs, and discovers `GEMINI.md`, `AGENTS.md`, and `.agents/rules/*.md` (plus `~/.gemini/config/`).
- opencode `edit` calls, Grok `search_replace` calls, and `agy` `edit_file` calls render as unified diffs exactly like Claude's, via the same `EditDiff` path.
- Tool-name subtypes match case-insensitively. Native names remain available, so examples include `tool-use.bash` for opencode and `tool-use.run_terminal_command` for Grok.
- opencode merges a tool call and its result into one record, but claugrep surfaces them as up to three separate records (`bash-command` + `tool-use` + `bash-output`) so a default search sees every facet — matching Claude's `tool_use`-block + `tool_result` shape.
- Grok call/result updates are correlated by `toolCallId`; only finalized outputs are emitted, avoiding duplicate incremental terminal snapshots.

**Known asymmetries (inherent to the data, not bugs):**
- `--json` raw records carry a **normalized envelope** so the cross-backend keys port: `sessionId`, `timestamp`, and `type`. So `jq .sessionId` and `select(.type=="user")` work identically across backends. Backend-native deep content remains under its original structure; Codex and Grok additionally preserve the original record kind as `itemType`.
- `compact-summary` on OpenCode v1 exposes a boundary marker (`(compaction boundary; resumes at …)`). On v2 it searches the stored summary and any stored recent-context text; provider-native compaction payloads are not decoded into prose.
- OpenCode v2 additionally maps system/skill updates and lifecycle events to `system`, agent changes to `agent-name`, and user file references to `attachment.file`. Its native `shell` tool supports `bash-command.shell`, `bash-output.shell`, and `tool-use.shell`. JSON records retain the native message under its original fields, with `itemType`, `id`, `seq`, `contentIndex`, and `slot` identifying the extracted facet.
- opencode subagent sessions (`parent_id`) map to `subagent-prompt` / `--subagents` exactly like Claude.
- Grok sessions whose summary kind starts with `subagent` map to `subagent-prompt` / `--subagents`; ordinary forks remain top-level sessions.

`memory dump`/`memory search` honor the backend too: Claude walks `CLAUDE.md` (+ managed policy + auto-memory), Codex walks `AGENTS.md` plus every markdown resource in `$CODEX_HOME/memories`, Grok walks the same default-on rule surfaces as Grok Build (`Agents.md`, `Claude.md`, `CLAUDE.md`, `CLAUDE.local.md`, `AGENT.md`, `AGENTS.md`, Claude compatibility files, and direct markdown files in `.grok/rules`, `.claude/rules`, and `.cursor/rules`) plus global/workspace markdown under `$GROK_HOME/memory`, and opencode walks `AGENTS.md`. Project rules are loaded root-to-working-directory, honor repository and global Git ignore rules, and optionally include nested instructions. Codex emits `memory_summary.md` and `MEMORY.md` first, recursively includes rollout summaries, skills, and imported extension resources, and excludes the transient `phase2_workspace_diff.md` prompt artifact. Grok uses the same remote-based workspace identity as Grok Build, so clones and worktrees share the right native memory directory.

### Global options

These options are accepted by every subcommand. Subcommands ignore options they don't use.

| Flag | Default | Description |
|------|---------|-------------|
| `--backend <which>` | `auto` | Transcript backend(s): `auto` (every backend with data), `agy`, `claude`, `codex`, `grok`, or `opencode` |
| `--agy-home <path>` | `$AGY_HOME` or `~/.gemini/antigravity-cli` | Override the Antigravity CLI (`agy`) data root |
| `--codex-home <path>` | `$CODEX_HOME` plus `~/.codex` transcripts | Restrict Codex to one data root; memory defaults to `$CODEX_HOME` or `~/.codex` |
| `--grok-home <path>` | `$GROK_HOME` or `~/.grok` | Override the Grok Build data root |
| `--opencode-db <path>` | *XDG data dir* | Path to the opencode SQLite DB (`$XDG_DATA_HOME/opencode/opencode.db`) |
| `--config-dir <path>` | `~/.claude` | Claude config directory (overrides `CLAUDE_CONFIG_DIR`) |
| `--account <name>` | | Filter to a specific Claude account (claudex multi-account support) |
| `--color <when>` | `auto` | Colorize output: `auto`, `always`, or `never` (also respects `NO_COLOR`) |
| `--after <date>` / `--since <date>` | | Only show sessions modified after the given date |
| `--before <date>` / `--until <date>` | | Only show sessions modified before the given date |
| `--project <path>` | `.` | Project directory |
| `--all-projects` | | List/search across every known project (rejected by `dump`, `tail`, `memory`) |
| `-P, --project-regexp <REGEXP>` | | Filter to projects matching REGEXP, can be repeated (rejected by `dump`, `tail`, `memory`) |
| `--session <id>` | | Session UUID prefix, numeric offset, or `all` (used by `search`/`dump`/`tail`) |
| `-t, --targets <types>` | `default` | Comma-separated content types (see table below), `default`, or `all` |
| `--no-diff` | | Show raw key/value format for Edit tool records instead of unified diff |
| `--max-line-width <n>` | 200 | Truncate long lines to this width (0 = unlimited) |
| `--max-results <n>` | 50 | Maximum number of results (search / memory search) |
| `--subagents` | | Include subagent transcripts (sessions/last/projects/dump/tail) |
| `--json` | | Output as JSON |

Date values are git-compatible: `yesterday`, `'2 days ago'`, `2026-03-24`, `Monday`, `'last week'`, etc.

The project path is resolved to a canonical absolute path and matched against the directory names in `~/.claude/projects/` and every claudex account.

**Content types** for `-t/--targets`:

| Value | Searches |
|-------|----------|
| `user` | User messages |
| `assistant` | Assistant text responses |
| `thinking` | Assistant thinking blocks |
| `bash-command` | Bash commands sent by the assistant |
| `bash-output` | Bash command output / tool results from Bash |
| `tool-use` | Tool use inputs (any tool) |
| `tool-result` | Tool results (non-Bash tools) |
| `subagent-prompt` | Subagent prompts |
| `compact-summary` | Compact/continuation summaries |
| `queue-operation` | Queue operations |
| `custom-title` | User-set session titles |
| `ai-title` | AI-generated session titles |
| `system` | System messages (internal) |
| `file-history-snapshot` | File history snapshots (internal) |
| `file-history-delta` | Individual file history updates (internal) |

Use `TYPE.SUBTYPE` for narrower filters (e.g. `system.away_summary`, `tool-use.Edit`). The keyword `default` selects standard types (including session titles); `all` includes internal types.

### `claugrep search`

```
claugrep search [OPTIONS] <PATTERN>
```

Searches transcript content for `PATTERN`. By default the pattern is tried first as a regular expression and, if it is invalid regex, falls back to a literal string match. Accepts the global options listed above.

**Search-specific options:**

| Flag | Default | Description |
|------|---------|-------------|
| `-C, --context <n>` | 0 | Context lines around each match |
| `-B, --before-context <n>` | 0 | Context lines before each match |
| `-A, --after-context <n>` | 0 | Context lines after each match |
| `--around-records <n>` | | Record-level context: N records before + N after the match |
| `--before-records <n>` | | Record-level context: N records immediately before the match |
| `--after-records <n>` | | Record-level context: N records immediately after the match |
| `--records <spec>` | | Record-level context spec: signed offsets & ranges (see below) |
| `--records-type <types>` | | Count and display record context only over these types |
| `-i, --ignore-case` | | Case-insensitive search |
| `-F, --fixed-strings` | | Treat pattern as a fixed string (no regex interpretation) |
| `-E, --extended-regexp` | | Treat pattern as an extended regular expression (no literal fallback) |
| `-l, --list` | | Print only session file paths that contain matches (exits 1 if none); alias `--sessions-with-matches` |

**Edit tool diffs:** When a `tool-use` match is an Edit tool call, the result is rendered as a unified diff by default (old lines prefixed `-`, new lines `+`). Pass `--no-diff` to see the raw `file_path` / `old_string` / `new_string` key-value format instead.

**Record-level context:** `-A/-B/-C` grow the matched *record* with extra *lines* from inside that record. `--around-records`/`--before-records`/`--after-records` instead pull in neighboring *records* of the session (the preceding/following user prompt, assistant turn, tool call, etc.) as additional context blocks around the match.

For precise selection, `--records <SPEC>` accepts:

- a signed integer: `5` (5th record after the match), `-3` (3rd before)
- an inclusive range: `1..5` (records 1 through 5 after), `-3..-1` (3rd through 1st before), `-3..3` (window spanning the match)
- comma-separated combinations: `-3,-1,2,5` or `-5..-3,3..5`

Offset `0` refers to the match itself and is silently ignored — the matched record is always shown.

With `--records-type <types>`, offsets advance only over records of the given types; intermediate records of other types are *hidden* from the output. This is how you ask for "the previous user prompt" (`--records=-1 --records-type=user`) or "the next two assistant turns" (`--records=1..2 --records-type=assistant`), skipping over tool uses and other noise in between.

When `--json` is combined with any record-context flag, each match is wrapped as `{"match": <raw entry>, "context": [{"offset": <n>, "entry": <raw entry>}, ...]}` so consumers can tell match and context apart. Without record-context flags, `--json` keeps its legacy one-raw-entry-per-line format.

**Session offsets:** `--session 0` or `--session -1`, `--session -2` … select relative to the most recent session (0 = latest, -1 = previous, …). `--session 1`, `--session 2` … select from the oldest session forwards (1-based).

**Git worktree support:** When run inside a git repository that has worktrees, `claugrep search` automatically includes sessions from all worktrees of that repository.

### `claugrep sessions`

```
claugrep sessions [GLOBAL OPTIONS]
```

Lists sessions for a project (or every project, with `--all-projects` / `-P`), newest first. Each row shows the session's title next to its ID — the user-set custom title if there is one, otherwise the auto-generated AI title. The JSON output carries this as a `title` field (`null` when the session has neither). Subagent sessions are hidden by default; pass `--subagents` to include them. With `--all-projects`/`-P`, output is grouped by project (per-project header in plain text, `[{project, sessions[]}, ...]` in JSON).

### `claugrep projects`

```
claugrep projects [-s|--sessions]
```

Lists all known projects under `~/.claude/projects/` and every claudex account, showing session count and latest modification time.

| Flag | Description |
|------|-------------|
| `-s, --sessions` | Also list sessions nested under each project (indented in plain text; `sessions` array in JSON) |

When multiple accounts are configured via claudex, projects are annotated with their account name. Pass `--subagents` to include subagent rows in the `--sessions` listing.

### `claugrep last`

```
claugrep last [-n N] [GLOBAL OPTIONS]
```

Shows the last N content records, sorted by timestamp. Defaults to the current project; pass `--all-projects` for the cross-project activity feed (the previous default).

| Flag | Default | Description |
|------|---------|-------------|
| `-n, --last <n>` | 20 | Number of records to show |

### `claugrep dump`

```
claugrep dump [GLOBAL OPTIONS] [SESSION]
```

Dumps the content of a session as plain text. `SESSION` is a UUID prefix, numeric offset (e.g. `-1` for the previous session, `0` for the latest), or `all` (default: `0`). The same selector can be passed as `--session <id>` instead of the positional argument; mixing both forms with non-default values is an error.

`--all-projects` and `-P` are not accepted (single-session command).

### `claugrep tail`

```
claugrep tail [-n N] [-f] [GLOBAL OPTIONS] [SESSION]
```

Shows the last N content records of a session, sorted by timestamp. Optionally follows the session file for new records as they arrive (like `tail -f`). `SESSION` defaults to `0` (the latest session) and may also be supplied via `--session`.

| Flag | Default | Description |
|------|---------|-------------|
| `-n, --lines <n>` | 10 | Number of records to show |
| `-f, --follow` | | Follow the session file for new records (polls every 200 ms) |

`--all-projects` and `-P` are not accepted (single-session command); this also blocks `tail -f --all-projects` transitively.

### `claugrep memory dump`

```
claugrep memory dump [--no-subdirs] [-l|--files-only] [GLOBAL OPTIONS]
```

Prints every markdown instruction or memory file available to the selected backend. For Codex this includes `AGENTS.md` plus the native `$CODEX_HOME/memories` tree; for Grok it includes project rules plus global and workspace-native memory. Single-project only — `--all-projects`/`-P` are rejected.

### `claugrep memory search`

```
claugrep memory search [OPTIONS] <PATTERN>
```

Searches markdown memory files for `PATTERN`. Single-project only — `--all-projects`/`-P` are rejected.

| Flag | Description |
|------|-------------|
| `-C/-B/-A` | Line-level context flags (same semantics as `search`) |
| `-i/-F/-E` | Case-insensitive / fixed-string / extended regex |
| `--no-subdirs` | Exclude instruction files in project subdirectories; native memory stores are unaffected |
| `-l, --list` | Print only file paths with matches (alias `--files-with-matches`) |

## Examples

```sh
# Search user messages across all sessions in the current project
claugrep search "cargo build" --targets user

# Search for a regex pattern in bash commands
claugrep search "git (push|pull)" --targets bash-command

# Case-insensitive search in assistant responses
claugrep search "TODO" --targets assistant --ignore-case

# Search for a literal string (no regex)
claugrep search "file[0]" --fixed-strings

# Show 2 context lines around each match
claugrep search "serde_json" -C 2

# Show 3 surrounding records (whole user/assistant/tool records, not just lines)
claugrep search "serde_json" --around-records 3

# Show the next user prompt after each matching bash command
claugrep search "cargo test" --targets bash-command --records=1 --records-type=user

# Show the previous user prompt and the next one, skipping any tool/assistant records between
claugrep search "error" --records=-1,1 --records-type=user

# Show the 3rd through 5th records after the match
claugrep search "TODO" --records=3..5

# Search a specific project
claugrep search "feature request" --targets user --project ~/code/my-project

# Search only the most recent session
claugrep search "error" --session 0

# Search only the previous session (second most recent)
claugrep search "error" --session -1

# List all session file paths that mention "tmux"
claugrep search "tmux" --targets user --sessions-with-matches

# Output matches as JSON for scripting
claugrep search "regex" --json | jq '.[].matchedLines[].line'

# Search across all projects
claugrep search "TODO" --all-projects

# Search only projects whose path matches a pattern
claugrep search "fix" --project-regexp "my-project|other-project"

# Filter sessions by date
claugrep search "error" --after yesterday
claugrep search "error" --after "2 days ago" --before today

# List sessions for a project
claugrep sessions --project ~/code/my-project

# List all known projects
claugrep projects

# List all projects with their sessions
claugrep projects --sessions

# Show recent activity in the current project
claugrep last -n 10

# Show recent activity across all projects
claugrep last -n 10 --all-projects

# List sessions across every project (grouped by project)
claugrep sessions --all-projects

# Dump the latest session (user + assistant messages)
claugrep dump 0 --project ~/code/my-project

# Dump all bash commands from the previous session
claugrep dump -1 --targets bash-command --project ~/code/my-project

# Dump everything from session with UUID prefix abc123
claugrep dump abc123 --targets user,assistant,bash-command,bash-output

# Show the last 5 records of the current session
claugrep tail -n 5

# Follow the current session live (like tail -f)
claugrep tail -f

# ── Antigravity CLI (agy) backend ──────────────────────────────────────────

# Search agy sessions only
claugrep --backend agy search "auth" -t user,assistant

# Search agy shell commands and outputs (including background tasks)
claugrep --backend agy search "cargo test" -t bash-command,bash-output

# List agy sessions with titles for the current project
claugrep --backend agy sessions

# ── Grok Build backend ─────────────────────────────────────────────────────

# Search Grok sessions only
claugrep --backend grok search "auth" -t user,assistant

# Search Grok terminal commands and finalized output
claugrep --backend grok search "cargo test" -t bash-command,bash-output

# Search Grok plans, hooks, retries, and background-task lifecycle
claugrep --backend grok search "release" -t progress

# Search complete Grok compaction summaries
claugrep --backend grok search "earlier decision" -t compact-summary

# Search Grok's project rules and native memory
claugrep --backend grok memory search "release checklist"

# ── opencode backend ────────────────────────────────────────────────────────

# Search opencode sessions only (skip the opencode.db auto-detection)
claugrep --backend opencode search "auth" -t user

# Dump the latest opencode session's bash commands + outputs
claugrep --backend opencode dump 0 -t bash-command,bash-output

# List every project claugrep can see (backend-tagged when needed)
claugrep projects
```

## Development

```sh
# Build
cargo build

# Run unit tests
cargo test --bin claugrep

# Run all unit and isolated integration tests
cargo test
```

Integration tests in `tests/integration.rs` drive stateful local backend doubles in
`tests/support/mod.rs`. Tests create sessions, send user and assistant messages,
and start and finish tool calls. The doubles produce native Claude, Codex, Grok,
OpenCode v2, and Antigravity stores under a temporary home, including metadata,
timestamps, appended JSONL records, and SQLite updates. The real claugrep binary
then discovers and reads those stores through its normal CLI. No checked-in
transcript snapshots, local agent installations, or accounts are needed.

The same doubles keep producing data during `tail -f` tests, including a tool
completion after a newer message arrives. Follower tests synchronize through
observed records and clean up child processes even on failure. Backend-specific
suites additionally exercise legacy schemas, malformed records, and format edge
cases. Test commands isolate home and XDG paths and clear backend overrides.

A separate real-data smoke test is opt-in: `cargo test --test live -- --ignored`.
It requires a successful CLI exit and valid JSON; it is not run by default.

### Adding a backend

Implement the `Source` trait (`src/source.rs`) — `discover_projects`, `discover_sessions`, `extract_content`, `follow`, and `discover_memory_files` — in a new `src/backends/<name>.rs`, returning the shared `ExtractedContent` / `SessionFile` / `ProjectInfo` types. Override `session_title` when titles live outside the transcript itself. Register an instance in `main`'s source-construction block (and add it to the `--backend` enum if you want explicit selection). `MultiSource` handles merging and per-session dispatch automatically.
