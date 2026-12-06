//! The embedders a RAG index can be built with, and the rule that picks one.

use std::sync::Arc;

use adk_rag::EmbeddingProvider;
use anyhow::{Context, Result};
use async_trait::async_trait;

use crate::cli::RagEmbedder;

/// What an index records about its embedder, so it never mixes two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedderIdentity {
    /// The embedder kind the user selects.
    pub kind: RagEmbedder,
    /// The model behind it, for example `openai/text-embedding-3-small`.
    pub model: String,
    /// The length of every vector.
    pub dimensions: usize,
}

impl EmbedderIdentity {
    /// Whether text embedded with this kind is sent to a provider.
    pub fn is_hosted(&self) -> bool {
        is_hosted(self.kind)
    }
}

/// Whether `kind` sends text to a provider over the network.
pub fn is_hosted(kind: RagEmbedder) -> bool {
    match kind {
        RagEmbedder::Openai | RagEmbedder::Gemini => true,
        RagEmbedder::Auto | RagEmbedder::Lexical | RagEmbedder::Local => false,
    }
}

/// The name of `kind` as the user writes it.
pub fn kind_name(kind: RagEmbedder) -> &'static str {
    match kind {
        RagEmbedder::Auto => "auto",
        RagEmbedder::Lexical => "lexical",
        RagEmbedder::Local => "local",
        RagEmbedder::Openai => "openai",
        RagEmbedder::Gemini => "gemini",
    }
}

/// Parses a kind name recorded in an index.
pub fn parse_kind(name: &str) -> Option<RagEmbedder> {
    match name {
        "lexical" => Some(RagEmbedder::Lexical),
        "local" => Some(RagEmbedder::Local),
        "openai" => Some(RagEmbedder::Openai),
        "gemini" => Some(RagEmbedder::Gemini),
        _ => None,
    }
}

/// Whether this build can run the `local` embedder.
pub const LOCAL_BUILT_IN: bool = cfg!(feature = "rag-local");

/// Chooses the embedder kind for an index.
///
/// An explicit choice must match what the index recorded. With `auto`, an index
/// keeps its own embedder unless that embedder sends text off the machine: a
/// hosted embedder is used only when the user selects it, never because an
/// index file names it. A new index uses `local` when this build has it, else
/// `lexical`.
///
/// # Errors
///
/// Returns an error naming the fix when the choice conflicts with the index.
pub fn choose_kind(
    requested: RagEmbedder,
    recorded: Option<&EmbedderIdentity>,
) -> Result<RagEmbedder> {
    match (requested, recorded) {
        (RagEmbedder::Auto, None) => Ok(if LOCAL_BUILT_IN {
            RagEmbedder::Local
        } else {
            RagEmbedder::Lexical
        }),
        (RagEmbedder::Auto, Some(recorded)) if recorded.is_hosted() => {
            let name = kind_name(recorded.kind);
            let recipient = match recorded.kind {
                RagEmbedder::Gemini => "Google",
                _ => "OpenAI",
            };
            anyhow::bail!(
                "this index was built with the {name} embedder, which sends text to {recipient}; \
                 select it yourself to use the index: --rag-embedder {name}, \
                 ZAVORA_RAG_EMBEDDER={name}, or rag_embedder = \"{name}\" in your profile"
            )
        }
        (RagEmbedder::Auto, Some(recorded)) => Ok(recorded.kind),
        (requested, Some(recorded)) if requested != recorded.kind => anyhow::bail!(
            "this index was built with the {} embedder ({}, {} dimensions), not {}; \
             vectors from two embedders cannot be compared. Run `zavora-cli rag clear` \
             and ingest again to switch, or use --rag-embedder {}",
            kind_name(recorded.kind),
            recorded.model,
            recorded.dimensions,
            kind_name(requested),
            kind_name(recorded.kind)
        ),
        (requested, _) => Ok(requested),
    }
}

