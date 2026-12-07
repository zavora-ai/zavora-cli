//! Who answers the governed worker's held calls: one prompter for every
//! surface.
//!
//! | Surface | How it answers |
//! |---|---|
//! | Workspace (TUI) | The approval card: `Y` once, `T` this session, `A` every session, `E` edit the arguments, `N` deny |
//! | Classic chat | The same answers on a `[y/n/t/a/e]` prompt |
//! | Automation that does not hold calls (`workflow`, `agents run`, `teams run`, `ralph`) | No one to ask: refused with a message naming `--approve-tool`, `--always-approve` and a mode that allows the call |
//! | `ask`, `server serve`, `mcp serve` | Not asked unless `--always-approve`: the run holds the call ([`super::held`]), or `mcp serve` asks through elicitation ([`super::mcp`]) |
//!
//! Before a person is asked, `--always-approve` and `--approve-tool` answer;
//! `--approve-tool` never answers a call an ask rule covers (`always_ask`,
//! `require_confirm_tool`, `tool_confirmation_mode = "always"`), which only a
//! person or `--always-approve` does, as in a run that holds calls; a retry on
//! the host (`unsandboxed: true`) is never answered by a flag alone. `A` remembers the rule the harness offers
//! for the call, with the harness's scope (every session for commands and
//! tools; this session for edits); `T` remembers the same rule for this
//! session only ([`super::rules`]). A rule never answers a deny or a permission
//! rule's ask.
//!
//! When the approval reviewer passed the call to the person, the card says
//! so and why ([`super::reviewer::take_note`]).
//!
//! The card shows the call's arguments with secrets redacted ([`redacted_view`])
//! and says so; the call still runs with, and the decision binds to, the real
//! arguments. Editing (`E`) is off for such a call, since the person would edit
//! placeholders rather than the values.

use std::sync::Arc;

use adk_harness::{
    ApprovalPrompt, ApprovalPrompter, PromptAnswer, RENDERED_CALL_MAX_BYTES, RenderedCall,
    RuleOwner, StandingDecision, StandingRuleStore, SuggestedScope,
};
use adk_rust::SubjectKind;
use adk_rust::principal::SubjectRef;
use serde_json::Value;

use crate::approval_card::{self, ApprovalDecision, CardOptions};
use crate::governance::rules::{PermissionPolicy, legacy_tool_name, policy_content};
use crate::guardrail::secrets::{self, SecretKind};
use crate::tool_policy::ToolPattern;

/// The prompter of one surface.
#[derive(Debug)]
pub struct ZavoraPrompter {
    policy: Arc<PermissionPolicy>,
    approve_tools: Vec<ToolPattern>,
    /// `--always-approve`.
    always_approve: bool,
    /// Whether a person at this terminal answers the card.
    person: bool,
    /// Where `T` writes its session rule, and for which session.
    session_rules: Option<(Arc<dyn StandingRuleStore>, RuleOwner)>,
    /// `--allow-unsandboxed`.
    allow_unsandboxed: bool,
    /// The workspace's protected paths, whose edits a person answers.
    protected: Option<super::sandbox::ProtectedPaths>,
}

impl ZavoraPrompter {
    /// A prompter for runs under `policy`, with `--approve-tool` patterns.
    pub fn new(policy: Arc<PermissionPolicy>, approve_tools: &[String]) -> Self {
        Self {
            policy,
            approve_tools: approve_tools
                .iter()
                .map(|pattern| pattern.trim())
                .filter(|pattern| !pattern.is_empty())
                .map(|pattern| ToolPattern(pattern.to_string()))
                .collect(),
            always_approve: false,
            person: true,
            session_rules: None,
            allow_unsandboxed: false,
            protected: None,
        }
    }

    /// The workspace rooted at `root`: an edit of a protected path there is
    /// answered only by a person or `--always-approve`.
    #[must_use]
    pub fn with_protected_paths(mut self, root: &std::path::Path) -> Self {
        self.protected = Some(super::sandbox::ProtectedPaths::new(root));
        self
    }

    /// `--allow-unsandboxed`: with an approval flag, a run with nobody to ask
    /// may retry a command on the host.
    #[must_use]
    pub fn with_unsandboxed(mut self, allowed: bool) -> Self {
        self.allow_unsandboxed = allowed;
        self
    }

