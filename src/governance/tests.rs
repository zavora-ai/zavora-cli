use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_rust::futures::StreamExt;
use adk_rust::model::{ScriptedLlm, ScriptedResponse};
use adk_rust::prelude::*;
use adk_rust::{
    ApprovalScope, GOVERNANCE_FROZEN_CODE, GovernanceControl, GovernedCall, PolicyDecision,
    RunConfig, ToolAuthorization, ToolGate, ToolPolicyRequest, authorize_tool_call,
};
use serde_json::{Value, json};

use super::approvals::ApprovalHandler;
use super::rules::{PermissionPolicy, RuleError, RuleList, validate};
use crate::tool_policy::{PermissionRules, ToolPattern};

fn rules(deny: &[&str], ask: &[&str]) -> PermissionRules {
    PermissionRules {
        always_deny: deny.iter().map(|p| ToolPattern((*p).into())).collect(),
        always_ask: ask.iter().map(|p| ToolPattern((*p).into())).collect(),
        ..PermissionRules::default()
    }
}

fn builtin(name: &str) -> Arc<dyn Tool> {
    crate::tools::build_builtin_tools()
        .into_iter()
        .find(|tool| tool.name() == name)
        .unwrap_or_else(|| panic!("built-in tool {name}"))
}

fn decide(policy: &PermissionPolicy, tool: &str, args: Value) -> PolicyDecision {
    policy.decide(&ToolPolicyRequest::new(tool, args))
}

fn is_deny(decision: &PolicyDecision) -> bool {
    matches!(decision, PolicyDecision::Deny { .. })
}

/// A config with the permission policy, a handler that never asks a person,
/// and its own kill switch (the process switch is shared by parallel tests).
fn governed_config(policy: PermissionPolicy, handler: ApprovalHandler) -> RunConfig {
    let policy = Arc::new(policy);
    let mut config = super::run_config_layer(
        RunConfig::default(),
        policy,
        Arc::new(handler.without_person()),
    );
    config.governance = vec![GovernanceControl::new()];
    config
}

async fn authorize(
    config: &RunConfig,
    tool: &Arc<dyn Tool>,
    call: &str,
    args: Value,
) -> ToolAuthorization {
    let gate = ToolGate::new(
        config,
        "assistant",
        "inv-1",
        ApprovalScope::new("zavora", "u", "s"),
    );
    authorize_tool_call(&gate, GovernedCall::for_tool(tool.as_ref(), call, args))
        .await
        .expect("authorize_tool_call")
}

// ---------------------------------------------------------------------------
// Translation
// ---------------------------------------------------------------------------

#[test]
fn deny_patterns_translate_and_win_over_ask() {
    let policy = PermissionPolicy::from_rules(&rules(
        &["fs_write", "execute_bash:rm *", "fs_write:.github/*"],
        &["execute_bash", "fs_write"],
    ))
    .unwrap();

    assert!(is_deny(&decide(
        &policy,
        "fs_write",
        json!({ "path": "a.txt" })
    )));
    assert!(is_deny(&decide(
        &policy,
        "execute_bash",
        json!({ "command": "rm -r out" })
    )));
    assert!(matches!(
        decide(&policy, "execute_bash", json!({ "command": "cargo test" })),
        PolicyDecision::RequireApproval { .. }
    ));
    assert_eq!(
        decide(&policy, "fs_read", json!({ "path": "a" })),
        PolicyDecision::Allow
    );
}

#[test]
fn shell_rules_match_each_command_of_a_list() {
    let policy = PermissionPolicy::from_rules(&rules(&["execute_bash:rm *"], &[])).unwrap();
    for command in [
        "rm -r target/x",
        "cd target && rm -r x",
        "/bin/rm -r x",
        "echo a; rm -rf b",
        "ls | rm x",
    ] {
        let decision = decide(&policy, "execute_bash", json!({ "command": command }));
        let PolicyDecision::Deny { reason } = decision else {
            panic!("'{command}' was not denied: {decision:?}");
        };
        assert_eq!(reason, "denied by permission rule 'execute_bash:rm *'");
    }
    assert_eq!(
        decide(&policy, "execute_bash", json!({ "command": "echo rm -r" })),
        PolicyDecision::Allow
    );
}

