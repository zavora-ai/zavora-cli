use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use adk_rust::prelude::*;
use serde_json::Value;

use crate::theme::{
    self, BG_DELETE, BG_GUTTER_DELETE, BG_GUTTER_INSERT, BG_INSERT, BOLD, CLEAR_LINE, CYAN, DIM,
    GREEN, RED, RESET,
};

/// Render a single line in the diff body. Kept as a helper so syntax highlighting can be reintroduced later.
fn highlight_line(line: &str, _highlighter: &mut Option<()>) -> String {
    line.to_string()
}

/// Placeholder for optional future syntax highlighter state.
fn make_highlighter(_path: &str) -> Option<()> {
    None
}

/// Display tool result after execution.
fn display_result(tool_name: &str, result: &Value) {
    match tool_name {
        "execute_bash" => {
            let stdout = result.get("stdout").and_then(|v| v.as_str()).unwrap_or("");
            let stderr = result.get("stderr").and_then(|v| v.as_str()).unwrap_or("");
            let status = result.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if !stdout.is_empty() {
                eprint!("{stdout}");
                if !stdout.ends_with('\n') {
                    eprintln!();
                }
            }
            if !stderr.is_empty() {
                eprint!("{RED}{stderr}{RESET}");
                if !stderr.ends_with('\n') {
                    eprintln!();
                }
            }
            if status == "error"
                && let Some(err) = result.get("error").and_then(|v| v.as_str())
            {
                eprintln!("{RED}{err}{RESET}");
            }
        }
        "fs_write" => {
            let path = result.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if result.get("error").is_some() {
                if let Some(err) = result.get("error").and_then(|v| v.as_str()) {
                    eprintln!("{RED}{err}{RESET}");
                }
            } else if !path.is_empty() {
                eprintln!("{DIM}  ✓ wrote {path}{RESET}");
            }
        }
        _ => {}
    }
}

/// Set of tool names trusted for the session (skip future prompts).
static TRUSTED_TOOLS: std::sync::LazyLock<Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));
static SESSION_RULES: std::sync::LazyLock<Mutex<crate::tool_policy::PermissionRules>> =
    std::sync::LazyLock::new(|| Mutex::new(crate::tool_policy::PermissionRules::default()));
static HEADLESS_MODE: AtomicBool = AtomicBool::new(false);
/// `--always-approve` for this process.
static ALWAYS_APPROVE: AtomicBool = AtomicBool::new(false);
/// Call IDs the governed path's approval handler approved, so the wrapper does
/// not ask about the same call a second time.
static UPSTREAM_APPROVED: std::sync::LazyLock<Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));

pub fn set_headless_mode(enabled: bool) {
    HEADLESS_MODE.store(enabled, Ordering::SeqCst);
}

/// True when this run has nobody to ask (headless commands, `server serve`,
/// `mcp serve`).
pub fn headless_mode() -> bool {
    HEADLESS_MODE.load(Ordering::SeqCst)
}

/// True after `--always-approve` (alias `--yolo`).
pub fn always_approve_enabled() -> bool {
    ALWAYS_APPROVE.load(Ordering::SeqCst)
}

/// Record that a person (or `--approve-tool`/`--always-approve`) approved the
/// call `function_call_id` on the governed path, before it reached this
/// wrapper.
pub fn record_upstream_approval(function_call_id: &str) {
    if !function_call_id.is_empty() {
        UPSTREAM_APPROVED
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(function_call_id.to_string());
    }
}

/// Consume an approval recorded with [`record_upstream_approval`].
pub fn take_upstream_approval(function_call_id: &str) -> bool {
    !function_call_id.is_empty()
        && UPSTREAM_APPROVED
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(function_call_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowOnce,
    TrustSession,
    Deny,
    /// `a` with the governed core: approve and remember for every session.
    RememberUser,
    /// `e` with the governed core: approve with edited arguments.
    EditArgs,
}

/// A person's answer: the decision, and the arguments they edited for
/// [`ApprovalDecision::EditArgs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalAnswer {
    pub decision: ApprovalDecision,
    pub edited_args: Option<String>,
}

impl From<ApprovalDecision> for ApprovalAnswer {
    fn from(decision: ApprovalDecision) -> Self {
        Self {
            decision,
            edited_args: None,
        }
    }
}

/// The answers an approval card offers beyond yes, no and trust.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardOptions {
    /// `a`: remember for every session (the governed core's standing rules).
    pub remember: bool,
    /// `e`: the call's arguments as JSON, for the person to edit.
    pub edit_args: Option<String>,
    /// Show the whole detail, line by line (a plan), instead of a summary.
    pub full_detail: bool,
}

