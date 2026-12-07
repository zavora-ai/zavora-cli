//! The tool surface: every tool a turn offers, assembled once.
//!
//! Tools used to be assembled, filtered — and then appended to again: the
//! browser toolset and `tool_search` were added after the allow/deny filter
//! and escaped it. So the surface is a builder that [`ToolSurface::seal`]
//! consumes. `seal` returns a [`ResolvedRuntimeTools`] whose tool vector is
//! private with no mutating accessor, which makes a post-seal addition a
//! compile error rather than a review question. Every call to a sealed tool is
//! decided on the governed tool path.
//!
//! Requirements 6.2, 6.3, 7.1, 7.2; Correctness Property 2.

use std::collections::BTreeSet;
use std::sync::Arc;

use adk_rust::prelude::*;

use crate::config::RuntimeConfig;
use crate::governance::rules::PermissionPolicy;
use crate::tool_policy::{
    PermissionRules, ToolPattern, filter_tools_by_policy, make_provider_safe_tool_names,
};

/// A tool, and whether it was discovered from an MCP server rather than
/// compiled into the binary.
struct Candidate {
    tool: Arc<dyn Tool>,
    from_mcp: bool,
}

/// Mutable accumulator for the turn's tool surface.
///
/// Every `add_*` method takes and returns `self`, so the builder reads as a
/// pipeline and cannot be reused after sealing.
pub struct ToolSurface {
    candidates: Vec<Candidate>,
    connect_failures: Vec<crate::mcp::McpConnectFailure>,
}

impl ToolSurface {
    pub fn new() -> Self {
        Self {
            candidates: Vec::new(),
            connect_failures: Vec::new(),
        }
    }

    /// Record servers that were configured but could not be reached, so the
    /// active surface can say so instead of silently offering fewer tools.
    pub fn add_connect_failures(mut self, failures: Vec<crate::mcp::McpConnectFailure>) -> Self {
        self.connect_failures.extend(failures);
        self
    }

    fn push_all(mut self, tools: Vec<Arc<dyn Tool>>, from_mcp: bool) -> Self {
        self.candidates
            .extend(tools.into_iter().map(|tool| Candidate { tool, from_mcp }));
        self
    }

    /// Tools compiled into the binary.
    pub fn add_builtins(self) -> Self {
        self.push_all(crate::tools::build_builtin_tools(), false)
    }

    /// Durable local subagent controls. These capture the resolved runtime
    /// configuration so detached workers inherit the same profile and catalog.
    pub fn add_agent_supervisor(self, cfg: &RuntimeConfig) -> Self {
        self.push_all(crate::tools::agent_supervisor::build_tools(cfg), false)
    }

    /// Tools behind optional features that drive a remote or out-of-process
    /// surface.
    pub async fn add_feature_gated(self) -> Self {
        #[allow(unused_mut)]
        let mut surface = self;

        #[cfg(feature = "browser")]
        {
            // Initialization is deliberate and eager: a lazily initialized tool
            // that is offered to a model before its backend exists answers
            // "not initialized" forever. Requirement 6.4.
            match crate::tools::browser::get_browser().await {
                Ok(session) => {
                    let browser_tools = crate::tools::browser::build_browser_tools(session);
                    tracing::info!(count = browser_tools.len(), "Browser tools loaded");
                    surface = surface.push_all(browser_tools, false);
                }
                Err(error) => {
                    tracing::warn!(%error, "browser tools unavailable");
                }
            }
        }

        #[cfg(feature = "lsp")]
        {
            // The `lsp` tool is registered by `build_builtin_tools`, but its
            // manager is lazy. Without this the tool always answered
            // `not_initialized`. Requirement 6.4.
            if crate::tools::lsp::init_manager() {
                tracing::info!("LSP manager initialized");
            } else {
                tracing::debug!("no .zavora/lsp.json; LSP tool will report not_initialized");
            }
        }

        surface
    }

    /// Tools discovered from MCP servers.
    pub fn add_mcp(self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.push_all(tools, true)
    }

