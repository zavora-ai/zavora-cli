//! The governed worker: ADK-Rust's harness agent, run as the root
//! agent of Zavora's own runner, and every tool call of every agent below it
//! passes `authorize_tool_call` under the harness's policy.
//!
//! | Piece | Where it comes from |
//! |---|---|
//! | `read_file`, `glob`, `grep`, `write_file`, `edit_file`, `apply_patch`, `bash`, `shell_output`, `shell_kill`, `exit_plan_mode`, `harness_help` | The harness |
//! | Every other Zavora tool, MCP tool and specialist | Zavora's sealed tool surface, passed to the harness unchanged |
//! | Modes and the mode table | The harness policy, reading each session's mode from [`mode_store`] |
//! | Permission rules, the kill switch and approvals | Zavora's run config, composed with the harness policy (strictest wins) |
//! | Workspace trust for `.adk/harness.toml` and its hooks | Zavora's folder trust, through [`FolderTrust`] |
//! | Agent `pre_tool`/`post_tool` hooks | [`hook_set`], through `zavora hook-shim` |
//! | The approval reviewer (opt-in) | [`reviewer::ApprovalReviewer`], the run's `tool_reviewer` |
//! | File and shell tools of specialists, configured subagents and team members, and the rules a team runs under | [`DelegateHarness`] |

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

pub mod held;
pub mod mcp;
pub mod prompter;
pub mod reviewer;
pub mod rules;
pub mod sandbox;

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

/// What a headless run given `--mode` says when the session already has a
/// recorded mode, which the run uses instead: `--mode` sets the mode of
/// sessions without one, and a headless run records nothing.
pub async fn recorded_mode_note(cfg: &RuntimeConfig) -> Option<String> {
    let record = mode_store()
        .get(&cfg.app_name, &cfg.user_id, &cfg.session_id)
        .await
        .ok()
        .flatten()?;
    let (recorded, requested) = (work_mode(record.mode), cfg.default_mode());
    if recorded == requested {
        return None;
    }
    let level = if requested.is_at_least_as_strict_as(recorded) {
        "warning"
    } else {
        "note"
    };
    Some(format!(
        "{level}: session '{}' is in {} mode, recorded by `/mode` or an approved plan, and \
         this run uses it: --mode {requested} applies only to sessions without a recorded mode. \
         Change the session's mode with `/mode` in the workspace, or run with another \
         --session-id.",
        cfg.session_id,
        recorded.label()
    ))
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
        _ => &[],
    }
}

/// The harness tools a pattern written with either vocabulary names.
pub fn harness_tools_matching(pattern: &str) -> Vec<&'static str> {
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

