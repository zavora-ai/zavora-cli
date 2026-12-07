//! Secret redaction: finds credentials in text and replaces each with
//! `[REDACTED:<kind>]`.
//!
//! | Use | Entry point |
//! |---|---|
//! | A tool's result, before the model and the session see it | [`SecretGuard`], attached to every worker as a tool guardrail |
//! | Held-call listings, approval cards, stream details, telemetry | [`redact`] and [`redact_json`], the built-in patterns only |
//! | Any other text that leaves the process (the approval reviewer's request) | [`redact`] |
//!
//! Detection is best-effort. It recognises keys by their published format
//! and credentials by the name they are assigned to:
//!
//! | Kind | Recognised |
//! |---|---|
//! | `anthropic-key` | `sk-ant-…` |
//! | `openai-key` | `sk-…`, `sk-proj-…`, `sk-svcacct-…`, `sk-admin-…`, `sk-or-v1-…` (OpenAI and OpenAI-compatible providers) |
//! | `aws-access-key` | `AKIA…` and `ASIA…` access key ids |
//! | `aws-secret-key` | 40 characters assigned to `aws_secret_access_key` or `SecretAccessKey` |
//! | `github-token` | `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_` tokens and `github_pat_` |
//! | `slack-token` | `xoxa-`, `xoxb-`, `xoxp-`, `xoxr-`, `xoxs-` |
//! | `google-api-key` | `AIza…` |
//! | `stripe-key` | `sk_live_`, `sk_test_`, `rk_live_`, `rk_test_` |
//! | `bearer-token` | The token of an `Authorization: Bearer …` header |
//! | `private-key` | A PEM `-----BEGIN … PRIVATE KEY-----` block, also when cut short |
//! | `credential` | A value assigned to a name ending in `api_key`, `secret_key`, `access_key`, `private_key`, `secret`, `token`, `password`, `passwd` or `passphrase`, in `.env`, shell, JSON, YAML, TOML and URL query forms |
//! | `connection-password` | The password of `scheme://user:password@host` |
//! | `guardrail-term` | A term you added to `guardrail_terms` ([`SecretRedactor::with_terms`]) |
//!
//! Low false positives come first: a value is redacted only when it looks
//! random enough to be a secret. Placeholders (`changeme`, `${VAR}`, `<key>`,
//! `xxxx`, `your-key-here`, test and example values), references to another
//! variable or setting, numbers, paths and words are left alone, as are UUIDs,
//! hashes and encoded data that are not assigned to a credential name.

use std::sync::{Arc, LazyLock};

use adk_guardrail::{
    Guardrail, GuardrailResult, Severity, ToolGuardrail, ToolGuardrailResult, ToolGuardrailSet,
    ToolResultGuardrailResult,
};
use regex::{Regex, RegexSet};
use serde_json::{Value, json};

use crate::cli::GuardrailMode;
use crate::config::RuntimeConfig;
use crate::telemetry::TelemetrySink;

#[cfg(test)]
mod tests;

/// The text every placeholder starts with.
pub const PLACEHOLDER_PREFIX: &str = "[REDACTED:";

/// The name the guardrail reports itself by.
pub const GUARDRAIL_NAME: &str = "zavora-secrets";

/// What a redacted value was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SecretKind {
    PrivateKey,
    AnthropicKey,
    OpenAiKey,
    AwsAccessKey,
    AwsSecretKey,
    GithubToken,
    SlackToken,
    GoogleApiKey,
    StripeKey,
    BearerToken,
    ConnectionPassword,
    Credential,
    GuardrailTerm,
}

impl SecretKind {
    /// Every kind, most specific first: when two findings overlap, the earlier
    /// kind names the placeholder.
    pub const ALL: [SecretKind; 13] = [
        SecretKind::PrivateKey,
        SecretKind::AnthropicKey,
        SecretKind::OpenAiKey,
        SecretKind::AwsAccessKey,
        SecretKind::AwsSecretKey,
        SecretKind::GithubToken,
        SecretKind::SlackToken,
        SecretKind::GoogleApiKey,
        SecretKind::StripeKey,
        SecretKind::BearerToken,
        SecretKind::ConnectionPassword,
        SecretKind::Credential,
        SecretKind::GuardrailTerm,
    ];

    /// The kind's name, as placeholders, telemetry and listings spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            SecretKind::PrivateKey => "private-key",
            SecretKind::AnthropicKey => "anthropic-key",
            SecretKind::OpenAiKey => "openai-key",
            SecretKind::AwsAccessKey => "aws-access-key",
            SecretKind::AwsSecretKey => "aws-secret-key",
            SecretKind::GithubToken => "github-token",
            SecretKind::SlackToken => "slack-token",
            SecretKind::GoogleApiKey => "google-api-key",
            SecretKind::StripeKey => "stripe-key",
            SecretKind::BearerToken => "bearer-token",
            SecretKind::ConnectionPassword => "connection-password",
            SecretKind::Credential => "credential",
            SecretKind::GuardrailTerm => "guardrail-term",
        }
    }

    /// The text that replaces a value of this kind: `[REDACTED:<kind>]`.
    ///
    /// # Example
    ///
    /// ```
    /// use zavora_cli::guardrail::secrets::SecretKind;
    ///
    /// assert_eq!(SecretKind::OpenAiKey.placeholder(), "[REDACTED:openai-key]");
    /// ```
    pub fn placeholder(self) -> String {
        format!("{PLACEHOLDER_PREFIX}{}]", self.as_str())
    }
}