    /// Writes `T` answers to `store` as rules of `cfg`'s session.
    #[must_use]
    pub fn with_session_rules(
        mut self,
        store: Arc<dyn StandingRuleStore>,
        cfg: &crate::config::RuntimeConfig,
    ) -> Self {
        let owner = RuleOwner {
            app_name: cfg.app_name.clone(),
            user_id: cfg.user_id.clone(),
            subject_kind: SubjectKind::Human,
            session_id: cfg.session_id.clone(),
            created_by: SubjectRef::human(cfg.user_id.clone()),
        };
        self.session_rules = Some((store, owner));
        self
    }

    /// `--always-approve`: answers every call that reaches the prompter,
    /// except a plan and a retry on the host.
    #[must_use]
    pub fn with_always_approve(mut self, enabled: bool) -> Self {
        self.always_approve = enabled;
        self
    }

    /// Never asks a person: the run has nobody at a terminal.
    #[must_use]
    pub fn without_person(mut self) -> Self {
        self.person = false;
        self
    }

    /// The prompter for `cfg`'s surface: its approval flags, and whether a
    /// person is there to ask.
    pub fn for_config(policy: Arc<PermissionPolicy>, cfg: &crate::config::RuntimeConfig) -> Self {
        let prompter = Self::new(policy, &cfg.approve_tool)
            .with_always_approve(cfg.always_approve)
            .with_unsandboxed(cfg.allow_unsandboxed);
        if cfg.unattended {
            prompter.without_person()
        } else {
            prompter
        }
    }

    fn can_ask(&self) -> bool {
        self.person
    }

    fn always_approve(&self) -> bool {
        self.always_approve
    }

    /// The answer the flags give without asking, if any.
    fn flag_answer(&self, tool: &str, args: &Value) -> Option<PromptAnswer> {
        let mut names = vec![tool];
        if let Some(legacy) = legacy_tool_name(tool) {
            names.push(legacy);
        }
        let content = names.iter().find_map(|name| policy_content(name, args));
        let matches = |patterns: &[ToolPattern]| {
            patterns.iter().any(|pattern| {
                names
                    .iter()
                    .any(|name| pattern.matches(name, content.as_deref()))
            })
        };
        if self.always_approve() {
            return Some(PromptAnswer::ApproveOnce);
        }
        // An ask rule or a protected path waits for a person (or
        // `--always-approve`) on every surface; a broad `--approve-tool` never
        // waives a narrower ask rule.
        if self.person_only(tool, args).is_some() {
            return None;
        }
        // 2.1's read-only command shortcut is gone: in the sandbox such
        // commands run unasked anyway, and on the host every command asks.
        matches(&self.approve_tools).then_some(PromptAnswer::ApproveOnce)
    }

    /// Why only a person (or `--always-approve`) answers the call, if so: an
    /// ask rule covers it, or it edits a protected path.
    fn person_only(&self, tool: &str, args: &Value) -> Option<&'static str> {
        let asks = |decision: adk_rust::PolicyDecision| {
            matches!(decision, adk_rust::PolicyDecision::RequireApproval { .. })
        };
        if asks(
            self.policy
                .decide(&adk_rust::ToolPolicyRequest::new(tool, args.clone())),
        ) {
            return Some("matches an ask rule");
        }
        // A patch whose files cannot be read could touch any of them.
        if super::sandbox::unreadable_patch(tool, args).is_some() {
            return Some("edits files its patch does not let Zavora read");
        }
        let protected = self.protected.as_ref()?;
        super::sandbox::edit_paths(tool, args)
            .iter()
            .any(|path| asks(protected.decide_path(path)))
            .then_some("edits a protected path")
    }

    /// The answer for a retry on the host (`bash` with `unsandboxed: true`):
    /// never a flag alone. A person sees it on its own card; a run with nobody
    /// to ask needs `--allow-unsandboxed` and an approval flag together.
    async fn unsandboxed_answer(&self, prompt: &ApprovalPrompt, tool: &str) -> PromptAnswer {
        // Flags decide on the real arguments; people and messages see them redacted.
        let real = &prompt.request.args;
        let view = redacted_view(prompt);
        let args = &view.args;
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("(no reason given)");
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        if !self.can_ask() {
            if self.allow_unsandboxed && self.flag_answer(tool, real).is_some() {
                return PromptAnswer::ApproveOnce;
            }
            return PromptAnswer::Deny {
                message: Some(format!(
                    "'{command}' asked to run outside the sandbox, on the host, and this run has \
                     no one to ask; a retry on the host needs --allow-unsandboxed together with \
                     --approve-tool bash or --always-approve"
                )),
            };
        }
        let agent = agent_label(&prompt.request);
        let mut detail = format!(
            "OUTSIDE THE SANDBOX: runs on the host with your full permissions and network.\n\
             $ {command}\nWhy: {reason}"
        );
        if !view.kinds.is_empty() {
            detail.push_str(&format!("\n{}", secrets::card_note(&view.kinds)));
        }
        let options = CardOptions {
            full_detail: true,
            ..CardOptions::default()
        };
        let answer =
            approval_card::ask_person_card(&agent, "bash on the host", &detail, options).await;
        match answer.decision {
            ApprovalDecision::AllowOnce => PromptAnswer::ApproveOnce,
            // Only once: a retry on the host is never remembered.
            ApprovalDecision::TrustSession
            | ApprovalDecision::RememberUser
            | ApprovalDecision::EditArgs
            | ApprovalDecision::Deny => PromptAnswer::Deny {
                message: Some("the retry on the host was not approved".to_string()),
            },
        }
    }
}