/// The agent's `pre_tool` and `post_tool` hooks.
///
/// A matcher covers the tools it names in either vocabulary (`execute_bash`
/// covers `bash`) and any other tool its glob matches. The harness runs
/// `pre_tool` hooks inside its policy, for every call of the run, and
/// `post_tool` hooks after its own file and shell tools. Each runs through
/// `zavora hook-shim`, which keeps Zavora's hook contract: the same stdin
/// fields, Zavora's tool names, and exit code 2 to block a call. Hooks of an
/// agent defined in the project are workspace hooks: passed only while the
/// folder is trusted, and run by the harness only under that trust.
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
    // The pattern itself, for every tool it matches by name, plus the harness
    // tools it names by Zavora's names; never one tool twice.
    let matchers: Vec<Option<String>> = match hook.matcher.as_deref().map(str::trim) {
        None | Some("") | Some("*") => vec![None],
        Some(pattern) => std::iter::once(Some(pattern.to_string()))
            // An MCP tool reaches the harness under its provider-safe alias
            // (`mcp:docs:search` is `mcp__docs__search`).
            .chain(
                pattern
                    .starts_with("mcp:")
                    .then(|| Some(pattern.replace(':', "__"))),
            )
            .chain(
                harness_tools_matching(pattern)
                    .into_iter()
                    .filter(|tool| !adk_harness::hooks::glob_matches(pattern, tool))
                    .map(|tool| Some(tool.to_string())),
            )
            .collect(),
    };
    let command = shim_command(exe, point, &hook.command);
    matchers
        .into_iter()
        .map(|matcher| {
            let spec = HookSpec::new(event, command.clone());
            let spec = match matcher {
                Some(glob) => spec.matching(glob),
                None => spec,
            };
            spec.timeout(Duration::from_millis(hook.timeout_ms.max(1)))
                // Your own hooks run on the host, as you wrote them; a
                // repository's hooks run inside the sandbox, as its commands do.
                .isolation(if source == HookSource::Workspace {
                    HookIsolation::Inherit
                } else {
                    HookIsolation::Host
                })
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
    /// Who answers held calls; `None` is the surface's [`prompter::ZavoraPrompter`].
    pub prompter: Option<Arc<dyn adk_harness::ApprovalPrompter>>,
    /// The sandbox enforcer; `None` is this machine's.
    pub sandbox_enforcer: Option<Arc<dyn adk_sandbox::sandbox::SandboxEnforcer>>,
    /// The approval reviewer's model when `[reviewer]` turns it on; `None`
    /// resolves the configured route ([`crate::provider::resolve_reviewer_model`]).
    pub reviewer_model: Option<Arc<dyn Llm>>,
}

/// Builds the worker as a harness agent, for the root of Zavora's runner.
///
/// # Errors
///
/// Returns an error when the harness refuses the configuration, for example a
/// tool whose name collides with a harness tool after aliasing, or a project
/// `.adk/harness.toml` that requires the OS sandbox.
pub fn build_worker(cfg: Option<&RuntimeConfig>, mut parts: WorkerParts) -> Result<Arc<dyn Agent>> {
    let reviewer_model = parts.reviewer_model.take();
    let name = parts.name.clone();
    let worker = build_harness(cfg, parts)?;
    let reviewer = cfg
        .and_then(|cfg| reviewer::build(cfg, &worker, &name, reviewer_model))
        .map(Arc::new);
    let handler = worker.runtime().confirmation_handler().cloned();
    Ok(if handler.is_none() && reviewer.is_none() {
        worker.agent()
    } else {
        Arc::new(GovernedWorker {
            inner: worker.agent(),
            handler,
            reviewer,
        })
    })
}

/// The harness agent [`build_worker`] wraps, for a surface that drives the
/// governed path itself (`mcp serve`).
///
/// # Errors
///
/// As [`build_worker`].
pub fn build_harness(cfg: Option<&RuntimeConfig>, parts: WorkerParts) -> Result<HarnessAgent> {
    build_harness_for(cfg, parts, Role::Worker)
}

/// Whose tools a harness build supplies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The worker at the root of a runner, or `mcp serve`.
    Worker,
    /// Agents below the root: specialists, configured subagents, team members.
    /// Their `bash` never retries on the host: a retry on the host is the
    /// worker's question to put to a person.
    Delegates,
}

