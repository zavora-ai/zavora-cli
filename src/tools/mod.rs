pub mod agent_supervisor;
pub mod bash_security;
#[cfg(feature = "browser")]
pub mod browser;
pub mod capability;
pub mod confirming;
pub mod execute_bash;
pub mod file_edit;
pub mod fs_read;
pub mod fs_write;
pub mod github_ops;
pub mod glob;
pub mod grep;
#[cfg(feature = "lsp")]
pub mod lsp;
#[cfg(feature = "sandbox")]
pub mod sandbox;
pub mod secret_policy;
pub mod tool_search;
#[cfg(feature = "web-fetch")]
pub mod web_fetch;

use std::sync::Arc;

use adk_rust::prelude::*;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};

use crate::todos;

pub const FS_READ_TOOL_NAME: &str = "fs_read";
pub const FS_WRITE_TOOL_NAME: &str = "fs_write";
pub const FILE_EDIT_TOOL_NAME: &str = "file_edit";
pub const EXECUTE_BASH_TOOL_NAME: &str = "execute_bash";
pub const GITHUB_OPS_TOOL_NAME: &str = "github_ops";
pub const GLOB_TOOL_NAME: &str = "glob";
pub const GREP_TOOL_NAME: &str = "grep";
pub const TODO_TOOL_NAME: &str = "todo_list";

#[derive(JsonSchema, Serialize)]
struct EmptyArgs {}

#[derive(JsonSchema, Serialize)]
struct ReleaseTemplateArgs {
    /// Number of staged releases to include in the checklist.
    releases: Option<u64>,
}

#[derive(JsonSchema, Serialize)]
struct TodoArgs {
    /// Operation: create, complete, view, list, or delete.
    action: String,
    /// List identifier used by create, complete, view, and delete.
    id: Option<String>,
    /// Short description used when creating a list.
    description: Option<String>,
    /// Task descriptions used when creating a list.
    tasks: Option<Vec<String>>,
    /// Zero-based task index used by complete.
    task_index: Option<usize>,
}

pub fn build_builtin_tools() -> Vec<Arc<dyn Tool>> {
    let current_time = FunctionTool::new(
        "current_unix_time",
        "Returns the current UTC timestamp in unix seconds.",
        |_ctx, _args| async move {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            Ok(json!({ "unix_utc_seconds": now }))
        },
    )
    .with_parameters_schema::<EmptyArgs>()
    .with_read_only(true)
    .with_concurrency_safe(true);

    let release_template = FunctionTool::new(
        "release_template",
        "Returns a concise release checklist skeleton for agile delivery.",
        |_ctx, args| async move {
            let releases = args.get("releases").and_then(Value::as_u64).unwrap_or(3);
            Ok(json!({
                "releases": releases,
                "template": [
                    "Objectives",
                    "Scope / Non-scope",
                    "Implementation slices",
                    "Quality gates",
                    "Release notes + rollback plan"
                ]
            }))
        },
    )
    .with_parameters_schema::<ReleaseTemplateArgs>()
    .with_read_only(true)
    .with_concurrency_safe(true);

    #[cfg(feature = "web-fetch")]
    let web_fetch_tool = FunctionTool::new(
        "web_fetch",
        "Fetches a URL and returns content as markdown. Requires confirmation. \
         Args: url (required), prompt (required, instruction for processing the content). \
         Converts HTML to markdown, pretty-prints JSON, passes text through. \
         Blocks localhost/private IPs/metadata endpoints. Max 100KB. \
         Returns { url, code, codeText, bytes, result, prompt, durationMs }.",
        |_ctx, args| async move { Ok(web_fetch::web_fetch_tool_response(&args).await) },
    );

    #[cfg(feature = "lsp")]
    let lsp_tool = FunctionTool::new(
        "lsp",
        "Semantic code intelligence via Language Server Protocol. \
         Args: operation (required: goToDefinition|findReferences|hover|documentSymbol|workspaceSymbol|goToImplementation|prepareCallHierarchy|incomingCalls|outgoingCalls), \
         filePath (required), line (1-based), character (1-based). \
         Requires `zavora lsp init` to configure language servers.",
        |_ctx, args| async move { Ok(lsp::lsp_tool_response(&args).await) },
    )
    .with_read_only(true)
    .with_concurrency_safe(true);

    let github_ops = FunctionTool::new(
        "github_ops",
        "Runs GitHub workflow operations through gh CLI. \
         Args: action=issue_create|issue_update|pr_create|project_item_update plus action-specific fields.",
        |_ctx, args| async move { Ok(github_ops::github_ops_tool_response(&args)) },
    );

    let _todo_list = FunctionTool::new(
        "todo_list",
        "Manage task lists for structured execution planning. \
         Args: action=create|complete|view|list|delete. \
         create: {id, description, tasks: [string]}. \
         complete: {id, task_index: number}. \
         view: {id}. list: {}. delete: {id}.",
        |_ctx, args| async move { Ok(todo_tool_response(&args)) },
    );

    let todo_list = FunctionTool::new(
        "todo_list",
        "Manage task lists for structured execution planning. \
         Args: action=create|complete|view|list|delete. \
         create: {id, description, tasks: [string]}. \
         complete: {id, task_index: number}. \
         view: {id}. list: {}. delete: {id}.",
        |_ctx, args| async move { Ok(todo_tool_response(&args)) },
    )
    .with_parameters_schema::<TodoArgs>()
    .with_read_only(true)
    .with_concurrency_safe(true);

    // Agent tools
    let workspace = std::env::current_dir().unwrap_or_default();
    let time_agent = crate::agents::tools::TimeAgentTool::new();
    let memory_agent = crate::agents::tools::MemoryAgentTool::new(workspace);

    #[allow(unused_mut)]
    let mut tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(current_time),
        Arc::new(release_template),
        #[cfg(feature = "web-fetch")]
        Arc::new(web_fetch_tool),
        #[cfg(feature = "lsp")]
        Arc::new(lsp_tool),
        Arc::new(github_ops),
        Arc::new(todo_list),
        Arc::new(time_agent),
        Arc::new(memory_agent),
    ];

    // Capability discovery and enablement. Discovery is read-only; enabling
    // installs software and goes through the same approval path as any other
    // mutating tool, with a prompt that names the exact install commands.
    tools.extend(capability::build_capability_tools());

    // Feature-gated: sandbox code execution
    #[cfg(feature = "sandbox")]
    tools.push(sandbox::build_sandbox_tool());

    // Search of the project RAG index, offered once `rag ingest` has built one.
    #[cfg(feature = "rag")]
    tools.extend(crate::rag::tool::agent_tool());

    tools
}