impl std::fmt::Display for SecretKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The distinct kinds in `kinds`, most specific first.
pub fn distinct(kinds: &[SecretKind]) -> Vec<SecretKind> {
    let mut out = kinds.to_vec();
    out.sort();
    out.dedup();
    out
}

/// The distinct kinds in `kinds`, as one comma-separated list.
pub fn kind_list(kinds: &[SecretKind]) -> String {
    distinct(kinds)
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `text` with every secret the built-in patterns recognise replaced by
/// `[REDACTED:<kind>]`, and one kind per replacement, in order.
///
/// For assignments only the value is replaced (`API_KEY=[REDACTED:credential]`),
/// so the text keeps its shape. Text without a secret comes back unchanged,
/// and redacting twice changes nothing more.
///
/// # Example
///
/// ```
/// use zavora_cli::guardrail::secrets::{SecretKind, redact};
///
/// let (text, kinds) = redact("DB_PASSWORD=Tr0ub4dor-and-3\nDB_HOST=localhost");
/// assert_eq!(text, "DB_PASSWORD=[REDACTED:credential]\nDB_HOST=localhost");
/// assert_eq!(kinds, vec![SecretKind::Credential]);
/// assert_eq!(redact("let api_key = config.api_key;").1, vec![]);
/// ```
pub fn redact(text: &str) -> (String, Vec<SecretKind>) {
    if is_encoded_data(text) {
        return (text.to_string(), Vec::new());
    }
    apply(text, builtin_spans(text))
}

/// Whether `text` is encoded data on its own: a long run of base64 characters
/// (an image or a document an MCP tool returns), bare or as a `data:` URI. No
/// pattern runs on it, so a chance match can never corrupt the data.
fn is_encoded_data(text: &str) -> bool {
    let payload = match text.strip_prefix("data:") {
        Some(uri) => match uri.split_once(";base64,") {
            Some((media_type, payload)) if !media_type.contains(char::is_whitespace) => payload,
            _ => return false,
        },
        None => text,
    };
    payload.len() >= 512
        && payload.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
        })
}

/// [`redact`] applied to every string of `value`, at any depth. Object keys
/// are kept as they are.
///
/// # Example
///
/// ```
/// use serde_json::json;
/// use zavora_cli::guardrail::secrets::redact_json;
///
/// let (value, kinds) = redact_json(&json!({"env": ["TOKEN=Zm9vYmFyMTIzNDU2Nzg5"]}));
/// assert_eq!(value, json!({"env": ["TOKEN=[REDACTED:credential]"]}));
/// assert_eq!(kinds.len(), 1);
/// ```
pub fn redact_json(value: &Value) -> (Value, Vec<SecretKind>) {
    redact_value_with(value, &|text| redact(text))
}

/// Redacts every string of `value`. A string held under a credential-named key
/// (`{"api_key": "…"}`) is judged with that name, as an assignment is.
fn redact_value_with(
    value: &Value,
    redact_text: &dyn Fn(&str) -> (String, Vec<SecretKind>),
) -> (Value, Vec<SecretKind>) {
    let mut out = value.clone();
    let mut kinds = Vec::new();
    let mut pending: Vec<(&mut Value, Option<&str>)> = vec![(&mut out, None)];
    while let Some((value, key)) = pending.pop() {
        match value {
            Value::String(text) => {
                let (redacted, found) = redact_text(text);
                if !found.is_empty() {
                    *text = redacted;
                    kinds.extend(found);
                } else if key.is_some_and(|key| credential_field(key, text)) {
                    *text = SecretKind::Credential.placeholder();
                    kinds.push(SecretKind::Credential);
                }
            }
            Value::Array(items) => pending.extend(items.iter_mut().map(|item| (item, None))),
            Value::Object(fields) => pending.extend(
                fields
                    .iter_mut()
                    .map(|(key, value)| (value, Some(key.as_str()))),
            ),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    (out, kinds)
}

/// Whether `value`, held under the object key `key`, is a credential.
fn credential_field(key: &str, value: &str) -> bool {
    static CREDENTIAL_KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)^[a-z0-9_.-]*{NAME_SUFFIX}$")).expect("key pattern compiles")
    });
    value.len() >= 8
        && !value.contains(char::is_whitespace)
        && CREDENTIAL_KEY.is_match(key)
        && credential_ok(key, value)
}

/// How many placeholders of a known kind `text` holds.
pub fn placeholder_count(text: &str) -> usize {
    text.match_indices(PLACEHOLDER_PREFIX)
        .filter(|(at, _)| {
            let rest = &text[at + PLACEHOLDER_PREFIX.len()..];
            SecretKind::ALL.iter().any(|kind| {
                rest.starts_with(kind.as_str()) && rest[kind.as_str().len()..].starts_with(']')
            })
        })
        .count()
}

