//! Folder trust: a project's own configuration loads only once its folder is
//! trusted.
//!
//! Cloning a repository must not be enough to run its hooks, start its MCP or
//! language servers, or put its instructions in front of the model. Until the
//! folder is trusted, Zavora loads the user's own configuration only and
//! skips every project-level input:
//!
//! | Input | Where |
//! |---|---|
//! | Profile configuration | `.zavora/config.toml` |
//! | Agents, and the hooks they declare | `.zavora/agents.toml`, `.zavora/agent-selection.toml`, the project Markdown agent directories of every ecosystem |
//! | Skills | the project skill directories, `.zavora/skills.toml` |
//! | Plugins, and their MCP servers, agents, skills and hooks | the project plugin directories, `.zavora/plugins.toml` |
//! | MCP servers | the profile's `mcp_servers`, plugin `.mcp.json` |
//! | Instruction files | `AGENTS.md`, `CLAUDE.md`, `GEMINI.md` and their families, from the project root down |
//! | Teams | `.zavora/teams`, `.agents/teams` |
//! | Language servers (feature `lsp`) | `.zavora/lsp.json`, `.kiro/settings/lsp.json` |
//!
//! A decision is recorded per user in `~/.zavora/trust/`, keyed by the
//! canonical path of the project root (the nearest directory with `.git`, else
//! the working directory). It carries the digest of every configuration file a
//! run loads, in the working directory, the project root and every directory
//! between them ([`manifest`]), so a moved project is untrusted again, and a
//! file added, changed or removed since — by a person, `git`, a sandboxed
//! command or an approved edit — is not loaded until a person trusts the
//! folder again. A run started in a subdirectory fingerprints that
//! subdirectory's own configuration under the same rule.

use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub mod manifest;

pub use manifest::{RecordedFile, TrustChanges};

/// Trust the folder for this run, without recording it (`--trust` does the same).
pub const TRUST_ENV: &str = "ZAVORA_TRUST_WORKSPACE";

/// Project files that configure language servers (feature `lsp`).
const LSP_CONFIG_FILES: &[&str] = &[".zavora/lsp.json", ".kiro/settings/lsp.json"];

// ---------------------------------------------------------------------------
// The process's decision
// ---------------------------------------------------------------------------

static PROJECT_TRUST: OnceLock<ProjectTrust> = OnceLock::new();

/// The harness's per-project settings file, relative to the folder.
pub const HARNESS_FILE: &str = ".adk/harness.toml";

/// The configuration files this run trusts, by key: the startup manifest,
/// and the files the person's own commands change during the run.
static TRUSTED_FILES: std::sync::Mutex<Option<BTreeMap<String, RecordedFile>>> =
    std::sync::Mutex::new(None);

/// Whether project configuration changed on disk since this run trusted it;
/// once it has, nothing more of it loads in this run.
static CHANGED_DURING_RUN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// When the files were last compared, so loaders called in a loop do not
/// hash them each time.
static LAST_CHECKED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// How long a comparison stands.
const RECHECK_AFTER: std::time::Duration = std::time::Duration::from_millis(500);

/// Record this process's decision. Set once, at startup, before anything
/// loads project configuration.
pub fn install(trust: ProjectTrust) {
    if let Ok(mut files) = TRUSTED_FILES.lock() {
        *files = Some(trust.inventory.files.clone());
    }
    let _ = PROJECT_TRUST.set(trust);
}

/// This process's decision, once [`install`]ed.
pub fn current() -> Option<&'static ProjectTrust> {
    PROJECT_TRUST.get()
}

/// True when project-level inputs may load.
///
/// Before a decision is installed this is `false` in the binary, so a loader
/// that runs too early fails closed; crate unit tests load fixtures as before.
///
/// Every loader asks this before it reads project configuration, so it is
/// where a change made during the run is caught: a file added, changed or
/// removed since startup (by a sandboxed command, an approved edit, `git`)
/// stops project configuration loading for the rest of the run, with one
/// warning, and the next run asks before loading it.
pub fn project_inputs_allowed() -> bool {
    match current() {
        Some(trust) => trust.allows_project_inputs() && unchanged_since_start(trust),
        None => cfg!(test),
    }
}

/// Whether the project's configuration on disk is still what this run
/// trusted. Your home directory's files are yours and always load.
fn unchanged_since_start(trust: &ProjectTrust) -> bool {
    use std::sync::atomic::Ordering;
    if trust.state == TrustState::HomeDirectory || trust.inventory.cwd.as_os_str().is_empty() {
        return true;
    }
    if CHANGED_DURING_RUN.load(Ordering::SeqCst) {
        return false;
    }
    if let Ok(mut last) = LAST_CHECKED.lock() {
        if last.is_some_and(|at| at.elapsed() < RECHECK_AFTER) {
            return true;
        }
        *last = Some(std::time::Instant::now());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let now = manifest::build(&trust.root, &trust.inventory.cwd, home.as_deref());
    let Ok(trusted) = TRUSTED_FILES.lock() else {
        return false;
    };
    let trusted = trusted.clone().unwrap_or_default();
    let changes = TrustChanges::between(&trusted, &now);
    if changes.is_empty() {
        return true;
    }
    if !CHANGED_DURING_RUN.swap(true, Ordering::SeqCst) {
        tracing::warn!(changes = %changes.lines().join(", "), "project configuration changed during the run");
        eprintln!(
            "zavora: project configuration in {} changed during this run ({}), so no more of it \
             loads in this run; the next run asks before loading it.",
            trust.root.display(),
            changes.lines().join(", ")
        );
    }
    false
}

/// Why the folder is or is not trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustState {
    /// The folder supplies no project-level input; nothing to decide.
    NoProjectInputs,
    /// The project root is the home directory: its files are the user's own.
    HomeDirectory,
    /// Trusted, by a recorded decision or for this run only.
    Trusted(TrustSource),
    /// Not trusted.
    Untrusted(UntrustedReason),
}

