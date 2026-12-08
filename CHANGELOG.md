# Changelog

All notable changes to this project are documented in this file.

The format is based on Keep a Changelog and this project follows Semantic Versioning.

## [Unreleased]

## [2.2.0] — 2026-12-08

### What changed in safety

Zavora's own approval layer is gone. Every tool call, by the worker, a
specialist, a configured subagent, a team member, a background agent or an
`mcp serve` client, is decided by ADK-Rust 3.0's governed tool path before it
runs. `docs/SAFETY_CHANGES_2.2.md` lists what you will notice, and
`docs/MIGRATION_GUIDE_v2.2.md` how to move each setting.

- The worker is ADK-Rust's harness agent. Its file and shell tools are
  `read_file`, `write_file`, `edit_file`, `apply_patch`, `glob`, `grep` and
  `bash`; configuration with the 2.1 names keeps working until 3.0.
- Four modes, READ-ONLY, PLAN, BUILD (the default) and AUTO, decide what needs
  approval, for every call of every agent.
- Shell commands run in the OS sandbox: Seatbelt on macOS, bubblewrap on Linux,
  a partial restricted token on Windows. Where no sandbox works the assistant
  has no shell until one is installed, or `--no-sandbox` runs commands on the
  host, each asking.
- A cloned repository's configuration, hooks, agents, plugins, skills,
  instructions and MCP servers load only after you trust the folder, and a
  configuration file added, changed or removed since asks again, in the
  working directory, the project root and every directory between them.
- Deny rules win over every approval; ask rules win over standing approvals;
  an approval binds to the exact call.
- Runs with nobody to ask hold a call that needs a person: `ask` exits with
  code 20, `server serve` answers `409`, a background agent waits as
  `awaiting_approval`; `zavora-cli approvals` decides from any process.
- Secrets in tool results are redacted before the model sees them.
- A kill switch stops every tool and model call in the process.

### Added

- Every tool call passes ADK-Rust's governed tool path. The worker runs as
  ADK-Rust's harness agent at the root of Zavora's runner, with the harness's
  `read_file`, `write_file`,
  `edit_file`, `apply_patch`, `glob`, `grep` and `bash` in place of Zavora's
  file and shell tools. Specialists, configured subagents, `time_agent`,
  `memory_agent` and `plan_work` are harness delegates whose calls are governed
  under their own names. See `docs/GOVERNED_CORE.md`.
- Modes: `--mode`, `ZAVORA_MODE` and profile `mode` (`read_only`, `plan`, `ask`,
  `auto`). The harness's mode table enforces them for every call, each session's mode is kept in `~/.zavora/modes/`, `Shift+Tab`
  cycles BUILD, PLAN and AUTO, `/mode` accepts `auto` and `read-only`, and an
  approved `exit_plan_mode` switches the session out of PLAN. See
  `docs/MODES.md`.
- Permission rules, `--approve-tool`, `always_allow`, session rules, agent
  `allow_tools`/`deny_tools` and hook matchers accept the harness tool names and
  are enforced on both names; a rule on writes or edits also covers
  `apply_patch`.
- Standing approvals: `always_allow` from your configuration
  becomes read-only standing rules, ahead of rules you grant with `A`, `T`,
  `/allow` or `/permissions allow`, kept in `~/.zavora/rules/`. `/permissions`
  lists, grants, denies and revokes them. One prompter answers held calls on
  every surface; the approval card adds `A` (remember) and `E` (edit the
  arguments), and `exit_plan_mode` shows the whole plan. `/mode` works in the
  classic chat; delegated tasks, subagents and durable workers start in the
  session's mode; `tool_confirmation_mode = "always"` asks before every call;
  old tool names in configuration print a deprecation note.
- OS sandbox for the shell (Seatbelt on macOS, bubblewrap on
  Linux, a partial restricted token on Windows): the workspace writable,
  Zavora's protected paths (`.zavora/`, `.agents/`, `.mcp.json`, `.opencode/`,
  `.gemini/`, `.grok/`, `.kiro/`, `GEMINI.md`, `AGENTS.override.md`,
  `CLAUDE.local.md`) and the harness's read-only, and on macOS not creatable
  when missing; no network unless allowed. An edit of a protected path asks whatever
  the case of its name, by Unicode case folding (`.Agents/` is `.agents/` on a case-insensitive volume) and
  when a symlink leads to it. Sandboxed commands run without asking in
  BUILD (on Linux once the project has every top-level protected path, which
  `/sandbox` and `doctor` name; until then every command asks) and run read-only in PLAN; 2.1's read-only
  command list no longer applies. Without a working sandbox the worker has no `bash` unless
  `--no-sandbox` or `[sandbox] enabled = false`. A retry on the host has its own
  approval card and is never answered by `--always-approve` alone
  (`--allow-unsandboxed` for headless runs). Profile `[sandbox]` (tighten-only
  for projects), `--add-dir`, `--allow-host`, `/sandbox` and a `doctor` line.
  Edits to `~/.zavora` and to the search index (`.zavora/rag/`) are refused,
  and edits to a project's instructions, skills, agent, MCP and plugin configuration ask; `rag_search`
  runs in every mode, as a read-only tool. Repository hooks run inside the sandbox; your own hooks on
  the host. See `docs/SANDBOX.md`.
- Held calls: a headless `ask` holds a call that needs approval
  instead of refusing it, lists it in `text`, `json` and `stream-json` output
  (`pending_approvals`; `json` writes that one document) and exits with code
  20. `zavora-cli approvals list|approve|deny|resume` decides and continues the
  run from any process, and the commands the run prints name its
  `--session-id` when it is not the default; held calls and decisions persist
  in `~/.zavora/approvals.db`, kept per project (the git root of the working
  directory, or the directory): a call is listed, decided and resumed only from
  its project and never stops a run in another project with the same session
  id, `default-session` included, and listings name the project. Each held
  call records the directory it was held in, where its relative paths
  resolve: listings show it and the files a file tool acts on, and `approvals
  resume`, or a new `ask` of the session, from another directory of the
  project exits with code 42 naming the directory, before any model call. A
  project moved while it holds calls is reported by `approvals list`. A call
  held by an earlier 2.2.0 build, before the project was part of the key, is
  held again under the project by `approvals resume` (exit code 20, no model
  call). The files a session read are kept in `~/.zavora/read-records.db`, by
  their path in the project, so an approved `edit_file` runs in the process
  that resumes it and a read in a subdirectory never licenses an edit of the
  same name elsewhere; an approved call that does
  not complete when resumed (a file changed since it was read, or its path
  became a link out of the workspace) fails the resume with exit code 12,
  naming the call, and uses up its approval. `approvals resume` without `--mode` continues in the mode the run held
  its calls in, so an approved `exit_plan_mode` from a `--mode plan` run
  leaves PLAN and says which mode the session is in.
- Held calls on `server serve`: a run that holds calls answers
  `409` with `status: "approval_required"`, the session id and
  `pending_approvals` (each with an `id`, the SHA-256 of its fingerprint).
  `GET /v1/approvals`, `POST /v1/approvals/{id}/approve` and `/deny`, and
  `POST /v1/sessions/{id}/resume` list, decide and continue the run, deciding
  through the same store as `zavora-cli approvals`. Decisions are scoped to the
  session they name and the server's project, and a call resumes only on a
  server working in the directory it was held in (`400` naming the directory
  otherwise); listed calls carry `directory` and `paths`. The decision
  endpoints need `ZAVORA_SERVER_AUTH_TOKEN`,
  and without it the `409` names the `zavora-cli --session-id S approvals`
  command instead. A resumed approved call that does not complete answers
  `422`.
- Background agents wait for approval: a worker started by
  `agents spawn`, `/spawn` or `spawn_agent` holds a call that needs approval
  instead of refusing it. The run waits as `awaiting_approval` with
  `pending_approvals` (secrets redacted, the approval reviewer's note
  included), shown by `agents status`, `agents runs`, `agents events`, `/runs`,
  `/permissions` and the `list_agent_runs`, `agent_run_status` and `wait_agent`
  tools; `agents wait` and `wait_agent` return at once. A person decides with
  `zavora-cli approvals list|approve|deny --run RUN` or `/runs decide RUN` (the
  approval card, one call at a time); `agents resume RUN` continues the same
  session, agent, worktree, mode and model routes, and the Workspace resumes
  the run once every call is decided; an approved call that does not complete
  when resumed marks the run `failed`. A run's calls are held under its
  project, which listings and the approval card name, with the directory each
  call was held in and the files it acts on. No tool decides or
  resumes a held call;
  `agents cancel` clears a waiting run's held calls. `agents retry` still
  starts a run over.
