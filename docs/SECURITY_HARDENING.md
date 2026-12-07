# Security Hardening Controls

This document captures the GA hardening controls for secret handling, dependency posture, and operational practices.

## Secret Handling

- Provider keys come from the environment or the OS credential vault (`zavora-cli setup`); a plaintext `api_key` in a profile is still read but produces a warning.
- `.env.example` intentionally contains empty provider credential placeholders.
- Guardrail policies can be configured to block/redact sensitive terms at input/output boundaries.
- Tool results are screened for secrets before the model and the session see them (`guardrail_tool_result_mode`, default `redact`): provider keys, AWS, GitHub, Slack, Google and Stripe keys, bearer tokens, PEM private keys, credential assignments and connection-string passwords become `[REDACTED:<kind>]`. Held-call listings, approval cards, the `mcp serve` elicitation, `stream-json` tool details, telemetry and logs are redacted the same way, in every mode. A write that would store a placeholder in a file is refused. Detection is best-effort; [`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#secrets-in-tool-results) lists what is and is not detected.
- Telemetry events should avoid raw sensitive payload capture; use summarized outcomes where possible.
- Session database URLs are redacted in CLI output/logging/failed-command telemetry by default; use `--show-sensitive-config` only for controlled local diagnostics.

## Tool Safety

- Tools that change files, run commands, or reach other systems ask before running; [`PERMISSIONS.md`](PERMISSIONS.md) gives the evaluation order.
- Profile `permission_rules.always_deny` refuses matching calls over every approval, including `--always-approve`, and `always_ask` asks on every matching call. Both are decided by ADK-Rust's governed tool path (`authorize_tool_call`) before the tool starts; a pattern that path cannot express is refused when the configuration loads instead of being silently unenforced.
- MCP tools keep their publisher (`mcp:<server>`) and declared effect through Zavora's renaming, so approvals and audit records bind to the server that published the tool.
- The kill switch (`/freeze`, `POST /v1/admin/freeze`) stops every tool call and model call in the process; see [`KILL_SWITCH.md`](KILL_SWITCH.md).
- Folder trust: a repository's own configuration, agents and hooks, skills, plugins, MCP and language servers, instruction files and teams load only after the folder is trusted; headless and server runs never prompt and skip them. Decisions are kept per user in `~/.zavora/trust/` (mode 0600), keyed by the canonical project root, with a fingerprint of hooks, MCP servers, plugins and language servers so a change asks again. A trusted project's configuration only tightens: its approvals, credentials (`api_key`, MCP `auth_bearer_env`), model host and looser modes are ignored. See [`FOLDER_TRUST.md`](FOLDER_TRUST.md).
- Every call, the worker's, a specialist's, a subagent's, a team member's or an `mcp serve` client's, is decided on ADK-Rust's governed tool path under the session's mode; PLAN and READ-ONLY refuse changes there, not in the prompt. See [`GOVERNED_CORE.md`](GOVERNED_CORE.md).
- Commands the model runs execute in the OS sandbox (Seatbelt, bubblewrap; the Windows restricted token is partial): the workspace writable, Zavora's protected paths (`.zavora/`, `.agents/`, `.mcp.json`, the other agents' configuration folders and instruction files) and the harness's read-only, on macOS even before they exist, the home directory and the network unreachable. Without a working sandbox the worker has no shell unless you turn the sandbox off. A retry on the host needs a person's approval on its own card, or `--allow-unsandboxed` with an approval flag. Edits to `~/.zavora` are refused and edits to a project's instructions, skills, agent, MCP and plugin configuration ask, whatever rules or modes say. See [`SANDBOX.md`](SANDBOX.md).
- Headless commands, `server serve`, and `mcp serve` never wait for approval at a terminal. `ask`, background agents, `server serve` and `mcp serve` hold a call that needs one; the other automation commands refuse it. Held calls and decisions live in `~/.zavora/approvals.db` of the user who ran the command, keyed by app, user and session; a decision binds to the call's fingerprint (agent, tool, publisher, exact arguments), is spent by the one call it approves, and never answers a call of another session. The server's decision endpoints need `ZAVORA_SERVER_AUTH_TOKEN` (`403` without one), because an approval can let a command run outside the sandbox and any local process can reach a loopback port; the single token makes its holder the operator for every session of the server's app. `mcp serve` asks the client's user through MCP elicitation and runs a call only on an accepted `approve: true`; a client that cannot be asked gets a held call and the `zavora-cli approvals` command that decides it. See [`SERVER_MODE.md`](SERVER_MODE.md#held-calls) and [`MCP_TOOLSET_MANAGER.md`](MCP_TOOLSET_MANAGER.md).
- No tool takes an approval argument: arguments from the model or an MCP client never approve a call (`mcp serve` removes `approved` and `allow_dangerous` before the call is decided).
- The opt-in approval reviewer (`--reviewer`, `[reviewer]`) lets a small model of your provider answer held calls before you are asked. It sees the call with secrets redacted and your last three messages, never the agent's text or any tool result, so text in a file or web page cannot argue for approval. It never answers deny rules, ask rules, protected paths, retries on the host, `exit_plan_mode`, or a command that deletes recursively, discards or force-pushes history, uses `sudo`, publishes or hides its program or `rm` operands behind an expansion or glob, wherever in the command and however spelled; an approval runs one call and creates no rule; a timeout, a provider error or an answer that is not a verdict passes the call to you; after 3 denials in a row or 10 in a session it stops. A project can only turn it off or narrow it. Residual risk: it is a model and can approve a harmful call that looks routine; keep tools you cannot afford that for out of its scope (`scope.calls`) or under `always_ask`. See [`APPROVAL_REVIEWER.md`](APPROVAL_REVIEWER.md).

## Dependency Posture

- Security dependency audit command:

```bash
make security-check
```

`make security-check` runs:

1. `cargo audit --deny warnings`
2. high-risk leaked secret pattern scan via `scripts/security_check.sh`
3. `.env.example` non-empty key-value protection checks

Known upstream advisories are tracked in `.cargo/audit.toml` with temporary `ignore` entries.
These entries are only for transitive dependencies owned upstream; review and retire them as part of each release cycle.

## Release Workflow Integration

- Release pipeline (`.github/workflows/release.yml`) installs `cargo-audit` and runs `make security-check` before building release artifacts.
- Release checklist includes `make security-check` as a required gate.

## Operational Controls

- Use least-privilege API keys for model providers.
- Rotate keys immediately if leakage is suspected.
- Keep telemetry enabled and review `guardrail.*` and `command.failed` events.
- Prefer sqlite session storage only where persistence is required; secure file permissions in deployment environments.
- Enforce CI quality and security gates prior to release tagging.

## Incident Response Baseline

When security checks fail:

1. Stop release promotion.
2. Triage findings (dependency advisory or possible secret leak).
3. Remediate and rotate credentials if needed.
4. Re-run `make security-check` and quality gates.
5. Update release notes with remediation summary.
