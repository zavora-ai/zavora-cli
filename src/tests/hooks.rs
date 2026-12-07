//! Hook configuration tests. Matching, blocking and the shim are tested on the
//! governed path (`governed::tests`, `tool_surface_tests`, `cli_contract`).

use super::*;
use crate::hooks::*;

#[test]
fn test_hook_point_display() {
    assert_eq!(HookPoint::AgentSpawn.to_string(), "agent_spawn");
    assert_eq!(HookPoint::PreTool.to_string(), "pre_tool");
    assert_eq!(HookPoint::PostTool.to_string(), "post_tool");
    assert_eq!(HookPoint::PromptSubmit.to_string(), "prompt_submit");
    assert_eq!(HookPoint::Stop.to_string(), "stop");
}

/// An agent's `hooks` table maps onto hook points; an unknown key is skipped
/// with a warning rather than failing the whole configuration.
#[test]
fn agent_hook_tables_map_onto_hook_points() {
    let hook = |command: &str, matcher: Option<&str>| HookConfig {
        command: command.to_string(),
        timeout_ms: 5000,
        max_output: 1024,
        matcher: matcher.map(str::to_string),
    };
    let mut raw = HashMap::new();
    raw.insert(
        "pre_tool".to_string(),
        vec![hook("echo check", Some("write_file"))],
    );
    raw.insert("stop".to_string(), vec![hook("echo done", None)]);
    raw.insert("unknown_point".to_string(), vec![hook("echo never", None)]);

    let parsed = crate::config::resolve_agent_hooks(&raw);
    assert_eq!(
        parsed,
        HashMap::from([
            (
                HookPoint::PreTool,
                vec![hook("echo check", Some("write_file"))]
            ),
            (HookPoint::Stop, vec![hook("echo done", None)]),
        ])
    );
}

/// A hook table in TOML loads with the defaults filled in, and an unknown key
/// in a hook is an error rather than silently ignored.
#[test]
fn hook_configuration_loads_with_defaults_and_rejects_unknown_keys() {
    let hook: HookConfig =
        toml::from_str("command = \"./check.sh\"\nmatcher = \"bash\"\n").unwrap();
    assert_eq!(
        hook,
        HookConfig {
            command: "./check.sh".to_string(),
            timeout_ms: 30_000,
            max_output: 10_240,
            matcher: Some("bash".to_string()),
        }
    );
    assert!(toml::from_str::<HookConfig>("command = \"x\"\nblock = true\n").is_err());
}