/// The line an approval card adds when it shows redacted arguments.
pub fn card_note(kinds: &[SecretKind]) -> String {
    format!(
        "Contains a redacted credential ({}): the call runs with the real value, which is not \
         shown here, so editing the arguments is off.",
        kind_list(kinds)
    )
}

// ---------------------------------------------------------------------------
// The redactor
// ---------------------------------------------------------------------------

/// The built-in patterns plus your own `guardrail_terms`.
#[derive(Debug, Clone, Default)]
pub struct SecretRedactor {
    terms: Option<Regex>,
}

impl SecretRedactor {
    /// The built-in patterns only.
    pub fn new() -> Self {
        Self::default()
    }

    /// The built-in patterns plus `terms`, matched case-insensitively as whole
    /// words. The built-in default terms (`password`, `secret`, `api key`, …)
    /// are words that describe secrets rather than secrets, so they are left
    /// out: redacting them would rewrite ordinary code.
    ///
    /// # Example
    ///
    /// ```
    /// use zavora_cli::guardrail::secrets::SecretRedactor;
    ///
    /// let redactor = SecretRedactor::with_terms(&["Project Falcon".to_string(), "password".to_string()]);
    /// assert_eq!(redactor.redact("project falcon ships; check_password()").0,
    ///     "[REDACTED:guardrail-term] ships; check_password()");
    /// ```
    pub fn with_terms(terms: &[String]) -> Self {
        let words = |text: &str| {
            text.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        let alternatives = terms
            .iter()
            .map(|term| term.trim())
            .filter(|term| !term.is_empty())
            .filter(|term| {
                !crate::guardrail::DEFAULT_GUARDRAIL_TERMS
                    .iter()
                    .any(|default| default.eq_ignore_ascii_case(term))
            })
            .map(|term| {
                let starts = if words(term) { r"(?-u:\b)" } else { "" };
                let ends = if term
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    r"(?-u:\b)"
                } else {
                    ""
                };
                format!("{starts}{}{ends}", regex::escape(term))
            })
            .collect::<Vec<_>>();
        if alternatives.is_empty() {
            return Self::default();
        }
        match Regex::new(&format!("(?i)(?:{})", alternatives.join("|"))) {
            Ok(regex) => Self { terms: Some(regex) },
            Err(error) => {
                // The terms themselves are not logged: they are what is being hidden.
                tracing::warn!(%error, count = alternatives.len(), "guardrail terms unusable for tool results");
                Self::default()
            }
        }
    }

    /// `text` with every secret replaced, and one kind per replacement.
    pub fn redact(&self, text: &str) -> (String, Vec<SecretKind>) {
        if is_encoded_data(text) {
            return (text.to_string(), Vec::new());
        }
        let mut spans = builtin_spans(text);
        if let Some(terms) = &self.terms {
            spans.extend(terms.find_iter(text).map(|found| Span {
                start: found.start(),
                end: found.end(),
                kind: SecretKind::GuardrailTerm,
            }));
        }
        apply(text, spans)
    }

    /// [`redact`](Self::redact) applied to every string of `value`.
    pub fn redact_json(&self, value: &Value) -> (Value, Vec<SecretKind>) {
        redact_value_with(value, &|text| self.redact(text))
    }
}

/// Redacts the text parts of any content, so the redactor can stand wherever
/// ADK takes a content guardrail.
#[adk_rust::async_trait]
impl Guardrail for SecretRedactor {
    fn name(&self) -> &str {
        GUARDRAIL_NAME
    }

    async fn validate(&self, content: &adk_rust::Content) -> GuardrailResult {
        let mut kinds = Vec::new();
        let parts = content
            .parts
            .iter()
            .map(|part| match part.text() {
                Some(text) => {
                    let (redacted, found) = self.redact(text);
                    if found.is_empty() {
                        part.clone()
                    } else {
                        kinds.extend(found);
                        adk_rust::Part::Text { text: redacted }
                    }
                }
                None => part.clone(),
            })
            .collect();
        if kinds.is_empty() {
            return GuardrailResult::Pass;
        }
        GuardrailResult::transform(
            adk_rust::Content {
                role: content.role.clone(),
                parts,
            },
            format!("redacted {}", kind_list(&kinds)),
        )
    }
}

// ---------------------------------------------------------------------------
// The tool guardrail
// ---------------------------------------------------------------------------

/// The tool guardrail every worker carries: screens each tool result by
/// `guardrail_tool_result_mode`, and refuses a write that would put a
/// placeholder on disk.
///
/// | Mode | A result with a secret |
/// |---|---|
/// | `redact` (default) | Delivered with each secret replaced |
/// | `block` | Withheld whole; the model is told which kinds it held |
/// | `observe` | Delivered unchanged; a warning and a telemetry event name the kinds |
/// | `disabled` | Not screened; the guardrail is not attached |
///
/// Telemetry and logs carry the tool, the kinds and the count, never the value.
#[derive(Debug)]
pub struct SecretGuard {
    mode: GuardrailMode,
    redactor: SecretRedactor,
    telemetry: Option<TelemetrySink>,
}

