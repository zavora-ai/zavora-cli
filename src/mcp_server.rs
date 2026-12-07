use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt, transport::stdio};
use serde_json::Value;

use crate::governance::approvals::ApprovalHandler;
use crate::governance::rules::PermissionPolicy;
use crate::tool_policy::{PermissionDecision, PermissionRules};
use crate::tools::build_builtin_tools;
use crate::tools::confirming::{
    policy_content, scrub_model_supplied_safety_args, strip_wrapper_safety_args,
    take_upstream_approval,
};

/// Approval for `mcp serve`, decided only by the server's own configuration.
///
/// The MCP client supplies tool arguments, so an `approved` or
/// `allow_dangerous` argument from it is discarded. Every call passes the
/// governed tool path (`adk_core::authorize_tool_call`) first, where the kill
/// switch, `permission_rules.always_deny` and `always_ask` are decided. A call
/// that changes anything then runs only when the server was started with
/// `--always-approve`, or with `--approve-tool`, `approve_tool` or
/// `permission_rules.always_allow` naming it.
#[derive(Clone)]
pub struct McpServePolicy {
    always_approve: bool,
    rules: PermissionRules,
    approve_tools: Vec<String>,
    policy: Arc<PermissionPolicy>,
    /// Screens results for secrets (`guardrail_tool_result_mode`) and refuses
    /// writes of redaction placeholders.
    secrets: Arc<crate::guardrail::secrets::SecretGuard>,
}

impl Default for McpServePolicy {
    fn default() -> Self {
        Self::new(PermissionRules::default(), Vec::new(), false)
    }
}

