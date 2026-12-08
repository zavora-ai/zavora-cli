//! Durable supervision for local subagent runs.
//!
//! The supervisor is deliberately separate from ADK session storage. ADK
//! sessions own model conversation history; this store owns operational state:
//! parent/child relationships, lifecycle, process identity, queued follow-ups,
//! worktree ownership, and an inspectable event stream.
//!
//! # Held calls
//!
//! A worker has nobody to ask, so a call that needs approval is held: the
//! worker records the run as `awaiting_approval` with the calls it waits on
//! and exits. Only a person decides them — `zavora-cli approvals --run RUN`,
//! the Workspace's `/runs decide RUN`, or the server's authenticated
//! endpoints; no tool an agent can call decides or resumes anything. Once no
//! call is left undecided, [`resume_run`] starts the worker again on the same
//! session, and the decided calls run or are refused before the model goes on.
//!
//! | From | To | When |
//! |---|---|---|
//! | `running` | `awaiting_approval` | The worker's turn stopped with held calls ([`AgentRunStore::await_approval`]) |
//! | `awaiting_approval` | `queued` → `running` | [`resume_run`]: every held call decided; one caller wins ([`AgentRunStore::begin_resume`]) |
//! | `awaiting_approval` | `cancelled` | [`cancel_run`]; the held calls are cleared |
//! | `queued` | `awaiting_approval` | The resumed worker could not be started ([`AgentRunStore::restore_awaiting`]) |

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Row, SqlitePool};

use crate::config::RuntimeConfig;
use crate::telemetry::unix_ms_now;

pub const AGENT_RUN_SCHEMA_VERSION: &str = "zavora.agent-runs.v1";
static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunStatus {
    Queued,
    Running,
    NeedsInput,
    /// Calls the worker made wait for a person's decision.
    AwaitingApproval,
    Completed,
    Failed,
    CancelRequested,
    Cancelled,
}