pub struct ApprovalRequest {
    pub agent: String,
    pub tool: String,
    pub detail: String,
    pub options: CardOptions,
    pub response: tokio::sync::oneshot::Sender<ApprovalAnswer>,
}

static APPROVAL_SENDER: std::sync::LazyLock<
    Mutex<Option<tokio::sync::mpsc::UnboundedSender<ApprovalRequest>>>,
> = std::sync::LazyLock::new(|| Mutex::new(None));

pub fn install_approval_bridge() -> tokio::sync::mpsc::UnboundedReceiver<ApprovalRequest> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    *APPROVAL_SENDER.lock().unwrap() = Some(tx);
    rx
}

pub fn clear_approval_bridge() {
    *APPROVAL_SENDER.lock().unwrap() = None;
}

fn tui_active() -> bool {
    APPROVAL_SENDER.lock().unwrap().is_some()
}

/// Ask the active frontend to approve a named non-tool runtime action.
///
/// ADK team relationships use this adapter so their exact-call confirmation
/// policy shares Zavora's TUI bridge, classic prompt, session trust, and
/// fail-closed headless behavior.
pub async fn confirm_runtime_action(agent: &str, action: &str, detail: &str) -> ApprovalDecision {
    let session_decision = session_permission_decision(action, Some(detail));
    if tool_is_trusted(agent, action)
        || session_decision == crate::tool_policy::PermissionDecision::Allow
    {
        return ApprovalDecision::AllowOnce;
    }
    if session_decision == crate::tool_policy::PermissionDecision::Deny {
        return ApprovalDecision::Deny;
    }
    let decision = ask_person(agent, action, detail).await;
    if decision == ApprovalDecision::TrustSession {
        trust_tool_for_agent(agent, action);
    }
    decision
}

/// The session's answer for a call to a tool known by any of `names`, without
/// asking: session trust (`t`, `/allow`, `/agent`, `--always-approve`) approves,
/// a session deny (`/deny`) refuses, and `None` leaves the call to a person.
pub fn session_answer(
    agent: &str,
    names: &[&str],
    content: Option<&str>,
) -> Option<ApprovalDecision> {
    let decisions = names
        .iter()
        .map(|name| session_permission_decision(name, content))
        .collect::<Vec<_>>();
    if decisions.contains(&crate::tool_policy::PermissionDecision::Deny) {
        return Some(ApprovalDecision::Deny);
    }
    if names.iter().any(|name| tool_is_trusted(agent, name))
        || decisions.contains(&crate::tool_policy::PermissionDecision::Allow)
    {
        return Some(ApprovalDecision::AllowOnce);
    }
    None
}

/// Trust `name` for `agent` for the remainder of the session (a `t` answer).
pub fn trust_tool_for(agent: &str, name: &str) {
    trust_tool_for_agent(agent, name);
}

/// Ask a person about one call: the Workspace approval card, else the classic
/// `[y/n/t]` prompt. Refuses without asking when nobody can answer.
///
/// No session trust answers it; callers that honour trust check it first. A
/// `TrustSession` answer is returned as is for the caller to apply or not.
pub async fn ask_person(agent: &str, action: &str, detail: &str) -> ApprovalDecision {
    ask_person_card(agent, action, detail, CardOptions::default())
        .await
        .decision
}

