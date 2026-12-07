//! Held calls: a run with nobody to ask parks a call that needs approval
//! instead of refusing it.
//!
//! | Surface | Holds when | Decide | Continue |
//! |---|---|---|---|
//! | `zavora-cli ask` | Always, unless `--always-approve` | `zavora-cli approvals approve N` or `deny N` | `zavora-cli approvals resume` |
//! | `server serve` | Always | `POST /v1/approvals/{id}/approve` or `/deny` | `POST /v1/sessions/{id}/resume` |
//! | `mcp serve` | The client cannot answer an elicitation | `zavora-cli approvals approve N --session-id S` | The client calls the tool again |
//! | Background agent (`agents spawn`) | Always, unless `--always-approve` | `zavora-cli approvals approve N --run RUN`, or `/runs decide RUN` | `zavora-cli agents resume RUN`; the Workspace resumes it once every call is decided |
//!
//! Each run decides for itself: [`hold_calls`] marks its run config, and the
//! governed worker reads the mark when the run starts ([`holds`]). Held calls
//! and decisions are kept in `~/.zavora/approvals.db`, keyed by project, app,
//! user and session, so a second process can decide and a third resume. A
//! decision binds to the call's fingerprint (agent, tool, publisher and exact
//! arguments): approving `rm -rf build` never approves `rm -rf /`, and a
//! decision recorded in one session never answers a call of another.
//!
//! The project is the canonical root of the working directory (its git root,
//! or the directory itself; [`RuntimeConfig::project_root`]). Every project's
//! first session is `default-session`, so without it a call held in one project
//! would be listed, decided and waited on in every other. The approval table
//! belongs to ADK-Rust (`adk-session`), so the project goes into the key rather
//! than a column: [`ProjectApprovals`] narrows the application name of every
//! scope it is given to the project, for Zavora's listings and decisions and
//! for the governed tool path alike, and nothing reaches a call through another
//! project's key. A call held before the project was part of the key is never
//! listed or decided; resuming its run in its project holds the call again.
//! What a session read ([`read_records`]) is kept per project the same way.
//!
//! Listings show a call's arguments and fingerprint with secrets redacted
//! (`[REDACTED:<kind>]`) and name the kinds under `redacted`; the decision
//! still binds to the exact arguments, so a listed call is named by its `id`.
//! A call the approval reviewer passed on carries its reason under `reviewer`
//! in the listing of the process that held it.
//!
//! Resuming continues the session's history, where the held call is. With
//! `--session-backend sqlite` the history is in the configured database. With
//! the default `memory` backend it would end with the process, so a session
//! that holds calls is copied to `~/.zavora/held-sessions/<project>.db` when
//! the run stops ([`keep_session`]) and brought back by the next run of it
//! ([`restore_session`]); the copy is dropped once no call is held, and the
//! file once it keeps no session.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use adk_rust::{ApprovalScope, ApprovalStore, PendingApproval, RunConfig, ToolApproval};
use adk_session::SessionService;
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::cli::SessionBackend;
use crate::config::RuntimeConfig;
use crate::guardrail::secrets::{self, SecretKind};

/// The error text a held run ends with; mapped to exit code 20.
pub const HELD_MESSAGE: &str = "held for approval";

/// The run-config entry that makes a run hold calls rather than ask anyone.
///
/// It travels in `RunConfig::request_metadata`, which only the process that
/// starts the run sets: a model, a tool or a remote caller cannot add or
/// remove it. A run without it asks the surface's prompter, which refuses when
/// nobody can answer, so losing the mark never runs a call.
pub const HOLD_KEY: &str = "zavora.hold_calls";

static STORE: OnceLock<Arc<dyn ApprovalStore>> = OnceLock::new();

/// `~/.zavora`, where held calls and the sessions that hold them are kept.
fn zavora_home() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".zavora")
}

/// Where held calls are kept.
fn database_url() -> String {
    let dir = zavora_home();
    let _ = std::fs::create_dir_all(&dir);
    format!("sqlite://{}?mode=rwc", dir.join("approvals.db").display())
}

/// Opens the persistent approval store once per process.
///
/// # Errors
///
/// Returns an error when the database cannot be opened or migrated.
pub async fn init() -> Result<Arc<dyn ApprovalStore>> {
    if let Some(store) = STORE.get() {
        return Ok(store.clone());
    }
    let store = adk_session::SqliteApprovalStore::new(&database_url())
        .await
        .map_err(|error| anyhow!("failed to open the approval store: {error}"))?;
    store
        .migrate()
        .await
        .map_err(|error| anyhow!("failed to prepare the approval store: {error}"))?;
    let store: Arc<dyn ApprovalStore> = Arc::new(store);
    Ok(STORE.get_or_init(|| store).clone())
}

/// The persistent store as `project_root`'s project sees it, when this
/// process opened it.
pub fn store_for(project_root: &Path) -> Option<Arc<dyn ApprovalStore>> {
    STORE.get().map(|inner| {
        Arc::new(ProjectApprovals::new(inner.clone(), project_root)) as Arc<dyn ApprovalStore>
    })
}

