# oc-slim

A small agent server in Rust with the HTTP interface of opencode 2.6.7, so clients of opencode can talk to it. The name
is provisional. It replaces the trimmed TypeScript server in `../opencode-slim` step by step; that server is the
reference for how everything behaves.

## Run

```bash
cargo run -- --port 4096
```

It prints a random password unless `OC_SLIM_SERVER_PASSWORD` is set. The user name is `opencode`.

| Variable | Meaning |
|---|---|
| `OC_SLIM_SERVER_PASSWORD` | password of the server |
| `OC_SLIM_CONFIG_DIR` | folder of the user's settings, by default `~/.config/oc-slim` |
| `OC_SLIM_DB` | database file, by default `~/.local/share/oc-slim/oc-slim.db` |
| `OC_SLIM_LOG` | what to log, for example `debug` |

Settings files keep opencode's names (`opencode.json`, `opencode.jsonc`, `.opencode/`), so projects need no changes.

## Compare with the reference

```bash
cargo build && cd ../opencode-slim && bun conformance/run.ts --prefix OC_SLIM --server "$PWD/../oc-slim/target/debug/oc-slim --port {port} --resume"
```

35 of the 57 scenarios give the same result: sessions, projects, settings, messages, titles, files, search, commands,
approvals, questions, stopping, and going on after a crash. The others need what comes next:

- the rest of a session: background commands, subagents, attachments, undoing changes, compaction, forks, commands
- what is around it: agents and skills from files, the model catalog, accounts, MCP servers, plugins, git
- Code Mode

Until then the model is offered the tools `skill`, `subagent`, `webfetch`, `websearch` and `execute` as in opencode, but
they answer that they are not available yet. Messages with files, agents or skills are refused.

`conformance/random.ts` and `conformance/races.ts` click at random and at the same moment, also with crashes in between.

## Code

| Place | What it does |
|---|---|
| `main.rs`, `paths.rs` | start and stop, folders |
| `http/` | login, other web sites, one thin function per endpoint |
| `input.rs` | reads bodies and queries into structs and says what does not fit and where |
| `config/` | finds, reads, watches and edits settings files |
| `project.rs`, `git.rs` | which project a folder belongs to |
| `db/`, `event.rs` | the database, and the events that go out once a change is stored |
| `session/` | sessions and their messages; `change.rs` is the only place that writes them |
| `run/` | the work on a session: `mod.rs` decides when, `step.rs` asks the model once, `request.rs` says what, `instructions.rs` keeps the system prompt, `title.rs` |
| `model/`, `agent/` | models and agents from the settings |
| `tool/` | one file for each tool; `Tool` is the trait, and `mod.rs` checks the input, the rules and the size of the output |
| `permission.rs`, `form.rs` | what the user is asked |
| `shell/` | runs commands; `parse.rs` finds out what a script would do |
| `snapshot.rs` | remembers the files before and after each step in a git folder of its own |

At most one task works on a session. It holds a cancellation token, and everything it starts is a future it polls, so
stopping it drops all of that. The column `doorbell` says that a session has something to do. It is written together with
the message, so a crash cannot lose it.

A change of a session is one `Change`. `record` numbers it, stores it and announces it in one transaction, so clients
never hear of something that is not stored.

## Different from opencode on purpose

- Settings in the format of opencode 1 are not read, except `small_model`.
- Settings managed by a company (system folder, macOS profiles, Windows policies) are not read.
- A session's folder given as a relative path is taken as is; opencode fails with status 500.
- Event feeds are not compressed.
- A session that is being deleted refuses new messages. In opencode they start a new turn, which the deletion waits for.

## Crates

In use: `axum`, `tower-http` (compression), `tokio`, `serde`, `rusqlite` with `tokio-rusqlite`, `notify-debouncer-mini`,
`jsonc-parser` (edits settings and keeps comments), `etcetera` (folders), `petname`, `thiserror`, `tracing`, `clap`,
`opencode-ai` (models), `ignore`, `globset`, `grep-searcher` and `grep-regex` (parts of ripgrep), `similar` (patches),
`strsim` (names that look alike), `tree-sitter-bash`, `nix` (stops whole process groups).

Planned, to be checked again when the step comes:

| Step | Crate |
|---|---|
| MCP servers, with login | `rmcp` |
| Client MCP | the WebSocket support of `axum` |
| checking tool input | `schemars`, `jsonschema` |
| images | `image` |
| Code Mode | `psychoscript` (the engine opencode uses, in its own Rust version; it can save a waiting program and go on later) |

Written by hand, because nothing ready fits: the exact wording of input errors, the rules for other web sites together
with the CORS headers, and the IDs that sort by time.
