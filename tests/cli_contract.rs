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
