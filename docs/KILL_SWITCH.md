# Kill switch

The kill switch stops every agent in a Zavora process at once: no new tool call
and no new model call starts until you lift it. It is ADK-Rust's
`GovernanceControl`, which every runner in the process shares — the Workspace's
runner, team runners, delegated subagents, the server's runners and `mcp serve`.

## Turning it on and off

| Surface | Freeze | Lift |
|---|---|---|
| Workspace (TUI) | `/freeze [reason]` | `/unfreeze` |
| Classic chat | `/freeze [reason]` | `/unfreeze` |
| `server serve` | `POST /v1/admin/freeze` with optional body `{"reason": "..."}` | `POST /v1/admin/unfreeze` |

`/status` shows `Kill switch: off`, or `frozen (reason)` while it is on.

```bash
curl -X POST localhost:8787/v1/admin/freeze \
  -H "Authorization: Bearer $ZAVORA_SERVER_AUTH_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"reason": "incident 12: unexpected deploys"}'
# {"frozen":true,"reason":"incident 12: unexpected deploys"}

curl -X POST localhost:8787/v1/admin/unfreeze \
  -H "Authorization: Bearer $ZAVORA_SERVER_AUTH_TOKEN"
# {"frozen":false}
```

The admin endpoints require the bearer token whenever `ZAVORA_SERVER_AUTH_TOKEN`
is set, as `/v1/ask` does. Without a token the server only binds a loopback
address.

## What stops

| While frozen | Behaviour |
|---|---|
| A run that is starting | Fails at its start with the freeze reason |
| A running agent | Stops before its next model call or tool call; the run ends with the freeze reason |
| A tool call waiting for an approval | Refused |
| A tool call already executing | Finishes; nothing new starts after it |
| `server serve` `/v1/ask` | Answers `503 Service Unavailable` with the reason |
| `server serve` `/v1/sessions/{id}/resume`, `/v1/approvals/{id}/approve` (governed core) | Answer `503` with the reason; a denial is still recorded, and held calls stay held |
| `mcp serve` `tools/call` | Answers with `isError: true` and the reason; with the governed core an elicitation waiting for the client's answer is abandoned and the call refused |

In the Workspace and classic chat the interrupted run reports
`run stopped by the kill switch`. Lifting the freeze does not resume a stopped
run; send the request again.

## Scope

The switch is per process. Freezing the Workspace does not stop a separate
`zavora-cli server serve`, a headless `ask`, or a durable background worker
started with `agents spawn`; stop those with their own surface, or end the
process. A switch shared across processes is planned for a later release.

To stop a single turn rather than everything, press `Esc` in the Workspace or
use `POST /v1/interrupt` on the server.