- `mcp serve` on the governed path: each MCP session gets a
  harness worker with the harness's file tools, the sandboxed `bash`, the
  session's mode, standing rules, permission rules, protected paths and folder
  trust. A call that needs approval is asked through MCP elicitation
  (`elicitation/create`) when the client supports it, and otherwise held, with
  the `zavora-cli approvals approve` command in the tool error. `mcp serve`
  uses its own session unless `--session-id` names one.
- A session that holds calls survives the process: with the
  default `memory` session backend it is copied to
  `~/.zavora/held-sessions/<project>.db` when a run stops with held calls; the
  session is removed once none is left, and the file once it keeps none, so `approvals resume`, the next `ask` of the
  session and a restarted `server serve` continue the stored history instead
  of an empty conversation. With `--session-backend sqlite` the configured
  database keeps it. `approvals resume` and `POST /v1/sessions/{id}/resume`
  refuse a session with nothing to resume (exit code 11, HTTP `404`, naming no
  file on the server) before any model call. CI runs the process-level tests on Linux with bubblewrap
  (`integration`).
- Each run decides whether it holds calls (a mark on its run configuration)
  instead of a process-wide switch, so one process serves runs that hold beside
  runs that ask. `zavora-cli approvals approve` and `deny` also accept a call's
  `id`.
- `.adk/harness.toml` is listed and fingerprinted by folder trust; its `mode`
  applies only when stricter and its hooks run only in
  a trusted folder. A project profile's `mode` applies only when stricter.
- A persistent project RAG index: `rag ingest`, `rag status`, `rag list`,
  `rag search` and `rag clear`, and the agent's read-only `rag_search` tool over
  the same index. The index is one SQLite file under `.zavora/rag/` (or
  `--rag-store user` / a directory), records its embedder's model and
  dimension and refuses another, re-reads only changed files, and drops files
  removed from an ingested directory. Results carry path and line range and are
  marked `stale` when the file changed since. See `docs/RAG.md`.
- RAG embedders: `lexical` (in process, no key, the default build's default),
  `local` (`BAAI/bge-small-en-v1.5` on ONNX Runtime, cargo feature
  `rag-local`), `openai` and `gemini`, chosen with `--rag-embedder`,
  `ZAVORA_RAG_EMBEDDER` or profile `rag_embedder`. A hosted embedder is used
  only when selected, never because an index names it.

- Approval reviewer (off by default): with `--reviewer`
  (`ZAVORA_REVIEWER`) or `[reviewer] enabled = true`, a small model of the
  worker's provider (`claude-haiku-5-5` for Anthropic; `--reviewer-provider`,
  `--reviewer-model`) answers calls the mode holds before a person is asked:
  approve once (bound to the call, no standing rule), deny with a reason the
  agent reads, or pass to the person, whose card says why. It sees the call with
  secrets redacted and the user's last three messages, never the agent's text or
  tool results. It never answers deny rules, `always_ask` rules, protected
  paths, retries on the host, `exit_plan_mode`, or a command that deletes
  recursively, discards or force-pushes history, uses `sudo` or publishes, or
  hides its program or `rm` operands behind an expansion or glob (matched by
  its words wherever they appear, so no model verdict can approve one; a
  mention in `echo` text or a commit message that nothing runs is not a call,
  and `git rm -r` is not a recursive `rm`). A timeout, a provider error or
  an answer that is not a verdict passes the call on; a run that holds calls
  holds it. It stops for the session after `max_consecutive_denials` (3) or
  `max_denials` (10). `scope.modes`, `scope.calls` and `timeout_secs` narrow it;
  a project may only turn it off or narrow it. Each review is metered into
  `/usage` and the `reviewer.decision` telemetry event; `/status`,
  `/permissions`, `doctor` and `profiles show` report it. See
  `docs/APPROVAL_REVIEWER.md`.

### Security

- Secrets in tool results are redacted before the model and the session see
  them, in every build: provider, AWS, GitHub, Slack, Google and Stripe keys,
  bearer tokens, PEM private keys, credential assignments (`.env`, shell, YAML,
  TOML, JSON, URL query) and connection-string passwords become
  `[REDACTED:<kind>]`. `guardrail_tool_result_mode` (`--guardrail-tool-result-mode`,
  `ZAVORA_GUARDRAIL_TOOL_RESULT_MODE`) chooses `redact` (default), `block`,
  `observe` or `disabled`; a project may only make it stricter. Held-call
  listings, approval cards, the `mcp serve` elicitation, `stream-json` tool
  details, telemetry and logs show secrets redacted, and a write that would store
  a placeholder is refused. See `docs/GUARDRAIL_POLICY.md`.
- Folder trust: a folder's own configuration — `.zavora/config.toml`, project
  agents and their hooks (`.zavora/agents.toml`, `.zavora/agent-selection.toml`,
  Markdown agents in every ecosystem directory), skills, plugins, MCP servers,
  `AGENTS.md`/`CLAUDE.md`/`GEMINI.md` instruction files, teams and language
  servers — loads only after the folder is trusted. Interactive starts list what
  it would activate and ask; headless runs, `server serve` and `mcp serve` never
  ask and skip it, with one line on stderr. `--trust`, `ZAVORA_TRUST_WORKSPACE=1`
  or `trusted_folders` in `~/.zavora/config.toml` trust a folder for a run.
  Decisions are kept per user in `~/.zavora/trust/`, keyed by the canonical
  project root, with a fingerprint of hooks, MCP servers, plugins and language
  servers: a moved project is untrusted and a changed hook or server asks again.
- A trusted project's configuration only tightens safety: `approve_tool`,
  `permission_rules.always_allow`, `api_key`, `ollama_host`, `trusted_folders`,
  MCP `auth_bearer_env`/`oauth`, a looser `tool_confirmation_mode` or guardrail
  mode, `[sandbox] extra_write`, `[sandbox] extra_read` paths outside the
  project, and session, telemetry or retrieval paths outside the project are
  ignored and named on stderr. A project agent cannot loosen
  `tool_confirmation_mode`.

- Profile `permission_rules.always_deny` and `always_ask` (and
  `require_confirm_tool`) are enforced by ADK-Rust's governed tool path
  (`adk_core::authorize_tool_call`) before a tool runs, for the worker,
  specialists, subagents, teams, Ralph, `server serve` and `mcp serve`. This
  replaces Zavora's own deny check. A denied call is
  answered `denied by policy: denied by permission rule '...'`.
- `always_ask` rules are matched on every call, including their `tool:content`
  form, and win over `always_allow`, session trust and `--approve-tool`: only a
  person or `--always-approve` answers them, as an edit of a protected path.
  Runs that hold calls hold them; runs with nobody to ask refuse them.
- MCP tools keep their publisher (`mcp:<server>`), declared effect, annotations,
  timeout and delegation marker through Zavora's renaming.
  Before, an aliased MCP tool reported itself as a built-in, so approvals and
  audit records could not bind to the server that published it.
- The approval reviewer and `--approve-tool` cannot loosen what a person
  decides: the reviewer never receives a recursive delete, `git clean`, a
  discard of uncommitted work, a stash or a branch (`git reset --hard`,
  `git checkout -- .`, `git restore .`, `git stash clear` and `drop`,
  `git branch -D`), a force push, `sudo` or a publish command, wherever in the
  command and however it is spelled or wrapped (`env -u HOME git clean`,
  `\git`, `sh -o errexit -c '...'`), nor a command whose program or `rm`
  operands the shell spells (`$x`, `$(...)`, `${IFS}`, a glob), and
  `--approve-tool` never answers an `always_ask` rule or an edit of a
  protected path. A forced `git checkout` or `git switch`, a forced, moved or
  copied-over branch, `git worktree remove --force`, `git reflog expire`, `git
  gc --prune`, `git update-ref -d` and `git tag -d` go to the person too. Dry
  runs (`git clean -n`, `git push --dry-run`, `npm` or `pnpm publish
  --dry-run`, `cargo publish --dry-run`) reach the reviewer unless another part
  of the command counts; their options are read as the program parses them
  (`git clean -e -n`, `-fdxen`, `--dry-run --no-dry-run` and `npm publish
  --dry-run=false` are not dry runs), and `yarn publish --dry-run` is not
  excepted. `docs/APPROVAL_REVIEWER.md` lists every category.