/// IDs for the calls `mcp serve` authorizes; unique within the process.
static NEXT_CALL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl McpServePolicy {
    /// A policy over `rules` (already merged with `approve_tool` and
    /// `require_confirm_tool`), the `--approve-tool` patterns, and
    /// `--always-approve`.
    pub fn new(rules: PermissionRules, approve_tools: Vec<String>, always_approve: bool) -> Self {
        let policy = PermissionPolicy::from_rules(&rules).unwrap_or_else(|error| {
            tracing::error!(%error, "permission rules could not be enforced; refusing every tool call");
            PermissionPolicy::fail_closed(error.to_string())
        });
        Self {
            always_approve,
            rules,
            approve_tools,
            policy: Arc::new(policy),
            secrets: Arc::new(crate::guardrail::secrets::SecretGuard::for_config(
                None, None,
            )),
        }
    }

    pub fn from_config(cfg: &crate::config::RuntimeConfig, always_approve: bool) -> Self {
        let mut policy = Self::new(
            crate::tool_surface::effective_permission_rules(cfg),
            cfg.approve_tool.clone(),
            always_approve,
        );
        policy.secrets = Arc::new(crate::guardrail::secrets::SecretGuard::for_config(
            Some(cfg),
            None,
        ));
        policy
    }

    /// `result` as the client may see it, or the reason it is withheld.
    fn screened(&self, name: &str, result: Value) -> Result<Value, String> {
        use adk_guardrail::ToolResultGuardrailResult;
        match self.secrets.screen_result(name, &result) {
            ToolResultGuardrailResult::Allow => Ok(result),
            ToolResultGuardrailResult::Revise { result, .. } => Ok(result),
            ToolResultGuardrailResult::Withhold { reason, .. } => Err(format!(
                "tool '{name}' ran, but its result was withheld: {reason}"
            )),
        }
    }

    /// The arguments a call runs with, or the reason it is refused.
    async fn authorize(&self, tool: &dyn adk_rust::Tool, args: Value) -> Result<Value, String> {
        let name = tool.name();
        let args = scrub_model_supplied_safety_args(args);

        let handler = ApprovalHandler::new(self.policy.clone(), &self.approve_tools)
            .with_always_approve(self.always_approve)
            .without_person();
        let config = crate::governance::run_config_layer(
            adk_rust::RunConfig::default(),
            self.policy.clone(),
            Arc::new(handler),
        );
        let gate = adk_rust::ToolGate::new(
            &config,
            "mcp-serve",
            "mcp-serve",
            adk_rust::ApprovalScope::new("zavora-cli", "mcp-client", "mcp-serve"),
        )
        .with_screen(self.secrets.as_ref());
        let call_id = format!(
            "mcp-serve-{}",
            NEXT_CALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let call = adk_rust::GovernedCall::for_tool(tool, call_id.as_str(), args);
        let mut args = match adk_rust::authorize_tool_call(&gate, call).await {
            Ok(adk_rust::ToolAuthorization::Execute { args, .. }) => args,
            Ok(adk_rust::ToolAuthorization::Refuse { reason, .. })
            | Ok(adk_rust::ToolAuthorization::Pending { reason, .. }) => return Err(reason),
            Err(error) => return Err(error.to_string()),
        };
        let content = policy_content(name, &args);

        // An `always_ask` rule answered on the governed path approves this call.
        let approved = take_upstream_approval(&call_id)
            || self.always_approve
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
        mcp_tool_definition(tool)
    }
}

/// The MCP declaration of `tool`: its name, description and parameter schema.
pub fn mcp_tool_definition(tool: &dyn adk_rust::Tool) -> rmcp::model::Tool {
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

            let args = match self.policy.authorize(tool.as_ref(), args).await {
                Ok(args) => args,
                Err(reason) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(reason)]).into());
                }
            };
            let ctx: Arc<dyn adk_rust::ToolContext> =
                Arc::new(adk_tool::SimpleToolContext::new("mcp-server"));

            match tool.execute(ctx, args).await {
                Ok(result) => {
                    let failed = result.get("error").is_some()
                        || result.get("status").and_then(Value::as_str) == Some("error");
                    let result = match self.policy.screened(&tool_name, result) {
                        Ok(result) => result,
                        Err(withheld) => {
                            return Ok(
                                CallToolResult::error(vec![ContentBlock::text(withheld)]).into()
                            );
                        }
                    };
                    let text = if result.is_string() {
                        result.as_str().unwrap_or("").to_string()
                    } else {
                        serde_json::to_string_pretty(&result).unwrap_or_default()
                    };
                    // Built-in tools report failure in their JSON rather than as
                    // `Err`; MCP clients read `isError`, so `failed` translates it.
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
                // A tool's error can quote what it read, so it is screened too.
                Err(e) => {
                    let text = match self
                        .policy
                        .screened(&tool_name, Value::String(e.to_string()))
                    {
                        Ok(Value::String(text)) => text,
                        Ok(other) => other.to_string(),
                        Err(withheld) => withheld,
                    };
                    Ok(CallToolResult::error(vec![ContentBlock::text(text)]).into())
                }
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
    #[tokio::test]
    async fn client_supplied_approval_is_discarded() {
        let policy = McpServePolicy::default();
        let args = policy
            .authorize(
                tool("execute_bash").as_ref(),
                json!({"command": "rm -rf ./x", "approved": true, "allow_dangerous": true}),
            )
            .await
            .expect("the shell keeps its own gate");
        assert_eq!(args, json!({"command": "rm -rf ./x"}));

        let refused = policy
            .authorize(
                tool("fs_write").as_ref(),
                json!({"path": "x", "content": "y", "approved": true}),
            )
            .await
            .expect_err("an unapproved write is refused");
        assert!(refused.contains("--approve-tool fs_write"), "{refused}");
    }

    /// D-M8: server-side configuration approves; deny still wins over it, on
    /// the governed tool path.
    #[tokio::test]
    async fn server_configuration_approves_and_deny_wins() {
        let approved = McpServePolicy::new(PermissionRules::default(), Vec::new(), true);
        let args = approved
            .authorize(
                tool("execute_bash").as_ref(),
                json!({"command": "touch x", "allow_dangerous": true}),
            )
            .await
            .expect("approved by the server");
        assert_eq!(args, json!({"command": "touch x", "approved": true}));

        let denied = McpServePolicy::new(
            PermissionRules {
                always_deny: vec![crate::tool_policy::ToolPattern("execute_bash:rm *".into())],
                ..PermissionRules::default()
            },
            Vec::new(),
            true,
        );
        for command in ["rm -r x", "cd tmp && /bin/rm -r x"] {
            let refused = denied
                .authorize(tool("execute_bash").as_ref(), json!({ "command": command }))
                .await
                .expect_err("deny wins over --always-approve");
            assert!(
                refused.contains("denied by permission rule 'execute_bash:rm *'"),
                "{refused}"
            );
        }
    }

    /// An `always_ask` rule holds the call on the governed path; only a
    /// server-side approval (`--approve-tool`, `--always-approve`) answers it,
    /// and `mcp serve` never waits for a person.
    #[tokio::test]
    async fn ask_rules_need_a_server_side_approval() {
        let rules = PermissionRules {
            always_ask: vec![crate::tool_policy::ToolPattern("fs_read".into())],
            ..PermissionRules::default()
        };
        let held = McpServePolicy::new(rules.clone(), Vec::new(), false);
        let refused = held
            .authorize(tool("fs_read").as_ref(), json!({ "path": "Cargo.toml" }))
            .await
            .expect_err("nobody can answer the ask");
        assert!(refused.contains("asks before this call"), "{refused}");

        let approved = McpServePolicy::new(rules, vec!["fs_read".into()], false);
        approved
            .authorize(tool("fs_read").as_ref(), json!({ "path": "Cargo.toml" }))
            .await
            .expect("--approve-tool answers the ask");
    }
}
