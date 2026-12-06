# Operator Runbook (GA)

This runbook covers baseline operations for `zavora-cli` 2.x.

## Scope

- CLI interactive/runtime usage
- Server mode operations (`server serve`)
- Session persistence and retention
- Telemetry, security, and performance gates
- Release/rollback execution flow

## Runtime Prerequisites

- Rust runtime with `zavora-cli` binary available
- Provider credentials in the environment (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GOOGLE_API_KEY`, ...) or in the OS credential vault through `zavora-cli setup`
- Persistent session store configured if cross-run history is required (`sqlite`)
- Writable directories for:
  - `.zavora/sessions.db` (when sqlite backend is used)
  - `.zavora/telemetry/events.jsonl`
  - `.zavora/evals/*` and `.zavora/perf/*` for gate outputs

## Folder trust in CI and on servers

Unattended runs never prompt, and a folder without a recorded trust decision is
untrusted: its project configuration is skipped and one stderr line says so. For
a checkout whose configuration the job should use, choose one:

- `ZAVORA_TRUST_WORKSPACE=1` in the job environment, or `--trust` before the
  command name, for every run of the job;
- `zavora-cli trust grant` in a setup step, recorded in the runner's
  `~/.zavora/trust/`;
- `trusted_folders = ["/home/runner/work/*"]` at the top of the runner's
  `~/.zavora/config.toml`.

A trusted project's configuration only tightens safety; approvals the job needs
(`--approve-tool`, `--always-approve`) come from the command line or the
runner's own configuration. See [`FOLDER_TRUST.md`](FOLDER_TRUST.md).

## Recommended Production Profile

```toml
[profiles.default]
worker_provider = "anthropic"
worker_model = "claude-sonnet-5-5"
planner_provider = "anthropic"
planner_model = "claude-opus-5-5"
session_backend = "sqlite"
session_db_url = "sqlite://.zavora/sessions.db"
telemetry_enabled = true
telemetry_path = ".zavora/telemetry/events.jsonl"
tool_confirmation_mode = "mcp-only"
guardrail_input_mode = "observe"
guardrail_output_mode = "redact"
guardrail_terms = ["password", "secret", "api key", "private key"]

[profiles.default.permission_rules]
always_deny = ["execute_bash:git push*"]
```

## Start/Stop Procedures

### CLI mode

```bash
zavora-cli chat
```

### Server mode

```bash
zavora-cli server serve --host 127.0.0.1 --port 8787
```

The server refuses tool calls that need approval instead of waiting for one;
start it with `--approve-tool NAME` for the tools it should run. A non-loopback
bind requires `ZAVORA_SERVER_AUTH_TOKEN`. A profile whose `always_deny` or
`always_ask` pattern has a `*` before the end of its content stops the server at
start with exit code `42`; rewrite it as described in
[`MIGRATION_GUIDE_v2.2.md`](MIGRATION_GUIDE_v2.2.md#permission-rule-patterns).

Health checks:

```bash
curl -sS http://127.0.0.1:8787/healthz
curl -sS -X POST http://127.0.0.1:8787/v1/a2a/ping \
  -H 'Content-Type: application/json' \
  -d '{"from_agent":"ops","to_agent":"zavora","message_id":"ping-1","payload":{}}'
```

## Session Operations

- List sessions:

```bash
zavora-cli --session-backend sqlite --session-db-url sqlite://.zavora/sessions.db sessions list
```

- Show recent events:

```bash
zavora-cli --session-backend sqlite --session-db-url sqlite://.zavora/sessions.db sessions show --session-id default-session --recent 30
```

- Retention prune (safe preview first):

```bash
zavora-cli --session-backend sqlite --session-db-url sqlite://.zavora/sessions.db sessions prune --keep 50 --dry-run
zavora-cli --session-backend sqlite --session-db-url sqlite://.zavora/sessions.db sessions prune --keep 50 --force
```

## Observability And Health

- Runtime diagnostics:

```bash
zavora-cli doctor
zavora-cli telemetry report --limit 2000
RUST_LOG=info zavora-cli ask --no-stdin "health check" 2> zavora.log
```

Logs are written to stderr in every output format.

- Watch for:
  - elevated `command.failed`
  - sustained `guardrail.*.blocked` spikes
  - repeated tool failure events

## Security And Quality Gates

Required gates before release tag:

```bash
make release-check
make perf-check
```

Additional release checks:

```bash
make security-check
make quality-gate
```

## Incident Response Baseline

1. Stop release promotion or scale-down impacted workload. To stop agents
   acting at once, use the kill switch: `/freeze REASON` in an interactive
   session, or `POST /v1/admin/freeze` on a running server
   ([`KILL_SWITCH.md`](KILL_SWITCH.md)); lift it with `/unfreeze` or
   `POST /v1/admin/unfreeze` once the incident is contained.
2. Collect logs (`telemetry/events.jsonl`) and failing command inputs.
3. Run `make security-check` and `make perf-check` to classify regression type.
4. If secrets are suspected: rotate credentials immediately and audit `.env` sources.
5. If reliability/perf regression is confirmed: rollback to previous stable tag and open a follow-up issue.

## Rollback Procedure

1. Checkout previous release tag (for example `v0.3.1` or latest stable).
2. Restore backed-up `.zavora/config.toml` and `sessions.db` if schema/config diverged.
3. Re-run smoke checks:
   - `zavora-cli doctor`
   - `zavora-cli server a2a-smoke`
4. Announce rollback and attach incident summary.
