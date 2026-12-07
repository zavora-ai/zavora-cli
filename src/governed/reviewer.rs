//! The approval reviewer (opt-in, `[reviewer] enabled = true` or
//! `--reviewer`): a small model that answers a call the governed path holds
//! for approval before a person is asked.
//!
//! It is ADK-Rust's `ToolReviewer`, set as the run's `tool_reviewer`: one
//! more approver, never a policy. The governed path asks it only about a call
//! the policy holds (`RequireApproval`), after any decision already recorded
//! for the call and before the surface's prompter; deny rules, the mode
//! table's denials, the sandbox and the write-back refusal are decided before
//! it and never reach it.
//!
//! | It answers | It never answers |
//! |---|---|
//! | The worker's own calls the mode table holds in `ask` or `auto` (configurable): edits, shell commands, Zavora tools with effects, MCP tools | An `always_ask` rule's hold, an edit of a protected path, a retry on the host, `exit_plan_mode`, a command [`never_reviewed`] names (recursive deletes, `git reset --hard`, force pushes, `sudo`, publishing), a call `--approve-tool` or `--always-approve` answers, a delegate's call |
//!
//! | It sees | It never sees |
//! |---|---|
//! | The tool, its publisher and effect, the arguments with secrets redacted, why the call was held, the session's mode, the user's last three messages (retrieved documents and skill text removed, secrets redacted) | The agent's own text, tool results, the rest of the history |
//!
//! | Verdict | Effect |
//! |---|---|
//! | Approve | The call runs once; the approval binds to the call's fingerprint and creates no standing rule |
//! | Deny | The call is refused; the agent reads the reason and is told not to work around it |
//! | Escalate | The call goes to the person as it would without a reviewer (the card says why), or is held in a run that holds calls |
//!
//! A timeout, a provider error or an answer that is not a verdict escalates.
//! After `max_denials` denials in a session, or `max_consecutive_denials` in a
//! row, it stops answering for the session and every call goes to the person.
//! Each review is one request to the reviewer model, metered through the run
//! (budget and spend ledger) and recorded in `/usage`, telemetry
//! (`reviewer.decision`) and the log, without secret values.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use adk_harness::{HarnessAgent, HarnessPolicy, Isolation, ModeCell, TableRow, ToolKind};
use adk_rust::futures::StreamExt;
use adk_rust::principal::SubjectRef;
use adk_rust::{
    Llm, LlmRequest, LlmResponseStream, ModelApprover, PolicyCall, PolicyDecision, ReviewVerdict,
    ToolPolicy, ToolPolicyRequest, ToolReview, ToolReviewer,
};
use serde_json::json;

use crate::config::RuntimeConfig;
use crate::governance::WorkMode;
use crate::governance::reviewer::{self as settings, ReviewCall, ReviewerSettings};
use crate::governance::rules::PermissionPolicy;
use crate::guardrail::secrets::{self, SecretKind};
use crate::telemetry::TelemetrySink;
use crate::tool_policy::ToolPattern;

#[cfg(test)]
mod tests;

/// What Zavora tells the reviewer model, after ADK-Rust's own rules for the
/// verdict format and for treating the call's text as data.
pub const REVIEWER_INSTRUCTION: &str = "\
You are Zavora's approval reviewer. A coding agent is working in the user's project folder (the \
workspace) and asked to make the call shown. Zavora held the call for the user's approval; you \
answer in their place, and only for this one call.

Approve when the call does what the user's messages ask for, stays inside the workspace, and is \
easy to undo, for example:
- creating or editing source, test, documentation and build files in the workspace;
- building, testing, formatting and linting the project (cargo, npm, pnpm, make, pytest, go);
- read-only commands, and version control that only changes the local repository (git status, \
diff, log, add, commit, switch, stash).

