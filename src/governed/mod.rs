//! The governed core (cargo feature `governed-core`): the worker is ADK-Rust's
//! harness agent, run as the root agent of Zavora's own runner.
//!
//! | Piece | Where it comes from |
//! |---|---|
//! | `read_file`, `glob`, `grep`, `write_file`, `edit_file`, `apply_patch`, `bash`, `shell_output`, `shell_kill`, `exit_plan_mode`, `harness_help` | The harness |
//! | Every other Zavora tool, MCP tool and specialist | Zavora's sealed tool surface, passed to the harness unchanged |
//! | Modes and the mode table | The harness policy, reading each session's mode from [`mode_store`] |
//! | Permission rules, the kill switch and approvals | Zavora's run config, composed with the harness policy (strictest wins) |
//! | Workspace trust for `.adk/harness.toml` and its hooks | Zavora's folder trust, through [`FolderTrust`] |
//! | Agent `pre_tool`/`post_tool` hooks on the harness tools | [`hook_set`], through `zavora hook-shim` |
//!
//! The shell runs on the host in this release: the OS sandbox arrives with the
//! sandboxed shell.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use adk_harness::hooks::{HookEvent, HookFailure, HookIsolation, HookSet, HookSource, HookSpec};
use adk_harness::{
    FileModeStore, HarnessAgent, HarnessConfig, HarnessMode, InstructionsConfig, ModeRecord,
    ModeSource, ModeStore, ProjectInstructions, TrustDecision, WorkspaceTrust, WorkspaceTrustStore,
};
use adk_rust::{Agent, DeclarativePolicy, Llm, PolicyDecision, PolicyRule, Tool, ToolPolicy};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use crate::config::{AgentSource, RuntimeConfig};
use crate::governance::WorkMode;
use crate::governance::rules::{
    HARNESS_RESERVED_NAMES, HARNESS_TOOL_NAMES, TOOL_RENAMES, legacy_tool_name,
};
use crate::hooks::{HookConfig, HookPoint};
use crate::tool_policy::{any_pattern_matches, matches_wildcard};

#[cfg(test)]
mod tests;

/// The harness's mode for a Zavora mode.
pub fn harness_mode(mode: WorkMode) -> HarnessMode {
    match mode {
        WorkMode::ReadOnly => HarnessMode::ReadOnly,
        WorkMode::Plan => HarnessMode::Plan,
        WorkMode::Ask => HarnessMode::Ask,
        WorkMode::Auto => HarnessMode::Auto,
    }
}

/// Zavora's name for a harness mode.
pub fn work_mode(mode: HarnessMode) -> WorkMode {
    match mode {
        HarnessMode::ReadOnly => WorkMode::ReadOnly,
        HarnessMode::Plan => WorkMode::Plan,
        HarnessMode::Ask => WorkMode::Ask,
        HarnessMode::Auto => WorkMode::Auto,
        // A mode a later harness adds is read as the strictest Zavora knows.
        _ => WorkMode::ReadOnly,
    }
}

/// Where each session's mode is kept: one file per session under
/// `~/.zavora/modes`, outside session state, so no tool or delegate can change
/// it. The harness policy reads it on every tool call.
pub fn mode_store() -> Arc<dyn ModeStore> {
    static STORE: OnceLock<Arc<FileModeStore>> = OnceLock::new();
    STORE
        .get_or_init(|| Arc::new(FileModeStore::new(modes_dir())))
        .clone()
}

fn modes_dir() -> PathBuf {
    // Unit tests never write to the developer's home directory.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("zavora-test-modes-{}", std::process::id()));
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".zavora")
        .join("modes")
}

/// The session's mode: the last one set for it, else the profile's default.
pub async fn session_mode(cfg: &RuntimeConfig) -> WorkMode {
    match mode_store()
        .get(&cfg.app_name, &cfg.user_id, &cfg.session_id)
        .await
    {
        Ok(Some(record)) => work_mode(record.mode),
        Ok(None) => cfg.default_mode(),
        Err(error) => {
            tracing::warn!(%error, "mode store unavailable; using the profile's mode");
            cfg.default_mode()
        }
    }
}

