use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::capabilities::CapabilityCategory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Auto,
    Gemini,
    Openai,
    Anthropic,
    Deepseek,
    Groq,
    Ollama,
    Meta,
    Baseten,
}

/// A value as the command line and configuration spell it (`mcp-only`,
/// `redact`, `sqlite`), for output people read.
///
/// # Example
///
/// ```
/// use zavora_cli::cli::{SessionBackend, spelled};
/// assert_eq!(spelled(SessionBackend::Memory), "memory");
/// ```
pub fn spelled<T: ValueEnum>(value: T) -> String {
    value
        .to_possible_value()
        .map(|possible| possible.get_name().to_string())
        .unwrap_or_default()
}

impl std::fmt::Display for Provider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Auto => "Auto",
            Self::Gemini => "Gemini",
            Self::Openai => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Deepseek => "DeepSeek",
            Self::Groq => "Groq",
            Self::Ollama => "Ollama",
            Self::Meta => "Meta Muse",
            Self::Baseten => "Baseten (Meta Muse)",
        })
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum WorkflowMode {
    Single,
    Sequential,
    Parallel,
    Loop,
    Graph,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionBackend {
    Memory,
    Sqlite,
}

/// Automatic prompt retrieval from one document. Deprecated: `zavora-cli rag
/// ingest` and the agent's `rag_search` tool replace it (docs/RAG.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RetrievalBackend {
    Disabled,
    Local,
    Semantic,
}

