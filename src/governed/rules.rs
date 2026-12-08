//! Standing approvals: rules that answer a call the
//! session's mode would otherwise ask about.
//!
//! | Source | Scope | Kept in | Revocable with `/permissions revoke` |
//! |---|---|---|---|
//! | `permission_rules.always_allow` in your own configuration | Every session | The configuration file (owner `config`) | No: edit the file |
//! | `a` on an approval card, `/permissions allow PATTERN` | Every session | `~/.zavora/rules/` | Yes |
//! | `t` on an approval card, `/allow PATTERN` | This session | `~/.zavora/rules/` | Yes |
//! | `/deny PATTERN`, `/permissions deny PATTERN` | This session | `~/.zavora/rules/` | Yes |
//!
//! The harness policy applies them when it evaluates a call. An allow rule
//! answers only the harness's own approval: never a deny, a permission rule's
//! ask, an edit of a protected path or `exit_plan_mode`; a `bash:` allow only
//! one simple command of plain words, and a path prefix only a path inside the
//! workspace without `..`. A deny rule with content is matched again by
//! [`StandingDenials`], on every spelling of a path and every command of a
//! list, as `permission_rules.always_deny` is; an allow rule with a path by
//! [`StandingAllows`], on the file the call reaches through links.

use std::path::PathBuf;
use std::sync::Arc;

use adk_harness::approvals::ArgSpec;
use adk_harness::{
    FileStandingRuleStore, OriginPin, RulePredicate, RuleScope, StandingDecision, StandingRule,
    StandingRuleStore,
};
use adk_rust::SubjectKind;
use adk_rust::principal::SubjectRef;
use anyhow::{Result, anyhow};
use serde_json::Value;

use crate::config::RuntimeConfig;
use crate::governance::rules::{
    APPLY_PATCH_TOOL_NAME, PermissionPolicy, content_pointer, enforced_tool_names, is_shell_tool,
    split_pattern,
};
use crate::tool_policy::{PermissionRules, ToolPattern};

/// Rules from the configuration carry ids with this prefix.
pub const CONFIG_RULE_PREFIX: &str = "config-";

/// Who created a rule from configuration.
pub const CONFIG_OWNER: &str = "config";

/// Where persisted rules live: `~/.zavora/rules/`.
pub fn rules_dir() -> PathBuf {
    // Unit tests never write to the developer's home directory.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("zavora-test-rules-{}", std::process::id()));
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".zavora")
        .join("rules")
}

/// How long a rule lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleLifetime {
    /// This session only.
    Session,
    /// Every session of the user.
    User,
}

