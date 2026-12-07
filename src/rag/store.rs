//! A persistent [`VectorStore`] in one SQLite file.
//!
//! `adk-rag` 3.0 offers no local store that persists without native build
//! dependencies (LanceDB needs `protoc` and Arrow), and SQLite is already linked
//! for sessions. Search is exact: the scope's embeddings are read and ranked by
//! cosine similarity, which suits the thousands to tens of thousands of chunks a
//! project index holds.

use std::path::Path;
use std::time::Duration;

use adk_rag::{
    Chunk, CollectionSpec, Field, Filter, RagError, Result, Scope, SearchResult, VectorQuery,
    VectorStore,
};
use async_trait::async_trait;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

const BACKEND: &str = "SQLite";

/// Chunks with their embeddings, keyed by collection, scope, and chunk ID, in a
/// SQLite database file.
///
/// # Example
///
/// ```no_run
/// use adk_rag::{CollectionSpec, Scope, VectorStore};
/// use zavora_cli::rag::store::SqliteVectorStore;
///
/// # async fn run() -> adk_rag::Result<()> {
/// let store = SqliteVectorStore::open(std::path::Path::new(".zavora/rag/index.db")).await?;
/// store.create_collection("project", &CollectionSpec::new(512)).await?;
/// assert_eq!(store.count("project", &Scope::single_tenant(), None).await?, 0);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct SqliteVectorStore {
    pool: SqlitePool,
}

fn store_error(message: impl Into<String>) -> RagError {
    RagError::VectorStoreError {
        backend: BACKEND.to_string(),
        message: message.into(),
    }
}

fn sql_error(error: sqlx::Error) -> RagError {
    store_error(error.to_string())
}

fn encode_embedding(embedding: &[f32]) -> Vec<u8> {
    embedding
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn decode_embedding(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

fn cosine_similarity(left: &[f32], right: &[f32]) -> f32 {
    let dot: f32 = left.iter().zip(right).map(|(a, b)| a * b).sum();
    let left_norm = left.iter().map(|x| x * x).sum::<f32>().sqrt();
    let right_norm = right.iter().map(|x| x * x).sum::<f32>().sqrt();
    if left_norm == 0.0 || right_norm == 0.0 {
        return 0.0;
    }
    dot / (left_norm * right_norm)
}

/// The document a filter is limited to, when every match must belong to it, so
/// the candidate rows can be narrowed in SQL before the filter runs in Rust.
fn required_document(filter: &Filter) -> Option<&str> {
    match filter {
        Filter::Eq(Field::DocumentId, id) => Some(id),
        Filter::And(filters) => filters.iter().find_map(required_document),
        _ => None,
    }
}

impl SqliteVectorStore {
    /// Opens the database at `path`, creating it and its tables when missing.
    ///
    /// # Errors
    ///
    /// Returns [`RagError::VectorStoreError`] when the file cannot be opened or
    /// migrated.
    pub async fn open(path: &Path) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            // Readers (the agent's searches) keep working while an ingest writes.
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(|error| {
                store_error(format!(
                    "cannot open the index '{}': {error}",
                    path.display()
                ))
            })?;
        let store = Self { pool };
        store.migrate().await?;
        Ok(store)
    }

    /// The connection pool, shared with the index manifest kept in the same file.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    async fn migrate(&self) -> Result<()> {
        for statement in [
            "CREATE TABLE IF NOT EXISTS rag_collections (
                name TEXT PRIMARY KEY,
                dimensions INTEGER NOT NULL,
                filterable TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS rag_chunks (
                collection TEXT NOT NULL,
                scope TEXT NOT NULL,
                id TEXT NOT NULL,
                document_id TEXT NOT NULL,
                text TEXT NOT NULL,
                metadata TEXT NOT NULL,
                source_uri TEXT,
                title TEXT,
                embedding BLOB NOT NULL,
                PRIMARY KEY (collection, scope, id)
            )",
            "CREATE INDEX IF NOT EXISTS rag_chunks_document
                ON rag_chunks (collection, scope, document_id)",
        ] {
            sqlx::query(statement)
                .execute(&self.pool)
                .await
                .map_err(sql_error)?;
        }
        Ok(())
    }

    async fn dimensions(&self, collection: &str) -> Result<usize> {
        let row = sqlx::query("SELECT dimensions FROM rag_collections WHERE name = ?")
            .bind(collection)
            .fetch_optional(&self.pool)
            .await
            .map_err(sql_error)?
            .ok_or_else(|| store_error(format!("collection '{collection}' does not exist")))?;
        let dimensions: i64 = row.get("dimensions");
        Ok(dimensions as usize)
    }

    /// Every chunk of a scope a filter may match, without embeddings.
    async fn candidates(
        &self,
        collection: &str,
        scope: &Scope,
        filter: &Filter,
    ) -> Result<Vec<Chunk>> {
        let rows = match required_document(filter) {
            Some(document) => sqlx::query(
                "SELECT id, document_id, text, metadata, source_uri, title FROM rag_chunks
                 WHERE collection = ? AND scope = ? AND document_id = ?",
            )
            .bind(collection)
            .bind(scope.as_str())
            .bind(document),
            None => sqlx::query(
                "SELECT id, document_id, text, metadata, source_uri, title FROM rag_chunks
                 WHERE collection = ? AND scope = ?",
            )
            .bind(collection)
            .bind(scope.as_str()),
        }
        .fetch_all(&self.pool)
        .await
        .map_err(sql_error)?;
        let mut matching = Vec::new();
        for row in &rows {
            let chunk = chunk_from_row(row, Vec::new())?;
            if filter.matches(&chunk) {
                matching.push(chunk);
            }
        }
        Ok(matching)
    }
}

