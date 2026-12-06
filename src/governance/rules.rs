//! Profile `permission_rules` as an ADK-Rust policy layer.
//!
//! `always_deny` and `always_ask` patterns (and `require_confirm_tool`, which
//! is an ask) are translated once into a `DeclarativePolicy` and evaluated by
//! `authorize_tool_call` on every call, before any approval is consulted.
//! `always_allow` and `approve_tool` are approvals, not policy: they stay with
//! the confirmation wrapper.
//!
//! `DeclarativePolicy` decides by the first matching rule, so the order of the
//! emitted rules is what makes deny win: every deny rule, then every ask rule,
//! then allow for everything else.

use std::collections::BTreeMap;
use std::sync::Arc;

use adk_rust::{ArgPredicate, DeclarativePolicy, PolicyDecision, PolicyRule, ToolPolicyRequest};
use serde_json::Value;

use crate::tool_policy::{PermissionRules, ToolPattern};

/// Name the policy carries, so ADK-Rust audit records cite
/// `tool_policy:zavora-permission-rules`.
pub const PERMISSION_POLICY_REF: &str = "zavora-permission-rules";

/// Where translated patterns and errors come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleList {
    AlwaysDeny,
    AlwaysAsk,
}

impl RuleList {
    fn key(self) -> &'static str {
        match self {
            RuleList::AlwaysDeny => "permission_rules.always_deny",
            RuleList::AlwaysAsk => "permission_rules.always_ask (or require_confirm_tool)",
        }
    }
}

/// A pattern the policy grammar cannot express.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleError {
    /// The content part has a `*` before its end. Content matches exactly, or
    /// by prefix with one trailing `*`.
    UnsupportedContentGlob { list: RuleList, pattern: String },
    /// The tool has no argument a content pattern can be matched against.
    NoContentArgument { list: RuleList, pattern: String },
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuleError::UnsupportedContentGlob { list, pattern } => write!(
                f,
                "invalid permission rule '{pattern}' in {}: a content pattern may end in one '*' \
                 (a prefix, such as 'execute_bash:git push*' or 'fs_write:.github/*') or have \
                 none (an exact value); a '*' anywhere else is not supported. Replace it with a \
                 prefix or with one rule per exact value (docs/PERMISSIONS.md, \"Patterns\").",
                list.key()
            ),
            RuleError::NoContentArgument { list, pattern } => {
                let tool = split_pattern(pattern).0;
                write!(
                    f,
                    "invalid permission rule '{pattern}' in {}: '{tool}' has no argument a \
                     content pattern can match. Content patterns apply to execute_bash (the \
                     command), fs_read and fs_write (the path) and file_edit (the file_path); \
                     name the tool alone to cover all of its calls.",
                    list.key()
                )
            }
        }
    }
}

impl std::error::Error for RuleError {}

/// JSON pointer of the argument a `tool:content` pattern matches.
pub fn content_pointer(tool: &str) -> Option<&'static str> {
    match tool {
        crate::tools::EXECUTE_BASH_TOOL_NAME => Some("/command"),
        crate::tools::FS_READ_TOOL_NAME | crate::tools::FS_WRITE_TOOL_NAME => Some("/path"),
        crate::tools::FILE_EDIT_TOOL_NAME => Some("/file_path"),
        _ => None,
    }
}

/// Splits a pattern into its tool glob and optional content.
///
/// MCP tool names carry `:` themselves, so `mcp:docs:search` and `mcp:docs:*`
/// name tools; they are never read as tool `mcp` with content `docs:search`.
pub fn split_pattern(pattern: &str) -> (&str, Option<&str>) {
    if pattern.starts_with("mcp:") {
        return (pattern, None);
    }
    match pattern.split_once(':') {
        Some((tool, content)) => (tool, Some(content)),
        None => (pattern, None),
    }
}

fn translate(
    list: RuleList,
    pattern: &ToolPattern,
    decision: PolicyDecision,
) -> Result<PolicyRule, RuleError> {
    let raw = pattern.0.trim();
    let (tool, content) = split_pattern(raw);
    let mut rule = PolicyRule::new(tool, decision);
    if let Some(content) = content {
        let pointer = content_pointer(tool).ok_or_else(|| RuleError::NoContentArgument {
            list,
            pattern: raw.to_string(),
        })?;
        let predicate = match content.find('*') {
            None => ArgPredicate::equals(pointer, Value::String(content.to_string())),
            Some(star) if star + 1 == content.len() => {
                ArgPredicate::starts_with(pointer, &content[..star])
            }
            Some(_) => {
                return Err(RuleError::UnsupportedContentGlob {
                    list,
                    pattern: raw.to_string(),
                });
            }
        };
        rule = rule.when(predicate);
    }
    Ok(rule)
}

