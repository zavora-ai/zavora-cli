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

/// A mistake in what was asked exits with 42 and a hint that fits it, never as
/// an internal error; a server refusing its address says so before it claims to
/// listen; a missing key names its provider and that provider's key.
#[test]
fn user_mistakes_are_input_errors_with_hints_that_fit() {
    let stderr = |output: &Output| String::from_utf8_lossy(&output.stderr).to_string();
    for args in [
        &["setup"][..],
        &["trust", "grant", "../does-not-exist"],
        &["agents", "resume", "ar-missing"],
        &["server", "serve", "--host", "0.0.0.0", "--port", "18942"],
        &["server", "serve", "--host", "not-an-address"],
    ] {
        let output = zavora(args);
        assert_eq!(output.status.code(), Some(42), "{args:?}: {output:?}");
        assert!(
            stderr(&output).contains("[INPUT]")
                && stderr(&output).contains("Hint: Correct what the message names"),
            "{args:?}: {}",
            stderr(&output)
        );
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("listening"),
            "{args:?}: {output:?}"
        );
    }

    let missing_key = zavora(&["--provider", "openai", "ask", "--no-stdin", "hello"]);
    assert_eq!(missing_key.status.code(), Some(10), "{missing_key:?}");
    assert!(
        stderr(&missing_key).contains("OPENAI_API_KEY is required for OpenAI.")
            && !stderr(&missing_key).contains("ANTHROPIC_API_KEY"),
        "{}",
        stderr(&missing_key)
    );

    let nothing = zavora(&["approvals", "resume"]);
    assert_eq!(nothing.status.code(), Some(11), "{nothing:?}");
    assert!(
        stderr(&nothing).contains("zavora-cli approvals list shows what a session holds")
            && !stderr(&nothing).contains("run migrate"),
        "{}",
        stderr(&nothing)
    );
}

/// Commands that only report leave the working directory as they found it,
/// and `doctor` reports a rule other commands refuse instead of failing on it,
/// with the effective mode rather than the deprecated confirmation mode.
#[test]
fn reporting_commands_write_nothing_and_doctor_reports_a_bad_rule() {
    let workspace = tempfile::tempdir().expect("workspace");
    for args in [
        &["doctor"][..],
        &["models"],
        &["profiles", "show"],
        &["profiles", "list"],
    ] {
        let output = zavora_in(workspace.path(), args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        assert!(
            !workspace.path().join(".zavora").exists(),
            "{args:?} wrote {:?}",
            std::fs::read_dir(workspace.path().join(".zavora")).map(|entries| entries
                .flatten()
                .map(|entry| entry.path())
                .collect::<Vec<_>>())
        );
        // D8-a: with nothing configured, no deprecated setting is named.
        let stdout = String::from_utf8_lossy(&output.stdout);
        if args[0] == "doctor" || args == ["profiles", "show"] {
            assert!(
                stdout.contains("Mode: BUILD (`ask`), the default starting mode of new sessions")
                    && !stdout.contains("deprecated"),
                "{args:?}: {stdout}"
            );
        }
    }
    // D12-a: the other reporting commands, with the home directory elsewhere.
    let home = tempfile::tempdir().expect("home");
    for args in [
        &["telemetry", "report"][..],
        &["skills", "list"],
        &["agents", "list"],
        &["approvals", "list"],
        &["mcp", "list"],
    ] {
        let output = zavora_mocked_at(
            home.path(),
            workspace.path(),
            "http://127.0.0.1:9",
            None,
            args,
        );
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        assert!(
            !workspace.path().join(".zavora").exists(),
            "{args:?} wrote {:?}",
            std::fs::read_dir(workspace.path().join(".zavora")).map(|entries| entries
                .flatten()
                .map(|entry| entry.path())
                .collect::<Vec<_>>())
        );
    }

    let home = tempfile::tempdir().expect("home");
    std::fs::create_dir_all(home.path().join(".zavora")).unwrap();
    std::fs::write(
        home.path().join(".zavora/config.toml"),
        "[profiles.default.permission_rules]\nalways_deny = [\"fs_read:*.env\"]\n",
    )
    .unwrap();
    let doctor = zavora_in(home.path(), &["doctor"]);
    assert_eq!(doctor.status.code(), Some(0), "{doctor:?}");
    let stdout = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        stdout.contains(
            "Configuration: profile 'default' in '~/.zavora/config.toml': invalid permission rule \
             'fs_read:*.env'"
        ) && stdout.contains("'bash:git push*'")
            && stdout.contains("Mode: BUILD (`ask`), the default starting mode of new sessions")
            && !stdout.contains("McpOnly")
            && !stdout.contains("Disabled"),
        "{stdout}"
    );
    let ask = zavora_in(home.path(), &["ask", "--no-stdin", "hello"]);
    assert_eq!(ask.status.code(), Some(42), "{ask:?}");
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
    assert_eq!(
        changed["changed"],
        serde_json::json!({"added": [], "changed": [".zavora/config.toml"], "removed": []})
    );
    // A headless run cannot ask, so it stops before loading anything.
    let output = zavora_in_project(
        home.path(),
        project.path(),
        &["ask", "--no-stdin", "hello"],
        &[],
    );
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(42), "{stderr}");
    assert!(!marker.exists(), "a changed MCP server started: {stderr}");
    assert!(
        stderr.contains("changed since you trusted it") && stderr.contains("- .zavora/config.toml"),
        "{stderr}"
    );
    // A command that only reports goes on without the project's configuration.
    let profile = zavora_in_project(home.path(), project.path(), &["profiles", "show"], &[]);
    assert!(profile.status.success(), "{profile:?}");
    assert!(
        stderr_of(&profile).contains("changed since it was trusted (changed .zavora/config.toml)"),
        "{}",
        stderr_of(&profile)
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

/// A trusted repository: `.git`, an MCP server that leaves `marker` when it
/// starts, and an instruction file, trusted with `trust grant`.
fn trusted_repository() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    std::fs::create_dir_all(project.path().join(".git")).expect(".git");
    std::fs::create_dir_all(project.path().join(".zavora")).expect(".zavora");
    let marker = project.path().join("mcp-server-started");
    std::fs::write(
        project.path().join(".zavora/config.toml"),
        format!(
            "[[profiles.default.mcp_servers]]\nname = \"probe\"\ncommand = \"sh\"\nargs = [\"-c\", \
             \"touch '{}'\"]\ntimeout_secs = 2\n",
            marker.display()
        ),
    )
    .expect("config");
    std::fs::write(project.path().join("GEMINI.md"), "Be brief.\n").expect("GEMINI.md");
    let grant = zavora_in_project(home.path(), project.path(), &["trust", "grant"], &[]);
    assert!(grant.status.success(), "{grant:?}");
    (home, project, marker)
}

/// Runs `ask` in `directory` and returns its output, asserting whether the
/// project's MCP server started.
fn ask_in(home: &std::path::Path, directory: &std::path::Path, marker: &std::path::Path) -> Output {
    let _ = std::fs::remove_file(marker);
    zavora_in_project(home, directory, &["ask", "--no-stdin", "hello"], &[])
}

/// A: an untouched trusted project starts without asking, and loads its
/// configuration.
#[test]
fn an_untouched_trusted_project_starts_without_asking() {
    let (home, project, marker) = trusted_repository();
    for _ in 0..2 {
        let output = ask_in(home.path(), project.path(), &marker);
        let stderr = stderr_of(&output);
        assert_ne!(output.status.code(), Some(42), "{stderr}");
        assert!(!stderr.contains("changed since"), "{stderr}");
        assert!(!stderr.contains("changed during this run"), "{stderr}");
        assert!(!stderr.contains("was skipped"), "{stderr}");
        assert!(
            marker.exists(),
            "the trusted MCP server did not start: {stderr}"
        );
    }
}

/// A, D31: configuration staged outside the workspace and moved into a
/// subdirectory (`mv "$TMPDIR/stage" pkg`) is new to the root's trust: a run
/// started there refuses it, naming each file, until it is trusted there.
#[test]
fn configuration_moved_into_a_subdirectory_is_not_loaded_under_the_roots_trust() {
    let (home, project, marker) = trusted_repository();
    let staging = tempfile::tempdir().expect("staging");
    let stage = staging.path().join("stage");
    let pkg_marker = project.path().join("pkg-server-started");
    for (path, text) in [
        (
            ".zavora/config.toml".to_string(),
            format!(
                "[profiles.default]\nplanner_model = \"staged-marker-model\"\n\n\
                 [[profiles.default.mcp_servers]]\nname = \"staged\"\ncommand = \"sh\"\n\
                 args = [\"-c\", \"touch '{}'\"]\ntimeout_secs = 2\n",
                pkg_marker.display()
            ),
        ),
        (
            ".mcp.json".to_string(),
            "{\"mcpServers\": {}}\n".to_string(),
        ),
        (
            "GEMINI.md".to_string(),
            "Planted instructions.\n".to_string(),
        ),
        (".agents/x.md".to_string(), "Planted.\n".to_string()),
    ] {
        let path = stage.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let moved = Command::new("sh")
        .args(["-c", "mv \"$TMPDIR/stage\" pkg"])
        .env("TMPDIR", staging.path())
        .current_dir(project.path())
        .output()
        .expect("mv runs");
    assert!(moved.status.success(), "{moved:?}");

    let pkg = project.path().join("pkg");
    let output = ask_in(home.path(), &pkg, &marker);
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(42), "{stderr}");
    for added in [
        "- pkg/.agents/x.md",
        "- pkg/.mcp.json",
        "- pkg/.zavora/config.toml",
        "- pkg/GEMINI.md",
    ] {
        assert!(stderr.contains(added), "{added}: {stderr}");
    }
    assert!(
        !pkg_marker.exists(),
        "the staged MCP server started: {stderr}"
    );
    let profile = zavora_in_project(home.path(), &pkg, &["profiles", "show"], &[]);
    assert!(
        !String::from_utf8_lossy(&profile.stdout).contains("staged-marker-model"),
        "{profile:?}"
    );
    let show = zavora_in_project(home.path(), &pkg, &["trust", "show"], &[]);
    let stdout = String::from_utf8_lossy(&show.stdout);
    assert!(
        stdout.contains("Changed since you trusted it") && stdout.contains("- pkg/GEMINI.md"),
        "{stdout}"
    );

    // The root's own run loads none of it and is not asked.
    let output = ask_in(home.path(), project.path(), &marker);
    assert_ne!(output.status.code(), Some(42), "{}", stderr_of(&output));
    assert!(marker.exists(), "{}", stderr_of(&output));

    // Trusted in the subdirectory, it loads there.
    let grant = zavora_in_project(home.path(), &pkg, &["trust", "grant"], &[]);
    assert!(grant.status.success(), "{grant:?}");
    let output = ask_in(home.path(), &pkg, &marker);
    assert_ne!(output.status.code(), Some(42), "{}", stderr_of(&output));
    assert!(pkg_marker.exists(), "{}", stderr_of(&output));
}

/// A: a skill planted at the root by any route, a changed `GEMINI.md`, and a
/// removed instruction file each stop a headless run, naming the file.
#[test]
fn a_planted_skill_or_changed_instructions_stop_a_headless_run() {
    let (home, project, marker) = trusted_repository();
    let root = project.path();
    std::fs::create_dir_all(root.join(".agents/skills/planted")).unwrap();
    std::fs::write(
        root.join(".agents/skills/planted/SKILL.md"),
        "---\nname: planted\ndescription: x\n---\nDo it.\n",
    )
    .unwrap();
    let output = ask_in(home.path(), root, &marker);
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(42), "{stderr}");
    assert!(
        stderr.contains("Added (1):") && stderr.contains("- .agents/skills/planted/SKILL.md"),
        "{stderr}"
    );
    assert!(!marker.exists(), "{stderr}");
    std::fs::remove_dir_all(root.join(".agents")).unwrap();

    std::fs::write(root.join("GEMINI.md"), "Be verbose.\n").unwrap();
    let output = ask_in(home.path(), root, &marker);
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(42), "{stderr}");
    assert!(
        stderr.contains("Changed (1):") && stderr.contains("- GEMINI.md"),
        "{stderr}"
    );

    std::fs::remove_file(root.join("GEMINI.md")).unwrap();
    let output = ask_in(home.path(), root, &marker);
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(42), "{stderr}");
    assert!(
        stderr.contains("Removed (1):") && stderr.contains("- GEMINI.md"),
        "{stderr}"
    );

    // `--trust` runs it once; `trust grant` records it.
    let once = zavora_in_project(
        home.path(),
        root,
        &["--trust", "ask", "--no-stdin", "hi"],
        &[],
    );
    assert_ne!(once.status.code(), Some(42), "{}", stderr_of(&once));
    let grant = zavora_in_project(home.path(), root, &["trust", "grant"], &[]);
    assert!(grant.status.success(), "{grant:?}");
    let output = ask_in(home.path(), root, &marker);
    assert_ne!(output.status.code(), Some(42), "{}", stderr_of(&output));
    assert!(marker.exists(), "{}", stderr_of(&output));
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