#[test]
fn exact_content_and_path_prefixes_translate() {
    let policy = PermissionPolicy::from_rules(&rules(
        &[
            "fs_write:.github/*",
            "file_edit:Cargo.lock",
            "fs_read:/etc/passwd",
        ],
        &[],
    ))
    .unwrap();
    assert!(is_deny(&decide(
        &policy,
        "fs_write",
        json!({ "path": ".github/workflows/ci.yml" })
    )));
    assert!(is_deny(&decide(
        &policy,
        "file_edit",
        json!({ "file_path": "Cargo.lock" })
    )));
    assert!(is_deny(&decide(
        &policy,
        "fs_read",
        json!({ "path": "/etc/passwd" })
    )));
    assert_eq!(
        decide(&policy, "fs_write", json!({ "path": "src/main.rs" })),
        PolicyDecision::Allow
    );
    assert_eq!(
        decide(&policy, "file_edit", json!({ "file_path": "Cargo.toml" })),
        PolicyDecision::Allow
    );
}

#[test]
fn mcp_names_are_matched_as_configured_not_as_the_alias() {
    let policy = PermissionPolicy::from_rules(&rules(&["mcp:tiny:echo"], &["mcp:docs:*"]))
        .unwrap()
        .with_names(BTreeMap::from([
            ("mcp__tiny__echo".to_string(), "mcp:tiny:echo".to_string()),
            (
                "mcp__docs__search".to_string(),
                "mcp:docs:search".to_string(),
            ),
            ("mcp__tiny__other".to_string(), "mcp:tiny:other".to_string()),
        ]));
    assert!(is_deny(&decide(&policy, "mcp__tiny__echo", json!({}))));
    assert!(matches!(
        decide(&policy, "mcp__docs__search", json!({})),
        PolicyDecision::RequireApproval { .. }
    ));
    assert_eq!(
        decide(&policy, "mcp__tiny__other", json!({})),
        PolicyDecision::Allow
    );
}

#[test]
fn inner_and_suffix_globs_are_rejected_with_guidance() {
    let error = validate(&rules(&["fs_read:*.env"], &[])).unwrap_err();
    assert_eq!(
        error,
        RuleError::UnsupportedContentGlob {
            list: RuleList::AlwaysDeny,
            pattern: "fs_read:*.env".into(),
        }
    );
    let message = error.to_string();
    assert!(
        message.contains("permission_rules.always_deny"),
        "{message}"
    );
    assert!(message.contains("docs/PERMISSIONS.md"), "{message}");

    assert!(matches!(
        validate(&rules(&[], &["execute_bash:git * --force"])).unwrap_err(),
        RuleError::UnsupportedContentGlob {
            list: RuleList::AlwaysAsk,
            ..
        }
    ));
    let error = validate(&rules(&["github_ops:pr_create"], &[])).unwrap_err();
    assert!(matches!(error, RuleError::NoContentArgument { .. }));
    assert!(
        error.to_string().contains("'github_ops' has no argument"),
        "{error}"
    );
}

#[test]
fn allow_rules_are_not_policy_and_are_not_validated() {
    // `always_allow` stays an approval, matched by the confirmation wrapper.
    let rules = PermissionRules {
        always_allow: vec![ToolPattern("fs_read:*.md".into())],
        ..PermissionRules::default()
    };
    assert!(validate(&rules).is_ok());
}

#[test]
fn a_policy_that_failed_to_translate_refuses_everything() {
    let policy = PermissionPolicy::fail_closed("bad rule");
    assert_eq!(
        decide(&policy, "fs_read", json!({})),
        PolicyDecision::deny("bad rule")
    );
}

// ---------------------------------------------------------------------------
// The governed path
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deny_is_decided_before_any_approval() {
    let policy = PermissionPolicy::from_rules(&rules(&["execute_bash:rm *"], &[])).unwrap();
    let handler = ApprovalHandler::new(Arc::new(policy.clone()), &["execute_bash".into()])
        .with_always_approve(true);
    let config = governed_config(policy, handler);
    let bash = builtin("execute_bash");

    let refused = authorize(
        &config,
        &bash,
        "c1",
        json!({ "command": "cd x && rm -r y" }),
    )
    .await;
    let ToolAuthorization::Refuse { reason, .. } = refused else {
        panic!("expected a refusal, got {refused:?}");
    };
    assert!(
        reason.contains("denied by permission rule 'execute_bash:rm *'"),
        "{reason}"
    );

    assert!(matches!(
        authorize(&config, &bash, "c2", json!({ "command": "ls" })).await,
        ToolAuthorization::Execute { .. }
    ));
}

