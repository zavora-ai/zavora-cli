# How tool calls are decided

Zavora's worker is ADK-Rust's harness agent, run at the root of Zavora's own
runner. Every tool call, by the worker or by any agent it delegates to, passes
ADK-Rust's governed tool path (`authorize_tool_call`) before it runs: your
permission rules, the session's [mode](MODES.md), protected paths, standing
approvals, the [kill switch](KILL_SWITCH.md), and the prompter that asks you.
No tool decides for itself whether it may run. Zavora keeps its Workspace,
classic chat, headless runs, server, sessions, compaction, skills, MCP servers,
specialists, teams, folder trust and background agents.

[`SAFETY_CHANGES_2.2.md`](SAFETY_CHANGES_2.2.md) lists what this changed for
2.1 users, and [`MIGRATION_GUIDE_v2.2.md`](MIGRATION_GUIDE_v2.2.md) how to move
each setting.

## What runs where

| Piece | Where it comes from |
|---|---|
| `read_file`, `glob`, `grep`, `write_file`, `edit_file`, `apply_patch`, `bash`, `shell_output`, `shell_kill`, `exit_plan_mode` | The harness: workspace-confined file tools, the shell in the [OS sandbox](SANDBOX.md) |
| Zavora's other tools (`github_ops`, `capability_*`, `todo_list`, ...), MCP tools, specialists, `plan_work` | Zavora's tool surface, handed to the harness unchanged |
| Modes | The harness's mode table, reading each session's mode from `~/.zavora/modes/` |
| Permission rules, kill switch | Zavora's run configuration, composed with the harness's policy (strictest wins) |
| Who answers a held call | One prompter per surface: the Workspace card, the classic prompt, MCP elicitation, or a held call for runs with nobody to ask |
| Secret redaction | Every tool result, before the model sees it ([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)) |