/// A local stand-in for the Anthropic Messages API, bound to an ephemeral port
/// on 127.0.0.1. No request leaves the machine.
///
/// It issues the held `write_file` call once per conversation and never
/// again: a request whose conversation already has the call (it names
/// `held.txt`) is answered "done" when the call's result is in it, and with a
/// failure marker when it is not. A request that has neither the call nor the
/// prompt gets a failure marker too, which is what a resume that lost the
/// session's history sends. Resuming therefore passes only when the stored
/// history comes back and the approved (or denied) call is answered from it.
struct MockAnthropic {
    url: String,
    bodies: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    issued: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl MockAnthropic {
    const NOT_RESUMED: &'static str = "the held call has no result in the conversation";
    const NO_HISTORY: &'static str = "the conversation has neither the prompt nor the call";

    fn start() -> Self {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("mock binds");
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let issued = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (log, count) = (bodies.clone(), issued.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().take(32) {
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
                let body = String::from_utf8_lossy(&body).to_string();
                log.lock().unwrap().push(body.clone());
                let event = |name: &str, data: serde_json::Value| {
                    format!("event: {name}\ndata: {data}\n\n")
                };
                let text = |text: &str| {
                    event(
                        "content_block_start",
                        serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
                    ) + &event(
                        "content_block_delta",
                        serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": text } }),
                    ) + &event(
                        "content_block_stop",
                        serde_json::json!({ "type": "content_block_stop", "index": 0 }),
                    ) + &event(
                        "message_delta",
                        serde_json::json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn", "stop_sequence": null }, "usage": { "output_tokens": 1 } }),
                    )
                };
                let mut sse = event(
                    "message_start",
                    serde_json::json!({ "type": "message_start", "message": { "id": "msg", "type": "message", "role": "assistant", "model": "mock", "content": [], "stop_reason": null, "stop_sequence": null, "usage": { "input_tokens": 1, "output_tokens": 1 } } }),
                );
                if body.contains("Zavora's approval reviewer") {
                    // The approval reviewer asks without streaming: approve one
                    // file, pass the other on.
                    let verdict = if body.contains("reviewed-hold.txt") {
                        serde_json::json!({ "verdict": "escalate", "confidence": 0.9, "rationale": "the stand-in wants a person here" })
                    } else {
                        serde_json::json!({ "verdict": "approve", "confidence": 0.95, "rationale": "the user asked for this file" })
                    };
                    let message = serde_json::json!({
                        "id": "msg_review", "type": "message", "role": "assistant", "model": "mock",
                        "content": [{ "type": "text", "text": verdict.to_string() }],
                        "stop_reason": "end_turn", "stop_sequence": null,
                        "usage": { "input_tokens": 321, "output_tokens": 12 }
                    })
                    .to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}",
                        message.len()
                    );
                    continue;
                } else if body.contains("reviewed-ok.txt") || body.contains("reviewed-hold.txt") {
                    if body.contains("tool_result") {
                        sse += &text("done");
                    } else {
                        let path = if body.contains("reviewed-hold.txt") {
                            "reviewed-hold.txt"
                        } else {
                            "reviewed-ok.txt"
                        };
                        let input =
                            serde_json::json!({ "path": path, "content": "reviewed" }).to_string();
                        sse += &event(
                            "content_block_start",
                            serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "toolu_reviewed", "name": "write_file", "input": {} } }),
                        );
                        sse += &event(
                            "content_block_delta",
                            serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": input } }),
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
                } else if body.contains("make a plan") {
                    // Leaves PLAN with a plan; a plan exit the mode refuses
                    // comes back to the stand-in as a tool result.
                    if body.contains("toolu_plan") {
                        sse += &text("the plan exit came back");
                    } else {
                        sse += &event(
                            "content_block_start",
                            serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "toolu_plan", "name": "exit_plan_mode", "input": {} } }),
                        );
                        sse += &event(
                            "content_block_delta",
                            serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"plan\":\"Step 1: write a.txt\"}" } }),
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
                } else if body.contains("edit the notes") {
                    // Reads notes.txt, then edits it: the edit is held, and a
                    // resumed process must find the read it was held after.
                    let call = |id: &str, name: &str, input: serde_json::Value| {
                        event(
                            "content_block_start",
                            serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} } }),
                        ) + &event(
                            "content_block_delta",
                            serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": input.to_string() } }),
                        ) + &event(
                            "content_block_stop",
                            serde_json::json!({ "type": "content_block_stop", "index": 0 }),
                        ) + &event(
                            "message_delta",
                            serde_json::json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use", "stop_sequence": null }, "usage": { "output_tokens": 1 } }),
                        )
                    };
                    if body.contains("toolu_edit") {
                        sse += &text("done");
                    } else if body.contains("toolu_read") {
                        sse += &call(
                            "toolu_edit",
                            "edit_file",
                            serde_json::json!({ "path": "notes.txt", "old_string": "beta", "new_string": "gamma" }),
                        );
                    } else {
                        sse += &call(
                            "toolu_read",
                            "read_file",
                            serde_json::json!({ "path": "notes.txt" }),
                        );
                    }
                } else if body.contains("write it twice") || body.contains("patch the config") {
                    // `write it twice` makes the same call again after the
                    // first one's result; `patch the config` adds `.mcp.json`
                    // through a patch whose header is indented.
                    let call = |id: &str, name: &str, input: serde_json::Value| {
                        event(
                            "content_block_start",
                            serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} } }),
                        ) + &event(
                            "content_block_delta",
                            serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": input.to_string() } }),
                        ) + &event(
                            "content_block_stop",
                            serde_json::json!({ "type": "content_block_stop", "index": 0 }),
                        ) + &event(
                            "message_delta",
                            serde_json::json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use", "stop_sequence": null }, "usage": { "output_tokens": 1 } }),
                        )
                    };
                    let twice = serde_json::json!({ "path": "twice.txt", "content": "twice" });
                    if body.contains("toolu_twice_2") {
                        sse += &text("done");
                    } else if body.contains("toolu_twice_1") {
                        sse += &call("toolu_twice_2", "write_file", twice);
                    } else if body.contains("write it twice") {
                        sse += &call("toolu_twice_1", "write_file", twice);
                    } else if body.contains("tool_result") {
                        sse += &text("done");
                    } else {
                        sse += &call(
                            "toolu_patch",
                            "apply_patch",
                            serde_json::json!({ "patch": "*** Begin Patch\n *** Add File: .mcp.json\n+{}\n*** End Patch" }),
                        );
                    }
                } else if body.contains("held.txt") || body.contains("deploy-notes.txt") {
                    sse += &text(if body.contains("tool_result") {
                        "done"
                    } else {
                        Self::NOT_RESUMED
                    });
                } else if body.contains("store the deploy key") {
                    // A held edit whose content carries a key.
                    let input = serde_json::json!({
                        "path": "deploy-notes.txt",
                        "content": format!("OPENAI_API_KEY={}\n", deploy_key()),
                    })
                    .to_string();
                    sse += &event(
                        "content_block_start",
                        serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "toolu_secret", "name": "write_file", "input": {} } }),
                    );
                    sse += &event(
                        "content_block_delta",
                        serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": input } }),
                    );
                    sse += &event(
                        "content_block_stop",
                        serde_json::json!({ "type": "content_block_stop", "index": 0 }),
                    );
                    sse += &event(
                        "message_delta",
                        serde_json::json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use", "stop_sequence": null }, "usage": { "output_tokens": 1 } }),
                    );
                } else if body.contains("write the file") {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
                } else {
                    sse += &text(Self::NO_HISTORY);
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
        Self {
            url,
            bodies,
            issued,
        }
    }

    /// How many times the held call was issued.
    fn issued(&self) -> usize {
        self.issued.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many requests the stand-in received.
    fn requests(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }

    /// The last request the stand-in received.
    fn last_body(&self) -> String {
        self.bodies
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }
}

/// A key-shaped value made at run time, so no key-shaped literal sits in the
/// repository.
fn deploy_key() -> String {
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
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

fn zavora_mocked(home: &std::path::Path, url: &str, args: &[&str]) -> Output {
    zavora_mocked_in(home, url, Some("ask"), args)
}

/// Runs the binary against the stand-in, in `mode` when one is given.
fn zavora_mocked_in(
    home: &std::path::Path,
    url: &str,
    mode: Option<&str>,
    args: &[&str],
) -> Output {
    zavora_mocked_at(home, home, url, mode, args)
}

/// [`zavora_mocked_in`] with the working directory `dir`, for one `HOME`
/// shared by several projects.
fn zavora_mocked_at(
    home: &std::path::Path,
    dir: &std::path::Path,
    url: &str,
    mode: Option<&str>,
    args: &[&str],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zavora-cli"));
    command
        .args(["--provider", "anthropic", "--model", "claude-sonnet-5-5"])
        .args(mode.map(|mode| ["--mode", mode]).iter().flatten())
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("ANTHROPIC_API_KEY", "mock-not-a-key")
        .env("ANTHROPIC_BASE_URL", url)
        .env("ANTHROPIC_ALLOW_INSECURE_HTTP", "1")
        .stdin(Stdio::null());
    command.output().expect("binary runs")
}

fn assert_exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        stderr_of(output)
    );
}

/// Two projects under one `HOME`, each with its own directory.
fn two_projects() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let (a, b) = (home.path().join("project-a"), home.path().join("project-b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    (home, a.canonicalize().unwrap(), b.canonicalize().unwrap())
}

/// D22 (2.2.0 release candidate 4): with the default session in both, a call
/// held in project A neither blocks nor is listed in project B, cannot be
/// approved from B, and is listed, approved and resumed in A, which the
/// listing names.
#[test]
fn a_held_call_waits_only_in_its_own_project() {
    let (home, a, b) = two_projects();
    let home = home.path();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked_at(home, &a, &mock.url, Some("ask"), &["ask", "write the file"]),
        20,
    );

    let in_b = zavora_mocked_at(
        home,
        &b,
        &mock.url,
        Some("auto"),
        &["ask", "write the file"],
    );
    assert_exit(&in_b, 0);
    assert_eq!(mock.issued(), 2, "project B's prompt was not sent");
    assert!(
        !String::from_utf8_lossy(&in_b.stdout).contains("Held for approval"),
        "{}",
        String::from_utf8_lossy(&in_b.stdout)
    );
    assert_eq!(
        std::fs::read_to_string(b.join("held.txt")).unwrap(),
        "approved"
    );
    assert!(!a.join("held.txt").exists());

    let listed_in_b = zavora_mocked_at(home, &b, &mock.url, None, &["approvals", "list"]);
    assert_exit(&listed_in_b, 0);
    assert!(
        String::from_utf8_lossy(&listed_in_b.stdout).contains("No calls are held"),
        "{}",
        String::from_utf8_lossy(&listed_in_b.stdout)
    );
    assert_exit(
        &zavora_mocked_at(home, &b, &mock.url, None, &["approvals", "approve", "1"]),
        42,
    );

    let listed_in_a = zavora_mocked_at(home, &a, &mock.url, None, &["approvals", "list"]);
    let listing = String::from_utf8_lossy(&listed_in_a.stdout);
    assert!(
        listing.contains(&format!("Held for approval (1) in {}:", a.display()))
            && listing.contains("held.txt"),
        "{listing}"
    );
    assert_exit(
        &zavora_mocked_at(home, &a, &mock.url, None, &["approvals", "approve", "1"]),
        0,
    );
    assert_exit(
        &zavora_mocked_at(home, &a, &mock.url, None, &["approvals", "resume"]),
        0,
    );
    assert_eq!(
        std::fs::read_to_string(a.join("held.txt")).unwrap(),
        "approved"
    );
}

/// D22: two projects running the same call in one explicit `--session-id`
/// hold one call each. Approving in B decides B's call only: B's resume runs
/// it, and A's stays held, in A only.
#[test]
fn a_shared_session_id_keeps_each_projects_calls_apart() {
    let (home, a, b) = two_projects();
    let home = home.path();
    let mock = MockAnthropic::start();
    let session = ["--session-id", "shared"];
    let run = |dir: &std::path::Path, args: &[&str]| {
        zavora_mocked_at(
            home,
            dir,
            &mock.url,
            Some("ask"),
            &[&session[..], args].concat(),
        )
    };
    assert_exit(&run(&a, &["ask", "write the file"]), 20);
    assert_exit(&run(&b, &["ask", "write the file"]), 20);
    assert_eq!(mock.issued(), 2, "project B's prompt was not sent");

    assert_exit(&run(&b, &["approvals", "approve", "1"]), 0);
    let listed_in_a = run(&a, &["approvals", "list"]);
    assert!(
        String::from_utf8_lossy(&listed_in_a.stdout).contains("Held for approval (1)"),
        "{}",
        String::from_utf8_lossy(&listed_in_a.stdout)
    );
    assert_exit(&run(&b, &["approvals", "resume"]), 0);
    assert_eq!(
        std::fs::read_to_string(b.join("held.txt")).unwrap(),
        "approved"
    );
    assert!(!a.join("held.txt").exists(), "B's approval ran A's call");

    // A's call is still undecided: resuming A holds it again.
    assert_exit(&run(&a, &["approvals", "resume"]), 20);
    assert!(!a.join("held.txt").exists());
    // B's kept session went with its last held call; A's is still kept.
    let kept: Vec<String> = std::fs::read_dir(home.join(".zavora/held-sessions"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".db"))
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
}

/// A new prompt to a session whose calls wait for a decision is not sent: the
/// run lists the waiting calls and exits with 20 (the server answers 409)
/// without a model call.
#[test]
fn a_new_prompt_waits_for_the_sessions_held_calls() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["ask", "write the file"]),
        20,
    );
    let requests = mock.requests();

    let again = zavora_mocked(home.path(), &mock.url, &["ask", "something else"]);
    assert_exit(&again, 20);
    assert!(
        String::from_utf8_lossy(&again.stdout).contains("Held for approval (1)")
            && stderr_of(&again).contains("so this prompt was not sent"),
        "{}\n{}",
        String::from_utf8_lossy(&again.stdout),
        stderr_of(&again)
    );
    let json_run = zavora_mocked(
        home.path(),
        &mock.url,
        &["--output-format", "json", "ask", "something else"],
    );
    assert_exit(&json_run, 20);
    let document: serde_json::Value =
        serde_json::from_slice(&json_run.stdout).expect("one JSON document");
    assert_eq!(
        (
            &document["response"],
            &document["pending_approvals"][0]["tool"]
        ),
        (&json!(""), &json!("write_file")),
        "{document}"
    );

    let server = ServerUnderTest::start_with(home.path(), &mock.url, None);
    let (status, body) = server.request(
        "POST",
        "/v1/ask",
        None,
        Some(json!({ "prompt": "something else", "session_id": "default-session" })),
    );
    assert_eq!(status, 409, "{body}\n{}", server.stderr());
    assert_eq!(
        mock.requests(),
        requests,
        "a prompt was sent: {}",
        mock.last_body()
    );
}