fn build_harness_for(
    cfg: Option<&RuntimeConfig>,
    parts: WorkerParts,
    role: Role,
) -> Result<HarnessAgent> {
    let trusted = crate::governance::trust::project_inputs_allowed();
    let harness_config = if trusted {
        Some(HarnessConfig::discover(&parts.workspace).map_err(|error| anyhow!("{error}"))?)
    } else {
        None
    };
    if let Some(cfg) = cfg {
        warn_legacy_names(cfg);
    }
    // The sandbox is required unless the person turned it off: without an
    // enforcer `bash` is not offered, rather than run on the host.
    let mut plan = sandbox::initial_plan(cfg);
    // Why sandboxed commands ask when they were meant to run unasked.
    let mut asks_because: Option<String> = None;
    // An enforcer that acts only on paths that exist (bubblewrap) cannot keep
    // a command from creating a missing protected path, Zavora's included, so
    // sandboxed commands ask until every one exists.
    if plan == (sandbox::ShellPlan::Sandbox { auto_allow: true })
        && sandbox::resolve_enforcer(parts.sandbox_enforcer.clone())
            .is_some_and(|enforcer| !sandbox::guards_names(enforcer.as_ref()))
        && !sandbox::missing_protected_names(&parts.workspace).is_empty()
    {
        let advice = sandbox::unasked_advice(&parts.workspace);
        warn_sandboxed_commands_ask(&advice);
        asks_because = Some(advice);
        plan = sandbox::ShellPlan::Sandbox { auto_allow: false };
    }
    loop {
        let builder = assemble(cfg, &parts, &plan, harness_config.clone(), trusted, role)?;
        match builder.build() {
            Ok(worker) => {
                let status = match &plan {
                    sandbox::ShellPlan::Off(reason) => format!("bash is off: {reason}"),
                    _ => match worker.info().shell() {
                        Some(isolation) => format!("bash runs on {isolation}"),
                        None => "bash is off".to_string(),
                    },
                };
                let status = match &asks_because {
                    Some(reason) => format!("{status}; sandboxed commands ask: {reason}"),
                    None => status,
                };
                sandbox::record_status(status);
                return Ok(worker);
            }
            Err(error)
                if error.code == "harness.sandbox_unavailable"
                    && matches!(plan, sandbox::ShellPlan::Sandbox { .. }) =>
            {
                tracing::warn!(%error, "no OS sandbox; bash is off");
                warn_no_sandbox(&error.message);
                plan = sandbox::ShellPlan::Off(format!(
                    "no OS sandbox works here ({}); --no-sandbox runs commands on the host, \
                     each asking",
                    error.message
                ));
            }
            Err(error)
                if error.code == adk_harness::AUTO_ALLOW_UNAVAILABLE_CODE
                    && plan == (sandbox::ShellPlan::Sandbox { auto_allow: true }) =>
            {
                tracing::info!(%error, "sandboxed commands will ask");
                let advice = if sandbox::missing_protected_names(&parts.workspace).is_empty() {
                    error.message.clone()
                } else {
                    sandbox::unasked_advice(&parts.workspace)
                };
                warn_sandboxed_commands_ask(&advice);
                asks_because = Some(advice);
                plan = sandbox::ShellPlan::Sandbox { auto_allow: false };
            }
            Err(error) => return Err(anyhow!("failed to build the governed worker: {error}")),
        }
    }
}

/// One note per process when sandboxed commands have to ask.
fn warn_sandboxed_commands_ask(advice: &str) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| eprintln!("note: sandboxed commands will ask in BUILD: {advice}"));
}

/// One note per process when the sandbox is unavailable.
fn warn_no_sandbox(reason: &str) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "note: no OS sandbox works on this machine ({reason}), so the worker has no bash \
             tool; reading and editing files still work. {}",
            sandbox::unavailable_hint()
        );
    });
}

/// Environment-file templates, committed by convention without values:
/// `read_file`, `grep` and `glob` read them like any other file.
pub const ENV_TEMPLATES: [&str; 3] = ["example", "sample", "template"];

/// The file patterns `read_file` refuses and `grep` and `glob` skip:
/// `adk_devtools::DEFAULT_EXCLUDE_GLOBS` with its `.env.*` narrowed to every
/// `.env.*` name except `.env.example`, `.env.sample` and `.env.template`.
///
/// The exclusion list has no negation, so the narrowing is spelled as globs
/// over the names' common prefixes: for each prefix of a template name, the
/// prefix itself (when it is not a template) and the prefix followed by a
/// character no template continues it with. Matching ignores case.
///
/// # Example
///
/// ```rust
/// use std::path::Path;
///
/// let workspace =
///     adk_devtools::Workspace::new(".").exclude_globs(zavora_cli::governed::secret_file_globs());
/// for secret in [".env", ".env.local", ".env.production", ".env.examples", "config/.env.e"] {
///     assert!(workspace.is_excluded(Path::new(secret)), "{secret}");
/// }
/// for template in [".env.example", ".env.sample", ".env.template", "app/.ENV.Example"] {
///     assert!(!workspace.is_excluded(Path::new(template)), "{template}");
/// }
/// ```
pub fn secret_file_globs() -> Vec<String> {
    let mut globs: Vec<String> = adk_devtools::DEFAULT_EXCLUDE_GLOBS
        .iter()
        .filter(|glob| **glob != ".env.*")
        .map(ToString::to_string)
        .collect();
    let prefixes: std::collections::BTreeSet<&str> = ENV_TEMPLATES
        .iter()
        .flat_map(|name| (0..=name.len()).map(move |end| &name[..end]))
        .collect();
    for prefix in prefixes {
        let next: std::collections::BTreeSet<char> = ENV_TEMPLATES
            .iter()
            .filter_map(|name| name.strip_prefix(prefix)?.chars().next())
            .collect();
        if next.is_empty() {
            globs.push(format!(".env.{prefix}?*"));
        } else {
            globs.push(format!(
                ".env.{prefix}[!{}]*",
                next.into_iter().collect::<String>()
            ));
        }
        if !ENV_TEMPLATES.contains(&prefix) {
            globs.push(format!(".env.{prefix}"));
        }
    }
    globs
}

