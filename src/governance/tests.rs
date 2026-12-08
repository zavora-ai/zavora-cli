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

use super::rules::{PermissionPolicy, RuleError, RuleList, validate};
use crate::tool_policy::{PermissionRules, ToolPattern};

fn rules(deny: &[&str], ask: &[&str]) -> PermissionRules {
    PermissionRules {
        always_deny: deny.iter().map(|p| ToolPattern((*p).into())).collect(),
        always_ask: ask.iter().map(|p| ToolPattern((*p).into())).collect(),
        ..PermissionRules::default()
    }
}

/// A tool called `name` that does nothing: these tests decide calls by name
/// and arguments.
fn named_tool(name: &str) -> Arc<dyn Tool> {
    Arc::new(FunctionTool::new(
        name,
        "does nothing",
        |_ctx, _args| async move { Ok(json!({ "ran": true })) },
    ))
}

use crate::test_support::ApprovesEverything;

fn decide(policy: &PermissionPolicy, tool: &str, args: Value) -> PolicyDecision {
    policy.decide(&ToolPolicyRequest::new(tool, args))
}

fn is_deny(decision: &PolicyDecision) -> bool {
    matches!(decision, PolicyDecision::Deny { .. })
}

/// A config with the permission policy, `handler` answering held calls (none:
/// held calls stay pending), and its own kill switch (the process switch is
/// shared by parallel tests).
fn governed_config(
    policy: PermissionPolicy,
    handler: Option<Arc<dyn adk_rust::ToolConfirmationHandler>>,
) -> RunConfig {
    let mut config = super::run_config(RunConfig::default(), Arc::new(policy));
    config.tool_confirmation_handler = handler;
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
    // `always_allow` stays an approval: standing rules answer it.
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
    // Every approval source answers yes, as `--always-approve` does.
    let config = governed_config(policy, Some(Arc::new(ApprovesEverything)));
    let bash = named_tool("bash");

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
    let bash = named_tool("bash");
    let push = json!({ "command": "git push origin main" });

    // Nobody answers: the call is held, with the rule as the reason.
    let held = governed_config(policy.clone(), None);
    let pending = authorize(&held, &bash, "c1", push.clone()).await;
    let ToolAuthorization::Pending { reason, .. } = pending else {
        panic!("expected a held call, got {pending:?}");
    };
    assert!(reason.contains("execute_bash:git push*"), "{reason}");

    // An approval answers it; a command the rule does not name never asks.
    let approved = governed_config(policy, Some(Arc::new(ApprovesEverything)));
    assert!(matches!(
        authorize(&approved, &bash, "c-approved", push).await,
        ToolAuthorization::Execute { .. }
    ));
    assert!(matches!(
        authorize(&held, &bash, "c2", json!({ "command": "git status" })).await,
        ToolAuthorization::Execute { .. }
    ));
}

#[test]
fn the_layer_composes_with_an_existing_policy_and_adds_the_kill_switch_once() {
    let policy = Arc::new(PermissionPolicy::from_rules(&rules(&["fs_write"], &[])).unwrap());
    let operator: Arc<dyn adk_rust::ToolPolicy> = Arc::new(
        adk_rust::DeclarativePolicy::builder()
            .name("operator")
            .allow("*")
            .build(),
    );
    let config = RunConfig::builder().tool_policy(operator).build();

    let config = super::run_config(config, policy.clone());
    let config = super::run_config(config, policy);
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
    // Who answers held calls is the surface's prompter, which the harness
    // installs; the rules layer adds none.
    assert!(config.tool_confirmation_handler.is_none());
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
            ScriptedResponse::function_call("bash", json!({ "command": "cd out && rm -r x" })),
            ScriptedResponse::function_call("bash", json!({ "command": "ls" })),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = LlmAgentBuilder::new("assistant")
        .model(model.clone())
        .tool(counting_tool("bash", ran.clone()))
        .build()
        .unwrap();
    let policy = PermissionPolicy::from_rules(&rules(&["execute_bash:rm *"], &[])).unwrap();
    let events = run_to_end(
        Arc::new(agent),
        governed_config(policy, Some(Arc::new(ApprovesEverything))),
    )
    .await;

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

// ---------------------------------------------------------------------------
// Spellings: a rule matches what a call acts on, however it is written
// ---------------------------------------------------------------------------

fn decision_kind(decision: &PolicyDecision) -> &'static str {
    match decision {
        PolicyDecision::Allow => "allow",
        PolicyDecision::Deny { .. } => "deny",
        PolicyDecision::RequireApproval { .. } => "ask",
    }
}

