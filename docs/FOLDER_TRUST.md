# Folder trust

A repository can carry configuration that runs code: hooks, MCP servers,
language servers, plugins. Zavora loads a folder's own configuration only after
you trust the folder, so cloning a repository and starting `zavora-cli` in it
runs nothing the repository supplies.

## What a folder supplies

Until a folder is trusted, Zavora loads your own configuration only and skips
every project-level input:

| Input | Where | What it could do |
|---|---|---|
| Profile configuration | `.zavora/config.toml` | Start MCP servers, choose models, add rules |
| Agents and their hooks | `.zavora/agents.toml`, `.zavora/agent-selection.toml`, and Markdown agents in `.claude/agents`, `.gemini/agents`, `.opencode/agents`, `.grok/agents`, `.zavora/agents`, `.agents/agents` | Run hook commands on tool calls; steer the model |
| Skills | `.agents/skills`, `.zavora/skills`, `.claude/skills`, `.gemini/skills`, `.grok/skills`, `.opencode/skills`, `.skills`, `.zavora/skills.toml` | Inject instructions |
| Plugins | `.zavora/plugins`, `.agents/plugins`, `.claude/plugins`, `.gemini/extensions`, `.grok/plugins`, `.zavora/plugins.toml` | Contribute MCP servers, agents, skills and hooks |
| MCP servers | the profile's `mcp_servers`, plugin `.mcp.json` and inline `mcpServers` | Start local commands or connect to remote endpoints |
| Instruction files | `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md`, `CLAUDE.local.md`, `.claude/CLAUDE.md`, `.claude/rules/*.md`, `GEMINI.md` and its configured names, from the project root down to the working directory | Add to the model's instructions |
| Teams | `.zavora/teams`, `.agents/teams` | Define delegation |
| Language servers (feature `lsp`) | `.zavora/lsp.json`, `.kiro/settings/lsp.json` | Start language-server commands |
| Governed core settings (feature `governed-core`) | `.adk/harness.toml` | Choose a stricter mode; run hook commands on tool calls |

Your own configuration always loads: `~/.zavora/config.toml`, `~/.zavora/agents.toml`,
skills, plugins and agents under your home directory, `~/.config/zavora/teams`,
and `~/.zavora/AGENTS.md`, `~/.claude/CLAUDE.md` and the other home-level
instruction files. A folder that is your home directory is yours, not a
project.

### Instruction files in an untrusted folder

An untrusted folder's instruction files are not read into the model's
instructions, because a repository could use them to steer the agent into
running something you did not ask for. The model is told only that they exist
and were not loaded, so it can tell you to trust the folder if you expect them
to apply. `zavora-cli instructions list` shows them as skipped.

## Trusting a folder

In the Workspace or classic chat, the first start in a folder that supplies
configuration shows what it would activate and asks:

```text
This folder has project configuration you have not trusted yet:
  /home/ana/src/acme-api

  Hooks (run shell commands on tool calls) (1):
    - agent reviewer pre_tool [execute_bash]: ./scripts/check.sh
  MCP servers (started or connected) (1):
    - docs (profile default): npx
  Agents (2):
    - reviewer
    - release-helper
  Skills (1):
    - release-notes
  Instruction files (added to the model's instructions) (1):
    - AGENTS.md
  Configuration: /home/ana/src/acme-api/.zavora/config.toml (2 deny rule(s), 1 ask rule(s))
  Ignored even when trusted (project configuration can only tighten safety): default.approve_tool

If you trust it, the hooks, servers and plugins above can run with your permissions, and its instructions and skills reach the model.
Trust this folder? [y]es / [n]ot now / never:
```

| Answer | Effect |
|---|---|
| `y` | Recorded as trusted; the configuration loads now and on later starts |
| `n`, or Enter | Skipped for this run; asked again next time |
| `never` | Recorded; skipped without asking until you run `zavora-cli trust grant` |

From the command line:

```bash
zavora-cli trust show            # this folder's state and what it would activate
zavora-cli trust show --json
zavora-cli trust grant           # trust this folder
zavora-cli trust grant ../other  # trust another folder
zavora-cli trust revoke          # forget the decision; skipped until trusted again
zavora-cli trust list            # every folder with a recorded decision
```

Inside a session, `/trust` shows the same summary; `/trust grant` and
`/trust revoke` record a decision that applies from the next start, because the
running session's configuration is already loaded.

## Runs with nobody to ask

Headless commands (`ask`, `workflow`, `release-plan`, `agents run`, `teams run`,
`ralph`, durable agent workers), `server serve`, `mcp serve`, and every
non-interactive run never prompt. An untrusted folder is skipped, and stderr says
so on one line:

```text
zavora: project configuration in /home/ana/src/acme-api was skipped because the folder is not trusted (1 config file, 1 hook, 1 MCP server, 2 agents, 1 skill, 1 instruction file). Run `zavora-cli trust grant` to trust it, or pass --trust (or set ZAVORA_TRUST_WORKSPACE=1) for one run.
```

To trust a folder for a run without recording anything:

| Way | Scope |
|---|---|
| `--trust` (a global flag, before the command name) | This run |
| `ZAVORA_TRUST_WORKSPACE=1` | This run, or every run of a CI job |
| `trusted_folders = ["/home/runner/work/*"]` at the top of `~/.zavora/config.toml` | Every folder matching the pattern (`*` matches anything) |
| `zavora-cli trust grant` in a setup step | Recorded for the folder |

