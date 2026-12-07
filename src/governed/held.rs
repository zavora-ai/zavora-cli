//! Held calls: a run with nobody to ask parks a call that needs approval
//! instead of refusing it.
//!
//! | Step | Command |
//! |---|---|
//! | A headless run holds a call and stops | `zavora-cli ask ...` exits with code 20 and lists the held calls |
//! | See what is waiting | `zavora-cli approvals list` |
//! | Decide | `zavora-cli approvals approve N` or `deny N` |
//! | Continue the run | `zavora-cli approvals resume` |
//!
//! Held calls and decisions are kept in `~/.zavora/approvals.db`, keyed by
//! app, user and session, so a second process can decide and a third resume.
//! A decision binds to the call's fingerprint (agent, tool, publisher and
//! exact arguments): approving `rm -rf build` never approves `rm -rf /`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use adk_rust::{ApprovalScope, ApprovalStore, PendingApproval, ToolApproval};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use crate::config::RuntimeConfig;

/// The error text a held run ends with; mapped to exit code 20.
pub const HELD_MESSAGE: &str = "held for approval";

static STORE: OnceLock<Arc<dyn ApprovalStore>> = OnceLock::new();
static HOLD: AtomicBool = AtomicBool::new(false);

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

/// Makes this process hold calls that need approval rather than refuse them.
pub fn hold_calls(enabled: bool) {
    HOLD.store(enabled, Ordering::SeqCst);
}

/// Whether this process holds calls: a headless run without `--always-approve`.
pub fn holding() -> bool {
    HOLD.load(Ordering::SeqCst) && !crate::tools::confirming::always_approve_enabled()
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

/// The held calls as the headless output carries them.
pub fn pending_json(pending: &[PendingApproval]) -> Vec<Value> {
    pending
        .iter()
        .enumerate()
        .map(|(index, call)| {
            json!({
                "number": index + 1,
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

/// The held call `which` names: a number from the list, or a fingerprint.
fn select<'a>(pending: &'a [PendingApproval], which: &str) -> Result<&'a PendingApproval> {
    let which = which.trim();
    which
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
        .and_then(|index| pending.get(index))
        .or_else(|| pending.iter().find(|call| call.fingerprint == which))
        .ok_or_else(|| {
            anyhow!(
                "no held call '{which}' in this session; `zavora-cli approvals list` shows them"
            )
        })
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
    let call = select(&pending, which)?;
    let approval = if approve {
        ToolApproval::approve()
    } else {
        ToolApproval::deny().with_message(reason.unwrap_or("denied with zavora-cli approvals deny"))
    };
    init()
        .await?
        .decide(&scope(cfg), &call.fingerprint, approval)
        .await
        .map_err(|error| anyhow!("failed to record the decision: {error}"))?;
    Ok(format!(
        "{} {}. Continue the run with `zavora-cli approvals resume`.",
        if approve { "Approved" } else { "Denied" },
        call.request.tool_name
    ))
}

/// The error a headless run ends with when it holds calls.
pub fn held_error(count: usize) -> anyhow::Error {
    anyhow!("{HELD_MESSAGE}: {count} call(s); `zavora-cli approvals list` shows them")
}