fn in_workspace(policy: PermissionPolicy, root: &std::path::Path) -> PermissionPolicy {
    policy.with_workspace(root)
}

#[test]
fn path_rules_match_every_spelling_of_a_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("secrets")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let policy = in_workspace(
        PermissionPolicy::from_rules(&rules(
            &["write_file:.env", "fs_write:config/*"],
            &["edit_file:secrets/*", "file_edit:Cargo.lock"],
        ))
        .unwrap(),
        &root,
    );
    let absolute = |path: &str| root.join(path).display().to_string();
    let denied = [
        ".env".to_string(),
        "./.env".to_string(),
        "src/../.env".to_string(),
        "./src/./../.env".to_string(),
        ".ENV".to_string(),
        ".Env".to_string(),
        absolute(".env"),
        absolute("src/../.env"),
        "config/app.toml".to_string(),
        "./config//app.toml".to_string(),
        "CONFIG/app.toml".to_string(),
        "x/../config/app.toml".to_string(),
    ];
    for path in &denied {
        for tool in ["write_file", "fs_write"] {
            let decision = decide(&policy, tool, json!({ "path": path }));
            assert_eq!(
                decision_kind(&decision),
                "deny",
                "{tool} {path}: {decision:?}"
            );
        }
    }
    let asked = [
        "secrets/key".to_string(),
        "./secrets/key".to_string(),
        "Secrets/key".to_string(),
        "src/../secrets/key".to_string(),
        absolute("secrets/key"),
    ];
    for path in &asked {
        let decision = decide(&policy, "edit_file", json!({ "path": path }));
        assert_eq!(
            decision_kind(&decision),
            "ask",
            "edit_file {path}: {decision:?}"
        );
        let decision = decide(&policy, "file_edit", json!({ "file_path": path }));
        assert_eq!(
            decision_kind(&decision),
            "ask",
            "file_edit {path}: {decision:?}"
        );
    }
    for path in ["./Cargo.lock", "src/../CARGO.LOCK"] {
        let decision = decide(&policy, "edit_file", json!({ "path": path }));
        assert_eq!(decision_kind(&decision), "ask", "{path}: {decision:?}");
    }
    // What the rules matched before, they match still, and nothing more.
    for (tool, path) in [
        ("write_file", ".env.example"),
        ("write_file", "src/.env"),
        ("write_file", "configs/app.toml"),
        ("write_file", "src/config/app.toml"),
        ("edit_file", "src/secrets.rs"),
        ("edit_file", "docs/secrets/key"),
        ("read_file", ".env"),
    ] {
        assert_eq!(
            decide(&policy, tool, json!({ "path": path })),
            PolicyDecision::Allow,
            "{tool} {path}"
        );
    }
}

#[cfg(unix)]
#[test]
fn path_rules_follow_symlinks_to_what_they_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("secrets")).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::os::unix::fs::symlink("../secrets", root.join("docs/inner")).unwrap();
    std::os::unix::fs::symlink(".env", root.join("dotenv")).unwrap();
    let policy = in_workspace(
        PermissionPolicy::from_rules(&rules(&["write_file:.env", "edit_file:secrets/*"], &[]))
            .unwrap(),
        &root,
    );
    for (tool, path) in [
        ("edit_file", "docs/inner/key"),
        ("edit_file", "./docs/inner/../inner/key"),
    ] {
        assert!(
            is_deny(&decide(&policy, tool, json!({ "path": path }))),
            "{tool} {path}"
        );
    }
    // `dotenv` is a link to `.env`, which does not exist yet: a write creates it.
    assert!(is_deny(&decide(
        &policy,
        "write_file",
        json!({ "path": "dotenv" })
    )));
    assert_eq!(
        decide(&policy, "edit_file", json!({ "path": "docs/readme.md" })),
        PolicyDecision::Allow
    );
}