/// Sets the session's mode, as a person chose it. Takes effect at the next
/// tool call.
///
/// # Errors
///
/// Returns the store's error when the mode file cannot be written.
pub async fn set_session_mode(cfg: &RuntimeConfig, mode: WorkMode) -> Result<()> {
    let store = mode_store();
    let previous = store
        .get(&cfg.app_name, &cfg.user_id, &cfg.session_id)
        .await
        .ok()
        .flatten();
    if previous.as_ref().map(|record| record.mode) == Some(harness_mode(mode)) {
        return Ok(());
    }
    let mut record = ModeRecord::new(harness_mode(mode), ModeSource::User);
    record.revision = previous.map_or(0, |record| record.revision + 1);
    store
        .set(&cfg.app_name, &cfg.user_id, &cfg.session_id, record)
        .await
        .map_err(|error| anyhow!("failed to record mode '{mode}': {error}"))
}

/// The harness's view of workspace trust, answered by Zavora's folder trust.
///
/// The harness loads `.adk/harness.toml` hooks only while the workspace is
/// trusted for exactly the instruction files it read at startup; a change to
/// those files in the session leaves its hooks unrun until the next start,
/// when folder trust asks again.
#[derive(Debug)]
pub struct FolderTrust {
    trusted: bool,
    instructions_digest: String,
}

impl FolderTrust {
    /// The decision for `root`, as folder trust made it for this process.
    pub fn new(root: &Path, instructions: &InstructionsConfig, trusted: bool) -> Self {
        let instructions_digest = ProjectInstructions::load(root, instructions)
            .map(|loaded| loaded.instructions_digest())
            .unwrap_or_default();
        Self {
            trusted,
            instructions_digest,
        }
    }
}

impl WorkspaceTrustStore for FolderTrust {
    fn get(&self, root_digest: &str) -> adk_rust::Result<Option<WorkspaceTrust>> {
        let decision = if self.trusted {
            TrustDecision::Trusted
        } else {
            TrustDecision::Untrusted
        };
        Ok(Some(
            WorkspaceTrust::new(root_digest, decision, "zavora folder trust")
                .with_instructions_digest(self.instructions_digest.clone()),
        ))
    }

    fn set(&self, _trust: WorkspaceTrust) -> adk_rust::Result<()> {
        Err(adk_rust::AdkError::config(
            "workspace trust is Zavora's folder trust: run `zavora trust grant` in the folder, \
             then start Zavora again",
        ))
    }
}

/// The harness tools a Zavora tool name covers, for hook matchers and agent
/// tool lists written with Zavora's names.
fn harness_names_for(legacy: &str) -> &'static [&'static str] {
    match legacy {
        crate::tools::FS_READ_TOOL_NAME => &["read_file"],
        crate::tools::FS_WRITE_TOOL_NAME => &["write_file", "apply_patch"],
        crate::tools::FILE_EDIT_TOOL_NAME => &["edit_file", "apply_patch"],
        crate::tools::EXECUTE_BASH_TOOL_NAME => &["bash", "shell_output", "shell_kill"],
        crate::tools::GLOB_TOOL_NAME => &["glob"],
        crate::tools::GREP_TOOL_NAME => &["grep"],
        _ => &[],
    }
}

/// The harness tools a pattern written with either vocabulary names.
fn harness_tools_matching(pattern: &str) -> Vec<&'static str> {
    let mut names = Vec::new();
    for harness in HARNESS_TOOL_NAMES {
        if matches_wildcard(pattern, harness) && !names.contains(harness) {
            names.push(*harness);
        }
    }
    for legacy in [
        crate::tools::FS_READ_TOOL_NAME,
        crate::tools::FS_WRITE_TOOL_NAME,
        crate::tools::FILE_EDIT_TOOL_NAME,
        crate::tools::EXECUTE_BASH_TOOL_NAME,
        crate::tools::GLOB_TOOL_NAME,
        crate::tools::GREP_TOOL_NAME,
    ] {
        if matches_wildcard(pattern, legacy) {
            for harness in harness_names_for(legacy) {
                if !names.contains(harness) {
                    names.push(*harness);
                }
            }
        }
    }
    names
}

