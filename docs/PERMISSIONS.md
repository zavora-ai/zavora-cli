# Tool permissions and approvals

Every tool call, by the worker, a specialist, a configured subagent, a team
member, a background agent or an `mcp serve` client, is decided on one path:
ADK-Rust's `adk_core::authorize_tool_call`, before the tool starts. Zavora gives
it the kill switch and your permission rules; the harness agent
([`GOVERNED_CORE.md`](GOVERNED_CORE.md)) adds the session's
[mode](MODES.md), standing rules, protected paths and the prompter that asks
you. A call refused on this path never reaches the tool, whatever approval
exists.

Which rules exist depends on [folder trust](FOLDER_TRUST.md): a project's
`.zavora/config.toml` contributes only in a trusted folder, and there it can add
`always_deny`, `always_ask` and `require_confirm_tool` entries and a stricter
`mode`, but not `always_allow` or `approve_tool`. Approvals come from your own
configuration and the command line.

## Evaluation order

| Step | Check | Result |
|---:|---|---|
| 1 | [Kill switch](KILL_SWITCH.md) | While frozen, nothing starts; a call waiting for a decision is refused |
| 2 | `always_deny`, the agent's `allow_tools`/`deny_tools`, edits of `~/.zavora` | Refused, in every mode, whatever approval exists |
| 3 | The mode table | A call the mode refuses (an edit in PLAN) is refused; a call it holds (an edit in BUILD) needs an approval |
| 4 | `pre_tool` hooks | A hook may refuse a call, never allow one |
| 5 | `always_ask`, `require_confirm_tool`, `tool_confirmation_mode = "always"`, edits of a protected path (`.zavora/`, `.agents/`, `.mcp.json`, ... [`SANDBOX.md`](SANDBOX.md); names match without case and through symlinks) | Held for a person: no standing rule, reviewer or `--approve-tool` answers it, only you or `--always-approve` |
| 6 | Standing rules: `always_allow` from your configuration, `A`, `T`, `/permissions allow`; the OS sandbox | Answer a call the mode holds; sandboxed commands run without one in BUILD and AUTO ([`SANDBOX.md`](SANDBOX.md)) |
| 7 | The write-back refusal | A write of a `[REDACTED:...]` placeholder is refused ([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)) |
| 8 | A decision already recorded (`zavora-cli approvals`, the server's endpoints) | Answers the held call once, in its session |
| 9 | [The approval reviewer](APPROVAL_REVIEWER.md) (opt-in) | Approves, denies, or passes the call on; only the worker's own calls the mode holds, never step 5's, a protected path, a retry on the host or `exit_plan_mode`, and never a call step 10's flags answer |
| 10 | `--always-approve`, `--approve-tool` | Answer the call (a retry on the host needs `--allow-unsandboxed` too); `--approve-tool` never answers step 5 |
| 11 | You | The approval card (`Y`, `T`, `A`, `E`, `N`), the classic prompt, or MCP elicitation |
| 12 | Nobody to ask | Held: `ask` and `approvals resume` (exit code 20), `server serve` (HTTP `409`), background agents (`awaiting_approval`), `mcp serve` for a client without elicitation; refused by `workflow`, `release-plan`, `agents run`, `agents parallel`, `teams run`, `ralph` |

None of steps 6–11 answers a call steps 1–4 or 7 refuse. A decision binds to the
call's fingerprint: its agent, tool, publisher and exact arguments, so an
approval of `git push origin main` does not approve `git push --force origin
main`. Arguments from the model or an MCP client never approve a call. Listings
and cards show the call's arguments with secrets redacted; the decision still
binds to the real arguments. In a run that holds calls, `--approve-tool`
patterns are standing rules for the run (step 6).

A call that runs then executes, passes through `post_tool` hooks (after the
harness's file and shell tools), and its result is screened for secrets by
`guardrail_tool_result_mode` before the model sees it
([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)).

A refusal reaches the model as the call's result, for example
`Tool 'bash' denied by policy: denied by permission rule 'bash:rm *'`.

### Agents below the worker

Specialists, configured subagents and team members are plain agents that run
below a harness agent. They use the harness's own file and shell tools, under the
same rules, mode, protected paths, kill switch and secret redaction, and the
harness decides their calls under their own names:

| Kind of call by a delegated agent | READ-ONLY | PLAN | BUILD | AUTO |
|---|---|---|---|---|
| Reads (`read_file`, `glob`, `grep`, read-only tools) | Run | Run | Run | Run |
| Edits and commands (`write_file`, `edit_file`, `apply_patch`, `bash`) | Refused | Refused | Ask | Ask |
| Other tools with effects (MCP, `github_ops`, ...) | Refused | Refused | Ask | Ask |

Their `bash` runs in the OS sandbox and never retries on the host. Calls the
worker makes to them (`developer_agent`, a team member) are delegations, allowed
in every mode; a team relationship that requires confirmation still asks.

## Ask rules

`permission_rules.always_ask` patterns, and names given to
`require_confirm_tool` or `--require-confirm-tool`, hold a matching call until
it is approved:

- In the Workspace or classic chat, you are asked on every matching call. No
  standing rule, `always_allow` entry or reviewer answers an ask rule, and `T`
  or `A` on its card approves that one call only.
- `--always-approve` approves it; `--approve-tool` does not, so a broad
  `--approve-tool bash` never waives a narrower `bash:git push*` ask rule.
- With nobody to ask, the call is held where the surface holds calls, and
  refused elsewhere.

Ask rules are matched per call, including their `tool:content` form, so
`always_ask = ["bash:git push*"]` asks before every push and nothing else.

## Approvals

A call the mode holds runs without asking you when any of these answers it:

| Approval | Answers |
|---|---|
| Profile `permission_rules.always_allow` | Matching calls, as read-only standing rules; never an ask rule, a protected path or a retry on the host |
| `A` on the card, `/permissions allow PATTERN` | The offered rule, kept in `~/.zavora/rules/` for every session |
| `T` on the card | The offered rule, for this session only |
| The OS sandbox | Sandboxed commands in BUILD and AUTO, where the sandbox guards the protected paths |
| `--approve-tool PATTERN`, `ZAVORA_APPROVE_TOOL`, profile `approve_tool` | Matching calls; never an ask rule or an edit of a protected path |
| `--always-approve` (alias `--yolo`) | Every call that reaches the prompter, except `exit_plan_mode` and a retry on the host (which also needs `--allow-unsandboxed`) |
| [The approval reviewer](APPROVAL_REVIEWER.md) (opt-in) | The worker's own calls it covers, before you are asked |

Read-only tools (`read_file`, `glob`, `grep`, `current_unix_time`,
`capability_status`, and similar) run in every mode without any approval.

## Modes and `tool_confirmation_mode`

The session's mode decides what needs approval ([`MODES.md`](MODES.md)).
`--mode`, `ZAVORA_MODE` and the profile's `mode` choose the mode a session
starts in. `tool_confirmation_mode` is deprecated and goes in 3.0; until then it
chooses the starting mode when `mode` is not set, with one note per process:

| `tool_confirmation_mode` | Sessions start in |
|---|---|
| `mcp-only` (default) | BUILD (`ask`) |
| `always` | BUILD, and every call asks (`always_ask = ["*"]`), reads included |
| `never` | AUTO |

## Patterns

A pattern is a tool name with optional `*` wildcards, or `tool:content`.

| Pattern | Matches |
|---|---|
| `write_file` | The `write_file` tool (and `apply_patch`, which writes too) |
| `mcp:docs:*` | Every tool of the MCP server named `docs` |
| `mcp:docs:search` | One MCP tool. MCP tools are named `mcp:<server>:<tool>`; this is the name approval errors print. |
| `bash:git status*` | Shell commands starting with `git status` |
| `write_file:.github/*` | Writes to paths starting with `.github/` |
| `edit_file:Cargo.lock` | Edits of exactly `Cargo.lock` |

The provider-facing name of an MCP tool (`mcp__docs__search`) is a display
alias; patterns match the `mcp:<server>:<tool>` name. A pattern that starts with
`mcp:` is always a tool name, never `tool:content`.

The content after `tool:` is the `command` for `bash` and the `path` for
`read_file`, `write_file` and `edit_file`. No other tool has content to match:
name the tool alone to cover all of its calls. A patch names its files in its
body, so a rule on writes or edits also covers `apply_patch`: a tool-level rule
every patch, and a path rule each file the patch adds, updates, deletes or
moves, a move's destination included. A patch the patch parser cannot read is
covered by every path rule on writes and edits, and refused
([`SANDBOX.md`](SANDBOX.md)). Protected paths are judged on the files the patch
parser reads from the patch, as `apply_patch` itself reads them.

Zavora's tool names from 2.1 still work in every pattern, with one note per
process, and stop working in 3.0:

| 2.1 name | 2.2 name |
|---|---|
| `fs_read` | `read_file` |
| `fs_write` | `write_file` (and `apply_patch`) |
| `file_edit` | `edit_file` (and `apply_patch`) |
| `execute_bash` | `bash` (and `shell_output`, `shell_kill`) |

### Patterns in `always_deny` and `always_ask`

Deny and ask rules match content in two forms only:

| Content | Meaning | Example |
|---|---|---|
| No `*` | Exactly this value | `read_file:/etc/passwd` |
| One `*` at the end | Starts with what comes before it | `bash:git push*`, `write_file:.github/*` |

A path rule matches every spelling of every path the call acts on, and a deny
or ask applies when any spelling matches. The spellings of a path are:

| Spelling | `./src/../.ENV` in `/work` becomes |
|---|---|
| As the call wrote it | `./src/../.ENV` |
| With `.` and `..` resolved, relative to the workspace and absolute | `.ENV`, `/work/.ENV` |
| With the symlinks of its existing parents followed, and a link to a file not yet created followed to that file, relative to the workspace's real path and absolute | `.ENV`, `/work/.ENV` (or where a link leads) |
| Each of these case-folded the Unicode way, as APFS and NTFS compare names | `.env`, `/work/.env` |
| On Linux and macOS, for a file with more than one hard link: each other name of the same file where a rule looks (the file a rule names, or up to 10,000 entries below the directory a rule ending in `*` names) | `secrets/key.txt` for `notes.txt`, a hard link to it |

The rule's own content is compared as written, with `.` and `..` resolved, and
case-folded; an absolute one also with its symlinks followed. So
`write_file:.env` refuses `./.env`, `src/../.env`, `/work/.env` and `.ENV`;
`edit_file:secrets/*` asks for `./secrets/key` and for `docs/link/key` when
`docs/link` is a link to `secrets`. A value that matched before still matches.
The paths a call acts on are:

| Tool | Paths |
|---|---|
| `write_file`, `edit_file`, `read_file` | `path` |
| `apply_patch` | Every file of the patch, each as a write and as an edit |
| `grep`, `glob` | `path`, the directory searched, as a read of the files in it: `read_file:secrets/*` covers `grep` with `path` `secrets`, not a search from a parent directory, nor a hard link to a secret inside another directory searched |
| `lsp` | `filePath`, as a read |

Pair a shell rule with the matching file-tool rule: `bash` reads and writes
files no path rule sees.

A `*` anywhere else in the content (`read_file:*.env`, `bash:git * --force`) is
refused when the configuration loads, with exit code `42` and an error naming
the rule. Rewrite it as a prefix or as one rule per exact value; the
[migration note](MIGRATION_GUIDE_v2.2.md#permission-rule-patterns) has before
and after examples. Tool names keep `*` anywhere (`mcp:*:delete_*`).

**Important:** bash deny and ask rules are lexical. They read the text of a
command, not what the shell or the program does with it, and a command can
always be written in a form no pattern anticipates (`find -delete`, a script
that deletes, a program under another name). The OS sandbox, not a deny rule,
is the boundary for commands: it is what keeps a command inside the
workspace.

For the shell, content is matched against the whole command and against every
command it runs:

| Read as | Example matched by `bash:rm *` or `bash:git push*` |
|---|---|
| Each command of a list (`;`, `&&`, `\|\|`, `&`, a newline), pipeline, subshell, group and substitution (`$(...)`, backquotes, `<(...)`), quoted text included | `cd build && rm -r out`, `echo $(rm -rf x)` |
| The program a wrapper runs: `env`, `nice`, `timeout`, `nohup`, `exec`, `eval`, `sudo`, `doas`, `arch`, `busybox`, `trap`, `sh -c` and the other shells | `env -u HOME rm x`, `arch -arm64 rm x`, `trap 'rm x' EXIT` |
| A program `xargs` or `parallel` feeds, or `find -exec` runs, with the arguments it is given | `echo x \| xargs rm`, `find . -exec rm {} \;` |
| Without quotes, with the program's directory removed, and with its name in any case (APFS and NTFS find `RM` as `rm`) | `"rm" x`, `/bin/rm x`, `RM x`, `/BIN/RM x`, `GIT push` |
| `git` past its global options, and an alias set on the line | `git -C x -c k=v push`, `git --no-pager push`, `git -c alias.p=push p`, `git -c alias.x='!rm x' x` |
| The shell's own spellings | `$'rm' x`, `$'\x72m' x`, `rm${IFS}x`, `{rm,x}` |

A command whose program or `git` subcommand the shell spells only at run time
(`$x victim.txt`, `$(echo rm) x`, `r? x`, `eval "$cmd"`, `git $sub`) cannot be
matched lexically. When any bash rule with content is configured, such a
command asks, naming the reason and the rules, even if one of them is a deny
rule: the text cannot show that it is the denied command, only that it could
be. A `git` alias defined in git's configuration (`git p` where `alias.p` is
set in `.gitconfig`) cannot be read from the command at all; name the
command the alias runs in its own rule, or deny the alias by name.

A session's `/permissions deny PATTERN` (and `/deny`) rules with content are
matched the same way, on every spelling and every command, in addition to the
harness's own matching of the rule.

### Patterns in `always_allow` and `/permissions allow`

These become standing rules: a tool name, or `tool:content` whose content may
end in one `*`. `mcp:docs:*` allows the `docs` server's tools. `--approve-tool`
patterns accept `*` anywhere. An allow is narrower than a deny: content answers
a call only when everything the call does matches it.

| Allow content | Answers | Does not answer |
|---|---|---|
| `bash:cargo test*` | One simple command of plain words whose first words are `cargo test`: `cargo test --quiet` | A list, pipeline, subshell, group, substitution, redirection (to `/dev/null` too), quote, `$`, glob or leading `VAR=value`: `cargo test; curl x`, `cargo test 2>/dev/null`; and `cargo testx` |
| `bash:git status` | That command of plain words: `git status`, `git  status` | `git status --short`, and everything `bash:cargo test*` does not answer |
| `write_file:src/*` | A path inside `src` with `.` and `..` resolved: `./src/a.rs`, `/work/src/a.rs` | `src/../.env`, `SRC/a.rs`, and `src/link/x` when the link leads out of `src` |
| `write_file:notes.md` | `notes.md`; as `--approve-tool`, also `./notes.md` and other spellings of that file | Any other file, including the file `notes.md` leads to when it is a link |

A path prefix that is not a directory (`write_file:src/ma*`) also needs the path
inside the workspace, without `..`, and not a protected path. A content pattern
on a write answers `apply_patch` only through a standing directory rule
(`write_file:src/*`), and only when every file of the patch is written inside
that directory, with no delete or move; a `--approve-tool` content pattern never
answers a patch. Name `apply_patch` to allow patches.

These are the harness's rules for its standing approvals, and Zavora matches
`--approve-tool` the same way. A pattern names a path as written, and an allow
answers a call only when the file the call reaches, with every symlink on the
way followed, is a file the pattern names. The harness itself matches the path
as written (and a directory rule checks only that the path stays inside the
workspace), so Zavora matches every allow rule again on the file reached —
`always_allow`, `/permissions allow`, the rule `A` remembers and
`--approve-tool` alike — and a write through a link that leads elsewhere goes
to a person, whether the link existed when the rule was made or not. A link
that stays where the pattern names (`src/inner`, a link to `src/sub`) is
answered. In AUTO, edits run without asking, so no allow is involved.

```toml
[profiles.default]
mode = "ask"
approve_tool = ["mcp:docs:search"]

[profiles.default.permission_rules]
always_allow = ["bash:cargo test*"]
always_deny = ["github_ops", "bash:git push*", "write_file:.github/*"]
always_ask = ["edit_file"]
```

## Runs with nobody to ask

`ask`, `workflow`, `release-plan`, `agents run`, `agents parallel`, background
agents, `teams run`, `ralph`, `server serve` and `mcp serve` never wait for an
approval at a terminal. Four surfaces hold a call for a decision; the others
refuse it with a message naming `--approve-tool`, `--always-approve` and a mode
that allows the call:

| Surface | Held call | Decide and continue |
|---|---|---|
| `ask` | Exit code 20, `pending_approvals` in the output | `zavora-cli approvals approve N`, then `approvals resume` ([`HEADLESS.md`](HEADLESS.md#held-calls)) |
| `server serve` | HTTP `409` with `pending_approvals` | `POST /v1/approvals/{id}/approve`, then `POST /v1/sessions/{id}/resume` ([`SERVER_MODE.md`](SERVER_MODE.md)) |
| `mcp serve` | Asked through elicitation; otherwise a tool error naming the call | `zavora-cli --session-id S approvals approve N`, then the client calls again ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md)) |
| Background agents | The run waits as `awaiting_approval` | `zavora-cli approvals approve N --run RUN`, then `agents resume RUN` ([`SUBAGENTS.md`](SUBAGENTS.md#runs-waiting-for-approval)) |

With the [approval reviewer](APPROVAL_REVIEWER.md) on, it answers such a call
first: an approval runs it, a denial refuses it, and only a call it passes on
(or one it never answers) is held.

Approve narrowly, before the command name:

```bash
zavora-cli --approve-tool write_file ask "Create the requested file"
zavora-cli --approve-tool "mcp:docs:*" ask "Search the docs for the release date"
```

## `mcp serve`

`zavora-cli mcp serve` gives an MCP client the harness's file and shell tools
and Zavora's built-in tools. Each MCP session gets a harness worker, whose mode
decides each call; the client's arguments never approve anything
([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md#server-mode-mcp-serve)). A call that needs approval is asked through
MCP elicitation when the client supports it, held for `zavora-cli approvals`
otherwise, and approved by `--always-approve` or a matching `--approve-tool` the
server was started with ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md)).

```bash
zavora-cli --approve-tool write_file --approve-tool edit_file mcp serve
```

## `server serve`

`/v1/ask` runs with nobody to ask: a call that needs approval is held, the
request answers `409`, an operator decides it with
`POST /v1/approvals/{id}/approve` or `/deny` (which need
`ZAVORA_SERVER_AUTH_TOKEN`), and `POST /v1/sessions/{id}/resume` continues the
run. `POST /v1/admin/freeze` stops every run of the server
([kill switch](KILL_SWITCH.md)). Binding anything but a loopback address
requires `ZAVORA_SERVER_AUTH_TOKEN`; see [`SERVER_MODE.md`](SERVER_MODE.md).