/// What made the folder trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustSource {
    /// A recorded decision whose fingerprint still matches.
    Recorded,
    /// Granted at the prompt of this run, and recorded.
    Prompt,
    /// `--trust`, for this run only.
    Flag,
    /// `ZAVORA_TRUST_WORKSPACE`, for this run only.
    Env,
    /// A `trusted_folders` pattern of the user configuration.
    Config(String),
}

/// Why the folder is not trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UntrustedReason {
    /// No decision is recorded, and this run cannot ask.
    NotDecided,
    /// The person chose not to trust it this time.
    NotNow,
    /// A recorded "never" decision.
    Declined,
    /// Trusted once, but these configuration files changed since.
    Changed(TrustChanges),
}

/// The decision for the folder this process runs in.
#[derive(Debug, Clone)]
pub struct ProjectTrust {
    pub root: PathBuf,
    pub state: TrustState,
    pub inventory: Inventory,
}

impl ProjectTrust {
    pub fn allows_project_inputs(&self) -> bool {
        matches!(
            self.state,
            TrustState::NoProjectInputs | TrustState::HomeDirectory | TrustState::Trusted(_)
        )
    }

    /// One line for `/status`, `doctor` and `trust show`.
    pub fn status_line(&self) -> String {
        match &self.state {
            TrustState::NoProjectInputs => "no project configuration".to_string(),
            TrustState::HomeDirectory => "home directory (your own configuration)".to_string(),
            TrustState::Trusted(source) => match source {
                TrustSource::Recorded | TrustSource::Prompt => "trusted".to_string(),
                TrustSource::Flag => "trusted for this run (--trust)".to_string(),
                TrustSource::Env => format!("trusted for this run ({TRUST_ENV})"),
                TrustSource::Config(pattern) => {
                    format!("trusted by trusted_folders pattern '{pattern}'")
                }
            },
            TrustState::Untrusted(reason) => match reason {
                UntrustedReason::NotDecided | UntrustedReason::NotNow => {
                    "not trusted; project configuration skipped".to_string()
                }
                UntrustedReason::Declined => {
                    "not trusted (you chose never); project configuration skipped".to_string()
                }
                UntrustedReason::Changed(changes) => format!(
                    "not trusted: its configuration changed since you trusted it ({}); project \
                     configuration skipped",
                    changes.counts()
                ),
            },
        }
    }

    /// The stderr line a run prints when it skipped project configuration.
    pub fn skipped_notice(&self) -> Option<String> {
        let TrustState::Untrusted(reason) = &self.state else {
            return None;
        };
        let why = match reason {
            UntrustedReason::Changed(changes) => {
                format!(
                    "its configuration changed since it was trusted ({})",
                    changes.lines().join(", ")
                )
            }
            UntrustedReason::Declined => "you chose never to trust it".to_string(),
            UntrustedReason::NotDecided | UntrustedReason::NotNow => {
                "the folder is not trusted".to_string()
            }
        };
        Some(format!(
            "zavora: project configuration in {} was skipped because {why} ({}). Review it with \
             `zavora-cli trust show`, then run `zavora-cli trust grant` to trust it, or pass \
             --trust (or set {TRUST_ENV}=1) for one run.",
            self.root.display(),
            self.inventory.counts_line()
        ))
    }
}

// ---------------------------------------------------------------------------
// What a project would activate
// ---------------------------------------------------------------------------

/// A hook a project agent declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEntry {
    pub source: String,
    pub point: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
}

/// An MCP server a project declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpEntry {
    pub name: String,
    pub source: String,
    pub target: String,
}

/// Every project-level input in a folder, read without activating any of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_file: Option<PathBuf>,
    /// The harness's `.adk/harness.toml` (mode, sandbox, hooks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_file: Option<PathBuf>,
    pub agents: Vec<String>,
    pub hooks: Vec<HookEntry>,
    pub mcp_servers: Vec<McpEntry>,
    pub plugins: Vec<String>,
    pub skills: Vec<String>,
    pub instruction_files: Vec<String>,
    pub teams: Vec<String>,
    pub language_servers: Vec<String>,
    pub deny_rules: usize,
    pub ask_rules: usize,
    /// Project configuration keys trust will not apply (project configuration
    /// may only tighten safety).
    pub restricted_keys: Vec<String>,
    /// Files that could not be read; shown so a broken file is not hidden.
    pub errors: Vec<String>,
    /// Digest per fingerprint group; not shown.
    #[serde(skip)]
    pub fingerprint: BTreeMap<String, String>,
    /// Every configuration file a run here loads, with its digest
    /// ([`manifest`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, RecordedFile>,
    /// The directories a run here loads from, relative to the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<String>,
    /// The working directory the inventory was taken in.
    #[serde(skip)]
    pub cwd: PathBuf,
}

impl Inventory {
    pub fn is_empty(&self) -> bool {
        self.config_file.is_none()
            && self.harness_file.is_none()
            && self.agents.is_empty()
            && self.hooks.is_empty()
            && self.mcp_servers.is_empty()
            && self.plugins.is_empty()
            && self.skills.is_empty()
            && self.instruction_files.is_empty()
            && self.teams.is_empty()
            && self.language_servers.is_empty()
            && self.errors.is_empty()
            && self.files.is_empty()
    }