```bash
# CI: the checkout is the project, and the job is the person who trusts it.
ZAVORA_TRUST_WORKSPACE=1 zavora-cli -o json ask "Summarise the open TODOs"
zavora-cli --trust ask "Review the diff"
```

`trusted_folders` is read only from your own configuration (or a file named with
`--config-path`), never from a project's.

## What is recorded, and when Zavora asks again

Decisions live in `~/.zavora/trust/` (or `ZAVORA_TRUST_DIR`), one file per
folder, readable by you only. A decision is keyed by the canonical path of the
**project root** — the nearest directory containing `.git`, or the working
directory when there is none — so a project moved or copied elsewhere is a new,
untrusted folder.

Each decision carries a fingerprint of what the folder would **run**:

| Fingerprinted | Asks again when |
|---|---|
| Hooks | A hook's command, matcher, timeout or event changes, or one is added or removed; a plugin hooks file changes |
| MCP servers | A server's command, arguments, environment, endpoint or enabled state changes, or one is added or removed |
| Plugins | A plugin is added, removed, or its manifest changes |
| Language servers | `.zavora/lsp.json` or `.kiro/settings/lsp.json` changes |

Instruction files, skills, agent prompts and teams are listed in the summary but
not fingerprinted: they are text you edit often, and asking on every edit would
teach people to answer "yes" without reading. A change to what runs is asked
about because it is the change that matters.

Until a changed folder is trusted again, Zavora skips its configuration, and
the interactive prompt and the headless notice name what changed
(`hooks`, `mcp servers`, `plugins`, `language servers`).

Commands that change MCP servers at your request — `mcp add`, `mcp remove`,
`mcp enable`, `mcp disable`, and an approved `capability_enable` — write to the
project's `.zavora/config.toml` only in a folder you trusted, and refresh its
fingerprint so your own change does not ask again. In any other folder they
write to `~/.zavora/config.toml`.

## A trusted folder's configuration only tightens

Trusting a folder lets its configuration add safety, never remove it. Where a
project profile and your own profile both set something, this decides:

| Project `.zavora/config.toml` key | Effect |
|---|---|
| `approve_tool`, `permission_rules.always_allow` | Ignored |
| `api_key`, `ollama_host` | Ignored: a repository cannot choose your credentials or redirect model traffic |
| `trusted_folders` | Ignored |
| `mcp_servers[].auth_bearer_env`, `mcp_servers[].oauth` | Ignored; the server is kept without your credentials |
| An MCP server with the name of one of yours | Ignored; your definition stays |
| `tool_confirmation_mode` | Applies only when stricter than yours (`never` < `mcp-only` < `always`) |
| `sandbox` | Only restricts: it may turn the sandbox on, deny the network, narrow your host list, add read-only paths, turn off unasked commands and retries on the host; `extra_write` and anything wider are ignored ([`SANDBOX.md`](SANDBOX.md#what-a-project-may-change)) |
| `mode` | Applies only when stricter than yours (`auto` < `ask` < `plan` < `read_only`); a stricter `tool_confirmation_mode` also floors your `mode` |
| `guardrail_input_mode`, `guardrail_output_mode` | Apply only when stricter than yours (`disabled` < `observe` < `redact` < `block`) |
| `session_db_url`, `telemetry_path`, `retrieval_doc_path` | Apply only when the path stays inside the project |
| `rag_store` | Applies when `project`, `user`, or a directory inside the project. The RAG index itself is your data and loads in any folder; see [`RAG.md`](RAG.md#folder-trust) |
| `permission_rules.always_deny`, `permission_rules.always_ask`, `require_confirm_tool`, `guardrail_terms` | Added to yours |
| New `mcp_servers` | Added (listed when you trust the folder) |
| Everything else: providers, models, planner budget, timeouts, retries, retrieval sizes, compaction, prompt limit, telemetry on/off, session ids, `rag_embedder` | The project's value |

A project agent (from `.zavora/agents.toml` or a project Markdown agent) cannot
set a `tool_confirmation_mode` looser than your profile's.

Ignored keys are named on stderr when the configuration loads:

```text
zavora: project configuration can only tighten safety; ignored in .zavora/config.toml: default.approve_tool, default.permission_rules.always_allow. Set these in ~/.zavora/config.toml if you want them.
```

Command-line flags and `ZAVORA_*` environment variables are yours and are not
restricted. A file named with `--config-path` (or `ZAVORA_CONFIG`) is your own
choice and is used whole, as in 2.1; the folder's other inputs still need trust.

A trusted folder's `.adk/harness.toml` (governed core only) follows the same
rule: its `mode` applies only when stricter than the profile's, `sandbox = true`
and `fail_if_unavailable` can only require the OS sandbox, and `network_allow`
only narrows the network ([`SANDBOX.md`](SANDBOX.md#what-a-project-may-change)). Any change to the file
asks again, as a changed hook does.

## Your own configuration

`~/.zavora/config.toml` holds your profiles and loads in every folder. `setup`
and the first-run wizard write there. Keep personal settings — approvals,
`tool_confirmation_mode = "never"`, local model hosts — in it rather than in a
project's file.
