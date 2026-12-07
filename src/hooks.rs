//! Agent hook configuration. The harness runs the hooks: `governed::hook_set`
//! turns an agent's `pre_tool` and `post_tool` hooks into harness hook specs,
//! each started through `zavora-cli hook-shim`.

use std::fmt;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Hook lifecycle points
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPoint {
    AgentSpawn,
    PromptSubmit,
    PreTool,
    PostTool,
    Stop,
}

impl fmt::Display for HookPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HookPoint::AgentSpawn => write!(f, "agent_spawn"),
            HookPoint::PromptSubmit => write!(f, "prompt_submit"),
            HookPoint::PreTool => write!(f, "pre_tool"),
            HookPoint::PostTool => write!(f, "post_tool"),
            HookPoint::Stop => write!(f, "stop"),
        }
    }
}

// ---------------------------------------------------------------------------
// Hook configuration (lives in agent catalog TOML)
// ---------------------------------------------------------------------------

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_MAX_OUTPUT: usize = 10_240;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
    pub command: String,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Accepted so 2.1 agent definitions still load; the harness runs hooks
    /// and does not use it.
    #[serde(default = "default_max_output")]
    pub max_output: usize,
    /// Glob matcher for pre_tool / post_tool scoping (e.g. "write_file", "bash";
    /// Zavora's old names such as "fs_*" and "execute_bash" still cover the
    /// harness tools they were replaced by)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}
fn default_max_output() -> usize {
    DEFAULT_MAX_OUTPUT
}

/// Exit code 2 from a `pre_tool` hook means "block this tool call"
/// (`governed::run_hook_shim` reports it to the harness as a deny).
pub const HOOK_EXIT_BLOCK: i32 = 2;
