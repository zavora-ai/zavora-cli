use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::cli::*;
use crate::guardrail::default_guardrail_terms;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub profile: String,
    pub config_path: String,
    pub agent_name: String,
    pub agent_source: AgentSource,
    pub agent_description: Option<String>,
    pub agent_instruction: Option<String>,
    pub agent_resource_paths: Vec<String>,
    pub agent_allow_tools: Vec<String>,
    pub agent_deny_tools: Vec<String>,
    pub agent_allow_skills: Vec<String>,
    pub agent_deny_skills: Vec<String>,
    /// Child-agent names or wildcard patterns this agent may spawn. Empty means
    /// all configured specialists; deny rules always win.
    pub agent_allow_agents: Vec<String>,
    pub agent_deny_agents: Vec<String>,
    pub agent_max_turns: Option<u32>,
    pub agent_timeout_secs: Option<u64>,
    /// Resolved agent definitions available to the coordinator. These are
    /// configuration records, not connected or running agents.
    pub available_agents: Vec<ResolvedAgent>,
    /// Lifecycle hooks keyed by hook point, resolved from the active agent.
    ///
    /// Previously the agent config accepted a `hooks` table that nothing ever
    /// read, so documented configuration silently did nothing. Requirement 7.8.
    pub hooks: HashMap<crate::hooks::HookPoint, Vec<HookConfig>>,
    pub provider: Provider,
    pub model: Option<String>,
    pub worker_provider: Provider,
    pub worker_model: String,
    /// Which setting chose `worker_provider`.
    pub worker_provider_source: ProviderSource,
    pub planner_provider: Provider,
    pub planner_model: String,
    /// Which setting chose `planner_provider`.
    pub planner_provider_source: ProviderSource,
    pub planner_call_budget: u32,
    pub api_key: Option<String>,
    pub ollama_host: Option<String>,
    pub app_name: String,
    pub user_id: String,
    pub session_id: String,
    pub session_backend: SessionBackend,
    pub session_db_url: String,
    pub show_sensitive_config: bool,
    pub retrieval_backend: RetrievalBackend,
    pub retrieval_doc_path: Option<String>,
    pub retrieval_max_chunks: usize,
    pub retrieval_max_chars: usize,
    pub retrieval_min_score: usize,
    /// Where the RAG index lives: `project`, `user`, or a directory.
    pub rag_store: String,
    /// The embedder the RAG index is built and searched with.
    pub rag_embedder: RagEmbedder,
    pub tool_confirmation_mode: ToolConfirmationMode,
    /// The mode a session starts in: `--mode`, else the
    /// profile's `mode`. `None` derives it from `tool_confirmation_mode`.
    pub mode: Option<crate::governance::WorkMode>,
    /// The OS sandbox `bash` runs in: profile `[sandbox]` plus this run's grants.
    pub sandbox: crate::governance::sandbox::SandboxSettings,
    /// `--allow-unsandboxed`: a run with nobody to ask may retry on the host.
    pub allow_unsandboxed: bool,
    /// `--always-approve`: the prompter approves every call that reaches it,
    /// except a plan and a retry on the host. Deny rules, the mode's denials and
    /// protected paths are decided before and still refuse.
    pub always_approve: bool,
    /// Nobody at a terminal answers an approval card: automation commands,
    /// `server serve` and `mcp serve`. Their calls that need a person are held
    /// (`ask`, the server, background agents) or refused with a message that
    /// says how to allow them.
    pub unattended: bool,
    /// Deprecated settings this run uses, each with its replacement; they work
    /// in 2.2 and go in 3.0.
    pub deprecated_settings: Vec<String>,
    /// The approval reviewer: profile `[reviewer]` plus
    /// `--reviewer`, `--reviewer-provider` and `--reviewer-model`.
    pub reviewer: crate::governance::reviewer::ReviewerSettings,
    pub require_confirm_tool: Vec<String>,
    pub approve_tool: Vec<String>,
    pub tool_timeout_secs: u64,
    pub tool_retry_attempts: u32,
    pub tool_retry_delay_ms: u64,
    pub telemetry_enabled: bool,
    pub telemetry_path: String,
    pub guardrail_input_mode: GuardrailMode,
    pub guardrail_output_mode: GuardrailMode,
    /// How secrets in tool results are handled (`redact` by default); see
    /// [`crate::guardrail::secrets::SecretGuard`].
    pub guardrail_tool_result_mode: GuardrailMode,
    pub guardrail_terms: Vec<String>,
    pub guardrail_redact_replacement: String,
    pub mcp_servers: Vec<McpServerConfig>,
    pub permission_rules: crate::tool_policy::PermissionRules,
    pub max_prompt_chars: usize,
    pub server_runner_cache_max: usize,
    pub auto_compact_enabled: bool,
    pub compact_interval: u32,
    pub compact_overlap: u32,
    pub compaction_threshold: f64,
    pub compaction_target: f64,
    /// The project the session belongs to: the canonical root of the working
    /// directory (its git root, or the directory itself). Held calls, the
    /// sessions that hold them and what they read are kept per project.
    pub project_root: std::path::PathBuf,
    /// The canonical working directory, inside [`Self::project_root`]: the
    /// file tools resolve relative paths against it, so a held call is
    /// resumed only from the directory it was held in.
    pub work_dir: std::path::PathBuf,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilesFile {
    #[serde(default)]
    pub profiles: HashMap<String, ProfileConfig>,
    /// Project roots trusted without asking (globs with `*`), for CI runners
    /// whose checkout path is known. Honoured only in the user configuration
    /// (`~/.zavora/config.toml`) or a file passed with `--config-path`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_folders: Vec<String>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub provider: Option<Provider>,
    pub model: Option<String>,
    pub worker_provider: Option<Provider>,
    pub worker_model: Option<String>,
    pub planner_provider: Option<Provider>,
    pub planner_model: Option<String>,
    pub planner_call_budget: Option<u32>,
    pub api_key: Option<String>,
    pub ollama_host: Option<String>,
    pub app_name: Option<String>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub session_backend: Option<SessionBackend>,
    pub session_db_url: Option<String>,
    pub retrieval_backend: Option<RetrievalBackend>,
    pub retrieval_doc_path: Option<String>,
    pub retrieval_max_chunks: Option<usize>,
    pub retrieval_max_chars: Option<usize>,
    pub retrieval_min_score: Option<usize>,
    /// Where the RAG index lives: `project` (default), `user`, or a directory.
    pub rag_store: Option<String>,
    /// The RAG index's embedder: `auto` (default), `lexical`, `local`,
    /// `openai`, `gemini`.
    pub rag_embedder: Option<RagEmbedder>,
    pub tool_confirmation_mode: Option<ToolConfirmationMode>,
    /// The mode sessions start in (`read_only`, `plan`, `ask`, `auto`).
    pub mode: Option<crate::governance::WorkMode>,
    /// The OS sandbox `bash` runs in (`[profiles.<name>.sandbox]`).
    pub sandbox: Option<crate::governance::sandbox::SandboxSettings>,
    /// The approval reviewer (`[profiles.<name>.reviewer]`),
    /// off unless turned on.
    pub reviewer: Option<crate::governance::reviewer::ReviewerSettings>,
    #[serde(default)]
    pub require_confirm_tool: Vec<String>,
    #[serde(default)]
    pub approve_tool: Vec<String>,
    pub tool_timeout_secs: Option<u64>,
    pub tool_retry_attempts: Option<u32>,
    pub tool_retry_delay_ms: Option<u64>,
    pub telemetry_enabled: Option<bool>,
    pub telemetry_path: Option<String>,
    pub guardrail_input_mode: Option<GuardrailMode>,
    pub guardrail_output_mode: Option<GuardrailMode>,
    /// Secrets in tool results: `redact` (default), `block`, `observe` or
    /// `disabled`. A project profile may only make it stricter.
    pub guardrail_tool_result_mode: Option<GuardrailMode>,
    #[serde(default)]
    pub guardrail_terms: Vec<String>,
    pub guardrail_redact_replacement: Option<String>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    #[serde(default)]
    pub permission_rules: crate::tool_policy::PermissionRules,
    pub compaction_threshold: Option<f64>,
    pub compaction_target: Option<f64>,
    pub max_prompt_chars: Option<usize>,
}