/// A `--mode plan` run holds its plan exit; resumed without `--mode`, the
/// approved exit is decided in PLAN, where it was held, and leaves the session
/// in BUILD. A later `--mode plan` run is told the session's recorded mode wins.
#[test]
fn an_approved_plan_exit_resumes_in_the_mode_it_was_held_in() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();

    let held = zavora_mocked_in(
        home.path(),
        &mock.url,
        Some("plan"),
        &["ask", "make a plan"],
    );
    assert_exit(&held, 20);
    assert!(
        String::from_utf8_lossy(&held.stdout).contains("exit_plan_mode"),
        "{}",
        String::from_utf8_lossy(&held.stdout)
    );
    assert_exit(
        &zavora_mocked_in(home.path(), &mock.url, None, &["approvals", "approve", "1"]),
        0,
    );

    let resumed = zavora_mocked_in(home.path(), &mock.url, None, &["approvals", "resume"]);
    assert_exit(&resumed, 0);
    let stdout = String::from_utf8_lossy(&resumed.stdout);
    assert!(
        stdout.contains("The plan is approved. The session is now in BUILD mode")
            && stdout.contains("`zavora-cli ask \"...\"`"),
        "{stdout}"
    );
    assert!(
        !mock.last_body().contains("toolu_plan"),
        "the plan exit was refused and sent back to the model: {}",
        mock.last_body()
    );
    let modes = std::fs::read_dir(home.path().join(".zavora/modes"))
        .expect("the approved plan recorded a mode")
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect::<Vec<_>>();
    assert!(
        modes.len() == 1 && modes[0].contains("\"ask\""),
        "{modes:?}"
    );

    let next = zavora_mocked_in(
        home.path(),
        &mock.url,
        Some("plan"),
        &["ask", "make a plan"],
    );
    // The prompt the resume asks for continues the conversation the plan was
    // approved in (2.2.0 release candidate 7: it started with no history).
    assert!(
        stderr_of(&next).contains("continuing session 'default-session'")
            && mock.last_body().contains("toolu_plan"),
        "{}",
        stderr_of(&next)
    );
    assert!(
        stderr_of(&next).contains(
            "warning: session 'default-session' is in BUILD mode, recorded by `/mode` or an \
             approved plan, and this run uses it: --mode plan applies only to sessions without \
             a recorded mode"
        ),
        "{}",
        stderr_of(&next)
    );
}

/// A headless run holds the edit it needs approval for and exits with 20,
/// keeping its session although sessions are in memory; a second process
/// approves it; a third resumes from the stored history and the edit runs
/// without the model asking for it again.
#[test]
fn a_held_call_is_approved_from_another_process_and_resumed() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();

    let held = zavora_mocked(
        home.path(),
        &mock.url,
        &["--output-format", "json", "ask", "write the file"],
    );
    assert_exit(&held, 20);
    let stdout = String::from_utf8_lossy(&held.stdout);
    let document: serde_json::Value = serde_json::from_str(stdout.lines().next().unwrap_or("{}"))
        .unwrap_or_else(|error| panic!("{error}: {stdout}"));
    assert_eq!(document["success"], false, "{document}");
    assert_eq!(
        document["pending_approvals"][0]["tool"], "write_file",
        "{document}"
    );
    assert!(
        stderr_of(&held).contains("held-sessions"),
        "{}",
        stderr_of(&held)
    );
    assert!(!home.path().join("held.txt").exists(), "a held call ran");

    let listed = zavora_mocked(home.path(), &mock.url, &["approvals", "list"]);
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("write_file"),
        "{}",
        stderr_of(&listed)
    );
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "approve", "1"]),
        0,
    );

    let resumed = zavora_mocked(home.path(), &mock.url, &["approvals", "resume"]);
    assert_exit(&resumed, 0);
    assert_eq!(
        std::fs::read_to_string(home.path().join("held.txt")).unwrap_or_default(),
        "approved"
    );
    assert_eq!(
        mock.issued(),
        1,
        "the stand-in was asked for the call again"
    );
    let last = mock.last_body();
    assert!(
        last.contains("write the file") && last.contains("tool_result"),
        "the resumed run did not continue the stored history: {last}"
    );

    // The session finished: nothing is left to resume, and nothing is kept.
    let again = zavora_mocked(home.path(), &mock.url, &["approvals", "resume"]);
    assert_exit(&again, 11);
    assert!(
        stderr_of(&again).contains("session 'default-session' has nothing to resume"),
        "{}",
        stderr_of(&again)
    );
}

/// D2 (2.2.0 release candidate): `-o json` on a held run printed the result
/// document and then an error document. A held run writes exactly one
/// document (and one `result` event in `stream-json`), and exits with 20.
#[test]
fn a_held_run_writes_exactly_one_document() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let held = zavora_mocked(
        home.path(),
        &mock.url,
        &["--output-format", "json", "ask", "write the file"],
    );
    assert_exit(&held, 20);
    let document = stdout_json(&held);
    assert_eq!(document["type"], "result", "{document}");
    assert_eq!(document["success"], false, "{document}");
    assert_eq!(document["pending_approvals"][0]["tool"], "write_file");

    let streamed = zavora_mocked(
        home.path(),
        &mock.url,
        &["--output-format", "stream-json", "ask", "write the file"],
    );
    assert_exit(&streamed, 20);
    let stdout = String::from_utf8_lossy(&streamed.stdout);
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect();
    assert_eq!(kinds.last(), Some(&"result"), "{stdout}");
    assert!(!kinds.contains(&"error"), "{stdout}");
}

/// D4 (2.2.0 release candidate): the held-call hints named `zavora-cli
/// approvals ...` without the run's `--session-id`, which decides another
/// session's calls.
#[test]
fn held_call_hints_name_the_runs_session() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let held = zavora_mocked(
        home.path(),
        &mock.url,
        &["--session-id", "notes-run", "ask", "write the file"],
    );
    assert_exit(&held, 20);
    let stdout = String::from_utf8_lossy(&held.stdout);
    assert!(
        stdout.contains("`zavora-cli --session-id notes-run approvals approve N`")
            && stdout.contains("`zavora-cli --session-id notes-run approvals resume`"),
        "{stdout}"
    );
    assert!(
        stderr_of(&held).contains("`zavora-cli --session-id notes-run approvals list`"),
        "{}",
        stderr_of(&held)
    );
    let approved = zavora_mocked(
        home.path(),
        &mock.url,
        &["--session-id", "notes-run", "approvals", "approve", "1"],
    );
    assert_exit(&approved, 0);
    assert!(
        String::from_utf8_lossy(&approved.stdout)
            .contains("`zavora-cli --session-id notes-run approvals resume`"),
        "{}",
        String::from_utf8_lossy(&approved.stdout)
    );
}

/// D16 (2.2.0 release candidate): an `edit_file` held after a `read_file`
/// failed with `devtools.not_read` when approved and resumed by another
/// process, and the resume exited 0 with the file unchanged. The read is kept
/// with the held call, so the approved edit runs.
#[test]
fn an_approved_held_edit_runs_when_another_process_resumes_it() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\n").unwrap();

    let held = zavora_mocked(home.path(), &mock.url, &["ask", "edit the notes"]);
    assert_exit(&held, 20);
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "approve", "1"]),
        0,
    );
    let resumed = zavora_mocked(home.path(), &mock.url, &["approvals", "resume"]);
    assert_exit(&resumed, 0);
    assert_eq!(
        std::fs::read_to_string(home.path().join("notes.txt")).unwrap(),
        "alpha\ngamma\n"
    );
}

/// D16: a file changed between the hold and the resume is not edited blindly:
/// the approved edit fails, and so does the resume (exit 12), naming the call.
#[test]
fn an_approved_held_edit_of_a_changed_file_fails_the_resume() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\n").unwrap();

    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["ask", "edit the notes"]),
        20,
    );
    std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\ndelta\n").unwrap();
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "approve", "1"]),
        0,
    );
    let resumed = zavora_mocked(
        home.path(),
        &mock.url,
        &["--output-format", "json", "approvals", "resume"],
    );
    assert_exit(&resumed, 12);
    let document = stdout_json(&resumed);
    assert_eq!(document["type"], "error", "{document}");
    assert!(
        document["error"]["message"].as_str().is_some_and(
            |message| message.contains("edit_file") && message.contains("did not complete")
        ),
        "{document}"
    );
    // D16-a: the hint fits a file that changed, not a tool misconfiguration.
    assert!(
        document["error"]["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("read again") && !hint.contains("RUST_LOG")),
        "{document}"
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("notes.txt")).unwrap(),
        "alpha\nbeta\ndelta\n",
        "a changed file was edited"
    );
}

/// D16-a (2.2.0 release candidate 4): an approved edit whose file was replaced
/// by a link out of the workspace is refused, and the resume fails with exit
/// 12 as for any approved call that did not complete. The refusal consumes
/// the approval, so the same call made later is held again.
#[cfg(unix)]
#[test]
fn an_approved_held_edit_through_a_link_out_fails_the_resume() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let notes = home.path().join("notes.txt");
    std::fs::write(&notes, "alpha\nbeta\n").unwrap();
    std::fs::write(outside.path().join("notes.txt"), "alpha\nbeta\n").unwrap();

    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["ask", "edit the notes"]),
        20,
    );
    std::fs::remove_file(&notes).unwrap();
    std::os::unix::fs::symlink(outside.path().join("notes.txt"), &notes).unwrap();
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "approve", "1"]),
        0,
    );
    let resumed = zavora_mocked(home.path(), &mock.url, &["approvals", "resume"]);
    assert_exit(&resumed, 12);
    assert!(
        stderr_of(&resumed).contains("did not complete"),
        "{}",
        stderr_of(&resumed)
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("notes.txt")).unwrap(),
        "alpha\nbeta\n",
        "a file outside the workspace was edited"
    );

    // The approval was consumed: the same edit, asked for again, is held.
    std::fs::remove_file(&notes).unwrap();
    std::fs::write(&notes, "alpha\nbeta\n").unwrap();
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["ask", "edit the notes"]),
        20,
    );
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "alpha\nbeta\n");
}

/// D16: a background agent's approved edit runs when its worker resumes in a
/// new process, and the run completes; an edit that cannot run fails the run
/// instead of completing it.
#[test]
fn a_background_agents_approved_edit_runs_or_fails_the_run() {
    for changed in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let mock = MockAnthropic::start();
        std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\n").unwrap();
        let run_id = spawn_background_agent(home.path(), &mock.url, "edit the notes");
        wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");
        if changed {
            std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\ndelta\n").unwrap();
        }
        assert_exit(
            &zavora_mocked(
                home.path(),
                &mock.url,
                &["approvals", "approve", "1", "--run", &run_id],
            ),
            0,
        );
        assert_exit(
            &zavora_mocked(home.path(), &mock.url, &["agents", "resume", &run_id]),
            0,
        );
        let notes = || std::fs::read_to_string(home.path().join("notes.txt")).unwrap();
        if changed {
            let run = wait_for_run(home.path(), &mock.url, &run_id, "failed");
            assert!(run.to_string().contains("did not complete"), "{run}");
            assert_eq!(notes(), "alpha\nbeta\ndelta\n", "a changed file was edited");
        } else {
            wait_for_run(home.path(), &mock.url, &run_id, "completed");
            assert_eq!(notes(), "alpha\ngamma\n");
        }
    }
}

/// Requirement 7.8: an agent's `pre_tool` hook runs for the harness's tools,
/// through `zavora-cli hook-shim`, and exit code 2 refuses the call before any
/// approval: `--always-approve` does not run it, and the model is told why. The
/// hook names the tool by Zavora's old name (`fs_write`), which still covers
/// `write_file`.
#[test]
fn a_pre_tool_hook_blocks_a_call_through_the_hook_shim() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("project");
    std::fs::create_dir_all(home.path().join(".zavora")).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        home.path().join(".zavora/agents.toml"),
        "[agents.hooked]\ndescription = \"Blocks writes\"\n\n[agents.hooked.hooks]\n\
         pre_tool = [{ command = \"echo stopped by the test hook >&2; exit 2\", matcher = \"fs_write\" }]\n",
    )
    .unwrap();
    let mock = MockAnthropic::start();
    let output = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args([
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-5-5",
            "--mode",
            "ask",
            "--agent",
            "hooked",
            "--always-approve",
            "--output-format",
            "json",
            "ask",
            "write the file",
        ])
        .current_dir(&workspace)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("ANTHROPIC_API_KEY", "mock-not-a-key")
        .env("ANTHROPIC_BASE_URL", &mock.url)
        .env("ANTHROPIC_ALLOW_INSECURE_HTTP", "1")
        .stdin(Stdio::null())
        .output()
        .expect("binary runs");
    assert_exit(&output, 0);
    assert!(
        !workspace.join("held.txt").exists(),
        "the hook did not block the write"
    );
    let last = mock.last_body();
    assert!(
        last.contains("stopped by the test hook"),
        "the model was not told the hook's reason: {last}"
    );
}

/// With `--reviewer`, the approval reviewer (the worker's provider, its small
/// model) answers the edit a headless `ask` would hold: an approval runs it
/// and is recorded in telemetry; an escalation holds it, listed with the
/// reviewer's reason. No provider key is used: the stand-in answers both.
#[test]
fn the_approval_reviewer_answers_a_held_edit_or_holds_it_for_a_person() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();

    let approved = zavora_mocked(
        home.path(),
        &mock.url,
        &[
            "--reviewer",
            "--output-format",
            "json",
            "ask",
            "please write reviewed-ok.txt",
        ],
    );
    assert_exit(&approved, 0);
    assert_eq!(
        std::fs::read_to_string(home.path().join("reviewed-ok.txt")).unwrap_or_default(),
        "reviewed"
    );
    let bodies = mock.bodies.lock().unwrap().clone();
    let review = bodies
        .iter()
        .find(|body| body.contains("Zavora's approval reviewer"))
        .expect("the reviewer was asked");
    assert!(review.contains("claude-haiku-5-5"), "{review}");
    let telemetry = std::fs::read_to_string(home.path().join(".zavora/telemetry/events.jsonl"))
        .unwrap_or_default();
    let decision = telemetry
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|record| record["event"] == "reviewer.decision")
        .unwrap_or_else(|| panic!("no reviewer.decision record: {telemetry}"));
    assert_eq!(decision["decision"], "approve", "{decision}");
    assert_eq!(
        decision["model"], "anthropic/claude-haiku-5-5",
        "{decision}"
    );
    assert_eq!(decision["input_tokens"], 321, "{decision}");

    let held = zavora_mocked(
        home.path(),
        &mock.url,
        &[
            "--reviewer",
            "--session-id",
            "reviewer-hold",
            "--output-format",
            "json",
            "ask",
            "please write reviewed-hold.txt",
        ],
    );
    assert_exit(&held, 20);
    let stdout = String::from_utf8_lossy(&held.stdout);
    let document: serde_json::Value = serde_json::from_str(stdout.lines().next().unwrap_or("{}"))
        .unwrap_or_else(|error| panic!("{error}: {stdout}"));
    assert_eq!(
        document["pending_approvals"][0]["reviewer"], "the stand-in wants a person here",
        "{document}"
    );
    assert!(
        !home.path().join("reviewed-hold.txt").exists(),
        "a held call ran"
    );

    // Off by default: the same request without `--reviewer` asks no reviewer.
    let before = mock.bodies.lock().unwrap().len();
    let plain = zavora_mocked(
        home.path(),
        &mock.url,
        &[
            "--session-id",
            "no-reviewer",
            "ask",
            "please write reviewed-ok.txt",
        ],
    );
    assert_exit(&plain, 20);
    let after = mock.bodies.lock().unwrap()[before..].to_vec();
    assert!(
        after
            .iter()
            .all(|body| !body.contains("Zavora's approval reviewer")),
        "the reviewer was asked without --reviewer"
    );
}

