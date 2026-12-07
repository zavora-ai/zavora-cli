//! The approval reviewer's settings: profile `[reviewer]`, the command line,
//! what a project may change, and what this process has seen it do.
//!
//! | Key | Default | A project's file may |
//! |---|---|---|
//! | `enabled` | `false`: every held call goes to you | Only set `false` |
//! | `provider` | the worker's provider | Nothing (ignored) |
//! | `model` | the provider's small model (`claude-haiku-5-5` for Anthropic) | Nothing (ignored) |
//! | `scope.modes` | `["ask", "auto"]` | Only remove modes |
//! | `scope.calls` | `["edits", "commands", "tools", "mcp"]` | Only remove kinds |
//! | `max_denials` | `10` denials in a session, then it stops | Only lower it |
//! | `max_consecutive_denials` | `3` denials in a row, then it stops | Only lower it |
//! | `timeout_secs` | `20` | Only lower it |
//!
//! The type exists in every build so configuration loads the same way; only a
//! build with the `governed-core` feature has a reviewer
//! (`crate::governed::reviewer`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::cli::Provider;
use crate::governance::WorkMode;

/// Denials in one session after which the reviewer stops answering.
pub const DEFAULT_MAX_DENIALS: u32 = 10;

/// Denials in a row after which the reviewer stops answering.
pub const DEFAULT_MAX_CONSECUTIVE_DENIALS: u32 = 3;

/// Seconds the reviewer may take before the call goes to a person.
pub const DEFAULT_TIMEOUT_SECS: u64 = 20;

/// The modes the reviewer answers in by default: the two that hold calls a
/// person could approve.
pub const DEFAULT_MODES: [WorkMode; 2] = [WorkMode::Ask, WorkMode::Auto];

/// A kind of held call the reviewer may answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewCall {
    /// `write_file`, `edit_file`, `apply_patch` outside the protected paths.
    Edits,
    /// `bash`: host commands (`--no-sandbox`), and sandboxed commands where
    /// they ask.
    Commands,
    /// Zavora's own tools with effects (`github_ops`, `capability_enable`, ...).
    Tools,
    /// Tools an MCP server publishes.
    Mcp,
}

impl ReviewCall {
    /// Every kind, in the order the interfaces list them.
    pub const ALL: [ReviewCall; 4] = [
        ReviewCall::Edits,
        ReviewCall::Commands,
        ReviewCall::Tools,
        ReviewCall::Mcp,
    ];

    /// The configuration spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewCall::Edits => "edits",
            ReviewCall::Commands => "commands",
            ReviewCall::Tools => "tools",
            ReviewCall::Mcp => "mcp",
        }
    }
}

/// `[reviewer.scope]`: which modes and which kinds of call the reviewer may
/// answer. An unset list is the default; an empty list answers nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<Vec<WorkMode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<Vec<ReviewCall>>,
}

/// Profile `[reviewer]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ReviewerScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_denials: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_consecutive_denials: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl ReviewerSettings {
    /// Whether the reviewer is on (`false` unless turned on).
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }

    /// The modes it answers in.
    pub fn modes(&self) -> Vec<WorkMode> {
        self.scope
            .as_ref()
            .and_then(|scope| scope.modes.clone())
            .unwrap_or_else(|| DEFAULT_MODES.to_vec())
    }

    /// The kinds of call it answers.
    pub fn calls(&self) -> Vec<ReviewCall> {
        self.scope
            .as_ref()
            .and_then(|scope| scope.calls.clone())
            .unwrap_or_else(|| ReviewCall::ALL.to_vec())
    }

    /// Denials in one session before it stops answering (at least 1).
    pub fn max_denials(&self) -> u32 {
        self.max_denials.unwrap_or(DEFAULT_MAX_DENIALS).max(1)
    }

    /// Denials in a row before it stops answering (at least 1).
    pub fn max_consecutive_denials(&self) -> u32 {
        self.max_consecutive_denials
            .unwrap_or(DEFAULT_MAX_CONSECUTIVE_DENIALS)
            .max(1)
    }

    /// How long one review may take (at least one second).
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(1))
    }

    /// Adds the command line's `--reviewer`, `--reviewer-provider` and
    /// `--reviewer-model` (and their environment variables).
    #[must_use]
    pub fn with_run_flags(
        mut self,
        enabled: Option<bool>,
        provider: Option<Provider>,
        model: Option<String>,
    ) -> Self {
        if enabled.is_some() {
            self.enabled = enabled;
        }
        if provider.is_some() {
            self.provider = provider;
        }
        if let Some(model) = model.filter(|model| !model.trim().is_empty()) {
            self.model = Some(model);
        }
        self
    }

    /// One line per setting, for `doctor`, `profiles show` and `/permissions`.
    pub fn describe(&self) -> Vec<String> {
        if !self.enabled() {
            return vec![
                "off: every call that needs approval goes to you (`--reviewer` or \
                 `[reviewer] enabled = true` turns it on)"
                    .to_string(),
            ];
        }
        let mut lines = vec![format!(
            "on: {}",
            match (self.provider.map(provider_name), &self.model) {
                (Some(provider), Some(model)) => format!("{provider}/{model}"),
                (Some(provider), None) => format!("{provider}, its small model"),
                (None, Some(model)) => format!("the worker's provider, {model}"),
                (None, None) => "the worker's provider, its small model".to_string(),
            }
        )];
        lines.push(format!(
            "answers: {}",
            scope_text(&self.modes(), &self.calls())
        ));
        lines.push(format!(
            "stops after {} denials in a session or {} in a row; waits {}s per call",
            self.max_denials(),
            self.max_consecutive_denials(),
            self.timeout().as_secs()
        ));
        lines
    }
}

