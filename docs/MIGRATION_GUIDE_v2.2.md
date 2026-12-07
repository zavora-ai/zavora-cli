# Migrating to 2.2

Zavora 2.2 moves tool safety onto ADK-Rust 3.0's governed tool path. This guide
lists every configuration key, flag and behaviour that changes, with before and
after examples; [`SAFETY_CHANGES_2.2.md`](SAFETY_CHANGES_2.2.md) is the short
version, and [`PERMISSIONS.md`](PERMISSIONS.md) has the rules as they stand.

## Permission rule patterns

`permission_rules.always_deny`, `permission_rules.always_ask` and
`require_confirm_tool` are now enforced by ADK-Rust's `authorize_tool_call`
before a tool runs. Their content patterns support an exact value or a prefix
ending in one `*`. A pattern with `*` elsewhere in its content was matched by
Zavora's own glob before; it is now refused when the configuration loads:

```text
[INPUT] profile 'default' in '~/.zavora/config.toml': invalid permission rule
'fs_read:*.env' in permission_rules.always_deny: a content pattern may end in one
'*' (a prefix, such as 'bash:git push*' or 'write_file:.github/*') or have
none (an exact value); a '*' anywhere else is not supported. ...
```

The command exits with code `42`; `zavora-cli doctor` reports the rule as its
first finding and checks the rest. Rewrite the rule:

| 2.1 | 2.2 | Why |
|---|---|---|
| `always_deny = ["fs_read:*.env"]` | Remove it: `read_file` already refuses `.env` and every `.env.*` file except the templates `.env.example`, `.env.sample` and `.env.template`, at any depth, as well as `*.pem`, `*.key`, `*.p12`, `*.pfx`, `id_rsa*` and `id_ed25519*`. For another file, `always_deny = ["read_file:config/secrets.toml"]` | Suffix globs are not supported; name exact paths |
| `always_deny = ["fs_write:*/migrations/*"]` | `always_deny = ["write_file:db/migrations/*", "write_file:api/migrations/*"]` | One prefix per directory |
| `always_ask = ["execute_bash:git * --force"]` | `always_ask = ["bash:git push*"]` | Ask for the whole command family; a shell rule is a command prefix |
| `always_deny = ["execute_bash:*rm -rf*"]` | `always_deny = ["bash:rm *"]` | Each command of a list or pipeline is matched on its own, so the prefix still refuses `cd x && rm -rf y` |
| `always_deny = ["github_ops:pr_create"]` | `always_deny = ["github_ops"]` | Only `bash`, `read_file`, `write_file` and `edit_file` (and their 2.1 names) have content; this rule never matched before |

Before (2.1; refused by 2.2 when it loads):

```text
[profiles.default.permission_rules]
always_deny = ["fs_read:*.env", "execute_bash:*rm -rf*"]
always_ask = ["execute_bash:git * --force"]
```

After (2.2; every rule is enforced on every call):

```toml
[profiles.default.permission_rules]
always_deny = ["bash:rm *"]
always_ask = ["bash:git push*"]
```

The 2.1 names (`execute_bash`, `fs_read`, `fs_write`, `file_edit`) still match
until 3.0, with one note per process. `always_allow`, `approve_tool`, `/allow`
and `/deny` keep their 2.1 patterns.

## Ask rules ask every time

| | 2.1 | 2.2 |
|---|---|---|
| `always_ask` content patterns (`bash:git push*`) | Not evaluated per call | Evaluated on every call |
| `always_ask` and `always_allow` both match | Allow wins; no prompt | Ask wins; you are asked |
| Session trust (`T`, `/allow`, `/agent`) for a tool with an ask rule | Skips the prompt | Does not; `T` approves that call only |
| Headless run, ask rule | Refused | `ask`, background agents and the servers hold the call for a person; `workflow`, `agents run`, `teams run` and `ralph` refuse it, naming `--always-approve` |
| `--approve-tool NAME` | Runs | Does not answer an ask rule: you are asked, or the call is held |
| `--always-approve` | Runs | Runs |

```bash
# 2.1: --approve-tool execute_bash also answered the ask rule on `git push`.
# 2.2: an ask rule is answered by a person, or by --always-approve; the push is
# held, and `zavora-cli approvals approve 1` then `approvals resume` runs it.
zavora-cli ask "Push the release branch"
```

An ask rule is a decision you asked to make yourself, so a broad
`--approve-tool bash` does not waive a narrower `always_ask = ["bash:git push*"]`.
The same holds for an edit of a protected path ([`SANDBOX.md`](SANDBOX.md)).

## Kill switch

New in 2.2: `/freeze [reason]` and `/unfreeze` in the Workspace and classic chat,
and `POST /v1/admin/freeze` / `POST /v1/admin/unfreeze` on `server serve`. See
[`KILL_SWITCH.md`](KILL_SWITCH.md). No configuration changes.

