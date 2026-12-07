//! Release-gate tests for the sealed tool surface.
//!
//! These assert the correctness properties from `.kiro/specs/v2-vision`
//! that keep a whole defect class out of the runtime, rather than checking
//! individual known bugs.

use std::collections::BTreeSet;

use crate::cli::ToolConfirmationMode;
use crate::config::RuntimeConfig;
use crate::governance::WorkMode;
use crate::tool_surface::{ResolvedRuntimeTools, ToolSurface};
use crate::tools::build_builtin_tools;

fn base_config() -> RuntimeConfig {
    crate::test_support::base_cfg()
}

/// Property 2: nothing may be added to the surface after `seal`.
///
/// Visibility does the real enforcement — `ResolvedRuntimeTools` has no
/// mutating accessor, so a post-seal `extend` is a compile error. This asserts
/// the complementary runtime fact: every tool the builder assembled is present
/// after sealing, so no addition was quietly dropped or appended out of band.
#[test]
fn sealing_preserves_every_assembled_tool() {
    let cfg = base_config();
    let assembled = build_builtin_tools();
    let assembled_names = assembled
        .iter()
        .map(|tool| tool.name().to_string())
        .collect::<BTreeSet<_>>();

    let sealed = ToolSurface::new().add_builtins().seal(&cfg);

    assert_eq!(
        sealed.names(),
        assembled_names,
        "sealing changed the tool set"
    );
    assert_eq!(sealed.len(), assembled.len());
}

/// Property 2: the discovery tool searches the sealed set, so it must be part
/// of that set rather than appended afterwards.
#[test]
fn discovery_tool_joins_the_surface_before_sealing() {
    let cfg = base_config();
    let sealed = ToolSurface::new()
        .add_builtins()
        // Threshold 0 forces registration regardless of built-in count.
        .add_discovery_tool(0)
        .seal(&cfg);

    assert!(
        sealed.names().contains("tool_search"),
        "tool_search missing from the sealed surface: {:?}",
        sealed.names()
    );
}

/// Deny rules must reach every tool on the surface regardless of provenance.
#[test]
fn deny_rules_apply_to_the_whole_surface() {
    let mut cfg = base_config();
    cfg.agent_deny_tools = vec!["github_ops".to_string()];

    let sealed = ToolSurface::new().add_builtins().seal(&cfg);

    assert!(
        !sealed.names().contains("github_ops"),
        "a denied tool survived sealing: {:?}",
        sealed.names()
    );
}

/// Property 3: every callable name the system prompt advertises must be
/// registered in the runtime.
///
/// This is the regression guard for the three phantom agents the v2 prompt
/// carried — `file_search_agent`, `sequential_agent` and `quality_agent` — none
/// of which was ever registered. It audits the real prompt against the real
/// surface, so reintroducing an unregistered name fails the build.
#[test]
fn the_system_prompt_advertises_no_phantom_tools() {
    use crate::prompt_surface::PromptSurface;
    use crate::runner::ORCHESTRATOR_INSTRUCTION;

    let cfg = base_config();
    let sealed = ToolSurface::new()
        .add_builtins()
        .add_discovery_tool(0)
        .seal(&cfg);

    // Agents registered as sub-agents or agent tools rather than as built-ins.
    let agent_names = [
        "time_agent",
        "memory_agent",
        "search_agent",
        "artifact_agent",
        "developer_agent",
        "research_agent",
        "operations_agent",
        "reviewer_agent",
        "plan_work",
    ];

    let surface = PromptSurface::new(&sealed, &agent_names);
    if let Err(phantoms) = surface.assert_no_phantoms(ORCHESTRATOR_INSTRUCTION) {
        panic!(
            "the system prompt advertises {} tool(s) the runtime does not register: {:#?}",
            phantoms.len(),
            phantoms
        );
    }
}

/// The specific phantoms that shipped in v2 must stay gone.
#[test]
fn the_removed_placeholder_agents_are_not_advertised() {
    use crate::runner::ORCHESTRATOR_INSTRUCTION;

    for removed in ["file_search_agent", "sequential_agent", "quality_agent"] {
        assert!(
            !ORCHESTRATOR_INSTRUCTION.contains(removed),
            "'{removed}' was deleted from the runtime but is still named in the prompt"
        );
    }
}