fn chunk_from_row(row: &sqlx::sqlite::SqliteRow, embedding: Vec<f32>) -> Result<Chunk> {
    let metadata: String = row.get("metadata");
    let metadata: std::collections::HashMap<String, String> = serde_json::from_str(&metadata)
        .map_err(|error| store_error(format!("unreadable chunk metadata: {error}")))?;
    let mut chunk = Chunk::new(
        row.get::<String, _>("id"),
        row.get::<String, _>("document_id"),
        row.get::<String, _>("text"),
    )
    .with_embedding(embedding);
    for (key, value) in metadata {
        chunk = chunk.with_metadata(key, value);
    }
    if let Some(source_uri) = row.get::<Option<String>, _>("source_uri") {
        chunk = chunk.with_source_uri(source_uri);
    }
    if let Some(title) = row.get::<Option<String>, _>("title") {
        chunk = chunk.with_title(title);
    }
    Ok(chunk)
}

#[async_trait]
impl VectorStore for SqliteVectorStore {
    async fn create_collection(&self, name: &str, spec: &CollectionSpec) -> Result<()> {
        spec.validate()?;
        match self.dimensions(name).await {
            Ok(dimensions) if dimensions == spec.dimensions => Ok(()),
            Ok(dimensions) => Err(store_error(format!(
                "collection '{name}' holds {dimensions}-dimensional embeddings, not {}",
                spec.dimensions
            ))),
            Err(_) => {
                let filterable = serde_json::to_string(&spec.filterable)
                    .map_err(|error| store_error(error.to_string()))?;
                sqlx::query(
                    "INSERT OR IGNORE INTO rag_collections (name, dimensions, filterable)
                     VALUES (?, ?, ?)",
                )
                .bind(name)
                .bind(spec.dimensions as i64)
                .bind(filterable)
                .execute(&self.pool)
                .await
                .map_err(sql_error)?;
                Ok(())
            }
        }
    }

    async fn delete_collection(&self, name: &str) -> Result<()> {
        let mut transaction = self.pool.begin().await.map_err(sql_error)?;
        sqlx::query("DELETE FROM rag_chunks WHERE collection = ?")
            .bind(name)
            .execute(&mut *transaction)
            .await
            .map_err(sql_error)?;
        sqlx::query("DELETE FROM rag_collections WHERE name = ?")
            .bind(name)
            .execute(&mut *transaction)
            .await
            .map_err(sql_error)?;
        transaction.commit().await.map_err(sql_error)
    }

    async fn upsert(&self, collection: &str, scope: &Scope, chunks: &[Chunk]) -> Result<()> {
        let dimensions = self.dimensions(collection).await?;
        if let Some(chunk) = chunks
            .iter()
            .find(|chunk| chunk.embedding.len() != dimensions)
        {
            return Err(store_error(format!(
                "chunk '{}' has a {}-dimensional embedding; collection '{collection}' holds {dimensions}",
                chunk.id,
                chunk.embedding.len()
            )));
        }
        let mut transaction = self.pool.begin().await.map_err(sql_error)?;
        for chunk in chunks {
            let metadata = serde_json::to_string(&chunk.metadata)
                .map_err(|error| store_error(error.to_string()))?;
            sqlx::query(
                "INSERT INTO rag_chunks
                    (collection, scope, id, document_id, text, metadata, source_uri, title, embedding)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (collection, scope, id) DO UPDATE SET
                    document_id = excluded.document_id,
                    text = excluded.text,
                    metadata = excluded.metadata,
                    source_uri = excluded.source_uri,
                    title = excluded.title,
                    embedding = excluded.embedding",
            )
            .bind(collection)
            .bind(scope.as_str())
            .bind(&chunk.id)
            .bind(&chunk.document_id)
            .bind(&chunk.text)
            .bind(metadata)
            .bind(chunk.source_uri.as_deref())
            .bind(chunk.title.as_deref())
            .bind(encode_embedding(&chunk.embedding))
            .execute(&mut *transaction)
            .await
            .map_err(sql_error)?;
        }
        transaction.commit().await.map_err(sql_error)
    }