## Folder trust

A folder's own configuration now loads only after you trust the folder; see
[`FOLDER_TRUST.md`](FOLDER_TRUST.md).

### What you will see

The first interactive start (Workspace or classic chat) in each project that has
a `.zavora/config.toml`, project agents, skills, plugins, MCP servers,
`AGENTS.md`/`CLAUDE.md`/`GEMINI.md` or team definitions lists them and asks:

```text
This folder has project configuration you have not trusted yet:
  /home/ana/src/acme-api
  ...
Trust this folder? [y]es / [n]ot now / never:
```

Answer `y` once per project. Until you do, Zavora works with your own
configuration only.

### Where your settings live

| 2.1 | 2.2 |
|---|---|
| Profiles read from `./.zavora/config.toml` in the working directory | Profiles read from `~/.zavora/config.toml`, with the project's `.zavora/config.toml` merged over them in a trusted folder |
| `setup` and the first-run wizard wrote `./.zavora/config.toml` | They write `~/.zavora/config.toml` |
| `mcp add`/`remove`/`enable`/`disable` wrote `./.zavora/config.toml` | They write it in a trusted folder, and `~/.zavora/config.toml` otherwise |
| `--config-path FILE` | Unchanged: the file is used whole |

If your personal settings are in a project's `.zavora/config.toml`, they still
load once you trust the project, except the keys a project may not set. Move
those to `~/.zavora/config.toml`:

```toml
# 2.1 — in ./.zavora/config.toml; after trusting the folder 2.2 ignores these
# lines and names them on stderr
[profiles.default]
approve_tool = ["fs_write"]
tool_confirmation_mode = "never"
ollama_host = "http://gpu-box:11434"

[profiles.default.permission_rules]
always_allow = ["execute_bash:cargo *"]
```

```toml
# 2.2 — the same lines in ~/.zavora/config.toml, where they apply everywhere
[profiles.default]
approve_tool = ["fs_write"]
tool_confirmation_mode = "never"
ollama_host = "http://gpu-box:11434"

[profiles.default.permission_rules]
always_allow = ["execute_bash:cargo *"]
```

Keys a project may not set: `approve_tool`, `permission_rules.always_allow`,
`api_key`, `ollama_host`, `trusted_folders`, an MCP server's `auth_bearer_env` and
`oauth`, a looser `tool_confirmation_mode` or guardrail mode, and `session_db_url`,
`telemetry_path` or `retrieval_doc_path` outside the project. Deny and ask rules,
`require_confirm_tool`, guardrail terms, stricter modes, models and new MCP
servers still apply from a project.

### CI and other unattended runs

Headless commands, `server serve` and `mcp serve` never prompt. In 2.1 they
loaded the checkout's `.zavora/config.toml`; in 2.2 they skip it, with one line on
stderr, unless the folder is trusted. To keep the 2.1 behaviour for a job:

```bash
# 2.1
zavora-cli -o json ask "Summarise the open TODOs"

# 2.2 — trust the checkout for the run
ZAVORA_TRUST_WORKSPACE=1 zavora-cli -o json ask "Summarise the open TODOs"
zavora-cli --trust -o json ask "Summarise the open TODOs"
```

Or record it once (`zavora-cli trust grant` in a setup step), or add the
runner's checkout path to `trusted_folders` in its `~/.zavora/config.toml`. A job
that relied on a project's `approve_tool` passes `--approve-tool` instead.

### Durable agents

A worker started with `agents spawn` inherits the parent's trust: in a trusted
folder it starts with `--trust` and reads the parent's project configuration;
in an untrusted folder it receives no project configuration. In 2.1 the worker
was always given the project file with `--config-path`.

## The governed tool path

In 2.2 the worker is ADK-Rust's harness agent and every tool call passes the
governed tool path ([`GOVERNED_CORE.md`](GOVERNED_CORE.md)).

### Tool names

The model's file and shell tools are the harness's. Configuration written with
Zavora's 2.1 names keeps working in 2.2: rules, approvals, `/permissions` rules,
agent tool lists and hook matchers are enforced on both names, with one note per
process. The old names stop working in 3.0.

```toml
# 2.1
[profiles.default]
tool_confirmation_mode = "never"
approve_tool = ["fs_write"]
[profiles.default.permission_rules]
always_deny = ["execute_bash:rm -rf*"]
always_ask = ["file_edit:src/*"]
```

```toml
# 2.2
[profiles.default]
mode = "auto"
approve_tool = ["write_file"]
[profiles.default.permission_rules]
always_deny = ["bash:rm -rf*"]
always_ask = ["edit_file:src/*"]
```