/// Requirement 7.8: a configured `pre_tool` hook reaches the harness, which
/// runs it inside its policy for every call its matcher names, whatever the
/// tool. The process test `a_pre_tool_hook_blocks_a_call_through_the_hook_shim`
/// runs one end to end.
#[test]
fn a_pre_tool_hook_reaches_the_harness_for_every_tool_it_names() {
    use crate::hooks::{HookConfig, HookPoint};

    let mut cfg = base_config();
    cfg.hooks.insert(
        HookPoint::PreTool,
        vec![
            HookConfig {
                command: "exit 2".to_string(),
                timeout_ms: 5_000,
                max_output: 4_096,
                matcher: None,
            },
            HookConfig {
                command: "exit 2".to_string(),
                timeout_ms: 5_000,
                max_output: 4_096,
                matcher: Some("mcp:docs:*".to_string()),
            },
        ],
    );
    let set = crate::governed::hook_set(&cfg, false).expect("the user's hooks reach the harness");
    let pre = set
        .for_event(adk_harness::hooks::HookEvent::PreTool)
        .collect::<Vec<_>>();
    // No matcher: every call. An MCP matcher: the configured name and the alias.
    assert!(pre.iter().any(|spec| spec.matcher.is_none()), "{pre:?}");
    for tool in ["mcp__docs__search", "github_ops", "write_file"] {
        assert!(pre.iter().any(|spec| spec.matches(tool)), "{tool}");
    }
    assert_eq!(
        pre.iter()
            .filter(|spec| spec.matches("mcp__docs__search"))
            .count(),
        2
    );
}

/// Hooks belong to the agent whose configuration names them: one agent's
/// hooks never reach another's worker, even in the same process.
#[test]
fn hook_policy_stays_with_its_own_agent() {
    use crate::hooks::{HookConfig, HookPoint};

    let mut blocked_cfg = base_config();
    blocked_cfg.hooks.insert(
        HookPoint::PreTool,
        vec![HookConfig {
            command: "exit 2".to_string(),
            timeout_ms: 5_000,
            max_output: 4_096,
            matcher: None,
        }],
    );
    let open_cfg = base_config();
    assert!(crate::governed::hook_set(&blocked_cfg, false).is_some());
    assert!(crate::governed::hook_set(&open_cfg, false).is_none());
}

/// Requirement 6.5: a conditionally attached agent must be absent from the
/// prompt, not advertised and then stripped.
///
/// `search_agent` is only registered with `--provider gemini`. Before the agent
/// section was generated from the registry, every OpenAI session logged an
/// error and removed the line after the fact.
#[test]
fn the_agent_section_names_only_registered_agents() {
    use crate::prompt_surface::PromptSurface;
    use crate::runner::AGENT_CATALOGUE_FOR_TEST;

    // A surface without search_agent, as on any non-Gemini provider.
    let without_search = PromptSurface::from_names([
        "time_agent",
        "memory_agent",
        "plan_work",
        "artifact_agent",
        "developer_agent",
        "research_agent",
        "operations_agent",
        "reviewer_agent",
    ]);
    let section = without_search.render_section(AGENT_CATALOGUE_FOR_TEST);
    // Match the bullet, not a bare substring: "research_agent" contains
    // "search_agent".
    assert!(
        !section.contains("- search_agent:"),
        "search_agent was advertised without being registered: {section}"
    );
    assert!(section.contains("- developer_agent:"), "{section}");
    // Nothing in the rendered section can be a phantom, by construction.
    assert_eq!(without_search.audit(&section), vec![]);

    // With it registered, it appears.
    let with_search = PromptSurface::from_names(["search_agent", "time_agent"]);
    let section = with_search.render_section(AGENT_CATALOGUE_FOR_TEST);
    assert!(section.contains("- search_agent:"), "{section}");
    assert_eq!(with_search.audit(&section), vec![]);
}

/// Requirement 13.2: sub-agents must not be described as callable tools.
///
/// Regression for an observed failure: with all nine agents in one "call as
/// tools" list, a single prompt produced three `transfer_to_agent` hops
/// (assistant → artifact_agent → operations_agent) and no work tool at all.
/// Transferring hands over the turn, so a specialist that reads "call as tools"
/// transfers onward instead of finishing.
#[test]
fn agent_tools_and_specialists_are_described_separately() {
    use crate::runner::{AGENT_TOOL_CATALOGUE_FOR_TEST, SUBAGENT_CATALOGUE_FOR_TEST};

    let tool_names: Vec<&str> = AGENT_TOOL_CATALOGUE_FOR_TEST
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let specialist_names: Vec<&str> = SUBAGENT_CATALOGUE_FOR_TEST
        .iter()
        .map(|(name, _)| *name)
        .collect();

    // The two mechanisms must not overlap: a name is either a tool or a
    // transfer target, never both.
    for name in &tool_names {
        assert!(
            !specialist_names.contains(name),
            "'{name}' appears in both catalogues"
        );
    }

    // Only genuinely tool-backed agents may be called.
    assert_eq!(
        tool_names,
        vec!["time_agent", "memory_agent", "plan_work"],
        "the tool catalogue must contain only Tool-backed agents"
    );

    // Every specialist is a sub_agent reached via transfer.
    for name in [
        "artifact_agent",
        "developer_agent",
        "operations_agent",
        "reviewer_agent",
    ] {
        assert!(
            specialist_names.contains(&name),
            "'{name}' is registered as a sub-agent but missing from the specialist catalogue"
        );
    }
}