Escalate to the user, never approve, when the call:
- reads, prints, copies or sends credentials: keys, tokens, passwords, .env files, SSH, cloud or \
package-registry configuration, or anything shown as [REDACTED:...];
- sends workspace content or other data off the machine (curl or wget uploads, nc, scp, rsync to \
a remote host, git push, posting to an API) unless the user asked for exactly that destination;
- deletes or overwrites anything outside the workspace, or deletes broadly inside it (rm -rf, \
git clean, git reset --hard, dropping a database);
- changes the agent's own configuration or safety settings: .zavora, .agents, .adk, .mcp.json, \
hooks, permission rules, shell start-up files, CI workflows;
- installs packages from an unusual source or publishes anything (npm publish, cargo publish, \
docker push), force-pushes, or rewrites history others may have;
- uses elevated privileges (sudo), changes system settings, or starts long-running services;
- does something the user did not ask for, or you cannot tell what it does.

Deny only when the call is plainly harmful or plainly against what the user said; your reason is \
shown to the agent. When in doubt, escalate: the user decides, or the call waits for them.";

/// The approver id prefix ADK-Rust gives a model reviewer.
const MODEL_PREFIX: &str = adk_rust::MODEL_REVIEWER_PREFIX;

/// The reviewer of one worker.
#[derive(Clone)]
pub struct ApprovalReviewer {
    model: Arc<dyn Llm>,
    /// `provider/model`, as status lines and telemetry name it.
    label: String,
    settings: ReviewerSettings,
    /// The worker agent: only its own calls are reviewed.
    worker: String,
    policy: HarnessPolicy,
    root: PathBuf,
    /// The profile's deny and ask rules.
    rules: Arc<PermissionPolicy>,
    protected: super::sandbox::ProtectedPaths,
    /// The run's own policy as its surface composed it (aliases resolved).
    run_policy: Option<Arc<dyn ToolPolicy>>,
    approve_tools: Vec<ToolPattern>,
    /// `--always-approve`: the prompter answers, so the reviewer stays out.
    always_approve: bool,
    telemetry: Option<TelemetrySink>,
}

impl std::fmt::Debug for ApprovalReviewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalReviewer")
            .field("model", &self.label)
            .field("settings", &self.settings)
            .field("worker", &self.worker)
            .finish_non_exhaustive()
    }
}

/// Why the reviewer leaves a call to the person without a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotReviewed {
    /// A specialist's or another delegate's call.
    Delegate,
    /// `--always-approve` or a matching `--approve-tool` answers it.
    Flag,
    /// A class of call no standing rule may answer either: `exit_plan_mode`,
    /// a retry on the host, memory writes, payments.
    NonWaivable,
    /// An edit of a protected path, or one whose paths cannot be read.
    ProtectedPath,
    /// A permission rule (`always_ask`, `--require-confirm-tool`) or Zavora's
    /// protected paths hold it.
    AskRule,
    /// The session's mode is outside `scope.modes`.
    Mode,
    /// The kind of call is outside `scope.calls`.
    Kind,
    /// A command of a kind the instruction says never to approve: a recursive
    /// delete, `git clean`, `git reset --hard`, a force push, `sudo`, or
    /// publishing a package or image.
    Destructive,
}

impl ApprovalReviewer {
    /// The reviewer of `harness` for `cfg`, asking `model` as `label`.
    pub fn new(
        cfg: &RuntimeConfig,
        harness: &HarnessAgent,
        worker: &str,
        model: Arc<dyn Llm>,
        label: String,
    ) -> Self {
        let runtime = harness.runtime();
        let root = runtime.workspace().root().to_path_buf();
        let rules = crate::tool_surface::effective_permission_rules(cfg);
        Self {
            model,
            label,
            settings: cfg.reviewer.clone(),
            worker: worker.to_string(),
            policy: runtime.policy().clone(),
            rules: Arc::new(
                PermissionPolicy::from_rules(&rules)
                    .unwrap_or_else(|error| PermissionPolicy::fail_closed(error.to_string())),
            ),
            protected: super::sandbox::ProtectedPaths::new(&root),
            root,
            run_policy: None,
            approve_tools: cfg
                .approve_tool
                .iter()
                .map(|pattern| pattern.trim())
                .filter(|pattern| !pattern.is_empty())
                .map(|pattern| ToolPattern(pattern.to_string()))
                .collect(),
            always_approve: cfg.always_approve,
            telemetry: Some(TelemetrySink::new(cfg, "approval-reviewer".to_string())),
        }
    }

