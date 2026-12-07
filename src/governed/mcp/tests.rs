use serde_json::json;

use super::*;
use crate::governance::WorkMode;
use crate::tool_policy::{PermissionRules, ToolPattern};

fn cfg_in(mode: WorkMode, session: &str) -> RuntimeConfig {
    RuntimeConfig {
        mode: Some(mode),
        app_name: format!("mcp-{session}"),
        session_id: session.to_string(),
        ..crate::test_support::base_cfg()
    }
}

fn server(dir: &std::path::Path, cfg: &RuntimeConfig) -> GovernedMcpServer {
    GovernedMcpServer::new_in(cfg, dir.to_path_buf(), false).expect("the MCP worker builds")
}

#[test]
fn only_an_accepted_answer_with_approve_true_approves() {
    assert!(matches!(
        answer_from(
            &ElicitationAction::Accept,
            Some(&json!({ "approve": true }))
        ),
        PromptAnswer::ApproveOnce
    ));
    for (action, content) in [
        (ElicitationAction::Accept, Some(json!({ "approve": false }))),
        (
            ElicitationAction::Accept,
            Some(json!({ "approve": "true" })),
        ),
        (ElicitationAction::Accept, None),
        (ElicitationAction::Decline, Some(json!({ "approve": true }))),
        (ElicitationAction::Cancel, Some(json!({ "approve": true }))),
    ] {
        assert!(
            matches!(
                answer_from(&action, content.as_ref()),
                PromptAnswer::Deny { .. }
            ),
            "{action:?} {content:?}"
        );
    }
}

#[test]
fn a_session_of_its_own_unless_one_is_named() {
    let named = cfg_in(WorkMode::Ask, "named");
    assert_eq!(session_id(&named), "named");
    let mut unnamed = named.clone();
    unnamed.session_id = "default-session".to_string();
    assert!(session_id(&unnamed).starts_with("mcp-"));
    let mut defaults = named;
    defaults.app_name = "zavora-cli".to_string();
    defaults.user_id = "local-user".to_string();
    assert_eq!(approvals_flags(&defaults), "--session-id named");
    defaults.user_id = "ana".to_string();
    defaults.profile = "work team".to_string();
    assert_eq!(
        approvals_flags(&defaults),
        "--profile 'work team' --user-id ana --session-id named"
    );
}

/// The client sees the harness's file and shell tools and Zavora's own, and
/// never the tools that change the mode or that Zavora's old names covered.
#[test]
fn clients_see_the_harness_tools_and_never_the_mode_switch() {
    let dir = tempfile::tempdir().unwrap();
    let mcp = server(dir.path(), &cfg_in(WorkMode::Ask, "tools"));
    let names = mcp
        .tools()
        .iter()
        .map(|tool| tool.name().to_string())
        .collect::<Vec<_>>();
    for expected in [
        "read_file",
        "write_file",
        "edit_file",
        "glob",
        "grep",
        "github_ops",
    ] {
        assert!(
            names.iter().any(|name| name == expected),
            "{expected}: {names:?}"
        );
    }
    for hidden in ["exit_plan_mode", "harness_help", "fs_write", "execute_bash"] {
        assert!(
            !names.iter().any(|name| name == hidden),
            "{hidden}: {names:?}"
        );
    }
}

/// Without elicitation, an edit BUILD asks about is held, whatever the client
/// sends; a decision recorded for it lets the same call run when the client
/// calls again.
#[tokio::test]
async fn without_elicitation_an_edit_is_held_until_decided() {
    let dir = tempfile::tempdir().unwrap();
    let mcp = server(dir.path(), &cfg_in(WorkMode::Ask, "held"));
    let args = json!({ "path": "out.txt", "content": "x" });

    let (text, failed) = mcp.call("write_file", args.clone(), false).await;
    assert!(failed, "{text}");
    assert!(text.contains("held as number 1"), "{text}");
    let command = format!(
        "zavora-cli {} approvals approve 1",
        approvals_flags(mcp.session())
    );
    assert!(text.contains(&command), "{text}");
    assert!(text.contains("--session-id held"), "{text}");
    assert!(!dir.path().join("out.txt").exists(), "a held call ran");

    // An approval in the arguments approves nothing.
    let mut claimed = args.clone();
    claimed["approved"] = json!(true);
    claimed["allow_dangerous"] = json!(true);
    let (text, failed) = mcp.call("write_file", claimed, false).await;
    assert!(failed && text.contains("held as number 1"), "{text}");
    assert!(!dir.path().join("out.txt").exists());

    let pending = mcp.pending().await.unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    mcp.approval_store()
        .unwrap()
        .decide(
            &mcp.scope(),
            &pending[0].fingerprint,
            adk_rust::ToolApproval::approve(),
        )
        .await
        .unwrap();
    let (text, failed) = mcp.call("write_file", args, false).await;
    assert!(!failed, "{text}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        "x"
    );
}