```bash
# 2.1
zavora-cli --approve-tool fs_write ask "Create the file"
# 2.2 (the old name still works, with a note, until 3.0)
zavora-cli --approve-tool write_file ask "Create the file"
```

### Deprecated, still accepted until 3.0

Each prints one note naming its replacement.

| 2.1 | 2.2 |
|---|---|
| `tool_confirmation_mode` (profile key), `--tool-confirmation-mode`, `ZAVORA_TOOL_CONFIRMATION_MODE` | `mode`, `--mode`, `ZAVORA_MODE`: `never` is `auto`, `mcp-only` is `ask`, `always` is `ask` with every call asking |
| `tool_confirmation_mode` in an agent definition | The profile's `mode` |
| `fs_read`, `fs_write`, `file_edit`, `execute_bash` in rules, flags, agent tool lists and hook matchers | `read_file`, `write_file`, `edit_file`, `bash` |
| `/agent` | `/mode auto` |
| `/allow PATTERN` | `T` on the card, or `/permissions allow PATTERN` (every session) |
| `/deny PATTERN` | `/permissions deny PATTERN` |

### Removed

| 2.1 | 2.2 |
|---|---|
| `execute_bash` arguments `approved`, `allow_dangerous` | No tool takes an approval argument; `bash` takes the `command`, and `unsandboxed`, `retry_of` and `reason` for a retry on the host |
| `capability_enable` argument `approved` | Gone: the approval on the governed path is the approval |
| `fs_write` modes `append` and `patch` | `edit_file` or `apply_patch` |
| The read-only shell command list (`ls`, `cat`, `git status`, ... ran unasked) | Commands run in the OS sandbox, unasked in BUILD and AUTO; with `--no-sandbox` every command asks |
| `post_tool` hooks on Zavora's other tools and MCP tools | `post_tool` hooks run after the harness's file and shell tools; `pre_tool` hooks run for every tool |
| The `sandbox` cargo feature and its `sandbox_exec` tool (code run in a child process) | Gone: `bash` runs commands in the OS sandbox, which every build includes. `cargo install zavora-cli --features sandbox` fails with an unknown feature; install without it |

### Behaviour you will notice

| 2.1 | 2.2 |
|---|---|
| `/agent` trusts `fs_read`, `fs_write` and `execute_bash` for the session | `/agent` is `/mode auto`: edits run, sandboxed commands run, tools with effects still ask |
| `execute_bash` runs on the host; read-only commands skip approval | `bash` runs in the OS sandbox and runs unasked in BUILD; nothing outside the workspace is writable and there is no network unless you allow it (`--add-dir`, `--allow-host`, `[sandbox]`) |
| PLAN runs read-only shell commands | PLAN runs any command in the sandbox with the workspace read-only |
| Linux without bubblewrap runs commands | The worker has no `bash` until bubblewrap is installed, or with `--no-sandbox`; file tools still work. `zavora-cli doctor` says what to install |
| Windows runs commands on the host after an approval | Commands run under a restricted token that confines writes to protected paths only partly; every command asks |
| `execute_bash` inherits your environment | `bash` gets a minimal environment; your API keys are not visible to commands |
| Specialists and configured subagents use `fs_read`, `fs_write`, `execute_bash`, and 2.1's read-only commands run without asking | They use the harness's tools, under the session's mode: reads run, edits and commands ask in BUILD and AUTO, PLAN and READ-ONLY refuse them; their `bash` runs in the sandbox and never retries on the host |
| Team members ask through their own approval handler, and `T` trusts a tool for the session | Team members run under a harness of the team's: the same tools, mode, rules and card (`Y`, `T`, `A`, `E`, `N`), standing rules included; `--approve-tool MEMBER` or `--always-approve` answers a relationship that requires confirmation |
| `--always-approve` trusts every tool for the process | It answers every call that needs approval; deny rules, PLAN and READ-ONLY still refuse, the sandbox stays on, and a retry on the host also needs `--allow-unsandboxed` |
| Hook scripts see `fs_write` arguments | They see `write_file` arguments; `tool_name` still says `fs_write`, `harness_tool_name` says `write_file`; an MCP tool's `tool_name` is its alias (`mcp__docs__search`) |
| A rule on `fs_write:path*` | Also covers every `apply_patch`, which names its files in its body |
| `web_fetch` (feature `web-fetch`) | `zavora_web_fetch`, because the harness reserves `web_fetch` |
| `T` trusts a tool for the session | `T` remembers the call's rule (program and subcommand, folder, or tool) for the session; `A` remembers it in `~/.zavora/rules/` |
| `/allow` and `/deny` keep session rules in memory | They write session-scoped standing rules; `/permissions` lists and revokes them |
| `tool_confirmation_mode = "always"` behaves as `mcp-only` | It asks before every call, reads included |
| A headless `ask` refuses a call that needs approval and carries on | It holds the call, exits with code 20 and lists it; `zavora-cli approvals approve N`, run in the same project, and `approvals resume`, run from the directory the call was held in, continue the run. Scripts that treat any non-zero exit as failure should handle 20. Approval flags and `--mode auto` answer new calls, never a held one: a denied call is not run, and a resume or new `ask` while a call waits exits 20 again |
| A background agent (`agents spawn`, `/spawn`) refuses a call that needs approval | Its run waits as `awaiting_approval` with the calls listed; decide with `zavora-cli approvals approve N --run RUN` (or `/runs decide RUN`) and continue with `agents resume RUN`. Scripts polling for a terminal state should also stop on `awaiting_approval`, which `agents wait` now returns at once. `agents run`, `workflow`, `teams run` and `ralph` still refuse |
| With the `memory` session backend nothing outlives the process | A session that holds calls is copied to `~/.zavora/held-sessions/<project>.db` until its calls are resumed, so `approvals resume` and `server serve` after a restart continue it. `approvals resume` on a session with nothing to resume exits with `11` |
| `server serve` refuses a call that needs approval; `/v1/ask` answers `200` with the refusal in `answer` | `/v1/ask` answers `409` with `pending_approvals`; decide with `POST /v1/approvals/{id}/approve` or `/deny` (needs `ZAVORA_SERVER_AUTH_TOKEN`) and continue with `POST /v1/sessions/{id}/resume`. Clients that read only `200` responses should handle `409` |
| `mcp serve` exposes `fs_read`, `fs_write`, `file_edit`, `execute_bash`, `glob`, `grep` and the other built-ins, and refuses unapproved changes | It exposes `read_file`, `write_file`, `edit_file`, `apply_patch`, `glob`, `grep`, `bash` (sandboxed) and the other built-ins; the session's mode decides each call, a client with elicitation is asked, and any other client gets a held call to approve with `zavora-cli --session-id S approvals approve N` |