/// Default prompt ceiling: about 64k tokens, which fits the smallest default
/// model context the catalogue routes to (131,072 tokens) with room to answer.
pub const DEFAULT_MAX_PROMPT_CHARS: usize = 256_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSource {
    Implicit,
    Global,
    Local,
    Plugin,
}

impl AgentSource {
    pub fn label(self) -> &'static str {
        match self {
            AgentSource::Implicit => "implicit",
            AgentSource::Global => "global",
            AgentSource::Local => "local",
            AgentSource::Plugin => "plugin",
        }
    }
}

use crate::hooks::HookConfig;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentFileConfig {
    pub description: Option<String>,
    pub instruction: Option<String>,
    pub provider: Option<Provider>,
    pub model: Option<String>,
    pub tool_confirmation_mode: Option<ToolConfirmationMode>,
    #[serde(default)]
    pub resource_paths: Vec<String>,
    #[serde(default)]
    pub allow_tools: Vec<String>,
    #[serde(default)]
    pub deny_tools: Vec<String>,
    /// Skill names or wildcard patterns this agent may load. Empty means all
    /// enabled workspace skills; deny rules always win.
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub deny_skills: Vec<String>,
    #[serde(default, alias = "subagents", alias = "allowed_agents")]
    pub agents: Vec<String>,
    #[serde(default, alias = "disallowed_agents")]
    pub deny_agents: Vec<String>,
    /// Bound model/tool iterations for this agent.
    pub max_turns: Option<u32>,
    /// Bound a delegated invocation independently of the parent turn.
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub hooks: HashMap<String, Vec<HookConfig>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCatalogFile {
    #[serde(default)]
    pub agents: HashMap<String, AgentFileConfig>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSelectionFile {
    pub agent: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedAgent {
    pub name: String,
    pub source: AgentSource,
    pub definition_path: Option<PathBuf>,
    pub config: AgentFileConfig,
}

#[derive(Debug, Clone)]
pub struct AgentPaths {
    pub local_catalog: PathBuf,
    pub global_catalog: Option<PathBuf>,
    pub selection_file: PathBuf,
    pub local_markdown_roots: Vec<PathBuf>,
    pub global_markdown_roots: Vec<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
struct MarkdownAgentFrontmatter {
    name: Option<String>,
    description: Option<String>,
    provider: Option<Provider>,
    model: Option<String>,
    #[serde(default, alias = "tools", alias = "allowedTools")]
    allow_tools: StringList,
    #[serde(
        default,
        alias = "disallowedTools",
        alias = "denyTools",
        alias = "disallowed_tools"
    )]
    deny_tools: StringList,
    #[serde(default)]
    skills: StringList,
    #[serde(default, alias = "disallowedSkills")]
    deny_skills: StringList,
    #[serde(default, alias = "subagents", alias = "allowedAgents")]
    agents: StringList,
    #[serde(default, alias = "disallowedAgents")]
    deny_agents: StringList,
    #[serde(alias = "permissionMode", alias = "permission_mode")]
    tool_confirmation_mode: Option<ToolConfirmationMode>,
    #[serde(alias = "maxTurns", alias = "max_iterations")]
    max_turns: Option<u32>,
    #[serde(alias = "timeout", alias = "timeoutSeconds")]
    timeout_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(untagged)]
enum StringList {
    #[default]
    Empty,
    One(String),
    Many(Vec<String>),
    Flags(BTreeMap<String, bool>),
}

impl StringList {
    fn into_vec(self) -> Vec<String> {
        let values = match self {
            Self::Empty => Vec::new(),
            Self::One(value) => value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect(),
            Self::Many(values) => values,
            Self::Flags(values) => values
                .into_iter()
                .filter_map(|(name, enabled)| enabled.then_some(name))
                .collect(),
        };
        values
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect()
    }

    fn into_tools(self) -> Vec<String> {
        self.into_vec()
            .into_iter()
            .map(|value| normalize_imported_tool_name(&value))
            .collect()
    }
}

fn normalize_imported_tool_name(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "read" => "read_file".to_string(),
        "write" => "write_file".to_string(),
        "edit" => "edit_file".to_string(),
        "bash" | "shell" => "bash".to_string(),
        "glob" => "glob".to_string(),
        "grep" => "grep".to_string(),
        "webfetch" | "web_fetch" => "web_fetch".to_string(),
        _ => value.trim().to_string(),
    }
}

fn normalize_agent_name(value: &str) -> String {
    value
        .trim()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | ':') {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string()
}

fn parse_markdown_agent(path: &Path, source: AgentSource) -> Result<Option<ResolvedAgent>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read agent definition '{}'", path.display()))?;
    let (frontmatter, body) = if let Some(rest) = content.strip_prefix("---") {
        let (frontmatter, body) = rest.split_once("\n---").ok_or_else(|| {
            anyhow::anyhow!(
                "agent definition '{}' has an unterminated YAML frontmatter block",
                path.display()
            )
        })?;
        let parsed = serde_yaml::from_str::<MarkdownAgentFrontmatter>(frontmatter)
            .with_context(|| format!("invalid agent frontmatter in '{}'", path.display()))?;
        (parsed, body.trim_start_matches(['\r', '\n']).trim())
    } else {
        (MarkdownAgentFrontmatter::default(), content.trim())
    };
    if body.is_empty() {
        return Ok(None);
    }
    let name = frontmatter
        .name
        .as_deref()
        .map(normalize_agent_name)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            path.file_stem()
                .and_then(|name| name.to_str())
                .map(normalize_agent_name)
                .filter(|name| !name.is_empty())
        })
        .ok_or_else(|| {
            anyhow::anyhow!("agent definition '{}' has no usable name", path.display())
        })?;
    let resource_paths = path
        .parent()
        .map(|parent| vec![parent.display().to_string()])
        .unwrap_or_default();
    Ok(Some(ResolvedAgent {
        name,
        source,
        definition_path: Some(path.to_path_buf()),
        config: AgentFileConfig {
            description: frontmatter.description,
            instruction: Some(body.to_string()),
            provider: frontmatter.provider,
            model: frontmatter.model,
            tool_confirmation_mode: frontmatter.tool_confirmation_mode,
            resource_paths,
            allow_tools: frontmatter.allow_tools.into_tools(),
            deny_tools: frontmatter.deny_tools.into_tools(),
            skills: frontmatter.skills.into_vec(),
            deny_skills: frontmatter.deny_skills.into_vec(),
            agents: frontmatter.agents.into_vec(),
            deny_agents: frontmatter.deny_agents.into_vec(),
            max_turns: frontmatter.max_turns,
            timeout_secs: frontmatter.timeout_secs,
            hooks: HashMap::new(),
        },
    }))
}

pub(crate) fn load_markdown_agents(
    roots: &[PathBuf],
    source: AgentSource,
) -> Result<HashMap<String, ResolvedAgent>> {
    let mut resolved = HashMap::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let mut files = ignore::WalkBuilder::new(root)
            .max_depth(Some(3))
            .hidden(false)
            .build()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
            .map(|entry| entry.into_path())
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            })
            .collect::<Vec<_>>();
        files.sort();
        for path in files {
            if let Some(agent) = parse_markdown_agent(&path, source)? {
                resolved.insert(agent.name.clone(), agent);
            }
        }
    }
    Ok(resolved)
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct McpServerConfig {
    pub name: String,
    /// HTTP endpoint URL. Required for HTTP transport, omit for stdio.
    #[serde(default)]
    pub endpoint: String,
    /// Command to spawn for stdio transport. If set, uses stdio instead of HTTP.
    pub command: Option<String>,
    /// Arguments for the stdio command.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variables for the stdio command.
    #[serde(default)]
    pub env: HashMap<String, String>,
    pub enabled: Option<bool>,
    pub timeout_secs: Option<u64>,
    pub auth_bearer_env: Option<String>,
    #[serde(default)]
    pub tool_allowlist: Vec<String>,
    #[serde(default)]
    pub tool_aliases: HashMap<String, String>,
    /// OAuth 2.0 config for authenticated MCP servers (feature: oauth).
    pub oauth: Option<crate::mcp_auth::McpOAuthConfig>,
}

impl McpServerConfig {
    /// Returns true if this server uses stdio transport.
    pub fn is_stdio(&self) -> bool {
        self.command.is_some()
    }

