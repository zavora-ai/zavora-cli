//! The index end to end: ingest a corpus, reopen it as a new handle, and find
//! the documents through the search the `rag search` command runs and through
//! the agent's `rag_search` tool.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use adk_rust::prelude::*;
use async_trait::async_trait;
use serde_json::json;

use super::embedder::EmbedderIdentity;
use super::index::{IndexStore, IngestReport, RagIndex};
use super::tool::RagSearchTool;
use super::{RagSettings, StoreLocation};
use crate::cli::RagEmbedder;

/// A project with a `.git` directory, so it is its own project root.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("project directory");
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    write(
        "docs/routing.md",
        "# Tool routing\n\nThe worker keeps every tool for coding requests.\n\
         Tools are never chosen from keywords in the request.\n",
    );
    write(
        "docs/release.md",
        "# Releases\n\nTag the commit, then publish the crate and the npm package.\n",
    );
    write(
        "src/billing.rs",
        "pub fn invoice_total(lines: &[u64]) -> u64 {\n    lines.iter().sum()\n}\n",
    );
    write(".env", "OPENAI_API_KEY=not-a-real-key\n");
    write("Cargo.lock", "[[package]]\nname = \"zavora\"\n");
    dir
}

fn settings(project: &Path) -> RagSettings {
    RagSettings {
        store: "project".to_string(),
        embedder: RagEmbedder::Lexical,
        cwd: project.to_path_buf(),
    }
}

fn quiet(_: &str) {}

async fn ingest(settings: &RagSettings, paths: &[&str]) -> IngestReport {
    let index = RagIndex::open(settings, true, &quiet)
        .await
        .expect("index opens");
    let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    index
        .ingest(&paths, &settings.cwd)
        .await
        .expect("ingest succeeds")
}

async fn top_path(settings: &RagSettings, query: &str) -> String {
    let index = RagIndex::open(settings, false, &quiet)
        .await
        .expect("index reopens");
    let passages = index.search(query, 3).await.expect("search runs");
    passages.first().expect("a passage").path.clone()
}

#[tokio::test]
async fn an_ingested_corpus_is_found_after_reopening_by_search_and_by_the_agent_tool() {
    let project = project();
    let settings = settings(project.path());

    // `docs` is inside `.`: each file is ingested once.
    let report = ingest(&settings, &[".", "docs"]).await;
    // `.env` is hidden and a secret; Cargo.lock is generated.
    assert_eq!(
        report,
        IngestReport {
            added: 3,
            skipped: 1,
            chunks: report.chunks,
            ..IngestReport::default()
        }
    );
    assert!(report.chunks >= 3);
    let store = project.path().join(".zavora/rag");
    assert_eq!(
        std::fs::read_to_string(store.join(".gitignore"))
            .unwrap()
            .lines()
            .last(),
        Some("*")
    );

    // A new handle, as a later process opens it.
    let index = RagIndex::open(&settings, false, &quiet).await.unwrap();
    let passages = index
        .search("how are tools chosen for coding", 3)
        .await
        .unwrap();
    let top = &passages[0];
    assert_eq!(
        (top.path.as_str(), top.start_line, top.end_line, top.stale),
        ("docs/routing.md", 1, 4, false)
    );
    assert!(top.text.contains("never chosen from keywords"));
    assert_eq!(
        top_path(&settings, "invoice total of the lines").await,
        "src/billing.rs"
    );

    let tool = RagSearchTool::new(settings.clone());
    assert!(tool.is_read_only());
    let context: Arc<dyn ToolContext> = Arc::new(adk_tool::SimpleToolContext::new("worker"));
    let found = tool
        .execute(
            context,
            json!({ "query": "publish the npm package", "top_k": 2 }),
        )
        .await
        .expect("the tool searches");
    assert_eq!(found[0]["path"], "docs/release.md");
    assert_eq!(found[0]["lines"], "1-3");
    assert!(found[0].get("stale").is_none());
    assert!(found.as_array().unwrap().len() <= 2);
}