#[test]
fn a_patch_is_matched_file_by_file_moves_included() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let policy = in_workspace(
        PermissionPolicy::from_rules(&rules(&["write_file:.env"], &["edit_file:secrets/*"]))
            .unwrap(),
        &root,
    );
    let patch = |body: &str| json!({ "patch": format!("*** Begin Patch\n{body}*** End Patch\n") });
    let cases = [
        ("*** Add File: src/a.rs\n+x\n", "allow"),
        (
            "*** Add File: src/a.rs\n+x\n*** Add File: ./src/../.env\n+K=v\n",
            "deny",
        ),
        (
            "*** Update File: src/a.rs\n*** Move to: .ENV\n@@\n-a\n+b\n",
            "deny",
        ),
        ("*** Delete File: secrets/old\n", "ask"),
        (
            "*** Update File: notes.md\n*** Move to: ./secrets/notes.md\n@@\n-a\n+b\n",
            "ask",
        ),
        ("*** Add File: notes/secrets/x\n+x\n", "allow"),
    ];
    for (body, expected) in cases {
        assert_eq!(
            crate::governed::sandbox::unreadable_patch("apply_patch", &patch(body)),
            None,
            "{body}"
        );
        let decision = decide(&policy, "apply_patch", patch(body));
        assert_eq!(decision_kind(&decision), expected, "{body}: {decision:?}");
    }
    // A patch that does not parse could touch any file: the rules cover it.
    let decision = decide(
        &policy,
        "apply_patch",
        json!({ "patch": "*** Begin Patch" }),
    );
    assert_eq!(decision_kind(&decision), "deny", "{decision:?}");
    // A rule naming the tool alone covers every patch, as before.
    let every = PermissionPolicy::from_rules(&rules(&["write_file"], &[])).unwrap();
    assert!(is_deny(&decide(
        &every,
        "apply_patch",
        patch("*** Add File: src/a.rs\n+x\n")
    )));
}

/// D37 (2.2.0 release candidate 7): a hard link is the file a rule names
/// under another name, so a search or read through it is refused, as is one
/// through a link made after the policy was built; another file is not.
#[cfg(unix)]
#[test]
fn path_rules_answer_a_hard_link_to_the_file_they_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("secrets/deep")).unwrap();
    std::fs::write(root.join("secrets/deep/key.txt"), "KEY=1\n").unwrap();
    std::fs::write(root.join(".env"), "KEY=2\n").unwrap();
    std::fs::write(root.join("plain.txt"), "plain\n").unwrap();
    let policy = in_workspace(
        PermissionPolicy::from_rules(&rules(&["read_file:secrets/*", "read_file:.env"], &[]))
            .unwrap(),
        &root,
    );
    std::fs::hard_link(root.join("secrets/deep/key.txt"), root.join("notes.txt")).unwrap();
    std::fs::hard_link(root.join(".env"), root.join("env-copy")).unwrap();
    std::fs::hard_link(root.join("plain.txt"), root.join("plain-copy.txt")).unwrap();
    for (tool, args) in [
        ("grep", json!({ "pattern": "KEY", "path": "notes.txt" })),
        ("read_file", json!({ "path": "notes.txt" })),
        (
            "lsp",
            json!({ "operation": "hover", "filePath": "./env-copy" }),
        ),
    ] {
        assert!(
            is_deny(&decide(&policy, tool, args.clone())),
            "{tool} {args}"
        );
    }
    for (tool, args) in [
        (
            "grep",
            json!({ "pattern": "KEY", "path": "plain-copy.txt" }),
        ),
        ("read_file", json!({ "path": "plain.txt" })),
    ] {
        assert_eq!(
            decide(&policy, tool, args.clone()),
            PolicyDecision::Allow,
            "{tool} {args}"
        );
    }
}

#[test]
fn read_rules_cover_reads_and_the_directories_searches_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let policy = in_workspace(
        PermissionPolicy::from_rules(&rules(&["read_file:secrets/*", "fs_read:.env"], &[]))
            .unwrap(),
        &root,
    );
    for (tool, args) in [
        ("read_file", json!({ "path": "./secrets/key" })),
        ("read_file", json!({ "path": "SECRETS/key" })),
        ("read_file", json!({ "path": "src/../.env" })),
        ("grep", json!({ "pattern": "KEY", "path": "secrets" })),
        ("grep", json!({ "pattern": "KEY", "path": "./secrets/" })),
        ("glob", json!({ "pattern": "*", "path": "src/../secrets" })),
        ("grep", json!({ "pattern": "KEY", "path": ".env" })),
        (
            "lsp",
            json!({ "operation": "hover", "filePath": "secrets/key" }),
        ),
    ] {
        assert!(
            is_deny(&decide(&policy, tool, args.clone())),
            "{tool} {args}"
        );
    }
    for (tool, args) in [
        ("read_file", json!({ "path": "src/main.rs" })),
        ("grep", json!({ "pattern": "KEY", "path": "src" })),
        ("grep", json!({ "pattern": "KEY" })),
        ("glob", json!({ "pattern": "**/*.rs" })),
        ("write_file", json!({ "path": "secrets/key" })),
    ] {
        assert_eq!(
            decide(&policy, tool, args.clone()),
            PolicyDecision::Allow,
            "{tool} {args}"
        );
    }
    // A rule naming `read_file` alone is about that tool, not about searches.
    let tool_only = PermissionPolicy::from_rules(&rules(&["read_file"], &[])).unwrap();
    assert_eq!(
        decide(&tool_only, "grep", json!({ "pattern": "x", "path": "src" })),
        PolicyDecision::Allow
    );
}