    /// The fingerprinted files as a manifest.
    fn manifest(&self) -> manifest::Manifest {
        manifest::Manifest {
            files: self.files.clone(),
            levels: self.levels.clone(),
        }
    }

    /// `2 hooks, 1 MCP server, ...`, naming only what is present.
    pub fn counts_line(&self) -> String {
        let mut parts = Vec::new();
        let mut push = |count: usize, one: &str, many: &str| {
            if count > 0 {
                parts.push(format!("{count} {}", if count == 1 { one } else { many }));
            }
        };
        push(
            usize::from(self.config_file.is_some()),
            "config file",
            "config files",
        );
        push(
            usize::from(self.harness_file.is_some()),
            "harness file",
            "harness files",
        );
        push(self.hooks.len(), "hook", "hooks");
        push(self.mcp_servers.len(), "MCP server", "MCP servers");
        push(self.agents.len(), "agent", "agents");
        push(self.skills.len(), "skill", "skills");
        push(self.plugins.len(), "plugin", "plugins");
        push(
            self.instruction_files.len(),
            "instruction file",
            "instruction files",
        );
        push(self.teams.len(), "team", "teams");
        push(
            self.language_servers.len(),
            "language server config",
            "language server configs",
        );
        if parts.is_empty() {
            "nothing".to_string()
        } else {
            parts.join(", ")
        }
    }

    /// The summary shown before a person decides.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let mut list = |label: &str, items: Vec<String>| {
            if !items.is_empty() {
                out.push_str(&format!("  {label} ({}):\n", items.len()));
                for item in items {
                    out.push_str(&format!("    - {}\n", escape_control(&item)));
                }
            }
        };
        list(
            "Hooks (run shell commands on tool calls)",
            self.hooks
                .iter()
                .map(|hook| {
                    let matcher = hook
                        .matcher
                        .as_deref()
                        .map(|matcher| format!(" [{matcher}]"))
                        .unwrap_or_default();
                    format!("{} {}{matcher}: {}", hook.source, hook.point, hook.command)
                })
                .collect(),
        );
        list(
            "MCP servers (started or connected)",
            self.mcp_servers
                .iter()
                .map(|server| format!("{} ({}): {}", server.name, server.source, server.target))
                .collect(),
        );
        list(
            "Language server configs (started)",
            self.language_servers.clone(),
        );
        list("Plugins", self.plugins.clone());
        list("Agents", self.agents.clone());
        list("Skills", self.skills.clone());
        list(
            "Instruction files (added to the model's instructions)",
            self.instruction_files.clone(),
        );
        list("Teams", self.teams.clone());
        if let Some(config) = &self.config_file {
            out.push_str(&format!(
                "  Configuration: {} ({} deny rule(s), {} ask rule(s))\n",
                config.display(),
                self.deny_rules,
                self.ask_rules
            ));
        }
        if let Some(harness) = &self.harness_file {
            out.push_str(&format!(
                "  Harness settings: {} (mode may only tighten; hooks run only when trusted)\n",
                harness.display()
            ));
        }
        if !self.restricted_keys.is_empty() {
            out.push_str(&format!(
                "  Ignored even when trusted (project configuration can only tighten safety): {}\n",
                self.restricted_keys.join(", ")
            ));
        }
        for error in &self.errors {
            out.push_str(&format!("  Unreadable: {}\n", escape_control(error)));
        }
        out
    }
}

/// Control characters escaped, so a file cannot rewrite the terminal around
/// the summary a person decides on.
fn escape_control(text: &str) -> String {
    text.chars()
        .flat_map(|character| {
            if character.is_control() {
                character.escape_default().collect::<Vec<_>>()
            } else {
                vec![character]
            }
        })
        .collect()
}

fn digest(value: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.to_string().as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}

fn file_digest(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            format!("sha256:{:x}", hasher.finalize())
        }
        Err(_) => "unreadable".to_string(),
    }
}

/// The project root of `cwd`: the nearest directory with `.git`, else `cwd`,
/// canonicalized.
pub fn project_root(cwd: &Path) -> PathBuf {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    cwd.ancestors()
        .find(|candidate| candidate.join(".git").exists())
        .unwrap_or(&cwd)
        .to_path_buf()
}