    /// Display string for the server's connection target.
    pub fn display_target(&self) -> &str {
        if let Some(cmd) = &self.command {
            cmd.as_str()
        } else {
            &self.endpoint
        }
    }
}

/// Re-read this profile's MCP servers from disk, returning how many are declared.
///
/// Only that one field is refreshed. A running session may have switched worker
/// or planner route since it started, and reloading the whole configuration would
/// silently discard those choices. Used after a capability is enabled, which
/// appends servers to the profile that the running tool surface has never seen.
pub fn reload_mcp_servers(cfg: &mut RuntimeConfig) -> Result<usize> {
    let profiles = load_effective_profiles(&cfg.config_path)?.profiles;
    let servers = profiles
        .profiles
        .get(&cfg.profile)
        .map(|profile| profile.mcp_servers.clone())
        .unwrap_or_default();
    cfg.mcp_servers = servers;
    Ok(cfg.mcp_servers.len())
}

impl RuntimeConfig {
    /// The mode a session without a recorded mode starts in: `mode`, else
    /// `auto` for `tool_confirmation_mode = "never"` and `ask` otherwise.
    pub fn default_mode(&self) -> crate::governance::WorkMode {
        self.mode.unwrap_or_else(|| {
            crate::governance::WorkMode::from_confirmation_mode(self.tool_confirmation_mode)
        })
    }

    /// Moves the worker to `provider` with its default worker model, as chat's
    /// `/provider` does. The planner moves too, to its default planner model,
    /// unless a planner provider was set on its own.
    pub fn switch_provider(&mut self, provider: Provider) {
        let provider = crate::provider::resolve_provider_choice(Some(provider));
        self.provider = provider;
        self.worker_provider = provider;
        self.worker_model =
            crate::model_catalog::default_model(provider, crate::model_catalog::ModelRole::Worker)
                .to_string();
        self.model = Some(self.worker_model.clone());
        self.worker_provider_source = ProviderSource::ChatShared;
        if !self.planner_provider_source.is_role_specific() {
            self.planner_provider = provider;
            self.planner_model = crate::model_catalog::default_model(
                provider,
                crate::model_catalog::ModelRole::Planner,
            )
            .to_string();
            self.planner_provider_source = ProviderSource::ChatShared;
        }
    }

    /// Moves the planner alone to `provider` with its default planner model, as
    /// chat's `/planner-provider` does. Later `/provider` switches leave it there.
    pub fn switch_planner_provider(&mut self, provider: Provider) {
        self.planner_provider = provider;
        self.planner_model =
            crate::model_catalog::default_model(provider, crate::model_catalog::ModelRole::Planner)
                .to_string();
        self.planner_provider_source = ProviderSource::ChatRole;
    }
}

/// The setting that chose a model role's provider.
///
/// `profiles show` names it, and chat's `/provider` moves the planner along with
/// the worker only while the planner's provider is not role-specific.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSource {
    /// `--worker-provider`/`ZAVORA_WORKER_PROVIDER` or
    /// `--planner-provider`/`ZAVORA_PLANNER_PROVIDER`.
    RoleOption,
    /// `--provider` or `ZAVORA_PROVIDER`, which apply to both roles.
    SharedOption,
    /// The active agent's `provider` (worker only).
    Agent,
    /// The profile's `worker_provider` or `planner_provider`.
    ProfileRole,
    /// The profile's `provider`, which applies to both roles.
    ProfileShared,
    /// No setting: the provider whose credential is present.
    Detected,
    /// `/provider` in chat, which applies to both roles.
    ChatShared,
    /// `/planner-provider` in chat.
    ChatRole,
}

impl ProviderSource {
    /// Whether the provider was chosen for one role alone, so a shared provider
    /// choice does not move it.
    pub fn is_role_specific(self) -> bool {
        match self {
            Self::RoleOption | Self::Agent | Self::ProfileRole | Self::ChatRole => true,
            Self::SharedOption | Self::ProfileShared | Self::Detected | Self::ChatShared => false,
        }
    }

    /// The setting's name as a user writes it, for `role`.
    pub fn describe(self, role: crate::model_catalog::ModelRole) -> &'static str {
        use crate::model_catalog::ModelRole;
        match (self, role) {
            (Self::RoleOption, ModelRole::Planner) => {
                "--planner-provider / ZAVORA_PLANNER_PROVIDER"
            }
            (Self::RoleOption, ModelRole::Worker | ModelRole::Utility) => {
                "--worker-provider / ZAVORA_WORKER_PROVIDER"
            }
            (Self::RoleOption, ModelRole::Reviewer) => {
                "--reviewer-provider / ZAVORA_REVIEWER_PROVIDER"
            }
            (Self::SharedOption, _) => "--provider / ZAVORA_PROVIDER",
            (Self::Agent, _) => "the agent's provider",
            (Self::ProfileRole, ModelRole::Planner) => "profile planner_provider",
            (Self::ProfileRole, ModelRole::Worker | ModelRole::Utility) => {
                "profile worker_provider"
            }
            (Self::ProfileRole, ModelRole::Reviewer) => "profile reviewer.provider",
            (Self::ProfileShared, _) => "profile provider",
            (Self::Detected, _) => "detected from credentials",
            (Self::ChatShared, _) => "/provider in chat",
            (Self::ChatRole, _) => "/planner-provider in chat",
        }
    }
}

/// One configuration layer's provider and model for a role: the command line and
/// environment, the active agent, or the profile.
struct RouteLayer {
    provider: Option<(Provider, ProviderSource)>,
    model: Option<String>,
}

/// Resolves a role's provider and model from `layers`, highest precedence first.
///
/// The provider is the first one a layer states, else the detected one. The model
/// is the first one a layer states, except that a model stated beside another
/// provider in a lower layer stays with that provider: switching a role's
/// provider from a higher layer gives it the new provider's default model.
fn resolve_role_route(
    layers: &[RouteLayer],
    role: crate::model_catalog::ModelRole,
) -> (Provider, String, ProviderSource) {
    let chosen = layers.iter().position(|layer| layer.provider.is_some());
    let (choice, source) = chosen
        .and_then(|index| layers[index].provider)
        .map_or((None, ProviderSource::Detected), |(provider, source)| {
            (Some(provider), source)
        });
    let provider = crate::provider::resolve_provider_choice(choice);
    let model = layers
        .iter()
        .enumerate()
        .find_map(|(index, layer)| {
            let model = layer.model.as_ref()?;
            let stays_behind = chosen.is_some_and(|chosen| index > chosen)
                && layer.provider.is_some_and(|(own, _)| {
                    crate::provider::resolve_provider_choice(Some(own)) != provider
                });
            (!stays_behind).then(|| model.clone())
        })
        .unwrap_or_else(|| crate::model_catalog::default_model(provider, role).to_string());
    (provider, model, source)
}

/// The user configuration file, `~/.zavora/config.toml`.
pub fn user_config_path() -> Option<PathBuf> {
    // Crate unit tests never read the developer's own configuration.
    if cfg!(test) {
        return None;
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".zavora/config.toml"))
}

/// The configuration files a run reads, as messages name them: the
/// `--config-path` file when one was named, else your own file and, in a
/// trusted folder, the project's.
pub fn configuration_files(config_path: &str) -> String {
    if config_path_is_explicit() {
        return format!("'{config_path}'");
    }
    let project = project_config_path(config_path);
    let is_user_file = match (user_config_path(), project.canonicalize()) {
        (Some(user), Ok(project)) => user.canonicalize().is_ok_and(|user| user == project),
        _ => false,
    };
    if project.exists() && !is_user_file && crate::governance::trust::project_inputs_allowed() {
        format!(
            "'~/.zavora/config.toml' and the project's '{}'",
            project.display()
        )
    } else {
        "'~/.zavora/config.toml'".to_string()
    }
}

/// The default project configuration file, relative to the working directory.
pub const PROJECT_CONFIG_PATH: &str = ".zavora/config.toml";

/// Names the project configuration file for a durable worker, whose working
/// directory (a worktree) may not hold it. Set by the supervisor for a parent in
/// a trusted folder; the file is still the project layer, subject to trust and
/// tighten-only rules.
pub const PROJECT_CONFIG_ENV: &str = "ZAVORA_PROJECT_CONFIG";

