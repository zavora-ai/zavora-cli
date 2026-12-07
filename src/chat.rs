use adk_rust::ToolConfirmationDecision;
use std::io::{self, Write};
use std::sync::Arc;

use adk_rust::prelude::*;

use adk_session::SessionService;
use anyhow::{Context, Result};
use serde_json::json;

use crate::agents::time::TimeAgent;
use crate::checkpoint::{
    CheckpointStore, format_checkpoint_list, restore_session_events, snapshot_session_events,
};
use crate::cli::{GuardrailMode, Provider};
use crate::compact::{CompactStrategy, compact_session};
use crate::config::{ProviderSource, RuntimeConfig};
use crate::context::{ContextUsage, compute_context_usage};
use crate::error::format_cli_error;
use crate::guardrail::{apply_guardrail, buffered_output_required};
use crate::provider::parse_provider_name;
use crate::retrieval::RetrievalService;
use crate::runner::{ResolvedRuntimeTools, ToolConfirmationSettings, build_single_runner_for_chat};
use crate::session::build_session_service;
use crate::streaming::{run_prompt_streaming_with_retrieval, run_prompt_with_retrieval};
use crate::telemetry::TelemetrySink;
use crate::theme::{
    BOLD, CYAN, DIM, GREEN, RESET, YELLOW, build_prompt, print_startup_banner, suggest_command,
};
use crate::todos;
use crate::tool_policy::matches_wildcard;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatCommand {
    Exit,
    Status,
    Help,
    Tools,
    Mcp,
    Capabilities,
    Essentials,
    Skills,
    Plugins,
    Instructions(String),
    Agents,
    Teams(String),
    Inspect,
    Doctor,
    Usage,
    Sessions(String),
    NewSession(String),
    Compact,
    Checkpoint(String),
    Tangent(String),
    Todos(String),
    Delegate(String),
    Parallel(String),
    Spawn(String),
    Runs(String),
    AgentSend(String),
    AgentCancel(String),
    Provider(String),
    PlannerProvider(String),
    Model(Option<String>),
    Worker(Option<String>),
    Planner(Option<String>),
    Models,
    Agent,
    AutoCompact,
    Memory(String),
    Time(String),
    Ralph(String),
    Allow(String),
    Deny(String),
    Freeze(String),
    Unfreeze,
    Trust(String),
    Permissions(String),
    Mode(String),
    Sandbox,
    Undo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedChatCommand {
    NotACommand,
    Command(ChatCommand),
    MissingArgument { usage: &'static str },
    UnknownCommand(String),
}

pub fn parse_chat_command(input: &str) -> ParsedChatCommand {
    use crate::interactive_commands::InteractiveCommandKind as Kind;

    let trimmed = input.trim();

    if trimmed.eq_ignore_ascii_case("exit") || trimmed.eq_ignore_ascii_case("/exit") {
        return ParsedChatCommand::Command(ChatCommand::Exit);
    }

    if !trimmed.starts_with('/') {
        return ParsedChatCommand::NotACommand;
    }

    let slashless = trimmed.trim_start_matches('/');
    if slashless.is_empty() {
        return ParsedChatCommand::UnknownCommand("/".to_string());
    }

    let mut parts = slashless.splitn(2, char::is_whitespace);
    let command = parts
        .next()
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let arg = parts.next().map(str::trim).unwrap_or_default();
    let Some(spec) = crate::interactive_commands::find_shared_command(&command) else {
        return ParsedChatCommand::UnknownCommand(format!("/{command}"));
    };

    match spec.kind {
        Kind::Exit => ParsedChatCommand::Command(ChatCommand::Exit),
        Kind::Status => ParsedChatCommand::Command(ChatCommand::Status),
        Kind::Help => ParsedChatCommand::Command(ChatCommand::Help),
        Kind::Tools => ParsedChatCommand::Command(ChatCommand::Tools),
        Kind::Mcp => ParsedChatCommand::Command(ChatCommand::Mcp),
        Kind::Capabilities => ParsedChatCommand::Command(ChatCommand::Capabilities),
        Kind::Essentials => ParsedChatCommand::Command(ChatCommand::Essentials),
        Kind::Skills => ParsedChatCommand::Command(ChatCommand::Skills),
        Kind::Plugins => ParsedChatCommand::Command(ChatCommand::Plugins),
        Kind::Instructions => {
            ParsedChatCommand::Command(ChatCommand::Instructions(arg.to_string()))
        }
        Kind::Agents => ParsedChatCommand::Command(ChatCommand::Agents),
        Kind::Teams => ParsedChatCommand::Command(ChatCommand::Teams(arg.to_string())),
        Kind::Inspect => ParsedChatCommand::Command(ChatCommand::Inspect),
        Kind::Doctor => ParsedChatCommand::Command(ChatCommand::Doctor),
        Kind::Usage => ParsedChatCommand::Command(ChatCommand::Usage),
        Kind::Sessions => ParsedChatCommand::Command(ChatCommand::Sessions(arg.to_string())),
        Kind::NewSession => ParsedChatCommand::Command(ChatCommand::NewSession(arg.to_string())),
        Kind::Compact => ParsedChatCommand::Command(ChatCommand::Compact),
        Kind::Agent => ParsedChatCommand::Command(ChatCommand::Agent),
        Kind::AutoCompact => ParsedChatCommand::Command(ChatCommand::AutoCompact),
        Kind::Memory => ParsedChatCommand::Command(ChatCommand::Memory(arg.to_string())),
        Kind::Time => ParsedChatCommand::Command(ChatCommand::Time(arg.to_string())),
        Kind::Checkpoint => ParsedChatCommand::Command(ChatCommand::Checkpoint(arg.to_string())),
        Kind::Tangent => ParsedChatCommand::Command(ChatCommand::Tangent(arg.to_string())),
        Kind::Todos => ParsedChatCommand::Command(ChatCommand::Todos(arg.to_string())),
        Kind::Delegate => ParsedChatCommand::Command(ChatCommand::Delegate(arg.to_string())),
        Kind::Parallel => ParsedChatCommand::Command(ChatCommand::Parallel(arg.to_string())),
        Kind::Spawn => required_argument(spec, arg, |value| ChatCommand::Spawn(value.to_string())),
        Kind::Runs => ParsedChatCommand::Command(ChatCommand::Runs(arg.to_string())),
        Kind::AgentSend => {
            required_argument(spec, arg, |value| ChatCommand::AgentSend(value.to_string()))
        }
        Kind::AgentCancel => required_argument(spec, arg, |value| {
            ChatCommand::AgentCancel(value.to_string())
        }),
        Kind::Ralph => ParsedChatCommand::Command(ChatCommand::Ralph(arg.to_string())),
        Kind::Allow => required_argument(spec, arg, |value| ChatCommand::Allow(value.to_string())),
        Kind::Deny => required_argument(spec, arg, |value| ChatCommand::Deny(value.to_string())),
        Kind::Freeze => ParsedChatCommand::Command(ChatCommand::Freeze(arg.to_string())),
        Kind::Unfreeze => ParsedChatCommand::Command(ChatCommand::Unfreeze),
        Kind::Trust => ParsedChatCommand::Command(ChatCommand::Trust(arg.to_string())),
        Kind::Permissions => ParsedChatCommand::Command(ChatCommand::Permissions(arg.to_string())),
        Kind::Sandbox => ParsedChatCommand::Command(ChatCommand::Sandbox),
        Kind::Mode => ParsedChatCommand::Command(ChatCommand::Mode(arg.to_string())),
        Kind::Undo => ParsedChatCommand::Command(ChatCommand::Undo),
        Kind::Provider => {
            required_argument(spec, arg, |value| ChatCommand::Provider(value.to_string()))
        }
        Kind::PlannerProvider => required_argument(spec, arg, |value| {
            ChatCommand::PlannerProvider(value.to_string())
        }),
        Kind::Model => ParsedChatCommand::Command(ChatCommand::Model(
            (!arg.is_empty()).then(|| arg.to_string()),
        )),
        Kind::Worker => ParsedChatCommand::Command(ChatCommand::Worker(
            (!arg.is_empty()).then(|| arg.to_string()),
        )),
        Kind::Planner => ParsedChatCommand::Command(ChatCommand::Planner(
            (!arg.is_empty()).then(|| arg.to_string()),
        )),
        Kind::Models => ParsedChatCommand::Command(ChatCommand::Models),
        Kind::Clear
        | Kind::Shell
        | Kind::Copy
        | Kind::Mouse
        | Kind::Export
        | Kind::Width
        | Kind::Activity
        | Kind::Keys => ParsedChatCommand::UnknownCommand(spec.name.to_string()),
    }
}

fn required_argument(
    spec: &crate::interactive_commands::InteractiveCommandSpec,
    argument: &str,
    command: impl FnOnce(&str) -> ChatCommand,
) -> ParsedChatCommand {
    if argument.is_empty() {
        ParsedChatCommand::MissingArgument {
            usage: spec.missing_argument_usage(),
        }
    } else {
        ParsedChatCommand::Command(command(argument))
    }
}

pub(crate) fn format_chat_help() -> String {
    let mut output = format!("\n  {BOLD}Commands{RESET}\n");
    for category in crate::interactive_commands::COMMAND_CATEGORIES {
        let commands = crate::interactive_commands::shared_command_specs()
            .filter(|spec| spec.category == *category)
            .collect::<Vec<_>>();
        if commands.is_empty() {
            continue;
        }
        output.push_str(&format!("\n  {BOLD}{category}{RESET}\n"));
        for spec in commands {
            let aliases = spec
                .aliases
                .iter()
                .map(|alias| format!("/{alias}"))
                .collect::<Vec<_>>()
                .join(", ");
            let description = if aliases.is_empty() {
                spec.description.to_string()
            } else {
                format!("{} (aliases: {aliases})", spec.description)
            };
            output.push_str(&format!(
                "  {CYAN}{:<42}{RESET} {DIM}{}{RESET}\n",
                spec.usage, description
            ));
        }
    }
    output.push('\n');
    output
}

pub fn print_chat_help() {
    let help = format_chat_help();
    print!("{help}");
}

pub fn print_chat_usage() {
    println!("Usage examples:");
    println!("- Type plain text to send a prompt to the agent.");
    println!("- /provider openai");
    println!("- /model");
    println!("- /model gpt-4.1");
    println!("- /tools");
    println!("- /mcp");
    println!("- /status");
    println!("- /exit");
}

#[derive(Debug, Clone, Copy)]
pub struct ModelPickerOption {
    pub id: &'static str,
    pub context_window: &'static str,
    pub description: &'static str,
}

pub fn model_picker_options(provider: Provider) -> Vec<ModelPickerOption> {
    match provider {
        Provider::Gemini => vec![
            ModelPickerOption {
                id: "gemini-4-carbon",
                context_window: "1M",
                description: "flagship, planner default",
            },
            ModelPickerOption {
                id: "gemini-4-argon",
                context_window: "1M",
                description: "flagship",
            },
            ModelPickerOption {
                id: "gemini-4-neon",
                context_window: "1M",
                description: "flagship",
            },
            ModelPickerOption {
                id: "gemini-4-hydrogen",
                context_window: "1M",
                description: "balanced, worker default",
            },
            ModelPickerOption {
                id: "gemini-3.8-flash",
                context_window: "1M",
                description: "fast balanced",
            },
            ModelPickerOption {
                id: "gemini-3.5-flash-lite",
                context_window: "1M",
                description: "low-cost, high-volume",
            },
        ],
        Provider::Openai => crate::model_catalog::models_for_provider(Provider::Openai)
            .into_iter()
            .map(|model| ModelPickerOption {
                id: model.id,
                context_window: model.pool.label(),
                description: model.description,
            })
            .collect(),
        Provider::Anthropic => vec![
            ModelPickerOption {
                id: "claude-opus-5-5",
                context_window: "1M",
                description: "most capable, planner default",
            },
            ModelPickerOption {
                id: "claude-sonnet-5-5",
                context_window: "1M",
                description: "balanced, worker default",
            },
            ModelPickerOption {
                id: "claude-haiku-5-5",
                context_window: "1M",
                description: "fast, low-cost",
            },
        ],
        Provider::Deepseek => vec![
            ModelPickerOption {
                id: "deepseek-flash",
                context_window: "1M",
                description: "general default",
            },
            ModelPickerOption {
                id: "deepseek-v4-pro",
                context_window: "1M",
                description: "reasoning, planner default",
            },
        ],
        Provider::Groq => vec![
            ModelPickerOption {
                id: "openai/gpt-oss-120b",
                context_window: "131k",
                description: "balanced default",
            },
            ModelPickerOption {
                id: "openai/gpt-oss-20b",
                context_window: "131k",
                description: "fast, low-cost",
            },
            ModelPickerOption {
                id: "deepseek-r1-distill-llama-70b",
                context_window: "128k",
                description: "reasoning-focused",
            },
        ],
        Provider::Ollama => vec![
            ModelPickerOption {
                id: "llama4",
                context_window: "local-configured",
                description: "default local model",
            },
            ModelPickerOption {
                id: "qwen2.5-coder",
                context_window: "local-configured",
                description: "coding-optimized local model",
            },
        ],
        Provider::Meta => vec![
            ModelPickerOption {
                id: "muse-spark-1.3",
                context_window: "1M",
                description: "Meta Muse Spark, agentic default",
            },
            ModelPickerOption {
                id: "muse-spark-1.2",
                context_window: "1M",
                description: "previous Spark",
            },
        ],
        Provider::Baseten => vec![ModelPickerOption {
            id: "meta-models/muse-spark-open-1026",
            context_window: "1M",
            description: "Muse Spark via Baseten (Agentrix default)",
        }],
        Provider::Auto => Vec::new(),
    }
}

pub fn resolve_model_picker_selection(
    options: &[ModelPickerOption],
    selection: &str,
) -> Result<Option<String>> {
    if options.is_empty() {
        return Ok(None);
    }

    let trimmed = selection.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("cancel") {
        return Ok(None);
    }

    if let Ok(index) = trimmed.parse::<usize>() {
        if index == 0 || index > options.len() {
            return Err(anyhow::anyhow!(
                "invalid selection '{}'; expected 1-{}",
                trimmed,
                options.len()
            ));
        }
        return Ok(Some(options[index - 1].id.to_string()));
    }

    if let Some(option) = options
        .iter()
        .find(|option| option.id.eq_ignore_ascii_case(trimmed))
    {
        return Ok(Some(option.id.to_string()));
    }

    Ok(Some(trimmed.to_string()))
}

pub fn prompt_model_picker(provider: Provider, current_model: &str) -> Result<Option<String>> {
    let options = model_picker_options(provider);
    if options.is_empty() {
        println!(
            "Model picker catalog unavailable for provider {:?}. Use /model <model-id>.",
            provider
        );
        return Ok(None);
    }

    println!(
        "Model picker: provider={:?} active_model={}",
        provider, current_model
    );
    for (idx, option) in options.iter().enumerate() {
        println!(
            "{}. {} (ctx={}, {})",
            idx + 1,
            option.id,
            option.context_window,
            option.description
        );
    }
    print!("Select model number or id (Enter to cancel): ");
    io::stdout().flush().context("failed to flush stdout")?;

    let mut selection = String::new();
    io::stdin()
        .read_line(&mut selection)
        .context("failed to read model picker input")?;
    resolve_model_picker_selection(&options, &selection)
}

pub fn print_model_catalog(cfg: &RuntimeConfig) {
    println!();
    println!("  {BOLD}Model routing{RESET}");
    println!(
        "  {CYAN}WORKER{RESET}  {}/{}  {DIM}routine turns, tools, and implementation{RESET}",
        cfg.worker_provider, cfg.worker_model
    );
    println!(
        "  {YELLOW}PLANNER{RESET} {}/{}  {DIM}complex plans only · max {} calls/process{RESET}",
        cfg.planner_provider, cfg.planner_model, cfg.planner_call_budget
    );
    println!();
    // The quota-pool catalog describes OpenAI only; other providers list their picker.
    if cfg.worker_provider != Provider::Openai && cfg.planner_provider != Provider::Openai {
        let mut providers = vec![cfg.worker_provider];
        if cfg.planner_provider != cfg.worker_provider {
            providers.push(cfg.planner_provider);
        }
        for provider in providers {
            println!("  {BOLD}{provider} models{RESET}");
            for option in model_picker_options(provider) {
                let selected = if option.id == cfg.worker_model {
                    " ← worker"
                } else if option.id == cfg.planner_model {
                    " ← planner"
                } else {
                    ""
                };
                println!(
                    "  {:<31} {:<7} {}{}",
                    option.id, option.context_window, option.description, selected,
                );
            }
            println!();
        }
        return;
    }
    println!("  {BOLD}OpenAI models available to this project{RESET}");
    for pool in [
        crate::model_catalog::QuotaPool::Premium1M,
        crate::model_catalog::QuotaPool::Throughput10M,
    ] {
        println!();
        println!(
            "  {BOLD}{}{RESET} {DIM}· {}{RESET}",
            pool.label(),
            pool.tier_one_two_allowance()
        );
        for model in crate::model_catalog::models_for_provider(Provider::Openai)
            .into_iter()
            .filter(|model| model.pool == pool)
        {
            let selected = if model.id == cfg.worker_model {
                " ← worker"
            } else if model.id == cfg.planner_model {
                " ← planner"
            } else {
                ""
            };
            println!(
                "  {:<31} {:<7} {}{}",
                model.id,
                model.recommended_role.label(),
                model.description,
                selected,
            );
        }
    }
    println!();
    for model in crate::model_catalog::openai_models()
        .into_iter()
        .filter(|model| !model.active)
    {
        println!(
            "  {DIM}Unavailable: {} {}.{RESET}",
            model.id, model.description
        );
    }
    println!(
        "  {DIM}Pools are shared across their model group. Provider usage is authoritative; Zavora only bounds local planner calls.{RESET}"
    );
    println!();
}

pub fn print_chat_tools(
    cfg: &RuntimeConfig,
    runtime_tools: &ResolvedRuntimeTools,
    tool_confirmation: &ToolConfirmationSettings,
) {
    let mut built_in_tools = Vec::<String>::new();
    let mut mcp_tools = Vec::<String>::new();

    for tool in runtime_tools.tools() {
        let name = tool.name().to_string();
        if runtime_tools.mcp_tool_names().contains(&name) {
            mcp_tools.push(name);
        } else {
            built_in_tools.push(name);
        }
    }

    built_in_tools.sort();
    built_in_tools.dedup();
    mcp_tools.sort();
    mcp_tools.dedup();

    let required_count = tool_confirmation
        .run_config
        .tool_confirmation_decisions
        .len();
    let approved_count = tool_confirmation
        .run_config
        .tool_confirmation_decisions
        .values()
        .filter(|decision| matches!(decision, ToolConfirmationDecision::Approve))
        .count();

    println!(
        "Tools: total={} built_in={} mcp={}",
        runtime_tools.tools().len(),
        built_in_tools.len(),
        mcp_tools.len()
    );
    println!("Tool confirmation mode: {:?}", cfg.tool_confirmation_mode);
    println!(
        "Confirmation decisions: required={} approved={} denied={}",
        required_count,
        approved_count,
        required_count.saturating_sub(approved_count)
    );

    let allow = &cfg.agent_allow_tools;
    let deny = &cfg.agent_deny_tools;
    let has_policy = !allow.is_empty() || !deny.is_empty();

    println!("Built-in tools:");
    if built_in_tools.is_empty() {
        println!("  <none>");
    } else {
        for name in &built_in_tools {
            let suffix =
                tool_permission_label(name, allow, deny, has_policy, &tool_confirmation.run_config);
            println!("  - {name}{suffix}");
        }
    }
    println!("MCP tools:");
    if mcp_tools.is_empty() {
        println!("  <none>");
    } else {
        for name in &mcp_tools {
            let suffix =
                tool_permission_label(name, allow, deny, has_policy, &tool_confirmation.run_config);
            println!("  - {name}{suffix}");
        }
    }
}

fn tool_permission_label(
    name: &str,
    allow: &[String],
    deny: &[String],
    has_policy: bool,
    run_config: &RunConfig,
) -> String {
    let mut tags = Vec::new();
    if has_policy {
        if !allow.is_empty() && allow.iter().any(|p| matches_wildcard(p.trim(), name)) {
            tags.push("allowed");
        }
        if deny.iter().any(|p| matches_wildcard(p.trim(), name)) {
            tags.push("denied");
        }
    }
    if let Some(decision) = run_config.tool_confirmation_decisions.get(name) {
        match decision {
            ToolConfirmationDecision::Approve => tags.push("approved"),
            ToolConfirmationDecision::Deny => tags.push("requires-approval"),
        }
    }
    if tags.is_empty() {
        String::new()
    } else {
        format!(" ({})", tags.join(", "))
    }
}

pub fn print_chat_mcp(cfg: &RuntimeConfig, runtime_tools: &ResolvedRuntimeTools) {
    let enabled_servers = cfg
        .mcp_servers
        .iter()
        .filter(|server| server.enabled.unwrap_or(true))
        .count();

    println!(
        "MCP: configured_servers={} enabled={} discovered_tools={}",
        cfg.mcp_servers.len(),
        enabled_servers,
        runtime_tools.mcp_tool_names().len()
    );

    // Requirement 10.4: report servers that could not be reached rather than
    // presenting a smaller tool set as if it were complete.
    for failure in runtime_tools.connect_failure_report() {
        println!("  unreachable: {failure}");
    }

    for server in cfg.mcp_servers.iter().filter(|s| s.enabled.unwrap_or(true)) {
        let auth_hint = crate::mcp::check_auth_hint(server);
        let auth_status = match &auth_hint {
            Some(hint) => format!("⚠ {}", hint),
            None if server.auth_bearer_env.is_some() => "✓ configured".to_string(),
            None => "none".to_string(),
        };
        let server_tools: Vec<&String> = runtime_tools.mcp_tool_names().iter().collect();
        let tool_count = server_tools.len();
        println!(
            "  {} endpoint={} auth={} tools={}",
            server.name, server.endpoint, auth_status, tool_count
        );
    }

    if runtime_tools.mcp_tool_names().is_empty() {
        println!("Discovered MCP tools: <none>");
    } else {
        println!("Discovered MCP tools:");
        for name in runtime_tools.mcp_tool_names() {
            println!("  - {name}");
        }
    }
}

pub enum ChatCommandAction {
    Continue,
    Exit,
}

#[allow(clippy::too_many_arguments)]
pub async fn dispatch_chat_command(
    command: ChatCommand,
    cfg: &mut RuntimeConfig,
    runner: &mut Runner,
    resolved_provider: &mut Provider,
    model_name: &mut String,
    session_service: &Arc<dyn SessionService>,
    runtime_tools: &ResolvedRuntimeTools,
    tool_confirmation: &ToolConfirmationSettings,
    retrieval_service: &Arc<dyn RetrievalService>,
    telemetry: &TelemetrySink,
    context_usage: Option<&ContextUsage>,
    checkpoint_store: &mut CheckpointStore,
) -> Result<ChatCommandAction> {
    match command {
        ChatCommand::Exit => Ok(ChatCommandAction::Exit),
        ChatCommand::Status => {
            let prov = format!("{:?}", resolved_provider).to_ascii_lowercase();
            println!();
            println!("  {DIM}Profile:{RESET}  {GREEN}{}{RESET}", cfg.profile);
            println!("  {DIM}Worker:{RESET}   {GREEN}{prov}/{model_name}{RESET}");
            println!(
                "  {DIM}Planner:{RESET}  {YELLOW}{:?}/{}{RESET} {DIM}({} calls max){RESET}",
                cfg.planner_provider, cfg.planner_model, cfg.planner_call_budget
            );
            println!("  {DIM}Session:{RESET}  {}{RESET}", cfg.session_id);
            println!(
                "  {DIM}Kill switch:{RESET} {}",
                crate::governance::status_line()
            );
            println!(
                "  {DIM}Folder trust:{RESET} {}",
                crate::governance::trust::current()
                    .map(crate::governance::trust::ProjectTrust::status_line)
                    .unwrap_or_else(|| "undecided".to_string())
            );
            println!(
                "  {DIM}Approval reviewer:{RESET} {}",
                crate::governance::reviewer::status_line(cfg)
            );
            println!();
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Help => {
            print_chat_help();
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Usage => {
            if let Some(usage) = context_usage {
                print!("{}", usage.format_usage());
            } else {
                print_chat_usage();
            }
            if let Some(line) = crate::governance::reviewer::usage_line(cfg) {
                println!("  {line}\n");
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Sessions(subcommand) => {
            let parts = subcommand.split_whitespace().collect::<Vec<_>>();
            let requested = match parts.as_slice() {
                [] | ["list"] => None,
                ["switch", session_id, ..] => Some(*session_id),
                [session_id, ..] => Some(*session_id),
            };
            if let Some(session_id) = requested {
                session_service
                    .get(adk_session::GetRequest {
                        app_name: cfg.app_name.clone(),
                        user_id: cfg.user_id.clone(),
                        session_id: session_id.to_string(),
                        num_recent_events: None,
                        after: None,
                    })
                    .await?;
                cfg.session_id = session_id.to_string();
                println!("Switched to session '{}'.", cfg.session_id);
            } else {
                let mut sessions = session_service
                    .list(adk_session::ListRequest {
                        app_name: cfg.app_name.clone(),
                        user_id: cfg.user_id.clone(),
                        limit: None,
                        offset: None,
                    })
                    .await?;
                sessions.sort_by_key(|session| std::cmp::Reverse(session.last_update_time()));
                if sessions.is_empty() {
                    println!("No sessions found.");
                } else {
                    println!("Sessions:");
                    for session in sessions {
                        println!(
                            "  {} {} ({})",
                            if session.id() == cfg.session_id {
                                "*"
                            } else {
                                "-"
                            },
                            session.id(),
                            session.last_update_time().to_rfc3339()
                        );
                    }
                }
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::NewSession(session_id) => {
            cfg.session_id = if session_id.trim().is_empty() {
                format!(
                    "session-{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis()
                )
            } else {
                session_id.trim().to_string()
            };
            crate::session::ensure_session_exists(session_service, cfg).await?;
            println!("Started session '{}'.", cfg.session_id);
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Compact => {
            println!("Compacting conversation...");
            match compact_session(session_service, cfg, &CompactStrategy::default()).await {
                Ok(Some(msg)) => println!("{msg}"),
                Ok(None) => println!("Conversation too short to compact."),
                Err(e) => eprintln!("Compaction failed: {e}"),
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Checkpoint(sub) => {
            let parts: Vec<&str> = sub.split_whitespace().collect();
            match parts.first().copied() {
                Some("save") => {
                    let label = parts.get(1..).map(|p| p.join(" ")).unwrap_or_default();
                    match snapshot_session_events(session_service, cfg).await {
                        Ok(events) => {
                            let cp = checkpoint_store.save(&label, events);
                            println!("Checkpoint [{}] '{}' saved.", cp.tag, cp.label);
                        }
                        Err(e) => eprintln!("Failed to save checkpoint: {e}"),
                    }
                }
                Some("list") => {
                    print!("{}", format_checkpoint_list(checkpoint_store));
                }
                Some("restore") => {
                    if let Some(tag_str) = parts.get(1) {
                        if let Ok(tag) = tag_str.parse::<usize>() {
                            if let Some(cp) = checkpoint_store.get(tag) {
                                let events = cp.events.clone();
                                match restore_session_events(session_service, cfg, &events).await {
                                    Ok(()) => println!(
                                        "Restored to checkpoint [{}] '{}'.",
                                        cp.tag, cp.label
                                    ),
                                    Err(e) => eprintln!("Restore failed: {e}"),
                                }
                            } else {
                                println!("No checkpoint with tag {tag}. Use /checkpoint list.");
                            }
                        } else {
                            println!("Invalid tag. Usage: /checkpoint restore <number>");
                        }
                    } else {
                        println!("Usage: /checkpoint restore <tag>");
                    }
                }
                _ => {
                    println!("Usage: /checkpoint save [label] | list | restore <tag>");
                }
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Tangent(sub) => {
            match sub.trim() {
                "tail" => {
                    if !checkpoint_store.in_tangent() {
                        println!("Not in tangent mode. Use /tangent to enter.");
                    } else {
                        match snapshot_session_events(session_service, cfg).await {
                            Ok(current) => {
                                if let Some(events) = checkpoint_store.exit_tangent_tail(&current) {
                                    match restore_session_events(session_service, cfg, &events)
                                        .await
                                    {
                                        Ok(()) => {
                                            println!("Exited tangent mode (kept last exchange).")
                                        }
                                        Err(e) => eprintln!("Tangent tail restore failed: {e}"),
                                    }
                                }
                            }
                            Err(e) => eprintln!("Failed to read session: {e}"),
                        }
                    }
                }
                _ => {
                    if checkpoint_store.in_tangent() {
                        // Exit tangent
                        if let Some(events) = checkpoint_store.exit_tangent() {
                            match restore_session_events(session_service, cfg, &events).await {
                                Ok(()) => println!("Exited tangent mode. Conversation restored."),
                                Err(e) => eprintln!("Tangent restore failed: {e}"),
                            }
                        }
                    } else {
                        // Enter tangent
                        match snapshot_session_events(session_service, cfg).await {
                            Ok(events) => {
                                let tag = checkpoint_store.enter_tangent(events);
                                println!(
                                    "Entered tangent mode (baseline checkpoint [{tag}]). Use /tangent to exit or /tangent tail to keep last exchange."
                                );
                            }
                            Err(e) => eprintln!("Failed to enter tangent: {e}"),
                        }
                    }
                }
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Todos(sub) => {
            let workspace = std::env::current_dir().unwrap_or_default();
            let parts: Vec<&str> = sub.split_whitespace().collect();
            match parts.first().copied() {
                Some("view") => {
                    if let Some(id) = parts.get(1) {
                        match todos::load_todo(&workspace, id) {
                            Ok(todo) => print!("{}", todo.format_display()),
                            Err(e) => eprintln!("Failed to load todo: {e}"),
                        }
                    } else {
                        println!("Usage: /todos view <id>");
                    }
                }
                Some("delete") => {
                    if let Some(id) = parts.get(1) {
                        match todos::delete_todo(&workspace, id) {
                            Ok(()) => println!("Deleted todo '{id}'."),
                            Err(e) => eprintln!("Failed to delete: {e}"),
                        }
                    } else {
                        println!("Usage: /todos delete <id>");
                    }
                }
                Some("clear-finished") => match todos::clear_finished_todos(&workspace) {
                    Ok(n) => println!("Cleared {n} finished todo list(s)."),
                    Err(e) => eprintln!("Failed to clear: {e}"),
                },
                _ => match todos::format_todos_summary(&workspace) {
                    Ok(summary) => print!("{summary}"),
                    Err(e) => eprintln!("Failed to list todos: {e}"),
                },
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Delegate(task) => {
            let (agent, delegate_task) = match todos::parse_delegate_request(task.trim()) {
                Ok(parsed) => parsed,
                Err(error) => {
                    println!("Invalid delegate command: {error}");
                    return Ok(ChatCommandAction::Continue);
                }
            };
            if delegate_task.trim().is_empty() {
                println!("Usage: /delegate [@agent|--agent NAME] <task>");
                println!("Runs a governed sub-agent in an isolated, resumable session.");
            } else {
                println!("Running delegated task...");
                let result = todos::run_named_delegate(
                    delegate_task.trim(),
                    agent.as_deref(),
                    cfg,
                    session_service.clone(),
                    runtime_tools,
                    tool_confirmation,
                    telemetry,
                )
                .await;
                print!("{}", result.format_display());
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Parallel(request) => {
            let request = match crate::subagents::parse_parallel_request(&request) {
                Ok(request) => request,
                Err(error) => {
                    println!("Invalid parallel command: {error}");
                    println!("Usage: /parallel @AGENT [@AGENT ...] <task>");
                    return Ok(ChatCommandAction::Continue);
                }
            };
            let agents = match crate::subagents::resolve_parallel_agents(cfg, &request.agents) {
                Ok(agents) => agents,
                Err(error) => {
                    println!("Cannot start parallel agents: {error}");
                    return Ok(ChatCommandAction::Continue);
                }
            };
            println!(
                "Running {} governed subagent(s) with concurrency {}...",
                agents.len(),
                request.max_concurrency.min(agents.len())
            );
            let results = crate::subagents::run_parallel(
                agents,
                &request.task,
                crate::subagents::ParallelRunContext {
                    base_cfg: cfg,
                    parent_tools: runtime_tools,
                    retrieval: retrieval_service.clone(),
                    telemetry,
                    max_concurrency: request.max_concurrency,
                    progress_format: crate::cli::OutputFormat::Text,
                    progress: None,
                    session_service: Some(session_service.clone()),
                },
            )
            .await;
            crate::subagents::render_results(&results, crate::cli::OutputFormat::Text);
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Spawn(request) => {
            let request = crate::agent_supervisor::parse_spawn_request(&request)?;
            if request.agent == "ralph"
                || !cfg
                    .available_agents
                    .iter()
                    .any(|agent| agent.name == request.agent)
            {
                println!("Agent '{}' is not an available specialist.", request.agent);
                return Ok(ChatCommandAction::Continue);
            }
            let store = crate::agent_supervisor::AgentRunStore::open_default().await?;
            let run = store
                .create_run(
                    crate::agent_supervisor::NewAgentRun {
                        parent_run_id: std::env::var("ZAVORA_SUPERVISOR_RUN_ID").ok(),
                        parent_session_id: cfg.session_id.clone(),
                        agent: request.agent,
                        task: request.task,
                        workspace: std::env::current_dir()?,
                        worktree: request.worktree,
                        retry_of: None,
                    },
                    &crate::agent_supervisor::SupervisorPolicy::default(),
                )
                .await?;
            crate::agent_supervisor::launch_worker(
                &store,
                &run,
                crate::agent_supervisor::LaunchOptions {
                    cfg,
                    always_approve: false,
                },
            )
            .await?;
            println!(
                "Started background agent '{}' as {}. Use /runs to inspect it.",
                run.agent, run.id
            );
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Runs(argument) => {
            let store = crate::agent_supervisor::AgentRunStore::open_default().await?;
            match crate::agent_supervisor::decide_target(&argument) {
                Some(run_id) => println!(
                    "{}",
                    crate::agent_supervisor::decide_run_interactively(&store, run_id, cfg).await
                ),
                None => println!(
                    "{}",
                    crate::agent_supervisor::format_runs_markdown(&store.list(50).await?)
                ),
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::AgentSend(request) => {
            let Some((run_id, message)) = request.split_once(char::is_whitespace) else {
                println!("Usage: /send RUN_ID <message>");
                return Ok(ChatCommandAction::Continue);
            };
            let store = crate::agent_supervisor::AgentRunStore::open_default().await?;
            let continuation = store.prepare_continuation(run_id, message.trim()).await?;
            if continuation.launch_required {
                crate::agent_supervisor::launch_worker(
                    &store,
                    &continuation.run,
                    crate::agent_supervisor::LaunchOptions {
                        cfg,
                        always_approve: false,
                    },
                )
                .await?;
            }
            println!("Queued follow-up for {run_id}.");
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::AgentCancel(run_id) => {
            let store = crate::agent_supervisor::AgentRunStore::open_default().await?;
            let run = crate::agent_supervisor::cancel_run(&store, run_id.trim()).await?;
            println!("Agent run {} is {}.", run.id, run.status.label());
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Tools => {
            print_chat_tools(cfg, runtime_tools, tool_confirmation);
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Mcp => {
            print_chat_mcp(cfg, runtime_tools);
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Capabilities => {
            let configured = cfg
                .mcp_servers
                .iter()
                .map(|server| server.name.clone())
                .collect::<Vec<_>>();
            print!(
                "{}",
                crate::capabilities::format_catalog_markdown_with_runtime(
                    &configured,
                    &runtime_tools
                        .mcp_tool_names()
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            );
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Essentials => {
            let configured = cfg
                .mcp_servers
                .iter()
                .map(|server| server.name.clone())
                .collect::<Vec<_>>();
            print!("{}", crate::essentials::format_status_markdown(&configured));
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Skills => {
            println!("{}", crate::skills::format_skills_markdown());
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Plugins => {
            println!("{}", crate::plugins::format_plugins_markdown()?);
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Instructions(subcommand) => {
            println!(
                "{}",
                crate::skills::format_instructions_markdown(subcommand.trim() == "show")
            );
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Agents => {
            let configured = cfg
                .mcp_servers
                .iter()
                .map(|server| server.name.clone())
                .collect::<Vec<_>>();
            println!("Agents:");
            for agent in crate::capabilities::CapabilitySnapshot::load(&configured, &[])?.agents {
                println!(
                    "  - {} [{}]: {}",
                    agent.name,
                    agent.source,
                    if agent.description.is_empty() {
                        "No description"
                    } else {
                        &agent.description
                    }
                );
            }
            let store = crate::agent_supervisor::AgentRunStore::open_default().await?;
            println!(
                "\n{}",
                crate::agent_supervisor::format_runs_markdown(&store.list(10).await?)
            );
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Teams(subcommand) => {
            match crate::teams::resolve_interactive_command(&subcommand, cfg)? {
                crate::teams::InteractiveTeamAction::Display(output) => println!("{output}"),
                crate::teams::InteractiveTeamAction::Run { name, task } => {
                    let teams = crate::teams::discover_teams(&std::env::current_dir()?)?;
                    let team = teams.get(&name).context("selected team disappeared")?;
                    let built = crate::teams::build_team(team, cfg, runtime_tools).await?;
                    telemetry.emit(
                        "team.compiled",
                        json!({
                            "team": built.name,
                            "architecture": built.architecture,
                            "roster": built.roster,
                            "routes": built.routes,
                            "surface": "classic-chat",
                        }),
                    );
                    let team_runner = crate::runner::build_runner_with_session_service(
                        built.root.clone(),
                        cfg,
                        session_service.clone(),
                        Some(crate::teams::with_team_confirmation_handler(
                            tool_confirmation.run_config.clone(),
                        )),
                    )
                    .await?;
                    let answer = run_prompt_with_retrieval(
                        &team_runner,
                        cfg,
                        &task,
                        retrieval_service.as_ref(),
                        telemetry,
                    )
                    .await?;
                    println!("{answer}");
                    for receipt in built.execution_receipts() {
                        telemetry.emit("team.execution_receipt", serde_json::to_value(receipt)?);
                    }
                }
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Inspect => {
            println!("Profile: {}", cfg.profile);
            println!("Agent: {}", cfg.agent_name);
            println!("Worker: {} / {}", cfg.worker_provider, cfg.worker_model);
            println!("Planner: {} / {}", cfg.planner_provider, cfg.planner_model);
            println!("MCP servers: {} configured", cfg.mcp_servers.len());
            println!("Runtime tools: {}", runtime_tools.tools().len());
            match crate::skills::resolve_workspace_instructions() {
                Ok(instructions) => println!(
                    "Instructions: {} active / {} deferred",
                    instructions.sources.len(),
                    instructions.deferred_sources.len()
                ),
                Err(error) => println!("Instructions: unavailable ({error})"),
            }
            println!(
                "Capability state: {}",
                crate::capabilities::state_path().display()
            );
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Doctor => {
            if cfg.mcp_servers.is_empty() {
                println!("No MCP servers are configured.");
            }
            for server in &cfg.mcp_servers {
                if !server.enabled.unwrap_or(true) {
                    println!("- {}: disabled", server.name);
                } else if let Some(hint) = crate::mcp::check_auth_hint(server) {
                    println!(
                        "- {}: authentication needs attention: {}",
                        server.name, hint
                    );
                } else {
                    println!("- {}: configuration ready", server.name);
                }
            }
            println!("Run 'zavora-cli mcp doctor' for live connectivity diagnostics.");
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Models => {
            print_model_catalog(cfg);
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Provider(provider_name) => {
            let new_provider = parse_provider_name(&provider_name)?;
            let mut switched_cfg = cfg.clone();
            switched_cfg.switch_provider(new_provider);

            match build_single_runner_for_chat(
                &switched_cfg,
                session_service.clone(),
                runtime_tools,
                tool_confirmation,
                telemetry,
            )
            .await
            {
                Ok((new_runner, new_resolved_provider, new_model_name)) => {
                    *runner = new_runner;
                    *resolved_provider = new_resolved_provider;
                    *model_name = new_model_name;
                    telemetry.emit(
                        "chat.provider_switched",
                        json!({
                            "provider": format!("{:?}", resolved_provider).to_ascii_lowercase(),
                            "model": model_name.clone()
                        }),
                    );
                    switched_cfg.provider = *resolved_provider;
                    switched_cfg.model = Some(model_name.clone());
                    switched_cfg.worker_provider = *resolved_provider;
                    switched_cfg.worker_model = model_name.clone();
                    *cfg = switched_cfg;
                    tracing::info!(
                        provider = ?resolved_provider,
                        model = %model_name,
                        "Switched model provider"
                    );
                    println!(
                        "Switched provider to {:?} (model={}). Session continuity preserved.",
                        resolved_provider, model_name
                    );
                    if cfg.planner_provider_source == ProviderSource::ChatShared {
                        println!(
                            "Planner follows: {:?}/{}.",
                            cfg.planner_provider, cfg.planner_model
                        );
                    }
                }
                Err(err) => {
                    eprintln!("{}", format_cli_error(&err, cfg.show_sensitive_config));
                    println!(
                        "Provider remains {:?} (model={}).",
                        resolved_provider, model_name
                    );
                }
            }

            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Model(next_model) | ChatCommand::Worker(next_model) => {
            let chosen_model = match next_model {
                Some(value) => Some(value),
                None => prompt_model_picker(*resolved_provider, model_name)?,
            };
            let Some(chosen_model) = chosen_model else {
                println!(
                    "Model unchanged ('{}' on provider {:?}).",
                    model_name, resolved_provider
                );
                return Ok(ChatCommandAction::Continue);
            };

            let mut switched_cfg = cfg.clone();
            switched_cfg.model = Some(chosen_model.clone());
            switched_cfg.worker_model = chosen_model;

            match build_single_runner_for_chat(
                &switched_cfg,
                session_service.clone(),
                runtime_tools,
                tool_confirmation,
                telemetry,
            )
            .await
            {
                Ok((new_runner, new_resolved_provider, new_model_name)) => {
                    *runner = new_runner;
                    *resolved_provider = new_resolved_provider;
                    *model_name = new_model_name;
                    telemetry.emit(
                        "chat.model_switched",
                        json!({
                            "provider": format!("{:?}", resolved_provider).to_ascii_lowercase(),
                            "model": model_name.clone()
                        }),
                    );
                    switched_cfg.provider = *resolved_provider;
                    switched_cfg.model = Some(model_name.clone());
                    switched_cfg.worker_provider = *resolved_provider;
                    switched_cfg.worker_model = model_name.clone();
                    *cfg = switched_cfg;
                    tracing::info!(
                        provider = ?resolved_provider,
                        model = %model_name,
                        "Switched model"
                    );
                    println!(
                        "Switched model to '{}' on provider {:?}. Session continuity preserved.",
                        model_name, resolved_provider
                    );
                }
                Err(err) => {
                    eprintln!("{}", format_cli_error(&err, cfg.show_sensitive_config));
                    println!(
                        "Model remains '{}' on provider {:?}.",
                        model_name, resolved_provider
                    );
                }
            }

            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::PlannerProvider(provider_name) => {
            let provider = parse_provider_name(&provider_name)?;
            if provider == Provider::Auto {
                return Err(anyhow::anyhow!("planner provider must be explicit"));
            }
            let mut switched_cfg = cfg.clone();
            switched_cfg.switch_planner_provider(provider);
            match build_single_runner_for_chat(
                &switched_cfg,
                session_service.clone(),
                runtime_tools,
                tool_confirmation,
                telemetry,
            )
            .await
            {
                Ok((new_runner, _, _)) => {
                    *runner = new_runner;
                    *cfg = switched_cfg;
                    println!(
                        "Planner switched to {:?}/{}. Worker and session are unchanged.",
                        cfg.planner_provider, cfg.planner_model
                    );
                }
                Err(error) => eprintln!("{}", format_cli_error(&error, cfg.show_sensitive_config)),
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Planner(next_model) => {
            let chosen = match next_model {
                Some(model) => Some(model),
                None => prompt_model_picker(cfg.planner_provider, &cfg.planner_model)?,
            };
            let Some(chosen) = chosen else {
                println!(
                    "Planner unchanged: {:?}/{}",
                    cfg.planner_provider, cfg.planner_model
                );
                return Ok(ChatCommandAction::Continue);
            };
            let mut switched_cfg = cfg.clone();
            switched_cfg.planner_model = chosen;
            match build_single_runner_for_chat(
                &switched_cfg,
                session_service.clone(),
                runtime_tools,
                tool_confirmation,
                telemetry,
            )
            .await
            {
                Ok((new_runner, _, _)) => {
                    *runner = new_runner;
                    *cfg = switched_cfg;
                    println!(
                        "Planner switched to {:?}/{}. Worker and session are unchanged.",
                        cfg.planner_provider, cfg.planner_model
                    );
                }
                Err(error) => eprintln!("{}", format_cli_error(&error, cfg.show_sensitive_config)),
            }
            Ok(ChatCommandAction::Continue)
        }
        #[cfg(feature = "governed-core")]
        ChatCommand::Agent => {
            match crate::governed::set_session_mode(cfg, crate::governance::WorkMode::Auto).await {
                Ok(()) => println!(
                    "  {DIM}Mode is now AUTO (`/agent` is `--mode auto` with the governed core): \
                     edits run without asking; commands and tools with effects still ask.{RESET}"
                ),
                Err(error) => eprintln!("{}", format_cli_error(&error, cfg.show_sensitive_config)),
            }
            Ok(ChatCommandAction::Continue)
        }
        #[cfg(not(feature = "governed-core"))]
        ChatCommand::Agent => {
            use crate::tools::confirming::{is_agent_mode, trust_tool};
            if is_agent_mode() {
                println!("  {DIM}Agent mode is already active.{RESET}");
                return Ok(ChatCommandAction::Continue);
            }
            eprintln!();
            eprintln!("  {BOLD}{YELLOW}⚠  Agent mode{RESET}");
            eprintln!("  {DIM}This will auto-approve fs_read, fs_write, and execute_bash");
            eprintln!("  for the rest of this session. The agent will be able to read,");
            eprintln!("  write, and execute without asking.{RESET}");
            eprintln!();
            eprint!("  {DIM}Enable agent mode? [{GREEN}y{DIM}/{GREEN}n{DIM}]:{RESET} ");
            let _ = std::io::stderr().flush();
            let input = tokio::task::spawn_blocking(|| {
                let mut buf = String::new();
                let _ = std::io::stdin().read_line(&mut buf);
                buf.trim().to_lowercase()
            })
            .await
            .unwrap_or_default();
            if input == "y" || input == "yes" {
                trust_tool("fs_read");
                trust_tool("fs_write");
                trust_tool("execute_bash");
                eprintln!("  {GREEN}✓ Agent mode enabled.{RESET}");
            } else {
                eprintln!("  {DIM}Cancelled.{RESET}");
            }
            eprintln!();
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::AutoCompact => {
            cfg.auto_compact_enabled = !cfg.auto_compact_enabled;
            let status = if cfg.auto_compact_enabled {
                "enabled"
            } else {
                "disabled"
            };
            println!(
                "Auto-compaction {status} (threshold={:.0}%, target={:.0}%)",
                cfg.compaction_threshold * 100.0,
                cfg.compaction_target * 100.0
            );
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Memory(sub) => {
            let parts: Vec<&str> = sub.split_whitespace().collect();
            match parts.first().copied() {
                Some("recall") => {
                    let query = parts.get(1..).map(|p| p.join(" ")).unwrap_or_default();
                    match crate::agents::memory::recall(&query, 10).await {
                        Ok(results) if results.is_empty() => {
                            println!("No memories found for: {}", query);
                        }
                        Ok(results) => {
                            println!("Found {} memories:", results.len());
                            for text in results {
                                println!("  • {}", text);
                            }
                        }
                        Err(e) => eprintln!("Recall failed: {e}"),
                    }
                }
                Some("remember") => {
                    let text = parts.get(1..).map(|p| p.join(" ")).unwrap_or_default();
                    if text.is_empty() {
                        println!("Usage: /memory remember <text>");
                    } else {
                        match crate::agents::memory::remember(&text).await {
                            Ok(()) => println!("Stored: {}", text),
                            Err(e) => eprintln!("Remember failed: {e}"),
                        }
                    }
                }
                Some("forget") => {
                    let selector = parts.get(1..).map(|p| p.join(" ")).unwrap_or_default();
                    if selector.is_empty() {
                        println!("Usage: /memory forget <selector>");
                    } else {
                        match crate::agents::memory::forget(&selector).await {
                            Ok(count) => println!("Removed {} memories", count),
                            Err(e) => eprintln!("Failed to forget: {e}"),
                        }
                    }
                }
                _ => {
                    println!("Usage: /memory recall|remember|forget <args>");
                }
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Time(query) => {
            if query.trim().is_empty() {
                let ctx = TimeAgent::handshake();
                println!("Current time: {}", ctx.now_iso);
                println!("Timezone: {}", ctx.timezone);
                println!("Weekday: {}", ctx.weekday);
                println!("Date: {}", ctx.date);
            } else {
                match TimeAgent::parse_relative(&query) {
                    Ok(dt) => println!("{} → {}", query, dt.to_rfc3339()),
                    Err(e) => eprintln!("Failed to parse: {e}"),
                }
            }
            Ok(ChatCommandAction::Continue)
        }
        #[cfg(feature = "governed-core")]
        ChatCommand::Allow(pattern) => {
            println!(
                "{}",
                crate::governed::rules::command(cfg, &format!("allow-session {pattern}")).await
            );
            Ok(ChatCommandAction::Continue)
        }
        #[cfg(feature = "governed-core")]
        ChatCommand::Deny(pattern) => {
            println!(
                "{}",
                crate::governed::rules::command(cfg, &format!("deny {pattern}")).await
            );
            Ok(ChatCommandAction::Continue)
        }
        #[cfg(not(feature = "governed-core"))]
        ChatCommand::Allow(pattern) => {
            crate::tools::confirming::trust_tool(&pattern);
            println!("Session rule added: always allow '{pattern}'");
            Ok(ChatCommandAction::Continue)
        }
        #[cfg(not(feature = "governed-core"))]
        ChatCommand::Deny(pattern) => {
            crate::tools::confirming::deny_tool(&pattern);
            println!("Session rule added: always deny '{pattern}'");
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Sandbox => {
            #[cfg(feature = "governed-core")]
            println!("{}", crate::governed::sandbox::describe(cfg));
            #[cfg(not(feature = "governed-core"))]
            println!("{}", crate::governance::SANDBOX_NEEDS_GOVERNED_CORE);
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Permissions(argument) => {
            if let Some(run_id) = crate::agent_supervisor::decide_target(&argument) {
                let store = crate::agent_supervisor::AgentRunStore::open_default().await?;
                println!(
                    "{}",
                    crate::agent_supervisor::decide_run_interactively(&store, run_id, cfg).await
                );
                return Ok(ChatCommandAction::Continue);
            }
            #[cfg(feature = "governed-core")]
            println!("{}", crate::governed::rules::command(cfg, &argument).await);
            #[cfg(not(feature = "governed-core"))]
            {
                let _ = argument;
                println!("{}", crate::governance::PERMISSIONS_NEED_GOVERNED_CORE);
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Mode(argument) => {
            #[cfg(feature = "governed-core")]
            {
                let argument = argument.trim();
                if argument.is_empty() {
                    let mode = crate::governed::session_mode(cfg).await;
                    println!(
                        "Mode: {} (`/mode build|plan|auto|read-only` changes it)",
                        mode.label()
                    );
                } else if let Some(mode) = crate::governance::WorkMode::parse(argument) {
                    match crate::governed::set_session_mode(cfg, mode).await {
                        Ok(()) => {
                            cfg.mode = Some(mode);
                            println!("Mode is now {}.", mode.label());
                        }
                        Err(error) => {
                            eprintln!("{}", format_cli_error(&error, cfg.show_sensitive_config))
                        }
                    }
                } else {
                    println!("Usage: /mode build|plan|auto|read-only");
                }
            }
            #[cfg(not(feature = "governed-core"))]
            {
                let _ = argument;
                println!(
                    "The classic chat has no modes in this build; the Workspace has BUILD and \
                     PLAN, and a build with the governed core adds modes here too."
                );
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Freeze(reason) => {
            crate::governance::freeze(&reason);
            println!("{}", crate::governance::freeze_notice());
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Unfreeze => {
            crate::governance::unfreeze();
            println!("Kill switch lifted; tools and models run again.");
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Trust(argument) => {
            println!(
                "{}",
                crate::governance::trust::interactive_command(&argument)
            );
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Undo => {
            match crate::file_history::undo_last() {
                Ok(msg) => println!("✓ {msg}"),
                Err(e) => println!("Cannot undo: {e}"),
            }
            Ok(ChatCommandAction::Continue)
        }
        ChatCommand::Ralph(prompt) => {
            if prompt.trim().is_empty() {
                println!("Usage: /ralph <prompt>");
                println!("Runs the Ralph autonomous development pipeline.");
                return Ok(ChatCommandAction::Continue);
            }
            telemetry.emit(
                "chat.ralph.invoked",
                json!({
                    "provider": format!("{:?}", resolved_provider).to_ascii_lowercase(),
                    "model": model_name.clone(),
                }),
            );
            println!("Starting Ralph pipeline...");
            let retrieval = crate::retrieval::DisabledRetrievalService;
            match crate::ralph::run_ralph(
                cfg,
                prompt,
                crate::ralph::RalphRunOptions {
                    phase: None,
                    resume: false,
                    output_dir: None,
                    output_format: crate::cli::OutputFormat::Text,
                    always_approve: false,
                },
                telemetry,
                &retrieval,
            )
            .await
            {
                Ok(()) => println!("Ralph pipeline completed."),
                Err(e) => eprintln!("Ralph pipeline failed: {e}"),
            }
            Ok(ChatCommandAction::Continue)
        }
    }
}

async fn run_chat_classic(
    mut cfg: RuntimeConfig,
    retrieval_service: Arc<dyn RetrievalService>,
    runtime_tools: ResolvedRuntimeTools,
    tool_confirmation: ToolConfirmationSettings,
    telemetry: &TelemetrySink,
) -> Result<()> {
    let session_service = build_session_service(&cfg).await?;
    // Runs the chat starts begin in the session's mode.
    #[cfg(feature = "governed-core")]
    {
        cfg.mode = Some(crate::governed::session_mode(&cfg).await);
    }
    let (mut runner, mut resolved_provider, mut model_name) = build_single_runner_for_chat(
        &cfg,
        session_service.clone(),
        &runtime_tools,
        &tool_confirmation,
        telemetry,
    )
    .await?;

    cfg.provider = resolved_provider;
    cfg.model = Some(model_name.clone());

    telemetry.emit(
        "chat.started",
        json!({
            "provider": format!("{:?}", resolved_provider).to_ascii_lowercase(),
            "model": model_name.clone(),
            "profile": cfg.profile.clone()
        }),
    );

    tracing::info!(provider = ?resolved_provider, model = %model_name, "Using model");
    print_startup_banner(&cfg);
    if buffered_output_required(cfg.guardrail_output_mode) {
        println!(
            "  {YELLOW}Guardrail output mode {:?} active: responses will be buffered.{RESET}",
            cfg.guardrail_output_mode
        );
        println!();
    }
    let mut rl = rustyline::DefaultEditor::new().context("failed to initialize readline")?;
    let workspace = std::env::current_dir().unwrap_or_default();

    println!("  Ready. Describe the outcome you want, or type /help.");
    println!();

    let mut checkpoint_store = CheckpointStore::load_from_disk(&workspace);
    let mut last_ctrl_c: Option<std::time::Instant> = None;

    loop {
        // Compute context usage from live session data
        let context_usage = match snapshot_session_events(&session_service, &cfg).await {
            Ok(events) => {
                let provider_str = format!("{:?}", resolved_provider).to_ascii_lowercase();
                Some(compute_context_usage(&events, &provider_str, &model_name))
            }
            Err(_) => None,
        };
        let prompt = build_prompt(&checkpoint_store, context_usage.as_ref());
        let input = match rl.readline(&prompt) {
            Ok(line) => line,
            Err(rustyline::error::ReadlineError::Interrupted) => {
                if let Some(prev) = last_ctrl_c
                    && prev.elapsed() < std::time::Duration::from_secs(2)
                {
                    println!();
                    break;
                }
                last_ctrl_c = Some(std::time::Instant::now());
                println!(
                    "\n{}Press Ctrl+C again to exit.{}",
                    crate::theme::DIM,
                    crate::theme::RESET
                );
                continue;
            }
            Err(rustyline::error::ReadlineError::Eof) => break,
            Err(e) => return Err(anyhow::anyhow!("readline error: {e}")),
        };
        let input = input.trim();
        if input.is_empty() {
            continue;
        }
        last_ctrl_c = None; // Reset double Ctrl+C window on valid input
        rl.add_history_entry(input).ok();
        if input.eq_ignore_ascii_case("/exit") || input.eq_ignore_ascii_case("exit") {
            break;
        }
        let mut prompt_input = input.to_string();

        match parse_chat_command(input) {
            ParsedChatCommand::NotACommand => {}
            ParsedChatCommand::MissingArgument { usage } => {
                println!("Usage: {usage}");
                continue;
            }
            ParsedChatCommand::UnknownCommand(command) => {
                match crate::skills::expand_skill_command(input) {
                    Ok(Some(expanded)) => prompt_input = expanded,
                    Ok(None) => {
                        let bare = command.trim_start_matches('/');
                        if let Some(suggestion) = suggest_command(bare) {
                            println!("Unknown command '{command}'. {suggestion}");
                        } else {
                            println!("Unknown command '{command}'. Use /help.");
                        }
                        continue;
                    }
                    Err(error) => {
                        println!("Skill discovery failed: {error}");
                        continue;
                    }
                }
            }
            ParsedChatCommand::Command(command) => {
                let action = dispatch_chat_command(
                    command,
                    &mut cfg,
                    &mut runner,
                    &mut resolved_provider,
                    &mut model_name,
                    &session_service,
                    &runtime_tools,
                    &tool_confirmation,
                    &retrieval_service,
                    telemetry,
                    context_usage.as_ref(),
                    &mut checkpoint_store,
                )
                .await?;
                // Persist checkpoint store after any command that may mutate it
                let _ = checkpoint_store.save_to_disk(&workspace);
                if matches!(action, ChatCommandAction::Exit) {
                    break;
                }
                continue;
            }
        }

        let guarded_input = match apply_guardrail(
            &cfg,
            telemetry,
            "input",
            cfg.guardrail_input_mode,
            &prompt_input,
        ) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("{}", format_cli_error(&err, cfg.show_sensitive_config));
                continue;
            }
        };

        if buffered_output_required(cfg.guardrail_output_mode) {
            println!();
            let answer = run_prompt_with_retrieval(
                &runner,
                &cfg,
                &guarded_input,
                retrieval_service.as_ref(),
                telemetry,
            )
            .await?;
            let answer = match apply_guardrail(
                &cfg,
                telemetry,
                "output",
                cfg.guardrail_output_mode,
                &answer,
            ) {
                Ok(text) => text,
                Err(err) => {
                    eprintln!("{}", format_cli_error(&err, cfg.show_sensitive_config));
                    continue;
                }
            };
            // Render markdown for buffered output
            let mut md_state = crate::markdown::ParseState::new();
            let mut buf = answer.clone();
            buf.push('\n');
            let mut offset = 0;
            let mut stdout = std::io::stdout();
            loop {
                let input = winnow::Partial::new(&buf[offset..]);
                match crate::markdown::parse_markdown(input, &mut stdout, &mut md_state) {
                    Ok(parsed) => {
                        offset += winnow::stream::Offset::offset_from(&parsed, &input);
                        let _ = std::io::Write::flush(&mut stdout);
                        md_state.newline = md_state.set_newline;
                        md_state.set_newline = false;
                    }
                    _ => break,
                }
            }
            println!();
        } else {
            println!();
            let answer = run_prompt_streaming_with_retrieval(
                &runner,
                &cfg,
                &guarded_input,
                retrieval_service.as_ref(),
                telemetry,
            )
            .await?;
            if matches!(cfg.guardrail_output_mode, GuardrailMode::Observe)
                && let Err(err) = apply_guardrail(
                    &cfg,
                    telemetry,
                    "output",
                    cfg.guardrail_output_mode,
                    &answer,
                )
            {
                eprintln!("{}", format_cli_error(&err, cfg.show_sensitive_config));
            }
        }

        // Check if auto-compaction should trigger
        if cfg.auto_compact_enabled
            && let Ok(events) = snapshot_session_events(&session_service, &cfg).await
        {
            let provider_str = format!("{:?}", resolved_provider).to_ascii_lowercase();
            let usage = compute_context_usage(&events, &provider_str, &model_name);
            if usage.utilization() >= cfg.compaction_threshold {
                println!();
                println!(
                    "{}Auto-compacting ({}% usage)...{}",
                    crate::theme::DIM,
                    (usage.utilization() * 100.0) as u32,
                    crate::theme::RESET
                );
                // Multi-strategy compaction: cheap stale-tool-result elision
                // first, LLM summarization only as a fallback. `auto_compact`
                // re-checks the threshold itself and names the strategy it used,
                // which is what makes Requirement 12.4 observable.
                match crate::compact::auto_compact(&session_service, &cfg).await {
                    Ok(msg) => println!("{}{}{}", crate::theme::DIM, msg, crate::theme::RESET),
                    Err(e) => eprintln!("Auto-compaction failed: {e}"),
                }
                println!();
            }
        }
    }

    // Cleanup browser session if started
    #[cfg(feature = "browser")]
    crate::tools::browser::cleanup_browser().await;

    Ok(())
}

/// Start an interactive chat using the retained terminal workspace when a TTY is
/// available. Set `ZAVORA_CLASSIC=1` to keep the line-oriented interface.
pub async fn run_chat(
    cfg: RuntimeConfig,
    retrieval_service: Arc<dyn RetrievalService>,
    runtime_tools: ResolvedRuntimeTools,
    tool_confirmation: ToolConfirmationSettings,
    telemetry: &TelemetrySink,
) -> Result<()> {
    use std::io::IsTerminal;

    let classic = std::env::var_os("ZAVORA_CLASSIC").is_some()
        || !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
        || std::env::var("TERM").is_ok_and(|term| term == "dumb");

    if classic {
        run_chat_classic(
            cfg,
            retrieval_service,
            runtime_tools,
            tool_confirmation,
            telemetry,
        )
        .await
    } else {
        crate::tui::run_tui_chat(
            cfg,
            retrieval_service,
            runtime_tools,
            tool_confirmation,
            telemetry,
        )
        .await
    }
}
