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

/// An `always_ask` rule holds a client's call in every mode, even when
/// `--approve-tool` names the tool: a standing rule never answers an ask
/// rule. `--always-approve` answers it.
#[tokio::test]
async fn ask_rules_hold_client_calls_until_always_approve_answers_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = cfg_in(WorkMode::Auto, "ask-rule");
    cfg.permission_rules = PermissionRules {
        always_ask: vec![ToolPattern("write_file".to_string())],
        ..PermissionRules::default()
    };
    cfg.approve_tool = vec!["write_file".to_string()];
    let args = json!({ "path": "asked.txt", "content": "x" });

    let mcp = server(dir.path(), &cfg);
    let (text, failed) = mcp.call("write_file", args.clone(), false).await;
    assert!(failed && text.contains("held as number 1"), "{text}");
    assert!(!dir.path().join("asked.txt").exists(), "a held call ran");

    let mcp = GovernedMcpServer::new_in(&cfg, dir.path().to_path_buf(), true).unwrap();
    let (text, failed) = mcp.call("write_file", args, false).await;
    assert!(!failed, "{text}");
    assert!(dir.path().join("asked.txt").exists());
}

/// A key-shaped value made at run time.
fn generated_key(seed: u64) -> String {
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let body: String = (0..46)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ALNUM[(state % ALNUM.len() as u64) as usize] as char
        })
        .collect();
    format!("sk-{body}Q7")
}

/// Results reach an MCP client screened as a model's are, a placeholder is
/// never written, and the elicitation shows the arguments redacted.
#[tokio::test]
async fn clients_get_results_with_secrets_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let key = generated_key(9);
    std::fs::write(
        dir.path().join("settings.yaml"),
        format!("openai_api_key: {key}\n"),
    )
    .unwrap();
    let mcp = server(dir.path(), &cfg_in(WorkMode::Ask, "secrets"));
    let (text, failed) = mcp
        .call("read_file", json!({ "path": "settings.yaml" }), false)
        .await;
    assert!(!failed && text.contains("[REDACTED:openai-key]") && !text.contains(&key));

    let (text, failed) = mcp
        .call(
            "write_file",
            json!({ "path": "out.txt", "content": "openai_api_key: [REDACTED:openai-key]" }),
            false,
        )
        .await;
    assert!(failed && text.contains("redaction placeholder"), "{text}");
    assert!(
        mcp.pending().await.unwrap().is_empty(),
        "a refused write was held"
    );
    assert!(!dir.path().join("out.txt").exists());

    let mut blocking = cfg_in(WorkMode::Ask, "secrets-block");
    blocking.guardrail_tool_result_mode = crate::cli::GuardrailMode::Block;
    let mcp = server(dir.path(), &blocking);
    let (text, failed) = mcp
        .call("read_file", json!({ "path": "settings.yaml" }), false)
        .await;
    assert!(
        failed && text.contains("withheld: the result contains openai-key") && !text.contains(&key)
    );

    let request = adk_rust::ToolConfirmationRequest::new(
        "write_file",
        json!({ "path": "deploy.txt", "content": format!("OPENAI_API_KEY={key}\n") }),
    );
    let prompt = adk_harness::ApprovalPrompt {
        rendered: adk_harness::RenderedCall::render(
            &request,
            &adk_harness::IsolationStatus::Host,
            adk_harness::RENDERED_CALL_MAX_BYTES,
        ),
        request,
        kind: adk_harness::ToolKind::Read,
        mode: adk_harness::HarnessMode::Ask,
        isolation: adk_harness::IsolationStatus::Host,
        suggestions: Vec::new(),
    };
    let message = elicitation_message(&prompt);
    assert!(!message.contains(&key));
    assert!(
        message.contains("OPENAI_API_KEY=[REDACTED:openai-key]"),
        "{message}"
    );
    assert!(
        message.contains("Contains a redacted credential (openai-key)"),
        "{message}"
    );
}