#[tokio::test]
async fn reingest_skips_unchanged_files_updates_changed_ones_and_drops_removed_ones() {
    let project = project();
    let settings = settings(project.path());
    ingest(&settings, &["docs", "src"]).await;

    std::fs::write(
        project.path().join("docs/release.md"),
        "# Releases\n\nReleases are cut every second Tuesday.\n",
    )
    .unwrap();

    // Before the next ingest the index still answers from the old text, and says so.
    let index = RagIndex::open(&settings, false, &quiet).await.unwrap();
    let stale = index.search("publish the npm package", 1).await.unwrap();
    assert_eq!(
        (stale[0].path.as_str(), stale[0].stale),
        ("docs/release.md", true)
    );
    let status = IndexStore::open(index.store().location().clone(), false)
        .await
        .unwrap()
        .status()
        .await
        .unwrap();
    assert_eq!(status.changed, ["docs/release.md"]);
    drop(index);

    std::fs::remove_file(project.path().join("src/billing.rs")).unwrap();
    std::fs::write(
        project.path().join("docs/faq.md"),
        "Questions about caching answered here.\n",
    )
    .unwrap();
    // No paths: the ones ingested before.
    let report = ingest(&settings, &[]).await;
    assert_eq!(
        (
            report.added,
            report.updated,
            report.unchanged,
            report.removed
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(
        top_path(&settings, "when are releases cut").await,
        "docs/release.md"
    );
    assert_eq!(
        top_path(&settings, "caching questions").await,
        "docs/faq.md"
    );
    let index = RagIndex::open(&settings, false, &quiet).await.unwrap();
    assert!(
        index
            .search("invoice total", 5)
            .await
            .unwrap()
            .iter()
            .all(|passage| passage.path != "src/billing.rs")
    );
    let files: Vec<String> = index
        .store()
        .files()
        .await
        .unwrap()
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(files, ["docs/faq.md", "docs/release.md", "docs/routing.md"]);

    // A file removed and named directly leaves the index too.
    std::fs::remove_file(project.path().join("docs/faq.md")).unwrap();
    assert_eq!(ingest(&settings, &["docs/faq.md"]).await.removed, 1);

    // A file ingested by name and then deleted leaves the index on the next plain
    // ingest, and is not looked for again.
    std::fs::write(
        project.path().join("notes.md"),
        "Scratch notes on caching.\n",
    )
    .unwrap();
    assert_eq!(ingest(&settings, &["notes.md"]).await.added, 1);
    std::fs::remove_file(project.path().join("notes.md")).unwrap();
    assert_eq!(ingest(&settings, &[]).await.removed, 1);
    assert_eq!(ingest(&settings, &[]).await.removed, 0);
}

/// The index file sits in the project, so the paths it lists are the project's
/// choice: a plain re-ingest reads none outside the project.
#[tokio::test]
async fn a_plain_reingest_reads_nothing_outside_the_project() {
    let project = project();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(
        outside.path().join("notes.md"),
        "Private notes on caching.\n",
    )
    .unwrap();
    let settings = settings(project.path());
    let named = outside.path().display().to_string();
    assert_eq!(ingest(&settings, &[named.as_str()]).await.added, 1);

    std::fs::write(outside.path().join("more.md"), "More private notes.\n").unwrap();
    let report = ingest(&settings, &[]).await;
    assert_eq!(
        report,
        IngestReport {
            chunks: report.chunks,
            outside: vec![outside.path().canonicalize().unwrap().display().to_string()],
            ..IngestReport::default()
        }
    );
}

#[tokio::test]
async fn a_named_directory_that_exists_is_not_ignored_as_a_whole() {
    let project = project();
    let existing = StoreLocation::resolve("docs", project.path()).unwrap();
    IndexStore::open(existing.clone(), true).await.unwrap();
    assert!(!existing.dir.join(".gitignore").exists());
    let fresh = StoreLocation::resolve("indexes/main", project.path()).unwrap();
    IndexStore::open(fresh.clone(), true).await.unwrap();
    assert!(fresh.dir.join(".gitignore").is_file());
}

/// An embedder with another model and dimension than the index was built with.
struct OtherEmbedder;

#[async_trait]
impl adk_rag::EmbeddingProvider for OtherEmbedder {
    async fn embed(&self, text: &str) -> adk_rag::Result<Vec<f32>> {
        Ok(vec![text.len() as f32; 8])
    }

    fn dimensions(&self) -> usize {
        8
    }
}

#[tokio::test]
async fn an_index_refuses_an_embedder_of_another_model_or_dimension() {
    let project = project();
    let settings = settings(project.path());
    ingest(&settings, &["docs"]).await;

    let location = StoreLocation::resolve("project", project.path()).unwrap();
    let store = IndexStore::open(location.clone(), false).await.unwrap();
    let recorded = store.embedder().await.unwrap();
    assert_eq!(
        recorded,
        Some(EmbedderIdentity {
            kind: RagEmbedder::Lexical,
            model: "zavora/lexical-v1".to_string(),
            dimensions: 512,
        })
    );
    let other = EmbedderIdentity {
        kind: RagEmbedder::Lexical,
        model: "zavora/lexical-v2".to_string(),
        dimensions: 8,
    };
    let refused = RagIndex::with_embedder(store, Arc::new(OtherEmbedder), other, recorded)
        .await
        .err()
        .expect("a second embedder is refused")
        .to_string();
    assert!(refused.contains("rag clear"), "{refused}");

    // Another kind is refused before any key is looked up or text is sent.
    let openai = RagSettings {
        embedder: RagEmbedder::Openai,
        ..settings.clone()
    };
    let refused = RagIndex::open(&openai, false, &quiet)
        .await
        .err()
        .expect("openai is refused for a lexical index")
        .to_string();
    assert!(
        refused.contains("built with the lexical embedder"),
        "{refused}"
    );
}

#[tokio::test]
async fn clear_removes_the_index_and_leaves_the_files() {
    let project = project();
    let settings = settings(project.path());
    ingest(&settings, &["docs"]).await;
    let location = StoreLocation::resolve("project", project.path()).unwrap();
    assert!(location.exists());

    assert!(super::index::clear(&location).unwrap());
    assert!(!location.exists());
    assert!(!super::index::clear(&location).unwrap());
    assert!(project.path().join("docs/routing.md").is_file());
    let missing = IndexStore::open(location, false)
        .await
        .err()
        .expect("no index")
        .to_string();
    assert!(missing.contains("zavora-cli rag ingest"), "{missing}");
}

#[tokio::test]
async fn usage_errors_are_input_errors_that_say_what_to_run() {
    let project = project();
    let settings = settings(project.path());
    let category = |error: anyhow::Error| crate::error::categorize_error(&error);

    let missing = RagIndex::open(&settings, false, &quiet)
        .await
        .err()
        .unwrap();
    assert_eq!(category(missing), crate::error::ErrorCategory::Input);
    let index = RagIndex::open(&settings, true, &quiet).await.unwrap();
    let nothing = index.ingest(&[], project.path()).await.unwrap_err();
    assert!(
        nothing.to_string().contains("zavora-cli rag ingest ."),
        "{nothing}"
    );
    assert_eq!(category(nothing), crate::error::ErrorCategory::Input);
    let absent = index
        .ingest(&[PathBuf::from("no-such-dir")], project.path())
        .await
        .unwrap_err();
    assert_eq!(category(absent), crate::error::ErrorCategory::Input);
    let hosted = super::embedder::choose_kind(
        RagEmbedder::Auto,
        Some(&EmbedderIdentity {
            kind: RagEmbedder::Gemini,
            model: "gemini/gemini-embedding-2".to_string(),
            dimensions: 768,
        }),
    )
    .unwrap_err();
    assert!(
        hosted.to_string().contains("sends text to Google"),
        "{hosted}"
    );
    assert_eq!(category(hosted), crate::error::ErrorCategory::Input);
}

#[test]
fn stores_resolve_against_the_project_root() {
    let project = project();
    let nested = project.path().join("docs");
    let root = project.path().canonicalize().unwrap();

    let default = StoreLocation::resolve("project", &nested).unwrap();
    assert_eq!(default.dir, root.join(".zavora/rag"));
    assert_eq!(default.display(), ".zavora/rag");
    let directory = StoreLocation::resolve("indexes/main", &nested).unwrap();
    assert_eq!(directory.dir, root.join("indexes/main"));
}

/// The OpenAI embedder end to end. Sends the corpus to OpenAI: run it yourself
/// with `OPENAI_API_KEY` set and `cargo test -- --ignored openai_embeddings`.
#[tokio::test]
#[ignore = "sends text to OpenAI; needs OPENAI_API_KEY"]
async fn openai_embeddings_find_an_ingested_document() {
    let project = project();
    let settings = RagSettings {
        embedder: RagEmbedder::Openai,
        ..settings(project.path())
    };
    ingest(&settings, &["docs"]).await;
    assert_eq!(
        top_path(&settings, "shipping a new version").await,
        "docs/release.md"
    );
}

/// The in-process ONNX embedder end to end. Downloads the model (about 130 MB)
/// on first use: `cargo test --features rag-local -- --ignored local_embeddings`.
#[cfg(feature = "rag-local")]
#[tokio::test]
#[ignore = "downloads the local embedding model on first use"]
async fn local_embeddings_find_an_ingested_document_by_meaning() {
    let project = project();
    let settings = RagSettings {
        embedder: RagEmbedder::Local,
        ..settings(project.path())
    };
    ingest(&settings, &["docs", "src"]).await;
    // No word of the query appears in the release notes.
    assert_eq!(
        top_path(&settings, "shipping a new version").await,
        "docs/release.md"
    );
    assert_eq!(
        top_path(&settings, "sum of an invoice").await,
        "src/billing.rs"
    );
}