fn display_relative(path: &Path, cwd: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

/// Read every project-level input of `cwd` without activating any of it.
///
/// `config_path` is the project configuration file (relative to `cwd` unless
/// absolute), `None` when an explicit `--config-path` replaces it; it is
/// skipped when it is the user configuration itself.
pub fn inventory(cwd: &Path, config_path: Option<&Path>, user_config: Option<&Path>) -> Inventory {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut inventory = Inventory {
        root: project_root(&cwd),
        ..Inventory::default()
    };
    let mut hook_fingerprint = Vec::new();
    let mut mcp_fingerprint = Vec::new();
    let mut plugin_fingerprint = Vec::new();
    let mut lsp_fingerprint = Vec::new();

    // Profile configuration; none when an explicit file was named.
    let config_file = config_path.map(|path| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        }
    });
    let is_user_config = |file: &Path| {
        user_config.is_some_and(|user| {
            user.canonicalize()
                .ok()
                .zip(file.canonicalize().ok())
                .is_some_and(|(user, project)| user == project)
        })
    };
    if let Some(config_file) = config_file.filter(|file| file.is_file() && !is_user_config(file)) {
        inventory.config_file = Some(config_file.clone());
        match crate::config::load_profiles(&config_file.display().to_string()) {
            Ok(profiles) => {
                if !profiles.trusted_folders.is_empty() {
                    inventory
                        .restricted_keys
                        .push("trusted_folders".to_string());
                }
                let mut names = profiles.profiles.keys().cloned().collect::<Vec<_>>();
                names.sort();
                for name in names {
                    let profile = profiles.profiles[&name].clone();
                    inventory.deny_rules += profile.permission_rules.always_deny.len();
                    inventory.ask_rules += profile.permission_rules.always_ask.len()
                        + profile.require_confirm_tool.len();
                    for server in &profile.mcp_servers {
                        inventory.mcp_servers.push(McpEntry {
                            name: server.name.clone(),
                            source: format!("profile {name}"),
                            target: server.display_target().to_string(),
                        });
                        mcp_fingerprint.push(json!({
                            "source": format!("profile {name}"),
                            "server": server,
                        }));
                    }
                    let (_, dropped) = crate::config::tighten_project_profile(
                        crate::config::ProfileConfig::default(),
                        profile,
                        &cwd,
                    );
                    inventory
                        .restricted_keys
                        .extend(dropped.into_iter().map(|key| format!("{name}.{key}")));
                }
            }
            Err(error) => inventory.errors.push(format!("{error:#}")),
        }
    }

    // Agents and their hooks.
    let catalog = cwd.join(".zavora/agents.toml");
    if catalog.is_file() {
        match crate::config::load_agent_catalog_file(&catalog) {
            Ok(file) => {
                let mut names = file.agents.keys().cloned().collect::<Vec<_>>();
                names.sort();
                for name in names {
                    let agent = &file.agents[&name];
                    inventory.agents.push(name.clone());
                    let mut points = agent.hooks.keys().cloned().collect::<Vec<_>>();
                    points.sort();
                    for point in points {
                        for hook in &agent.hooks[&point] {
                            let entry = HookEntry {
                                source: format!("agent {name}"),
                                point: point.clone(),
                                command: hook.command.clone(),
                                matcher: hook.matcher.clone(),
                            };
                            hook_fingerprint
                                .push(json!({ "hook": entry, "timeout_ms": hook.timeout_ms }));
                            inventory.hooks.push(entry);
                        }
                    }
                }
            }
            Err(error) => inventory.errors.push(format!("{error:#}")),
        }
    }
    // The harness's settings file. Its hooks run as workspace hooks, so
    // any change to the file asks again.
    let harness_file = cwd.join(HARNESS_FILE);
    if harness_file.is_file() {
        inventory.harness_file = Some(harness_file.clone());
        match std::fs::read_to_string(&harness_file)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                toml::from_str::<toml::Value>(&text)
                    .map_err(|error| error.to_string())
                    .map(|value| (text, value))
            }) {
            Ok((text, value)) => {
                let hooks = value.get("hooks").and_then(toml::Value::as_array);
                for hook in hooks.into_iter().flatten() {
                    let field = |key: &str| hook.get(key).and_then(toml::Value::as_str);
                    inventory.hooks.push(HookEntry {
                        source: HARNESS_FILE.to_string(),
                        point: field("event").unwrap_or("?").to_string(),
                        command: field("command").unwrap_or_default().to_string(),
                        matcher: field("matcher").map(str::to_string),
                    });
                }
                if value
                    .get("mode")
                    .and_then(toml::Value::as_str)
                    .and_then(crate::governance::WorkMode::parse)
                    .is_some_and(|mode| {
                        !mode.is_at_least_as_strict_as(crate::governance::WorkMode::Ask)
                    })
                {
                    inventory
                        .restricted_keys
                        .push(format!("{HARNESS_FILE}: mode"));
                }
                hook_fingerprint.push(json!({
                    "file": HARNESS_FILE,
                    "digest": digest(&Value::String(text)),
                }));
            }
            Err(error) => inventory
                .errors
                .push(format!("{}: {error}", harness_file.display())),
        }
    }

    let selection = cwd.join(".zavora/agent-selection.toml");
    if selection.is_file() {
        inventory.agents.push(format!(
            "(agent selection in {})",
            display_relative(&selection, &cwd)
        ));
    }
    let markdown_roots = crate::config::LOCAL_MARKDOWN_AGENT_ROOTS
        .iter()
        .map(|root| cwd.join(root))
        .collect::<Vec<_>>();
    match crate::config::load_markdown_agents(&markdown_roots, crate::config::AgentSource::Local) {
        Ok(agents) => {
            let mut names = agents.into_keys().collect::<Vec<_>>();
            names.sort();
            inventory.agents.extend(names);
        }
        Err(error) => inventory.errors.push(format!("{error:#}")),
    }

    // Plugins, and what they carry.
    for plugin in crate::plugins::project_plugins(&cwd) {
        inventory.plugins.push(format!(
            "{} ({}, {})",
            plugin.name,
            plugin.ecosystem,
            display_relative(&plugin.root, &cwd)
        ));
        let manifest = plugin
            .manifest
            .as_deref()
            .map(file_digest)
            .unwrap_or_default();
        plugin_fingerprint.push(json!({
            "name": plugin.name,
            "ecosystem": plugin.ecosystem,
            "root": display_relative(&plugin.root, &cwd),
            "manifest": manifest,
        }));
        for server in crate::plugins::plugin_mcp_servers(&plugin) {
            inventory.mcp_servers.push(McpEntry {
                name: server.name.clone(),
                source: format!("plugin {}", plugin.name),
                target: server.display_target().to_string(),
            });
            mcp_fingerprint.push(json!({
                "source": format!("plugin {}", plugin.name),
                "server": server,
            }));
        }
        for hook_file in &plugin.components.hook_files {
            inventory.hooks.push(HookEntry {
                source: format!("plugin {}", plugin.name),
                point: "hooks file".to_string(),
                command: display_relative(hook_file, &cwd),
                matcher: None,
            });
            hook_fingerprint.push(json!({
                "plugin": plugin.name,
                "file": display_relative(hook_file, &cwd),
                "digest": file_digest(hook_file),
            }));
        }
    }

    // Skills, instruction files and teams: text and definitions, listed.
    inventory.skills = crate::skills::project_skill_names(&cwd);
    inventory.instruction_files = crate::skills::project_instruction_files(&cwd)
        .iter()
        .map(|path| display_relative(path, &cwd))
        .collect();
    inventory.teams = crate::teams::project_team_names(&cwd);

    // Language servers.
    if cfg!(feature = "lsp") {
        for relative in LSP_CONFIG_FILES {
            let path = cwd.join(relative);
            if path.is_file() {
                inventory.language_servers.push(relative.to_string());
                lsp_fingerprint.push(json!({ "file": relative, "digest": file_digest(&path) }));
            }
        }
    }

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let files = manifest::build(&inventory.root, &cwd, home.as_deref());
    inventory.files = files.files;
    inventory.levels = files.levels;
    if inventory.files.contains_key(manifest::OVER_LIMIT) {
        inventory.errors.push(format!(
            "more than {} configuration files: folder trust fingerprints no more, so this folder \
             is trusted one run at a time (--trust)",
            manifest::FILE_LIMIT
        ));
    }
    inventory.cwd = cwd.clone();
    for (group, entries) in [
        ("hooks", hook_fingerprint),
        ("mcp_servers", mcp_fingerprint),
        ("plugins", plugin_fingerprint),
        ("language_servers", lsp_fingerprint),
    ] {
        inventory
            .fingerprint
            .insert(group.to_string(), digest(&Value::Array(entries)));
    }
    inventory
}