/// The embedder that turns text into vectors for the RAG index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RagEmbedder {
    /// The index's own embedder when it is local; for a new index, `local` when
    /// this build has it, else `lexical`.
    Auto,
    /// Keyword vectors computed in process: no network, no model, no key.
    Lexical,
    /// The `BAAI/bge-small-en-v1.5` sentence model run in process (cargo feature
    /// `rag-local`); downloaded once, then offline.
    Local,
    /// OpenAI `text-embedding-3-small` (`OPENAI_API_KEY`); text is sent to OpenAI.
    Openai,
    /// Gemini `gemini-embedding-2` at 768 dimensions (`GOOGLE_API_KEY`); text is
    /// sent to Google.
    Gemini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolConfirmationMode {
    Never,
    McpOnly,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuardrailMode {
    Disabled,
    Observe,
    Block,
    Redact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    Text,
    Json,
    #[value(alias = "jsonl", alias = "streaming-json")]
    StreamJson,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RalphPhase {
    Prd,
    Architect,
    Loop,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommands {
    #[command(about = "List configured profiles and highlight the active profile")]
    List,
    #[command(about = "Show the active profile's resolved runtime settings")]
    Show,
}

#[derive(Debug, Subcommand)]
pub enum AgentCommands {
    #[command(about = "List available agents from local/global catalogs")]
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show resolved agent configuration")]
    Show {
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Select active agent for this workspace")]
    Select {
        #[arg(long)]
        name: String,
    },
    #[command(about = "Run one task with a named specialist agent")]
    Run {
        #[arg(long)]
        name: String,
        task: Vec<String>,
    },
    #[command(about = "Run the same task across named agents concurrently")]
    Parallel {
        #[arg(long = "agent", required = true)]
        agents: Vec<String>,
        #[arg(long, default_value_t = 4)]
        max_concurrency: usize,
        task: Vec<String>,
    },
    #[command(about = "Start a durable subagent run in the background")]
    Spawn {
        #[arg(long)]
        name: String,
        #[arg(long)]
        parent_run_id: Option<String>,
        #[arg(long, default_value_t = false)]
        worktree: bool,
        task: Vec<String>,
    },
    #[command(about = "List durable subagent runs")]
    Runs {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show one durable subagent run")]
    Status {
        run_id: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Send a follow-up message to a durable subagent")]
    Send {
        run_id: String,
        message: Vec<String>,
    },
    #[command(about = "Wait for a durable subagent run to finish or to wait for approval")]
    Wait {
        run_id: String,
        #[arg(long, default_value_t = 300)]
        timeout_secs: u64,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Cancel a durable subagent run")]
    Cancel { run_id: String },
    #[command(
        about = "Start a durable subagent run over as a new linked run (`resume` continues a run waiting for approval)"
    )]
    Retry {
        run_id: String,
        #[arg(long, default_value_t = false)]
        worktree: bool,
    },
    #[command(
        about = "Continue a run waiting for approval once a person has decided every held call"
    )]
    Resume { run_id: String },
    #[command(about = "Read the structured event stream for a subagent run")]
    Events {
        run_id: String,
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long, default_value_t = false)]
        follow: bool,
    },
    #[command(name = "worktree-remove", about = "Remove a run-owned git worktree")]
    WorktreeRemove {
        run_id: String,
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    #[command(hide = true)]
    Worker {
        #[arg(long)]
        run_id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum TeamCommands {
    #[command(about = "List built-in, user, and workspace team definitions")]
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show a portable team definition and its exact topology")]
    Show {
        name: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Validate team policy, topology, and local agent bindings")]
    Validate {
        name: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Print a team's nodes and governed relationships")]
    Topology {
        name: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Run a governed ADK-Rust team")]
    Run { name: String, task: Vec<String> },
    #[command(about = "Print the portable Zavora/ADK team JSON Schema")]
    Schema,
}

#[derive(Debug, Subcommand)]
pub enum CapabilityCommands {
    #[command(about = "List live skills alongside bundled capability recipes")]
    List {
        #[arg(long, value_enum)]
        category: Option<CapabilityCategory>,
        #[arg(long, default_value_t = false)]
        enabled: bool,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Search capability packs, bundled servers, and skills")]
    Search {
        query: Vec<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show one capability pack")]
    Info {
        id: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Enable a capability pack for this workspace")]
    Enable { id: String },
    #[command(about = "Disable a capability pack for this workspace")]
    Disable { id: String },
}

#[derive(Debug, Subcommand)]
pub enum EssentialCommands {
    #[command(about = "Show built-in and managed essential capability readiness")]
    Status {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Run an essential MCP server over stdio", hide = true)]
    Serve { server: String },
}

#[derive(Debug, Subcommand)]
pub enum McpCommands {
    #[command(about = "Browse Zavora's curated MCP server catalog")]
    Catalog {
        query: Vec<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Add a curated MCP server to the active profile")]
    Add { server: String },
    #[command(about = "Remove an MCP server from the active profile")]
    Remove { server: String },
    #[command(about = "Enable an MCP server in the active profile")]
    Enable { server: String },
    #[command(about = "Disable an MCP server in the active profile")]
    Disable { server: String },
    #[command(about = "Authenticate an OAuth-enabled MCP server")]
    Auth { server: String },
    #[command(about = "List MCP servers configured for the active profile")]
    List,
    #[command(about = "Discover MCP tools from configured servers (or a specific server)")]
    Discover {
        #[arg(long)]
        server: Option<String>,
    },
    #[command(about = "Show resolved configuration for one MCP server")]
    Info { server: String },
    #[command(about = "Diagnose MCP server configuration and connectivity")]
    Doctor {
        #[arg(long)]
        server: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "List or read resources published by an MCP server")]
    Resources {
        server: String,
        #[arg(long)]
        uri: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "List or resolve prompts published by an MCP server")]
    Prompts {
        server: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        arguments: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show MCP 2026 protocol and client support status")]
    Protocol {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(
        about = "Run as an MCP server over stdio, exposing the file, shell and built-in tools under the session's mode; a call that needs approval is asked through elicitation or held"
    )]
    Serve,
}

#[derive(Debug, Subcommand)]
pub enum SessionCommands {
    #[command(about = "List all sessions for the current app/user")]
    List,
    #[command(about = "Show events for a specific session")]
    Show {
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long, default_value_t = 20)]
        recent: usize,
    },
    #[command(about = "Delete a session (requires --force)")]
    Delete {
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    #[command(
        about = "Prune old sessions, keeping N most recent (requires --force unless --dry-run)"
    )]
    Prune {
        #[arg(long, default_value_t = 20)]
        keep: usize,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        #[arg(long, default_value_t = false)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillCommands {
    #[command(about = "Search the Zavora skill registry")]
    Search {
        query: Vec<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "List discovered standard and compatible workspace skills")]
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show one resolved skill and its source")]
    Info {
        name: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Validate a SKILL.md file or skill directory")]
    Validate {
        path: PathBuf,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Install a skill from the Zavora registry, a directory, or Git")]
    Install {
        source: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
        #[arg(long, default_value_t = false)]
        link: bool,
    },
    #[command(about = "Link a local skill directory for live development")]
    Link {
        source: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Update one installed skill, or every managed skill")]
    Update {
        name: Option<String>,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Enable an installed skill")]
    Enable {
        name: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Disable an installed skill")]
    Disable {
        name: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Uninstall a managed skill or unlink a linked skill")]
    Uninstall {
        name: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionScope {
    Workspace,
    User,
}

impl std::fmt::Display for ExtensionScope {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Workspace => "workspace",
            Self::User => "user",
        })
    }
}

#[derive(Debug, Subcommand)]
pub enum PluginCommands {
    #[command(about = "List normalized plugins and extensions from every supported ecosystem")]
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show a plugin's normalized manifest and contributed components")]
    Info {
        name: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Validate a Zavora, Codex, Claude, Gemini, Grok, or OpenCode package")]
    Validate {
        path: PathBuf,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Install a plugin from a directory or Git repository")]
    Install {
        source: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
        #[arg(long, default_value_t = false)]
        link: bool,
    },
    #[command(about = "Link a local plugin directory for live development")]
    Link {
        source: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Update one installed plugin, or every managed plugin")]
    Update {
        name: Option<String>,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Enable an installed plugin")]
    Enable {
        name: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Disable an installed plugin")]
    Disable {
        name: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Uninstall a managed plugin or unlink a linked plugin")]
    Uninstall {
        name: String,
        #[arg(long, value_enum, default_value_t = ExtensionScope::Workspace)]
        scope: ExtensionScope,
    },
    #[command(about = "Diagnose manifests, paths, executable entrypoints, and runtime components")]
    Doctor {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

/// `zavora-cli approvals`: the calls held for approval in this session by a
/// headless `ask`, `server serve` or `mcp serve`, or by a background agent
/// (`--run`).
#[derive(Debug, Clone, Subcommand)]
pub enum ApprovalCommands {
    /// List the held calls of the session (`--session-id` picks another, `--run` a background agent's)
    List {
        /// A background agent run whose held calls to list instead of the session's
        #[arg(long, value_name = "RUN_ID")]
        run: Option<String>,
    },
    /// Approve held call N (a number from `list`, its id, or its fingerprint)
    Approve {
        call: String,
        /// The background agent run that holds the call
        #[arg(long, value_name = "RUN_ID")]
        run: Option<String>,
    },
    /// Deny held call N (number, id or fingerprint), with an optional reason the model sees
    Deny {
        call: String,
        #[arg(long)]
        reason: Option<String>,
        /// The background agent run that holds the call
        #[arg(long, value_name = "RUN_ID")]
        run: Option<String>,
    },
    /// Continue the session: decided calls run or are refused, then the model goes on
    Resume,
}

#[derive(Debug, Subcommand)]
pub enum TrustCommands {
    #[command(about = "Show whether this folder is trusted and what it would activate")]
    Show {
        /// Project folder (default: the working directory).
        path: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Trust a folder: its project configuration loads from now on")]
    Grant {
        /// Project folder (default: the working directory).
        path: Option<PathBuf>,
    },
    #[command(about = "Forget a folder's trust decision; it is untrusted until trusted again")]
    Revoke {
        /// Project folder (default: the working directory).
        path: Option<PathBuf>,
    },
    #[command(about = "List every folder with a recorded trust decision")]
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum InstructionCommands {
    #[command(about = "List active and deferred project instruction sources")]
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Show the exact resolved project instruction context")]
    Show {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RagCommands {
    #[command(
        about = "Add or update files and directories in the project's RAG index (no path: the ones ingested before)"
    )]
    Ingest {
        /// Files or directories. Directories honour .gitignore and skip hidden,
        /// binary, secret, lock and files over 1 MiB. Unchanged files are skipped;
        /// files removed under a directory are dropped from the index.
        paths: Vec<PathBuf>,
    },
    #[command(about = "Show the index: location, embedder, files, chunks, and files changed since")]
    Status {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "List the indexed files")]
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Search the index the way the agent's rag_search tool does")]
    Search {
        query: String,
        /// Most passages to show.
        #[arg(long, default_value_t = 5)]
        top_k: usize,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    #[command(about = "Delete the index (the files themselves are untouched)")]
    Clear,
}

#[derive(Debug, Subcommand)]
pub enum TelemetryCommands {
    #[command(about = "Summarize telemetry events from a JSONL stream")]
    Report {
        #[arg(long)]
        path: Option<String>,
        #[arg(long, default_value_t = 5000)]
        limit: usize,
    },
}

#[derive(Debug, Subcommand)]
pub enum EvalCommands {
    #[command(about = "Run eval dataset and emit quality/benchmark report")]
    Run {
        #[arg(long)]
        dataset: Option<String>,
        #[arg(long)]
        output: Option<String>,
        #[arg(long, default_value_t = 100)]
        benchmark_iterations: usize,
        #[arg(long, default_value_t = 0.80)]
        fail_under: f64,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServerCommands {
    #[command(
        about = "Run HTTP server mode for health, ask, and A2A endpoints (held calls answer 409; /v1/approvals decides them)"
    )]
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8787)]
        port: u16,
    },
    #[command(about = "Run local A2A contract smoke check")]
    A2aSmoke,
}

const CLI_EXAMPLES: &str = "Examples:\n\
  zavora-cli ask \"Design a Rust CLI with release-based milestones\"\n\
  zavora-cli ask --output-format json \"Summarize this repository\"\n\
  git diff | zavora-cli ask --output-format stream-json \"Review this patch\"\n\
  zavora-cli ask --file README.md --file Cargo.toml \"Compare the project metadata\"\n\
  zavora-cli --worker-provider anthropic --worker-model claude-sonnet-5-5 chat\n\
  zavora-cli workflow sequential \"Plan a v0.2.0 rollout\"\n\
  zavora-cli --session-backend sqlite --session-db-url sqlite://.zavora/sessions.db sessions list\n\
  zavora-cli --session-backend sqlite --session-db-url sqlite://.zavora/sessions.db sessions prune --keep 20 --dry-run\n\
  zavora-cli agents list\n\
  zavora-cli agents run --name research_agent \"Compare the primary sources\"\n\
  zavora-cli agents parallel --agent developer_agent --agent reviewer_agent \"Assess this change\"\n\
  zavora-cli agents spawn --name developer_agent --worktree \"Implement the change\"\n\
  zavora-cli agents runs\n\
  zavora-cli agents send <run-id> \"Also run the integration tests\"\n\
  zavora-cli agents wait <run-id>\n\
  zavora-cli teams list\n\
  zavora-cli teams topology frontier-delivery --json\n\
  zavora-cli teams run frontier-delivery \"Implement and independently verify the change\"\n\
  zavora-cli instructions show --json\n\
  zavora-cli rag ingest docs src\n\
  zavora-cli rag search \"where are backups stored\"\n\
  zavora-cli skills search device\n\
  zavora-cli skills install device-fleet-management\n\
  zavora-cli plugins validate ./my-plugin\n\
  zavora-cli capabilities list --category productivity\n\
  zavora-cli capabilities enable productivity.office\n\
  zavora-cli mcp catalog office\n\
  zavora-cli mcp add docx-mcp\n\
  zavora-cli mcp list\n\
  zavora-cli mcp discover --server ops-tools\n\
  zavora-cli mcp resources ops-tools\n\
  zavora-cli mcp protocol --json\n\
  zavora-cli --mode plan ask \"Plan the release checklist\"\n\
  zavora-cli --approve-tool write_file --approve-tool 'bash:cargo test*' ask \"Fix the failing test\"\n\
  zavora-cli --guardrail-input-mode observe --guardrail-output-mode redact ask \"Review this draft\"\n\
  zavora-cli trust show\n\
  zavora-cli trust grant\n\
  zavora-cli --trust ask \"Review the diff\"\n\
  zavora-cli server serve --host 127.0.0.1 --port 8787\n\
  zavora-cli server a2a-smoke\n\
  zavora-cli telemetry report --limit 2000\n\
  zavora-cli eval run --benchmark-iterations 200 --fail-under 0.90\n\
\n\
Switching behavior:\n\
  - Use --agent <name> to select a named agent profile for this invocation.\n\
  - Use --provider (or a credential alone) for both model roles; --worker-provider/--worker-model\n\
    and --planner-provider/--planner-model set one role per invocation.\n\
  - In chat, use /help for command discovery and /capabilities, /mcps, /skills, /plugins, /agents, /teams, /inspect, /doctor.\n\
  - A folder's own configuration (.zavora/config.toml, agents, hooks, skills, plugins, MCP servers,\n\
    AGENTS.md and similar) loads only once the folder is trusted: `zavora-cli trust grant`, the\n\
    first interactive start's prompt, or --trust / ZAVORA_TRUST_WORKSPACE=1 for one run.\n\
  - In chat, /freeze [reason] stops every tool and model call in the process until /unfreeze;\n\
    `server serve` offers POST /v1/admin/freeze and /v1/admin/unfreeze.";

#[derive(Debug, Parser)]
#[command(name = "zavora-cli")]
// Taken from `CARGO_PKG_VERSION`, so `--version` cannot drift from the package.
// Without it clap declines the flag entirely, which is the first thing anyone runs
// against a released binary and the first thing packaging scripts read.
#[command(version)]
#[command(about = "Rust CLI agent shell built on ADK-Rust")]
#[command(after_long_help = CLI_EXAMPLES)]
pub struct Cli {
    /// Output contract for model-running commands.
    #[arg(
        short = 'o',
        long,
        global = true,
        env = "ZAVORA_OUTPUT_FORMAT",
        value_enum,
        default_value_t = OutputFormat::Text
    )]
    pub output_format: OutputFormat,

    /// Append a UTF-8 file to the prompt. May be repeated.
    #[arg(short = 'f', long = "file", global = true)]
    pub input_files: Vec<PathBuf>,

    /// Read prompt context from stdin, even when stdin is a terminal.
    #[arg(long, global = true, conflicts_with = "no_stdin")]
    pub stdin: bool,

    /// Never consume piped stdin automatically.
    #[arg(long, global = true, conflicts_with = "stdin")]
    pub no_stdin: bool,

    /// Approve every call that needs approval, including MCP tools and calls a
    /// `permission_rules.always_ask` rule holds. Deny rules, the mode's denials
    /// (PLAN, READ-ONLY), protected paths and the kill switch still refuse; the
    /// sandbox stays on, and a retry on the host also needs --allow-unsandboxed.
    /// A call already held for a decision is not answered by it: decide it
    /// with `zavora-cli approvals approve N` or `approvals deny N`.
    #[arg(long, global = true, alias = "yolo")]
    pub always_approve: bool,

    /// Trust this folder for this run only, so its project configuration
    /// (`.zavora/config.toml`, agents, hooks, skills, plugins, MCP servers,
    /// instruction files, teams) loads without a recorded decision. For CI.
    /// Same as `ZAVORA_TRUST_WORKSPACE=1`.
    #[arg(long, global = true)]
    pub trust: bool,

    /// Provider for both the worker and the planner; `--worker-provider` and
    /// `--planner-provider` override it for one role. `auto` follows the
    /// credentials that are set (Anthropic first).
    #[arg(long, env = "ZAVORA_PROVIDER", value_enum, default_value_t = Provider::Auto)]
    pub provider: Provider,

    /// Worker model (legacy alias); `--worker-model` takes precedence.
    #[arg(long, env = "ZAVORA_MODEL")]
    pub model: Option<String>,

    /// Worker provider only. Overrides --provider for the worker.
    #[arg(long, env = "ZAVORA_WORKER_PROVIDER", value_enum)]
    pub worker_provider: Option<Provider>,

    /// Model used for routine conversation, tools, and implementation work.
    #[arg(long, env = "ZAVORA_WORKER_MODEL")]
    pub worker_model: Option<String>,

    /// Provider used by the bounded planning specialist. Overrides --provider
    /// for the planner.
    #[arg(long, env = "ZAVORA_PLANNER_PROVIDER", value_enum)]
    pub planner_provider: Option<Provider>,

    /// Strong model used only when a complex task needs a plan or material replan.
    #[arg(long, env = "ZAVORA_PLANNER_MODEL")]
    pub planner_model: Option<String>,

    /// Maximum strong-planner calls allowed during one CLI process (default: 4).
    #[arg(long, env = "ZAVORA_PLANNER_CALL_BUDGET")]
    pub planner_call_budget: Option<u32>,

    /// Agent definition to run as (see `zavora-cli agents list`).
    #[arg(long, env = "ZAVORA_AGENT")]
    pub agent: Option<String>,

    /// Profile in the configuration file.
    #[arg(long, env = "ZAVORA_PROFILE", default_value = "default")]
    pub profile: String,

    /// Profile configuration file. Without it, `~/.zavora/config.toml` is used,
    /// with the project's `.zavora/config.toml` merged over it when the folder is
    /// trusted (tighten-only). A file named here is used whole.
    #[arg(long, env = "ZAVORA_CONFIG", default_value = ".zavora/config.toml")]
    pub config_path: String,

    /// Application name sessions are stored under (default `zavora-cli`).
    #[arg(long, env = "ZAVORA_APP_NAME")]
    pub app_name: Option<String>,

    /// User id sessions are stored under (default `local-user`).
    #[arg(long, env = "ZAVORA_USER_ID")]
    pub user_id: Option<String>,

    /// Session to read and continue (default `default-session`).
    #[arg(long, env = "ZAVORA_SESSION_ID")]
    pub session_id: Option<String>,

    /// Where sessions are kept: `memory` (lost on exit, the default) or `sqlite`.
    #[arg(long, env = "ZAVORA_SESSION_BACKEND", value_enum)]
    pub session_backend: Option<SessionBackend>,

    /// SQLite URL for the `sqlite` backend (default `sqlite://.zavora/sessions.db`).
    #[arg(long, env = "ZAVORA_SESSION_DB_URL")]
    pub session_db_url: Option<String>,

    /// Show session database URLs unredacted in output and errors.
    #[arg(long, env = "ZAVORA_SHOW_SENSITIVE_CONFIG", default_value_t = false)]
    pub show_sensitive_config: bool,

    /// Deprecated: use `zavora-cli rag ingest` and the agent's rag_search tool.
    /// Automatic prompt retrieval: `disabled` (default), `local` or `semantic`.
    #[arg(long, env = "ZAVORA_RETRIEVAL_BACKEND", value_enum)]
    pub retrieval_backend: Option<RetrievalBackend>,

    /// Deprecated with --retrieval-backend. Document file retrieval reads.
    #[arg(long, env = "ZAVORA_RETRIEVAL_DOC_PATH")]
    pub retrieval_doc_path: Option<String>,

    /// Deprecated with --retrieval-backend. Most chunks added to a prompt (default 3).
    #[arg(long, env = "ZAVORA_RETRIEVAL_MAX_CHUNKS")]
    pub retrieval_max_chunks: Option<usize>,

    /// Deprecated with --retrieval-backend. Most characters added (default 4000).
    #[arg(long, env = "ZAVORA_RETRIEVAL_MAX_CHARS")]
    pub retrieval_max_chars: Option<usize>,

    /// Deprecated with --retrieval-backend. Lowest score a chunk needs (default 1).
    #[arg(long, env = "ZAVORA_RETRIEVAL_MIN_SCORE")]
    pub retrieval_min_score: Option<usize>,

    /// Where the RAG index lives: `project` (default, `.zavora/rag/` at the
    /// project root), `user` (`~/.zavora/rag/<project>/`), or a directory.
    #[arg(long, env = "ZAVORA_RAG_STORE")]
    pub rag_store: Option<String>,

    /// Embedder for the RAG index: `auto` (default), `lexical`, `local`,
    /// `openai`, or `gemini`. `openai` and `gemini` send indexed text and
    /// queries to that provider.
    #[arg(long, env = "ZAVORA_RAG_EMBEDDER", value_enum)]
    pub rag_embedder: Option<RagEmbedder>,

    /// Deprecated (goes in 3.0): use --mode. `never` starts sessions in `auto`,
    /// `mcp-only` in `ask`, and `always` in `ask` with every call asking.
    #[arg(long, env = "ZAVORA_TOOL_CONFIRMATION_MODE", value_enum)]
    pub tool_confirmation_mode: Option<ToolConfirmationMode>,

    /// The mode a session starts in: `read-only`, `plan`, `ask` (BUILD) or
    /// `auto`; see docs/MODES.md. Default: the profile's `mode`, else `ask`.
    #[arg(long, env = "ZAVORA_MODE", value_parser = parse_work_mode)]
    pub mode: Option<crate::governance::WorkMode>,

    /// Make PATH writable inside the OS sandbox for this run, as the workspace
    /// is. May be repeated. See docs/SANDBOX.md.
    #[arg(long = "add-dir", value_name = "PATH")]
    pub add_dir: Vec<String>,

    /// Let sandboxed commands reach HOST:PORT through a proxy for this run
    /// May be repeated; `*.example.com` matches subdomains.
    #[arg(long = "allow-host", value_name = "HOST:PORT")]
    pub allow_host: Vec<String>,

    /// Run `bash` on the host instead of the OS sandbox; every command then
    /// asks. Also the way to use the shell where no sandbox works.
    #[arg(long = "no-sandbox")]
    pub no_sandbox: bool,

    /// Let a run with nobody to ask retry a failed command on the host when an
    /// approval flag (`--always-approve` or a matching `--approve-tool`) also
    /// allows it.
    #[arg(long = "allow-unsandboxed")]
    pub allow_unsandboxed: bool,

    /// Turn the approval reviewer on for this run (`--reviewer=false` turns
    /// it off): a small model answers calls that would otherwise wait for
    /// you, approving, denying or passing each to you. It
    /// never answers deny rules, `always_ask` rules, protected paths or
    /// retries on the host. See docs/APPROVAL_REVIEWER.md.
    #[arg(
        long,
        env = "ZAVORA_REVIEWER",
        value_parser = clap::builder::BoolishValueParser::new(),
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true"
    )]
    pub reviewer: Option<bool>,

    /// The approval reviewer's provider (default: the worker's).
    #[arg(long, env = "ZAVORA_REVIEWER_PROVIDER", value_enum)]
    pub reviewer_provider: Option<Provider>,

    /// The approval reviewer's model (default: the provider's small model,
    /// `claude-haiku-5-5` for Anthropic).
    #[arg(long, env = "ZAVORA_REVIEWER_MODEL")]
    pub reviewer_model: Option<String>,

    /// Tool pattern that asks before every matching call, like
    /// `permission_rules.always_ask` (`bash:git push*`). Content may end in
    /// one `*`; a `*` elsewhere in it is refused. May be repeated.
    #[arg(long, env = "ZAVORA_REQUIRE_CONFIRM_TOOL")]
    pub require_confirm_tool: Vec<String>,

    /// Tool name pattern whose calls are approved when they need approval,
    /// for example `write_file`, `bash:cargo test*` or `mcp:server:tool`.
    /// Never answers an `always_ask` rule or an edit of a protected path, which
    /// only a person or --always-approve answers. Deny rules and the mode's
    /// denials still refuse. A call already held for a decision is not
    /// answered by it: decide it with `zavora-cli approvals`. May be repeated.
    #[arg(long, env = "ZAVORA_APPROVE_TOOL")]
    pub approve_tool: Vec<String>,

    /// Seconds a tool call may run (default 45).
    #[arg(long, env = "ZAVORA_TOOL_TIMEOUT_SECS")]
    pub tool_timeout_secs: Option<u64>,

    /// Attempts for MCP connection and discovery (default 2).
    #[arg(long, env = "ZAVORA_TOOL_RETRY_ATTEMPTS")]
    pub tool_retry_attempts: Option<u32>,

    /// Delay between MCP retries in milliseconds (default 500).
    #[arg(long, env = "ZAVORA_TOOL_RETRY_DELAY_MS")]
    pub tool_retry_delay_ms: Option<u64>,

    /// Write telemetry events (`true` by default).
    #[arg(long, env = "ZAVORA_TELEMETRY_ENABLED", action = clap::ArgAction::Set)]
    pub telemetry_enabled: Option<bool>,

    /// Telemetry JSONL file (default `.zavora/telemetry/events.jsonl`).
    #[arg(long, env = "ZAVORA_TELEMETRY_PATH")]
    pub telemetry_path: Option<String>,

    /// Guardrail on prompts: `disabled` (default), `observe`, `block` or `redact`.
    #[arg(long, env = "ZAVORA_GUARDRAIL_INPUT_MODE", value_enum)]
    pub guardrail_input_mode: Option<GuardrailMode>,

    /// Guardrail on answers: `disabled` (default), `observe`, `block` or `redact`.
    #[arg(long, env = "ZAVORA_GUARDRAIL_OUTPUT_MODE", value_enum)]
    pub guardrail_output_mode: Option<GuardrailMode>,

    /// Secrets in tool results: `redact` (default) replaces each with
    /// `[REDACTED:<kind>]` before the model sees it, `block` withholds the
    /// result, `observe` only reports, `disabled` turns screening off. A
    /// project configuration may only make it stricter.
    #[arg(long, env = "ZAVORA_GUARDRAIL_TOOL_RESULT_MODE", value_enum)]
    pub guardrail_tool_result_mode: Option<GuardrailMode>,

    /// Term the guardrails match, case-insensitively. May be repeated.
    #[arg(long, env = "ZAVORA_GUARDRAIL_TERM")]
    pub guardrail_term: Vec<String>,

    /// Text that replaces a redacted term (default `[REDACTED]`).
    #[arg(long, env = "ZAVORA_GUARDRAIL_REDACT_REPLACEMENT")]
    pub guardrail_redact_replacement: Option<String>,

    /// Largest prompt, in characters, a command accepts after files and stdin
    /// are added (default 256000; 0 removes the limit).
    #[arg(long, env = "ZAVORA_MAX_PROMPT_CHARS")]
    pub max_prompt_chars: Option<usize>,

    /// Log filter, written to stderr (for example `debug` or `info,adk_model=debug`).
    #[arg(long, env = "RUST_LOG", default_value = "error")]
    pub log_filter: String,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    #[command(about = "Run a one-shot prompt and print the final response")]
    Ask { prompt: Vec<String> },
    #[command(about = "Run interactive chat mode")]
    Chat,
    #[command(about = "List model roles, quota pools, and selectable models")]
    Models,
    #[command(
        about = "Run a workflow mode (single, sequential, parallel, loop, graph) for a prompt"
    )]
    Workflow {
        #[arg(value_enum)]
        mode: WorkflowMode,
        prompt: Vec<String>,
        #[arg(long, default_value_t = 4)]
        max_iterations: u32,
    },
    #[command(about = "Generate a release-oriented plan from a product goal")]
    ReleasePlan {
        goal: Vec<String>,
        #[arg(long, default_value_t = 3)]
        releases: u32,
    },
    #[command(about = "Validate provider environment and session backend configuration")]
    Doctor,
    #[command(about = "Run session backend migrations (sqlite only)")]
    Migrate,
    #[command(about = "Inspect profile configuration and active resolved profile state")]
    Profiles {
        #[command(subcommand)]
        command: ProfileCommands,
    },
    #[command(about = "Manage agent catalogs and active agent selection")]
    Agents {
        #[command(subcommand)]
        command: AgentCommands,
    },
    #[command(about = "Discover, validate, inspect, and run governed agent teams")]
    Teams {
        #[command(subcommand)]
        command: TeamCommands,
    },
    #[command(about = "Inspect live capabilities and bundled MCP recipes")]
    Capabilities {
        #[command(subcommand)]
        command: CapabilityCommands,
    },
    #[command(about = "Inspect prepackaged and managed essential capabilities")]
    Essentials {
        #[command(subcommand)]
        command: EssentialCommands,
    },
    #[command(about = "Discover, configure, diagnose, and run MCP servers")]
    Mcp {
        #[command(subcommand)]
        command: McpCommands,
    },
    #[command(about = "Manage session lifecycle (list/show/delete/prune)")]
    Sessions {
        #[command(subcommand)]
        command: SessionCommands,
    },
    #[command(about = "Discover standard and compatible agent skills")]
    Skills {
        #[command(subcommand)]
        command: SkillCommands,
    },
    #[command(
        about = "Install and manage cross-CLI plugins and extensions",
        visible_alias = "extensions"
    )]
    Plugins {
        #[command(subcommand)]
        command: PluginCommands,
    },
    #[command(
        about = "List, approve, deny and resume calls held for approval by ask, server serve, mcp serve or a background agent"
    )]
    Approvals {
        #[command(subcommand)]
        command: ApprovalCommands,
    },
    /// Runs an agent hook for the harness, keeping Zavora's hook contract
    /// (internal; started by the harness, never by a person).
    #[command(name = "hook-shim", hide = true)]
    HookShim {
        /// `pre_tool` or `post_tool`.
        point: String,
        /// The hook's command, run with `bash -c`.
        command: String,
    },
    #[command(
        about = "Show, grant, revoke, or list folder trust (project configuration loads only in trusted folders)"
    )]
    Trust {
        #[command(subcommand)]
        command: TrustCommands,
    },
    #[command(about = "Inspect AGENTS.md, GEMINI.md, and CLAUDE.md context")]
    Instructions {
        #[command(subcommand)]
        command: InstructionCommands,
    },
    #[command(about = "Index project files for retrieval; the agent searches them with rag_search")]
    Rag {
        #[command(subcommand)]
        command: RagCommands,
    },
    #[command(about = "Telemetry utilities and reporting")]
    Telemetry {
        #[command(subcommand)]
        command: TelemetryCommands,
    },
    #[command(about = "Evaluation harness and benchmark suite")]
    Eval {
        #[command(subcommand)]
        command: EvalCommands,
    },
    #[command(about = "Server mode and A2A smoke checks")]
    Server {
        #[command(subcommand)]
        command: ServerCommands,
    },
    #[command(about = "Run the Ralph autonomous development pipeline")]
    Ralph {
        #[arg(required_unless_present = "resume")]
        prompt: Vec<String>,

        #[arg(long, value_enum)]
        phase: Option<RalphPhase>,

        #[arg(long, default_value_t = false)]
        resume: bool,

        #[arg(long)]
        output_dir: Option<String>,
    },
    #[command(about = "Run the interactive provider setup wizard")]
    Setup,
    #[command(about = "Initialize LSP configuration for code intelligence")]
    LspInit,
}

pub fn workflow_mode_label(mode: WorkflowMode) -> &'static str {
    match mode {
        WorkflowMode::Single => "single",
        WorkflowMode::Sequential => "sequential",
        WorkflowMode::Parallel => "parallel",
        WorkflowMode::Loop => "loop",
        WorkflowMode::Graph => "graph",
    }
}

pub fn command_label(command: &Commands) -> String {
    match command {
        Commands::Ask { .. } => "ask".to_string(),
        Commands::Chat => "chat".to_string(),
        Commands::Models => "models".to_string(),
        Commands::Workflow { mode, .. } => format!("workflow.{}", workflow_mode_label(*mode)),
        Commands::ReleasePlan { .. } => "release-plan".to_string(),
        Commands::Doctor => "doctor".to_string(),
        Commands::Migrate => "migrate".to_string(),
        Commands::HookShim { .. } => "hook-shim".to_string(),
        Commands::Approvals { command } => match command {
            ApprovalCommands::List { .. } => "approvals.list".to_string(),
            ApprovalCommands::Approve { .. } => "approvals.approve".to_string(),
            ApprovalCommands::Deny { .. } => "approvals.deny".to_string(),
            ApprovalCommands::Resume => "approvals.resume".to_string(),
        },
        Commands::Trust { command } => match command {
            TrustCommands::Show { .. } => "trust.show".to_string(),
            TrustCommands::Grant { .. } => "trust.grant".to_string(),
            TrustCommands::Revoke { .. } => "trust.revoke".to_string(),
            TrustCommands::List { .. } => "trust.list".to_string(),
        },
        Commands::Profiles { command } => match command {
            ProfileCommands::List => "profiles.list".to_string(),
            ProfileCommands::Show => "profiles.show".to_string(),
        },
        Commands::Agents { command } => match command {
            AgentCommands::List { .. } => "agents.list".to_string(),
            AgentCommands::Show { .. } => "agents.show".to_string(),
            AgentCommands::Select { .. } => "agents.select".to_string(),
            AgentCommands::Run { .. } => "agents.run".to_string(),
            AgentCommands::Parallel { .. } => "agents.parallel".to_string(),
            AgentCommands::Spawn { .. } => "agents.spawn".to_string(),
            AgentCommands::Runs { .. } => "agents.runs".to_string(),
            AgentCommands::Status { .. } => "agents.status".to_string(),
            AgentCommands::Send { .. } => "agents.send".to_string(),
            AgentCommands::Wait { .. } => "agents.wait".to_string(),
            AgentCommands::Cancel { .. } => "agents.cancel".to_string(),
            AgentCommands::Retry { .. } => "agents.retry".to_string(),
            AgentCommands::Resume { .. } => "agents.resume".to_string(),
            AgentCommands::Events { .. } => "agents.events".to_string(),
            AgentCommands::WorktreeRemove { .. } => "agents.worktree-remove".to_string(),
            AgentCommands::Worker { .. } => "agents.worker".to_string(),
        },
        Commands::Teams { command } => match command {
            TeamCommands::List { .. } => "teams.list".to_string(),
            TeamCommands::Show { .. } => "teams.show".to_string(),
            TeamCommands::Validate { .. } => "teams.validate".to_string(),
            TeamCommands::Topology { .. } => "teams.topology".to_string(),
            TeamCommands::Run { name, .. } => format!("teams.run.{name}"),
            TeamCommands::Schema => "teams.schema".to_string(),
        },
        Commands::Capabilities { command } => match command {
            CapabilityCommands::List { .. } => "capabilities.list".to_string(),
            CapabilityCommands::Search { .. } => "capabilities.search".to_string(),
            CapabilityCommands::Info { .. } => "capabilities.info".to_string(),
            CapabilityCommands::Enable { .. } => "capabilities.enable".to_string(),
            CapabilityCommands::Disable { .. } => "capabilities.disable".to_string(),
        },
        Commands::Essentials { command } => match command {
            EssentialCommands::Status { .. } => "essentials.status".to_string(),
            EssentialCommands::Serve { server } => format!("essentials.serve.{server}"),
        },
        Commands::Mcp { command } => match command {
            McpCommands::Catalog { .. } => "mcp.catalog".to_string(),
            McpCommands::Add { .. } => "mcp.add".to_string(),
            McpCommands::Remove { .. } => "mcp.remove".to_string(),
            McpCommands::Enable { .. } => "mcp.enable".to_string(),
            McpCommands::Disable { .. } => "mcp.disable".to_string(),
            McpCommands::Auth { .. } => "mcp.auth".to_string(),
            McpCommands::List => "mcp.list".to_string(),
            McpCommands::Discover { .. } => "mcp.discover".to_string(),
            McpCommands::Info { .. } => "mcp.info".to_string(),
            McpCommands::Doctor { .. } => "mcp.doctor".to_string(),
            McpCommands::Resources { .. } => "mcp.resources".to_string(),
            McpCommands::Prompts { .. } => "mcp.prompts".to_string(),
            McpCommands::Protocol { .. } => "mcp.protocol".to_string(),
            McpCommands::Serve => "mcp.serve".to_string(),
        },
        Commands::Sessions { command } => match command {
            SessionCommands::List => "sessions.list".to_string(),
            SessionCommands::Show { .. } => "sessions.show".to_string(),
            SessionCommands::Delete { .. } => "sessions.delete".to_string(),
            SessionCommands::Prune { .. } => "sessions.prune".to_string(),
        },
        Commands::Telemetry { command } => match command {
            TelemetryCommands::Report { .. } => "telemetry.report".to_string(),
        },
        Commands::Skills { command } => match command {
            SkillCommands::List { .. } => "skills.list".to_string(),
            SkillCommands::Search { .. } => "skills.search".to_string(),
            SkillCommands::Info { .. } => "skills.info".to_string(),
            SkillCommands::Validate { .. } => "skills.validate".to_string(),
            SkillCommands::Install { .. } => "skills.install".to_string(),
            SkillCommands::Link { .. } => "skills.link".to_string(),
            SkillCommands::Update { .. } => "skills.update".to_string(),
            SkillCommands::Enable { .. } => "skills.enable".to_string(),
            SkillCommands::Disable { .. } => "skills.disable".to_string(),
            SkillCommands::Uninstall { .. } => "skills.uninstall".to_string(),
        },
        Commands::Plugins { command } => match command {
            PluginCommands::List { .. } => "plugins.list".to_string(),
            PluginCommands::Info { .. } => "plugins.info".to_string(),
            PluginCommands::Validate { .. } => "plugins.validate".to_string(),
            PluginCommands::Install { .. } => "plugins.install".to_string(),
            PluginCommands::Link { .. } => "plugins.link".to_string(),
            PluginCommands::Update { .. } => "plugins.update".to_string(),
            PluginCommands::Enable { .. } => "plugins.enable".to_string(),
            PluginCommands::Disable { .. } => "plugins.disable".to_string(),
            PluginCommands::Uninstall { .. } => "plugins.uninstall".to_string(),
            PluginCommands::Doctor { .. } => "plugins.doctor".to_string(),
        },
        Commands::Instructions { command } => match command {
            InstructionCommands::List { .. } => "instructions.list".to_string(),
            InstructionCommands::Show { .. } => "instructions.show".to_string(),
        },
        Commands::Rag { command } => match command {
            RagCommands::Ingest { .. } => "rag.ingest".to_string(),
            RagCommands::Status { .. } => "rag.status".to_string(),
            RagCommands::List { .. } => "rag.list".to_string(),
            RagCommands::Search { .. } => "rag.search".to_string(),
            RagCommands::Clear => "rag.clear".to_string(),
        },
        Commands::Eval { command } => match command {
            EvalCommands::Run { .. } => "eval.run".to_string(),
        },
        Commands::Server { command } => match command {
            ServerCommands::Serve { .. } => "server.serve".to_string(),
            ServerCommands::A2aSmoke => "server.a2a-smoke".to_string(),
        },
        Commands::Setup => "setup".to_string(),
        Commands::LspInit => "lsp.init".to_string(),
        Commands::Ralph { .. } => "ralph".to_string(),
    }
}

fn parse_work_mode(value: &str) -> Result<crate::governance::WorkMode, String> {
    crate::governance::WorkMode::parse(value)
        .ok_or_else(|| format!("unknown mode '{value}': use read-only, plan, ask (build) or auto"))
}