/// The acting agent's short name, for the approval card.
pub(crate) fn agent_label(request: &adk_rust::ToolConfirmationRequest) -> String {
    request
        .acting
        .as_ref()
        .map(|acting| acting.agent.id.to_string())
        .and_then(|id| id.rsplit('/').next().map(str::to_string))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "agent".to_string())
}

/// A held call as a person sees it: arguments with secrets redacted, and the
/// harness's rendering redone from them.
#[derive(Debug, Clone)]
pub struct CallView {
    /// The rendering's title line.
    pub title: String,
    /// The whole rendered body.
    pub body: String,
    /// The redacted arguments.
    pub args: Value,
    /// The kinds of secret that were redacted; empty when none.
    pub kinds: Vec<SecretKind>,
}

/// The call of `prompt` with secrets redacted, for a card or an elicitation.
///
/// The harness's own rendering is marked as shown in full: the person sees
/// every argument, each secret replaced by `[REDACTED:<kind>]`. The rendering
/// is redone from the redacted arguments, so a secret inside a string (a
/// `KEY=value` line in a file's content) is found before escaping hides its
/// line breaks; the text is screened once more after.
pub fn redacted_view(prompt: &ApprovalPrompt) -> CallView {
    let shown = prompt.rendered.expand().to_string();
    let (args, mut kinds) = secrets::redact_json(&prompt.request.args);
    let (title, body) = if kinds.is_empty() {
        (prompt.rendered.title.clone(), shown)
    } else {
        let mut request = prompt.request.clone();
        request.args = args.clone();
        let rendered = RenderedCall::render(&request, &prompt.isolation, RENDERED_CALL_MAX_BYTES);
        (rendered.title.clone(), rendered.expand().to_string())
    };
    let (body, more) = secrets::redact(&body);
    kinds.extend(more);
    CallView {
        title,
        body,
        args,
        kinds,
    }
}

/// The plan an `exit_plan_mode` call presents, as the card shows it.
pub fn plan_view(args: &Value) -> String {
    let mut view = String::from("Leave PLAN with this plan?\n\n");
    view.push_str(
        args.get("plan")
            .and_then(Value::as_str)
            .unwrap_or("(no plan text)")
            .trim(),
    );
    if let Some(steps) = args.get("steps").and_then(Value::as_array) {
        view.push_str("\n\nSteps:");
        for (number, step) in steps.iter().enumerate() {
            let text = step
                .get("title")
                .or_else(|| step.get("description"))
                .and_then(Value::as_str)
                .map_or_else(|| step.to_string(), str::to_string);
            view.push_str(&format!("\n  {}. {text}", number + 1));
        }
    }
    let next = args
        .get("next_mode")
        .and_then(Value::as_str)
        .unwrap_or("ask");
    let next = if next == "auto" { "AUTO" } else { "BUILD" };
    view.push_str(&format!("\n\nApproving switches the session to {next}."));
    view
}