/// The standing rules for `pattern` (`tool` or `tool:content`), on both names of
/// a renamed tool. A content pattern may end in one `*`: `bash:cargo test*`
/// allows commands starting with `cargo test` (one command, no chaining),
/// `write_file:src/*` writes inside `src`.
///
/// # Errors
///
/// Returns an error naming the pattern when its content cannot be expressed.
pub fn rules_for_pattern(
    pattern: &str,
    decision: &StandingDecision,
    scope: &RuleScope,
    created_by: &SubjectRef,
    id_prefix: &str,
) -> Result<Vec<StandingRule>> {
    let pattern = pattern.trim();
    let (tool, content) = split_pattern(pattern);
    if tool.is_empty() {
        return Err(anyhow!("empty permission pattern"));
    }
    let mut rules = Vec::new();
    let mut push = |tool: String, origin: OriginPin, predicates: Vec<RulePredicate>| {
        rules.push(StandingRule {
            id: format!("{id_prefix}{}", rules.len()),
            scope: scope.clone(),
            tool,
            origin,
            agent: None,
            predicates,
            decision: decision.clone(),
            created_by: created_by.clone(),
            created_at: chrono::Utc::now(),
            expires_at: None,
            label: pattern.to_string(),
            source_fingerprint: None,
        });
    };
    if let Some(rest) = tool.strip_prefix("mcp:") {
        // `mcp:server:tool` is the configured name; the model calls the
        // provider-safe alias, published by the toolset `mcp:server`.
        let server = rest.split(':').next().unwrap_or(rest);
        push(
            tool.replace(':', "__"),
            OriginPin::AnyDeclaration {
                source: format!("mcp:{server}"),
            },
            Vec::new(),
        );
        return Ok(rules);
    }
    let static_origin = || OriginPin::AnyDeclaration {
        source: adk_rust::STATIC_TOOL_ORIGIN.to_string(),
    };
    let names = enforced_tool_names(tool);
    for name in &names {
        let predicates = match content {
            None => Vec::new(),
            Some(content) => {
                let pointer = content_pointer(name).ok_or_else(|| {
                    anyhow!("'{pattern}': '{name}' has no argument a content pattern can match")
                })?;
                // The harness reads a shell allow only as a prefix of plain
                // words, so an exact one is its words as a prefix, and
                // `StandingAllows` holds a longer command.
                let exact_shell = *decision == StandingDecision::Allow
                    && is_shell_tool(name)
                    && !content.contains('*');
                let mut predicates = if exact_shell {
                    let tokens = shlex::split(content.trim())
                        .filter(|tokens| !tokens.is_empty())
                        .ok_or_else(|| {
                            anyhow!("'{pattern}': the command is empty or unbalanced")
                        })?;
                    vec![RulePredicate::ShellPrefix {
                        pointer: pointer.to_string(),
                        tokens,
                    }]
                } else {
                    vec![content_predicate(pattern, name, pointer, content)?]
                };
                // A path prefix compares text, which `src/../.env` passes for
                // `src*`: an allow also needs the path inside the workspace,
                // with no `..`, and not protected.
                if *decision == StandingDecision::Allow
                    && matches!(
                        predicates[0],
                        RulePredicate::Arg(ArgSpec::StartsWith { .. })
                    )
                    && !is_shell_tool(name)
                {
                    predicates.push(RulePredicate::PathWithin {
                        pointer: pointer.to_string(),
                        dir: ".".to_string(),
                    });
                }
                predicates
            }
        };
        push(name.clone(), static_origin(), predicates);
    }
    // A patch names its files in its body: a rule on writes inside a directory
    // covers patches that write only there.
    let writes = names.iter().any(|name| {
        matches!(
            name.as_str(),
            "write_file" | "edit_file" | "fs_write" | "file_edit"
        )
    });
    if writes && !names.iter().any(|name| name == APPLY_PATCH_TOOL_NAME) {
        match content.and_then(|content| content.strip_suffix("/*")) {
            Some(dir) if !dir.contains('*') => push(
                APPLY_PATCH_TOOL_NAME.to_string(),
                static_origin(),
                vec![RulePredicate::WritesWithin {
                    dir: dir.to_string(),
                }],
            ),
            Some(_) => {}
            None if content.is_none() => push(
                APPLY_PATCH_TOOL_NAME.to_string(),
                static_origin(),
                Vec::new(),
            ),
            None => {}
        }
    }
    Ok(rules)
}

fn content_predicate(
    pattern: &str,
    tool: &str,
    pointer: &str,
    content: &str,
) -> Result<RulePredicate> {
    let unsupported =
        || anyhow!("'{pattern}': content may end in one `*`; a `*` elsewhere is not supported");
    let Some(prefix) = content.strip_suffix('*') else {
        if content.contains('*') {
            return Err(unsupported());
        }
        return Ok(RulePredicate::Arg(ArgSpec::Equals {
            pointer: pointer.to_string(),
            value: Value::String(content.to_string()),
        }));
    };
    if prefix.contains('*') {
        return Err(unsupported());
    }
    if is_shell_tool(tool) {
        let tokens = shlex::split(prefix.trim())
            .filter(|tokens| !tokens.is_empty())
            .ok_or_else(|| anyhow!("'{pattern}': the command prefix is empty or unbalanced"))?;
        return Ok(RulePredicate::ShellPrefix {
            pointer: pointer.to_string(),
            tokens,
        });
    }
    Ok(match prefix.strip_suffix('/') {
        Some(dir) if !dir.is_empty() => RulePredicate::PathWithin {
            pointer: pointer.to_string(),
            dir: dir.to_string(),
        },
        _ => RulePredicate::Arg(ArgSpec::StartsWith {
            pointer: pointer.to_string(),
            prefix: prefix.to_string(),
        }),
    })
}

