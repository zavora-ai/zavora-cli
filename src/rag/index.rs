//! The index: the vector store, its manifest of ingested files, and the
//! embedder it was built with, all in one SQLite file.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use adk_rag::{Document, QueryOptions, RagConfig, RagPipeline, Scope, SearchResult};
use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::Row;

use super::chunker::{END_LINE, LineChunker, START_LINE, lines_contain};
use super::embedder::{self, EmbedderIdentity};
use super::store::SqliteVectorStore;
use super::{RagSettings, StoreLocation};
use crate::cli::RagEmbedder;

/// The one collection a project index holds.
pub const COLLECTION: &str = "project";

/// Files larger than this are not ingested.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Generated files that bury the passages people look for.
const GENERATED_FILE_NAMES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "uv.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
];

/// Files never ingested: environment files, key and certificate files, and
/// anything under a repository's `.git` or Zavora's `.zavora`, at any depth.
const SECRET_FILE_NAMES: &[&str] = &[".env", ".env.local", ".env.development", ".env.production"];
const SECRET_SUFFIXES: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".keystore", ".jks"];
const SECRET_FILE_PREFIXES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
const SECRET_DIRECTORIES: &[&str] = &[".git", ".zavora"];

/// The index's store, manifest and recorded embedder, opened without an
/// embedder, so status, listing and checks need no key or model.
pub struct IndexStore {
    location: StoreLocation,
    store: Arc<SqliteVectorStore>,
}

/// One ingested file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IndexedFile {
    /// Relative to the project root, or absolute outside it.
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub chunks: u64,
    pub ingested_at: String,
}

/// What `rag status` reports.
#[derive(Debug, Clone, Serialize)]
pub struct IndexStatus {
    pub store: String,
    pub kind: &'static str,
    pub embedder: Option<String>,
    pub model: Option<String>,
    pub dimensions: Option<usize>,
    pub files: usize,
    pub chunks: u64,
    /// Files whose content differs from what was ingested.
    pub changed: Vec<String>,
    /// Files that no longer exist.
    pub missing: Vec<String>,
    pub roots: Vec<String>,
    pub updated_at: Option<String>,
}

impl IndexStore {
    /// Opens the index at `location`. With `create`, a missing index is created
    /// (with a `.gitignore` that keeps it out of version control); without, a
    /// missing index is an error that says how to create one.
    ///
    /// # Errors
    ///
    /// Returns an error when the index is missing (without `create`) or cannot be
    /// opened.
    pub async fn open(location: StoreLocation, create: bool) -> Result<Self> {
        if !location.exists() {
            if !create {
                anyhow::bail!(
                    "no RAG index at {}; create one with `zavora-cli rag ingest <path>`",
                    location.display()
                );
            }
            // A directory the user named may hold other files: only a store
            // directory created here is ignored as a whole.
            let created = !location.dir.exists();
            std::fs::create_dir_all(&location.dir).with_context(|| {
                format!("cannot create the RAG store {}", location.dir.display())
            })?;
            let ignore = location.dir.join(".gitignore");
            let ours = match location.kind {
                super::StoreKind::Project => true,
                super::StoreKind::Directory => created,
                super::StoreKind::User => false,
            };
            if ours && !ignore.exists() {
                std::fs::write(
                    &ignore,
                    "# The RAG index is rebuilt with `zavora-cli rag ingest`.\n*\n",
                )
                .with_context(|| format!("cannot write {}", ignore.display()))?;
            }
        }
        let store = SqliteVectorStore::open(&location.index_path()).await?;
        for statement in [
            "CREATE TABLE IF NOT EXISTS rag_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS rag_files (
                path TEXT PRIMARY KEY,
                sha256 TEXT NOT NULL,
                bytes INTEGER NOT NULL,
                chunks INTEGER NOT NULL,
                ingested_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS rag_roots (path TEXT PRIMARY KEY)",
        ] {
            sqlx::query(statement).execute(store.pool()).await?;
        }
        Ok(Self {
            location,
            store: Arc::new(store),
        })
    }

