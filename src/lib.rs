/// The ADK-Rust release this build depends on, shown in banners and receipts.
/// `adk_rust_version_matches_the_manifest` keeps it equal to `Cargo.toml`.
pub const ADK_RUST_VERSION: &str = "3.0.0";

pub mod agent_catalog;
pub mod agent_supervisor;
pub mod agents;
pub mod capabilities;
pub mod chat;
pub mod checkpoint;
pub mod cli;
pub mod compact;
pub mod config;
pub mod context;
pub mod credentials;
pub mod doctor;
pub mod error;
pub mod essentials;
pub mod eval;
pub mod file_history;
pub mod governance;
#[cfg(feature = "governed-core")]
pub mod governed;
pub mod guardrail;
pub mod headless;
pub mod hooks;
pub(crate) mod interactive_commands;
pub mod lsp;
pub mod markdown;
pub mod mcp;
pub mod mcp_auth;
pub mod mcp_catalog;
pub mod mcp_server;
pub mod model_catalog;
pub mod model_roles;
pub mod onboarding;
pub mod plugins;
pub mod profiles;
pub mod prompt_surface;
pub mod provider;
#[cfg(feature = "rag")]
pub mod rag;
pub mod ralph;
pub mod retrieval;
pub mod runner;
pub mod server;
pub mod session;
pub mod skills;
pub mod streaming;
pub mod subagents;
pub mod teams;
pub mod telemetry;
#[cfg(test)]
pub(crate) mod test_support;
pub mod text;
pub mod theme;
pub mod todos;
pub mod tool_policy;
pub mod tool_surface;
#[cfg(test)]
mod tool_surface_tests;
pub mod tools;
pub mod tui;
pub mod tui_keys;
pub mod tui_restore;
pub mod tui_text;
pub mod workflow;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod version_tests {
    #[test]
    fn adk_rust_version_matches_the_manifest() {
        let manifest = include_str!("../Cargo.toml");
        let pinned = format!("adk-rust = {{ version = \"{}\"", super::ADK_RUST_VERSION);
        assert!(
            manifest.contains(&pinned),
            "Cargo.toml no longer pins {pinned}"
        );
    }
}
