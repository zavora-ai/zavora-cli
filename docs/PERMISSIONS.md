# Tool permissions and approvals

Every tool call the model makes is decided in two places, in this order:

1. **The governed tool path.** ADK-Rust runs every call through
   `adk_core::authorize_tool_call` before the tool starts. Zavora gives it the
   kill switch and the profile's `always_deny` and `always_ask` rules. A call
   refused here never reaches the tool, whatever approval exists.
2. **The approval wrapper** on the sealed tool surface, which decides whether a
   call that may run needs a person's yes.

The same rules apply to the worker, the built-in specialists, configured
subagents, teams, Ralph and `mcp serve`, because they all run on the same
sealed surface and the same run configuration.

Which rules exist depends on [folder trust](FOLDER_TRUST.md): a project's
`.zavora/config.toml` contributes only in a trusted folder, and there it can add
`always_deny`, `always_ask` and `require_confirm_tool` entries but not
`always_allow` or `approve_tool`, and it cannot loosen `tool_confirmation_mode`.
Approvals come from your own configuration and the command line.

## Evaluation order

| Step | Where | Check | Result |
|---:|---|---|---|
| 1 | Governed path | [Kill switch](KILL_SWITCH.md) | While frozen, no tool call or model call starts; the run ends with the freeze reason. |
| 2 | Governed path | Profile `permission_rules.always_deny` | A pattern naming the tool removes it from the surface. A `tool:content` pattern refuses matching calls. Deny wins over every approval below, including `--always-approve`. |
| 3 | Governed path | Profile `permission_rules.always_ask` and `require_confirm_tool` | The call waits for an approval — see [Ask rules](#ask-rules). |
| 4 | Wrapper | `approved` and `allow_dangerous` arguments supplied by the model | Removed. Only the wrapper sets them, after an approval. |
| 5 | Wrapper | PLAN mode (Workspace only) | Calls that could change anything are refused until you switch back to BUILD. |
| 6 | Wrapper | Session `/deny` patterns | Refused. |
| 7 | Wrapper | Approval that already exists | Runs without asking — see [Approvals that already exist](#approvals-that-already-exist). |
| 8 | Wrapper | Shell commands that need no approval | Run without asking — see [Shell commands that need no approval](#shell-commands-that-need-no-approval). |
| 9 | Wrapper | Nobody to ask | Refused with an error naming `--approve-tool` and `--always-approve`. Applies to headless commands, `server serve`, and `mcp serve`. |
| 10 | Wrapper | Somebody to ask | The Workspace shows an approval card (`Y` allow once, `T` trust for the session, `N` deny); classic chat asks `[y/n/t]`. |

A call that runs then passes through `pre_tool` hooks (exit code `2` blocks it),
executes, and passes through `post_tool` hooks.

Two guardrails sit on the governed path as well
([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)):

| When | Check | Result |
|---|---|---|
| After the policy, before any approval | A write (`write_file`, `edit_file`, `apply_patch`, `fs_write`, `file_edit`) whose new content holds a `[REDACTED:<kind>]` placeholder copied from a redacted result | Refused like a deny rule: no prompter, flag or standing rule sees it |
| After the tool and its `post_tool` hooks | The result, by `guardrail_tool_result_mode` | Secrets redacted (default), the result withheld (`block`), or reported (`observe`) |

A refusal from steps 1–3 reaches the model as the call's result, for example
`Tool 'execute_bash' denied by policy: denied by permission rule 'execute_bash:rm *'`.

## Ask rules

`permission_rules.always_ask` patterns, and names given to
`require_confirm_tool` or `--require-confirm-tool`, hold a matching call on the
governed path until it is approved:

- In the Workspace or classic chat, you are asked on every matching call. Session
  trust (`T`, `/allow`, `/agent`) and `always_allow` do not answer an ask rule, and
  answering `T` approves that one call only.
- `--approve-tool PATTERN` (or profile `approve_tool`) naming the tool, or
  `--always-approve`, approves it without asking.
- With nobody to ask (headless commands, `server serve`, `mcp serve`) the call is
  refused, and the refusal names `--approve-tool` and `--always-approve`.
- A call nobody answers within five minutes is refused.

Ask rules are matched per call, including their `tool:content` form, so
`always_ask = ["execute_bash:git push*"]` asks before every push and nothing else.

## Approvals that already exist

A call runs without asking when any of these applies:

- **Read-only tool:** the tool declares itself read-only (`fs_read`, `glob`,
  `grep`, `current_unix_time`, `capability_status`, and similar built-ins).
- **Named approval:** `--approve-tool PATTERN`, `ZAVORA_APPROVE_TOOL`, profile
  `approve_tool`, or profile `permission_rules.always_allow` names the tool.
- **`never` mode:** `tool_confirmation_mode = "never"` and the tool is a local
  built-in that changes files or runs commands (`fs_write`, `file_edit`,
  `execute_bash`, `todo_list`, ...).
- **Session trust:** `T` on an approval card, `t` at the classic prompt,
  `/allow PATTERN`, or `/agent` (trusts `fs_read`, `fs_write`, and
  `execute_bash`).
- **Process-wide approval:** `--always-approve` (alias `--yolo`) approves every
  tool for the process, including MCP tools and tools connected later.

Even an approved shell call keeps the shell's own denylist (`rm -rf`, `mkfs`,
`dd if=`, `shutdown`, ...). No approval overrides it: the model cannot set
`allow_dangerous`, and the approval layer never sets it.

## Confirmation modes

| Mode | Local built-ins that change state | Network egress, MCP, plugin, and feature-gated tools |
|---|---|---|
| `mcp-only` (default) | Ask | Ask |
| `always` | Ask | Ask |
| `never` | Run without asking | Ask |

Read-only built-ins never ask in any mode. `always` currently behaves exactly as
`mcp-only`.

With the governed core ([`GOVERNED_CORE.md`](GOVERNED_CORE.md)) the session's
mode decides instead ([`MODES.md`](MODES.md)): `never` starts sessions in AUTO,
`mcp-only` and `always` in BUILD, and a profile's `mode` key or `--mode` chooses
directly.

## The governed core

A build with the cargo feature `governed-core` decides every call on the
governed path, with the harness's mode table between the rules and the
approvals. The order becomes:

| Step | Check | Result |
|---:|---|---|
| 1 | [Kill switch](KILL_SWITCH.md) | While frozen, nothing starts; a call waiting for a decision is refused |
| 2 | `always_deny`, the agent's `allow_tools`/`deny_tools`, edits of `~/.zavora` | Refused, in every mode, whatever approval exists |
| 3 | The mode table | A call the mode refuses (an edit in PLAN) is refused; a call it holds (an edit in BUILD) needs an approval |
| 4 | `pre_tool` hooks | A hook may refuse a call, never allow one |
| 5 | `always_ask`, `require_confirm_tool`, edits of `.zavora/`, `.agents/`, `.mcp.json`, `.adk/` | Held for a person: no standing rule or reviewer answers it, only you or `--approve-tool`/`--always-approve` |
| 6 | Standing rules: `always_allow` from your configuration, `A`, `T`, `/allow`, `/permissions allow`; the OS sandbox | Answer a call the mode holds; sandboxed commands run without one in BUILD and AUTO ([`SANDBOX.md`](SANDBOX.md)) |
| 7 | The write-back refusal | A write of a `[REDACTED:...]` placeholder is refused ([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)) |
| 8 | A decision already recorded (`zavora-cli approvals`, the server's endpoints) | Answers the held call once, in its session |
| 9 | [The approval reviewer](APPROVAL_REVIEWER.md) (opt-in) | Approves, denies, or passes the call on; only the worker's calls the mode holds, never step 5's, a protected path, a retry on the host or `exit_plan_mode`, and never a call step 10's flags answer |
| 10 | `--always-approve`, `--approve-tool` | Answer the call (a retry on the host needs `--allow-unsandboxed` too) |
| 11 | You | The approval card (`Y`, `T`, `A`, `E`, `N`), the classic prompt, or MCP elicitation |
| 12 | Nobody to ask | Held: `ask` and `approvals resume` (exit code 20), `server serve` (HTTP `409`), `mcp serve` for a client without elicitation; refused by `workflow`, `agents run`, `ralph` |

None of steps 6–11 answers a call steps 1–4 or 7 refuse. A decision binds to the
call's fingerprint: its agent, tool, publisher and exact arguments. Arguments
from the model or an MCP client never approve a call. Listings and cards show
the call's arguments with secrets redacted; the decision still binds to the real
arguments. In a run that holds calls, `--approve-tool` patterns are standing
rules for the run (step 6). See [`MODES.md`](MODES.md#standing-approvals) and
[`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md#who-answers-what) for who answers
each kind of call.

Rules, approvals, session rules and agent tool lists may name a tool by Zavora's
name or the harness's (`execute_bash` or `bash`); each is enforced on both. A
rule on `fs_write` or `file_edit` also covers `apply_patch`. See
[`GOVERNED_CORE.md`](GOVERNED_CORE.md#tool-names).

## Patterns

A pattern is a tool name with optional `*` wildcards, or `tool:content`.

| Pattern | Matches |
|---|---|
| `fs_write` | The `fs_write` tool |
| `mcp:docs:*` | Every tool of the MCP server named `docs` |
| `mcp:docs:search` | One MCP tool. MCP tools are named `mcp:<server>:<tool>`; this is the name approval errors print. |
| `execute_bash:git status*` | Shell commands starting with `git status` |
| `fs_write:.github/*` | Writes to paths starting with `.github/` |
| `file_edit:Cargo.lock` | Edits of exactly `Cargo.lock` |

The provider-facing name of an MCP tool (`mcp__docs__search`) is only a display
alias; patterns match the `mcp:<server>:<tool>` name. A pattern that starts with
`mcp:` is always a tool name, never `tool:content`.

The content after `tool:` is the command for `execute_bash`, the `path` for
`fs_read` and `fs_write`, and the `file_path` for `file_edit`. No other tool has
content to match: name the tool alone to cover all of its calls.

### Patterns in `always_deny` and `always_ask`

Deny and ask rules are enforced on the governed tool path, which matches content
in two forms only:

| Content | Meaning | Example |
|---|---|---|
| No `*` | Exactly this value | `fs_read:/etc/passwd` |
| One `*` at the end | Starts with what comes before it | `execute_bash:git push*`, `fs_write:.github/*` |

Content is compared with the argument as the call wrote it: `fs_write:docs/*`
does not match a path written `./docs/notes.md`. Prefer a directory prefix to an
exact path, and pair a shell rule with the matching file-tool rule.

A `*` anywhere else in the content (`fs_read:*.env`, `execute_bash:git * --force`)
is refused when the configuration loads, with exit code `42` and an error naming
the rule. Rewrite it as a prefix or as one rule per exact value; the
[migration note](MIGRATION_GUIDE_v2.2.md#permission-rule-patterns) has before
and after examples. Tool names keep `*` anywhere (`mcp:*:delete_*`).

For the shell, content is matched against the whole command and against each
command of a list or pipeline, with the program's directory removed, so
`execute_bash:rm *` also refuses `cd build && /bin/rm -r out`. Shell rules remain
best-effort: a command can always be written in a form no pattern anticipates
(`sh -c ...`, `find -delete`).

### Patterns in `always_allow`, `approve_tool` and session rules

`always_allow`, `approve_tool`, `/allow` and `/deny` are matched by the approval
wrapper and accept `*` anywhere. Profile `always_allow` patterns match tool names
only; their `tool:content` forms are not evaluated per call.

```toml
[profiles.default]
tool_confirmation_mode = "mcp-only"
approve_tool = ["mcp:docs:search"]

[profiles.default.permission_rules]
always_deny = ["github_ops", "execute_bash:git push*", "fs_write:.github/*"]
always_ask = ["file_edit"]
```

## Shell commands that need no approval

> **Note:** with the governed core this list does not apply: `bash` runs in the
> OS sandbox, where commands run without asking in BUILD, and with the sandbox
> turned off every command asks ([`SANDBOX.md`](SANDBOX.md)).

`execute_bash` (with the governed core, `bash`) runs a command without asking
only when every part of it is a plain read inside the workspace. Anything the check cannot read with certainty
needs approval, in every mode, including headless runs.

| Rule | Detail |
|---|---|
| Programs | `ls`, `cat`, `echo`, `pwd`, `which`, `head`, `tail`, `find`, `grep`, `rg`, `wc`, `stat`, `file`, `diff`, `sort`, `uniq`, `tr`, `cut`, `uname`, `whoami`, `id`, `date`, `basename`, `dirname`, `realpath`, `readlink`, `sha256sum`, `md5sum`, `du`, `df`, and `git` with a read-only subcommand |
| Shell syntax | None: no quotes, `$`, backticks, redirection, `;`, `&`, `&&`, `\|\|`, subshells, braces, globs (`*`, `?`, `[`), `#`, `!`, backslashes, or a leading `~`. Plain pipelines (`a \| b`) are allowed and every command in them is checked. |
| Paths | Every operand and `--option=value` must resolve inside the workspace, following symlinks, as `fs_read` resolves paths. `cat ../notes.txt` and `cat /etc/hosts` need approval. Files `fs_read` refuses, such as `.env`, are refused too. |
| Options refused | `find -exec/-execdir/-ok/-okdir/-delete/-fprint*/-fls`; `sort -o`/`--output`/`--compress-program`; `rg --pre/--pre-glob/-z`; `grep -P`; `uniq` with an output file; `date` with anything but `+FORMAT` or `-u` |
| Git | `status`, `diff`, `log`, `show`, `blame`, `shortlog`, `describe`, `rev-parse`, `rev-list`, `ls-files`, `ls-tree`, `cat-file`, `diff-tree`, `diff-files`, `diff-index`, `merge-base`, `grep`, `count-objects`, `name-rev`, `for-each-ref`, `whatchanged`, `cherry`; `branch` and `remote` only in listing forms; `stash list/show`; `reflog [show]`. No global options (`-c`, `-C`), and no `--output`, `--ext-diff`, `--no-index`, `-O`/`--open-files-in-pager`, `--exec`, `--upload-pack`, `--receive-pack`. |

Programs such as `awk`, `xxd`, `jq`, `yq`, `less`, `strings`, and `ldd` always
need approval, because some of their forms run programs, write files, or print
the environment.

## PLAN mode

`Shift+Tab` or `/mode plan` switches the Workspace to PLAN. In PLAN, a call is
refused with an explanation unless it cannot change anything: read-only tools,
`todo_list`, and shell commands that need no approval. Writes, edits, mutating
shell commands, MCP tools that do not declare themselves read-only, and
background agents are refused even when they are approved. Switch back with `Shift+Tab` or `/mode build`.

With the governed core, the harness enforces PLAN and the other modes for the
worker, every specialist and every subagent; PLAN runs `bash` in the OS
sandbox with the workspace read-only ([`MODES.md`](MODES.md), [`SANDBOX.md`](SANDBOX.md)).

## Runs with nobody to ask

`ask`, `workflow`, `release-plan`, `agents run`, `agents parallel`, durable agent
workers, `teams run`, `ralph`, `server serve`, and `mcp serve` never wait for an
approval at a terminal. A call that would ask is refused, and the refusal is
returned to the model (and, for the server, to the HTTP caller). With the
governed core three surfaces hold it for a decision instead:

| Surface | Held call | Decide and continue |
|---|---|---|
| `ask` | Exit code 20, `pending_approvals` in the output | `zavora-cli approvals approve N`, then `approvals resume` ([`HEADLESS.md`](HEADLESS.md#held-calls)) |
| `server serve` | HTTP `409` with `pending_approvals` | `POST /v1/approvals/{id}/approve`, then `POST /v1/sessions/{id}/resume` ([`SERVER_MODE.md`](SERVER_MODE.md#held-calls-governed-core)) |
| `mcp serve` | Asked through elicitation; otherwise a tool error naming the call | `zavora-cli --session-id S approvals approve N`, then the client calls again ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md#server-mode-mcp-serve)) |

With the [approval reviewer](APPROVAL_REVIEWER.md) on, it answers such a call
first: an approval runs it, a denial refuses it, and only a call it passes on
(or one it never answers) is held.

Approve narrowly before the command name:

```bash
zavora-cli --approve-tool fs_write ask "Create the requested file"
zavora-cli --approve-tool "mcp:docs:*" ask "Search the docs for the release date"
```

## `mcp serve`

`zavora-cli mcp serve` exposes the built-in tools to an MCP client. Approval
comes only from how the server was started; the client's arguments cannot grant
it. This section describes the build without the governed core; with it, each
MCP session gets a harness worker whose mode decides each call, and a call that
needs approval is asked through MCP elicitation or held
([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md#with-the-governed-core)).

- `approved` and `allow_dangerous` in a client's arguments are discarded.
- Every call passes the governed tool path first: the kill switch and
  `permission_rules.always_deny` refuse it whatever else applies, and an
  `always_ask` rule refuses it unless the server was started with
  `--always-approve` or `--approve-tool NAME`.
- Read-only tools, and shell commands that need no approval, run.
- Any other call is refused unless the server was started with
  `--always-approve`, `--approve-tool NAME`, or a profile `approve_tool` or
  `permission_rules.always_allow` entry naming it.
- The shell denylist applies, as it does everywhere.
- Failed calls are returned with `isError: true`.

```bash
zavora-cli --approve-tool fs_write --approve-tool file_edit mcp serve
```

## `server serve`

`/v1/ask` runs with nobody to ask: an unapproved call is refused and the refusal
reaches the HTTP caller in the answer. With the governed core the call is held
instead: the request answers `409`, an operator decides it with
`POST /v1/approvals/{id}/approve` or `/deny` (which need
`ZAVORA_SERVER_AUTH_TOKEN`), and `POST /v1/sessions/{id}/resume` continues the
run. `POST /v1/admin/freeze` stops every run of the server
([kill switch](KILL_SWITCH.md)). Binding anything but a loopback address
requires `ZAVORA_SERVER_AUTH_TOKEN`; see [`SERVER_MODE.md`](SERVER_MODE.md).
