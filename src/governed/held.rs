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
//! and decisions are kept in `~/.zavora/approvals.db`, keyed by app, user and
//! session, so a second process can decide and a third resume. A decision binds
//! to the call's fingerprint (agent, tool, publisher and exact arguments):
//! approving `rm -rf build` never approves `rm -rf /`, and a decision recorded
//! in one session never answers a call of another.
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
//! ([`restore_session`]); the copy is dropped once no call is held.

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

/// The persistent store, when this process opened it.
pub fn store() -> Option<Arc<dyn ApprovalStore>> {
    STORE.get().cloned()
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

/// The durable read records, when this process holds or resumes calls.
pub fn read_records() -> Option<Arc<dyn adk_devtools::ReadLedger>> {
    READS
        .get()
        .map(|(records, _)| records.clone() as Arc<dyn adk_devtools::ReadLedger>)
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
    .bind(&cfg.app_name)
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

/// The calls of `cfg`'s session waiting for a decision.
pub async fn pending(cfg: &RuntimeConfig) -> Result<Vec<PendingApproval>> {
    let store = init().await?;
    store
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

/// The held calls as text, with the commands that continue `cfg`'s run.
pub fn pending_text(cfg: &RuntimeConfig, pending: &[PendingApproval]) -> String {
    let mut out = format!("Held for approval ({}):\n", pending.len());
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
    let mut out = format!("Held for approval ({}):\n", pending.len());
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
        "Decide with `{command} approve N` or `{command} deny N`, then continue with `{command} resume`."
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
    init()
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
        anyhow!(
            "no held call '{}' in this session; `zavora-cli approvals {listing}` shows them",
            which.trim()
        )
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

/// Closes every call held in one session as denied and consumes the
/// decisions, so nothing is left held and nothing can authorize or refuse a
/// later call there. Returns how many there were. For a cancelled agent run.
///
/// # Errors
///
/// Returns an error when the store cannot be read or written.
pub async fn clear(app_name: &str, user_id: &str, session_id: &str, reason: &str) -> Result<usize> {
    let store = init().await?;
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

/// The file the copies of this project's held sessions are kept in:
/// `~/.zavora/held-sessions/<sha256 of the project root>.db`. One file per
/// project, so a held session never continues in another project's workspace.
pub fn held_sessions_path() -> std::path::PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    let root = crate::governance::trust::project_root(&cwd);
    let mut hasher = Sha256::new();
    hasher.update(root.as_os_str().as_encoded_bytes());
    zavora_home()
        .join("held-sessions")
        .join(format!("{:x}.db", hasher.finalize()))
}

static HELD_SESSIONS: OnceLock<Arc<dyn SessionService>> = OnceLock::new();

async fn held_sessions() -> Result<Arc<dyn SessionService>> {
    if let Some(store) = HELD_SESSIONS.get() {
        return Ok(store.clone());
    }
    let url = format!("sqlite://{}", held_sessions_path().display());
    let store: Arc<dyn SessionService> =
        Arc::new(crate::session::open_sqlite_session_service(&url).await?);
    Ok(HELD_SESSIONS.get_or_init(|| store).clone())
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

/// Where the mode of a run that held calls in `cfg`'s session is kept.
fn held_mode_path(cfg: &RuntimeConfig) -> std::path::PathBuf {
    let mut hasher = Sha256::new();
    for part in [&cfg.app_name, &cfg.user_id, &cfg.session_id] {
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
                Some(ToolResultStatus::Refused) => {
                    event.actions.tool_confirmation_decision
                        == Some(ToolConfirmationDecision::Approve)
                }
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
    let kept = held_sessions().await?;
    if events_in(cfg, kept.as_ref()).await.is_none() {
        return Ok(false);
    }
    copy_session(cfg, kept.as_ref(), sessions.as_ref()).await?;
    Ok(true)
}

/// After a run of a surface that holds calls: with the `memory` backend, keeps
/// a copy of `cfg`'s session while it holds calls, and drops the copy once it
/// holds none, so the next run starts afresh as `memory` sessions do.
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
    let kept = held_sessions().await?;
    if holding {
        copy_session(cfg, sessions.as_ref(), kept.as_ref()).await
    } else {
        // The next run starts a new conversation, which has read nothing.
        forget_reads(cfg).await;
        let _ = kept
            .delete(adk_session::DeleteRequest {
                app_name: cfg.app_name.clone(),
                user_id: cfg.user_id.clone(),
                session_id: cfg.session_id.clone(),
            })
            .await;
        Ok(())
    }
}

/// The note a run prints when it keeps a copy of its session.
pub fn kept_note(cfg: &RuntimeConfig) -> String {
    format!(
        "note: session '{}' holds calls, so it is kept in {} until they are decided and \
         resumed (the memory session backend would lose it when this process ends)",
        cfg.session_id,
        held_sessions_path().display()
    )
}

/// Checks that `cfg`'s session can be resumed: its history, in `sessions` or
/// in the kept copy, has a call held for approval.
///
/// # Errors
///
/// Returns an error naming why not: no history in the backend the session was
/// held in, or no held call left in it.
pub async fn resumable(cfg: &RuntimeConfig, sessions: &Arc<dyn SessionService>) -> Result<()> {
    let events = match events_in(cfg, sessions.as_ref()).await {
        Some(events) => Some(events),
        None if keeps_copies(cfg) => events_in(cfg, held_sessions().await?.as_ref()).await,
        None => None,
    };
    let Some(events) = events else {
        return Err(if keeps_copies(cfg) {
            anyhow!(
                "session '{}' has nothing to resume: no run in this project holds calls in it. A \
                 session that holds calls is kept in {} only until they are resumed; `zavora-cli \
                 approvals list` shows its held calls",
                cfg.session_id,
                held_sessions_path().display()
            )
        } else {
            anyhow!(
                "session '{}' has nothing to resume: it is not in {}. Resume with the \
                 --session-backend and --session-db-url of the run that held the calls",
                cfg.session_id,
                cfg.session_db_url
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