/// The persistent store as `cfg`'s project sees it, opened when needed.
async fn scoped_store(cfg: &RuntimeConfig) -> Result<ProjectApprovals> {
    Ok(ProjectApprovals::new(init().await?, &cfg.project_root))
}

/// The key a project's held calls and read records are kept under: the
/// SHA-256 of its canonical root, in hex.
///
/// # Example
///
/// ```
/// use std::path::Path;
/// use zavora_cli::governed::held::project_key;
///
/// assert_eq!(project_key(Path::new("/work/a")), project_key(Path::new("/work/a")));
/// assert_ne!(project_key(Path::new("/work/a")), project_key(Path::new("/work/b")));
/// assert_eq!(project_key(Path::new("/work/a")).len(), 64);
/// ```
pub fn project_key(project_root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(project_root.as_os_str().as_encoded_bytes());
    format!("{:x}", hasher.finalize())
}

/// The application name `app`'s records in `project_root`'s project are kept
/// under.
fn project_app(app: &str, project_root: &Path) -> String {
    format!("{app}#project:{}", project_key(project_root))
}

/// An approval store narrowed to one project: each scope's application name
/// becomes [`project_app`]'s, so a call held in one project is never listed,
/// decided or taken in another, whatever the session id. Requests and
/// delegations, which no held call uses, pass through unchanged.
#[derive(Debug)]
pub struct ProjectApprovals {
    inner: Arc<dyn ApprovalStore>,
    project_root: PathBuf,
}

impl ProjectApprovals {
    /// `inner`, as `project_root`'s project sees it.
    pub fn new(inner: Arc<dyn ApprovalStore>, project_root: &Path) -> Self {
        Self {
            inner,
            project_root: project_root.to_path_buf(),
        }
    }

    fn narrow(&self, scope: &ApprovalScope) -> ApprovalScope {
        ApprovalScope::new(
            project_app(&scope.app_name, &self.project_root),
            scope.user_id.clone(),
            scope.session_id.clone(),
        )
    }
}

#[async_trait::async_trait]
impl ApprovalStore for ProjectApprovals {
    async fn record_pending(
        &self,
        scope: &ApprovalScope,
        request: &adk_rust::ToolConfirmationRequest,
    ) -> adk_rust::Result<()> {
        self.inner
            .record_pending(&self.narrow(scope), request)
            .await
    }

    async fn pending(&self, scope: &ApprovalScope) -> adk_rust::Result<Vec<PendingApproval>> {
        self.inner.pending(&self.narrow(scope)).await
    }

    async fn decide(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
        approval: ToolApproval,
    ) -> adk_rust::Result<()> {
        self.inner
            .decide(&self.narrow(scope), fingerprint, approval)
            .await
    }

