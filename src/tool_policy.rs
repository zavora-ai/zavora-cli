use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use adk_rust::Result as AdkResult;
use adk_rust::prelude::*;
use async_trait::async_trait;
use serde_json::Value;

// ---------------------------------------------------------------------------
// Wildcard pattern matching (simple glob: `*` matches any char sequence)
// ---------------------------------------------------------------------------

/// Match a tool name against a pattern that may contain `*` wildcards.
/// Examples: `mcp:docs:*` matches `mcp:docs:search`, `*_file` matches
/// `write_file`.
pub fn matches_wildcard(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut remaining = name;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            if !remaining.starts_with(part) {
                return false;
            }
            remaining = &remaining[part.len()..];
        } else if i == parts.len() - 1 {
            if !remaining.ends_with(part) {
                return false;
            }
            return true;
        } else {
            match remaining.find(part) {
                Some(pos) => remaining = &remaining[pos + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// Check if any pattern in the list matches the given tool name.
pub fn any_pattern_matches(patterns: &[&str], name: &str) -> bool {
    patterns.iter().any(|p| matches_wildcard(p, name))
}

// ---------------------------------------------------------------------------
// Tool alias wrapper
// ---------------------------------------------------------------------------

/// Wraps an existing `Tool` and presents it under a different name.
pub struct AliasedTool {
    alias: String,
    inner: Arc<dyn Tool>,
}

impl AliasedTool {
    pub fn new(alias: String, inner: Arc<dyn Tool>) -> Self {
        Self { alias, inner }
    }
}

#[async_trait]
impl Tool for AliasedTool {
    fn name(&self) -> &str {
        &self.alias
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn enhanced_description(&self) -> String {
        self.inner.enhanced_description()
    }

    fn is_long_running(&self) -> bool {
        self.inner.is_long_running()
    }

    /// An alias must not change what a tool is allowed to do. Requirement 7.3.
    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    fn parameters_schema(&self) -> Option<Value> {
        self.inner.parameters_schema()
    }

    fn response_schema(&self) -> Option<Value> {
        self.inner.response_schema()
    }

    // Who published the tool and what it declares are forwarded too. The
    // governed path classifies a call and binds an approval by the tool's
    // `origin` (`mcp:<server>` for MCP tools) and declared effect; without
    // these an MCP tool behind an alias looked like a trusted built-in, and an
    // approval for one server's tool could match another server's.
    fn is_builtin(&self) -> bool {
        self.inner.is_builtin()
    }

    fn annotations(&self) -> Option<&Value> {
        self.inner.annotations()
    }

    fn origin(&self) -> &str {
        self.inner.origin()
    }

    fn required_scopes(&self) -> &[&str] {
        self.inner.required_scopes()
    }

    fn effect(&self) -> adk_rust::ToolEffect {
        self.inner.effect()
    }

    fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
        self.inner.timeout_override()
    }

    fn batch_group(&self) -> Option<adk_rust::BatchGroup> {
        self.inner.batch_group()
    }

    fn is_agent_delegation(&self) -> bool {
        self.inner.is_agent_delegation()
    }

    fn egress(&self, args: &Value) -> adk_rust::egress::ToolEgress {
        self.inner.egress(args)
    }

    fn approval_evidence(&self, args: &Value) -> Vec<adk_rust::Evidence> {
        self.inner.approval_evidence(args)
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> AdkResult<Value> {
        self.inner.execute(ctx, args).await
    }
}

// ---------------------------------------------------------------------------
// Apply aliases to a set of discovered tools
// ---------------------------------------------------------------------------

/// Rename tools according to alias mappings. Keys are original names, values
/// are the desired alias. Tools not in the map pass through unchanged.
pub fn apply_tool_aliases(
    tools: Vec<Arc<dyn Tool>>,
    aliases: &HashMap<String, String>,
) -> Vec<Arc<dyn Tool>> {
    if aliases.is_empty() {
        return tools;
    }
    tools
        .into_iter()
        .map(|tool| {
            if let Some(alias) = aliases.get(tool.name()) {
                tracing::info!(
                    original = tool.name(),
                    alias = alias.as_str(),
                    "Aliased MCP tool"
                );
                Arc::new(AliasedTool::new(alias.clone(), tool)) as Arc<dyn Tool>
            } else {
                tool
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Provider-safe names
// ---------------------------------------------------------------------------

/// Widest portable function-name contract across the supported model APIs.
pub const PROVIDER_TOOL_NAME_MAX_LEN: usize = 64;

fn provider_name_candidate(name: &str) -> String {
    let mut candidate = String::with_capacity(name.len());
    let mut replacing = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            candidate.push(character);
            replacing = false;
        } else if !replacing {
            // Two underscores keep namespace boundaries visible while remaining
            // valid for OpenAI, Gemini, Anthropic, and compatible providers.
            candidate.push_str("__");
            replacing = true;
        }
    }
    if candidate.is_empty() {
        candidate.push_str("tool");
    }
    candidate
}

fn provider_name_with_hash(candidate: &str, identity: &str) -> String {
    let digest = format!("{:x}", md5::compute(identity.as_bytes()));
    let suffix = format!("__{}", &digest[..12]);
    let keep = PROVIDER_TOOL_NAME_MAX_LEN - suffix.len();
    let mut shortened = candidate[..candidate.len().min(keep)].to_string();
    shortened.push_str(&suffix);
    shortened
}

/// Present tools to model providers under deterministic portable names.
///
/// Policy, hooks, and execution stay on the wrapped inner tool's original name;
/// only the provider-facing alias changes. Colliding sanitized names and names
/// longer than 64 bytes receive a stable digest suffix.
pub fn make_provider_safe_tool_names(tools: Vec<Arc<dyn Tool>>) -> Vec<Arc<dyn Tool>> {
    let candidates = tools
        .iter()
        .map(|tool| provider_name_candidate(tool.name()))
        .collect::<Vec<_>>();
    let mut candidate_counts = HashMap::<String, usize>::new();
    for candidate in &candidates {
        *candidate_counts.entry(candidate.clone()).or_default() += 1;
    }

    let mut used = HashSet::<String>::new();
    let mut occurrences = HashMap::<String, usize>::new();
    tools
        .into_iter()
        .zip(candidates)
        .map(|(tool, candidate)| {
            let original = tool.name().to_string();
            let collision = candidate_counts
                .get(&candidate)
                .copied()
                .unwrap_or_default()
                > 1;
            let mut safe = candidate.clone();

            if collision || safe.len() > PROVIDER_TOOL_NAME_MAX_LEN || used.contains(&safe) {
                let occurrence = occurrences.entry(original.clone()).or_default();
                loop {
                    let identity = if *occurrence == 0 {
                        original.clone()
                    } else {
                        format!("{original}#{}", *occurrence)
                    };
                    *occurrence += 1;
                    safe = provider_name_with_hash(&candidate, &identity);
                    if !used.contains(&safe) {
                        break;
                    }
                }
            }
            used.insert(safe.clone());

            if safe == original {
                tool
            } else {
                Arc::new(AliasedTool::new(safe, tool)) as Arc<dyn Tool>
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Filter tools by allow/deny with wildcard support
// ---------------------------------------------------------------------------

/// Retain only tools matching at least one allow pattern. If allow list is
/// empty, all tools pass through. Deny patterns are applied after allow and
/// take precedence — a tool matching both allow and deny is denied.
pub fn filter_tools_by_policy(
    tools: Vec<Arc<dyn Tool>>,
    allow_patterns: &[String],
    deny_patterns: &[String],
) -> Vec<Arc<dyn Tool>> {
    let allow: Vec<&str> = allow_patterns
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let deny: Vec<&str> = deny_patterns
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    tools
        .into_iter()
        .filter(|tool| {
            let name = tool.name();
            let allowed = allow.is_empty() || any_pattern_matches(&allow, name);
            let denied = !deny.is_empty() && any_pattern_matches(&deny, name);
            if denied {
                tracing::debug!(tool = name, "Tool denied by deny_tools policy");
            }
            allowed && !denied
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Permission rules: the profile's `permission_rules` table
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

/// A permission rule pattern: `tool` or `tool:content`, such as `read_file`,
/// `bash:git status*` or `write_file:docs/*`. `governance::rules` translates
/// rules into the governed tool path's policy; prompters and the approval
/// reviewer match `--approve-tool` patterns with [`ToolPattern::matches`].
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(transparent)]
pub struct ToolPattern(pub String);

impl ToolPattern {
    /// Check if this pattern matches a tool call.
    /// Pattern format: "tool_glob" or "tool_glob:content_glob"
    ///
    /// The whole pattern is tried as a tool name first, because MCP tool names
    /// contain `:` themselves (`mcp:server:tool`). Only then is it read as
    /// `tool:content`, at each `:` in turn.
    pub fn matches(&self, tool_name: &str, content: Option<&str>) -> bool {
        if matches_wildcard(&self.0, tool_name) {
            return true;
        }
        let Some(content) = content else {
            return false;
        };
        self.0.match_indices(':').any(|(index, _)| {
            matches_wildcard(&self.0[..index], tool_name)
                && matches_wildcard(&self.0[index + 1..], content)
        })
    }
}

/// The profile's `permission_rules`: deny rules refuse a call whatever else
/// approves it, ask rules hold it for a person, and allow rules become
/// standing approvals (`docs/PERMISSIONS.md`).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PermissionRules {
    #[serde(default)]
    pub always_allow: Vec<ToolPattern>,
    #[serde(default)]
    pub always_deny: Vec<ToolPattern>,
    #[serde(default)]
    pub always_ask: Vec<ToolPattern>,
}

impl PermissionRules {
    /// True when an `always_deny` pattern names the tool itself, so the tool is
    /// removed from the surface rather than refused call by call.
    pub fn denies_tool(&self, tool_name: &str) -> bool {
        self.always_deny
            .iter()
            .any(|pattern| pattern.matches(tool_name, None))
    }
}
