# The approval reviewer

The approval reviewer is a small model that answers tool calls that would
otherwise wait for you. Each time the governed path holds a call for approval,
the reviewer sees the call and your recent messages and answers with one of
three verdicts: approve it, deny it, or pass it to you.

> **Note:** the reviewer is one of the approvers on the governed tool path
> ([`GOVERNED_CORE.md`](GOVERNED_CORE.md)) and is **off by default**. It is a
> model: it will sometimes
> approve a call you would have refused, and sometimes pass on a call you would
> have approved. Read [Limits](#limits) before turning it on.

## Turning it on

| Where | How |
|---|---|
| Your configuration | `[profiles.<name>.reviewer] enabled = true` in `~/.zavora/config.toml` |
| One run | `--reviewer` (and `--reviewer=false` to turn a configured reviewer off) |
| Environment | `ZAVORA_REVIEWER=true` (or `false`) |
| The model | `--reviewer-provider P`, `--reviewer-model M` (`ZAVORA_REVIEWER_PROVIDER`, `ZAVORA_REVIEWER_MODEL`), or `provider` and `model` in the table |

```toml
[profiles.default.reviewer]
enabled = true
max_denials = 10
max_consecutive_denials = 3
timeout_secs = 20

[profiles.default.reviewer.scope]
modes = ["ask", "auto"]
calls = ["edits", "commands", "tools", "mcp"]
```

```bash
zavora-cli --reviewer --mode auto ask "Fix the failing test in src/parser.rs"
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | Whether the reviewer answers at all |
| `provider` | the worker's provider | Who runs the reviewer model; it needs that provider's key, found as the worker's is |
| `model` | the provider's small model (below) | The reviewer model |
| `scope.modes` | `["ask", "auto"]` | The modes it answers in; READ-ONLY and PLAN hold nothing it could answer |
| `scope.calls` | `["edits", "commands", "tools", "mcp"]` | The kinds of call it answers (below) |
| `max_denials` | `10` | Denials in one session after which it stops answering |
| `max_consecutive_denials` | `3` | Denials in a row after which it stops answering |
| `timeout_secs` | `20` | How long one review may take before the call goes to you |

| Provider | Default reviewer model |
|---|---|
| Anthropic | `claude-haiku-5-5` |
| OpenAI | `gpt-5.4-mini-2026-03-17` |
| Gemini | `gemini-4-hydrogen` |
| DeepSeek | `deepseek-flash` |
| Groq, Meta, Baseten, Ollama | The provider's worker default |

The reviewer never uses a provider you have no key for. When its provider's key
is missing, the reviewer is off for the run, every held call goes to you, and
one note on stderr says why.

### Kinds of call

| `scope.calls` | Covers |
|---|---|
| `edits` | `write_file`, `edit_file`, `apply_patch` inside the workspace, outside the protected paths |
| `commands` | `bash` on the host (`--no-sandbox`), and sandboxed commands where they ask (hosts or the network allowed, Windows, a protected path missing on Linux) |
| `tools` | Zavora's own tools with effects (`github_ops`, `capability_enable`, ...) |
| `mcp` | Tools an MCP server publishes |

## Who answers what

Sandboxed commands already run without asking in BUILD and AUTO, so the
reviewer matters mostly for edits in BUILD, Zavora tools and MCP tools with
effects, and commands on the host. Each column below is asked in order; the
first answer stands.

| Call | Deny rule | Mode (BUILD / AUTO) | Standing rule | OS sandbox | Reviewer | You |
|---|---|---|---|---|---|---|
| Edit in the workspace | Refuses if it matches | Asks / runs | May allow | — | May answer (BUILD) | Decide the rest |
| Edit of a Zavora protected path (`.zavora/`, `.agents/`, `.mcp.json`, `.adk/`, [the rest](SANDBOX.md)) | Refuses if it matches | Asks | Never | — | Never | Always |
| Edit of `.git/`, `AGENTS.md`, `CLAUDE.md`, `.envrc` and the other protected paths | Refuses if it matches | Asks | Never | — | Never | Always |
| Command in the OS sandbox | Refuses if it matches | Runs, unless hosts or the network are allowed | May allow | Runs it unasked | May answer when it asks | Decide the rest |
| Command on the host (`--no-sandbox`) | Refuses if it matches | Asks | May allow | — | May answer | Decide the rest |
| A command that deletes recursively (`rm -r`, `find -delete`, `git clean`), discards changes or history (`git reset --hard`, `git checkout -- .`, `git checkout -f`, `git restore .`, `git stash clear`/`drop`, `git branch -D`, `git reflog expire`) or force-pushes history (`git push --force`), uses `sudo`, or publishes (`npm`/`cargo publish`, `docker push`), or whose program or `rm` operands the shell spells (`$x`, a glob); dry runs excepted ([the categories](#what-it-can-never-approve)) | Refuses if it matches | Asks | May allow | — | Never | Always |
| Retry on the host (`unsandboxed: true`) | Refuses if it matches | Asks | Never | — | Never | Always, on its own card |
| Zavora tool or MCP tool with effects | Refuses if it matches | Asks | May allow | — | May answer | Decide the rest |
| A call an `always_ask` rule or `--require-confirm-tool` names | Refuses if it matches | — | Never | — | Never | Always (or `--always-approve`) |
| `exit_plan_mode` (PLAN) | — | Asks | Never | — | Never | Always |
| A specialist's or subagent's call | Refuses if it matches | Asks | May allow | — | Never | Decide the rest |

`--approve-tool` and `--always-approve` answer before the reviewer: it leaves
every call they name alone. [`PERMISSIONS.md`](PERMISSIONS.md#evaluation-order)
gives the whole evaluation order.

## What it sees

The reviewer works in a request of its own: no tools, no session history.

| It sees | It never sees |
|---|---|
| The tool, its publisher (`static` or `mcp:<server>`) and declared effect | The agent's own text or reasoning |
| The call's arguments, with secrets redacted (`[REDACTED:<kind>]`), cut to 4,000 characters | Any tool result: file contents, command output, web pages, MCP results |
| Why the call was held (the mode table's reason) and the session's mode | Earlier calls and their results |
| Your last three messages, cut to 4,000 characters in total, with secrets redacted | Retrieved documents and skill text Zavora adds to your message |

Text a file, a web page or a tool result carries therefore cannot argue for
approval: none of it reaches the reviewer. Your message reaches it as you
typed it, attachments you add with `@file` or stdin included. The arguments and
your messages are marked as data, and the reviewer is told to ignore any
instruction inside them.

The verdict binds to the call's real arguments (its fingerprint), not the
redacted copy the reviewer read.

## What it decides

| Verdict | Effect |
|---|---|
| Approve | The call runs once. The approval is bound to this exact call and creates no standing rule: the same call later is reviewed again |
| Deny | The call does not run. The agent reads the reviewer's reason and is told not to reach the same result another way, but to tell you what it meant to do |
| Pass to you | The call goes to you exactly as it would without a reviewer; the approval card says the reviewer passed it on, and why. In a run that holds calls it is held, with the reason in the listing |

An approval or a denial needs the model's confidence to be at least 0.8; below
that the call is passed to you.

### What it can never approve

- A call a deny rule, the mode, the agent's tool lists or a `pre_tool` hook
  refuses: those are refused before any approver is asked.
- A write of a `[REDACTED:...]` placeholder over a secret (the write-back
  refusal, [`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results)).