fn find_tool(surface: &ResolvedRuntimeTools, name: &str) -> std::sync::Arc<dyn adk_rust::Tool> {
    surface
        .tools()
        .iter()
        .find(|tool| tool.name() == name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} is registered"))
}

/// D-M3: a profile `always_deny` naming a tool removes it, and a content
/// pattern refuses matching calls even when the tool is explicitly approved.
/// The refusal is made on the governed tool path, with the run config every
/// Zavora runner receives, before the call reaches the tool.
#[tokio::test]
async fn profile_deny_rules_win_over_approval() {
    use crate::tool_policy::ToolPattern;

    let mut cfg = base_config();
    cfg.permission_rules.always_deny = vec![
        ToolPattern("fs_write".into()),
        ToolPattern("execute_bash:rm *".into()),
    ];
    cfg.approve_tool = vec!["execute_bash".into(), "fs_write".into()];
    let sealed = ToolSurface::new().add_builtins().seal(&cfg);

    let mut run_config = crate::runner::governed_run_config(&cfg, &sealed);
    // Every approval source says yes, as `--always-approve` does.
    run_config.tool_confirmation_handler =
        Some(std::sync::Arc::new(crate::test_support::ApprovesEverything));
    // Keep the process kill switch out of a test that runs beside others.
    run_config.governance = vec![adk_rust::GovernanceControl::new()];
    let gate = adk_rust::ToolGate::new(
        &run_config,
        "assistant",
        "inv-1",
        adk_rust::ApprovalScope::new("zavora", "u", "s"),
    );
    let shell: std::sync::Arc<dyn adk_rust::Tool> = std::sync::Arc::new(
        adk_rust::prelude::FunctionTool::new("bash", "a shell", |_ctx, _args| async move {
            Ok(serde_json::json!({ "ran": true }))
        }),
    );
    let write: std::sync::Arc<dyn adk_rust::Tool> = std::sync::Arc::new(
        adk_rust::prelude::FunctionTool::new("write_file", "a write", |_ctx, _args| async move {
            Ok(serde_json::json!({ "ran": true }))
        }),
    );
    let call = adk_rust::GovernedCall::for_tool(
        write.as_ref(),
        "call-w",
        serde_json::json!({ "path": "a.txt", "content": "x" }),
    );
    assert!(
        matches!(
            adk_rust::authorize_tool_call(&gate, call).await,
            Ok(adk_rust::ToolAuthorization::Refuse { .. })
        ),
        "a tool-level deny on fs_write refuses write_file"
    );
    for command in [
        "rm -r target/stage1-deny-probe",
        "cd target && rm -r stage1-deny-probe",
        "/bin/rm -r target/stage1-deny-probe",
    ] {
        let call = adk_rust::GovernedCall::for_tool(
            shell.as_ref(),
            "call-1",
            serde_json::json!({ "command": command }),
        );
        match adk_rust::authorize_tool_call(&gate, call).await {
            Ok(adk_rust::ToolAuthorization::Refuse { reason, .. }) => assert!(
                reason.contains("denied by permission rule 'execute_bash:rm *'"),
                "'{command}': {reason}"
            ),
            other => panic!("'{command}' was not refused: {other:?}"),
        }
    }
}

/// D-M2: an approval naming an MCP tool by the name in the error message
/// (`mcp:server:tool`) matches it; the `tool:content` form keeps working.
#[test]
fn approval_patterns_match_mcp_tool_names() {
    use crate::tool_policy::ToolPattern;

    // `--approve-tool` patterns, as the prompter matches them.
    let named = ToolPattern("mcp:tiny:echo".into());
    assert!(named.matches("mcp:tiny:echo", None));
    assert!(!named.matches("mcp:tiny:other", None));

    let content = ToolPattern("execute_bash:git status*".into());
    assert!(!content.matches("execute_bash", None));
    assert!(content.matches("execute_bash", Some("git status --short")));

    assert!(ToolPattern("*".into()).matches("mcp:tiny:echo", None));
}

