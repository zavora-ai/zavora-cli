# Headless automation

Zavora exposes a versioned automation contract for one-shot prompts, workflows,
release plans, named agents, and Ralph development runs. Human-readable text
remains the default.

## Folder trust in automation

Automation never asks whether to trust a folder. A folder without a recorded
trust decision is untrusted: its `.zavora/config.toml`, agents, hooks, skills,
plugins, MCP servers, instruction files and teams are skipped, and one line on
stderr says so (stdout is unchanged). Trust it for the run with `--trust` or
`ZAVORA_TRUST_WORKSPACE=1`, record it once with `zavora-cli trust grant`, or list
CI checkout paths in `trusted_folders` in `~/.zavora/config.toml`. See
[`FOLDER_TRUST.md`](FOLDER_TRUST.md).

A folder trusted with `trust grant` whose configuration changed since (a file
added, changed or removed, in the working directory, the project root or a
directory between them) is not skipped quietly: a command that runs the model
exits with code 42 and lists the files, before anything loads. Review them with
`zavora-cli trust show` and run `zavora-cli trust grant`, or pass `--trust` for
the run.

```bash
ZAVORA_TRUST_WORKSPACE=1 zavora-cli -o json ask "Summarise the open TODOs"
zavora-cli --trust ask "Review the diff"
```

## Commands

```bash
zavora-cli ask "Summarize the repository"
zavora-cli ask --output-format json "Summarize the repository"
zavora-cli workflow parallel --output-format stream-json "Research the options"
zavora-cli release-plan --output-format json "Ship the beta"
zavora-cli agents run --name research_agent --output-format json "Compare sources"
zavora-cli ralph --output-format stream-json "Implement the accepted issue"
```

`--output-format` accepts `text`, `json`, and `stream-json`. `jsonl` and
`streaming-json` are aliases for `stream-json`. In every format, stdout carries
only the command's output; logs (`RUST_LOG`), errors, and tool diagnostics use
stderr.

When no subcommand is supplied, piped stdin or a structured output flag selects
one-shot `ask` behavior:

```bash
git diff | zavora-cli --output-format stream-json
```

## Inputs

Prompt text, repeated UTF-8 files, and stdin are composed in that order:

```bash
cat issue.md | zavora-cli ask --file Cargo.toml "Propose a fix"
```

- Piped stdin is consumed automatically.
- `--stdin` forces an stdin read, including from a terminal.
- `--no-stdin` disables automatic piped-stdin consumption.
- `--file PATH`/`-f PATH` may be repeated.
- Each stdin or file input is limited to 16 MiB. The assembled prompt is
  limited to 256,000 characters by default; `--max-prompt-chars`,
  `ZAVORA_MAX_PROMPT_CHARS`, or `max_prompt_chars` in the profile changes it,
  and `0` removes it. A longer prompt fails with exit code 42 before any model
  request.

## JSON result

`json` emits exactly one object followed by a newline:

```json
{
  "schema_version": "zavora.headless.v1",
  "type": "result",
  "success": true,
  "command": "ask",
  "session_id": "default-session",
  "provider": "anthropic",
  "model": "claude-sonnet-5-5",
  "response": "...",
  "stats": {
    "duration_ms": 431,
    "response_chars": 120,
    "tool_calls": 0
  }
}
```

## Streaming JSON

`stream-json` is newline-delimited JSON. Every line is flushed immediately and
contains `schema_version`, `sequence`, `timestamp`, `type`, `command`,
`session_id`, and `data`. Event types are:

- `init`
- `agent`
- `system`
- `message`
- `tool_use`
- `tool_result`
- `error`
- `result`

Output guardrails in `block` or `redact` mode force buffered streaming. Zavora
then emits `init` with `data.buffered: true`, one safe `message`, and `result`.
This prevents unsafe partial content from leaking before the guardrail runs.

## Errors and exits

Structured modes emit a versioned error object with category, message, hint,
and exit code. Exit codes are stable:

| Code | Meaning |
|---:|---|
| 0 | Success |
| 2 | CLI syntax error (Clap) |
| 10 | Provider/configuration failure |
| 11 | Session/storage failure, including `approvals resume` on a session with nothing to resume |
| 12 | Tool, MCP, or retrieval failure |
| 20 | The run held calls for approval (see [Held calls](#held-calls)) |
| 42 | Invalid or missing input, including a prompt over the character limit |
| 70 | Internal failure |

## Tool approvals

Automation never waits for an interactive approval. The session's mode decides
what needs one ([`MODES.md`](MODES.md)); choose it for the run with `--mode`,
which a session with a recorded mode overrides, with a note on stderr.
`ask` and background agents hold a call that needs approval
([Held calls](#held-calls)); `workflow`, `release-plan`, `agents run`,
`agents parallel`, `teams run` and `ralph` refuse it with a tool error naming
`--approve-tool`, `--always-approve` and a mode that allows it. Approval flags
are global options, so they go before the command name:

| Run | Edits | Shell commands |
|---|---|---|
| `--mode read-only` | Refused | Refused |
| `--mode plan` | Refused | Run in the OS sandbox, workspace read-only |
| `--mode ask` (the default) | Held or refused unless approved | Run in the OS sandbox |
| `--mode auto` | Run | Run in the OS sandbox |

```bash
zavora-cli --approve-tool write_file ask "Create the requested file"
zavora-cli --approve-tool "mcp:docs:search" ask "Find the release date in the docs"
```

MCP tools are approved by their `mcp:<server>:<tool>` name, the name the error
prints. `--always-approve` (alias `--yolo`) approves every call that needs
approval, MCP tools included; it is intended only for an already isolated
environment, and the sandbox stays on. Profile `permission_rules.always_deny`
and the mode's refusals still refuse. A call an `always_ask` (or
`require_confirm_tool`) rule holds, or an edit of a protected path, is answered
only by a person or `--always-approve`, never by `--approve-tool`: `ask` holds
it, and the refusing commands refuse it. A deny or ask pattern the governed tool path cannot
enforce, such as `read_file:*.env`, stops the command before it runs, with exit
code `42`. See [`PERMISSIONS.md`](PERMISSIONS.md).

A command that needs the host is refused unless the run passes
`--allow-unsandboxed` together with `--always-approve` or `--approve-tool bash`;
`--add-dir PATH` and `--allow-host HOST:PORT` grant the sandbox more for the run
([`SANDBOX.md`](SANDBOX.md)). On a machine with no working sandbox the worker has
no `bash`; `--no-sandbox` runs commands on the host, where each one needs an
approval flag.

```bash
zavora-cli --mode plan ask "Review src/ and propose a refactoring order"
zavora-cli --mode auto --approve-tool "bash:cargo test*" ask "Fix the failing test"
```

`--approve-tool "bash:cargo test*"` answers one simple command starting with
`cargo test`; `cargo test && cargo clippy`, a pipe, a redirection or a quoted
argument asks instead, which `ask` holds. A path pattern such as
`write_file:docs/*` answers a path inside `docs` however it is spelled
(`./docs/a.md`), never one that only starts like it (`docs/../.env`)
([`PERMISSIONS.md`](PERMISSIONS.md#patterns-in-always_allow-and-permissions-allow)).

A refusal names the tool, `--approve-tool TOOL`, `--always-approve`, and a mode
that allows it. A mode change during a run (an approved `exit_plan_mode`)
appears in `stream-json` as a `system` event (`mode is now ask`). `bash` runs
with a minimal environment, so provider keys in the caller's environment are not
visible to commands the model runs.


### Held calls

`ask` does not refuse a call that needs approval: it holds it. The run stops after the model's turn, the output lists the held calls,
and the command exits with code `20`. Nothing waits on a terminal.

| Output | Held calls appear as |
|---|---|
| `text` | The answer, then `Held for approval (N):` with one numbered line per call and, under it, `held in <directory>; acts on <paths>` |
| `json` | `"success": false` and `"pending_approvals": [{"number", "id", "tool", "args", "fingerprint", "requested_at", "directory"}]` in the result document, the only document the run writes; a file tool's entry adds `"paths"`, the files it acts on, an entry whose arguments held a secret adds `"redacted": ["<kind>", ...]`, and one the approval reviewer passed on adds `"reviewer": "<its reason>"` |
| `stream-json` | The same `pending_approvals` list in the `result` event |

Then, from any process with the same `HOME`, project, profile and session. The
commands the run prints name its `--session-id` when it is not the default one;
pass it to every `approvals` command. Decide from anywhere in the project, and
resume from the directory the calls were held in:

```bash
zavora-cli approvals list
zavora-cli approvals approve 1
zavora-cli approvals deny 2 --reason "use the staging database"
zavora-cli approvals resume
```

Held calls belong to the project they were held in: the root of its git
repository, or the directory itself. `approvals` commands run in another
project neither list nor decide them, and a call held in one project never
stops a run in another, even in the same session (`default-session` included).
The listing names the project (`Held for approval (N) in /path/to/project:`),
`--output-format json` adds `"project"`, and naming a call that is not held in
this project exits with `42`.

A held call also records the directory it was held in, the canonical working
directory: `write_file`, `edit_file` and `apply_patch` resolve a relative path
against it, and `bash` runs in it. A call held in `repo/sub` that writes
`notes.md` acts on `repo/sub/notes.md`, never on `repo/notes.md`, so it runs
only from `repo/sub`:

| From another directory of the project | What happens |
|---|---|
| `approvals list`, `approve`, `deny` | Work as usual. Each call shows `held in <directory>; acts on <paths>` (`"directory"` and `"paths"` in JSON), and the hint names the directory to resume from |
| `approvals resume`, or a new `ask` of the session | Refused with exit `42` before any model call, whatever the call's decision (denied included) and whether it is still waiting: `Resume it from <directory>`. Nothing about the session changes |
| Any other path to the call's decision | The store does not hand it over: the call is refused (`tool.forbidden`) with the same message, and the decision stays for the directory it was held in |

Zavora refuses rather than resuming the call in its recorded directory because
the run's instructions, sandbox, protected paths and `bash` all derive from the
process's directory; only a process started there resolves the call as it was
held. Independently, what a session read is recorded by the file's path in the
project, so a `read_file notes.md` in `repo/sub` never licenses an edit of
`repo/notes.md` from the root.

A project moved or renamed while it holds calls lists them in neither place.
`approvals list` in the moved project then reports, on stderr, each call held
while it was at its old path, with its session; move the project back to decide
and resume them. Another project's listing does not report them: a call names
its project by the identity of the project's directory, which a move or rename
keeps (on Unix). A call held in a subdirectory of the project since deleted or
renamed is listed as usual, and the same note says it resumes only from that
directory: recreate it or rename it back. A call held by a 2.2.0 release candidate before directories were recorded
shows no directory and resolves its paths against the directory it is resumed
from: resume it from the directory it was held in.

Listings show `args` and `fingerprint` with secrets replaced by
`[REDACTED:<kind>]` ([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#outside-the-model));
the call itself, and the decision, keep the real arguments. Name such a call by
its number or `id`: its listed fingerprint is redacted and names nothing.

`approve` and `deny` take the call's number from `list`, its `id` or its
fingerprint. `resume` continues the session without a new message: approved calls run,
denied ones return the reason to the model, and the model carries on.

A decision answers its call in every mode. A denied call is never run, whatever
the session continues with — `--mode auto`, `--approve-tool` naming the tool,
`--always-approve`, a server or worker in AUTO — and the same call made again
later in the resumed run is refused with the person's denial, so the model
cannot get it past them by asking again; the next run decides it afresh under
its mode. An approval lasts only as long as the hold it was given for: when the
session no longer holds the call (its kept history is gone, or the call was
answered), the approval is dropped, and a later identical call is held again.
`resume` exits with `20` again if the model's next calls are held. An approved call that does
not complete when resumed — an `edit_file` whose file changed after the run read
it, or whose path has become a link out of the workspace, for example — fails
the resume with exit code `12`, naming the call and why. Nothing was done for
it and its approval is used up, so an identical later call is held again: check
the files it names (read a changed file again) and ask again. Without `--mode`,
`resume` continues in the mode the run held its calls in, so an approved
`exit_plan_mode` from a `--mode plan` run leaves PLAN
([`MODES.md`](MODES.md#leaving-plan)). Held calls and decisions are
kept in `~/.zavora/approvals.db`, keyed by app, user, session and project. A
call an earlier 2.2.0 build held, before the project was part of the key, is
neither listed nor decided; `approvals list` says how many there are. `approvals
resume` in its project holds it again under the project, recording the current
directory, and exits with `20` without a model call; list, decide and resume it
as any other. A decision made under the earlier key is not carried over. A decision binds
to the call's fingerprint — the agent, the tool, its publisher and the exact
arguments — so approving one command never approves another.

The resumed run reads the held call from the session's stored history; the
model is not asked for the call again. The files the session's runs read are
recorded in `~/.zavora/read-records.db`, so an `edit_file` held after a
`read_file` runs in the process that resumes it:

| Session backend | Where the held session is kept |
|---|---|
| `--session-backend sqlite` | The configured database (`--session-db-url`), as every session |
| `memory` (the default) | A copy in `~/.zavora/held-sessions/<project>.db` (one file per project, named by the SHA-256 of the project root), written when the run stops with held calls; the session and its read records are removed once none of its calls is left, and the file once it keeps no session. The run says so on stderr |

`resume`, and the next `ask` of the session, continue from the kept copy. While
a call of the session waits for a decision, neither a new `ask` nor `resume`
continues it, with `--always-approve`, `--approve-tool` or `--mode auto` too: a
held call runs only on its own decision. Each lists the waiting calls and exits
with `20` without a model call. A
`resume` whose session holds nothing to resume — no stored history in this
project, or no held call left in it — fails before any model call with exit
code `11` and says which.

`--always-approve` still answers every new call (a retry outside the sandbox
excepted, see [`SANDBOX.md`](SANDBOX.md)), and `--approve-tool PATTERN` answers
the new calls the mode holds, so a run with either holds less; neither answers a
call already held. A call held by an
`always_ask` rule, or an edit of a protected path, is held even with
`--approve-tool`, for an explicit decision.

With `--reviewer` (or `[reviewer] enabled = true` in your configuration), the
[approval reviewer](APPROVAL_REVIEWER.md) answers a call the mode holds before
it is held: an approval runs it, a denial refuses it with a reason the model
reads, and a call it passes on is held as above, with its reason under
`reviewer`. A reviewer that times out, fails or answers anything but a verdict
passes the call on, so the run holds exactly what it would hold without one.
It never answers an `always_ask` rule's call, a protected path, a retry outside
the sandbox, `exit_plan_mode`, or a command that deletes recursively, discards or
force-pushes history, uses `sudo`, publishes or hides its program from the
words (`$x`).

```bash
zavora-cli --reviewer --mode auto --output-format json ask "Run the tests and fix what fails"
```

Each run decides for itself whether it holds: the command marks the run's
configuration, so one process can serve runs that hold beside runs that ask.

| Surface | A call that needs approval |
|---|---|
| `ask`, `approvals resume` | Held; exit code `20` |
| `server serve` | Held; the request answers `409` ([`SERVER_MODE.md`](SERVER_MODE.md#held-calls)) |
| `mcp serve` | Asked through MCP elicitation when the client supports it, otherwise held ([`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md#server-mode-mcp-serve)) |
| Background agents (`agents spawn`, `/spawn`, `spawn_agent`) | Held; the run waits as `awaiting_approval` ([`SUBAGENTS.md`](SUBAGENTS.md#runs-waiting-for-approval)) |
| `workflow`, `teams run`, `ralph`, `agents parallel` | Refused, with a message naming `--approve-tool` and `--always-approve` |
| `agents run NAME` | Refused, as above |

A background agent's held calls are decided with `--run`, and the run continues
with `agents resume`, not `approvals resume`:

```bash
zavora-cli approvals list --run RUN_ID
zavora-cli approvals approve 1 --run RUN_ID
zavora-cli agents resume RUN_ID
```

`agents resume` of a run with a call still undecided changes nothing and exits
with `20`, as `approvals resume` does.

`agents wait` returns at once with a run that waits for approval (`"status":
"awaiting_approval"` and its `pending_approvals` in the JSON run), and `agents
events --follow` stops at the run's `awaiting_approval` event. Workers inherit
the parent's approval reviewer setting, so with the reviewer on they hold only
what it passes on, with its reason under `reviewer`.

`agents run` does not hold. A held call is bound to the agent that made it,
and `approvals resume` continues the session as the workspace's agent (or the
one `--agent` names); a resume that forgot `--agent NAME` would refuse the call
and spend its approval. `workflow` and `ralph` run several agents (or a pipeline
of runs) in one command, which `approvals resume` cannot rebuild, so they refuse
too.

## Logging

`RUST_LOG` (or `--log-filter`) sets the log filter, for example
`RUST_LOG=debug` or `RUST_LOG=info,adk_model=debug`. Logs are written to stderr,
so they never mix with structured output. The `h2` HTTP/2 crate stays at `info`
unless the filter names it, because its debug output stalls model requests.