// ---------------------------------------------------------------------------
// Recorded decisions
// ---------------------------------------------------------------------------

/// A recorded decision about one project root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustRecord {
    pub version: u32,
    /// The canonical project root the decision is for.
    pub root: PathBuf,
    pub decision: RecordedDecision,
    pub decided_at: String,
    /// Digest per group of what the project would run, when it was decided.
    pub fingerprint: BTreeMap<String, String>,
    /// What the project supplied when it was decided, for `trust show`.
    pub summary: Inventory,
    /// The digest of every configuration file trusted, by key ([`manifest`]).
    /// Empty in a version 1 record, which predates them.
    #[serde(default)]
    pub files: BTreeMap<String, RecordedFile>,
}

/// The record version that carries [`TrustRecord::files`].
const RECORD_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedDecision {
    Trusted,
    Never,
}

impl TrustRecord {
    /// A decision about what `inventory` lists. A trusted decision keeps what
    /// `previous` trusted in directories this run does not load from, so
    /// trusting a subdirectory does not forget the root's files.
    pub fn new(
        inventory: &Inventory,
        decision: RecordedDecision,
        previous: Option<&TrustRecord>,
    ) -> Self {
        let previous = previous
            .filter(|previous| {
                previous.version >= RECORD_VERSION && previous.decision == RecordedDecision::Trusted
            })
            .map(|previous| &previous.files);
        Self {
            version: RECORD_VERSION,
            root: inventory.root.clone(),
            decision,
            decided_at: chrono::Utc::now().to_rfc3339(),
            fingerprint: inventory.fingerprint.clone(),
            // The fingerprint and files are kept once, here; the summary is
            // for display.
            summary: Inventory {
                fingerprint: BTreeMap::new(),
                files: BTreeMap::new(),
                levels: Vec::new(),
                cwd: PathBuf::new(),
                ..inventory.clone()
            },
            files: manifest::merged(previous, &inventory.manifest()),
        }
    }

    /// What differs between the files trusted and `inventory`'s. A version 1
    /// record lists no files, so every file counts as added.
    pub fn changes(&self, inventory: &Inventory) -> TrustChanges {
        if self.version < RECORD_VERSION {
            return TrustChanges {
                added: inventory.files.keys().cloned().collect(),
                unrecorded: true,
                ..TrustChanges::default()
            };
        }
        TrustChanges::between(&self.files, &inventory.manifest())
    }
}

/// Where decisions are kept: `~/.zavora/trust`, or `ZAVORA_TRUST_DIR`.
pub fn trust_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ZAVORA_TRUST_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".zavora/trust"))
}

fn record_path(dir: &Path, root: &Path) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(root.as_os_str().as_encoded_bytes());
    dir.join(format!("{:x}.json", hasher.finalize()))
}

/// The decision recorded for `root`, if any. An unreadable record counts as
/// none, so the folder is untrusted.
pub fn load_record(dir: &Path, root: &Path) -> Option<TrustRecord> {
    let bytes = std::fs::read(record_path(dir, root)).ok()?;
    serde_json::from_slice::<TrustRecord>(&bytes)
        .ok()
        .filter(|record| record.root == root)
}

/// Record a decision, readable by the user only.
pub fn save_record(dir: &Path, record: &TrustRecord) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create the trust directory '{}'", dir.display()))?;
    let path = record_path(dir, &record.root);
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(record)?;
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .with_context(|| format!("failed to write '{}'", temporary.display()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, &path)
        .with_context(|| format!("failed to record trust in '{}'", path.display()))?;
    Ok(path)
}

/// Forget the decision for `root`. Returns whether one was recorded.
pub fn remove_record(dir: &Path, root: &Path) -> Result<bool> {
    let path = record_path(dir, root);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("failed to remove '{}'", path.display())),
    }
}

