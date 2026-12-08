# MCP Toolset Manager

This document describes how `zavora-cli` registers MCP toolsets from profile configuration, discovers tools, and wires them into runtime agent execution.

## Profile Schema

MCP servers are configured per profile in `~/.zavora/config.toml`, or in a
trusted project's `.zavora/config.toml` ([`FOLDER_TRUST.md`](FOLDER_TRUST.md)).

```toml
[profiles.default]
mode = "ask"

# A stdio server Zavora starts itself.
[[profiles.default.mcp_servers]]
name = "project-tools"
command = "path/to/server"
args = ["--stdio"]
env = { PROJECT_ROOT = "." }
tool_allowlist = ["search", "read_page"]
tool_aliases = { "mcp:project-tools:read_page" = "read_docs_page" }

# A Streamable HTTP server.
[[profiles.default.mcp_servers]]
name = "ops-tools"
endpoint = "https://mcp.example.com/ops"
enabled = true
timeout_secs = 15
auth_bearer_env = "OPS_MCP_TOKEN"
```

Server fields:
- `name` (required): unique server name within a profile. Discovered tools are named `mcp:<name>:<tool>`.
- `command`, `args`, `env`: start a stdio server. When `command` is set, the server uses stdio.
- `endpoint`: Streamable HTTP endpoint, used when `command` is absent.
- `enabled` (optional, default `true`): whether the server participates in discovery.
- `timeout_secs` (optional, default `15`): handshake and discovery timeout.
- `auth_bearer_env` (optional): environment variable that holds an HTTP bearer token.
- `tool_allowlist` (optional): server tool names to expose, as the server reports them (`search`, not `mcp:project-tools:search`).
- `tool_aliases` (optional): rename tools. Keys are the full `mcp:<name>:<tool>` name; values are the new name. `mcp discover` shows the original names. A new name a harness tool already uses (`grep`, `read_file`) becomes `zavora_<name>` ([`GOVERNED_CORE.md`](GOVERNED_CORE.md#what-else-changed)).
- `oauth` (optional, build feature `oauth`): OAuth 2.0 settings used by `zavora-cli mcp auth`.

Profile-level settings that apply to MCP tools:
- `mode`: the mode sessions start in ([`MODES.md`](MODES.md)). MCP tools ask in BUILD and AUTO and are refused in PLAN and READ-ONLY.
- `approve_tool`: tool name patterns that run without asking, such as `mcp:ops-tools:search` or `mcp:ops-tools:*`.
- `require_confirm_tool`: tool name patterns that always ask.
- `permission_rules.always_deny`: patterns refused whatever else is approved.
- `tool_timeout_secs`, `tool_retry_attempts`, `tool_retry_delay_ms`: tool timeout and MCP retry policy.

## Commands

List enabled servers:

```bash
zavora-cli --profile default mcp list
```

Discover tools:

```bash
zavora-cli --profile default mcp discover
zavora-cli --profile default mcp discover --server ops-tools
```

`mcp discover` behavior:
- prints tool names for each reachable server.
- returns non-zero when one or more servers fail.
- emits actionable failure details for endpoint/auth issues.

## Runtime Registration Flow

1. Build the built-in tools (GitHub, todo, time, memory, capability, and durable-agent tools). The file, search and shell tools are the harness's ([`GOVERNED_CORE.md`](GOVERNED_CORE.md)).
2. Discover tools from enabled MCP servers, applying `tool_allowlist` and then `tool_aliases`.
3. Seal one tool surface: classify every tool, drop tools the agent's `deny_tools` or the profile's `always_deny` names, and translate the profile's deny and ask rules into the policy ADK-Rust's governed tool path enforces on every call, beside the harness's mode table.
4. Declare the whole surface to the model on every turn, with `tool_search` when it holds more than 15 tools.

Every model-running command (`ask`, `chat`, `workflow`, `release-plan`, agents, teams, Ralph, and `server serve`) uses this surface, and `chat` reconnects MCP servers between turns after a capability is enabled.

Tool confirmation behavior:
- MCP tools are tools with effects to the harness: they ask in BUILD and AUTO and are refused in PLAN and READ-ONLY, unless the server marks a tool read-only.
- An approval naming the tool (`--approve-tool mcp:ops-tools:search`, profile `approve_tool`, `permission_rules.always_allow`, `A` on the card or `/permissions allow mcp:ops-tools:*`) lets it run without asking; `--always-approve` approves every call that needs approval, MCP tools included.
- Rules name MCP tools as `mcp:<server>:<tool>`, never by the provider alias (`mcp__ops-tools__search`) the model sees; the governed tool path maps the alias back before matching. A tool keeps its publisher (`mcp:<server>`), declared effect and MCP annotations through the alias, so an approval or audit record binds to the server that published it.
- Headless commands, `server serve`, and `mcp serve` never wait for a person at a terminal: `ask`, background agents, `server serve` and `mcp serve` hold the call for a decision, and the other automation commands refuse it with an error naming the tool ([`HEADLESS.md`](HEADLESS.md#held-calls), [`SERVER_MODE.md`](SERVER_MODE.md#held-calls), [Server mode](#server-mode-mcp-serve)).
- A server Zavora connects to that asks a question back (MCP elicitation) gets an automatic decline: Zavora's MCP client has no prompt for it yet. `zavora-cli mcp protocol` reports this.
- See [`PERMISSIONS.md`](PERMISSIONS.md) for the full order.

Folder trust:
- MCP servers from a project's `.zavora/config.toml` or its plugins start only in a [trusted folder](FOLDER_TRUST.md); `zavora-cli trust show` lists them first. A change to a server's command, arguments, environment, endpoint or enabled state asks for trust again.
- A trusted project's server keeps its definition but not `auth_bearer_env` or `oauth`, and cannot replace one of your own servers by reusing its name.
- `mcp add`, `mcp remove`, `mcp enable` and `mcp disable` write to the project's `.zavora/config.toml` in a folder you trusted, and to `~/.zavora/config.toml` otherwise.

If MCP discovery fails during runtime initialization:
- that server is skipped.
- the run reports the unreachable server (`/mcp` in chat; a warning for workflows and Ralph).
- CLI continues with available tools.

## Server mode (`mcp serve`)

`zavora-cli mcp serve` exposes Zavora's tools to an MCP client over stdio.
Arguments from the client never approve a call: `approved` and
`allow_dangerous` are discarded before the call is decided, and the kill switch
refuses every `tools/call` while it is on.

```bash
zavora-cli --approve-tool write_file --approve-tool edit_file mcp serve
```

Each `mcp serve` process is one MCP session with its own harness worker
([`GOVERNED_CORE.md`](GOVERNED_CORE.md)): the harness's file tools, `bash` in
the OS sandbox ([`SANDBOX.md`](SANDBOX.md)), and Zavora's own built-in tools,
decided by the session's mode, permission rules, standing rules and protected
paths, in a folder whose project configuration loads only when trusted
([`FOLDER_TRUST.md`](FOLDER_TRUST.md)). No model runs: the client calls the
tools, and each call passes the same governed path a model's call does.

| | |
|---|---|
| Tools | `read_file`, `write_file`, `edit_file`, `apply_patch`, `glob`, `grep`, `bash`, `shell_output`, `shell_kill`, and Zavora's built-in tools other than its old file and shell tools |
| Not offered | `exit_plan_mode` (a client never changes the mode), `harness_help` |
| Session | `--session-id`, else a new `mcp-<time>-<pid>` session per process |
| Mode | `--mode`, else the profile's (BUILD); a client cannot change it |

What a client can do in each mode:

| Mode | Reads and searches | Edits | `bash` | A retry on the host | Zavora tools with effects |
|---|---|---|---|---|---|
| `read-only` | Run | Refused | Refused | Refused | Refused |
| `plan` | Run | Refused | Runs in the sandbox, workspace read-only | Refused | Refused |
| `ask` (default) | Run | Need approval | Runs in the sandbox | Needs approval; no standing rule answers it | Need approval |
| `auto` | Run | Run | Runs in the sandbox | Needs approval; no standing rule answers it | Need approval |

`bash` runs unasked in `ask` and `auto` where the sandbox allows it; where
commands ask (on Linux in a new project, on Windows, with `[sandbox]` hosts or
network) each command needs approval ([`SANDBOX.md`](SANDBOX.md)). A deny rule
refuses in every mode, an `always_ask` rule needs approval in every mode, and
edits under `.zavora`, `.agents`, `.mcp.json` and `.adk` need approval
([`SANDBOX.md`](SANDBOX.md)). A call that needs approval is decided this way:

| Server started with | The client declared elicitation | A call that needs approval |
|---|---|---|
| `--always-approve` | Either | Runs, except a retry on the host without `--allow-unsandboxed` |
| No approval flag | Yes | Asked through `elicitation/create`: only an accepted answer with `approve: true` runs it, once; a decline, a cancel or `approve: false` refuses it |
| No approval flag | No | Held: the tool error names the call's number and the command that approves it; the client calls the tool again with the same arguments once it is approved |

`--approve-tool` and profile `always_allow` patterns answer the mode without
asking, as standing rules ([`PERMISSIONS.md`](PERMISSIONS.md)). As on every
surface, `--approve-tool` never answers an `always_ask` rule: for a
client without elicitation such a call is held until `zavora-cli approvals
approve` decides it, or the server runs with `--always-approve`. An elicitation
that is not answered within the confirmation timeout (300 s) holds the call. A
client on MCP protocol 2026-07-28 or later, which forbids server-to-client
requests, is treated as one without elicitation.

A held call, as the client sees it:

```text
Tool 'write_file' requires confirmation: 'write_file' is an edit, which needs approval in ask mode.
This MCP client cannot be asked (it did not declare the elicitation capability), so the call is
held as number 1 in session 'mcp-ci' of /work/repo. Approve it from that project with
`zavora-cli --session-id mcp-ci approvals approve 1` (or refuse it with `zavora-cli --session-id
mcp-ci approvals deny 1`), then call the tool again with the same arguments. Arguments you send
never approve a call.
```

A server working in a subdirectory of the project adds `, held in <directory>,
where its relative paths resolve` after the project.

```bash
zavora-cli --mode ask --session-id mcp-ci mcp serve
# in another shell, as the same user, in the same project:
zavora-cli --session-id mcp-ci approvals list
zavora-cli --session-id mcp-ci approvals approve 1
```

The approval is bound to the exact call (agent, tool, publisher, arguments), to
the session and to the project `mcp serve` runs in (its git root, or its
directory), which the tool error names; it is spent by the call it approves.
`approvals approve` and `deny` name the directory the client calls again
through. The decision is also bound to the directory `mcp serve` works in,
where the call's relative paths resolve: the repeated call through an `mcp
serve` started in another directory of the project is refused with a
`tool.forbidden` error naming the directory to run from, and the decision stays
for it.

A denial answers the client's next identical call in every mode: an `mcp serve`
started with `--mode auto`, or with `--approve-tool` naming the tool, refuses it
with the person's denial instead of running it, and refuses the same call again
for as long as that process runs — and the call under another spelling of its
path (`./notes.md`, `sub/../notes.md`, the absolute path, `NOTES.md`; for
`bash`, the same words), since it acts on the same file. A later `mcp serve`
process decides an identical call afresh, under its mode.

A call held and not yet decided runs only on its decision. Until then every
`mcp serve` process of the session — with `--mode auto`, `--approve-tool` or
`--always-approve` too — refuses it, under any spelling of its path, with a
tool error naming `approvals list`; once approved it runs once, and the
approval is spent.
No session history is
involved: the client's repeated call takes the decision from
`~/.zavora/approvals.db`. A session made for the process (`mcp-<time>-<pid>`)
ends with it, and the tool error says so; start `mcp serve` with `--session-id`
to keep held calls across restarts.

Results reach the client screened for secrets by `guardrail_tool_result_mode`,
as a model's results are, and a write that
would store a `[REDACTED:<kind>]` placeholder is refused. The elicitation
message shows the call's arguments with secrets redacted and says so. See
[`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results).

## Failure Handling

Failure cases covered:
- missing/disabled server selection
- missing bearer token environment variable
- endpoint connection failures/timeouts
- reconnect/retry exhaustion failures

Error classification:
- MCP failures are categorized as `TOOLING` by CLI taxonomy.
- hints direct operators to check tool config and rerun with `RUST_LOG=info`; logs go to stderr.
- tool lifecycle emits structured telemetry logs (`requested`, `succeeded`, `failed`).
