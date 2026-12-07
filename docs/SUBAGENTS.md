# Subagents

Zavora treats a subagent as a governed runtime identity, not only a prompt preset. Each agent can have its own instruction, model route, tool allow/deny policy, skill allow/deny policy, turn budget, timeout, resources, and retained session.

## Portable Markdown definitions

Project definitions are discovered from these roots, in increasing precedence:

1. `.opencode/agents/`
2. `.gemini/agents/`
3. `.grok/agents/`
4. `.claude/agents/`
5. `.zavora/agents/`
6. `.agents/agents/`

Equivalent user-level roots are also discovered. Existing `.zavora/agents.toml` catalogs remain supported and have the highest precedence at their scope.

```markdown
---
name: architecture-reviewer
description: Reviews system boundaries and operational risk
provider: openai
model: gpt-5.6-sol
tools: [Read, Grep]
disallowedTools: [Bash, Write, Edit]
skills: [repository-*, source-research]
disallowedSkills: [deployment-*]
subagents: [reviewer-*, research_agent]
disallowedAgents: [reviewer-production]
permissionMode: always
maxTurns: 8
timeoutSeconds: 180
---

Review the requested design. Cite concrete repository evidence and return prioritized findings. Do not modify files.
```

Claude-style tool names such as `Read`, `Write`, `Edit`, `Bash`, `Glob`, `Grep`, and `WebFetch` are normalized to Zavora tools when imported. The `model` value is used as written: Claude Code's `inherit`, `sonnet`, `opus`, and `haiku` shorthands are not translated and fail model validation, so omit `model` to use the worker model. A definition whose YAML frontmatter does not parse stops every command until it is fixed. OpenCode-style boolean tool maps and comma-separated or YAML-list values are accepted.

## Execution

```bash
# Inspect the resolved registry and policy
zavora-cli agents list --json
zavora-cli agents show --name architecture-reviewer --json

# Direct headless run
zavora-cli agents run --name architecture-reviewer "Review this repository"

# User-directed parallel dispatch with isolated child sessions
zavora-cli agents parallel \
  --agent developer_agent \
  --agent reviewer_agent \
  "Assess the current implementation"

# Stable aggregate JSON or live JSONL completion events
zavora-cli agents parallel --output-format json \
  --agent developer_agent --agent reviewer_agent "Assess the change"

# Durable background execution with an optional isolated worktree
zavora-cli agents spawn --name developer_agent --worktree "Implement the change"
zavora-cli agents runs --json
zavora-cli agents status RUN_ID --json
zavora-cli agents send RUN_ID "Also run the integration tests"
zavora-cli agents events RUN_ID --follow
zavora-cli agents wait RUN_ID --timeout-secs 900
zavora-cli agents cancel RUN_ID
zavora-cli agents retry RUN_ID
zavora-cli agents resume RUN_ID
zavora-cli agents worktree-remove RUN_ID --force
```

In classic chat and the TUI:

```text
/delegate @reviewer_agent review the current change
/delegate --agent developer_agent fix the failing test
/parallel @developer_agent @reviewer_agent assess the current implementation
/parallel --agent research_agent --agent reviewer_agent --max-concurrency 2 compare the evidence
/spawn @developer_agent --worktree implement the change
/runs
/runs decide RUN_ID
/send RUN_ID also run the integration tests
/cancel RUN_ID
/agents
```

The TUI shows foreground and durable children as independently correlated activities. Durable run state is refreshed from SQLite every 750 ms and remains visible after restarting Zavora. Foreground `Esc` cancellation and durable `/cancel RUN_ID` are distinct controls. Delegated runs emit correlated telemetry, while the durable supervisor also records an ordered, cursor-based event stream and per-run JSONL worker log.

The coordinator receives governed `spawn_agent`, `list_agent_runs`, `agent_run_status`, `send_agent_message`, `wait_agent`, `cancel_agent`, and `agent_run_events` tools. A child can therefore launch bounded grandchildren, queue follow-ups while another turn is active, wait for results, and recover completed conversations without blocking the interactive parent.

## Isolation and delegation depth