#[test]
fn shell_rules_match_every_command_a_line_runs() {
    let policy = PermissionPolicy::from_rules(&rules(&["bash:rm *"], &["bash:git push*"])).unwrap();
    for command in [
        "echo $(rm -rf x)",
        "echo `rm -rf x`",
        "(rm -rf x)",
        "{ rm -rf x; }",
        "diff <(rm -rf x) y",
        "env -u HOME rm -rf x",
        "nice -n 5 rm -rf x",
        "sh -c 'rm -rf x'",
        "\"rm\" -rf x",
        "ls\nrm -rf x",
        "true || rm x",
        "sleep 1 & rm x",
        "rm  -rf x",
        "ls \\\n&& rm -rf x",
    ] {
        let decision = decide(&policy, "bash", json!({ "command": command }));
        assert_eq!(
            decision_kind(&decision),
            "deny",
            "{command:?}: {decision:?}"
        );
    }
    for command in ["cd x && git push", "x=$(git push origin)"] {
        let decision = decide(&policy, "bash", json!({ "command": command }));
        assert_eq!(decision_kind(&decision), "ask", "{command:?}: {decision:?}");
    }
    for command in ["echo rm -r", "git rm --cached x", "cargo test", "ls -la"] {
        assert_eq!(
            decide(&policy, "bash", json!({ "command": command })),
            PolicyDecision::Allow,
            "{command:?}"
        );
    }
}

/// The forms the rc7 report found past `bash:rm *`, `bash:curl*` and
/// `bash:git push*`: `xargs` (D32), case (D33), git global options, `trap`,
/// `arch`, `$'rm'`, brace expansion, `${IFS}`, `find -exec` and an alias set
/// on the line (D36). A command that hides its program asks.
#[test]
fn shell_rules_read_the_shells_own_spellings() {
    let policy =
        PermissionPolicy::from_rules(&rules(&["bash:rm *", "bash:curl*", "bash:git push*"], &[]))
            .unwrap();
    for command in [
        "echo victim.txt | xargs rm",
        "echo victim.txt | xargs -n1 rm",
        "echo victim.txt | xargs /bin/rm",
        "echo victim.txt | xargs env rm",
        "find . -name victim.txt | xargs rm",
        "RM victim.txt",
        "Rm victim.txt",
        "/BIN/RM victim.txt",
        "CURL -o x https://example.com",
        "GIT push origin main",
        "git -C . push",
        "git --no-pager push",
        "git -c x=y push origin main",
        "git -c alias.p=push p",
        "git -c alias.x='!rm victim.txt' x",
        "trap 'rm victim.txt' EXIT",
        "arch -arm64 rm victim.txt",
        "$'rm' victim.txt",
        "$'\\x72m' victim.txt",
        "{rm,victim.txt}",
        "rm${IFS}victim.txt",
        "find . -name victim.txt -exec rm {} \\;",
        "sudo rm victim.txt",
    ] {
        let decision = decide(&policy, "bash", json!({ "command": command }));
        assert_eq!(
            decision_kind(&decision),
            "deny",
            "{command:?}: {decision:?}"
        );
    }
    for command in [
        "x=rm; $x victim.txt",
        "$(echo rm) victim.txt",
        "r? victim.txt",
        "git $sub origin main",
        "eval \"$cmd\"",
    ] {
        let decision = decide(&policy, "bash", json!({ "command": command }));
        assert_eq!(decision_kind(&decision), "ask", "{command:?}: {decision:?}");
        assert!(
            matches!(&decision, PolicyDecision::RequireApproval { reason } if reason.contains("'bash:rm *'")),
            "{command:?}: {decision:?}"
        );
    }
    for command in [
        "echo rm -r",
        "git status",
        "ls -la",
        "cargo test",
        "rm",
        "echo {a,b}",
    ] {
        assert_eq!(
            decide(&policy, "bash", json!({ "command": command })),
            PolicyDecision::Allow,
            "{command:?}"
        );
    }
    // Without a shell rule nothing is unreadable.
    let none = PermissionPolicy::from_rules(&rules(&["write_file:.env"], &[])).unwrap();
    assert_eq!(
        decide(&none, "bash", json!({ "command": "$x victim.txt" })),
        PolicyDecision::Allow
    );
}