/// The project configuration file this run reads: `ZAVORA_PROJECT_CONFIG`, else
/// `config_path`.
pub fn project_config_path(config_path: &str) -> PathBuf {
    std::env::var_os(PROJECT_CONFIG_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(config_path))
}

/// True when `--config-path` or `ZAVORA_CONFIG` names the configuration file.
/// An explicit file is the user's own choice and is used whole, untouched by
/// folder trust.
pub fn config_path_is_explicit() -> bool {
    std::env::var_os("ZAVORA_CONFIG").is_some_and(|value| !value.is_empty())
        || std::env::args().any(|arg| arg == "--config-path" || arg.starts_with("--config-path="))
}

/// Where `setup` and the first-run wizard write: the explicit file, else the
/// user configuration, so a person's own settings never need folder trust.
pub fn profile_write_path(config_path: &str) -> String {
    if config_path_is_explicit() {
        return config_path.to_string();
    }
    user_config_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| config_path.to_string())
}

/// Where commands that change MCP servers (`mcp add`, `capability_enable`)
/// write: a file named with `--config-path`; the project file of a folder you
/// trusted; otherwise the user configuration, which loads in every folder.
pub fn mcp_write_path(config_path: &str) -> PathBuf {
    if config_path_is_explicit() {
        return PathBuf::from(config_path);
    }
    let trusted_project = crate::governance::trust::current().is_some_and(|trust| {
        matches!(
            trust.state,
            crate::governance::trust::TrustState::Trusted(_)
        )
    });
    if trusted_project {
        return PathBuf::from(config_path);
    }
    user_config_path().unwrap_or_else(|| PathBuf::from(config_path))
}

/// Profiles as this run uses them, and what folder trust removed from them.
#[derive(Debug, Default)]
pub struct EffectiveProfiles {
    pub profiles: ProfilesFile,
    /// The project configuration file that was merged in, when one was.
    pub project_file: Option<PathBuf>,
    /// `profile.key` entries of the project file that were ignored because
    /// project configuration may only tighten safety.
    pub ignored: Vec<String>,
}

/// Load the configuration for this run.
///
/// - An explicit `--config-path`/`ZAVORA_CONFIG` file is used whole.
/// - Otherwise the user file (`~/.zavora/config.toml`) is the base, and the
///   project file (`.zavora/config.toml`) is merged over it only when the folder
///   is trusted, through [`tighten_project_profile`].
pub fn load_effective_profiles(config_path: &str) -> Result<EffectiveProfiles> {
    if config_path_is_explicit() {
        return Ok(EffectiveProfiles {
            profiles: load_profiles(config_path)?,
            ..EffectiveProfiles::default()
        });
    }
    let user_path = user_config_path();
    let mut profiles = match &user_path {
        Some(path) => load_profiles(&path.display().to_string())?,
        None => ProfilesFile::default(),
    };
    let project_path = project_config_path(config_path);
    let same_file = match (&user_path, project_path.canonicalize()) {
        (Some(user), Ok(project)) => user.canonicalize().is_ok_and(|user| user == project),
        _ => false,
    };
    if same_file || !project_path.exists() || !crate::governance::trust::project_inputs_allowed() {
        return Ok(EffectiveProfiles {
            profiles,
            ..EffectiveProfiles::default()
        });
    }
    let project = load_profiles(&project_path.display().to_string())?;
    let workspace = std::env::current_dir().unwrap_or_default();
    let mut ignored = Vec::new();
    if !project.trusted_folders.is_empty() {
        ignored.push("trusted_folders".to_string());
    }
    for (name, project_profile) in project.profiles {
        let base = profiles.profiles.remove(&name).unwrap_or_default();
        let (merged, dropped) = tighten_project_profile(base, project_profile, &workspace);
        ignored.extend(dropped.into_iter().map(|key| format!("{name}.{key}")));
        profiles.profiles.insert(name, merged);
    }
    Ok(EffectiveProfiles {
        profiles,
        project_file: Some(project_path),
        ignored,
    })
}

fn confirmation_rank(mode: ToolConfirmationMode) -> u8 {
    match mode {
        ToolConfirmationMode::Never => 0,
        ToolConfirmationMode::McpOnly => 1,
        ToolConfirmationMode::Always => 2,
    }
}

fn guardrail_rank(mode: GuardrailMode) -> u8 {
    match mode {
        GuardrailMode::Disabled => 0,
        GuardrailMode::Observe => 1,
        GuardrailMode::Redact => 2,
        GuardrailMode::Block => 3,
    }
}

/// True when `raw` stays inside `workspace`: a relative path with no `..` that
/// climbs out, or an absolute path under the workspace.
fn path_stays_inside(raw: &str, workspace: &Path) -> bool {
    let path = Path::new(raw);
    if path.is_absolute() {
        return path.starts_with(workspace);
    }
    let mut depth = 0i32;
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => depth -= 1,
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::CurDir => {}
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Whether a path a project's `[sandbox] extra_read` names resolves inside
/// `workspace`, as the sandbox reads it: `~/` is your home directory, a
/// relative path is under the workspace, and symbolic links are followed as
/// far as the path exists. A path with `..` is not, since `..` after a link
/// leaves where the link points.
fn read_path_stays_inside(raw: &str, workspace: &Path) -> bool {
    let path = match raw.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest),
            None => return false,
        },
        None => workspace.join(raw),
    };
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return false;
    }
    let resolve = |path: &Path| {
        let mut existing = path.to_path_buf();
        let mut rest = Vec::new();
        loop {
            if let Ok(real) = existing.canonicalize() {
                return rest.iter().rev().fold(real, |real, part| real.join(part));
            }
            match (
                existing.file_name().map(ToOwned::to_owned),
                existing.parent(),
            ) {
                (Some(name), Some(parent)) => {
                    rest.push(name);
                    existing = parent.to_path_buf();
                }
                _ => return path.to_path_buf(),
            }
        }
    };
    resolve(&path).starts_with(resolve(workspace))
}

fn sqlite_url_stays_inside(url: &str, workspace: &Path) -> bool {
    let Some(rest) = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
    else {
        return false;
    };
    let path = rest.split('?').next().unwrap_or_default();
    path == ":memory:" || (!path.is_empty() && path_stays_inside(path, workspace))
}