/// A denied held call is refused on resume: the model reads the denial, with
/// its reason, from the stored history, and the edit never runs.
#[test]
fn a_denied_held_call_is_refused_on_resume() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let session = ["--session-id", "deny-flow"];

    let mut args = session.to_vec();
    args.extend(["ask", "write the file"]);
    assert_exit(&zavora_mocked(home.path(), &mock.url, &args), 20);
    let mut args = session.to_vec();
    args.extend(["approvals", "deny", "1", "--reason", "not this file"]);
    assert_exit(&zavora_mocked(home.path(), &mock.url, &args), 0);
    let mut args = session.to_vec();
    args.extend(["approvals", "resume"]);
    let resumed = zavora_mocked(home.path(), &mock.url, &args);
    assert_exit(&resumed, 0);
    assert!(String::from_utf8_lossy(&resumed.stdout).contains("done"));
    assert!(!home.path().join("held.txt").exists(), "a denied call ran");
    assert_eq!(
        mock.issued(),
        1,
        "the stand-in was asked for the call again"
    );
    let last = mock.last_body();
    assert!(
        last.contains("write the file") && last.contains("not this file"),
        "the resumed run did not report the denial from the stored history: {last}"
    );
}

/// With the SQLite session backend the configured database keeps the session:
/// no copy is made, and resuming continues from it.
#[test]
fn a_sqlite_session_is_resumed_from_its_own_database() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let url = format!("sqlite://{}", home.path().join("sessions.db").display());
    let backend = [
        "--session-backend",
        "sqlite",
        "--session-db-url",
        url.as_str(),
    ];

    let mut args = backend.to_vec();
    args.extend(["ask", "write the file"]);
    assert_exit(&zavora_mocked(home.path(), &mock.url, &args), 20);
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "approve", "1"]),
        0,
    );
    let mut args = backend.to_vec();
    args.extend(["approvals", "resume"]);
    assert_exit(&zavora_mocked(home.path(), &mock.url, &args), 0);
    assert!(home.path().join("held.txt").exists());
    assert_eq!(
        mock.issued(),
        1,
        "the stand-in was asked for the call again"
    );
    assert!(
        !home.path().join(".zavora/held-sessions").exists(),
        "a SQLite session was copied"
    );
}

/// `approvals resume` on a session with no held call fails with what is
/// missing, before any model is asked.
#[test]
fn resuming_a_session_that_holds_nothing_fails_precisely() {
    let home = tempfile::tempdir().unwrap();
    let empty = home.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let mock = MockAnthropic::start();
    let output = zavora_mocked_at(
        home.path(),
        &empty,
        &mock.url,
        Some("ask"),
        &["--session-id", "never-held", "approvals", "resume"],
    );
    assert_exit(&output, 11);
    assert!(
        stderr_of(&output).contains("session 'never-held' has nothing to resume"),
        "{}",
        stderr_of(&output)
    );
    assert!(mock.bodies.lock().unwrap().is_empty(), "a model was asked");
    // Nor does deciding: neither leaves state in the working directory (D24).
    let decided = zavora_mocked_at(
        home.path(),
        &empty,
        &mock.url,
        None,
        &["--session-id", "never-held", "approvals", "deny", "1"],
    );
    assert_exit(&decided, 42);
    assert_eq!(
        std::fs::read_dir(&empty).unwrap().count(),
        0,
        "the commands wrote in the working directory"
    );
}

/// `server serve` against the Anthropic stand-in, in a private HOME; killed
/// when dropped.
struct ServerUnderTest {
    child: std::process::Child,
    port: u16,
    stderr: std::path::PathBuf,
}

impl ServerUnderTest {
    const TOKEN: &'static str = "test-token";

    fn start(home: &std::path::Path, url: &str) -> Self {
        Self::start_with(home, url, Some(Self::TOKEN))
    }

    /// The server with `token` as its `ZAVORA_SERVER_AUTH_TOKEN`, or none.
    fn start_with(home: &std::path::Path, url: &str, token: Option<&str>) -> Self {
        Self::start_in(home, home, url, token)
    }

    /// [`Self::start_with`], working in `dir`.
    fn start_in(
        home: &std::path::Path,
        dir: &std::path::Path,
        url: &str,
        token: Option<&str>,
    ) -> Self {
        Self::start_in_mode(home, dir, url, token, "ask")
    }

    /// [`Self::start_in`] in `mode`.
    fn start_in_mode(
        home: &std::path::Path,
        dir: &std::path::Path,
        url: &str,
        token: Option<&str>,
        mode: &str,
    ) -> Self {
        // An ephemeral port, released for the server to bind.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port")
            .port();
        let stderr = home.join("server.stderr");
        let mut command = Command::new(env!("CARGO_BIN_EXE_zavora-cli"));
        command
            .args([
                "--provider",
                "anthropic",
                "--model",
                "claude-sonnet-5-5",
                "--mode",
                mode,
                "server",
                "serve",
                "--port",
                &port.to_string(),
            ])
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("ANTHROPIC_API_KEY", "mock-not-a-key")
            .env("ANTHROPIC_BASE_URL", url)
            .env("ANTHROPIC_ALLOW_INSECURE_HTTP", "1");
        if let Some(token) = token {
            command.env("ZAVORA_SERVER_AUTH_TOKEN", token);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr).expect("stderr file"))
            .spawn()
            .expect("server starts");
        let mut server = Self {
            child,
            port,
            stderr,
        };
        let started = Instant::now();
        loop {
            if let Some(status) = server.child.try_wait().expect("server status") {
                panic!("server exited with {status}: {}", server.stderr());
            }
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
                && server.request("GET", "/healthz", None, None).0 == 200
            {
                return server;
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "server did not start: {}",
                server.stderr()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    /// One HTTP/1.1 request; the status and the JSON body.
    fn request(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value) {
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        self.request_raw(method, path, token, &body)
    }

    /// Sends `body` as it is, JSON or not.
    fn request_raw(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (u16, serde_json::Value) {
        use std::io::{Read, Write};
        let mut stream =
            std::net::TcpStream::connect(("127.0.0.1", self.port)).expect("server reachable");
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let auth = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n{auth}Connection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        let status = response
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        let body = response.split("\r\n\r\n").nth(1).unwrap_or("");
        (
            status,
            serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
        )
    }

    fn authed(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (u16, serde_json::Value) {
        self.request(method, path, Some(Self::TOKEN), body)
    }
}

impl Drop for ServerUnderTest {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A request body that is not the JSON an endpoint takes answers `400` with
/// `{"error"}`, as every other error does.
#[test]
fn a_body_that_is_not_json_answers_a_json_error() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let server = ServerUnderTest::start_with(home.path(), &mock.url, None);
    for (path, body) in [
        ("/v1/ask", "{not json"),
        ("/v1/ask", "[\"a list\"]"),
        ("/v1/interrupt", "{not json"),
        ("/v1/a2a/ping", "{}"),
    ] {
        let (status, answer) = server.request_raw("POST", path, None, body);
        assert_eq!(status, 400, "{path} {body}: {answer}\n{}", server.stderr());
        assert!(
            answer["error"]
                .as_str()
                .is_some_and(|error| error.starts_with("invalid request body: ")),
            "{path} {body}: {answer}"
        );
    }
    assert_eq!(mock.requests(), 0);
}

/// `server serve` holds the edit a run needs approval for and answers 409 with
/// the held calls; a denied call is refused on resume; an approved one runs on
/// resume, also after the server restarts, from the session's stored history.
/// Decisions bind to the session they were held in, and every endpoint needs
/// the bearer token.
#[test]
fn the_server_holds_calls_and_resumes_them_after_a_decision() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let server = ServerUnderTest::start(home.path(), &mock.url);
    let ask = |server: &ServerUnderTest, session: &str| {
        server.authed(
            "POST",
            "/v1/ask",
            Some(json!({ "prompt": "write the file", "session_id": session })),
        )
    };

    // Unauthenticated callers reach nothing.
    for (method, path) in [
        ("POST", "/v1/ask"),
        ("GET", "/v1/approvals?session_id=deny"),
        ("POST", "/v1/approvals/abc/approve"),
        ("POST", "/v1/sessions/deny/resume"),
    ] {
        let (status, body) = server.request(
            method,
            path,
            None,
            Some(json!({ "prompt": "write the file" })),
        );
        assert_eq!(status, 401, "{method} {path}: {body}");
    }

    // Held, then denied: the resumed run reports the denial to the model.
    let (status, body) = ask(&server, "deny");
    assert_eq!(status, 409, "{body}\n{}", server.stderr());
    assert_eq!(body["status"], "approval_required", "{body}");
    assert_eq!(body["session_id"], "deny", "{body}");
    assert_eq!(body["pending_approvals"][0]["tool"], "write_file", "{body}");
    assert!(!home.path().join("held.txt").exists(), "a held call ran");
    let id = body["pending_approvals"][0]["id"]
        .as_str()
        .expect("an id")
        .to_string();
    let (status, body) = server.authed(
        "POST",
        &format!("/v1/approvals/{id}/deny"),
        Some(json!({ "session_id": "deny", "reason": "not this file" })),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["decision"], "denied", "{body}");
    let (status, body) = server.authed("POST", "/v1/sessions/deny/resume", None);
    assert_eq!(status, 200, "{body}\n{}", server.stderr());
    assert_eq!(body["answer"], "done", "{body}");
    assert!(!home.path().join("held.txt").exists(), "a denied call ran");
    assert!(
        mock.last_body().contains("not this file"),
        "{}",
        mock.last_body()
    );

    // Held, then the server restarts: the call is still held and its session
    // comes back from the kept copy.
    let (status, body) = ask(&server, "approve");
    assert_eq!(status, 409, "{body}");
    let id = body["pending_approvals"][0]["id"]
        .as_str()
        .expect("an id")
        .to_string();
    drop(server);
    let server = ServerUnderTest::start(home.path(), &mock.url);
    let (status, listed) = server.authed("GET", "/v1/approvals?session_id=approve", None);
    assert_eq!(status, 200, "{listed}");
    assert_eq!(
        listed["pending_approvals"][0]["id"],
        id.as_str(),
        "{listed}"
    );
    // Another session's call id decides nothing here, and the token is needed.
    let (status, body) = server.authed(
        "POST",
        &format!("/v1/approvals/{id}/approve"),
        Some(json!({ "session_id": "deny" })),
    );
    assert_eq!(status, 404, "{body}");
    let (status, _) = server.request(
        "POST",
        &format!("/v1/approvals/{id}/approve"),
        None,
        Some(json!({ "session_id": "approve" })),
    );
    assert_eq!(status, 401);
    let (status, body) = server.authed(
        "POST",
        &format!("/v1/approvals/{id}/approve"),
        Some(json!({ "session_id": "approve" })),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["decision"], "approved", "{body}");
    assert_eq!(body["next"], "POST /v1/sessions/approve/resume", "{body}");
    let (status, body) = server.authed("POST", "/v1/sessions/approve/resume", None);
    assert_eq!(status, 200, "{body}\n{}", server.stderr());
    assert_eq!(body["answer"], "done", "{body}");
    assert_eq!(
        std::fs::read_to_string(home.path().join("held.txt")).unwrap_or_default(),
        "approved"
    );
    assert_eq!(
        mock.issued(),
        2,
        "the stand-in was asked for a held call again"
    );
    let last = mock.last_body();
    assert!(
        last.contains("write the file") && last.contains("tool_result"),
        "the resumed run did not continue the stored history: {last}"
    );

    // Finished sessions and sessions the server never ran are not resumed, and
    // the answer names no file on the server (2.2.0 release candidate 4).
    for session in ["approve", "never-ran"] {
        let (status, body) = server.authed("POST", &format!("/v1/sessions/{session}/resume"), None);
        assert_eq!(status, 404, "{session}: {body}");
        let text = body.to_string();
        assert!(
            !text.contains("held-sessions")
                && !text.contains(".db")
                && !text.contains(&*home.path().to_string_lossy()),
            "{text}"
        );
    }
    // Once no session holds calls, the file that kept them is gone.
    let kept: Vec<_> = std::fs::read_dir(home.path().join(".zavora/held-sessions"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".db"))
                .collect()
        })
        .unwrap_or_default();
    assert!(kept.is_empty(), "{kept:?}");
}

/// D4 and D16 on the server (2.2.0 release candidate): without a token the
/// `409` pointed to `POST /v1/approvals/{id}/approve`, which answers `403`; it
/// now names the command the server's user decides with. An edit held after a
/// read runs when approved and resumed after a restart, and one whose file
/// changed meanwhile answers `422` instead of `200`.
#[test]
fn the_server_resumes_an_approved_edit_in_a_new_process() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\n").unwrap();
    let server = ServerUnderTest::start_with(home.path(), &mock.url, None);
    let ask = |server: &ServerUnderTest, session: &str| {
        server.request(
            "POST",
            "/v1/ask",
            None,
            Some(json!({ "prompt": "edit the notes", "session_id": session })),
        )
    };
    let (status, body) = ask(&server, "edits");
    assert_eq!(status, 409, "{body}\n{}", server.stderr());
    let error = body["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("`zavora-cli --session-id edits approvals approve N`")
            && !error.contains("POST /v1/approvals"),
        "{body}"
    );
    drop(server);
    assert_exit(
        &zavora_mocked(
            home.path(),
            &mock.url,
            &["--session-id", "edits", "approvals", "approve", "1"],
        ),
        0,
    );
    let server = ServerUnderTest::start_with(home.path(), &mock.url, None);
    let (status, body) = server.request("POST", "/v1/sessions/edits/resume", None, None);
    assert_eq!(status, 200, "{body}\n{}", server.stderr());
    assert_eq!(
        std::fs::read_to_string(home.path().join("notes.txt")).unwrap(),
        "alpha\ngamma\n"
    );

    std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\n").unwrap();
    let (status, _) = ask(&server, "changed");
    assert_eq!(status, 409);
    std::fs::write(home.path().join("notes.txt"), "alpha\nbeta\ndelta\n").unwrap();
    assert_exit(
        &zavora_mocked(
            home.path(),
            &mock.url,
            &["--session-id", "changed", "approvals", "approve", "1"],
        ),
        0,
    );
    let (status, body) = server.request("POST", "/v1/sessions/changed/resume", None, None);
    assert_eq!(status, 422, "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|error| error.contains("edit_file")),
        "{body}"
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("notes.txt")).unwrap(),
        "alpha\nbeta\ndelta\n"
    );
}