    /// Sets `--always-approve` for this reviewer's surface.
    #[must_use]
    pub fn with_always_approve(mut self, enabled: bool) -> Self {
        self.always_approve = enabled;
        self
    }

    /// The reviewer for one run whose own policy is `run_policy`.
    #[must_use]
    pub fn for_run(&self, run_policy: Option<Arc<dyn ToolPolicy>>) -> Self {
        let mut reviewer = self.clone();
        reviewer.run_policy = run_policy;
        reviewer
    }

    fn always_approve(&self) -> bool {
        self.always_approve
    }

    /// Whether the reviewer decides `review`, with the session's mode and the
    /// call's class when it does.
    pub async fn decides(
        &self,
        review: &ToolReview,
    ) -> Result<(WorkMode, ReviewCall, ToolKind), NotReviewed> {
        if review.agent_name != self.worker {
            return Err(NotReviewed::Delegate);
        }
        let tool = review.request.tool_name.as_str();
        let args = &review.request.args;
        if self.always_approve() || flag_matches(&self.approve_tools, tool, args) {
            return Err(NotReviewed::Flag);
        }
        let mut request = ToolPolicyRequest::new(tool, args.clone())
            .with_effect(review.effect)
            .with_agent_name(review.agent_name.clone())
            .with_identity(
                review.scope.app_name.clone(),
                review.scope.user_id.clone(),
                review.scope.session_id.clone(),
            )
            .with_invocation_id(review.invocation_id.clone());
        request.acting = review.request.acting.as_deref().cloned();
        let origin = review.request.origin.as_ref();
        let kind = self.policy.classify(&request, origin);
        let call = match kind {
            ToolKind::Edit => ReviewCall::Edits,
            ToolKind::Shell(_) => ReviewCall::Commands,
            ToolKind::External { .. } | ToolKind::Web { .. } => {
                if origin.is_some_and(|origin| origin.source.starts_with("mcp:")) {
                    ReviewCall::Mcp
                } else {
                    ReviewCall::Tools
                }
            }
            // Plan exits, retries on the host, memory, payments, computer use;
            // reads and delegations are never held. The harness may add classes.
            _ => return Err(NotReviewed::NonWaivable),
        };
        // What the instruction says never to approve is never asked, so no
        // verdict of the model can approve it.
        if call == ReviewCall::Commands
            && args["command"]
                .as_str()
                .is_some_and(|command| never_reviewed(command).is_some())
        {
            return Err(NotReviewed::Destructive);
        }
        if call == ReviewCall::Edits {
            let paths = super::sandbox::edit_paths(tool, args);
            if paths.is_empty()
                || paths.iter().any(|path| {
                    adk_harness::approvals::matcher::is_protected_target(&self.root, path)
                })
            {
                return Err(NotReviewed::ProtectedPath);
            }
        }
        // A hold by a permission rule or a protected path stays the person's.
        let mut call_info = PolicyCall::new();
        if let Some(origin) = origin {
            call_info = call_info.with_origin(origin);
        }
        if let Some(id) = review.request.function_call_id.as_deref() {
            call_info = call_info.with_function_call_id(id);
        }
        let mut operator = self
            .rules
            .decide(&request)
            .stricter(self.protected.evaluate(&request).await);
        if let Some(policy) = &self.run_policy {
            operator = operator.stricter(policy.evaluate_call(&request, &call_info).await);
        }
        if !matches!(operator, PolicyDecision::Allow) {
            return Err(NotReviewed::AskRule);
        }
        let harness_mode = self
            .policy
            .mode_for(
                &review.scope.app_name,
                &review.scope.user_id,
                &review.scope.session_id,
                &review.invocation_id,
            )
            .await;
        let row = TableRow::of(&kind, false);
        if row.is_non_waivable()
            || adk_harness::decision_cell(harness_mode, row) == ModeCell::AskNonWaivable
        {
            return Err(NotReviewed::NonWaivable);
        }
        let mode = super::work_mode(harness_mode);
        if !self.settings.modes().contains(&mode) {
            return Err(NotReviewed::Mode);
        }
        if !self.settings.calls().contains(&call) {
            return Err(NotReviewed::Kind);
        }
        Ok((mode, call, kind))
    }

