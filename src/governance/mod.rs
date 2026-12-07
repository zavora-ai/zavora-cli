//! Zavora's layer over ADK-Rust's governed tool path.
//!
//! Every tool call the model makes passes `adk_core::authorize_tool_call`
//! inside `LlmAgent` before it runs. This module supplies what that path
//! reads for Zavora:
//!
//! | Piece | ADK-Rust type | Module |
//! |---|---|---|
//! | Profile `always_deny` and `always_ask` rules | `ToolPolicy` (a `DeclarativePolicy` underneath) | [`rules`] |
//! | Who answers a call a rule holds | `ToolConfirmationHandler` | [`approvals`] |
//! | The kill switch | `GovernanceControl` | this module |
//! | Modes of the governed core | `HarnessMode` (with `governed-core`) | [`mode`] |
//! | The approval reviewer's settings and counts | `ToolReviewer` (with `governed-core`) | [`reviewer`] |
//!
//! [`run_config_layer`] puts the first three on a run's `RunConfig`.

pub mod approvals;
pub mod mode;
pub mod reviewer;
pub mod rules;
pub mod sandbox;
pub mod trust;

pub use mode::WorkMode;

/// Whether this build runs the governed core: the worker is ADK-Rust's harness
/// agent and the modes are enforced by its policy (cargo feature
/// `governed-core`, off by default).
pub const GOVERNED_CORE: bool = cfg!(feature = "governed-core");

/// What `/sandbox` answers in a build without the governed core.
pub const SANDBOX_NEEDS_GOVERNED_CORE: &str = "The OS sandbox for shell commands needs the \
     governed core (a build with `--features governed-core`); this build runs execute_bash \
     on the host behind its own approval checks.";

/// What `/permissions` answers in a build without the governed core.
pub const PERMISSIONS_NEED_GOVERNED_CORE: &str = "Standing approvals need the governed core (a \
     build with `--features governed-core`); use `/allow` and `/deny` for session rules.";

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
/// policy, the handler that answers calls it holds, and the process kill
/// switch.
///
/// A policy already on the config is kept and composed with this one, the
/// strictest decision winning, so a caller's own policy is never replaced.
pub fn run_config_layer(
    mut run_config: RunConfig,
    policy: Arc<rules::PermissionPolicy>,
    handler: Arc<approvals::ApprovalHandler>,
) -> RunConfig {
    let layer: Arc<dyn ToolPolicy> = policy;
    run_config.tool_policy = Some(match run_config.tool_policy.take() {
        Some(existing) => Arc::new(adk_rust::StrictestPolicy::new(vec![existing, layer])),
        None => layer,
    });
    if run_config.tool_confirmation_handler.is_none() {
        run_config.tool_confirmation_handler = Some(handler);
    }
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