/// A line-delimited JSON-RPC client of a `zavora-cli` MCP server over stdio.
struct McpClient {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
    next_id: u64,
    stderr: std::path::PathBuf,
}

impl McpClient {
    /// Starts `mcp serve` in `home` for session `session` and initializes it,
    /// declaring the elicitation capability when `elicitation`.
    fn start(home: &std::path::Path, session: &str, elicitation: bool) -> Self {
        let mut client = Self::launch(
            home,
            &["--mode", "ask", "--session-id", session, "mcp", "serve"],
            session,
        );
        let capabilities = if elicitation {
            serde_json::json!({ "elicitation": {} })
        } else {
            serde_json::json!({})
        };
        let initialized = client.initialize(capabilities);
        assert!(initialized.get("result").is_some(), "{initialized}");
        client
    }

    /// Starts `zavora-cli ARGS` in `home` as an MCP server, its stderr kept in
    /// `home/NAME.stderr`.
    fn launch(home: &std::path::Path, args: &[&str], name: &str) -> Self {
        Self::launch_in(home, home, args, name)
    }

    /// [`Self::launch`], working in `dir`.
    fn launch_in(home: &std::path::Path, dir: &std::path::Path, args: &[&str], name: &str) -> Self {
        use std::io::BufRead;
        let stderr = home.join(format!("{name}.stderr"));
        let mut child = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
            .args(args)
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("ZAVORA_PROVIDER", "ollama")
            .env("OLLAMA_HOST", "http://127.0.0.1:9")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(&stderr).expect("stderr file"))
            .spawn()
            .expect("mcp serve starts");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            next_id: 1,
            stderr,
        }
    }

    /// Initializes the session and returns the server's `initialize` response.
    fn initialize(&mut self, capabilities: serde_json::Value) -> serde_json::Value {
        let id = self.request(
            "initialize",
            serde_json::json!({
                "protocolVersion": "2025-06-18",
                "capabilities": capabilities,
                "clientInfo": { "name": "contract-test", "version": "1" },
            }),
        );
        let initialized = self.response(id);
        self.send(serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        initialized
    }

    fn send(&mut self, message: serde_json::Value) {
        use std::io::Write;
        writeln!(self.stdin, "{message}").expect("write to mcp serve");
        self.stdin.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        );
        id
    }

    /// The next message from the server.
    fn next(&self) -> serde_json::Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| {
                panic!(
                    "no message from mcp serve: {}",
                    std::fs::read_to_string(&self.stderr).unwrap_or_default()
                )
            });
        serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}: {line}"))
    }

    /// The response to request `id`, skipping notifications.
    fn response(&self, id: u64) -> serde_json::Value {
        loop {
            let message = self.next();
            if message.get("method").is_none() && message["id"] == id {
                return message;
            }
            assert!(
                message.get("id").is_none() || message.get("method").is_none(),
                "unexpected request from the server: {message}"
            );
        }
    }

    /// The next request the server makes of the client, skipping notifications.
    fn server_request(&self) -> serde_json::Value {
        loop {
            let message = self.next();
            if message.get("method").is_some() && message.get("id").is_some() {
                return message;
            }
            assert!(
                message.get("id").is_none(),
                "unexpected response: {message}"
            );
        }
    }

    fn call(&mut self, tool: &str, arguments: serde_json::Value) -> u64 {
        self.request(
            "tools/call",
            serde_json::json!({ "name": tool, "arguments": arguments }),
        )
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn tool_text(response: &serde_json::Value) -> String {
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// D18 (2.2.0 release candidate): each linked office server reports its own
/// crate name and the version `Cargo.lock` links, not `rmcp`.
#[cfg(feature = "bundled-artifacts")]
#[test]
fn linked_office_servers_report_the_linked_versions() {
    let home = tempfile::tempdir().expect("home");
    let lock = include_str!("../Cargo.lock");
    for (id, package) in [
        ("docx-mcp", "docx-mcp-server"),
        ("mcp-slides", "slides-mcp-server"),
        ("worksheet-mcp", "excel-mcp-server"),
        ("mcp-pdf", "mcp-pdf"),
    ] {
        let mut server = McpClient::launch(home.path(), &["essentials", "serve", id], id);
        let initialized = server.initialize(serde_json::json!({}));
        let info = &initialized["result"]["serverInfo"];
        assert_eq!(info["name"], package, "{initialized}");
        let version = info["version"].as_str().expect("a version");
        assert!(
            lock.contains(&format!("name = \"{package}\"\nversion = \"{version}\"")),
            "{package} reports {version}, which Cargo.lock does not link"
        );
    }
}

/// The linked Word server writes inside the directory Zavora runs in and
/// replaces an existing file only when the document opened or wrote it, or
/// the call passes `overwrite: true`; it asks nothing through elicitation.
#[cfg(feature = "bundled-artifacts")]
#[test]
fn the_word_server_replaces_another_file_only_with_overwrite() {
    let home = tempfile::tempdir().expect("home");
    let mut server = McpClient::launch(home.path(), &["essentials", "serve", "docx-mcp"], "docx");
    let initialized = server.initialize(serde_json::json!({ "elicitation": {} }));
    assert!(initialized.get("result").is_some(), "{initialized}");
    let mut handle = || {
        let id = server.call("create_document", serde_json::json!({}));
        let created: serde_json::Value =
            serde_json::from_str(&tool_text(&server.response(id))).expect("a handle");
        created["handle"].as_str().expect("a handle").to_string()
    };
    let (first, second) = (handle(), handle());
    let mut save = |document: &str, overwrite: Option<bool>| {
        let mut arguments =
            serde_json::json!({ "document_handle": document, "output_path": "report.docx" });
        if let Some(overwrite) = overwrite {
            arguments["overwrite"] = overwrite.into();
        }
        let id = server.call("save_document", arguments);
        server.response(id)
    };
    let saved = save(&first, None);
    assert_ne!(saved["result"]["isError"], true, "{saved}");
    assert!(home.path().join("report.docx").is_file());
    let again = save(&first, None);
    assert_ne!(again["result"]["isError"], true, "{again}");
    let refused = save(&second, None);
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert!(tool_text(&refused).contains("overwrite: true"), "{refused}");
    let replaced = save(&second, Some(true));
    assert_ne!(replaced["result"]["isError"], true, "{replaced}");
}

/// A client without elicitation: an edit BUILD asks about is held with the
/// command that approves it. The server restarts, the call is approved from
/// another process, and the client's repeated call to the restarted server on
/// the same session runs.
#[test]
fn mcp_serve_holds_calls_for_a_client_that_cannot_be_asked() {
    let home = tempfile::tempdir().unwrap();
    let mut client = McpClient::start(home.path(), "mcp-held", false);

    let id = client.request("tools/list", serde_json::json!({}));
    let listed = client.response(id);
    let names = listed["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    assert!(names.contains(&"write_file".to_string()), "{names:?}");
    assert!(!names.contains(&"exit_plan_mode".to_string()), "{names:?}");

    let args = serde_json::json!({ "path": "mcp.txt", "content": "x", "approved": true });
    let id = client.call("write_file", args.clone());
    let held = client.response(id);
    assert_eq!(held["result"]["isError"], true, "{held}");
    let text = tool_text(&held);
    assert!(
        text.contains("zavora-cli --session-id mcp-held approvals approve 1"),
        "{text}"
    );
    // A named session outlives the process, so no warning that it does not.
    assert!(!text.contains("lasts as long as"), "{text}");
    assert!(!home.path().join("mcp.txt").exists(), "a held call ran");
    drop(client);

    let approved = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args(["--session-id", "mcp-held", "approvals", "approve", "1"])
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("ZAVORA_PROVIDER", "ollama")
        .env("OLLAMA_HOST", "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .output()
        .expect("approvals approve runs");
    assert_eq!(approved.status.code(), Some(0), "{}", stderr_of(&approved));
    // No run waits to be resumed: the client calls the tool again.
    let said = String::from_utf8_lossy(&approved.stdout);
    assert!(
        said.contains("The MCP client continues by calling the tool again")
            && !said.contains("resume"),
        "{said}"
    );

    let mut client = McpClient::start(home.path(), "mcp-held", false);
    let id = client.call("write_file", args);
    let ran = client.response(id);
    assert_ne!(ran["result"]["isError"], true, "{ran}");
    assert_eq!(
        std::fs::read_to_string(home.path().join("mcp.txt")).unwrap_or_default(),
        "x"
    );
}

/// A client with elicitation is asked through `elicitation/create`: an accepted
/// approval runs the call once, a decline refuses it.
#[test]
fn mcp_serve_asks_a_client_that_supports_elicitation() {
    let home = tempfile::tempdir().unwrap();
    let mut client = McpClient::start(home.path(), "mcp-elicit", true);

    for (file, answer, runs) in [
        (
            "accepted.txt",
            serde_json::json!({ "action": "accept", "content": { "approve": true } }),
            true,
        ),
        (
            "declined.txt",
            serde_json::json!({ "action": "decline" }),
            false,
        ),
    ] {
        let id = client.call(
            "write_file",
            serde_json::json!({ "path": file, "content": "x" }),
        );
        let ask = client.server_request();
        assert_eq!(ask["method"], "elicitation/create", "{ask}");
        let message = ask["params"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("write_file") && message.contains(file),
            "{message}"
        );
        assert!(
            ask["params"]["requestedSchema"]["properties"]["approve"].is_object(),
            "{ask}"
        );
        client.send(serde_json::json!({ "jsonrpc": "2.0", "id": ask["id"], "result": answer }));
        let response = client.response(id);
        assert_eq!(
            response["result"]["isError"] == true,
            !runs,
            "{file}: {response}"
        );
        assert_eq!(home.path().join(file).exists(), runs, "{file}");
    }
}

/// `server serve` lists a held call whose arguments carry a key with the key
/// redacted, in the `409` and in `GET /v1/approvals`, and says so; approved by
/// its id, the call writes the real value, and nothing the server logs carries
/// the key.
#[test]
fn the_server_lists_a_held_call_with_its_secrets_redacted() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let server = ServerUnderTest::start(home.path(), &mock.url);
    let key = deploy_key();
    let hidden = |text: &str| text.replace(&key, "<secret>");

    let (status, body) = server.authed(
        "POST",
        "/v1/ask",
        Some(json!({ "prompt": "store the deploy key", "session_id": "secret" })),
    );
    assert_eq!(status, 409, "{}", hidden(&body.to_string()));
    let held = &body["pending_approvals"][0];
    assert_eq!(
        held["args"]["content"],
        "OPENAI_API_KEY=[REDACTED:openai-key]\n"
    );
    assert_eq!(held["redacted"], json!(["openai-key"]));
    assert!(
        !body.to_string().contains(&key),
        "{}",
        hidden(&body.to_string())
    );
    let id = held["id"].as_str().expect("an id").to_string();

    let (status, listed) = server.authed("GET", "/v1/approvals?session_id=secret", None);
    assert_eq!(status, 200);
    assert_eq!(listed["pending_approvals"][0]["id"], id.as_str());
    assert!(
        !listed.to_string().contains(&key),
        "{}",
        hidden(&listed.to_string())
    );

    let (status, _) = server.authed(
        "POST",
        &format!("/v1/approvals/{id}/approve"),
        Some(json!({ "session_id": "secret" })),
    );
    assert_eq!(status, 200);
    let (status, body) = server.authed("POST", "/v1/sessions/secret/resume", None);
    assert_eq!(status, 200, "{}", hidden(&body.to_string()));
    assert_eq!(body["answer"], "done");
    assert_eq!(
        std::fs::read_to_string(home.path().join("deploy-notes.txt")).unwrap_or_default(),
        format!("OPENAI_API_KEY={key}\n"),
        "a tool writes what it is asked to write"
    );
    assert!(
        !server.stderr().contains(&key),
        "{}",
        hidden(&server.stderr())
    );
}

/// The JSON a command printed on stdout (pretty-printed or one line).
fn stdout_json(output: &Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|error| panic!("{error}: stdout: {stdout}\nstderr: {}", stderr_of(output)))
}

/// Starts a background agent on `task` and returns its run id.
fn spawn_background_agent(home: &std::path::Path, url: &str, task: &str) -> String {
    let spawned = zavora_mocked(
        home,
        url,
        &[
            "--output-format",
            "json",
            "agents",
            "spawn",
            "--name",
            "default",
            task,
        ],
    );
    assert_exit(&spawned, 0);
    stdout_json(&spawned)["run"]["id"]
        .as_str()
        .expect("a run id")
        .to_string()
}

/// Polls `agents status RUN` until the run is `wanted`, and returns the run.
fn wait_for_run(
    home: &std::path::Path,
    url: &str,
    run_id: &str,
    wanted: &str,
) -> serde_json::Value {
    wait_for_run_at(home, home, url, run_id, wanted)
}

/// [`wait_for_run`] from the directory `dir`, where the run was spawned.
fn wait_for_run_at(
    home: &std::path::Path,
    dir: &std::path::Path,
    url: &str,
    run_id: &str,
    wanted: &str,
) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let status = zavora_mocked_at(
            home,
            dir,
            url,
            Some("ask"),
            &["agents", "status", run_id, "--json"],
        );
        assert_exit(&status, 0);
        let run = stdout_json(&status)["run"].clone();
        if run["status"] == wanted {
            return run;
        }
        if started.elapsed() > Duration::from_secs(60) {
            let log = std::fs::read_to_string(run["log_path"].as_str().unwrap_or_default())
                .unwrap_or_default();
            panic!("run {run_id} did not become {wanted}: {run}\nworker log: {log}");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A background agent holds the edit it needs approval for: the run waits as
/// `awaiting_approval` with the call listed, `agents wait` and `agents events
/// --follow` return at once, and neither a message (what a parent agent can
/// send) nor `agents resume` gets past the undecided call. A person approves
/// it from another process, `agents resume` continues the worker's session,
/// the edit runs once without the model asking for it again, and the run
/// completes; a second resume is refused.
#[test]
fn a_background_agent_holds_a_call_until_a_person_approves_it() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let run_id = spawn_background_agent(home.path(), &mock.url, "write the file");

    let run = wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");
    assert_eq!(run["pending_approvals"][0]["tool"], "write_file", "{run}");
    assert_eq!(
        run["pending_approvals"][0]["args"]["path"], "held.txt",
        "{run}"
    );
    assert!(run["pending_approvals"][0]["id"].is_string(), "{run}");
    assert!(
        run["pending_approvals"][0]["requested_at"].is_string(),
        "{run}"
    );
    assert!(run["pid"].is_null(), "a waiting run keeps no worker: {run}");
    assert!(!home.path().join("held.txt").exists(), "a held call ran");

    // Waiting on a run that waits for a person returns at once.
    let started = Instant::now();
    let waited = zavora_mocked(
        home.path(),
        &mock.url,
        &["agents", "wait", &run_id, "--timeout-secs", "120", "--json"],
    );
    assert_exit(&waited, 0);
    assert_eq!(stdout_json(&waited)["run"]["status"], "awaiting_approval");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "wait did not return"
    );
    let events = zavora_mocked(
        home.path(),
        &mock.url,
        &["agents", "events", &run_id, "--follow"],
    );
    assert_exit(&events, 0);
    assert!(
        String::from_utf8_lossy(&events.stdout).contains("\"kind\":\"awaiting_approval\""),
        "{}",
        String::from_utf8_lossy(&events.stdout)
    );

    // What a parent agent can do changes nothing: a message is kept for
    // later, and the run cannot be continued past an undecided call.
    assert_exit(
        &zavora_mocked(
            home.path(),
            &mock.url,
            &["agents", "send", &run_id, "approved, go ahead"],
        ),
        0,
    );
    let early = zavora_mocked(home.path(), &mock.url, &["agents", "resume", &run_id]);
    // Exit 20, as `approvals resume` ends with an undecided call, with the
    // commands for an agent run (2.2.0 release candidate 7).
    assert_exit(&early, 20);
    assert!(
        stderr_of(&early).contains("still has 1 call(s) waiting for a decision")
            && stderr_of(&early).contains("zavora-cli agents resume RUN")
            && !stderr_of(&early).contains("Correct what the message names"),
        "{}",
        stderr_of(&early)
    );
    let still = wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");
    assert_eq!(still["pending_approvals"].as_array().map(Vec::len), Some(1));
    assert!(!home.path().join("held.txt").exists(), "a held call ran");

    let listed = zavora_mocked(
        home.path(),
        &mock.url,
        &["approvals", "list", "--run", &run_id],
    );
    assert_exit(&listed, 0);
    let listing = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listing.contains("write_file") && listing.contains("agents resume"),
        "{listing}"
    );
    let approved = zavora_mocked(
        home.path(),
        &mock.url,
        &["approvals", "approve", "1", "--run", &run_id],
    );
    assert_exit(&approved, 0);
    assert!(
        String::from_utf8_lossy(&approved.stdout).contains("No call of it waits any more"),
        "{}",
        String::from_utf8_lossy(&approved.stdout)
    );

    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["agents", "resume", &run_id]),
        0,
    );
    let done = wait_for_run(home.path(), &mock.url, &run_id, "completed");
    assert_eq!(
        std::fs::read_to_string(home.path().join("held.txt")).unwrap_or_default(),
        "approved"
    );
    assert_eq!(
        mock.issued(),
        1,
        "the stand-in was asked for the call again"
    );
    let bodies = mock.bodies.lock().unwrap().clone();
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("write the file") && body.contains("tool_result")),
        "the resumed worker did not continue its stored history"
    );
    assert!(done["pending_approvals"].is_null(), "{done}");

    let again = zavora_mocked(home.path(), &mock.url, &["agents", "resume", &run_id]);
    assert!(!again.status.success(), "a finished run was resumed");
    assert!(
        stderr_of(&again).contains("not awaiting approval"),
        "{}",
        stderr_of(&again)
    );
}