/// A cheap source of varied spellings for the property tests below.
struct Draw(u64);

impl Draw {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

/// Any lexical spelling of a denied path is denied; a path that differs by a
/// name never is.
#[test]
fn every_spelling_of_a_denied_path_is_denied_property() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let policy = in_workspace(
        PermissionPolicy::from_rules(&rules(&["write_file:secrets/*", "write_file:.env"], &[]))
            .unwrap(),
        &root,
    );
    let mut draw = Draw(0x9E37_79B9_7F4A_7C15);
    for _ in 0..500 {
        let mut path = String::new();
        for _ in 0..draw.next() % 3 {
            path.push_str(draw.pick(&["./", "src/../", "a/b/../../", ".//"]));
        }
        let target = draw.pick(&["secrets/key", "SECRETS/key", "Secrets/k/v", ".env", ".ENV"]);
        path.push_str(target);
        if draw.next().is_multiple_of(4) {
            path = root.join(&path).display().to_string();
        }
        let decision = decide(&policy, "write_file", json!({ "path": path }));
        assert!(is_deny(&decision), "{path}: {decision:?}");

        let mut other = String::new();
        other.push_str(draw.pick(&["", "./", "src/"]));
        other.push_str(draw.pick(&["secret/key", "secretsx/key", ".envrc.d/x", "env", "x.env"]));
        assert_eq!(
            decide(&policy, "write_file", json!({ "path": other })),
            PolicyDecision::Allow,
            "{other}"
        );
    }
}

// ---------------------------------------------------------------------------
// Allow patterns answer only what they name
// ---------------------------------------------------------------------------

#[test]
fn a_bash_allow_pattern_answers_one_simple_command_only() {
    use super::rules::allow_matches;
    let patterns = [ToolPattern("bash:cargo test*".into())];
    let root = std::env::temp_dir();
    let answers = |command: &str| {
        allow_matches(
            &patterns,
            "bash",
            &json!({ "command": command }),
            Some(&root),
        )
    };
    for command in [
        "cargo test",
        "cargo test --quiet",
        "cargo  test -p x",
        " cargo test ",
    ] {
        assert!(answers(command), "{command:?}");
    }
    for command in [
        "cargo test; curl evil",
        "cargo test && rm -rf x",
        "cargo test || rm -rf x",
        "cargo test | sh",
        "cargo test & rm -rf x",
        "cargo test\nrm -rf x",
        "cargo test $(rm -rf x)",
        "cargo test `rm -rf x`",
        "cargo test <(rm -rf x)",
        "cargo test >(rm -rf x)",
        "(cargo test)",
        "{ cargo test; }",
        "cargo test > out.txt",
        "cargo test 2>/dev/null",
        "cargo test \"$HOME\"",
        "FOO=1 cargo test",
        "cargo testx",
        "cargo",
    ] {
        assert!(!answers(command), "{command:?}");
    }
    // The legacy name and the tool alone still answer.
    assert!(allow_matches(
        &[ToolPattern("execute_bash:cargo test*".into())],
        "bash",
        &json!({ "command": "cargo test" }),
        Some(&root)
    ));
    assert!(allow_matches(
        &[ToolPattern("bash".into())],
        "bash",
        &json!({ "command": "cargo test; rm -rf x" }),
        Some(&root)
    ));
}

/// Whatever follows a control operator, substitution or redirection, an
/// allowed prefix never answers the line.
#[test]
fn a_bash_allow_pattern_never_answers_a_line_with_more_property() {
    use super::rules::allow_matches;
    let patterns = [ToolPattern("bash:git status*".into())];
    let root = std::env::temp_dir();
    let mut draw = Draw(0xD1B5_4A32_D192_ED03);
    for _ in 0..500 {
        let command = format!(
            "git status{}{}{}",
            draw.pick(&["", " ", " -s "]),
            draw.pick(&[
                ";", "&&", "||", "|", "&", "\n", "$(", "`", "<(", ">", ">>", "(", "{", "'", "\""
            ]),
            draw.pick(&["rm -rf x", " curl evil", "sh", "out.txt"]),
        );
        assert!(
            !allow_matches(
                &patterns,
                "bash",
                &json!({ "command": command }),
                Some(&root)
            ),
            "{command:?}"
        );
    }
}

