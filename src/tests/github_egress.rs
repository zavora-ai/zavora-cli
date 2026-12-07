//! `github_ops` tests against a stand-in for the `gh` CLI.

use super::*;

#[test]
fn github_ops_issue_create_runs_expected_mocked_command() {
    let calls = std::cell::RefCell::new(Vec::<Vec<String>>::new());
    let payload = github_ops_tool_response_with_runner(
        &json!({
            "action": "issue_create",
            "repo": "zavora-ai/zavora-cli",
            "title": "Test issue",
            "body": "Issue body",
            "labels": ["bug", "sprint:8"]
        }),
        true,
        |args| {
            calls.borrow_mut().push(args.to_vec());
            Ok(GitHubCliOutput {
                success: true,
                exit_code: 0,
                stdout: "https://github.com/zavora-ai/zavora-cli/issues/999".to_string(),
                stderr: String::new(),
            })
        },
    );

    assert_eq!(payload["status"], "ok");
    assert_eq!(payload["action"], "issue_create");
    let calls = calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "issue");
    assert_eq!(calls[0][1], "create");
}

#[test]
fn github_ops_preflight_requires_auth_without_token() {
    let payload = github_ops_tool_response_with_runner(
        &json!({
            "action": "issue_create",
            "repo": "zavora-ai/zavora-cli",
            "title": "Needs auth",
            "body": "body"
        }),
        false,
        |_args| {
            Ok(GitHubCliOutput {
                success: false,
                exit_code: 1,
                stdout: String::new(),
                stderr: "not logged in".to_string(),
            })
        },
    );

    assert_eq!(payload["status"], "error");
    assert_eq!(payload["code"], "auth_required");
}

#[test]
fn github_ops_project_item_update_runs_expected_mocked_command() {
    let calls = std::cell::RefCell::new(Vec::<Vec<String>>::new());
    let payload = github_ops_tool_response_with_runner(
        &json!({
            "action": "project_item_update",
            "project_id": "PVT_kwDOBVKgdc4BPPxU",
            "item_id": "PVTI_lADOBVKgdc4BPPxUzglepjM",
            "field_id": "PVTSSF_lADOBVKgdc4BPPxUzg9te4w",
            "status_option_id": "98236657"
        }),
        true,
        |args| {
            calls.borrow_mut().push(args.to_vec());
            Ok(GitHubCliOutput {
                success: true,
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        },
    );

    assert_eq!(payload["status"], "ok");
    assert_eq!(payload["action"], "project_item_update");
    let calls = calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "project");
    assert_eq!(calls[0][1], "item-edit");
}