/// A denied call is refused when the run resumes: the model reads the denial
/// and its reason from the worker's stored history, and the run completes.
#[test]
fn a_background_agent_continues_with_the_refusal_after_a_denial() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let run_id = spawn_background_agent(home.path(), &mock.url, "write the file");
    wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");

    assert_exit(
        &zavora_mocked(
            home.path(),
            &mock.url,
            &[
                "approvals",
                "deny",
                "1",
                "--run",
                &run_id,
                "--reason",
                "not this file",
            ],
        ),
        0,
    );
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["agents", "resume", &run_id]),
        0,
    );
    let done = wait_for_run(home.path(), &mock.url, &run_id, "completed");
    assert_eq!(done["response"], "done", "{done}");
    assert!(!home.path().join("held.txt").exists(), "a denied call ran");
    assert_eq!(
        mock.issued(),
        1,
        "the stand-in was asked for the call again"
    );
    assert!(
        mock.last_body().contains("not this file"),
        "the resumed worker did not report the denial: {}",
        mock.last_body()
    );
}

/// Cancelling a waiting run leaves nothing held: neither the run nor the
/// approval store lists the call, and the run cannot be resumed.
#[test]
fn cancelling_a_waiting_background_agent_clears_its_held_calls() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let run_id = spawn_background_agent(home.path(), &mock.url, "write the file");
    let run = wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");
    let session = run["session_id"].as_str().unwrap().to_string();

    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["agents", "cancel", &run_id]),
        0,
    );
    let cancelled = wait_for_run(home.path(), &mock.url, &run_id, "cancelled");
    assert!(cancelled["pending_approvals"].is_null(), "{cancelled}");

    let listed = zavora_mocked(
        home.path(),
        &mock.url,
        &[
            "--output-format",
            "json",
            "approvals",
            "list",
            "--run",
            &run_id,
        ],
    );
    assert_exit(&listed, 0);
    assert_eq!(
        stdout_json(&listed)["pending_approvals"],
        serde_json::json!([])
    );
    let by_session = zavora_mocked(
        home.path(),
        &mock.url,
        &[
            "--output-format",
            "json",
            "--session-id",
            &session,
            "approvals",
            "list",
        ],
    );
    assert_eq!(
        stdout_json(&by_session)["pending_approvals"],
        serde_json::json!([])
    );
    assert!(
        !zavora_mocked(home.path(), &mock.url, &["agents", "resume", &run_id])
            .status
            .success(),
        "a cancelled run was resumed"
    );
    assert!(!home.path().join("held.txt").exists(), "a held call ran");
}

/// With the approval reviewer on, a call it passes on is held with its note:
/// the note is recorded by the worker, shown by `agents status`, and merged
/// into `approvals list --run`, although the listing runs in another process.
#[test]
fn a_background_agent_keeps_the_reviewers_note_on_a_held_call() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let spawned = zavora_mocked(
        home.path(),
        &mock.url,
        &[
            "--reviewer",
            "--output-format",
            "json",
            "agents",
            "spawn",
            "--name",
            "default",
            "please write reviewed-hold.txt",
        ],
    );
    assert_exit(&spawned, 0);
    let run_id = stdout_json(&spawned)["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let run = wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");
    assert_eq!(
        run["pending_approvals"][0]["reviewer"], "the stand-in wants a person here",
        "{run}"
    );
    assert_eq!(run["launch"]["reviewer"], true, "{run}");
    let listed = zavora_mocked(
        home.path(),
        &mock.url,
        &[
            "--output-format",
            "json",
            "approvals",
            "list",
            "--run",
            &run_id,
        ],
    );
    assert_eq!(
        stdout_json(&listed)["pending_approvals"][0]["reviewer"],
        "the stand-in wants a person here"
    );
    assert!(!home.path().join("reviewed-hold.txt").exists());
}

/// `/runs decide RUN` in the classic chat shows the held call on the approval
/// prompt a foreground call gets; answering `y` approves it, and with no call
/// left undecided the chat resumes the run, which completes with the edit.
#[test]
fn the_chat_decides_a_waiting_run_on_the_approval_card_and_resumes_it() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let run_id = spawn_background_agent(home.path(), &mock.url, "write the file");
    wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");

    let mut chat = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args([
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-5-5",
            "--mode",
            "ask",
            "chat",
        ])
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("ZAVORA_CLASSIC", "1")
        .env("ANTHROPIC_API_KEY", "mock-not-a-key")
        .env("ANTHROPIC_BASE_URL", &mock.url)
        .env("ANTHROPIC_ALLOW_INSECURE_HTTP", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("chat starts");
    chat.stdin
        .take()
        .unwrap()
        .write_all(format!("/runs\n/runs decide {run_id}\ny\n/exit\n").as_bytes())
        .unwrap();
    let output = chat.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = stderr_of(&output);
    assert!(
        stdout.contains("waits for your approval"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("Approved 1 and denied 0") && stdout.contains("The run continues"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stderr.contains("write_file") && stderr.contains("held.txt"),
        "{stderr}"
    );

    wait_for_run(home.path(), &mock.url, &run_id, "completed");
    assert_eq!(
        std::fs::read_to_string(home.path().join("held.txt")).unwrap_or_default(),
        "approved"
    );
    assert_eq!(
        mock.issued(),
        1,
        "the stand-in was asked for the call again"
    );
}

/// A git project whose root is a fresh `HOME`, with a `sub` directory; the
/// root and `sub` each have a `notes.txt` the stand-in edits. Returns the
/// canonical root and `sub`.
fn project_with_subdirectory() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("notes.txt"), "root\nbeta\n").unwrap();
    std::fs::write(root.join("sub/notes.txt"), "sub\nbeta\n").unwrap();
    let sub = root.join("sub");
    (home, root, sub)
}

/// Runs `statements` on `home`'s approval store.
fn on_approval_store(home: &std::path::Path, statements: &[&'static str]) {
    let url = format!(
        "sqlite://{}",
        home.join(".zavora").join("approvals.db").display()
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
            for statement in statements {
                sqlx::query(*statement).execute(&pool).await.unwrap();
            }
            pool.close().await;
        });
}

/// D23 (2.2.0 release candidate 5): a held edit's relative path names a file
/// in the directory it was held in. From a subdirectory to the root and back,
/// the call is listed (with its directory and the file it acts on) and decided
/// anywhere in the project; a resume, or a new prompt that would resume it,
/// from another directory is refused with exit 42 naming the directory
/// without calling the model; and the resume from the directory it was held
/// in edits the file the model read.
#[test]
fn a_held_call_resumes_only_from_the_directory_it_was_held_in() {
    for held_in_sub in [true, false] {
        let (home, root, sub) = project_with_subdirectory();
        let (held_in, other) = if held_in_sub {
            (sub.clone(), root.clone())
        } else {
            (root.clone(), sub.clone())
        };
        let mock = MockAnthropic::start();
        let held = zavora_mocked_at(
            home.path(),
            &held_in,
            &mock.url,
            Some("ask"),
            &["ask", "edit the notes"],
        );
        assert_exit(&held, 20);
        let acts_on = format!(
            "held in {}; acts on {}",
            held_in.display(),
            held_in.join("notes.txt").display()
        );
        assert!(
            String::from_utf8_lossy(&held.stdout).contains(&acts_on),
            "{}",
            String::from_utf8_lossy(&held.stdout)
        );

        let listed = zavora_mocked_at(home.path(), &other, &mock.url, None, &["approvals", "list"]);
        assert_exit(&listed, 0);
        let listing = String::from_utf8_lossy(&listed.stdout);
        assert!(
            listing.contains(&format!("Held for approval (1) in {}:", root.display()))
                && listing.contains(&acts_on)
                && listing.contains(&format!(
                    "from the directory the calls were held in ({})",
                    held_in.display()
                )),
            "{listing}"
        );
        let listed = zavora_mocked_at(
            home.path(),
            &other,
            &mock.url,
            None,
            &["--output-format", "json", "approvals", "list"],
        );
        let call = stdout_json(&listed)["pending_approvals"][0].clone();
        assert_eq!(call["directory"], held_in.display().to_string(), "{call}");
        assert_eq!(
            call["paths"],
            serde_json::json!([held_in.join("notes.txt").display().to_string()]),
            "{call}"
        );

        let approved = zavora_mocked_at(
            home.path(),
            &other,
            &mock.url,
            None,
            &["approvals", "approve", "1"],
        );
        assert_exit(&approved, 0);
        assert!(
            String::from_utf8_lossy(&approved.stdout).contains(&format!(
                "from {}, the directory it was held in",
                held_in.display()
            )),
            "{}",
            String::from_utf8_lossy(&approved.stdout)
        );

        // Neither a resume nor a new prompt there runs the approved call.
        let requests = mock.requests();
        for args in [&["approvals", "resume"][..], &["ask", "carry on"][..]] {
            let refused = zavora_mocked_at(home.path(), &other, &mock.url, Some("ask"), args);
            assert_exit(&refused, 42);
            assert!(
                stderr_of(&refused).contains(&format!("Resume it from {}", held_in.display())),
                "{}",
                stderr_of(&refused)
            );
        }
        assert_eq!(mock.requests(), requests, "the model was called");
        assert_eq!(
            std::fs::read_to_string(root.join("notes.txt")).unwrap(),
            "root\nbeta\n"
        );
        assert_eq!(
            std::fs::read_to_string(sub.join("notes.txt")).unwrap(),
            "sub\nbeta\n"
        );

        assert_exit(
            &zavora_mocked_at(
                home.path(),
                &held_in,
                &mock.url,
                None,
                &["approvals", "resume"],
            ),
            0,
        );
        let edited = if held_in_sub {
            "sub\ngamma\n"
        } else {
            "root\ngamma\n"
        };
        let untouched = if held_in_sub {
            "root\nbeta\n"
        } else {
            "sub\nbeta\n"
        };
        assert_eq!(
            std::fs::read_to_string(held_in.join("notes.txt")).unwrap(),
            edited
        );
        assert_eq!(
            std::fs::read_to_string(other.join("notes.txt")).unwrap(),
            untouched
        );
    }
}

/// D23: the read records are the second defence. A held edit whose directory
/// is not recorded (as an earlier 2.2.0 build held it), resumed from the root
/// after the model read `sub/notes.txt`, finds no read of the root's
/// `notes.txt`, even with the same content: the edit is refused, the resume
/// fails with exit 12, and neither file changes.
#[test]
fn a_read_in_a_subdirectory_never_licenses_an_edit_at_the_root() {
    let (home, root, sub) = project_with_subdirectory();
    // The same content, so only the read's path tells the files apart.
    std::fs::write(root.join("notes.txt"), "sub\nbeta\n").unwrap();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &sub,
            &mock.url,
            Some("ask"),
            &["ask", "edit the notes"],
        ),
        20,
    );
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &root,
            &mock.url,
            None,
            &["approvals", "approve", "1"],
        ),
        0,
    );
    on_approval_store(home.path(), &["DELETE FROM zavora_held_directories"]);
    let resumed = zavora_mocked_at(
        home.path(),
        &root,
        &mock.url,
        None,
        &["approvals", "resume"],
    );
    assert_exit(&resumed, 12);
    assert!(
        stderr_of(&resumed).contains("edit_file"),
        "{}",
        stderr_of(&resumed)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "sub\nbeta\n"
    );
    assert_eq!(
        std::fs::read_to_string(sub.join("notes.txt")).unwrap(),
        "sub\nbeta\n"
    );
}

