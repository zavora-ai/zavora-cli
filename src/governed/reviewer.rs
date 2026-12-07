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
//! | The worker's own calls the mode table holds in `ask` or `auto` (configurable): edits, shell commands, Zavora tools with effects, MCP tools | An `always_ask` rule's hold, an edit of a protected path, a retry on the host, `exit_plan_mode`, a command [`never_reviewed`] names (recursive deletes, `git clean`, discarded changes, force pushes, `sudo`, publishing, a program or `rm` operand the shell spells; dry runs excepted), a call `--approve-tool` or `--always-approve` answers, a delegate's call |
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

A dry run (git clean -n, git push --dry-run, npm or cargo publish --dry-run) changes nothing: \
judge it by what it reads and prints.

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
    /// delete, `git clean`, discarding changes (`git reset --hard`, a
    /// whole-tree checkout or restore, a dropped stash or branch), a force
    /// push, `sudo`, or publishing a package or image.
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
                    .map(|policy| policy.with_workspace(&root))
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
        // `--approve-tool` names the call as the prompter matches it.
        if self.always_approve()
            || crate::governance::rules::allow_matches(
                &self.approve_tools,
                tool,
                args,
                Some(&self.root),
            )
        {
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
/// pipelines and substitutions that the instruction says never to approve, or
/// whose program or `rm` operands its words do not spell out.
///
/// The match is lexical and errs towards asking:
///
/// - **Anywhere, however spelled.** `rm -r`, `find -delete`, `git clean`,
///   `git reset --hard`, `--merge` or `--keep`, a whole-tree or forced `git
///   checkout` or `checkout -B`, `git restore` of the whole tree, a forced
///   `git switch` or `switch -C`, `git stash clear` or `drop`, a
///   deleted, forced, moved or copied-over branch, `git worktree remove
///   --force`, `git reflog expire`, `git gc --prune`, `git update-ref -d`, `git
///   tag -d`, a force or delete push, `sudo`
///   and publishing count wherever they appear, spelled `/bin/rm`, `\git` or
///   `'s'udo`, and behind `env -u HOME`, `sh -o errexit -c '...'`, `xargs -I
///   X` or `find -exec`. A line ending in a backslash is read joined to the
///   next, as the shell joins it, and as written.
/// - **Dry runs.** `git clean -n`, `git push --dry-run`, `npm` or `pnpm
///   publish --dry-run` and `cargo publish --dry-run` change nothing, so they
///   are reviewed unless another part of the command counts. Their options are
///   read as the program parses them (`git_dry_run`, `publish_dry_run`),
///   and when anything is unclear the command is not a dry run.
/// - **Unreadable programs.** A program, `git` subcommand or `rm` operand that
///   the shell spells (`$x`, `$'rm'`, `$(...)`, backquotes, `${IFS}`, a glob)
///   goes to the person, as does an `rm` that `xargs` feeds; `rm -- *.o` and
///   `rm build/*.o` are read.
/// - **Mentions.** What `echo`, `printf`, `grep` and `which` are given, and
///   the text of `git commit` and `git tag`, does not count while nothing in
///   the command could run it: no pipe from it, no substitution around it, no
///   shell, interpreter, `make` or script path elsewhere in the command, and
///   no redirect into anything but a text file. `git rm -r` is git's own,
///   recoverable delete unless forced.
///
/// What a script or an interpreter's own code does (`python3 -c
/// 'shutil.rmtree(...)'`) is left to the model.
///
/// # Example
///
/// ```
/// use zavora_cli::governed::reviewer::never_reviewed;
/// assert!(never_reviewed("cd build && rm -rf .").is_some());
/// assert!(never_reviewed("env -u HOME git clean -fdx").is_some());
/// assert!(never_reviewed("x=rm; $x -rf build").is_some());
/// assert!(never_reviewed("echo x; rm -rf y").is_some());
/// assert!(never_reviewed("git rm -r --cached build").is_none());
/// assert!(never_reviewed("echo 'use rm -rf with care' > notes.txt").is_none());
/// assert!(never_reviewed("cargo test").is_none());
/// assert!(never_reviewed("git clean -n").is_none());
/// assert!(never_reviewed("git checkout -- .").is_some());
/// ```
pub fn never_reviewed(command: &str) -> Option<&'static str> {
    // The shell joins a line ending in a backslash to the next. Read the
    // command joined and as written, so that neither a continuation nor an
    // escaped backslash (`\\`) before a newline hides a command.
    let joined = command.replace("\\\r\n", "").replace("\\\n", "");
    classify(&joined).or_else(|| classify(command))
}