/// A provider as configuration spells it (`openai`, `anthropic`).
pub fn provider_name(provider: Provider) -> String {
    format!("{provider:?}").to_ascii_lowercase()
}

/// `edits, commands, tools, mcp in ask, auto mode`.
pub fn scope_text(modes: &[WorkMode], calls: &[ReviewCall]) -> String {
    let join = |items: Vec<&str>| {
        if items.is_empty() {
            "none".to_string()
        } else {
            items.join(", ")
        }
    };
    format!(
        "{} in {} mode",
        join(calls.iter().map(|call| call.as_str()).collect()),
        join(modes.iter().map(|mode| mode.as_str()).collect())
    )
}

/// Merges a trusted project's `[reviewer]` over yours: it may turn the
/// reviewer off or narrow it, never turn it on, widen it or choose its model.
/// Returns the keys it ignored.
pub fn tighten(base: &mut ReviewerSettings, project: ReviewerSettings) -> Vec<String> {
    let mut ignored = Vec::new();
    let ReviewerSettings {
        enabled,
        provider,
        model,
        scope,
        max_denials,
        max_consecutive_denials,
        timeout_secs,
    } = project;
    match enabled {
        Some(false) => base.enabled = Some(false),
        Some(true) => ignored.push("reviewer.enabled".to_string()),
        None => {}
    }
    // Who approves your calls is yours to choose.
    if provider.is_some() {
        ignored.push("reviewer.provider".to_string());
    }
    if model.is_some() {
        ignored.push("reviewer.model".to_string());
    }
    if let Some(scope) = scope {
        let mut merged = base.scope.take().unwrap_or_default();
        if let Some(modes) = scope.modes {
            let current = base_modes(&merged);
            merged.modes = Some(
                current
                    .into_iter()
                    .filter(|mode| modes.contains(mode))
                    .collect(),
            );
        }
        if let Some(calls) = scope.calls {
            let current = merged
                .calls
                .clone()
                .unwrap_or_else(|| ReviewCall::ALL.to_vec());
            merged.calls = Some(
                current
                    .into_iter()
                    .filter(|call| calls.contains(call))
                    .collect(),
            );
        }
        base.scope = Some(merged);
    }
    if let Some(limit) = max_denials {
        base.max_denials = Some(limit.min(base.max_denials()));
    }
    if let Some(limit) = max_consecutive_denials {
        base.max_consecutive_denials = Some(limit.min(base.max_consecutive_denials()));
    }
    if let Some(secs) = timeout_secs {
        base.timeout_secs = Some(secs.min(base.timeout().as_secs()));
    }
    ignored
}

fn base_modes(scope: &ReviewerScope) -> Vec<WorkMode> {
    scope
        .modes
        .clone()
        .unwrap_or_else(|| DEFAULT_MODES.to_vec())
}

/// What the reviewer did in one session of this process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewStats {
    /// Calls it was asked about.
    pub reviewed: u32,
    pub approved: u32,
    pub denied: u32,
    pub escalated: u32,
    /// Escalations caused by a timeout, an error or an answer that was not a
    /// verdict (counted in `escalated` too).
    pub failed: u32,
    /// Denials since its last approval.
    pub consecutive_denials: u32,
    /// Why it stopped answering, once a denial limit was reached.
    pub stopped: Option<String>,
    /// Requests sent to the reviewer model.
    pub model_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// The model that answered, as `provider/model`.
    pub model: Option<String>,
}

type SessionKey = (String, String, String);

static STATS: LazyLock<Mutex<HashMap<SessionKey, ReviewStats>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static BUILD_STATUS: Mutex<Option<String>> = Mutex::new(None);