    /// Where the index lives.
    pub fn location(&self) -> &StoreLocation {
        &self.location
    }

    async fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query("SELECT value FROM rag_meta WHERE key = ?")
            .bind(key)
            .fetch_optional(self.store.pool())
            .await?
            .map(|row| row.get("value")))
    }

    async fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query("INSERT INTO rag_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(value)
            .execute(self.store.pool())
            .await?;
        Ok(())
    }

    /// The embedder the index was built with, once anything was ingested.
    ///
    /// # Errors
    ///
    /// Returns an error when the recorded embedder is unreadable.
    pub async fn embedder(&self) -> Result<Option<EmbedderIdentity>> {
        let (Some(kind), Some(model), Some(dimensions)) = (
            self.meta("embedder").await?,
            self.meta("model").await?,
            self.meta("dimensions").await?,
        ) else {
            return Ok(None);
        };
        let kind = embedder::parse_kind(&kind)
            .with_context(|| format!("the index records an unknown embedder '{kind}'"))?;
        let dimensions = dimensions
            .parse()
            .with_context(|| format!("the index records unreadable dimensions '{dimensions}'"))?;
        Ok(Some(EmbedderIdentity {
            kind,
            model,
            dimensions,
        }))
    }

    async fn record_embedder(&self, identity: &EmbedderIdentity) -> Result<()> {
        self.set_meta("embedder", embedder::kind_name(identity.kind))
            .await?;
        self.set_meta("model", &identity.model).await?;
        self.set_meta("dimensions", &identity.dimensions.to_string())
            .await
    }

    /// Every ingested file, by path.
    ///
    /// # Errors
    ///
    /// Returns an error when the manifest cannot be read.
    pub async fn files(&self) -> Result<Vec<IndexedFile>> {
        let rows = sqlx::query(
            "SELECT path, sha256, bytes, chunks, ingested_at FROM rag_files ORDER BY path",
        )
        .fetch_all(self.store.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|row| IndexedFile {
                path: row.get("path"),
                sha256: row.get("sha256"),
                bytes: row.get::<i64, _>("bytes") as u64,
                chunks: row.get::<i64, _>("chunks") as u64,
                ingested_at: row.get("ingested_at"),
            })
            .collect())
    }

    /// The files and directories ingested so far, as given.
    ///
    /// # Errors
    ///
    /// Returns an error when the manifest cannot be read.
    pub async fn roots(&self) -> Result<Vec<String>> {
        Ok(sqlx::query("SELECT path FROM rag_roots ORDER BY path")
            .fetch_all(self.store.pool())
            .await?
            .iter()
            .map(|row| row.get("path"))
            .collect())
    }

    /// What `rag status` shows; every indexed file is read to find the changed
    /// ones.
    ///
    /// # Errors
    ///
    /// Returns an error when the index cannot be read.
    pub async fn status(&self) -> Result<IndexStatus> {
        let identity = self.embedder().await?;
        let files = self.files().await?;
        let mut changed = Vec::new();
        let mut missing = Vec::new();
        for file in &files {
            match read_indexed(&self.location.root, &file.path) {
                Some(bytes) if sha256_hex(&bytes) != file.sha256 => changed.push(file.path.clone()),
                Some(_) => {}
                None => missing.push(file.path.clone()),
            }
        }
        Ok(IndexStatus {
            store: self.location.display(),
            kind: self.location.kind_label(),
            embedder: identity
                .as_ref()
                .map(|identity| embedder::kind_name(identity.kind).to_string()),
            model: identity.as_ref().map(|identity| identity.model.clone()),
            dimensions: identity.as_ref().map(|identity| identity.dimensions),
            files: files.len(),
            chunks: files.iter().map(|file| file.chunks).sum(),
            changed,
            missing,
            roots: self.roots().await?,
            updated_at: self.meta("updated_at").await?,
        })
    }
}

