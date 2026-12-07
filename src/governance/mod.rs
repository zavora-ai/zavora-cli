//! Zavora's layer over ADK-Rust's governed tool path.
//!
//! Every tool call the model makes passes `adk_core::authorize_tool_call`
//! inside `LlmAgent` before it runs. This module supplies what that path
//! reads for Zavora:
//!
//! | Piece | ADK-Rust type | Module |
//! |---|---|---|
//! | Profile `always_deny` and `always_ask` rules | `ToolPolicy` (a `DeclarativePolicy` underneath) | [`rules`] |
//! | The kill switch | `GovernanceControl` | this module |
//! | Modes | `HarnessMode` | [`mode`] |
//! | The approval reviewer's settings and counts | `ToolReviewer` | [`reviewer`] |
//!
//! [`run_config`] puts the rules and the kill switch on a run's `RunConfig`;
//! the harness agent adds its mode table, standing rules and the prompter
//! that answers held calls (`crate::governed`).

pub mod mode;
pub mod reviewer;
pub mod rules;
pub mod sandbox;
pub mod trust;

pub use mode::WorkMode;

/// What `/agent` answers: it is `/mode auto`, kept as an alias until 3.0.
pub const AGENT_COMMAND_NOTE: &str = "Mode is now AUTO. `/agent` is deprecated and goes in \
     Zavora 3.0; use `/mode auto`. Edits run without asking; commands and tools with effects \
     still ask, and sandboxed commands run.";

use std::sync::{Arc, LazyLock};

use adk_rust::{GovernanceControl, RunConfig, ToolPolicy};

static PROCESS_CONTROL: LazyLock<GovernanceControl> = LazyLock::new(GovernanceControl::new);

/// The kill switch shared by every runner this process builds.
///
/// Clones share one flag, so freezing it stops the Workspace runner, team
/// runners, the server's runners and `mcp serve` at once. It is
/// process-local: another Zavora process keeps running.
pub fn process_control() -> &'static GovernanceControl {
    &PROCESS_CONTROL
}

/// Freeze every run in this process: no tool executes and no model is called
/// until [`unfreeze`]. A call waiting for an approval is refused.
pub fn freeze(reason: &str) {
    let reason = reason.trim();
    let reason = if reason.is_empty() {
        "stopped from the kill switch"
    } else {
        reason
    };
    tracing::warn!(reason, "kill switch: freezing every run in this process");
    process_control().freeze(reason);
}

/// Lift a freeze set with [`freeze`].
pub fn unfreeze() {
    tracing::info!("kill switch: lifting the freeze");
    process_control().unfreeze();
}

/// The freeze reason while frozen, `None` otherwise.
pub fn frozen_reason() -> Option<String> {
    let control = process_control();
    control
        .is_frozen()
        .then(|| control.reason().unwrap_or_else(|| "frozen".to_string()))
}

/// What `/freeze` reports.
pub fn freeze_notice() -> String {
    format!(
        "Kill switch on: {}. No new tool call or model call starts in this process until \
         `/unfreeze`; a call already running finishes.",
        frozen_reason().unwrap_or_else(|| "frozen".to_string())
    )
}

/// One line for `/status`.
pub fn status_line() -> String {
    match frozen_reason() {
        Some(reason) => format!("frozen ({reason}); /unfreeze to resume"),
        None => "off".to_string(),
    }
}

/// Adds Zavora's governed-path inputs to `run_config`: the permission-rule
/// policy and the process kill switch.
///
/// A policy already on the config is kept and composed with this one, the
/// strictest decision winning, so a caller's own policy is never replaced.
pub fn run_config(mut run_config: RunConfig, policy: Arc<rules::PermissionPolicy>) -> RunConfig {
    let layer: Arc<dyn ToolPolicy> = policy;
    run_config.tool_policy = Some(match run_config.tool_policy.take() {
        Some(existing) => Arc::new(adk_rust::StrictestPolicy::new(vec![existing, layer])),
        None => layer,
    });
    if !run_config
        .governance
        .iter()
        .any(|control| control.same_as(process_control()))
    {
        run_config.governance.push(process_control().clone());
    }
    run_config
}

#[cfg(test)]
mod tests;