    async fn take_decision(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<Option<adk_rust::ToolConfirmationDecision>> {
        self.inner
            .take_decision(&self.narrow(scope), fingerprint)
            .await
    }

    async fn has_decision(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<bool> {
        self.inner
            .has_decision(&self.narrow(scope), fingerprint)
            .await
    }

    async fn record_pending_keyed(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
        request: &adk_rust::ToolConfirmationRequest,
    ) -> adk_rust::Result<()> {
        self.inner
            .record_pending_keyed(&self.narrow(scope), fingerprint, request)
            .await
    }

    async fn take_approval(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<Option<ToolApproval>> {
        self.inner
            .take_approval(&self.narrow(scope), fingerprint)
            .await
    }

    async fn create_request(
        &self,
        request: &adk_rust::ApprovalRequest,
    ) -> adk_rust::Result<adk_rust::ApprovalRequest> {
        self.inner.create_request(request).await
    }

    async fn get_request(&self, id: &str) -> adk_rust::Result<Option<adk_rust::ApprovalRequest>> {
        self.inner.get_request(id).await
    }

    async fn replace_request(
        &self,
        request: &adk_rust::ApprovalRequest,
        expected_version: u64,
    ) -> adk_rust::Result<bool> {
        self.inner.replace_request(request, expected_version).await
    }

    async fn list_requests(
        &self,
        query: &adk_rust::ApprovalRequestQuery,
    ) -> adk_rust::Result<Vec<adk_rust::ApprovalRequest>> {
        self.inner.list_requests(query).await
    }

    async fn put_delegation(
        &self,
        delegation: &adk_rust::ApprovalDelegation,
    ) -> adk_rust::Result<()> {
        self.inner.put_delegation(delegation).await
    }

    async fn delegations_to(
        &self,
        to: &adk_rust::SubjectRef,
    ) -> adk_rust::Result<Vec<adk_rust::ApprovalDelegation>> {
        self.inner.delegations_to(to).await
    }

    async fn delete_delegation(&self, id: &str) -> adk_rust::Result<bool> {
        self.inner.delete_delegation(id).await
    }
}

/// How many calls `cfg`'s session holds under the key used before the
/// project was part of it: no project lists, decides or waits on them.
pub async fn unscoped_pending(cfg: &RuntimeConfig) -> usize {
    match init().await {
        Ok(store) => store
            .pending(&scope(cfg))
            .await
            .map_or(0, |pending| pending.len()),
        Err(_) => 0,
    }
}

/// A read ledger narrowed to one project, as [`ProjectApprovals`] narrows the
/// approval store: files are recorded by their path in the workspace, so a
/// read in one project must not license an edit of the same path in another.
struct ProjectReads {
    inner: Arc<adk_harness::SqliteReadRecords>,
    project_root: PathBuf,
}

impl ProjectReads {
    fn narrow(&self, scope: &adk_devtools::ReadScope) -> adk_devtools::ReadScope {
        adk_devtools::ReadScope::new(
            project_app(&scope.app, &self.project_root),
            scope.user.clone(),
            scope.session.clone(),
            scope.agent.clone(),
        )
    }
}

#[async_trait::async_trait]
impl adk_devtools::ReadLedger for ProjectReads {
    async fn record(
        &self,
        scope: &adk_devtools::ReadScope,
        path: &str,
        sha256: &str,
    ) -> adk_rust::Result<()> {
        self.inner.record(&self.narrow(scope), path, sha256).await
    }

    async fn digest(
        &self,
        scope: &adk_devtools::ReadScope,
        path: &str,
    ) -> adk_rust::Result<Option<String>> {
        self.inner.digest(&self.narrow(scope), path).await
    }

    async fn forget(&self, scope: &adk_devtools::ReadScope, path: &str) -> adk_rust::Result<()> {
        self.inner.forget(&self.narrow(scope), path).await
    }
}

static READS: OnceLock<(Arc<adk_harness::SqliteReadRecords>, sqlx::SqlitePool)> = OnceLock::new();

/// Opens the file tools' durable read records once per process, in
/// `~/.zavora/read-records.db`: `edit_file` runs only on a file its session
/// read, and a held edit is approved and resumed by another process, which
/// must find the read the call was held after. A file changed since that read
/// fails the edit, as it does in one process.
///
/// # Errors
///
/// Returns an error when the database cannot be opened or migrated.
pub async fn init_read_records() -> Result<()> {
    if READS.get().is_some() {
        return Ok(());
    }
    let dir = zavora_home();
    let _ = std::fs::create_dir_all(&dir);
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.join("read-records.db").display()
    );
    let pool = sqlx::SqlitePool::connect(&url)
        .await
        .map_err(|error| anyhow!("failed to open the read records: {error}"))?;
    let records = adk_harness::SqliteReadRecords::new(pool.clone());
    records
        .migrate()
        .await
        .map_err(|error| anyhow!("failed to prepare the read records: {error}"))?;
    let _ = READS.set((Arc::new(records), pool));
    Ok(())
}

/// The durable read records of `project_root`'s project, when this process
/// holds or resumes calls.
pub fn read_records(project_root: &Path) -> Option<Arc<dyn adk_devtools::ReadLedger>> {
    READS.get().map(|(records, _)| {
        Arc::new(ProjectReads {
            inner: records.clone(),
            project_root: project_root.to_path_buf(),
        }) as Arc<dyn adk_devtools::ReadLedger>
    })
}

/// Drops the read records of `cfg`'s session, as its `memory` history ends.
async fn forget_reads(cfg: &RuntimeConfig) {
    let Some((_, pool)) = READS.get() else {
        return;
    };
    if let Err(error) = sqlx::query(
        "DELETE FROM adk_harness_read_records WHERE app_name = ? AND user_id = ? AND \
         session_id = ?",
    )
    .bind(project_app(&cfg.app_name, &cfg.project_root))
    .bind(&cfg.user_id)
    .bind(&cfg.session_id)
    .execute(pool)
    .await
    {
        tracing::warn!(%error, "read records of a finished session were not removed");
    }
}

/// `config`, marked so its run holds calls that need approval.
///
/// # Example
///
/// ```
/// use adk_rust::RunConfig;
/// use zavora_cli::governed::held::{hold_calls, holds};
///
/// assert!(!holds(&RunConfig::default()));
/// assert!(holds(&hold_calls(RunConfig::default())));
/// ```
#[must_use]
pub fn hold_calls(mut config: RunConfig) -> RunConfig {
    config
        .request_metadata
        .insert(HOLD_KEY.to_string(), "true".to_string());
    config
}

/// Whether a run with `config` holds calls that need approval.
pub fn holds(config: &RunConfig) -> bool {
    config
        .request_metadata
        .get(HOLD_KEY)
        .is_some_and(|value| value == "true")
}

/// A held call's short, URL-safe id: the SHA-256 of its fingerprint, in hex.
///
/// A fingerprint carries the call's whole canonical arguments (a file's
/// content, for an edit), so the HTTP endpoints name a call by this id.
pub fn call_id(fingerprint: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(fingerprint.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn scope(cfg: &RuntimeConfig) -> ApprovalScope {
    ApprovalScope::new(
        cfg.app_name.clone(),
        cfg.user_id.clone(),
        cfg.session_id.clone(),
    )
}

/// The calls of `cfg`'s session in its project waiting for a decision.
pub async fn pending(cfg: &RuntimeConfig) -> Result<Vec<PendingApproval>> {
    scoped_store(cfg)
        .await?
        .pending(&scope(cfg))
        .await
        .map_err(|error| anyhow!("failed to read held calls: {error}"))
}

/// A held call as a listing shows it: its arguments and fingerprint with
/// secrets redacted, and the kinds that were.
///
/// The fingerprint ends with the canonical arguments, so it is rebuilt from the
/// redacted ones; one of another shape is not shown at all.
fn listed(call: &PendingApproval) -> (Value, String, Vec<SecretKind>) {
    let (args, kinds) = secrets::redact_json(&call.request.args);
    if kinds.is_empty() {
        return (args, call.fingerprint.clone(), kinds);
    }
    let tool = &call.request.tool_name;
    let original = adk_rust::tool_call_fingerprint(tool, &call.request.args);
    let fingerprint = match call.fingerprint.strip_suffix(&original) {
        Some(prefix) => {
            let rebuilt = format!("{prefix}{}", adk_rust::tool_call_fingerprint(tool, &args));
            secrets::redact(&rebuilt).0
        }
        None => "(not shown: it holds a redacted credential; name the call by its id)".to_string(),
    };
    (args, fingerprint, kinds)
}

/// The held calls as the headless output and the server carry them, secrets
/// redacted. An entry whose arguments held one names the kinds in `redacted`.
pub fn pending_json(pending: &[PendingApproval]) -> Vec<Value> {
    pending
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let (args, fingerprint, kinds) = listed(call);
            let mut entry = json!({
                "number": index + 1,
                "id": call_id(&call.fingerprint),
                "tool": call.request.tool_name,
                "args": args,
                "fingerprint": fingerprint,
                "requested_at": call.requested_at.to_rfc3339(),
            });
            if !kinds.is_empty() {
                entry["redacted"] = json!(
                    secrets::distinct(&kinds)
                        .iter()
                        .map(|kind| kind.as_str())
                        .collect::<Vec<_>>()
                );
            }
            // Why the approval reviewer passed the call on, when it did in this process.
            if let Some(note) = super::reviewer::peek_note(&call.fingerprint) {
                entry["reviewer"] = json!(note);
            }
            entry
        })
        .collect()
}

/// One line of a text listing: the arguments redacted before they are cut, so
/// a cut never leaves part of a secret.
fn listed_line(
    number: &Value,
    tool: &str,
    args: &Value,
    kinds: &[SecretKind],
    reviewer: Option<&str>,
) -> String {
    let (args, more) = secrets::redact_json(args);
    let mut line = format!(
        "  {number}. {tool} {}",
        crate::text::truncate(&args.to_string(), 200, "…")
    );
    let kinds = kinds.iter().chain(&more).copied().collect::<Vec<_>>();
    if !kinds.is_empty() {
        line.push_str(&format!(
            " (contains a redacted credential: {})",
            secrets::kind_list(&kinds)
        ));
    }
    line.push('\n');
    if let Some(note) = reviewer {
        line.push_str(&format!(
            "     the approval reviewer passed it to you: {}\n",
            crate::text::truncate(note, 200, "…")
        ));
    }
    line
}

/// The heading of a listing of `count` calls held in `cfg`'s project.
fn held_heading(cfg: &RuntimeConfig, count: usize) -> String {
    format!(
        "Held for approval ({count}) in {}:\n",
        cfg.project_root.display()
    )
}

/// The held calls as text, with the project they were held in and the
/// commands that continue `cfg`'s run there.
pub fn pending_text(cfg: &RuntimeConfig, pending: &[PendingApproval]) -> String {
    let mut out = held_heading(cfg, pending.len());
    for (index, call) in pending.iter().enumerate() {
        out.push_str(&listed_line(
            &json!(index + 1),
            &call.request.tool_name,
            &call.request.args,
            &[],
            super::reviewer::peek_note(&call.fingerprint).as_deref(),
        ));
    }
    out.push_str(&decide_hint(cfg));
    out
}

/// [`pending_text`] from the output's JSON list.
pub fn pending_text_from_json(cfg: &RuntimeConfig, pending: &[Value]) -> String {
    let mut out = held_heading(cfg, pending.len());
    for call in pending {
        let kinds = call["redacted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|name| {
                SecretKind::ALL
                    .into_iter()
                    .find(|kind| kind.as_str() == name)
            })
            .collect::<Vec<_>>();
        out.push_str(&listed_line(
            &call["number"],
            call["tool"].as_str().unwrap_or("?"),
            &call["args"],
            &kinds,
            call["reviewer"].as_str(),
        ));
    }
    out.push_str(&decide_hint(cfg));
    out
}

/// `zavora-cli approvals` with the global flags that point it at `cfg`'s
/// session: `--session-id` (and `--profile`, `--app-name`, `--user-id`) when
/// the run named one.
pub fn approvals_command(cfg: &RuntimeConfig) -> String {
    let flags = crate::governed::mcp::session_flags(cfg, false);
    if flags.is_empty() {
        "zavora-cli approvals".to_string()
    } else {
        format!("zavora-cli {flags} approvals")
    }
}

/// How to decide and continue `cfg`'s held calls.
fn decide_hint(cfg: &RuntimeConfig) -> String {
    let command = approvals_command(cfg);
    format!(
        "Decide from that directory with `{command} approve N` or `{command} deny N`, then \
         continue with `{command} resume`."
    )
}

/// The held call `which` names: its id or fingerprint, or, when `numbers`, its
/// number in the list.
fn select<'a>(
    pending: &'a [PendingApproval],
    which: &str,
    numbers: bool,
) -> Option<&'a PendingApproval> {
    let which = which.trim();
    which
        .parse::<usize>()
        .ok()
        .filter(|_| numbers)
        .and_then(|number| number.checked_sub(1))
        .and_then(|index| pending.get(index))
        .or_else(|| {
            pending
                .iter()
                .find(|call| call.fingerprint == which || call_id(&call.fingerprint) == which)
        })
}