/// Reads run in every mode; PLAN and READ-ONLY refuse edits instead of holding
/// them, and a deny rule refuses whatever the mode.
#[tokio::test]
async fn the_sessions_mode_and_deny_rules_decide_client_calls() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();
    for mode in [WorkMode::ReadOnly, WorkMode::Plan] {
        let mcp = server(dir.path(), &cfg_in(mode, &format!("mode-{mode}")));
        let (text, failed) = mcp
            .call("read_file", json!({ "path": "notes.txt" }), false)
            .await;
        assert!(!failed && text.contains("hello"), "{mode}: {text}");
        let (text, failed) = mcp
            .call(
                "write_file",
                json!({ "path": "plan.txt", "content": "x" }),
                false,
            )
            .await;
        assert!(failed && !text.contains("held"), "{mode}: {text}");
        assert!(mcp.pending().await.unwrap().is_empty(), "{mode}");
    }
    assert!(!dir.path().join("plan.txt").exists());

    let mut auto = cfg_in(WorkMode::Auto, "auto-deny");
    auto.permission_rules = PermissionRules {
        always_deny: vec![ToolPattern("write_file:secret*".to_string())],
        ..PermissionRules::default()
    };
    let mcp = server(dir.path(), &auto);
    let (text, failed) = mcp
        .call(
            "write_file",
            json!({ "path": "auto.txt", "content": "x" }),
            false,
        )
        .await;
    assert!(!failed, "AUTO runs edits: {text}");
    let (text, failed) = mcp
        .call(
            "write_file",
            json!({ "path": "secret.txt", "content": "x" }),
            false,
        )
        .await;
    assert!(failed && text.contains("write_file:secret*"), "{text}");
    assert!(!dir.path().join("secret.txt").exists());
}

/// `--always-approve` answers what the mode holds, and still never what a
/// deny rule refuses.
#[tokio::test]
async fn always_approve_answers_holds_but_not_denials() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = cfg_in(WorkMode::Ask, "always");
    cfg.permission_rules = PermissionRules {
        always_deny: vec![ToolPattern("write_file:denied*".to_string())],
        ..PermissionRules::default()
    };
    let mcp = GovernedMcpServer::new_in(&cfg, dir.path().to_path_buf(), true).unwrap();
    let (text, failed) = mcp
        .call(
            "write_file",
            json!({ "path": "ok.txt", "content": "x" }),
            false,
        )
        .await;
    assert!(!failed, "{text}");
    let (text, failed) = mcp
        .call(
            "write_file",
            json!({ "path": "denied.txt", "content": "x" }),
            false,
        )
        .await;
    assert!(failed && text.contains("write_file:denied*"), "{text}");
    assert!(dir.path().join("ok.txt").exists());
    assert!(!dir.path().join("denied.txt").exists());
}

/// `--approve-tool` answers the mode as a standing rule, so a client that
/// cannot be asked is not held for what it names; it never answers a deny.
#[tokio::test]
async fn approve_tool_answers_the_mode_without_holding() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = cfg_in(WorkMode::Ask, "approve-tool");
    cfg.approve_tool = vec!["write_file".to_string()];
    let mcp = server(dir.path(), &cfg);
    let (text, failed) = mcp
        .call(
            "write_file",
            json!({ "path": "named.txt", "content": "x" }),
            false,
        )
        .await;
    assert!(!failed, "{text}");
    assert!(dir.path().join("named.txt").exists());
    assert!(mcp.pending().await.unwrap().is_empty());
}