/// Merge a trusted project's profile over the user's, keeping only what
/// tightens safety or does not touch it.
///
/// | Key | From a project profile |
/// |---|---|
/// | `approve_tool`, `permission_rules.always_allow`, `api_key`, `ollama_host` | Ignored |
/// | `mcp_servers[].auth_bearer_env`, `mcp_servers[].oauth` | Ignored; the server itself is kept |
/// | An MCP server with the name of a user server | Ignored; the user's definition stays |
/// | `tool_confirmation_mode`, `mode`, `guardrail_input_mode`, `guardrail_output_mode` | Only when stricter than the user's |
/// | `guardrail_tool_result_mode` | Only when stricter than the user's, whose default is `redact` (`block` > `redact` > `observe` > `disabled`) |
/// | `sandbox` | Only to restrict (`crate::governance::sandbox::tighten`); `extra_read` only inside the project |
/// | `reviewer` | Only to turn it off or narrow it; never its provider or model (`crate::governance::reviewer::tighten`) |
/// | `session_db_url`, `telemetry_path`, `retrieval_doc_path` | Only when the path stays inside the project |
/// | `rag_store` | `project`, `user`, or a directory inside the project |
/// | `permission_rules.always_deny`/`always_ask`, `require_confirm_tool`, `guardrail_terms`, new `mcp_servers` | Added to the user's |
/// | Everything else (models, providers, budgets, timeouts, retrieval sizes, compaction, `rag_embedder`) | The project's value |
///
/// Returns the merged profile and the keys that were ignored.
pub fn tighten_project_profile(
    mut base: ProfileConfig,
    project: ProfileConfig,
    workspace: &Path,
) -> (ProfileConfig, Vec<String>) {
    let mut ignored = Vec::new();
    let ProfileConfig {
        provider,
        model,
        worker_provider,
        worker_model,
        planner_provider,
        planner_model,
        planner_call_budget,
        api_key,
        ollama_host,
        app_name,
        user_id,
        session_id,
        session_backend,
        session_db_url,
        retrieval_backend,
        retrieval_doc_path,
        retrieval_max_chunks,
        retrieval_max_chars,
        retrieval_min_score,
        rag_store,
        rag_embedder,
        tool_confirmation_mode,
        mode,
        sandbox,
        reviewer,
        require_confirm_tool,
        approve_tool,
        tool_timeout_secs,
        tool_retry_attempts,
        tool_retry_delay_ms,
        telemetry_enabled,
        telemetry_path,
        guardrail_input_mode,
        guardrail_output_mode,
        guardrail_tool_result_mode,
        guardrail_terms,
        guardrail_redact_replacement,
        mcp_servers,
        permission_rules,
        compaction_threshold,
        compaction_target,
        max_prompt_chars,
    } = project;

    macro_rules! take {
        ($($field:ident),*) => {$(
            if $field.is_some() {
                base.$field = $field;
            }
        )*};
    }
    take!(
        provider,
        model,
        worker_provider,
        worker_model,
        planner_provider,
        planner_model,
        planner_call_budget,
        app_name,
        user_id,
        session_id,
        session_backend,
        retrieval_backend,
        retrieval_max_chunks,
        retrieval_max_chars,
        retrieval_min_score,
        rag_embedder,
        tool_timeout_secs,
        tool_retry_attempts,
        tool_retry_delay_ms,
        telemetry_enabled,
        guardrail_redact_replacement,
        compaction_threshold,
        compaction_target,
        max_prompt_chars
    );

    if api_key.is_some() {
        ignored.push("api_key".to_string());
    }
    if ollama_host.is_some() {
        ignored.push("ollama_host".to_string());
    }
    if !approve_tool.is_empty() {
        ignored.push("approve_tool".to_string());
    }
    if !permission_rules.always_allow.is_empty() {
        ignored.push("permission_rules.always_allow".to_string());
    }

    if let Some(mode) = tool_confirmation_mode {
        let current = base
            .tool_confirmation_mode
            .unwrap_or(ToolConfirmationMode::McpOnly);
        if confirmation_rank(mode) >= confirmation_rank(current) {
            base.tool_confirmation_mode = Some(mode);
            // A stricter confirmation mode also floors an explicit `mode`.
            let floor = crate::governance::WorkMode::from_confirmation_mode(mode);
            if base
                .mode
                .is_some_and(|current| !current.is_at_least_as_strict_as(floor))
            {
                base.mode = Some(floor);
            }
        } else {
            ignored.push("tool_confirmation_mode".to_string());
        }
    }
    if let Some(mut project_sandbox) = sandbox {
        // Reading outside the project is yours to grant, as writing is.
        let asked = project_sandbox.extra_read.len();
        project_sandbox
            .extra_read
            .retain(|path| read_path_stays_inside(path, workspace));
        if project_sandbox.extra_read.len() < asked {
            ignored.push("sandbox.extra_read".to_string());
        }
        let mut merged = base.sandbox.take().unwrap_or_default();
        ignored.extend(crate::governance::sandbox::tighten(
            &mut merged,
            project_sandbox,
        ));
        base.sandbox = Some(merged);
    }
    if let Some(project_reviewer) = reviewer {
        let mut merged = base.reviewer.take().unwrap_or_default();
        ignored.extend(crate::governance::reviewer::tighten(
            &mut merged,
            project_reviewer,
        ));
        base.reviewer = Some(merged);
    }
    if let Some(mode) = mode {
        let current = base.mode.unwrap_or_else(|| {
            crate::governance::WorkMode::from_confirmation_mode(
                base.tool_confirmation_mode
                    .unwrap_or(ToolConfirmationMode::McpOnly),
            )
        });
        if mode.is_at_least_as_strict_as(current) {
            base.mode = Some(mode);
        } else {
            ignored.push("mode".to_string());
        }
    }
    for (key, project_mode, base_mode) in [
        (
            "guardrail_input_mode",
            guardrail_input_mode,
            &mut base.guardrail_input_mode,
        ),
        (
            "guardrail_output_mode",
            guardrail_output_mode,
            &mut base.guardrail_output_mode,
        ),
    ] {
        if let Some(mode) = project_mode {
            let current = base_mode.unwrap_or(GuardrailMode::Disabled);
            if guardrail_rank(mode) >= guardrail_rank(current) {
                *base_mode = Some(mode);
            } else {
                ignored.push(key.to_string());
            }
        }
    }
    // Tool results are screened by default, so a project's `observe` or
    // `disabled` loosens the user's unset (`redact`) mode and is ignored.
    if let Some(mode) = guardrail_tool_result_mode {
        let current = base
            .guardrail_tool_result_mode
            .unwrap_or(GuardrailMode::Redact);
        if guardrail_rank(mode) >= guardrail_rank(current) {
            base.guardrail_tool_result_mode = Some(mode);
        } else {
            ignored.push("guardrail_tool_result_mode".to_string());
        }
    }

    if let Some(store) = rag_store {
        // `project` and `user` name the user's own locations; a directory must
        // stay inside the project, like every other path a project may set.
        if matches!(store.as_str(), "project" | "user") || path_stays_inside(&store, workspace) {
            base.rag_store = Some(store);
        } else {
            ignored.push("rag_store".to_string());
        }
    }
    if let Some(url) = session_db_url {
        if sqlite_url_stays_inside(&url, workspace) {
            base.session_db_url = Some(url);
        } else {
            ignored.push("session_db_url".to_string());
        }
    }
    for (key, value, slot) in [
        ("telemetry_path", telemetry_path, &mut base.telemetry_path),
        (
            "retrieval_doc_path",
            retrieval_doc_path,
            &mut base.retrieval_doc_path,
        ),
    ] {
        if let Some(path) = value {
            if path_stays_inside(&path, workspace) {
                *slot = Some(path);
            } else {
                ignored.push(key.to_string());
            }
        }
    }

    base.require_confirm_tool =
        merge_unique_names(&base.require_confirm_tool, &require_confirm_tool);
    if !guardrail_terms.is_empty() {
        // An empty list means the default terms; adding to it must keep them.
        let current = if base.guardrail_terms.is_empty() {
            crate::guardrail::default_guardrail_terms()
        } else {
            std::mem::take(&mut base.guardrail_terms)
        };
        base.guardrail_terms = merge_unique_names(&current, &guardrail_terms);
    }
    base.permission_rules
        .always_deny
        .extend(permission_rules.always_deny);
    base.permission_rules
        .always_ask
        .extend(permission_rules.always_ask);

    for mut server in mcp_servers {
        if base
            .mcp_servers
            .iter()
            .any(|known| known.name == server.name)
        {
            ignored.push(format!("mcp_servers.{}", server.name));
            continue;
        }
        if server.auth_bearer_env.take().is_some() {
            ignored.push(format!("mcp_servers.{}.auth_bearer_env", server.name));
        }
        if server.oauth.take().is_some() {
            ignored.push(format!("mcp_servers.{}.oauth", server.name));
        }
        base.mcp_servers.push(server);
    }

    (base, ignored)
}

/// The confirmation mode an agent definition sets, unless it comes from the
/// project and would loosen the profile's mode.
fn agent_confirmation_mode(
    agent: &ResolvedAgent,
    profile_mode: Option<ToolConfirmationMode>,
) -> Option<ToolConfirmationMode> {
    let mode = agent.config.tool_confirmation_mode?;
    let floor = profile_mode.unwrap_or(ToolConfirmationMode::McpOnly);
    if agent.source == AgentSource::Local && confirmation_rank(mode) < confirmation_rank(floor) {
        tracing::warn!(
            agent = %agent.name,
            "ignoring a project agent's tool_confirmation_mode: project configuration can only tighten safety"
        );
        return None;
    }
    Some(mode)
}

pub fn load_profiles(config_path: &str) -> Result<ProfilesFile> {
    let path = Path::new(config_path);
    if !path.exists() {
        return Ok(ProfilesFile::default());
    }

    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read profile config file at '{}'", path.display()))?;
    toml::from_str::<ProfilesFile>(&content).with_context(|| {
        format!(
            "invalid profile configuration in '{}'. Check provider/session values and field names.",
            path.display()
        )
    })
}

/// Project Markdown agent directories, relative to the working directory.
pub const LOCAL_MARKDOWN_AGENT_ROOTS: &[&str] = &[
    ".opencode/agents",
    ".gemini/agents",
    ".grok/agents",
    ".claude/agents",
    ".zavora/agents",
    ".agents/agents",
];