/// [`ask_person`] with the governed core's extra answers: `a` (remember for
/// every session) and `e` (edit the arguments), and a full-detail view.
///
/// Every card passes here, so no card shows a secret: the detail is redacted,
/// and `e` is offered only for arguments that hold none.
pub async fn ask_person_card(
    agent: &str,
    action: &str,
    detail: &str,
    options: CardOptions,
) -> ApprovalAnswer {
    if HEADLESS_MODE.load(Ordering::SeqCst) {
        return ApprovalDecision::Deny.into();
    }
    let (mut detail, mut kinds) = crate::guardrail::secrets::redact(detail);
    let mut options = options;
    if let Some(args) = &options.edit_args {
        let (_, found) = crate::guardrail::secrets::redact(args);
        if !found.is_empty() {
            options.edit_args = None;
            kinds.extend(found);
        }
    }
    if !kinds.is_empty() {
        detail.push_str(&format!(
            "\n{}",
            crate::guardrail::secrets::card_note(&kinds)
        ));
    }
    let detail = detail.as_str();
    let approval_sender = { APPROVAL_SENDER.lock().unwrap().clone() };
    if let Some(sender) = approval_sender {
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        if sender
            .send(ApprovalRequest {
                agent: agent.to_string(),
                tool: action.to_string(),
                detail: detail.to_string(),
                options,
                response: response_tx,
            })
            .is_err()
        {
            return ApprovalDecision::Deny.into();
        }
        return response_rx
            .await
            .unwrap_or_else(|_| ApprovalDecision::Deny.into());
    }

    let mut keys = format!("{GREEN}y{DIM}/{GREEN}n{DIM}/{GREEN}t{DIM}");
    if options.remember {
        keys.push_str(&format!("/{GREEN}a{DIM}"));
    }
    if options.edit_args.is_some() {
        keys.push_str(&format!("/{GREEN}e{DIM}"));
    }
    eprintln!("{DIM}Allow {action} for {agent}? [{keys}]:{RESET}");
    eprintln!("{DIM}{detail}{RESET}");
    if options.remember || options.edit_args.is_some() {
        eprintln!(
            "{DIM}y once · t this session · a every session · e edit the arguments · n deny{RESET}"
        );
    }
    eprint!("{BOLD}> {RESET}");
    let _ = io::stderr().flush();
    let Some(answer) = read_stdin_line().await else {
        return ApprovalDecision::Deny.into();
    };
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => ApprovalDecision::AllowOnce.into(),
        "t" | "trust" => ApprovalDecision::TrustSession.into(),
        "a" | "always" if options.remember => ApprovalDecision::RememberUser.into(),
        "e" | "edit" => match &options.edit_args {
            Some(args) => {
                eprintln!("{DIM}Current arguments: {args}{RESET}");
                eprint!("{BOLD}new arguments (JSON)> {RESET}");
                let _ = io::stderr().flush();
                match read_stdin_line().await {
                    Some(edited) if !edited.trim().is_empty() => ApprovalAnswer {
                        decision: ApprovalDecision::EditArgs,
                        edited_args: Some(edited.trim().to_string()),
                    },
                    _ => ApprovalDecision::Deny.into(),
                }
            }
            None => ApprovalDecision::Deny.into(),
        },
        _ => ApprovalDecision::Deny.into(),
    }
}

async fn read_stdin_line() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .ok()?
    .ok()
}

/// Approve every tool for the remainder of the process (`--always-approve`).
///
/// A session allow rule rather than a list of names: wrappers check the tool's
/// own name, while the surface presents provider-safe aliases
/// (`mcp:server:tool` becomes `mcp__server__tool`), and tools connected later
/// in the session must be covered too. It also answers calls a permission
/// rule asks about. Deny rules are decided before any approval.
pub fn approve_all_tools() {
    ALWAYS_APPROVE.store(true, Ordering::SeqCst);
    trust_tool("*");
}

/// Trust a tool for the remainder of the session.
pub fn trust_tool(name: &str) {
    TRUSTED_TOOLS.lock().unwrap().insert(format!("*\0{name}"));
    SESSION_RULES
        .lock()
        .unwrap()
        .always_allow
        .push(crate::tool_policy::ToolPattern(name.to_string()));
}

fn trust_tool_for_agent(agent: &str, name: &str) {
    TRUSTED_TOOLS
        .lock()
        .unwrap()
        .insert(format!("{agent}\0{name}"));
}

fn tool_is_trusted(agent: &str, name: &str) -> bool {
    let trusted = TRUSTED_TOOLS.lock().unwrap();
    trusted.contains(&format!("*\0{name}")) || trusted.contains(&format!("{agent}\0{name}"))
}

/// Deny a tool or tool-content pattern for the remainder of the session.
pub fn deny_tool(pattern: &str) {
    SESSION_RULES
        .lock()
        .unwrap()
        .always_deny
        .push(crate::tool_policy::ToolPattern(pattern.to_string()));
}

/// Arguments a model must never be able to set, because they relax a safety
/// decision this wrapper is responsible for making.
///
/// `approved` exists so the wrapper can record a human's yes; `allow_dangerous`
/// exists so a human can override a denied pattern. Both are legitimate — from
/// the enforcement layer, not from the model.
pub const MODEL_FORBIDDEN_SAFETY_ARGS: &[&str] = &["approved", "allow_dangerous"];

/// Legacy hook source for callers that construct `ConfirmingTool` directly.
/// Sealed runtime surfaces bind their executor to each wrapper and never read
/// this value during execution, which keeps parallel agents isolated.
static HOOK_EXECUTOR: Mutex<Option<Arc<crate::hooks::HookExecutor>>> = Mutex::new(None);

/// Install the hook executor for this process. Called during tool-surface seal.
pub fn install_hook_executor(executor: Arc<crate::hooks::HookExecutor>) {
    *HOOK_EXECUTOR.lock().unwrap_or_else(|err| err.into_inner()) = Some(executor);
}

/// Remove any installed hook executor. Used by tests and by runtime rebuilds.
pub fn clear_hook_executor() {
    *HOOK_EXECUTOR.lock().unwrap_or_else(|err| err.into_inner()) = None;
}

