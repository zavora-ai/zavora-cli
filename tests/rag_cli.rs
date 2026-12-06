//! `zavora-cli rag` as separate processes: an index ingested by one run is
//! found by the next, and the commands report and clear it.
#![cfg(feature = "rag")]

use std::path::Path;
use std::process::{Command, Output, Stdio};

/// Runs the binary in `workspace` with a private HOME and no credentials. The
/// lexical embedder is named, so no build of this test fetches a model.
fn zavora(workspace: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zavora-cli"))
        .args(["--rag-embedder", "lexical"])
        .args(args)
        .current_dir(workspace)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", workspace)
        .stdin(Stdio::null())
        .output()
        .expect("binary runs")
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn an_index_built_by_one_run_is_searched_by_the_next_and_cleared() {
    let workspace = tempfile::tempdir().expect("workspace");
    let root = workspace.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    std::fs::write(
        root.join("docs/backups.md"),
        "# Backups\n\nNightly backups are copied to the cold storage bucket.\n",
    )
    .unwrap();
    std::fs::write(
        root.join("docs/onboarding.md"),
        "# Onboarding\n\nNew engineers pair with a mentor for two weeks.\n",
    )
    .unwrap();

    let ingested = stdout(&zavora(root, &["rag", "ingest", "docs"]));
    assert!(ingested.contains("2 added"), "{ingested}");

    let found = stdout(&zavora(
        root,
        &["rag", "search", "where do backups go", "--json"],
    ));
    let passages: serde_json::Value = serde_json::from_str(&found).expect("JSON passages");
    assert_eq!(passages[0]["path"], "docs/backups.md");
    assert_eq!(passages[0]["start_line"], 1);
    assert_eq!(passages[0]["stale"], false);

    let status: serde_json::Value =
        serde_json::from_str(&stdout(&zavora(root, &["rag", "status", "--json"]))).unwrap();
    assert_eq!(
        (
            &status["exists"],
            &status["files"],
            &status["embedder"],
            &status["store"]
        ),
        (
            &serde_json::json!(true),
            &serde_json::json!(2),
            &serde_json::json!("lexical"),
            &serde_json::json!(".zavora/rag")
        )
    );

    let again = stdout(&zavora(root, &["rag", "ingest"]));
    assert!(again.contains("2 unchanged"), "{again}");

    let cleared = stdout(&zavora(root, &["rag", "clear"]));
    assert!(cleared.contains("Removed the RAG index"), "{cleared}");
    let missing = zavora(root, &["rag", "search", "backups"]);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("zavora-cli rag ingest"),
        "{missing:?}"
    );
}
