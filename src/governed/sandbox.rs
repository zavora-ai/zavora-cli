//! The governed worker's shell: ADK-Rust's harness `bash` in the OS sandbox.
//!
//! | Situation | `bash` |
//! |---|---|
//! | An enforcer works (Seatbelt, bubblewrap, Windows restricted token) | Runs in the sandbox: the workspace writable, Zavora's and the harness's protected paths read-only, no network unless allowed |
//! | No enforcer works | Not offered (fail closed); `--no-sandbox` or `[sandbox] enabled = false` runs it on the host instead, every command asking |
//! | A permission rule denies `bash` outright | Not offered |
//!
//! Zavora's protected paths are also guarded on the tool path:
//! [`ProtectedPaths`] refuses edits to Zavora's own stores and asks before an
//! edit to a project's agent, MCP and plugin configuration.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use adk_harness::OsSandboxConfig;
use adk_rust::{PolicyDecision, ToolPolicyRequest};
use serde_json::Value;

use crate::config::RuntimeConfig;

/// How the worker's shell is set up for one build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellPlan {
    /// The OS sandbox; `auto_allow` runs sandboxed commands unasked in BUILD.
    Sandbox { auto_allow: bool },
    /// The host, by the person's explicit choice.
    Host,
    /// No `bash`, and why.
    Off(String),
}

/// Paths inside a workspace where a planted file becomes configuration that
/// runs next time: kept read-only inside the sandbox, and asked about on edit.
pub const PROJECT_PROTECTED: &[&str] = &[".zavora", ".agents", ".mcp.json", ".adk"];

/// Zavora's own stores under the home directory: never edited by a tool.
const HOME_STORES: &[&str] = &[".zavora"];

/// The sandbox for `cfg` rooted at `root`.
pub fn os_sandbox_config(cfg: Option<&RuntimeConfig>, root: &Path) -> OsSandboxConfig {
    let settings = cfg.map(|cfg| cfg.sandbox.clone()).unwrap_or_default();
    let mut extra_read = PROJECT_PROTECTED
        .iter()
        .map(|name| root.join(name))
        .filter(|path| path.exists())
        .collect::<Vec<_>>();
    // Workspace hooks run inside the sandbox through `zavora-cli hook-shim`.
    if let Ok(exe) = std::env::current_exe() {
        extra_read.push(exe);
    }
    extra_read.extend(settings.extra_read.iter().map(|path| absolute(root, path)));
    let egress = (!settings.allow.is_empty())
        .then(|| adk_rust::egress::EgressPolicy::allowlist(settings.allow.iter()))
        .and_then(|policy| match policy {
            Ok(policy) => Some(policy),
            Err(error) => {
                tracing::warn!(%error, "sandbox.allow ignored: a rule does not parse");
                None
            }
        });
    OsSandboxConfig {
        network: settings.network(),
        extra_read,
        extra_write: settings
            .extra_write
            .iter()
            .map(|path| absolute(root, path))
            .collect(),
        egress,
        ..OsSandboxConfig::default()
    }
}

fn absolute(root: &Path, path: &str) -> PathBuf {
    let expanded = match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map_or_else(
            || PathBuf::from(path),
            |home| PathBuf::from(home).join(rest),
        ),
        None => PathBuf::from(path),
    };
    if expanded.is_absolute() {
        expanded
    } else {
        root.join(expanded)
    }
}

/// The shell plan before any build: what the configuration asks for.
pub fn initial_plan(cfg: Option<&RuntimeConfig>) -> ShellPlan {
    let Some(cfg) = cfg else {
        return ShellPlan::Sandbox { auto_allow: false };
    };
    let rules = &cfg.permission_rules;
    if rules.denies_tool(crate::tools::EXECUTE_BASH_TOOL_NAME) || rules.denies_tool("bash") {
        return ShellPlan::Off("a permission rule denies bash".to_string());
    }
    if !cfg.sandbox.enabled() {
        return ShellPlan::Host;
    }
    // The restricted-token enforcer leaves protected paths writable, so the
    // harness refuses to run its commands unasked there.
    ShellPlan::Sandbox {
        auto_allow: cfg.sandbox.auto_allow() && !cfg!(windows),
    }
}

static LAST_STATUS: Mutex<Option<String>> = Mutex::new(None);

/// Records what the last worker build got, for `/sandbox` and `/status`.
pub fn record_status(status: String) {
    *LAST_STATUS
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(status);
}