/// An index opened with its embedder, for ingest and search.
pub struct RagIndex {
    store: IndexStore,
    pipeline: Arc<RagPipeline>,
    embedder: EmbedderIdentity,
}

/// What one `rag ingest` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IngestReport {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub skipped: usize,
    /// Chunks in the whole index afterwards.
    pub chunks: u64,
    /// Paths ingested before that resolve outside the project, which a run
    /// without paths does not read again: the index file is in the project, so
    /// whoever wrote the project chose them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outside: Vec<String>,
}

/// A passage found by a search.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Passage {
    /// Relative to the project root, or absolute outside it.
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub score: f32,
    pub text: String,
    /// The file no longer holds this text at these lines: it changed since it was
    /// ingested, or the passage never came from it.
    pub stale: bool,
}

impl RagIndex {
    /// Opens the index `settings` name with its embedder. With `create`, a missing
    /// index is created; `notice` receives a line before a slow first step.
    ///
    /// # Errors
    ///
    /// Returns an error when the index is missing (without `create`), the
    /// embedder conflicts with the one the index was built with, or the embedder
    /// cannot be built.
    pub async fn open(
        settings: &RagSettings,
        create: bool,
        notice: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<Self> {
        let location = StoreLocation::resolve(&settings.store, &settings.cwd)?;
        let store = IndexStore::open(location, create).await?;
        let recorded = store.embedder().await?;
        let kind = embedder::choose_kind(settings.embedder, recorded.as_ref())?;
        let (provider, identity) = embedder::build(kind, notice).await?;
        Self::with_embedder(store, provider, identity, recorded).await
    }

    /// Opens `store` with an embedder the caller built, after checking it against
    /// the one the index recorded.
    ///
    /// # Errors
    ///
    /// Returns an error when `identity` differs from the recorded embedder.
    pub async fn with_embedder(
        store: IndexStore,
        provider: Arc<dyn adk_rag::EmbeddingProvider>,
        identity: EmbedderIdentity,
        recorded: Option<EmbedderIdentity>,
    ) -> Result<Self> {
        if let Some(recorded) = recorded
            && recorded != identity
        {
            anyhow::bail!(
                "this index was built with {} ({} dimensions), not {} ({} dimensions); \
                 run `zavora-cli rag clear` and ingest again to switch embedders",
                recorded.model,
                recorded.dimensions,
                identity.model,
                identity.dimensions
            );
        }
        let threshold = if identity.kind == RagEmbedder::Lexical {
            // Keyword vectors of unrelated text are near zero, not exactly zero.
            0.01
        } else {
            0.0
        };
        let config = RagConfig::builder()
            .top_k(5)
            .similarity_threshold(threshold)
            .build()?;
        let pipeline = RagPipeline::builder()
            .config(config)
            .embedding_provider(provider)
            .vector_store(store.store.clone())
            .chunker(Arc::new(LineChunker::default()))
            .build()?;
        Ok(Self {
            store,
            pipeline: Arc::new(pipeline),
            embedder: identity,
        })
    }

    /// The index's store, manifest and location.
    pub fn store(&self) -> &IndexStore {
        &self.store
    }

    /// The embedder searches and ingests use.
    pub fn embedder(&self) -> &EmbedderIdentity {
        &self.embedder
    }

    /// The pipeline, for `adk_rag::RagTool`.
    pub fn pipeline(&self) -> Arc<RagPipeline> {
        self.pipeline.clone()
    }

    fn root(&self) -> &Path {
        &self.store.location.root
    }

    /// The document ID of a file: its path relative to the project root, with
    /// `/` separators, or its absolute path outside the root.
    fn document_id(&self, path: &Path) -> String {
        match path.strip_prefix(self.root()) {
            Ok(relative) => relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
            Err(_) => path.display().to_string(),
        }
    }

    /// Ingests `paths` (resolved against `cwd`), or the paths ingested before when
    /// none are given. Unchanged files are skipped by content hash, and indexed
    /// files that are gone from an ingested directory are removed.
    ///
    /// # Errors
    ///
    /// Returns an error when nothing names what to ingest, a path neither exists
    /// nor was indexed, or embedding or storage fails.
    pub async fn ingest(&self, paths: &[PathBuf], cwd: &Path) -> Result<IngestReport> {
        let named = !paths.is_empty();
        let targets: Vec<PathBuf> = if paths.is_empty() {
            self.store
                .roots()
                .await?
                .into_iter()
                .map(|root| {
                    let path = PathBuf::from(&root);
                    if path.is_absolute() {
                        path
                    } else {
                        self.root().join(path)
                    }
                })
                .collect()
        } else {
            paths
                .iter()
                .map(|path| {
                    if path.is_absolute() {
                        path.clone()
                    } else {
                        cwd.join(path)
                    }
                })
                .collect()
        };
        if targets.is_empty() {
            anyhow::bail!(
                "the RAG index has no ingested paths yet; name the files or directories to \
                 ingest, for example `zavora-cli rag ingest .`"
            );
        }

        self.pipeline.create_collection(COLLECTION).await?;
        if self.store.embedder().await?.is_none() {
            self.store.record_embedder(&self.embedder).await?;
        }
        let known: BTreeMap<String, String> = self
            .store
            .files()
            .await?
            .into_iter()
            .map(|file| (file.path, file.sha256))
            .collect();
        let rag = self.pipeline.scoped(Scope::single_tenant());
        let mut report = IngestReport::default();
        // Files already ingested or removed by an earlier path of this run.
        let mut handled = HashSet::new();

        for target in targets {
            let Ok(canonical) = target.canonicalize() else {
                let id = self.document_id(&resolve_missing(&target));
                let gone: Vec<&String> = known
                    .keys()
                    .filter(|path| is_under(path, &id) && !handled.contains(*path))
                    .collect();
                if gone.is_empty() && named {
                    anyhow::bail!(
                        "'{}' does not exist and is not in the RAG index",
                        target.display()
                    );
                }
                for path in gone {
                    self.remove(&rag, path).await?;
                    handled.insert(path.clone());
                    report.removed += 1;
                }
                // A path that is gone is no longer re-ingested.
                sqlx::query("DELETE FROM rag_roots WHERE path = ?")
                    .bind(if id.is_empty() { "." } else { id.as_str() })
                    .execute(self.store.store.pool())
                    .await?;
                continue;
            };
            if !named && !canonical.starts_with(self.root()) {
                report.outside.push(canonical.display().to_string());
                continue;
            }
            let root_id = self.document_id(&canonical);
            sqlx::query("INSERT OR IGNORE INTO rag_roots (path) VALUES (?)")
                .bind(if root_id.is_empty() {
                    "."
                } else {
                    root_id.as_str()
                })
                .execute(self.store.store.pool())
                .await?;

            let files = if canonical.is_dir() {
                walk(&canonical)
            } else {
                vec![canonical.clone()]
            };
            let mut seen = HashSet::new();
            for file in files {
                let id = self.document_id(&file);
                if handled.contains(&id) {
                    seen.insert(id);
                    continue;
                }
                let Some(text) = read_candidate(&file, &id) else {
                    report.skipped += 1;
                    continue;
                };
                seen.insert(id.clone());
                handled.insert(id.clone());
                let sha256 = sha256_hex(text.as_bytes());
                if known.get(&id) == Some(&sha256) {
                    report.unchanged += 1;
                    continue;
                }
                let mut document = Document::new(&id, text.clone()).with_source_uri(&id);
                if let Some(name) = file.file_name() {
                    document = document.with_title(name.to_string_lossy());
                }
                let chunks = rag
                    .ingest(COLLECTION, &document)
                    .await
                    .with_context(|| format!("failed to ingest {id}"))?;
                sqlx::query(
                    "INSERT INTO rag_files (path, sha256, bytes, chunks, ingested_at)
                     VALUES (?, ?, ?, ?, ?)
                     ON CONFLICT (path) DO UPDATE SET sha256 = excluded.sha256,
                        bytes = excluded.bytes, chunks = excluded.chunks,
                        ingested_at = excluded.ingested_at",
                )
                .bind(&id)
                .bind(&sha256)
                .bind(text.len() as i64)
                .bind(chunks.len() as i64)
                .bind(chrono::Utc::now().to_rfc3339())
                .execute(self.store.store.pool())
                .await?;
                if known.contains_key(&id) {
                    report.updated += 1;
                } else {
                    report.added += 1;
                }
            }
            if canonical.is_dir() {
                for path in known.keys() {
                    if is_under(path, &root_id)
                        && !seen.contains(path)
                        && handled.insert(path.clone())
                    {
                        self.remove(&rag, path).await?;
                        report.removed += 1;
                    }
                }
            }
        }
        self.store
            .set_meta("updated_at", &chrono::Utc::now().to_rfc3339())
            .await?;
        self.store
            .set_meta("project_root", &self.root().display().to_string())
            .await?;
        report.chunks = rag.count(COLLECTION).await?;
        Ok(report)
    }

    async fn remove(&self, rag: &adk_rag::ScopedRag<'_>, path: &str) -> Result<()> {
        rag.delete_document(COLLECTION, path).await?;
        sqlx::query("DELETE FROM rag_files WHERE path = ?")
            .bind(path)
            .execute(self.store.store.pool())
            .await?;
        Ok(())
    }

    /// The `top_k` passages most similar to `query`, best first.
    ///
    /// # Errors
    ///
    /// Returns an error when embedding the query or searching fails.
    pub async fn search(&self, query: &str, top_k: usize) -> Result<Vec<Passage>> {
        let results = self
            .pipeline
            .scoped(Scope::single_tenant())
            .query_with(
                COLLECTION,
                query,
                &QueryOptions::new().with_top_k(top_k.max(1)),
            )
            .await?;
        Ok(results.iter().map(|result| self.passage(result)).collect())
    }

    /// A search result as a passage, checked against the file as it is now.
    pub fn passage(&self, result: &SearchResult) -> Passage {
        let chunk = &result.chunk;
        let line = |key: &str| {
            chunk
                .metadata
                .get(key)
                .and_then(|value| value.parse().ok())
                .unwrap_or(0)
        };
        self.checked_passage(
            chunk.document_id.clone(),
            (line(START_LINE), line(END_LINE)),
            result.score,
            chunk.text.clone(),
        )
    }

    /// A passage of `path`, marked stale unless the file still holds `text` at
    /// `lines` (first, last).
    pub fn checked_passage(
        &self,
        path: String,
        lines: (usize, usize),
        score: f32,
        text: String,
    ) -> Passage {
        let (start_line, end_line) = lines;
        let stale = !read_indexed(self.root(), &path)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .is_some_and(|current| lines_contain(&current, start_line, end_line, &text));
        Passage {
            path,
            start_line,
            end_line,
            score,
            text,
            stale,
        }
    }
}

/// Deletes the index at `location`, leaving the files it indexed untouched.
/// Returns whether there was one.
///
/// # Errors
///
/// Returns an error when the index files cannot be removed.
pub fn clear(location: &StoreLocation) -> Result<bool> {
    let existed = location.exists();
    for suffix in ["", "-wal", "-shm"] {
        let path = location.dir.join(format!("{}{suffix}", super::INDEX_FILE));
        if path.exists() {
            std::fs::remove_file(&path)
                .with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    Ok(existed)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A path that no longer exists, spelled as it would be canonically: its
/// nearest existing ancestor canonicalized, then the rest resolved lexically.
fn resolve_missing(path: &Path) -> PathBuf {
    let path = normalize(path);
    for ancestor in path.ancestors().skip(1) {
        if let (Ok(base), Ok(rest)) = (ancestor.canonicalize(), path.strip_prefix(ancestor)) {
            return base.join(rest);
        }
    }
    path
}

/// `path` with `.` and `..` resolved lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                normal.pop();
            }
            std::path::Component::CurDir => {}
            other => normal.push(other),
        }
    }
    normal
}

