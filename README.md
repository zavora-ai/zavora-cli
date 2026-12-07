# Zavora CLI

[![Crates.io](https://img.shields.io/crates/v/zavora-cli.svg)](https://crates.io/crates/zavora-cli)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Zavora is an ADK-Rust 3.0 coding agent for the terminal. It keeps routine implementation work on an efficient worker model and brings in a stronger planning model only when a task needs architectural reasoning or a material replan.

![The Zavora terminal workspace](https://raw.githubusercontent.com/zavora-ai/zavora-cli/main/docs/images/welcome.jpg)

The workspace is built for long sessions: streamed Markdown and code, retained tool activity, context usage, model-role status, multiline editing, and in-place approvals for consequential actions. It adapts from a side-by-side wide layout to a compact stacked layout without losing the active conversation.

```text
Developer ──► worker agent ──► files · shell · MCP · sessions
                    │
                    └── complex work ──► bounded planner agent
```

## Install

Zavora v2 requires Rust 1.95 or newer when building from source.

```bash
cargo install zavora-cli
```

Prebuilt release wrappers are also available:

```bash
npm i -g @zavora-ai/zavora-cli
brew install zavora-ai/tap/zavora-cli
```

## Start

Choose a provider and store its key in the operating-system credential vault:

```bash
zavora-cli setup
zavora-cli chat
```

Or provide a key for the current shell. With no provider configured, Zavora uses the provider whose key is set, Anthropic first:

```bash
export ANTHROPIC_API_KEY="..."
zavora-cli chat
```

An interactive terminal opens the retained workspace automatically. The worker route, active agent, BUILD or PLAN mode, conversation, tool runs, and composer stay visible as the session progresses. No tokens are spent generating a greeting.

For redirected output, a dumb terminal, or the complete line-oriented slash-command shell, use:

```bash
ZAVORA_CLASSIC=1 zavora-cli chat
```

## Moving around

```text
Shift+Tab   cycle BUILD / PLAN / AUTO (PLAN refuses changes; AUTO runs edits unasked)
Enter       send
Ctrl+J      add a line
PageUp/Down scroll half a screen
Ctrl+O/N    jump to the older / newer response
Ctrl+T/B    jump to the top / bottom of the conversation
Ctrl+P      search every action
Ctrl+L      repaint the screen
/keys       list the shortcuts this terminal can send
Esc         cancel the running turn (Ctrl+C exits when idle)
```

`PageUp` and `PageDown` move half a screen rather than a whole one, so the previous half stays on screen and you keep your place. A view scrolled away from the newest output holds its position while a response streams in, and the bottom border reports how far from the tail it is.

Several actions carry more than one chord because terminals disagree about what they forward. Apple Terminal, for instance, sends neither `Home` nor `End`, strips `Shift` from `PageUp`, and does not deliver `Ctrl`- or `Alt`-modified arrows — so the `Ctrl`+letter forms are the ones that arrive there. `/keys` lists only the shortcuts that reach the workspace on the terminal in use, and reports an action as unavailable rather than naming a key that does nothing. See [`docs/TUI.md`](docs/TUI.md#terminals-deliver-different-keys).

The mouse wheel scrolls the transcript. That costs the terminal's own click-drag selection, which is one modifier away — hold `Fn` in Apple Terminal, `Option` in iTerm2, `Shift` in most others — and `Ctrl+R` hands the mouse back entirely. [`docs/TUI.md`](docs/TUI.md#the-mouse-wheel-is-a-trade) explains why that is a real trade rather than a preference.

## Planner and worker routing

The worker owns the conversation, tools, and implementation. The planner is an ADK-Rust `AgentTool` with no mutation tools, available only to produce a concise plan for complex work.

Choose the provider with a credential alone or with `--provider` (`ZAVORA_PROVIDER`, profile `provider`); either choice routes both roles. With no provider configured, or `auto`, both roles use the provider whose credential is set, checked in this order: Anthropic, OpenAI, DeepSeek, Groq, Baseten, Meta, Gemini, Ollama. With no credential set, Zavora uses Anthropic and reports the missing `ANTHROPIC_API_KEY`. `--worker-provider` and `--planner-provider` move one role alone. Each role uses its provider's default model unless you set one:

| Provider | Worker default | Planner default |
| --- | --- | --- |
| Anthropic | `claude-sonnet-5-5` | `claude-opus-5-5` |
| OpenAI | `gpt-5.4-mini-2026-03-17` | `gpt-5.6-sol` |
| Gemini | `gemini-4-hydrogen` | `gemini-4-carbon` |
| DeepSeek | `deepseek-flash` | `deepseek-v4-pro` |
| Groq | `openai/gpt-oss-120b` | `openai/gpt-oss-120b` |
| Meta | `muse-spark-1.3` | `muse-spark-1.3` |
| Baseten | `meta-models/muse-spark-open-1026` | `meta-models/muse-spark-open-1026` |
| Ollama | `llama4` | `qwen2.5-coder` |

The planner call budget defaults to four calls for one CLI process. It is a local guardrail, not a measurement of provider-side token usage. The provider remains authoritative for account limits.

```text
$ zavora-cli models

  Model routing
  WORKER  Anthropic/claude-sonnet-5-5  routine turns, tools, and implementation
  PLANNER Anthropic/claude-opus-5-5  complex plans only · max 4 calls/process

  Anthropic models
  claude-opus-5-5                 1M      most capable, planner default ← planner
  claude-sonnet-5-5               1M      balanced, worker default ← worker
  claude-haiku-5-5                1M      fast, low-cost
```

With OpenAI on either role, `zavora-cli models` lists the OpenAI catalog by shared daily quota pool instead.

One flag moves both roles:

```bash
zavora-cli --provider openai chat
```

Roles can also be set independently:

```bash
zavora-cli \
  --worker-provider openai \
  --worker-model gpt-5.4-mini-2026-03-17 \
  --planner-provider openai \
  --planner-model gpt-5.6-sol \
  --planner-call-budget 3 \
  chat
```

Inside the workspace:

```text
/models                         show the catalog and quota pools
/worker [model]                 switch the everyday model
/planner [model]                switch the planning model
/provider <name>                switch the provider (the planner follows unless set on its own)
/planner-provider <name>        switch the planner provider alone
/status                         show the resolved runtime
```

Changing either role rebuilds the agent while preserving the current ADK session service.

## Other providers

OpenAI, Anthropic, Gemini, DeepSeek, Groq, and Ollama remain supported. The worker and planner can use different providers when both credentials are available.

```bash
# Anthropic worker with an OpenAI planner
zavora-cli \
  --worker-provider anthropic \
  --worker-model claude-sonnet-5-5 \
  --planner-provider openai \
  --planner-model gpt-5.6-sol \
  chat

# Fully local
zavora-cli \
  --worker-provider ollama --worker-model llama4 \
  --planner-provider ollama --planner-model qwen2.5-coder \
  chat
```

Credential environment variables are `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GOOGLE_API_KEY`, `DEEPSEEK_API_KEY`, and `GROQ_API_KEY`. Meta Muse uses `META_API_KEY` (provider `meta`, direct) or `BASETEN_API_KEY` (provider `baseten`, the Agentrix serving route; `BASETEN_BASE_URL` overrides the endpoint). Ollama uses `OLLAMA_HOST`, defaulting to `http://localhost:11434`.

## Profile configuration

Your settings live in `~/.zavora/config.toml`, which loads in every folder; `setup`
writes there. A project can add its own `.zavora/config.toml`, merged over yours
only once you trust the folder, and then only to tighten safety (see
[Folder trust](#folder-trust)). Role-specific settings:

```toml
[profiles.default]
worker_provider = "openai"
worker_model = "gpt-5.4-mini-2026-03-17"
planner_provider = "openai"
planner_model = "gpt-5.6-sol"
planner_call_budget = 4

session_backend = "sqlite"
session_db_url = "sqlite://.zavora/sessions.db"
mode = "ask"
```

Each role's provider comes from the first layer that sets one — the command line
and environment, then the selected agent (worker only), then the selected
profile — and within a layer a role's own setting beats the shared one:

| Layer | Worker | Planner |
|---|---|---|
| Command line, environment | `--worker-provider`, then `--provider` | `--planner-provider`, then `--provider` |
| Selected agent | the agent's `provider` | — |
| Profile | `worker_provider`, then `provider` | `planner_provider`, then `provider` |
| None of these | detected from credentials | detected from credentials |

So `--provider openai` moves both roles even when the profile `setup` wrote names
Anthropic for each, and `--planner-provider groq` keeps the planner on Groq
whatever `--provider` says. A model set beside a provider stays with it: when a
higher layer picks another provider, the role runs that provider's default model
unless a model is also given at that layer (`--worker-model`, `--model`,
`--planner-model`). `zavora-cli profiles show` names the setting that chose each
role's provider.

`model` and `--model` set the worker model. New setup runs store API keys in the
OS credential vault rather than project TOML.

## Folder trust

A repository's own configuration — `.zavora/config.toml`, agents and their hooks,
skills, plugins, MCP servers, `AGENTS.md`/`CLAUDE.md`/`GEMINI.md` instruction
files, teams — loads only after you trust its folder. The first interactive start
in such a folder lists what it would activate and asks; headless runs, `server
serve` and `mcp serve` never ask and skip it, with one line on stderr. A trusted
project can add deny and ask rules and stricter modes, but its approvals
(`approve_tool`, `always_allow`), credentials and looser modes are ignored. A
change to its hooks, MCP servers or plugins asks again.

```bash
zavora-cli trust show     # what this folder would activate, and whether it is trusted
zavora-cli trust grant    # trust it
zavora-cli --trust ask "Review the diff"   # trust it for one run (CI); or ZAVORA_TRUST_WORKSPACE=1
```

See [`docs/FOLDER_TRUST.md`](docs/FOLDER_TRUST.md).

## Search your project's files

`rag ingest` builds a local index of the files you name; the agent searches it
with `rag_search` and gets passages with their path and line range. The index is
a SQLite file under `.zavora/rag/`, and a second ingest re-reads only what
changed.

```bash
zavora-cli rag ingest docs src
zavora-cli rag search "how are releases tagged"
```

The default `lexical` embedder needs no key and sends nothing anywhere. A build
with `--features rag-local` adds a local sentence model; `--rag-embedder openai`
or `gemini` send the indexed text to that provider. See
[`docs/RAG.md`](docs/RAG.md).

## Everyday commands

```bash
zavora-cli                              # interactive chat
zavora-cli ask "Explain this workspace" # one response
zavora-cli workflow parallel "Review the API and tests"
zavora-cli ralph "Implement the accepted issue"
zavora-cli agents list
zavora-cli teams list
zavora-cli teams run frontier-delivery "Implement and independently verify this change"
zavora-cli capabilities list
zavora-cli skills list
zavora-cli skills search device
zavora-cli plugins list
zavora-cli plugins doctor --json
zavora-cli sessions list
zavora-cli mcp catalog office
zavora-cli mcp add docx-mcp
zavora-cli rag ingest docs
zavora-cli doctor
```

One-shot commands have a versioned automation surface with clean stdout,
repeatable file inputs, automatic piped stdin, stable exits, and both single
JSON and streaming JSONL output:

```bash
zavora-cli ask --output-format json --file README.md "Summarize this project"
git diff | zavora-cli ask --output-format stream-json "Review this patch"
```

See [`docs/HEADLESS.md`](docs/HEADLESS.md) for schemas, events, approvals, and
exit codes, and [`docs/REFERENCE.md`](docs/REFERENCE.md) for every command, flag,
environment variable, configuration key, and slash command.

## The Zavora team advantage

Most coding CLIs expose either one-shot subagents or a vendor-specific experimental team mode. Zavora's differentiator is a portable, multi-provider team contract: the same versioned definition can bind OpenAI, Gemini, Anthropic, DeepSeek, Groq, Ollama, imported agents, plugin agents, skills, and currently connected MCP tools while ADK-Rust enforces each relationship and the aggregate execution budget.

This separates four concerns that are usually entangled: ADK owns semantic team governance and frozen execution receipts; Zavora owns capability discovery and cross-CLI compatibility; the retained supervisor owns processes, sessions, worktrees, mailboxes, and retries; the CLI, classic chat, TUI, and JSON/JSONL surfaces share one definition. Teams can therefore be inspected and validated before a model runs instead of existing only as prompt prose.

## Capabilities the agent can turn on

### Essentials ship with the CLI

The default build links the DOCX, PowerPoint, Excel, and PDF MCP servers into
`zavora-cli`; their standard `SKILL.md` guidance is embedded and materialized into
Zavora-owned state on first discovery. Release archives also carry the pinned
`computer-use-mcp` 7.1.0 and device-management 1.7.0 companions. They are launched
through the installed Zavora executable, so users do not need matching global
commands on `PATH`.

```text
$ zavora-cli essentials status

✓ docx-mcp              built-in          installed=true  configured=false
✓ mcp-slides            built-in          installed=true  configured=false
✓ worksheet-mcp         built-in          installed=true  configured=false
✓ mcp-pdf               built-in          installed=true  configured=false
✓ computer-use-mcp      managed-companion installed=true  configured=false
✓ mcp-device-management managed-companion installed=true  configured=false
```

Installed essentials remain dormant until a capability configures them. This
keeps startup lean and avoids asking for desktop or account authority before a
task needs it. Configuration is still not a live MCP handshake, and desktop or
device mutation still requires runtime authorization and Zavora approval. A
source-only `cargo install` contains the four linked artifact servers but cannot
install auxiliary companion files; `essentials status` reports those companions
as missing instead of inferring them from `npm`, `npx`, or `cargo`.

The Word, PowerPoint and Excel servers read and write only inside the directory
Zavora runs in; `DOCX_MCP_ROOTS`, `SLIDES_MCP_ALLOWED_DIRS` and `EXCEL_MCP_ROOTS`
(each a `PATH`-style list) name other directories. A server replaces an
existing file only when the document was opened from it or last wrote it; any
other existing file needs the call's `overwrite: true`.

A capability is a curated set of MCP servers plus the specialist agent that uses them. `capabilities list` reports every one, with its maturity, risk, and how many of its servers are configured:

```text
$ zavora-cli capabilities list

Productivity:
  skills: docx, email-operations, pdf, pptx, xlsx
    productivity.office               certified risk=high mcp=0/5 — Create and edit Word documents, presentations, spreadsheets, PDFs, and diagrams.
    productivity.communication        preview risk=high mcp=0/5 — Work with email, calendars, Slack, messaging, and notifications.
    productivity.work-management      preview risk=medium mcp=0/6 — Manage tasks, projects, schedules, workflows, forms, and surveys.
Development:
  skills: repository-development
    development.core                  core risk=high mcp=0/5 — Repository, code search, testing, dependency, and security advisory tools.
    development.delivery              preview risk=critical mcp=0/6 — Operate CI/CD, containers, databases, infrastructure, environments, and observability.
...
```

The agent can find the capability a request needs and turn it on. `capability_status` is read-only and reports, per capability, its risk, its specialist agent, and for each MCP server whether it is installed and configured. `capability_enable` installs the missing packages, writes them into the profile, and enables the capability — behind an approval that names the exact commands:

```text
Install 1 package to enable "Office Artifacts" (productivity.office)?
  cargo install adk-rust-mcp-diagrams
Then configures 5 MCP servers and enables the capability.
risk high · certified · runs third-party code · enabling does not make the
servers usable until they connect.
```

"Enable office support" and "compile and install four programs from the internet" are one request described at two levels of consequence, so the approval describes the second one. The agent supplies only a capability id validated against the built-in set; every install command comes from the curated catalogue, never from the model or the prompt. Installs run as an argument vector, never through a shell.

Once the servers are configured the workspace reconnects between turns, so a capability enabled mid-session works in that session, and reports how many servers actually answered rather than assuming.

## Capability model

Zavora reports capability state from the live runtime rather than relying on a static prompt:

- `AGENTS.md`, `GEMINI.md`, and `CLAUDE.md` families supply additive, scope-resolved project instructions. Native `AGENTS.override.md` takes precedence in its directory; Gemini custom context names, Claude local/rules files, imports, deduplication, and inspection are supported.
- `.agents/skills/<name>/SKILL.md` is the preferred portable skill layout. Zavora's essential skills are embedded in every distribution; compatible `.zavora`, Claude, Gemini, Grok, and OpenCode skill roots are then discovered with deterministic precedence (project roots only in a trusted folder). Skills support install/link/update/enable/disable/uninstall and are injected through ADK-Rust's plugin runtime for every model provider.
- Plugins normalize native Zavora, Codex, Claude, Gemini, Grok, and OpenCode packages. Enabled packages contribute namespaced skills, portable Markdown agents/commands, and MCP servers. JavaScript/TypeScript entrypoints are reported but require an explicit trusted runtime; discovery never silently executes package code.
- Specialist subagents cover productivity artifacts, development, research, operations/devices, and independent review.
- Portable governed teams add exact delegation/handoff policy, deterministic workflows, blackboard councils, registry-selected rosters, aggregate budgets, semantic receipts, topology inspection, and multi-provider member routes through ADK-Rust 3.0. See [`docs/TEAMS.md`](docs/TEAMS.md).
- `configured`, `connected`, and `authorized` are reported separately; enabling a recipe never claims that its servers are usable.

Use `zavora-cli essentials status`, `zavora-cli capabilities list`, `zavora-cli skills list`, `zavora-cli agents list`, `zavora-cli teams list`, and `zavora-cli mcp doctor` for progressively deeper inspection. The same essentials view is available as `/essentials` in classic chat and the TUI.

The dated competitor and gap assessment lives in [`docs/CLI_CAPABILITY_MATRIX.md`](docs/CLI_CAPABILITY_MATRIX.md).
The exact instruction discovery and precedence contract is documented in [`docs/PROJECT_INSTRUCTIONS.md`](docs/PROJECT_INSTRUCTIONS.md).

## Tools and operating controls

The standard runtime includes ADK-Rust's harness tools (workspace-confined `read_file`, `write_file`, `edit_file`, `apply_patch`, `glob`, `grep`, and `bash` in the OS sandbox), GitHub operations, todos, time, memory, release planning, tool discovery, and `rag_search` once a [RAG index](docs/RAG.md) exists. Every turn declares the whole tool surface to the model; when it grows past 15 tools, `tool_search` helps the model find the right one. Optional features add web fetching, LSP, MCP OAuth, browser automation, and the local RAG embedder.

```bash
cargo install zavora-cli --features "web-fetch,lsp,oauth,browser,rag-local"
```

MCP works in both directions:

- As a client, Zavora discovers tools from configured stdio or HTTP MCP servers. `mcp catalog`, `mcp add`, and `mcp remove` provide comment-preserving configuration for curated productivity, development, research, device, and registry servers.
- As a server, `zavora-cli mcp serve` exposes the harness's file and shell tools and the built-in tools over stdio, decided by the session's mode like a model's calls. A call that needs approval is asked through MCP elicitation, held for `zavora-cli approvals`, or approved by the server's own flags; no argument from the MCP client approves a call.
- A server Zavora connects to that asks a question back (MCP elicitation) is declined automatically for now.

Stdio tool discovery prefers the MCP `2026-07-28` `server/discover` lifecycle, falls back to `2025-11-25` for compliant legacy servers, advertises tool-call task support, and bounds the handshake by the server timeout. `zavora-cli mcp protocol --json` reports remaining transport and authorization gates instead of overstating compatibility.

Every tool call, by the worker, a specialist, a subagent or a team member, passes ADK-Rust's governed tool path before it runs ([`docs/GOVERNED_CORE.md`](docs/GOVERNED_CORE.md)):

- Four modes decide what needs approval: READ-ONLY, PLAN, BUILD (the default: reads run, edits ask) and AUTO (edits run). Commands run in the OS sandbox — Seatbelt on macOS, bubblewrap on Linux, a partial restricted token on Windows — with the workspace writable, protected paths read-only and no network ([`docs/MODES.md`](docs/MODES.md), [`docs/SANDBOX.md`](docs/SANDBOX.md)).
- `permission_rules.always_deny` in the profile refuses matching calls whatever else is approved, including `--always-approve`; `always_ask` asks on every matching call. Both are enforced by ADK-Rust's governed tool path (`authorize_tool_call`) before the tool runs, and a pattern it cannot enforce stops the configuration from loading.
- The kill switch stops every tool call and model call in the process: `/freeze` in the Workspace or classic chat, or `POST /v1/admin/freeze` on the server ([`docs/KILL_SWITCH.md`](docs/KILL_SWITCH.md)).
- Approvals you give can stand (`A` on the card, `/permissions allow`); a cloned project's configuration, hooks, agents and MCP servers load only after you [trust the folder](docs/FOLDER_TRUST.md); secrets in tool results are redacted before the model sees them.
- Headless commands, `server serve`, and `mcp serve` never wait for an approval: `ask`, background agents and the servers hold a call that needs one (exit code 20 for `ask`), and the other automation commands refuse it with an error naming `--approve-tool`.
- 2.2 changed how all of this works; [`docs/SAFETY_CHANGES_2.2.md`](docs/SAFETY_CHANGES_2.2.md) lists what you will notice.

[`docs/PERMISSIONS.md`](docs/PERMISSIONS.md) describes the whole evaluation order. The system prompt never commits or pushes unless the developer asks.

## Handing the terminal back

The workspace puts the terminal into states a shell cannot undo on its own: raw mode, the alternate screen, bracketed paste, and mouse reporting. All of it is undone on exit, on a panic, and on a signal — including `SIGTERM` and the `SIGHUP` a closing window sends. Without that, a killed process leaves mouse reporting on, and every pointer movement prints escape sequences into the shell. See [`docs/TUI.md`](docs/TUI.md#handing-the-terminal-back).

## ADK-Rust 3.0 architecture

Zavora builds on ADK-Rust 3.0 from crates.io: the `Runner`, typed events, `AgentTool`, portable governed teams, session services, tool traits, model clients, skills, memory, guardrails, telemetry, MCP integration, and compaction APIs. `make local-adk` patches every ADK crate to a sibling working tree for framework development; see [`docs/TEAMS.md`](docs/TEAMS.md). Ralph runs through the same worker/planner runtime as chat. The HTTP server is Zavora's own; its `/v1/a2a/ping` endpoint is a legacy smoke contract, not ADK's A2A server.

See the implementation specification in [`.kiro/specs/v2-upgrade/`](.kiro/specs/v2-upgrade/) and the v1 migration notes in [`docs/MIGRATION_GUIDE_v2.md`](docs/MIGRATION_GUIDE_v2.md).

## Development

```bash
cargo fmt --all -- --check
cargo check --all-targets
cargo test --all-targets -- --test-threads=1
cargo clippy --all-targets -- -D warnings

# CLI smoke checks; these do not call a paid model
cargo run -- --help
cargo run -- models
NO_COLOR=1 cargo run -- models
```

The test suite is deliberately deterministic and uses ADK-Rust mock models for runtime tests.

## License

MIT