/// Every recorded decision, by root.
pub fn list_records(dir: &Path) -> Vec<TrustRecord> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut records = entries
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<TrustRecord>(&bytes).ok())
        .collect::<Vec<_>>();
    records.sort_by(|left, right| left.root.cmp(&right.root));
    records
}

// ---------------------------------------------------------------------------
// Deciding
// ---------------------------------------------------------------------------

/// What can trust a folder for one run without a recorded decision.
#[derive(Debug, Clone, Default)]
pub struct RunOverrides {
    /// `--trust`.
    pub flag: bool,
    /// `ZAVORA_TRUST_WORKSPACE` set to a true value.
    pub env: bool,
    /// `trusted_folders` patterns from the user configuration.
    pub trusted_folders: Vec<String>,
    /// The user's home directory, canonicalized.
    pub home: Option<PathBuf>,
}

impl RunOverrides {
    /// Overrides from the process: `flag`, the environment, `trusted_folders`
    /// and `HOME`.
    pub fn from_process(flag: bool, trusted_folders: Vec<String>) -> Self {
        let env = std::env::var(TRUST_ENV).is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        });
        Self {
            flag,
            env,
            trusted_folders,
            home: std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(PathBuf::from)
                .map(|home| home.canonicalize().unwrap_or(home)),
        }
    }
}

/// Decide without asking anyone. `None` means a person should be asked: no
/// decision is recorded, or the project changed since it was trusted.
pub fn decide(
    inventory: &Inventory,
    record: Option<&TrustRecord>,
    overrides: &RunOverrides,
) -> Result<TrustState, Option<TrustChanges>> {
    if inventory.is_empty() {
        return Ok(TrustState::NoProjectInputs);
    }
    if overrides
        .home
        .as_deref()
        .is_some_and(|home| home == inventory.root)
    {
        return Ok(TrustState::HomeDirectory);
    }
    if overrides.flag {
        return Ok(TrustState::Trusted(TrustSource::Flag));
    }
    if overrides.env {
        return Ok(TrustState::Trusted(TrustSource::Env));
    }
    let root = inventory.root.display().to_string();
    if let Some(pattern) = overrides
        .trusted_folders
        .iter()
        .find(|pattern| crate::tool_policy::matches_wildcard(pattern.trim(), &root))
    {
        return Ok(TrustState::Trusted(TrustSource::Config(pattern.clone())));
    }
    match record {
        Some(record) if record.decision == RecordedDecision::Never => {
            Ok(TrustState::Untrusted(UntrustedReason::Declined))
        }
        Some(record) => {
            let changes = record.changes(inventory);
            if changes.is_empty() {
                Ok(TrustState::Trusted(TrustSource::Recorded))
            } else {
                Err(Some(changes))
            }
        }
        None => Err(None),
    }
}

/// A person's answer to the trust prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAnswer {
    Trust,
    NotNow,
    Never,
}

/// Parse an answer: `y`/`yes`/`trust`, `never`, anything else is "not now".
pub fn parse_answer(answer: &str) -> PromptAnswer {
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" | "t" | "trust" => PromptAnswer::Trust,
        "never" => PromptAnswer::Never,
        _ => PromptAnswer::NotNow,
    }
}

/// Ask on the terminal, before any full-screen interface starts.
pub fn prompt(inventory: &Inventory, changed: Option<&TrustChanges>) -> PromptAnswer {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return PromptAnswer::NotNow;
    }
    let mut stderr = std::io::stderr();
    let heading = match changed {
        Some(changes) => format!(
            "This folder's project configuration changed since you trusted it:\n{}",
            render_changes(changes)
        ),
        None => "This folder has project configuration you have not trusted yet:".to_string(),
    };
    let _ = writeln!(
        stderr,
        "\n{heading}\n  {}\n\n{}\nIf you trust it, the hooks, servers and plugins above can run with your \
         permissions, and its instructions and skills reach the model.\nTrust this folder? \
         [y]es / [n]ot now / never: ",
        inventory.root.display(),
        inventory.render()
    );
    let _ = stderr.flush();
    let mut answer = String::new();
    if stdin.lock().read_line(&mut answer).is_err() {
        return PromptAnswer::NotNow;
    }
    parse_answer(&answer)
}

/// What changed, a heading per kind and a line per file, for the prompt and
/// `trust show`.
pub fn render_changes(changes: &TrustChanges) -> String {
    let mut out = String::new();
    if changes.unrecorded {
        out.push_str(
            "  (trusted with an earlier Zavora version, which recorded no file list: every \
             file is listed as added)\n",
        );
    }
    for (label, paths) in [
        ("Added", &changes.added),
        ("Changed", &changes.changed),
        ("Removed", &changes.removed),
    ] {
        if !paths.is_empty() {
            out.push_str(&format!("  {label} ({}):\n", paths.len()));
            for path in paths {
                out.push_str(&format!("    - {}\n", escape_control(path)));
            }
        }
    }
    out
}

