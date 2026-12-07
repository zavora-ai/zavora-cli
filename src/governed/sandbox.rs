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
use adk_sandbox::sandbox::SandboxEnforcer;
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

/// Names where a planted file becomes configuration, skills, agents or
/// instructions Zavora loads next time in a trusted folder: asked about on
/// edit at any depth of the workspace, and read-only inside the sandbox at
/// the root whether or not they exist, and below it where they exist
/// ([`nested_protected`]). The harness guards its own list
/// ([`adk_harness::SANDBOX_PROTECTED_PATHS`]) alongside these.
pub const PROJECT_PROTECTED: &[&str] = &[
    ".zavora",
    ".agents",
    ".mcp.json",
    ".adk",
    ".opencode",
    ".gemini",
    ".grok",
    ".kiro",
    "GEMINI.md",
    "AGENTS.override.md",
    "CLAUDE.local.md",
];

/// Every root-level protected name: the harness's, then Zavora's.
pub fn protected_names() -> Vec<&'static str> {
    let mut names = adk_harness::SANDBOX_PROTECTED_PATHS.to_vec();
    for name in PROJECT_PROTECTED {
        if !names.contains(name) {
            names.push(name);
        }
    }
    names
}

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
    extra_read.extend(nested_protected(root));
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

pub(crate) fn absolute(root: &Path, path: &str) -> PathBuf {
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

/// How deep below the root, how many entries, and past which directories
/// [`nested_protected`] looks: the harness's bounds for its own names.
const NESTED_DEPTH: usize = 4;
const NESTED_VISIT_LIMIT: usize = 20_000;
const NESTED_SKIP: &[&str] = &["target", "node_modules", ".git"];

/// The [`PROJECT_PROTECTED`] names that exist in the directories below
/// `root`, down to [`NESTED_DEPTH`] levels: a run started in one of those
/// directories loads them, so the sandbox keeps them read-only as it keeps
/// the root's. Symbolic links are neither followed nor returned.
pub fn nested_protected(root: &Path) -> Vec<PathBuf> {
    let protected: Vec<PathBuf> = PROJECT_PROTECTED
        .iter()
        .map(|name| fold(Path::new(name)))
        .collect();
    let mut found = Vec::new();
    let mut visited = 0;
    let mut directories = vec![(root.to_path_buf(), 0)];
    while let Some((directory, depth)) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > NESTED_VISIT_LIMIT {
                return found;
            }
            let name = entry.file_name();
            // A link could lead the read-only grant out of the workspace.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if protected.contains(&fold(Path::new(&name))) {
                if depth > 0 {
                    found.push(entry.path());
                }
            } else if kind.is_dir()
                && depth < NESTED_DEPTH
                && !NESTED_SKIP.iter().any(|skip| name == *skip)
            {
                directories.push((entry.path(), depth + 1));
            }
        }
    }
    found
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
    protected_names()
        .into_iter()
        .filter(|name| {
            std::fs::symlink_metadata(root.join(name))
                .map_or(true, |metadata| metadata.file_type().is_symlink())
        })
        .collect()
}