/// Whether the document `path` lies at or under the ingested `root` (both
/// document IDs; the project root itself is the empty ID).
fn is_under(path: &str, root: &str) -> bool {
    if root.is_empty() {
        return !Path::new(path).is_absolute();
    }
    path == root || path.starts_with(&format!("{root}/"))
}

/// The files of a directory in name order, honouring `.gitignore` and skipping
/// hidden files and directories.
fn walk(dir: &Path) -> Vec<PathBuf> {
    ignore::WalkBuilder::new(dir)
        .hidden(true)
        .require_git(false)
        .sort_by_file_name(std::cmp::Ord::cmp)
        .filter_entry(|entry| entry.file_name() != "node_modules")
        .build()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .map(ignore::DirEntry::into_path)
        .collect()
}

/// The text of a file worth indexing, or `None` for a secret, generated,
/// oversized, binary or non-UTF-8 file.
fn read_candidate(path: &Path, id: &str) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let secret = Path::new(id).components().any(|component| {
        let component = component.as_os_str().to_string_lossy();
        SECRET_DIRECTORIES
            .iter()
            .any(|directory| component.eq_ignore_ascii_case(directory))
    }) || SECRET_FILE_NAMES
        .iter()
        .any(|secret| name.eq_ignore_ascii_case(secret))
        || SECRET_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        || SECRET_FILE_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix));
    let generated = GENERATED_FILE_NAMES.contains(&name.as_ref())
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".map");
    if secret || generated {
        return None;
    }
    let bytes = read_indexed(Path::new("/"), &path.display().to_string())?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// The bytes of an indexed file, read only when it is a regular file within the