/// What the last worker build got, if a worker was built.
pub fn last_status() -> Option<String> {
    LAST_STATUS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// Whether this machine's OS sandbox works, and its name: `Ok("seatbelt")`.
pub fn enforcer_status() -> Result<String, String> {
    adk_sandbox::sandbox::get_enforcer()
        .map(|enforcer| enforcer.name().to_string())
        .map_err(|error| error.to_string())
}

/// How to get a working sandbox on this operating system, for a machine
/// where none works.
pub fn unavailable_hint() -> &'static str {
    if cfg!(target_os = "linux") {
        "Install bubblewrap (`sudo apt install bubblewrap` or `sudo dnf install bubblewrap`); \
         on Ubuntu 24.04 also allow unprivileged user namespaces \
         (`sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0`). Or start with \
         --no-sandbox to run commands on the host, each asking. See docs/SANDBOX.md."
    } else if cfg!(windows) {
        "Install Git for Windows and put its `bin` folder (with `sh`) on PATH, or start with \
         --no-sandbox to run commands on the host, each asking. See docs/SANDBOX.md."
    } else {
        "macOS ships `sandbox-exec`; check that `/usr/bin/sandbox-exec` runs, or start with \
         --no-sandbox to run commands on the host, each asking. See docs/SANDBOX.md."
    }
}

/// What the first-run wizard says about how Zavora asks before it acts, for
/// this machine's sandbox.
pub fn first_run_note() -> String {
    let shell = match enforcer_status() {
        Ok(name) if cfg!(windows) => format!(
            "Commands run under a {name} restricted token, which does not confine reads or the \
             network, so every command asks."
        ),
        Ok(name) if name == "seatbelt" => format!(
            "Commands run in the OS sandbox ({name}) without asking: the workspace is \
             writable, the network is off, and your other files are out of reach."
        ),
        Ok(name) => format!(
            "Commands run in the OS sandbox ({name}): the workspace is writable and the \
             network is off. They ask in BUILD until a project's protected paths exist; \
             `/sandbox` says how to stop that."
        ),
        Err(_) => format!(
            "No OS sandbox works on this machine, so the assistant has no shell until you \
             install one. {}",
            unavailable_hint()
        ),
    };
    [
        "How Zavora asks before it acts:".to_string(),
        "  - Sessions start in BUILD: reads run, edits ask. Shift+Tab or /mode switches to \
         PLAN, AUTO or READ-ONLY."
            .to_string(),
        format!("  - {shell}"),
        "  - A cloned project's configuration, hooks, agents and MCP servers load only after \
         you trust the folder."
            .to_string(),
        "  - `zavora-cli doctor` shows the sandbox and folder trust; \
         docs/SAFETY_CHANGES_2.2.md has the details."
            .to_string(),
    ]
    .join("\n")
}

/// `/sandbox`, and the sandbox lines of `/status` and `doctor`.
pub fn describe(cfg: &RuntimeConfig) -> String {
    let mut lines = Vec::new();
    lines.push(match enforcer_status() {
        Ok(name) if cfg!(windows) => format!(
            "enforcer: {name} (partial: protected paths writable, reads and network not \
             confined, so every command asks)"
        ),
        Ok(name) => format!("enforcer: {name}"),
        Err(reason) if cfg.sandbox.enabled() => format!(
            "enforcer: unavailable ({reason}), so the worker has no bash tool. {}",
            unavailable_hint()
        ),
        Err(reason) => format!("enforcer: unavailable ({reason})"),
    });
    if let Some(status) = last_status() {
        lines.push(format!("this session: {status}"));
    }
    lines.extend(cfg.sandbox.describe());
    // bubblewrap cannot keep a command from creating a protected path that
    // does not exist yet, so the harness asks before sandboxed commands then.
    if cfg.sandbox.auto_allow()
        && matches!(enforcer_status(), Ok(name) if name != "seatbelt")
        && let Ok(root) = std::env::current_dir()
        && !missing_protected_names(&root).is_empty()
    {
        lines.push(format!(
            "sandboxed commands in BUILD ask here: {}",
            unasked_advice(&root)
        ));
    }
    lines.push(format!(
        "protected: {} (read-only in the sandbox; edits ask), ~/.zavora (never edited by a tool)",
        PROJECT_PROTECTED.join(", ")
    ));
    lines.join("\n")
}

/// The root-level protected paths of `root` that do not exist or are
/// symbolic links: on bubblewrap a sandboxed command could create or replace
/// them, so sandboxed commands ask while any is missing.
pub fn missing_protected_names(root: &Path) -> Vec<&'static str> {
    adk_harness::SANDBOX_PROTECTED_PATHS
        .iter()
        .copied()
        .filter(|name| {
            std::fs::symlink_metadata(root.join(name))
                .map_or(true, |metadata| metadata.file_type().is_symlink())
        })
        .collect()
}

/// Whether a protected name is a file (`AGENTS.md`, `.envrc`) rather than a
/// directory (`.skills`).
fn names_a_file(name: &str) -> bool {
    name == ".envrc" || name.ends_with(".md") || name.ends_with(".yml") || name.ends_with(".yaml")
}

/// Why sandboxed commands ask in `root`, and how to stop it.
pub fn unasked_advice(root: &Path) -> String {
    let missing = missing_protected_names(root);
    if missing.is_empty() {
        return "the sandbox cannot prove it keeps the protected paths read-only here; \
                approve commands, or remember them with `A` or `/permissions allow \
                bash:PREFIX*`"
            .to_string();
    }
    let (files, dirs): (Vec<&str>, Vec<&str>) = missing.iter().partition(|name| names_a_file(name));
    let mut create = Vec::new();
    if !dirs.is_empty() {
        create.push(format!("mkdir -p {}", dirs.join(" ")));
    }
    if !files.is_empty() {
        create.push(format!("touch {}", files.join(" ")));
    }
    format!(
        "bubblewrap cannot stop a command creating these protected paths, which do not exist \
         in this workspace: {}. To run sandboxed commands without asking, create them once \
         (`{}`), or remember the commands you trust with `A` or `/permissions allow \
         bash:PREFIX*`",
        missing.join(", "),
        create.join(" && ")
    )
}