/// Builds the embedder for `kind`, which must not be `auto`.
///
/// `notice` receives one line before a slow first step, such as the local
/// model's one-time download.
///
/// # Errors
///
/// Returns an error when the provider's key is missing, the build lacks the
/// `local` embedder, or the model cannot be loaded.
pub async fn build(
    kind: RagEmbedder,
    notice: &(dyn Fn(&str) + Send + Sync),
) -> Result<(Arc<dyn EmbeddingProvider>, EmbedderIdentity)> {
    let identity = |model: &str, dimensions: usize| EmbedderIdentity {
        kind,
        model: model.to_string(),
        dimensions,
    };
    match kind {
        RagEmbedder::Auto => anyhow::bail!("choose an embedder before building it"),
        RagEmbedder::Lexical => Ok((
            Arc::new(LexicalEmbedder),
            identity(LEXICAL_MODEL, LEXICAL_DIMENSIONS),
        )),
        RagEmbedder::Openai => {
            let key = api_key("OPENAI_API_KEY", crate::cli::Provider::Openai)?;
            let provider = adk_rag::OpenAIEmbeddingProvider::new(key)?;
            let dimensions = provider.dimensions();
            Ok((
                Arc::new(provider),
                identity("openai/text-embedding-3-small", dimensions),
            ))
        }
        RagEmbedder::Gemini => {
            let key = api_key("GOOGLE_API_KEY", crate::cli::Provider::Gemini)?;
            let provider = adk_rag::GeminiEmbeddingProvider::new(key)?
                // 768 of gemini-embedding-2's 3072 dimensions keep the index a quarter
                // of the size for a small loss in recall.
                .with_output_dimensionality(768);
            Ok((
                Arc::new(provider),
                identity("gemini/gemini-embedding-2", 768),
            ))
        }
        RagEmbedder::Local => build_local(notice).await,
    }
}

#[cfg(feature = "rag-local")]
async fn build_local(
    notice: &(dyn Fn(&str) + Send + Sync),
) -> Result<(Arc<dyn EmbeddingProvider>, EmbedderIdentity)> {
    let config = adk_rag::OnnxEmbeddingConfig::default();
    if !config.is_fetched() {
        notice(&format!(
            "Fetching the local embedding model {} (about 130 MB, once) into the Hugging Face cache",
            config.model_id
        ));
    }
    let model = format!("onnx/{}", config.model_id);
    let dimensions = config.dimensions;
    // Loading reads, and on first use downloads, the model: blocking work.
    let provider = tokio::task::spawn_blocking(move || adk_rag::OnnxEmbeddingProvider::new(config))
        .await
        .context("the local embedding model loader stopped")??;
    Ok((
        Arc::new(provider),
        EmbedderIdentity {
            kind: RagEmbedder::Local,
            model,
            dimensions,
        },
    ))
}

#[cfg(not(feature = "rag-local"))]
async fn build_local(
    _notice: &(dyn Fn(&str) + Send + Sync),
) -> Result<(Arc<dyn EmbeddingProvider>, EmbedderIdentity)> {
    anyhow::bail!(
        "this build has no local embedder; reinstall with `cargo install zavora-cli --features rag-local`, \
         or choose --rag-embedder lexical, openai, or gemini"
    )
}

fn api_key(variable: &str, provider: crate::cli::Provider) -> Result<String> {
    std::env::var(variable)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .or_else(|| crate::credentials::load_api_key(provider))
        .with_context(|| {
            format!(
                "{variable} is required for {provider:?} embeddings. Set it, or run `zavora-cli setup` to store it."
            )
        })
}

/// The recorded model name of [`LexicalEmbedder`]; a change to its vectors
/// changes the version, so old indexes are refused rather than misread.
pub const LEXICAL_MODEL: &str = "zavora/lexical-v1";
/// The length of a [`LexicalEmbedder`] vector.
pub const LEXICAL_DIMENSIONS: usize = 512;

/// Words too common to tell passages apart.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "have", "if", "in",
    "into", "is", "it", "its", "of", "on", "or", "that", "the", "this", "to", "was", "were",
    "will", "with",
];

/// Keyword vectors computed in process: each word, and each part of a
/// `snake_case` or `camelCase` identifier, is hashed into one of 512 signed
/// buckets with a log-scaled count, then the vector is normalised.
///
/// Passages that share words score high; synonyms do not match. It needs no
/// network, model, or key, and the same text always gives the same vector.
///
/// # Example
///
/// ```
/// use adk_rag::EmbeddingProvider;
/// use zavora_cli::rag::embedder::LexicalEmbedder;
///
/// # async fn run() -> adk_rag::Result<()> {
/// let vector = LexicalEmbedder.embed("parse the config file").await?;
/// assert_eq!(vector.len(), 512);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct LexicalEmbedder;

/// A light suffix stemmer, so `resolve`, `resolves` and `resolved` meet.
fn stem(word: &str) -> &str {
    let mut stem = word;
    for suffix in ["ing", "ed", "es", "s"] {
        if let Some(stripped) = word.strip_suffix(suffix)
            && stripped.len() >= 3
            && !word.ends_with("ss")
        {
            stem = stripped;
            break;
        }
    }
    match stem.strip_suffix('e') {
        Some(stripped) if stripped.len() >= 4 => stripped,
        _ => stem,
    }
}