/// The harness builder for one attempt at `plan`.
fn assemble(
    cfg: Option<&RuntimeConfig>,
    parts: &WorkerParts,
    plan: &sandbox::ShellPlan,
    harness_config: Option<HarnessConfig>,
    trusted: bool,
    role: Role,
) -> Result<adk_harness::HarnessAgentBuilder> {
    let root = parts.workspace.clone();
    // Held calls and read records are kept per project, the one the surface
    // lists and decides them in.
    let project = cfg.map_or_else(
        || crate::governance::trust::project_root(&root),
        |cfg| cfg.project_root.clone(),
    );
    // The file tools resolve relative paths against the workspace, so a held
    // call records it and runs only there.
    let directory = root.canonicalize().unwrap_or_else(|_| root.clone());
    // Zavora loads the project's instruction files itself, under folder trust;
    // the harness reads only `.adk/harness.toml`.
    let instructions = InstructionsConfig {
        project_files: Vec::new(),
        user_file: None,
        walk_up_to_git_root: false,
        nested_index: false,
        ..InstructionsConfig::default()
    };
    let default_mode = cfg.map_or(WorkMode::Ask, RuntimeConfig::default_mode);
    let shell = !matches!(plan, sandbox::ShellPlan::Off(_));
    // `bash` runs in the workspace root with a minimal environment: the
    // caller's variables, API keys included, are not passed on.
    let workspace = adk_devtools::Workspace::new(&root)
        .exclude_globs(secret_file_globs())
        .allow_bash(shell)
        .bash_timeout(parts.tool_timeout);
    let secret_guard = Arc::new(crate::guardrail::secrets::SecretGuard::for_config(
        cfg, None,
    ));
    let mut builder = HarnessAgent::builder(parts.name.clone())
        .description(parts.description.clone())
        .base_prompt(parts.prompt.clone())
        .model(parts.model.clone())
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
        .team_delegates(parts.delegates.clone())
        .add_operator_policy(Arc::new(sandbox::ProtectedPaths::new(&root)))
        .add_operator_policy(Arc::new(sandbox::GrepStart::new(&root)))
        // A held call's decision answers it in every mode.
        .add_operator_policy(Arc::new(held::DecidedCalls::new(&project, &directory)))
        // Held calls and decisions outlive the process (`zavora-cli approvals`).
        .approval_store(held::store_for(&project, &directory).unwrap_or_else(|| {
            Arc::new(adk_rust::InMemoryApprovalStore::new()) as Arc<dyn adk_rust::ApprovalStore>
        }))
        // The harness keeps one customisation, so everything Zavora changes on
        // the inner agent is here: tool results are screened for secrets after
        // every after-tool stage, before the model and the session see them.
        .customize_llm(move |builder| {
            builder
                .tool_execution_strategy(adk_rust::ToolExecutionStrategy::Auto)
                .tool_guardrails(crate::guardrail::secrets::guardrail_set(&secret_guard))
        });
    match plan {
        sandbox::ShellPlan::Sandbox { auto_allow } => {
            let config = sandbox::with_enforcer(
                sandbox::os_sandbox_config(cfg, &root),
                &root,
                parts.sandbox_enforcer.clone(),
            );
            // The restricted token leaves protected paths writable, so every
            // command already asks there.
            if !cfg!(windows)
                && config
                    .enforcer
                    .clone()
                    .or_else(|| sandbox::resolve_enforcer(None))
                    .is_some_and(|enforcer| !sandbox::guards_names(enforcer.as_ref()))
            {
                builder = builder.add_operator_policy(Arc::new(sandbox::UnguardedNames::new(
                    &root,
                    *auto_allow,
                    harness_mode(default_mode),
                )));
            }
            builder = builder
                .shell(adk_harness::ShellIsolation::OsSandbox(config))
                .fail_if_unavailable()
                .allow_unsandboxed_retry(
                    role == Role::Worker
                        && cfg.is_none_or(|cfg| cfg.sandbox.allow_unsandboxed_retry()),
                );
            if *auto_allow {
                builder = builder.auto_allow_sandboxed();
            }
        }
        sandbox::ShellPlan::Host => {}
        sandbox::ShellPlan::Off(_) => builder = builder.without_shell(),
    }
    // So does what each session read: an approved edit resumed in another
    // process runs on the read it was held after.
    if let Some(records) = held::read_records(&project, &directory) {
        builder = builder.read_records(records);
    }
    if let Some(turns) = parts.max_turns {
        builder = builder.max_iterations(turns.max(1));
    }
    for tool in &parts.tools {
        builder = builder.tool(tool.clone());
    }
    if let Some(cfg) = cfg {
        if let Some(policy) = agent_tool_policy(cfg) {
            builder = builder.add_operator_policy(policy);
        }
        if let Some(hooks) = hook_set(cfg, trusted) {
            builder = builder.hooks(hooks);
        }
    }
    // A trusted project's `.adk/harness.toml` may only tighten: a stricter
    // mode, the sandbox on, a narrower network allowlist.
    if let Some(config) = harness_config
        && shell
    {
        builder = builder.config(config);
    }
    // Held calls go to the surface's person through one prompter; standing
    // rules (configuration first, then grants) answer the harness's approvals.
    if let Some(cfg) = cfg {
        let rules = crate::tool_surface::effective_permission_rules(cfg);
        let policy = crate::governance::rules::PermissionPolicy::from_rules(&rules)
            .map(|policy| policy.with_workspace(&root))
            .unwrap_or_else(|error| {
                crate::governance::rules::PermissionPolicy::fail_closed(error.to_string())
            });
        let store: Arc<dyn adk_harness::StandingRuleStore> =
            Arc::new(rules::ZavoraRuleStore::for_config(cfg));
        // The harness matches a standing deny rule by one spelling; Zavora
        // matches it as it matches `always_deny`.
        // The harness matches an allow rule's path as written; Zavora also
        // matches the file the call reaches through links.
        builder = builder
            .add_operator_policy(Arc::new(rules::StandingDenials::new(store.clone(), &root)))
            .add_operator_policy(Arc::new(rules::StandingAllows::new(
                store.clone(),
                &root,
                harness_mode(default_mode),
                matches!(plan, sandbox::ShellPlan::Sandbox { .. }),
                matches!(plan, sandbox::ShellPlan::Sandbox { auto_allow: true }),
            )));
        let prompter = parts.prompter.clone().unwrap_or_else(|| {
            Arc::new(
                prompter::ZavoraPrompter::for_config(Arc::new(policy), cfg)
                    .with_session_rules(store.clone(), cfg)
                    .with_protected_paths(&root),
            )
        });
        builder = builder.prompter(prompter).standing_rules(store);
    }
    Ok(builder)
}