impl SecretGuard {
    /// A guard in `mode` with `redactor`.
    pub fn new(mode: GuardrailMode, redactor: SecretRedactor) -> Self {
        Self {
            mode,
            redactor,
            telemetry: None,
        }
    }

    /// Reports findings to `telemetry`.
    #[must_use]
    pub fn with_telemetry(mut self, telemetry: TelemetrySink) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    /// The guard `cfg` asks for: its mode and terms, reporting to `telemetry`
    /// (else to a sink of `cfg`'s). Without a configuration: `redact` with the
    /// built-in patterns.
    pub fn for_config(cfg: Option<&RuntimeConfig>, telemetry: Option<&TelemetrySink>) -> Self {
        let Some(cfg) = cfg else {
            return Self::new(GuardrailMode::Redact, SecretRedactor::new());
        };
        let telemetry = telemetry
            .cloned()
            .unwrap_or_else(|| TelemetrySink::new(cfg, "tool-guardrail".to_string()));
        Self::new(
            cfg.guardrail_tool_result_mode,
            SecretRedactor::with_terms(&cfg.guardrail_terms),
        )
        .with_telemetry(telemetry)
    }

    /// The mode results are screened in.
    pub fn mode(&self) -> GuardrailMode {
        self.mode
    }

    /// Refuses a write whose new content holds more placeholders than the text
    /// it replaces: it would write `[REDACTED:…]` where the file had a secret.
    pub fn screen_call(&self, tool: &str, args: &Value) -> ToolGuardrailResult {
        if self.mode == GuardrailMode::Disabled {
            return ToolGuardrailResult::Allow;
        }
        let Some((added, removed)) = placeholder_change(tool, args) else {
            return ToolGuardrailResult::Allow;
        };
        if added <= removed {
            return ToolGuardrailResult::Allow;
        }
        tracing::warn!(
            tool,
            placeholders = added - removed,
            "refused a write that would store a redaction placeholder"
        );
        self.emit(
            "guardrail.tool_call.denied",
            json!({
                "tool": tool,
                "mode": crate::guardrail::guardrail_mode_label(self.mode),
                "reason": "redaction_placeholder",
                "count": added - removed,
            }),
        );
        ToolGuardrailResult::deny(
            format!(
                "the new content contains a redaction placeholder ({PLACEHOLDER_PREFIX}…]) copied \
                 from a redacted tool result; the file holds the real value, which you were not \
                 shown. Change the text around it with {} instead of rewriting it, or ask the \
                 user for the value",
                if tool == "write_file" || tool == crate::tools::FS_WRITE_TOOL_NAME {
                    "edit_file"
                } else {
                    "a smaller edit"
                }
            ),
            Severity::High,
        )
    }

    /// Screens one tool result by the mode.
    pub fn screen_result(&self, tool: &str, result: &Value) -> ToolResultGuardrailResult {
        if self.mode == GuardrailMode::Disabled {
            return ToolResultGuardrailResult::Allow;
        }
        let (redacted, kinds) = self.redactor.redact_json(result);
        if kinds.is_empty() {
            return ToolResultGuardrailResult::Allow;
        }
        let label = crate::guardrail::guardrail_mode_label(self.mode);
        let payload = json!({
            "tool": tool,
            "mode": label,
            "kinds": distinct(&kinds).iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
            "count": kinds.len(),
        });
        let list = kind_list(&kinds);
        match self.mode {
            GuardrailMode::Observe => {
                tracing::warn!(tool, kinds = %list, count = kinds.len(), "tool result holds secrets (observe)");
                self.emit("guardrail.tool_result.observed", payload);
                ToolResultGuardrailResult::Allow
            }
            GuardrailMode::Block => {
                tracing::warn!(tool, kinds = %list, count = kinds.len(), "tool result withheld: it holds secrets");
                self.emit("guardrail.tool_result.blocked", payload);
                ToolResultGuardrailResult::withhold(
                    format!("withheld: the result contains {list}"),
                    Severity::High,
                )
            }
            GuardrailMode::Redact => {
                tracing::info!(tool, kinds = %list, count = kinds.len(), "tool result redacted");
                self.emit("guardrail.tool_result.redacted", payload);
                ToolResultGuardrailResult::revise(redacted, format!("redacted {list}"))
            }
            GuardrailMode::Disabled => ToolResultGuardrailResult::Allow,
        }
    }

    fn emit(&self, event: &str, payload: Value) {
        if let Some(telemetry) = &self.telemetry {
            telemetry.emit(event, payload);
        }
    }
}

#[adk_rust::async_trait]
impl ToolGuardrail for SecretGuard {
    fn name(&self) -> &str {
        GUARDRAIL_NAME
    }

    async fn validate_call(&self, tool_name: &str, args: &Value) -> ToolGuardrailResult {
        self.screen_call(tool_name, args)
    }