/// Checks that every `always_deny` and `always_ask` pattern can be enforced.
///
/// # Errors
///
/// Returns the first pattern the policy grammar cannot express.
pub fn validate(rules: &PermissionRules) -> Result<(), RuleError> {
    PermissionPolicy::from_rules(rules).map(|_| ())
}

/// The permission-rule layer of the governed tool path.
///
/// Evaluates the translated rules on the name a tool was configured under
/// (`mcp:docs:search`), not the provider-safe alias the model calls
/// (`mcp__docs__search`), and, for the shell, on the whole command and on each
/// command of a list or pipeline.
#[derive(Debug, Clone)]
pub struct PermissionPolicy {
    rules: Arc<DeclarativePolicy>,
    /// Provider-safe alias to the configured tool name.
    names: Arc<BTreeMap<String, String>>,
    /// Set when the rules could not be translated: every call is refused.
    invalid: Option<String>,
}

impl PermissionPolicy {
    /// Translates `rules` into a policy.
    ///
    /// # Errors
    ///
    /// Returns the first pattern the policy grammar cannot express.
    pub fn from_rules(rules: &PermissionRules) -> Result<Self, RuleError> {
        let mut builder = DeclarativePolicy::builder().name(PERMISSION_POLICY_REF);
        for pattern in &rules.always_deny {
            builder = builder.rule(translate(
                RuleList::AlwaysDeny,
                pattern,
                PolicyDecision::deny(format!("denied by permission rule '{}'", pattern.0.trim())),
            )?);
        }
        for pattern in &rules.always_ask {
            builder = builder.rule(translate(
                RuleList::AlwaysAsk,
                pattern,
                PolicyDecision::require_approval(format!(
                    "permission rule '{}' asks before this call",
                    pattern.0.trim()
                )),
            )?);
        }
        Ok(Self {
            rules: Arc::new(builder.default_decision(PolicyDecision::Allow).build()),
            names: Arc::default(),
            invalid: None,
        })
    }

    /// A policy that refuses every call with `reason`, for rules that could not
    /// be translated where no error can be returned.
    pub fn fail_closed(reason: impl Into<String>) -> Self {
        Self {
            rules: Arc::new(
                DeclarativePolicy::builder()
                    .name(PERMISSION_POLICY_REF)
                    .build(),
            ),
            names: Arc::default(),
            invalid: Some(reason.into()),
        }
    }

    /// Records the configured name behind each provider-safe alias.
    #[must_use]
    pub fn with_names(mut self, names: BTreeMap<String, String>) -> Self {
        self.names = Arc::new(names);
        self
    }

    /// The configured name of the tool the model called as `name`.
    pub fn canonical_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.names.get(name).map(String::as_str).unwrap_or(name)
    }

    /// Decides one call: deny, require approval, or allow.
    pub fn decide(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        if let Some(reason) = &self.invalid {
            return PolicyDecision::deny(reason.clone());
        }
        let mut request = request.clone();
        request.tool_name = self.canonical_name(&request.tool_name).to_string();
        let mut decision = self.rules.decide(&request);
        if request.tool_name == crate::tools::EXECUTE_BASH_TOOL_NAME
            && let Some(command) = request.args.get("command").and_then(Value::as_str)
        {
            for candidate in shell_rule_candidates(command) {
                let mut segment = request.clone();
                segment.args = serde_json::json!({ "command": candidate });
                decision = decision.stricter(self.rules.decide(&segment));
            }
        }
        decision
    }
}

#[adk_rust::async_trait]
impl adk_rust::ToolPolicy for PermissionPolicy {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        self.decide(request)
    }

    fn policy_ref(&self) -> Option<String> {
        Some(PERMISSION_POLICY_REF.to_string())
    }
}

/// The whole command, then each command of a list or pipeline, each also with
/// the program's directory removed (`/bin/rm -r x` becomes `rm -r x`).
///
/// Shell rules stay best-effort: a command can always be spelled in a form no
/// pattern anticipates (`sh -c ...`, `find -delete`).
pub(crate) fn shell_rule_candidates(command: &str) -> Vec<String> {
    let mut candidates = vec![command.trim().to_string()];
    let split = command
        .replace("&&", "\n")
        .replace("||", "\n")
        .replace([';', '|', '&'], "\n");
    for segment in split
        .lines()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
    {
        candidates.push(segment.to_string());
        let (program, rest) = segment
            .split_once(char::is_whitespace)
            .unwrap_or((segment, ""));
        if let Some((_, base)) = program.rsplit_once('/') {
            candidates.push(format!("{base} {rest}").trim().to_string());
        }
    }
    candidates
}