fn todo_tool_response(args: &Value) -> Value {
    let workspace = std::env::current_dir().unwrap_or_default();
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");

    match action {
        "create" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("untitled");
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tasks: Vec<String> = args
                .get("tasks")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let todo = todos::TodoList::new(id, description, tasks);
            match todos::save_todo(&workspace, &todo) {
                Ok(()) => json!({"status": "created", "id": id, "tasks": todo.tasks.len()}),
                Err(e) => json!({"error": e.to_string()}),
            }
        }
        "complete" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let index = args.get("task_index").and_then(Value::as_u64).unwrap_or(0) as usize;
            match todos::load_todo(&workspace, id) {
                Ok(mut todo) => {
                    if todo.complete_task(index) {
                        let _ = todos::save_todo(&workspace, &todo);
                        json!({"status": "completed", "id": id, "task_index": index})
                    } else {
                        json!({"error": format!("task index {index} out of range")})
                    }
                }
                Err(e) => json!({"error": e.to_string()}),
            }
        }
        "view" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            match todos::load_todo(&workspace, id) {
                Ok(todo) => json!({
                    "id": todo.id,
                    "description": todo.description,
                    "tasks": todo.tasks.iter().map(|t| json!({
                        "description": t.description,
                        "completed": t.completed,
                    })).collect::<Vec<_>>(),
                    "completed": todo.completed_count(),
                    "total": todo.tasks.len(),
                }),
                Err(e) => json!({"error": e.to_string()}),
            }
        }
        "list" => match todos::list_todo_ids(&workspace) {
            Ok(ids) => json!({"todo_lists": ids}),
            Err(e) => json!({"error": e.to_string()}),
        },
        "delete" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            match todos::delete_todo(&workspace, id) {
                Ok(()) => json!({"status": "deleted", "id": id}),
                Err(e) => json!({"error": e.to_string()}),
            }
        }
        _ => {
            json!({"error": format!("unknown action '{action}'. Use create|complete|view|list|delete")})
        }
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn built_in_tools_publish_the_arguments_models_need() {
        let tools = build_builtin_tools();
        // The file and shell tools are the harness's; Zavora's own file and
        // shell tools are no longer offered.
        for replaced in [
            FS_READ_TOOL_NAME,
            FS_WRITE_TOOL_NAME,
            FILE_EDIT_TOOL_NAME,
            EXECUTE_BASH_TOOL_NAME,
            GLOB_TOOL_NAME,
            GREP_TOOL_NAME,
        ] {
            assert!(
                tools.iter().all(|tool| tool.name() != replaced),
                "{replaced} is still a built-in"
            );
        }

        let tool = tools
            .iter()
            .find(|tool| tool.name() == "todo_list")
            .expect("todo_list is a built-in");
        let schema = tool
            .parameters_schema()
            .expect("todo_list publishes a parameter schema");
        assert!(
            schema
                .get("properties")
                .and_then(|properties| properties.get("action"))
                .is_some(),
            "todo_list schema did not describe action: {schema}"
        );
        assert!(
            schema
                .get("required")
                .and_then(Value::as_array)
                .is_some_and(|required| required.iter().any(|field| field == "action")),
            "todo_list schema did not require action: {schema}"
        );
    }

    #[test]
    fn provider_zero_for_optional_read_limit_uses_the_default() {
        let args = json!({ "start_line": 0 });
        assert_eq!(
            fs_read::parse_fs_read_usize_arg(&args, "start_line", 1, 1, 1_000_000).unwrap(),
            1
        );
    }
}