fn identifier_parts(token: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for piece in token.split('_') {
        let mut current = String::new();
        let mut previous_lower = false;
        for c in piece.chars() {
            if c.is_uppercase() && previous_lower && !current.is_empty() {
                parts.push(std::mem::take(&mut current));
            }
            previous_lower = c.is_lowercase() || c.is_ascii_digit();
            current.push(c);
        }
        if !current.is_empty() {
            parts.push(current);
        }
    }
    parts
}

fn terms(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for token in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if token.is_empty() {
            continue;
        }
        let parts = identifier_parts(token);
        let whole = token.to_lowercase();
        if parts.len() > 1 {
            terms.push(whole);
        }
        for part in parts {
            let part = part.to_lowercase();
            if part.chars().count() >= 2 && !STOPWORDS.contains(&part.as_str()) {
                terms.push(stem(&part).to_string());
            }
        }
    }
    terms
}

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl LexicalEmbedder {
    fn vector(text: &str) -> Vec<f32> {
        let mut counts = vec![0.0f32; LEXICAL_DIMENSIONS];
        for term in terms(text) {
            let hash = fnv1a(&term);
            let sign = if hash >> 63 == 0 { 1.0 } else { -1.0 };
            counts[(hash % LEXICAL_DIMENSIONS as u64) as usize] += sign;
        }
        let mut vector: Vec<f32> = counts
            .into_iter()
            .map(|count| count.signum() * count.abs().ln_1p())
            .collect();
        let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            vector.iter_mut().for_each(|x| *x /= norm);
        }
        vector
    }
}

#[async_trait]
impl EmbeddingProvider for LexicalEmbedder {
    async fn embed(&self, text: &str) -> adk_rag::Result<Vec<f32>> {
        Ok(Self::vector(text))
    }

    fn dimensions(&self) -> usize {
        LEXICAL_DIMENSIONS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn identifiers_split_into_words_and_plurals_meet_singulars() {
        assert_eq!(
            terms("resolveProviderChoice reads tool_policy"),
            [
                "resolveproviderchoice",
                "resolv",
                "provider",
                "choic",
                "read",
                "tool_policy",
                "tool",
                "policy"
            ]
        );
        assert_eq!(terms("the tools"), ["tool"]);
        assert_eq!(terms("resolved resolves resolve"), ["resolv"; 3]);
    }

    #[test]
    fn related_passages_score_above_unrelated_ones_and_vectors_are_stable() {
        let query = LexicalEmbedder::vector("how is the planner provider resolved");
        let related =
            LexicalEmbedder::vector("resolve_planner_provider picks the planner's provider");
        let unrelated = LexicalEmbedder::vector("terminal colours and the markdown renderer");
        assert!(
            cosine(&query, &related) > 0.3,
            "{}",
            cosine(&query, &related)
        );
        assert!(cosine(&query, &related) > cosine(&query, &unrelated) + 0.2);
        assert_eq!(
            query,
            LexicalEmbedder::vector("how is the planner provider resolved")
        );
        assert!((cosine(&query, &query) - 1.0).abs() < 1e-5);
    }

    fn recorded(kind: RagEmbedder) -> EmbedderIdentity {
        EmbedderIdentity {
            kind,
            model: "model".to_string(),
            dimensions: 8,
        }
    }

    #[test]
    fn an_index_keeps_its_local_embedder_and_never_picks_a_hosted_one_itself() {
        let fresh = choose_kind(RagEmbedder::Auto, None).unwrap();
        assert_eq!(
            fresh,
            if LOCAL_BUILT_IN {
                RagEmbedder::Local
            } else {
                RagEmbedder::Lexical
            }
        );
        assert_eq!(
            choose_kind(RagEmbedder::Auto, Some(&recorded(RagEmbedder::Lexical))).unwrap(),
            RagEmbedder::Lexical
        );
        let hosted = choose_kind(RagEmbedder::Auto, Some(&recorded(RagEmbedder::Openai)))
            .unwrap_err()
            .to_string();
        assert!(hosted.contains("--rag-embedder openai"), "{hosted}");
        assert_eq!(
            choose_kind(RagEmbedder::Openai, Some(&recorded(RagEmbedder::Openai))).unwrap(),
            RagEmbedder::Openai
        );
        let mismatch = choose_kind(RagEmbedder::Lexical, Some(&recorded(RagEmbedder::Gemini)))
            .unwrap_err()
            .to_string();
        assert!(mismatch.contains("rag clear"), "{mismatch}");
        assert_eq!(
            choose_kind(RagEmbedder::Gemini, None).unwrap(),
            RagEmbedder::Gemini
        );
    }
}
