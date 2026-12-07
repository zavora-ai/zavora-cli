//! `rag_search`: the agent's read-only search of the project RAG index.

use std::sync::Arc;

use adk_rag::RagTool;
use adk_rust::prelude::*;
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use super::chunker::{END_LINE, START_LINE};
use super::index::{COLLECTION, RagIndex};
use super::{RagSettings, StoreLocation};

/// The tool's name, as prompts and permission rules write it.
pub const RAG_SEARCH_TOOL_NAME: &str = "rag_search";

/// The most passages one call returns, so a call cannot flood the context.
const MAX_TOP_K: u64 = 20;

/// Searches the index `rag ingest` built, with the store and embedder of the
/// run. The index opens on the first call, so a session that never searches
/// loads no model; a failed open is retried on the next call.
///
/// Each result is `{path, lines, score, text}`, plus `stale: true` when the file
/// no longer holds that text at those lines. Results with a path are recorded as
/// grounding sources the answer may cite.
pub struct RagSearchTool {
    settings: RagSettings,
    index: OnceCell<Arc<RagIndex>>,
}

impl RagSearchTool {
    /// A tool searching the index `settings` name.
    pub fn new(settings: RagSettings) -> Self {
        Self {
            settings,
            index: OnceCell::new(),
        }
    }

    async fn index(&self) -> adk_rust::Result<&Arc<RagIndex>> {
        self.index
            .get_or_try_init(|| async {
                let notice = |line: &str| tracing::info!(notice = line, "rag_search");
                RagIndex::open(&self.settings, false, &notice)
                    .await
                    .map(Arc::new)
                    .map_err(|error| AdkError::tool(format!("rag_search: {error:#}")))
            })
            .await
    }
}

/// The tool when the run's store holds an index; `None` keeps an unused tool out
/// of the agent's surface.
pub fn agent_tool() -> Option<Arc<dyn Tool>> {
    let settings = super::installed_settings();
    let location = StoreLocation::resolve(&settings.store, &settings.cwd).ok()?;
    location
        .exists()
        .then(|| Arc::new(RagSearchTool::new(settings)) as Arc<dyn Tool>)
}

#[async_trait]
impl Tool for RagSearchTool {
    fn name(&self) -> &str {
        RAG_SEARCH_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Searches the project's RAG index — the files the user added with `zavora-cli rag ingest` — \
         and returns the best passages, each with its path, line range and score. Use it to find \
         where a topic is covered in the project's documents or code, then read the file for full \
         context. A result marked stale comes from an older version of the file. \
         Args: query (required), top_k (optional, default 5, at most 20)."
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "What to look for, in words likely to appear in the passage"
                },
                "top_k": {
                    "type": "integer",
                    "description": "Most passages to return (default 5, at most 20)"
                }
            },
            "required": ["query"]
        }))
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        let index = self.index().await?;
        let mut args = args;
        if let Some(top_k) = args.get("top_k").and_then(Value::as_u64)
            && top_k > MAX_TOP_K
        {
            args["top_k"] = json!(MAX_TOP_K);
        }
        // adk-rag's tool validates the arguments and records grounding sources.
        let found = RagTool::new(index.pipeline(), COLLECTION)
            .execute(ctx, args)
            .await?;
        let found = found.as_array().cloned().unwrap_or_default();
        Ok(Value::Array(
            found
                .iter()
                .map(|item| {
                    let line = |key: &str| {
                        item["metadata"][key]
                            .as_str()
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0)
                    };
                    let passage = index.checked_passage(
                        item["document_id"].as_str().unwrap_or_default().to_string(),
                        (line(START_LINE), line(END_LINE)),
                        item["score"].as_f64().unwrap_or_default() as f32,
                        item["text"].as_str().unwrap_or_default().to_string(),
                    );
                    let mut result = json!({
                        "path": passage.path,
                        "lines": format!("{}-{}", passage.start_line, passage.end_line),
                        "score": (f64::from(passage.score) * 1000.0).round() / 1000.0,
                        "text": passage.text,
                    });
                    if passage.stale {
                        result["stale"] = Value::Bool(true);
                    }
                    result
                })
                .collect(),
        ))
    }
}