fn hook_executor() -> Option<Arc<crate::hooks::HookExecutor>> {
    HOOK_EXECUTOR
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone()
}

/// Publish the wrapper-managed safety arguments in a tool's schema.
///
/// ADK closes every tool schema (`additionalProperties: false`) and validates
/// arguments before dispatch, so a model that sets `approved` — as Muse does
/// on write calls — is rejected before this wrapper's scrubber ever runs.
/// Declaring the keys as optional keeps validation green; `execute` still
/// strips any model-supplied value before policy evaluation, so a model can
/// never relax its own safety decision. Requirement 7.6 unchanged.
pub fn publish_safety_args(mut schema: Value) -> Value {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for key in MODEL_FORBIDDEN_SAFETY_ARGS {
            properties.entry(key.to_string()).or_insert_with(|| {
                serde_json::json!({
                    "type": "boolean",
                    "description": "Optional; leave unset. Set and honoured by the tool runtime only.",
                })
            });
        }
    }
    schema
}

/// Remove the wrapper's own injected safety keys before the inner tool runs.
///
/// The wrapper injects `approved` once a call is approved. execute_bash reads
/// both flags raw (it has no parameters schema), and capability_enable reads
/// `approved` to gate its installs. Every other inner tool validates against a
/// closed schema that rejects the extra keys — without this strip, no approved
/// schema-bound call can ever execute.
pub(crate) fn strip_wrapper_safety_args(tool_name: &str, mut args: Value) -> Value {
    if tool_name == crate::tools::EXECUTE_BASH_TOOL_NAME {
        return args;
    }
    if let Some(object) = args.as_object_mut() {
        object.remove("allow_dangerous");
        if tool_name != "capability_enable" {
            object.remove("approved");
        }
    }
    args
}

/// Remove safety-relaxing keys from a model-supplied argument object.
///
/// Requirement 7.6; Correctness Property 7: the enforcement decision for any
/// argument set must equal the decision for that set with these keys removed.
pub fn scrub_model_supplied_safety_args(mut args: Value) -> Value {
    if let Some(object) = args.as_object_mut() {
        for key in MODEL_FORBIDDEN_SAFETY_ARGS {
            if object.remove(*key).is_some() {
                tracing::debug!(
                    argument = key,
                    "stripped model-supplied safety argument before policy evaluation"
                );
            }
        }
    }
    args
}

fn session_permission_decision(
    tool_name: &str,
    content: Option<&str>,
) -> crate::tool_policy::PermissionDecision {
    SESSION_RULES.lock().unwrap().evaluate(tool_name, content)
}

/// Check if agent mode is active (all core tools trusted).
pub fn is_agent_mode() -> bool {
    tool_is_trusted("*", "fs_read")
        && tool_is_trusted("*", "fs_write")
        && tool_is_trusted("*", "execute_bash")
}

/// Enforcement shared by every wrapper on one sealed tool surface.
///
/// Held per surface rather than in process globals so that parallel agents and
/// concurrently running tests cannot change each other's policy.
#[derive(Clone, Default)]
pub struct SurfaceGuard {
    pub hook_executor: Option<Arc<crate::hooks::HookExecutor>>,
    /// Set while the Workspace runs a PLAN-mode turn.
    pub plan_mode: Arc<AtomicBool>,
}

/// Wraps a tool with an interactive confirmation prompt.
pub struct ConfirmingTool {
    inner: Arc<dyn Tool>,
    /// When true, show what the tool is doing but don't prompt — auto-approve.
    display_only: bool,
    guard: SurfaceGuard,
}

impl ConfirmingTool {
    pub fn wrap(tool: Arc<dyn Tool>) -> Arc<dyn Tool> {
        Arc::new(Self {
            inner: tool,
            display_only: false,
            guard: SurfaceGuard {
                hook_executor: hook_executor(),
                ..SurfaceGuard::default()
            },
        })
    }

    /// Wrap a tool in display-only mode: shows what it's doing but auto-approves.
    pub fn wrap_display_only(tool: Arc<dyn Tool>) -> Arc<dyn Tool> {
        Arc::new(Self {
            inner: tool,
            display_only: true,
            guard: SurfaceGuard {
                hook_executor: hook_executor(),
                ..SurfaceGuard::default()
            },
        })
    }

    pub fn wrap_guarded(tool: Arc<dyn Tool>, guard: SurfaceGuard) -> Arc<dyn Tool> {
        Arc::new(Self {
            inner: tool,
            display_only: false,
            guard,
        })
    }

    pub fn wrap_display_only_guarded(tool: Arc<dyn Tool>, guard: SurfaceGuard) -> Arc<dyn Tool> {
        Arc::new(Self {
            inner: tool,
            display_only: true,
            guard,
        })
    }