- An `apply_patch` whose file header is indented (a space, a tab or a no-break
  space) is judged on the file it writes: protected paths are read from the
  patch by the parser `apply_patch` itself uses, so such a patch of
  `.mcp.json`, `.zavora/config.toml`, `.agents/` or `GEMINI.md` asks, in AUTO
  and with `--approve-tool apply_patch` too, and its listing names the file. A
  patch the parser cannot read is refused before anything runs. A path
  starting with `~/` is judged both in the workspace and in your home
  directory.
- An approved held call acts only on the files it was held for: a call held
  in a subdirectory is resumed only from that directory, by `approvals
  resume`, `server serve`, `mcp serve` and background agents alike, so an
  approved write of `notes.md` in `repo/sub` can no longer land on
  `repo/notes.md` when resumed from the root. A denied or undecided call is
  held to its directory the same way.
- A decision answers its held call in every mode. A call the person denied is
  never run, even when the session continues in AUTO, with `--approve-tool`
  naming the tool or `--always-approve`, through `server serve`, `mcp serve` or
  a background agent; the same call made again later in that run is refused,
  and so is the call under another spelling of its path (`./notes.md`,
  `sub/../notes.md`, absolute, a case variant) or, for `bash`, its words
  (D28). A call waiting for a decision runs only on it: `approvals resume` and
  a new `ask` exit 20, the server answers `409`, and every `mcp serve` process
  of the session refuses it, with `--mode auto`, `--approve-tool` or
  `--always-approve` too (D27), whatever the flags. An approval ends with its
  hold, so a leftover one no longer answers a later identical call.
- A deny or ask rule on a path matches every spelling of every path a call
  acts on: as written, with `.` and `..` resolved, absolute, through symlinks
  (a link to a file not yet created included), and case-folded. So
  `always_deny = ["write_file:.env"]` and `/permissions deny write_file:.env`
  refuse `./.env`, `src/../.env`, the absolute path and `.ENV`; a rule on
  `read_file` covers `grep` and `glob` searching that directory; and a path
  rule covers each file of an `apply_patch`, a move's destination included,
  instead of every patch. Shell deny and ask rules match every command of a
  list, pipeline, subshell, group and substitution (`$(...)`, backquotes,
  `<(...)`), and the program a wrapper or `sh -c` runs. Session `/deny` rules
  are matched the same way, beyond the harness's single-spelling match.
- Shell deny and ask rules also read a program `xargs`, `parallel` or `find
  -exec` runs with the arguments it is given (`echo f | xargs rm` against
  `bash:rm *`, D32), a program name in any case (`RM`, `/BIN/RM`, `GIT push`,
  D33), `git` past its global options and an alias set on the line (`git -C .
  -c k=v push`, `git -c alias.p=push p`), the programs `trap`, `arch`, `sudo`,
  `doas` and `busybox` run, and the shell's own spellings `$'rm'`, `${IFS}` and
  `{rm,x}` (D36). A command whose program the shell spells at run time (`$x`,
  `$(...)`, a glob, `eval "$cmd"`, `git $sub`) asks whenever a bash rule with
  content is configured, naming the rules, since no rule can be matched against
  it. PERMISSIONS.md states that bash rules are lexical and that the sandbox is
  the boundary for commands, and that git aliases from git's configuration
  cannot be read.
- A path deny or ask rule also answers a hard link to the file it names
  (`grep notes.txt`, where `notes.txt` is a link to `secrets/key.txt`, under
  `read_file:secrets/*`, D37), a link made after the rule included: the file is
  compared by identity where the rule looks.
- The approval reviewer never answers `git reset --merge` or `--keep`, `git
  checkout -B` or `git switch -C`/`--force-create` over a branch; they go to a
  person like `git reset --hard` and `git branch -f` (D19-e).
- The listing of a held call (`approvals list`, the text a held run prints)
  never cuts a path it acts on: a long list puts each path on a line of its
  own, so the protected destination of a move chain is shown. A path that
  differs from the file on disk only in case is shown with the name on disk,
  not called a link (D41).
- An allow for an exact command (`bash:git status`) answers that command (D38);
  it never did, because the harness reads shell allows only as prefixes. A
  longer command (`git status --short`) still goes to a person.
- An allow answers only what it names. `--approve-tool bash:PREFIX*` (and a
  `bash:` content pattern in `always_allow` or `/permissions allow`) answers
  one simple command of plain words starting with the prefix, as the harness's
  standing rules do: a list, pipeline, substitution, redirection, quote or `$`
  falls through to asking. A path allow — `--approve-tool`, `always_allow`,
  `/permissions allow` or the rule `A` remembers — answers only when the path,
  with `.` and `..` resolved, matches and the file it reaches through symlinks
  is one the pattern names: `write_file:notes.md` no longer answers a write
  through `notes.md`, a link to `src/a.rs` or `.env`, and `write_file:x/*` no
  longer answers a write through a link in `x` that leads out of it (D34), a
  link made after the rule included; the call goes to a person. A standing
  path prefix that is not a directory needs the path inside the workspace
  without `..`; a multi-file patch is answered only by a pattern naming
  `apply_patch` or a standing directory rule covering every file, and a
  `--approve-tool` content pattern (`write_file:x/*`) no longer answers a
  patch, as documented (D35).
- Zavora's configuration names (`.zavora/`, `.agents/`, `.mcp.json`,
  `GEMINI.md`, and the rest of `docs/SANDBOX.md`'s list) are protected from the
  file tools in every directory of the workspace, not only at its root: Zavora
  reads them from the directory it starts in. Edits of a subdirectory's
  `.zavora/` ask, and its `.zavora/rag/` is refused.
- The sandbox no longer refuses commands that write Zavora's configuration
  names, at the root or below it, so `git checkout`, `git pull`, `git stash
  pop` and `tar -x` work on repositories that track a `GEMINI.md`, `.mcp.json`
  or `.agents/` (D29): folder trust decides what a run loads. It keeps the
  root's `.zavora/` and the harness's names read-only, and on macOS a command
  that writes one is stopped (`Killed: 9`, exit 137) instead of reporting
  success with files missing.
- Folder trust fingerprints every configuration file a run loads, not only
  hooks, MCP servers, plugins and language servers: instruction files and the
  files they import, skills, agents, teams, plugins and `.zavora/*.toml`, in
  the working directory, the project root and every directory between them.
  A file added, changed or removed since — by `git`, a sandboxed command, an
  edit you approved — is not loaded silently (D31): the interactive prompt
  lists each file under Added, Changed and Removed; a headless run that would
  use the model exits with code 42, naming them; commands that only report go
  on without the project's configuration. A run in a subdirectory of a trusted
  project fingerprints the subdirectory's own configuration under the same
  record. During a run, a change stops further project configuration loading.
  An approved `capability_enable` no longer refreshes the record; `mcp add`,
  `remove`, `enable` and `disable` refresh only the file they wrote. Records
  from before 2.2 list no files, so each trusted folder asks once.
- `todo_list` ids are plain names (`[A-Za-z0-9_-]`, 1 to 64 characters), and
  a todo store or todo that is a link is not followed: an id such as
  `../../.mcp` or an absolute path wrote, read or deleted `.json` files
  anywhere (D30).
- Other paths built from model, client or project text are confined the same
  way: `plugins update` and `skills update` touch only copies inside the
  install directory with a plain name (the state file can come from a
  repository); the `lsp` tool reads only workspace files, and `read_file`
  deny rules apply to it; `rag ingest` with no paths does not re-read paths
  outside the project that the index lists, and names them; `/export` names
  its default file after the session id with path characters replaced; MCP
  OAuth token files need a plain server name; an agent run's log is written
  only under `.zavora/agent-runs/`, whatever the run store records. None of
  them writes through a link.
- A trusted project's `[sandbox] extra_read` may name only paths inside the
  project; a path outside it (`~/`, absolute, `..`, or a link that leads out)
  is ignored and named, so a cloned repository cannot grant reads of your
  other files.
