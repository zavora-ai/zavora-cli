# Zavora CLI v2 quickstart

## 1. Install and configure

Zavora CLI v2 requires Rust 1.95+ when installed from source. The pinned
toolchain is declared in `rust-toolchain.toml`.

```bash
cargo install zavora-cli
zavora-cli setup
```

Setup asks which provider to use and stores the API key in the operating-system credential vault. You can use an environment variable instead. With no provider configured, Zavora uses the provider whose key is set — Anthropic first, then OpenAI, DeepSeek, Groq, Baseten, Meta, Gemini, and Ollama — and Anthropic when no key is set:

```bash
export ANTHROPIC_API_KEY="..."
```

`--provider` (or `ZAVORA_PROVIDER`) picks the provider for one run instead; it moves the worker and the planner together:

```bash
zavora-cli --provider openai ask "Summarize this repository"
```

## 2. Inspect model routing

```bash
zavora-cli models
```

The worker handles normal conversation, code, and tools; on Anthropic it defaults to `claude-sonnet-5-5`. The stronger planner — `claude-opus-5-5` on Anthropic — is exposed to the worker as the bounded `plan_work` agent tool. It is intended for multi-file changes, architectural decisions, and material replanning, with a default maximum of four calls per process. The README lists the role defaults for every provider.

## 3. Start in a project

```bash
cd your-project
zavora-cli
```

Try:

```text
Explain this workspace and show me its main execution path.
Add validation to the user registration endpoint and run the relevant tests.
Plan the database migration first, then wait for my approval.
```

The first time you start Zavora in a repository that carries its own
configuration (`.zavora/`, agents, skills, plugins, MCP servers, `AGENTS.md`), it
lists what that configuration would activate and asks whether to trust the
folder. Answer `y` to load it, or `n` to work without it; `zavora-cli trust show`
shows the same list later. In CI, pass `--trust` or set `ZAVORA_TRUST_WORKSPACE=1`
([`docs/FOLDER_TRUST.md`](docs/FOLDER_TRUST.md)).

Zavora streams Markdown and tool activity as it works. Sessions start in BUILD: reads run, file edits, GitHub changes and external MCP tools ask before they run, and shell commands run in the OS sandbox ([`docs/SANDBOX.md`](docs/SANDBOX.md); on Linux install bubblewrap, and on Windows every command asks). `Shift+Tab` cycles PLAN, which refuses changes, and AUTO, which runs edits without asking; `/mode read-only` allows reads only ([`docs/MODES.md`](docs/MODES.md)). `zavora-cli doctor` shows whether the sandbox works here and what to install if it does not. [`docs/PERMISSIONS.md`](docs/PERMISSIONS.md) explains approvals, `Esc` cancels a running turn, and `/freeze` stops every tool and model call until `/unfreeze` ([`docs/KILL_SWITCH.md`](docs/KILL_SWITCH.md)).

## 4. Control the two roles

Inside chat:

```text
/status
/models
/worker gpt-5.4-mini-2026-03-17
/planner gpt-5.6-sol
/planner-provider openai
```

`/provider <name>` moves both roles unless the planner was set on its own; `/planner-provider` moves the planner alone.

From the shell, one role at a time:

```bash
zavora-cli \
  --worker-provider openai \
  --worker-model gpt-5.4-mini-2026-03-17 \
  --planner-provider openai \
  --planner-model gpt-5.6-sol \
  --planner-call-budget 2 \
  chat
```

Provider and model switches preserve the current session. Other supported providers are OpenAI, Anthropic, Gemini, DeepSeek, Groq, and Ollama.

## 5. Preserve context

Useful controls during a longer session:

```text
/usage                       inspect context consumption
/compact                     compact older conversation events
/checkpoint save before-api  save a restorable point
/checkpoint list             list checkpoints
/tangent                     explore without losing the main thread
/memory remember <text>      retain a useful project fact
```

Use SQLite when conversations must survive restarts:

```toml
[profiles.default]
session_backend = "sqlite"
session_db_url = "sqlite://.zavora/sessions.db"
```

## 6. Search your files

Index the documents and code worth searching; the agent then finds passages in
them with `rag_search`:

```bash
zavora-cli rag ingest docs src
zavora-cli rag search "how are releases tagged"
zavora-cli rag status
```

Run `zavora-cli rag ingest` again after changes; only changed files are read.
[`docs/RAG.md`](docs/RAG.md) covers embedders and what leaves the machine.

## 7. Connect MCP capabilities

Configure a local stdio server:

```toml
[[profiles.default.mcp_servers]]
name = "project-tools"
command = "path/to/server"
args = []
enabled = true
```

Then inspect it:

```bash
zavora-cli mcp list
zavora-cli mcp discover --server project-tools
```

Zavora can also expose its own tools as an MCP server with `zavora-cli mcp serve`. A call that needs approval is asked through the client (MCP elicitation), held for `zavora-cli approvals`, or approved by the server's own flags, for example `zavora-cli --approve-tool write_file mcp serve`.

## 8. Verify an installation

These commands do not call a paid model:

```bash
zavora-cli --help
zavora-cli models
zavora-cli doctor
```

See [README.md](README.md) for profiles, optional features, permissions, server mode, and development checks.
