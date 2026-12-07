# Server Mode and A2A Runtime

`zavora-cli` supports a server mode for health checks, prompt execution, and A2A handshake smoke flows.

## Startup

```bash
cargo run -- server serve --host 127.0.0.1 --port 8787
```

- Default bind: `127.0.0.1:8787`. `--host` takes an IP address, or `localhost` for `127.0.0.1`; anything else exits with code `42`.
- Active profile/runtime config still applies (provider, model, retrieval, guardrails, sessions, tool approvals). The server never asks about folder trust: in an untrusted folder it starts without the project's configuration and says so on stderr; start it with `--trust` or run `zavora-cli trust grant` first ([`FOLDER_TRUST.md`](FOLDER_TRUST.md)).
- A non-loopback bind is refused unless `ZAVORA_SERVER_AUTH_TOKEN` is set: the command exits with code `42` before it starts anything, and prints the listening line only once the address is bound. With a token, every endpoint except `/healthz` requires `Authorization: Bearer <token>`; `/healthz` stays open and adds the app name and profile only for an authenticated caller.
- The server never waits for a tool approval: a call that needs one is held, and the request answers `409 Conflict` with the held calls ([Held calls](#held-calls)). Tools approved when the server starts run without a decision, for example `zavora-cli --approve-tool write_file server serve`. See [`PERMISSIONS.md`](PERMISSIONS.md).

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

A run that held calls answers `409 Conflict` instead; see
[Held calls](#held-calls).

### `POST /v1/interrupt`

Request:

```json
{ "session_id": "default-session" }
```

Response: `{ "interrupted": true, "session_id": "..." }`. Stops the running turn
of that session.

### `POST /v1/admin/freeze`

The kill switch: stops every run of this server before its next tool call or
model call, and refuses new `/v1/ask` requests, resumes and approvals with
`503 Service Unavailable`
and the reason until it is lifted. The body is optional:

```json
{ "reason": "incident 12: unexpected deploys" }
```

Response: `{ "frozen": true, "reason": "incident 12: unexpected deploys" }`.
See [`KILL_SWITCH.md`](KILL_SWITCH.md).

### `POST /v1/admin/unfreeze`

Lifts the kill switch. Response: `{ "frozen": false }`.

## Held calls

The server holds a call the session's mode or an `always_ask` rule needs an
approval for ([`GOVERNED_CORE.md`](GOVERNED_CORE.md)), instead of refusing it. The run stops after the model's turn, and nothing waits:

1. `POST /v1/ask` answers `409 Conflict` with the held calls.
2. An operator lists them (`GET /v1/approvals`) and decides each one
   (`POST /v1/approvals/{id}/approve` or `/deny` with the server's token; without
   one, as the server's user with `zavora-cli --session-id S approvals approve N`).
3. `POST /v1/sessions/{id}/resume` continues the session without a new message:
   approved calls run, denied ones report the reason to the model, and the model
   carries on. A run that holds calls again answers `409` again, and an approved
   call that does not complete answers `422`.

A decision answers its call in every mode: a denied call is never run, even by a
server started with `--mode auto` or `--approve-tool` naming the tool, and the
same call made again later in the resumed run is refused with the person's
denial. A call still waiting for a decision is never answered by the server's
mode or flags either: while one waits, `/v1/ask` and the resume answer `409`.
An approval lasts only as long as the hold it was given for: a session that no
longer holds the call (its history gone, or the call answered) drops it, so a
later identical call is asked about again.

With the [approval reviewer](APPROVAL_REVIEWER.md) on (`--reviewer` when the
server starts, or `[reviewer]` in its profile), the reviewer answers a held call
before step 1: an approval runs it within the request, a denial is reported to
the model, and only a call it passes on (or one it never answers, such as an
`always_ask` rule's) is held. Such an entry carries the reviewer's reason under
`reviewer`. Reviewer requests use the server's provider key and count against
the run's budget.

A background agent's held calls are in the same store under its own session
(`agent-session-RUN`, as `zavora-cli agents status RUN` shows): the decision
endpoints decide them with that `session_id`, and `zavora-cli agents resume RUN`
continues the run; `/v1/sessions/{id}/resume` does not start workers.

Held calls and decisions are kept in `~/.zavora/approvals.db` of the server's
user, keyed by app, user, session and project — the root of the git repository
the server runs in, or its directory — so `zavora-cli approvals`, run in that
project, sees and decides the same calls
([`HEADLESS.md`](HEADLESS.md#held-calls)), and a call held in another project
with the same session id neither appears here nor answers a request with
`409`. A decision binds to
the call's fingerprint — the agent, the tool, its publisher and the exact
arguments — and to the session it was held in.

A held call also records the server's working directory, against which its
relative paths resolve, and only a server (or `zavora-cli approvals resume`)
working in that directory resumes it, whatever its decision (a denied call
included): a server started in another directory of the project answers `400`
naming the directory, for a resume or for a new prompt to the session, before
any model call and without changing the session, its kept copy, its read records
or the call's decision. Each listed call
carries `directory` and, for a file tool, `paths`
([`HEADLESS.md`](HEADLESS.md#held-calls)).

Resuming continues the session's history, so held calls survive a restart of
the server:

| Session backend | Across a restart |
|---|---|
| `--session-backend sqlite` | Every session is in the configured database |
| `memory` (the default) | A session that holds calls is copied to `~/.zavora/held-sessions/<project>.db` when its request answers `409`, and comes back on the next request or resume; the session is removed from it once no call is held, and the file once it keeps no session. Other sessions end with the process, as before |

### Who may decide

The server has one bearer token, so whoever presents it is the operator: an
authenticated caller may see and decide the held calls of every session of the
server's app. Sessions keep decisions apart: a decision names a session, and is
recorded only for a call held in that session, so a call `id` from one session
decides nothing in another (`404`).

| Endpoint | Without `ZAVORA_SERVER_AUTH_TOKEN` | With it |
|---|---|---|
| `GET /v1/approvals`, `POST /v1/sessions/{id}/resume` | Open, like `/v1/ask` (loopback only) | Bearer token |
| `POST /v1/approvals/{id}/approve`, `/deny` | `403`: decide as the server's user with `zavora-cli approvals` | Bearer token |

Deciding needs a configured token because an approval can let a command run
outside the sandbox; without a token, any local process could give it.

### `409` from `/v1/ask` and `/v1/sessions/{id}/resume`

```json
{
  "status": "approval_required",
  "error": "1 call(s) held for approval; decide each with POST /v1/approvals/{id}/approve or /deny, then POST /v1/sessions/build-42/resume",
  "answer": "I need to write release-notes.md.",
  "provider": "anthropic",
  "model": "claude-sonnet-5-5",
  "session_id": "build-42",
  "user_id": "local-user",
  "pending_approvals": [
    {
      "number": 1,
      "id": "5f0c9a…",
      "tool": "write_file",
      "args": { "path": "release-notes.md", "content": "…" },
      "fingerprint": "…",
      "requested_at": "2026-12-07T09:30:00+00:00",
      "directory": "/srv/app",
      "paths": ["/srv/app/release-notes.md"]
    }
  ]
}
```

On a server without `ZAVORA_SERVER_AUTH_TOKEN`, where the decision endpoints
answer `403`, `error` names `zavora-cli --session-id build-42 approvals approve N`
(or `deny N`) instead.

`pending_approvals` has the shape of the headless result's list (with
`reviewer` on a call the approval reviewer passed on). Each call's
`args` and `fingerprint` have secrets replaced by `[REDACTED:<kind>]`, and an
entry that held one names the kinds in `redacted`
([`GUARDRAIL_POLICY.md`](GUARDRAIL_POLICY.md#outside-the-model));
`GET /v1/approvals` lists them the same way. `id`, the SHA-256 of the real
fingerprint, names the call in a URL. A fingerprint carries
the call's whole arguments, so it is not used in paths. A new prompt to a
session whose calls wait for a decision, or its resume, answers `409` before
any model call, with an empty `answer`, as a headless `ask` exits with `20`; a
call held in another directory answers `400` first.

### `GET /v1/approvals?session_id=S&user_id=U`

Both parameters are optional and default to the server's session and user, as
for `/v1/ask`. Response: `{"session_id", "user_id", "pending_approvals": [...]}`.

### `POST /v1/approvals/{id}/approve` and `POST /v1/approvals/{id}/deny`

`{id}` is a call's `id` from the list. The body is optional:

```json
{ "session_id": "build-42", "user_id": "local-user", "reason": "use the staging bucket" }
```

`reason` is what the model is told about a denial. Response:
`{"decision": "approved", "id", "tool", "session_id", "user_id", "next": "POST /v1/sessions/build-42/resume"}`.
An approval is refused while the kill switch is on; a denial is recorded.

### `POST /v1/sessions/{id}/resume`

Continues session `{id}`; the optional body names the user (`{"user_id": "…"}`).
Response: the `/v1/ask` response, or `409` when calls are held again, including
a call an earlier 2.2.0 build held, which the resume holds again under the
project, and while a call of the session waits for a decision. A server
working in another directory than the one a call was held in (approved, denied
or undecided) answers `400`, naming that directory. A session
with nothing to resume answers `404` without a model call: one the server has
neither in its sessions nor in a kept copy, or one with no held call left; its
`error` names no file on the server. An approved call that does not complete
when resumed — an `edit_file` whose file changed after the session read it, or
whose path has become a link out of the workspace, for example — answers `422`
with an `error` naming the call and why; nothing was done for it and its
approval is used up.

### Status codes

| Code | When |
|---:|---|
| `200` | The run finished; a decision was recorded; the list was read |
| `400` | Empty prompt, prompt over the limit, an input guardrail refusal, or an invalid body (not JSON, or not the fields the endpoint takes); a resume, or a prompt that would resume a call, from another directory than the one the call was held in; always as `{"error": "..."}` |
| `401` | A token is configured and the request does not present it |
| `403` | A decision on a server without `ZAVORA_SERVER_AUTH_TOKEN`; an output guardrail refusal |
| `404` | No such held call in the named session; resuming a session with nothing to resume |
| `409` | The run held calls for approval; a prompt or resume while a call of the session waits for a decision |
| `422` | A resumed approved call did not complete |
| `500` | The run or the approval store failed |
| `503` | The kill switch is on (asks, resumes and approvals) |

### Example

```bash
export ZAVORA_SERVER_AUTH_TOKEN="$(openssl rand -hex 32)"
zavora-cli --mode ask server serve --port 8787 &

AUTH="Authorization: Bearer ${ZAVORA_SERVER_AUTH_TOKEN}"
curl -s -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"prompt": "Write the release notes", "session_id": "build-42"}' \
  http://127.0.0.1:8787/v1/ask
# 409 {"status": "approval_required", "pending_approvals": [{"id": "5f0c9a…", ...}], ...}

curl -s -H "$AUTH" 'http://127.0.0.1:8787/v1/approvals?session_id=build-42'
curl -s -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"session_id": "build-42"}' \
  http://127.0.0.1:8787/v1/approvals/5f0c9a…/approve
curl -s -H "$AUTH" -X POST http://127.0.0.1:8787/v1/sessions/build-42/resume
# 200 {"answer": "...", "session_id": "build-42", ...}
```

From a shell on the server, as the server's user, the same calls are decided
with `zavora-cli --session-id build-42 approvals approve 1`; then resume over
HTTP.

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
