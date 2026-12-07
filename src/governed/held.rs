//! Held calls: a run with nobody to ask parks a call that needs approval
//! instead of refusing it.
//!
//! | Surface | Holds when | Decide | Continue |
//! |---|---|---|---|
//! | `zavora-cli ask` | Always, unless `--always-approve` | `zavora-cli approvals approve N` or `deny N` | `zavora-cli approvals resume` |
//! | `server serve` | Always | `POST /v1/approvals/{id}/approve` or `/deny` | `POST /v1/sessions/{id}/resume` |
//! | `mcp serve` | The client cannot answer an elicitation | `zavora-cli approvals approve N --session-id S` | The client calls the tool again |
//!
//! Each run decides for itself: [`hold_calls`] marks its run config, and the
//! governed worker reads the mark when the run starts ([`holds`]). Held calls
//! and decisions are kept in `~/.zavora/approvals.db`, keyed by app, user and
//! session, so a second process can decide and a third resume. A decision binds
//! to the call's fingerprint (agent, tool, publisher and exact arguments):
//! approving `rm -rf build` never approves `rm -rf /`, and a decision recorded
//! in one session never answers a call of another.

use std::sync::{Arc, OnceLock};

use adk_rust::{ApprovalScope, ApprovalStore, PendingApproval, RunConfig, ToolApproval};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::RuntimeConfig;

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

/// Where held calls are kept.
fn database_url() -> String {
    let dir = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".zavora");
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

/// The held calls as the headless output and the server carry them.
pub fn pending_json(pending: &[PendingApproval]) -> Vec<Value> {
    pending
        .iter()
        .enumerate()
        .map(|(index, call)| {
            json!({
                "number": index + 1,
                "id": call_id(&call.fingerprint),
                "tool": call.request.tool_name,
                "args": call.request.args,
                "fingerprint": call.fingerprint,
                "requested_at": call.requested_at.to_rfc3339(),
            })
        })
        .collect()
}

/// The held calls as text, with the commands that continue the run.
pub fn pending_text(pending: &[PendingApproval]) -> String {
    let mut out = format!("Held for approval ({}):\n", pending.len());
    for (index, call) in pending.iter().enumerate() {
        out.push_str(&format!(
            "  {}. {} {}\n",
            index + 1,
            call.request.tool_name,
            crate::text::truncate(&call.request.args.to_string(), 200, "…")
        ));
    }
    out.push_str(
        "Decide with `zavora-cli approvals approve N` or `zavora-cli approvals deny N`, then \
         continue with `zavora-cli approvals resume`.",
    );
    out
}

/// [`pending_text`] from the output's JSON list.
pub fn pending_text_from_json(pending: &[Value]) -> String {
    let mut out = format!("Held for approval ({}):\n", pending.len());
    for call in pending {
        out.push_str(&format!(
            "  {}. {} {}\n",
            call["number"],
            call["tool"].as_str().unwrap_or("?"),
            crate::text::truncate(&call["args"].to_string(), 200, "…")
        ));
    }
    out.push_str(
        "Decide with `zavora-cli approvals approve N` or `zavora-cli approvals deny N`, then \
         continue with `zavora-cli approvals resume`.",
    );
    out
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
    let pending = pending(cfg).await?;
    let call = select(&pending, which, true).ok_or_else(|| {
        anyhow!(
            "no held call '{}' in this session; `zavora-cli approvals list` shows them",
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
    Ok(format!(
        "{} {}. Continue the run with `zavora-cli approvals resume`.",
        if approve { "Approved" } else { "Denied" },
        call.request.tool_name
    ))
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

/// The error a headless run ends with when it holds calls.
pub fn held_error(count: usize) -> anyhow::Error {
    anyhow!("{HELD_MESSAGE}: {count} call(s); `zavora-cli approvals list` shows them")
}