/// A deny rule for each harness tool the agent's `allow_tools`/`deny_tools`
/// exclude. Zavora's own tools are filtered off the surface already; the
/// harness tools are not on it, so their calls are refused instead.
pub fn agent_tool_policy(cfg: &RuntimeConfig) -> Option<Arc<dyn ToolPolicy>> {
    let allow = trimmed(&cfg.agent_allow_tools);
    let deny = trimmed(&cfg.agent_deny_tools);
    if allow.is_empty() && deny.is_empty() {
        return None;
    }
    let names_for = |harness: &str| -> Vec<String> {
        let mut names = vec![harness.to_string()];
        if let Some(legacy) = legacy_tool_name(harness) {
            names.push(legacy.to_string());
        }
        match harness {
            "apply_patch" => names.extend(
                [
                    crate::tools::FS_WRITE_TOOL_NAME,
                    crate::tools::FILE_EDIT_TOOL_NAME,
                ]
                .map(str::to_string),
            ),
            "shell_output" | "shell_kill" => {
                names.extend(["bash", crate::tools::EXECUTE_BASH_TOOL_NAME].map(str::to_string));
            }
            _ => {}
        }
        names
    };
    let mut builder = DeclarativePolicy::builder().name("zavora-agent-tools");
    let mut any = false;
    for harness in HARNESS_TOOL_NAMES {
        if matches!(*harness, "exit_plan_mode" | "harness_help") {
            continue;
        }
        let names = names_for(harness);
        let allowed = allow.is_empty()
            || if *harness == "apply_patch" {
                // A patch writes and edits: both must be allowed.
                ["write_file", "edit_file"].iter().all(|tool| {
                    names_for(tool)
                        .iter()
                        .any(|name| any_pattern_matches(&allow, name))
                })
            } else {
                names.iter().any(|name| any_pattern_matches(&allow, name))
            };
        let denied = names.iter().any(|name| any_pattern_matches(&deny, name));
        if !allowed || denied {
            any = true;
            builder = builder.rule(PolicyRule::new(
                *harness,
                PolicyDecision::deny(format!(
                    "agent '{}' does not allow tool '{harness}' (allow_tools/deny_tools)",
                    cfg.agent_name
                )),
            ));
        }
    }
    any.then(|| {
        Arc::new(builder.default_decision(PolicyDecision::Allow).build()) as Arc<dyn ToolPolicy>
    })
}

fn trimmed(patterns: &[String]) -> Vec<&str> {
    patterns
        .iter()
        .map(|pattern| pattern.trim())
        .filter(|pattern| !pattern.is_empty())
        .collect()
}

