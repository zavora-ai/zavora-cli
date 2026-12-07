//! Tool search — keyword-based tool discovery for large tool sets.
//!
//! When enabled and tool count exceeds a threshold, only core tools are
//! included in the system prompt. Other tools are deferred and discoverable
//! via this search tool.

use std::sync::Arc;

use adk_rust::prelude::*;
use serde_json::{Value, json};

/// A per-run cap on `tool_search` calls. Past the limit the model almost
/// certainly already holds a fitting tool; refusing forces it to call one
/// instead of searching in circles.
pub struct SearchBudget {
    used: std::sync::atomic::AtomicUsize,
    limit: usize,
}

impl SearchBudget {
    /// A budget allowing `limit` searches per run.
    pub fn new(limit: usize) -> Self {
        Self {
            used: std::sync::atomic::AtomicUsize::new(0),
            limit,
        }
    }

    /// Charges one search; past the limit returns the refusal payload.
    pub fn charge(&self) -> std::result::Result<(), Value> {
        let used = self.used.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if used >= self.limit {
            return Err(json!({
                "status": "search_limit_reached",
                "error": "tool_search budget exhausted for this run. Call one of the tools you already have (core tools: read_file, write_file, edit_file, apply_patch, bash, glob, grep) and complete the task.",
            }));
        }
        Ok(())
    }
}

/// Search available tools by keyword, returning matching tool schemas.
pub fn tool_search_response(query: &str, all_tools: &[Arc<dyn Tool>]) -> Value {
    if query.trim().is_empty() {
        return json!({
            "status": "error",
            "error": "query is required"
        });
    }

    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();

    let matches: Vec<Value> = all_tools
        .iter()
        .filter(|t| {
            let name = t.name().to_ascii_lowercase();
            let desc = t.description().to_ascii_lowercase();
            terms
                .iter()
                .any(|term| name.contains(term) || desc.contains(term))
        })
        .map(|t| {
            json!({
                "name": t.name(),
                "description": t.description(),
                "parameters": t.parameters_schema(),
            })
        })
        .collect();

    json!({
        "query": query,
        "matches": matches.len(),
        "tools": matches,
    })
}

/// Core tools always included in the system prompt (even when tool search is active).
pub const CORE_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "edit_file",
    "apply_patch",
    "bash",
    "glob",
    "grep",
    "tool_search",
];

/// Check if a tool is a core tool.
pub fn is_core_tool(name: &str) -> bool {
    CORE_TOOLS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::SearchBudget;

    #[test]
    fn search_budget_refuses_after_the_limit() {
        let budget = SearchBudget::new(4);
        for _ in 0..4 {
            assert!(budget.charge().is_ok());
        }
        let refusal = budget.charge().expect_err("fifth search must be refused");
        assert_eq!(refusal["status"], "search_limit_reached");
        assert!(budget.charge().is_err(), "refusal is sticky");
    }
}