/// Your configuration's `always_allow` patterns as standing rules. A pattern
/// that cannot be expressed is skipped with a warning: it then allows nothing.
pub fn config_rules(cfg: &RuntimeConfig) -> Vec<StandingRule> {
    let scope = RuleScope::User {
        app_name: cfg.app_name.clone(),
        user_id: cfg.user_id.clone(),
        subject_kind: SubjectKind::Human,
    };
    let owner = SubjectRef::human(CONFIG_OWNER);
    let mut rules = Vec::new();
    // `--approve-tool` and profile `approve_tool` answer the mode for the run,
    // so a run that holds calls does not hold the ones they name.
    for (index, pattern) in cfg.approve_tool.iter().enumerate() {
        match rules_for_pattern(
            pattern,
            &StandingDecision::Allow,
            &scope,
            &SubjectRef::human("approve_tool"),
            &format!("{CONFIG_RULE_PREFIX}approve-{index}-"),
        ) {
            Ok(mut translated) => {
                // A `--approve-tool` content pattern never answers a patch:
                // only one naming `apply_patch` does.
                let (tool, content) = split_pattern(pattern.trim());
                if content.is_some()
                    && !crate::tool_policy::matches_wildcard(tool, APPLY_PATCH_TOOL_NAME)
                {
                    translated.retain(|rule| rule.tool != APPLY_PATCH_TOOL_NAME);
                }
                rules.append(&mut translated);
            }
            Err(error) => tracing::warn!(%error, "approve_tool pattern skipped"),
        }
    }
    for (index, pattern) in cfg.permission_rules.always_allow.iter().enumerate() {
        match rules_for_pattern(
            &pattern.0,
            &StandingDecision::Allow,
            &scope,
            &owner,
            &format!("{CONFIG_RULE_PREFIX}{index}-"),
        ) {
            Ok(mut translated) => rules.append(&mut translated),
            Err(error) => {
                tracing::warn!(%error, "permission_rules.always_allow pattern skipped")
            }
        }
    }
    rules
}

/// The standing rules: your configuration's, read-only and
/// first, then the rules people granted, persisted per user.
#[derive(Debug)]
pub struct ZavoraRuleStore {
    config: Vec<StandingRule>,
    persisted: Arc<dyn StandingRuleStore>,
}

impl ZavoraRuleStore {
    /// A store over `config` rules and `persisted` grants.
    pub fn new(config: Vec<StandingRule>, persisted: Arc<dyn StandingRuleStore>) -> Self {
        Self { config, persisted }
    }

    /// The store for `cfg`: its `always_allow` rules over `~/.zavora/rules/`.
    pub fn for_config(cfg: &RuntimeConfig) -> Self {
        Self::new(
            config_rules(cfg),
            Arc::new(FileStandingRuleStore::new(rules_dir())),
        )
    }

    fn config_for(&self, app: &str, user: &str) -> Vec<StandingRule> {
        // Configuration applies to whoever runs with it.
        self.config
            .iter()
            .cloned()
            .map(|mut rule| {
                rule.scope = RuleScope::User {
                    app_name: app.to_string(),
                    user_id: user.to_string(),
                    subject_kind: SubjectKind::Human,
                };
                rule
            })
            .collect()
    }
}

fn read_only(id: &str) -> adk_rust::AdkError {
    adk_rust::AdkError::config(format!(
        "rule '{id}' comes from permission_rules.always_allow in your configuration; \
         remove it there"
    ))
}

#[adk_rust::async_trait]
impl StandingRuleStore for ZavoraRuleStore {
    async fn rules_for(
        &self,
        app: &str,
        user: &str,
        session: &str,
    ) -> adk_rust::Result<Vec<StandingRule>> {
        let mut rules = self.config_for(app, user);
        rules.extend(self.persisted.rules_for(app, user, session).await?);
        Ok(rules)
    }

    async fn grant(&self, rule: StandingRule) -> adk_rust::Result<StandingRule> {
        if rule.id.starts_with(CONFIG_RULE_PREFIX) {
            return Err(read_only(&rule.id));
        }
        self.persisted.grant(rule).await
    }

    async fn revoke(&self, app: &str, id: &str) -> adk_rust::Result<bool> {
        if id.starts_with(CONFIG_RULE_PREFIX) {
            return Err(read_only(id));
        }
        self.persisted.revoke(app, id).await
    }