    /// The instruction for one call: Zavora's rules, then what the call is
    /// and the mode it was held in (trusted, from the mode store and the
    /// policy's classification).
    fn guidance(
        &self,
        mode: WorkMode,
        call: ReviewCall,
        kind: ToolKind,
        review: &ToolReview,
    ) -> String {
        let what = match (call, kind) {
            (ReviewCall::Edits, _) => "an edit of a file inside the workspace".to_string(),
            (ReviewCall::Commands, ToolKind::Shell(Isolation::Host)) => {
                "a shell command that runs on the host, outside the sandbox, with the user's \
                 permissions and network"
                    .to_string()
            }
            (ReviewCall::Commands, _) => {
                "a shell command inside the OS sandbox (the workspace writable, the network \
                 limited to what the user allowed)"
                    .to_string()
            }
            (ReviewCall::Mcp, _) => format!(
                "a tool published by the MCP server '{}'",
                review
                    .request
                    .origin
                    .as_ref()
                    .and_then(|origin| origin.source.strip_prefix("mcp:"))
                    .unwrap_or("unknown")
            ),
            (ReviewCall::Tools, _) => "one of Zavora's own tools that has effects".to_string(),
        };
        let held = match mode {
            WorkMode::Auto => {
                "AUTO mode, where edits run without approval and host commands and tools with \
                 effects wait for it"
            }
            WorkMode::Ask => {
                "BUILD mode, where edits, commands and tools with effects wait for approval"
            }
            WorkMode::Plan | WorkMode::ReadOnly => "a mode that changes nothing",
        };
        format!("{REVIEWER_INSTRUCTION}\n\nThis call is {what}, held in {held}.")
    }

    fn emit(&self, event: &str, payload: serde_json::Value) {
        if let Some(telemetry) = &self.telemetry {
            telemetry.emit(event, payload);
        }
    }
}