#[tokio::test]
async fn ask_rules_hold_the_call_until_an_approval_answers_it() {
    let policy = PermissionPolicy::from_rules(&rules(&[], &["execute_bash:git push*"])).unwrap();
    let shared = Arc::new(policy.clone());
    let bash = builtin("execute_bash");
    let push = json!({ "command": "git push origin main" });

    // Nobody to ask: refused, with the flags that would answer it.
    let headless = governed_config(
        policy.clone(),
        ApprovalHandler::new(shared.clone(), &[]).with_always_approve(false),
    );
    let refused = authorize(&headless, &bash, "c1", push.clone()).await;
    let ToolAuthorization::Refuse { reason, .. } = refused else {
        panic!("expected a refusal, got {refused:?}");
    };
    assert!(reason.contains("--approve-tool execute_bash"), "{reason}");

    // `--approve-tool` answers it, and the wrapper is told so it does not ask again.
    let approved = governed_config(
        policy,
        ApprovalHandler::new(shared, &["execute_bash".into()]).with_always_approve(false),
    );
    assert!(matches!(
        authorize(&approved, &bash, "c-approved", push).await,
        ToolAuthorization::Execute { .. }
    ));
    assert!(crate::tools::confirming::take_upstream_approval(
        "c-approved"
    ));
    assert!(!crate::tools::confirming::take_upstream_approval(
        "c-approved"
    ));
}

#[test]
fn the_layer_composes_with_an_existing_policy_and_adds_the_kill_switch_once() {
    let policy = Arc::new(PermissionPolicy::from_rules(&rules(&["fs_write"], &[])).unwrap());
    let handler = Arc::new(ApprovalHandler::new(policy.clone(), &[]));
    let operator: Arc<dyn adk_rust::ToolPolicy> = Arc::new(
        adk_rust::DeclarativePolicy::builder()
            .name("operator")
            .allow("*")
            .build(),
    );
    let config = RunConfig::builder().tool_policy(operator).build();

    let config = super::run_config_layer(config, policy.clone(), handler.clone());
    let config = super::run_config_layer(config, policy, handler);
    assert_eq!(
        config
            .tool_policy
            .as_ref()
            .and_then(|p| p.policy_ref())
            .as_deref(),
        Some("operator+zavora-permission-rules+zavora-permission-rules")
    );
    assert_eq!(config.governance.len(), 1);
    assert!(config.governance[0].same_as(super::process_control()));
    assert!(config.tool_confirmation_handler.is_some());
}

// ---------------------------------------------------------------------------
// End to end through Zavora's runner
// ---------------------------------------------------------------------------

fn counting_tool(name: &'static str, counter: Arc<AtomicUsize>) -> Arc<dyn Tool> {
    Arc::new(FunctionTool::new(
        name,
        "counts executions",
        move |_ctx, _args| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(json!({ "ran": true }))
            }
        },
    ))
}

