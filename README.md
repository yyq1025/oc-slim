# oc-slim

A small agent server in Rust with the HTTP interface of opencode 2.6.7, so clients of opencode can talk to it. The name
is provisional. It replaces the trimmed TypeScript server in `../opencode-slim` step by step; that server is the
reference for how everything behaves.

## Run

It has no interface of its own. Install [opencode](https://opencode.ai) 2.6.7 first; its terminal interface works with this
server.

```bash
cargo install --path .
oc-slim tui
```

This opens the interface in the current folder. As with `opencode`, `oc-slim tui ~/project` opens it in another
one, `-c` goes on with the last session, and `/cd` changes the folder later. If the server is not running, it is started in the background. It
stays when the interface is closed, so that work goes on.

```bash
oc-slim stop
```

What is cut off goes on with the next `oc-slim tui`. The log of the last start is `~/.local/state/oc-slim/service.log`.

Without `tui` the server runs in the foreground, until Ctrl+C:

```bash
oc-slim --port 4096
```

It prints a random password unless `OC_SLIM_SERVER_PASSWORD` is set. The user name is `opencode`.

| Variable | Meaning |
|---|---|
| `OC_SLIM_SERVER_PASSWORD` | password of the server |
| `OC_SLIM_CONFIG_DIR` | folder of the user's settings, by default `~/.config/oc-slim` |
| `OC_SLIM_DB` | database file, by default `~/.local/share/oc-slim/oc-slim.db` |
| `OC_SLIM_LOG` | what to log, for example `debug` |
| `OC_SLIM_DISABLE_MODELS_FETCH` | keeps the model catalog that was built in instead of asking models.dev for a newer one |
| `OC_SLIM_PTY_BIN` | another `opencode-pty` than the one that comes along |

Settings files keep opencode's names (`opencode.json`, `opencode.jsonc`, `.opencode/`), so projects need no changes.

## In the place of opencode

> **Experimental.** `--as-opencode` stops the running opencode server and reads and writes your real opencode sessions.
> No backup is made. If you want one, make it first:
>
> ```bash
> sqlite3 ~/.local/share/opencode/opencode.db "VACUUM INTO '$HOME/opencode-backup.db'"
> ```
>
> Why use it: with ten sessions answering at once it took 19 MB of memory, and opencode 2.6.7 took 189 MB (macOS on
> Apple silicon, `bun conformance/memory.ts run-10-same` in `../opencode-slim`).

```bash
oc-slim tui --as-opencode
```

From then on, plain `opencode` in any folder works as always, only with this server behind it: `oc-slim tui` is not needed again
until the server stops, for example with the computer. It uses opencode's settings, accounts, sessions,
port and password. It works with opencode 2.6.7 and with no other version.

- It refuses while opencode works on a session (`--force` interrupts that work, and it goes on here), and if the database
  is of an older or newer opencode. opencode keeps running then.
- **Do not open the desktop app of opencode meanwhile.** It would find this server too, and needs much more than there is here.
- To go back, `oc-slim stop`. An open interface, or the next `opencode`, starts opencode's own server again.
- `oc-slim --as-opencode` does the same in the foreground, without an interface.
- An opencode of another version puts its own server back as soon as it is opened.
- Open terminals of opencode end when its server stops.
- Plugins written in JavaScript do not run, and opencode's remote access is off.
- Sessions with a model behind a subscription login can be read. To go on, choose a model with an API key.
- Only the terminal interface and `opencode run`, `session`, `models`, `mcp`, `service` and `stats` are tested.
  Worktrees, pairing and the limits of an OpenCode plan (`/usage`) do not work.

How it works: opencode's server writes its address, version and password to `~/.local/state/opencode/service.json`, and
its clients look there. `service.rs` ends the server named in that file and puts its own entry in,
and a second one in `~/.local/state/oc-slim`, by which `oc-slim stop` knows it. If another server does
the same to us, we stop. Without the flag, the entry goes to `~/.local/state/oc-slim`, where only `oc-slim` looks.
`session/stored.rs` reads messages that older versions of opencode stored in other shapes, and never rewrites them.

`bun conformance/takeover.ts` in `../opencode-slim` tests all of this with the installed opencode in folders of its own, and
`bun conformance/launch.ts` tests `tui` and `stop`.

## Compare with the reference

```bash
cargo build && cd ../opencode-slim && bun conformance/run.ts --prefix OC_SLIM --server "$PWD/../oc-slim/target/debug/oc-slim --port {port} --resume"
```

All 94 scenarios give the same result.

`conformance/random.ts` and `conformance/races.ts` click at random and at the same moment, also with crashes in between.

## Code

| Place | What it does |
|---|---|
| `main.rs`, `paths.rs` | start and stop, folders |
| `launch.rs` | `oc-slim tui` and `oc-slim stop` |
| `service.rs` | tells clients where the server is, and takes the place of opencode |
| `http/` | login, other web sites, one thin function per endpoint |
| `input.rs` | reads bodies and queries into structs and says what does not fit and where |
| `config/` | finds, reads, watches and edits settings files |
| `lists.rs`, `watch.rs` | tells clients when the agents, commands or skills of a folder change; watches folders |
| `project.rs`, `git.rs` | which project a folder belongs to |
| `db/`, `event.rs` | the database, and the events that go out once a change is stored |
| `session/` | sessions and their messages; `change.rs` is the only place that writes them |
| `run/` | the work on a session: `mod.rs` decides when, `step.rs` asks the model once, `request.rs` says what, `instructions.rs` keeps the system prompt; then one file for each thing that can be done with a session: `send`, `slash` (commands), `rewind`, `turn_diff`, `fork`, `relocate`, `generate`, `title`, `background`, `subagent` |
| `run/compaction.rs`, `run/ahead.rs` | sums up a conversation that gets too long, and does so before it is needed; `estimate.rs` guesses sizes |
| `attachment.rs`, `media.rs` | files that come along with a message; large pictures are made smaller |
| `skill/`, `command.rs`, `markdown.rs` | skills and commands from the user's folders |
| `job.rs`, `lock.rs` | what runs in the background; locks by name |
| `model/` | the model catalog: `catalog.bin` is what models.dev offered when it was packed, `feed.rs` fetches newer ones, `workspace.rs` asks OpenCode what its key opens (such as OpenCode Go), `package.rs` opens a provider with the SDK |
| `account/` | API keys and logins, and which methods a provider has |
| `agent/` | agents from the settings and from Markdown files |
| `vcs.rs`, `find.rs` | what git knows about a folder; finds files by parts of their names |
| `page.rs`, `websearch.rs` | web pages as Markdown; search services, and which one is used |
| `mcp/` | tool servers: `server.rs` keeps one alive, `client.rs` talks to it, `login.rs` is OAuth, `socket.rs` takes tools that a client of ours offers |
| `terminal/` | terminals beside a session: `daemon.rs` runs and asks `opencode-pty` |
| `tool/` | one file for each tool; `Tool` is the trait, and `mod.rs` checks the input, the rules and the size of the output; `check.rs` compares the input with the schema, `repair.rs` mends what is nearly right |
| `script/`, `tool/execute.rs` | Code Mode: scripts that use many tools at once. `mod.rs` is the world a script sees, `catalog.rs` and `words.rs` find tools, `signature.rs` writes schemas as TypeScript, `fetch.rs` is its `fetch`, `book.rs` keeps the list of calls that clients show |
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
- Of an OpenCode workspace, only its models are used, and not its instructions, skills, tool servers or web search. If it has
  policies, its models are left out too, because they are not enforced here.
- A session's folder given as a relative path is taken as is; opencode fails with status 500.
- Event feeds are not compressed.
- Pictures and other attachments stay in the message. opencode can keep them in files of their own; those are read.
- Providers that offer to sum up a conversation themselves are not asked to; the model always writes the summary.
- A session that is being deleted refuses new messages. In opencode they start a new turn, which the deletion waits for.
- Logins with a subscription or a browser are not there: ChatGPT, GitHub Copilot, xAI, GitLab, DigitalOcean, Google AI
  plan, Poe, Snowflake, Azure CLI, the OpenCode account. API keys work.
- Servers for models on this computer or in a company (Ollama, LM Studio, vLLM, LiteLLM and others) are not found by
  themselves. They can be written into the settings.
- Models that the Rust SDK cannot reach are left out of the list.
- Skills are not fetched from web addresses, and there are no references to other repositories.
- Tool servers: one connection for each folder instead of a shared one; no MCP Apps, Skills or Events.
- Terminals: `get`, `read`, `shutdown` and `handoff` are missing. They end together with this server.
- The picture that a tool returned goes to Chat Completions models without its name (version 0.1.1 of the SDK).
- PDF files that need a password are sent as they are.
- Code Mode is the one that released versions of opencode have. What is behind its experimental switches is missing:
  scripts that go on in the background or after a restart, `agent()` and `llm()`, variables that stay between scripts,
  `path` and `Bun`, and `opencode://` addresses in `fetch`.

## What comes along

- `pty/`: `opencode-pty` 0.6.1 for macOS and Linux (arm64 and x64), as published on npm in `@opencode/pty-*`, only
  compressed. MIT license, see `pty/LICENSE`. It is unpacked to `~/.local/share/oc-slim/bin` when the first terminal opens.
- `src/model/catalog.bin`: the models of models.dev. To pack it again:
  `CATALOG=<snapshot.txt of opencode> cargo test pack_catalog -- --ignored`

## Crates

In use: `axum`, `tower-http` (compression), `tokio`, `serde`, `rusqlite` with `tokio-rusqlite`, `notify-debouncer-mini`,
`jsonc-parser` (edits settings and keeps comments), `etcetera` (folders), `petname`, `thiserror`, `tracing`, `clap`,
`opencode-ai` (models), `ignore`, `globset`, `grep-searcher` and `grep-regex` (parts of ripgrep), `similar` (patches),
`strsim` (names that look alike), `nucleo-matcher` (finds files), `htmd` (web pages), `rmcp` (tool servers and their
logins), `flate2`, `tree-sitter-bash`, `nix` (stops whole process groups), `image` (makes pictures smaller), `serde-saphyr` (the head of Markdown files), `walkdir`.

`psychoscript` runs the scripts of Code Mode. It is the engine that opencode uses, in its own Rust version. A script
reaches nothing but what the server hands to it. `icu_segmenter` splits languages without spaces into words.

Written by hand, because nothing ready fits: the search services, the exact wording of input errors, the rules for other
web sites together with the CORS headers, and the IDs that sort by time.