    async fn validate_result(
        &self,
        tool_name: &str,
        _args: &Value,
        result: &Value,
    ) -> ToolResultGuardrailResult {
        self.screen_result(tool_name, result)
    }
}

/// The write-back check as the governed path's call screen, for surfaces that
/// drive `authorize_tool_call` themselves (`mcp serve`).
#[adk_rust::async_trait]
impl adk_rust::ToolCallScreen for SecretGuard {
    async fn screen(&self, tool_name: &str, args: &Value) -> std::result::Result<Value, String> {
        match self.screen_call(tool_name, args) {
            ToolGuardrailResult::Deny { reason, .. } => Err(format!(
                "Tool '{tool_name}' blocked by guardrail '{GUARDRAIL_NAME}': {reason}"
            )),
            ToolGuardrailResult::Allow | ToolGuardrailResult::ReviseArgs { .. } => Ok(args.clone()),
        }
    }
}

/// The tool guardrails for an agent: `guard`, or none when its mode is
/// `disabled`.
pub fn guardrail_set(guard: &Arc<SecretGuard>) -> ToolGuardrailSet {
    if guard.mode() == GuardrailMode::Disabled {
        return ToolGuardrailSet::new();
    }
    ToolGuardrailSet::new().with_arc(guard.clone())
}