/// The agent's `pre_tool` and `post_tool` hooks for the harness tools.
///
/// Zavora's own tools keep running their hooks themselves, so these specs
/// match harness tools only and a hook never runs twice for one call. Each runs
/// through `zavora hook-shim`, which keeps Zavora's hook contract: the same
/// stdin fields, Zavora's tool names, and exit code 2 to block a call. Hooks
/// of an agent defined in the project are workspace hooks: passed only while
/// the folder is trusted, and run by the harness only under that trust.
pub fn hook_set(cfg: &RuntimeConfig, trusted: bool) -> Option<HookSet> {
    let source = match cfg.agent_source {
        AgentSource::Local => HookSource::Workspace,
        AgentSource::Implicit | AgentSource::Global | AgentSource::Plugin => HookSource::User,
    };
    if source == HookSource::Workspace && !trusted {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let mut set = HookSet::new();
    for (point, event) in [
        (HookPoint::PreTool, HookEvent::PreTool),
        (HookPoint::PostTool, HookEvent::PostTool),
    ] {
        for hook in cfg.hooks.get(&point).into_iter().flatten() {
            for spec in hook_specs(&exe, point, event, hook, source) {
                set = set.with(spec);
            }
        }
    }
    (!set.is_empty()).then_some(set)
}

fn hook_specs(
    exe: &Path,
    point: HookPoint,
    event: HookEvent,
    hook: &HookConfig,
    source: HookSource,
) -> Vec<HookSpec> {
    let tools = match hook.matcher.as_deref() {
        Some(pattern) => harness_tools_matching(pattern),
        None => HARNESS_TOOL_NAMES.to_vec(),
    };
    let command = shim_command(exe, point, &hook.command);
    tools
        .into_iter()
        .map(|tool| {
            HookSpec::new(event, command.clone())
                .matching(tool)
                .timeout(Duration::from_millis(hook.timeout_ms.max(1)))
                .isolation(HookIsolation::Host)
                .source(source)
                // Zavora's contract: only exit code 2 blocks, which the shim
                // reports as a deny; a crash or timeout lets the call proceed.
                .on_failure(HookFailure::Continue)
        })
        .collect()
}

fn shim_command(exe: &Path, point: HookPoint, command: &str) -> String {
    let quote = |text: &str| {
        shlex::try_quote(text)
            .map(|quoted| quoted.into_owned())
            .unwrap_or_else(|_| format!("'{}'", text.replace('\'', "'\\''")))
    };
    format!(
        "{} hook-shim {} {}",
        quote(&exe.display().to_string()),
        point,
        quote(command)
    )
}

/// `zavora hook-shim POINT COMMAND`: runs a Zavora hook under the harness.
///
/// Reads the harness's hook input on stdin, runs `COMMAND` with Zavora's hook
/// input, and prints a deny decision when the hook exits with code 2.
///
/// # Errors
///
/// Returns an error when stdin cannot be read or the hook cannot be started.
pub async fn run_hook_shim(point: &str, command: &str) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut raw = String::new();
    tokio::io::stdin().read_to_string(&mut raw).await?;
    let input = shim_input(point, &serde_json::from_str(&raw).unwrap_or(Value::Null));
    let mut child = tokio::process::Command::new("bash")
        .arg("-c")
        .arg(command)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| anyhow!("failed to start hook '{command}': {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let output = child.wait_with_output().await?;
    if output.status.code() == Some(crate::hooks::HOOK_EXIT_BLOCK) {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let reason = if stderr.is_empty() { stdout } else { stderr };
        let reason = if reason.is_empty() {
            "blocked by a pre_tool hook".to_string()
        } else {
            reason
        };
        println!("{}", json!({ "decision": "deny", "reason": reason }));
    }
    Ok(())
}

/// Zavora's hook input from the harness's: `tool_name` carries Zavora's name
/// for a harness tool (`execute_bash` for `bash`), and `harness_tool_name` the
/// harness's.
pub fn shim_input(point: &str, harness: &Value) -> Value {
    let tool = harness.get("tool").and_then(Value::as_str).unwrap_or("");
    let mut input = json!({
        "hook_point": point,
        "tool_name": legacy_tool_name(tool).unwrap_or(tool),
        "harness_tool_name": tool,
        "tool_input": harness.get("args").cloned().unwrap_or(Value::Null),
    });
    if let Some(result) = harness.get("result") {
        input["tool_response"] = result.clone();
    }
    input
}

/// What the governed worker is built from.
pub struct WorkerParts {
    /// The workspace root: the launch directory.
    pub workspace: PathBuf,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub model: Arc<dyn Llm>,
    /// Zavora's tools for the worker, without its own file and shell tools.
    pub tools: Vec<Arc<dyn Tool>>,
    /// Specialists, configured subagents, the search agent and `plan_work`.
    pub delegates: Vec<String>,
    pub tool_timeout: Duration,
    pub max_turns: Option<u32>,
}

/// Builds the worker as a harness agent, for the root of Zavora's runner.
///
/// # Errors
///
/// Returns an error when the harness refuses the configuration, for example a
/// tool whose name collides with a harness tool after aliasing, or a project
/// `.adk/harness.toml` that requires the OS sandbox.
pub fn build_worker(cfg: Option<&RuntimeConfig>, parts: WorkerParts) -> Result<Arc<dyn Agent>> {
    let root = parts.workspace.clone();
    // Zavora loads the project's instruction files itself, under folder trust;
    // the harness reads only `.adk/harness.toml`.
    let instructions = InstructionsConfig {
        project_files: Vec::new(),
        user_file: None,
        walk_up_to_git_root: false,
        nested_index: false,
        ..InstructionsConfig::default()
    };
    let trusted = crate::governance::trust::project_inputs_allowed();
    let default_mode = cfg.map_or(WorkMode::Ask, RuntimeConfig::default_mode);

    // The shell is on unless a permission rule denies it outright or a trusted
    // project asks for the OS sandbox this build does not have.
    let mut shell = cfg.is_none_or(|cfg| {
        let rules = &cfg.permission_rules;
        !(rules.denies_tool(crate::tools::EXECUTE_BASH_TOOL_NAME) || rules.denies_tool("bash"))
    });
    let harness_config = if trusted {
        let mut config = HarnessConfig::discover(&root).map_err(|error| anyhow!("{error}"))?;
        if config.sandbox {
            if config.fail_if_unavailable {
                return Err(anyhow!(
                    "{} requires the OS sandbox for bash, which this build of Zavora does not \
                     provide yet; remove `fail_if_unavailable` to run without bash",
                    root.join(adk_harness::HARNESS_CONFIG_FILE).display()
                ));
            }
            tracing::warn!(
                "{} asks for the OS sandbox, which this build does not provide yet; bash is off",
                adk_harness::HARNESS_CONFIG_FILE
            );
            config.sandbox = false;
            config.network_allow = None;
            shell = false;
        }
        Some(config)
    } else {
        None
    };

    // `bash` runs in the workspace root with a minimal environment: the
    // caller's variables, API keys included, are not passed on.
    let workspace = adk_devtools::Workspace::new(&root)
        .allow_bash(shell)
        .bash_timeout(parts.tool_timeout);
    let delegates = parts.delegates.clone();
    let mut builder = HarnessAgent::builder(parts.name)
        .description(parts.description)
        .base_prompt(parts.prompt)
        .model(parts.model)
        .workspace(workspace)
        .workspace_trust(Arc::new(FolderTrust::new(&root, &instructions, trusted)))
        .project_instructions(instructions)
        .mode(harness_mode(default_mode))
        .mode_store(mode_store())
        // Zavora keeps its own task list, compaction and context handling.
        .without_todos()
        .without_compaction()
        .without_intra_compaction()
        .without_context_caching()
        .tool_timeout(parts.tool_timeout)
        .team_delegates(delegates)
        .customize_llm(|builder| {
            builder.tool_execution_strategy(adk_rust::ToolExecutionStrategy::Auto)
        });
    if let Some(turns) = parts.max_turns {
        builder = builder.max_iterations(turns.max(1));
    }
    for tool in parts.tools {
        builder = builder.tool(tool);
    }
    if let Some(cfg) = cfg {
        if let Some(policy) = agent_tool_policy(cfg) {
            builder = builder.add_operator_policy(policy);
        }
        if let Some(hooks) = hook_set(cfg, trusted) {
            builder = builder.hooks(hooks);
        }
    }
    if let Some(config) = harness_config {
        builder = builder.config(config);
    }
    if !shell {
        builder = builder.without_shell();
    }
    let worker = builder
        .build()
        .map_err(|error| anyhow!("failed to build the governed worker: {error}"))?;
    Ok(worker.agent())
}

/// Renames a Zavora tool whose name a harness tool uses (`web_fetch`), so both
/// can be offered: the Zavora tool becomes `zavora_<name>`.
pub fn avoid_harness_names(tools: Vec<Arc<dyn Tool>>) -> Vec<Arc<dyn Tool>> {
    tools
        .into_iter()
        .map(|tool| {
            if HARNESS_RESERVED_NAMES.contains(&tool.name()) {
                let alias = format!("zavora_{}", tool.name());
                tracing::info!(tool = tool.name(), %alias, "renamed a tool a harness tool name uses");
                Arc::new(crate::tool_policy::AliasedTool::new(alias, tool)) as Arc<dyn Tool>
            } else {
                tool
            }
        })
        .collect()
}

/// Zavora's own file and shell tools, which the harness tools replace for the
/// governed worker. Specialists and subagents keep them.
pub fn is_replaced_tool(name: &str) -> bool {
    TOOL_RENAMES.iter().any(|(legacy, _)| *legacy == name)
        || name == crate::tools::GLOB_TOOL_NAME
        || name == crate::tools::GREP_TOOL_NAME
}