/// The harness tools agents below the root use in place of Zavora's own file
/// and shell tools.
pub const DELEGATE_TOOL_NAMES: &[&str] = &[
    "read_file",
    "glob",
    "grep",
    "write_file",
    "edit_file",
    "apply_patch",
    "bash",
    "shell_output",
    "shell_kill",
];

/// The file and shell tools of agents below the root, and the rules a team
/// runs under.
///
/// Specialists, configured subagents and team members are plain agents: a
/// harness agent runs only at the root of a runner. They get the harness's own
/// file and shell tools from this second harness, built from the same
/// configuration as the worker's: the workspace containment, the OS sandbox
/// (or no `bash` where none works), the read ledger, hooks and secret
/// redaction. Their `bash` never retries on the host.
///
/// Their calls are decided by the run's policy, under their own agent name:
///
/// | Below | Policy | Who answers a held call |
/// |---|---|---|
/// | The worker (specialists, subagents) | The worker's harness layer, carried into every delegated run | The worker's prompter |
/// | A team ([`DelegateHarness::govern`]) | This harness's layer, applied by the team's root | This harness's prompter: the card, or a refusal with nobody to ask |
///
/// The harness classes another agent's calls by their effect: reads run in
/// every mode; edits and commands ask in BUILD and AUTO and are refused in
/// PLAN and READ-ONLY.
pub struct DelegateHarness {
    harness: HarnessAgent,
}