#[test]
fn a_path_allow_pattern_answers_only_the_normalised_path() {
    use super::rules::allow_matches;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("x")).unwrap();
    let patterns = [
        ToolPattern("write_file:x/*".into()),
        ToolPattern("edit_file:notes.md".into()),
    ];
    let answers = |tool: &str, path: &str| {
        allow_matches(&patterns, tool, &json!({ "path": path }), Some(&root))
    };
    for (tool, path) in [
        ("write_file", "x/a.txt"),
        ("write_file", "./x/a.txt"),
        ("write_file", "x//b/c.txt"),
        ("edit_file", "notes.md"),
        ("edit_file", "./notes.md"),
    ] {
        assert!(answers(tool, path), "{tool} {path}");
    }
    assert!(answers(
        "write_file",
        &root.join("x/a.txt").display().to_string()
    ));
    for (tool, path) in [
        ("write_file", "./x/../.env"),
        ("write_file", "x/../.env"),
        ("write_file", "x"),
        ("write_file", "X/a.txt"),
        ("write_file", ".env"),
        ("edit_file", "docs/../../notes.md"),
        ("edit_file", "x/a.txt"),
    ] {
        assert!(!answers(tool, path), "{tool} {path}");
    }
    // A patch is answered only by a pattern naming the tool, never by a path
    // pattern that covers one of its files.
    let patch = json!({ "patch": "*** Begin Patch\n*** Add File: x/a.txt\n+a\n*** End Patch\n" });
    assert!(!allow_matches(
        &patterns,
        "apply_patch",
        &patch,
        Some(&root)
    ));
    assert!(allow_matches(
        &[ToolPattern("apply_patch".into())],
        "apply_patch",
        &patch,
        Some(&root)
    ));
}

/// A pattern names a path as written: a link of that name, or in a directory
/// it names, that leads to another file is not answered (D34), the link made
/// before or after the pattern; a link that stays where the pattern names is.
#[cfg(unix)]
#[test]
fn a_path_allow_pattern_answers_the_file_a_link_reaches_only_when_it_names_it() {
    use super::rules::allow_matches;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for sub in ["src", "x/sub", "y"] {
        std::fs::create_dir_all(root.join(sub)).unwrap();
    }
    std::fs::write(root.join("src/a.rs"), "").unwrap();
    std::fs::write(root.join(".env"), "").unwrap();
    let patterns = [
        ToolPattern("write_file:notes.md".into()),
        ToolPattern("write_file:secrets.txt".into()),
        ToolPattern("write_file:x/*".into()),
        ToolPattern("write_file:linked/*".into()),
    ];
    let answers = |path: &str| {
        allow_matches(
            &patterns,
            "write_file",
            &json!({ "path": path }),
            Some(&root),
        )
    };
    // Before the links exist, each path is the file the pattern names.
    for path in ["notes.md", "secrets.txt", "x/ylink/n.txt", "linked/a.txt"] {
        assert!(answers(path), "{path}");
    }
    let link = |target: &str, at: &str| std::os::unix::fs::symlink(target, root.join(at)).unwrap();
    link("src/a.rs", "notes.md");
    link(".env", "secrets.txt");
    link("../y", "x/ylink");
    link("sub", "x/inside");
    link("y", "linked");
    for path in [
        "notes.md",
        "./notes.md",
        "secrets.txt",
        "x/ylink/n.txt",
        "x/ylink",
        "linked/a.txt",
    ] {
        assert!(!answers(path), "{path}");
    }
    // A link inside the named directory that stays inside it is answered.
    assert!(answers("x/inside/a.txt"));
    assert!(answers("x/plain.txt"));
}

#[cfg(unix)]
#[test]
fn a_path_allow_pattern_does_not_follow_a_link_out_of_its_directory() {
    use super::rules::allow_matches;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("x")).unwrap();
    std::fs::create_dir_all(root.join("secrets")).unwrap();
    std::os::unix::fs::symlink("../secrets", root.join("x/link")).unwrap();
    let patterns = [ToolPattern("write_file:x/*".into())];
    let answers = |path: &str| {
        allow_matches(
            &patterns,
            "write_file",
            &json!({ "path": path }),
            Some(&root),
        )
    };
    assert!(answers("x/a.txt"));
    assert!(!answers("x/link/key"));
}
