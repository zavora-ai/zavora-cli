# Migrating to 2.2

Zavora 2.2 moves tool safety onto ADK-Rust 3.0's governed tool path. This guide
lists every configuration key, flag and behaviour that changes, with before and
after examples. It grows with each part of the release; see
[`PERMISSIONS.md`](PERMISSIONS.md) for the rules as they stand.

## Permission rule patterns

`permission_rules.always_deny`, `permission_rules.always_ask` and
`require_confirm_tool` are now enforced by ADK-Rust's `authorize_tool_call`
before a tool runs. Their content patterns support an exact value or a prefix
ending in one `*`. A pattern with `*` elsewhere in its content was matched by
Zavora's own glob before; it is now refused when the configuration loads:

```text
[INPUT] profile 'default' in '.zavora/config.toml': invalid permission rule
'fs_read:*.env' in permission_rules.always_deny: a content pattern may end in one
'*' (a prefix, such as 'execute_bash:git push*' or 'fs_write:.github/*') or have
none (an exact value); a '*' anywhere else is not supported. ...
```

The command exits with code `42`. Rewrite the rule:

| 2.1 | 2.2 | Why |
|---|---|---|
| `always_deny = ["fs_read:*.env"]` | Remove it: `fs_read` already refuses `.env`, `.env.local`, `.env.development` and `.env.production`. For another file, `always_deny = ["fs_read:config/secrets.toml"]` | Suffix globs are not supported; name exact paths |
| `always_deny = ["fs_write:*/migrations/*"]` | `always_deny = ["fs_write:db/migrations/*", "fs_write:api/migrations/*"]` | One prefix per directory |
| `always_ask = ["execute_bash:git * --force"]` | `always_ask = ["execute_bash:git push*"]` | Ask for the whole command family; a shell rule is a command prefix |
| `always_deny = ["execute_bash:*rm -rf*"]` | `always_deny = ["execute_bash:rm *"]` | Each command of a list or pipeline is matched on its own, so the prefix still refuses `cd x && rm -rf y` |
| `always_deny = ["github_ops:pr_create"]` | `always_deny = ["github_ops"]` | Only `execute_bash`, `fs_read`, `fs_write` and `file_edit` have content; this rule never matched before |

Before (2.1; refused by 2.2 when it loads):

```text
[profiles.default.permission_rules]
always_deny = ["fs_read:*.env", "execute_bash:*rm -rf*"]
always_ask = ["execute_bash:git * --force"]
```

After (2.2; every rule is enforced on every call):

```toml
[profiles.default.permission_rules]
always_deny = ["execute_bash:rm *"]
always_ask = ["execute_bash:git push*"]
```

`always_allow`, `approve_tool`, `/allow` and `/deny` keep their 2.1 patterns.

## Ask rules ask every time

| | 2.1 | 2.2 |
|---|---|---|
| `always_ask` content patterns (`execute_bash:git push*`) | Not evaluated per call | Evaluated on every call |
| `always_ask` and `always_allow` both match | Allow wins; no prompt | Ask wins; you are asked |
| Session trust (`T`, `/allow`, `/agent`) for a tool with an ask rule | Skips the prompt | Does not; `T` approves that call only |
| Headless run, ask rule, no flag | Refused | Refused, naming `--approve-tool` |
| `--approve-tool NAME` or `--always-approve` | Runs | Runs |

```bash
# 2.1: --approve-tool fs_write also skipped the ask rule's prompt in the Workspace.
# 2.2: the Workspace asks on every matching call; in a headless run the flag answers it.
zavora-cli --approve-tool execute_bash ask "Push the release branch"
```

## Kill switch

New in 2.2: `/freeze [reason]` and `/unfreeze` in the Workspace and classic chat,
and `POST /v1/admin/freeze` / `POST /v1/admin/unfreeze` on `server serve`. See
[`KILL_SWITCH.md`](KILL_SWITCH.md). No configuration changes.