impl DelegateHarness {
    /// The delegate tools for `cfg`'s session, rooted at `workspace`. `members`
    /// are agents a team's coordinator hands work to: calls to them are
    /// delegations, allowed in every mode, still asked about when the team's
    /// relationship requires it.
    ///
    /// # Errors
    ///
    /// Returns an error when the harness refuses the configuration, as for the
    /// worker.
    pub fn build(
        cfg: Option<&RuntimeConfig>,
        workspace: PathBuf,
        tool_timeout: Duration,
        members: Vec<String>,
    ) -> Result<Self> {
        let harness = build_harness_for(
            cfg,
            WorkerParts {
                workspace,
                name: "zavora-delegates".to_string(),
                description: "File and shell tools for Zavora's delegated agents".to_string(),
                prompt: String::new(),
                // Only the tools and the layer are used; no model runs here.
                model: Arc::new(adk_rust::model::ScriptedLlm::new(
                    "delegates-run-no-model",
                    Vec::<adk_rust::model::ScriptedResponse>::new(),
                )),
                tools: Vec::new(),
                delegates: members,
                tool_timeout,
                max_turns: None,
                prompter: None,
                sandbox_enforcer: None,
                reviewer_model: None,
            },
            Role::Delegates,
        )?;
        Ok(Self { harness })
    }

    /// The harness's file and shell tools ([`DELEGATE_TOOL_NAMES`]) this
    /// configuration offers: no `bash` where the shell is off.
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.harness
            .runtime()
            .toolset()
            .all_tools()
            .into_iter()
            .filter(|tool| DELEGATE_TOOL_NAMES.contains(&tool.name()))
            .collect()
    }

    /// `root` (a compiled team) as the root agent of a runner under this
    /// harness's layer: every call its members make passes `authorize_tool_call`
    /// under the permission rules, protected paths, the session's mode and the
    /// kill switch, and a held call goes to this harness's prompter, or is held
    /// when the run is marked to hold.
    pub fn govern(&self, root: Arc<dyn Agent>) -> Arc<dyn Agent> {
        Arc::new(GovernedWorker {
            inner: self.harness.governed_root(root),
            handler: self.harness.runtime().confirmation_handler().cloned(),
            reviewer: None,
        })
    }
}

/// Patterns as an agent's `allow_tools`/`deny_tools` wrote them, plus the
/// harness names of the tools they name by Zavora's old names, so a list that
/// says `fs_read` still covers `read_file`.
pub fn with_harness_names(patterns: &[String]) -> Vec<String> {
    let mut expanded = patterns.to_vec();
    for pattern in patterns {
        for harness in harness_tools_matching(pattern.trim()) {
            if !expanded.iter().any(|known| known == harness) {
                expanded.push(harness.to_string());
            }
        }
    }
    expanded
}

