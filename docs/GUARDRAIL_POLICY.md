# Guardrail Policy Framework

`zavora-cli` has three guardrails:

| Guardrail | Screens | Default |
|---|---|---|
| Input (`guardrail_input_mode`) | Your prompt, before the model sees it | `disabled` |
| Output (`guardrail_output_mode`) | The final answer, before it is printed | `disabled` |
| Tool results (`guardrail_tool_result_mode`) | Every tool result, for secrets, before the model and the session see it | `redact` |

## Prompts and answers

### Configuration Schema

Profile keys:

- `guardrail_input_mode` (`disabled|observe|block|redact`)
- `guardrail_output_mode` (`disabled|observe|block|redact`)
- `guardrail_terms` (list of case-insensitive match terms)
- `guardrail_redact_replacement` (replacement text for redaction mode)

CLI/env overrides:

- `--guardrail-input-mode` / `ZAVORA_GUARDRAIL_INPUT_MODE`
- `--guardrail-output-mode` / `ZAVORA_GUARDRAIL_OUTPUT_MODE`
- `--guardrail-term` / `ZAVORA_GUARDRAIL_TERM`
- `--guardrail-redact-replacement` / `ZAVORA_GUARDRAIL_REDACT_REPLACEMENT`

### Enforcement Behavior

- `input` policy applies before prompt execution.
- `output` policy applies before final answer is printed.
- Chat mode streams normally when output mode is `disabled`/`observe`.
- Chat mode uses buffered rendering when output mode is `block`/`redact` so enforcement happens before printing.

## Secrets in tool results

A file the model reads, a command's output or an MCP tool's answer can hold a
credential. Each tool result is screened after the tool runs and before the
model and the session see it: by default every secret found is replaced with
`[REDACTED:<kind>]`, for example `OPENAI_API_KEY=[REDACTED:openai-key]`. Nothing
on disk changes, and tools write what they are asked to write.

### Modes

| Mode | A result that holds a secret |
|---|---|
| `redact` (default) | Delivered with each secret replaced by `[REDACTED:<kind>]`; for an assignment only the value is replaced |
| `block` | Withheld whole; the model is told the tool ran and which kinds the result held (`withheld: the result contains openai-key`) |
| `observe` | Delivered unchanged; a warning and a telemetry event name the tool, the kinds and the count |
| `disabled` | Not screened |

| Set with | Name |
|---|---|
| Profile key | `guardrail_tool_result_mode` |
| Flag | `--guardrail-tool-result-mode redact\|block\|observe\|disabled` |
| Environment variable | `ZAVORA_GUARDRAIL_TOOL_RESULT_MODE` |

A trusted project's `.zavora/config.toml` may only make the mode stricter
(`block` > `redact` > `observe` > `disabled`): with nothing set in your own
configuration, a project's `observe` or `disabled` is ignored and named on stderr.
Turn screening down in `~/.zavora/config.toml` or on the command line:

```toml
[profiles.default]
guardrail_tool_result_mode = "block"
```

The terms you add to `guardrail_terms` are redacted too, as `[REDACTED:guardrail-term]`,
as whole words. The built-in default terms (`password`, `secret`, `api key`, …)
describe secrets rather than being secrets, so tool results are not screened
for them: redacting them would rewrite ordinary code.

### What is detected

Detection is best-effort. A secret is recognised by its published format, or by
the name it is assigned to, and only when it looks random enough to be one.

| Kind | Detected |
|---|---|
| `anthropic-key` | `sk-ant-…` |
| `openai-key` | `sk-…`, `sk-proj-…`, `sk-svcacct-…`, `sk-admin-…`, `sk-or-v1-…` (OpenAI and OpenAI-compatible providers such as OpenRouter and DeepSeek) |
| `aws-access-key` | `AKIA…` and `ASIA…` access key ids |
| `aws-secret-key` | 40 characters assigned to `aws_secret_access_key` or `SecretAccessKey` |
| `github-token` | `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_` tokens and `github_pat_` |
| `slack-token` | `xoxa-`, `xoxb-`, `xoxp-`, `xoxr-`, `xoxs-` |
| `google-api-key` | `AIza…` |
| `stripe-key` | `sk_live_`, `sk_test_`, `rk_live_`, `rk_test_` |
| `bearer-token` | The token of an `Authorization: Bearer …` header |
| `private-key` | A PEM `-----BEGIN … PRIVATE KEY-----` block, also when cut short |
| `credential` | A value assigned to a name ending in `api_key`, `secret_key`, `access_key`, `private_key`, `secret`, `token`, `password`, `passwd` or `passphrase`: `.env` and shell lines, `export`, YAML, TOML, INI, JSON fields, quoted strings in code, `--password=…` flags and URL query parameters, also as `read_file` and `grep` print them |
| `connection-password` | The password of `scheme://user:password@host`; the user and host stay |
| `guardrail-term` | A term you added to `guardrail_terms` |

Left alone, so ordinary content is not mangled:

| Not redacted | Example |
|---|---|
| Placeholders, examples and test values | `changeme`, `${API_KEY}`, `<your-key>`, `xxxx…`, `sk-your-key-here`, `test-key-123`, AWS's documented `…EXAMPLE` keys |
| References to another value | `api_key = config.api_key`, `token = OPENAI_API_KEY`, `password = getpass()`, `$TOKEN`, `op://…`, paths and URLs |
| Words and numbers | `secret: my-app-secret`, `TOKEN_LIMIT: 4096`, `max_tokens = 4096` |
| Names that only end like a credential | `nextPageToken`, `csrf_token`, `eos_token` and other pagination, protocol and tokenizer tokens |
| Identifiers, digests and encoded data not assigned to a credential name | UUIDs, git SHAs, SHA-256 digests, `data:image/png;base64,…`; a string that is only base64 (512 characters or more, bare or as a `data:` URI) is never rewritten, so an image or document a tool returns stays intact |
| `sk-` inside ordinary words and names | `task-runner`, `sk-spinner-fading-circle` |
| A PEM header with no key material after it | A constant in a key parser |

Not detected:

| Not detected | Why |
|---|---|
| A custom token with no known prefix and no credential name beside it | Indistinguishable from other random text without context |
| A password made only of letters (`correcthorsebatterystaple`) | Indistinguishable from a word |
| A secret split across lines, strings or JSON fields (`{"key": "api_key", "value": "…"}`) | Each string is screened on its own |
| An encoded secret (base64, hex or URL encoded) | Its format is gone |
| A credential inside a JSON-encoded string (escaped quotes) | Found only by its key format, not by its name |
| Formats not in the table (npm, PyPI, GitLab, Hugging Face tokens, Slack webhooks, …) | Not recognised yet |
| A secret in a tool's image or file attachment | Only text is screened |
| A secret split across two chunks of live `bash` output | Each chunk is screened on its own; the result the model gets is screened whole |

### Where it applies

| Agent or surface | Screened by |
|---|---|
| The worker, default build | A tool guardrail on the worker |
| The worker, governed core | A tool guardrail on the harness agent, run after every after-tool stage |
| Team members, built-in specialists, configured subagents | A tool guardrail on each |
| `mcp serve` (both builds) | The same guard on every result and every tool error the client gets |

The guard runs on error responses too. `guardrail_tool_result_mode = "disabled"`
attaches nothing.

### Writes of a placeholder are refused

A model that copies a redacted view back into a file would replace the secret on
disk with `[REDACTED:<kind>]`. So a write whose new content holds more
placeholders than the text it replaces is refused on the governed tool path, as
a deny rule would refuse it, before any approval is asked for:

| Tool | New content checked | Replaced content |
|---|---|---|
| `write_file`, `fs_write` | `content`, `patch.replace` | `patch.find` |
| `edit_file`, `file_edit` | `new_string`, including in `edits` | `old_string` |
| `apply_patch` | Added lines | Removed lines |

The model is told why and to change the text around the value instead. Text that
already holds a placeholder, such as a page about redaction, can still be edited
around it. Other tools are not writes: `bash` and MCP tools are not checked.

### Outside the model

Secrets are also kept out of what people and logs see, in every mode, using the
built-in patterns:

| Surface | What is redacted |
|---|---|
| Held-call listings: headless `pending_approvals`, `approvals list`, the server's `409` and `GET /v1/approvals` | Each call's `args` and `fingerprint`; an entry that held a secret names the kinds in `redacted`, and the text listing adds `(contains a redacted credential: …)` |
| Approval cards (Workspace, classic chat) and the `mcp serve` elicitation message | The arguments, with a line saying the call contains a redacted credential; editing the arguments (`E`) is off for such a call |
| `stream-json` `tool_use` and `tool_result` details, and live tool output | The details, redacted before they are cut to length |
| Telemetry and logs | Tool failure messages; guardrail events carry kinds and counts, never a value |

An approver of a call with a redacted argument approves the call as it will run:
the decision binds to the call's fingerprint, which holds the real arguments, and
a listed call is named by its `id`, which is computed from them.

### For other code

`zavora_cli::guardrail::secrets::redact(&str) -> (String, Vec<SecretKind>)`
returns the text with the built-in patterns applied and one kind per
replacement; `redact_json` does the same for every string of a JSON value. The
placeholder format, `[REDACTED:<kind>]`, is stable.

## Observable Outcomes

Guardrail matches emit telemetry events:

- `guardrail.input.observed`
- `guardrail.input.blocked`
- `guardrail.input.redacted`
- `guardrail.output.observed`
- `guardrail.output.blocked`
- `guardrail.output.redacted`

Each event includes direction, mode, hit count, and matched terms.

Tool results emit:

| Event | Fields |
|---|---|
| `guardrail.tool_result.redacted`, `guardrail.tool_result.blocked`, `guardrail.tool_result.observed` | `tool`, `mode`, `kinds` (distinct, most specific first), `count` |
| `guardrail.tool_call.denied` | `tool`, `mode`, `reason` (`redaction_placeholder`), `count` |

None of them carries the matched text.

## Testing Coverage

Guardrail tests cover:

- redaction path (`redact` mode)
- blocking path (`block` mode)
- non-mutating observation path (`observe` mode)
- every secret kind, with near misses (UUIDs, git SHAs, SHA-256 digests, base64
  image data, `sk-` inside words, placeholders, code, JSON schemas, prose) left
  alone (`src/guardrail/secrets/tests.rs`)
- linear cost: 1 MiB is screened in about 16 times the time of 64 KiB
- the next model request after `read_file`, `bash` and an MCP result carries the
  redacted text, the refused write, and the redacted held-call listing, card,
  elicitation and server `409` (`src/governed/tests.rs`, `tests/cli_contract.rs`)