/// Whether a protected name is a file (`AGENTS.md`, `.envrc`, `.mcp.json`)
/// rather than a directory (`.skills`).
fn names_a_file(name: &str) -> bool {
    name == ".envrc"
        || [".md", ".yml", ".yaml", ".json"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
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
    // An empty `.mcp.json` is not valid JSON to the tools that read it.
    let (json, files): (Vec<&str>, Vec<&str>) =
        files.into_iter().partition(|name| name.ends_with(".json"));
    let mut create = Vec::new();
    if !dirs.is_empty() {
        create.push(format!("mkdir -p {}", dirs.join(" ")));
    }
    if !files.is_empty() {
        create.push(format!("touch {}", files.join(" ")));
    }
    for name in json {
        create.push(format!("echo '{{\"mcpServers\": {{}}}}' > {name}"));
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
/// project's agent, MCP and plugin configuration, at the workspace root and
/// in every directory below it, since Zavora reads it from the directory it
/// starts in. An operator policy: no standing rule, mode or project
/// configuration lifts it.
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

    /// The workspace root the policy protects.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The decision for an edit of `path`.
    ///
    /// Names compare without case, because `.Agents` is `.agents` on a
    /// case-insensitive volume, and a path is also judged by where its
    /// symlinks lead. A path starting `~/` is judged both as the file tools
    /// resolve it, inside the workspace (they do not expand `~`), and as the
    /// home directory's: `~/../.mcp.json` is the workspace's `.mcp.json` to a
    /// file tool.
    pub fn decide_path(&self, path: &str) -> PolicyDecision {
        let as_written = self.decide_target(path, normalize(&self.root.join(path)));
        if path.starts_with("~/") {
            return as_written
                .stricter(self.decide_target(path, normalize(&absolute(&self.root, path))));
        }
        as_written
    }

    /// The decision for an edit of `path`, which names `lexical`.
    fn decide_target(&self, path: &str, lexical: PathBuf) -> PolicyDecision {
        let targets = [fold(&resolve(&lexical)), fold(&lexical)];
        let roots = [fold(&resolve(&self.root)), fold(&self.root)];
        let under = |bases: &[PathBuf], name: &Path| {
            bases.iter().any(|base| {
                let base = base.join(fold(name));
                targets.iter().any(|target| target.starts_with(&base))
            })
        };
        if let Some(home) = &self.home {
            let homes = [fold(&resolve(home)), fold(home)];
            if HOME_STORES
                .iter()
                .any(|store| under(&homes, Path::new(store)))
            {
                return PolicyDecision::deny(format!(
                    "'{path}' is in Zavora's own configuration and stores (~/.zavora), which no \
                     tool edits; change them yourself or with zavora-cli commands"
                ));
            }
        }
        // Zavora reads these names from the directory it starts in, so a
        // subdirectory's are configuration for a run started there.
        let inside: Vec<Vec<PathBuf>> = targets
            .iter()
            .flat_map(|target| roots.iter().map(move |root| (target, root)))
            .filter_map(|(target, root)| target.strip_prefix(root).ok())
            .map(|inside| {
                inside
                    .components()
                    .map(|name| PathBuf::from(name.as_os_str()))
                    .collect()
            })
            .collect();
        let named = |name: &str| fold(Path::new(name));
        // The search index `zavora-cli rag ingest` writes; the model only reads
        // it, through `rag_search`.
        if inside.iter().any(|names| {
            names
                .windows(2)
                .any(|pair| pair[0] == named(".zavora") && pair[1] == named("rag"))
        }) {
            return PolicyDecision::deny(format!(
                "'{path}' is the search index; `zavora-cli rag ingest` writes it, no tool does"
            ));
        }
        if inside.iter().any(|names| {
            names.iter().any(|name| {
                PROJECT_PROTECTED
                    .iter()
                    .any(|protected| *name == named(protected))
            })
        }) {
            return PolicyDecision::require_approval(format!(
                "'{path}' is project configuration Zavora runs from (instructions, skills, \
                 agents, hooks, MCP servers, plugins); every edit asks"
            ));
        }
        // The harness matches its own names (`AGENTS.md`, `.skills/`) by
        // lowercasing, which misses what only case folding finds.
        if targets.iter().zip(&roots).any(|(target, root)| {
            target.strip_prefix(root).is_ok_and(|inside| {
                adk_harness::approvals::matcher::is_protected_target(
                    &self.root,
                    &inside.to_string_lossy(),
                )
            })
        }) && !adk_harness::approvals::matcher::is_protected_target(&self.root, path)
        {
            return PolicyDecision::require_approval(format!(
                "'{path}' names project configuration the harness protects, spelled in another \
                 case; every edit asks"
            ));
        }
        PolicyDecision::Allow
    }
}

/// `path` with every name case-folded the Unicode way (compatibility
/// caseless matching), so `.agent\u{17f}` is `.agents` as it is to APFS;
/// lowercasing alone leaves the long s.
pub(crate) fn fold(path: &Path) -> PathBuf {
    use unicode_normalization::UnicodeNormalization;
    let fold_name = |name: &str| {
        let folded = caseless::default_case_fold_str(&name.nfd().collect::<String>());
        let folded = caseless::default_case_fold_str(&folded.nfkc().collect::<String>());
        folded.nfkc().collect::<String>()
    };
    path.components()
        .map(|component| match component {
            Component::Normal(name) => fold_name(&name.to_string_lossy()).into(),
            other => other.as_os_str().to_os_string(),
        })
        .collect()
}

/// `path` with the symlinks of its longest existing ancestor followed, and
/// a link to a file that does not exist yet followed to that file, which a
/// write creates.
pub(crate) fn resolve(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path.to_path_buf();
    let mut links = 0;
    loop {
        if let Ok(real) = existing.canonicalize() {
            return rest.iter().rev().fold(real, |real, name| real.join(name));
        }
        if links < 40
            && let Ok(target) = std::fs::read_link(&existing)
        {
            links += 1;
            let parent = existing.parent().map(Path::to_path_buf).unwrap_or_default();
            existing = normalize(&parent.join(target));
            continue;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The paths an edit call writes, read from its arguments as the tool reads
/// them: `path` for `write_file` and `edit_file`, and for `apply_patch` every
/// path adk-devtools' patch parser, the one the tool runs, reads from the
/// patch, a move's source and destination included. A header indented by any
/// whitespace is a header to that parser, so it is one here. Empty for a patch
/// that does not parse, which the tool refuses and [`ProtectedPaths`] refuses
/// first ([`unreadable_patch`]).
pub fn edit_paths(tool: &str, args: &Value) -> Vec<String> {
    match tool {
        "write_file" | "edit_file" => args
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string)
            .into_iter()
            .collect(),
        "apply_patch" => args
            .get("patch")
            .and_then(Value::as_str)
            .and_then(|patch| adk_devtools::patch::parse_patch(patch).ok())
            .map(|patch| patch.paths().into_iter().map(str::to_string).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Why the files an `apply_patch` call changes cannot be read from it: it has
/// no patch, or adk-devtools' parser refuses the patch. `None` for a readable
/// patch and for every other tool.
pub fn unreadable_patch(tool: &str, args: &Value) -> Option<String> {
    if tool != "apply_patch" {
        return None;
    }
    match args.get("patch").and_then(Value::as_str) {
        Some(patch) => adk_devtools::patch::parse_patch(patch)
            .err()
            .map(|error| error.0),
        None => Some("the call has no patch".to_string()),
    }
}

/// Where `path`, as a file tool's argument, lands from `directory`: the
/// lexical path, and where its symlinks lead when that differs.
pub fn acted_on(directory: &Path, path: &str) -> String {
    let lexical = normalize(&directory.join(path));
    let real = resolve(&lexical);
    // Resolving also rewrites the directory itself (`/tmp` to `/private/tmp`,
    // a drive and `\\?\` prefix on Windows), which is no link in `path`.
    if real == lexical || real == normalize(&resolve(directory).join(path)) {
        lexical.display().to_string()
    } else {
        format!("{} (a link to {})", lexical.display(), real.display())
    }
}

#[adk_rust::async_trait]
impl adk_rust::ToolPolicy for ProtectedPaths {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        // The tool parses the patch with the same parser and refuses what it
        // cannot parse, so nothing is lost by refusing it here, and no path of
        // it goes unjudged.
        if let Some(error) = unreadable_patch(&request.tool_name, &request.args) {
            return PolicyDecision::deny(format!(
                "the patch does not parse ({error}), so the files it changes cannot be read; \
                 nothing was applied. Correct the patch and call apply_patch again"
            ));
        }
        edit_paths(&request.tool_name, &request.args)
            .iter()
            .map(|path| self.decide_path(path))
            .fold(PolicyDecision::Allow, PolicyDecision::stricter)
    }

    fn policy_ref(&self) -> Option<String> {
        Some("zavora-protected-paths".to_string())
    }
}

/// An absolute `path` without `.` and `..` components, as the file tools
/// read it.
pub(crate) fn normalize(path: &Path) -> PathBuf {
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

/// The enforcer a build uses: a test's, else the machine's when one works.
pub(crate) fn resolve_enforcer(
    enforcer: Option<Arc<dyn SandboxEnforcer>>,
) -> Option<Arc<dyn SandboxEnforcer>> {
    enforcer.or_else(|| adk_sandbox::sandbox::get_enforcer().ok().map(Arc::from))
}

/// Whether `enforcer` refuses writes to a protected path by its name, so a
/// command cannot create one that does not exist: Seatbelt rules name paths;
/// bubblewrap and the restricted token act only on paths that exist.
pub(crate) fn guards_names(enforcer: &dyn SandboxEnforcer) -> bool {
    enforcer.name() == SEATBELT
}

const SEATBELT: &str = "seatbelt";

/// The sandbox for `config` rooted at `root` with `enforcer` (a test's, else
/// the machine's): on Seatbelt every Zavora protected path is refused by name.
pub(crate) fn with_enforcer(
    mut config: OsSandboxConfig,
    root: &Path,
    enforcer: Option<Arc<dyn SandboxEnforcer>>,
) -> OsSandboxConfig {
    match resolve_enforcer(enforcer.clone()) {
        Some(resolved) if guards_names(resolved.as_ref()) => {
            // Seatbelt matches resolved paths, and a name that does not exist
            // resolves to itself under the resolved root.
            let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            config.enforcer = Some(Arc::new(NameGuard {
                inner: resolved,
                guarded: PROJECT_PROTECTED
                    .iter()
                    .map(|name| root.join(name))
                    .collect(),
                nested: protected_names_regex(&root),
            }));
        }
        // The harness resolves the machine's enforcer itself, and on Windows
        // picks the restricted token only when none is named.
        _ => {
            if enforcer.is_some() {
                config.enforcer = enforcer;
            }
        }
    }
    config
}

/// Seatbelt with writes refused to each of `guarded` by name, whether or not
/// it exists: a sandboxed command cannot create `.agents/` or `.mcp.json` and
/// so plant configuration a trusted folder loads. The harness adds the same
/// rules for its own protected names; Seatbelt applies the last rule that
/// matches, so the rules end the profile.
struct NameGuard {
    inner: Arc<dyn SandboxEnforcer>,
    guarded: Vec<PathBuf>,
    /// The same names in every directory below the root, in any case
    /// ([`protected_names_regex`]).
    nested: Option<String>,
}

/// A Seatbelt regular expression matching every [`PROJECT_PROTECTED`] name in
/// `root` or any directory below it, in any case APFS treats as the same
/// name (`.ZAVORA`, `.agent\u{17f}`). `None` when `root` holds a character a
/// Seatbelt regex literal cannot carry.
fn protected_names_regex(root: &Path) -> Option<String> {
    let root = root.to_str()?;
    if root.chars().any(|c| c == '"' || c.is_control()) {
        return None;
    }
    let escape = |c: char| {
        if ".[]*^$()+?{}|\\".contains(c) {
            format!("\\{c}")
        } else {
            c.to_string()
        }
    };
    let name = |name: &str| {
        name.chars()
            .map(|c| match c.to_ascii_lowercase() {
                's' => "(s|S|\u{17f})".to_string(),
                'k' => "(k|K|\u{212a})".to_string(),
                lower if lower.is_ascii_alphabetic() => {
                    format!("[{lower}{}]", lower.to_ascii_uppercase())
                }
                _ => escape(c),
            })
            .collect::<String>()
    };
    let names = PROJECT_PROTECTED
        .iter()
        .map(|protected| name(protected))
        .collect::<Vec<_>>()
        .join("|");
    let root = root.chars().map(escape).collect::<String>();
    Some(format!("^{root}/(.+/)?({names})(/|$)"))
}

impl SandboxEnforcer for NameGuard {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn probe(&self) -> Result<(), adk_sandbox::error::SandboxError> {
        self.inner.probe()
    }

    fn network_support(&self) -> adk_sandbox::sandbox::NetworkSupport {
        self.inner.network_support()
    }

    fn proxy_listener(&self) -> adk_sandbox::sandbox::ProxyListener {
        self.inner.proxy_listener()
    }

    fn wrap_command(
        &self,
        program: &std::ffi::OsStr,
        args: &[std::ffi::OsString],
        policy: &adk_sandbox::sandbox::SandboxPolicy,
    ) -> Result<adk_sandbox::sandbox::WrappedCommand, adk_sandbox::error::SandboxError> {
        let mut wrapped = self.inner.wrap_command(program, args, policy)?;
        let flag = wrapped.args.iter().position(|arg| arg == "-p");
        let Some(profile) = flag.and_then(|flag| wrapped.args.get_mut(flag + 1)) else {
            return Err(adk_sandbox::error::SandboxError::PolicyViolation(
                "the Seatbelt command carries no `-p` profile to add Zavora's protected-path \
                 rules to"
                    .to_string(),
            ));
        };
        let mut rules = profile.to_string_lossy().into_owned();
        for path in &self.guarded {
            rules.push_str(&format!(
                "(deny file-write* (subpath {}))\n",
                sbpl_literal(path)?
            ));
        }
        if let Some(nested) = &self.nested {
            rules.push_str(&format!("(deny file-write* (regex #\"{nested}\"))\n"));
        }
        *profile = std::ffi::OsString::from(rules);
        Ok(wrapped)
    }

    fn configure_command(
        &self,
        cmd: &mut tokio::process::Command,
        policy: &adk_sandbox::sandbox::SandboxPolicy,
    ) -> Result<(), adk_sandbox::error::SandboxError> {
        self.inner.configure_command(cmd, policy)
    }
}

/// `path` as an SBPL string literal, escaped as adk-sandbox escapes its own
/// paths, so no directory name can end the literal and add a directive.
fn sbpl_literal(path: &Path) -> Result<String, adk_sandbox::error::SandboxError> {
    let Some(text) = path.to_str() else {
        return Err(adk_sandbox::error::SandboxError::PolicyViolation(format!(
            "protected path '{}' is not valid UTF-8 and cannot be named in a Seatbelt profile; \
             rename the workspace directory",
            path.display()
        )));
    };
    let mut literal = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => literal.push_str("\\\\"),
            '"' => literal.push_str("\\\""),
            control if control.is_ascii_control() => {
                literal.push_str(&format!("\\x{:02x}", u32::from(control)));
            }
            other => literal.push(other),
        }
    }
    literal.push('"');
    Ok(literal)
}

/// Holds a `bash` call for a person while a root-level protected path is
/// missing or a symbolic link, on an enforcer that cannot keep a command from
/// creating or replacing it (bubblewrap), whenever the harness would otherwise
/// run the command unasked: AUTO, or BUILD with sandboxed commands unasked.
/// The harness re-checks only its own names per call; this adds Zavora's.
#[derive(Debug, Clone)]
pub struct UnguardedNames {
    root: PathBuf,
    auto_allow: bool,
    default_mode: adk_harness::HarnessMode,
}

impl UnguardedNames {
    /// The policy for a workspace rooted at `root`; `auto_allow` is whether
    /// the build runs sandboxed commands unasked in BUILD.
    pub fn new(root: &Path, auto_allow: bool, default_mode: adk_harness::HarnessMode) -> Self {
        Self {
            root: root.to_path_buf(),
            auto_allow,
            default_mode,
        }
    }
}

#[adk_rust::async_trait]
impl adk_rust::ToolPolicy for UnguardedNames {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        if request.tool_name != "bash" {
            return PolicyDecision::Allow;
        }
        let missing = missing_protected_names(&self.root);
        if missing.is_empty() {
            return PolicyDecision::Allow;
        }
        let mode = match super::mode_store()
            .get(&request.app_name, &request.user_id, &request.session_id)
            .await
        {
            Ok(Some(record)) => record.mode,
            _ => self.default_mode,
        };
        let unasked = match mode {
            adk_harness::HarnessMode::Ask => self.auto_allow,
            // PLAN runs commands read-only; READ-ONLY runs none.
            adk_harness::HarnessMode::Plan | adk_harness::HarnessMode::ReadOnly => false,
            // AUTO, and any mode added later, could run the command unasked.
            _ => true,
        };
        if !unasked {
            return PolicyDecision::Allow;
        }
        PolicyDecision::require_approval(format!(
            "the sandbox cannot stop a command creating these protected paths, which do not \
             exist in this workspace: {}; every command asks until they exist",
            missing.join(", ")
        ))
    }

    fn policy_ref(&self) -> Option<String> {
        Some("zavora-unguarded-protected-paths".to_string())
    }
}