/// Refuses edits to Zavora's own stores and asks before an edit to a
/// project's agent, MCP and plugin configuration. An operator policy: no
/// standing rule, mode or project configuration lifts it.
#[derive(Debug, Clone)]
pub struct ProtectedPaths {
    root: PathBuf,
    home: Option<PathBuf>,
}

impl ProtectedPaths {
    /// The policy for a workspace rooted at `root`.
    pub fn new(root: &Path) -> Self {
        Self {
            root: normalize(root),
            home: std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| normalize(Path::new(&home))),
        }
    }

    /// The decision for an edit of `path`.
    pub fn decide_path(&self, path: &str) -> PolicyDecision {
        let target = normalize(&absolute(&self.root, path));
        if let Some(home) = &self.home
            && HOME_STORES
                .iter()
                .any(|store| target.starts_with(home.join(store)))
        {
            return PolicyDecision::deny(format!(
                "'{path}' is in Zavora's own configuration and stores (~/.zavora), which no \
                 tool edits; change them yourself or with zavora-cli commands"
            ));
        }
        // The search index `zavora-cli rag ingest` writes; the model only reads
        // it, through `rag_search`.
        if target.starts_with(self.root.join(".zavora").join("rag")) {
            return PolicyDecision::deny(format!(
                "'{path}' is the search index; `zavora-cli rag ingest` writes it, no tool does"
            ));
        }
        if PROJECT_PROTECTED
            .iter()
            .any(|name| target.starts_with(self.root.join(name)))
        {
            return PolicyDecision::require_approval(format!(
                "'{path}' is project configuration Zavora runs from (agents, hooks, MCP \
                 servers, plugins); every edit asks"
            ));
        }
        PolicyDecision::Allow
    }
}

/// The paths an edit call writes.
pub fn edit_paths(tool: &str, args: &Value) -> Vec<String> {
    match tool {
        "write_file" | "edit_file" | "fs_write" => args
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string)
            .into_iter()
            .collect(),
        "file_edit" => args
            .get("file_path")
            .and_then(Value::as_str)
            .map(str::to_string)
            .into_iter()
            .collect(),
        "apply_patch" => args
            .get("patch")
            .and_then(Value::as_str)
            .map(|patch| {
                patch
                    .lines()
                    .filter_map(|line| {
                        [
                            "*** Add File: ",
                            "*** Update File: ",
                            "*** Delete File: ",
                            "*** Move to: ",
                        ]
                        .iter()
                        .find_map(|marker| line.strip_prefix(marker))
                    })
                    .map(|path| path.trim().to_string())
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

#[adk_rust::async_trait]
impl adk_rust::ToolPolicy for ProtectedPaths {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        edit_paths(&request.tool_name, &request.args)
            .iter()
            .map(|path| self.decide_path(path))
            .fold(PolicyDecision::Allow, PolicyDecision::stricter)
    }

    fn policy_ref(&self) -> Option<String> {
        Some("zavora-protected-paths".to_string())
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A sandbox enforcer that never works, for proving the fail-closed path.
#[cfg(test)]
pub(crate) struct UnavailableEnforcer;

#[cfg(test)]
impl adk_sandbox::sandbox::SandboxEnforcer for UnavailableEnforcer {
    fn name(&self) -> &str {
        "unavailable"
    }

    fn probe(&self) -> Result<(), adk_sandbox::error::SandboxError> {
        Err(adk_sandbox::error::SandboxError::EnforcerUnavailable {
            enforcer: "unavailable".to_string(),
            message: "test enforcer".to_string(),
        })
    }

    fn network_support(&self) -> adk_sandbox::sandbox::NetworkSupport {
        adk_sandbox::sandbox::NetworkSupport::NONE
    }

    fn wrap_command(
        &self,
        _program: &std::ffi::OsStr,
        _args: &[std::ffi::OsString],
        _policy: &adk_sandbox::sandbox::SandboxPolicy,
    ) -> Result<adk_sandbox::sandbox::WrappedCommand, adk_sandbox::error::SandboxError> {
        Err(adk_sandbox::error::SandboxError::EnforcerUnavailable {
            enforcer: "unavailable".to_string(),
            message: "test enforcer".to_string(),
        })
    }
}

/// The enforcer a build uses: the machine's, or a test's.
pub(crate) fn with_enforcer(
    mut config: OsSandboxConfig,
    enforcer: Option<Arc<dyn adk_sandbox::sandbox::SandboxEnforcer>>,
) -> OsSandboxConfig {
    if enforcer.is_some() {
        config.enforcer = enforcer;
    }
    config
}