async fn run_to_end(agent: Arc<dyn Agent>, run_config: RunConfig) -> Vec<adk_rust::Result<Event>> {
    let cfg = crate::test_support::base_cfg();
    let sessions: Arc<dyn adk_session::SessionService> =
        Arc::new(adk_session::InMemorySessionService::new());
    let runner =
        crate::runner::build_runner_with_session_service(agent, &cfg, sessions, Some(run_config))
            .await
            .unwrap();
    runner
        .run_str(
            &cfg.user_id,
            &cfg.session_id,
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap()
        .collect()
        .await
}

/// A denied call never reaches the tool, through the same runner builder every
/// Zavora surface uses; an allowed call in the same turn still runs.
#[tokio::test]
async fn a_denied_call_never_runs_through_zavoras_runner() {
    let ran = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(ScriptedLlm::new(
        "scripted",
        vec![
            ScriptedResponse::function_call(
                "execute_bash",
                json!({ "command": "cd out && rm -r x" }),
            ),
            ScriptedResponse::function_call("execute_bash", json!({ "command": "ls" })),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = LlmAgentBuilder::new("assistant")
        .model(model.clone())
        .tool(counting_tool("execute_bash", ran.clone()))
        .build()
        .unwrap();
    let policy = PermissionPolicy::from_rules(&rules(&["execute_bash:rm *"], &[])).unwrap();
    let handler = ApprovalHandler::new(Arc::new(policy.clone()), &[]);
    let events = run_to_end(Arc::new(agent), governed_config(policy, handler)).await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(ran.load(Ordering::SeqCst), 1, "only the allowed call ran");
    let refusal = model.requests()[1]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .find_map(|part| match part {
            Part::FunctionResponse {
                function_response, ..
            } => Some(function_response.response.to_string()),
            _ => None,
        });
    assert!(
        refusal.is_some_and(|text| text.contains("denied by permission rule 'execute_bash:rm *'")),
        "the model was not told why"
    );
}

/// A freeze that lands mid-run stops the next tool call and the next model call.
#[tokio::test]
async fn freeze_mid_run_stops_the_next_tool_call() {
    let control = GovernanceControl::new();
    let ran = Arc::new(AtomicUsize::new(0));
    let freezer = {
        let control = control.clone();
        Arc::new(FunctionTool::new(
            "press_kill_switch",
            "freezes the run",
            move |_ctx, _args| {
                let control = control.clone();
                async move {
                    control.freeze("pressed during the run");
                    Ok(json!({ "frozen": true }))
                }
            },
        )) as Arc<dyn Tool>
    };
    let model = Arc::new(ScriptedLlm::new(
        "scripted",
        vec![
            ScriptedResponse::function_call("press_kill_switch", json!({})),
            ScriptedResponse::function_call("count_calls", json!({})),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = LlmAgentBuilder::new("assistant")
        .model(model.clone())
        .tool(freezer)
        .tool(counting_tool("count_calls", ran.clone()))
        .build()
        .unwrap();
    let run_config = RunConfig::builder().governance(control.clone()).build();

    let events = run_to_end(Arc::new(agent), run_config).await;
    assert_eq!(ran.load(Ordering::SeqCst), 0, "a tool ran after the freeze");
    assert_eq!(
        model.requests().len(),
        1,
        "the model was called after the freeze"
    );
    let error = events
        .into_iter()
        .find_map(Result::err)
        .expect("the run ends with the freeze error");
    assert_eq!(error.code, GOVERNANCE_FROZEN_CODE);
    assert!(
        error.to_string().contains("pressed during the run"),
        "{error}"
    );
}

#[test]
fn the_process_kill_switch_starts_off() {
    // Read-only checks of the process switch: freezing it would stop every
    // other test running in this process.
    assert_eq!(super::status_line(), "off");
    assert!(super::frozen_reason().is_none());
}

#[test]
fn a_rule_covers_a_renamed_tool_under_both_names() {
    let policy = PermissionPolicy::from_rules(&rules(
        &["bash:git push*", "fs_read:.env"],
        &["edit_file:src/*"],
    ))
    .unwrap();
    for tool in ["bash", "execute_bash"] {
        assert!(
            is_deny(&decide(
                &policy,
                tool,
                json!({ "command": "git push --force" })
            )),
            "{tool}"
        );
        // Each command of a list is checked too.
        assert!(
            is_deny(&decide(
                &policy,
                tool,
                json!({ "command": "ls && git push" })
            )),
            "{tool}"
        );
    }
    assert!(is_deny(&decide(
        &policy,
        "read_file",
        json!({ "path": ".env" })
    )));
    assert!(is_deny(&decide(
        &policy,
        "fs_read",
        json!({ "path": ".env" })
    )));
    // file_edit names its file `file_path`; edit_file names it `path`.
    for (tool, key) in [("edit_file", "path"), ("file_edit", "file_path")] {
        assert!(
            matches!(
                decide(&policy, tool, json!({ key: "src/main.rs" })),
                PolicyDecision::RequireApproval { .. }
            ),
            "{tool}"
        );
        assert_eq!(
            decide(&policy, tool, json!({ key: "docs/a.md" })),
            PolicyDecision::Allow
        );
    }
    // A patch names its files in its body: a path rule on edits asks for every patch.
    assert!(matches!(
        decide(
            &policy,
            "apply_patch",
            json!({ "patch": "*** Begin Patch" })
        ),
        PolicyDecision::RequireApproval { .. }
    ));
}

#[test]
fn a_tool_rule_on_writes_covers_patches_and_globs_cover_renamed_tools() {
    let policy = PermissionPolicy::from_rules(&rules(&["fs_*"], &[])).unwrap();
    for tool in [
        "fs_read",
        "fs_write",
        "read_file",
        "write_file",
        "apply_patch",
    ] {
        assert!(is_deny(&decide(&policy, tool, json!({}))), "{tool}");
    }
    assert_eq!(
        decide(&policy, "edit_file", json!({})),
        PolicyDecision::Allow
    );
    assert_eq!(decide(&policy, "grep", json!({})), PolicyDecision::Allow);
    // A content pattern on a tool without that argument is still refused at load.
    assert!(matches!(
        validate(&rules(&["glob:src/*"], &[])),
        Err(RuleError::NoContentArgument {
            list: RuleList::AlwaysDeny,
            ..
        })
    ));
}
