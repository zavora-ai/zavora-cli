//! The tool surface and its single enforcement point.
//!
//! Tools used to be assembled, filtered, wrapped — and then appended to again.
//! Two additions landed after enforcement: `tool_search` and, more seriously,
//! the browser toolset, which escaped both confirmation and allow/deny policy
//! entirely. Patching those two call sites would have left the next one free to
//! reintroduce the bug.
//!
//! So the surface is a builder that [`ToolSurface::seal`] consumes. `seal`
//! returns a [`ResolvedRuntimeTools`] whose tool vector is private with no
//! mutating accessor, which makes a post-enforcement addition a compile error
//! rather than a review question.
//!
//! Requirements 6.2, 6.3, 7.1, 7.2; Correctness Properties 2 and 5.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use adk_rust::prelude::*;

use crate::cli::ToolConfirmationMode;
use crate::config::RuntimeConfig;
use crate::governance::rules::PermissionPolicy;
use crate::tool_policy::{
    PermissionDecision, PermissionRules, ToolClass, ToolPattern, ToolProvenance, classify,
    filter_tools_by_policy, make_provider_safe_tool_names,
};
use crate::tools::confirming::{ConfirmingTool, SurfaceGuard};

/// A tool plus the provenance the builder recorded for it.
struct Candidate {
    tool: Arc<dyn Tool>,
    provenance: ToolProvenance,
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

    fn push_all(mut self, tools: Vec<Arc<dyn Tool>>, provenance: ToolProvenance) -> Self {
        self.candidates
            .extend(tools.into_iter().map(|tool| Candidate { tool, provenance }));
        self
    }

    /// Tools compiled into the binary.
    pub fn add_builtins(self) -> Self {
        self.push_all(crate::tools::build_builtin_tools(), ToolProvenance::BuiltIn)
    }

    /// Durable local subagent controls. These capture the resolved runtime
    /// configuration so detached workers inherit the same profile and catalog.
    pub fn add_agent_supervisor(self, cfg: &RuntimeConfig) -> Self {
        self.push_all(
            crate::tools::agent_supervisor::build_tools(cfg),
            ToolProvenance::BuiltIn,
        )
    }

    /// Tools behind optional features that drive a remote or out-of-process
    /// surface. Classified as egress because their blast radius is not knowable
    /// from here.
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
                    surface = surface.push_all(browser_tools, ToolProvenance::FeatureGated);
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

    /// Tools contributed by installed plugin packages.
    pub fn add_plugin_contributed(self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.push_all(tools, ToolProvenance::Plugin)
    }