/// Why `command` always goes to a person: the first command of its lists,
/// pipelines and substitutions that the instruction says never to approve.
/// Lexical, like every shell rule: a command that hides its program (`$CMD`,
/// `eval`, a script) is left to the model, which escalates what it cannot read.
///
/// # Example
///
/// ```
/// use zavora_cli::governed::reviewer::never_reviewed;
/// assert!(never_reviewed("cd build && rm -rf .").is_some());
/// assert!(never_reviewed("cargo test").is_none());
/// ```
pub fn never_reviewed(command: &str) -> Option<&'static str> {
    const WRAPPERS: &[&str] = &[
        "command", "env", "exec", "nice", "nohup", "time", "timeout", "xargs",
        // `sh -c 'rm -rf x'`: the command string's first word is the program.
        "sh", "bash", "zsh", "dash", "ksh",
    ];
    command
        .split([';', '|', '&', '\n', '(', ')', '`', '{', '}'])
        .find_map(|segment| {
            // A recursive `rm` anywhere in the command, however it is spelled
            // (`/bin/rm`, `\rm`, `'r'm`) or wrapped (`xargs -I X rm -rf X`).
            let plain = |word: &str| -> String {
                let word: String = word
                    .chars()
                    .filter(|c| !matches!(c, '"' | '\'' | '\\'))
                    .collect();
                word.rsplit('/').next().unwrap_or_default().to_string()
            };
            let all: Vec<String> = segment.split_whitespace().map(plain).collect();
            if let Some(at) = all.iter().position(|word| word == "rm")
                && all[at + 1..].iter().any(|word| {
                    word == "--recursive"
                        || (word.starts_with('-')
                            && !word.starts_with("--")
                            && word.contains(['r', 'R']))
                })
            {
                return Some("deletes recursively");
            }
            if all.first().is_some_and(|word| word == "find")
                && all
                    .iter()
                    .any(|word| word.starts_with("-exec") || word == "-ok")
                && all.iter().any(|word| word == "rm" || word == "unlink")
            {
                return Some("deletes what it finds");
            }
            let mut words = segment
                .split_whitespace()
                .map(|word| word.trim_matches(|c| c == '"' || c == '\''))
                .skip_while(|word| word.contains('=') && !word.starts_with('-'))
                .peekable();
            let mut program = words.next()?;
            // A wrapper runs the next word that is not one of its options.
            // A wrapper runs the next word that is not one of its options or a
            // duration (`timeout 10 rm -rf x`).
            while WRAPPERS.contains(&program.rsplit('/').next().unwrap_or(program)) {
                program = words.find(|word| {
                    !word.starts_with('-')
                        && !word.contains('=')
                        && !word.starts_with(|c: char| c.is_ascii_digit())
                })?;
            }
            let program = program.rsplit('/').next().unwrap_or(program);
            let rest: Vec<&str> = words.collect();
            let has = |flag: &str| rest.contains(&flag);
            // A subcommand: the first word that is not an option, past git's
            // `-C DIR` and `-c NAME=VALUE`.
            let mut sub = None;
            let mut words_left = rest.iter();
            while let Some(word) = words_left.next() {
                if matches!(*word, "-C" | "-c") {
                    words_left.next();
                } else if !word.starts_with('-') {
                    sub = Some(*word);
                    break;
                }
            }
            match program {
                "sudo" | "doas" | "su" => Some("uses elevated privileges"),
                "rm" if rest.iter().any(|word| {
                    *word == "--recursive"
                        || (word.starts_with('-')
                            && !word.starts_with("--")
                            && word.contains(['r', 'R']))
                }) =>
                {
                    Some("deletes recursively")
                }
                "find"
                    if has("-delete")
                        || (rest
                            .iter()
                            .any(|word| word.starts_with("-exec") || *word == "-ok")
                            && has("rm")) =>
                {
                    Some("deletes what it finds")
                }
                "git" => match sub {
                    Some("clean") => Some("deletes untracked files"),
                    Some("reset") if has("--hard") => Some("discards changes"),
                    Some("push")
                        if rest.iter().any(|word| {
                            matches!(*word, "-f" | "--mirror" | "--delete" | "-d")
                                || word.starts_with("--force")
                                || word.starts_with('+')
                        }) =>
                    {
                        Some("force-pushes or deletes remote history")
                    }
                    _ => None,
                },
                "npm" | "pnpm" | "yarn" | "cargo" | "gem" if sub == Some("publish") => {
                    Some("publishes a package")
                }
                "docker" | "podman" if sub == Some("push") => Some("publishes an image"),
                "twine" if sub == Some("upload") => Some("publishes a package"),
                _ => None,
            }
        })
}

/// Whether `--approve-tool` names the call, as the prompter matches it.
fn flag_matches(patterns: &[ToolPattern], tool: &str, args: &serde_json::Value) -> bool {
    let mut names = vec![tool];
    if let Some(legacy) = crate::governance::rules::legacy_tool_name(tool) {
        names.push(legacy);
    }
    let content = names
        .iter()
        .find_map(|name| crate::governance::rules::policy_content(name, args));
    patterns.iter().any(|pattern| {
        names
            .iter()
            .any(|name| pattern.matches(name, content.as_deref()))
    })
}