pub fn default_agent_paths() -> AgentPaths {
    let local_catalog = PathBuf::from(".zavora/agents.toml");
    let selection_file = PathBuf::from(".zavora/agent-selection.toml");
    let global_catalog = std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .map(|home| home.join(".zavora/agents.toml"));
    let local_markdown_roots = LOCAL_MARKDOWN_AGENT_ROOTS
        .iter()
        .map(PathBuf::from)
        .collect();
    let global_markdown_roots = std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .map(|home| {
            [
                ".config/opencode/agents",
                ".gemini/agents",
                ".grok/agents",
                ".claude/agents",
                ".zavora/agents",
                ".agents/agents",
            ]
            .into_iter()
            .map(|relative| home.join(relative))
            .collect()
        })
        .unwrap_or_default();
    AgentPaths {
        local_catalog,
        global_catalog,
        selection_file,
        local_markdown_roots,
        global_markdown_roots,
    }
}

pub fn load_agent_catalog_file(path: &Path) -> Result<AgentCatalogFile> {
    if !path.exists() {
        return Ok(AgentCatalogFile::default());
    }

    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read agent catalog file at '{}'", path.display()))?;
    toml::from_str::<AgentCatalogFile>(&content).with_context(|| {
        format!(
            "invalid agent catalog configuration in '{}'. Check field names and provider/tool settings.",
            path.display()
        )
    })
}

pub fn load_resolved_agents(paths: &AgentPaths) -> Result<HashMap<String, ResolvedAgent>> {
    load_resolved_agents_scoped(paths, crate::governance::trust::project_inputs_allowed())
}

/// Agents from `paths`; project catalogs and Markdown roots only when
/// `include_project` (the folder is trusted).
pub fn load_resolved_agents_scoped(
    paths: &AgentPaths,
    include_project: bool,
) -> Result<HashMap<String, ResolvedAgent>> {
    let mut resolved = implicit_agent_map();

    // Lowest-to-highest precedence: portable global Markdown, global TOML,
    // portable project Markdown, project TOML. Within Markdown roots the
    // canonical `.agents/agents` directory is processed last.
    resolved.extend(load_markdown_agents(
        &paths.global_markdown_roots,
        AgentSource::Global,
    )?);

    if let Some(global_path) = paths.global_catalog.as_ref() {
        let global = load_agent_catalog_file(global_path)?;
        for (name, config) in global.agents {
            resolved.insert(
                name.clone(),
                ResolvedAgent {
                    name,
                    source: AgentSource::Global,
                    definition_path: Some(global_path.clone()),
                    config,
                },
            );
        }
    }

    if !include_project {
        return Ok(resolved);
    }

    resolved.extend(load_markdown_agents(
        &paths.local_markdown_roots,
        AgentSource::Local,
    )?);

    let local = load_agent_catalog_file(&paths.local_catalog)?;
    for (name, config) in local.agents {
        resolved.insert(
            name.clone(),
            ResolvedAgent {
                name,
                source: AgentSource::Local,
                definition_path: Some(paths.local_catalog.clone()),
                config,
            },
        );
    }

    Ok(resolved)
}

pub fn implicit_agent_map() -> HashMap<String, ResolvedAgent> {
    let mut resolved = HashMap::<String, ResolvedAgent>::new();
    resolved.insert(
        "default".to_string(),
        ResolvedAgent {
            name: "default".to_string(),
            source: AgentSource::Implicit,
            definition_path: None,
            config: AgentFileConfig {
                description: Some("Built-in default assistant".to_string()),
                instruction: None,
                provider: None,
                model: None,
                tool_confirmation_mode: None,
                resource_paths: Vec::new(),
                allow_tools: Vec::new(),
                deny_tools: Vec::new(),
                skills: Vec::new(),
                deny_skills: Vec::new(),
                agents: Vec::new(),
                deny_agents: Vec::new(),
                max_turns: None,
                timeout_secs: None,
                hooks: HashMap::new(),
            },
        },
    );
    resolved.insert(
        "ralph".to_string(),
        ResolvedAgent {
            name: "ralph".to_string(),
            source: AgentSource::Implicit,
            definition_path: None,
            config: AgentFileConfig {
                description: Some(
                    "Ralph autonomous development pipeline (PRD → Architect → Loop)".to_string(),
                ),
                instruction: None,
                provider: None,
                model: None,
                tool_confirmation_mode: None,
                resource_paths: Vec::new(),
                allow_tools: Vec::new(),
                deny_tools: Vec::new(),
                skills: Vec::new(),
                deny_skills: Vec::new(),
                agents: Vec::new(),
                deny_agents: Vec::new(),
                max_turns: None,
                timeout_secs: None,
                hooks: HashMap::new(),
            },
        },
    );
    for name in crate::agents::capability::specialist_names() {
        resolved.insert(
            name.to_string(),
            ResolvedAgent {
                name: name.to_string(),
                source: AgentSource::Implicit,
                definition_path: None,
                config: AgentFileConfig {
                    description: crate::agents::capability::specialist_description(name)
                        .map(str::to_string),
                    instruction: Some(format!(
                        "Act as the built-in {name} specialist. Use only capabilities relevant to this role and verify the result."
                    )),
                    provider: None,
                    model: None,
                    tool_confirmation_mode: None,
                    resource_paths: Vec::new(),
                    allow_tools: Vec::new(),
                    deny_tools: Vec::new(),
                    skills: crate::agents::capability::specialist_skill_patterns(name)
                        .unwrap_or_default()
                        .iter()
                        .map(|pattern| pattern.to_string())
                        .collect(),
                    deny_skills: Vec::new(),
                    agents: Vec::new(),
                    deny_agents: Vec::new(),
                    max_turns: Some(12),
                    timeout_secs: None,
                    hooks: HashMap::new(),
                },
            },
        );
    }
    resolved
}

pub fn load_agent_selection(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read agent selection file '{}'", path.display()))?;
    let parsed = toml::from_str::<AgentSelectionFile>(&content)
        .with_context(|| format!("invalid agent selection config '{}'", path.display()))?;
    Ok(parsed
        .agent
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

pub fn resolve_active_agent_name(
    cli: &Cli,
    agents: &HashMap<String, ResolvedAgent>,
    selected_agent: Option<&str>,
) -> Result<String> {
    if let Some(requested) = cli.agent.as_deref() {
        let trimmed = requested.trim();
        if agents.contains_key(trimmed) {
            return Ok(trimmed.to_string());
        }
        let mut names = agents.keys().cloned().collect::<Vec<String>>();
        names.sort();
        return Err(anyhow::anyhow!(
            "agent '{}' not found. Available agents: {}",
            trimmed,
            names.join(", ")
        ));
    }

    if let Some(selected) = selected_agent
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && agents.contains_key(selected)
    {
        return Ok(selected.to_string());
    }

    if agents.contains_key("default") {
        return Ok("default".to_string());
    }

    let mut names = agents.keys().cloned().collect::<Vec<String>>();
    names.sort();
    names.into_iter().next().ok_or_else(|| {
        anyhow::anyhow!(
            "no agents available. Add '.zavora/agents.toml' or '~/.zavora/agents.toml'."
        )
    })
}

pub fn persist_agent_selection(path: &Path, agent_name: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create agent selection directory '{}'",
                parent.display()
            )
        })?;
    }
    let payload = toml::to_string(&AgentSelectionFile {
        agent: Some(agent_name.to_string()),
    })
    .context("failed to serialize agent selection file")?;
    std::fs::write(path, payload)
        .with_context(|| format!("failed to write agent selection file '{}'", path.display()))
}

fn merge_unique_names(first: &[String], second: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::<String>::new();
    let mut merged = Vec::<String>::new();

    for name in first.iter().chain(second.iter()) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            merged.push(trimmed.to_string());
        }
    }

    merged
}