- `serde_json` 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650). `cargo audit`
  ignores RUSTSEC-2026-0543 (`chrono`, unmaintained, no fixed release) and
  RUSTSEC-2024-0449 (`unsafe-libyaml` through `serde_yaml` 0.9, no fixed
  release), each with its reason in `.cargo/audit.toml`.
- The bundled office servers link only `zip` 9: `docx-mcp-server` 3.0.0,
  `slides-mcp-server` 0.2.0 and `excel-mcp-server` 0.3.0 replace the releases
  on `zip` 2 and 8, so `cargo audit` no longer ignores the eight `zip`
  advisories (RUSTSEC-2026-0367, -0368, -0369, -0429, -0545, -0546, -0547,
  -0548).
- Kill switch: `/freeze [reason]` and `/unfreeze` in the Workspace and classic
  chat, and `POST /v1/admin/freeze` / `POST /v1/admin/unfreeze` on
  `server serve`, stop every tool call and model call in the process through
  ADK-Rust's `GovernanceControl`. A frozen server answers `/v1/ask` with `503`.

- Shell commands no longer skip approval by a name allowlist: 2.1's let
  `awk -f`, `awk 'BEGIN{system(...)}'`, `sort -o`, `uniq`/`xxd` output files,
  `git config`, `git branch` and `git diff --output` run without approval,
  including in headless runs, and let `cat` read files outside the workspace.
  Commands now run in the OS sandbox, which keeps writes inside the workspace
  and denies the network and reads of your other files.