async fn record(
    cfg: &RuntimeConfig,
    call: &PendingApproval,
    approve: bool,
    reason: Option<&str>,
    default_reason: &str,
) -> Result<()> {
    let approval = if approve {
        ToolApproval::approve()
    } else {
        ToolApproval::deny().with_message(reason.unwrap_or(default_reason))
    };
    scoped_store(cfg)
        .await?
        .decide(&scope(cfg), &call.fingerprint, approval)
        .await
        .map_err(|error| anyhow!("failed to record the decision: {error}"))
}

/// `approvals approve N` and `approvals deny N`.
///
/// # Errors
///
/// Returns an error for an unknown call or when the store refuses the decision.
pub async fn decide(
    cfg: &RuntimeConfig,
    which: &str,
    approve: bool,
    reason: Option<&str>,
) -> Result<String> {
    let call = decide_listed(cfg, which, approve, reason, "list").await?;
    let decided = if approve { "Approved" } else { "Denied" };
    // `mcp serve` holds a call without a run to resume: its client calls the
    // tool again, and the decision answers that call.
    if call
        .request
        .function_call_id
        .as_deref()
        .is_some_and(|id| id.starts_with("mcp-call-"))
    {
        return Ok(format!(
            "{decided} {}. The MCP client continues by calling the tool again with the same \
             arguments.",
            call.request.tool_name
        ));
    }
    Ok(format!(
        "{decided} {}. Continue the run with `{} resume`.",
        call.request.tool_name,
        approvals_command(cfg)
    ))
}

