# MCP Toolset Manager

This document describes how `zavora-cli` registers MCP toolsets from profile configuration, discovers tools, and wires them into runtime agent execution.

## Profile Schema

MCP servers are configured per profile in `.zavora/config.toml`.

```toml
[profiles.default]
tool_confirmation_mode = "mcp-only"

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
- `tool_aliases` (optional): rename tools. Keys are the full `mcp:<name>:<tool>` name; values are the new name. `mcp discover` shows the original names.
- `oauth` (optional, build feature `oauth`): OAuth 2.0 settings used by `zavora-cli mcp auth`.

Profile-level settings that apply to MCP tools:
- `tool_confirmation_mode`: `mcp-only` (default), `always`, or `never`. MCP tools ask before running in every mode.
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

1. Build the built-in tools (file, search, shell, GitHub, todo, time, memory, capability, and durable-agent tools).
2. Discover tools from enabled MCP servers, applying `tool_allowlist` and then `tool_aliases`.
3. Seal one tool surface: classify every tool, drop tools the agent's `deny_tools` or the profile's `always_deny` names, wrap each tool in the approval policy, and translate the profile's deny and ask rules into the policy ADK-Rust's governed tool path enforces on every call.
4. Declare the whole surface to the model on every turn, with `tool_search` when it holds more than 15 tools.

Every model-running command (`ask`, `chat`, `workflow`, `release-plan`, agents, teams, Ralph, and `server serve`) uses this surface, and `chat` reconnects MCP servers between turns after a capability is enabled.

Tool confirmation behavior:
- MCP tools are treated as network egress and ask before running in every confirmation mode.
- An approval naming the tool (`--approve-tool mcp:ops-tools:search`, profile `approve_tool`, or `permission_rules.always_allow`) lets it run without asking; `--always-approve` approves every tool, including MCP tools.
- Rules name MCP tools as `mcp:<server>:<tool>`, never by the provider alias (`mcp__ops-tools__search`) the model sees; the governed tool path maps the alias back before matching. A tool keeps its publisher (`mcp:<server>`), declared effect and MCP annotations through the alias, so an approval or audit record binds to the server that published it.
- Headless commands, `server serve`, and `mcp serve` never ask; an unapproved MCP call is refused with an error naming the tool.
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

`zavora-cli mcp serve` exposes the built-in tools to an MCP client over stdio.
Approval comes only from how the server was started: `approved` and
`allow_dangerous` arguments from the client are discarded, and a call that
changes anything runs only with `--always-approve`, `--approve-tool NAME`, or a
profile approval. Every call first passes ADK-Rust's governed tool path, where
the kill switch and `always_deny` refuse it whatever else applies and an
`always_ask` rule refuses it unless `--approve-tool` or `--always-approve`
answers it. Shell commands that need no approval and read-only tools then run.

```bash
zavora-cli --approve-tool fs_write --approve-tool file_edit mcp serve
```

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