    async fn list(&self, app: &str, user: &str) -> adk_rust::Result<Vec<StandingRule>> {
        let mut rules = self.config_for(app, user);
        rules.extend(self.persisted.list(app, user).await?);
        Ok(rules)
    }

    async fn replace(&self, rule: StandingRule) -> adk_rust::Result<bool> {
        if rule.id.starts_with(CONFIG_RULE_PREFIX) {
            return Err(read_only(&rule.id));
        }
        self.persisted.replace(rule).await
    }
}

/// The session's standing deny rules with content (`/permissions deny
/// write_file:.env`, `/deny bash:rm*`), matched as `permission_rules.always_deny`
/// is ([`PermissionPolicy`]): on every spelling of every path a call acts on,
/// and on every command of a list, pipeline or substitution. The harness
/// matches a standing rule by its own predicates, which read one plain
/// spelling (`./.env` and `echo; rm -rf x` pass them), so this operator policy
/// refuses what they miss. A rule naming a tool alone is the harness's.
#[derive(Debug)]
pub struct StandingDenials {
    store: Arc<dyn StandingRuleStore>,
    root: PathBuf,
}

impl StandingDenials {
    /// The deny rules of `store`, for the workspace rooted at `root`.
    pub fn new(store: Arc<dyn StandingRuleStore>, root: &std::path::Path) -> Self {
        Self {
            store,
            root: root.to_path_buf(),
        }
    }
}

#[adk_rust::async_trait]
impl adk_rust::ToolPolicy for StandingDenials {
    async fn evaluate(&self, request: &adk_rust::ToolPolicyRequest) -> adk_rust::PolicyDecision {
        let rules = match self
            .store
            .rules_for(&request.app_name, &request.user_id, &request.session_id)
            .await
        {
            Ok(rules) => rules,
            // The harness reads the same store for its own matching.
            Err(error) => {
                tracing::warn!(%error, "standing deny rules could not be read");
                return adk_rust::PolicyDecision::Allow;
            }
        };
        let now = chrono::Utc::now();
        let mut seen = std::collections::HashSet::new();
        let mut decision = adk_rust::PolicyDecision::Allow;
        for rule in rules {
            let StandingDecision::Deny { reason } = &rule.decision else {
                continue;
            };
            let label = rule.label.trim();
            let (tool, content) = split_pattern(label);
            if content.is_none()
                || tool.is_empty()
                || rule.is_expired(now)
                || !seen.insert(label.to_string())
            {
                continue;
            }
            let Ok(policy) = PermissionPolicy::from_rules(&PermissionRules {
                always_deny: vec![ToolPattern(label.to_string())],
                ..PermissionRules::default()
            }) else {
                continue;
            };
            match policy.with_workspace(&self.root).decide(request) {
                adk_rust::PolicyDecision::Deny { .. } => {
                    return adk_rust::PolicyDecision::deny(reason.clone());
                }
                // A command that hides its program from the rule.
                ask @ adk_rust::PolicyDecision::RequireApproval { .. } => decision = ask,
                _ => {}
            }
        }
        decision
    }

    fn policy_ref(&self) -> Option<String> {
        Some("zavora-standing-denials".to_string())
    }
}

/// Standing allow rules matched again on the file an edit reaches.
///
/// The harness matches an allow rule's path by the call's text (`notes.md`)
/// or by the directory as written (`src/*`), checking only that the path
/// stays in the workspace with its links followed. So `write_file:notes.md`
/// answered a write through `notes.md`, a link to `src/a.rs`, and
/// `write_file:x/*` a write through `x/link`, a link to `y/`. This policy holds
/// an edit that an allow rule for its tool names as written but that reaches,
/// through a link, a file no allow rule names
/// ([`path_allow_matches`](crate::governance::rules::path_allow_matches)): a
/// rule that cannot answer it, and a person decides. In AUTO edits run without
/// asking, so no rule is involved and the policy changes nothing.
///
/// A `bash:` allow without `*` names one command: the harness reads every
/// shell allow as a prefix, so this policy also holds a command that only
/// starts with it (`git status --short` for `bash:git status`).
///
/// It acts only where the mode table asks and a rule may answer; where the
/// mode runs the call anyway, no rule is involved and it changes nothing.
#[derive(Debug)]
pub struct StandingAllows {
    store: Arc<dyn StandingRuleStore>,
    root: PathBuf,
    default_mode: adk_harness::HarnessMode,
    shell_row: adk_harness::TableRow,
    auto_allow_sandboxed: bool,
}

