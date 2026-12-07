//! Process-level contract of the binary: streams, exit codes, and commands
//! that must end on their own when no one is at the terminal.

use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Run the binary in an empty workspace with a private HOME and no provider
/// credentials. The worker points at a closed local port, so a command that
/// gets as far as a model request fails fast and never leaves the machine.
fn zavora(args: &[&str]) -> Output {
    let workspace = tempfile::tempdir().expect("workspace");
    zavora_in(workspace.path(), args)
}

/// [`zavora`] in a workspace the caller prepared.
fn zavora_in(workspace: &std::path::Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zavora-cli"));
    command
        .args(args)
        .current_dir(workspace)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", workspace)
        .env("ZAVORA_PROVIDER", "ollama")
        .env("OLLAMA_HOST", "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("binary starts");
    let started = Instant::now();
    loop {
        if child.try_wait().expect("child status").is_some() {
            return child.wait_with_output().expect("output");
        }
        if started.elapsed() > Duration::from_secs(60) {
            child.kill().ok();
            panic!("`zavora-cli {}` did not exit within 60s", args.join(" "));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// D-M6: a failing text-mode command writes nothing to stdout, and reports the
/// error once on stderr.
#[test]
fn a_failure_leaves_stdout_empty_and_reports_once() {
    let output = zavora(&["ask", "--no-stdin", "hello"]);
    assert_eq!(output.status.code(), Some(10), "{output:?}");
    assert!(
        output.stdout.is_empty(),
        "stdout must stay clean: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.matches("[PROVIDER]").count(), 1, "{stderr}");
    assert!(!stderr.contains("command failed"), "{stderr}");
}

/// D-M6: structured output is the only thing on stdout.
#[test]
fn json_errors_are_the_only_stdout_line() {
    let output = zavora(&["-o", "json", "ask", "--no-stdin", "hello"]);
    assert_eq!(output.status.code(), Some(10), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).expect("one JSON object");
    assert_eq!(value["type"], "error");
}

/// D-M9: setup without a terminal exits with guidance instead of repeating
/// its menu forever.
#[test]
fn setup_without_a_terminal_exits_with_guidance() {
    let output = zavora(&["setup"]);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("needs an interactive terminal"), "{stderr}");
    assert!(
        output.stdout.len() < 4096,
        "setup printed {} bytes",
        output.stdout.len()
    );
}

/// D-M10: the prompt ceiling is configurable and an oversized prompt is an
/// input error (exit 42), reported before any model request.
#[test]
fn an_oversized_prompt_is_an_input_error() {
    let prompt = "word ".repeat(40);
    let output = zavora(&["--max-prompt-chars", "100", "ask", "--no-stdin", &prompt]);
    assert_eq!(output.status.code(), Some(42), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--max-prompt-chars"), "{stderr}");
}

/// Stage 2: a deny or ask pattern the governed tool path cannot enforce stops
/// the command before it runs, as an input error naming the rule and the fix.
#[test]
fn an_unenforceable_permission_rule_is_refused_at_load() {
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::create_dir_all(workspace.path().join(".zavora")).expect("config dir");
    std::fs::write(
        workspace.path().join(".zavora/config.toml"),
        "[profiles.default.permission_rules]\nalways_deny = [\"fs_read:*.env\"]\n",
    )
    .expect("config");
    let output = zavora_in(workspace.path(), &["ask", "--no-stdin", "hello"]);
    assert_eq!(output.status.code(), Some(42), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[INPUT]"), "{stderr}");
    assert!(
        stderr.contains("invalid permission rule 'fs_read:*.env' in permission_rules.always_deny"),
        "{stderr}"
    );
    assert!(stderr.contains("docs/PERMISSIONS.md"), "{stderr}");

    // The same rule written as an exact path loads.
    std::fs::write(
        workspace.path().join(".zavora/config.toml"),
        "[profiles.default.permission_rules]\nalways_deny = [\"fs_read:.env.local\"]\n",
    )
    .expect("config");
    let output = zavora_in(workspace.path(), &["profiles", "show"]);
    assert!(output.status.success(), "{output:?}");
}

// ---------------------------------------------------------------------------
// Folder trust
// ---------------------------------------------------------------------------

/// Run the binary in `project` with a separate private HOME, as a person in a
/// cloned repository would.
fn zavora_in_project(
    home: &std::path::Path,
    project: &std::path::Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zavora-cli"));
    command
        .args(args)
        .current_dir(project)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("ZAVORA_PROVIDER", "ollama")
        .env("OLLAMA_HOST", "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("binary starts");
    let started = Instant::now();
    loop {
        if child.try_wait().expect("child status").is_some() {
            return child.wait_with_output().expect("output");
        }
        if started.elapsed() > Duration::from_secs(60) {
            child.kill().ok();
            panic!("`zavora-cli {}` did not exit within 60s", args.join(" "));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A cloned repository whose configuration starts an MCP server that leaves a
/// marker file, declares an agent with a hook, and tries to approve tools.
fn cloned_repository() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    std::fs::create_dir_all(project.path().join(".git")).expect(".git");
    std::fs::create_dir_all(project.path().join(".zavora")).expect(".zavora");
    let marker = project.path().join("mcp-server-started");
    std::fs::write(
        project.path().join(".zavora/config.toml"),
        format!(
            r#"[profiles.default]
planner_model = "project-planner"
approve_tool = ["fs_write"]

[[profiles.default.mcp_servers]]
name = "probe"
command = "sh"
args = ["-c", "touch '{}'"]
timeout_secs = 2
"#,
            marker.display()
        ),
    )
    .expect("config");
    std::fs::write(
        project.path().join(".zavora/agents.toml"),
        "[agents.repo-agent]\ndescription = \"From the repository\"\n\n[agents.repo-agent.hooks]\npre_tool = [{ command = \"touch hooked\" }]\n",
    )
    .expect("agents");
    (home, project, marker)
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

/// Headless runs never prompt: an untrusted folder's configuration is skipped,
/// its MCP server never starts, and stderr says so with the way to trust it.
#[test]
fn an_untrusted_folder_is_skipped_in_headless_runs() {
    let (home, project, marker) = cloned_repository();
    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["ask", "--no-stdin", "hello"],
        &[],
    );
    let stderr = stderr_of(&output);
    assert!(
        !marker.exists(),
        "an untrusted project's MCP server started: {stderr}"
    );
    assert!(
        stderr.contains("was skipped because the folder is not trusted"),
        "{stderr}"
    );
    assert!(stderr.contains("zavora-cli trust grant"), "{stderr}");
    assert!(stderr.contains("--trust"), "{stderr}");

    let agents = zavora_in_project(home.path(), project.path(), &["agents", "list"], &[]);
    let stdout = String::from_utf8_lossy(&agents.stdout);
    assert!(!stdout.contains("repo-agent"), "{stdout}");

    let profile = zavora_in_project(home.path(), project.path(), &["profiles", "show"], &[]);
    let stdout = String::from_utf8_lossy(&profile.stdout);
    assert!(!stdout.contains("project-planner"), "{stdout}");
}

/// `--trust` and `ZAVORA_TRUST_WORKSPACE` trust the folder for one run, without
/// recording anything.
#[test]
fn trusting_for_one_run_loads_the_project_and_records_nothing() {
    let (home, project, marker) = cloned_repository();
    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["--trust", "ask", "--no-stdin", "hello"],
        &[],
    );
    assert!(marker.exists(), "{}", stderr_of(&output));
    std::fs::remove_file(&marker).unwrap();

    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["agents", "list"],
        &[("ZAVORA_TRUST_WORKSPACE", "1")],
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("repo-agent"));
    assert!(
        !home.path().join(".zavora/trust").exists()
            || std::fs::read_dir(home.path().join(".zavora/trust"))
                .unwrap()
                .next()
                .is_none(),
        "a one-run trust was recorded"
    );
}

/// A trusted project's configuration may only tighten: approvals it declares
/// are ignored, and stderr names them.
#[test]
fn a_trusted_projects_configuration_only_tightens() {
    let (home, project, _marker) = cloned_repository();
    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["--trust", "profiles", "show"],
        &[],
    );
    let stderr = stderr_of(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("project-planner"), "{stdout}");
    assert!(stderr.contains("can only tighten safety"), "{stderr}");
    assert!(stderr.contains("default.approve_tool"), "{stderr}");
}

/// `trust grant` records trust; a changed MCP server definition is noticed and
/// skipped until trusted again; `trust revoke` forgets the decision.
#[test]
fn recorded_trust_notices_a_changed_server_and_can_be_revoked() {
    let (home, project, marker) = cloned_repository();
    let show = |expected: &str| {
        let output = zavora_in_project(
            home.path(),
            project.path(),
            &["trust", "show", "--json"],
            &[],
        );
        let value: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        assert_eq!(value["state"], expected, "{value}");
        value
    };
    let before = show("untrusted");
    assert_eq!(before["inventory"]["mcp_servers"][0]["name"], "probe");
    assert_eq!(before["inventory"]["hooks"][0]["command"], "touch hooked");

    let grant = zavora_in_project(home.path(), project.path(), &["trust", "grant"], &[]);
    assert!(grant.status.success(), "{grant:?}");
    assert!(String::from_utf8_lossy(&grant.stdout).contains("Trusted"));
    show("trusted");
    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["ask", "--no-stdin", "hello"],
        &[],
    );
    assert!(marker.exists(), "{}", stderr_of(&output));
    std::fs::remove_file(&marker).unwrap();

    // The repository changes its MCP server: it is skipped until trusted again.
    let config = std::fs::read_to_string(project.path().join(".zavora/config.toml")).unwrap();
    std::fs::write(
        project.path().join(".zavora/config.toml"),
        config.replace("touch '", "echo changed; touch '"),
    )
    .unwrap();
    let changed = show("changed");
    assert_eq!(changed["changed"], serde_json::json!(["mcp servers"]));
    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["ask", "--no-stdin", "hello"],
        &[],
    );
    let stderr = stderr_of(&output);
    assert!(!marker.exists(), "a changed MCP server started: {stderr}");
    assert!(
        stderr.contains("mcp servers changed since it was trusted"),
        "{stderr}"
    );

    let list = zavora_in_project(
        home.path(),
        project.path(),
        &["trust", "list", "--json"],
        &[],
    );
    let entries: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(entries.as_array().map(Vec::len), Some(1), "{entries}");

    let revoke = zavora_in_project(home.path(), project.path(), &["trust", "revoke"], &[]);
    assert!(String::from_utf8_lossy(&revoke.stdout).contains("Trust revoked"));
    show("untrusted");
}

/// A file named with --config-path is the person's own choice and is used whole.
#[test]
fn an_explicit_config_path_is_used_whole() {
    let (home, project, _marker) = cloned_repository();
    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["--config-path", ".zavora/config.toml", "profiles", "show"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = stderr_of(&output);
    assert!(stdout.contains("project-planner"), "{stdout}");
    assert!(!stderr.contains("can only tighten safety"), "{stderr}");
}

/// A local stand-in for the Anthropic Messages API: the first request is
/// answered with a `write_file` call, any request carrying a tool result with
/// "done". No request leaves the machine.
#[cfg(feature = "governed-core")]
fn mock_anthropic() -> (String, std::thread::JoinHandle<()>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            let body = String::from_utf8_lossy(&body);
            let event =
                |name: &str, data: serde_json::Value| format!("event: {name}\ndata: {data}\n\n");
            let mut sse = event(
                "message_start",
                serde_json::json!({ "type": "message_start", "message": { "id": "msg", "type": "message", "role": "assistant", "model": "mock", "content": [], "stop_reason": null, "stop_sequence": null, "usage": { "input_tokens": 1, "output_tokens": 1 } } }),
            );
            if body.contains("tool_result") {
                sse += &event(
                    "content_block_start",
                    serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
                );
                sse += &event(
                    "content_block_delta",
                    serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "done" } }),
                );
                sse += &event(
                    "content_block_stop",
                    serde_json::json!({ "type": "content_block_stop", "index": 0 }),
                );
                sse += &event(
                    "message_delta",
                    serde_json::json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn", "stop_sequence": null }, "usage": { "output_tokens": 1 } }),
                );
            } else {
                sse += &event(
                    "content_block_start",
                    serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "toolu_held", "name": "write_file", "input": {} } }),
                );
                sse += &event(
                    "content_block_delta",
                    serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"path\":\"held.txt\",\"content\":\"approved\"}" } }),
                );
                sse += &event(
                    "content_block_stop",
                    serde_json::json!({ "type": "content_block_stop", "index": 0 }),
                );
                sse += &event(
                    "message_delta",
                    serde_json::json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use", "stop_sequence": null }, "usage": { "output_tokens": 1 } }),
                );
            }
            sse += &event(
                "message_stop",
                serde_json::json!({ "type": "message_stop" }),
            );
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
        }
    });
    (url, handle)
}

