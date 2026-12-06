use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt, transport::stdio};
use serde_json::Value;

use crate::tool_policy::{PermissionDecision, PermissionRules};
use crate::tools::build_builtin_tools;
use crate::tools::confirming::{
    policy_content, scrub_model_supplied_safety_args, strip_wrapper_safety_args,
};

/// Approval for `mcp serve`, decided only by the server's own configuration.
///
/// The MCP client supplies tool arguments, so an `approved` or
/// `allow_dangerous` argument from it is discarded. A call that changes
/// anything runs only when the server was started with `--always-approve`, or
/// with `--approve-tool`, `approve_tool` or `permission_rules.always_allow`
/// naming it; `permission_rules.always_deny` refuses it whatever else applies.
#[derive(Clone, Default)]
pub struct McpServePolicy {
    always_approve: bool,
    rules: PermissionRules,
}

impl McpServePolicy {
    pub fn from_config(cfg: &crate::config::RuntimeConfig, always_approve: bool) -> Self {
        Self {
            always_approve,
            rules: crate::tool_surface::effective_permission_rules(cfg),
        }
    }

    /// The arguments a call runs with, or the reason it is refused.
    fn authorize(&self, tool: &dyn adk_rust::Tool, args: Value) -> Result<Value, String> {
        let name = tool.name();
        let mut args = scrub_model_supplied_safety_args(args);
        let content = policy_content(name, &args);
        if let Some(pattern) = self.rules.denying_pattern(name, content.as_deref()) {
            return Err(format!(
                "Tool '{name}' denied by permission rule '{}'",
                pattern.0
            ));
        }
        let approved = self.always_approve
            || self.rules.evaluate(name, content.as_deref()) == PermissionDecision::Allow;
        // The shell keeps its own gate: without approval it runs only commands
        // that need none, and dangerous patterns stay refused because
        // `allow_dangerous` can never be set over MCP.
        if !approved && !tool.is_read_only() && name != crate::tools::EXECUTE_BASH_TOOL_NAME {
            return Err(format!(
                "Tool '{name}' changes state and this server was not started with approval for \
                 it; start it with `zavora-cli --approve-tool {name} mcp serve` or \
                 `--always-approve`"
            ));
        }
        if approved && let Some(object) = args.as_object_mut() {
            object.insert("approved".to_string(), Value::Bool(true));
        }
        Ok(strip_wrapper_safety_args(name, args))
    }
}

/// MCP server that exposes zavora-cli's built-in tools over stdio.
pub struct ZavoraMcpServer {
    tools: Vec<Arc<dyn adk_rust::Tool>>,
    policy: McpServePolicy,
}

impl ZavoraMcpServer {
    pub fn new(policy: McpServePolicy) -> Self {
        Self {
            tools: build_builtin_tools(),
            policy,
        }
    }

    fn adk_tool_to_mcp(&self, tool: &dyn adk_rust::Tool) -> rmcp::model::Tool {
        let schema = tool
            .parameters_schema()
            .unwrap_or_else(|| serde_json::json!({ "type": "object", "properties": {} }));
        let input_schema: rmcp::model::JsonObject = match schema {
            Value::Object(map) => map.into_iter().collect(),
            _ => Default::default(),
        };
        rmcp::model::Tool::new(
            tool.name().to_string(),
            tool.description().to_string(),
            Arc::new(input_schema),
        )
    }
}

impl Default for ZavoraMcpServer {
    fn default() -> Self {
        Self::new(McpServePolicy::default())
    }
}

