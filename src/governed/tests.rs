use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_rust::futures::StreamExt;
use adk_rust::model::{ScriptedLlm, ScriptedResponse};
use adk_rust::prelude::*;
use adk_rust::{RunConfig, ToolConfirmationHandler, ToolConfirmationRequest};
use serde_json::json;

use super::*;
use crate::governance::approvals::ApprovalHandler;
use crate::governance::rules::PermissionPolicy;
use crate::tool_policy::{PermissionRules, ToolPattern};

fn rules(deny: &[&str], ask: &[&str]) -> PermissionRules {
    PermissionRules {
        always_deny: deny.iter().map(|p| ToolPattern((*p).to_string())).collect(),
        always_ask: ask.iter().map(|p| ToolPattern((*p).to_string())).collect(),
        ..PermissionRules::default()
    }
}

fn counting_tool(name: &str, ran: Arc<AtomicUsize>) -> Arc<dyn Tool> {
    Arc::new(FunctionTool::new(
        name.to_string(),
        "a Zavora tool with effects",
        move |_ctx, _args| {
            let ran = ran.clone();
            async move {
                ran.fetch_add(1, Ordering::SeqCst);
                Ok(json!({ "ran": true }))
            }
        },
    ))
}

fn worker(
    dir: &Path,
    cfg: &RuntimeConfig,
    model: Arc<ScriptedLlm>,
    tools: Vec<Arc<dyn Tool>>,
) -> Arc<dyn Agent> {
    build_worker(
        Some(cfg),
        WorkerParts {
            workspace: dir.to_path_buf(),
            name: "assistant".to_string(),
            description: "test worker".to_string(),
            prompt: "You are a test worker.".to_string(),
            model,
            tools,
            delegates: Vec::new(),
            tool_timeout: Duration::from_secs(10),
            max_turns: None,
        },
    )
    .expect("the governed worker builds")
}

