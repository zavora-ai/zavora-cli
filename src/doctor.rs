use anyhow::Result;

use crate::cli::SessionBackend;
use crate::config::{RuntimeConfig, display_session_db_url};
use crate::provider::{detect_provider, env_present};
use crate::session::open_sqlite_session_service;

pub async fn run_doctor(cfg: &RuntimeConfig) -> Result<()> {
    println!(
        "Active profile: '{}' (config: {})",
        cfg.profile, cfg.config_path
    );
    if let Some(trust) = crate::governance::trust::current() {
        println!(
            "Folder trust: {} ({})",
            trust.status_line(),
            trust.root.display()
        );
    }
    #[cfg(feature = "governed-core")]
    for line in crate::governed::sandbox::describe(cfg).lines() {
        println!("Sandbox: {line}");
    }
    for line in cfg.reviewer.describe() {
        println!("Approval reviewer: {line}");
    }

    let checks = [
        ("GOOGLE_API_KEY", env_present("GOOGLE_API_KEY")),
        ("OPENAI_API_KEY", env_present("OPENAI_API_KEY")),
        ("ANTHROPIC_API_KEY", env_present("ANTHROPIC_API_KEY")),
        ("DEEPSEEK_API_KEY", env_present("DEEPSEEK_API_KEY")),
        ("GROQ_API_KEY", env_present("GROQ_API_KEY")),
        ("OLLAMA_HOST", env_present("OLLAMA_HOST")),
    ];

    println!("Provider environment check:");
    for (key, ok) in checks {
        let status = if ok { "set" } else { "missing" };
        println!("- {key}: {status}");
    }

    match detect_provider() {
        Some(provider) => println!("Auto provider resolution: {:?}", provider),
        None => {
            println!("Auto provider resolution: none; Anthropic is used");
            println!(
                "Tip: export ANTHROPIC_API_KEY or another provider key, or run with --provider ollama"
            );
        }
    }

    println!(
        "Session backend: {:?} (session_id: {}, app: {}, user: {})",
        cfg.session_backend, cfg.session_id, cfg.app_name, cfg.user_id
    );
    println!(
        "Agent: {} (source={}) model_override={} resources={}",
        cfg.agent_name,
        cfg.agent_source.label(),
        cfg.model.as_deref().unwrap_or("<provider-default>"),
        cfg.agent_resource_paths.len()
    );
    #[cfg(feature = "rag")]
    {
        let cwd = std::env::current_dir().unwrap_or_default();
        let settings = crate::rag::RagSettings::from_config(cfg, &cwd);
        println!(
            "RAG index: {}",
            crate::rag::commands::summary(&settings).await
        );
    }
    #[cfg(not(feature = "rag"))]
    println!("RAG index: not in this build (cargo feature `rag`)");
    if cfg.retrieval_backend != crate::cli::RetrievalBackend::Disabled {
        println!(
            "Retrieval (deprecated, use `zavora-cli rag ingest`): backend={:?}, doc_path={}, max_chunks={}, max_chars={}, min_score={}",
            cfg.retrieval_backend,
            cfg.retrieval_doc_path
                .as_deref()
                .unwrap_or("<not configured>"),
            cfg.retrieval_max_chunks,
            cfg.retrieval_max_chars,
            cfg.retrieval_min_score
        );
    }
    println!(
        "Tool confirmation: mode={:?}, required_tools={}, approved_tools={}, timeout_secs={}, retry_attempts={}, retry_delay_ms={}",
        cfg.tool_confirmation_mode,
        cfg.require_confirm_tool.len(),
        cfg.approve_tool.len(),
        cfg.tool_timeout_secs,
        cfg.tool_retry_attempts,
        cfg.tool_retry_delay_ms
    );
    println!(
        "Telemetry: enabled={} path={}",
        cfg.telemetry_enabled, cfg.telemetry_path
    );
    println!(
        "Guardrails: input_mode={:?} output_mode={:?} tool_result_mode={:?} terms={} redact_replacement={}",
        cfg.guardrail_input_mode,
        cfg.guardrail_output_mode,
        cfg.guardrail_tool_result_mode,
        cfg.guardrail_terms.len(),
        cfg.guardrail_redact_replacement
    );
    println!(
        "MCP servers: configured={}, enabled={}",
        cfg.mcp_servers.len(),
        cfg.mcp_servers
            .iter()
            .filter(|server| server.enabled.unwrap_or(true))
            .count()
    );

    print_external_tooling_check();

    if matches!(cfg.session_backend, SessionBackend::Sqlite) {
        let _service = open_sqlite_session_service(&cfg.session_db_url).await?;
        println!(
            "SQLite session DB check: ok ({})",
            display_session_db_url(cfg)
        );
    }

    Ok(())
}

pub async fn run_migrate(cfg: &RuntimeConfig) -> Result<()> {
    match cfg.session_backend {
        SessionBackend::Memory => {
            println!("Session backend is memory; no migration required.");
        }
        SessionBackend::Sqlite => {
            let _service = open_sqlite_session_service(&cfg.session_db_url).await?;
            println!(
                "SQLite migrations applied successfully: {}",
                display_session_db_url(cfg)
            );
        }
    }
    Ok(())
}

/// Report the external binaries the enabled features depend on.
///
/// Requirement 14.2. Without this, a missing `rg` degraded search silently and a
/// missing language server made the `lsp` tool look broken rather than absent.
fn print_external_tooling_check() {
    fn found(binary: &str) -> bool {
        which_in_path(binary).is_some()
    }

    // `rg` is preferred by the grep tool; `grep` is the documented fallback.
    let rg = if found("rg") {
        "found"
    } else if found("grep") {
        "missing (falling back to grep)"
    } else {
        "missing (no fallback available)"
    };
    println!("Search tooling: rg={rg}");

    if cfg!(feature = "lsp") {
        // The servers the LSP manager knows how to launch.
        let servers = [
            ("rust", "rust-analyzer"),
            ("typescript", "typescript-language-server"),
            ("python", "pyright-langserver"),
            ("go", "gopls"),
            ("c/c++", "clangd"),
        ];
        let available = servers
            .iter()
            .filter(|(_, binary)| found(binary))
            .map(|(language, binary)| format!("{language}={binary}"))
            .collect::<Vec<_>>();
        if available.is_empty() {
            println!(
                "Language servers: none found on PATH; the lsp tool will report no server for every language"
            );
        } else {
            println!("Language servers: {}", available.join(", "));
        }
    }
}

/// Minimal PATH lookup. Avoids a dependency for one diagnostic.
fn which_in_path(binary: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}