The order in which each call is decided is in
[`PERMISSIONS.md`](PERMISSIONS.md#evaluation-order).

## Tool names

The model sees the harness's names. Configuration written with Zavora's 2.1
names keeps working in 2.2: every permission rule, `--approve-tool` pattern,
`always_allow` pattern, `/permissions` rule, agent `allow_tools`/`deny_tools`
list and hook matcher is enforced on both names, with one note per process.
The old names stop working in 3.0.

| 2.1 name | 2.2 name | Argument a content pattern matches |
|---|---|---|
| `fs_read` | `read_file` | `path` |
| `fs_write` | `write_file`, and `apply_patch` | `path` |
| `file_edit` | `edit_file`, and `apply_patch` | `path` (2.1: `file_path`) |
| `execute_bash` | `bash`, `shell_output`, `shell_kill` | `command` |
| `glob`, `grep` | `glob`, `grep` | none |

Before and after, for the same intent:

```toml
# 2.1
[profiles.default.permission_rules]
always_deny = ["execute_bash:rm -rf*", "fs_write:.github/*"]
always_ask = ["file_edit:src/*"]
```

```toml
# 2.2
[profiles.default.permission_rules]
always_deny = ["bash:rm -rf*", "write_file:.github/*"]
always_ask = ["edit_file:src/*"]
```

A patch names its files inside its body, which no argument pattern can match,
so a rule on writes or edits also covers `apply_patch`: a tool-level rule
(`write_file`) the same way, and a path rule (`write_file:.github/*`) for every
patch, with a reason that names `edit_file` and `write_file` as the tools to use
instead.

## Approvals

The mode table decides which calls need approval. The approvals below answer
those calls; none of them answers a deny rule or an ask rule, which are decided
first:

| Approval | Answers |
|---|---|
| `--always-approve` | Every call that needs approval, except `exit_plan_mode`, which always shows the plan, and a retry on the host, which also needs `--allow-unsandboxed` |
| `--approve-tool PATTERN` | Matching calls; never an ask rule or an edit of a protected path, which only you or `--always-approve` answer |
| Profile `permission_rules.always_allow` | Matching calls the mode holds, as standing rules; never an `always_ask` rule |
| `A`, `/permissions allow` | Standing rules kept in `~/.zavora/rules/` |
| `T` | Standing rules for this session |
| The OS sandbox | Sandboxed commands run without a prompt in BUILD and AUTO ([`SANDBOX.md`](SANDBOX.md)); a retry on the host is answered only on its own card, or by `--allow-unsandboxed` with an approval flag |
| The approval reviewer (opt-in) | What the above leave of the worker's own calls, before you are asked: approve once, deny with a reason, or pass to you; never an ask rule, a protected path, a retry on the host or `exit_plan_mode` ([`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md)) |

A run with nobody to ask holds what needs approval instead of refusing it (with
the approval reviewer on, only what it passes on):

| Surface | Held call | Decided with |
|---|---|---|
| `ask`, `approvals resume` | Exit code 20 and the held calls in the output | `zavora-cli approvals`, from any process ([`HEADLESS.md`](HEADLESS.md#held-calls)) |
| `server serve` | `409` with `pending_approvals` | `/v1/approvals/{id}/approve` or `/deny`, then `/v1/sessions/{id}/resume` ([`SERVER_MODE.md`](SERVER_MODE.md)) |
| `mcp serve`, client without elicitation | A tool error naming the call | `zavora-cli --session-id S approvals approve N`, then the client calls again ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md)) |
| Background agents (`agents spawn`, `/spawn`, `spawn_agent`) | The run waits as `awaiting_approval` with `pending_approvals`; the worker exits | `zavora-cli approvals approve N --run RUN` then `agents resume RUN`, or `/runs decide RUN` in the Workspace ([`SUBAGENTS.md`](SUBAGENTS.md#runs-waiting-for-approval)). A parent agent sees the state but no tool decides or resumes |

`workflow`, `release-plan`, `agents run`, `agents parallel`, `teams run` and
`ralph` do not hold calls: a call that needs a person is refused, with a message
naming `--approve-tool`, `--always-approve` and a mode that allows it.

Holding is a mark on each run's configuration, not a process setting, so one
process can serve runs that hold beside runs that ask (an `mcp serve` client
that can answer elicitation, for one). Whether a person is at the terminal is a
property of the surface too: `ask`, `workflow`, `agents ...`, `teams run`,
`ralph`, `approvals`, `server serve` and `mcp serve` never wait on stdin.

Listings of held calls, the approval card and the `mcp serve` elicitation show a
call's arguments with secrets redacted and say so; `E` is off for such a call,
and the decision binds to the real arguments.

## Agents below the worker, and teams

A harness agent runs only at the root of a runner, so the agents that run below
one are plain agents, and they get the harness's own file and shell tools from a
second harness built from the same configuration:

| Agents | Their file and shell tools | Whose policy decides their calls | Who answers a held call |
|---|---|---|---|
| Built-in specialists, configured subagents | The harness's, from a delegate harness | The worker's, carried into every delegated run | The worker's prompter |
| Team members (`teams run`, `/teams run`) | The harness's, from the team's harness | The team's harness: the team's root runs under its layer | That harness's prompter (the card, or a refusal with nobody to ask) |

The harness decides another agent's calls by their effect: reads run in every
mode; edits, commands and tools with effects ask in BUILD and AUTO and are
refused in PLAN and READ-ONLY ([`PERMISSIONS.md`](PERMISSIONS.md#agents-below-the-worker)).
Their `bash` runs in the OS sandbox (or is absent where none works) and never
retries on the host. Calls to a specialist or a team member are delegations,
allowed in every mode; a team relationship that requires confirmation asks, and
`--approve-tool MEMBER` or `--always-approve` answers it. The approval reviewer
covers the worker's own calls only.

## Folder trust

Zavora's folder trust ([`FOLDER_TRUST.md`](FOLDER_TRUST.md)) is the only trust
decision. In addition to the inputs it already gates:

- `.adk/harness.toml` is listed in the trust summary and fingerprinted: any
  change to it asks again.
- In a trusted folder the harness reads it: a `mode` stricter than the
  profile's applies, a looser one is ignored and named in the summary.
- Its `[[hooks]]` run as workspace hooks, only while the folder is trusted for
  the file as it was read at startup.
- Hooks of an agent defined in the project (`.zavora/agents.toml`) are workspace
  hooks too; hooks of your own agents are user hooks and run in every folder.
- The harness never loads `AGENTS.md` itself: Zavora loads project instruction
  files, under folder trust.

## Hooks

An agent's `pre_tool` hooks run inside the harness's policy, for every call
their matcher names, whatever the tool and whichever agent makes it; a hook may
refuse a call, never allow one. `post_tool` hooks run after the harness's file
and shell tools. A matcher written with Zavora's 2.1 names covers the harness
tools they became (`execute_bash` covers `bash`, `fs_*` covers `read_file`,
`write_file` and `apply_patch`), and `mcp:server:*` also matches the tools'
provider-safe aliases (`mcp__server__*`).

The harness starts each hook through `zavora-cli hook-shim`, which keeps
Zavora's hook contract: the same stdin fields (`hook_point`, `tool_name`,
`tool_input`, `tool_response`), Zavora's 2.1 tool names in `tool_name` (the
harness's in `harness_tool_name`), and exit code 2 to block a call. A hook that
crashes or times out lets the call proceed. Your own hooks run on the host; a
project's hooks run inside the sandbox.

### What changed for hooks

| Change | Effect | What to do |
|---|---|---|
| Hook scripts that read `tool_input` | The harness tools take their own arguments: `write_file` has no `mode`, `edit_file` takes `path`, `old_string`, `new_string` | Read the new argument names; `harness_tool_name` names the harness tool |
| `post_tool` on Zavora's other tools and MCP tools | Not run: the harness runs `post_tool` hooks after its own file and shell tools only | Use a `pre_tool` hook, which runs for every tool |
| MCP tool names in hook input | `tool_name` is the provider-safe alias (`mcp__docs__search`) | Match either form |

## What else changed

| Change | Effect | What to do |
|---|---|---|
| A tool named like a harness tool | The tool is renamed `zavora_<name>` for the worker and every agent below it: of Zavora's own tools only `web_fetch` (feature `web-fetch`), a plugin tool with a harness tool's name, and an MCP tool that `tool_aliases` gives one (`grep`) | Rules that named `web_fetch` name `zavora_web_fetch`; alias MCP tools to names the harness does not use |
| `fs_write` `append` and `patch` modes | Not offered by the harness | The model uses `edit_file` or `apply_patch` |
| ripgrep options of `grep` | The harness `grep` takes a pattern, a path and globs | None for typical use |
| Where commands run | In the OS sandbox: no network, nothing outside the workspace writable, protected paths read-only | `--add-dir`, `--allow-host`, `[sandbox]` ([`SANDBOX.md`](SANDBOX.md#granting-more-access)) |
| Machines without a sandbox (Linux without bubblewrap) | The worker has no `bash`; file tools still work | Install bubblewrap, or `--no-sandbox` |
| The 2.1 read-only command list | Gone: sandboxed commands run unasked in BUILD; with `--no-sandbox` every command asks | None |
| `bash` environment | Commands get `PATH`, `HOME`, `LANG`, `LC_ALL`, `TMPDIR`, `TERM`, `USER` and `SHELL` only; provider keys and your other variables are not passed on | Set what a command needs in the command itself, or in a project script |
| `capability_enable` | Its `approved` argument is gone: the governed path's approval is the approval | None |

## Size and build time

Compared with 2.1, the harness adds `adk-harness`, `adk-devtools`, `dirs`,
`dirs-sys`, `option-ext` and `glob` to the dependency graph (`adk-sandbox` was
already there), and `similar` leaves it. Measured on macOS (arm64): the harness
grew the release binary by 4.2 MB (+3.9%) and a release build from clean by
about 53 s. Removing Zavora's own approval layer and file and shell tools (about
5,600 lines) left the binary the same size (113.5 MB; the linker had already
dropped the unused code) and shortened a release build of Zavora's own crate
from 136 s to 108 s.
