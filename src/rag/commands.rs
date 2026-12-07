//! `zavora-cli rag ingest | status | list | search | clear`.

use std::path::PathBuf;

use anyhow::Result;

use super::embedder::kind_name;
use super::index::{self, IndexStore, RagIndex};
use super::{RagSettings, StoreLocation};
use crate::cli::RagCommands;

/// Runs one `rag` subcommand with `settings`, printing to stdout.
///
/// # Errors
///
/// Returns an error when the index cannot be opened, the embedder conflicts with
/// the index, or ingesting or searching fails.
pub async fn run(command: &RagCommands, settings: &RagSettings) -> Result<()> {
    let location = StoreLocation::resolve(&settings.store, &settings.cwd)?;
    match command {
        RagCommands::Ingest { paths } => ingest(settings, &location, paths).await,
        RagCommands::Status { json } => status(&location, *json).await,
        RagCommands::List { json } => list(&location, *json).await,
        RagCommands::Search { query, top_k, json } => {
            search(settings, &location, query, *top_k, *json).await
        }
        RagCommands::Clear => {
            if index::clear(&location)? {
                println!("Removed the RAG index at {}.", location.display());
            } else {
                println!("No RAG index at {}.", location.display());
            }
            Ok(())
        }
    }
}

fn no_index(location: &StoreLocation) {
    println!(
        "No RAG index at {}. Create one with `zavora-cli rag ingest <path>`.",
        location.display()
    );
}

async fn ingest(settings: &RagSettings, location: &StoreLocation, paths: &[PathBuf]) -> Result<()> {
    let notice = |line: &str| eprintln!("{line}");
    let index = RagIndex::open(settings, true, &notice).await?;
    let identity = index.embedder();
    if identity.is_hosted() {
        eprintln!(
            "Embedding with {}: the text of every new or changed file is sent to that provider.",
            identity.model
        );
    }
    let report = index.ingest(paths, &settings.cwd).await?;
    println!(
        "Indexed into {} with the {} embedder: {} added, {} updated, {} unchanged, {} removed, {} skipped; {} chunks in the index.",
        location.display(),
        kind_name(identity.kind),
        report.added,
        report.updated,
        report.unchanged,
        report.removed,
        report.skipped,
        report.chunks
    );
    for path in &report.outside {
        eprintln!(
            "Not ingested again: {path} is outside the project; name it to ingest it, for example `zavora-cli rag ingest {path}`."
        );
    }
    if identity.kind == crate::cli::RagEmbedder::Lexical && report.added + report.updated > 0 {
        println!(
            "The lexical embedder matches words, not meanings; see docs/RAG.md for the local, openai and gemini embedders."
        );
    }
    Ok(())
}

async fn status(location: &StoreLocation, json: bool) -> Result<()> {
    if !location.exists() {
        if json {
            println!(
                "{}",
                serde_json::json!({ "store": location.display(), "kind": location.kind_label(), "exists": false })
            );
        } else {
            no_index(location);
        }
        return Ok(());
    }
    let store = IndexStore::open(location.clone(), false).await?;
    let status = store.status().await?;
    if json {
        let mut value = serde_json::to_value(&status)?;
        value["exists"] = serde_json::Value::Bool(true);
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    println!("RAG index: {} ({} store)", status.store, status.kind);
    match (&status.embedder, &status.model, status.dimensions) {
        (Some(kind), Some(model), Some(dimensions)) => {
            println!("Embedder: {kind} ({model}, {dimensions} dimensions)")
        }
        _ => println!("Embedder: not chosen yet (nothing ingested)"),
    }
    println!("Files: {} ({} chunks)", status.files, status.chunks);
    if !status.roots.is_empty() {
        println!("Ingested paths: {}", status.roots.join(", "));
    }
    if let Some(updated_at) = &status.updated_at {
        println!("Last ingest: {updated_at}");
    }
    if status.changed.is_empty() && status.missing.is_empty() {
        println!("Up to date with the files on disk.");
    } else {
        for path in &status.changed {
            println!("  changed: {path}");
        }
        for path in &status.missing {
            println!("  missing: {path}");
        }
        println!("Run `zavora-cli rag ingest` to bring the index up to date.");
    }
    Ok(())
}

async fn list(location: &StoreLocation, json: bool) -> Result<()> {
    if !location.exists() {
        if json {
            println!("[]");
        } else {
            no_index(location);
        }
        return Ok(());
    }
    let files = IndexStore::open(location.clone(), false)
        .await?
        .files()
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&files)?);
        return Ok(());
    }
    if files.is_empty() {
        println!("The RAG index at {} holds no files.", location.display());
    }
    for file in &files {
        println!(
            "{:>5} chunks  {:>9} bytes  {}",
            file.chunks, file.bytes, file.path
        );
    }
    Ok(())
}

async fn search(
    settings: &RagSettings,
    location: &StoreLocation,
    query: &str,
    top_k: usize,
    json: bool,
) -> Result<()> {
    if !location.exists() {
        anyhow::bail!(
            "no RAG index at {}; create one with `zavora-cli rag ingest <path>`",
            location.display()
        );
    }
    let notice = |line: &str| eprintln!("{line}");
    let index = RagIndex::open(settings, false, &notice).await?;
    let passages = index.search(query, top_k).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&passages)?);
        return Ok(());
    }
    if passages.is_empty() {
        println!("No passages match.");
    }
    for (rank, passage) in passages.iter().enumerate() {
        let stale = if passage.stale {
            "  [changed since ingest]"
        } else {
            ""
        };
        println!(
            "{}. {}:{}-{}  (score {:.3}){stale}",
            rank + 1,
            passage.path,
            passage.start_line,
            passage.end_line,
            passage.score
        );
        let lines: Vec<&str> = passage.text.lines().collect();
        for line in lines.iter().take(6) {
            println!("   | {line}");
        }
        if lines.len() > 6 {
            println!("   | ... {} more lines", lines.len() - 6);
        }
    }
    Ok(())
}

/// One line for `doctor`: where the index is and what it holds.
pub async fn summary(settings: &RagSettings) -> String {
    let Ok(location) = StoreLocation::resolve(&settings.store, &settings.cwd) else {
        return "unavailable (no home directory for the user store)".to_string();
    };
    if !location.exists() {
        return format!(
            "no index at {} (create one with `zavora-cli rag ingest <path>`)",
            location.display()
        );
    }
    match IndexStore::open(location.clone(), false).await {
        Ok(store) => {
            let files = store.files().await.map(|files| files.len()).unwrap_or(0);
            let embedder = store
                .embedder()
                .await
                .ok()
                .flatten()
                .map(|identity| kind_name(identity.kind).to_string())
                .unwrap_or_else(|| "none yet".to_string());
            format!(
                "{} ({} files, embedder {embedder}); the agent searches it with rag_search",
                location.display(),
                files
            )
        }
        Err(error) => format!("{} is unreadable: {error:#}", location.display()),
    }
}
