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

67 of the 79 scenarios give the same result: everything that belongs to a session, with files, search, commands in the
foreground and background, subagents, attachments, skills, undoing changes, summaries, forks, moves, the user's own
commands, and going on after a crash. The other 12 need what comes next:

- what is around it: agents from files, the model catalog, accounts, MCP servers, plugins, git, web search, terminals
- Code Mode

Until then the model is offered the tools `webfetch`, `websearch` and `execute` as in opencode, but they answer that they
are not available yet.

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
| `run/` | the work on a session: `mod.rs` decides when, `step.rs` asks the model once, `request.rs` says what, `instructions.rs` keeps the system prompt; then one file for each thing that can be done with a session: `send`, `slash` (commands), `rewind`, `turn_diff`, `fork`, `relocate`, `generate`, `title`, `background`, `subagent` |
| `run/compaction.rs`, `run/ahead.rs` | sums up a conversation that gets too long, and does so before it is needed; `estimate.rs` guesses sizes |
| `attachment.rs`, `media.rs` | files that come along with a message; large pictures are made smaller |
| `skill/`, `command.rs`, `markdown.rs` | skills and commands from the user's folders |
| `job.rs`, `lock.rs` | what runs in the background; locks by name |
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
- Pictures and other attachments stay in the message. opencode can keep them in files of their own.
- Providers that offer to sum up a conversation themselves are not asked to; the model always writes the summary.
- A session that is being deleted refuses new messages. In opencode they start a new turn, which the deletion waits for.

## Crates

In use: `axum`, `tower-http` (compression), `tokio`, `serde`, `rusqlite` with `tokio-rusqlite`, `notify-debouncer-mini`,
`jsonc-parser` (edits settings and keeps comments), `etcetera` (folders), `petname`, `thiserror`, `tracing`, `clap`,
`opencode-ai` (models), `ignore`, `globset`, `grep-searcher` and `grep-regex` (parts of ripgrep), `similar` (patches),
`strsim` (names that look alike), `tree-sitter-bash`, `nix` (stops whole process groups), `image` (makes
pictures smaller), `serde-saphyr` (the head of Markdown files), `walkdir`.

Planned, to be checked again when the step comes:

| Step | Crate |
|---|---|
| MCP servers, with login | `rmcp` |
| Client MCP | the WebSocket support of `axum` |
| terminals | the program `opencode-pty` 0.6.1, which comes along |
| checking tool input | `schemars`, `jsonschema` |
| Code Mode | `psychoscript` (the engine opencode uses, in its own Rust version; it can save a waiting program and go on later) |

Written by hand, because nothing ready fits: the exact wording of input errors, the rules for other web sites together
with the CORS headers, and the IDs that sort by time.
