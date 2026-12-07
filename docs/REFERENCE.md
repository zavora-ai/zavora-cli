# Reference

Every command, flag, environment variable, configuration key, slash command,
and exit code the `zavora-cli` binary accepts. `zavora-cli <command> --help`
prints the same options with their defaults.

Global options go before the command name: `zavora-cli --approve-tool write_file ask "..."`.
The output and input options (`-o`, `-f`, `--stdin`, `--no-stdin`,
`--always-approve`) are also accepted after it.

## Commands

| Command | Purpose |
|---|---|
| `ask [PROMPT]...` | One response. Reads `--file` inputs and piped stdin; see [`HEADLESS.md`](HEADLESS.md). |
| `chat` | Interactive Workspace on a terminal; classic shell with `ZAVORA_CLASSIC=1`, `TERM=dumb`, or redirected output. The default command. |
| `models` | Worker and planner routes and the provider's catalogue |
| `workflow <single\|sequential\|parallel\|loop\|graph> [PROMPT]... [--max-iterations N]` | Workflow agents; see [`GRAPH_WORKFLOWS.md`](GRAPH_WORKFLOWS.md) |
| `release-plan [GOAL]... [--releases N]` | Release-oriented plan |
| `ralph [PROMPT]... [--phase prd\|architect\|loop] [--resume] [--output-dir DIR]` | Ralph development loop |
| `doctor` | Provider credentials, sessions, the RAG index, tools, telemetry, MCP configuration |
| `migrate` | Create or upgrade the SQLite session tables |
| `setup` | Interactive provider setup; needs a terminal; writes `~/.zavora/config.toml` (or the `--config-path` file) |
| `lsp-init` | Write `.zavora/lsp.json` (build feature `lsp`; other builds print how to enable it) |
| `profiles list\|show` | Profiles in the configuration file; the resolved active profile |
| `agents list\|show\|select\|run\|parallel` | Agent definitions; select the workspace agent; run one or several; see [`SUBAGENTS.md`](SUBAGENTS.md) |
| `agents spawn\|runs\|status\|send\|wait\|cancel\|retry\|resume\|events\|worktree-remove` | Durable background agents. States: `queued`, `running`, `awaiting_approval` (calls wait for your decision; `resume` continues the run once every call is decided, `retry` starts it over as a new run), `completed`, `failed`, `cancel_requested`, `cancelled`; see [`SUBAGENTS.md`](SUBAGENTS.md#runs-waiting-for-approval) |
| `teams list\|show\|validate\|topology\|run\|schema` | Governed teams; see [`TEAMS.md`](TEAMS.md) |
| `capabilities list\|search\|info\|enable\|disable` | Capability packs |
| `essentials status` | Prepackaged MCP servers and managed companions |
| `mcp catalog\|add\|remove\|enable\|disable\|auth\|list\|discover\|info\|doctor\|resources\|prompts\|protocol\|serve` | MCP client configuration and diagnostics; MCP server mode (a harness worker per MCP session that asks through elicitation or holds calls); see [`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md#server-mode-mcp-serve) |
| `sessions list\|show\|delete\|prune` | Session lifecycle (`delete` and `prune` need `--force`; `prune --dry-run` previews) |
| `skills search\|list\|info\|validate\|install\|link\|update\|enable\|disable\|uninstall` | Skills; `search` and registry installs read a local registry (`ZAVORA_SKILLS_REGISTRY`, `./skills-registry`, `../skills-registry`, `~/.zavora/registries/skills`) |
| `plugins` (alias `extensions`) `list\|info\|validate\|install\|link\|update\|enable\|disable\|uninstall\|doctor` | Cross-CLI plugins; see [`PLUGINS.md`](PLUGINS.md) |
| `approvals list\|approve N\|deny N [--reason R]\|resume` | The calls held for approval in this session (`--session-id` picks another, `--run RUN_ID` a background agent's) by a headless `ask`, `server serve`, `mcp serve` or a background agent, their decisions (`N` is a number from `list`, a call's `id` or its fingerprint), and continuing the run from the session's stored history (`resume` exits with `11` when the session holds nothing to resume); see [`HEADLESS.md`](HEADLESS.md#held-calls) |
| `trust show\|grant\|revoke\|list` | Folder trust: what a folder's project configuration would activate, and the recorded decisions; see [`FOLDER_TRUST.md`](FOLDER_TRUST.md) |
| `instructions list\|show` | AGENTS.md, GEMINI.md, and CLAUDE.md context; see [`PROJECT_INSTRUCTIONS.md`](PROJECT_INSTRUCTIONS.md) |
| `rag ingest [PATH]...\|status\|list\|search QUERY\|clear` | The project RAG index the agent's `rag_search` tool searches; `ingest` without a path re-ingests the paths ingested before; see [`RAG.md`](RAG.md) |
| `telemetry report [--path P] [--limit N]` | Summarise the telemetry JSONL file |
| `eval run [--dataset P] [--output P] [--benchmark-iterations N] [--fail-under X]` | Keyword-retrieval eval harness (default dataset path is relative to the repository) |
| `server serve [--host H] [--port P]`, `server a2a-smoke` | HTTP server, with `/v1/admin/freeze` and `/v1/admin/unfreeze` for the [kill switch](KILL_SWITCH.md) and `/v1/approvals` and `/v1/sessions/{id}/resume` for held calls; see [`SERVER_MODE.md`](SERVER_MODE.md) |

### Subcommand options

| Command | Options |
|---|---|
| `agents list`, `teams list\|show\|validate\|topology`, `capabilities list\|search\|info`, `essentials status`, `mcp catalog\|doctor\|resources\|prompts\|protocol`, `skills search\|list\|info\|validate`, `plugins list\|info\|validate\|doctor`, `instructions list\|show`, `agents runs\|status\|wait` | `--json` |
| `agents show` | `--name NAME` |
| `agents select`, `agents run` | `--name NAME` (required) |
| `agents parallel` | `--agent NAME` (repeatable, required), `--max-concurrency N` (4) |
| `agents spawn` | `--name NAME`, `--parent-run-id ID`, `--worktree` |
| `agents runs` | `--limit N` (50) |
| `agents wait` | `--timeout-secs N` (300); returns at once when the run waits for approval |
| `agents retry` | `--worktree` |
| `agents resume RUN_ID` | Continues a run waiting for approval once every held call is decided |
| `approvals list`, `approvals approve N`, `approvals deny N` | `--run RUN_ID`: a background agent's held calls |
| `agents events` | `--after SEQUENCE` (0), `--follow` (stops at a terminal state or when the run waits for approval) |
| `agents worktree-remove` | `--force` |
| `capabilities list` | `--category productivity\|development\|research\|operations\|platform`, `--enabled` |
| `mcp discover`, `mcp doctor` | `--server NAME` |
| `mcp resources SERVER` | `--uri URI` reads one resource |
| `mcp prompts SERVER` | `--name NAME` resolves one prompt, `--arguments JSON` |
| `sessions show` | `--session-id ID`, `--recent N` (20) |
| `sessions delete` | `--session-id ID`, `--force` |
| `rag status`, `rag list` | `--json` |
| `rag search QUERY` | `--top-k N` (5), `--json` |
| `sessions prune` | `--keep N` (20), `--dry-run`, `--force` |
| `skills install`, `plugins install` | `--scope workspace\|user` (workspace), `--link` |
| `skills link\|update\|enable\|disable\|uninstall`, `plugins link\|update\|enable\|disable\|uninstall` | `--scope workspace\|user` |
| `telemetry report` | `--path PATH`, `--limit N` (5000) |
| `server serve` | `--host IP` (127.0.0.1), `--port N` (8787) |
| `trust show\|grant\|revoke [PATH]` | `--json` (show); PATH defaults to the working directory |
| `trust list` | `--json` |

## Global options

| Flag | Environment | Profile key | Default |
|---|---|---|---|
| `-o, --output-format text\|json\|stream-json` | `ZAVORA_OUTPUT_FORMAT` | — | `text` |
| `-f, --file PATH` (repeatable) | — | — | — |
| `--stdin`, `--no-stdin` | — | — | piped stdin is read |
| `--always-approve` (alias `--yolo`) | — | — | off |
| `--trust` | `ZAVORA_TRUST_WORKSPACE=1` | `trusted_folders` (user configuration, top level) | off: an undecided folder is untrusted |
| `--provider P` (both roles) | `ZAVORA_PROVIDER` | `provider` | `auto`: detected from credentials |
| `--worker-provider P`, `--worker-model M` | `ZAVORA_WORKER_PROVIDER`, `ZAVORA_WORKER_MODEL` | `worker_provider`, `worker_model` | the provider above; its worker default |
| `--model M` (worker alias) | `ZAVORA_MODEL` | `model` | — |
| `--planner-provider P`, `--planner-model M` | `ZAVORA_PLANNER_PROVIDER`, `ZAVORA_PLANNER_MODEL` | `planner_provider`, `planner_model` | the provider above; its planner default |
| `--planner-call-budget N` | `ZAVORA_PLANNER_CALL_BUDGET` | `planner_call_budget` | 4 |
| `--agent NAME` | `ZAVORA_AGENT` | — | selection file, else `default` |
| `--profile NAME` | `ZAVORA_PROFILE` | — | `default` |
| `--config-path PATH` | `ZAVORA_CONFIG` | — | `~/.zavora/config.toml`, with `.zavora/config.toml` merged over it in a trusted folder; a file named here is used whole |
| `--app-name`, `--user-id`, `--session-id` | `ZAVORA_APP_NAME`, `ZAVORA_USER_ID`, `ZAVORA_SESSION_ID` | `app_name`, `user_id`, `session_id` | `zavora-cli`, `local-user`, `default-session` |
| `--session-backend memory\|sqlite` | `ZAVORA_SESSION_BACKEND` | `session_backend` | `memory`; a `memory` session that holds calls is copied to `~/.zavora/held-sessions/` until they are resumed |
| `--session-db-url URL` | `ZAVORA_SESSION_DB_URL` | `session_db_url` | `sqlite://.zavora/sessions.db` |
| `--show-sensitive-config` | `ZAVORA_SHOW_SENSITIVE_CONFIG` | — | off |
| `--rag-store project\|user\|DIR` | `ZAVORA_RAG_STORE` | `rag_store` | `project`: `.zavora/rag/` at the project root; see [`RAG.md`](RAG.md#where-the-index-lives) |
| `--rag-embedder auto\|lexical\|local\|openai\|gemini` | `ZAVORA_RAG_EMBEDDER` | `rag_embedder` | `auto`: the index's own local embedder, else `local` (build feature `rag-local`), else `lexical`; see [`RAG.md`](RAG.md#embedders) |
| `--retrieval-backend disabled\|local\|semantic` (deprecated: [use `rag ingest`](RAG.md#migrating-from-retrieval_backend)) | `ZAVORA_RETRIEVAL_BACKEND` | `retrieval_backend` | `disabled` |
| `--retrieval-doc-path`, `--retrieval-max-chunks`, `--retrieval-max-chars`, `--retrieval-min-score` (deprecated with `--retrieval-backend`) | `ZAVORA_RETRIEVAL_*` | `retrieval_doc_path`, `retrieval_max_chunks`, `retrieval_max_chars`, `retrieval_min_score` | —, 3, 4000, 1 |
| `--tool-confirmation-mode never\|mcp-only\|always` | `ZAVORA_TOOL_CONFIRMATION_MODE` | `tool_confirmation_mode` | `mcp-only`. Deprecated, goes in 3.0: use `--mode`; `never` starts sessions in `auto`, `always` makes every call ask |
| `--add-dir PATH` (repeatable), `--allow-host HOST:PORT` (repeatable), `--no-sandbox`, `--allow-unsandboxed` | — | `[sandbox]` `extra_write`, `allow`, `enabled` | Grant the OS sandbox more for this run, run `bash` on the host, allow a headless retry on the host; see [`SANDBOX.md`](SANDBOX.md) |
| `--reviewer` (`--reviewer=false` turns it off) | `ZAVORA_REVIEWER` (`true`/`false`) | `[reviewer]` `enabled` | off. A small model answers held calls before you are asked; see [`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md) |
| `--reviewer-provider P`, `--reviewer-model M` | `ZAVORA_REVIEWER_PROVIDER`, `ZAVORA_REVIEWER_MODEL` | `[reviewer]` `provider`, `model` | the worker's provider; its small model (`claude-haiku-5-5` for Anthropic) |
| `--mode read-only\|plan\|ask\|auto` (`build` = `ask`) | `ZAVORA_MODE` | `mode` | `ask` (or from the deprecated `tool_confirmation_mode`: `never` is `auto`); see [`MODES.md`](MODES.md) |
| `--approve-tool PATTERN` (repeatable) | `ZAVORA_APPROVE_TOOL` | `approve_tool` | —. `bash:PREFIX*` answers one simple command; a path pattern the path in its normalised form ([`PERMISSIONS.md`](PERMISSIONS.md#patterns-in-always_allow-and-permissions-allow)) |
| `--require-confirm-tool PATTERN` (repeatable) | `ZAVORA_REQUIRE_CONFIRM_TOOL` | `require_confirm_tool` | — |
| `--tool-timeout-secs N` | `ZAVORA_TOOL_TIMEOUT_SECS` | `tool_timeout_secs` | 45 |
| `--tool-retry-attempts N`, `--tool-retry-delay-ms N` | `ZAVORA_TOOL_RETRY_ATTEMPTS`, `ZAVORA_TOOL_RETRY_DELAY_MS` | `tool_retry_attempts`, `tool_retry_delay_ms` | 2, 500 |
| `--telemetry-enabled true\|false` | `ZAVORA_TELEMETRY_ENABLED` | `telemetry_enabled` | `true` |
| `--telemetry-path PATH` | `ZAVORA_TELEMETRY_PATH` | `telemetry_path` | `.zavora/telemetry/events.jsonl` |
| `--guardrail-input-mode`, `--guardrail-output-mode` | `ZAVORA_GUARDRAIL_INPUT_MODE`, `ZAVORA_GUARDRAIL_OUTPUT_MODE` | `guardrail_input_mode`, `guardrail_output_mode` | `disabled` |
| `--guardrail-tool-result-mode redact\|block\|observe\|disabled` | `ZAVORA_GUARDRAIL_TOOL_RESULT_MODE` | `guardrail_tool_result_mode` | `redact`: secrets in tool results become `[REDACTED:<kind>]` before the model sees them; see [`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results) |
| `--guardrail-term T` (repeatable), `--guardrail-redact-replacement S` | `ZAVORA_GUARDRAIL_TERM`, `ZAVORA_GUARDRAIL_REDACT_REPLACEMENT` | `guardrail_terms`, `guardrail_redact_replacement` | built-in terms, `[REDACTED]` |
| `--max-prompt-chars N` | `ZAVORA_MAX_PROMPT_CHARS` | `max_prompt_chars` | 256000 (0 removes the limit) |
| `--log-filter FILTER` | `RUST_LOG` | — | `error`; logs go to stderr |

## Profile configuration

`~/.zavora/config.toml` (yours, loaded in every folder) and a project's
`.zavora/config.toml` (merged over it only in a [trusted folder](FOLDER_TRUST.md),
and only to tighten safety) hold `[profiles.<name>]` tables. Unknown keys are
rejected. `setup` writes to `~/.zavora/config.toml`. Besides the keys in the table
above:

| Key | Meaning |
|---|---|
| `api_key` | Deprecated plaintext key; `setup` stores keys in the OS credential vault instead |
| `ollama_host` | Ollama endpoint (otherwise `OLLAMA_HOST`, default `http://localhost:11434`) |
| `compaction_threshold`, `compaction_target` | Context fraction that triggers automatic compaction (0.75) and the fraction to compact towards (0.10) |
| `sandbox` | The OS sandbox: `enabled`, `network`, `allow`, `extra_read`, `extra_write`, `auto_allow`, `allow_unsandboxed_retry`; see [`SANDBOX.md`](SANDBOX.md). A project may only restrict it |
| `reviewer` | The approval reviewer: `enabled` (`false`), `provider`, `model`, `scope.modes` (`["ask", "auto"]`), `scope.calls` (`["edits", "commands", "tools", "mcp"]`), `max_denials` (10), `max_consecutive_denials` (3), `timeout_secs` (20); see [`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md). A project may only turn it off or narrow it |
| `permission_rules` | `always_allow`, `always_deny`, `always_ask` pattern lists; see [`PERMISSIONS.md`](PERMISSIONS.md). A deny or ask pattern whose content has a `*` before its end is refused at load (exit code `42`) |
| `mcp_servers` | Array of MCP server tables, below |

At the top level of `~/.zavora/config.toml` (ignored in a project's file):

| Key | Meaning |
|---|---|
| `trusted_folders` | Project roots trusted without asking; `*` matches anything, for example `["/home/runner/work/*"]` |

A trusted project's `.zavora/config.toml` cannot set `approve_tool`,
`permission_rules.always_allow`, `api_key`, `ollama_host`, `trusted_folders`, or
an MCP server's `auth_bearer_env`/`oauth`; can set `tool_confirmation_mode`, `mode` and the
guardrail modes only to something stricter (for `guardrail_tool_result_mode`, stricter
than `redact` unless your own configuration chose less), and `session_db_url`,
`telemetry_path` and `retrieval_doc_path` only inside the project, and `rag_store`
only to `project`, `user`, or a directory inside the project. The full
table is in [`FOLDER_TRUST.md`](FOLDER_TRUST.md#a-trusted-folders-configuration-only-tightens).

### MCP server keys (`[[profiles.<name>.mcp_servers]]`)

| Key | Meaning |
|---|---|
| `name` | Server name; its tools are named `mcp:<name>:<tool>` |
| `command`, `args`, `env` | Start a stdio server |
| `endpoint` | Streamable HTTP endpoint (when `command` is absent) |
| `enabled` | Default `true` |
| `timeout_secs` | Handshake and discovery timeout, default 15 |
| `auth_bearer_env` | Environment variable holding a bearer token (HTTP) |
| `tool_allowlist` | Server tool names to expose (the names the server reports, such as `search`) |
| `tool_aliases` | Rename tools: keys are the full `mcp:<name>:<tool>` name, values the new name |
| `oauth` | OAuth 2.0 settings for `mcp auth` (build feature `oauth`) |

### Agent definitions

`.zavora/agents.toml` and `~/.zavora/agents.toml` hold `[agents.<name>]` tables
with `description`, `instruction`, `provider`, `model`, `tool_confirmation_mode`,
`resource_paths`, `allow_tools`, `deny_tools`, `skills`, `deny_skills`, `agents`
(aliases `subagents`, `allowed_agents`), `deny_agents` (alias
`disallowed_agents`), `max_turns`, `timeout_secs`, and `hooks`. Markdown
definitions are described in [`SUBAGENTS.md`](SUBAGENTS.md).

`hooks` maps `pre_tool` and `post_tool` to lists of `{ command, matcher,
timeout_ms }` (`max_output` is accepted and has no effect). The command runs in
`bash` with the call as JSON on stdin; a `pre_tool` hook exiting `2` blocks the
call ([`GOVERNED_CORE.md`](GOVERNED_CORE.md#hooks) says which calls each hook
sees). `agent_spawn`, `prompt_submit`, and `stop` are parsed but not run.

```toml
[[agents.reviewer.hooks.pre_tool]]
matcher = "write_file"
command = "jq -e '.tool_input.path | startswith(\"docs/\")' >/dev/null || exit 2"
```

## Environment variables

| Variable | Purpose |
|---|---|
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GOOGLE_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY` | Provider credentials |
| `META_API_KEY` (or `MODEL_API_KEY`), `META_BASE_URL` | Meta Muse, direct |
| `BASETEN_API_KEY`, `BASETEN_BASE_URL` | Meta Muse through Baseten |
| `OLLAMA_HOST` | Ollama endpoint |
| `ANTHROPIC_BASE_URL`, `ANTHROPIC_ALLOW_INSECURE_HTTP` | Anthropic endpoint override, read by ADK-Rust; plain `http` needs the second |
| `ZAVORA_*` | Global options, in the table above |
| `ZAVORA_CLASSIC` | Use the line-oriented chat shell instead of the Workspace |
| `ZAVORA_TRUST_WORKSPACE` | `1` or `true` trusts the working folder for this run (as `--trust`) |
| `ZAVORA_TRUST_DIR` | Where folder-trust decisions are kept (default `~/.zavora/trust`) |
| `ZAVORA_PROJECT_CONFIG` | Set by the supervisor for a durable worker: the parent's project configuration file; not for manual use |
| `ZAVORA_SERVER_AUTH_TOKEN` | Bearer token for `server serve`; required for a non-loopback bind, and for deciding held calls over HTTP |
| `ZAVORA_SKILLS_REGISTRY` | Local skill registry directory |
| `ZAVORA_BUNDLED_SKILLS_DIR` | Where embedded skills are materialised (default `~/.zavora/bundled/skills`) |
| `ZAVORA_ESSENTIALS_DIR` | Managed companion prefix (default `~/.zavora/essentials`) |
| `ZAVORA_CAPABILITY_STATE` | Capability pack state file (default `.zavora/capabilities.toml`) |
| `ZAVORA_AGENT_RUNS_DB`, `ZAVORA_AGENT_SESSION_DB` | Durable agent run store and session store (defaults `sqlite://.zavora/agent-runs.db`, `sqlite://.zavora/agent-sessions.db`) |
| `ZAVORA_AGENT_MAX_DEPTH`, `ZAVORA_AGENT_MAX_ACTIVE` | Durable agent depth (2) and active children per parent (4) |
| `ZAVORA_TELEMETRY_CAPTURE_CONTENT` | `1` or `true` adds prompt and response content to telemetry events that support it |
| `ZAVORA_SUPERVISOR_RUN_ID` | Set by the supervisor for a durable worker; not for manual use |
| `GH_TOKEN`, `GITHUB_TOKEN` | Credentials for `github_ops` (through the `gh` CLI) |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Export traces over OTLP |
| `XDG_CONFIG_HOME` | User team definitions under `$XDG_CONFIG_HOME/zavora/teams` (default `~/.config/zavora/teams`) |
| `NO_COLOR` | Disable colour in classic output |

## Slash commands

The Workspace and classic chat share most commands; `/help` (or `Ctrl+P` in the
Workspace) lists them with usage.

| Group | Commands |
|---|---|
| Workspace | `/help`, `/status`, `/clear`, `/mode build\|plan\|auto\|read-only`, `/shell` (or `!command`), `/exit` |
| Runtime | `/tools`, `/capabilities`, `/essentials`, `/mcp` (alias `/mcps`), `/skills`, `/plugins` (alias `/extensions`), `/instructions` (alias `/context`), `/agents`, `/inspect`, `/doctor` |
| Session | `/usage`, `/sessions [list\|switch ID]` (aliases `/resume`, `/continue`), `/new [ID]`, `/copy [all]`, `/mouse [speed N]`, `/export [path.md]`, `/compact`, `/checkpoint save\|list\|restore`, `/tangent [tail]`, `/undo` |
| Work | `/teams`, `/todos`, `/delegate`, `/parallel`, `/spawn`, `/runs [decide RUN_ID]` (`decide`: each held call of a waiting run on an approval card; the run continues once all are decided), `/send`, `/cancel`, `/ralph` |
| Models | `/models`, `/provider`, `/model`, `/worker`, `/planner-provider`, `/planner` |
| Settings | `/width`, `/activity`, `/keys`, `/autocompact` |
| Safety | `/permissions [list\|allow P\|deny P\|revoke N\|decide RUN_ID]` ([`MODES.md`](MODES.md#standing-approvals); `list` also shows the [approval reviewer](APPROVAL_REVIEWER.md) and background runs waiting for approval; `decide` as `/runs decide`), `/sandbox` ([`SANDBOX.md`](SANDBOX.md)), `/freeze [reason]`, `/unfreeze` ([kill switch](KILL_SWITCH.md)), `/trust [grant\|revoke]` ([folder trust](FOLDER_TRUST.md)); deprecated aliases until 3.0: `/allow PATTERN` (a session rule), `/deny PATTERN`, `/agent` (`/mode auto`) |
| Utilities | `/memory recall\|remember\|forget`, `/time [expression]` |

`/clear`, `/shell`, `/copy`, `/mouse`, `/export`, `/width`, `/activity`,
and `/keys` are Workspace-only.

## Exit codes

| Code | Meaning |
|---:|---|
| 0 | Success |
| 2 | Command-line syntax error |
| 10 | Provider or configuration failure |
| 11 | Session or storage failure, including `approvals resume` on a session with nothing to resume |
| 12 | Tool, MCP, or retrieval failure |
| 20 | The run held calls for approval, or a call of the session still waits for a decision (`approvals resume` and a new `ask`, whatever the approval flags); `zavora-cli approvals` lists, decides and resumes them. `server serve` answers such a run with HTTP `409` instead; a background agent's run waits as `awaiting_approval` |
| 42 | Invalid or missing input, including a prompt over `--max-prompt-chars`, `approvals resume` (or a new `ask` of the session) from another directory than the one a call was held in, whatever its decision, and a background agent past `ZAVORA_AGENT_MAX_DEPTH` or `ZAVORA_AGENT_MAX_ACTIVE` |
| 70 | Internal failure |
