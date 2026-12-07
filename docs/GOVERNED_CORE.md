# The governed core

The governed core runs Zavora's worker as ADK-Rust's harness agent: the
harness's file and shell tools replace Zavora's own, and four modes decide what
each kind of call may do. Everything else stays: the Workspace, classic chat,
headless runs, sessions, compaction, skills, MCP servers, specialists, teams,
permission rules, folder trust and the kill switch.

> **Note:** the governed core is opt-in in 2.2. It is built only with the cargo
> feature `governed-core`; a build without it behaves exactly as before. A later
> release turns the feature on by default, and the release after that removes
> the old file and shell tools.

## Turning it on

```bash
cargo install zavora-cli --features governed-core
# or, in a checkout
cargo build --release --features governed-core
```

`zavora-cli doctor` and `/status` work the same in either build. A build with the
governed core accepts `/mode auto` and `/mode read-only`; a build without it
answers that those modes need the governed core.

## What changes

| Area | Without the governed core | With it |
|---|---|---|
| Worker | Zavora's agent | ADK-Rust harness agent at the root of Zavora's runner |
| File tools | `fs_read`, `fs_write`, `file_edit`, `glob`, `grep` | `read_file`, `write_file`, `edit_file`, `apply_patch`, `glob`, `grep` |
| Shell | `execute_bash` on the host, behind a read-only command list | `bash`, `shell_output`, `shell_kill` in the OS sandbox ([`SANDBOX.md`](SANDBOX.md)) |
| Modes | BUILD and PLAN | READ-ONLY, PLAN, BUILD (ask) and AUTO; see [`MODES.md`](MODES.md) |
| What asks | Each tool's own confirmation wrapper | The harness's mode table, answered by the same approvals |
| PLAN | Zavora's tool wrappers refuse changes | The harness refuses edits, commands and tools with effects; `exit_plan_mode` asks to leave |
| `/agent` | Trusts the core tools for the session | `/mode auto` |
| Approvals | `Y`, `T`, `N`; session trust per tool | `Y`, `T`, `A`, `E`, `N`; standing rules (`/permissions`) |
| `.adk/harness.toml` | Ignored | Read in a trusted folder: its `mode` may only tighten, its hooks run as workspace hooks |
| Specialists, configured subagents, `plan_work` | Tools | Delegates: callable in every mode; the calls they make are decided by the same policy |
| Teams (`zavora-cli teams run`), durable workers | Unchanged | Unchanged: team members stay plain agents under the team runner's rules |
| `server serve` | Refuses a call that needs approval | Holds it: `409` with the held calls, approval endpoints, and resume ([`SERVER_MODE.md`](SERVER_MODE.md#held-calls-governed-core)) |
| `mcp serve` | Zavora's built-in tools, approved only by the server's flags | A harness worker per MCP session: the harness tools, the session's mode, the sandboxed shell; a call that needs approval is asked through MCP elicitation or held ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md#with-the-governed-core)) |
| Approval reviewer | None | Opt-in (`--reviewer`, `[reviewer]`): a small model answers held calls before you are asked ([`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md)) |

## Tool names

The governed worker sees the harness's names. Configuration written with
Zavora's names keeps working: every permission rule, `--approve-tool` pattern,
`always_allow` pattern, session rule (`/allow`, `/deny`), agent
`allow_tools`/`deny_tools` list and hook matcher is enforced on both names.

| Zavora name | Harness name | Argument a content pattern matches |
|---|---|---|
| `fs_read` | `read_file` | `path` |
| `fs_write` | `write_file`, and `apply_patch` | `path` |
| `file_edit` | `edit_file`, and `apply_patch` | `file_path` (Zavora), `path` (harness) |
| `execute_bash` | `bash`, `shell_output`, `shell_kill` | `command` |
| `glob`, `grep` | `glob`, `grep` | none |

Before and after, for the same intent:

```toml
# Before: Zavora's names
[profiles.default.permission_rules]
always_deny = ["execute_bash:rm -rf*", "fs_write:.github/*"]
always_ask = ["file_edit:src/*"]
```

```toml
# After: either spelling works in 2.2; the harness names are the ones to use
[profiles.default.permission_rules]
always_deny = ["bash:rm -rf*", "write_file:.github/*"]
always_ask = ["edit_file:src/*"]
```

A patch names its files inside its body, which no argument pattern can match,
so a rule on writes or edits also covers `apply_patch`: a tool-level rule
(`fs_write`) the same way, and a path rule (`fs_write:.github/*`) for every
patch, with a reason that names `edit_file` and `write_file` as the tools to use
instead.

### What breaks

| Change | Effect | What to do |
|---|---|---|
| A tool named like a harness tool | The Zavora tool is renamed `zavora_<name>`; today only `web_fetch` (feature `web-fetch`) | Rules that named `web_fetch` name `zavora_web_fetch` |
| Hook scripts that read `tool_input` | The harness tools take their own arguments: `write_file` has no `mode`, `edit_file` takes `path`, `old_string`, `new_string` | Read the new argument names; `harness_tool_name` in the hook input names the harness tool |
| Hook exit codes | Unchanged: exit code 2 blocks a call. A hook that crashes or times out lets the call proceed, as before | None |
| `fs_write` `append` and `patch` modes | Not offered by the harness | The model uses `edit_file` or `apply_patch` |
| ripgrep options of `grep` | The harness `grep` takes a pattern, a path and globs | None for typical use |
| Where commands run | In the OS sandbox: no network, nothing outside the workspace writable, protected paths read-only | `--add-dir`, `--allow-host`, `[sandbox]` ([`SANDBOX.md`](SANDBOX.md#granting-more-access)) |
| Machines without a sandbox (Linux without bubblewrap) | The worker has no `bash` | Install bubblewrap, or `--no-sandbox` |
| Stage 1's read-only command list | Gone: sandboxed commands run unasked in BUILD; with `--no-sandbox` every command asks | None |
| `bash` environment | Commands get `PATH`, `HOME`, `LANG`, `LC_ALL`, `TMPDIR`, `TERM`, `USER` and `SHELL` only; the caller's other variables, provider keys included, are not passed on | Set what a command needs in the command itself, or in a project script |
| `tool_confirmation_mode = "always"` | Starts sessions in BUILD and adds `always_ask = ["*"]`: every call asks, reads included, and no standing rule answers | Use `mcp-only` and standing rules to ask less |
| Old tool names in configuration | Work, with one note per process naming the new names | Rename them; the old names stop working in Zavora 3.0 |

## Approvals

The harness's mode table decides which calls need approval. The approvals that
answered a tool's own prompt answer those calls; none of them answers a deny
rule or an ask rule, which are decided first:

| Approval | Answers |
|---|---|
| `--always-approve` | Every call that needs approval, except `exit_plan_mode`, which always shows the plan |
| `--approve-tool PATTERN` | Matching calls, an ask rule's included |
| Profile `permission_rules.always_allow` | Matching calls the mode holds, as standing rules; never an `always_ask` rule |
| `A`, `/permissions allow` | Standing rules kept in `~/.zavora/rules/` |
| `T`, `/allow` | Standing rules for this session |
| The OS sandbox | Sandboxed commands run without a prompt in BUILD and AUTO ([`SANDBOX.md`](SANDBOX.md)); a retry on the host is answered only on its own card, or by `--allow-unsandboxed` with an approval flag |
| The approval reviewer (opt-in) | What the above leave of the worker's own calls, before you are asked: approve once, deny with a reason, or pass to you; never an ask rule, a protected path, a retry on the host or `exit_plan_mode` ([`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md)) |

A run with nobody to ask holds what needs approval instead of refusing it (with
the approval reviewer on, only what it passes on):

| Surface | Held call | Decided with |
|---|---|---|
| `ask`, `approvals resume` | Exit code 20 and the held calls in the output | `zavora-cli approvals`, from any process ([`HEADLESS.md`](HEADLESS.md#held-calls)) |
| `server serve` | `409` with `pending_approvals` | `/v1/approvals/{id}/approve` or `/deny`, then `/v1/sessions/{id}/resume` ([`SERVER_MODE.md`](SERVER_MODE.md#held-calls-governed-core)) |
| `mcp serve`, client without elicitation | A tool error naming the call | `zavora-cli --session-id S approvals approve N`, then the client calls again ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md#with-the-governed-core)) |
| Background agents (`agents spawn`, `/spawn`, `spawn_agent`) | The run waits as `awaiting_approval` with `pending_approvals`; the worker exits | `zavora-cli approvals approve N --run RUN` then `agents resume RUN`, or `/runs decide RUN` in the Workspace ([`SUBAGENTS.md`](SUBAGENTS.md#runs-waiting-for-approval)). A parent agent sees the state but no tool decides or resumes |

Holding is a mark on each run's configuration, not a process setting, so one
process can serve runs that hold beside runs that ask (an `mcp serve` client
that can answer elicitation, for one).

One prompter answers for every surface: the Workspace card (`Y`, `T`, `A`, `E`,
`N`), the classic `[y/n/t/a/e]` prompt, MCP elicitation for an `mcp serve`
client that supports it, and, for a run with nobody to ask that does not hold
(`workflow`, `agents run`, `teams run`, `ralph`), a refusal that says how to
allow the call.
[`MODES.md`](MODES.md#standing-approvals) covers standing approvals, the card
and `/permissions`.

Listings of held calls, the approval card and the `mcp serve` elicitation show a
call's arguments with secrets redacted and say so; `E` is off for such a call,
and the decision binds to the real arguments. Every result the worker's tools
return, and every result `mcp serve` sends a client, is screened for secrets
first ([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)).

Team members (`zavora-cli teams run`) are plain agents, so standing rules do not
apply to them; their approval card offers `Y`, `T` and `N`, and `E` for a
governed team relationship ([`TEAMS.md`](TEAMS.md)).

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
  files, under folder trust, as before.

## Hooks

An agent's `pre_tool` and `post_tool` hooks run for the harness tools their
matcher names (`execute_bash` covers `bash`, `fs_*` covers `read_file`,
`write_file` and `apply_patch`). Zavora's own tools keep running their hooks
themselves, so a hook never runs twice for one call. The harness starts each
hook through `zavora-cli hook-shim`, which keeps Zavora's hook contract: the same
stdin fields (`hook_point`, `tool_name`, `tool_input`, `tool_response`), Zavora's
tool names in `tool_name`, and exit code 2 to block a call.

## Size and build time

Measured on macOS (arm64) for the same commit:

| | Without | With `governed-core` |
|---|---|---|
| Extra crates | — | `adk-harness`, `adk-devtools`, `dirs`, `dirs-sys`, `option-ext`, `glob` |
| Release build from clean | 456 s | +53 s (the extra crates and Zavora itself) |
| Debug build from clean, no debug info | 189 s | +34 s |
| Release binary | 106.3 MB | 110.4 MB (+4.2 MB, +3.9%) |
| Debug binary, no debug info | 223.4 MB | 231.7 MB (+8.3 MB) |