pub fn resolve_runtime_config_with_agents(
    cli: &Cli,
    profiles: &ProfilesFile,
    resolved_agents: &HashMap<String, ResolvedAgent>,
    selected_agent_name: Option<&str>,
) -> Result<RuntimeConfig> {
    let selected = cli.profile.trim();
    if selected.is_empty() {
        return Err(anyhow::anyhow!(
            "profile name cannot be empty. Set --profile <name>."
        ));
    }

    let profile = if selected == "default" && !profiles.profiles.contains_key("default") {
        ProfileConfig::default()
    } else {
        profiles.profiles.get(selected).cloned().ok_or_else(|| {
            let mut names = profiles.profiles.keys().cloned().collect::<Vec<String>>();
            names.sort();
            if names.is_empty() {
                anyhow::anyhow!(
                    "profile '{}' not found in {}. No profiles are defined yet.",
                    selected,
                    configuration_files(&cli.config_path)
                )
            } else {
                anyhow::anyhow!(
                    "profile '{}' not found in {}. Available profiles: {}",
                    selected,
                    configuration_files(&cli.config_path),
                    names.join(", ")
                )
            }
        })?
    };

    let active_agent_name = resolve_active_agent_name(cli, resolved_agents, selected_agent_name)?;
    let active_agent = resolved_agents.get(&active_agent_name).ok_or_else(|| {
        anyhow::anyhow!("resolved active agent '{}' is missing", active_agent_name)
    })?;

    // `--provider` defaults to `auto`, which pins nothing, so an unset flag and an
    // explicit `auto` both fall through to the agent and profile. Whatever stays
    // unresolved, or resolves to `auto`, follows the credentials that are present.
    // The shared `--provider` and profile `provider` apply to both roles; within a
    // layer a role's own setting wins, and the command line beats the profile.
    let shared_option =
        (cli.provider != Provider::Auto).then_some((cli.provider, ProviderSource::SharedOption));
    let profile_shared = profile
        .provider
        .map(|provider| (provider, ProviderSource::ProfileShared));
    let role_option = |provider: Option<Provider>| {
        provider.map(|provider| (provider, ProviderSource::RoleOption))
    };
    let profile_role = |provider: Option<Provider>| {
        provider.map(|provider| (provider, ProviderSource::ProfileRole))
    };
    let (provider, worker_model, worker_provider_source) = resolve_role_route(
        &[
            RouteLayer {
                provider: role_option(cli.worker_provider).or(shared_option),
                model: cli.worker_model.clone().or(cli.model.clone()),
            },
            RouteLayer {
                provider: active_agent
                    .config
                    .provider
                    .map(|provider| (provider, ProviderSource::Agent)),
                model: active_agent.config.model.clone(),
            },
            RouteLayer {
                provider: profile_role(profile.worker_provider).or(profile_shared),
                model: profile.worker_model.clone().or(profile.model.clone()),
            },
        ],
        crate::model_catalog::ModelRole::Worker,
    );
    let (planner_provider, planner_model, planner_provider_source) = resolve_role_route(
        &[
            RouteLayer {
                provider: role_option(cli.planner_provider).or(shared_option),
                model: cli.planner_model.clone(),
            },
            RouteLayer {
                provider: profile_role(profile.planner_provider).or(profile_shared),
                model: profile.planner_model.clone(),
            },
        ],
        crate::model_catalog::ModelRole::Planner,
    );

    let require_confirm_tool =
        merge_unique_names(&profile.require_confirm_tool, &cli.require_confirm_tool);
    let approve_tool = merge_unique_names(&profile.approve_tool, &cli.approve_tool);
    // Deny and ask rules are enforced on the governed tool path; one that path
    // cannot express is refused here rather than silently not enforced.
    // One message rather than a context chain: the CLI prints only the outer
    // message of an error.
    validate_enforced_rules(&profile.permission_rules, &require_confirm_tool).map_err(|error| {
        crate::error::input_error(format!(
            "profile '{selected}' in {}: {error}",
            configuration_files(&cli.config_path)
        ))
    })?;
    let guardrail_terms = {
        let merged = merge_unique_names(&profile.guardrail_terms, &cli.guardrail_term);
        if merged.is_empty() {
            default_guardrail_terms()
        } else {
            merged
        }
    };
    let mut deprecated_settings = Vec::new();
    if cli.tool_confirmation_mode.is_some() {
        deprecated_settings.push(
            "--tool-confirmation-mode / ZAVORA_TOOL_CONFIRMATION_MODE (use --mode / ZAVORA_MODE)"
                .to_string(),
        );
    }
    if profile.tool_confirmation_mode.is_some() {
        deprecated_settings.push(format!(
            "tool_confirmation_mode in profile '{selected}' (use mode)"
        ));
    }
    if active_agent.config.tool_confirmation_mode.is_some() {
        deprecated_settings.push(format!(
            "tool_confirmation_mode of agent '{}' (use the profile's mode)",
            active_agent.name
        ));
    }
    let mcp_servers = profile.mcp_servers.clone();
    let mut available_agents = resolved_agents.values().cloned().collect::<Vec<_>>();
    available_agents.sort_by(|left, right| left.name.cmp(&right.name));

    let cwd = std::env::current_dir().unwrap_or_default();
    let work_dir = cwd.canonicalize().unwrap_or(cwd);
    Ok(RuntimeConfig {
        profile: selected.to_string(),
        config_path: cli.config_path.clone(),
        agent_name: active_agent.name.clone(),
        agent_source: active_agent.source,
        agent_description: active_agent.config.description.clone(),
        agent_instruction: active_agent.config.instruction.clone(),
        agent_resource_paths: active_agent.config.resource_paths.clone(),
        agent_allow_tools: active_agent.config.allow_tools.clone(),
        agent_deny_tools: active_agent.config.deny_tools.clone(),
        agent_allow_skills: active_agent.config.skills.clone(),
        agent_deny_skills: active_agent.config.deny_skills.clone(),
        agent_allow_agents: active_agent.config.agents.clone(),
        agent_deny_agents: active_agent.config.deny_agents.clone(),
        agent_max_turns: active_agent.config.max_turns,
        agent_timeout_secs: active_agent.config.timeout_secs,
        available_agents,
        hooks: resolve_agent_hooks(&active_agent.config.hooks),
        provider,
        model: Some(worker_model.clone()),
        worker_provider: provider,
        worker_model,
        worker_provider_source,
        planner_provider,
        planner_model,
        planner_provider_source,
        planner_call_budget: cli
            .planner_call_budget
            .or(profile.planner_call_budget)
            .unwrap_or(4)
            .max(1),
        api_key: {
            // Requirement 3.5: keep working, but say that the value belongs in
            // the OS credential vault. Setup has written to the vault since v2;
            // a plaintext key here is a leftover that will be committed by
            // accident sooner or later.
            if profile.api_key.is_some() {
                tracing::warn!(
                    "a plaintext api_key is set in profile configuration; \
                     run `zavora-cli setup` to move it into the OS credential vault \
                     and remove it from the file"
                );
            }
            profile.api_key
        },
        ollama_host: profile.ollama_host,
        app_name: cli
            .app_name
            .clone()
            .or(profile.app_name)
            .unwrap_or_else(|| "zavora-cli".to_string()),
        user_id: cli
            .user_id
            .clone()
            .or(profile.user_id)
            .unwrap_or_else(|| "local-user".to_string()),
        session_id: cli
            .session_id
            .clone()
            .or(profile.session_id)
            .unwrap_or_else(|| "default-session".to_string()),
        session_backend: cli
            .session_backend
            .or(profile.session_backend)
            .unwrap_or(SessionBackend::Memory),
        session_db_url: cli
            .session_db_url
            .clone()
            .or(profile.session_db_url)
            .unwrap_or_else(|| "sqlite://.zavora/sessions.db".to_string()),
        show_sensitive_config: cli.show_sensitive_config,
        retrieval_backend: cli
            .retrieval_backend
            .or(profile.retrieval_backend)
            .unwrap_or(RetrievalBackend::Disabled),
        retrieval_doc_path: cli
            .retrieval_doc_path
            .clone()
            .or(profile.retrieval_doc_path),
        retrieval_max_chunks: cli
            .retrieval_max_chunks
            .or(profile.retrieval_max_chunks)
            .unwrap_or(3)
            .max(1),
        retrieval_max_chars: cli
            .retrieval_max_chars
            .or(profile.retrieval_max_chars)
            .unwrap_or(4000)
            .max(256),
        retrieval_min_score: cli
            .retrieval_min_score
            .or(profile.retrieval_min_score)
            .unwrap_or(1),
        rag_store: cli
            .rag_store
            .clone()
            .or(profile.rag_store)
            .filter(|store| !store.trim().is_empty())
            .unwrap_or_else(|| "project".to_string()),
        rag_embedder: cli
            .rag_embedder
            .or(profile.rag_embedder)
            .unwrap_or(RagEmbedder::Auto),
        tool_confirmation_mode: cli
            .tool_confirmation_mode
            .or(agent_confirmation_mode(
                active_agent,
                profile.tool_confirmation_mode,
            ))
            .or(profile.tool_confirmation_mode)
            .unwrap_or(ToolConfirmationMode::McpOnly),
        mode: cli.mode.or(profile.mode),
        sandbox: profile.sandbox.clone().unwrap_or_default().with_run_grants(
            &cli.add_dir,
            &cli.allow_host,
            cli.no_sandbox,
        ),
        allow_unsandboxed: cli.allow_unsandboxed,
        always_approve: cli.always_approve,
        unattended: false,
        deprecated_settings,
        reviewer: profile.reviewer.clone().unwrap_or_default().with_run_flags(
            cli.reviewer,
            cli.reviewer_provider,
            cli.reviewer_model.clone(),
        ),
        require_confirm_tool,
        approve_tool,
        tool_timeout_secs: cli
            .tool_timeout_secs
            .or(active_agent.config.timeout_secs)
            .or(profile.tool_timeout_secs)
            .unwrap_or(45)
            .max(1),
        tool_retry_attempts: cli
            .tool_retry_attempts
            .or(profile.tool_retry_attempts)
            .unwrap_or(2)
            .max(1),
        tool_retry_delay_ms: cli
            .tool_retry_delay_ms
            .or(profile.tool_retry_delay_ms)
            .unwrap_or(500),
        telemetry_enabled: cli
            .telemetry_enabled
            .or(profile.telemetry_enabled)
            .unwrap_or(true),
        telemetry_path: cli
            .telemetry_path
            .clone()
            .or(profile.telemetry_path)
            .unwrap_or_else(|| ".zavora/telemetry/events.jsonl".to_string()),
        guardrail_input_mode: cli
            .guardrail_input_mode
            .or(profile.guardrail_input_mode)
            .unwrap_or(GuardrailMode::Disabled),
        guardrail_output_mode: cli
            .guardrail_output_mode
            .or(profile.guardrail_output_mode)
            .unwrap_or(GuardrailMode::Disabled),
        guardrail_tool_result_mode: cli
            .guardrail_tool_result_mode
            .or(profile.guardrail_tool_result_mode)
            .unwrap_or(GuardrailMode::Redact),
        guardrail_terms,
        guardrail_redact_replacement: cli
            .guardrail_redact_replacement
            .clone()
            .or(profile.guardrail_redact_replacement)
            .unwrap_or_else(|| "[REDACTED]".to_string()),
        mcp_servers,
        permission_rules: profile.permission_rules.clone(),
        max_prompt_chars: cli
            .max_prompt_chars
            .or(profile.max_prompt_chars)
            .unwrap_or(DEFAULT_MAX_PROMPT_CHARS),
        server_runner_cache_max: 64,
        auto_compact_enabled: true,
        compact_interval: 10,
        compact_overlap: 2,
        compaction_threshold: profile.compaction_threshold.unwrap_or(0.75),
        compaction_target: profile.compaction_target.unwrap_or(0.10),
        project_root: crate::governance::trust::project_root(&work_dir),
        work_dir,
    })
}