/// size limit.
fn read_indexed(root: &Path, id: &str) -> Option<Vec<u8>> {
    let path = Path::new(id);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_lie_under_their_ingested_root() {
        assert!(is_under("src/main.rs", ""));
        assert!(!is_under("/etc/hosts", ""));
        assert!(is_under("src/main.rs", "src"));
        assert!(is_under("src", "src"));
        assert!(!is_under("srcs/main.rs", "src"));
        assert_eq!(
            normalize(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
    }

    #[test]
    fn secrets_generated_and_binary_files_are_not_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let text = write("notes.md", b"plain notes\n");
        assert_eq!(
            read_candidate(&text, "notes.md").as_deref(),
            Some("plain notes\n")
        );
        for (name, bytes) in [
            (".env", b"KEY=1\n".as_slice()),
            (".ENV.production", b"KEY=1\n"),
            ("server.pem", b"-----BEGIN-----\n"),
            ("id_ed25519", b"key\n"),
            ("Cargo.lock", b"[[package]]\n"),
            ("app.min.js", b"x\n"),
            ("image.bin", b"\x89PNG\x00\x01"),
            ("latin1.txt", b"caf\xe9\n"),
        ] {
            let path = write(name, bytes);
            assert_eq!(read_candidate(&path, name), None, "{name}");
        }
        let large = write("large.txt", &vec![b'a'; MAX_FILE_BYTES as usize + 1]);
        assert_eq!(read_candidate(&large, "large.txt"), None);
        // A file under `.git` or `.zavora` is never a candidate, at any depth.
        for id in [".git/config", "nested/.zavora/notes.md"] {
            assert_eq!(read_candidate(&text, id), None, "{id}");
        }
        // Names that only resemble a secret are indexed.
        let lookalike = write("environment.md", b"notes\n");
        assert!(read_candidate(&lookalike, "docs/environment.md").is_some());
    }
}