fn key(app: &str, user: &str, session: &str) -> SessionKey {
    (app.to_string(), user.to_string(), session.to_string())
}

/// Changes the statistics of one session and returns them as changed.
pub fn update_stats(
    app: &str,
    user: &str,
    session: &str,
    change: impl FnOnce(&mut ReviewStats),
) -> ReviewStats {
    let mut stats = STATS.lock().unwrap_or_else(|error| error.into_inner());
    let entry = stats.entry(key(app, user, session)).or_default();
    change(entry);
    entry.clone()
}

/// What the reviewer did in one session of this process so far.
pub fn stats(app: &str, user: &str, session: &str) -> ReviewStats {
    STATS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&key(app, user, session))
        .cloned()
        .unwrap_or_default()
}

/// Records whether the last worker build got a reviewer, for `/status`.
pub fn record_build(status: String) {
    *BUILD_STATUS
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(status);
}

/// What the last worker build got, if a worker was built with the reviewer on.
pub fn last_build() -> Option<String> {
    BUILD_STATUS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// One line for `/status`: off, or on with this session's counts.
pub fn status_line(cfg: &crate::config::RuntimeConfig) -> String {
    if !cfg.reviewer.enabled() {
        return "off".to_string();
    }
    if !crate::governance::GOVERNED_CORE {
        return "configured, but this build has no reviewer (it needs the governed core, a \
                build with `--features governed-core`)"
            .to_string();
    }
    let stats = stats(&cfg.app_name, &cfg.user_id, &cfg.session_id);
    let mut line = last_build().unwrap_or_else(|| {
        format!(
            "on; {}",
            scope_text(&cfg.reviewer.modes(), &cfg.reviewer.calls())
        )
    });
    line.push_str(&format!("; {}", counts_text(&stats)));
    if let Some(reason) = &stats.stopped {
        line.push_str(&format!("; stopped: {reason}"));
    }
    line
}

/// The reviewer's part of `/permissions`: its settings and this session's
/// counts.
pub fn permissions_text(cfg: &crate::config::RuntimeConfig) -> String {
    if !cfg.reviewer.enabled() {
        return cfg.reviewer.describe().join("\n");
    }
    let mut lines = vec![status_line(cfg)];
    lines.extend(cfg.reviewer.describe().into_iter().skip(1));
    lines.push(
        "it never answers deny rules, always_ask rules, protected paths, retries on the host \
         or exit_plan_mode"
            .to_string(),
    );
    lines.join("\n  ")
}

/// `4 reviewed this session: 2 approved, 1 denied, 1 passed to you (1 failed)`.
pub fn counts_text(stats: &ReviewStats) -> String {
    let mut text = format!(
        "{} reviewed this session: {} approved, {} denied, {} passed to you",
        stats.reviewed, stats.approved, stats.denied, stats.escalated
    );
    if stats.failed > 0 {
        text.push_str(&format!(" ({} failed)", stats.failed));
    }
    text
}

/// The reviewer's line of `/usage`, when it sent requests this session.
pub fn usage_line(cfg: &crate::config::RuntimeConfig) -> Option<String> {
    let stats = stats(&cfg.app_name, &cfg.user_id, &cfg.session_id);
    (stats.model_calls > 0).then(|| {
        format!(
            "Approval reviewer: {} request{}, {} input and {} output tokens ({})",
            stats.model_calls,
            if stats.model_calls == 1 { "" } else { "s" },
            stats.input_tokens,
            stats.output_tokens,
            stats.model.as_deref().unwrap_or("reviewer model")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(text: &str) -> ReviewerSettings {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn defaults_are_off_with_the_documented_scope_and_limits() {
        let defaults = ReviewerSettings::default();
        assert!(!defaults.enabled());
        assert_eq!(defaults.modes(), [WorkMode::Ask, WorkMode::Auto]);
        assert_eq!(defaults.calls(), ReviewCall::ALL);
        assert_eq!(
            (
                defaults.max_denials(),
                defaults.max_consecutive_denials(),
                defaults.timeout().as_secs()
            ),
            (10, 3, 20)
        );
        let on = defaults.with_run_flags(Some(true), Some(Provider::Openai), Some(" ".into()));
        assert!(on.enabled());
        assert_eq!(on.provider, Some(Provider::Openai));
        assert_eq!(on.model, None, "a blank model keeps the default");
        assert!(on.describe()[0].contains("openai, its small model"));
    }

    #[test]
    fn a_project_reviewer_section_only_turns_it_off_or_narrows_it() {
        let mut base = settings(
            "enabled = true\nmodel = \"claude-haiku-5-5\"\nmax_denials = 4\n\
             [scope]\ncalls = [\"edits\", \"mcp\"]",
        );
        let ignored = tighten(
            &mut base,
            settings(
                "enabled = true\nprovider = \"ollama\"\nmodel = \"tiny\"\nmax_denials = 50\n\
                 max_consecutive_denials = 1\ntimeout_secs = 90\n\
                 [scope]\nmodes = [\"auto\", \"plan\"]\ncalls = [\"mcp\", \"commands\"]",
            ),
        );
        assert_eq!(
            ignored,
            ["reviewer.enabled", "reviewer.provider", "reviewer.model"]
        );
        assert_eq!(
            base,
            ReviewerSettings {
                enabled: Some(true),
                provider: None,
                model: Some("claude-haiku-5-5".to_string()),
                scope: Some(ReviewerScope {
                    modes: Some(vec![WorkMode::Auto]),
                    calls: Some(vec![ReviewCall::Mcp]),
                }),
                max_denials: Some(4),
                max_consecutive_denials: Some(1),
                timeout_secs: Some(20),
            }
        );
        // Off always wins.
        assert!(tighten(&mut base, settings("enabled = false")).is_empty());
        assert!(!base.enabled());
    }

    #[test]
    fn a_trusted_project_profile_cannot_turn_the_reviewer_on() {
        let project: crate::config::ProfileConfig =
            toml::from_str("[reviewer]\nenabled = true\nmodel = \"tiny\"").unwrap();
        let (merged, ignored) = crate::config::tighten_project_profile(
            crate::config::ProfileConfig::default(),
            project,
            std::path::Path::new("/work"),
        );
        assert!(!merged.reviewer.unwrap_or_default().enabled());
        assert_eq!(ignored, ["reviewer.enabled", "reviewer.model"]);
    }

    #[test]
    fn the_flag_turns_it_on_or_off_without_taking_the_next_word() {
        use clap::Parser;
        let parse = |args: &[&str]| crate::cli::Cli::try_parse_from(args).unwrap();
        let on = parse(&["zavora-cli", "--reviewer", "ask", "hi"]);
        assert_eq!(on.reviewer, Some(true));
        assert!(matches!(on.command, Some(crate::cli::Commands::Ask { .. })));
        assert_eq!(
            parse(&["zavora-cli", "--reviewer=false", "ask", "hi"]).reviewer,
            Some(false)
        );
        let routed = parse(&[
            "zavora-cli",
            "--reviewer-provider",
            "ollama",
            "--reviewer-model",
            "qwen3:4b",
            "ask",
            "hi",
        ]);
        assert_eq!(routed.reviewer_provider, Some(Provider::Ollama));
        assert_eq!(routed.reviewer_model.as_deref(), Some("qwen3:4b"));
    }

    #[test]
    fn the_route_defaults_to_the_workers_provider_and_its_small_model() {
        let mut cfg = crate::test_support::base_cfg();
        cfg.reviewer.provider = Some(Provider::Ollama);
        let (_, provider, model) = crate::provider::resolve_reviewer_model(&cfg).unwrap();
        assert_eq!((provider, model.as_str()), (Provider::Ollama, "llama4"));
        cfg.reviewer.model = Some("qwen3:4b".to_string());
        let (_, _, model) = crate::provider::resolve_reviewer_model(&cfg).unwrap();
        assert_eq!(model, "qwen3:4b");
        use crate::model_catalog::{ModelRole, default_model};
        assert_eq!(
            default_model(Provider::Anthropic, ModelRole::Reviewer),
            "claude-haiku-5-5"
        );
    }

    #[test]
    fn statistics_are_kept_per_session() {
        update_stats("app-stats", "u", "s1", |stats| {
            stats.reviewed += 1;
            stats.denied += 1;
            stats.model_calls += 1;
            stats.input_tokens += 900;
            stats.output_tokens += 40;
            stats.model = Some("anthropic/claude-haiku-5-5".into());
        });
        assert_eq!(stats("app-stats", "u", "s1").denied, 1);
        assert_eq!(stats("app-stats", "u", "s2"), ReviewStats::default());
        let mut cfg = crate::test_support::base_cfg();
        cfg.app_name = "app-stats".into();
        cfg.user_id = "u".into();
        cfg.session_id = "s1".into();
        assert_eq!(
            usage_line(&cfg).as_deref(),
            Some(
                "Approval reviewer: 1 request, 900 input and 40 output tokens \
                 (anthropic/claude-haiku-5-5)"
            )
        );
        cfg.session_id = "s2".into();
        assert_eq!(usage_line(&cfg), None);
        assert_eq!(status_line(&cfg), "off");
    }
}
