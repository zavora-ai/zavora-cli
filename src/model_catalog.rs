//! Versioned model metadata used by routing and the terminal model picker.

use crate::cli::Provider;

pub const DEFAULT_WORKER_MODEL: &str = "gpt-5.4-mini-2026-03-17";
pub const DEFAULT_PLANNER_MODEL: &str = "gpt-5.6-sol";
pub const DEFAULT_UTILITY_MODEL: &str = "gpt-5.4-nano-2026-03-17";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRole {
    Worker,
    Planner,
    Utility,
    /// The approval reviewer: a small, fast model of the worker's provider.
    Reviewer,
}

impl ModelRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Planner => "planner",
            Self::Utility => "utility",
            Self::Reviewer => "reviewer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaPool {
    Premium1M,
    Throughput10M,
}

impl QuotaPool {
    pub fn label(self) -> &'static str {
        match self {
            Self::Premium1M => "1M shared daily pool",
            Self::Throughput10M => "10M shared daily pool",
        }
    }

    pub fn tier_one_two_allowance(self) -> &'static str {
        match self {
            Self::Premium1M => "250K on usage tiers 1–2",
            Self::Throughput10M => "2.5M on usage tiers 1–2",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelRecord {
    pub id: &'static str,
    pub pool: QuotaPool,
    pub recommended_role: ModelRole,
    pub description: &'static str,
    pub active: bool,
}

const PREMIUM_MODELS: &[(&str, &str)] = &[
    ("gpt-5.6-sol", "strongest planning default"),
    ("gpt-5.5-2026-04-23", "high-capability general reasoning"),
    ("gpt-5.4-2026-03-05", "high-capability planning and review"),
    ("gpt-5.2-2025-12-11", "strong general reasoning"),
    ("gpt-5.1-2025-11-13", "strong general reasoning"),
    ("gpt-5.1-codex", "high-capability coding"),
    ("gpt-5-codex", "agentic coding"),
    ("gpt-5-2025-08-07", "general GPT-5 snapshot"),
    ("gpt-5-chat-latest", "conversational GPT-5"),
    ("gpt-4.1-2025-04-14", "reliable long-context work"),
    ("gpt-4o-2024-05-13", "multimodal GPT-4o snapshot"),
    ("gpt-4o-2024-08-06", "multimodal GPT-4o snapshot"),
    ("gpt-4o-2024-11-20", "multimodal GPT-4o snapshot"),
    ("o3-2025-04-16", "deep reasoning"),
    ("o1-preview-2024-09-12", "legacy reasoning preview"),
];

const THROUGHPUT_MODELS: &[(&str, &str, ModelRole)] = &[
    (
        "gpt-5.6-terra",
        "high-throughput capable model",
        ModelRole::Worker,
    ),
    (
        "gpt-5.6-luna",
        "high-throughput balanced model",
        ModelRole::Worker,
    ),
    (
        "gpt-5.4-mini-2026-03-17",
        "recommended coding worker",
        ModelRole::Worker,
    ),
    (
        "gpt-5.4-nano-2026-03-17",
        "fast scans and summaries",
        ModelRole::Utility,
    ),
    (
        "gpt-5.1-codex-mini",
        "efficient coding worker",
        ModelRole::Worker,
    ),
    (
        "gpt-5-mini-2025-08-07",
        "efficient general worker",
        ModelRole::Worker,
    ),
    (
        "gpt-5-nano-2025-08-07",
        "low-cost utility work",
        ModelRole::Utility,
    ),
    (
        "gpt-4.1-mini-2025-04-14",
        "efficient long-context work",
        ModelRole::Worker,
    ),
    (
        "gpt-4o-mini-2024-07-18",
        "fast multimodal work",
        ModelRole::Worker,
    ),
    (
        "o1-mini-2024-09-12",
        "legacy efficient reasoning",
        ModelRole::Worker,
    ),
    (
        "codex-mini-latest",
        "efficient agentic coding",
        ModelRole::Worker,
    ),
];

/// Models OpenAI no longer serves, kept so a configured id fails with a clear reason.
const RETIRED_MODELS: &[(&str, QuotaPool, ModelRole, &str)] = &[
    (
        "gpt-4.5-preview-2025-02-27",
        QuotaPool::Premium1M,
        ModelRole::Planner,
        "retired on 2025-07-14",
    ),
    (
        "o1-2024-12-17",
        QuotaPool::Premium1M,
        ModelRole::Planner,
        "retired on 2026-10-23",
    ),
    (
        "o4-mini-2025-04-16",
        QuotaPool::Throughput10M,
        ModelRole::Worker,
        "retired on 2026-10-23",
    ),
    (
        "gpt-4.1-nano-2025-04-14",
        QuotaPool::Throughput10M,
        ModelRole::Utility,
        "retired on 2026-10-23",
    ),
];

pub fn openai_models() -> Vec<ModelRecord> {
    let mut models = PREMIUM_MODELS
        .iter()
        .map(|(id, description)| ModelRecord {
            id,
            pool: QuotaPool::Premium1M,
            recommended_role: ModelRole::Planner,
            description,
            active: true,
        })
        .collect::<Vec<_>>();
    models.extend(
        RETIRED_MODELS
            .iter()
            .map(|(id, pool, role, description)| ModelRecord {
                id,
                pool: *pool,
                recommended_role: *role,
                description,
                active: false,
            }),
    );
    models.extend(
        THROUGHPUT_MODELS
            .iter()
            .map(|(id, description, role)| ModelRecord {
                id,
                pool: QuotaPool::Throughput10M,
                recommended_role: *role,
                description,
                active: true,
            }),
    );
    models
}

pub fn models_for_provider(provider: Provider) -> Vec<ModelRecord> {
    match provider {
        Provider::Openai => openai_models()
            .into_iter()
            .filter(|model| model.active)
            .collect(),
        _ => Vec::new(),
    }
}

pub fn model_record(id: &str) -> Option<ModelRecord> {
    openai_models().into_iter().find(|model| model.id == id)
}

pub fn default_model(provider: Provider, role: ModelRole) -> &'static str {
    match (provider, role) {
        (Provider::Openai, ModelRole::Planner) => DEFAULT_PLANNER_MODEL,
        (Provider::Openai, ModelRole::Utility) => DEFAULT_UTILITY_MODEL,
        // The reviewer judges safety, so it stays on the capable small model
        // rather than the nano utility model.
        (Provider::Openai, ModelRole::Worker | ModelRole::Reviewer) => DEFAULT_WORKER_MODEL,
        (Provider::Gemini, ModelRole::Planner) => "gemini-4-carbon",
        (Provider::Gemini, _) => "gemini-4-hydrogen",
        (Provider::Anthropic, ModelRole::Planner) => "claude-opus-5-5",
        (Provider::Anthropic, ModelRole::Reviewer) => "claude-haiku-5-5",
        (Provider::Anthropic, _) => "claude-sonnet-5-5",
        (Provider::Deepseek, ModelRole::Planner) => "deepseek-v4-pro",
        (Provider::Deepseek, _) => "deepseek-flash",
        (Provider::Groq, _) => "openai/gpt-oss-120b",
        (Provider::Meta, _) => "muse-spark-1.3",
        (Provider::Baseten, _) => "meta-models/muse-spark-open-1026",
        (Provider::Ollama, ModelRole::Planner) => "qwen2.5-coder",
        (Provider::Ollama, _) => "llama4",
        (Provider::Auto, role) => {
            default_model(crate::provider::resolve_provider_choice(None), role)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_defaults_keep_routine_work_in_the_larger_pool() {
        assert_eq!(
            model_record(DEFAULT_WORKER_MODEL).map(|model| model.pool),
            Some(QuotaPool::Throughput10M)
        );
        assert_eq!(
            model_record(DEFAULT_PLANNER_MODEL).map(|model| model.pool),
            Some(QuotaPool::Premium1M)
        );
    }

    #[test]
    fn retired_models_are_documented_but_not_selectable() {
        for retired in [
            "gpt-4.5-preview-2025-02-27",
            "o1-2024-12-17",
            "o4-mini-2025-04-16",
            "gpt-4.1-nano-2025-04-14",
        ] {
            assert_eq!(model_record(retired).map(|model| model.active), Some(false));
            assert!(
                models_for_provider(Provider::Openai)
                    .iter()
                    .all(|model| model.id != retired)
            );
            assert!(
                crate::provider::validate_model_for_provider(Provider::Openai, retired).is_err()
            );
        }
    }

    #[test]
    fn role_defaults_use_current_models() {
        let defaults = [
            (Provider::Anthropic, ModelRole::Planner, "claude-opus-5-5"),
            (Provider::Anthropic, ModelRole::Worker, "claude-sonnet-5-5"),
            (Provider::Gemini, ModelRole::Planner, "gemini-4-carbon"),
            (Provider::Gemini, ModelRole::Worker, "gemini-4-hydrogen"),
            (Provider::Deepseek, ModelRole::Planner, "deepseek-v4-pro"),
            (Provider::Deepseek, ModelRole::Worker, "deepseek-flash"),
            (Provider::Groq, ModelRole::Worker, "openai/gpt-oss-120b"),
            (Provider::Openai, ModelRole::Planner, "gpt-5.6-sol"),
            (
                Provider::Openai,
                ModelRole::Worker,
                "gpt-5.4-mini-2026-03-17",
            ),
            (Provider::Anthropic, ModelRole::Reviewer, "claude-haiku-5-5"),
            (
                Provider::Openai,
                ModelRole::Reviewer,
                "gpt-5.4-mini-2026-03-17",
            ),
            (Provider::Gemini, ModelRole::Reviewer, "gemini-4-hydrogen"),
            (Provider::Deepseek, ModelRole::Reviewer, "deepseek-flash"),
        ];
        for (provider, role, model) in defaults {
            assert_eq!(
                default_model(provider, role),
                model,
                "{provider:?} {role:?}"
            );
        }
    }
}