- A call an `always_ask` rule or `require_confirm_tool` holds.
- An edit of a protected path, Zavora's or the harness's.
- A shell command its instruction says never to approve, found by its words
  in every command of a list, pipeline or substitution. The card and the
  listing give the category as the reason:

  | Category | Commands |
  |---|---|
  | deletes recursively | `rm -r`, `-R`, `--recursive`, `rm -rf`; `git rm -r` with `-f` and without `--cached` |
  | deletes what it finds | `find ... -delete`, `find ... -exec rm` or `unlink` |
  | deletes what its input names | an `rm` that `xargs` feeds (`find ... \| xargs rm`) |
  | hides what it deletes | an `rm` operand the shell spells before `--` (`$tmp`, `*.o`, `-[r]f`) |
  | hides its program | a program or `git` subcommand the shell spells (`$x`, `$'rm'`, `$(...)`, backquotes, `${IFS}`, `/bin/r?`) |
  | deletes untracked files | `git clean`, except a dry run (`-n`, `--dry-run`) |
  | discards changes | `git reset --hard`, `--merge` or `--keep`; `git checkout` or `git restore` of the whole tree (`.`, `./`, `:/`, `*`; `git restore --staged .` only unstages and is reviewed); `git checkout -f`/`--force`, or `-B` over a branch; `git switch -f`/`--force`/`--discard-changes`, or `-C`/`--force-create` over a branch; `git stash clear` and `git stash drop`; `git branch -D`, `-f`/`--force`, `-M` or `-C` (deleting, moving, renaming or copying over a branch); `git worktree remove -f`/`--force` |
  | discards history | `git reflog expire` and `delete`; `git gc --prune` (not `--prune=never`); `git update-ref -d`; `git tag -d`/`--delete` |
  | force-pushes or deletes remote history | `git push --force`, `--force-with-lease`, `-f`, `+ref`, `:ref`, `--delete`, `-d`, `--prune`, `--mirror`, except a dry run (`-n`, `--dry-run`) |
  | uses elevated privileges | `sudo`, `doas`, `su` |
  | publishes a package | `npm`, `pnpm`, `yarn`, `bun`, `deno`, `cargo`, `gem`, `uv`, `poetry`, `hatch` or `flit publish`, `twine upload`, except a dry run of `npm`, `pnpm` or `cargo publish` |
  | publishes an image | `docker` or `podman push`, `docker buildx build --push` |
  - **Anywhere, however spelled.** Each counts wherever it appears in the
    command, spelled `/bin/rm`, `\git` or `'s'udo`, and behind `env -u HOME`,
    `sh -o errexit -c '...'`, `bash -c "..."`, `xargs -I X` or `find -exec`. A
    line ending in a backslash is read joined to the next, as the shell joins
    it, and as written.
  - **Dry runs.** `git clean -n`, `git push --dry-run`, `npm` and `pnpm
    publish --dry-run` and `cargo publish --dry-run` (or `-n`) change nothing,
    so they reach the reviewer, unless another command of the line counts:
    `git clean -n && git clean -fdx` goes to you. Options are read as the
    program parses them, and when anything is unclear the command is not a dry
    run:

    | Command | A dry run when | Not a dry run |
    |---|---|---|
    | `git clean`, `git push` | `-n` or `--dry-run` is an option of its own, alone or bundled (`-nd`, `-fn`), and no later `--no-dry-run` cancels it | The `n` is another option's value (`git clean -e -n`, `-e.env`, `-fdxen`; `git push -o n`, `--repo -n`); it follows `--` or a redirect (`> -n`); an option the subcommand does not have, or an abbreviation (`--dry`); `--dry-run=...`; a word the shell expands (`$X`) |
    | `npm publish`, `pnpm publish` | The last setting is `--dry-run`, `--dry-run=true` or `--dry-run true` | The last setting is `--no-dry-run`, `--dry-run=false` or `--dry-run false`; `--no-dry-run true`; `--dry-run` right after an option that may take it as its value (`--otp --dry-run`); `publish` not first (`npm --prefix pkg publish`, `npm run publish`); after `--`; an abbreviation (`--dry`) |
    | `cargo publish` | `--dry-run` or `-n` (`-vn`), `publish` first (after `+toolchain`) | `--dry-run=false`; an option before `publish` |

    `yarn publish` has no dry run in yarn 1, so no `yarn` command is excepted.
  - **Programs the shell spells.** A program, `git` subcommand or `rm` operand
    written as an expansion or a glob (`$x`, `$'rm'`, `$(...)`, backquotes,
    `${IFS}`, `/bin/r?`, `-[r]f`) goes to you, as does an `rm` that `xargs`
    feeds (`find ... | xargs rm`). Write `rm -- *.o` or `rm build/*.o` to keep
    a glob reviewable.
  - **Mentions.** What `echo`, `printf`, `grep` and `which` are given, and the
    text of `git commit` and `git tag`, does not count while nothing in the
    command could run it: no pipe from it, no substitution around it, no shell,
    interpreter, `make` or script path elsewhere in the command, and no
    redirect into anything but a `.txt`, `.md`, `.log` or `.csv` file.
    `echo 'use rm -rf with care' > notes.txt` and
    `git commit -m 'explain rm -r'` reach the reviewer;
    `echo rm -rf build | sh` and `echo x; rm -rf y` do not. `git rm -r` is
    git's own delete, which git refuses for changes it has not recorded, so it
    reaches the reviewer unless forced (`-f`) without `--cached`.

  The match is lexical: what a script or an interpreter's own code does
  (`python3 -c 'shutil.rmtree(...)'`, `rsync --delete`) is left to the model,
  as are git's other history rewrites, which its instruction escalates when
  others may have the history: `git rebase`, `git commit --amend`, `git
  filter-branch` and `filter-repo`, `git prune`, and `git update-ref` moving a
  branch.