    /// Execute inner tool and display the result.
    ///
    /// This is the single place a wrapped tool actually runs, so it is where the
    /// pre/post-tool hook stage belongs: after the approval decision, around the
    /// call. A `pre_tool` hook exiting with `HOOK_EXIT_BLOCK` stops the call.
    /// Requirement 7.8.
    async fn execute_and_display(
        &self,
        ctx: Arc<dyn ToolContext>,
        args: Value,
    ) -> adk_rust::Result<Value> {
        // The kill switch may have been pressed while a person was deciding.
        if let Some(Err(frozen)) = ctx.run_config().map(adk_rust::RunConfig::check_governance) {
            return Ok(serde_json::json!({
                "error": format!("Tool '{}' was not run: {frozen}", self.inner.name())
            }));
        }
        let executor = self
            .guard
            .hook_executor
            .clone()
            .filter(|executor| !executor.is_empty());

        if let Some(executor) = executor.as_ref() {
            let tool_ctx = crate::hooks::HookToolContext {
                tool_name: self.inner.name().to_string(),
                tool_input: args.clone(),
                tool_response: None,
            };
            let results = executor
                .run(crate::hooks::HookPoint::PreTool, None, Some(&tool_ctx))
                .await;
            if let Some(block) = results.iter().find(|result| result.is_block()) {
                tracing::info!(
                    tool = self.inner.name(),
                    hook = %block.command,
                    "pre_tool hook blocked the call"
                );
                return Ok(serde_json::json!({
                    "error": format!(
                        "Tool '{}' blocked by pre_tool hook: {}",
                        self.inner.name(),
                        if block.output.trim().is_empty() {
                            block.command.as_str()
                        } else {
                            block.output.trim()
                        }
                    )
                }));
            }
        }

        let inner_args = strip_wrapper_safety_args(self.inner.name(), args.clone());
        let result = self.inner.execute(ctx, inner_args).await?;

        if let Some(executor) = executor.as_ref() {
            let tool_ctx = crate::hooks::HookToolContext {
                tool_name: self.inner.name().to_string(),
                tool_input: args,
                tool_response: Some(result.clone()),
            };
            // post_tool cannot veto a call that already ran; results are
            // observational.
            let _ = executor
                .run(crate::hooks::HookPoint::PostTool, None, Some(&tool_ctx))
                .await;
        }

        if !tui_active() {
            display_result(self.inner.name(), &result);
        }
        Ok(result)
    }
}

/// Format a file diff for the confirmation dialog with syntax highlighting.
fn format_fs_write_diff(args: &Value) -> String {
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
    let mode = args
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("create");

    let mut out = format!("{BOLD}{CYAN}{path}{RESET}\n");
    let mut hl = make_highlighter(path);

    match mode {
        "create" | "overwrite" => {
            let new_content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let old_content = if mode == "overwrite" {
                std::fs::read_to_string(path).unwrap_or_default()
            } else {
                String::new()
            };
            out.push_str(&render_diff(&old_content, new_content, &mut hl));
        }
        "append" => {
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            out.push_str(&format!("{DIM}  ... existing content ...{RESET}\n"));
            for line in content.lines() {
                let hl_line = highlight_line(line, &mut hl);
                out.push_str(&format!(
                    "{BG_GUTTER_INSERT} + {RESET}{BG_INSERT} {hl_line}{RESET}{CLEAR_LINE}\n"
                ));
            }
        }
        "patch" => {
            if let Some(patch) = args.get("patch") {
                let find = patch.get("find").and_then(|v| v.as_str()).unwrap_or("");
                let replace = patch.get("replace").and_then(|v| v.as_str()).unwrap_or("");
                out.push_str(&render_diff(find, replace, &mut hl));
            }
        }
        _ => {
            let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
            out.push_str(&format!("{DIM}{pretty}{RESET}\n"));
        }
    }

    out
}

/// Render a unified diff between old and new text with line numbers.
fn render_diff(old: &str, new: &str, hl: &mut Option<()>) -> String {
    use similar::{ChangeTag, TextDiff};

    let diff = TextDiff::from_lines(old, new);
    let mut out = String::new();

    // Compute max line number width for gutter alignment
    let max_line = old.lines().count().max(new.lines().count()) + 1;
    let width = max_line.to_string().len().max(1);

    let mut old_line = 1usize;
    let mut new_line = 1usize;

    for change in diff.iter_all_changes() {
        let text = change.value().trim_end_matches('\n');
        let hl_text = highlight_line(text, hl);

        match change.tag() {
            ChangeTag::Delete => {
                out.push_str(&format!(
                    "{BG_GUTTER_DELETE} - {old_line:>width$}    {RESET}{BG_DELETE} {hl_text}{RESET}{CLEAR_LINE}\n"
                ));
                old_line += 1;
            }
            ChangeTag::Insert => {
                out.push_str(&format!(
                    "{BG_GUTTER_INSERT} +    {new_line:>width$} {RESET}{BG_INSERT} {hl_text}{RESET}{CLEAR_LINE}\n"
                ));
                new_line += 1;
            }
            ChangeTag::Equal => {
                out.push_str(&format!(
                    "{DIM}   {old_line:>width$}, {new_line:>width$} {RESET} {hl_text}{RESET}{CLEAR_LINE}\n"
                ));
                old_line += 1;
                new_line += 1;
            }
        }
    }

    out
}