impl StandingAllows {
    /// The allow rules of `store`, for the workspace rooted at `root`, whose
    /// sessions without a recorded mode run in `default_mode`, with commands
    /// run in an OS sandbox (`sandboxed`, unasked in ASK when `auto_allow`) or
    /// on the host.
    pub fn new(
        store: Arc<dyn StandingRuleStore>,
        root: &std::path::Path,
        default_mode: adk_harness::HarnessMode,
        sandboxed: bool,
        auto_allow: bool,
    ) -> Self {
        Self {
            store,
            root: root.to_path_buf(),
            default_mode,
            shell_row: if sandboxed {
                adk_harness::TableRow::ShellOsSandbox
            } else {
                adk_harness::TableRow::ShellHost
            },
            auto_allow_sandboxed: sandboxed && auto_allow,
        }
    }

    /// Whether the mode table asks about a call of `row` in `mode`, so a
    /// standing rule could answer it.
    fn table_asks(&self, mode: adk_harness::HarnessMode, row: adk_harness::TableRow) -> bool {
        let sandboxed = row == adk_harness::TableRow::ShellOsSandbox;
        adk_harness::decision_cell(mode, row).resolve(&adk_harness::PolicySwitches {
            auto_allow_sandboxed: self.auto_allow_sandboxed,
            allow_host_shell_in_auto: false,
            enforcer_active: sandboxed,
            sandbox_protects_paths: sandboxed,
        }) == adk_harness::TableDecision::RequireApproval {
            non_waivable: false,
        }
    }
}

/// Whether a shell allow rule answers `command` as Zavora reads it: a rule
/// made from `bash:WORDS` (its label's words are its prefix, with no `*`)
/// only that command; any other rule — `bash:WORDS*`, the one a card
/// remembers (`bash: cargo test …`) — as the harness reads its prefix.
fn shell_rule_answers(rule: &StandingRule, command: &str) -> bool {
    use adk_harness::approvals::matcher::{plain_shell_words, shell_prefix_matches};
    let mut prefixes = rule
        .predicates
        .iter()
        .filter_map(|predicate| match predicate {
            RulePredicate::ShellPrefix { tokens, .. } => Some(tokens),
            _ => None,
        });
    if !prefixes
        .clone()
        .all(|tokens| shell_prefix_matches(command, tokens))
    {
        return false;
    }
    let (tool, content) = split_pattern(rule.label.trim());
    let exact = content
        .filter(|content| is_shell_tool(tool) && !content.contains('*'))
        .and_then(|content| shlex::split(content.trim()))
        .filter(|words| prefixes.any(|tokens| tokens == words));
    match exact {
        Some(words) => plain_shell_words(command.trim()).is_some_and(|command| command == words),
        None => true,
    }
}

/// How an allow rule's path predicates meet an edit call: whether they name
/// its paths as written, and whether they name the files it reaches.
fn path_predicates_meet(
    rule: &StandingRule,
    root: &std::path::Path,
    tool: &str,
    args: &Value,
) -> (bool, bool) {
    use crate::governance::rules::path_allow_matches;
    let patch_paths = || crate::governed::sandbox::edit_paths(tool, args);
    let at = |pointer: &str| -> Vec<String> {
        if tool == APPLY_PATCH_TOOL_NAME {
            return patch_paths();
        }
        args.pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
            .into_iter()
            .collect()
    };
    let (mut written, mut reached) = (true, true);
    for predicate in &rule.predicates {
        let (paths, glob) = match predicate {
            RulePredicate::Arg(ArgSpec::Equals {
                pointer,
                value: Value::String(value),
            }) if pointer.ends_with("path") => (at(pointer), value.clone()),
            RulePredicate::Arg(ArgSpec::StartsWith { pointer, prefix })
                if pointer.ends_with("path") =>
            {
                (at(pointer), format!("{prefix}*"))
            }
            RulePredicate::PathWithin { pointer, dir } => (at(pointer), format!("{dir}/*")),
            RulePredicate::WritesWithin { dir } => (patch_paths(), format!("{dir}/*")),
            _ => continue,
        };
        if paths.is_empty() {
            return (false, false);
        }
        for path in &paths {
            let lexical = crate::governed::sandbox::normalize(&root.join(path));
            let pattern = crate::governed::sandbox::normalize(&root.join(&glob));
            written &= crate::tool_policy::matches_wildcard(
                &pattern.display().to_string(),
                &lexical.display().to_string(),
            );
            reached &= path_allow_matches(root, &glob, path);
        }
    }
    (written, reached)
}

