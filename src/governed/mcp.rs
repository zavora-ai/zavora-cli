//! `mcp serve` on the governed path: each MCP session gets a harness worker,
//! and every `tools/call` runs through `authorize_tool_call` under it.
//!
//! The client calls tools directly, so no model runs: the harness supplies the
//! tools (its file tools and the OS-sandboxed `bash`), the mode table, standing
//! rules, protected paths and the kill switch, and Zavora adds its permission
//! rules and folder trust, exactly as for the worker a model drives.
//!
//! | A call that needs approval | What happens |
//! |---|---|
//! | `--always-approve` | Approved, except a retry on the host without `--allow-unsandboxed` |
//! | The client declared elicitation | Asked through `elicitation/create`; only the client's accepted answer with `approve: true` runs it |
//! | Otherwise | Held in `~/.zavora/approvals.db`; the tool error names the `zavora-cli approvals approve` command, and the client calls the tool again |
//!
//! Arguments from the client never approve anything: `approved` and
//! `allow_dangerous` are removed before the call is decided, and the harness
//! tools have no approval argument.
//!
//! Results reach the client screened for secrets by `guardrail_tool_result_mode`,
//! as a model's results are, and the elicitation message shows the call's
//! arguments with secrets redacted.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_harness::{ApprovalPrompt, ApprovalPrompter, HarnessAgent, PromptAnswer};
use adk_rust::{
    ApprovalScope, GovernedCall, RunConfig, Tool, ToolAuthorization, ToolConfirmationHandler,
    ToolGate,
};
use anyhow::Result;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ElicitRequestParams,
    ElicitationAction, ElicitationSchema, Implementation, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ServerCapabilities, ServerConfig,
};
use rmcp::service::{ElicitationMode, Peer, RequestContext};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, transport::stdio};
use serde_json::{Value, json};

use super::prompter::ZavoraPrompter;
use crate::config::RuntimeConfig;
use crate::governance::rules::PermissionPolicy;
use crate::guardrail::secrets::SecretGuard;

/// The tools an MCP client never sees: changing the mode is the operator's
/// decision, and `harness_help` describes the model's loop.
const NOT_FOR_CLIENTS: &[&str] = &["exit_plan_mode", "harness_help"];

/// The client's arguments without `approved` and `allow_dangerous`: no tool
/// takes them, and a client claiming an approval must not change the call a
/// decision binds to.
fn without_approval_claims(mut args: Value) -> Value {
    if let Some(object) = args.as_object_mut() {
        object.remove("approved");
        object.remove("allow_dangerous");
    }
    args
}

