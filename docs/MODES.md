# Modes

A mode decides what each kind of tool call may do in a session. There are four,
enforced for every call by ADK-Rust's harness policy
([`GOVERNED_CORE.md`](GOVERNED_CORE.md)).

| Mode | Config name | Reads | Edits | Shell and tools with effects |
|---|---|---|---|---|
| READ-ONLY | `read_only` | Run | Refused | Refused |
| PLAN | `plan` | Run | Refused | Refused; `exit_plan_mode` asks to leave PLAN |
| BUILD | `ask` | Run | Ask | Ask |
| AUTO | `auto` | Run | Run | Ask |

A refused call does not run; the model is told why and continues. A call that
asks waits for you, or for an approval you already gave
([Standing approvals](#standing-approvals)). Deny rules refuse a call in every
mode, and ask rules ask in every mode, AUTO included
([`PERMISSIONS.md`](PERMISSIONS.md)).

## Choosing a mode

| Where | How | Applies to |
|---|---|---|
| Workspace | `Shift+Tab` cycles BUILD, PLAN, AUTO; clicking the header does the same | The current session, from the next prompt |
| Workspace | `/mode build`, `/mode plan`, `/mode auto`, `/mode read-only` | The current session, from the next prompt |
| Workspace and classic chat | `/agent` (deprecated, goes in 3.0) | Same as `/mode auto` |
| Classic chat | `/mode`, `/mode build\|plan\|auto\|read-only` | The current session |
| Command line | `--mode read-only\|plan\|ask\|auto` (also `build`), `ZAVORA_MODE` | Sessions without a recorded mode |
| Profile | `mode = "plan"` | Sessions without a recorded mode |

```toml
[profiles.default]
mode = "plan"
```

Without `mode`, a profile's `tool_confirmation_mode` (deprecated, goes in 3.0)
picks the starting mode: `never` starts in AUTO, `mcp-only` and `always` in
BUILD.

The mode belongs to the session. It is kept in one file
per session under `~/.zavora/modes/`, outside the session's own state, so no
tool, delegate or instruction file can change it. Resuming a session resumes
its mode; a new session starts in the profile's mode. A headless run (`ask`,
`approvals resume`) records no mode of its own: on a session with a recorded
mode it runs in that mode, and when its `--mode` differs it says so on stderr
(a `warning:` when `--mode` was the stricter one); on any other session it runs
in its `--mode`, else the profile's. `approvals resume` without `--mode`
continues in the mode the run that held the calls ran in. A run the session starts — a
delegated task (`/delegate`), a subagent (`/spawn`, `spawn_agent`), a Ralph loop —
starts in the session's current mode.

A project's `.zavora/config.toml` may choose a stricter starting mode than
yours, never a looser one, and only in a trusted folder; a project's
`.adk/harness.toml` `mode` follows the same rule ([`FOLDER_TRUST.md`](FOLDER_TRUST.md)).

## What each mode allows, by kind of call

The harness classes every call and looks the class up in its mode table:

| Kind of call | READ-ONLY | PLAN | BUILD | AUTO |
|---|---|---|---|---|
| Read (`read_file`, `glob`, `grep`); specialists, subagents, `time_agent`, `memory_agent`, `plan_work` | Run | Run | Run | Run |
| `exit_plan_mode` | Refused | Asks | Refused | Refused |
| Edit (`write_file`, `edit_file`, `apply_patch`) | Refused | Refused | Asks | Runs |
| Edit of a protected path ([the list below](#protected-paths)) | Refused | Refused | Asks every time | Asks every time |
| Shell in the OS sandbox (`bash`) | Refused | Runs, workspace read-only | Runs without asking ([`SANDBOX.md`](SANDBOX.md#why-commands-run-without-asking)) | Runs without asking |
| Shell on the host (`--no-sandbox`) | Refused | Refused | Asks | Asks |
| A retry on the host (`unsandboxed: true`) | Refused | Refused | Asks every time, on its own card | Asks every time, on its own card |
| A Zavora tool that declares itself read-only | Run | Run | Run | Run |
| Any other tool: GitHub, MCP, web, memory writes | Refused | Refused | Asks | Asks |

`bash` runs in the OS sandbox ([`SANDBOX.md`](SANDBOX.md)): the workspace
writable (read-only in PLAN), protected paths read-only, no network. Where no
sandbox works it is not offered, unless you turn the sandbox off.

### Protected paths

An edit through `write_file`, `edit_file` or `apply_patch` of any of these asks
every time, in BUILD and AUTO, whatever the case of its name:

| Where | Paths | Protected by |
|---|---|---|
| At any depth | `.git/`, `.adk/`, `.skills/`, `.claude/`, `AGENTS.md`, `AGENT.md`, `CLAUDE.md`, `MEMORY.md`, `.envrc`, `lefthook.yml`, `lefthook.yaml` | The harness |
| At any depth | `.zavora/`, `.agents/`, `.mcp.json`, `.opencode/`, `.gemini/`, `.grok/`, `.kiro/`, `GEMINI.md`, `AGENTS.override.md`, `CLAUDE.local.md` | Zavora: files it loads as configuration |
| At the workspace root | `.github/`, `scripts/`, `xtask/`, `publish.sh`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `CODEOWNERS` | The harness: CI, scripts, release and Rust build configuration |

Other build files — `package.json`, `Makefile`, `build.rs`, `pyproject.toml`,
`.gitmodules`, a `Cargo.toml` below the root — are ordinary edits: they ask in
BUILD and run in AUTO. To have one ask in AUTO too, add an ask rule, such as
`always_ask = ["write_file:package.json", "edit_file:package.json", "apply_patch:package.json"]`
([`PERMISSIONS.md`](PERMISSIONS.md#ask-rules)).

### Leaving PLAN

In PLAN the model investigates and then calls `exit_plan_mode` with its plan.
Approving the call switches the session to BUILD (or AUTO, when the plan asks
for it) from the next prompt; the Workspace header changes and a line says so.
Denying it keeps PLAN.

Headless, a `--mode plan` run holds `exit_plan_mode` and exits with 20. Approve
it with `zavora-cli approvals approve N`, then `zavora-cli approvals resume`:
the resume decides the call in PLAN, where it was held, records the new mode,
and prints "The plan is approved. The session is now in BUILD mode, from its
next prompt" with the command that continues the work.

### Delegates

Specialists (`developer_agent`, `research_agent`, ...), configured subagents,
the search agent and `plan_work` are delegates: calling one is allowed in every
mode, and every call the delegate makes is decided by the same mode and rules
under the delegate's own name. A delegate cannot do in PLAN what the worker
cannot, and its edits and commands ask in AUTO as well as BUILD
([`PERMISSIONS.md`](PERMISSIONS.md#agents-below-the-worker)). Team members are
decided the same way.

## Standing approvals

An approval you give can stand: a standing rule answers
the calls it covers without asking, in the mode the session is in.

| Approval | Lasts | Set with |
|---|---|---|
| `A` on an approval card | Every session for commands and tools; this session for edits (the harness scopes edit rules to a session) | The card |
| `T` on an approval card | This session | The card |
| `/permissions allow PATTERN` | Every session | The command |
| `/allow PATTERN` (deprecated: `T` or `/permissions allow`) | This session | The command |
| `permission_rules.always_allow` | Always | Your own `~/.zavora/config.toml` (a project's is ignored) |
| `--approve-tool PATTERN` | The run | The flag |
| `--always-approve` | The run | The flag |
| Commands in the OS sandbox | Always, unless hosts or the network are allowed | Built in ([`SANDBOX.md`](SANDBOX.md#why-commands-run-without-asking)) |

A rule from a card covers what the card offered: the command's program and
subcommand (`cargo test`), the folder an edit writes into, or the tool. Rules
you grant are kept in `~/.zavora/rules/`; rules from your configuration are
shown with them and change only in the file.

None of them answers a deny rule, an ask rule (`always_ask`,
`require_confirm_tool`, `tool_confirmation_mode = "always"`), an edit of a
protected path, or `exit_plan_mode`; each of those asks every time. Patterns use
either tool name ([`GOVERNED_CORE.md`](GOVERNED_CORE.md#tool-names)) and may end
in one `*`: `bash:cargo test*` allows commands that start with `cargo test` (one
command; chained commands are never covered), `write_file:src/*` allows writes
inside `src`, including patches that write only there.

### The approval reviewer

With the approval reviewer on (`--reviewer`, or `[reviewer] enabled = true` in
your own configuration), a small model answers what standing rules leave, before
you are asked: in BUILD and AUTO by default, for edits, commands on the host,
Zavora tools and MCP tools. It approves a call once, denies it with a reason the
agent reads, or passes it to you, and the card then says why. It never answers a
deny rule, an ask rule, an edit of a protected path, a retry on the host,
`exit_plan_mode`, or a command that deletes recursively, discards or force-pushes
history, uses `sudo`, publishes or hides its program from the words (`$x`); and
it adds nothing to the standing rules. See
[`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md).

### Managing them

| Command | Does |
|---|---|
| `/permissions` | Lists every rule that applies to this session, numbered, and the approval reviewer's state |
| `/permissions allow PATTERN` | Allows matching calls in every session |
| `/permissions deny PATTERN` | Refuses matching calls for this session |
| `/permissions revoke N` | Removes rule `N` from the list (not a configuration rule) |
| `/allow PATTERN`, `/deny PATTERN` | Deprecated, goes in 3.0: this session's allow and deny |

### The approval card

| Key | Answer |
|---|---|
| `Y` | Run this call once |
| `T` | Run it and allow the same kind of call for this session |
| `A` | Run it and remember the rule the card offers |
| `E` | Edit the arguments in the composer, then `Enter` runs the edited call (checked again by the rules and the mode) or `Esc` returns to the card |
| `N`, `Esc` | Do not run it; the model is told, and the rest of its current batch of calls is not run |

The classic chat offers the same answers on a `[y/n/t/a/e]` prompt; `e` asks for
the new arguments as one line of JSON. An `exit_plan_mode` card shows the whole
plan and offers `Y` and `N`.

## Runs with nobody to ask

A headless `zavora-cli ask` holds a call the mode holds: the run stops, exits
with code 20 and lists the call, and `zavora-cli approvals approve N` then
`approvals resume` continue it ([`HEADLESS.md`](HEADLESS.md#held-calls)).
`server serve` holds it too and answers `409`
([`SERVER_MODE.md`](SERVER_MODE.md#held-calls)); `mcp serve` asks
the client's user through MCP elicitation, or holds it for a client that cannot
be asked ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md)); a background agent
waits as `awaiting_approval`.
The other automation commands (`workflow`, `agents run`, `teams run`, `ralph`)
refuse such a call with a message naming `--approve-tool TOOL`,
`--always-approve`, and a mode that allows it. With the approval reviewer on, it
answers first, and only what it passes on is held or refused. Choose the mode for an unattended
run, a server or an MCP session with `--mode`:

```bash
zavora-cli --mode plan ask "review the open TODOs and propose an order"
```