#[adk_rust::async_trait]
impl adk_rust::ToolPolicy for StandingAllows {
    async fn evaluate(&self, request: &adk_rust::ToolPolicyRequest) -> adk_rust::PolicyDecision {
        use adk_harness::approvals::matcher::glob_matches;
        let tool = request.tool_name.as_str();
        let row = if matches!(tool, "write_file" | "edit_file" | APPLY_PATCH_TOOL_NAME) {
            adk_harness::TableRow::Edit
        } else if tool == "bash" {
            self.shell_row
        } else {
            return adk_rust::PolicyDecision::Allow;
        };
        let mode = match super::mode_store()
            .get(&request.app_name, &request.user_id, &request.session_id)
            .await
        {
            Ok(Some(record)) => record.mode_for_invocation(&request.invocation_id),
            _ => self.default_mode,
        };
        if !self.table_asks(mode, row) {
            return adk_rust::PolicyDecision::Allow;
        }
        let Ok(rules) = self
            .store
            .rules_for(&request.app_name, &request.user_id, &request.session_id)
            .await
        else {
            // The harness asks when it cannot read the rules.
            return adk_rust::PolicyDecision::Allow;
        };
        let now = chrono::Utc::now();
        let mut misled = Vec::new();
        let allows = rules.iter().filter(|rule| {
            rule.decision == StandingDecision::Allow
                && !rule.is_expired(now)
                && glob_matches(&rule.tool, tool)
        });
        if tool == "bash" {
            let command = request
                .args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            for rule in allows {
                if shell_rule_answers(rule, command) {
                    return adk_rust::PolicyDecision::Allow;
                }
                if rule.predicates.iter().any(|predicate| {
                    matches!(predicate, RulePredicate::ShellPrefix { tokens, .. }
                        if adk_harness::approvals::matcher::shell_prefix_matches(command, tokens))
                }) {
                    misled.push(rule.label.clone());
                }
            }
            if misled.is_empty() {
                return adk_rust::PolicyDecision::Allow;
            }
            return adk_rust::PolicyDecision::require_approval(format!(
                "the allow rule {} names one command, and this is a longer one; a person \
                 decides (end a pattern in `*` to allow what starts with it)",
                misled
                    .iter()
                    .map(|label| format!("'{label}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for rule in allows {
            match path_predicates_meet(rule, &self.root, tool, &request.args) {
                (_, true) => return adk_rust::PolicyDecision::Allow,
                (true, false) => misled.push(rule.label.clone()),
                (false, false) => {}
            }
        }
        if misled.is_empty() {
            return adk_rust::PolicyDecision::Allow;
        }
        let reached: Vec<String> = crate::governed::sandbox::edit_paths(tool, &request.args)
            .iter()
            .map(|path| {
                crate::governed::sandbox::resolve(&crate::governed::sandbox::normalize(
                    &self.root.join(path),
                ))
                .display()
                .to_string()
            })
            .collect();
        adk_rust::PolicyDecision::require_approval(format!(
            "the allow rule {} names this path as written, but the call reaches {} through a \
             link, which no allow rule names; a person decides",
            misled
                .iter()
                .map(|label| format!("'{label}'"))
                .collect::<Vec<_>>()
                .join(", "),
            reached.join(", ")
        ))
    }

    fn policy_ref(&self) -> Option<String> {
        Some("zavora-standing-allows".to_string())
    }
}

fn new_rule_id() -> String {
    let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    format!("rule-{nanos:x}-")
}

fn scope_for(cfg: &RuntimeConfig, lifetime: RuleLifetime) -> RuleScope {
    match lifetime {
        RuleLifetime::User => RuleScope::User {
            app_name: cfg.app_name.clone(),
            user_id: cfg.user_id.clone(),
            subject_kind: SubjectKind::Human,
        },
        RuleLifetime::Session => RuleScope::Session {
            app_name: cfg.app_name.clone(),
            user_id: cfg.user_id.clone(),
            subject_kind: SubjectKind::Human,
            session_id: cfg.session_id.clone(),
        },
    }
}

/// What `/allow` adds to its answer: it is `/permissions allow`, for this
/// session only, kept as an alias until 3.0.
pub const ALLOW_COMMAND_NOTE: &str = "`/allow` is deprecated and goes in Zavora 3.0: use \
     `/permissions allow PATTERN` (every session) or answer T on the card (this session).";

/// What `/deny` adds to its answer.
pub const DENY_COMMAND_NOTE: &str =
    "`/deny` is deprecated and goes in Zavora 3.0: use `/permissions deny PATTERN`.";

/// `/permissions allow PATTERN` (`User`) and `/allow PATTERN` (`Session`).
///
/// # Errors
///
/// Returns an error when the pattern cannot be expressed or the store refuses it.
pub async fn grant_pattern(
    cfg: &RuntimeConfig,
    pattern: &str,
    lifetime: RuleLifetime,
    deny: bool,
) -> Result<String> {
    let decision = if deny {
        StandingDecision::Deny {
            reason: format!("denied for this session by '/deny {}'", pattern.trim()),
        }
    } else {
        StandingDecision::Allow
    };
    let lifetime = if deny {
        RuleLifetime::Session
    } else {
        lifetime
    };
    let store = ZavoraRuleStore::for_config(cfg);
    let rules = rules_for_pattern(
        pattern,
        &decision,
        &scope_for(cfg, lifetime),
        &SubjectRef::human(cfg.user_id.clone()),
        &new_rule_id(),
    )?;
    for rule in rules {
        store
            .grant(rule)
            .await
            .map_err(|error| anyhow!("failed to record the rule: {error}"))?;
    }
    let verb = if deny { "Denied" } else { "Allowed" };
    let span = match lifetime {
        RuleLifetime::Session => "for this session",
        RuleLifetime::User => "in every session",
    };
    Ok(format!("{verb} `{}` {span}.", pattern.trim()))
}

/// The rules that apply to this session.
pub async fn listed(cfg: &RuntimeConfig) -> Result<Vec<StandingRule>> {
    let store = ZavoraRuleStore::for_config(cfg);
    let mut rules = store
        .list(&cfg.app_name, &cfg.user_id)
        .await
        .map_err(|error| anyhow!("failed to read standing rules: {error}"))?;
    rules.retain(|rule| match rule.scope.session_id() {
        Some(session) => session == cfg.session_id,
        None => true,
    });
    Ok(rules)
}

/// One line of `/permissions`: the rules one pattern or one answer created.
#[derive(Debug, Clone)]
pub struct RuleGroup {
    pub label: String,
    pub tools: Vec<String>,
    pub ids: Vec<String>,
    pub deny: bool,
    pub session: bool,
    pub config: bool,
}

/// The rules of this session grouped as they were created, numbered as
/// `/permissions revoke` takes them.
pub async fn groups(cfg: &RuntimeConfig) -> Result<Vec<RuleGroup>> {
    let mut groups: Vec<(String, RuleGroup)> = Vec::new();
    for rule in listed(cfg).await? {
        // Rules created together share an id prefix (`rule-<time>-<n>`).
        let key = match rule.id.rsplit_once('-') {
            Some((prefix, index)) if index.chars().all(|c| c.is_ascii_digit()) => {
                prefix.to_string()
            }
            _ => rule.id.clone(),
        };
        let position = groups.iter().position(|(existing, _)| *existing == key);
        let group = match position {
            Some(position) => &mut groups[position].1,
            None => {
                groups.push((
                    key,
                    RuleGroup {
                        label: rule.label.clone(),
                        tools: Vec::new(),
                        ids: Vec::new(),
                        deny: matches!(rule.decision, StandingDecision::Deny { .. }),
                        session: rule.scope.session_id().is_some(),
                        config: rule.id.starts_with(CONFIG_RULE_PREFIX),
                    },
                ));
                &mut groups.last_mut().expect("just pushed").1
            }
        };
        group.tools.push(rule.tool.clone());
        group.ids.push(rule.id.clone());
    }
    Ok(groups.into_iter().map(|(_, group)| group).collect())
}

/// `/permissions`: every rule that applies to this session.
pub async fn list_text(cfg: &RuntimeConfig) -> Result<String> {
    let groups = groups(cfg).await?;
    if groups.is_empty() {
        return Ok(
            "No standing approvals. Answer `a` on an approval card, or run \
             `/permissions allow PATTERN`."
                .to_string(),
        );
    }
    let mut out = String::from("Standing approvals (`/permissions revoke N` removes one):\n");
    for (number, group) in groups.iter().enumerate() {
        let decision = if group.deny { "deny" } else { "allow" };
        let span = if group.config {
            "configuration"
        } else if group.session {
            "this session"
        } else {
            "every session"
        };
        out.push_str(&format!(
            "  {}. {decision} {} ({}; {span})\n",
            number + 1,
            group.label,
            group.tools.join(", ")
        ));
    }
    Ok(out.trim_end().to_string())
}

/// `/permissions revoke N`: removes the rules of line `N`.
///
/// # Errors
///
/// Returns an error for an unknown line or one from the configuration.
pub async fn revoke(cfg: &RuntimeConfig, which: &str) -> Result<String> {
    let groups = groups(cfg).await?;
    let which = which.trim();
    let group = which
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
        .and_then(|index| groups.get(index))
        .ok_or_else(|| anyhow!("no standing approval '{which}'; `/permissions` lists them"))?;
    if group.config {
        return Err(anyhow!(
            "`{}` comes from permission_rules.always_allow in your configuration; remove it there",
            group.label
        ));
    }
    let store = ZavoraRuleStore::for_config(cfg);
    for id in &group.ids {
        store
            .revoke(&cfg.app_name, id)
            .await
            .map_err(|error| anyhow!("{error}"))?;
    }
    Ok(format!("Revoked `{}`.", group.label))
}

/// Runs a `/permissions` command line: `list`, `allow PATTERN`, `deny
/// PATTERN`, `revoke N`.
pub async fn command(cfg: &RuntimeConfig, argument: &str) -> String {
    let argument = argument.trim();
    let (verb, rest) = argument
        .split_once(char::is_whitespace)
        .map_or((argument, ""), |(verb, rest)| (verb, rest.trim()));
    let result = match (verb, rest.is_empty()) {
        ("" | "list", _) => {
            let waiting = waiting_runs_text().await;
            list_text(cfg).await.map(|text| {
                format!(
                    "{text}\n\nApproval reviewer: {}{waiting}",
                    crate::governance::reviewer::permissions_text(cfg)
                )
            })
        }
        ("allow", false) => grant_pattern(cfg, rest, RuleLifetime::User, false).await,
        // `/allow PATTERN` (deprecated): this session only.
        ("allow-session", false) => grant_pattern(cfg, rest, RuleLifetime::Session, false).await,
        ("deny", false) => grant_pattern(cfg, rest, RuleLifetime::Session, true).await,
        ("revoke", false) => revoke(cfg, rest).await,
        _ => Err(anyhow!(
            "Usage: /permissions [list] | allow PATTERN | deny PATTERN | revoke N | decide RUN_ID"
        )),
    };
    result.unwrap_or_else(|error| error.to_string())
}

/// The background runs waiting for approval, for the `/permissions` list;
/// empty when there are none or the run store cannot be read.
async fn waiting_runs_text() -> String {
    use crate::agent_supervisor::{AgentRunStatus, AgentRunStore, default_store_url};
    // Listing never creates the store.
    let url = default_store_url();
    if crate::session::sqlite_path_from_url(&url).is_some_and(|path| !path.exists()) {
        return String::new();
    }
    let Ok(store) = AgentRunStore::open(&url).await else {
        return String::new();
    };
    let waiting = store
        .list(200)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|run| run.status == AgentRunStatus::AwaitingApproval)
        .map(|run| {
            format!(
                "\n  {} ({}): {} held call(s); `/permissions decide {}`",
                run.id,
                run.agent,
                run.pending_approvals.len(),
                run.id
            )
        })
        .collect::<String>();
    if waiting.is_empty() {
        waiting
    } else {
        format!("\n\nBackground runs waiting for your approval:{waiting}")
    }
}
