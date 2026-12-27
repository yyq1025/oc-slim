# oc-slim

**The server of [opencode](https://opencode.ai), rewritten in Rust. Keep the interface, settings and sessions you have, with about a
seventh of the memory.**

opencode has two parts: the interface you see, and a server that does the work. oc-slim takes the place of the server, and
the interface stays the same.

This is for opencode 2.6.7. The same server goes on as the one of [Thinkite](https://github.com/thinkite/thinkite/tree/main/packages/server),
with settings and sessions of its own, which opencode's interface cannot use.

**It is not complete.** Everyday work is there: sessions, tools, permissions, subagents, skills, tool servers (MCP). Plugins, logins with
a subscription, automations and some more are missing. See [what to know](#what-to-know) and
[what is different](#different-from-opencode-on-purpose).

```mermaid
flowchart LR
    tui["opencode in the terminal"] --> server
    run["opencode run"] --> server
    app["opencode's desktop app<br/>(the basics work)"] --> server
    server["oc-slim<br/>instead of opencode's server"]
    server --> data[("your sessions<br/>and settings")]
    server --> model["models"]
    server --> tools["files, commands,<br/>tool servers"]
    style server stroke-width:3px
```

| | oc‑slim | opencode 2.6.7 | [jcode](https://github.com/1jehuang/jcode) 1.11.7 | [Crush](https://github.com/charmbracelet/crush) 1.2.1 | [pi](https://github.com/earendil-works/pi) 1.11.0 |
|---|---|---|---|---|---|
| 1 session, short tasks | **39 MB** | 294 MB | 68 MB | 91 MB | 91 MB |
| 5 sessions, short tasks | **44 MB** | 352 MB | 74 MB | 92 MB | 298 MB |
| the same, 30 seconds later | **43 MB** | 296 MB | 50 MB | 92 MB | 288 MB |
| 10 sessions, short tasks | **49 MB** | 406 MB | 78 MB | 94 MB | 556 MB |
| 5 sessions, long conversations | 76 MB | 474 MB | **73 MB** | 108 MB | 376 MB |
| the same, 30 seconds later | **58 MB** | 330 MB | 70 MB | 92 MB | 363 MB |
| Start | **0.05 s** | 0.91 s | 0.08 s | 0.08 s | 0.66 s |

Memory of the servers, without an interface, on Linux x64 with 2 cores (medians). pi has no server, so each session is a process. A script played the model, so that all had the same to do: five turns,
or thirty with files to read. With a real model (DeepSeek V4.1 Flash, one run each) it was 43 MB, and 322 MB for opencode. Part of the
difference is that [oc-slim does less](#different-from-opencode-on-purpose). Try it yourself: [`conformance/memory.py`](conformance).

## Before you start

This is an experiment, and it **reads and writes your real opencode sessions**.

- It is a rewrite, and little used so far. A mistake in it can damage or lose sessions. It makes no backup. To make one first:

  ```bash
  sqlite3 ~/.local/share/opencode/opencode.db "VACUUM INTO '$HOME/opencode-backup.db'"
  ```

- It works with opencode **2.6.7** and with no other version.
- Models need an API key. Subscription logins, such as ChatGPT or GitHub Copilot, and plugins do not work.
- As with opencode, the agent changes files and runs commands on your computer.
- It is not made or supported by the people of opencode.
- Most of the code was written by Claude. It is [compared with opencode](#how-it-is-compared-with-opencode) in 188 tests, but they cannot find everything.

## Install

First opencode 2.6.7, then oc-slim, for macOS or Linux:

```bash
curl -fsSL https://opencode.ai/v2/install | bash -s -- --version 2.6.7
```

```bash
curl -fsSL https://raw.githubusercontent.com/yyq1025/oc-slim/main/install.sh | sh
```

The script checks the download and puts the program into `~/.local/bin`. With Rust, `cargo install --path . --locked` in a copy of
this repository does the same.

## Use

```bash
oc-slim --as-opencode
```

This opens opencode in the current folder, with your settings, accounts and sessions. From then on, plain `opencode` in any folder
uses this server, also `opencode -s` to go on with a session, until the server stops, for example with the computer.

| Command | What it does |
|---|---|
| `oc-slim --as-opencode [folder or options of opencode]` | opens the interface, like `opencode`. Starts the server in the background if needed |
| `oc-slim serve --as-opencode` | runs only the server, until Ctrl+C, like `opencode serve` |
| `oc-slim stop` | stops it. opencode uses its own server again |

Without `--as-opencode`, nothing is started, so that nobody takes the place of opencode by accident.

### For scripts and other agents

```bash
oc-slim --as-opencode run "What does this project do?"
```

This is `opencode run` with oc-slim behind it, and takes the same options. Runs at the same time share one server: three took about
140 MB together, and a single one with opencode's own server about 230 MB (macOS). While oc-slim is running, plain `opencode run`
uses it too.

Nobody is there to answer, so whatever needs permission is refused. `--auto` allows it instead, except what your settings deny.

## What to know

- It has been used on macOS with an Apple chip. On Linux (x64) it was installed and did the work of the table above, but nobody
  has used it there day by day. Builds for other computers have not been tried.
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

These variables of opencode work as they do there (with `serve --own`, they begin with `OC_SLIM_`): `OPENCODE_CONFIG`,
`_CONFIG_CONTENT`, `_DISABLE_PROJECT_CONFIG`, `_DISABLE_CLAUDE_CODE`, `_DISABLE_CLAUDE_CODE_PROMPT`, `_DISABLE_CLAUDE_CODE_SKILLS`,
and `_FLAGS`, of which only `project_overlay` does something. These are ours:

| Variable | Meaning |
|---|---|
| `OC_SLIM_LOG` | what to log, for example `debug` |
| `OC_SLIM_DISABLE_MODELS_FETCH` | keeps the model catalog that was built in instead of asking models.dev for a newer one |
| `OC_SLIM_PTY_BIN` | another `opencode-pty` than the one that comes along |

## How it is compared with opencode

The aim is that it behaves the same, apart from [what is different on purpose](#different-from-opencode-on-purpose). These tests look
for differences. They do not prove that there are none, so please report what you find.

94 scenarios were recorded with a trimmed copy of the original server, and have to give the same replies, events, model input and
database rows here. 94 more were recorded with the released opencode 2.6.7, for what the copy says nothing about: old data, single
models, settings, and what goes wrong. Other tests click at random and at the same moment, and stop the server in between. How to run
them is in [`conformance/`](conformance), and how the program is built in [`CODE.md`](CODE.md).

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

## License

MIT, see `LICENSE`. What comes from opencode keeps its own notice, `LICENSE-opencode`.