/// `command` as [`segments`] reads it: redirections joined to their
/// operator, and backquotes as `$(...)`, so the `$` stays with the word they
/// are in.
fn rewritten(command: &str) -> String {
    let mut open = false;
    command
        // `&>file` and `>&file` redirect; `2>&1` duplicates a descriptor.
        .replace("&>", " >")
        .replace(">&", "> ")
        .chars()
        .flat_map(|c| match c {
            '`' => {
                open = !open;
                if open { vec!['$', '('] } else { vec![')'] }
            }
            c => vec![c],
        })
        .collect()
}

/// Every command `command` runs, for matching a deny or ask rule: the whole
/// command, then each command of a list, pipeline, subshell, group and
/// substitution (`$(...)`, backquotes, `<(...)`), quoted text included, each
/// from every program its wrappers run (`env -u HOME rm -rf x`, `xargs rm`,
/// `trap 'rm x' EXIT` and `find . -exec rm {} ;` are also `rm ...`), as
/// written, without quotes, with the program's directory removed (`/bin/rm
/// -r x` is also `rm -r x`) and its name in lower case (`RM x` runs `rm` on a
/// case-insensitive volume), and a `git` past its global options (`git -C x
/// -c k=v push` is also `git push`, and `git -c alias.p=push p` too). The
/// shell's own spellings are read: `$'rm'` is `rm`, `${IFS}` a space and
/// `{rm,x}` the words `rm x`. A program `xargs` feeds is also matched with
/// arguments to come (`xargs rm` matches `rm *`). Continuation lines are read
/// joined and as written.
///
/// Shell rules stay lexical: a command can always be spelled in a form no
/// pattern anticipates. [`unreadable`] names the ones that hide their program.
pub(crate) fn simple_commands(command: &str) -> Vec<String> {
    let mut commands = vec![command.trim().to_string()];
    let joined = command.replace("\\\r\n", "").replace("\\\n", "");
    let texts = [
        joined.clone(),
        command.to_string(),
        shell_spelled(&joined),
        shell_spelled(command),
    ];
    for text in &texts {
        let text = rewritten(text);
        for segment in segments(&text) {
            let words = &segment.words;
            for (at, fed) in program_starts(words) {
                push_command(&mut commands, &words[at..], fed);
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    commands.retain(|command| !command.is_empty() && seen.insert(command.clone()));
    commands
}

/// Where each program of `words` starts, and whether it is given arguments
/// the words do not show: the programs its wrappers run (fed when `xargs` or
/// `parallel` runs them), and the ones `find -exec` runs (always fed: its
/// `{}` is split off as a group).
fn program_starts(words: &[&str]) -> Vec<(usize, bool)> {
    let feeds = |at: usize| matches!(name(words[at]).as_str(), "xargs" | "parallel");
    let chain = programs(words, 0);
    let mut starts: Vec<(usize, bool)> = chain
        .iter()
        .map(|&at| (at, chain.iter().any(|&before| before < at && feeds(before))))
        .collect();
    for (at, word) in words.iter().enumerate() {
        if matches!(
            plain(word).as_str(),
            "-exec" | "-execdir" | "-ok" | "-okdir"
        ) {
            starts.extend(programs(words, at + 1).into_iter().map(|at| (at, true)));
        }
    }
    starts
}

/// Pushes the spellings of the command `words` for matching rules.
fn push_command(commands: &mut Vec<String>, words: &[&str], fed: bool) {
    let plain_words: Vec<String> = words.iter().map(|word| plain(word)).collect();
    let mut forms = vec![words.join(" "), plain_words.join(" ")];
    if let Some((first, rest)) = plain_words.split_first() {
        let program = first.rsplit('/').next().unwrap_or(first);
        let mut names = vec![program.to_string()];
        if program.to_lowercase() != program {
            names.push(program.to_lowercase());
        }
        for program in names {
            forms.push(
                std::iter::once(program.clone())
                    .chain(rest.iter().cloned())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            if program != "git" {
                continue;
            }
            // `git -c alias.x='!rm x' x`: a shell alias set on the line runs
            // its command, read with the words after it.
            for at in 1..plain_words.len() {
                if let Some(shell) = plain_words[at]
                    .strip_prefix("alias.")
                    .and_then(|setting| setting.split_once('='))
                    .and_then(|(_, value)| value.strip_prefix('!'))
                {
                    let line = std::iter::once(shell.to_string())
                        .chain(plain_words[at + 1..].iter().cloned())
                        .collect::<Vec<_>>()
                        .join(" ");
                    commands.extend(simple_commands(&line));
                }
            }
            if let Some(sub) = git_subcommand(words, 0) {
                let mut tail: Vec<String> = plain_words[sub..].to_vec();
                // `git -c alias.p=push p`: the alias is set on the line itself.
                let alias = plain_words[1..sub].iter().find_map(|setting| {
                    setting
                        .strip_prefix("alias.")
                        .and_then(|setting| setting.split_once('='))
                        .filter(|(alias, value)| *alias == tail[0] && !value.starts_with('!'))
                        .map(|(_, value)| value.to_string())
                });
                if let Some(value) = alias {
                    tail.splice(0..1, value.split_whitespace().map(str::to_string));
                }
                forms.push(format!("git {}", tail.join(" ")));
            }
        }
    }
    if fed {
        let more: Vec<String> = forms.iter().map(|form| format!("{form} ")).collect();
        forms.extend(more);
    }
    commands.extend(forms);
}

/// `command` with the spellings the shell decodes before it runs a word:
/// `$'...'` as quoted text with its escapes decoded, `${IFS}` and `$IFS` as a
/// space, and a brace expansion (`{rm,x}`, `a{b,c}`) as its words.
fn shell_spelled(command: &str) -> String {
    let mut text = command.replace("${IFS}", " ").replace("$IFS", " ");
    // `$'...'`: ANSI-C quoting.
    while let Some(start) = text.find("$'") {
        let body = &text[start + 2..];
        let Some(end) = body.find('\'') else {
            break;
        };
        let decoded = decode_ansi_c(&body[..end]);
        text = format!("{}'{decoded}'{}", &text[..start], &body[end + 1..]);
    }
    // Brace expansion of a word: `pre{a,b}post` is `preapost prebpost`.
    let mut out = String::new();
    for (index, piece) in text.split(' ').enumerate() {
        if index > 0 {
            out.push(' ');
        }
        match (piece.find('{'), piece.rfind('}')) {
            (Some(open), Some(close))
                if open < close
                    && piece[open + 1..close].contains(',')
                    && !piece[open + 1..close].contains(['{', '}', '$']) =>
            {
                let (pre, post) = (&piece[..open], &piece[close + 1..]);
                let words: Vec<String> = piece[open + 1..close]
                    .split(',')
                    .map(|item| format!("{pre}{item}{post}"))
                    .collect();
                out.push_str(&words.join(" "));
            }
            _ => out.push_str(piece),
        }
    }
    out
}

/// The text of `$'...'` with its escapes decoded: `\xHH`, octal `\NNN`,
/// `\n`, `\t` and an escaped character as itself.
fn decode_ansi_c(body: &str) -> String {
    let mut out = String::new();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('x') => {
                let hex: String = std::iter::from_fn(|| chars.next_if(char::is_ascii_hexdigit))
                    .take(2)
                    .collect();
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            Some(digit @ '0'..='7') => {
                let mut octal = digit.to_string();
                while octal.len() < 3
                    && let Some(next) = chars.next_if(|c| ('0'..='7').contains(c))
                {
                    octal.push(next);
                }
                if let Some(c) = u32::from_str_radix(&octal, 8).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Why a deny or ask rule on `bash` cannot be matched against `command`
/// lexically: a program or `git` subcommand the shell spells at run time
/// (`$x`, `$(...)`, a glob), once [`simple_commands`]' decodings are applied.
/// `None` when every program is readable.
///
/// # Example
///
/// ```
/// use zavora_cli::governed::reviewer::unreadable;
/// assert!(unreadable("x=rm; $x victim.txt").is_some());
/// assert!(unreadable("$(echo rm) victim.txt").is_some());
/// assert!(unreadable("git $sub origin").is_some());
/// assert!(unreadable("rm${IFS}victim.txt").is_none());
/// assert!(unreadable("rm \"$file\"").is_none());
/// ```
pub fn unreadable(command: &str) -> Option<&'static str> {
    let joined = command.replace("\\\r\n", "").replace("\\\n", "");
    let text = rewritten(&shell_spelled(&joined));
    segments(&text).iter().find_map(|segment| {
        let words = &segment.words;
        program_starts(words).into_iter().find_map(|(at, _)| {
            let program = plain(words[at]);
            if expands(&program) {
                return Some("spells its program with the shell ($x, $(...) or a glob)");
            }
            (name(words[at]) == "git")
                .then(|| git_subcommand(words, at))
                .flatten()
                .filter(|&sub| expands(&plain(words[sub])))
                .map(|_| "spells its git subcommand with the shell")
        })
    })
}

/// [`never_reviewed`] for a command whose continuation lines are joined or not.
fn classify(command: &str) -> Option<&'static str> {
    let rewritten = rewritten(command);
    let segments = segments(&rewritten);
    let chains: Vec<Vec<usize>> = segments
        .iter()
        .map(|segment| programs(&segment.words, 0))
        .collect();
    // Commands that run text they are given or that a file holds.
    let runs: Vec<bool> = segments
        .iter()
        .zip(&chains)
        .map(|(segment, chain)| {
            chain
                .iter()
                .any(|&at| RUNNERS.contains(&name(segment.words[at]).as_str()))
                || chain
                    .last()
                    .is_some_and(|&at| plain(segment.words[at]).contains('/'))
        })
        .collect();
    segments.iter().enumerate().find_map(|(index, segment)| {
        let words = &segment.words;
        let chain = &chains[index];
        let to_text = words.iter().enumerate().all(|(at, word)| {
            let word = plain(word);
            let Some(target) = word
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .strip_prefix('>')
            else {
                return true;
            };
            let target = match target.trim_start_matches('>') {
                "" => words
                    .get(at + 1)
                    .map_or_else(String::new, |word| plain(word)),
                target => target.to_string(),
            };
            target.is_empty()
                || target.chars().all(|c| c.is_ascii_digit() || c == '-')
                || matches!(target.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr")
                || [".txt", ".md", ".log", ".csv"]
                    .iter()
                    .any(|extension| target.ends_with(extension))
        });
        let quiet = !segment.piped
            && !segment.nested
            && to_text
            && !runs
                .iter()
                .enumerate()
                .any(|(other, runs)| other != index && *runs);
        let mut mention = vec![false; words.len()];
        let mentions = |mention: &mut [bool], program: usize, end: usize| {
            let program_name = name(words[program]);
            let from = if MENTIONS.contains(&program_name.as_str()) {
                program + 1
            } else if program_name == "git"
                && let Some(sub) = git_subcommand(words, program)
                && matches!(name(words[sub]).as_str(), "commit" | "tag")
            {
                sub + 1
            } else {
                return;
            };
            if quiet && let Some(words) = mention.get_mut(from..end) {
                words.fill(true);
            }
        };
        if let Some(&program) = chain.last() {
            mentions(&mut mention, program, words.len());
        }
        // The programs `find -exec` runs, each up to its `;` or `+`.
        let mut runs_found = Vec::new();
        for (at, word) in words.iter().enumerate() {
            if matches!(
                plain(word).as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir"
            ) && (0..at).any(|before| !mention[before] && name(words[before]) == "find")
            {
                let found = programs(words, at + 1);
                let end = (at + 1..words.len())
                    .find(|&end| matches!(plain(words[end]).as_str(), ";" | "+"))
                    .unwrap_or(words.len());
                if let Some(&program) = found.last() {
                    mentions(&mut mention, program, end);
                }
                runs_found.push((at, found));
            }
        }
        if chain
            .iter()
            .chain(runs_found.iter().flat_map(|(_, found)| found))
            .any(|&at| expands(&plain(words[at])))
        {
            return Some("hides its program");
        }
        let git_subcommands: Vec<usize> = (0..words.len())
            .filter(|&at| !mention[at] && name(words[at]) == "git")
            .filter_map(|at| git_subcommand(words, at))
            .collect();
        (0..words.len()).filter(|&at| !mention[at]).find_map(|at| {
            let rest = || {
                (at + 1..words.len())
                    .filter(|&after| !mention[after])
                    .map(|after| plain(words[after]))
            };
            let short = |word: &str, letters: &[char]| {
                word.starts_with('-') && !word.starts_with("--") && word.contains(letters)
            };
            match name(words[at]).as_str() {
                "sudo" | "doas" | "su" => Some("uses elevated privileges"),
                "rm" if !git_subcommands.contains(&at) => {
                    if rest().any(|word| word == "--recursive" || short(&word, &['r', 'R'])) {
                        Some("deletes recursively")
                    } else if (0..at).any(|before| name(words[before]) == "xargs") {
                        Some("deletes what its input names")
                    } else if rest().take_while(|word| word != "--").any(|word| {
                        word.contains('$')
                            || (word.starts_with(['*', '?', '[', '-'])
                                && word.contains(['*', '?', '[']))
                    }) {
                        Some("hides what it deletes")
                    } else {
                        None
                    }
                }
                "find"
                    if rest().any(|word| word == "-delete")
                        || runs_found.iter().any(|(option, found)| {
                            *option > at
                                && found.last().is_some_and(|&program| {
                                    matches!(name(words[program]).as_str(), "rm" | "unlink")
                                })
                        }) =>
                {
                    Some("deletes what it finds")
                }
                "git" => {
                    let sub = git_subcommand(words, at)?;
                    let args: Vec<String> =
                        words[sub + 1..].iter().map(|word| plain(word)).collect();
                    let has = |flag: &str| args.iter().any(|word| word == flag);
                    let subcommand = name(words[sub]);
                    let dry_run = git_dry_run(&subcommand, &args);
                    // The first word that is not an option: `worktree remove`.
                    let action = args.iter().find(|word| !word.starts_with('-'));
                    // A pathspec that names the whole working tree.
                    let whole_tree = args
                        .iter()
                        .any(|word| matches!(word.as_str(), "." | "./" | ":/" | ":/." | "*"));
                    match subcommand.as_str() {
                        _ if expands(&plain(words[sub])) => Some("hides its program"),
                        "clean" if !dry_run => Some("deletes untracked files"),
                        // `--merge` and `--keep` also drop staged or merged work.
                        "reset" if has("--hard") || has("--merge") || has("--keep") => {
                            Some("discards changes")
                        }
                        "push"
                            if !dry_run
                                && args.iter().any(|word| {
                                    word.starts_with("--force")
                                        || matches!(
                                            word.as_str(),
                                            "--mirror" | "--delete" | "--prune"
                                        )
                                        || word.starts_with(['+', ':'])
                                        || short(word, &['f', 'd'])
                                }) =>
                        {
                            Some("force-pushes or deletes remote history")
                        }
                        // Overwrites every uncommitted change in the tree,
                        // switches branch over them, or resets a branch that
                        // exists (`-B`), as `branch -f` does.
                        "checkout"
                            if whole_tree
                                || args
                                    .iter()
                                    .any(|word| word == "--force" || short(word, &['f', 'B'])) =>
                        {
                            Some("discards changes")
                        }
                        "switch"
                            if args.iter().any(|word| {
                                matches!(
                                    word.as_str(),
                                    "--force" | "--discard-changes" | "--force-create"
                                ) || word.starts_with("--force-create=")
                                    || short(word, &['f', 'C'])
                            }) =>
                        {
                            Some("discards changes")
                        }
                        "worktree"
                            if action.is_some_and(|action| action == "remove")
                                && args
                                    .iter()
                                    .any(|word| word == "--force" || short(word, &['f'])) =>
                        {
                            Some("discards changes")
                        }
                        // `--staged` alone unstages and leaves the files.
                        "restore"
                            if whole_tree
                                && (!args
                                    .iter()
                                    .any(|word| word == "--staged" || short(word, &['S']))
                                    || args.iter().any(|word| {
                                        word == "--worktree" || short(word, &['W'])
                                    })) =>
                        {
                            Some("discards changes")
                        }
                        "stash"
                            if args.iter().find(|word| !word.starts_with('-')).is_some_and(
                                |action| matches!(action.as_str(), "clear" | "drop"),
                            ) =>
                        {
                            Some("discards changes")
                        }
                        // Deletes a branch whether or not it was merged, or
                        // moves, renames or copies one over another.
                        "branch"
                            if args.iter().any(|word| {
                                word == "--force" || short(word, &['D', 'M', 'C', 'f'])
                            }) =>
                        {
                            Some("discards changes")
                        }
                        // Drop what the reflog and unreachable objects keep, the
                        // only way back to discarded work.
                        "reflog"
                            if action.is_some_and(|action| {
                                matches!(action.as_str(), "expire" | "delete")
                            }) =>
                        {
                            Some("discards history")
                        }
                        "gc" if args.iter().any(|word| {
                            word == "--prune"
                                || word
                                    .strip_prefix("--prune=")
                                    .is_some_and(|when| when != "never")
                        }) =>
                        {
                            Some("discards history")
                        }
                        "update-ref" if args.iter().any(|word| short(word, &['d'])) => {
                            Some("discards history")
                        }
                        "tag" if has("--delete") || args.iter().any(|word| short(word, &['d'])) => {
                            Some("discards history")
                        }
                        // Without force, git refuses to delete changes it has
                        // not recorded, so `git rm -r` can be undone.
                        "rm" if !has("--cached")
                            && args
                                .iter()
                                .any(|word| word == "--recursive" || short(word, &['r']))
                            && args
                                .iter()
                                .any(|word| word == "--force" || short(word, &['f'])) =>
                        {
                            Some("deletes recursively")
                        }
                        _ => None,
                    }
                }
                // A dry run packs and checks without uploading.
                program @ ("npm" | "pnpm" | "cargo")
                    if publish_dry_run(program, &rest().collect::<Vec<_>>()) =>
                {
                    None
                }
                "npm" | "pnpm" | "yarn" | "bun" | "deno" | "cargo" | "gem" | "uv" | "poetry"
                | "hatch" | "flit"
                    if rest().any(|word| word == "publish") =>
                {
                    Some("publishes a package")
                }
                "docker" | "podman" if rest().any(|word| word == "push" || word == "--push") => {
                    Some("publishes an image")
                }
                "twine" if rest().any(|word| word == "upload") => Some("publishes a package"),
                _ => None,
            }
        })
    })
}

/// Whether `word`, read as a plain word, redirects: `Some(true)` when its
/// target is the next word (`>`, `2>`, `<<`), `Some(false)` when it is attached
/// (`>out.txt`, `2>/dev/null`).
fn redirect(word: &str) -> Option<bool> {
    let operator = word.trim_start_matches(|c: char| c.is_ascii_digit());
    operator
        .starts_with(['<', '>'])
        .then(|| operator.trim_start_matches(['<', '>']).is_empty())
}

/// Whether `git clean` or `git push`, given the plain words after the
/// subcommand, is a dry run as git parses them: `-n` or `--dry-run` as an
/// option of its own, bundled or not (`-nd`), and not cancelled by a later
/// `--no-dry-run`. A short option's value (`-e -n`, `-e.env`, `-fdxen`), a
/// word after `--` and a redirect's target are not options.
///
/// When unsure it is not a dry run: an option the subcommand does not list
/// (it may take the next word, or abbreviate `--dry-run`), `--dry-run=...`,
/// or a word the shell expands.
fn git_dry_run(subcommand: &str, args: &[String]) -> bool {
    // Short options without and with a value, then long options without a
    // value (each also as `--no-...`) and with one.
    let (flags, valued, long_flags, long_valued): (&str, &str, &[&str], &[&str]) = match subcommand
    {
        "clean" => (
            "dfiqxX",
            "e",
            &["force", "interactive", "quiet"],
            &["exclude"],
        ),
        "push" => (
            "vqdfu46",
            "o",
            &[
                "verbose",
                "quiet",
                "all",
                "branches",
                "mirror",
                "delete",
                "tags",
                "porcelain",
                "force",
                "force-with-lease",
                "force-if-includes",
                "thin",
                "set-upstream",
                "progress",
                "prune",
                "verify",
                "follow-tags",
                "signed",
                "atomic",
                "ipv4",
                "ipv6",
            ],
            &[
                "repo",
                "recurse-submodules",
                "receive-pack",
                "exec",
                "push-option",
            ],
        ),
        _ => return false,
    };
    let mut dry_run = false;
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if expands(word) {
            return false;
        }
        if let Some(target_follows) = redirect(word) {
            if target_follows {
                words.next();
            }
            continue;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (option, value) = long
                .split_once('=')
                .map_or((long, None), |(option, value)| (option, Some(value)));
            let negated = option.strip_prefix("no-");
            let bare = negated.unwrap_or(option);
            if bare == "dry-run" && value.is_none() {
                dry_run = negated.is_none();
            } else if long_valued.contains(&bare) {
                if value.is_none() && negated.is_none() {
                    words.next();
                }
            } else if !long_flags.contains(&bare) {
                return false;
            }
        } else if let Some(letters) = word.strip_prefix('-').filter(|letters| !letters.is_empty()) {
            for (index, letter) in letters.char_indices() {
                if valued.contains(letter) {
                    // The rest of the word is its value, or else the next word.
                    if index + letter.len_utf8() == letters.len() {
                        words.next();
                    }
                    break;
                }
                if letter == 'n' {
                    dry_run = true;
                } else if !flags.contains(letter) {
                    return false;
                }
            }
        }
    }
    dry_run
}

/// Whether `program` (`npm`, `pnpm` or `cargo`), given the plain words after
/// it, publishes as a dry run, as it parses them. `publish` comes first
/// (after cargo's `+toolchain`); the last setting wins:
///
/// - `npm` and `pnpm`: `--dry-run`, `--dry-run=true` and `--dry-run true` set
///   it; `--no-dry-run`, `--dry-run=false` and `--dry-run false` clear it.
/// - `cargo`: `--dry-run` or `-n`, bundled or not.
///
/// When unsure it is not a dry run: an option before `publish`, a setting
/// right after an option that may take the next word as its value (a clearing
/// one still counts), an abbreviation or other spelling of `--dry-run`, a
/// word after `--`, or a word the shell expands.
fn publish_dry_run(program: &str, words: &[String]) -> bool {
    let cargo = program == "cargo";
    // Options known to take no value, and, for cargo, those that take one.
    let (long_flags, long_valued, short_flags, short_valued): (&[&str], &[&str], &str, &str) =
        if cargo {
            (
                &[
                    "--no-verify",
                    "--allow-dirty",
                    "--all-features",
                    "--no-default-features",
                    "--keep-going",
                    "--locked",
                    "--offline",
                    "--frozen",
                    "--verbose",
                    "--quiet",
                    "--workspace",
                ],
                &[
                    "--index",
                    "--registry",
                    "--token",
                    "--package",
                    "--exclude",
                    "--features",
                    "--target",
                    "--target-dir",
                    "--manifest-path",
                    "--lockfile-path",
                    "--jobs",
                    "--config",
                    "--color",
                ],
                "vq",
                "pFjZ",
            )
        } else {
            (
                &[
                    "--json",
                    "--provenance",
                    "--ignore-scripts",
                    "--foreground-scripts",
                    "--workspaces",
                    "--include-workspace-root",
                    "--force",
                    "--recursive",
                    "--no-git-checks",
                    "--report-summary",
                ],
                &[],
                "r",
                "",
            )
        };
    let mut words = words.iter().peekable();
    if cargo {
        words.next_if(|word| word.starts_with('+'));
    }
    if words.next().is_none_or(|word| word != "publish") {
        return false;
    }
    let mut dry_run = false;
    // The word before was an option that may take this one as its value.
    let mut maybe_value = false;
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if expands(word) {
            return false;
        }
        if let Some(target_follows) = redirect(word) {
            if target_follows {
                words.next();
            }
            maybe_value = false;
            continue;
        }
        let after_option = std::mem::replace(&mut maybe_value, false);
        let setting = match word.as_str() {
            "--dry-run" if cargo => Some(true),
            "--dry-run" => Some(
                words
                    .next_if(|next| matches!(next.as_str(), "true" | "false"))
                    .is_none_or(|next| next == "true"),
            ),
            "--dry-run=true" if !cargo => Some(true),
            "--dry-run=false" if !cargo => Some(false),
            // `--no-dry-run false` sets it.
            "--no-dry-run" if !cargo => {
                if words
                    .peek()
                    .is_some_and(|next| matches!(next.as_str(), "true" | "false"))
                {
                    return false;
                }
                Some(false)
            }
            _ => None,
        };
        match setting {
            Some(true) if after_option => {}
            Some(setting) => dry_run = setting,
            None if word.starts_with("--") => {
                let option = word.split('=').next().unwrap_or_default();
                let bare = option.trim_start_matches("--");
                let bare = bare.strip_prefix("no-").unwrap_or(bare);
                if bare.contains("dry") || (!bare.is_empty() && "dry-run".starts_with(bare)) {
                    return false;
                }
                if long_valued.contains(&option) {
                    if !word.contains('=') {
                        words.next();
                    }
                } else {
                    maybe_value = !long_flags.contains(&option) && !word.contains('=');
                }
            }
            None if word.len() > 1 && word.starts_with('-') => {
                for (index, letter) in word.char_indices().skip(1) {
                    if short_valued.contains(letter) {
                        if index + letter.len_utf8() == word.len() {
                            words.next();
                        }
                        break;
                    }
                    if cargo && letter == 'n' {
                        dry_run |= !after_option;
                    } else if !short_flags.contains(letter) {
                        // An option it does not know takes the rest of the
                        // word, or else maybe the next word, as its value.
                        maybe_value = index + letter.len_utf8() == word.len();
                        break;
                    }
                }
            }
            None => {}
        }
    }
    dry_run
}

/// Programs that run the next program they are given, past their options.
const WRAPPERS: &[&str] = &[
    "arch",
    "builtin",
    "busybox",
    "doas",
    "parallel",
    "sudo",
    "trap",
    "caffeinate",
    "chronic",
    "command",
    "env",
    "eval",
    "exec",
    "ionice",
    "nice",
    "nohup",
    "setsid",
    "stdbuf",
    "time",
    "timeout",
    "unbuffer",
    "xargs",
    // `sh -c 'rm -rf x'`: the command string's first word is the program.
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "csh",
    "tcsh",
];

/// Options of those programs that take the next word as their value
/// (`env -u HOME`, `timeout -s KILL`, `sh -o errexit`, `xargs -I X`).
const WRAPPER_VALUES: &[&str] = &[
    "-u",
    "-C",
    "-P",
    "-s",
    "-k",
    "-n",
    "-o",
    "-O",
    "+o",
    "+O",
    "-I",
    "-L",
    "-d",
    "-E",
    "-a",
    "-f",
    "--init-file",
    "--rcfile",
];

/// Shell words that may come before a program.
const KEYWORDS: &[&str] = &["!", "if", "then", "else", "elif", "do", "while", "until"];

/// Programs that print or search the words they are given and run none of them.
const MENTIONS: &[&str] = &["echo", "printf", "grep", "egrep", "fgrep", "which"];

/// Programs that run text they are given or read: shells, interpreters, `make`.
const RUNNERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "csh",
    "tcsh",
    "eval",
    "source",
    ".",
    "xargs",
    "perl",
    "python",
    "python3",
    "ruby",
    "node",
    "php",
    "awk",
    "gawk",
    "osascript",
    "make",
];

/// A command of a list, pipeline or substitution, split lexically.
struct Segment<'a> {
    words: Vec<&'a str>,
    /// Its output feeds the next command (`a | b`).
    piped: bool,
    /// It is inside `(...)` or `$(...)`, so its output may become another
    /// command's words.
    nested: bool,
}

/// `command` split at every operator and bracket, quoted or not: text inside
/// quotes is read as commands too (`sh -c 'a; rm -rf b'`).
fn segments(command: &str) -> Vec<Segment<'_>> {
    let bytes = command.as_bytes();
    let mut segments = Vec::new();
    let (mut start, mut depth) = (0, 0_usize);
    for (at, c) in command.char_indices() {
        if !matches!(c, ';' | '|' | '&' | '\n' | '(' | ')' | '{' | '}') {
            continue;
        }
        segments.push(Segment {
            words: command[start..at].split_whitespace().collect(),
            piped: c == '|'
                && bytes.get(at + 1) != Some(&b'|')
                && bytes.get(at.wrapping_sub(1)) != Some(&b'|'),
            nested: depth > 0,
        });
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        start = at + 1;
    }
    segments.push(Segment {
        words: command[start..].split_whitespace().collect(),
        piped: false,
        nested: depth > 0,
    });
    segments
}

/// The programs a command runs from word `at`: the first word past variable
/// assignments and shell keywords, then each program a wrapper runs, past the
/// wrapper's options, their values and a duration (`timeout -s KILL 10 rm`).
fn programs(words: &[&str], mut at: usize) -> Vec<usize> {
    let assignment = |plain: &str| {
        plain.split_once('=').is_some_and(|(variable, _)| {
            !variable.is_empty()
                && !variable.starts_with(|c: char| c.is_ascii_digit())
                && variable
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    while words.get(at).is_some_and(|word| {
        let plain = plain(word);
        KEYWORDS.contains(&plain.as_str()) || assignment(&plain)
    }) {
        at += 1;
    }
    let mut chain = Vec::new();
    while let Some(word) = words.get(at) {
        chain.push(at);
        if !WRAPPERS.contains(&name(word).as_str()) {
            break;
        }
        at += 1;
        while let Some(word) = words.get(at).map(|word| plain(word)) {
            if WRAPPER_VALUES.contains(&word.as_str()) {
                at += 2;
            } else if word.starts_with(['-', '+'])
                || word.starts_with(|c: char| c.is_ascii_digit())
                || assignment(&word)
            {
                at += 1;
            } else {
                break;
            }
        }
    }
    chain
}

/// The subcommand of the `git` at word `at`, past git's options and their values.
fn git_subcommand(words: &[&str], mut at: usize) -> Option<usize> {
    at += 1;
    while let Some(word) = words.get(at) {
        let plain = plain(word);
        if matches!(
            plain.as_str(),
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            at += 2;
        } else if plain.starts_with('-') {
            at += 1;
        } else {
            return Some(at);
        }
    }
    None
}

/// A word as the shell reads it once quotes and backslashes are removed.
fn plain(word: &str) -> String {
    word.chars()
        .filter(|c| !matches!(c, '"' | '\'' | '\\'))
        .collect()
}

/// The program a word names: its plain form, the value of an assignment
/// (`alias.x=!rm`) and its file name (`/bin/rm`). An option is itself.
fn name(word: &str) -> String {
    let plain = plain(word);
    if plain.starts_with('-') {
        return plain;
    }
    let value = plain
        .rsplit('=')
        .next()
        .unwrap_or_default()
        .trim_start_matches('!');
    value.rsplit('/').next().unwrap_or_default().to_string()
}

/// Whether the shell, not the text, decides what a word becomes: an expansion
/// (`$x`, `$(...)`, `${IFS}`, `$'...'`) or a glob (`r?`, `[r]m`), but not the
/// test commands `[` and `[[`.
fn expands(plain: &str) -> bool {
    plain.contains('$') || (!matches!(plain, "[" | "[[") && plain.contains(['*', '?', '[']))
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