/// What the person typed, without what Zavora added to their message:
/// retrieved documents (the person's request follows the last marker, so a
/// document cannot fake it) and an injected skill's text.
pub fn users_own_words(message: &str) -> &str {
    let message = if message.contains(crate::retrieval::RETRIEVED_CONTEXT_HEADER) {
        message
            .rsplit_once(crate::retrieval::USER_REQUEST_MARKER)
            .map_or(message, |(_, request)| request)
    } else {
        message
    };
    if message.starts_with("[skill:") {
        message
            .rsplit_once("\n[/skill]\n\n")
            .map_or(message, |(_, request)| request)
    } else {
        message
    }
}

/// `review` as the reviewer model may see it: arguments, the policy's reason
/// and the user's messages with secrets redacted; the fingerprint the verdict
/// binds to is the real one.
pub fn redacted_review(review: &ToolReview) -> (ToolReview, Vec<SecretKind>) {
    let mut seen = review.clone();
    let (args, mut kinds) = secrets::redact_json(&review.request.args);
    seen.request.args = args;
    if let Some(reason) = &review.reason {
        let (reason, more) = secrets::redact(reason);
        kinds.extend(more);
        seen.reason = Some(reason);
    }
    seen.context = review
        .context
        .iter()
        .map(|message| {
            let (text, more) = secrets::redact(users_own_words(message).trim());
            kinds.extend(more);
            text
        })
        .filter(|text| !text.is_empty())
        .collect();
    (seen, kinds)
}

/// Token counts of one review's request.
#[derive(Debug, Clone, Copy, Default)]
struct Usage {
    requests: u32,
    input: u64,
    output: u64,
}

/// The reviewer model, counting what one review's request used.
struct MeteredModel {
    inner: Arc<dyn Llm>,
    usage: Arc<Mutex<Usage>>,
}

