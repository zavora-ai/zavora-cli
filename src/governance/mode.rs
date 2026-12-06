//! The four modes of the governed core, named as ADK-Rust's harness names them.
//!
//! | Mode | Reads | Edits | Shell and tools with effects |
//! |---|---|---|---|
//! | `read_only` | Run | Refused | Refused |
//! | `plan` | Run | Refused | Refused; `exit_plan_mode` asks to leave plan mode |
//! | `ask` (BUILD) | Run | Ask | Ask |
//! | `auto` | Run | Run | Ask |
//!
//! The type is available in every build so configuration and the interfaces
//! can name a mode; only a build with the `governed-core` feature enforces it.

use serde::{Deserialize, Serialize};

use crate::cli::ToolConfirmationMode;

/// One of the governed core's modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    /// Reads only.
    #[serde(alias = "read-only", alias = "readonly")]
    ReadOnly,
    /// Investigate and propose a plan; no edits or commands.
    Plan,
    /// Reads run; edits, commands and tools with effects ask. Zavora's BUILD.
    #[serde(alias = "build")]
    Ask,
    /// Edits run; commands and tools with effects still ask.
    #[serde(alias = "agent")]
    Auto,
}

impl WorkMode {
    /// Every mode, strictest first.
    pub const ALL: [WorkMode; 4] = [
        WorkMode::ReadOnly,
        WorkMode::Plan,
        WorkMode::Ask,
        WorkMode::Auto,
    ];

    /// The configuration spelling (`read_only`, `plan`, `ask`, `auto`).
    pub fn as_str(self) -> &'static str {
        match self {
            WorkMode::ReadOnly => "read_only",
            WorkMode::Plan => "plan",
            WorkMode::Ask => "ask",
            WorkMode::Auto => "auto",
        }
    }

    /// The label the interfaces show.
    pub fn label(self) -> &'static str {
        match self {
            WorkMode::ReadOnly => "READ-ONLY",
            WorkMode::Plan => "PLAN",
            WorkMode::Ask => "BUILD",
            WorkMode::Auto => "AUTO",
        }
    }

    /// Parses a mode name as a person types it: `read-only`, `plan`, `ask` or
    /// `build`, `auto` or `agent`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "read-only" | "read_only" | "readonly" => Some(WorkMode::ReadOnly),
            "plan" => Some(WorkMode::Plan),
            "ask" | "build" => Some(WorkMode::Ask),
            "auto" | "agent" => Some(WorkMode::Auto),
            _ => None,
        }
    }

    fn strictness(self) -> u8 {
        match self {
            WorkMode::ReadOnly => 3,
            WorkMode::Plan => 2,
            WorkMode::Ask => 1,
            WorkMode::Auto => 0,
        }
    }

    /// Whether this mode refuses at least everything `other` refuses.
    pub fn is_at_least_as_strict_as(self, other: WorkMode) -> bool {
        self.strictness() >= other.strictness()
    }

    /// The mode Shift+Tab moves to: BUILD (ask), PLAN, AUTO, then BUILD again.
    /// `read_only` is reached only with `/mode read-only` and leaves to BUILD.
    pub fn next(self) -> Self {
        match self {
            WorkMode::Ask => WorkMode::Plan,
            WorkMode::Plan => WorkMode::Auto,
            WorkMode::Auto | WorkMode::ReadOnly => WorkMode::Ask,
        }
    }

    /// The mode a profile without a `mode` key starts in, from its
    /// `tool_confirmation_mode`: `never` is `auto`, the others are `ask`.
    pub fn from_confirmation_mode(mode: ToolConfirmationMode) -> Self {
        match mode {
            ToolConfirmationMode::Never => WorkMode::Auto,
            ToolConfirmationMode::McpOnly | ToolConfirmationMode::Always => WorkMode::Ask,
        }
    }
}

impl std::fmt::Display for WorkMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse_from_every_documented_spelling() {
        for (text, mode) in [
            ("read-only", WorkMode::ReadOnly),
            ("read_only", WorkMode::ReadOnly),
            ("PLAN", WorkMode::Plan),
            ("build", WorkMode::Ask),
            ("ask", WorkMode::Ask),
            ("agent", WorkMode::Auto),
            ("auto", WorkMode::Auto),
        ] {
            assert_eq!(WorkMode::parse(text), Some(mode), "{text}");
        }
        assert_eq!(WorkMode::parse("yolo"), None);
        let parsed: WorkMode = toml::from_str::<toml::Value>("mode = \"read-only\"")
            .unwrap()
            .get("mode")
            .unwrap()
            .clone()
            .try_into()
            .unwrap();
        assert_eq!(parsed, WorkMode::ReadOnly);
    }

    #[test]
    fn shift_tab_cycles_build_plan_auto() {
        assert_eq!(WorkMode::Ask.next(), WorkMode::Plan);
        assert_eq!(WorkMode::Plan.next(), WorkMode::Auto);
        assert_eq!(WorkMode::Auto.next(), WorkMode::Ask);
        assert_eq!(WorkMode::ReadOnly.next(), WorkMode::Ask);
    }

    #[test]
    fn strictness_orders_read_only_plan_ask_auto() {
        assert!(WorkMode::ReadOnly.is_at_least_as_strict_as(WorkMode::Plan));
        assert!(WorkMode::Plan.is_at_least_as_strict_as(WorkMode::Ask));
        assert!(WorkMode::Ask.is_at_least_as_strict_as(WorkMode::Auto));
        assert!(!WorkMode::Auto.is_at_least_as_strict_as(WorkMode::Ask));
        assert_eq!(
            WorkMode::from_confirmation_mode(ToolConfirmationMode::Never),
            WorkMode::Auto
        );
        assert_eq!(
            WorkMode::from_confirmation_mode(ToolConfirmationMode::Always),
            WorkMode::Ask
        );
    }
}
