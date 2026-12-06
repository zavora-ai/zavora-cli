# Server Mode and A2A Runtime

`zavora-cli` supports a server mode for health checks, prompt execution, and A2A handshake smoke flows.

## Startup

```bash
cargo run -- server serve --host 127.0.0.1 --port 8787
```

- Default bind: `127.0.0.1:8787`. `--host` takes an IP address, not a hostname.
- Active profile/runtime config still applies (provider, model, retrieval, guardrails, sessions, tool approvals). The server never asks about folder trust: in an untrusted folder it starts without the project's configuration and says so on stderr; start it with `--trust` or run `zavora-cli trust grant` first ([`FOLDER_TRUST.md`](FOLDER_TRUST.md)).
- A non-loopback bind is refused unless `ZAVORA_SERVER_AUTH_TOKEN` is set. With a token, `/v1/ask`, `/v1/interrupt`, `/v1/admin/freeze`, `/v1/admin/unfreeze`, and `/v1/a2a/ping` require `Authorization: Bearer <token>`; `/healthz` stays open and adds the app name and profile only for an authenticated caller.
- The server never waits for a tool approval: a call that needs one is refused, and the refusal reaches the caller in the answer. Approve tools when starting the server, for example `zavora-cli --approve-tool fs_write server serve`. See [`PERMISSIONS.md`](PERMISSIONS.md).

## Endpoints

### `GET /healthz`

Returns process/app health for startup/readiness checks.

### `POST /v1/ask`

Request:

```json
{
  "prompt": "Draft release risks",
  "session_id": "optional-session",
  "user_id": "optional-user"
}
```

Response:

```json
{
  "answer": "...",
  "provider": "anthropic",
  "model": "claude-sonnet-5-5",
  "session_id": "...",
  "user_id": "..."
}
```

### `POST /v1/interrupt`

Request:

```json
{ "session_id": "default-session" }
```

Response: `{ "interrupted": true, "session_id": "..." }`. Stops the running turn
of that session.

### `POST /v1/admin/freeze`

The kill switch: stops every run of this server before its next tool call or
model call, and refuses new `/v1/ask` requests with `503 Service Unavailable`
and the reason until it is lifted. The body is optional:

```json
{ "reason": "incident 12: unexpected deploys" }
```

Response: `{ "frozen": true, "reason": "incident 12: unexpected deploys" }`.
See [`KILL_SWITCH.md`](KILL_SWITCH.md).

### `POST /v1/admin/unfreeze`

Lifts the kill switch. Response: `{ "frozen": false }`.

### `POST /v1/a2a/ping`

Request:

```json
{
  "from_agent": "sales-agent",
  "to_agent": "procurement-agent",
  "message_id": "msg-001",
  "correlation_id": "corr-001",
  "payload": { "intent": "supply-check" }
}
```

Response fields include:

- `acknowledged_message_id`
- `correlation_id`
- `status=acknowledged`

## Smoke Validation

```bash
cargo run -- server a2a-smoke
```

This validates the A2A ping contract path and confirms request/ack correlation handling.

## Coexistence Guarantee

Server mode is additive and uses the same runtime config model as CLI commands. Existing CLI command behavior remains unchanged, with shared quality gates (`make quality-gate`) covering regression checks.