/// Decide for this process: run overrides, the recorded decision, then — on an
/// interactive surface only — a prompt. Records what the person answers.
pub fn resolve(
    inventory: Inventory,
    overrides: &RunOverrides,
    interactive: bool,
    dir: Option<&Path>,
) -> ProjectTrust {
    let record = dir.and_then(|dir| load_record(dir, &inventory.root));
    let state = match decide(&inventory, record.as_ref(), overrides) {
        Ok(state) => state,
        Err(changed) if interactive => match prompt(&inventory, changed.as_ref()) {
            PromptAnswer::Trust => {
                record_decision(
                    dir,
                    &TrustRecord::new(&inventory, RecordedDecision::Trusted, record.as_ref()),
                );
                TrustState::Trusted(TrustSource::Prompt)
            }
            PromptAnswer::Never => {
                record_decision(
                    dir,
                    &TrustRecord::new(&inventory, RecordedDecision::Never, None),
                );
                TrustState::Untrusted(UntrustedReason::Declined)
            }
            PromptAnswer::NotNow => TrustState::Untrusted(match changed {
                Some(groups) => UntrustedReason::Changed(groups),
                None => UntrustedReason::NotNow,
            }),
        },
        Err(Some(changed)) => TrustState::Untrusted(UntrustedReason::Changed(changed)),
        Err(None) => TrustState::Untrusted(UntrustedReason::NotDecided),
    };
    ProjectTrust {
        root: inventory.root.clone(),
        state,
        inventory,
    }
}

/// After a command the person ran changed `path` in this folder's project
/// configuration (`mcp add`, `mcp remove`, `mcp enable`, `mcp disable`),
/// record that one file's new digest, so their own change does not ask again.
/// Only a recorded trust is refreshed, and only the file the command wrote:
/// anything else that changed still asks. A model's call is never a reason to
/// refresh, approved or not: approving an edit is not trusting its result.
pub fn refresh_recorded_file(path: &Path) {
    let Some(trust) = current() else {
        return;
    };
    if !matches!(
        trust.state,
        TrustState::Trusted(TrustSource::Recorded | TrustSource::Prompt)
    ) {
        return;
    }
    let Some(dir) = trust_dir() else {
        return;
    };
    let Some(mut record) = load_record(&dir, &trust.root) else {
        return;
    };
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !path.starts_with(&trust.root) {
        return;
    }
    let key = manifest::key(&trust.root, &path);
    let level = trust
        .inventory
        .files
        .get(&key)
        .and_then(|file| file.level.clone())
        .or_else(|| Some(manifest::key(&trust.root, &trust.inventory.cwd)));
    let file = std::fs::read(&path)
        .ok()
        .map(|bytes| format!("sha256:{:x}", Sha256::digest(&bytes)))
        .map(|digest| RecordedFile { digest, level });
    let apply = |files: &mut BTreeMap<String, RecordedFile>| match &file {
        Some(file) => {
            files.insert(key.clone(), file.clone());
        }
        None => {
            files.remove(&key);
        }
    };
    apply(&mut record.files);
    if let Ok(mut trusted) = TRUSTED_FILES.lock()
        && let Some(files) = trusted.as_mut()
    {
        apply(files);
    }
    if let Err(error) = save_record(&dir, &record) {
        tracing::warn!(%error, "could not refresh the folder's trust record");
    }
}