impl ServerHandler for ZavoraMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("zavora-cli", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Zavora CLI agent tools: file read/write/edit, bash execution, \
                 glob/grep search, github ops, and more.",
            )
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        let tools: Vec<rmcp::model::Tool> = self
            .tools
            .iter()
            .map(|t| self.adk_tool_to_mcp(t.as_ref()))
            .collect();
        std::future::ready(Ok(ListToolsResult::with_all_items(tools)))
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> impl std::future::Future<Output = Result<CallToolResponse, McpError>> + Send + '_ {
        let tool_name = request.name.to_string();
        let args: Value = request
            .arguments
            .map(|obj| Value::Object(obj.into_iter().collect()))
            .unwrap_or(Value::Object(Default::default()));

        async move {
            let tool = self
                .tools
                .iter()
                .find(|t| t.name() == tool_name)
                .ok_or_else(|| {
                    McpError::invalid_params(format!("tool '{}' not found", tool_name), None)
                })?;

            let args = match self.policy.authorize(tool.as_ref(), args) {
                Ok(args) => args,
                Err(reason) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(reason)]).into());
                }
            };
            let ctx: Arc<dyn adk_rust::ToolContext> =
                Arc::new(adk_tool::SimpleToolContext::new("mcp-server"));

            match tool.execute(ctx, args).await {
                Ok(result) => {
                    let text = if result.is_string() {
                        result.as_str().unwrap_or("").to_string()
                    } else {
                        serde_json::to_string_pretty(&result).unwrap_or_default()
                    };
                    // Built-in tools report failure in their JSON rather than as
                    // `Err`; MCP clients read `isError`, so translate it.
                    let failed = result.get("error").is_some()
                        || result.get("status").and_then(Value::as_str) == Some("error");
                    // rmcp 3 lets call_tool answer with a completed result, a
                    // request for client input, or a task handle. These tools
                    // always run to completion here, so the result converts
                    // straight into the completed variant.
                    let content = vec![ContentBlock::text(text)];
                    Ok(if failed {
                        CallToolResult::error(content)
                    } else {
                        CallToolResult::success(content)
                    }
                    .into())
                }
                Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(e.to_string())]).into()),
            }
        }
    }
}

/// Run the MCP server on stdio.
pub async fn run_mcp_server(policy: McpServePolicy) -> anyhow::Result<()> {
    let server = ZavoraMcpServer::new(policy);
    let service = server
        .serve(stdio())
        .await
        .map_err(|e| anyhow::anyhow!("MCP server error: {:?}", e))?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> Arc<dyn adk_rust::Tool> {
        build_builtin_tools()
            .into_iter()
            .find(|tool| tool.name() == name)
            .expect("built-in tool")
    }

    /// D-M8: approval never comes from the client's arguments.
    #[test]
    fn client_supplied_approval_is_discarded() {
        let policy = McpServePolicy::default();
        let args = policy
            .authorize(
                tool("execute_bash").as_ref(),
                json!({"command": "rm -rf ./x", "approved": true, "allow_dangerous": true}),
            )
            .expect("the shell keeps its own gate");
        assert_eq!(args, json!({"command": "rm -rf ./x"}));

        let refused = policy
            .authorize(
                tool("fs_write").as_ref(),
                json!({"path": "x", "content": "y", "approved": true}),
            )
            .expect_err("an unapproved write is refused");
        assert!(refused.contains("--approve-tool fs_write"), "{refused}");
    }

    /// D-M8: server-side configuration approves; deny still wins over it.
    #[test]
    fn server_configuration_approves_and_deny_wins() {
        let approved = McpServePolicy {
            always_approve: true,
            rules: PermissionRules::default(),
        };
        let args = approved
            .authorize(
                tool("execute_bash").as_ref(),
                json!({"command": "touch x", "allow_dangerous": true}),
            )
            .expect("approved by the server");
        assert_eq!(args, json!({"command": "touch x", "approved": true}));

        let denied = McpServePolicy {
            always_approve: true,
            rules: PermissionRules {
                always_deny: vec![crate::tool_policy::ToolPattern("execute_bash:rm *".into())],
                ..PermissionRules::default()
            },
        };
        assert!(
            denied
                .authorize(tool("execute_bash").as_ref(), json!({"command": "rm -r x"}))
                .is_err()
        );
    }
}