    /// Register the keyword discovery tool when the surface is large enough for
    /// a model to lose track of it.
    ///
    /// It searches the assembled set rather than a pre-enforcement snapshot,
    /// which is why it belongs here and not after `seal`.
    pub fn add_discovery_tool(mut self, threshold: usize) -> Self {
        if self.candidates.len() <= threshold {
            return self;
        }

        let searchable = self
            .candidates
            .iter()
            .map(|candidate| Arc::clone(&candidate.tool))
            .collect::<Vec<_>>();

        let searches = std::sync::Arc::new(crate::tools::tool_search::SearchBudget::new(4));
        let search_tool = FunctionTool::new(
            "tool_search",
            "Search available tools by keyword. Use only when you need a tool that isn't in your current set: \
             core tools (read_file, write_file, edit_file, apply_patch, bash, glob, grep) are already available — call them \
             directly instead of searching for them. Search at most twice per task. \
             Args: query (required, space-separated keywords to match against tool names and descriptions). \
             Returns matching tool names, descriptions, and parameter schemas.",
            move |_ctx, args| {
                let tools_ref = searchable.clone();
                let searches = searches.clone();
                async move {
                    // Hard loop guard: after a few searches the model almost
                    // certainly already has a fitting tool; make it use one.
                    if let Err(refusal) = searches.charge() {
                        return Ok(refusal);
                    }
                    let query = args
                        .get("query")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    Ok(crate::tools::tool_search::tool_search_response(
                        query, &tools_ref,
                    ))
                }
            },
        )
        .with_read_only(true)
        .with_concurrency_safe(true);

        self.candidates.push(Candidate {
            tool: Arc::new(search_tool),
            from_mcp: false,
        });
        self
    }

    /// The single assembly point: filter, alias, freeze. Every call to a tool
    /// of the sealed surface is decided by the governed tool path (the run's
    /// policy, the harness's mode table, the surface's prompter).
    ///
    /// Nothing may be added after this returns.
    pub fn seal(mut self, cfg: &RuntimeConfig) -> ResolvedRuntimeTools {
        let mcp_names = self
            .candidates
            .iter()
            .filter(|candidate| candidate.from_mcp)
            .map(|candidate| candidate.tool.name().to_string())
            .collect::<BTreeSet<_>>();
        let built_in_count = self
            .candidates
            .iter()
            .filter(|candidate| !candidate.from_mcp)
            .count();

        let connect_failures = std::mem::take(&mut self.connect_failures);
        let assembled = self
            .candidates
            .into_iter()
            .map(|candidate| candidate.tool)
            .collect::<Vec<_>>();
        let assembled_count = assembled.len();

        let rules = effective_permission_rules(cfg);

        // Deny rules drop tools outright: the agent's `deny_tools`, and profile
        // `always_deny` patterns that name a tool. Content-scoped denials
        // (`execute_bash:rm *`) and asks are decided call by call on the
        // governed tool path, through the policy built below.
        let sealed =
            filter_tools_by_policy(assembled, &cfg.agent_allow_tools, &cfg.agent_deny_tools)
                .into_iter()
                .filter(|tool| !rules.denies_tool(tool.name()))
                .collect::<Vec<_>>();

        // Rules are validated when the configuration loads, so a translation
        // failure here means a surface built around that check: refuse every
        // call rather than run without the rules.
        let permission_policy = PermissionPolicy::from_rules(&rules).unwrap_or_else(|error| {
            tracing::error!(%error, "permission rules could not be enforced; refusing every tool call");
            PermissionPolicy::fail_closed(error.to_string())
        });

        tracing::info!(
            built_in_tools = built_in_count,
            mcp_tools = mcp_names.len(),
            assembled_tools = assembled_count,
            total_tools = sealed.len(),
            agent_allow_tools = cfg.agent_allow_tools.len(),
            agent_deny_tools = cfg.agent_deny_tools.len(),
            "Sealed runtime toolset"
        );

        // Provider APIs impose a narrower function-name grammar than MCP does:
        // the model sees a valid, collision-safe alias, and the permission
        // policy maps it back to the configured name. Re-key the MCP names to
        // those aliases.
        let is_mcp = sealed
            .iter()
            .map(|tool| mcp_names.contains(tool.name()))
            .collect::<Vec<_>>();
        let configured_names = sealed
            .iter()
            .map(|tool| tool.name().to_string())
            .collect::<Vec<_>>();
        let sealed = make_provider_safe_tool_names(sealed);
        // Rules name tools as configured (`mcp:docs:search`); the governed path
        // sees the alias the model called (`mcp__docs__search`).
        let aliases = sealed
            .iter()
            .zip(configured_names)
            .filter(|(tool, configured)| tool.name() != configured.as_str())
            .map(|(tool, configured)| (tool.name().to_string(), configured))
            .collect::<std::collections::BTreeMap<_, _>>();
        let permission_policy = Arc::new(permission_policy.with_names(aliases));
        let mcp_names = sealed
            .iter()
            .zip(is_mcp)
            .filter(|(_, is_mcp)| *is_mcp)
            .map(|(tool, _)| tool.name().to_string())
            .collect();

        ResolvedRuntimeTools {
            tools: sealed,
            mcp_tool_names: mcp_names,
            connect_failures,
            permission_policy,
        }
    }
}

impl Default for ToolSurface {
    fn default() -> Self {
        Self::new()
    }
}

