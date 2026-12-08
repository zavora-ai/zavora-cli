# What changed in safety in 2.2

Zavora 2.2 hands every safety decision to ADK-Rust 3.0's governed tool path:
the same checks, in the same order, for every tool call of every agent, on every
surface. This page is what you will notice. [`MIGRATION_GUIDE_v2.2.md`](MIGRATION_GUIDE_v2.2.md)
has every setting with before and after examples, and
[`GOVERNED_CORE.md`](GOVERNED_CORE.md) how it works.

## At a glance

| Area | 2.1 | 2.2 |
|---|---|---|
| Who decides a tool call | A Zavora wrapper around each tool | ADK-Rust's `authorize_tool_call`, before the tool starts, for the worker, specialists, subagents, team members, background agents and `mcp serve` |
| Modes | BUILD and PLAN, PLAN enforced by Zavora's wrappers | READ-ONLY, PLAN, BUILD and AUTO, enforced by the harness's mode table ([`MODES.md`](MODES.md)) |
| Shell commands | On the host; a list of read-only commands ran unasked, everything else asked | In the OS sandbox: Seatbelt on macOS, bubblewrap on Linux, a partial restricted token on Windows; unasked in BUILD where the sandbox guards the protected paths ([`SANDBOX.md`](SANDBOX.md)) |
| File tools | `fs_read`, `fs_write`, `file_edit`, path checks against the working directory | `read_file`, `write_file`, `edit_file`, `apply_patch`, confined to the workspace (`..`, absolute paths and symlinks refused); `edit_file` needs a fresh read of the file |
| A cloned repository | Its configuration, hooks, agents, plugins, skills and MCP servers loaded at once | Nothing of it loads until you trust the folder, and a configuration file added, changed or removed since asks again; a headless run exits 42 naming it ([`FOLDER_TRUST.md`](FOLDER_TRUST.md)) |
| Deny rules | Enforced by the wrapper | Enforced on the governed path, over every approval, `--always-approve` included |
| Ask rules | `always_allow` beat `always_ask`; `--approve-tool` answered them | `always_ask` beats every standing approval and `--approve-tool`; a person or `--always-approve` answers it |
| Path and shell rules | Matched the text the call wrote | A deny or ask matches every spelling of every path a call acts on (`./.env`, `src/../.env`, the absolute path, `.ENV`, through a link) and every command of a line; an allow answers one simple command, or the path in its normalised form ([`PERMISSIONS.md`](PERMISSIONS.md#patterns)) |
| Approvals | `Y`, `T` (trust a tool for the session), `N` | `Y`, `T` (this session), `A` (every session, in `~/.zavora/rules/`), `E` (edit the arguments), `N`; an approval binds to the exact call |
| `--always-approve` | Trusted every tool for the process | Answers every call that needs approval; deny rules, PLAN and READ-ONLY still refuse, the sandbox stays on, a retry on the host also needs `--allow-unsandboxed` |
| Headless `ask` that needs an approval | Refused the call, carried on, exit 0 | Holds the call and exits with code 20; `zavora-cli approvals`, run in the same project, decides, `approvals resume` from the directory the call was held in continues ([`HEADLESS.md`](HEADLESS.md#held-calls)). A decision answers its call whatever mode or flags the session continues with: a denied call never runs, and a waiting one runs only on its decision |
| `server serve` | Refused the call | Holds it: `409`, approval endpoints, resume ([`SERVER_MODE.md`](SERVER_MODE.md#held-calls)) |
| Background agents | Refused the call | The run waits as `awaiting_approval` until you decide ([`SUBAGENTS.md`](SUBAGENTS.md#runs-waiting-for-approval)) |
| `mcp serve` | Built-in tools, approved only by the server's flags | A harness worker per session; a call that needs approval is asked through MCP elicitation or held |
| Secrets in tool output | Reached the model | Redacted before the model sees them ([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)) |
| Kill switch | — | `/freeze`, `POST /v1/admin/freeze` stop every tool and model call in the process ([`KILL_SWITCH.md`](KILL_SWITCH.md)) |
| Approval reviewer | — | Opt-in: a small model answers routine calls before you are asked ([`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md)) |

## Your first run on each system

| | macOS | Linux | Windows |
|---|---|---|---|
| Sandbox | Seatbelt, built in | bubblewrap: install it (`sudo apt install bubblewrap`); on Ubuntu 24.04 also `sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0` | Restricted token through Git for Windows' `sh` |
| Commands in BUILD | Run without asking; writing a root-level protected path (`.zavora/`, `AGENTS.md`, ...) stops the command | Ask until the root's protected paths (`.git`, `.adk`, `.zavora`, `AGENTS.md`, ...) exist, in BUILD and AUTO; `/sandbox` names them and the one command that creates them | Always ask: the restricted token does not confine reads or the network |
| Without a working sandbox | — | No shell for the assistant; file tools still work. `--no-sandbox` runs commands on the host, each asking | Same as Linux |
| Network inside a command | Off | Off | Open (not confined) |

`zavora-cli doctor` shows which applies and what to install. The first-run setup
says the same, and a folder with project configuration asks you to trust it
before the Workspace opens.

## What still works

- Configuration with the 2.1 tool names (`fs_write`, `execute_bash`, ...) in
  rules, flags, agent tool lists and hook matchers, with one note per process.
- `tool_confirmation_mode`, `--tool-confirmation-mode` and
  `ZAVORA_TOOL_CONFIRMATION_MODE`, mapped to a starting mode, with a note.
- `/agent`, `/allow` and `/deny`, as aliases of `/mode auto`, a session rule and
  `/permissions deny`, with a note.

All of these go in Zavora 3.0.

## What to check after upgrading

| If you | Check |
|---|---|
| Run Zavora in CI or scripts | Exit code 20 means "held for a person", not a failure of the run; pass `--trust` for the checkout, and approval flags for the calls you expect ([`HEADLESS.md`](HEADLESS.md)). Approval flags answer new calls only: a call already held waits for `approvals approve` or `deny` |
| Call the server's `/v1/ask` | Handle `409 Conflict` with `pending_approvals` |
| Build or test projects that download dependencies | Commands have no network: allow hosts (`--allow-host`, `[sandbox] allow`), approve a retry on the host, or use `--no-sandbox` |
| Kept settings in a project's `.zavora/config.toml` | Approvals and looser modes there are ignored even in a trusted folder; move them to `~/.zavora/config.toml` |
| Use hooks | Hook input carries the harness's arguments; `post_tool` hooks run after the harness's file and shell tools only |
| Use teams or specialists | Their edits and commands ask in AUTO as well as BUILD |
| Install with `--features sandbox` | The feature and its `sandbox_exec` tool are gone: every build has the OS sandbox, and `bash` runs commands in it. Drop the feature from the install command, which otherwise fails |
| Approve commands with `--approve-tool bash:PREFIX*` or `bash:` allow rules | They answer one simple command of plain words: `cargo test && cargo clippy`, a pipe, `2>/dev/null`, a quoted argument or `$VAR` now asks, or is refused where nobody is asked. Approve each command, or name `bash` alone |
| Relied on `fs_write` refusing `.env` | `read_file` still refuses `.env` and `.env.*` files, except the templates `.env.example`, `.env.sample` and `.env.template`; writing one is an ordinary edit (asks in BUILD, runs in AUTO). Add `always_deny = ["write_file:.env"]` to keep refusing writes to the project's top-level `.env` |

## Known limits

- The kill switch stops the process it is pressed in; other Zavora processes
  keep running.
- `teams run`, `agents run`, `workflow` and `ralph` refuse a call that needs a
  person instead of holding it.
- A shell content rule (`bash:git push*`) matches the text of each command a
  line runs; the sandbox, not the rule, keeps a command inside the workspace.
- On Windows the sandbox is partial: protected paths are writable, reads and the
  network are not confined.
- Zavora's MCP client declines every question an MCP server asks back
  (elicitation).
- On macOS, a git command run by the agent that would rewrite a protected file
  at the project root (`AGENTS.md`, `CLAUDE.md`, `.claude/`, `.cargo/`,
  `.zavora/config.toml`) is killed and leaves `.git/index.lock` behind. Delete
  the lock and run the command yourself.
- Folder trust checks a file's digest up to 500 ms before the loader reads it. A
  process rewriting an instruction file as a run starts can get its text loaded
  without a trust prompt.
- `/undo` restores nothing: the harness file tools do not record file history.