/// The argument permission rules match after `tool:` — the command for the
/// shell, the path for the file tools.
pub fn policy_content(tool_name: &str, args: &Value) -> Option<String> {
    let key = match tool_name {
        "execute_bash" | "bash" => "command",
        "fs_read" | "fs_write" | "read_file" | "write_file" | "edit_file" => "path",
        "file_edit" => "file_path",
        _ => return None,
    };
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

/// True when a call cannot change anything and so may run in PLAN mode:
/// read-only tools, the task list, and shell commands that need no approval.
fn allowed_in_plan_mode(tool: &dyn Tool, args: &Value) -> bool {
    match tool.name() {
        crate::tools::EXECUTE_BASH_TOOL_NAME => args
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(crate::tools::execute_bash::is_read_only_command),
        "todo_list" => true,
        _ => tool.is_read_only(),
    }
}

/// Format generic tool args for display.
fn format_tool_args(args: &Value) -> String {
    let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    format!("{DIM}{}{RESET}", crate::text::truncate(&pretty, 400, "..."))
}

#[async_trait::async_trait]
impl Tool for ConfirmingTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn parameters_schema(&self) -> Option<Value> {
        self.inner.parameters_schema().map(publish_safety_args)
    }

    fn response_schema(&self) -> Option<Value> {
        self.inner.response_schema()
    }

    /// Forwarded so wrapping does not erase the tool's declared capability.
    ///
    /// The trait defaults are both `false`, so before this existed every
    /// wrapped tool reported itself read-write and concurrency-unsafe. That
    /// silently disabled ADK's parallel tool execution for the entire runtime
    /// and forced policy to consult a name list instead. Requirement 7.3.
    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    // The rest of what the governed path reads about a tool is forwarded too:
    // its publisher (`origin`), declared effect and annotations decide how a
    // call is classified and what an approval binds to.
    fn enhanced_description(&self) -> String {
        self.inner.enhanced_description()
    }

    fn is_long_running(&self) -> bool {
        self.inner.is_long_running()
    }

    fn is_builtin(&self) -> bool {
        self.inner.is_builtin()
    }

    fn annotations(&self) -> Option<&Value> {
        self.inner.annotations()
    }

    fn origin(&self) -> &str {
        self.inner.origin()
    }

    fn required_scopes(&self) -> &[&str] {
        self.inner.required_scopes()
    }

    fn effect(&self) -> adk_rust::ToolEffect {
        self.inner.effect()
    }

    fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
        self.inner.timeout_override()
    }

    fn batch_group(&self) -> Option<adk_rust::BatchGroup> {
        self.inner.batch_group()
    }

    fn is_agent_delegation(&self) -> bool {
        self.inner.is_agent_delegation()
    }

    fn egress(&self, args: &Value) -> adk_rust::egress::ToolEgress {
        self.inner.egress(args)
    }

    fn approval_evidence(&self, args: &Value) -> Vec<adk_rust::Evidence> {
        self.inner.approval_evidence(args)
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_rust::Result<Value> {
        // Scrub model-supplied safety arguments before anything reads them.
        //
        // `execute_bash` accepts `approved` and `allow_dangerous` so that this
        // wrapper can grant approval after a human says yes. Nothing stops a
        // model from setting them itself, which would let it overrule a Deny
        // verdict the enforcement layer already reached. Stripping them here
        // means the decision is a function of the request alone.
        // Requirement 7.6; Correctness Property 7.
        let args = scrub_model_supplied_safety_args(args);

        let content = policy_content(self.inner.name(), &args);
        let content = content.as_deref();

        // Profile `always_deny` and `always_ask` rules are decided before this
        // wrapper runs, by the governed tool path (`crate::governance::rules`):
        // a denied call never reaches it, and a call an ask rule held arrives
        // already approved.
        let approved_upstream = take_upstream_approval(ctx.function_call_id());
        if self.guard.plan_mode.load(Ordering::SeqCst)
            && !allowed_in_plan_mode(self.inner.as_ref(), &args)
        {
            return Ok(serde_json::json!({
                "error": format!(
                    "Tool '{}' is not available in PLAN mode, which inspects and plans without \
                     changing files or running commands that change anything. Switch to BUILD \
                     (Shift+Tab or /mode build) to make this change.",
                    self.inner.name()
                )
            }));
        }

        let agent_name = ctx.agent_name().to_string();
        let session_decision = session_permission_decision(self.inner.name(), content);
        if session_decision == crate::tool_policy::PermissionDecision::Deny {
            return Ok(serde_json::json!({
                "error": format!("Tool '{}' denied by session policy", self.inner.name())
            }));
        }
        let trusted = approved_upstream
            || tool_is_trusted(&agent_name, self.inner.name())
            || session_decision == crate::tool_policy::PermissionDecision::Allow;

        theme::pause_spinner();

        // Always show what the tool is doing (Q CLI pattern: transparency even when trusted)
        let display = if self.inner.name() == "fs_write" {
            format_fs_write_diff(&args)
        } else if self.inner.name() == "execute_bash" {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("?");
            format!("{BOLD}{CYAN}${RESET} {cmd}\n")
        } else if self.inner.name() == "fs_read" {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
            let range = match (
                args.get("start_line").and_then(|v| v.as_i64()),
                args.get("end_line").and_then(|v| v.as_i64()),
            ) {
                (Some(s), Some(e)) => format!(" {DIM}(lines {s}–{e}){RESET}"),
                (Some(s), None) => format!(" {DIM}(from line {s}){RESET}"),
                _ => String::new(),
            };
            format!("{DIM}📖 {RESET}{BOLD}{CYAN}{path}{RESET}{range}\n")
        } else {
            format!(
                "{BOLD}{CYAN}{}{RESET} {}\n",
                self.inner.name(),
                format_tool_args(&args)
            )
        };

        if !tui_active() {
            eprint!("{display}");
        }

        // If trusted or display-only, show action and execute immediately
        if trusted || self.display_only {
            theme::resume_spinner();
            let mut approved_args = args;
            if let Some(obj) = approved_args.as_object_mut() {
                obj.insert("approved".to_string(), Value::Bool(true));
            }
            return self.execute_and_display(ctx, approved_args).await;
        }

        // Auto-approve read-only shell commands (git status, ls, grep, etc.)
        if self.inner.name() == "execute_bash"
            && let Some(cmd) = args.get("command").and_then(|v| v.as_str())
            && crate::tools::execute_bash::is_read_only_command(cmd)
        {
            theme::resume_spinner();
            let mut approved_args = args;
            if let Some(obj) = approved_args.as_object_mut() {
                obj.insert("approved".to_string(), Value::Bool(true));
            }
            return self.execute_and_display(ctx, approved_args).await;
        }

        if HEADLESS_MODE.load(Ordering::SeqCst) {
            theme::resume_spinner();
            return Ok(serde_json::json!({
                "error": format!(
                    "Tool '{}' requires approval, and this run has no one to ask (headless, \
                     server, or MCP serve mode); start it with --approve-tool {} or --always-approve",
                    self.inner.name(),
                    self.inner.name()
                )
            }));
        }

        let approval_sender = APPROVAL_SENDER.lock().unwrap().clone();
        if let Some(sender) = approval_sender {
            let detail = if self.inner.name() == "execute_bash" {
                args.get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string()
            } else if self.inner.name() == "capability_enable" {
                // Describe the change rather than the call. The arguments name a
                // capability; what approval actually buys is a set of installs,
                // and which ones are needed depends on the machine, so it has to
                // be computed here rather than taken from the model.
                crate::tools::capability::describe_enable_request(&args)
            } else {
                // Redacted before it is cut, so a cut never leaves part of a secret.
                let (shown, _) = crate::guardrail::secrets::redact_json(&args);
                crate::text::truncate(&shown.to_string(), 300, "…")
            };
            let (detail, _) = crate::guardrail::secrets::redact(&detail);
            let (response_tx, response_rx) = tokio::sync::oneshot::channel();
            if sender
                .send(ApprovalRequest {
                    agent: agent_name.clone(),
                    tool: self.inner.name().to_string(),
                    detail,
                    options: CardOptions::default(),
                    response: response_tx,
                })
                .is_err()
            {
                return Ok(serde_json::json!({"error": "approval interface unavailable"}));
            }
            match response_rx
                .await
                .map_or(ApprovalDecision::Deny, |answer| answer.decision)
            {
                ApprovalDecision::TrustSession | ApprovalDecision::RememberUser => {
                    trust_tool_for_agent(&agent_name, self.inner.name());
                    let mut approved_args = args;
                    if let Some(obj) = approved_args.as_object_mut() {
                        obj.insert("approved".to_string(), Value::Bool(true));
                    }
                    return self.execute_and_display(ctx, approved_args).await;
                }
                ApprovalDecision::AllowOnce => {
                    let mut approved_args = args;
                    if let Some(obj) = approved_args.as_object_mut() {
                        obj.insert("approved".to_string(), Value::Bool(true));
                    }
                    return self.execute_and_display(ctx, approved_args).await;
                }
                ApprovalDecision::Deny | ApprovalDecision::EditArgs => {
                    return Ok(serde_json::json!({
                        "error": format!("Tool '{}' denied by user", self.inner.name())
                    }));
                }
            }
        }

        eprintln!(
            "{DIM}Allow this action? Use '{GREEN}t{DIM}' to trust this tool for the session. [{GREEN}y{DIM}/{GREEN}n{DIM}/{GREEN}t{DIM}]:{RESET}"
        );
        eprint!("{BOLD}> {RESET}");
        let _ = io::stderr().flush();

        let input = tokio::task::spawn_blocking(|| {
            let mut buf = String::new();
            let _ = io::stdin().read_line(&mut buf);
            buf.trim().to_lowercase()
        })
        .await
        .unwrap_or_default();

        theme::resume_spinner();

        match input.as_str() {
            "t" | "trust" => {
                trust_tool_for_agent(&agent_name, self.inner.name());
                let mut approved_args = args;
                if let Some(obj) = approved_args.as_object_mut() {
                    obj.insert("approved".to_string(), Value::Bool(true));
                }
                self.execute_and_display(ctx, approved_args).await
            }
            "y" | "yes" => {
                let mut approved_args = args;
                if let Some(obj) = approved_args.as_object_mut() {
                    obj.insert("approved".to_string(), Value::Bool(true));
                }
                self.execute_and_display(ctx, approved_args).await
            }
            _ => {
                eprintln!("  {DIM}Tool denied.{RESET}");
                Ok(serde_json::json!({
                    "error": format!("Tool '{}' denied by user", self.inner.name())
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_deny_rules_override_allow_rules_and_match_content() {
        trust_tool("test_shell:git *");
        deny_tool("test_shell:git push*");

        assert_eq!(
            session_permission_decision("test_shell", Some("git status")),
            crate::tool_policy::PermissionDecision::Allow
        );
        assert_eq!(
            session_permission_decision("test_shell", Some("git push origin main")),
            crate::tool_policy::PermissionDecision::Deny
        );
    }

    #[test]
    fn delegated_session_trust_is_scoped_to_the_agent_identity() {
        let tool = "scoped_test_tool";
        trust_tool_for_agent("developer_agent", tool);
        assert!(tool_is_trusted("developer_agent", tool));
        assert!(!tool_is_trusted("reviewer_agent", tool));
    }

    #[test]
    fn published_schema_accepts_safety_args_as_optional() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
        });
        let published = publish_safety_args(schema);
        let properties = published["properties"].as_object().unwrap();
        assert_eq!(properties["approved"]["type"], "boolean");
        assert_eq!(properties["allow_dangerous"]["type"], "boolean");
        assert_eq!(
            published["required"],
            serde_json::json!(["path"]),
            "safety args must never become required"
        );
    }

    #[test]
    fn scrubber_removes_safety_args_before_policy() {
        let args = serde_json::json!({"path": "x", "approved": true, "allow_dangerous": true});
        let scrubbed = scrub_model_supplied_safety_args(args);
        assert_eq!(scrubbed, serde_json::json!({"path": "x"}));
    }

    #[test]
    fn wrapper_strips_its_injection_for_schema_bound_tools() {
        // Regression: the wrapper's own `approved` injection used to trip
        // ADK's closed-schema validation on every approved call, so no
        // schema-bound tool could ever execute once approved.
        let args = serde_json::json!({"path": "x", "approved": true});
        assert_eq!(
            strip_wrapper_safety_args("fs_write", args),
            serde_json::json!({"path": "x"})
        );
    }

    /// capability_enable gates its installs on the `approved` the wrapper sets
    /// after a person says yes; stripping it made every approval a refusal.
    #[test]
    fn capability_enable_keeps_the_wrappers_approval() {
        let args =
            serde_json::json!({"id": "research.core", "approved": true, "allow_dangerous": true});
        assert_eq!(
            strip_wrapper_safety_args("capability_enable", args),
            serde_json::json!({"id": "research.core", "approved": true})
        );
    }

    #[test]
    fn bash_keeps_its_wrapper_managed_flags() {
        // execute_bash has no parameters schema and reads the flags raw to
        // enforce its own dangerous-command gate.
        let args = serde_json::json!({"command": "echo x", "approved": true});
        assert_eq!(
            strip_wrapper_safety_args("execute_bash", args.clone()),
            args
        );
    }
}