/// Profile permission rules merged with the legacy per-tool flags.
pub(crate) fn effective_permission_rules(cfg: &RuntimeConfig) -> PermissionRules {
    let rules = &cfg.permission_rules;

    let mut always_allow: Vec<ToolPattern> = rules.always_allow.clone();
    let always_deny: Vec<ToolPattern> = rules.always_deny.clone();
    let mut always_ask: Vec<ToolPattern> = rules.always_ask.clone();

    // Legacy approve_tool → always_allow, require_confirm_tool → always_ask.
    for name in &cfg.approve_tool {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            always_allow.push(ToolPattern(trimmed.to_string()));
        }
    }
    for name in &cfg.require_confirm_tool {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            always_ask.push(ToolPattern(trimmed.to_string()));
        }
    }

    // `always` asks before every call, reads included.
    if cfg.tool_confirmation_mode == crate::cli::ToolConfirmationMode::Always {
        always_ask.push(ToolPattern("*".to_string()));
    }

    PermissionRules {
        always_allow,
        always_deny,
        always_ask,
    }
}

/// The sealed tool surface for a turn.
///
/// Fields are private on purpose. Property 2 is enforced by visibility: there
/// is no `push`, `extend`, `insert`, or `&mut` accessor, so code that tries to
/// add a tool after enforcement does not compile.
///
/// `Clone` is safe here: a clone of a sealed surface is still sealed.
#[derive(Clone)]
pub struct ResolvedRuntimeTools {
    tools: Vec<Arc<dyn Tool>>,
    mcp_tool_names: BTreeSet<String>,
    connect_failures: Vec<crate::mcp::McpConnectFailure>,
    /// Profile `always_deny`/`always_ask` rules for the governed tool path,
    /// keyed by the names on this surface.
    permission_policy: Arc<PermissionPolicy>,
}

impl ResolvedRuntimeTools {
    /// The permission-rule policy every run over this surface is governed by.
    pub fn permission_policy(&self) -> Arc<PermissionPolicy> {
        self.permission_policy.clone()
    }

    pub fn tools(&self) -> &[Arc<dyn Tool>] {
        &self.tools
    }

    pub fn mcp_tool_names(&self) -> &BTreeSet<String> {
        &self.mcp_tool_names
    }

    /// Servers that were configured and enabled but could not be reached.
    pub fn connect_failures(&self) -> &[crate::mcp::McpConnectFailure] {
        &self.connect_failures
    }

    /// A one-line summary per unreachable server, for display on any surface.
    pub fn connect_failure_report(&self) -> Vec<String> {
        self.connect_failures
            .iter()
            .map(|failure| {
                if failure.target.is_empty() {
                    format!("{}: {}", failure.server, failure.error)
                } else {
                    format!("{} ({}): {}", failure.server, failure.target, failure.error)
                }
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn names(&self) -> BTreeSet<String> {
        self.tools
            .iter()
            .map(|tool| tool.name().to_string())
            .collect()
    }

    /// Create a strictly narrower surface for a delegated agent. This can only
    /// remove tools from an already sealed parent surface, so it cannot bypass
    /// profile policy.
    pub fn restricted(&self, allow_patterns: &[String], deny_patterns: &[String]) -> Self {
        let tools = filter_tools_by_policy(self.tools.clone(), allow_patterns, deny_patterns);
        let names = tools
            .iter()
            .map(|tool| tool.name().to_string())
            .collect::<BTreeSet<_>>();
        let mut mcp_tool_names = self.mcp_tool_names.clone();
        mcp_tool_names.retain(|name| names.contains(name));
        Self {
            tools,
            mcp_tool_names,
            connect_failures: self.connect_failures.clone(),
            permission_policy: self.permission_policy.clone(),
        }
    }

    /// Construct a surface directly. Test-only: production code must go through
    /// [`ToolSurface::seal`] so enforcement cannot be skipped.
    #[cfg(test)]
    pub fn for_test(tools: Vec<Arc<dyn Tool>>, mcp_tool_names: BTreeSet<String>) -> Self {
        Self {
            tools,
            mcp_tool_names,
            connect_failures: Vec::new(),
            permission_policy: Arc::new(
                PermissionPolicy::from_rules(&PermissionRules::default())
                    .expect("empty rules translate"),
            ),
        }
    }
}

/// Assemble and seal the tool surface for the current configuration.
pub async fn resolve_runtime_tools(cfg: &RuntimeConfig) -> ResolvedRuntimeTools {
    let (mcp_tools, connect_failures) = crate::mcp::discover_mcp_tools_reporting(cfg).await;

    ToolSurface::new()
        .add_builtins()
        .add_agent_supervisor(cfg)
        .add_feature_gated()
        .await
        .add_mcp(mcp_tools)
        .add_connect_failures(connect_failures)
        .add_discovery_tool(DISCOVERY_TOOL_THRESHOLD)
        .seal(cfg)
}

/// Above this many tools, a model benefits from keyword discovery.
const DISCOVERY_TOOL_THRESHOLD: usize = 15;