/// Runs one turn under Zavora's permission rules and an approver that says yes
/// to every call that reaches it, as `--always-approve` does.
async fn run_turn(
    agent: Arc<dyn Agent>,
    cfg: &RuntimeConfig,
    permission_rules: &PermissionRules,
) -> Vec<adk_rust::Result<Event>> {
    let policy = Arc::new(PermissionPolicy::from_rules(permission_rules).unwrap());
    let handler = Arc::new(ApprovalHandler::new(policy.clone(), &[]).with_always_approve(true));
    let run_config = crate::governance::run_config_layer(RunConfig::default(), policy, handler);
    let sessions: Arc<dyn adk_session::SessionService> =
        Arc::new(adk_session::InMemorySessionService::new());
    let runner =
        crate::runner::build_runner_with_session_service(agent, cfg, sessions, Some(run_config))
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

fn cfg_in(mode: WorkMode, session: &str) -> RuntimeConfig {
    RuntimeConfig {
        mode: Some(mode),
        session_id: session.to_string(),
        ..crate::test_support::base_cfg()
    }
}

#[tokio::test]
async fn plan_mode_refuses_edits_and_zavora_tools_with_effects_even_when_approved() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = cfg_in(WorkMode::Plan, "governed-plan");
    let ran = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(ScriptedLlm::new(
        "scripted",
        vec![
            ScriptedResponse::function_call(
                "write_file",
                json!({ "path": "plan.txt", "content": "x" }),
            ),
            ScriptedResponse::function_call("zavora_mutator", json!({})),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = worker(
        dir.path(),
        &cfg,
        model.clone(),
        vec![counting_tool("zavora_mutator", ran.clone())],
    );
    let events = run_turn(agent, &cfg, &PermissionRules::default()).await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
    assert!(
        !dir.path().join("plan.txt").exists(),
        "plan mode wrote a file"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "plan mode ran a tool with effects"
    );
    assert_eq!(
        model.requests().len(),
        3,
        "both refusals went back to the model"
    );
}

#[tokio::test]
async fn build_mode_runs_an_approved_edit_and_the_session_mode_overrides_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = cfg_in(WorkMode::Plan, "governed-switch");
    // The person switched this session to BUILD; the profile's PLAN no longer applies.
    set_session_mode(&cfg, WorkMode::Ask).await.unwrap();
    assert_eq!(session_mode(&cfg).await, WorkMode::Ask);
    let model = Arc::new(ScriptedLlm::new(
        "scripted",
        vec![
            ScriptedResponse::function_call(
                "write_file",
                json!({ "path": "built.txt", "content": "ok" }),
            ),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = worker(dir.path(), &cfg, model, Vec::new());
    let events = run_turn(agent, &cfg, &PermissionRules::default()).await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("built.txt")).unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn deny_rules_written_with_zavora_names_refuse_the_harness_tools() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("secrets")).unwrap();
    std::fs::write(dir.path().join("keep.txt"), "keep").unwrap();
    let cfg = cfg_in(WorkMode::Auto, "governed-deny");
    let model = Arc::new(ScriptedLlm::new(
        "scripted",
        vec![
            ScriptedResponse::function_call("bash", json!({ "command": "rm keep.txt" })),
            ScriptedResponse::function_call("bash", json!({ "command": "touch ran.txt" })),
            ScriptedResponse::function_call(
                "write_file",
                json!({ "path": "secrets/key", "content": "x" }),
            ),
            ScriptedResponse::function_call(
                "apply_patch",
                json!({ "patch": "*** Begin Patch\n*** Add File: other.txt\n+x\n*** End Patch\n" }),
            ),
            ScriptedResponse::function_call(
                "write_file",
                json!({ "path": "allowed.txt", "content": "y" }),
            ),
            ScriptedResponse::text("done"),
        ],
    ));
    let agent = worker(dir.path(), &cfg, model, Vec::new());
    let events = run_turn(
        agent,
        &cfg,
        &rules(&["execute_bash:rm *", "fs_write:secrets/*"], &[]),
    )
    .await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
    assert!(dir.path().join("keep.txt").exists(), "a denied command ran");
    assert!(
        dir.path().join("ran.txt").exists(),
        "a command no rule covers was refused"
    );
    assert!(
        !dir.path().join("secrets/key").exists(),
        "a denied write ran"
    );
    assert!(
        !dir.path().join("other.txt").exists(),
        "a patch ran while a path rule covers writes"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("allowed.txt")).unwrap(),
        "y",
        "a write no rule covers was refused"
    );
}

#[test]
fn agent_tool_lists_written_with_zavora_names_cover_the_harness_tools() {
    let cfg = RuntimeConfig {
        agent_name: "reviewer".to_string(),
        agent_allow_tools: vec!["fs_read".to_string(), "grep".to_string()],
        ..crate::test_support::base_cfg()
    };
    let policy = agent_tool_policy(&cfg).expect("a restricted agent gets a policy");
    let decide = |tool: &str| {
        adk_rust::futures::executor::block_on(
            policy.evaluate(&adk_rust::ToolPolicyRequest::new(tool, json!({}))),
        )
    };
    for allowed in ["read_file", "grep", "exit_plan_mode", "harness_help"] {
        assert_eq!(decide(allowed), PolicyDecision::Allow, "{allowed}");
    }
    for denied in [
        "write_file",
        "edit_file",
        "apply_patch",
        "bash",
        "shell_output",
        "glob",
    ] {
        assert!(
            matches!(decide(denied), PolicyDecision::Deny { .. }),
            "{denied} should be denied"
        );
    }

    let cfg = RuntimeConfig {
        agent_deny_tools: vec!["execute_bash".to_string()],
        ..crate::test_support::base_cfg()
    };
    let policy = agent_tool_policy(&cfg).unwrap();
    let decide = |tool: &str| {
        adk_rust::futures::executor::block_on(
            policy.evaluate(&adk_rust::ToolPolicyRequest::new(tool, json!({}))),
        )
    };
    assert!(matches!(decide("bash"), PolicyDecision::Deny { .. }));
    assert!(matches!(decide("shell_kill"), PolicyDecision::Deny { .. }));
    assert_eq!(decide("write_file"), PolicyDecision::Allow);
    assert!(agent_tool_policy(&crate::test_support::base_cfg()).is_none());
}

#[test]
fn agent_hooks_cover_the_harness_tools_their_matchers_name() {
    let mut cfg = crate::test_support::base_cfg();
    let hook = |matcher: Option<&str>| HookConfig {
        command: "./check.sh".to_string(),
        timeout_ms: 1000,
        max_output: 1024,
        matcher: matcher.map(str::to_string),
    };
    cfg.hooks.insert(
        HookPoint::PreTool,
        vec![
            hook(Some("execute_bash")),
            hook(Some("fs_*")),
            hook(Some("mcp__*")),
        ],
    );
    cfg.agent_source = AgentSource::Global;
    let set = hook_set(&cfg, false).expect("user hooks run in any folder");
    let matched = set
        .hooks
        .iter()
        .map(|spec| spec.matcher.clone().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(
        matched,
        [
            "bash",
            "shell_output",
            "shell_kill",
            "read_file",
            "write_file",
            "apply_patch"
        ]
    );
    assert!(set.hooks.iter().all(|spec| spec.source == HookSource::User
        && spec.command.contains("hook-shim pre_tool")
        && spec.failure() == HookFailure::Continue));

    cfg.agent_source = AgentSource::Local;
    assert!(
        hook_set(&cfg, false).is_none(),
        "an untrusted project's hooks are passed"
    );
    let set = hook_set(&cfg, true).unwrap();
    assert!(
        set.hooks
            .iter()
            .all(|spec| spec.source == HookSource::Workspace)
    );
}

#[test]
fn the_hook_shim_hands_hooks_zavoras_input() {
    let input = shim_input(
        "post_tool",
        &json!({ "tool": "bash", "args": { "command": "ls" }, "result": { "stdout": "a" } }),
    );
    assert_eq!(
        input,
        json!({
            "hook_point": "post_tool",
            "tool_name": "execute_bash",
            "harness_tool_name": "bash",
            "tool_input": { "command": "ls" },
            "tool_response": { "stdout": "a" },
        })
    );
}

#[test]
fn folder_trust_answers_the_harness_for_the_files_read_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let config = InstructionsConfig {
        project_files: Vec::new(),
        user_file: None,
        walk_up_to_git_root: false,
        nested_index: false,
        ..InstructionsConfig::default()
    };
    let loaded = ProjectInstructions::load(dir.path(), &config).unwrap();
    let trusted = FolderTrust::new(dir.path(), &config, true);
    let record = trusted.get(loaded.root_digest()).unwrap().unwrap();
    assert!(record.covers(&loaded.instructions_digest()));
    let untrusted = FolderTrust::new(dir.path(), &config, false);
    let record = untrusted.get(loaded.root_digest()).unwrap().unwrap();
    assert!(!record.covers(&loaded.instructions_digest()));
    assert!(
        trusted.set(record).is_err(),
        "trust is granted with `zavora trust`"
    );
}

#[test]
fn a_zavora_tool_named_like_a_harness_tool_is_renamed() {
    let ran = Arc::new(AtomicUsize::new(0));
    let tools = avoid_harness_names(vec![
        counting_tool("web_fetch", ran.clone()),
        counting_tool("github_ops", ran),
    ]);
    let names = tools
        .iter()
        .map(|tool| tool.name().to_string())
        .collect::<Vec<_>>();
    assert_eq!(names, ["zavora_web_fetch", "github_ops"]);
    assert!(is_replaced_tool("execute_bash") && is_replaced_tool("glob"));
    assert!(!is_replaced_tool("github_ops"));
}

fn request(tool: &str, args: Value) -> ToolConfirmationRequest {
    let mut request = ToolConfirmationRequest::new(tool, args);
    request.function_call_id = Some(format!("call-{tool}"));
    request
}

#[tokio::test]
async fn mode_holds_are_answered_by_the_approvals_that_answered_tools_before() {
    let policy = Arc::new(PermissionPolicy::from_rules(&rules(&[], &["fs_write"])).unwrap());
    let handler = ApprovalHandler::new(policy.clone(), &["execute_bash:cargo test*".to_string()])
        .with_always_allow(&[ToolPattern("edit_file".to_string())])
        .with_always_approve(false)
        .without_person();
    let approved = |tool: &str, args: Value| {
        let request = request(tool, args);
        let handler = &handler;
        async move { handler.decide_approval(&request).await.unwrap().decision }
    };
    use adk_rust::ToolConfirmationDecision::{Approve, Deny};
    // Stage 1's read-only commands still run without a prompt.
    assert_eq!(
        approved("bash", json!({ "command": "git status" })).await,
        Approve
    );
    // --approve-tool and always_allow, written with either name.
    assert_eq!(
        approved("bash", json!({ "command": "cargo test -p x" })).await,
        Approve
    );
    assert_eq!(
        approved("edit_file", json!({ "path": "a.rs" })).await,
        Approve
    );
    // Anything else waits for a person, and a headless run has none.
    let refused = handler
        .decide_approval(&request("bash", json!({ "command": "rm -rf target" })))
        .await
        .unwrap();
    assert_eq!(refused.decision, Deny);
    assert!(
        refused
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("no one to ask"),
        "{refused:?}"
    );
    // An ask rule still asks: always_allow and session trust never answer it.
    assert_eq!(approved("write_file", json!({ "path": "a" })).await, Deny);
}
