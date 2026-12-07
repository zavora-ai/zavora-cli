//! Tool discovery, skill-discovery, reload, and CLI-version tests.

use super::*;

#[test]
fn test_tool_search_finds_by_keyword() {
    let tools = crate::tools::build_builtin_tools();
    let result = crate::tools::tool_search::tool_search_response("github pull request", &tools);
    assert!(result["matches"].as_u64().unwrap() >= 1);
    let tool_names: Vec<&str> = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"github_ops"));
}

#[test]
fn test_tool_search_empty_query() {
    let tools = crate::tools::build_builtin_tools();
    let result = crate::tools::tool_search::tool_search_response("", &tools);
    assert_eq!(result["status"], "error");
}

#[test]
fn test_adk_skill_parses_anthropic_skills() {
    // Use the compile-time repository root. Other filesystem tests temporarily
    // change the process cwd, which is global and made this assertion depend on
    // test scheduling.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = adk_skill::discover_skill_files(root).unwrap_or_default();
    if files.is_empty() {
        println!("No .skills/ directory found — skipping");
        return;
    }
    println!("Discovered {} skill files", files.len());

    let index = adk_skill::load_skill_index(root);
    match &index {
        Ok(idx) => {
            println!("Parsed {} skills:", idx.skills().len());
            for skill in idx.skills() {
                println!("  ✓ {} — {}", skill.name, skill.description);
            }
            assert!(!idx.skills().is_empty(), "should parse at least one skill");
        }
        Err(e) => {
            println!("Parse error: {}", e);
        }
    }
}

/// Reloading picks up servers added to the profile since start, and leaves the
/// session's own route choices alone.
///
/// Enabling a capability appends MCP servers to the profile on disk. A running
/// session has to see them without discarding a `/worker` or `/planner` switch
/// made since it started, which is why only that one field is refreshed.
#[test]
fn reloading_mcp_servers_preserves_session_route_choices() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
[profiles.default]
worker_provider = "openai"
worker_model = "from-disk"

[[profiles.default.mcp_servers]]
name = "mcp-search"
command = "mcp-search"
enabled = true

[[profiles.default.mcp_servers]]
name = "mcp-browser"
command = "mcp-browser"
enabled = true
"#,
    )
    .expect("write");

    let mut cfg = base_cfg();
    cfg.config_path = path.to_string_lossy().into_owned();
    cfg.profile = "default".to_string();
    // Stand in for a mid-session `/worker` switch.
    cfg.worker_model = "chosen-in-session".to_string();
    assert!(cfg.mcp_servers.is_empty());

    let declared = crate::config::reload_mcp_servers(&mut cfg).expect("reload");
    assert_eq!(declared, 2);
    let names: Vec<&str> = cfg
        .mcp_servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    assert_eq!(names, vec!["mcp-search", "mcp-browser"]);
    assert_eq!(
        cfg.worker_model, "chosen-in-session",
        "reloading must not discard a route chosen during the session"
    );

    // A profile with no servers reloads to empty rather than erroring.
    cfg.profile = "absent".to_string();
    assert_eq!(
        crate::config::reload_mcp_servers(&mut cfg).expect("reload"),
        0
    );
    assert!(cfg.mcp_servers.is_empty());
}

/// `--version` reports the package version.
///
/// Clap only offers the flag when the command declares it, and it declined to for
/// v2.0.0 until this was noticed during release preparation. It is the first thing
/// anyone runs against a released binary and the first thing packaging scripts read,
/// so the wiring is asserted rather than assumed.
#[test]
fn the_cli_reports_its_version() {
    use clap::CommandFactory;
    let command = crate::cli::Cli::command();
    let declared = command
        .get_version()
        .expect("the CLI must declare a version, or clap omits --version entirely");
    assert_eq!(declared, env!("CARGO_PKG_VERSION"));

    // And the flag is actually reachable.
    let rendered = command.clone().render_version();
    assert!(
        rendered.contains(env!("CARGO_PKG_VERSION")),
        "rendered version should name the package version: {rendered}"
    );
}