/// Zavora's old tool names in `cfg`, as configuration names them.
pub fn legacy_names_in(cfg: &RuntimeConfig) -> Vec<&'static str> {
    let rules = &cfg.permission_rules;
    let patterns = rules
        .always_allow
        .iter()
        .chain(&rules.always_deny)
        .chain(&rules.always_ask)
        .map(|pattern| pattern.0.as_str())
        .chain(cfg.approve_tool.iter().map(String::as_str))
        .chain(cfg.require_confirm_tool.iter().map(String::as_str))
        .chain(cfg.agent_allow_tools.iter().map(String::as_str))
        .chain(cfg.agent_deny_tools.iter().map(String::as_str))
        .chain(
            cfg.hooks
                .values()
                .flatten()
                .filter_map(|hook| hook.matcher.as_deref()),
        )
        .collect::<Vec<_>>();
    TOOL_RENAMES
        .iter()
        .map(|(legacy, _)| *legacy)
        .filter(|legacy| {
            patterns.iter().any(|pattern| {
                let tool = crate::governance::rules::split_pattern(pattern.trim()).0;
                tool == *legacy
            })
        })
        .collect()
}

/// One note per process when configuration uses Zavora's old tool names.
fn warn_legacy_names(cfg: &RuntimeConfig) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let legacy = legacy_names_in(cfg);
    if legacy.is_empty() {
        return;
    }
    WARNED.call_once(|| {
        let renamed = legacy
            .iter()
            .map(|name| {
                let new = TOOL_RENAMES
                    .iter()
                    .find(|(old, _)| old == name)
                    .map_or(*name, |(_, new)| *new);
                format!("{name} → {new}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        tracing::warn!(%renamed, "configuration uses old tool names");
        eprintln!(
            "note: your configuration names tools by their old names ({renamed}). Both names \
             work; the old ones are deprecated and will stop working in Zavora 3.0. See \
             docs/GOVERNED_CORE.md#tool-names."
        );
    });
}

/// The harness agent with its prompting handler and, when turned on, the
/// approval reviewer installed on every run.
///
/// Zavora's surfaces build the run config before the worker, so the run
/// config carries Zavora's own approval handler; the worker replaces it with
/// the harness's, which applies standing rules and asks the prompter.
struct GovernedWorker {
    inner: Arc<dyn Agent>,
    handler: Option<Arc<dyn adk_rust::ToolConfirmationHandler>>,
    reviewer: Option<Arc<reviewer::ApprovalReviewer>>,
}

#[adk_rust::async_trait]
impl Agent for GovernedWorker {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        self.inner.sub_agents()
    }

    fn topology(&self) -> Option<adk_rust::AgentTopology> {
        self.inner.topology()
    }

    fn capabilities(&self) -> adk_rust::AgentCapabilities {
        self.inner.capabilities()
    }

    fn supports_agent_transfer(&self) -> bool {
        self.inner.supports_agent_transfer()
    }

    fn transfer_targets_for(&self, agent_name: &str) -> Option<Vec<String>> {
        self.inner.transfer_targets_for(agent_name)
    }

    fn configure_run(&self, agent_name: &str, config: &mut adk_rust::RunConfig) {
        // The run's own policy (permission rules under the names the model
        // calls), before the harness composes its own layer with it: the
        // reviewer leaves every call that policy holds to the person.
        let run_policy = config
            .tool_policy
            .clone()
            .filter(|policy| !adk_harness::has_harness_layer(policy.as_ref()));
        self.inner.configure_run(agent_name, config);
        if let Some(reviewer) = &self.reviewer
            && config.tool_reviewer.is_none()
        {
            config.tool_reviewer = Some(Arc::new(reviewer.for_run(run_policy)));
        }
        // A run marked to hold calls has nobody to ask: with no handler the
        // governed path records the call as pending and the run stops. The mark
        // is the run's own, so one process can serve runs that hold and runs
        // that ask side by side.
        if let Some(handler) = &self.handler {
            config.tool_confirmation_handler = if held::holds(config) {
                None
            } else {
                Some(handler.clone())
            };
        }
    }

    async fn close(&self) {
        self.inner.close().await;
    }

    async fn prewarm(&self) -> adk_rust::Result<()> {
        self.inner.prewarm().await
    }

    async fn screen_user_input(
        &self,
        content: &adk_rust::Content,
    ) -> adk_rust::Result<Option<adk_rust::Content>> {
        self.inner.screen_user_input(content).await
    }

    async fn run(
        &self,
        ctx: Arc<dyn adk_rust::InvocationContext>,
    ) -> adk_rust::Result<adk_rust::EventStream> {
        self.inner.run(ctx).await
    }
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