#[adk_rust::async_trait]
impl ApprovalPrompter for ZavoraPrompter {
    async fn prompt(&self, prompt: ApprovalPrompt) -> adk_rust::Result<PromptAnswer> {
        let tool = self
            .policy
            .canonical_name(&prompt.request.tool_name)
            .to_string();
        let args = prompt.request.args.clone();
        if crate::governance::rules::is_shell_tool(&tool)
            && args.get("unsandboxed").and_then(Value::as_bool) == Some(true)
        {
            return Ok(self.unsandboxed_answer(&prompt, &tool).await);
        }
        if tool != "exit_plan_mode"
            && let Some(answer) = self.flag_answer(&tool, &args)
        {
            return Ok(answer);
        }
        if !self.can_ask() {
            let message = if let Some(why) = self.person_only(&tool, &args) {
                format!(
                    "Tool '{tool}' {why}, which only a person or --always-approve answers, \
                     and this run has no one to ask and does not hold calls; run it where you \
                     can approve it, or start it with --always-approve"
                )
            } else {
                format!(
                    "Tool '{tool}' needs approval (mode: {}), and this run has no one to ask \
                     and does not hold calls; start it with --approve-tool {tool} \
                     or --always-approve, or set a mode that allows it",
                    prompt.mode
                )
            };
            return Ok(PromptAnswer::Deny {
                message: Some(message),
            });
        }
        let agent = agent_label(&prompt.request);
        let plan = tool == "exit_plan_mode";
        // The whole body is shown, which is what lets a truncated call be approved.
        let view = redacted_view(&prompt);
        let mut detail = if plan {
            plan_view(&view.args)
        } else {
            format!("{}\n{}", view.title, view.body)
        };
        // Enabling a capability installs software: the card names what would be
        // installed, worked out from this machine rather than from the model.
        if tool == "capability_enable" {
            detail.push_str(&format!(
                "\n\n{}",
                crate::tools::capability::describe_enable_request(&args)
            ));
        }
        let redacted = !view.kinds.is_empty();
        if redacted {
            detail.push_str(&format!("\n\n{}", secrets::card_note(&view.kinds)));
        }
        // The approval reviewer passed this call to the person: say why.
        if let Some(note) = super::reviewer::take_note(&prompt.request.fingerprint()) {
            detail.push_str(&format!(
                "\n\nThe approval reviewer passed this call to you: {note}"
            ));
        }
        let suggestion = prompt.suggestions.first();
        let options = CardOptions {
            remember: suggestion.is_some() && !plan,
            edit_args: (!plan && !redacted)
                .then(|| serde_json::to_string_pretty(&args).unwrap_or_else(|_| args.to_string())),
            full_detail: plan,
        };
        let answer = approval_card::ask_person_card(&agent, &tool, &detail, options).await;
        Ok(match answer.decision {
            ApprovalDecision::AllowOnce => PromptAnswer::ApproveOnce,
            ApprovalDecision::TrustSession => {
                match (suggestion, &self.session_rules) {
                    // The harness keeps an offered session rule itself.
                    (Some(offered), _) if offered.scope == SuggestedScope::Session => {
                        PromptAnswer::ApproveAndRemember(offered.clone())
                    }
                    // A narrower rule than offered: this session only, written here.
                    (Some(offered), Some((store, owner))) => {
                        let mut narrowed = offered.clone();
                        narrowed.scope = SuggestedScope::Session;
                        let rule = narrowed.into_rule(
                            owner,
                            StandingDecision::Allow,
                            Some(prompt.request.fingerprint()),
                        );
                        if let Err(error) = store.grant(rule).await {
                            tracing::warn!(%error, "failed to record a session rule");
                        }
                        PromptAnswer::ApproveOnce
                    }
                    _ => PromptAnswer::ApproveOnce,
                }
            }
            ApprovalDecision::RememberUser => match suggestion {
                Some(offered) => PromptAnswer::ApproveAndRemember(offered.clone()),
                None => PromptAnswer::ApproveOnce,
            },
            ApprovalDecision::EditArgs => match answer
                .edited_args
                .as_deref()
                .map(serde_json::from_str::<Value>)
            {
                Some(Ok(edited)) => PromptAnswer::ApproveWithArgs(edited),
                _ => PromptAnswer::Deny {
                    message: Some(format!(
                        "Tool '{tool}' was not run: the edited arguments are not JSON"
                    )),
                },
            },
            ApprovalDecision::Deny => PromptAnswer::Deny { message: None },
        })
    }
}