- A child receives a reduction of the parent's already-sealed tool surface. It cannot add tools, and its calls pass the same governed tool path as the parent's: permission rules, the session's mode and hooks.
- Tool and skill deny rules win over allow rules.
- Agents defined by the project (`.zavora/agents.toml`, `.zavora/agent-selection.toml`, and project Markdown agents in every ecosystem directory) load only in a [trusted folder](FOLDER_TRUST.md), and cannot set a mode looser than the profile's. Durable workers inherit the parent's trust: a parent in a trusted folder starts its worker with `--trust`, and a parent in an untrusted folder passes no project configuration.
- Child-agent deny rules win over `subagents`/`agents` allow patterns. The supervisor also enforces `ZAVORA_AGENT_MAX_DEPTH` (default 2) and `ZAVORA_AGENT_MAX_ACTIVE` (default 4 per parent); a spawn past either limit fails as an input error (exit `42`) that says how to free a slot or raise the limit.
- Profile `permission_rules.always_deny` and `always_ask`, the kill switch, the session's mode and standing approvals apply to children as they do to the coordinator: ADK-Rust's `AgentTool` hands each child the parent's tool policy, prompter and governance control; see [`PERMISSIONS.md`](PERMISSIONS.md#agents-below-the-worker).
- Specialists, configured subagents, `time_agent`, `memory_agent` and `plan_work` are delegates of the harness ([`GOVERNED_CORE.md`](GOVERNED_CORE.md#agents-below-the-worker-and-teams)): calling one is allowed in every mode, and each call the child makes is decided by the session's mode and the same rules under the child's own name. Children use the harness's file and shell tools (`read_file`, `write_file`, `edit_file`, `apply_patch`, `glob`, `grep`, `bash` in the OS sandbox, never retried on the host); their reads run in every mode, and their edits and commands ask in BUILD and AUTO and are refused in PLAN and READ-ONLY. Delegated tasks, subagents and durable workers a session starts begin in the session's current mode, so a child of a PLAN session plans too.
- Configured agents called by the default coordinator run through ADK-Rust `AgentTool` with isolated invocation contexts.
- Named agents receive the durable supervisor tools, but recursion is bounded by the persisted parent graph, child policy, active-child limits, normal tool confirmation, and depth limits.
- Built-in specialists receive the always-available built-ins (`read_file`, `write_file`, `edit_file`, `apply_patch`, `glob`, `grep`, `bash`, `shell_output`, `shell_kill`, `todo_list`, `time_agent`, `memory_agent`, `current_unix_time`, `capability_status`, `tool_search`) plus the tools whose names or descriptions match their category, scoped skills, a 12-turn budget, and a bounded timeout. The selection never depends on the request text.
- Consequential actions still require the applicable runtime approval; delegation is not authorization.
- `--worktree` creates a detached git worktree under `~/.zavora/worktrees/`; it persists for inspection and is removed only by the explicit destructive `worktree-remove --force` command.
- Cancellation verifies that the recorded PID still belongs to the exact `agents worker --run-id ...` process before signaling it, preventing a stale PID from terminating an unrelated process.
- A worker that exits without recording a result marks its run `failed` with the path of its log, the next time `agents runs`, `agents status`, or `agents wait` reads it, instead of leaving the run `running`.
- Durable workers run unattended: a call that needs approval is held and the run waits for you, unless the run was started with `--always-approve`; see [Runs waiting for approval](#runs-waiting-for-approval).

## Runs waiting for approval

A background agent holds a call that needs approval instead of refusing it: nobody is at its terminal to ask. The worker records the run as `awaiting_approval` with the calls it waits on and exits; its session stays in the supervisor's session database (`.zavora/agent-sessions.db`).

| State | Meaning | Next |
|---|---|---|
| `running` | The worker is working | `awaiting_approval`, `completed`, `failed` or `cancelled` |
| `awaiting_approval` | Calls wait for your decision; no worker process runs | You decide every call, then `agents resume` (`queued`, then `running`), or `agents cancel` |
| `queued` | A worker is being started, after `spawn`, `send` or `resume` | `running`; back to `awaiting_approval` when a resumed worker cannot start |

**What you see.** `agents status RUN_ID` and `agents runs` show the state and the number of held calls; `agents status` and the JSON run (`--json`) list each call under `pending_approvals`: number, `id`, tool, arguments with secrets redacted (`[REDACTED:<kind>]`, kinds under `redacted`), fingerprint, `requested_at`, and `reviewer` when the [approval reviewer](APPROVAL_REVIEWER.md) passed the call to you. `agents wait` returns at once with the waiting run, and `agents events --follow` stops at its `awaiting_approval` event, which carries the same list. `/runs` in the Workspace and classic chat lists the calls under each waiting run, and `/permissions` names the waiting runs. Every listing and approval card names the run's project (the git root of its workspace, or the workspace itself; a worktree run's project is its worktree, which has its own `.git`), and `approvals list --run` with `--output-format json` adds `"project"`: a run's held calls are kept under its project, so they neither block nor are decided from another project's session of the same id. Each call also shows the directory it was held in, the run's workspace, and for a file tool the files it acts on (`held in <directory>; acts on <paths>`; `"directory"` and `"paths"` in JSON). The run store is `.zavora/agent-runs.db` of the directory the run was spawned from (unless `ZAVORA_AGENT_RUNS_DB` names another), so a run is listed, decided and resumed from that directory, and its worker always starts in the run's workspace, where the call's relative paths resolve ([`HEADLESS.md`](HEADLESS.md#held-calls)).

**Deciding.** Only you decide a held call:

```bash
zavora-cli approvals list --run RUN_ID
zavora-cli approvals approve 1 --run RUN_ID
zavora-cli approvals deny 2 --run RUN_ID --reason "not this file"
zavora-cli agents resume RUN_ID
```

In the Workspace or classic chat, `/runs decide RUN_ID` (or `/permissions decide RUN_ID`) shows each held call on the approval card a foreground call gets, secrets redacted and the reviewer's note included: `y` (or `t`) approves that one call, `n` denies it. Once every call is decided the run continues by itself. `server serve`'s authenticated endpoints decide a worker's calls too: `POST /v1/approvals/{id}/approve` with `session_id` set to the run's session (`agents status` shows it), then `agents resume RUN_ID`.

**The parent agent cannot decide.** A coordinator sees through `list_agent_runs`, `agent_run_status` and `wait_agent` that its child waits, with the pending calls and a note that only a person can decide them; `wait_agent` returns at once instead of waiting out its timeout. No tool approves, denies or resumes a held call. A message (`send_agent_message`, `agents send`, `/send`) to a waiting run is kept for after the decision and starts nothing. `agents resume` refuses while any call is undecided. The decisions live in `~/.zavora/approvals.db` and the run store in `.zavora/`, both read-only to sandboxed commands.

**Resume and retry are different.** `agents resume RUN_ID` continues the same run: the same session, agent, workspace or worktree, mode, model and planner routes, and approval reviewer choice it held its calls under (recorded with the run at each launch), with folder trust as strict as the launch's and your current decision allow. The decided calls run or are refused first, without the model asking again; then messages sent while it waited are answered. A denied call is refused whatever the run's mode or `--always-approve`, and the same call made again later in that run is refused too. An approved call that does not complete when resumed — an `edit_file` whose file changed after the run read it, for example — marks the run `failed` with the call and why, not `completed`. `agents retry RUN_ID` starts the task over as a new linked run with a new session.

**Guarantees.**

- A decided call runs at most once: a decision is consumed when the call takes it, and of two `agents resume` commands only one moves the run out of `awaiting_approval`.
- No decision is lost: a resumed worker that cannot start leaves the run `awaiting_approval`, so `agents resume` can be run again. A worker that crashes after starting marks the run `failed`, as before.
- `agents cancel` on a waiting run closes its held calls as denied and consumes the decisions, so nothing is left held.
- Sandbox grants come from the configuration's `[sandbox]` table, as for every worker; command-line grants (`--add-dir`, `--allow-host`, `--no-sandbox`) are not passed to workers, so a resumed worker has the grants it held its calls under.
- A worker started with `--always-approve` never holds.
- A waiting run counts toward `ZAVORA_AGENT_MAX_ACTIVE`; resume or cancel it to free its slot.

`agents run` (foreground) does not hold: its run refuses a call that needs approval, as before, because `approvals resume` rebuilds the workspace's agent unless `--agent NAME` is given. `workflow` and `ralph` refuse too. Team members follow the team runner's rules ([`TEAMS.md`](TEAMS.md)).

## Remaining depth

Token-level interleaved child output is retained in each run's JSONL log rather than multiplexed into the parent transcript. The activity pane is a live persistent run list, but it does not yet render an expandable tree. Remote delegation should use A2A v1.0 Agent Cards and task operations; Zavora's existing ping endpoint is only a legacy smoke contract and is not represented here as full remote-subagent support.