/// The MCP declaration of `tool`: its name, description and parameter schema.
pub fn mcp_tool_definition(tool: &dyn Tool) -> rmcp::model::Tool {
    let schema = tool
        .parameters_schema()
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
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

/// The session `mcp serve` uses: the one named with `--session-id` (or the
/// profile), else a new one per process, so its mode, approvals and held calls
/// are its own.
pub fn session_id(cfg: &RuntimeConfig) -> String {
    if cfg.session_id != "default-session" {
        return cfg.session_id.clone();
    }
    format!(
        "mcp-{}-{}",
        chrono::Utc::now().format("%Y%m%d%H%M%S"),
        std::process::id()
    )
}

/// The global flags that point `zavora-cli approvals` at `cfg`'s session.
pub fn approvals_flags(cfg: &RuntimeConfig) -> String {
    session_flags(cfg, true)
}

/// The global flags that select `cfg`'s profile, app, user and session, each
/// only when it is not the default; `--session-id` always when `always_session`.
pub fn session_flags(cfg: &RuntimeConfig, always_session: bool) -> String {
    let mut flags = String::new();
    if cfg.profile != "default" {
        flags.push_str(&format!("--profile {} ", quote(&cfg.profile)));
    }
    if cfg.app_name != "zavora-cli" {
        flags.push_str(&format!("--app-name {} ", quote(&cfg.app_name)));
    }
    if cfg.user_id != "local-user" {
        flags.push_str(&format!("--user-id {} ", quote(&cfg.user_id)));
    }
    if always_session || cfg.session_id != "default-session" {
        flags.push_str(&format!("--session-id {}", quote(&cfg.session_id)));
    }
    flags.trim_end().to_string()
}

fn quote(text: &str) -> String {
    shlex::try_quote(text).map_or_else(|_| format!("'{text}'"), |quoted| quoted.into_owned())
}

/// Whether the client can be asked through `elicitation/create`: it declared
/// form elicitation, on a protocol that still allows server-to-client requests
/// (2026-07-28 replaced them with input-required results).
fn can_elicit(peer: &Peer<RoleServer>, protocol: Option<&ProtocolVersion>) -> bool {
    peer.supported_elicitation_modes()
        .contains(&ElicitationMode::Form)
        && protocol.is_none_or(|version| *version < ProtocolVersion::V_2026_07_28)
}

/// Asks the MCP client's user about a held call through `elicitation/create`.
///
/// Only an accepted answer whose `approve` field is `true` approves the call;
/// a decline, a cancel, `approve: false`, malformed content or a failed request
/// deny it. The wait is bounded by the governed path's confirmation timeout,
/// after which the call is held for `zavora-cli approvals`.
#[derive(Debug, Default)]
pub struct ElicitingPrompter {
    peer: Mutex<Option<Peer<RoleServer>>>,
}

impl ElicitingPrompter {
    fn set_peer(&self, peer: &Peer<RoleServer>) {
        *self.peer.lock().unwrap_or_else(|error| error.into_inner()) = Some(peer.clone());
    }

    fn peer(&self) -> Option<Peer<RoleServer>> {
        self.peer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

/// The text the client's user sees for a held call, with secrets in its
/// arguments redacted.
pub fn elicitation_message(prompt: &ApprovalPrompt) -> String {
    let unsandboxed = prompt.request.tool_name == "bash"
        && prompt
            .request
            .args
            .get("unsandboxed")
            .and_then(Value::as_bool)
            == Some(true);
    // The whole body is shown, which is what lets a truncated call be approved.
    let view = super::prompter::redacted_view(prompt);
    let mut message = format!(
        "Zavora asks to run {} (mode: {}).\n\n{}\n{}",
        prompt.request.tool_name, prompt.mode, view.title, view.body
    );
    if unsandboxed {
        message.push_str(
            "\n\nOUTSIDE THE SANDBOX: this runs on the host with the server user's permissions \
             and network.",
        );
        if let Some(reason) = view.args.get("reason").and_then(Value::as_str) {
            message.push_str(&format!("\nWhy: {reason}"));
        }
    }
    if !view.kinds.is_empty() {
        message.push_str(&format!(
            "\n\nContains a redacted credential ({}): the call runs with the real value, which \
             is not shown here.",
            crate::guardrail::secrets::kind_list(&view.kinds)
        ));
    }
    if let Some(note) = super::reviewer::take_note(&prompt.request.fingerprint()) {
        message.push_str(&format!(
            "\n\nThe approval reviewer passed this call to you: {note}"
        ));
    }
    message.push_str("\n\nSet approve to true and accept to run this call once.");
    message
}

/// The answer an elicitation result gives.
pub fn answer_from(action: &ElicitationAction, content: Option<&Value>) -> PromptAnswer {
    let approved = matches!(action, ElicitationAction::Accept)
        && content
            .and_then(|content| content.get("approve"))
            .and_then(Value::as_bool)
            == Some(true);
    if approved {
        PromptAnswer::ApproveOnce
    } else {
        PromptAnswer::Deny {
            message: Some("the MCP client's user did not approve this call".to_string()),
        }
    }
}

#[adk_rust::async_trait]
impl ApprovalPrompter for ElicitingPrompter {
    async fn prompt(&self, prompt: ApprovalPrompt) -> adk_rust::Result<PromptAnswer> {
        let Some(peer) = self.peer() else {
            return Ok(PromptAnswer::Deny {
                message: Some("no MCP client is connected to ask".to_string()),
            });
        };
        let schema = ElicitationSchema::builder()
            .required_bool_with("approve", |field| {
                field
                    .title("Approve")
                    .description("Run this call once")
                    .with_default(false)
            })
            .build()
            .map_err(adk_rust::AdkError::tool)?;
        let params = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: elicitation_message(&prompt),
            requested_schema: schema,
        };
        Ok(
            match peer.create_elicitation_with_timeout(params, None).await {
                Ok(result) => answer_from(&result.action, result.content.as_ref()),
                Err(error) => {
                    tracing::warn!(%error, "the MCP client could not be asked");
                    PromptAnswer::Deny {
                        message: Some(format!(
                            "the MCP client could not be asked ({error}); call the tool again"
                        )),
                    }
                }
            },
        )
    }
}

/// One MCP session's governed worker.
pub struct GovernedMcpServer {
    cfg: RuntimeConfig,
    agent_name: String,
    tools: Vec<Arc<dyn Tool>>,
    /// Zavora's permission rules, the harness layer and the kill switch; no
    /// confirmation handler.
    base: RunConfig,
    /// The harness's handler, which applies standing rules and asks the prompter.
    handler: Option<Arc<dyn ToolConfirmationHandler>>,
    /// Who the handler asks; `None` under `--always-approve`.
    eliciting: Option<Arc<ElicitingPrompter>>,
    tool_timeout: Duration,
    /// Whether the session was made for this process, rather than named with
    /// `--session-id`: its held calls end with the process.
    per_process: bool,
    /// Screens results for secrets and refuses writes of redaction placeholders.
    secrets: Arc<SecretGuard>,
}

impl GovernedMcpServer {
    /// The worker for one MCP session of `cfg`, in the current directory.
    ///
    /// # Errors
    ///
    /// Returns an error when the harness refuses the configuration.
    pub fn new(cfg: &RuntimeConfig, always_approve: bool) -> Result<Self> {
        // The process serves one client: a call a person denied stays refused
        // for as long as it runs.
        super::held::denials_last_for_the_process();
        let mut cfg = cfg.clone();
        cfg.session_id = session_id(&cfg);
        let mut server = Self::new_in(&cfg, std::env::current_dir()?, always_approve)?;
        server.per_process = cfg.session_id.starts_with("mcp-")
            && cfg
                .session_id
                .ends_with(&format!("-{}", std::process::id()));
        Ok(server)
    }

    /// [`new`](Self::new) for `cfg`'s own session, rooted at `workspace`.
    ///
    /// # Errors
    ///
    /// Returns an error when the harness refuses the configuration.
    pub fn new_in(
        cfg: &RuntimeConfig,
        workspace: std::path::PathBuf,
        always_approve: bool,
    ) -> Result<Self> {
        Self::build(cfg, workspace, always_approve, None)
    }

    /// [`new_in`](Self::new_in) with the approval reviewer asking `model`.
    #[cfg(test)]
    pub(crate) fn new_reviewed(
        cfg: &RuntimeConfig,
        workspace: std::path::PathBuf,
        model: Arc<dyn adk_rust::Llm>,
    ) -> Result<Self> {
        Self::build(cfg, workspace, false, Some(model))
    }

    fn build(
        cfg: &RuntimeConfig,
        workspace: std::path::PathBuf,
        always_approve: bool,
        reviewer_model: Option<Arc<dyn adk_rust::Llm>>,
    ) -> Result<Self> {
        let cfg = cfg.clone();
        let rules = crate::tool_surface::effective_permission_rules(&cfg);
        let policy = Arc::new(
            PermissionPolicy::from_rules(&rules)
                .map(|policy| policy.with_workspace(&workspace))
                .unwrap_or_else(|error| PermissionPolicy::fail_closed(error.to_string())),
        );
        let eliciting = (!always_approve).then(|| Arc::new(ElicitingPrompter::default()));
        let prompter: Arc<dyn ApprovalPrompter> = match &eliciting {
            Some(prompter) => prompter.clone(),
            None => Arc::new(
                ZavoraPrompter::new(policy.clone(), &cfg.approve_tool)
                    .with_always_approve(true)
                    .without_person()
                    .with_unsandboxed(cfg.allow_unsandboxed),
            ),
        };
        let agent_name = super::held::worker_agent_name(&cfg).to_string();
        let extras = super::avoid_harness_names(crate::tools::build_builtin_tools());
        let tool_timeout = Duration::from_secs(cfg.tool_timeout_secs.max(1));
        let harness = super::build_harness(
            Some(&cfg),
            super::WorkerParts {
                workspace,
                name: agent_name.clone(),
                description: "Zavora's tools for an MCP client".to_string(),
                prompt: String::new(),
                // The client calls the tools; no model runs.
                model: Arc::new(adk_rust::model::ScriptedLlm::new(
                    "mcp-serve-runs-no-model",
                    Vec::<adk_rust::model::ScriptedResponse>::new(),
                )),
                tools: extras.clone(),
                delegates: Vec::new(),
                tool_timeout,
                max_turns: None,
                prompter: Some(prompter),
                sandbox_enforcer: None,
                reviewer_model: None,
            },
        )?;
        let reviewer = super::reviewer::build(&cfg, &harness, &agent_name, reviewer_model)
            .map(|reviewer| reviewer.with_always_approve(always_approve));
        Ok(Self::from_harness(
            cfg,
            agent_name,
            &harness,
            extras,
            policy,
            eliciting,
            tool_timeout,
            reviewer,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn from_harness(
        cfg: RuntimeConfig,
        agent_name: String,
        harness: &HarnessAgent,
        extras: Vec<Arc<dyn Tool>>,
        policy: Arc<PermissionPolicy>,
        eliciting: Option<Arc<ElicitingPrompter>>,
        tool_timeout: Duration,
        reviewer: Option<super::reviewer::ApprovalReviewer>,
    ) -> Self {
        let secrets = Arc::new(SecretGuard::for_config(Some(&cfg), None));
        let tools = harness
            .runtime()
            .toolset()
            .all_tools()
            .into_iter()
            .filter(|tool| !NOT_FOR_CLIENTS.contains(&tool.name()) && !tool.is_agent_delegation())
            .chain(extras)
            .collect();
        // Zavora's permission rules and the kill switch, composed with the
        // harness's policy the way a model-driven run's config is.
        let run_policy: Arc<dyn adk_rust::ToolPolicy> = policy;
        let mut base = RunConfig {
            tool_policy: Some(run_policy.clone()),
            governance: vec![crate::governance::process_control().clone()],
            ..RunConfig::default()
        };
        harness.runtime().layer().apply(&mut base);
        // The reviewer answers before the client's user is asked, or before a
        // call is held; it leaves every permission rule's hold to them.
        if let Some(reviewer) = reviewer {
            base.tool_reviewer = Some(Arc::new(reviewer.for_run(Some(run_policy))));
        }
        Self {
            cfg,
            agent_name,
            tools,
            base,
            handler: harness.runtime().confirmation_handler().cloned(),
            eliciting,
            tool_timeout,
            per_process: false,
            secrets,
        }
    }

    /// The session this server's calls belong to.
    pub fn session(&self) -> &RuntimeConfig {
        &self.cfg
    }

    /// The tools offered to the client.
    pub fn tools(&self) -> &[Arc<dyn Tool>] {
        &self.tools
    }

    /// Decides and, when allowed, runs one client call. `ask` is whether the
    /// client's user can be asked (elicitation); without it a call that needs
    /// approval is held. Returns the result text and whether it is an error.
    pub async fn call(&self, name: &str, args: Value, ask: bool) -> (String, bool) {
        let Some(tool) = self.tools.iter().find(|tool| tool.name() == name) else {
            return (format!("tool '{name}' not found"), true);
        };
        let args = without_approval_claims(args);
        let mut config = self.base.clone();
        config.tool_confirmation_handler = if ask || self.eliciting.is_none() {
            self.handler.clone()
        } else {
            None
        };
        let invocation_id = format!("mcp-{}", uuid_like());
        let function_call_id = format!("mcp-call-{}", uuid_like());
        // The write-back check: a placeholder from a redacted result is never written.
        let gate = ToolGate::new(&config, &self.agent_name, &invocation_id, self.scope())
            .with_screen(self.secrets.as_ref());
        let acting = gate.acting_context().clone();
        let call = GovernedCall::for_tool(tool.as_ref(), function_call_id.as_str(), args);
        let args = match adk_rust::authorize_tool_call(&gate, call).await {
            Ok(ToolAuthorization::Execute { args, .. }) => args,
            Ok(ToolAuthorization::Refuse { reason, .. }) => return (reason, true),
            Ok(ToolAuthorization::Pending { request, reason }) => {
                return (
                    self.held_message(name, &request.fingerprint(), &reason, ask)
                        .await,
                    true,
                );
            }
            Err(error) => return (error.to_string(), true),
        };
        let ctx: Arc<dyn adk_rust::ToolContext> = Arc::new(McpToolContext {
            cfg: self.cfg.clone(),
            agent_name: self.agent_name.clone(),
            invocation_id,
            function_call_id,
            acting,
            run_config: config,
            user_content: adk_rust::Content::new("user"),
            actions: Mutex::new(adk_rust::EventActions::default()),
        });
        match tokio::time::timeout(self.tool_timeout, tool.execute(ctx, args)).await {
            Ok(Ok(result)) => {
                let failed = result.get("error").is_some()
                    || result.get("status").and_then(Value::as_str) == Some("error");
                let result = match self.screened(name, result) {
                    Ok(result) => result,
                    Err(withheld) => return (withheld, true),
                };
                let text = match result.as_str() {
                    Some(text) => text.to_string(),
                    None => serde_json::to_string_pretty(&result).unwrap_or_default(),
                };
                (text, failed)
            }
            // A tool's error can quote what it read, so it is screened too.
            Ok(Err(error)) => match self.screened(name, Value::String(error.to_string())) {
                Ok(Value::String(text)) => (text, true),
                Ok(other) => (other.to_string(), true),
                Err(withheld) => (withheld, true),
            },
            Err(_) => (
                format!(
                    "tool '{name}' did not finish within {}s",
                    self.tool_timeout.as_secs()
                ),
                true,
            ),
        }
    }

    /// `result` as the client may see it: by `guardrail_tool_result_mode`,
    /// with secrets redacted, or withheld (`Err` with the reason).
    fn screened(&self, name: &str, result: Value) -> std::result::Result<Value, String> {
        use adk_guardrail::ToolResultGuardrailResult;
        match self.secrets.screen_result(name, &result) {
            ToolResultGuardrailResult::Allow => Ok(result),
            ToolResultGuardrailResult::Revise { result, .. } => Ok(result),
            ToolResultGuardrailResult::Withhold { reason, .. } => Err(format!(
                "tool '{name}' ran, but its result was withheld: {reason}"
            )),
        }
    }

    /// What the client is told about a held call: why, and how to approve it.
    async fn held_message(
        &self,
        tool: &str,
        fingerprint: &str,
        reason: &str,
        asked: bool,
    ) -> String {
        let number = self
            .pending()
            .await
            .ok()
            .and_then(|pending| {
                pending
                    .iter()
                    .position(|call| call.fingerprint == fingerprint)
                    .map(|index| index + 1)
            })
            .map_or_else(|| "N".to_string(), |number| number.to_string());
        let why = if asked {
            "The MCP client's user did not answer in time"
        } else {
            "This MCP client cannot be asked (it did not declare the elicitation capability)"
        };
        let reason = reason.trim().trim_end_matches('.');
        let reason = if reason.is_empty() {
            format!("Tool '{tool}' needs approval")
        } else {
            reason.to_string()
        };
        let flags = approvals_flags(&self.cfg);
        // The client's repeated call takes the decision in this session, so a
        // session made for this process cannot take it after a restart.
        let lasts = if self.per_process {
            " This session lasts as long as this mcp serve process; start the server with \
             --session-id to keep held calls across restarts."
        } else {
            ""
        };
        // A relative path names a file in the directory this server works in,
        // so only a server working there runs the approved call.
        let directory = if self.cfg.work_dir == self.cfg.project_root {
            String::new()
        } else {
            format!(
                ", held in {}, where its relative paths resolve",
                self.cfg.work_dir.display()
            )
        };
        format!(
            "{reason}. {why}, so the call is held as number {number} in session '{session}' of \
             {project}{directory}. Approve it from that project with `zavora-cli {flags} approvals \
             approve {number}` (or refuse it with `zavora-cli {flags} approvals deny {number}`), \
             then call the tool again with the same arguments. Arguments you send never approve \
             a call.{lasts}",
            session = self.cfg.session_id,
            project = self.cfg.project_root.display(),
        )
    }

    /// The calls this session holds, from the store its calls are held in.
    pub async fn pending(&self) -> adk_rust::Result<Vec<adk_rust::PendingApproval>> {
        let Some(store) = &self.base.approval_store else {
            return Ok(Vec::new());
        };
        store.pending(&self.scope()).await
    }

    /// The approval store this session's calls are held in.
    pub fn approval_store(&self) -> Option<&Arc<dyn adk_rust::ApprovalStore>> {
        self.base.approval_store.as_ref()
    }

    fn scope(&self) -> ApprovalScope {
        ApprovalScope::new(
            self.cfg.app_name.clone(),
            self.cfg.user_id.clone(),
            self.cfg.session_id.clone(),
        )
    }

    fn mcp_tools(&self) -> Vec<rmcp::model::Tool> {
        self.tools
            .iter()
            .map(|tool| mcp_tool_definition(tool.as_ref()))
            .collect()
    }
}

/// A process-unique id; calls need distinct ids, not unpredictable ones.
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

impl ServerHandler for GovernedMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("zavora-cli", env!("CARGO_PKG_VERSION")))
            .with_instructions(format!(
                "Zavora CLI tools on the governed path: read_file, write_file, edit_file, \
                 apply_patch, glob, grep and bash (in the OS sandbox), with Zavora's own tools. \
                 Session '{}' decides calls by its mode; a call that needs approval is asked \
                 through elicitation, or held for `zavora-cli approvals`.",
                self.cfg.session_id
            ))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        std::future::ready(Ok(ListToolsResult::with_all_items(self.mcp_tools())))
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<CallToolResponse, McpError>> + Send + '_ {
        let name = request.name.to_string();
        let args = request
            .arguments
            .map(|object| Value::Object(object.into_iter().collect()))
            .unwrap_or_else(|| json!({}));
        async move {
            if !self.tools.iter().any(|tool| tool.name() == name) {
                return Err(McpError::invalid_params(
                    format!("tool '{name}' not found"),
                    None,
                ));
            }
            let ask = match &self.eliciting {
                Some(prompter)
                    if can_elicit(&context.peer, context.protocol_version().as_ref()) =>
                {
                    prompter.set_peer(&context.peer);
                    true
                }
                _ => false,
            };
            let (text, failed) = self.call(&name, args, ask).await;
            let content = vec![ContentBlock::text(text)];
            Ok(if failed {
                CallToolResult::error(content)
            } else {
                CallToolResult::success(content)
            }
            .into())
        }
    }
}

/// The tool context of one client call: the MCP session's identity, so the
/// harness tools keep their per-session state (read ledger, shell scratch).
struct McpToolContext {
    cfg: RuntimeConfig,
    agent_name: String,
    invocation_id: String,
    function_call_id: String,
    acting: adk_rust::ActingContext,
    run_config: RunConfig,
    user_content: adk_rust::Content,
    actions: Mutex<adk_rust::EventActions>,
}

#[adk_rust::async_trait]
impl adk_rust::ReadonlyContext for McpToolContext {
    fn invocation_id(&self) -> &str {
        &self.invocation_id
    }

    fn agent_name(&self) -> &str {
        &self.agent_name
    }

    fn user_id(&self) -> &str {
        &self.cfg.user_id
    }

    fn app_name(&self) -> &str {
        &self.cfg.app_name
    }

    fn session_id(&self) -> &str {
        &self.cfg.session_id
    }

    fn branch(&self) -> &str {
        ""
    }

    fn user_content(&self) -> &adk_rust::Content {
        &self.user_content
    }

    fn acting_context(&self) -> adk_rust::ActingContext {
        self.acting.clone()
    }
}

#[adk_rust::async_trait]
impl adk_rust::CallbackContext for McpToolContext {
    fn artifacts(&self) -> Option<Arc<dyn adk_rust::Artifacts>> {
        None
    }
}

#[adk_rust::async_trait]
impl adk_rust::ToolContext for McpToolContext {
    fn function_call_id(&self) -> &str {
        &self.function_call_id
    }

    fn actions(&self) -> adk_rust::EventActions {
        self.actions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn set_actions(&self, actions: adk_rust::EventActions) {
        *self
            .actions
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = actions;
    }

    async fn search_memory(&self, _query: &str) -> adk_rust::Result<Vec<adk_rust::MemoryEntry>> {
        Ok(Vec::new())
    }

    fn run_config(&self) -> Option<&RunConfig> {
        Some(&self.run_config)
    }
}

/// `mcp serve`: one session's worker on stdio.
///
/// # Errors
///
/// Returns an error when the worker cannot be built or the transport fails.
pub async fn run(cfg: &RuntimeConfig, always_approve: bool) -> Result<()> {
    let server = GovernedMcpServer::new(cfg, always_approve)?;
    tracing::info!(
        session = %server.session().session_id,
        tools = server.tools().len(),
        "mcp serve on the governed path"
    );
    let service = server
        .serve(stdio())
        .await
        .map_err(|error| anyhow::anyhow!("MCP server error: {error:?}"))?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests;