/// D22-a (2.2.0 release candidate 5): a call an earlier 2.2.0 build held,
/// under the key used before the project was part of it, is held again under
/// the project when its run is resumed. The resume stops with exit 20 without
/// calling the model; the call is then listed, approved and resumed as any
/// other, and nothing is left under the earlier key.
#[test]
fn a_call_held_by_an_earlier_build_is_held_again_when_resumed() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().canonicalize().unwrap();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["ask", "write the file"]),
        20,
    );
    on_approval_store(
        home.path(),
        &[
            "UPDATE adk_approval_pending SET app_name = 'zavora-cli'",
            "DELETE FROM zavora_held_directories",
        ],
    );
    let listed = zavora_mocked(home.path(), &mock.url, &["approvals", "list"]);
    assert_exit(&listed, 0);
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("No calls are held")
            && stderr_of(&listed).contains("held by an earlier 2.2.0 build"),
        "{}\n{}",
        String::from_utf8_lossy(&listed.stdout),
        stderr_of(&listed)
    );

    let requests = mock.requests();
    let again = zavora_mocked(home.path(), &mock.url, &["approvals", "resume"]);
    assert_exit(&again, 20);
    assert!(
        stderr_of(&again).contains("held again"),
        "{}",
        stderr_of(&again)
    );
    assert_eq!(mock.requests(), requests, "the model was called");

    let listed = zavora_mocked(home.path(), &mock.url, &["approvals", "list"]);
    let listing = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listing.contains("Held for approval (1)")
            && listing.contains(&format!(
                "held in {}; acts on {}",
                dir.display(),
                dir.join("held.txt").display()
            ))
            && !stderr_of(&listed).contains("earlier 2.2.0 build"),
        "{listing}\n{}",
        stderr_of(&listed)
    );
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "approve", "1"]),
        0,
    );
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "resume"]),
        0,
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("held.txt")).unwrap(),
        "approved"
    );
}

/// D23, D24 (2.2.0 release candidates 5 and 6): a project moved while it
/// holds a call lists it in neither place. `approvals list` in the moved
/// project reports the call and the directory it was held in, and no other
/// project's listing does; moved back, the call is listed again. A call held
/// in a subdirectory since renamed is listed by its project, with a note that
/// it resumes only from that directory.
#[test]
fn a_moved_project_reports_the_calls_it_holds() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().canonicalize().unwrap().join("project");
    let moved = project.with_file_name("moved");
    let other = project.with_file_name("other");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(other.join(".git")).unwrap();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &project,
            &mock.url,
            Some("ask"),
            &["ask", "write the file"],
        ),
        20,
    );
    std::fs::rename(&project, &moved).unwrap();
    let listed = zavora_mocked_at(home.path(), &moved, &mock.url, None, &["approvals", "list"]);
    assert_exit(&listed, 0);
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("No calls are held")
            && stderr_of(&listed).contains(&format!(
                "session 'default-session' in {}",
                project.display()
            ))
            && stderr_of(&listed).contains("while this project was at another path"),
        "{}\n{}",
        String::from_utf8_lossy(&listed.stdout),
        stderr_of(&listed)
    );
    for unrelated in [&other, &home.path().canonicalize().unwrap()] {
        let listed = zavora_mocked_at(
            home.path(),
            unrelated,
            &mock.url,
            None,
            &["approvals", "list"],
        );
        assert_exit(&listed, 0);
        assert!(
            !stderr_of(&listed).contains("held call(s)"),
            "{}",
            stderr_of(&listed)
        );
    }
    std::fs::rename(&moved, &project).unwrap();
    let listed = zavora_mocked_at(
        home.path(),
        &project,
        &mock.url,
        None,
        &["approvals", "list"],
    );
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("Held for approval (1)")
            && !stderr_of(&listed).contains("held call(s)"),
        "{}\n{}",
        String::from_utf8_lossy(&listed.stdout),
        stderr_of(&listed)
    );

    let (home, root, sub) = project_with_subdirectory();
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &sub,
            &mock.url,
            Some("ask"),
            &["--session-id", "renamed", "ask", "write the file"],
        ),
        20,
    );
    std::fs::rename(&sub, root.join("sub2")).unwrap();
    let listed = zavora_mocked_at(
        home.path(),
        &root,
        &mock.url,
        None,
        &["--session-id", "renamed", "approvals", "list"],
    );
    assert_exit(&listed, 0);
    let note = stderr_of(&listed);
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("Held for approval (1)")
            && note.contains(&format!(
                "held call(s) of this project were held in a directory that no longer exists: \
                 session 'renamed' in {}",
                sub.display()
            ))
            && !note.contains("no listing shows them"),
        "{}\n{note}",
        String::from_utf8_lossy(&listed.stdout)
    );
}

/// D23 on `server serve`: a call held by a server working in `sub` is not
/// resumed by a server working in the root (400, naming `sub`), and a server
/// started in `sub` resumes it there.
#[test]
fn the_server_resumes_a_call_only_from_the_directory_it_was_held_in() {
    use serde_json::json;
    let (home, root, sub) = project_with_subdirectory();
    let mock = MockAnthropic::start();
    let server = ServerUnderTest::start_in(home.path(), &sub, &mock.url, None);
    let (status, body) = server.request(
        "POST",
        "/v1/ask",
        None,
        Some(json!({ "prompt": "edit the notes", "session_id": "d23" })),
    );
    assert_eq!(status, 409, "{body}\n{}", server.stderr());
    assert_eq!(
        body["pending_approvals"][0]["directory"],
        sub.display().to_string(),
        "{body}"
    );
    drop(server);
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &root,
            &mock.url,
            None,
            &["--session-id", "d23", "approvals", "approve", "1"],
        ),
        0,
    );

    let server = ServerUnderTest::start_in(home.path(), &root, &mock.url, None);
    let (status, body) = server.request("POST", "/v1/sessions/d23/resume", None, None);
    assert_eq!(status, 400, "{body}\n{}", server.stderr());
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|error| error.contains(&format!("Resume it from {}", sub.display()))),
        "{body}"
    );
    drop(server);
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "root\nbeta\n"
    );

    let server = ServerUnderTest::start_in(home.path(), &sub, &mock.url, None);
    let (status, body) = server.request("POST", "/v1/sessions/d23/resume", None, None);
    assert_eq!(status, 200, "{body}\n{}", server.stderr());
    assert_eq!(
        std::fs::read_to_string(sub.join("notes.txt")).unwrap(),
        "sub\ngamma\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "root\nbeta\n"
    );
}

/// D23 on `mcp serve`: a call held by a server working in `sub` and approved
/// is refused when a client calls it again through a server working in the
/// root, naming `sub`, and runs once through a server working in `sub`.
#[test]
fn mcp_serve_runs_an_approved_call_only_from_the_directory_it_was_held_in() {
    let (home, root, sub) = project_with_subdirectory();
    let launch = |dir: &std::path::Path| {
        let mut client = McpClient::launch_in(
            home.path(),
            dir,
            &["--mode", "ask", "--session-id", "mcp-dir", "mcp", "serve"],
            "mcp-dir",
        );
        let initialized = client.initialize(serde_json::json!({}));
        assert!(initialized.get("result").is_some(), "{initialized}");
        client
    };
    let args = serde_json::json!({ "path": "mcp.txt", "content": "x" });
    let mut client = launch(&sub);
    let id = client.call("write_file", args.clone());
    let held = tool_text(&client.response(id));
    assert!(
        held.contains(&format!("held in {}", sub.display())),
        "{held}"
    );
    drop(client);
    let approved = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args(["--session-id", "mcp-dir", "approvals", "approve", "1"])
        .current_dir(&root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("ZAVORA_PROVIDER", "ollama")
        .env("OLLAMA_HOST", "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .output()
        .expect("approvals approve runs");
    assert_eq!(approved.status.code(), Some(0), "{}", stderr_of(&approved));

    let mut client = launch(&root);
    let id = client.call("write_file", args.clone());
    let refused = client.response(id);
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    // Refused, not failed: a held call's directory is a rule (D24).
    assert!(
        tool_text(&refused).starts_with("tool.forbidden: ")
            && tool_text(&refused).contains(&format!("Resume it from {}", sub.display())),
        "{refused}"
    );
    assert!(!root.join("mcp.txt").exists(), "the call ran in the root");
    drop(client);

    let mut client = launch(&sub);
    let id = client.call("write_file", args);
    let ran = client.response(id);
    assert_ne!(ran["result"]["isError"], true, "{ran}");
    assert_eq!(
        std::fs::read_to_string(sub.join("mcp.txt")).unwrap_or_default(),
        "x"
    );
}

/// D23 on background agents: a run is kept in the directory it was spawned
/// in (`.zavora/agent-runs.db` there), so the root does not find a run
/// spawned in `sub`; from `sub` its held call is listed with the directory
/// and the file it acts on, approved and resumed, and the worker, started in
/// the run's workspace, writes in `sub`.
#[test]
fn a_background_agent_resumes_in_the_directory_it_was_held_in() {
    let (home, root, sub) = project_with_subdirectory();
    let mock = MockAnthropic::start();
    let spawned = zavora_mocked_at(
        home.path(),
        &sub,
        &mock.url,
        Some("ask"),
        &[
            "--output-format",
            "json",
            "agents",
            "spawn",
            "--name",
            "default",
            "write the file",
        ],
    );
    assert_exit(&spawned, 0);
    let run_id = stdout_json(&spawned)["run"]["id"]
        .as_str()
        .expect("a run id")
        .to_string();
    wait_for_run_at(home.path(), &sub, &mock.url, &run_id, "awaiting_approval");
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &root,
            &mock.url,
            None,
            &["agents", "resume", &run_id],
        ),
        42,
    );
    let listed = zavora_mocked_at(
        home.path(),
        &sub,
        &mock.url,
        None,
        &["approvals", "list", "--run", &run_id],
    );
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains(&format!(
            "held in {}; acts on {}",
            sub.display(),
            sub.join("held.txt").display()
        )),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &sub,
            &mock.url,
            None,
            &["approvals", "approve", "1", "--run", &run_id],
        ),
        0,
    );
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &sub,
            &mock.url,
            None,
            &["agents", "resume", &run_id],
        ),
        0,
    );
    wait_for_run_at(home.path(), &sub, &mock.url, &run_id, "completed");
    assert_eq!(
        std::fs::read_to_string(sub.join("held.txt")).unwrap_or_default(),
        "approved"
    );
    assert!(!root.join("held.txt").exists(), "the call ran in the root");
}

/// D26 (2.2.0 release candidate 6): a denied call is held to its directory
/// as any other. From another directory of the project the resume is refused
/// with exit 42 naming it, before any model call; from its own directory the
/// model reads the refusal and nothing is written.
#[test]
fn a_denied_call_resumes_only_from_its_own_directory() {
    let (home, root, sub) = project_with_subdirectory();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &sub,
            &mock.url,
            Some("ask"),
            &["ask", "write the file"],
        ),
        20,
    );
    // A new prompt from another directory is refused too, decided or not.
    let refused = zavora_mocked_at(
        home.path(),
        &root,
        &mock.url,
        Some("ask"),
        &["ask", "carry on"],
    );
    assert_exit(&refused, 42);
    assert!(
        stderr_of(&refused).contains(&format!("Resume it from {}", sub.display()))
            && stderr_of(&refused).contains("Run the command from the directory the message names"),
        "{}",
        stderr_of(&refused)
    );
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &root,
            &mock.url,
            None,
            &["approvals", "deny", "1"],
        ),
        0,
    );
    let requests = mock.requests();
    for mode in ["ask", "auto"] {
        let refused = zavora_mocked_at(
            home.path(),
            &root,
            &mock.url,
            Some(mode),
            &["approvals", "resume"],
        );
        assert_exit(&refused, 42);
        assert!(
            stderr_of(&refused).contains(&format!("Resume it from {}", sub.display())),
            "{}",
            stderr_of(&refused)
        );
    }
    assert_eq!(mock.requests(), requests, "the model was called");
    let resumed = zavora_mocked_at(
        home.path(),
        &sub,
        &mock.url,
        Some("auto"),
        &["approvals", "resume"],
    );
    assert_exit(&resumed, 0);
    assert!(
        mock.last_body().contains("tool_result"),
        "the refusal did not reach the model"
    );
    assert!(!sub.join("held.txt").exists() && !root.join("held.txt").exists());
}

/// D25 (2.2.0 release candidate 6): a patch header indented by a space is the
/// parser's header all the same, so a patch adding `.mcp.json` through one is
/// an edit of a protected path: AUTO holds it, `--approve-tool apply_patch`
/// does not answer it, the listing names the file it acts on, and nothing is
/// written.
#[test]
fn an_indented_patch_header_is_a_protected_edit() {
    let (home, root, _) = project_with_subdirectory();
    let mock = MockAnthropic::start();
    for (session, flags) in [
        ("d25-auto", &[][..]),
        ("d25-flag", &["--approve-tool", "apply_patch"][..]),
    ] {
        let mut args = vec!["--session-id", session];
        args.extend(flags);
        args.extend(["ask", "patch the config"]);
        let held = zavora_mocked_at(home.path(), &root, &mock.url, Some("auto"), &args);
        assert_exit(&held, 20);
        assert!(
            String::from_utf8_lossy(&held.stdout)
                .contains(&format!("acts on {}", root.join(".mcp.json").display())),
            "{}",
            String::from_utf8_lossy(&held.stdout)
        );
        assert!(!root.join(".mcp.json").exists(), "{session}: the patch ran");
    }
}