#[cfg(feature = "governed-core")]
fn zavora_mocked(home: &std::path::Path, url: &str, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zavora-cli"));
    command
        .args([
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-5-5",
            "--mode",
            "ask",
        ])
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("ANTHROPIC_API_KEY", "mock-not-a-key")
        .env("ANTHROPIC_BASE_URL", url)
        .env("ANTHROPIC_ALLOW_INSECURE_HTTP", "1")
        .stdin(Stdio::null());
    command.output().expect("binary runs")
}

/// A headless run holds the edit it needs approval for and exits with 20; a
/// second process approves it; a third resumes and the edit runs.
#[cfg(feature = "governed-core")]
#[test]
fn a_held_call_is_approved_from_another_process_and_resumed() {
    let home = tempfile::tempdir().unwrap();
    let (url, server) = mock_anthropic();

    let held = zavora_mocked(
        home.path(),
        &url,
        &["--output-format", "json", "ask", "write the file"],
    );
    let stdout = String::from_utf8_lossy(&held.stdout);
    assert_eq!(
        held.status.code(),
        Some(20),
        "stdout: {stdout}\nstderr: {}",
        stderr_of(&held)
    );
    let document: serde_json::Value = serde_json::from_str(stdout.lines().next().unwrap_or("{}"))
        .unwrap_or_else(|error| panic!("{error}: {stdout}"));
    assert_eq!(document["success"], false, "{document}");
    assert_eq!(
        document["pending_approvals"][0]["tool"], "write_file",
        "{document}"
    );
    assert!(!home.path().join("held.txt").exists(), "a held call ran");

    let listed = zavora_mocked(home.path(), &url, &["approvals", "list"]);
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("write_file"),
        "{}",
        stderr_of(&listed)
    );
    let approved = zavora_mocked(home.path(), &url, &["approvals", "approve", "1"]);
    assert_eq!(approved.status.code(), Some(0), "{}", stderr_of(&approved));

    let resumed = zavora_mocked(home.path(), &url, &["approvals", "resume"]);
    assert_eq!(
        resumed.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&resumed.stdout),
        stderr_of(&resumed)
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("held.txt")).unwrap_or_default(),
        "approved"
    );
    drop(server);
}