/// Decides the held call `which` names in `cfg`'s session — its number in
/// the list, its id or its fingerprint — and returns it. `listing` is the
/// `approvals` arguments that list the session's calls, for the error.
///
/// # Errors
///
/// Returns an error for an unknown call or when the store refuses the decision.
pub async fn decide_listed(
    cfg: &RuntimeConfig,
    which: &str,
    approve: bool,
    reason: Option<&str>,
    listing: &str,
) -> Result<PendingApproval> {
    let pending = pending(cfg).await?;
    let call = select(&pending, which, true).ok_or_else(|| {
        crate::error::input_error(format!(
            "no held call '{}' in session '{}' in {}; `zavora-cli approvals {listing}` shows \
             them. A call is decided from the project it was held in",
            which.trim(),
            cfg.session_id,
            cfg.project_root.display()
        ))
    })?;
    record(
        cfg,
        call,
        approve,
        reason,
        "denied with zavora-cli approvals deny",
    )
    .await?;
    Ok(call.clone())
}

/// Closes every call held in one session of `project_root`'s project as
/// denied and consumes the decisions, so nothing is left held and nothing can
/// authorize or refuse a later call there. Returns how many there were. For a
/// cancelled agent run.
///
/// # Errors
///
/// Returns an error when the store cannot be read or written.
pub async fn clear(
    app_name: &str,
    user_id: &str,
    session_id: &str,
    project_root: &Path,
    reason: &str,
) -> Result<usize> {
    let store = ProjectApprovals::new(init().await?, project_root);
    let scope = ApprovalScope::new(app_name, user_id, session_id);
    let pending = store
        .pending(&scope)
        .await
        .map_err(|error| anyhow!("failed to read held calls: {error}"))?;
    for call in &pending {
        store
            .decide(
                &scope,
                &call.fingerprint,
                ToolApproval::deny().with_message(reason),
            )
            .await
            .map_err(|error| anyhow!("failed to clear a held call: {error}"))?;
        store
            .take_approval(&scope, &call.fingerprint)
            .await
            .map_err(|error| anyhow!("failed to clear a held call: {error}"))?;
    }
    Ok(pending.len())
}

/// Decides the call of `cfg`'s session whose id or fingerprint is `which`.
///
/// Numbers are not accepted: they shift as calls are decided, and a remote
/// caller must name exactly the call it saw. Returns `None` when `cfg`'s
/// session holds no such call, which is also the answer for a call held in
/// another session.
///
/// # Errors
///
/// Returns an error when the store cannot be read or refuses the decision.
pub async fn decide_call(
    cfg: &RuntimeConfig,
    which: &str,
    approve: bool,
    reason: Option<&str>,
) -> Result<Option<PendingApproval>> {
    let pending = pending(cfg).await?;
    let Some(call) = select(&pending, which, false) else {
        return Ok(None);
    };
    record(cfg, call, approve, reason, "denied over the server API").await?;
    Ok(Some(call.clone()))
}

