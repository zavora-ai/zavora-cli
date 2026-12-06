//! The project RAG index: files ingested with `zavora-cli rag ingest`, kept in a
//! local SQLite store that the `rag` commands and the agent's `rag_search` tool
//! share. See `docs/RAG.md`.

pub mod chunker;
pub mod commands;
pub mod embedder;
pub mod index;
pub mod store;
#[cfg(test)]
mod tests;
pub mod tool;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::cli::RagEmbedder;
use crate::config::RuntimeConfig;

/// The RAG settings of one run: where the index lives and which embedder to use.
#[derive(Debug, Clone)]
pub struct RagSettings {
    /// `project`, `user`, or a directory.
    pub store: String,
    /// The requested embedder; `auto` follows the index.
    pub embedder: RagEmbedder,
    /// The directory the run started in; the project root is found from it.
    pub cwd: PathBuf,
}

impl RagSettings {
    /// The settings `cfg` resolved, for a run started in `cwd`.
    pub fn from_config(cfg: &RuntimeConfig, cwd: &Path) -> Self {
        Self {
            store: cfg.rag_store.clone(),
            embedder: cfg.rag_embedder,
            cwd: cwd.to_path_buf(),
        }
    }
}

static SETTINGS: OnceLock<RagSettings> = OnceLock::new();

/// Records this run's settings for the agent's `rag_search` tool, which is built
/// without a configuration. Set once, after the configuration resolves.
pub fn install_settings(settings: RagSettings) {
    let _ = SETTINGS.set(settings);
}

/// This run's settings, or the defaults for the working directory.
pub fn installed_settings() -> RagSettings {
    SETTINGS.get().cloned().unwrap_or_else(|| RagSettings {
        store: "project".to_string(),
        embedder: RagEmbedder::Auto,
        cwd: std::env::current_dir().unwrap_or_default(),
    })
}

/// Which kind of location holds an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    /// `.zavora/rag/` at the project root.
    Project,
    /// `~/.zavora/rag/<project>/`, outside the repository.
    User,
    /// A directory the user named.
    Directory,
}

/// Where an index lives, and the project it indexes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreLocation {
    /// The directory holding `index.db`.
    pub dir: PathBuf,
    pub kind: StoreKind,
    /// The project root: the nearest directory with `.git`, else the working
    /// directory. Indexed paths are stored relative to it.
    pub root: PathBuf,
}

/// The index file inside a store directory.
pub const INDEX_FILE: &str = "index.db";

impl StoreLocation {
    /// Resolves a `rag_store` setting for a run started in `cwd`.
    ///
    /// # Errors
    ///
    /// Returns an error when `user` is asked for and no home directory is set.
    pub fn resolve(setting: &str, cwd: &Path) -> Result<Self> {
        let root = crate::governance::trust::project_root(cwd);
        let (dir, kind) = match setting.trim() {
            "" | "project" => (root.join(".zavora").join("rag"), StoreKind::Project),
            "user" => {
                let home = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .filter(|home| !home.is_empty())
                    .context("rag_store = \"user\" needs HOME to be set")?;
                let digest = Sha256::digest(root.to_string_lossy().as_bytes());
                let key: String = digest[..8]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                let name = root
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "root".to_string());
                (
                    PathBuf::from(home)
                        .join(".zavora")
                        .join("rag")
                        .join(format!("{name}-{key}")),
                    StoreKind::User,
                )
            }
            path => {
                let path = PathBuf::from(path);
                let dir = if path.is_absolute() {
                    path
                } else {
                    root.join(path)
                };
                (dir, StoreKind::Directory)
            }
        };
        Ok(Self { dir, kind, root })
    }

    /// The index database file.
    pub fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    /// Whether an index has been created here.
    pub fn exists(&self) -> bool {
        self.index_path().is_file()
    }

    /// The store directory as a person reads it: relative to the project root
    /// when inside it.
    pub fn display(&self) -> String {
        match self.dir.strip_prefix(&self.root) {
            Ok(relative) => relative.display().to_string(),
            Err(_) => self.dir.display().to_string(),
        }
    }

    /// The store kind as the setting names it.
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            StoreKind::Project => "project",
            StoreKind::User => "user",
            StoreKind::Directory => "directory",
        }
    }
}