/// Placeholders a write adds and removes: `None` for a tool that writes no
/// file content.
fn placeholder_change(tool: &str, args: &Value) -> Option<(usize, usize)> {
    let count = |value: Option<&Value>| value.and_then(Value::as_str).map_or(0, placeholder_count);
    match tool {
        "write_file" | crate::tools::FS_WRITE_TOOL_NAME => {
            let patch = args.get("patch");
            Some((
                count(args.get("content")) + count(patch.and_then(|patch| patch.get("replace"))),
                count(patch.and_then(|patch| patch.get("find"))),
            ))
        }
        "edit_file" | crate::tools::FILE_EDIT_TOOL_NAME => {
            let edits = args.get("edits").and_then(Value::as_array);
            let sum = |field: &str| {
                count(args.get(field))
                    + edits.map_or(0, |edits| {
                        edits.iter().map(|edit| count(edit.get(field))).sum()
                    })
            };
            Some((sum("new_string"), sum("old_string")))
        }
        "apply_patch" => {
            let patch = args.get("patch").and_then(Value::as_str).unwrap_or("");
            let (mut added, mut removed) = (0, 0);
            for line in patch.lines() {
                if let Some(line) = line.strip_prefix('+').filter(|_| !line.starts_with("+++")) {
                    added += placeholder_count(line);
                } else if let Some(line) =
                    line.strip_prefix('-').filter(|_| !line.starts_with("---"))
                {
                    removed += placeholder_count(line);
                }
            }
            Some((added, removed))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Patterns
// ---------------------------------------------------------------------------

/// A finding: the bytes `start..end` of the text are a secret of `kind`.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
    kind: SecretKind,
}

enum Matcher {
    /// The whole match is the secret.
    Whole {
        regex: Regex,
        check: fn(&str) -> bool,
    },
    /// Only a value group is the secret; `name` (when the pattern has it) is
    /// what it was assigned to.
    Value {
        regex: Regex,
        groups: &'static [&'static str],
        check: fn(&str, &str) -> bool,
    },
    /// A PEM private key block.
    PrivateKey { begin: Regex, end: Regex },
}

struct Rule {
    kind: SecretKind,
    matcher: Matcher,
}

struct Patterns {
    /// One cheap pattern per rule: a rule runs only on text its entry matches.
    prefilter: RegexSet,
    rules: Vec<Rule>,
}

/// A name a credential is assigned to: one ending in one of these suffixes.
const NAME_SUFFIX: &str = r"(?:(?:api|secret|access|private|encryption|signing|master|auth|client|app|account|license|session|service|admin|deploy|webhook|consumer)[_.-]?key|secret|token|passw(?:or)?d|passphrase)";

/// An unquoted value: no whitespace, quotes, comment marks or code punctuation.
const BARE_VALUE: &str = r#"[^\s"'`#;,(){}\[\]<>]{8,}"#;

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let name = format!(r"(?P<name>[a-z0-9_.-]*?{NAME_SUFFIX})");
    let regex = |pattern: &str| Regex::new(pattern).expect("secret pattern compiles");
    let rules: Vec<(&'static str, Rule)> = vec![
        (
            "PRIVATE KEY",
            Rule {
                kind: SecretKind::PrivateKey,
                matcher: Matcher::PrivateKey {
                    begin: regex(r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----"),
                    end: regex(r"^-----END (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----"),
                },
            },
        ),
        (
            "sk-ant-",
            Rule {
                kind: SecretKind::AnthropicKey,
                matcher: Matcher::Whole {
                    regex: regex(r"(?-u:\b)sk-ant-[A-Za-z0-9_-]{20,}"),
                    check: |found| key_body_ok(&found["sk-ant-".len()..], true),
                },
            },
        ),
        (
            "sk-",
            Rule {
                kind: SecretKind::OpenAiKey,
                matcher: Matcher::Whole {
                    regex: regex(r"(?-u:\b)sk-[A-Za-z0-9_-]{20,}"),
                    check: openai_key_ok,
                },
            },
        ),
        (
            "A[KS]IA",
            Rule {
                kind: SecretKind::AwsAccessKey,
                matcher: Matcher::Whole {
                    regex: regex(r"(?-u:\b)A[KS]IA[A-Z0-9]{16}(?-u:\b)"),
                    check: |found| !found.contains("EXAMPLE") && distinct_chars(&found[4..]) >= 6,
                },
            },
        ),
        (
            r"(?i)secret[_.-]?access[_.-]?key",
            Rule {
                kind: SecretKind::AwsSecretKey,
                matcher: Matcher::Value {
                    regex: regex(
                        r#"(?i)(?-u:\b)(?:aws[_.-]?)?secret[_.-]?access[_.-]?key["']?[ \t]*(?::=|=>|[:=])[ \t]*["']?(?P<v>[A-Za-z0-9/+]{40})(?:[^A-Za-z0-9/+=]|$)"#,
                    ),
                    groups: &["v"],
                    check: |_, value| {
                        !has_placeholder_marker(&value.to_ascii_lowercase())
                            && distinct_chars(value) >= 10
                    },
                },
            },
        ),
        (
            "gh[pousr]_|github_pat_",
            Rule {
                kind: SecretKind::GithubToken,
                matcher: Matcher::Whole {
                    regex: regex(
                        r"(?-u:\b)(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})(?-u:\b)",
                    ),
                    check: |found| {
                        let body = found
                            .strip_prefix("github_pat_")
                            .unwrap_or_else(|| &found[4..]);
                        key_body_ok(body, true)
                    },
                },
            },
        ),
        (
            "xox[abprs]-",
            Rule {
                kind: SecretKind::SlackToken,
                matcher: Matcher::Whole {
                    regex: regex(r"(?-u:\b)xox[abprs]-[A-Za-z0-9-]{10,}"),
                    check: |found| key_body_ok(&found[5..], true),
                },
            },
        ),
        (
            "AIza",
            Rule {
                kind: SecretKind::GoogleApiKey,
                matcher: Matcher::Whole {
                    regex: regex(r"(?-u:\b)AIza[0-9A-Za-z_-]{35}"),
                    check: |found| key_body_ok(&found[4..], false),
                },
            },
        ),
        (
            "[rs]k_(?:live|test)_",
            Rule {
                kind: SecretKind::StripeKey,
                matcher: Matcher::Whole {
                    regex: regex(r"(?-u:\b)[rs]k_(?:live|test)_[0-9A-Za-z]{16,}"),
                    check: |found| key_body_ok(&found[8..], true),
                },
            },
        ),
        (
            "(?i)bearer",
            Rule {
                kind: SecretKind::BearerToken,
                matcher: Matcher::Value {
                    regex: regex(
                        r#"(?i)(?-u:\b)authorization["']?[ \t]*[:=][ \t]*["']?bearer[ \t]+(?P<v>[A-Za-z0-9._~+/=-]{20,})"#,
                    ),
                    groups: &["v"],
                    check: |_, value| key_body_ok(value, true),
                },
            },
        ),
        (
            "://",
            Rule {
                kind: SecretKind::ConnectionPassword,
                matcher: Matcher::Value {
                    regex: regex(
                        r#"(?-u:\b)[A-Za-z][A-Za-z0-9+.-]{1,30}://(?P<name>[^\s:/@?#"'<>\[\]]*):(?P<v>[^\s/@?#"'<>\[\]]+)@"#,
                    ),
                    groups: &["v"],
                    check: connection_password_ok,
                },
            },
        ),
        // Credentials: quoted in any language, `.env`/shell/YAML/INI lines,
        // inline shell assignments, URL query parameters.
        (
            "(?i)key|token|secret|passw|passphrase",
            Rule {
                kind: SecretKind::Credential,
                matcher: Matcher::Value {
                    regex: regex(&format!(
                        r#"(?i)(?-u:\b){name}(?-u:\b)["'`]?[ \t]*(?::=|=>|[:=])[ \t]*(?:"(?P<dq>[^"\s]{{8,}})"|'(?P<sq>[^'\s]{{8,}})')"#
                    )),
                    groups: &["dq", "sq"],
                    check: credential_ok,
                },
            },
        ),
        (
            "(?i)key|token|secret|passw|passphrase",
            Rule {
                kind: SecretKind::Credential,
                matcher: Matcher::Value {
                    // A line may carry the prefix `read_file` (`     3\t`) or
                    // `grep` (`path:3: `) puts before it.
                    regex: regex(&format!(
                        r#"(?im)^[ \t]*(?:\S*?[0-9]+(?::|\t|→|\|)[ \t]*)?(?:export[ \t]+|-[ \t]+)?{name}(?-u:\b)["']?[ \t]*[:=][ \t]*(?P<v>{BARE_VALUE})[ \t]*(?:[#;].*)?\r?$"#
                    )),
                    groups: &["v"],
                    check: credential_ok,
                },
            },
        ),
        (
            "(?i)key|token|secret|passw|passphrase",
            Rule {
                kind: SecretKind::Credential,
                matcher: Matcher::Value {
                    regex: regex(&format!(
                        r#"(?im)(?:^|[ \t])(?:export[ \t]+)?{name}(?-u:\b)=(?P<v>{BARE_VALUE})(?:[ \t]|\r?$)"#
                    )),
                    groups: &["v"],
                    check: credential_ok,
                },
            },
        ),
        (
            "(?i)key|token|secret|passw|passphrase",
            Rule {
                kind: SecretKind::Credential,
                matcher: Matcher::Value {
                    regex: regex(&format!(r#"(?i)[?&]{name}=(?P<v>[^&\s#"'<>]{{8,}})"#)),
                    groups: &["v"],
                    check: credential_ok,
                },
            },
        ),
    ];
    let prefilter =
        RegexSet::new(rules.iter().map(|(prefilter, _)| *prefilter)).expect("prefilter compiles");
    Patterns {
        prefilter,
        rules: rules.into_iter().map(|(_, rule)| rule).collect(),
    }
});

fn builtin_spans(text: &str) -> Vec<Span> {
    let patterns = &*PATTERNS;
    let hits = patterns.prefilter.matches(text);
    let mut spans = Vec::new();
    if !hits.matched_any() {
        return spans;
    }
    for (index, rule) in patterns.rules.iter().enumerate() {
        if !hits.matched(index) {
            continue;
        }
        let push = |spans: &mut Vec<Span>, start: usize, end: usize| {
            spans.push(Span {
                start,
                end,
                kind: rule.kind,
            });
        };
        match &rule.matcher {
            Matcher::Whole { regex, check } => {
                for found in regex.find_iter(text) {
                    if check(found.as_str()) {
                        push(&mut spans, found.start(), found.end());
                    }
                }
            }
            Matcher::Value {
                regex,
                groups,
                check,
            } => {
                // The next search starts where the value ends, not where the
                // match does: the space a match consumed after its value is the
                // space the next assignment on the line starts after.
                let mut at = 0;
                while let Some(captures) = regex.captures_at(text, at) {
                    let Some(value) = groups.iter().find_map(|group| captures.name(group)) else {
                        break;
                    };
                    let name = captures.name("name").map_or("", |name| name.as_str());
                    if check(name, value.as_str()) {
                        push(&mut spans, value.start(), value.end());
                    }
                    at = value.end();
                }
            }
            Matcher::PrivateKey { begin, end } => private_keys(text, begin, end, &mut spans),
        }
    }
    spans
}

/// PEM private key blocks: the header, the base64 body and the footer. A block
/// cut short (no footer) is redacted to the end of its body; a header with no
/// key material after it (a constant in a key parser) is not a key.
fn private_keys(text: &str, begin: &Regex, end: &Regex, spans: &mut Vec<Span>) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(header) = begin.find_at(text, at) {
        let mut cursor = header.end();
        let mut material = 0usize;
        // Bounded by the next `-----`, so every byte is scanned once.
        while cursor < bytes.len() {
            match bytes[cursor] {
                b'-' if bytes[cursor..].starts_with(b"-----") => break,
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' | b'=' => material += 1,
                // Line breaks, escaped ones (`\n` in JSON) and the `Proc-Type:`
                // and `DEK-Info:` headers of an encrypted key.
                b' ' | b'\t' | b'\r' | b'\n' | b'\\' | b':' | b',' | b'-' => {}
                _ => break,
            }
            cursor += 1;
        }
        let mut stop = cursor;
        // An anchored look at a bounded slice: never a scan of the rest.
        let window = &text[cursor..text.floor_char_boundary(cursor + 64)];
        if let Some(footer) = end.find(window) {
            stop = cursor + footer.end();
        } else {
            while stop > header.end() && bytes[stop - 1].is_ascii_whitespace() {
                stop -= 1;
            }
        }
        if material >= 32 {
            spans.push(Span {
                start: header.start(),
                end: stop,
                kind: SecretKind::PrivateKey,
            });
            at = stop.max(header.end());
        } else {
            at = header.end();
        }
    }
}

/// Replaces the spans, merging overlaps so no part of a secret survives.
fn apply(text: &str, mut spans: Vec<Span>) -> (String, Vec<SecretKind>) {
    if spans.is_empty() {
        return (text.to_string(), Vec::new());
    }
    spans.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then(right.end.cmp(&left.end))
            .then(left.kind.cmp(&right.kind))
    });
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start < last.end => {
                last.end = last.end.max(span.end);
                // The most specific kind names the merged value.
                last.kind = last.kind.min(span.kind);
            }
            _ => merged.push(span),
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut kinds = Vec::with_capacity(merged.len());
    let mut copied = 0;
    for span in merged {
        out.push_str(&text[copied..span.start]);
        out.push_str(&span.kind.placeholder());
        kinds.push(span.kind);
        copied = span.end;
    }
    out.push_str(&text[copied..]);
    (out, kinds)
}