/// The error a headless run of `cfg` ends with when it holds calls.
pub fn held_error(cfg: &RuntimeConfig, count: usize) -> anyhow::Error {
    anyhow!(
        "{HELD_MESSAGE}: {count} call(s); `{} list` shows them",
        approvals_command(cfg)
    )
}

// ---------------------------------------------------------------------------
// The sessions that hold calls
// ---------------------------------------------------------------------------

/// The name the governed worker records its events under.
pub fn worker_agent_name(cfg: &RuntimeConfig) -> &str {
    if cfg.agent_name == "default" {
        "assistant"
    } else {
        &cfg.agent_name
    }
}

/// Whether sessions that hold calls need a copy to outlive the process: only
/// with the `memory` backend; a SQLite backend keeps every session already.
pub fn keeps_copies(cfg: &RuntimeConfig) -> bool {
    cfg.session_backend == SessionBackend::Memory
}

/// The file the copies of `cfg`'s project's held sessions are kept in:
/// `~/.zavora/held-sessions/<project key>.db` ([`project_key`]). One file per
/// project, so a held session never continues in another project's workspace.
pub fn held_sessions_path(cfg: &RuntimeConfig) -> PathBuf {
    zavora_home()
        .join("held-sessions")
        .join(format!("{}.db", project_key(&cfg.project_root)))
}

/// Holds `~/.zavora/held-sessions/.lock` for one operation on kept copies:
/// shared to read, exclusive to write or remove. A file is removed only under
/// the exclusive lock and every operation opens the file under the lock, so no
/// process writes a copy into a file another has removed.
async fn lock_kept(exclusive: bool) -> Result<std::fs::File> {
    let dir = zavora_home().join("held-sessions");
    tokio::task::spawn_blocking(move || -> Result<std::fs::File> {
        std::fs::create_dir_all(&dir)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(".lock"))?;
        if exclusive {
            file.lock()?;
        } else {
            file.lock_shared()?;
        }
        Ok(file)
    })
    .await
    .map_err(|error| anyhow!("failed to lock the held sessions: {error}"))?
    .map_err(|error| anyhow!("failed to lock the held sessions: {error}"))
}

/// Opens the kept copies of `cfg`'s project, creating the file when `create`;
/// `None` when it does not exist and `create` is false. Hold [`lock_kept`]
/// while it is open, and close its pool when done.
async fn open_kept(
    cfg: &RuntimeConfig,
    create: bool,
) -> Result<Option<adk_session::SqliteSessionService>> {
    let path = held_sessions_path(cfg);
    if !create && !path.exists() {
        return Ok(None);
    }
    let url = format!("sqlite://{}", path.display());
    Ok(Some(
        crate::session::open_sqlite_session_service(&url).await?,
    ))
}

fn identity(cfg: &RuntimeConfig) -> Result<adk_rust::AdkIdentity> {
    Ok(adk_rust::AdkIdentity::new(
        adk_rust::AppName::try_from(cfg.app_name.clone())?,
        adk_rust::UserId::new(cfg.user_id.clone())?,
        adk_rust::SessionId::new(cfg.session_id.clone())?,
    ))
}

/// The events of `cfg`'s session in `sessions`, or `None` when it has none.
async fn events_in(
    cfg: &RuntimeConfig,
    sessions: &dyn SessionService,
) -> Option<Vec<adk_rust::Event>> {
    let session = sessions
        .get(adk_session::GetRequest {
            app_name: cfg.app_name.clone(),
            user_id: cfg.user_id.clone(),
            session_id: cfg.session_id.clone(),
            num_recent_events: None,
            after: None,
        })
        .await
        .ok()?;
    let events = session.events().all();
    (!events.is_empty()).then_some(events)
}

/// Where the mode of a run that held calls in `cfg`'s session of its project
/// is kept.
fn held_mode_path(cfg: &RuntimeConfig) -> PathBuf {
    let mut hasher = Sha256::new();
    let project = project_key(&cfg.project_root);
    for part in [&project, &cfg.app_name, &cfg.user_id, &cfg.session_id] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    zavora_home()
        .join("held-modes")
        .join(format!("{:x}", hasher.finalize()))
}

/// After a headless run of `cfg`: keeps the mode the run held calls in, so
/// `approvals resume` continues in it (a `--mode plan` run's held
/// `exit_plan_mode` is decided in PLAN), and drops it once nothing is held.
/// A mode recorded for the session (`/mode`, a plan approval) still wins.
pub fn keep_mode(cfg: &RuntimeConfig, holding: bool) {
    let path = held_mode_path(cfg);
    if holding {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(error) = std::fs::write(&path, cfg.default_mode().as_str()) {
            tracing::warn!(%error, "the held run's mode was not kept");
        }
    } else {
        let _ = std::fs::remove_file(&path);
    }
}

/// The mode a run that holds calls in `cfg`'s session ran in, when kept.
pub fn held_mode(cfg: &RuntimeConfig) -> Option<crate::governance::WorkMode> {
    let text = std::fs::read_to_string(held_mode_path(cfg)).ok()?;
    crate::governance::WorkMode::parse(text.trim())
}