- `mcp serve` discards `approved` and `allow_dangerous` arguments from the MCP
  client, and no tool takes an approval argument any more (`execute_bash`'s
  `approved`/`allow_dangerous` and `capability_enable`'s `approved` are gone).
- Profile `permission_rules.always_deny` is enforced on every call, including
  the shell (each command of a list or pipeline), and wins over `--approve-tool`,
  session trust, and `--always-approve`. A deny pattern naming a tool removes it.
- PLAN and READ-ONLY refuse edits, commands outside the sandbox and tools with
  effects on the governed path, for every agent, instead of only asking the
  model not to.
- `server serve` holds tool calls that need approval instead of waiting for an
  answer on its own terminal, which left HTTP requests hanging.
- `mcp serve` asks the client's user through elicitation and runs a call only
  on an accepted `approve: true`.
- Specialists, configured subagents and team members use the harness's file
  and shell tools under the session's mode, the OS sandbox, the permission
  rules, protected paths and secret redaction, instead of Zavora's own tools on
  the host behind a read-only command list. Their edits and commands ask in
  BUILD and AUTO and are refused in PLAN and READ-ONLY, and their `bash` never
  retries on the host. A team runs under a harness of its own, so members'
  calls are decided like the worker's and answered by the same prompter.

### Fixed

- A `.zavora/` folder Zavora creates gets a `.gitignore` of `*`, so `git add
  -A` no longer commits `memory.db`, telemetry and other state (D42). An
  existing `.zavora/` and the project's own `.gitignore` are not changed.
- `.env.example`, `.env.sample` and `.env.template` are read, searched and
  edited like other files; `.env` and every other `.env.*` file are still
  refused (D43).
- `grep` with no path, or a path naming a folder called `build`, `dist`,
  `target`, `node_modules`, `.venv` or `.git`, returned no matches and no
  error, because adk-devtools' `grep` skips those names even where the search
  starts; the call is now refused with what to do instead (D45).
- After `approvals resume` approves a held plan, the next `--session-id S ask`
  continues the conversation the plan was made in; with the default memory
  session backend it started with no history.
- `agents resume` of a run with a call still undecided exits with code 20, as
  `approvals resume` does, with a hint naming `--run` and `agents resume`,
  instead of 42 and the generic input hint.
- RAG works end to end: `rag ingest` wrote into an in-memory store that was gone
  when the process exited, and the agent's RAG tool searched a second, empty
  in-memory store, so ingested documents were never found.
- Coding requests keep their tools: the worker no longer chooses tools from
  keywords in the request ("fix the failing test" lost the file and shell
  tools). Built-in specialists always keep the core
  built-ins and add the tools of their category.
- MCP tools can be approved in headless runs: `--always-approve` covers them, and
  `--approve-tool mcp:<server>:<tool>` matches the name the error prints.
- `agents spawn` starts its worker with `--config-path`; a worker that exits
  without a result now marks its run `failed`.
- A background agent whose worker records its result while another process
  reads the run (`agents wait`, `agents status`) stays `completed` instead of
  being marked "exited without reporting a result".
- `RUST_LOG=debug` and `RUST_LOG=trace` no longer stall model requests over
  HTTP/2. Logs go to stderr in every output format, and errors are printed once.
- `zavora-cli setup` without a terminal exits with guidance instead of repeating
  its menu forever.
- Cancelling a turn with `Esc` records the cancellation, so the next request is
  not answered by resuming the cancelled work.
- `tool_confirmation_mode = "never"` starts sessions in AUTO, where edits run
  without asking, as documented; egress and MCP tools still ask.
- `T` in classic chat remembers its rule for the session.
- `capability_enable` runs once its call is approved.
- The classic banner and team receipts report ADK-Rust 3.0.0.
- `/v1/ask` through a server in another directory of the project than the one a
  session's call was held in answers `400` naming it, like the resume, and
  changes nothing; before, it answered `200` "No textual response", dropped the
  prompt and the session's kept copy and read records. A run that fails before
  answering reports the failure instead of "No textual response".
- A new `ask` from another directory while a call waits for a decision exits
  `42` naming the directory, as for a decided call, and the hint after it says
  to run from that directory. `mcp serve` labels the refusal `tool.forbidden`,
  and `approvals approve` and `deny` of an `mcp serve` call name the directory
  the client calls again through.
- `approvals list` reports calls held while the project was at another path
  only in the moved project, and a call held in a renamed subdirectory with a
  note that does not contradict the listing.
- `approvals approve`, `deny` and a refused `approvals resume` create nothing
  in the working directory.
- The background-agent depth and active-children limits are input errors (exit
  `42`) saying how to free a slot or raise the limit, not internal errors.

### Changed

- `adk-harness`, `adk-devtools`, `adk-sandbox` with its native enforcers and
  rmcp elicitation are always built. `--no-default-features` builds without
  semantic search, the bundled office MCP servers and RAG.
- `--always-approve` answers every call that needs approval instead of trusting
  every tool for the process: deny rules, PLAN and READ-ONLY still refuse, the
  sandbox stays on, and a retry on the host also needs `--allow-unsandboxed`.
- Whether a person can be asked is decided per surface: automation commands,
  `server serve` and `mcp serve` never wait on stdin; there is no process-wide
  headless switch, session trust map or trusted-tool list any more.
- `pre_tool` hooks run inside the harness's policy for every tool and agent;
  `post_tool` hooks run after the harness's file and shell tools only. A hook
  matcher `mcp:server:*` also matches the tools' provider-safe aliases.
- Imported agent definitions map `Read`, `Write`, `Edit` and `Bash` to
  `read_file`, `write_file`, `edit_file` and `bash`.
- A tool named like a harness tool is renamed `zavora_<name>` for every agent:
  Zavora's `web_fetch` becomes `zavora_web_fetch`, and an MCP tool that
  `tool_aliases` names `grep` becomes `zavora_grep`. Rules naming `web_fetch`
  need the new name.
- `/tools` lists the harness's file and shell tools and the session's starting
  mode instead of per-tool confirmation decisions.
- The first-run setup and `zavora-cli setup` end with how Zavora asks before it
  acts on this machine; `doctor` and `/sandbox` say what to install when no
  sandbox works (bubblewrap on Linux, Git for Windows' `sh` on Windows).
- CI runs the whole suite with bubblewrap on Linux; the `sandbox-linux` job
  requires a working enforcer, the `integration` job runs the process-level
  tests, and the `windows` job builds and tests the restricted-token sandbox.
- rmcp is required at 3.12 or later (the first release with server-side
  elicitation); `Cargo.lock` already resolved 3.12.0.
- `--provider`, `ZAVORA_PROVIDER` and the profile's `provider` choose the
  provider for both the worker and the planner. A role's own setting
  (`--worker-provider`, `--planner-provider`, their variables, profile
  `worker_provider`/`planner_provider`) still moves that role alone, the
  command line beats the profile, and with no provider set both roles follow
  the detected credential as before. Previously the planner ignored
  `--provider` and followed key detection, so an Anthropic key with
  `--provider openai` ran the worker on OpenAI and the planner on Anthropic.
- A model set beside a provider stays with it: when a higher layer picks
  another provider, the role runs that provider's default model, so
  `--provider openai` works with the Anthropic profile `setup` writes instead
  of failing on `claude-*` models. An agent that names a provider without a
  model runs on that provider's default.
- `/provider` in chat and the workspace moves the planner too unless a planner
  provider was set on its own; `/planner-provider` moves the planner alone.
- `profiles show` prints each role's provider with the setting that chose it,
  and durable agent workers receive the parent's planner route.
- The prompt limit is 256,000 characters by default and configurable with
  `--max-prompt-chars`, `ZAVORA_MAX_PROMPT_CHARS`, or `max_prompt_chars`
  (`0` removes it). An oversized prompt exits with code 42.
- Every global flag has help text.
- A deny or ask pattern whose content has a `*` before its end (for example
  `fs_read:*.env`) is refused when the configuration loads, with exit code `42`
  and an error naming the rule, instead of being matched by Zavora's own glob.
  See `docs/MIGRATION_GUIDE_v2.2.md` for rewrites.
- `scripts/check_docs.sh` honours `CARGO_TARGET_DIR`, and loads documented
  configuration with `--config-path` so folder trust cannot skip the check.
- Profiles load from `~/.zavora/config.toml`, with the project's
  `.zavora/config.toml` merged over them in a trusted folder; `setup` and the
  first-run wizard write `~/.zavora/config.toml`. `--config-path` still names a
  file used whole.
- `mcp add`, `mcp remove`, `mcp enable`, `mcp disable` and `capability_enable`
  write the project's file only in a trusted folder (refreshing its trust
  fingerprint), and `~/.zavora/config.toml` otherwise.
- Durable agent workers inherit the parent's folder trust instead of always
  receiving the project file through `--config-path`.
- New `zavora-cli trust show|grant|revoke|list`, `--trust`, `/trust`, and a
  folder-trust line in `/status` and `doctor`.
- The `rag` cargo feature is on by default; it adds only `adk-rag`, whose
  OpenAI and Gemini embedders reuse crates already linked. `doctor` reports the
  RAG index instead of the retrieval settings.
- `--approve-tool` no longer answers a call a `require_confirm_tool` or
  `always_ask` rule holds, or an edit of a protected path, on any surface
  (Workspace, chat, `ask`, `workflow`, `agents run`, `teams run`, `ralph`, the
  servers): a person or `--always-approve` answers it.
- A headless run given `--mode` on a session with a recorded mode runs in the
  recorded mode, as before, and now says so on stderr (`warning:` when the
  `--mode` asked for was stricter).
- A new prompt to a session whose calls wait for a decision is not sent to the
  model: `ask` lists the waiting calls and exits with 20, and `/v1/ask`
  answers `409` with an empty `answer`.
- `doctor`, `models`, `profiles`, `telemetry report`, `skills list`,
  `agents list`, `approvals list` and `mcp list` no longer create
  `.zavora/memory.db` or a telemetry file in the working directory.
- `doctor` reports a permission rule other commands refuse as its first
  finding and checks the rest, instead of failing with exit code 42; it and
  `profiles show` print the effective mode (`Mode: BUILD (`ask`), ...`) instead
  of the deprecated `tool_confirmation_mode`, which they name only when it is
  set, and values as configuration
  spells them (`mcp-only`, `redact`, `memory`). Classic `/status` shows the
  mode.
- Mistakes in a command are input errors (exit 42) instead of internal ones:
  `trust grant` of a missing folder, `agents resume` of a run that is not
  waiting or still has undecided calls, an unknown run, `setup` without a
  terminal, and a `server serve` address it cannot use. `server serve --host
  localhost` binds 127.0.0.1, and a refused bind says so before the listening
  line, which is printed once the address is bound.
- Error hints fit the error: a missing key names no other provider's key, an
  input error points at the flag, prompt or setting, and "nothing to resume"
  points at the session id; an approved call that did not complete when resumed
  says to read a changed file again and ask again. Provider names read `OpenAI` and `DeepSeek`.
  Configuration errors name `~/.zavora/config.toml` (and the trusted
  project's file) instead of always `.zavora/config.toml`, and rule errors give
  2.2 tool names as examples.
- `server serve` answers a body that is not the JSON an endpoint takes with
  `400` and `{"error": ...}`, like every other error.
- The bundled office servers are `docx-mcp-server` 3.0.0 (with `zavora-docx`
  0.2.0), `slides-mcp-server` 0.2.0 and `excel-mcp-server` 0.3.0 (with
  `zavora-xlsx` 0.2.0); `mcp-pdf` 3.1.1 is unchanged. Every bundled server
  reports its own crate name and version in `serverInfo`, and `mcp catalog`
  install lines name the versions the binary links.
- The Word, PowerPoint and Excel servers read and write only inside the
  directory Zavora runs in, unless `DOCX_MCP_ROOTS`, `SLIDES_MCP_ALLOWED_DIRS`
  or `EXCEL_MCP_ROOTS` (a `PATH`-style list) names others. Each replaces an
  existing file only when the document was opened from it or last wrote it;
  any other existing file needs `overwrite: true`, and the server asks nothing
  through elicitation. Before, the Word server wrote any path and replaced any
  file.

### Deprecated

- `tool_confirmation_mode` (profile and agent key), `--tool-confirmation-mode`
  and `ZAVORA_TOOL_CONFIRMATION_MODE`: use `mode`, `--mode` and `ZAVORA_MODE`.
  They still choose the starting mode and print one note; they go in 3.0.
- Zavora's 2.1 tool names (`fs_read`, `fs_write`, `file_edit`,
  `execute_bash`) in rules, flags, agent tool lists and hook matchers; they
  work with one note per process and go in 3.0.
- `/agent` (use `/mode auto`), `/allow` (use `T` or `/permissions allow`) and
  `/deny` (use `/permissions deny`); they work with a note and go in 3.0.
- `retrieval_backend`, `retrieval_doc_path`, `retrieval_max_chunks`,
  `retrieval_max_chars`, `retrieval_min_score`, their flags and
  `ZAVORA_RETRIEVAL_*` variables. They still work and print a notice; ingest
  the document with `zavora-cli rag ingest` instead
  (`docs/RAG.md#migrating-from-retrieval_backend`).

### Removed

- Zavora's own approval layer: the approval wrapper around every tool, its
  process-wide trust and headless state, the approval handler for teams,
  `mcp serve`'s server-side approval policy, and the shell's command
  validators and read-only command list. Every call is decided on the
  governed tool path instead.
- Zavora's file and shell tools `fs_read`, `fs_write`, `file_edit`,
  `execute_bash`, `glob` and `grep`, replaced by the harness's; with them
  `execute_bash`'s `approved` and `allow_dangerous` arguments and `fs_write`'s
  `append` and `patch` modes. `capability_enable`'s `approved` argument is gone
  too.
- The `sandbox` cargo feature and its `sandbox_exec` code-execution tool:
  `bash` runs commands in the OS sandbox, which every build includes.
  `cargo install zavora-cli --features sandbox` now fails with an unknown
  feature.

### Documentation

- MODES.md lists the paths whose edits ask in AUTO — the harness's names at
  any depth, Zavora's configuration names at any depth, and CI, scripts and
  Rust build files at the root — and says that `package.json`, `Makefile`,
  `build.rs`, `pyproject.toml` and `.gitmodules` are ordinary edits (D44).
  `--always-approve` and `--approve-tool` help says neither answers a call
  already held; SANDBOX.md says what an `--add-dir` directory's configuration
  names are protected by (D39).
- Added `docs/SAFETY_CHANGES_2.2.md` (what changed for 2.1 users),
  `docs/GOVERNED_CORE.md` (how every tool call is decided, tool names before
  and after) and `docs/MODES.md` (modes, standing approvals); PERMISSIONS,
  SANDBOX, TEAMS, SUBAGENTS, HEADLESS, SERVER_MODE, MCP_TOOLSET_MANAGER, TUI,
  REFERENCE, SECURITY_HARDENING, FOLDER_TRUST, DISTRIBUTION (runtime
  requirements per OS), the capability matrix, README, QUICKSTART and the
  migration guide describe the governed tool path.
- `scripts/check_docs.sh` also fails when a document names a removed tool,
  flag or argument outside the migration, safety-changes and reference
  documents.
- Added `docs/RAG.md` (commands, which files are indexed, embedders, store
  locations and folder trust, the agent tool, what leaves the machine, limits,
  migrating from `retrieval_backend`); README, QUICKSTART, REFERENCE and
  FOLDER_TRUST cover the RAG commands and settings, and
  `docs/RETRIEVAL_ABSTRACTION.md` is marked deprecated.
- Added `docs/PERMISSIONS.md` (approval evaluation order) and `docs/REFERENCE.md`
  (every command, flag, environment variable, configuration key, slash command,
  and exit code).
- Updated README, QUICKSTART, HEADLESS, TUI, SUBAGENTS, MCP, server, security,
  operator, teams, and capability-matrix documents for the behaviour above and
  for ADK-Rust 3.0 from crates.io.
- Added `docs/KILL_SWITCH.md` and `docs/MIGRATION_GUIDE_v2.2.md` (permission
  rule patterns, ask rules); `docs/PERMISSIONS.md` describes the governed tool
  path and which patterns deny and ask rules accept.
- Added `docs/FOLDER_TRUST.md`; the migration guide covers the trust prompt,
  where settings now live, and pre-trusting folders in CI.
- `docs/TEAMS.md` names a harness limit: in a headless `teams run`, after one
  refused call, the turn's later calls that need a person are refused with
  "the person denied the remaining calls of this turn" though no person was
  asked.
- Added `docs/APPROVAL_REVIEWER.md` (turning it on, who answers what, what it
  sees, what it can never approve, failure behaviour, cost, its instruction,
  limits); PERMISSIONS (governed evaluation order), MODES, GOVERNED_CORE,
  SECURITY_HARDENING, REFERENCE, HEADLESS, SERVER_MODE, TUI and the migration
  guide describe it.

### Known issues

- **A git command that rewrites a protected file at the project root is killed
  (macOS).** `git checkout`, `switch`, `merge --ff-only` and `reset --hard` run
  by the agent stop with `Killed: 9` when they would rewrite `AGENTS.md`,
  `CLAUDE.md`, `.claude/`, `.cargo/` or `.zavora/config.toml`. HEAD does not
  move, the writable files are already switched, and `.git/index.lock` stays
  behind; delete it (`rm .git/index.lock`) and run the command yourself.
- **Folder trust reads a loaded file twice.** The digest check and the loader
  read a file up to 500 ms apart, so a process rewriting a trusted instruction
  file at the moment a run starts can have its text loaded without a trust
  prompt. Do not start a run in a project another process is writing
  instruction files in.
- `/undo` restores nothing and compaction no longer removes repeated file
  reads: the harness file tools do not record file history.
- `skills install` and `skills uninstall` do not refresh the folder's trust
  record, so the next run asks again; `mcp add` does refresh it.
- A malformed project `plugins.toml` exits 70 with an internal-error message
  instead of exit 42 naming the file.
- A run started in a subdirectory does not load the project root's
  `.zavora/config.toml`, so its deny rules and MCP servers do not apply there.

## [2.1.0] — 2026-08-25

### Added

- A governed frontier subagent supervisor built on ADK-Rust 2.1, with user-defined
  agents, bounded parallel execution, team specifications, shared objectives,
  handoffs, cancellation, and inspectable task state.
- Nine embedded standard `SKILL.md` capabilities covering repository development,
  source research, capability audit, DOCX, PPTX, XLSX, PDF, email operations, and
  device management. Skills are available to every configured model provider.
- Essential artifact servers linked into the default binary for DOCX, slides,
  spreadsheets, and PDFs, plus discoverable computer-use and device-management
  companions in release archives.
- Consistent `/agents`, `/teams`, `/skills`, `/mcp`, `/essentials`, `/inspect`, and
  `/capabilities` interaction surfaces across the TUI and classic shell.
- Release payload construction for pinned computer-use 7.1.0 and device-management
  1.7.0 companions on all four supported macOS and Linux targets.

### Changed

- Upgraded the runtime to ADK-Rust 2.1.0 and the bundled worksheet server to
  `excel-mcp-server` 0.2.2 with MCP 2026 discovery and legacy initialization.
- The default agent receives a concise live capability summary and can delegate
  bounded work through the same governed tool and telemetry plane.
- Capability reporting distinguishes bundled, installed, configured, connected,
  and authorized states instead of treating catalog availability as readiness.
- Documentation and release checks now cover essential artifacts, teams,
  subagents, companion payloads, and clean registry-only installation.

### Fixed

- Office and device capabilities no longer advertise missing scripts or catalog
  recipes as usable runtime tools.
- TUI command coverage, capability details, and diagnostics now share the same
  runtime inventory used by headless and classic modes.

## [2.0.0] — 2026-08-16

### Added

- Capability enablement the agent can drive: `capability_status` reports, per capability, its risk, specialist agent, and whether each MCP server is installed and configured; `capability_enable` installs and configures behind an approval that names the exact install commands. The model supplies only a capability id validated against the built-in set, every install command comes from the curated catalogue, and installs run as an argument vector rather than through a shell.
- Complete MCP server catalogue: every server a capability names now has an entry, so each capability can actually be provisioned. Four capabilities previously named only servers that did not exist.
- Mid-session capability activation: because a sealed tool surface is one-shot, enabling marks it stale and the workspace re-resolves and rebuilds between turns, reporting how many servers answered rather than assuming.
- Terminal-aware keyboard action registry: every chord is declared once with its description, category, and footer priority, and bindings adapt to what the host terminal actually delivers. Footer hints and `/keys` are generated from the same table the key handler dispatches through, so neither can name a chord that is unbound or undeliverable.
- Response-level and line-level transcript navigation, a configurable mouse-wheel step (`/mouse speed`), and `/keys`.
- Retained full-screen Ratatui workspace with responsive conversation and activity layouts, a multiline Unicode-aware composer, BUILD/PLAN mode, keyboard overlay, in-place tool approvals, and automatic bottom-following output.
- Terminal-native Markdown presentation with headings, emphasis, inline code, fenced code surfaces, and lightweight Rust syntax treatment.
- Tool activity correlation by provider call ID so parallel calls with the same tool name remain distinct.
- Versioned automation surface (`--output-format text|json|stream-json`) with clean stdout, repeatable `--file` inputs, automatic piped stdin, and stable exit codes. See `docs/HEADLESS.md`.
- Cross-CLI plugin system normalizing Zavora, Codex, Claude, Gemini, Grok, and OpenCode packages, with `plugins list|validate|install|doctor` and namespaced skill, agent, command, and MCP contribution.
- Portable skills at `.agents/skills/<name>/SKILL.md` with install, link, update, enable, disable, and uninstall, injected through ADK-Rust's plugin runtime for every provider.
- Live capability model with five categories and MCP recipes, reporting `configured`, `connected`, and `authorized` separately (`capabilities list|search|info`).
- Comment-preserving MCP configuration via `mcp catalog`, `mcp add`, and `mcp remove`, plus `mcp protocol --json` reporting remaining transport and authorization gates.
- Project instruction discovery for the `AGENTS.md`, `GEMINI.md`, and `CLAUDE.md` families with scope resolution and `AGENTS.override.md` precedence (`instructions list|show`).
- Five specialist subagents — `artifact_agent`, `developer_agent`, `research_agent`, `operations_agent`, `reviewer_agent`.
- Single tool-surface enforcement point: tools are classified as read-only, mutating, or network-egress, then filtered and wrapped once. The sealed surface cannot be extended afterwards.
- Lifecycle hooks now run: a `pre_tool` hook exiting with code 2 blocks the call, and `post_tool` hooks observe the result.
- Multi-strategy automatic compaction — stale-tool-result elision and file-read deduplication first, LLM summarization as fallback, bounded repeat as escalation — in both the workspace and the classic shell.
- `doctor` reports the external binaries the enabled features require, including `rg` and language servers.
- Release gates as executable scripts: `scripts/check_clean_clone.sh`, `scripts/check_wiring.sh`, and `scripts/check_docs.sh`, all wired into `make ci`.

### Changed

- Interactive TTY chat now opens the full-screen workspace; redirected, dumb-terminal, and `ZAVORA_CLASSIC=1` sessions retain the line-oriented interface.
- Console tracing is suppressed while the alternate-screen renderer owns the terminal, while structured OTLP telemetry remains available.
- TUI text follows the terminal foreground/background instead of assuming a dark theme.
- Migrated the complete runtime to ADK-Rust 2.0 and `rmcp` 3.1.
- Stdio MCP tool discovery prefers the `2026-07-28` `server/discover` lifecycle and falls back to `2025-11-25` for compliant legacy servers, and now retries with bounded exponential backoff.
- ADK-Rust dependencies are consumed from crates.io, so a clean checkout builds with no sibling repositories. Use `make local-adk` for local ADK development.
- Rust MSRV is now 1.95 and the crate uses the Rust 2024 edition. The toolchain is pinned by `rust-toolchain.toml`.
- The workspace transcript and prompt history are bounded, with a single visible marker recording any elision, and each message renders once per revision rather than once per frame.

### Fixed

- Scroll position is anchored to the conversation rather than to the newest line. Counting back from the end meant a view scrolled away from the tail drifted at exactly the rate output streamed in, carrying earlier output out of reach.
- The visible transcript window is sliced in `usize` space instead of relying on `Paragraph::scroll`, whose `u16` offset made the top of a session past 65535 rendered rows unreachable.
- The scroll indicator moved to the bottom border: as a top-edge title it consumed a content row whenever the view detached, so a one-line scroll moved the view two lines.
- The mouse wheel is claimed by the workspace. Left to the terminal in the alternate screen it scrolls the terminal's own buffer, displacing the drawn frame so subsequent diffed redraws land at the wrong row and interleave old and new text.
- `Ctrl+L` repaints the screen; clearing the conversation now takes a second press. The conventional reflex for a corrupted screen previously destroyed the transcript.
- The terminal is handed back on a panic and on a signal, not only on exit. A killed process previously left mouse reporting enabled, so every pointer movement printed escape sequences into the shell.
- The welcome screen starts at the top of the transcript pane instead of floating in its middle.
- Specialist agents are called as `AgentTool`s rather than reached through `transfer_to_agent`, which handed over the turn and left an unpaired function call that the OpenAI Responses API rejects.

- Input and output guardrails remain active in retained TUI sessions, including buffered output for block and redact modes.
- Raw mode and the alternate screen are restored when terminal initialization fails.
- Read-only shell auto-approval no longer discloses secrets: `env` and `printenv` were removed from the allowlist, and every path argument is checked against the same containment policy `fs_read` applies.
- A shell command that times out or is cancelled is killed along with its process group, and a timed-out command is never retried.
- The shell tool no longer uses a login shell, which had re-sourced profile files and undone the PATH and `LD_PRELOAD` protections the validators enforce.
- Browser tools and `web_fetch` can no longer bypass confirmation and allow/deny policy.
- Model-supplied `approved` and `allow_dangerous` arguments are stripped before the enforcement decision.
- The system prompt no longer advertises `file_search_agent`, `sequential_agent`, or `quality_agent`, none of which was registered. The `/orchestrate` command and its placeholder agents were removed rather than shipped as no-ops.
- A malformed skill, plugin, or agent manifest is reported on every surface instead of being presented as an empty capability set.
- An unreachable MCP server is reported on the active surface rather than only in a log sink.
- OAuth authorization now includes and verifies a `state` parameter, and the filesystem token fallback is written owner-only.
- The HTTP server refuses a non-loopback bind without an authentication token, compares bearer tokens in constant time, and withholds workspace detail from unauthenticated health callers.
- Closed six RUSTSEC advisories (quinn-proto, rustls-webpki ×3, time, crossbeam-epoch) and replaced a yanked transitive dependency.

## [2.0.0-dev] — 2026-07-14

### Added

- Independent worker and planner provider/model roles across CLI flags, environment variables, profiles, and interactive commands.
- OpenAI-first model catalog with the available 1M and 10M shared daily pools, role guidance, and retired-model filtering.
- Bounded `plan_work` agent tool: a strong planning agent can advise the worker for complex work without receiving mutation tools.
- `/models`, `/worker`, `/planner`, and `/planner-provider` chat commands plus the `zavora-cli models` catalog command.
- OS credential-vault storage for setup API keys.
- Unicode-safe previews and truncation for streamed content, hook output, compaction, web fetches, and tool confirmations.
- Kiro requirements, design, and implementation task specification in `.kiro/specs/v2-upgrade`.

### Changed

- Migrated the complete runtime to ADK-Rust 2.0 and `rmcp` 3.1.
- Stdio MCP tool discovery prefers the `2026-07-28` `server/discover`
  lifecycle and falls back to `2025-11-25` for compliant legacy servers.
- OpenAI is now the default provider. Routine work defaults to `gpt-5.4-mini-2026-03-17`; planning defaults to `gpt-5.6-sol` with four calls per process.
- OpenAI now uses the ADK-Rust v2 Responses API client.
- Ralph now shares the v2 worker, planner, session, and tool runtime instead of pulling a duplicate ADK 0.5 dependency graph.
- Replaced the large startup wordmark and model-generated greeting with a compact workspace, session, and model-routing surface.
- Provider/model changes preserve the session and can update worker and planner independently.
- Setup no longer creates a sample skill in every working directory.
- Rust MSRV is now 1.95 and the crate uses the Rust 2024 edition. The
  toolchain is pinned by `rust-toolchain.toml`.

### Fixed

- Setup credentials are now read by the runtime and are no longer written in plaintext TOML.
- Removed an obsolete OpenAI role-repair callback that conflicted with the v2 model pipeline.
- Agent instructions no longer direct the model to stage every file, commit, or push without an explicit developer request.
- MCP client/server content conversion now follows the current `ContentBlock` API.
- ANSI styling is omitted for `NO_COLOR`, dumb terminals, and redirected output.

## [1.2.0] — 2026-04-05

### Added

- **adk-skill** — auto-discovers `.skills/`, `.claude/skills/`, `~/.zavora/skills/`; `zavora skills list` CLI; tested with 17 Anthropic skills
- **adk-memory** — SQLite FTS5 semantic memory via `SqliteMemoryService`; shared singleton for Runner + chat commands; `/memory recall` (empty = list all), `/memory remember`, `/memory forget`
- **adk-telemetry** — composable OTLP layer via `build_otlp_layer()` + console tracing on same subscriber; `shutdown_telemetry()` on exit
- **adk-guardrail** — `PiiRedactor` (emails, phones, SSNs, credit cards) + `ContentFilter` (blocked keywords); redact mode chains PII then custom terms
- **File history** — snapshots files before `fs_write` and `file_edit` (direct hooks); max 20 per file; `/undo` command restores last modified file
- **adk-browser** — 40+ browser automation tools via WebDriver (feature: `browser`); lazy headless session; cleanup on chat exit
- **adk-sandbox** — sandboxed code execution via ProcessBackend (feature: `sandbox`); Python, Node.js, Rust
- **adk-rag** — RAG pipeline with InMemoryVectorStore + bag-of-words embedding (feature: `rag`); `zavora rag ingest <path>` CLI; RecursiveChunker (512/100)

### Changed

- Memory: single `OnceLock` singleton initialized in `main.rs`, shared by Runner (`.memory_service()`) and chat/tool commands — replaces hand-rolled JSON
- Guardrail: `adk-guardrail` PiiRedactor + ContentFilter replaces hand-rolled regex
- Runner: `with_auto_skills_mut()` (borrow-safe) for skill injection
- Telemetry: `build_otlp_layer()` composes with existing subscriber (no takeover)
- Orchestrator: async memory API instead of direct JSON I/O
- Architecture: memory singleton wired into Runner, browser cleanup on exit, removed unused adk-plugin dep

### Previous

- **file_edit** tool — surgical `old_string → new_string` text replacement with unified diff output, closest-match hints on miss, line-ending preservation
- **glob** tool — gitignore-aware file pattern search via `ignore` crate, structured output with truncation
- **grep** tool — ripgrep wrapper with output modes (content/files_with_matches/count), context lines, pagination, `grep -rn` fallback
- **web_fetch** tool — HTTP fetch with HTML→markdown conversion, domain blocklist (SSRF protection), JSON pretty-print (feature-gated: `web-fetch`)
- **lsp** tool — Language Server Protocol integration with 9 operations (goToDefinition, findReferences, hover, documentSymbol, workspaceSymbol, goToImplementation, prepareCallHierarchy, incomingCalls, outgoingCalls), lazy server lifecycle, 7 language support (feature-gated: `lsp`)
- **MCP server mode** — `zavora mcp serve` exposes all built-in tools as an MCP server over stdio via `rmcp`
- **MCP stdio client** — connect to local MCP servers via stdio transport (`command`/`args`/`env` config), alongside existing HTTP
- **Layered permission system** — `PermissionRules` with `always_allow`/`always_deny`/`always_ask` glob patterns, content-aware matching (`execute_bash:git status*`), `/allow` and `/deny` slash commands
- **Bash security pipeline** — 20 validation checks replacing flat denied-patterns: command substitution, shell metacharacters, dangerous variables, unicode whitespace, brace expansion, proc/environ access, IFS injection, Zsh dangerous commands, and more
- **Parallel tool execution** — `ToolExecutionStrategy::Auto` runs read-only tools concurrently via ADK ergonomics
- **Fork sub-agents** — `fork_sub_agent()` with fresh session, 5-minute timeout, optional file context, automatic session cleanup
- **Multi-strategy compaction** — snip (remove stale/large/duplicate tool results without LLM), auto mode (snip first → summary fallback), file-read dedup
- **MCP OAuth 2.0** — Authorization Code with PKCE flow, OS keychain token storage via `keyring`, automatic refresh, browser-based authorization (feature-gated: `oauth`)
- **Tool search** — keyword-based tool discovery for large tool sets (auto-enabled when >15 tools); searches names and descriptions, returns matching schemas
- `zavora lsp-init` command to auto-detect and configure language servers

### Changed

- ADK-Rust upgraded from 0.3.2 to 0.5.0 (local path deps for ergonomics fixes)
- Runner uses `Runner::builder()` instead of struct literal (future-proof against new fields)
- Streaming uses `run_str()` instead of `UserId`/`SessionId` newtype conversions
- MCP server uses `SimpleToolContext` instead of 40-line boilerplate
- Tools declare `is_read_only()` and `is_concurrency_safe()` via `FunctionTool` builders
- System prompt updated with tool guidelines for file_edit, glob, grep, web_fetch

## [1.1.3] — 2026-02-15

### Added

- Syntax-highlighted diffs for fs_write confirmations (syntect + similar crates)
  - base16-ocean.dark theme, truecolor RGB backgrounds for added/removed lines
  - Proper unified diff via `similar::TextDiff` with line numbers in gutter
  - Language detection from file extension; graceful fallback to plain text
- Tool result display after execution
  - `execute_bash`: stdout shown directly, stderr in red
  - `fs_write`: `✓ wrote <path>` confirmation on success
- `/usage` diagnostics: events count, raw chars, overhead breakdown, API tokens
- `/agent` chat command: trust all tools for the session with warning prompt
- Comprehensive system prompt with `<system_context>`, `<operational_directives>`,
  `<tone>`, `<coding_standards>`, `<tool_guidelines>`, `<response_format>`, `<rules>`
- `fs_read` display-only mode: shows path but auto-approves (no y/n prompt)
- Tool transparency: actions always visible even when trusted (Q CLI pattern)
- Terminal-width-aware banner and tip boxes (capped at 120 columns)
- Default to chat mode: bare `zavora-cli` enters interactive chat

### Changed

- Context windows updated to factual values from official model cards
  - Model-level lookup (`model_context_window`) with provider fallback
  - GPT-5 family: 400K, Claude Sonnet 4: 1M, DeepSeek: 128K, Groq Scout: 131K
- Context usage now counts FunctionCall args and FunctionResponse payloads
- Added 1500-token overhead estimate for system prompt + tool declarations
- Prompt shows `<1%` instead of `0%` for small utilization values
- System prompt: "don't repeat file contents after tool writes them"

### Fixed

- OpenAI 400 Bad Request on multi-turn: `before_model_callback` restores
  `role: "function"` on FunctionResponse parts (ADK maps all to "model")
- Tool confirmation: injects `"approved": true` into args when user approves
- Context usage was stuck at 0%: only Part::Text was counted, missing all
  FunctionCall/FunctionResponse content

## [1.1.2] — 2026-02-15

### Added

- Streaming markdown renderer using winnow 0.7 + crossterm (replaces line-based renderer)
  - Magenta+bold headings, green code blocks, DarkGrey blockquotes
  - Terminal-width-aware word wrapping with column tracking
- Interactive tool confirmation with file diff preview
  - Shows colored diff (red removals, green additions) for fs_write
  - Shows `$ command` for execute_bash
  - `y` to approve, `n` to deny, `t` to trust tool for the session
- Readline support via rustyline — arrow key history, line editing, Ctrl-C
- 2026 model catalog: GPT-5.3-Codex, Claude Opus 4.6, Gemini 3 Pro, Llama 4

### Changed

- Default OpenAI model: gpt-4.1 (was gpt-4o-mini)
- Default Ollama model: llama4 (was llama3.2)
- Default log level: error (was warn) — no more WARN traces in normal mode
- Context window defaults updated for 2026 models
- Runner event errors no longer crash the session — logged and continued

### Removed

- Old line-based MarkdownRenderer from theme.rs

## [1.1.1] — 2026-02-15

### Fixed

- Context usage now computed from real session events (was always None)
- `/delegate` now runs isolated sub-agent prompt (was placeholder message)
- StubTool moved from production code to test module
- Checkpoint store persisted to `.zavora/checkpoints.json` across CLI restarts
- Added `todo_list` agent tool so the model can create/update todos during execution

## [1.1.0] — 2026-02-15

Phase 2: Q CLI Parity + UX (Sprints 9–11)

### Added

- Tool aliases with wildcard allow/deny filtering (`tool_policy.rs`) (#37)
- Hook lifecycle system with 5 hook points and pre-tool blocking (`hooks.rs`) (#38)
- MCP diagnostics with server state, latency, and auth hints (`mcp.rs`) (#39)
- Context usage tracking with token estimation and budget warnings (`context.rs`) (#40)
- Manual `/compact` command and auto-compaction via ADK EventsCompactionConfig (`compact.rs`) (#41)
- Checkpoint save/list/restore for conversation snapshots (`checkpoint.rs`) (#42)
- Tangent mode with enter/exit/tail for exploratory branching (`checkpoint.rs`) (#42)
- Todo list persistence with file-based CRUD in `.zavora/todos/` (`todos.rs`) (#43)
- Delegate sub-agent experiment data model (`todos.rs`) (#43)
- Unified theme with mode indicators in prompt (`theme.rs`) (#44)
- Command palette with fuzzy prefix matching and did-you-mean suggestions (`theme.rs`) (#44)
- First-run onboarding detection and help (`theme.rs`) (#44)
- Parity benchmark suite with 12 scenarios and weighted scorecard (`benchmark.rs`) (#45)
- Parity matrix document — 98.5% parity (33/34 capabilities Met) (#46)
- Differentiation roadmap with 6 current and 4 planned differentiators (#46)
- v1.1.0 GA sign-off with release gates, rollback playbook, migration guidance (#47)

### Changed

- `/usage` now shows token breakdown instead of help text
- `/help` updated with all new slash commands
- Unknown commands now show fuzzy suggestions
- Runner auto-compaction wired via `auto_compact_enabled` config (default: true)

## [1.0.0] — 2026-02-15

### Added

- Initial ADK-Rust CLI scaffold with provider-aware runtime.
- Workflow modes: `single`, `sequential`, `parallel`, and `loop`.
- Release-planning command for release-sliced execution plans.
- CI workflow and tag-based release workflow.
- Agile release cycle documentation and release quality gates.
- Selectable session backend with SQLite persistence support.
- Deterministic workflow tests using ADK `MockLlm`.
- `migrate` command for SQLite session schema setup.
- `sessions list/show` commands for session inspection.