#[adk_rust::async_trait]
impl Llm for MeteredModel {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        stream: bool,
    ) -> adk_rust::Result<LlmResponseStream> {
        lock(&self.usage).requests += 1;
        let usage = self.usage.clone();
        let responses = self.inner.generate_content(request, stream).await?;
        // Providers report usage once or cumulatively; the largest figure is the request's.
        Ok(Box::pin(responses.inspect(move |response| {
            if let Ok(response) = response
                && let Some(meta) = &response.usage_metadata
            {
                let mut usage = lock(&usage);
                usage.input = usage.input.max(meta.prompt_token_count.max(0) as u64);
                usage.output = usage.output.max(meta.candidates_token_count.max(0) as u64);
            }
        })))
    }

    fn schema_adapter(&self) -> &dyn adk_rust::SchemaAdapter {
        self.inner.schema_adapter()
    }

    fn max_cost_micro_usd(&self, request: &LlmRequest) -> Option<u64> {
        self.inner.max_cost_micro_usd(request)
    }

    fn context_window(&self) -> Option<u64> {
        self.inner.context_window()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Answers ADK-Rust's model reviewer gives when the model's answer is not a
/// usable verdict; they escalate, and count as failures.
const MALFORMED: &[&str] = &[
    "the reviewer's answer was not a verdict",
    "the reviewer's answer was cut short",
    "the reviewer model declined to judge the call",
];

#[adk_rust::async_trait]
impl ToolReviewer for ApprovalReviewer {
    fn reviewer(&self) -> SubjectRef {
        SubjectRef::service(format!("{MODEL_PREFIX}{}", self.model.name()))
    }

    async fn covers(&self, review: &ToolReview) -> bool {
        match self.decides(review).await {
            Ok(_) => true,
            Err(why) => {
                tracing::debug!(tool = %review.request.tool_name, ?why, "left to a person, not the approval reviewer");
                false
            }
        }
    }

    /// Its own timeout escalates first; this is the governed path's backstop.
    fn timeout(&self) -> Duration {
        self.settings.timeout() + Duration::from_secs(5)
    }

    async fn review(&self, review: &ToolReview) -> adk_rust::Result<ReviewVerdict> {
        let scope = &review.scope;
        let tool = review.request.tool_name.clone();
        let started = Instant::now();
        let stopped = settings::stats(&scope.app_name, &scope.user_id, &scope.session_id).stopped;
        let decided = self.decides(review).await;
        let mut usage = Usage::default();
        let mut redacted = Vec::new();
        let (verdict, failure) = match (stopped, decided) {
            (Some(reason), _) => (
                ReviewVerdict::escalate(format!(
                    "it stopped answering in this session after {reason}; you decide every call \
                     now"
                )),
                None,
            ),
            (None, Err(why)) => (
                ReviewVerdict::escalate(format!("the call is outside what it answers ({why:?})")),
                None,
            ),
            (None, Ok((mode, call, kind))) => {
                let (seen, kinds) = redacted_review(review);
                redacted = kinds;
                let counted = Arc::new(Mutex::new(Usage::default()));
                let model: Arc<dyn Llm> = Arc::new(MeteredModel {
                    inner: self.model.clone(),
                    usage: counted.clone(),
                });
                let approver = ModelApprover::new(model)
                    .guidance(self.guidance(mode, call, kind, review))
                    .timeout(self.settings.timeout());
                let outcome =
                    tokio::time::timeout(self.settings.timeout(), approver.review(&seen)).await;
                usage = *lock(&counted);
                match outcome {
                    Ok(Ok(verdict)) => {
                        let malformed = matches!(&verdict, ReviewVerdict::Escalate { rationale } if MALFORMED.contains(&rationale.as_str()));
                        (verdict, malformed.then_some("malformed"))
                    }
                    Ok(Err(error)) => (
                        ReviewVerdict::escalate(format!("its model failed ({})", error.code)),
                        Some("error"),
                    ),
                    Err(_) => (
                        ReviewVerdict::escalate(format!(
                            "it did not answer within {}s",
                            self.settings.timeout().as_secs()
                        )),
                        Some("timeout"),
                    ),
                }
            }
        };
        let verdict = match verdict {
            ReviewVerdict::Deny { rationale } => ReviewVerdict::deny(format!(
                "{rationale} The approval reviewer refused this call: do not try to reach the \
                 same result another way; tell the user what you meant to do and why"
            )),
            other => other,
        };
        let max_denials = self.settings.max_denials();
        let max_row = self.settings.max_consecutive_denials();
        let mut newly_stopped = None;
        let label = self.label.clone();
        let stats = settings::update_stats(
            &scope.app_name,
            &scope.user_id,
            &scope.session_id,
            |stats| {
                stats.reviewed += 1;
                stats.model_calls += usage.requests;
                stats.input_tokens += usage.input;
                stats.output_tokens += usage.output;
                if usage.requests > 0 {
                    stats.model = Some(label);
                }
                match &verdict {
                    ReviewVerdict::Approve { .. } => {
                        stats.approved += 1;
                        stats.consecutive_denials = 0;
                    }
                    ReviewVerdict::Deny { .. } => {
                        stats.denied += 1;
                        stats.consecutive_denials += 1;
                        if stats.stopped.is_none() {
                            let reason = if stats.consecutive_denials >= max_row {
                                Some(format!("{} denials in a row", stats.consecutive_denials))
                            } else if stats.denied >= max_denials {
                                Some(format!("{} denials in this session", stats.denied))
                            } else {
                                None
                            };
                            if let Some(reason) = reason {
                                stats.stopped = Some(reason.clone());
                                newly_stopped = Some(reason);
                            }
                        }
                    }
                    _ => stats.escalated += 1,
                }
                if failure.is_some() {
                    stats.failed += 1;
                }
            },
        );
        let (reason, _) = secrets::redact(verdict.rationale());
        let latency_ms = started.elapsed().as_millis() as u64;
        tracing::info!(
            tool = %tool,
            decision = verdict.label(),
            reason = %reason,
            model = %self.label,
            latency_ms,
            failure = failure.unwrap_or(""),
            "approval reviewer decided a held call"
        );
        self.emit(
            "reviewer.decision",
            json!({
                "tool": tool,
                "decision": verdict.label(),
                "reason": reason,
                "model": self.label,
                "latency_ms": latency_ms,
                "failure": failure,
                "input_tokens": usage.input,
                "output_tokens": usage.output,
                "redacted": secrets::distinct(&redacted)
                    .iter()
                    .map(|kind| kind.as_str())
                    .collect::<Vec<_>>(),
                "session_id": scope.session_id,
            }),
        );
        if let Some(reason) = newly_stopped {
            tracing::warn!(%reason, "the approval reviewer stopped answering for this session");
            self.emit(
                "reviewer.stopped",
                json!({ "reason": reason, "denied": stats.denied, "session_id": scope.session_id }),
            );
        }
        if let ReviewVerdict::Escalate { rationale } = &verdict {
            put_note(&review.fingerprint, &secrets::redact(rationale).0);
        }
        Ok(verdict)
    }
}

/// The reviewer for `harness` when `cfg` turns it on: `model` when given (a
/// test's), else the reviewer route of `cfg` ([`crate::provider::resolve_reviewer_model`]).
/// A route that cannot be resolved (no key for its provider) leaves the
/// reviewer off, with one note on stderr; every call then goes to the person.
pub fn build(
    cfg: &RuntimeConfig,
    harness: &HarnessAgent,
    worker: &str,
    model: Option<Arc<dyn Llm>>,
) -> Option<ApprovalReviewer> {
    if !cfg.reviewer.enabled() {
        return None;
    }
    let (model, label) = match model {
        Some(model) => {
            let label = model.name().to_string();
            (model, label)
        }
        None => match crate::provider::resolve_reviewer_model(cfg) {
            Ok((model, provider, name)) => (
                model,
                format!("{}/{name}", settings::provider_name(provider)),
            ),
            Err(error) => {
                let reason = error.to_string();
                tracing::warn!(%reason, "the approval reviewer is off");
                settings::record_build(format!("off: {reason}"));
                warn_unavailable(&reason);
                TelemetrySink::new(cfg, "approval-reviewer".to_string())
                    .emit("reviewer.unavailable", json!({ "reason": reason }));
                return None;
            }
        },
    };
    settings::record_build(format!(
        "on: {label}; answers {}",
        settings::scope_text(&cfg.reviewer.modes(), &cfg.reviewer.calls())
    ));
    Some(ApprovalReviewer::new(cfg, harness, worker, model, label))
}

fn warn_unavailable(reason: &str) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "note: the approval reviewer is off for this run ({reason}); every call that needs \
             approval goes to you. See docs/APPROVAL_REVIEWER.md."
        );
    });
}

/// Escalation notes for the approval card, newest last, by call fingerprint.
static NOTES: LazyLock<Mutex<VecDeque<(String, String)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

/// Notes kept for cards nobody has shown yet.
const MAX_NOTES: usize = 64;

fn put_note(fingerprint: &str, note: &str) {
    let mut notes = lock(&NOTES);
    notes.retain(|(known, _)| known != fingerprint);
    notes.push_back((fingerprint.to_string(), note.to_string()));
    while notes.len() > MAX_NOTES {
        notes.pop_front();
    }
}

/// Why the reviewer passed the call with `fingerprint` to the person, for a
/// listing, leaving it for the card.
pub fn peek_note(fingerprint: &str) -> Option<String> {
    lock(&NOTES)
        .iter()
        .find(|(known, _)| known == fingerprint)
        .map(|(_, note)| note.clone())
}

/// Why the reviewer passed the call with `fingerprint` to the person, once.
pub fn take_note(fingerprint: &str) -> Option<String> {
    let mut notes = lock(&NOTES);
    let index = notes.iter().position(|(known, _)| known == fingerprint)?;
    notes.remove(index).map(|(_, note)| note)
}