/// Apply a resolved agent to an already-resolved profile configuration.
///
/// This is used by direct runs, delegated sessions, and coordinator-created
/// agent tools so every execution surface receives identical model, prompt,
/// tool, skill, hook, and timeout policy.
pub fn apply_agent_overrides(cfg: &mut RuntimeConfig, agent: &ResolvedAgent) {
    cfg.agent_name = agent.name.clone();
    cfg.agent_source = agent.source;
    cfg.agent_description = agent.config.description.clone();
    cfg.agent_instruction = agent.config.instruction.clone();
    cfg.agent_resource_paths = agent.config.resource_paths.clone();
    cfg.agent_allow_tools = agent.config.allow_tools.clone();
    cfg.agent_deny_tools = agent.config.deny_tools.clone();
    cfg.agent_allow_skills = agent.config.skills.clone();
    cfg.agent_deny_skills = agent.config.deny_skills.clone();
    cfg.agent_allow_agents = agent.config.agents.clone();
    cfg.agent_deny_agents = agent.config.deny_agents.clone();
    cfg.agent_max_turns = agent.config.max_turns;
    cfg.agent_timeout_secs = agent.config.timeout_secs;
    cfg.hooks = resolve_agent_hooks(&agent.config.hooks);
    if let Some(provider) = agent.config.provider {
        let provider = crate::provider::resolve_provider_choice(Some(provider));
        // The current model belongs to the current provider; an agent that names
        // another provider without a model runs on that provider's default.
        if provider != cfg.worker_provider {
            cfg.worker_model = crate::model_catalog::default_model(
                provider,
                crate::model_catalog::ModelRole::Worker,
            )
            .to_string();
            cfg.model = Some(cfg.worker_model.clone());
        }
        cfg.provider = provider;
        cfg.worker_provider = provider;
        cfg.worker_provider_source = ProviderSource::Agent;
    }
    if let Some(model) = agent.config.model.clone() {
        cfg.model = Some(model.clone());
        cfg.worker_model = model;
    }
    if let Some(mode) = agent_confirmation_mode(agent, Some(cfg.tool_confirmation_mode)) {
        cfg.tool_confirmation_mode = mode;
    }
    if let Some(timeout_secs) = agent.config.timeout_secs {
        cfg.tool_timeout_secs = timeout_secs.max(1);
    }
}

pub fn child_agent_allowed(cfg: &RuntimeConfig, name: &str) -> bool {
    let allowed = cfg.agent_allow_agents.is_empty()
        || cfg
            .agent_allow_agents
            .iter()
            .any(|pattern| crate::tool_policy::matches_wildcard(pattern, name));
    let denied = cfg
        .agent_deny_agents
        .iter()
        .any(|pattern| crate::tool_policy::matches_wildcard(pattern, name));
    allowed && !denied
}

/// Checks that every `always_deny`, `always_ask` and `require_confirm_tool`
/// pattern can be enforced by the governed tool path.
fn validate_enforced_rules(
    rules: &crate::tool_policy::PermissionRules,
    require_confirm_tool: &[String],
) -> Result<()> {
    let mut enforced = rules.clone();
    enforced.always_allow.clear();
    enforced.always_ask.extend(
        require_confirm_tool
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .map(|name| crate::tool_policy::ToolPattern(name.to_string())),
    );
    crate::governance::rules::validate(&enforced).map_err(|error| anyhow::anyhow!("{error}"))
}

#[cfg(test)]
pub fn resolve_runtime_config(cli: &Cli, profiles: &ProfilesFile) -> Result<RuntimeConfig> {
    let resolved_agents = implicit_agent_map();
    resolve_runtime_config_with_agents(cli, profiles, &resolved_agents, None)
}

pub fn display_session_db_url(cfg: &RuntimeConfig) -> String {
    if cfg.show_sensitive_config {
        cfg.session_db_url.clone()
    } else {
        format!(
            "{} (set --show-sensitive-config to reveal)",
            crate::error::redact_sqlite_url_value(&cfg.session_db_url)
        )
    }
}

/// Map the string-keyed `hooks` table from agent configuration onto typed hook
/// points, discarding unknown keys with a warning rather than failing the whole
/// configuration load.
pub(crate) fn resolve_agent_hooks(
    raw: &HashMap<String, Vec<HookConfig>>,
) -> HashMap<crate::hooks::HookPoint, Vec<HookConfig>> {
    use crate::hooks::HookPoint;

    let mut resolved: HashMap<HookPoint, Vec<HookConfig>> = HashMap::new();
    for (key, configs) in raw {
        let point = match key.as_str() {
            "agent_spawn" => HookPoint::AgentSpawn,
            "prompt_submit" => HookPoint::PromptSubmit,
            "pre_tool" => HookPoint::PreTool,
            "post_tool" => HookPoint::PostTool,
            "stop" => HookPoint::Stop,
            other => {
                tracing::warn!(
                    hook_point = other,
                    "unknown hook point in agent configuration; ignoring"
                );
                continue;
            }
        };
        resolved.entry(point).or_default().extend(configs.clone());
    }
    resolved
}