fn record_decision(dir: Option<&Path>, record: &TrustRecord) {
    let Some(dir) = dir else {
        eprintln!("zavora: HOME is not set, so the trust decision applies to this run only.");
        return;
    };
    if let Err(error) = save_record(dir, record) {
        eprintln!("zavora: the trust decision applies to this run only: {error:#}");
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn state_label(state: &TrustState) -> &'static str {
    match state {
        TrustState::NoProjectInputs => "no_project_inputs",
        TrustState::HomeDirectory => "home_directory",
        TrustState::Trusted(_) => "trusted",
        TrustState::Untrusted(UntrustedReason::Declined) => "never",
        TrustState::Untrusted(UntrustedReason::Changed(_)) => "changed",
        TrustState::Untrusted(_) => "untrusted",
    }
}

/// The decision for `folder` as a recorded decision alone would make it.
fn recorded_state(
    folder: &Path,
    config: Option<&Path>,
) -> Result<(Inventory, Option<TrustRecord>, TrustState)> {
    let inventory = inventory(folder, config, crate::config::user_config_path().as_deref());
    let record = trust_dir().and_then(|dir| load_record(&dir, &inventory.root));
    let overrides = RunOverrides {
        home: RunOverrides::from_process(false, Vec::new()).home,
        ..RunOverrides::default()
    };
    let state = match decide(&inventory, record.as_ref(), &overrides) {
        Ok(state) => state,
        Err(Some(changed)) => TrustState::Untrusted(UntrustedReason::Changed(changed)),
        Err(None) => TrustState::Untrusted(UntrustedReason::NotDecided),
    };
    Ok((inventory, record, state))
}

fn folder_and_config(
    path: Option<&Path>,
    config: Option<&Path>,
) -> Result<(PathBuf, Option<PathBuf>)> {
    let folder = match path {
        Some(path) => path.canonicalize().map_err(|error| {
            crate::error::input_error(format!(
                "folder '{}' does not exist or cannot be read: {error}",
                path.display()
            ))
        })?,
        None => std::env::current_dir().context("failed to resolve the working directory")?,
    };
    // A folder named on the command line has its own `.zavora/config.toml`.
    let config = match (path, config) {
        (Some(_), Some(_)) => Some(PathBuf::from(crate::config::PROJECT_CONFIG_PATH)),
        (_, config) => config.map(Path::to_path_buf),
    };
    Ok((folder, config))
}

/// `zavora-cli trust show|grant|revoke|list`.
pub fn run_trust_command(command: &crate::cli::TrustCommands, config: Option<&Path>) -> Result<()> {
    use crate::cli::TrustCommands;
    let dir = trust_dir().context("HOME is not set, so trust decisions cannot be recorded")?;
    match command {
        TrustCommands::Show { path, json } => {
            let (folder, config) = folder_and_config(path.as_deref(), config)?;
            let (inventory, record, state) = recorded_state(&folder, config.as_deref())?;
            let trust = ProjectTrust {
                root: inventory.root.clone(),
                state,
                inventory,
            };
            let changes = match &trust.state {
                TrustState::Untrusted(UntrustedReason::Changed(changes)) => Some(changes),
                _ => None,
            };
            if *json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "root": trust.root,
                        "state": state_label(&trust.state),
                        "status": trust.status_line(),
                        "changed": changes,
                        "decided_at": record.as_ref().map(|record| record.decided_at.clone()),
                        "inventory": trust.inventory,
                    }))?
                );
            } else {
                println!("Folder: {}", trust.root.display());
                println!("Trust:  {}", trust.status_line());
                if let Some(record) = &record {
                    println!("Decided: {}", record.decided_at);
                }
                if let Some(changes) = changes {
                    print!("Changed since you trusted it:\n{}", render_changes(changes));
                }
                if trust.inventory.is_empty() {
                    println!("This folder supplies no project configuration.");
                } else {
                    println!("Project configuration ({}):", trust.inventory.counts_line());
                    print!("{}", trust.inventory.render());
                }
            }
        }
        TrustCommands::Grant { path } => {
            let (folder, config) = folder_and_config(path.as_deref(), config)?;
            let inventory = inventory(
                &folder,
                config.as_deref(),
                crate::config::user_config_path().as_deref(),
            );
            let previous = load_record(&dir, &inventory.root);
            let saved = save_record(
                &dir,
                &TrustRecord::new(&inventory, RecordedDecision::Trusted, previous.as_ref()),
            )?;
            println!("Trusted {}.", inventory.root.display());
            if inventory.is_empty() {
                println!("It supplies no project configuration yet.");
            } else {
                println!(
                    "Its project configuration loads from the next run ({}):",
                    inventory.counts_line()
                );
                print!("{}", inventory.render());
            }
            println!(
                "Recorded in {}. A configuration file added, changed or removed asks again.",
                saved.display()
            );
        }
        TrustCommands::Revoke { path } => {
            let (folder, _) = folder_and_config(path.as_deref(), config)?;
            let root = project_root(&folder);
            if remove_record(&dir, &root)? {
                println!(
                    "Trust revoked for {}. Its project configuration is skipped until you trust it again.",
                    root.display()
                );
            } else {
                println!("No trust decision was recorded for {}.", root.display());
            }
        }
        TrustCommands::List { json } => {
            let records = list_records(&dir);
            if *json {
                let entries = records
                    .iter()
                    .map(|record| {
                        json!({
                            "root": record.root,
                            "decision": record.decision,
                            "decided_at": record.decided_at,
                            "summary": record.summary.counts_line(),
                        })
                    })
                    .collect::<Vec<_>>();
                println!("{}", serde_json::to_string_pretty(&entries)?);
            } else if records.is_empty() {
                println!(
                    "No folder has a recorded trust decision ({}).",
                    dir.display()
                );
            } else {
                for record in records {
                    let decision = match record.decision {
                        RecordedDecision::Trusted => "trusted",
                        RecordedDecision::Never => "never",
                    };
                    println!(
                        "{decision:8} {}  ({}; {})",
                        record.root.display(),
                        record.decided_at,
                        record.summary.counts_line()
                    );
                }
            }
        }
    }
    Ok(())
}

/// `/trust [grant|revoke]` in the Workspace and classic chat. A decision made
/// here applies from the next start, since this run's configuration is loaded.
pub fn interactive_command(argument: &str) -> String {
    let Some(trust) = current() else {
        return "Folder trust has not been decided in this process.".to_string();
    };
    match argument.trim() {
        "" | "show" => {
            let mut out = format!(
                "Folder: {}\nTrust: {}\n",
                trust.root.display(),
                trust.status_line()
            );
            if trust.inventory.is_empty() {
                out.push_str("This folder supplies no project configuration.\n");
            } else {
                out.push_str(&format!(
                    "Project configuration ({}):\n{}",
                    trust.inventory.counts_line(),
                    trust.inventory.render()
                ));
            }
            out.push_str("`/trust grant` trusts it from the next start; `/trust revoke` forgets the decision.");
            out
        }
        // What was shown at startup is what is trusted, not what the disk
        // holds now.
        "grant" => match trust_dir() {
            Some(dir) => match save_record(
                &dir,
                &TrustRecord::new(
                    &trust.inventory,
                    RecordedDecision::Trusted,
                    load_record(&dir, &trust.root).as_ref(),
                ),
            ) {
                Ok(_) => format!(
                    "Trusted {}. Restart zavora-cli to load its project configuration ({}).",
                    trust.root.display(),
                    trust.inventory.counts_line()
                ),
                Err(error) => format!("Could not record trust: {error:#}"),
            },
            None => "HOME is not set, so trust cannot be recorded.".to_string(),
        },
        "revoke" => match trust_dir().map(|dir| remove_record(&dir, &trust.root)) {
            Some(Ok(true)) => format!(
                "Trust revoked for {}. Its project configuration is skipped from the next start.",
                trust.root.display()
            ),
            Some(Ok(false)) => format!(
                "No trust decision was recorded for {}.",
                trust.root.display()
            ),
            Some(Err(error)) => format!("Could not revoke trust: {error:#}"),
            None => "HOME is not set, so no trust is recorded.".to_string(),
        },
        other => format!(
            "Unknown /trust argument '{other}'. Use /trust, /trust grant, or /trust revoke."
        ),
    }
}

#[cfg(test)]
mod tests;