    async fn delete(&self, collection: &str, scope: &Scope, ids: &[&str]) -> Result<()> {
        self.dimensions(collection).await?;
        let mut transaction = self.pool.begin().await.map_err(sql_error)?;
        for id in ids {
            sqlx::query("DELETE FROM rag_chunks WHERE collection = ? AND scope = ? AND id = ?")
                .bind(collection)
                .bind(scope.as_str())
                .bind(id)
                .execute(&mut *transaction)
                .await
                .map_err(sql_error)?;
        }
        transaction.commit().await.map_err(sql_error)
    }

    async fn search(
        &self,
        collection: &str,
        scope: &Scope,
        query: &VectorQuery<'_>,
    ) -> Result<Vec<SearchResult>> {
        if let Some(filter) = query.filter {
            filter.validate()?;
        }
        self.dimensions(collection).await?;
        let mut scored = match query.filter {
            // Unfiltered, the ranking needs only IDs and embeddings; the text is read
            // for the winners alone.
            None => {
                let rows = sqlx::query(
                    "SELECT id, embedding FROM rag_chunks WHERE collection = ? AND scope = ?",
                )
                .bind(collection)
                .bind(scope.as_str())
                .fetch_all(&self.pool)
                .await
                .map_err(sql_error)?;
                rows.iter()
                    .map(|row| {
                        let embedding = decode_embedding(row.get::<&[u8], _>("embedding"));
                        (
                            row.get::<String, _>("id"),
                            cosine_similarity(&embedding, query.embedding),
                        )
                    })
                    .collect::<Vec<_>>()
            }
            Some(filter) => {
                let rows = sqlx::query(
                    "SELECT id, document_id, text, metadata, source_uri, title, embedding
                     FROM rag_chunks WHERE collection = ? AND scope = ?",
                )
                .bind(collection)
                .bind(scope.as_str())
                .fetch_all(&self.pool)
                .await
                .map_err(sql_error)?;
                let mut scored = Vec::new();
                for row in &rows {
                    let embedding = decode_embedding(row.get::<&[u8], _>("embedding"));
                    let chunk = chunk_from_row(row, Vec::new())?;
                    if filter.matches(&chunk) {
                        scored.push((chunk.id, cosine_similarity(&embedding, query.embedding)));
                    }
                }
                scored
            }
        };
        // Equal scores fall back to the chunk ID, so a query always returns the same
        // chunks in the same order.
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(query.top_k);

        let mut results = Vec::with_capacity(scored.len());
        for (id, score) in scored {
            let row = sqlx::query(
                "SELECT id, document_id, text, metadata, source_uri, title, embedding
                 FROM rag_chunks WHERE collection = ? AND scope = ? AND id = ?",
            )
            .bind(collection)
            .bind(scope.as_str())
            .bind(&id)
            .fetch_one(&self.pool)
            .await
            .map_err(sql_error)?;
            let embedding = decode_embedding(row.get::<&[u8], _>("embedding"));
            results.push(SearchResult {
                chunk: chunk_from_row(&row, embedding)?,
                score,
            });
        }
        Ok(results)
    }

    async fn count(&self, collection: &str, scope: &Scope, filter: Option<&Filter>) -> Result<u64> {
        if let Some(filter) = filter {
            filter.validate()?;
        }
        self.dimensions(collection).await?;
        match filter {
            None => {
                let row = sqlx::query(
                    "SELECT COUNT(*) AS n FROM rag_chunks WHERE collection = ? AND scope = ?",
                )
                .bind(collection)
                .bind(scope.as_str())
                .fetch_one(&self.pool)
                .await
                .map_err(sql_error)?;
                Ok(row.get::<i64, _>("n") as u64)
            }
            Some(filter) => Ok(self.candidates(collection, scope, filter).await?.len() as u64),
        }
    }

    async fn delete_where(&self, collection: &str, scope: &Scope, filter: &Filter) -> Result<u64> {
        filter.validate()?;
        self.dimensions(collection).await?;
        let matching = self.candidates(collection, scope, filter).await?;
        let ids: Vec<&str> = matching.iter().map(|chunk| chunk.id.as_str()).collect();
        self.delete(collection, scope, &ids).await?;
        Ok(ids.len() as u64)
    }