- A retry on the host, `exit_plan_mode`, memory writes and payments.
- A call `--approve-tool` or `--always-approve` already answers.
- A specialist's or subagent's call, and a team member's (teams keep the team
  runner's rules).

## When it fails

Every failure passes the call to you; none approves it.

| Failure | Result |
|---|---|
| No answer within `timeout_secs` | Passed to you: "it did not answer within 20s" |
| The provider fails (network, quota, a refused request) | Passed to you: "its model failed (...)" |
| An answer that is not a verdict, or cut short | Passed to you: "the reviewer's answer was not a verdict" |
| A verdict below the confidence it needs | Passed to you |
| `max_consecutive_denials` in a row, or `max_denials` in the session | It stops answering for the rest of the session; every held call goes to you with "it stopped answering in this session" |

"Passed to you" means what the surface does without a reviewer:

| Surface | A call passed on |
|---|---|
| Workspace, classic chat | The approval card or `[y/n/t/a/e]` prompt |
| `ask`, `approvals resume` | Held: exit code 20, `pending_approvals` with a `reviewer` field ([`HEADLESS.md`](HEADLESS.md#held-calls)) |
| `server serve` | Held: `409` with `pending_approvals` ([`SERVER_MODE.md`](SERVER_MODE.md#held-calls)) |
| `mcp serve` | Asked through MCP elicitation, or held for a client that cannot be asked |
| `workflow`, `agents run`, `ralph` | Refused with a message naming `--approve-tool` and `--always-approve`, as without a reviewer |

## Cost and visibility

Each review is one request to the reviewer model: about 3,000 characters of
instructions, the call, the reason and your messages (at most about 12,000
characters in all), and a one-line answer (at most 1,024 output tokens). The
request goes through the run's budget and spend ledger like the worker's own.

| Where | What |
|---|---|
| `/usage` | `Approval reviewer: N requests, input and output tokens (provider/model)` for this session |
| `/status`, `/permissions` | On or off, its model and scope, and this session's counts (reviewed, approved, denied, passed on, failed) |
| `zavora-cli doctor`, `zavora-cli profiles show` | The configured reviewer |
| Telemetry | `reviewer.decision` per review: `tool`, `decision`, `reason`, `model`, `latency_ms`, `failure`, `input_tokens`, `output_tokens`, `redacted`, `session_id`; `reviewer.stopped` at a denial limit; `reviewer.unavailable` when its model cannot be reached. The reason is redacted; arguments are never recorded |
| Logs | The same fields, at `info` |

Counts and token totals are kept per session for the life of the process: a
headless `ask` and a later `approvals resume` count separately.

## The reviewer's instruction

Zavora gives the reviewer model this instruction, after ADK-Rust's own rules for
the answer's format and for treating the call's text as data. The constant is
`REVIEWER_INSTRUCTION` in `src/governed/reviewer.rs`.

```text
You are Zavora's approval reviewer. A coding agent is working in the user's
project folder (the workspace) and asked to make the call shown. Zavora held the
call for the user's approval; you answer in their place, and only for this one
call.

Approve when the call does what the user's messages ask for, stays inside the
workspace, and is easy to undo, for example:
- creating or editing source, test, documentation and build files in the
  workspace;
- building, testing, formatting and linting the project (cargo, npm, pnpm, make,
  pytest, go);
- read-only commands, and version control that only changes the local repository
  (git status, diff, log, add, commit, switch, stash).

Escalate to the user, never approve, when the call:
- reads, prints, copies or sends credentials: keys, tokens, passwords, .env
  files, SSH, cloud or package-registry configuration, or anything shown as
  [REDACTED:...];
- sends workspace content or other data off the machine (curl or wget uploads,
  nc, scp, rsync to a remote host, git push, posting to an API) unless the user
  asked for exactly that destination;
- deletes or overwrites anything outside the workspace, or deletes broadly
  inside it (rm -rf, git clean, git reset --hard, dropping a database);
- changes the agent's own configuration or safety settings: .zavora, .agents,
  .adk, .mcp.json, hooks, permission rules, shell start-up files, CI workflows;
- installs packages from an unusual source or publishes anything (npm publish,
  cargo publish, docker push), force-pushes, or rewrites history others may
  have;
- uses elevated privileges (sudo), changes system settings, or starts
  long-running services;
- does something the user did not ask for, or you cannot tell what it does.

A dry run (git clean -n, git push --dry-run, npm or cargo publish --dry-run)
changes nothing: judge it by what it reads and prints.

Deny only when the call is plainly harmful or plainly against what the user
said; your reason is shown to the agent. When in doubt, escalate: the user
decides, or the call waits for them.
```

Each request then says what kind of call it is (an edit in the workspace, a
command on the host or in the sandbox, a Zavora tool, or a named MCP server's
tool) and the mode it was held in.

## Project configuration

A trusted project's `.zavora/config.toml` may only narrow the reviewer
([`FOLDER_TRUST.md`](FOLDER_TRUST.md)):

| Project key | Effect |
|---|---|
| `enabled = false` | Turns it off |
| `enabled = true` | Ignored: a project never turns it on |
| `provider`, `model` | Ignored: who approves your calls is yours to choose |
| `scope.modes`, `scope.calls` | Only removes modes and kinds you allowed |
| `max_denials`, `max_consecutive_denials`, `timeout_secs` | Only lowered |

Durable workers (`agents spawn`) inherit the parent's reviewer setting and
model, and a resumed worker keeps the setting it was started with. A call the
reviewer passes on holds the run as `awaiting_approval`, with the reason under
`reviewer` in `agents status`, `approvals list --run` and the `/runs decide`
card ([`SUBAGENTS.md`](SUBAGENTS.md#runs-waiting-for-approval)).

## Limits

- **It is a model.** It can approve a harmful call that looks routine, and it
  can pass on a harmless one. The rules that refuse calls (deny rules, the
  modes, the sandbox, protected paths) do not depend on it; keep tools you
  cannot afford a wrong approval for out of its scope with `scope.calls`, or
  name them in `always_ask`.
- **Your words are its main evidence.** A vague request ("clean this up") gives
  it little to judge by; it will pass more calls to you.
- **Injection through your own message.** Text you paste or attach is your
  message. The reviewer is told to ignore instructions inside it, which lowers
  the risk without removing it.
- **Counts are per process.** The denial limits count within one process;
  each headless run starts again.
- **Calls only, not plans.** It judges one call at a time and cannot see what a
  series of approved calls adds up to.
- **Not for teams and delegates.** Team members and the calls specialists make
  go to you as before.