// ---------------------------------------------------------------------------
// Checks: is a match a secret, or a placeholder, a reference or a word?
// ---------------------------------------------------------------------------

/// Text that marks a value as a placeholder, an example or test data.
const PLACEHOLDER_MARKERS: &[&str] = &[
    "xxx",
    "***",
    "...",
    "…",
    "<",
    ">",
    "${",
    "$(",
    "{{",
    "}}",
    "%s",
    "your",
    "example",
    "placeholder",
    "changeme",
    "change_me",
    "change-me",
    "redacted",
    "dummy",
    "sample",
    "fake",
    "test",
    "mock",
];

fn has_placeholder_marker(lower: &str) -> bool {
    PLACEHOLDER_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn distinct_chars(text: &str) -> usize {
    let mut seen = [false; 128];
    let mut count = 0;
    for byte in text.bytes().filter(u8::is_ascii) {
        if !seen[byte as usize] {
            seen[byte as usize] = true;
            count += 1;
        }
    }
    count
}

/// The random part of a key with a known prefix: no placeholder text, enough
/// distinct characters, and (for formats that always have them) both letters
/// and digits.
fn key_body_ok(body: &str, letters_and_digits: bool) -> bool {
    if has_placeholder_marker(&body.to_ascii_lowercase()) || distinct_chars(body) < 6 {
        return false;
    }
    !letters_and_digits
        || (body.bytes().any(|byte| byte.is_ascii_digit())
            && body.bytes().any(|byte| byte.is_ascii_alphabetic()))
}

fn openai_key_ok(found: &str) -> bool {
    if found.starts_with("sk-ant-") {
        return false;
    }
    let body = &found["sk-".len()..];
    let prefixed = ["proj-", "svcacct-", "admin-", "or-v1-"]
        .iter()
        .find_map(|prefix| body.strip_prefix(prefix));
    match prefixed {
        Some(body) => key_body_ok(body, true),
        // Without a known prefix a key is one alphanumeric run: `sk-` in a
        // hyphenated name (`sk-spinner-fading-circle`) is not a key.
        None => !body.contains(['-', '_']) && key_body_ok(body, true),
    }
}

fn connection_password_ok(_user: &str, password: &str) -> bool {
    let lower = password.to_ascii_lowercase();
    !has_placeholder_marker(&lower)
        && !matches!(
            lower.as_str(),
            "password" | "pass" | "passwd" | "pwd" | "secret" | "changeme"
        )
        && !password.starts_with(['$', '%', '{'])
}

/// Names that end like a credential name but hold no credential: pagination
/// and protocol tokens, and the special tokens of a tokenizer.
const NOT_CREDENTIAL_NAMES: &[&str] = &[
    "pagetoken",
    "nexttoken",
    "continuationtoken",
    "synctoken",
    "cursortoken",
    "csrftoken",
    "xsrftoken",
    "resumetoken",
    "deltatoken",
    "changetoken",
    "cancellationtoken",
    "canceltoken",
    "requesttoken",
    "idempotencytoken",
    "correlationtoken",
    "maxtoken",
    "eostoken",
    "bostoken",
    "padtoken",
    "unktoken",
    "septoken",
    "clstoken",
    "masktoken",
];

fn credential_ok(name: &str, value: &str) -> bool {
    let normalized = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    if NOT_CREDENTIAL_NAMES
        .iter()
        .any(|excluded| normalized.ends_with(excluded))
    {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    // Placeholders and references: `$TOKEN`, `%TOKEN%`, `@Microsoft.KeyVault(…)`,
    // paths, URLs, secret-manager references.
    if has_placeholder_marker(&lower)
        || value.starts_with(['$', '%', '@', '/', '~', '.'])
        || [
            "http://", "https://", "file:", "env:", "vault:", "op://", "ref+",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || value.eq_ignore_ascii_case(name)
    {
        return false;
    }
    // Another variable's name (`OPENAI_API_KEY`) or a setting in code
    // (`settings.secret_key2`); a JWT is dotted too, but starts `eyJ`.
    if is_screaming_snake(value) || (is_dotted_identifier(value) && !value.starts_with("eyJ")) {
        return false;
    }
    let has_letter = value.bytes().any(|byte| byte.is_ascii_alphabetic());
    let has_digit = value.bytes().any(|byte| byte.is_ascii_digit());
    let has_symbol = value
        .bytes()
        .any(|byte| byte.is_ascii_punctuation() && !matches!(byte, b'-' | b'_' | b'.'));
    // A word (`required`, `my-app-secret`) or a number is not a secret.
    has_letter && (has_digit || has_symbol) && distinct_chars(value) >= 5
}

fn is_screaming_snake(value: &str) -> bool {
    let mut parts = value.split('_');
    let first = parts.next().unwrap_or_default();
    let mut rest = parts.peekable();
    rest.peek().is_some()
        && first.starts_with(|c: char| c.is_ascii_uppercase())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        && rest.all(|part| !part.is_empty())
}

fn is_dotted_identifier(value: &str) -> bool {
    let segments = value.split('.').collect::<Vec<_>>();
    segments.len() >= 2
        && segments.iter().all(|segment| {
            segment.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}