impl AgentRunStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::NeedsInput => "needs_input",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::CancelRequested => "cancel_requested",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Terminal, or waiting for a person: nothing more happens until someone
    /// acts, so waiting on the run returns.
    pub fn is_settled(self) -> bool {
        self.is_terminal() || self == Self::AwaitingApproval
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "needs_input" => Ok(Self::NeedsInput),
            "awaiting_approval" => Ok(Self::AwaitingApproval),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancel_requested" => Ok(Self::CancelRequested),
            "cancelled" => Ok(Self::Cancelled),
            other => bail!("unknown agent run status '{other}'"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRun {
    pub id: String,
    pub parent_run_id: Option<String>,
    pub parent_session_id: String,
    pub session_id: String,
    pub agent: String,
    pub task: String,
    pub status: AgentRunStatus,
    pub depth: u32,
    pub workspace: PathBuf,
    pub worktree_path: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub pid: Option<u32>,
    pub log_path: PathBuf,
    pub response: Option<String>,
    pub error: Option<String>,
    pub retry_of: Option<String>,
    pub created_at_ms: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub updated_at_ms: i64,
    /// The calls an `awaiting_approval` run waits on, as listings show them:
    /// number, id, tool, arguments with secrets redacted, fingerprint,
    /// `requested_at`, and `reviewer` when the approval reviewer passed the
    /// call on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_approvals: Vec<Value>,
    /// The app and user the worker keeps its session and held calls under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// What the worker was last started with; a resumed worker starts with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<LaunchContext>,
}

/// The settings a worker is started with that are not in its configuration
/// files: its mode and model routes, the approval reviewer choice, and whether
/// the folder was trusted. Recorded at every launch, so a run resumed after a
/// decision continues with the settings it held its calls under, whichever
/// process resumes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchContext {
    /// The session mode (`read_only`, `plan`, `ask`, `auto`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub worker_provider: String,
    pub worker_model: String,
    pub planner_provider: String,
    pub planner_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
    /// Whether the launching process trusted the folder.
    pub trusted: bool,
}

impl LaunchContext {
    /// The context a worker started from `cfg`'s process gets.
    pub async fn of(cfg: &RuntimeConfig) -> Self {
        let mode = Some(
            crate::governed::session_mode(cfg)
                .await
                .as_str()
                .to_string(),
        );
        let (reviewer, reviewer_provider, reviewer_model) = (
            Some(cfg.reviewer.enabled()),
            cfg.reviewer
                .provider
                .map(|provider| format!("{provider:?}").to_ascii_lowercase()),
            cfg.reviewer.model.clone(),
        );
        Self {
            mode,
            worker_provider: format!("{:?}", cfg.worker_provider).to_ascii_lowercase(),
            worker_model: cfg.worker_model.clone(),
            planner_provider: format!("{:?}", cfg.planner_provider).to_ascii_lowercase(),
            planner_model: cfg.planner_model.clone(),
            reviewer,
            reviewer_provider,
            reviewer_model,
            trusted: process_trusts_folder(),
        }
    }
}

/// Whether this process trusts the folder it runs in.
fn process_trusts_folder() -> bool {
    crate::governance::trust::current().is_some_and(|trust| {
        matches!(
            trust.state,
            crate::governance::trust::TrustState::Trusted(_)
        )
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunEvent {
    pub sequence: i64,
    pub run_id: String,
    pub timestamp_ms: i64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone)]
pub struct NewAgentRun {
    pub parent_run_id: Option<String>,
    pub parent_session_id: String,
    pub agent: String,
    pub task: String,
    pub workspace: PathBuf,
    pub worktree: bool,
    pub retry_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    pub agent: String,
    pub task: String,
    pub worktree: bool,
}

pub fn parse_spawn_request(input: &str) -> Result<SpawnRequest> {
    let mut parts = shlex::split(input).ok_or_else(|| anyhow::anyhow!("invalid quoting"))?;
    let worktree = if let Some(index) = parts.iter().position(|part| part == "--worktree") {
        parts.remove(index);
        true
    } else {
        false
    };
    let agent = parts
        .first()
        .map(|value| value.trim_start_matches('@').to_string())
        .filter(|value| !value.is_empty())
        .context("missing agent name")?;
    let task = parts.get(1..).unwrap_or_default().join(" ");
    if task.trim().is_empty() {
        bail!("missing task");
    }
    Ok(SpawnRequest {
        agent,
        task,
        worktree,
    })
}

pub fn format_runs_markdown(runs: &[AgentRun]) -> String {
    if runs.is_empty() {
        return "## Background agents\n\nNo durable agent runs found.".to_string();
    }
    let mut output = String::from(
        "## Background agents\n\n| Run | Status | Agent | Depth | Workspace |\n|---|---|---|---:|---|\n",
    );
    for run in runs {
        output.push_str(&format!(
            "| `{}` | {} | `{}` | {} | `{}` |\n",
            run.id,
            status_text(run),
            run.agent,
            run.depth,
            run.workspace.display()
        ));
    }
    for run in runs
        .iter()
        .filter(|run| run.status == AgentRunStatus::AwaitingApproval)
    {
        output.push_str(&format!(
            "\n**`{}` waits for your approval:**\n\n```text\n{}```\n`/runs decide {}` shows each call as an approval card; when every call is decided the run continues.\n",
            run.id,
            pending_lines(&run.pending_approvals),
            run.id
        ));
    }
    output.push_str("\nUse `/send RUN_ID MESSAGE` or `/cancel RUN_ID` to control a run.");
    output
}

/// A run's status for a listing: a waiting run says how many calls it holds.
pub fn status_text(run: &AgentRun) -> String {
    if run.status == AgentRunStatus::AwaitingApproval {
        format!(
            "{} ({} held)",
            run.status.label(),
            run.pending_approvals.len()
        )
    } else {
        run.status.label().to_string()
    }
}

/// The calls a run waits on, one numbered line each, arguments redacted and
/// cut to 200 characters, with the directory each was held in and the
/// approval reviewer's note when it passed the call on.
pub fn pending_lines(calls: &[Value]) -> String {
    let mut out = String::new();
    for (index, call) in calls.iter().enumerate() {
        let (args, _) = crate::guardrail::secrets::redact_json(&call["args"]);
        let number = call["number"].as_u64().unwrap_or(index as u64 + 1);
        out.push_str(&format!(
            "  {number}. {} {}\n",
            call["tool"].as_str().unwrap_or("?"),
            crate::text::truncate(&args.to_string(), 200, "…")
        ));
        if let Some(kinds) = call["redacted"]
            .as_array()
            .filter(|kinds| !kinds.is_empty())
        {
            let kinds = kinds
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("     contains a redacted credential: {kinds}\n"));
        }
        if let Some(place) = crate::governed::held::place_line(call) {
            out.push_str(&place);
        }
        if let Some(note) = call["reviewer"].as_str() {
            out.push_str(&format!(
                "     the approval reviewer passed it to you: {}\n",
                crate::text::truncate(note, 200, "…")
            ));
        }
    }
    out
}

/// `live` (the store's listing of the run's undecided calls) with the notes the
/// approval reviewer left when the worker held them: the notes live in the
/// worker's process, so the run record keeps them, matched here by call id.
pub fn with_recorded_notes(mut live: Vec<Value>, run: &AgentRun) -> Vec<Value> {
    for call in &mut live {
        if call.get("reviewer").is_some() {
            continue;
        }
        if let Some(note) = run
            .pending_approvals
            .iter()
            .find(|recorded| recorded["id"] == call["id"])
            .and_then(|recorded| recorded.get("reviewer"))
        {
            call["reviewer"] = note.clone();
        }
    }
    live
}

/// What a waiting run needs, for the model-facing tools: who may decide.
pub const AWAITING_APPROVAL_NOTE: &str = "This run is waiting for a person to approve or deny \
     the calls in pending_approvals. Agents cannot decide them or continue the run: tell the \
     user, who decides with `zavora-cli approvals list --run RUN_ID` (or `/runs decide RUN_ID` in \
     the Workspace) and continues it with `zavora-cli agents resume RUN_ID`.";

#[derive(Debug, Clone)]
pub struct SupervisorPolicy {
    pub max_depth: u32,
    pub max_active_children: usize,
}

#[derive(Debug, Clone)]
pub struct Continuation {
    pub run: AgentRun,
    /// A terminal or input-blocked run needs a new detached worker. Messages
    /// sent while the worker is active are consumed by its next turn.
    pub launch_required: bool,
}

impl Default for SupervisorPolicy {
    fn default() -> Self {
        Self {
            max_depth: std::env::var("ZAVORA_AGENT_MAX_DEPTH")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(2),
            max_active_children: std::env::var("ZAVORA_AGENT_MAX_ACTIVE")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(4),
        }
    }
}

#[derive(Clone)]
pub struct AgentRunStore {
    pool: SqlitePool,
    url: String,
}

impl AgentRunStore {
    pub async fn open_default() -> Result<Self> {
        Self::open(&default_store_url()).await
    }

    pub async fn open(url: &str) -> Result<Self> {
        let url = absolute_sqlite_url(url)?;
        crate::session::ensure_parent_dir_for_sqlite_url(&url)?;
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .acquire_timeout(Duration::from_secs(10))
            .connect(&url)
            .await
            .with_context(|| format!("failed to open agent supervisor database '{url}'"))?;
        let store = Self { pool, url };
        store.migrate().await?;
        Ok(store)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    async fn migrate(&self) -> Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS agent_runs (
                id TEXT PRIMARY KEY,
                parent_run_id TEXT,
                parent_session_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                agent TEXT NOT NULL,
                task TEXT NOT NULL,
                status TEXT NOT NULL,
                depth INTEGER NOT NULL,
                workspace TEXT NOT NULL,
                worktree_path TEXT,
                provider TEXT,
                model TEXT,
                pid INTEGER,
                log_path TEXT NOT NULL,
                response TEXT,
                error TEXT,
                retry_of TEXT,
                created_at_ms INTEGER NOT NULL,
                started_at_ms INTEGER,
                completed_at_ms INTEGER,
                updated_at_ms INTEGER NOT NULL
            )",
        )
        .execute(&self.pool)
        .await
        .context("failed to migrate agent_runs")?;
        // Columns added after the first release; older stores gain them.
        let existing = sqlx::query("SELECT name FROM pragma_table_info('agent_runs')")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| row.try_get::<String, _>("name"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (column, statement) in [
            (
                "pending_approvals",
                "ALTER TABLE agent_runs ADD COLUMN pending_approvals TEXT",
            ),
            (
                "app_name",
                "ALTER TABLE agent_runs ADD COLUMN app_name TEXT",
            ),
            ("user_id", "ALTER TABLE agent_runs ADD COLUMN user_id TEXT"),
            (
                "launch_context",
                "ALTER TABLE agent_runs ADD COLUMN launch_context TEXT",
            ),
        ] {
            if !existing.iter().any(|name| name == column) {
                sqlx::query(statement)
                    .execute(&self.pool)
                    .await
                    .with_context(|| format!("failed to add agent_runs.{column}"))?;
            }
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_agent_runs_parent ON agent_runs(parent_run_id, created_at_ms)",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_agent_runs_status ON agent_runs(status, updated_at_ms)",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS agent_run_events (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                timestamp_ms INTEGER NOT NULL,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await
        .context("failed to migrate agent_run_events")?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_agent_run_events_run ON agent_run_events(run_id, sequence)",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS agent_run_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                consumed_at_ms INTEGER
            )",
        )
        .execute(&self.pool)
        .await
        .context("failed to migrate agent_run_messages")?;
        Ok(())
    }

    pub async fn create_run(
        &self,
        request: NewAgentRun,
        policy: &SupervisorPolicy,
    ) -> Result<AgentRun> {
        let parent = match request.parent_run_id.as_deref() {
            Some(parent_id) => Some(
                self.get(parent_id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("parent agent run '{parent_id}' not found"))?,
            ),
            None => None,
        };
        let depth = parent.as_ref().map_or(0, |run| run.depth + 1);
        // Limits the person set, not failures: exit 42 with what to do.
        if depth > policy.max_depth {
            return Err(crate::error::input_error(format!(
                "agent depth {depth} exceeds configured maximum {}; spawn from a shallower run, \
                 or raise ZAVORA_AGENT_MAX_DEPTH",
                policy.max_depth
            )));
        }
        let active = self.active_count(request.parent_run_id.as_deref()).await?;
        if active >= policy.max_active_children {
            return Err(crate::error::input_error(format!(
                "active child limit reached ({active}/{}): a running or waiting run holds each \
                 slot. Let one finish, resume or cancel one (`zavora-cli agents list` shows \
                 them), or raise ZAVORA_AGENT_MAX_ACTIVE",
                policy.max_active_children
            )));
        }

        let now = now_i64();
        let id = new_run_id();
        let session_id = format!("agent-session-{id}");
        let log_path = run_log_path(&request.workspace, &id)?;
        let mut run = AgentRun {
            id,
            parent_run_id: request.parent_run_id,
            parent_session_id: request.parent_session_id,
            session_id,
            agent: request.agent,
            task: request.task,
            status: AgentRunStatus::Queued,
            depth,
            workspace: request.workspace,
            worktree_path: None,
            provider: None,
            model: None,
            pid: None,
            log_path,
            response: None,
            error: None,
            retry_of: request.retry_of,
            created_at_ms: now,
            started_at_ms: None,
            completed_at_ms: None,
            updated_at_ms: now,
            pending_approvals: Vec::new(),
            app_name: None,
            user_id: None,
            launch: None,
        };

        if request.worktree {
            let path = provision_worktree(&run.workspace, &run.id)?;
            run.workspace = path.clone();
            run.worktree_path = Some(path);
        }

        sqlx::query(
            "INSERT INTO agent_runs (
                id, parent_run_id, parent_session_id, session_id, agent, task,
                status, depth, workspace, worktree_path, provider, model, pid,
                log_path, response, error, retry_of, created_at_ms,
                started_at_ms, completed_at_ms, updated_at_ms
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&run.id)
        .bind(&run.parent_run_id)
        .bind(&run.parent_session_id)
        .bind(&run.session_id)
        .bind(&run.agent)
        .bind(&run.task)
        .bind(run.status.label())
        .bind(i64::from(run.depth))
        .bind(path_string(&run.workspace))
        .bind(run.worktree_path.as_deref().map(path_string))
        .bind(&run.provider)
        .bind(&run.model)
        .bind(run.pid.map(i64::from))
        .bind(path_string(&run.log_path))
        .bind(&run.response)
        .bind(&run.error)
        .bind(&run.retry_of)
        .bind(run.created_at_ms)
        .bind(run.started_at_ms)
        .bind(run.completed_at_ms)
        .bind(run.updated_at_ms)
        .execute(&self.pool)
        .await
        .context("failed to create agent run")?;
        self.enqueue_message(&run.id, "user", &run.task).await?;
        self.append_event(
            &run.id,
            "queued",
            json!({
                "agent": run.agent,
                "parent_run_id": run.parent_run_id,
                "parent_session_id": run.parent_session_id,
                "session_id": run.session_id,
                "depth": run.depth,
                "workspace": run.workspace,
                "worktree_path": run.worktree_path,
            }),
        )
        .await?;
        Ok(run)
    }

    pub async fn get(&self, id: &str) -> Result<Option<AgentRun>> {
        match self.get_recorded(id).await? {
            Some(run) => Ok(Some(self.reconcile(run).await?)),
            None => Ok(None),
        }
    }

    async fn get_recorded(&self, id: &str) -> Result<Option<AgentRun>> {
        let row = sqlx::query("SELECT * FROM agent_runs WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(run_from_row).transpose()
    }

    pub async fn list(&self, limit: usize) -> Result<Vec<AgentRun>> {
        let rows = sqlx::query("SELECT * FROM agent_runs ORDER BY created_at_ms DESC LIMIT ?")
            .bind(i64::try_from(limit.max(1)).unwrap_or(i64::MAX))
            .fetch_all(&self.pool)
            .await?;
        let mut runs = Vec::with_capacity(rows.len());
        for row in rows {
            runs.push(self.reconcile(run_from_row(row)?).await?);
        }
        Ok(runs)
    }

    /// Mark a run failed when its worker process is gone without having
    /// recorded a result, so `runs`, `status` and `wait` report the failure
    /// instead of showing it running forever.
    async fn reconcile(&self, run: AgentRun) -> Result<AgentRun> {
        let active = matches!(
            run.status,
            AgentRunStatus::Queued | AgentRunStatus::Running | AgentRunStatus::CancelRequested
        );
        let Some(pid) = run.pid.filter(|_| active) else {
            return Ok(run);
        };
        if worker_alive(pid, &run.id) {
            return Ok(run);
        }
        // Only a run still active with that worker: the worker may have
        // recorded its result and exited between the read above and now.
        let error = format!(
            "worker process {pid} exited without reporting a result; see {}",
            run.log_path.display()
        );
        let now = now_i64();
        let failed = sqlx::query(
            "UPDATE agent_runs SET status = 'failed', error = ?, pid = NULL,
             completed_at_ms = ?, updated_at_ms = ? WHERE id = ? AND pid = ?
             AND status IN ('queued', 'running', 'cancel_requested')",
        )
        .bind(&error)
        .bind(now)
        .bind(now)
        .bind(&run.id)
        .bind(i64::from(pid))
        .execute(&self.pool)
        .await?
        .rows_affected();
        if failed > 0 {
            self.append_event(&run.id, "failed", json!({ "error": error }))
                .await?;
        }
        Ok(self.get_recorded(&run.id).await?.unwrap_or(run))
    }

    pub async fn children(&self, parent_run_id: &str) -> Result<Vec<AgentRun>> {
        let rows = sqlx::query(
            "SELECT * FROM agent_runs WHERE parent_run_id = ? ORDER BY created_at_ms ASC",
        )
        .bind(parent_run_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(run_from_row).collect()
    }

    pub async fn events(&self, run_id: &str, after: i64) -> Result<Vec<AgentRunEvent>> {
        let rows = sqlx::query(
            "SELECT sequence, run_id, timestamp_ms, kind, payload
             FROM agent_run_events WHERE run_id = ? AND sequence > ? ORDER BY sequence ASC",
        )
        .bind(run_id)
        .bind(after)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let payload: String = row.try_get("payload")?;
                Ok(AgentRunEvent {
                    sequence: row.try_get("sequence")?,
                    run_id: row.try_get("run_id")?,
                    timestamp_ms: row.try_get("timestamp_ms")?,
                    kind: row.try_get("kind")?,
                    payload: serde_json::from_str(&payload).unwrap_or_else(|_| json!({})),
                })
            })
            .collect()
    }

    pub async fn append_event(&self, run_id: &str, kind: &str, payload: Value) -> Result<i64> {
        let result = sqlx::query(
            "INSERT INTO agent_run_events (run_id, timestamp_ms, kind, payload) VALUES (?, ?, ?, ?)",
        )
        .bind(run_id)
        .bind(now_i64())
        .bind(kind)
        .bind(serde_json::to_string(&payload)?)
        .execute(&self.pool)
        .await?;
        Ok(result.last_insert_rowid())
    }

    pub async fn enqueue_message(&self, run_id: &str, role: &str, content: &str) -> Result<()> {
        if content.trim().is_empty() {
            bail!("agent message cannot be empty");
        }
        if self.get(run_id).await?.is_none() {
            bail!("agent run '{run_id}' not found");
        }
        sqlx::query(
            "INSERT INTO agent_run_messages (run_id, created_at_ms, role, content) VALUES (?, ?, ?, ?)",
        )
        .bind(run_id)
        .bind(now_i64())
        .bind(role)
        .bind(content)
        .execute(&self.pool)
        .await?;
        self.append_event(
            run_id,
            "message_queued",
            json!({"role": role, "content_chars": content.chars().count()}),
        )
        .await?;
        Ok(())
    }

    pub async fn drain_messages(&self, run_id: &str) -> Result<Vec<String>> {
        let mut transaction = self.pool.begin().await?;
        let rows = sqlx::query(
            "SELECT id, content FROM agent_run_messages
             WHERE run_id = ? AND consumed_at_ms IS NULL AND role != 'resume' ORDER BY id ASC",
        )
        .bind(run_id)
        .fetch_all(&mut *transaction)
        .await?;
        let ids = rows
            .iter()
            .map(|row| row.try_get::<i64, _>("id"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let messages = rows
            .iter()
            .map(|row| row.try_get::<String, _>("content"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for id in ids {
            sqlx::query("UPDATE agent_run_messages SET consumed_at_ms = ? WHERE id = ?")
                .bind(now_i64())
                .bind(id)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(messages)
    }

    /// Takes the instruction [`begin_resume`](Self::begin_resume) leaves for
    /// the worker: continue the session from its decided calls. Returns
    /// whether there was one; taking it consumes it.
    pub async fn take_resume(&self, run_id: &str) -> Result<bool> {
        let taken = sqlx::query(
            "UPDATE agent_run_messages SET consumed_at_ms = ?
             WHERE run_id = ? AND role = 'resume' AND consumed_at_ms IS NULL",
        )
        .bind(now_i64())
        .bind(run_id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(taken > 0)
    }

    /// Records the app and user the worker keeps its session and held calls
    /// under, so a decision or a cancel finds them.
    pub async fn record_identity(&self, id: &str, app_name: &str, user_id: &str) -> Result<()> {
        sqlx::query("UPDATE agent_runs SET app_name = ?, user_id = ? WHERE id = ?")
            .bind(app_name)
            .bind(user_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn record_launch(&self, id: &str, context: &LaunchContext) -> Result<()> {
        sqlx::query("UPDATE agent_runs SET launch_context = ? WHERE id = ?")
            .bind(serde_json::to_string(context)?)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The worker stopped with calls held for approval: the run waits for a
    /// person with `calls` (as [`AgentRun::pending_approvals`] shows them).
    ///
    /// Returns `false`, changing nothing, when the run is no longer running —
    /// a cancel arrived while the turn ran — so the caller clears the calls.
    pub async fn await_approval(&self, id: &str, calls: &[Value]) -> Result<bool> {
        let now = now_i64();
        let changed = sqlx::query(
            "UPDATE agent_runs SET status = 'awaiting_approval', pending_approvals = ?, pid = NULL,
             updated_at_ms = ? WHERE id = ? AND status = 'running'",
        )
        .bind(serde_json::to_string(calls)?)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if changed == 0 {
            return Ok(false);
        }
        self.append_event(
            id,
            "awaiting_approval",
            json!({ "count": calls.len(), "pending_approvals": calls }),
        )
        .await?;
        Ok(true)
    }

    /// Moves a waiting run to `queued` and leaves the worker the instruction
    /// to continue its session, in one transaction.
    ///
    /// Only one caller can win: a run that is not `awaiting_approval` (another
    /// process resumed or cancelled it first) is refused, so a decided call is
    /// never continued twice.
    ///
    /// # Errors
    ///
    /// Returns an error naming the run's state when it is not waiting.
    pub async fn begin_resume(&self, id: &str) -> Result<AgentRun> {
        let now = now_i64();
        let mut transaction = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE agent_runs SET status = 'queued', pending_approvals = NULL, error = NULL,
             updated_at_ms = ? WHERE id = ? AND status = 'awaiting_approval'",
        )
        .bind(now)
        .bind(id)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed == 0 {
            transaction.rollback().await?;
            let run = self
                .get(id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("agent run '{id}' not found"))?;
            return Err(not_waiting(&run));
        }
        sqlx::query(
            "INSERT INTO agent_run_messages (run_id, created_at_ms, role, content)
             VALUES (?, ?, 'resume', 'continue after the held calls were decided')",
        )
        .bind(id)
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        self.append_event(id, "resumed", json!({ "after": "approval" }))
            .await?;
        self.get(id).await?.context("resumed agent run disappeared")
    }

    /// The resumed worker could not be started: the run waits again, so
    /// `agents resume` can be tried once more and no decision is lost.
    pub async fn restore_awaiting(&self, id: &str, error: &str) -> Result<()> {
        sqlx::query(
            "UPDATE agent_runs SET status = 'awaiting_approval', error = ?, pid = NULL,
             completed_at_ms = NULL, updated_at_ms = ? WHERE id = ? AND status IN ('queued', 'failed')",
        )
        .bind(error)
        .bind(now_i64())
        .bind(id)
        .execute(&self.pool)
        .await?;
        self.append_event(id, "awaiting_approval", json!({ "resume_failed": error }))
            .await?;
        Ok(())
    }

    pub async fn set_process(&self, id: &str, pid: u32) -> Result<()> {
        let now = now_i64();
        let changed = sqlx::query(
            "UPDATE agent_runs SET pid = ?, status = 'running', started_at_ms = COALESCE(started_at_ms, ?), updated_at_ms = ?
             WHERE id = ? AND status IN ('queued', 'needs_input', 'completed', 'failed')",
        )
        .bind(i64::from(pid))
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if changed == 0 {
            bail!("agent run '{id}' is not launchable");
        }
        self.append_event(id, "started", json!({"pid": pid}))
            .await?;
        Ok(())
    }

    pub async fn complete(
        &self,
        id: &str,
        response: &str,
        provider: &str,
        model: &str,
    ) -> Result<()> {
        let now = now_i64();
        sqlx::query(
            "UPDATE agent_runs SET status = 'completed', response = ?, error = NULL,
             provider = ?, model = ?, pid = NULL, completed_at_ms = ?, updated_at_ms = ? WHERE id = ?",
        )
        .bind(response)
        .bind(provider)
        .bind(model)
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        self.append_event(
            id,
            "completed",
            json!({"provider": provider, "model": model, "response_chars": response.chars().count()}),
        )
        .await?;
        Ok(())
    }

    pub async fn fail(&self, id: &str, error: &str) -> Result<()> {
        let now = now_i64();
        sqlx::query(
            "UPDATE agent_runs SET status = 'failed', error = ?, pid = NULL,
             completed_at_ms = ?, updated_at_ms = ? WHERE id = ? AND status != 'cancelled'",
        )
        .bind(error)
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        self.append_event(id, "failed", json!({"error": error}))
            .await?;
        Ok(())
    }

    pub async fn request_cancel(&self, id: &str) -> Result<AgentRun> {
        let run = self
            .get(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("agent run '{id}' not found"))?;
        if run.status.is_terminal() {
            return Ok(run);
        }
        sqlx::query(
            "UPDATE agent_runs SET status = 'cancel_requested', updated_at_ms = ? WHERE id = ?",
        )
        .bind(now_i64())
        .bind(id)
        .execute(&self.pool)
        .await?;
        self.append_event(id, "cancel_requested", json!({"pid": run.pid}))
            .await?;
        Ok(run)
    }

    pub async fn mark_cancelled(&self, id: &str) -> Result<()> {
        let now = now_i64();
        sqlx::query(
            "UPDATE agent_runs SET status = 'cancelled', pid = NULL, pending_approvals = NULL,
             completed_at_ms = ?, updated_at_ms = ? WHERE id = ?",
        )
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        self.append_event(id, "cancelled", json!({})).await?;
        Ok(())
    }

    pub async fn prepare_continuation(&self, id: &str, message: &str) -> Result<Continuation> {
        let run = self
            .get(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("agent run '{id}' not found"))?;
        if run.status == AgentRunStatus::CancelRequested || run.status == AgentRunStatus::Cancelled
        {
            bail!(
                "agent run '{id}' is {}; retry it instead",
                run.status.label()
            );
        }
        self.enqueue_message(id, "user", message).await?;
        // A waiting run keeps the message for after its held calls: it is not
        // started again until a person decides them and resumes it.
        let launch_required = run.status.is_terminal() || run.status == AgentRunStatus::NeedsInput;
        if launch_required {
            sqlx::query(
                "UPDATE agent_runs SET status = 'queued', error = NULL, completed_at_ms = NULL, updated_at_ms = ? WHERE id = ?",
            )
            .bind(now_i64())
            .bind(id)
            .execute(&self.pool)
            .await?;
            self.append_event(id, "resumed", json!({})).await?;
        }
        Ok(Continuation {
            run: self
                .get(id)
                .await?
                .context("continued agent run disappeared")?,
            launch_required,
        })
    }

    pub async fn active_count(&self, parent_run_id: Option<&str>) -> Result<usize> {
        let row = if let Some(parent) = parent_run_id {
            sqlx::query(
                "SELECT COUNT(*) AS count FROM agent_runs WHERE parent_run_id = ? AND status IN ('queued','running','needs_input','awaiting_approval','cancel_requested')",
            )
            .bind(parent)
            .fetch_one(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT COUNT(*) AS count FROM agent_runs WHERE parent_run_id IS NULL AND status IN ('queued','running','needs_input','awaiting_approval','cancel_requested')",
            )
            .fetch_one(&self.pool)
            .await?
        };
        let count: i64 = row.try_get("count")?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// Waits until the run is terminal or waits for a person
    /// ([`AgentRunStatus::is_settled`]), so a run holding calls returns at
    /// once with its pending list instead of waiting out `timeout`.
    pub async fn wait_settled(&self, id: &str, timeout: Duration) -> Result<AgentRun> {
        let started = std::time::Instant::now();
        loop {
            let run = self
                .get(id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("agent run '{id}' not found"))?;
            if run.status.is_settled() {
                return Ok(run);
            }
            if started.elapsed() >= timeout {
                bail!("timed out waiting for agent run '{id}'");
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
}

/// Why a run that is not waiting for approval cannot be resumed.
fn not_waiting(run: &AgentRun) -> anyhow::Error {
    crate::error::input_error(format!(
        "agent run '{}' is {}, not awaiting approval; nothing to resume{}",
        run.id,
        run.status.label(),
        if run.status.is_terminal() {
            " (`zavora-cli agents retry` starts it over as a new run)"
        } else {
            ""
        }
    ))
}

#[derive(Debug, Clone)]
pub struct LaunchOptions<'a> {
    pub cfg: &'a RuntimeConfig,
    pub always_approve: bool,
}

pub async fn launch_worker(
    store: &AgentRunStore,
    run: &AgentRun,
    options: LaunchOptions<'_>,
) -> Result<u32> {
    let context = LaunchContext::of(options.cfg).await;
    launch_with(store, run, options, context).await
}

/// Starts the worker of a run whose held calls a person has decided, on the
/// same session, agent, workspace (or worktree) and launch context, so the
/// decided calls run or are refused before the model goes on.
///
/// A person must have decided every held call first: a run with an
/// undecided call is refused, as is one whose session no longer holds a
/// call. Of several callers only one resumes the run
/// ([`AgentRunStore::begin_resume`]); when the worker cannot be started the
/// run waits again. Folder trust is the stricter of the launch's and this
/// process's, so revoking trust in between is honoured.
///
/// # Errors
///
/// Returns an error when the run is not waiting, a call is undecided, the
/// session has nothing to resume, or the worker cannot be started.
pub async fn resume_run(store: &AgentRunStore, id: &str, cfg: &RuntimeConfig) -> Result<AgentRun> {
    let run = store
        .get(id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("agent run '{id}' not found"))?;
    if run.status != AgentRunStatus::AwaitingApproval {
        return Err(not_waiting(&run));
    }
    {
        let worker = worker_config(cfg, &run);
        // First, so a call kept under the key of an earlier 2.2.0 build is
        // held again under the run's project and counted as undecided below.
        let sessions = crate::session::build_session_service(&worker).await?;
        let resumable = crate::governed::held::resumable(&worker, &sessions).await;
        let undecided = crate::governed::held::pending(&worker).await?;
        if !undecided.is_empty() {
            // Exit 20, as `approvals resume` ends for the same state.
            return Err(anyhow::anyhow!(
                "{}: agent run '{id}' still has {} call(s) waiting for a decision; list them \
                 with `zavora-cli approvals list --run {id}`, approve or deny each with \
                 `zavora-cli approvals approve N --run {id}` (or `deny`), then run \
                 `zavora-cli agents resume {id}`",
                crate::governed::held::HELD_MESSAGE,
                undecided.len()
            ));
        }
        resumable?;
    }
    let mut context = match run.launch.clone() {
        Some(context) => context,
        None => LaunchContext::of(cfg).await,
    };
    context.trusted = context.trusted && process_trusts_folder();
    let run = store.begin_resume(id).await?;
    let options = LaunchOptions {
        cfg,
        always_approve: false,
    };
    if let Err(error) = launch_with(store, &run, options, context).await {
        store.restore_awaiting(id, &error.to_string()).await?;
        return Err(error);
    }
    store
        .get(id)
        .await?
        .context("resumed agent run disappeared")
}

/// The run a `/runs` or `/permissions` argument of the form `decide RUN_ID`
/// names.
///
/// # Example
///
/// ```
/// use zavora_cli::agent_supervisor::decide_target;
///
/// assert_eq!(decide_target("decide ar-1-2-3"), Some("ar-1-2-3"));
/// assert_eq!(decide_target("list"), None);
/// ```
pub fn decide_target(argument: &str) -> Option<&str> {
    let (verb, run_id) = argument.trim().split_once(char::is_whitespace)?;
    let run_id = run_id.trim();
    (verb.eq_ignore_ascii_case("decide") && !run_id.is_empty()).then_some(run_id)
}

/// `/runs decide RUN` and `/permissions decide RUN`: each call the run holds
/// is shown on the approval card a foreground call gets (secrets redacted,
/// the reviewer's note included) and decided by the person's answer; once no
/// call is left undecided the run is resumed. Returns what happened, for the
/// transcript.
///
/// The card's `y` and `t` approve the one call; `n` denies it. A held call is
/// decided one call at a time, so no answer here grants anything further.
pub async fn decide_run_interactively(
    store: &AgentRunStore,
    run_id: &str,
    cfg: &RuntimeConfig,
) -> String {
    {
        match decide_run_calls(store, run_id, cfg).await {
            Ok(message) => message,
            Err(error) => format!("Could not decide run `{run_id}`: {error}"),
        }
    }
}

async fn decide_run_calls(
    store: &AgentRunStore,
    run_id: &str,
    cfg: &RuntimeConfig,
) -> Result<String> {
    use crate::approval_card::{ApprovalDecision, CardOptions, ask_person_card};
    use crate::governed::held;
    let run = store
        .get(run_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("agent run '{run_id}' not found"))?;
    if run.status != AgentRunStatus::AwaitingApproval {
        return Ok(format!(
            "Run `{run_id}` is {}; it is not waiting for approval.",
            run.status.label()
        ));
    }
    let worker = worker_config(cfg, &run);
    let calls = with_recorded_notes(held::pending_json(&held::pending(&worker).await?), &run);
    let (mut approved, mut denied) = (0usize, 0usize);
    for call in &calls {
        let tool = call["tool"].as_str().unwrap_or("?");
        let (args, _) = crate::guardrail::secrets::redact_json(&call["args"]);
        let mut detail = format!(
            "Background run {run_id} ({}) in {} is waiting on this call:\n{tool}\n{}",
            run.agent,
            worker.project_root.display(),
            serde_json::to_string_pretty(&args).unwrap_or_else(|_| args.to_string())
        );
        if let Some(directory) = call["directory"].as_str() {
            detail.push_str(&format!("\n\nHeld in {directory}"));
            let paths = call["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                detail.push_str(&format!("; it acts on {}", paths.join(", ")));
            }
            detail.push('.');
        }
        if let Some(note) = call["reviewer"].as_str() {
            detail.push_str(&format!(
                "\n\nThe approval reviewer passed this call to you: {note}"
            ));
        }
        detail.push_str(
            "\n\ny (or t) approves this one call, n denies it; the run continues once every \
             call is decided.",
        );
        let answer = ask_person_card(&run.agent, tool, &detail, CardOptions::default()).await;
        let approve = matches!(
            answer.decision,
            ApprovalDecision::AllowOnce
                | ApprovalDecision::TrustSession
                | ApprovalDecision::RememberUser
        );
        let id = call["id"].as_str().unwrap_or_default();
        held::decide_listed(
            &worker,
            id,
            approve,
            (!approve).then_some("denied by the person in the Workspace"),
            &format!("list --run {run_id}"),
        )
        .await?;
        if approve {
            approved += 1;
        } else {
            denied += 1;
        }
    }
    let decided =
        format!("Approved {approved} and denied {denied} held call(s) of run `{run_id}`.");
    let left = held::pending(&worker).await?.len();
    if left > 0 {
        return Ok(format!(
            "{decided} {left} call(s) still wait for a decision."
        ));
    }
    let resumed = resume_run(store, run_id, cfg).await?;
    Ok(format!(
        "{decided} The run continues ({}); `/runs` shows its state.",
        resumed.status.label()
    ))
}

/// The project a run's worker holds calls in: the one its workspace (or
/// worktree) belongs to, as the worker, started there, finds it.
pub fn run_project(run: &AgentRun) -> PathBuf {
    crate::governance::trust::project_root(&run.workspace)
}

/// `cfg` as the run's worker has it: the worker's session in the supervisor's
/// session database, under the app and user the worker recorded, as its agent.
pub fn worker_config(cfg: &RuntimeConfig, run: &AgentRun) -> RuntimeConfig {
    let mut worker = cfg.clone();
    worker.project_root = run_project(run);
    // The worker starts in the run's workspace, where its calls are held.
    worker.work_dir = run
        .workspace
        .canonicalize()
        .unwrap_or_else(|_| run.workspace.clone());
    worker.session_backend = crate::cli::SessionBackend::Sqlite;
    worker.session_db_url = default_agent_session_url();
    worker.session_id = run.session_id.clone();
    worker.agent_name = run.agent.clone();
    if let Some(app_name) = &run.app_name {
        worker.app_name = app_name.clone();
    }
    if let Some(user_id) = &run.user_id {
        worker.user_id = user_id.clone();
    }
    worker
}

async fn launch_with(
    store: &AgentRunStore,
    run: &AgentRun,
    options: LaunchOptions<'_>,
    context: LaunchContext,
) -> Result<u32> {
    // The run's record can come from a run store a repository shipped, so the
    // log goes where Zavora names it for the run, not where the record says.
    let log_path = run_log_path(&run.workspace, &run.id)?;
    if let Some(parent) = log_path.parent() {
        crate::state_dir::create(&run.workspace).with_context(|| {
            format!(
                "failed to create the .zavora directory in '{}'",
                run.workspace.display()
            )
        })?;
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create agent log directory '{}'",
                parent.display()
            )
        })?;
    }
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("failed to open agent log '{}'", log_path.display()))?;
    let stderr = stdout.try_clone()?;
    let executable = std::env::current_exe().context("failed to resolve Zavora executable")?;
    let config_path = absolute_from(
        &std::env::current_dir()?,
        Path::new(&options.cfg.config_path),
    );
    // The worker continues this process's work, so it inherits this process's
    // folder trust: an explicit config file is passed as is; a trusted folder's
    // project file is passed as the project layer, with --trust; an untrusted
    // folder's file is not passed, and the worker skips it as this process did.
    let explicit_config = crate::config::config_path_is_explicit();
    let trusted = context.trusted;
    // `resume_run` relaunches a waiting run with the context it started with.
    store.record_launch(&run.id, &context).await?;
    let mut command = Command::new(executable);
    command
        .args(worker_args(
            explicit_config.then_some(config_path.as_path()),
            trusted,
            &options.cfg.profile,
            &run.id,
        ))
        .current_dir(&run.workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .env("ZAVORA_AGENT_RUNS_DB", store.url())
        .env("ZAVORA_SESSION_BACKEND", "sqlite")
        .env("ZAVORA_SESSION_DB_URL", default_agent_session_url())
        .env("ZAVORA_SESSION_ID", &run.session_id)
        .env("ZAVORA_SUPERVISOR_RUN_ID", &run.id)
        .env("ZAVORA_WORKER_PROVIDER", &context.worker_provider)
        .env("ZAVORA_WORKER_MODEL", &context.worker_model)
        // The parent's planner route, so a worker started with `--provider`
        // plans on the same provider instead of detecting one again.
        .env("ZAVORA_PLANNER_PROVIDER", &context.planner_provider)
        .env("ZAVORA_PLANNER_MODEL", &context.planner_model);
    // The worker continues this session's work in its current mode, and keeps
    // this process's approval reviewer choice and route.
    if let Some(mode) = &context.mode {
        command.env("ZAVORA_MODE", mode);
    }
    if let Some(enabled) = context.reviewer {
        command.env("ZAVORA_REVIEWER", if enabled { "true" } else { "false" });
    }
    if let Some(provider) = &context.reviewer_provider {
        command.env("ZAVORA_REVIEWER_PROVIDER", provider);
    }
    if let Some(model) = &context.reviewer_model {
        command.env("ZAVORA_REVIEWER_MODEL", model);
    }
    if !explicit_config && trusted {
        command.env(crate::config::PROJECT_CONFIG_ENV, &config_path);
    }
    if options.always_approve {
        command.arg("--always-approve");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let error =
                anyhow::Error::new(error).context("failed to launch supervised agent worker");
            store.fail(&run.id, &error.to_string()).await?;
            return Err(error);
        }
    };
    let pid = child.id();
    if let Err(error) = store.set_process(&run.id, pid).await {
        let _ = child.kill();
        store.fail(&run.id, &error.to_string()).await?;
        return Err(error);
    }
    Ok(pid)
}

pub async fn cancel_run(store: &AgentRunStore, id: &str) -> Result<AgentRun> {
    let original = store.request_cancel(id).await?;
    if original.status.is_terminal() {
        return Ok(original);
    }
    if let Some(pid) = original.pid
        && !terminate_pid(pid, id)?
    {
        store
            .append_event(
                id,
                "process_identity_mismatch",
                json!({"pid": pid, "action": "signal_refused"}),
            )
            .await?;
    }
    store.mark_cancelled(id).await?;
    clear_held_calls(store, &original).await?;
    store
        .get(id)
        .await?
        .context("cancelled agent run disappeared")
}

/// A cancelled run leaves nothing held: each call its worker held is closed as
/// denied and the decision consumed, so no listing shows it and no later run
/// takes it.
async fn clear_held_calls(store: &AgentRunStore, run: &AgentRun) -> Result<()> {
    if let (Some(app_name), Some(user_id)) = (&run.app_name, &run.user_id) {
        let cleared = crate::governed::held::clear(
            app_name,
            user_id,
            &run.session_id,
            &run_project(run),
            "the agent run was cancelled",
        )
        .await?;
        if cleared > 0 {
            store
                .append_event(&run.id, "held_calls_cleared", json!({ "count": cleared }))
                .await?;
        }
    }
    Ok(())
}

pub fn remove_worktree(run: &AgentRun, force: bool) -> Result<()> {
    let Some(path) = run.worktree_path.as_deref() else {
        bail!("agent run '{}' does not own a worktree", run.id);
    };
    if !force {
        bail!("worktree removal is destructive; re-run with --force");
    }
    let git_root = git_root(&run.workspace).or_else(|_| git_root(path))?;
    let output = Command::new("git")
        .args(["worktree", "remove", "--force"])
        .arg(path)
        .current_dir(git_root)
        .output()
        .context("failed to invoke git worktree remove")?;
    if !output.status.success() {
        bail!(
            "git worktree remove failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub fn default_store_url() -> String {
    std::env::var("ZAVORA_AGENT_RUNS_DB")
        .unwrap_or_else(|_| "sqlite://.zavora/agent-runs.db".to_string())
}

pub fn default_agent_session_url() -> String {
    let configured = std::env::var("ZAVORA_AGENT_SESSION_DB")
        .or_else(|_| std::env::var("ZAVORA_SESSION_DB_URL"))
        .unwrap_or_else(|_| "sqlite://.zavora/agent-sessions.db".to_string());
    absolute_sqlite_url(&configured).unwrap_or(configured)
}

fn absolute_sqlite_url(url: &str) -> Result<String> {
    let Some(path) = crate::session::sqlite_path_from_url(url) else {
        return Ok(url.to_string());
    };
    if path.is_absolute() {
        return Ok(url.to_string());
    }
    let absolute = std::env::current_dir()?.join(path);
    Ok(format!("sqlite://{}", absolute.display()))
}

fn provision_worktree(workspace: &Path, run_id: &str) -> Result<PathBuf> {
    let root = git_root(workspace)?;
    let repo_name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repository");
    let digest = format!("{:x}", md5::compute(root.to_string_lossy().as_bytes()));
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is required to create a durable worktree")?;
    let path = home
        .join(".zavora/worktrees")
        .join(format!("{repo_name}-{}", &digest[..8]))
        .join(run_id);
    if path.exists() {
        bail!("worktree path '{}' already exists", path.display());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let output = Command::new("git")
        .args(["worktree", "add", "--detach"])
        .arg(&path)
        .arg("HEAD")
        .current_dir(&root)
        .output()
        .context("failed to invoke git worktree add")?;
    if !output.status.success() {
        bail!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(path)
}

fn git_root(workspace: &Path) -> Result<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(workspace)
        .output()
        .context("failed to inspect git workspace")?;
    if !output.status.success() {
        bail!("worktree isolation requires a git repository");
    }
    Ok(PathBuf::from(
        String::from_utf8(output.stdout)?.trim().to_string(),
    ))
}

/// Arguments that start a detached worker for one run.
fn worker_args(
    config_path: Option<&Path>,
    trust: bool,
    profile: &str,
    run_id: &str,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if let Some(config_path) = config_path {
        args.push("--config-path".into());
        args.push(config_path.as_os_str().to_os_string());
    }
    if trust {
        args.push("--trust".into());
    }
    args.extend::<[std::ffi::OsString; 9]>([
        "--profile".into(),
        profile.into(),
        "--output-format".into(),
        "stream-json".into(),
        "--no-stdin".into(),
        "agents".into(),
        "worker".into(),
        "--run-id".into(),
        run_id.into(),
    ]);
    args
}

/// True when `pid` is still this run's worker. A pid the operating system has
/// reused for another program does not count.
#[cfg(unix)]
fn worker_alive(pid: u32, run_id: &str) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()
        .is_ok_and(|inspection| {
            inspection.status.success()
                && String::from_utf8_lossy(&inspection.stdout)
                    .contains(&format!("worker --run-id {run_id}"))
        })
}

/// Process identity cannot be inspected the same way here, so a recorded
/// worker is assumed alive and only an explicit cancel ends it.
#[cfg(not(unix))]
fn worker_alive(_pid: u32, _run_id: &str) -> bool {
    true
}

#[cfg(unix)]
fn terminate_pid(pid: u32, run_id: &str) -> Result<bool> {
    let inspection = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()
        .context("failed to inspect supervised agent worker")?;
    if !inspection.status.success() {
        return Ok(false);
    }
    let command = String::from_utf8_lossy(&inspection.stdout);
    let marker = format!("worker --run-id {run_id}");
    if !command.contains(&marker) {
        return Ok(false);
    }
    let pid = i32::try_from(pid).context("worker pid exceeds platform range")?;
    let result = unsafe { libc::kill(pid, libc::SIGTERM) };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error).context("failed to terminate supervised agent worker");
        }
    }
    Ok(true)
}

#[cfg(not(unix))]
fn terminate_pid(pid: u32, _run_id: &str) -> Result<bool> {
    let status = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T"])
        .status()
        .context("failed to invoke taskkill")?;
    if !status.success() {
        bail!("taskkill failed for worker pid {pid}");
    }
    Ok(true)
}

fn run_from_row(row: sqlx::sqlite::SqliteRow) -> Result<AgentRun> {
    let status: String = row.try_get("status")?;
    let depth: i64 = row.try_get("depth")?;
    let pid: Option<i64> = row.try_get("pid")?;
    Ok(AgentRun {
        id: row.try_get("id")?,
        parent_run_id: row.try_get("parent_run_id")?,
        parent_session_id: row.try_get("parent_session_id")?,
        session_id: row.try_get("session_id")?,
        agent: row.try_get("agent")?,
        task: row.try_get("task")?,
        status: AgentRunStatus::parse(&status)?,
        depth: u32::try_from(depth).context("invalid stored agent depth")?,
        workspace: PathBuf::from(row.try_get::<String, _>("workspace")?),
        worktree_path: row
            .try_get::<Option<String>, _>("worktree_path")?
            .map(PathBuf::from),
        provider: row.try_get("provider")?,
        model: row.try_get("model")?,
        pid: pid
            .map(u32::try_from)
            .transpose()
            .context("invalid stored worker pid")?,
        log_path: PathBuf::from(row.try_get::<String, _>("log_path")?),
        response: row.try_get("response")?,
        error: row.try_get("error")?,
        retry_of: row.try_get("retry_of")?,
        created_at_ms: row.try_get("created_at_ms")?,
        started_at_ms: row.try_get("started_at_ms")?,
        completed_at_ms: row.try_get("completed_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
        pending_approvals: row
            .try_get::<Option<String>, _>("pending_approvals")?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default(),
        app_name: row.try_get("app_name")?,
        user_id: row.try_get("user_id")?,
        launch: row
            .try_get::<Option<String>, _>("launch_context")?
            .and_then(|text| serde_json::from_str(&text).ok()),
    })
}

/// `<workspace>/.zavora/agent-runs/<id>.jsonl`, refused when the id is not a
/// plain name or a link lies on the way.
///
/// # Errors
///
/// Returns an error when `id` holds anything but letters, digits, `-` and `_`,
/// or `.zavora`, `agent-runs` or the log itself is a link.
pub(crate) fn run_log_path(workspace: &Path, id: &str) -> Result<PathBuf> {
    let plain = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if !plain {
        anyhow::bail!("agent run id '{id}' is not a plain name, so no log is written for it");
    }
    let dir = workspace.join(".zavora");
    let runs = dir.join("agent-runs");
    let path = runs.join(format!("{id}.jsonl"));
    for step in [&dir, &runs, &path] {
        if std::fs::symlink_metadata(step).is_ok_and(|meta| meta.file_type().is_symlink()) {
            anyhow::bail!(
                "'{}' is a link, so the agent run log is not written through it",
                step.display()
            );
        }
    }
    Ok(path)
}

fn new_run_id() -> String {
    format!(
        "ar-{}-{}-{}",
        unix_ms_now(),
        std::process::id(),
        NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed)
    )
}

fn now_i64() -> i64 {
    i64::try_from(unix_ms_now()).unwrap_or(i64::MAX)
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn absolute_from(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> (tempfile::TempDir, AgentRunStore) {
        let temp = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", temp.path().join("runs.db").display());
        let store = AgentRunStore::open(&url).await.unwrap();
        (temp, store)
    }

    /// A run record names its log, but the log is written only where Zavora
    /// names it: a plain run id under the workspace's `agent-runs`, no link.
    #[test]
    fn run_logs_stay_in_the_runs_directory() {
        let temp = tempfile::tempdir().unwrap();
        let runs = temp.path().join(".zavora").join("agent-runs");
        assert_eq!(
            run_log_path(temp.path(), "ar-1-2-3")
                .unwrap()
                .components()
                .collect::<PathBuf>(),
            runs.join("ar-1-2-3.jsonl")
                .components()
                .collect::<PathBuf>()
        );
        for id in ["../../escape", "a/b", "", "a.b"] {
            assert!(run_log_path(temp.path(), id).is_err(), "{id:?}");
        }
        #[cfg(unix)]
        {
            std::fs::create_dir_all(&runs).unwrap();
            let target = temp.path().join("elsewhere.txt");
            std::os::unix::fs::symlink(&target, runs.join("ar-9.jsonl")).unwrap();
            assert!(run_log_path(temp.path(), "ar-9").is_err());
        }
    }

    /// D-M1: a worker that exits without recording a result (the spawn used a
    /// flag the CLI does not accept) must not leave its run `running` forever.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_whose_worker_died_is_reported_failed() {
        let (temp, store) = store().await;
        let run = store
            .create_run(
                NewAgentRun {
                    parent_run_id: None,
                    parent_session_id: "parent-session".into(),
                    agent: "reviewer_agent".into(),
                    task: "review".into(),
                    workspace: temp.path().into(),
                    worktree: false,
                    retry_of: None,
                },
                &SupervisorPolicy::default(),
            )
            .await
            .unwrap();
        let mut exited = std::process::Command::new("true").spawn().unwrap();
        let pid = exited.id();
        exited.wait().unwrap();
        store.set_process(&run.id, pid).await.unwrap();

        let reported = store.get(&run.id).await.unwrap().unwrap();
        assert_eq!(reported.status, AgentRunStatus::Failed);
        assert!(
            reported
                .error
                .as_deref()
                .is_some_and(|error| error.contains("exited without reporting a result")),
            "{reported:?}"
        );
    }

    /// A worker that records its result and exits while another process reads
    /// the run stays completed: the reader's stale copy must not turn it into
    /// "exited without reporting a result".
    #[cfg(unix)]
    #[tokio::test]
    async fn a_result_recorded_before_the_worker_exits_is_kept() {
        let (temp, store) = store().await;
        let run = store
            .create_run(
                NewAgentRun {
                    parent_run_id: None,
                    parent_session_id: "parent-session".into(),
                    agent: "reviewer_agent".into(),
                    task: "review".into(),
                    workspace: temp.path().into(),
                    worktree: false,
                    retry_of: None,
                },
                &SupervisorPolicy::default(),
            )
            .await
            .unwrap();
        let mut exited = std::process::Command::new("true").spawn().unwrap();
        let pid = exited.id();
        exited.wait().unwrap();
        store.set_process(&run.id, pid).await.unwrap();
        // A reader's copy from while the worker ran, then the worker's result.
        let stale = store.get_recorded(&run.id).await.unwrap().unwrap();
        assert_eq!(stale.status, AgentRunStatus::Running, "{stale:?}");
        store
            .complete(&run.id, "done", "anthropic", "mock")
            .await
            .unwrap();

        let reconciled = store.reconcile(stale).await.unwrap();
        assert_eq!(
            reconciled.status,
            AgentRunStatus::Completed,
            "{reconciled:?}"
        );
        assert_eq!(reconciled.response.as_deref(), Some("done"));
        assert!(reconciled.error.is_none(), "{reconciled:?}");
    }

    /// D-M1: the worker is launched with arguments the CLI accepts. It used to
    /// pass `--config`, which clap rejects, so every worker exited at once.
    #[test]
    fn the_worker_command_parses() {
        use clap::Parser;
        let mut argv = vec![std::ffi::OsString::from("zavora-cli")];
        argv.extend(worker_args(
            Some(Path::new("/tmp/config.toml")),
            true,
            "default",
            "ar-1",
        ));
        let parsed = crate::cli::Cli::try_parse_from(argv);
        assert!(parsed.is_ok(), "{:?}", parsed.err());
        assert!(parsed.unwrap().trust);

        // An untrusted parent passes neither a config file nor --trust.
        let mut argv = vec![std::ffi::OsString::from("zavora-cli")];
        argv.extend(worker_args(None, false, "default", "ar-1"));
        assert!(
            !argv
                .iter()
                .any(|arg| arg == "--config-path" || arg == "--trust")
        );
        assert!(crate::cli::Cli::try_parse_from(argv).is_ok());
    }

    #[tokio::test]
    async fn run_graph_messages_and_events_round_trip() {
        let (temp, store) = store().await;
        let parent = store
            .create_run(
                NewAgentRun {
                    parent_run_id: None,
                    parent_session_id: "parent-session".into(),
                    agent: "developer_agent".into(),
                    task: "inspect".into(),
                    workspace: temp.path().into(),
                    worktree: false,
                    retry_of: None,
                },
                &SupervisorPolicy::default(),
            )
            .await
            .unwrap();
        let child = store
            .create_run(
                NewAgentRun {
                    parent_run_id: Some(parent.id.clone()),
                    parent_session_id: parent.session_id.clone(),
                    agent: "reviewer_agent".into(),
                    task: "review".into(),
                    workspace: temp.path().into(),
                    worktree: false,
                    retry_of: None,
                },
                &SupervisorPolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(child.depth, 1);
        assert_eq!(store.children(&parent.id).await.unwrap().len(), 1);
        assert_eq!(store.drain_messages(&child.id).await.unwrap(), ["review"]);
        assert!(!store.events(&child.id, 0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn depth_and_active_limits_are_enforced() {
        let (temp, store) = store().await;
        let policy = SupervisorPolicy {
            max_depth: 0,
            max_active_children: 1,
        };
        let first = store
            .create_run(
                NewAgentRun {
                    parent_run_id: None,
                    parent_session_id: "s".into(),
                    agent: "one".into(),
                    task: "one".into(),
                    workspace: temp.path().into(),
                    worktree: false,
                    retry_of: None,
                },
                &policy,
            )
            .await
            .unwrap();
        let second = store
            .create_run(
                NewAgentRun {
                    parent_run_id: None,
                    parent_session_id: "s".into(),
                    agent: "two".into(),
                    task: "two".into(),
                    workspace: temp.path().into(),
                    worktree: false,
                    retry_of: None,
                },
                &policy,
            )
            .await;
        // A limit the person set: an input error (exit 42) saying what to do.
        let error = second.unwrap_err();
        assert!(
            error.to_string().contains("active child limit")
                && error.to_string().contains("ZAVORA_AGENT_MAX_ACTIVE"),
            "{error}"
        );
        assert_eq!(
            crate::error::categorize_error(&error),
            crate::error::ErrorCategory::Input
        );
        store.mark_cancelled(&first.id).await.unwrap();
    }

    #[tokio::test]
    async fn followups_queue_while_busy_and_resume_terminal_sessions() {
        let (temp, store) = store().await;
        let run = store
            .create_run(
                NewAgentRun {
                    parent_run_id: None,
                    parent_session_id: "s".into(),
                    agent: "developer_agent".into(),
                    task: "first".into(),
                    workspace: temp.path().into(),
                    worktree: false,
                    retry_of: None,
                },
                &SupervisorPolicy::default(),
            )
            .await
            .unwrap();
        let queued = store.prepare_continuation(&run.id, "second").await.unwrap();
        assert!(!queued.launch_required);
        assert_eq!(
            store.drain_messages(&run.id).await.unwrap(),
            ["first", "second"]
        );
        store
            .complete(&run.id, "done", "test", "test-model")
            .await
            .unwrap();
        let resumed = store.prepare_continuation(&run.id, "third").await.unwrap();
        assert!(resumed.launch_required);
        assert_eq!(resumed.run.session_id, run.session_id);
        assert_eq!(resumed.run.status, AgentRunStatus::Queued);
    }

    async fn running_run(store: &AgentRunStore, workspace: &Path) -> AgentRun {
        let run = store
            .create_run(
                NewAgentRun {
                    parent_run_id: None,
                    parent_session_id: "s".into(),
                    agent: "developer_agent".into(),
                    task: "edit".into(),
                    workspace: workspace.into(),
                    worktree: false,
                    retry_of: None,
                },
                &SupervisorPolicy::default(),
            )
            .await
            .unwrap();
        // Running with no recorded pid, so no process check marks it failed.
        sqlx::query("UPDATE agent_runs SET status = 'running' WHERE id = ?")
            .bind(&run.id)
            .execute(&store.pool)
            .await
            .unwrap();
        run
    }

    fn held_call() -> Vec<Value> {
        vec![json!({
            "number": 1, "id": "abc", "tool": "write_file",
            "args": {"path": "held.txt"}, "requested_at": "2026-12-07T00:00:00Z",
            "reviewer": "a person should look"
        })]
    }

    /// running → awaiting_approval → queued (once) → awaiting again when the
    /// worker cannot start; messages wait; waiting returns at once.
    #[tokio::test]
    async fn a_held_run_waits_for_a_person_and_resumes_once() {
        let (temp, store) = store().await;
        let run = running_run(&store, temp.path()).await;

        assert!(store.await_approval(&run.id, &held_call()).await.unwrap());
        let waiting = store.get(&run.id).await.unwrap().unwrap();
        assert_eq!(waiting.status, AgentRunStatus::AwaitingApproval);
        assert_eq!(waiting.pending_approvals, held_call());
        assert!(waiting.status.is_settled() && !waiting.status.is_terminal());
        assert_eq!(status_text(&waiting), "awaiting_approval (1 held)");
        assert_eq!(store.active_count(None).await.unwrap(), 1);
        let markdown = format_runs_markdown(std::slice::from_ref(&waiting));
        assert!(markdown.contains("/runs decide") && markdown.contains("a person should look"));

        let started = std::time::Instant::now();
        let settled = store
            .wait_settled(&run.id, Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(settled.status, AgentRunStatus::AwaitingApproval);
        assert!(started.elapsed() < Duration::from_secs(5));

        // A follow-up is kept for after the decision; nothing is launched.
        let queued = store.prepare_continuation(&run.id, "later").await.unwrap();
        assert!(!queued.launch_required);
        assert_eq!(queued.run.status, AgentRunStatus::AwaitingApproval);

        let resumed = store.begin_resume(&run.id).await.unwrap();
        assert_eq!(resumed.status, AgentRunStatus::Queued);
        assert!(resumed.pending_approvals.is_empty());
        let second = store.begin_resume(&run.id).await.unwrap_err().to_string();
        assert!(second.contains("not awaiting approval"), "{second}");

        // The worker takes the instruction once; other messages stay ordinary.
        assert!(store.take_resume(&run.id).await.unwrap());
        assert!(!store.take_resume(&run.id).await.unwrap());
        assert_eq!(
            store.drain_messages(&run.id).await.unwrap(),
            ["edit", "later"]
        );

        // A worker that could not start leaves the run waiting again.
        store
            .restore_awaiting(&run.id, "spawn failed")
            .await
            .unwrap();
        let again = store.get(&run.id).await.unwrap().unwrap();
        assert_eq!(again.status, AgentRunStatus::AwaitingApproval);
        assert_eq!(again.error.as_deref(), Some("spawn failed"));
        let kinds = store
            .events(&run.id, 0)
            .await
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>();
        assert!(
            kinds.contains(&"awaiting_approval".to_string())
                && kinds.contains(&"resumed".to_string()),
            "{kinds:?}"
        );
    }

    /// A run that is not running (a cancel arrived during the turn) is not
    /// parked; a cancelled run lists no held call.
    #[tokio::test]
    async fn only_a_running_run_parks_and_a_cancel_clears_the_list() {
        let (temp, store) = store().await;
        let run = running_run(&store, temp.path()).await;
        store.request_cancel(&run.id).await.unwrap();
        assert!(!store.await_approval(&run.id, &held_call()).await.unwrap());

        let other = running_run(&store, temp.path()).await;
        assert!(store.await_approval(&other.id, &held_call()).await.unwrap());
        let cancelled = cancel_run(&store, &other.id).await.unwrap();
        assert_eq!(cancelled.status, AgentRunStatus::Cancelled);
        assert!(cancelled.pending_approvals.is_empty());
        assert!(store.begin_resume(&other.id).await.is_err());
    }

    /// A store written before held calls gains the new columns on open.
    #[tokio::test]
    async fn an_older_store_gains_the_held_call_columns() {
        let temp = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", temp.path().join("old.db").display());
        let pool = SqlitePoolOptions::new()
            .connect(&format!("{url}?mode=rwc"))
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE agent_runs (id TEXT PRIMARY KEY, parent_run_id TEXT,
             parent_session_id TEXT NOT NULL, session_id TEXT NOT NULL, agent TEXT NOT NULL,
             task TEXT NOT NULL, status TEXT NOT NULL, depth INTEGER NOT NULL,
             workspace TEXT NOT NULL, worktree_path TEXT, provider TEXT, model TEXT, pid INTEGER,
             log_path TEXT NOT NULL, response TEXT, error TEXT, retry_of TEXT,
             created_at_ms INTEGER NOT NULL, started_at_ms INTEGER, completed_at_ms INTEGER,
             updated_at_ms INTEGER NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_runs VALUES ('ar-old', NULL, 's', 'agent-session-ar-old', 'a', 't',
             'completed', 0, '/tmp', NULL, NULL, NULL, NULL, '/tmp/log', 'ok', NULL, NULL, 1, 1, 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let store = AgentRunStore::open(&url).await.unwrap();
        let old = store.get("ar-old").await.unwrap().unwrap();
        assert_eq!(old.status, AgentRunStatus::Completed);
        assert!(old.pending_approvals.is_empty() && old.launch.is_none());
        store
            .record_identity("ar-old", "app", "user")
            .await
            .unwrap();
        assert_eq!(
            store
                .get("ar-old")
                .await
                .unwrap()
                .unwrap()
                .app_name
                .as_deref(),
            Some("app")
        );
    }

    #[test]
    fn decide_names_a_run() {
        assert_eq!(decide_target("decide ar-1"), Some("ar-1"));
        assert_eq!(decide_target("  DECIDE   ar-2 "), Some("ar-2"));
        assert_eq!(decide_target("decide"), None);
        assert_eq!(decide_target("revoke 1"), None);
    }

    #[test]
    fn interactive_spawn_parser_supports_worktrees_and_quoted_tasks() {
        let request =
            parse_spawn_request("@developer_agent --worktree 'implement the focused change'")
                .unwrap();
        assert_eq!(request.agent, "developer_agent");
        assert_eq!(request.task, "implement the focused change");
        assert!(request.worktree);
    }
}
