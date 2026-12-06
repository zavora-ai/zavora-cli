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
/// Examples: `github_ops.*` matches `github_ops.issue_create`,
///           `execute_bash.rm_*` matches `execute_bash.rm_rf`.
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

    /// Forwarded for the same reason as on `ConfirmingTool`: an alias must not
    /// change what a tool is allowed to do. Requirement 7.3.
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
// Permission rules (layered permission system)
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

/// A permission rule pattern in the form "tool_name:content_pattern" or just "tool_name".
/// Examples: "fs_read:*", "execute_bash:git status*", "fs_write:/etc/*"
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

/// Permission decision from rule matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Deny,
    Ask,
    /// No rule matched — fall through to default behavior.
    NoMatch,
}

/// Layered permission rules. First match wins across always_deny → always_allow → always_ask.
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
    pub fn is_empty(&self) -> bool {
        self.always_allow.is_empty() && self.always_deny.is_empty() && self.always_ask.is_empty()
    }

    /// Evaluate rules for a tool call. Returns the first matching decision.
    /// Check order: deny → allow → ask (deny takes precedence).
    pub fn evaluate(&self, tool_name: &str, content: Option<&str>) -> PermissionDecision {
        // Deny first (highest priority)
        if self
            .always_deny
            .iter()
            .any(|p| p.matches(tool_name, content))
        {
            return PermissionDecision::Deny;
        }
        // Allow
        if self
            .always_allow
            .iter()
            .any(|p| p.matches(tool_name, content))
        {
            return PermissionDecision::Allow;
        }
        // Ask
        if self
            .always_ask
            .iter()
            .any(|p| p.matches(tool_name, content))
        {
            return PermissionDecision::Ask;
        }
        PermissionDecision::NoMatch
    }

    /// The `always_deny` pattern that refuses this call, if any.
    ///
    /// For the shell, the content is tried whole and as each command of a list
    /// or pipeline, with the program's directory dropped, so `execute_bash:rm *`
    /// also refuses `cd x && /bin/rm -r y`. Shell rules remain best-effort: a
    /// command can always be spelled in a way no pattern anticipates.
    pub fn denying_pattern(&self, tool_name: &str, content: Option<&str>) -> Option<&ToolPattern> {
        let candidates = match content {
            Some(content) if tool_name == crate::tools::EXECUTE_BASH_TOOL_NAME => {
                shell_rule_candidates(content)
            }
            Some(content) => vec![content.to_string()],
            None => Vec::new(),
        };
        self.always_deny.iter().find(|pattern| {
            pattern.matches(tool_name, None)
                || candidates
                    .iter()
                    .any(|candidate| pattern.matches(tool_name, Some(candidate)))
        })
    }

    /// True when an `always_deny` pattern names the tool itself, so the tool is
    /// removed from the surface rather than refused call by call.
    pub fn denies_tool(&self, tool_name: &str) -> bool {
        self.always_deny
            .iter()
            .any(|pattern| pattern.matches(tool_name, None))
    }

    /// Merge another set of rules (overlay takes precedence by being checked first).
    pub fn merge_overlay(&self, overlay: &PermissionRules) -> PermissionRules {
        let mut merged = overlay.clone();
        merged
            .always_allow
            .extend(self.always_allow.iter().cloned());
        merged.always_deny.extend(self.always_deny.iter().cloned());
        merged.always_ask.extend(self.always_ask.iter().cloned());
        merged
    }
}

/// The whole command, then each command of a list or pipeline, each also with
/// the program's directory removed (`/bin/rm -r x` becomes `rm -r x`).
fn shell_rule_candidates(command: &str) -> Vec<String> {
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

/// Where a tool came from. Provenance cannot be read off the `Tool` trait, so
/// the surface builder records it when the tool is added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolProvenance {
    /// Compiled into the binary.
    BuiltIn,
    /// Compiled in behind an optional feature that drives a remote surface.
    FeatureGated,
    /// Contributed by an installed plugin package.
    Plugin,
    /// Discovered from an MCP server at runtime.
    Mcp,
}

/// What a tool can do to the world. Derived from the tool itself rather than
/// from a hand-maintained name list, so registering a new tool cannot
/// accidentally create an unguarded path.
///
/// Requirement 7.3; Correctness Property 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolClass {
    /// Observes state without changing it. Auto-approvable.
    ReadOnly,
    /// Mutates the filesystem, a repository, or a process.
    Mutating,
    /// Sends data off the machine. Never auto-approved, in any mode.
    NetworkEgress,
}

impl ToolClass {
    /// True when this class may run without an explicit approval.
    ///
    /// `NetworkEgress` answers false even though a fetch mutates nothing
    /// locally: the developer's data leaving the machine is the consequential
    /// act, and it cannot be undone once it has happened.
    pub fn is_auto_approvable(self) -> bool {
        matches!(self, ToolClass::ReadOnly)
    }
}

/// Built-in tools that send data off the machine.
///
/// This list names egress, not read/write, so it does not duplicate the
/// classification that `Tool::is_read_only()` already carries. Adding a tool
/// here is the only way to declare local-egress intent for a built-in.
pub const NETWORK_EGRESS_TOOLS: &[&str] = &["web_fetch", "github_ops"];

/// Classify a tool from its own declared capability plus its provenance.
///
/// Order matters. Egress is checked first because a tool can be read-only in
/// the local sense and still exfiltrate: `web_fetch` mutates nothing on disk.
/// Anything arriving from outside the binary — an MCP server, a plugin, a
/// feature-gated remote surface such as the browser — is treated as egress
/// because its blast radius is not knowable from here.
pub fn classify(tool: &Arc<dyn Tool>, provenance: ToolProvenance) -> ToolClass {
    let name = tool.name();

    if NETWORK_EGRESS_TOOLS.contains(&name) {
        return ToolClass::NetworkEgress;
    }

    match provenance {
        ToolProvenance::Mcp | ToolProvenance::Plugin | ToolProvenance::FeatureGated => {
            return ToolClass::NetworkEgress;
        }
        ToolProvenance::BuiltIn => {}
    }

    if tool.is_read_only() {
        ToolClass::ReadOnly
    } else {
        ToolClass::Mutating
    }
}

// StubTool moved to tests.rs — not needed in production code.