/// D-m13: `tool_confirmation_mode = never` starts sessions in AUTO, where
/// local edits run without asking and tools that leave the machine still ask
/// (`governed::tests::auto_mode_runs_edits_and_asks_before_tools_that_leave_the_machine`
/// runs both through the worker).
#[test]
fn never_mode_skips_confirmation_for_local_mutation_only() {
    use adk_harness::{HarnessMode, ModeCell, TableRow, decision_cell};
    let mut cfg = base_config();
    cfg.tool_confirmation_mode = ToolConfirmationMode::Never;
    assert_eq!(cfg.default_mode(), WorkMode::Auto);
    assert_eq!(
        decision_cell(HarnessMode::Auto, TableRow::Edit),
        ModeCell::Allow
    );
    assert_eq!(
        decision_cell(HarnessMode::Auto, TableRow::ExternalOther),
        ModeCell::Ask
    );
    // `github_ops` declares no read-only access, so the harness classes it
    // with the external tools that ask.
    let sealed = ToolSurface::new().add_builtins().seal(&cfg);
    assert!(!find_tool(&sealed, "github_ops").is_read_only());
}

/// A stand-in for a tool an MCP server publishes: its publisher, effect,
/// annotations, timeout and delegation marker are what the governed path reads.
struct PublishedTool;

#[async_trait::async_trait]
impl adk_rust::Tool for PublishedTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "echoes"
    }

    fn origin(&self) -> &str {
        "mcp:mcp:tiny"
    }

    fn effect(&self) -> adk_rust::ToolEffect {
        adk_rust::ToolEffect::ReadOnly
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn annotations(&self) -> Option<&serde_json::Value> {
        static ANNOTATIONS: std::sync::LazyLock<serde_json::Value> =
            std::sync::LazyLock::new(|| serde_json::json!({ "readOnlyHint": true }));
        Some(&ANNOTATIONS)
    }

    fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
        Some(Some(std::time::Duration::from_secs(7)))
    }

    fn is_agent_delegation(&self) -> bool {
        true
    }

    async fn execute(
        &self,
        _ctx: std::sync::Arc<dyn adk_rust::ToolContext>,
        args: serde_json::Value,
    ) -> adk_rust::Result<serde_json::Value> {
        Ok(args)
    }
}

/// F7: the configured MCP name (`mcp:tiny:echo`) and the provider-safe alias
/// (`mcp__tiny__echo`) both keep what the tool declares,
/// so the governed path classifies and fingerprints the real publisher, and
/// permission rules still match the configured name.
#[test]
fn wrappers_and_aliases_keep_the_tools_origin_effect_and_annotations() {
    use crate::tool_policy::{AliasedTool, ToolPattern};

    let published: std::sync::Arc<dyn adk_rust::Tool> = std::sync::Arc::new(AliasedTool::new(
        "mcp:tiny:echo".to_string(),
        std::sync::Arc::new(PublishedTool),
    ));
    let mut cfg = base_config();
    cfg.permission_rules.always_ask = vec![ToolPattern("mcp:tiny:echo".into())];
    let sealed = ToolSurface::new().add_mcp(vec![published]).seal(&cfg);
    let tool = find_tool(&sealed, "mcp__tiny__echo");

    assert_eq!(tool.origin(), "mcp:mcp:tiny");
    assert_eq!(tool.effect(), adk_rust::ToolEffect::ReadOnly);
    assert_eq!(
        tool.annotations(),
        Some(&serde_json::json!({ "readOnlyHint": true }))
    );
    assert_eq!(
        tool.timeout_override(),
        Some(Some(std::time::Duration::from_secs(7)))
    );
    assert!(tool.is_agent_delegation());
    assert_eq!(
        adk_rust::ToolOrigin::of(tool.as_ref()).source,
        "mcp:mcp:tiny"
    );

    let policy = sealed.permission_policy();
    assert_eq!(policy.canonical_name("mcp__tiny__echo"), "mcp:tiny:echo");
    assert!(matches!(
        policy.decide(&adk_rust::ToolPolicyRequest::new(
            "mcp__tiny__echo",
            serde_json::json!({})
        )),
        adk_rust::PolicyDecision::RequireApproval { .. }
    ));
}