    /// Tools discovered from MCP servers.
    pub fn add_mcp(self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.push_all(tools, ToolProvenance::Mcp)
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
             core tools (fs_read, fs_write, file_edit, execute_bash, glob, grep) are already available — call them \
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
            provenance: ToolProvenance::BuiltIn,
        });
        self
    }

    /// The single enforcement point: classify, filter, decide, wrap, freeze.
    ///
    /// Nothing may be added after this returns.
    pub fn seal(mut self, cfg: &RuntimeConfig) -> ResolvedRuntimeTools {
        // Bind hooks to this sealed surface. A process-global executor lets one
        // parallel agent overwrite another agent's policy between sealing and
        // execution, so wrappers retain their own immutable executor instead.
        let hook_executor: Option<Arc<crate::hooks::HookExecutor>> = if cfg.hooks.is_empty() {
            None
        } else {
            let configured = cfg.hooks.values().map(Vec::len).sum::<usize>();
            tracing::info!(
                hooks = configured,
                "binding lifecycle hooks to tool surface"
            );
            Some(Arc::new(crate::hooks::HookExecutor::new(cfg.hooks.clone())))
        };

        let mut classes = BTreeMap::<String, ToolClass>::new();
        let mut mcp_names = BTreeSet::<String>::new();
        let mut built_in_count = 0usize;

        for candidate in &self.candidates {
            let name = candidate.tool.name().to_string();
            classes.insert(
                name.clone(),
                classify(&candidate.tool, candidate.provenance),
            );
            match candidate.provenance {
                ToolProvenance::Mcp => {
                    mcp_names.insert(name);
                }
                ToolProvenance::BuiltIn => built_in_count += 1,
                _ => {}
            }
        }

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
        let permitted =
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

        let guard = SurfaceGuard {
            hook_executor,
            plan_mode: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let plan_mode = guard.plan_mode.clone();

        let wrapped = permitted
            .into_iter()
            .map(|tool| {
                let name = tool.name().to_string();
                let class = classes
                    .get(&name)
                    .copied()
                    // A tool that appeared without being classified is a bug in
                    // the builder. Fail closed.
                    .unwrap_or(ToolClass::Mutating);
                wrap_for_policy(tool, class, &rules, cfg, guard.clone())
            })
            .collect::<Vec<_>>();

        tracing::info!(
            built_in_tools = built_in_count,
            mcp_tools = mcp_names.len(),
            assembled_tools = assembled_count,
            total_tools = wrapped.len(),
            agent_allow_tools = cfg.agent_allow_tools.len(),
            agent_deny_tools = cfg.agent_deny_tools.len(),
            "Sealed runtime toolset"
        );

        // Provider APIs impose a narrower function-name grammar than MCP does.
        // Apply the portable alias outside the policy wrapper so policy, hooks,
        // and execution retain the original name while the model sees a valid,
        // collision-safe name. Re-key provenance metadata to those aliases.
        let metadata = wrapped
            .iter()
            .map(|tool| {
                let name = tool.name();
                (
                    classes.get(name).copied().unwrap_or(ToolClass::Mutating),
                    mcp_names.contains(name),
                )
            })
            .collect::<Vec<_>>();
        let configured_names = wrapped
            .iter()
            .map(|tool| tool.name().to_string())
            .collect::<Vec<_>>();
        let wrapped = make_provider_safe_tool_names(wrapped);
        // Rules name tools as configured (`mcp:docs:search`); the governed path
        // sees the alias the model called (`mcp__docs__search`).
        let aliases = wrapped
            .iter()
            .zip(configured_names)
            .filter(|(tool, configured)| tool.name() != configured.as_str())
            .map(|(tool, configured)| (tool.name().to_string(), configured))
            .collect::<std::collections::BTreeMap<_, _>>();
        let permission_policy = Arc::new(permission_policy.with_names(aliases));
        classes.clear();
        mcp_names.clear();
        for (tool, (class, is_mcp)) in wrapped.iter().zip(metadata) {
            classes.insert(tool.name().to_string(), class);
            if is_mcp {
                mcp_names.insert(tool.name().to_string());
            }
        }

        ResolvedRuntimeTools {
            tools: wrapped,
            classes,
            mcp_tool_names: mcp_names,
            connect_failures,
            plan_mode,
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

    // With the governed core, `always` asks before every call, reads included.
    if crate::governance::GOVERNED_CORE
        && cfg.tool_confirmation_mode == crate::cli::ToolConfirmationMode::Always
    {
        always_ask.push(ToolPattern("*".to_string()));
    }

    PermissionRules {
        always_allow,
        always_deny,
        always_ask,
    }
}

/// Decide how a single tool is wrapped.
///
/// `ToolClass::NetworkEgress` is never returned unwrapped, in any confirmation
/// mode. That is what closes the `web_fetch` gap without a name list, and it is
/// why an explicit `always_allow` rule still yields a display wrap rather than
/// a bare tool.
fn wrap_for_policy(
    tool: Arc<dyn Tool>,
    class: ToolClass,
    rules: &PermissionRules,
    cfg: &RuntimeConfig,
    guard: SurfaceGuard,
) -> Arc<dyn Tool> {
    let name = tool.name();

    match rules.evaluate(name, None) {
        // The developer allowed it explicitly, so do not prompt — but egress
        // and mutation stay visible, and deny and PLAN rules still apply.
        PermissionDecision::Allow => ConfirmingTool::wrap_display_only_guarded(tool, guard),
        // Name-level denials are filtered out before wrapping. A surviving deny
        // rule targets content patterns, so per-call denial happens at execute time.
        PermissionDecision::Deny | PermissionDecision::Ask => {
            ConfirmingTool::wrap_guarded(tool, guard)
        }
        PermissionDecision::NoMatch => {
            if class.is_auto_approvable() {
                return ConfirmingTool::wrap_display_only_guarded(tool, guard);
            }
            match cfg.tool_confirmation_mode {
                // Local mutation of the developer's own workspace is what
                // `never` skips. Egress is confirmed in every mode.
                ToolConfirmationMode::Never if class == ToolClass::Mutating => {
                    ConfirmingTool::wrap_display_only_guarded(tool, guard)
                }
                ToolConfirmationMode::Always
                | ToolConfirmationMode::McpOnly
                | ToolConfirmationMode::Never => ConfirmingTool::wrap_guarded(tool, guard),
            }
        }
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
    classes: BTreeMap<String, ToolClass>,
    mcp_tool_names: BTreeSet<String>,
    connect_failures: Vec<crate::mcp::McpConnectFailure>,
    plan_mode: Arc<std::sync::atomic::AtomicBool>,
    /// Profile `always_deny`/`always_ask` rules for the governed tool path,
    /// keyed by the names on this surface.
    permission_policy: Arc<PermissionPolicy>,
}

impl ResolvedRuntimeTools {
    /// Enforce PLAN mode on every tool of this surface: calls that could change
    /// files or run mutating commands are refused until it is switched off.
    /// The permission-rule policy every run over this surface is governed by.
    pub fn permission_policy(&self) -> Arc<PermissionPolicy> {
        self.permission_policy.clone()
    }

    pub fn set_plan_mode(&self, enabled: bool) {
        self.plan_mode
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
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
    /// provenance classification, confirmation wrappers, hooks, or profile
    /// policy.
    pub fn restricted(&self, allow_patterns: &[String], deny_patterns: &[String]) -> Self {
        let tools = filter_tools_by_policy(self.tools.clone(), allow_patterns, deny_patterns);
        let names = tools
            .iter()
            .map(|tool| tool.name().to_string())
            .collect::<BTreeSet<_>>();
        let mut classes = self.classes.clone();
        classes.retain(|name, _| names.contains(name));
        let mut mcp_tool_names = self.mcp_tool_names.clone();
        mcp_tool_names.retain(|name| names.contains(name));
        Self {
            tools,
            classes,
            mcp_tool_names,
            connect_failures: self.connect_failures.clone(),
            plan_mode: self.plan_mode.clone(),
            permission_policy: self.permission_policy.clone(),
        }
    }

    /// Recorded class for a tool, or `None` if it is not on this surface.
    pub fn class_of(&self, name: &str) -> Option<ToolClass> {
        self.classes.get(name).copied()
    }

    /// Construct a surface directly. Test-only: production code must go through
    /// [`ToolSurface::seal`] so enforcement cannot be skipped.
    #[cfg(test)]
    pub fn for_test(tools: Vec<Arc<dyn Tool>>, mcp_tool_names: BTreeSet<String>) -> Self {
        let classes = tools
            .iter()
            .map(|tool| {
                let provenance = if mcp_tool_names.contains(tool.name()) {
                    ToolProvenance::Mcp
                } else {
                    ToolProvenance::BuiltIn
                };
                (tool.name().to_string(), classify(tool, provenance))
            })
            .collect();
        Self {
            tools,
            classes,
            mcp_tool_names,
            connect_failures: Vec::new(),
            plan_mode: Arc::new(std::sync::atomic::AtomicBool::new(false)),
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