/// What a resumed run says when an approved plan ended it: the plan's mode
/// applies from the session's next prompt, so the model was not called.
pub async fn plan_approval_note(
    cfg: &RuntimeConfig,
    sessions: &dyn SessionService,
    resumed: &[String],
) -> Option<String> {
    let events = events_in(cfg, sessions).await?;
    let mode = events
        .iter()
        .filter_map(|event| event.llm_response.content.as_ref())
        .flat_map(|content| content.parts.iter())
        .find_map(|part| match part {
            adk_rust::Part::FunctionResponse {
                function_response,
                id: Some(id),
                ..
            } if function_response.name == "exit_plan_mode"
                && resumed.contains(id)
                && function_response.response["status"] == "approved" =>
            {
                Some(
                    function_response.response["mode"]
                        .as_str()
                        .and_then(crate::governance::WorkMode::parse)
                        .unwrap_or(crate::governance::WorkMode::Ask)
                        .label(),
                )
            }
            _ => None,
        })?;
    let flags = crate::governed::mcp::session_flags(cfg, false);
    let command = if flags.is_empty() {
        "zavora-cli ask".to_string()
    } else {
        format!("zavora-cli {flags} ask")
    };
    Some(format!(
        "The plan is approved. The session is now in {mode} mode, from its next prompt; continue \
         the work with `{command} \"...\"`."
    ))
}

/// The ids of the calls `cfg`'s session holds in `sessions`.
pub async fn held_call_ids(cfg: &RuntimeConfig, sessions: &dyn SessionService) -> Vec<String> {
    events_in(cfg, sessions)
        .await
        .map(|events| {
            adk_rust::held_tool_calls(&events, worker_agent_name(cfg), "")
                .into_iter()
                .filter_map(|call| call.id)
                .collect()
        })
        .unwrap_or_default()
}

/// Of the calls `held` that a decision let run, the ones that did not
/// complete when resumed, each as `tool: why`. A denied call's refusal is its
/// decision, not a failure.
///
/// A call a policy refused before its decision was taken (an edit whose file
/// became a link out of the workspace) leaves the decision in the store: it is
/// taken here, so it cannot authorize the same call later, and the call counts
/// as unfinished when the decision approved it.
pub async fn unfinished_approved_calls(
    cfg: &RuntimeConfig,
    sessions: &dyn SessionService,
    held: &[String],
) -> Vec<String> {
    use adk_rust::{ToolConfirmationDecision, ToolResultStatus};
    if held.is_empty() {
        return Vec::new();
    }
    let Some(events) = events_in(cfg, sessions).await else {
        return Vec::new();
    };
    let mut unfinished = Vec::new();
    for event in &events {
        let Some(content) = &event.llm_response.content else {
            continue;
        };
        for part in &content.parts {
            let adk_rust::Part::FunctionResponse {
                function_response,
                id: Some(id),
                ..
            } = part
            else {
                continue;
            };
            if !held.contains(id) {
                continue;
            }
            let failed = match part.tool_result_status() {
                Some(ToolResultStatus::Held | ToolResultStatus::Succeeded) | None => false,
                Some(ToolResultStatus::Refused) => match event.actions.tool_confirmation_decision {
                    Some(ToolConfirmationDecision::Approve) => true,
                    Some(ToolConfirmationDecision::Deny) => false,
                    None => leftover_approval(cfg, &events, id).await,
                },
                Some(_) => true,
            };
            if failed {
                let why = function_response
                    .response
                    .get("error")
                    .and_then(Value::as_str)
                    .map_or_else(|| function_response.response.to_string(), str::to_string);
                unfinished.push(format!("{}: {why}", function_response.name));
            }
        }
    }
    unfinished
}

/// Takes the decision still recorded for the held call `id` of `events`, and
/// whether it approved the call.
async fn leftover_approval(cfg: &RuntimeConfig, events: &[adk_rust::Event], id: &str) -> bool {
    let Some(request) = events.iter().find_map(|event| {
        event
            .actions
            .tool_confirmation
            .as_ref()
            .filter(|request| request.function_call_id.as_deref() == Some(id))
    }) else {
        return false;
    };
    let taken = match scoped_store(cfg).await {
        Ok(store) => store
            .take_approval(&scope(cfg), &request.fingerprint())
            .await
            .map_err(anyhow::Error::from),
        Err(error) => Err(error),
    };
    match taken {
        Ok(approval) => approval.is_some_and(|approval| {
            approval.decision == adk_rust::ToolConfirmationDecision::Approve
        }),
        Err(error) => {
            tracing::warn!(%error, "the decision of a refused held call was not taken");
            false
        }
    }
}

/// The error a resume ends with when an approved call did not complete.
pub fn unfinished_error(unfinished: &[String]) -> anyhow::Error {
    anyhow!(
        "{} approved tool call(s) did not complete when resumed, so nothing was done for \
         them: {}. Check the workspace and ask again",
        unfinished.len(),
        unfinished.join("; ")
    )
}

