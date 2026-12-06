# Modes

A mode decides what each kind of tool call may do in a session. Every build has
BUILD and PLAN. A build with the governed core (cargo feature `governed-core`,
[`GOVERNED_CORE.md`](GOVERNED_CORE.md)) adds READ-ONLY and AUTO and enforces all
four through ADK-Rust's harness policy.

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
| Workspace | `Shift+Tab` cycles BUILD, PLAN, AUTO (BUILD and PLAN without the governed core); clicking the header does the same | The current session, from the next prompt |
| Workspace | `/mode build`, `/mode plan`, `/mode auto`, `/mode read-only` | The current session, from the next prompt |
| Workspace and classic chat | `/agent` | With the governed core: `/mode auto` |
| Command line | `--mode read-only\|plan\|ask\|auto` (also `build`), `ZAVORA_MODE` | Sessions without a recorded mode |
| Profile | `mode = "plan"` | Sessions without a recorded mode |

```toml
[profiles.default]
mode = "plan"
```

Without `mode`, a profile's `tool_confirmation_mode` picks the starting mode:
`never` starts in AUTO, `mcp-only` and `always` in BUILD.

With the governed core, the mode belongs to the session. It is kept in one file
per session under `~/.zavora/modes/`, outside the session's own state, so no
tool, delegate or instruction file can change it. Resuming a session resumes
its mode; a new session starts in the profile's mode. A headless run on the same
session uses the mode the session last had.

A project's `.zavora/config.toml` may choose a stricter starting mode than
yours, never a looser one, and only in a trusted folder; a project's
`.adk/harness.toml` `mode` follows the same rule ([`FOLDER_TRUST.md`](FOLDER_TRUST.md)).

## What each mode allows, by kind of call

With the governed core, the harness classes every call and looks the class up
in its mode table:

| Kind of call | READ-ONLY | PLAN | BUILD | AUTO |
|---|---|---|---|---|
| Read (`read_file`, `glob`, `grep`); specialists, subagents, `time_agent`, `memory_agent`, `plan_work` | Run | Run | Run | Run |
| `exit_plan_mode` | Refused | Asks | Refused | Refused |
| Edit (`write_file`, `edit_file`, `apply_patch`) | Refused | Refused | Asks | Runs |
| Edit of a protected path (`.git/`, `.adk/`, `.claude/`, `AGENTS.md`, `CLAUDE.md`, `.envrc`, CI and build configuration) | Refused | Refused | Asks every time | Asks every time |
| Shell on the host (`bash`) | Refused | Refused | Asks | Asks |
| A Zavora tool that declares itself read-only | Run | Run | Run | Run |
| Any other tool: GitHub, MCP, web, memory writes | Refused | Refused | Asks | Asks |

The shell runs on the host in this release, so PLAN and READ-ONLY refuse every
command. With the OS sandbox (a later release), PLAN runs read-only commands
inside it.

### Leaving PLAN

In PLAN the model investigates and then calls `exit_plan_mode` with its plan.
Approving the call switches the session to BUILD (or AUTO, when the plan asks
for it) from the next prompt; the Workspace header changes and a line says so.
Denying it keeps PLAN.

### Delegates

Specialists (`developer_agent`, `research_agent`, ...), configured subagents,
the search agent and `plan_work` are delegates: calling one is allowed in every
mode, and every call the delegate makes is decided by the same mode and rules
under the delegate's own name. A delegate cannot do in PLAN what the worker
cannot.

## Standing approvals

An approval you already gave answers a call the mode holds, so BUILD does not
ask again for something you allowed:

| Approval | Lasts | Set with |
|---|---|---|
| `T` on an approval card | The session, for the agent that asked | The card |
| `/allow PATTERN` | The session | The command |
| `permission_rules.always_allow` | Always | Your own `~/.zavora/config.toml` (a project's is ignored) |
| `--approve-tool PATTERN` | The run | The flag |
| `--always-approve` | The run | The flag |
| Read-only shell commands (`git status`, `ls`, `cat`) | Always | Built in |

None of them answers a deny rule, an ask rule (`always_ask`,
`require_confirm_tool`), an edit of a protected path, or `exit_plan_mode`; each
of those asks every time. Patterns use either tool name
([`GOVERNED_CORE.md`](GOVERNED_CORE.md#tool-names)).

> **Note:** approvals that persist across sessions with a scope you choose
> (this session, this folder, everywhere) and a `/permissions` command to list
> and revoke them are the next step of the governed core.

## Runs with nobody to ask

A headless run (`zavora-cli ask`, `--output-format json`), `server serve` and
`mcp serve` cannot ask. A call the mode holds is refused with a message naming
`--approve-tool TOOL`, `--always-approve`, and a mode that allows it; the run
continues. Choose the mode for an unattended run with `--mode`:

```bash
zavora-cli --mode plan ask "review the open TODOs and propose an order"
```