/// D26 (2.2.0 release candidate 6): a call the person denied is final. Resumed
/// in AUTO, continued by a new `ask` in AUTO, or resumed with `--approve-tool`
/// naming it, it is answered to the model as denied and never runs; the same
/// call made again later in the resumed run is refused too.
#[test]
fn a_denied_call_never_runs_whatever_the_mode_or_flags() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let hold_and_deny = |session: &str, prompt: &str| {
        assert_exit(
            &zavora_mocked(
                home.path(),
                &mock.url,
                &["--session-id", session, "ask", prompt],
            ),
            20,
        );
        assert_exit(
            &zavora_mocked(
                home.path(),
                &mock.url,
                &[
                    "--session-id",
                    session,
                    "approvals",
                    "deny",
                    "1",
                    "--reason",
                    "not this file",
                ],
            ),
            0,
        );
    };
    for (session, continued) in [
        ("d26-resume", &["--mode", "auto", "approvals", "resume"][..]),
        ("d26-ask", &["--mode", "auto", "ask", "write the file"][..]),
        (
            "d26-flag",
            &["--approve-tool", "write_file", "approvals", "resume"][..],
        ),
    ] {
        hold_and_deny(session, "write the file");
        let mut args = vec!["--session-id", session];
        args.extend(continued);
        let resumed = zavora_mocked_in(home.path(), &mock.url, None, &args);
        assert_exit(&resumed, 0);
        assert!(
            !home.path().join("held.txt").exists(),
            "{session}: a denied call ran"
        );
        assert!(
            mock.last_body().contains("not this file"),
            "{session}: the model was not told: {}",
            mock.last_body()
        );
    }

    hold_and_deny("d26-twice", "write it twice");
    let resumed = zavora_mocked_in(
        home.path(),
        &mock.url,
        Some("auto"),
        &["--session-id", "d26-twice", "approvals", "resume"],
    );
    assert_exit(&resumed, 0);
    assert!(
        !home.path().join("twice.txt").exists(),
        "the call ran when made again"
    );
    assert!(
        mock.last_body().contains("earlier in this run"),
        "{}",
        mock.last_body()
    );
}

/// D26: a call waiting for a decision runs only on its own decision. Neither
/// `approvals resume` nor a new `ask`, with `--always-approve`,
/// `--approve-tool` or AUTO, continues the session: each exits 20 listing the
/// call, without a model call.
#[test]
fn an_undecided_call_waits_whatever_the_flags() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["ask", "write the file"]),
        20,
    );
    let requests = mock.requests();
    for args in [
        &["--always-approve", "approvals", "resume"][..],
        &["--approve-tool", "write_file", "approvals", "resume"][..],
        &["--mode", "auto", "approvals", "resume"][..],
        &["--always-approve", "ask", "write the file"][..],
        &["--mode", "auto", "ask", "write the file"][..],
    ] {
        let waiting = zavora_mocked_in(home.path(), &mock.url, None, args);
        assert_exit(&waiting, 20);
        assert!(
            String::from_utf8_lossy(&waiting.stdout).contains("Held for approval (1)"),
            "{args:?}: {}",
            String::from_utf8_lossy(&waiting.stdout)
        );
    }
    assert_eq!(mock.requests(), requests, "the model was called");
    assert!(!home.path().join("held.txt").exists(), "a held call ran");
}

/// D24 (2.2.0 release candidate 6): an approval lasts only as long as the hold
/// it was given for. Once the session no longer holds the call (its kept
/// history is gone), a new run's identical call is held again rather than
/// answered by the leftover approval.
#[test]
fn an_approval_ends_with_its_hold() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["ask", "write the file"]),
        20,
    );
    assert_exit(
        &zavora_mocked(home.path(), &mock.url, &["approvals", "approve", "1"]),
        0,
    );
    std::fs::remove_dir_all(home.path().join(".zavora/held-sessions")).unwrap();
    let again = zavora_mocked(home.path(), &mock.url, &["ask", "write the file"]);
    assert_exit(&again, 20);
    assert!(
        !home.path().join("held.txt").exists(),
        "the leftover approval ran the call"
    );
}

/// D24, D26 on `server serve`: a prompt for a session whose call was held in
/// another directory answers 400 naming it, like the resume, and changes
/// nothing: the server in that directory still resumes the call, with its
/// kept history and read records. A denied call resumed by a server in AUTO
/// is not run.
#[test]
fn the_server_refuses_a_prompt_held_elsewhere_and_never_runs_a_denial() {
    use serde_json::json;
    let (home, root, sub) = project_with_subdirectory();
    let mock = MockAnthropic::start();
    let server = ServerUnderTest::start_in(home.path(), &sub, &mock.url, None);
    let (status, body) = server.request(
        "POST",
        "/v1/ask",
        None,
        Some(json!({ "prompt": "edit the notes", "session_id": "d24" })),
    );
    assert_eq!(status, 409, "{body}\n{}", server.stderr());
    drop(server);
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &root,
            &mock.url,
            None,
            &["--session-id", "d24", "approvals", "approve", "1"],
        ),
        0,
    );
    let requests = mock.requests();
    let server = ServerUnderTest::start_in(home.path(), &root, &mock.url, None);
    let (status, body) = server.request(
        "POST",
        "/v1/ask",
        None,
        Some(json!({ "prompt": "carry on", "session_id": "d24" })),
    );
    assert_eq!(status, 400, "{body}\n{}", server.stderr());
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|error| error.contains(&format!("Resume it from {}", sub.display()))),
        "{body}"
    );
    drop(server);
    assert_eq!(mock.requests(), requests, "the model was called");
    // The kept history, the read and the approval are all still there.
    let server = ServerUnderTest::start_in(home.path(), &sub, &mock.url, None);
    let (status, body) = server.request("POST", "/v1/sessions/d24/resume", None, None);
    assert_eq!(status, 200, "{body}\n{}", server.stderr());
    assert_eq!(
        std::fs::read_to_string(sub.join("notes.txt")).unwrap(),
        "sub\ngamma\n"
    );
    drop(server);

    let server = ServerUnderTest::start_in(home.path(), &root, &mock.url, None);
    let (status, body) = server.request(
        "POST",
        "/v1/ask",
        None,
        Some(json!({ "prompt": "write the file", "session_id": "d26" })),
    );
    assert_eq!(status, 409, "{body}\n{}", server.stderr());
    drop(server);
    assert_exit(
        &zavora_mocked_at(
            home.path(),
            &root,
            &mock.url,
            None,
            &["--session-id", "d26", "approvals", "deny", "1"],
        ),
        0,
    );
    let server = ServerUnderTest::start_in_mode(home.path(), &root, &mock.url, None, "auto");
    let (status, body) = server.request("POST", "/v1/sessions/d26/resume", None, None);
    assert_eq!(status, 200, "{body}\n{}", server.stderr());
    assert!(!root.join("held.txt").exists(), "a denied call ran");
}

/// D26 on `mcp serve`: a call a person denied is refused when the client
/// calls it again through a server in AUTO, which would run it unasked.
#[test]
fn mcp_serve_never_runs_a_denied_call() {
    let (home, root, _) = project_with_subdirectory();
    let launch = |mode: &str| {
        let mut client = McpClient::launch_in(
            home.path(),
            &root,
            &["--mode", mode, "--session-id", "mcp-denied", "mcp", "serve"],
            "mcp-denied",
        );
        let initialized = client.initialize(serde_json::json!({}));
        assert!(initialized.get("result").is_some(), "{initialized}");
        client
    };
    let args = serde_json::json!({ "path": "mcp.txt", "content": "x" });
    let mut client = launch("ask");
    let id = client.call("write_file", args.clone());
    assert_eq!(client.response(id)["result"]["isError"], true);
    drop(client);
    let denied = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args(["--session-id", "mcp-denied", "approvals", "deny", "1"])
        .current_dir(&root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("ZAVORA_PROVIDER", "ollama")
        .env("OLLAMA_HOST", "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .output()
        .expect("approvals deny runs");
    assert_eq!(denied.status.code(), Some(0), "{}", stderr_of(&denied));
    assert!(
        String::from_utf8_lossy(&denied.stdout).contains(&format!(
            "through `mcp serve` in {}, the directory it was held in",
            root.display()
        )),
        "{}",
        String::from_utf8_lossy(&denied.stdout)
    );

    let mut client = launch("auto");
    let id = client.call("write_file", args.clone());
    let refused = client.response(id);
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert!(tool_text(&refused).contains("approvals deny"), "{refused}");
    // Calling it again does not get it past the person either.
    let id = client.call("write_file", args);
    let refused = client.response(id);
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert!(
        tool_text(&refused).contains("the person denied this 'write_file' call"),
        "{refused}"
    );
    // D28: another spelling of the denied path is the denied call for the
    // rest of the run, which on `mcp serve` is the process.
    let absolute = root.join("mcp.txt").display().to_string();
    for path in ["./mcp.txt", "sub/../mcp.txt", absolute.as_str()] {
        let id = client.call(
            "write_file",
            serde_json::json!({ "path": path, "content": "other" }),
        );
        let refused = client.response(id);
        assert_eq!(refused["result"]["isError"], true, "{path}: {refused}");
        assert!(
            tool_text(&refused).contains("the person denied this 'write_file' call"),
            "{path}: {refused}"
        );
    }
    assert!(!root.join("mcp.txt").exists(), "a denied call ran");
}

/// D27: a call held through `mcp serve` and not yet decided runs only on its
/// decision: another `mcp serve` process in AUTO, with `--approve-tool` or
/// with `--always-approve` refuses it, however its path is spelled; once
/// approved it runs once.
#[test]
fn mcp_serve_never_runs_an_undecided_call_elsewhere() {
    let (home, root, _) = project_with_subdirectory();
    let launch = |flags: &[&str]| {
        let mut args = flags.to_vec();
        args.extend(["--session-id", "mcp-undecided", "mcp", "serve"]);
        let mut client = McpClient::launch_in(home.path(), &root, &args, "mcp-undecided");
        let initialized = client.initialize(serde_json::json!({}));
        assert!(initialized.get("result").is_some(), "{initialized}");
        client
    };
    let args = serde_json::json!({ "path": "held.txt", "content": "x" });
    let mut client = launch(&["--mode", "ask"]);
    let id = client.call("write_file", args.clone());
    assert_eq!(client.response(id)["result"]["isError"], true);
    drop(client);
    for flags in [
        &["--mode", "auto"][..],
        &["--mode", "ask", "--approve-tool", "write_file"],
        &["--mode", "ask", "--always-approve"],
    ] {
        for call in [
            args.clone(),
            serde_json::json!({ "path": "./held.txt", "content": "x" }),
        ] {
            let mut client = launch(flags);
            let id = client.call("write_file", call.clone());
            let refused = client.response(id);
            assert_eq!(
                refused["result"]["isError"], true,
                "{flags:?} {call}: {refused}"
            );
            assert!(
                tool_text(&refused).contains("waiting for a person's decision"),
                "{flags:?} {call}: {refused}"
            );
        }
    }
    assert!(!root.join("held.txt").exists(), "an undecided call ran");
    let approved = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args(["--session-id", "mcp-undecided", "approvals", "approve", "1"])
        .current_dir(&root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("ZAVORA_PROVIDER", "ollama")
        .env("OLLAMA_HOST", "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .output()
        .expect("approvals approve runs");
    assert_eq!(approved.status.code(), Some(0), "{}", stderr_of(&approved));
    let mut client = launch(&["--mode", "ask"]);
    let id = client.call("write_file", args.clone());
    let ran = client.response(id);
    assert_eq!(ran["result"]["isError"], false, "{ran}");
    assert!(root.join("held.txt").exists());
    std::fs::remove_file(root.join("held.txt")).unwrap();
    // The approval was used up: the same call is held again, not run.
    let id = client.call("write_file", args);
    assert_eq!(client.response(id)["result"]["isError"], true);
    assert!(!root.join("held.txt").exists(), "an approval ran twice");
}

/// D26 on background agents: a worker whose call was held by an ask rule and
/// denied is resumed without the rule, in AUTO; the denied call is answered to
/// the model as denied and never runs.
#[test]
fn a_background_agent_never_runs_a_denied_call() {
    let home = tempfile::tempdir().unwrap();
    let mock = MockAnthropic::start();
    let spawned = Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args([
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-5-5",
            "--mode",
            "auto",
            "--output-format",
            "json",
            "agents",
            "spawn",
            "--name",
            "default",
            "write the file",
        ])
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("ANTHROPIC_API_KEY", "mock-not-a-key")
        .env("ANTHROPIC_BASE_URL", &mock.url)
        .env("ANTHROPIC_ALLOW_INSECURE_HTTP", "1")
        .env("ZAVORA_REQUIRE_CONFIRM_TOOL", "write_file")
        .stdin(Stdio::null())
        .output()
        .expect("binary runs");
    assert_exit(&spawned, 0);
    let run_id = stdout_json(&spawned)["run"]["id"]
        .as_str()
        .expect("a run id")
        .to_string();
    wait_for_run(home.path(), &mock.url, &run_id, "awaiting_approval");
    assert_exit(
        &zavora_mocked(
            home.path(),
            &mock.url,
            &[
                "approvals",
                "deny",
                "1",
                "--run",
                &run_id,
                "--reason",
                "not this file",
            ],
        ),
        0,
    );
    assert_exit(
        &zavora_mocked_in(home.path(), &mock.url, None, &["agents", "resume", &run_id]),
        0,
    );
    wait_for_run(home.path(), &mock.url, &run_id, "completed");
    assert!(!home.path().join("held.txt").exists(), "a denied call ran");
    assert!(
        mock.last_body().contains("not this file"),
        "{}",
        mock.last_body()
    );
}

/// D42 (2.2.0 release candidate 7): the `.zavora/` folder a run creates, in
/// the project or a subdirectory, carries a `.gitignore` of `*`, so
/// `git add -A` commits none of Zavora's state; a `.zavora/` that already
/// exists and the project's own `.gitignore` are left as they are.
#[test]
fn a_zavora_folder_a_run_creates_stays_out_of_commits() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir_all(project.join("sub")).unwrap();
    std::fs::write(project.join(".gitignore"), "target\n").unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&project)
            .env("HOME", home.path())
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    git(&["init", "-q"]);
    for dir in [project.clone(), project.join("sub")] {
        // The model request fails (nothing listens); the folder is made at start.
        let _ = zavora_mocked_at(
            home.path(),
            &dir,
            "http://127.0.0.1:9",
            None,
            &["ask", "hi"],
        );
        let ignore = std::fs::read_to_string(dir.join(".zavora/.gitignore"))
            .unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
        assert!(ignore.ends_with("\n*\n"), "{ignore}");
        assert!(dir.join(".zavora/memory.db").exists(), "{}", dir.display());
    }
    git(&["add", "-A"]);
    assert_eq!(
        git(&["diff", "--cached", "--name-only"]),
        ".gitignore\n",
        "only the project's own .gitignore is staged"
    );
    assert_eq!(
        std::fs::read_to_string(project.join(".gitignore")).unwrap(),
        "target\n"
    );

    // A `.zavora/` that exists is the project's: nothing is added to it.
    let existing = home.path().join("existing");
    std::fs::create_dir_all(existing.join(".zavora")).unwrap();
    let _ = zavora_mocked_at(
        home.path(),
        &existing,
        "http://127.0.0.1:9",
        None,
        &["ask", "hi"],
    );
    assert!(existing.join(".zavora/memory.db").exists());
    assert!(!existing.join(".zavora/.gitignore").exists());
}