/// Replaces `cfg`'s session in `to` with the one in `from`.
async fn copy_session(
    cfg: &RuntimeConfig,
    from: &dyn SessionService,
    to: &dyn SessionService,
) -> Result<()> {
    let identity = identity(cfg)?;
    let history = from.history(&identity).await?;
    // Absent is fine: the copy replaces whatever was there.
    let _ = to
        .delete(adk_session::DeleteRequest {
            app_name: cfg.app_name.clone(),
            user_id: cfg.user_id.clone(),
            session_id: cfg.session_id.clone(),
        })
        .await;
    let mut request =
        adk_session::ImportSessionRequest::new(identity, history.state, history.events);
    if let Some(initial_state) = history.initial_state {
        request.initial_state = initial_state;
    }
    to.import_session(request).await?;
    Ok(())
}

/// Before a run of a surface that holds calls: with the `memory` backend,
/// brings back the kept copy of `cfg`'s session when `sessions` has none of
/// its history, so the run continues where the held calls are. Returns whether
/// it did.
///
/// # Errors
///
/// Returns an error when the copy cannot be read or written.
pub async fn restore_session(
    cfg: &RuntimeConfig,
    sessions: &Arc<dyn SessionService>,
) -> Result<bool> {
    if !keeps_copies(cfg) || events_in(cfg, sessions.as_ref()).await.is_some() {
        return Ok(false);
    }
    let _lock = lock_kept(false).await?;
    let Some(kept) = open_kept(cfg, false).await? else {
        return Ok(false);
    };
    let restored = if events_in(cfg, &kept).await.is_some() {
        copy_session(cfg, &kept, sessions.as_ref())
            .await
            .map(|()| true)
    } else {
        Ok(false)
    };
    kept.pool().close().await;
    restored
}

/// After a run of a surface that holds calls: with the `memory` backend, keeps
/// a copy of `cfg`'s session while it holds calls, and drops the copy once it
/// holds none, so the next run starts afresh as `memory` sessions do. A file
/// left keeping no session is removed.
///
/// # Errors
///
/// Returns an error when the copy cannot be written or removed.
pub async fn keep_session(
    cfg: &RuntimeConfig,
    sessions: &Arc<dyn SessionService>,
    holding: bool,
) -> Result<()> {
    if !keeps_copies(cfg) {
        return Ok(());
    }
    if !holding {
        // The next run starts a new conversation, which has read nothing.
        forget_reads(cfg).await;
    }
    let _lock = lock_kept(true).await?;
    let Some(kept) = open_kept(cfg, holding).await? else {
        return Ok(());
    };
    if holding {
        let kept_copy = copy_session(cfg, sessions.as_ref(), &kept).await;
        kept.pool().close().await;
        return kept_copy;
    }
    let _ = kept
        .delete(adk_session::DeleteRequest {
            app_name: cfg.app_name.clone(),
            user_id: cfg.user_id.clone(),
            session_id: cfg.session_id.clone(),
        })
        .await;
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(kept.pool())
        .await
        .unwrap_or(1);
    kept.pool().close().await;
    if left == 0 {
        let path = held_sessions_path(cfg);
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            if let Err(error) = std::fs::remove_file(&file)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%error, file = %file.display(), "an emptied held-sessions file was not removed");
            }
        }
    }
    Ok(())
}

/// The note a run prints when it keeps a copy of its session.
pub fn kept_note(cfg: &RuntimeConfig) -> String {
    format!(
        "note: session '{}' holds calls, so it is kept in {} until they are decided and \
         resumed (the memory session backend would lose it when this process ends)",
        cfg.session_id,
        held_sessions_path(cfg).display()
    )
}

/// The history of `cfg`'s session kept for its project, when there is one.
async fn kept_events(cfg: &RuntimeConfig) -> Result<Option<Vec<adk_rust::Event>>> {
    let _lock = lock_kept(false).await?;
    let Some(kept) = open_kept(cfg, false).await? else {
        return Ok(None);
    };
    let events = events_in(cfg, &kept).await;
    kept.pool().close().await;
    Ok(events)
}

/// Checks that `cfg`'s session can be resumed: its history, in `sessions` or
/// in the kept copy, has a call held for approval.
///
/// The errors name no file or database, as the server answers with them.
///
/// # Errors
///
/// Returns an error naming why not: no history in the backend the session was
/// held in, or no held call left in it.
pub async fn resumable(cfg: &RuntimeConfig, sessions: &Arc<dyn SessionService>) -> Result<()> {
    let events = match events_in(cfg, sessions.as_ref()).await {
        Some(events) => Some(events),
        None if keeps_copies(cfg) => kept_events(cfg).await?,
        None => None,
    };
    let Some(events) = events else {
        return Err(if keeps_copies(cfg) {
            anyhow!(
                "session '{}' has nothing to resume: no run in this project holds calls in it (a \
                 session that holds calls is kept only until they are resumed); `zavora-cli \
                 approvals list` shows its held calls",
                cfg.session_id,
            )
        } else {
            anyhow!(
                "session '{}' has nothing to resume: it is not in the configured session store. \
                 Resume with the --session-backend and --session-db-url of the run that held the \
                 calls",
                cfg.session_id,
            )
        });
    };
    if adk_rust::held_tool_calls(&events, worker_agent_name(cfg), "").is_empty() {
        return Err(anyhow!(
            "session '{}' has no held call left to resume; `zavora-cli approvals list` shows \
             what is waiting for a decision",
            cfg.session_id
        ));
    }
    Ok(())
}