    async fn purge_scope(&self, collection: &str, scope: &Scope) -> Result<u64> {
        self.dimensions(collection).await?;
        let result = sqlx::query("DELETE FROM rag_chunks WHERE collection = ? AND scope = ?")
            .bind(collection)
            .bind(scope.as_str())
            .execute(&self.pool)
            .await
            .map_err(sql_error)?;
        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: &str, document: &str, embedding: Vec<f32>) -> Chunk {
        Chunk::new(id, document, format!("text of {id}"))
            .with_metadata("start_line", "1")
            .with_source_uri(document)
            .with_embedding(embedding)
    }

    async fn store(dir: &Path) -> SqliteVectorStore {
        let store = SqliteVectorStore::open(&dir.join("index.db"))
            .await
            .expect("store opens");
        store
            .create_collection("docs", &CollectionSpec::new(2))
            .await
            .expect("collection");
        store
    }

    #[tokio::test]
    async fn chunks_persist_across_handles_and_keep_their_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let scope = Scope::single_tenant();
        {
            let store = store(dir.path()).await;
            store
                .upsert("docs", &scope, &[chunk("a_0", "a.md", vec![1.0, 0.0])])
                .await
                .unwrap();
        }
        let reopened = store(dir.path()).await;
        let results = reopened
            .search("docs", &scope, &VectorQuery::new(&[1.0, 0.0], 5))
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].chunk, chunk("a_0", "a.md", vec![1.0, 0.0]));
        assert!((results[0].score - 1.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn search_ranks_by_cosine_within_the_scope_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path()).await;
        let mine = Scope::new("mine").unwrap();
        let theirs = Scope::new("theirs").unwrap();
        store
            .upsert(
                "docs",
                &mine,
                &[
                    chunk("near", "a.md", vec![1.0, 0.1]),
                    chunk("far", "b.md", vec![0.0, 1.0]),
                ],
            )
            .await
            .unwrap();
        store
            .upsert("docs", &theirs, &[chunk("exact", "c.md", vec![1.0, 0.0])])
            .await
            .unwrap();

        let ids = |results: Vec<SearchResult>| {
            results
                .into_iter()
                .map(|result| result.chunk.id)
                .collect::<Vec<_>>()
        };
        let query = VectorQuery::new(&[1.0, 0.0], 5);
        assert_eq!(
            ids(store.search("docs", &mine, &query).await.unwrap()),
            ["near", "far"]
        );
        assert_eq!(
            ids(store.search("docs", &theirs, &query).await.unwrap()),
            ["exact"]
        );
        let only_b = Filter::eq(Field::DocumentId, "b.md");
        assert_eq!(
            ids(store
                .search("docs", &mine, &query.with_filter(&only_b))
                .await
                .unwrap()),
            ["far"]
        );
    }

    #[tokio::test]
    async fn upsert_replaces_by_id_and_delete_where_removes_what_the_filter_matches() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path()).await;
        let scope = Scope::single_tenant();
        store
            .upsert(
                "docs",
                &scope,
                &[
                    chunk("a_0", "a.md", vec![1.0, 0.0]),
                    chunk("a_1", "a.md", vec![0.5, 0.5]),
                    chunk("b_0", "b.md", vec![0.0, 1.0]),
                ],
            )
            .await
            .unwrap();
        store
            .upsert("docs", &scope, &[chunk("a_0", "a.md", vec![0.0, 1.0])])
            .await
            .unwrap();
        assert_eq!(store.count("docs", &scope, None).await.unwrap(), 3);

        // The pipeline's stale-chunk filter: the document's chunks except the kept ones.
        let stale = Filter::and([
            Filter::eq(Field::DocumentId, "a.md"),
            !Filter::is_in(Field::ChunkId, ["a_0"]),
        ]);
        assert_eq!(store.delete_where("docs", &scope, &stale).await.unwrap(), 1);
        let a = Filter::eq(Field::DocumentId, "a.md");
        assert_eq!(store.count("docs", &scope, Some(&a)).await.unwrap(), 1);
        assert_eq!(store.purge_scope("docs", &scope).await.unwrap(), 2);
        assert_eq!(store.count("docs", &scope, None).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn embeddings_of_another_dimension_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path()).await;
        let error = store
            .upsert(
                "docs",
                &Scope::single_tenant(),
                &[chunk("a_0", "a.md", vec![1.0, 0.0, 0.0])],
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("3-dimensional"), "{error}");
        let error = store
            .create_collection("docs", &CollectionSpec::new(3))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("holds 2-dimensional"), "{error}");
    }
}
