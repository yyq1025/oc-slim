# oc-slim

The server of opencode 2.6.7, rewritten in Rust with less in it. The interface of opencode works with it as it is.

How we know that it behaves the same: 94 scenarios were recorded with a trimmed copy of the original server, and have to give
the same replies, events, model input and database rows here. 94 more were recorded with the released opencode 2.6.7, for what the
copy says nothing about: old data, single models, settings, and what goes wrong. See [`conformance/`](conformance).

## This is an experiment

oc-slim has no interface of its own. It takes the place of the server behind [opencode](https://opencode.ai), and **reads and writes
your real opencode sessions**. Know the risks before you start it:

- It is a rewrite, and little used so far. A mistake in it can damage or lose sessions.
- It makes no backup. To make one first:

  ```bash
  sqlite3 ~/.local/share/opencode/opencode.db "VACUUM INTO '$HOME/opencode-backup.db'"
  ```

- As with opencode, the agent changes files and runs commands on your computer.
- Some things of opencode are missing. [Below](#what-to-know) is what we know of.
- It is not made or supported by the people of opencode.

## Run

Install opencode 2.6.7:

```bash
curl -fsSL https://opencode.ai/v2/install | bash -s -- --version 2.6.7
```

Then, with Rust installed:

```bash
cargo install --path . --locked
oc-slim --as-opencode
```

Once there is a release, `install.sh` does the same without Rust. It downloads the program for macOS or Linux, checks it, and puts it
into `~/.local/bin`. To make a release, push a tag such as `v0.1.0`.

This opens opencode in the current folder, with your settings, accounts and sessions. From then on, plain `opencode` in any folder
uses this server, also `opencode -s` to go on with a session, until the server stops, for example with the computer.

| Command | What it does |
|---|---|
| `oc-slim --as-opencode [folder or options of opencode]` | opens the interface, like `opencode`. Starts the server in the background if needed |
| `oc-slim serve --as-opencode` | runs only the server, until Ctrl+C, like `opencode serve` |
| `oc-slim stop` | stops it. opencode uses its own server again |

Without `--as-opencode`, nothing is started, so that nobody takes the place of opencode by accident.

Why use it: with ten sessions answering at once it took 19 MB of memory, and opencode 2.6.7 took 189 MB (macOS on Apple silicon,
`bun conformance/memory.ts run-10-same`).

## What to know

- It has only been used on macOS with an Apple chip. It is written for Linux too, but was never tried there.
- It works with opencode 2.6.7 and with no other version.
- If opencode was never used on this computer, oc-slim makes its database. An opencode that is installed later goes on with it.
  What older versions left is taken over by opencode itself: open opencode 2.6.7 once first.
- It refuses while opencode works on a session (`--force` interrupts that work, and it goes on here), and if the database
  is of an older or newer opencode. opencode keeps running then.
- The desktop app of opencode finds this server too. Sending messages basically works there, but **better leave its settings alone**:
  some of them need things that are missing here. Automations and voice do not work either.
  To use all of the app, run `oc-slim stop` first. An update of the app puts opencode's own server back.
- After `oc-slim stop`, an open interface, or the next `opencode`, starts opencode's own server again.
- An opencode of another version puts its own server back as soon as it is opened.
- Open terminals of opencode end when its server stops.
- Server plugins of opencode do not run, and opencode's remote access is off.
- Sessions with a model behind a subscription login can be read. To go on, choose a model with an API key.
- Tools that are missing: making pictures and videos, `classify`, automations, starting or moving a session from within a session,
  and worktrees. The skill for the browser is missing too.
- Only the terminal interface and `opencode run`, `session`, `models`, `mcp`, `service` and `stats` have tests.
  Worktrees, pairing and the limits of an OpenCode plan (`/usage`) do not work in the terminal either.

How it works: opencode's server writes its address, version and password to `~/.local/state/opencode/service.json`, and
its clients look there. `service.rs` ends the server named in that file and puts its own entry in,
and a second one in `~/.local/state/oc-slim`, by which `oc-slim stop` knows it. If another server does
the same to us, we stop.
`session/stored.rs` reads messages that older versions of opencode stored in other shapes, and never rewrites them.

`bun conformance/takeover.ts` tests all of this with the installed opencode in folders of its own, and
`bun conformance/launch.ts` tests how it opens and stops.

These variables of opencode work as they do there (with `serve --own`, they begin with `OC_SLIM_`): `OPENCODE_CONFIG`,
`_CONFIG_CONTENT`, `_DISABLE_PROJECT_CONFIG`, `_DISABLE_CLAUDE_CODE`, `_DISABLE_CLAUDE_CODE_PROMPT`, `_DISABLE_CLAUDE_CODE_SKILLS`,
and `_FLAGS`, of which only `project_overlay` does something. These are ours:

| Variable | Meaning |
|---|---|
| `OC_SLIM_LOG` | what to log, for example `debug` |
| `OC_SLIM_DISABLE_MODELS_FETCH` | keeps the model catalog that was built in instead of asking models.dev for a newer one |
| `OC_SLIM_PTY_BIN` | another `opencode-pty` than the one that comes along |

## Compare with the reference

```bash
cargo build && bun conformance/run.ts --prefix OC_SLIM --server "$PWD/target/debug/oc-slim serve --own --port {port} --resume"
```

All 94 scenarios give the same result. So do all 94 comparisons with the released opencode:

```bash
bun conformance/official.ts "$PWD/target/debug/oc-slim serve --own --port {port} --resume" OC_SLIM
```

`oc-slim serve --own` is for such tests. The server then stays away from opencode: its settings are in `~/.config/oc-slim` (or `OC_SLIM_CONFIG_DIR`),
its database is `~/.local/share/oc-slim/oc-slim.db` (or `OC_SLIM_DB`), it listens on port 4096, and it prints a random password unless
`OC_SLIM_SERVER_PASSWORD` is set. The user name is `opencode`.

`conformance/random.ts` and `conformance/races.ts` click at random and at the same moment, also with crashes in between. `conformance/order.ts` holds the server at the worst moment, to see what happens then.

## How much code

Lines of the server without tests, comments and blank lines:

| | Server | Model SDK |
|---|---|---|
| opencode 2.6.7 | 143,000 | 32,000 |
| The trimmed copy it was recorded with | 116,000 | 32,000 |
| oc-slim | 31,000 | the official Rust one, as a crate |

This does not say that Rust takes less code. oc-slim does less: it has no plugins, no logins in the browser, and not everything that
opencode does for single providers. The trimmed copy lost only what was easy to take out, and still has code that never runs. Both use
other libraries that are not counted. Counted for opencode: `core`, `server`, `protocol`, `schema`, `codemode`, `util` and `plugin`.

## Code

| Place | What it does |
|---|---|
| `main.rs`, `paths.rs` | start and stop, folders |
| `launch.rs` | opens the interface with the server in the background, and stops it |
| `service.rs` | tells clients where the server is, and takes the place of opencode |
| `http/` | login, other web sites, one thin function per endpoint |
| `input.rs` | reads bodies and queries into structs and says what does not fit and where |
| `config/` | finds, reads, watches and edits settings files |
| `lists.rs`, `watch.rs` | tells clients when the agents, commands or skills of a folder change; watches folders |
| `project.rs`, `git.rs` | which project a folder belongs to |
| `db/`, `event.rs` | the database, and the events that go out once a change is stored |
| `session/` | sessions and their messages; `change.rs` is the only place that writes them |
| `run/` | the work on a session: `turns.rs` decides who works when, `mod.rs` does the work, `step.rs` asks the model once, `request.rs` says what, `instructions.rs` keeps the system prompt; then one file for each thing that can be done with a session: `send`, `slash` (commands), `rewind`, `turn_diff`, `fork`, `relocate`, `generate`, `title`, `background`, `subagent`, `goal` |
| `run/limits.rs`, `run/sight.rs` | how many pictures and other files a provider takes, and what is left out |
| `run/guides.rs`, `switches.rs` | instructions from files and web pages; environment variables and flags |
| `run/compaction.rs`, `run/ahead.rs` | sums up a conversation that gets too long, and does so before it is needed; `estimate.rs` guesses sizes |
| `attachment.rs`, `media.rs` | files that come along with a message; large pictures are made smaller |
| `skill/`, `command.rs`, `markdown.rs` | skills and commands from the user's folders |
| `job.rs`, `lock.rs` | what runs in the background; locks by name |
| `pause.rs` | places where tests can hold the server; not in releases |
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
| `shell/` | runs commands; `parse.rs` and `scan/` find out what a script would do |
| `snapshot.rs` | remembers the files before and after each step in a git folder of its own |

At most one task works on a session. It holds a cancellation token, and everything it starts is a future it polls, so
stopping it drops all of that. The column `doorbell` says that a session has something to do. It is written together with
the message, so a crash cannot lose it, and once it is stored somebody looks at the session by itself. Only `run/turns.rs` touches it: the
execution on duty may take it until it is stopped, and a stop silences it in the same transaction.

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
- Tool servers cannot be told who the user is (`identity` in the settings).
- OpenAI is asked with one HTTP request after another; opencode keeps a WebSocket open.
- Models that the Rust SDK cannot reach are left out of the list.
- Skills are not fetched from web addresses, and there are no references to other repositories.
- Tool servers: one connection for each folder instead of a shared one; no MCP Apps, Skills or Events.
- Terminals: `get`, `read`, `shutdown` and `handoff` are missing. They end together with this server.
- The picture that a tool returned goes to Chat Completions models without its name (version 0.1.1 of the SDK).
- PDF files that need a password are sent as they are.
- Code Mode is the one that released versions of opencode have. What is behind its experimental switches is missing:
  scripts that go on in the background or after a restart, `agent()` and `llm()`, variables that stay between scripts,
  `path` and `Bun`, and `opencode://` addresses in `fetch`.
- A regular expression in a script that tries very many ways, such as `^(a+)+$` on a long text that does not fit, cannot be stopped.
  The session stays busy and a processor core is in use until the server ends. opencode gives up after about a second. This waits for
  releases of `regress` ([#140](https://github.com/ridiculousfish/regress/issues/140)) and `psychoscript`
  ([#80](https://github.com/anomalyco/psychoscript/pull/80)).

## What comes along

- The prompts, the texts of tools and skills, and the database schema come from [opencode](https://github.com/anomalyco/opencode),
  whose interface and behaviour this program follows. MIT license, see `LICENSE-opencode`.
- `pty/`: `opencode-pty` 0.6.1 for macOS and Linux (arm64 and x64), as published on npm in `@opencode/pty-*`, only
  compressed. MIT license, see `pty/LICENSE`. It is unpacked to `~/.local/share/oc-slim/bin` when the first terminal opens.
- `src/model/catalog.bin`: the models of models.dev. To pack it again:
  `CATALOG=<snapshot.txt of opencode> cargo test pack_catalog -- --ignored`

## Crates

In use: `axum`, `tower-http` (compression), `tokio`, `serde`, `rusqlite` with `tokio-rusqlite`, `notify-debouncer-mini`,
`jsonc-parser` (edits settings and keeps comments), `etcetera` (folders), `petname`, `thiserror`, `tracing`, `clap`,
`opencode-ai` (models), `ignore`, `globset`, `grep-searcher` and `grep-regex` (parts of ripgrep), `similar` (patches),
`strsim` (names that look alike), `nucleo-matcher` (finds files), `htmd` (web pages), `rmcp` (tool servers and their
logins), `flate2`, `nix` (stops whole process groups), `image` (makes pictures smaller), `serde-saphyr` (the head of Markdown files), `walkdir`.

`psychoscript` runs the scripts of Code Mode. It is the engine that opencode uses, in its own Rust version. A script
reaches nothing but what the server hands to it. `icu_segmenter` splits languages without spaces into words.

Written by hand, because nothing ready fits: the reader of shell scripts (it follows the one of opencode, because the rules of what
needs a permission depend on it), the search services, the exact wording of input errors, the rules for other
web sites together with the CORS headers, and the IDs that sort by time.

## License

MIT, see `LICENSE`. What comes from opencode keeps its own notice, `LICENSE-opencode`.