## Secrets in tool results are redacted

Every build screens tool results for secrets before the model sees them. A file,
command output or MCP result that holds a provider key, a token, a private key
or a credential assignment reaches the model with the value replaced:

| 2.1 | 2.2 |
|---|---|
| The model sees `OPENAI_API_KEY=sk-…` from a configuration file or a command's output | The model sees `OPENAI_API_KEY=[REDACTED:openai-key]`; the file is unchanged |
| Held-call listings and approval cards show the arguments as they are | They show secrets as `[REDACTED:<kind>]`, say so, and offer no `E` for such a call; name a held call by its number or `id` |
| `stream-json` tool details and telemetry carry what the tool returned | They carry the redacted text |
| A write of text the model copied from a result goes through | A `write_file`, `edit_file` or `apply_patch` whose new content holds a `[REDACTED:<kind>]` placeholder is refused, so those tools never replace a secret on disk with one; a shell command or an MCP tool is not checked ([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md)) |

To screen less, set `guardrail_tool_result_mode` in your own configuration or
pass `--guardrail-tool-result-mode` (`ZAVORA_GUARDRAIL_TOOL_RESULT_MODE`); a
project's configuration may only make it stricter:

```toml
[profiles.default]
guardrail_tool_result_mode = "observe"
```

[`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results) lists every
kind detected, what is left alone, and what is not detected.

## Approval reviewer (opt-in)

A small model can answer the calls that would wait for
you ([`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md)). It is off unless you turn
it on; nothing changes for a 2.1 configuration.

| 2.1 | 2.2 |
|---|---|
| No equivalent; `--always-approve` answered everything or you answered each call | `--reviewer` or `[reviewer] enabled = true`: the reviewer approves a call once, denies it with a reason, or passes it to you. Deny rules, ask rules, protected paths, retries on the host and `exit_plan_mode` stay yours |
| — | A project's `.zavora/config.toml` may turn it off or narrow it, never turn it on or choose its model |

```toml
# 2.2, in ~/.zavora/config.toml
[profiles.default.reviewer]
enabled = true
model = "claude-haiku-5-5"

[profiles.default.reviewer.scope]
calls = ["edits", "tools"]
```

## RAG replaces `retrieval_backend`

`rag ingest` now writes a persistent index under `.zavora/rag/`, and the agent's
`rag_search` tool searches it; in 2.1 the ingested documents were lost when the
command exited. The `retrieval_*` settings still work in 2.2 and print a notice:

```bash
# 2.1
zavora-cli --retrieval-backend local --retrieval-doc-path docs/knowledge.md chat

# 2.2
zavora-cli rag ingest docs/knowledge.md
zavora-cli chat
```

An index built by a 2.1 `rag ingest` does not exist; ingest again. See
[`RAG.md`](RAG.md).
