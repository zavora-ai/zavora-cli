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
//! A decision answers its call in every mode ([`DecidedCalls`]): a denied call
//! never runs, whatever mode or approval flags the session continues with, and
//! a call waiting for a decision is answered only by it. A decision ends with
//! the hold it was given for: once the session no longer holds the call, the
//! next run of the session drops it before anything can use it ([`runs_here`]).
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
//! listed or decided; resuming its run in its project holds the call again
//! under the project's key ([`resumable`]), and the resume stops there so the
//! call is listed and decided as any other.
//!
//! The file tools resolve a relative path against the working directory, which
//! may be a subdirectory of the project. Each held call records the canonical
//! directory it was held in ([`RuntimeConfig::work_dir`]), and only a run in
//! that directory acts on it, whatever its decision: `approvals resume`, a new
//! prompt and the server refuse to continue the session from another directory
//! and name the one to run from ([`resumable`], [`runs_here`]), and
//! the store refuses to hand the call's decision to a process working anywhere
//! else, which covers an `mcp serve` client calling again. Refusing is safer
//! than moving the resumed run into the recorded directory: the worker's
//! instructions, sandbox, protected paths and `bash` all derive from the
//! process's directory, so only a process started there resolves the call as
//! it was held. Listings name the directory and, for the file tools, the paths
//! the call acts on. What a session read ([`read_records`]) is kept per
//! project the same way, by the file's path in the project, so a read of
//! `sub/notes.md` never licenses an edit of the root's `notes.md`.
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
//! ([`restore_session`]); the copy is dropped once no call is held and no
//! approved plan waits for the next prompt, and the file once it keeps no
//! session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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

/// The code of the refusal to hand a held call's decision to a process
/// working in another directory than the one the call was held in.
pub const HELD_ELSEWHERE_CODE: &str = "zavora.held.other_directory";

/// The run-config entry that makes a run hold calls rather than ask anyone.
///
/// It travels in `RunConfig::request_metadata`, which only the process that
/// starts the run sets: a model, a tool or a remote caller cannot add or
/// remove it. A run without it asks the surface's prompter, which refuses when
/// nobody can answer, so losing the mark never runs a call.
pub const HOLD_KEY: &str = "zavora.hold_calls";

/// The persistent approval store and its database, where the directory each
/// call was held in is kept beside it.
static STORE: OnceLock<(Arc<dyn ApprovalStore>, sqlx::SqlitePool)> = OnceLock::new();

/// The directory each held call was held in, by project application name,
/// user, session and fingerprint. A row outlives its call only until the
/// call's decision is taken.
const DIRECTORIES_TABLE: &str = "\
CREATE TABLE IF NOT EXISTS zavora_held_directories (\
    app_name TEXT NOT NULL, \
    user_id TEXT NOT NULL, \
    session_id TEXT NOT NULL, \
    fingerprint TEXT NOT NULL, \
    directory TEXT NOT NULL, \
    root_id TEXT, \
    PRIMARY KEY (app_name, user_id, session_id, fingerprint)\
)";

/// A directory row whose call is still pending or decided; one whose call is
/// gone is stale and ignored.
const LIVE_DIRECTORY: &str = "\
SELECT directory FROM zavora_held_directories d \
WHERE d.app_name = ? AND d.user_id = ? AND d.session_id = ? AND d.fingerprint = ? \
AND (EXISTS (SELECT 1 FROM adk_approval_pending p WHERE p.app_name = d.app_name \
    AND p.user_id = d.user_id AND p.session_id = d.session_id AND p.fingerprint = d.fingerprint) \
  OR EXISTS (SELECT 1 FROM adk_approval_decisions a WHERE a.app_name = d.app_name \
    AND a.user_id = d.user_id AND a.session_id = d.session_id AND a.fingerprint = d.fingerprint))";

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

/// Whether this process opened the persistent approval store: the surfaces
/// that hold calls do, before their worker is built.
pub fn store_open() -> bool {
    STORE.get().is_some()
}

/// Opens the persistent approval store once per process.
///
/// # Errors
///
/// Returns an error when the database cannot be opened or migrated.
pub async fn init() -> Result<Arc<dyn ApprovalStore>> {
    Ok(opened().await?.0)
}

/// The persistent store and its database, opened once per process.
async fn opened() -> Result<(Arc<dyn ApprovalStore>, sqlx::SqlitePool)> {
    if let Some(opened) = STORE.get() {
        return Ok(opened.clone());
    }
    let store = adk_session::SqliteApprovalStore::new(&database_url())
        .await
        .map_err(|error| anyhow!("failed to open the approval store: {error}"))?;
    store
        .migrate()
        .await
        .map_err(|error| anyhow!("failed to prepare the approval store: {error}"))?;
    let pool = store.pool().clone();
    prepare_directories(&pool).await?;
    let store: Arc<dyn ApprovalStore> = Arc::new(store);
    Ok(STORE.get_or_init(|| (store, pool)).clone())
}

/// Creates the table of the directories calls were held in, in the approval
/// store's database.
pub(crate) async fn prepare_directories(pool: &sqlx::SqlitePool) -> Result<()> {
    let failed = |error: sqlx::Error| anyhow!("failed to prepare the approval store: {error}");
    sqlx::query(DIRECTORIES_TABLE)
        .execute(pool)
        .await
        .map_err(failed)?;
    // A table an earlier 2.2.0 build created has no `root_id`.
    let has_root_id: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('zavora_held_directories') WHERE name = 'root_id'",
    )
    .fetch_one(pool)
    .await
    .map_err(failed)?;
    if has_root_id == 0
        && let Err(error) =
            sqlx::query("ALTER TABLE zavora_held_directories ADD COLUMN root_id TEXT")
                .execute(pool)
                .await
        // Another process may have added it since.
        && !error.to_string().contains("duplicate column")
    {
        return Err(failed(error));
    }
    Ok(())
}

/// The identity of the directory `project_root` names — its device and inode
/// — which a rename or move within one file system keeps: it tells the
/// project a call was held in from another one at its old path. `None` where
/// the platform gives no such identity.
fn root_identity(project_root: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(project_root)
            .ok()
            .map(|meta| format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = project_root;
        None
    }
}

/// The persistent store as `project_root`'s project sees it from `directory`,
/// the canonical directory the file tools resolve paths against, when this
/// process opened it. A call held through it records `directory`, and only a
/// process working there takes its decision.
pub fn store_for(project_root: &Path, directory: &Path) -> Option<Arc<dyn ApprovalStore>> {
    STORE.get().map(|(inner, pool)| {
        Arc::new(
            ProjectApprovals::new(inner.clone(), project_root).held_in(pool.clone(), directory),
        ) as Arc<dyn ApprovalStore>
    })
}

/// The persistent store as `cfg`'s project sees it, opened when needed: it
/// lists and decides calls from any directory of the project.
async fn scoped_store(cfg: &RuntimeConfig) -> Result<ProjectApprovals> {
    project_store(&cfg.project_root).await
}

/// [`scoped_store`] for `project_root`'s project.
async fn project_store(project_root: &Path) -> Result<ProjectApprovals> {
    let (inner, pool) = opened().await?;
    Ok(ProjectApprovals::new(inner, project_root).with_directories(pool))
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
///
/// With a directory ([`Self::held_in`]) it also records where each call is
/// held and refuses to hand a call's decision to a process working in another
/// directory, where the call's relative paths would name other files.
#[derive(Debug)]
pub struct ProjectApprovals {
    inner: Arc<dyn ApprovalStore>,
    project_root: PathBuf,
    /// Where the directories calls were held in are kept.
    directories: Option<sqlx::SqlitePool>,
    /// The canonical directory this process's tools work in.
    here: Option<PathBuf>,
}

impl ProjectApprovals {
    /// `inner`, as `project_root`'s project sees it.
    pub fn new(inner: Arc<dyn ApprovalStore>, project_root: &Path) -> Self {
        Self {
            inner,
            project_root: project_root.to_path_buf(),
            directories: None,
            here: None,
        }
    }

    /// `self`, reading the directories calls were held in from `pool`, which
    /// [`prepare_directories`] prepared, and dropping a call's row when its
    /// decision is taken.
    pub(crate) fn with_directories(mut self, pool: sqlx::SqlitePool) -> Self {
        self.directories = Some(pool);
        self
    }

    /// `self`, as a process whose tools work in `directory` sees it: a call it
    /// holds records `directory`, and a call held in another directory is
    /// refused rather than given its decision.
    pub(crate) fn held_in(mut self, pool: sqlx::SqlitePool, directory: &Path) -> Self {
        self.directories = Some(pool);
        self.here = Some(directory.to_path_buf());
        self
    }

    fn narrow(&self, scope: &ApprovalScope) -> ApprovalScope {
        ApprovalScope::new(
            project_app(&scope.app_name, &self.project_root),
            scope.user_id.clone(),
            scope.session_id.clone(),
        )
    }

    /// The directory the call `fingerprint` of `scope` (narrowed) was held in,
    /// while it is pending or decided.
    async fn directory_of(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<Option<PathBuf>> {
        let Some(pool) = &self.directories else {
            return Ok(None);
        };
        let directory: Option<String> = sqlx::query_scalar(LIVE_DIRECTORY)
            .bind(&scope.app_name)
            .bind(&scope.user_id)
            .bind(&scope.session_id)
            .bind(fingerprint)
            .fetch_optional(pool)
            .await
            .map_err(|error| {
                adk_rust::AdkError::tool(format!("approval store read failed: {error}"))
            })?;
        Ok(directory.map(PathBuf::from))
    }

    /// Refuses the call `fingerprint` of `scope` (narrowed) when it was held in
    /// a directory other than this process's, whatever its decision: the call
    /// resumes, and its session continues, only where it was held.
    async fn check_directory(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<()> {
        let Some(here) = &self.here else {
            return Ok(());
        };
        match self.directory_of(scope, fingerprint).await? {
            Some(held) if held != *here => Err(adk_rust::AdkError::new(
                adk_rust::ErrorComponent::Tool,
                adk_rust::ErrorCategory::Forbidden,
                HELD_ELSEWHERE_CODE,
                format!(
                    "this call was held in {}, and its relative paths name files there, so it \
                     runs only from that directory; this process works in {}. Resume it from {}",
                    held.display(),
                    here.display(),
                    held.display()
                ),
            )),
            _ => Ok(()),
        }
    }

    /// Records that the call `fingerprint` of `scope` (narrowed) is held here,
    /// before it is recorded as pending. An identical call already held in
    /// another directory of the session is refused: one decision would answer
    /// both, in one directory.
    async fn record_directory(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<()> {
        let (Some(pool), Some(here)) = (&self.directories, &self.here) else {
            return Ok(());
        };
        if let Some(held) = self.directory_of(scope, fingerprint).await?
            && held != *here
        {
            return Err(adk_rust::AdkError::tool(format!(
                "an identical call is already held in {} of this session, where its paths name \
                 other files; decide and resume that one from {} first",
                held.display(),
                held.display()
            )));
        }
        sqlx::query(
            "INSERT INTO zavora_held_directories \
             (app_name, user_id, session_id, fingerprint, directory, root_id) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (app_name, user_id, session_id, fingerprint) \
             DO UPDATE SET directory = excluded.directory, root_id = excluded.root_id",
        )
        .bind(&scope.app_name)
        .bind(&scope.user_id)
        .bind(&scope.session_id)
        .bind(fingerprint)
        .bind(here.to_string_lossy().into_owned())
        .bind(root_identity(&self.project_root))
        .execute(pool)
        .await
        .map_err(|error| {
            adk_rust::AdkError::tool(format!("approval store write failed: {error}"))
        })?;
        Ok(())
    }

    /// Takes every decision recorded in `scope` (as given, not narrowed) and
    /// drops the directories of its calls: once a session holds no call, a
    /// decision left for one would answer a later identical call instead of
    /// the call it was given for. Returns how many it took.
    async fn take_decided(&self, scope: &ApprovalScope) -> adk_rust::Result<usize> {
        let scope = self.narrow(scope);
        let Some(pool) = &self.directories else {
            return Ok(0);
        };
        let read = |error: sqlx::Error| {
            adk_rust::AdkError::tool(format!("approval store read failed: {error}"))
        };
        let decided: Vec<(String,)> = sqlx::query_as(
            "SELECT fingerprint FROM adk_approval_decisions \
             WHERE app_name = ? AND user_id = ? AND session_id = ?",
        )
        .bind(&scope.app_name)
        .bind(&scope.user_id)
        .bind(&scope.session_id)
        .fetch_all(pool)
        .await
        .map_err(read)?;
        for (fingerprint,) in &decided {
            self.inner.take_approval(&scope, fingerprint).await?;
            self.forget_directory(&scope, fingerprint).await;
        }
        Ok(decided.len())
    }

    /// Drops the directory of the call `fingerprint` of `scope` (narrowed),
    /// whose decision was taken.
    async fn forget_directory(&self, scope: &ApprovalScope, fingerprint: &str) {
        let Some(pool) = &self.directories else {
            return;
        };
        if let Err(error) = sqlx::query(
            "DELETE FROM zavora_held_directories \
             WHERE app_name = ? AND user_id = ? AND session_id = ? AND fingerprint = ?",
        )
        .bind(&scope.app_name)
        .bind(&scope.user_id)
        .bind(&scope.session_id)
        .bind(fingerprint)
        .execute(pool)
        .await
        {
            tracing::warn!(%error, "the directory of a decided held call was not removed");
        }
    }
}

/// The directory each listed call was held in, by fingerprint and the time it
/// was held: a listing reads it after [`pending`] returns the calls.
static HELD_IN: OnceLock<Mutex<HashMap<(String, i64), PathBuf>>> = OnceLock::new();

fn held_in_map() -> std::sync::MutexGuard<'static, HashMap<(String, i64), PathBuf>> {
    HELD_IN
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The directory `call` was held in, when the store recorded one.
pub fn held_directory(call: &PendingApproval) -> Option<PathBuf> {
    held_in_map()
        .get(&(
            call.fingerprint.clone(),
            call.requested_at.timestamp_micros(),
        ))
        .cloned()
}

#[async_trait::async_trait]
impl ApprovalStore for ProjectApprovals {
    async fn record_pending(
        &self,
        scope: &ApprovalScope,
        request: &adk_rust::ToolConfirmationRequest,
    ) -> adk_rust::Result<()> {
        let scope = self.narrow(scope);
        self.record_directory(&scope, &request.fingerprint())
            .await?;
        self.inner.record_pending(&scope, request).await
    }

    async fn pending(&self, scope: &ApprovalScope) -> adk_rust::Result<Vec<PendingApproval>> {
        let scope = self.narrow(scope);
        let pending = self.inner.pending(&scope).await?;
        for call in &pending {
            if let Some(directory) = self.directory_of(&scope, &call.fingerprint).await? {
                held_in_map().insert(
                    (
                        call.fingerprint.clone(),
                        call.requested_at.timestamp_micros(),
                    ),
                    directory,
                );
            }
        }
        Ok(pending)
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
        Ok(self
            .take_approval(scope, fingerprint)
            .await?
            .map(|approval| approval.decision))
    }

    async fn has_decision(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<bool> {
        let scope = self.narrow(scope);
        let decided = self.inner.has_decision(&scope, fingerprint).await?;
        if decided {
            self.check_directory(&scope, fingerprint).await?;
        }
        Ok(decided)
    }

    async fn record_pending_keyed(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
        request: &adk_rust::ToolConfirmationRequest,
    ) -> adk_rust::Result<()> {
        let scope = self.narrow(scope);
        self.record_directory(&scope, fingerprint).await?;
        self.inner
            .record_pending_keyed(&scope, fingerprint, request)
            .await
    }

    async fn take_approval(
        &self,
        scope: &ApprovalScope,
        fingerprint: &str,
    ) -> adk_rust::Result<Option<ToolApproval>> {
        let scope = self.narrow(scope);
        self.check_directory(&scope, fingerprint).await?;
        let approval = self.inner.take_approval(&scope, fingerprint).await?;
        if approval.is_some() {
            self.forget_directory(&scope, fingerprint).await;
        }
        Ok(approval)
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

/// The person's decision on a held call answers that call in every mode.
///
/// ADK-Rust reads a recorded decision only for a call the policy holds, so a
/// held call resumed in a mode that would not ask for it (AUTO, a call an
/// `--approve-tool` pattern covers) would run without its decision, a denied
/// one included, and leave the decision to answer a later identical call.
/// This operator policy holds every call whose decision is recorded in its
/// session, so the governed path reads the decision: an approval runs the call
/// once and is used up, and a denial refuses it, whatever the mode, flags or
/// surface. A call the person denied is then refused for the rest of that run
/// when the model makes it again: nothing from the person has arrived since
/// they refused it, so asking again would only repeat their answer, and in a
/// mode that does not ask, running it would overturn it. A later run decides
/// the call again under its own mode. For `mcp serve` the run is the process
/// ([`denials_last_for_the_process`]).
#[derive(Debug)]
pub struct DecidedCalls {
    project_root: PathBuf,
    workspace: PathBuf,
}

/// The calls the person denied in the run in progress, by narrowed session:
/// the run's invocation and each call as `agent<US>tool call fingerprint`,
/// and as `agent<US>~` and what the call acts on ([`acts_on`]).
type DeniedInRun = HashMap<(String, String, String), (String, std::collections::HashSet<String>)>;

static DENIED_IN_RUN: OnceLock<Mutex<DeniedInRun>> = OnceLock::new();

/// Whether the process is one run, as `mcp serve` is: its client calls tools
/// one at a time, each in an invocation of its own.
static ONE_RUN_PER_PROCESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Makes a denial last for the rest of the process rather than of the
/// invocation ([`DecidedCalls`]): `mcp serve` calls it, so a client calling a
/// denied call again is refused each time, not run by the server's mode.
pub fn denials_last_for_the_process() {
    ONE_RUN_PER_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn denied_in_run() -> std::sync::MutexGuard<'static, DeniedInRun> {
    DENIED_IN_RUN
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a call of `tool` with `args` in `workspace` acts on, for telling two
/// spellings of one call apart from two calls: a file tool and the files it
/// reads or writes, each resolved through links and case-folded; the shell
/// and its words. `None` for any other tool, which is compared by its exact
/// arguments.
pub(crate) fn acts_on(tool: &str, args: &Value, workspace: &Path) -> Option<String> {
    use crate::governed::sandbox::{absolute, edit_paths, fold, normalize, resolve};
    if crate::governance::rules::is_shell_tool(tool) {
        let command = args.get("command")?.as_str()?;
        let words: Vec<&str> = command.split_whitespace().collect();
        return Some(format!("{tool}\u{1f}{}", words.join(" ")));
    }
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
    let paths: Vec<String> = match tool {
        "write_file" | "edit_file" | crate::governance::rules::APPLY_PATCH_TOOL_NAME => {
            edit_paths(tool, args)
        }
        "read_file" | "fs_read" | "fs_write" => text("path").into_iter().collect(),
        "file_edit" => text("file_path").into_iter().collect(),
        _ => return None,
    };
    if paths.is_empty() {
        return None;
    }
    let mut resolved: Vec<String> = paths
        .iter()
        .map(|path| {
            fold(&resolve(&normalize(&absolute(workspace, path))))
                .display()
                .to_string()
        })
        .collect();
    resolved.sort();
    resolved.dedup();
    Some(format!("{tool}\u{1f}{}", resolved.join("\u{1e}")))
}

/// The tool and arguments a stored fingerprint (`agent<US>...<US>tool<US>
/// canonical arguments`) names. Canonical JSON escapes control characters,
/// so the last two separators are the call's.
fn call_of(fingerprint: &str) -> Option<(&str, Value)> {
    let mut parts = fingerprint.rsplitn(3, '\u{1f}');
    let args = serde_json::from_str(parts.next()?).ok()?;
    Some((parts.next()?, args))
}

impl DecidedCalls {
    /// The policy for `project_root`'s project, whose decisions it reads, for
    /// a run whose file tools resolve paths in `workspace`.
    pub fn new(project_root: &Path, workspace: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            workspace: workspace.to_path_buf(),
        }
    }
}

#[async_trait::async_trait]
impl adk_rust::ToolPolicy for DecidedCalls {
    async fn evaluate(&self, request: &adk_rust::ToolPolicyRequest) -> adk_rust::PolicyDecision {
        use adk_rust::PolicyDecision;
        let Some((_, pool)) = STORE.get() else {
            return PolicyDecision::Allow;
        };
        let session = (
            project_app(&request.app_name, &self.project_root),
            request.user_id.clone(),
            request.session_id.clone(),
        );
        // A decision's fingerprint starts with the acting agent and ends with
        // the call: the tool and its canonical arguments.
        let agent = request
            .acting
            .as_ref()
            .map(|acting| acting.agent.id.to_string())
            .unwrap_or_default();
        let call = format!(
            "\u{1f}{}",
            adk_rust::tool_call_fingerprint(&request.tool_name, &request.args)
        );
        let marker = format!("{agent}{call}");
        // `./notes.md`, `sub/../notes.md` or the absolute path is the call the
        // person denied as `notes.md`.
        let acted_on = acts_on(&request.tool_name, &request.args, &self.workspace);
        let equivalent = acted_on
            .as_ref()
            .map(|acted_on| format!("{agent}\u{1f}~{acted_on}"));
        let whole_process = ONE_RUN_PER_PROCESS.load(std::sync::atomic::Ordering::Relaxed);
        if denied_in_run()
            .get(&session)
            .is_some_and(|(invocation, calls)| {
                (whole_process || *invocation == request.invocation_id)
                    && (calls.contains(&marker)
                        || equivalent.as_ref().is_some_and(|key| calls.contains(key)))
            })
        {
            return PolicyDecision::deny(format!(
                "the person denied this '{}' call earlier in this run, so it is not run again \
                 in this run, however its path is spelled; do not retry it. Ask the person if \
                 it is still needed",
                request.tool_name
            ));
        }
        let rows: Result<Vec<(String, Option<String>)>, sqlx::Error> = sqlx::query_as(
            "SELECT fingerprint, approval FROM adk_approval_decisions \
             WHERE app_name = ? AND user_id = ? AND session_id = ? \
             UNION ALL SELECT fingerprint, NULL FROM adk_approval_pending \
             WHERE app_name = ? AND user_id = ? AND session_id = ?",
        )
        .bind(&session.0)
        .bind(&session.1)
        .bind(&session.2)
        .bind(&session.0)
        .bind(&session.1)
        .bind(&session.2)
        .fetch_all(pool)
        .await;
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "the approval store could not be read; the call asks");
                return PolicyDecision::require_approval(
                    "the approval store could not be read, so a decision recorded for this call \
                     cannot be ruled out",
                );
            }
        };
        let prefix = format!("{agent}\u{1f}");
        let ours = |fingerprint: &str| agent.is_empty() || fingerprint.starts_with(&prefix);
        let same_files = |fingerprint: &str| {
            acted_on.is_some()
                && call_of(fingerprint)
                    .is_some_and(|(tool, args)| acts_on(tool, &args, &self.workspace) == acted_on)
        };
        let denied = |approval: &str| {
            serde_json::from_str::<ToolApproval>(approval)
                .is_ok_and(|approval| approval.decision == adk_rust::ToolConfirmationDecision::Deny)
        };
        let remember_denial = || {
            let mut denied = denied_in_run();
            let entry = denied.entry(session.clone()).or_default();
            if entry.0 != request.invocation_id && !whole_process {
                *entry = (request.invocation_id.clone(), Default::default());
            }
            entry.1.insert(marker.clone());
            if let Some(equivalent) = &equivalent {
                entry.1.insert(equivalent.clone());
            }
        };
        // The exact call: its decision answers it, through the governed path.
        if let Some((_, approval)) = rows.iter().find(|(fingerprint, approval)| {
            approval.is_some() && fingerprint.ends_with(&call) && ours(fingerprint)
        }) {
            if approval.as_deref().is_some_and(denied) {
                remember_denial();
            }
            return PolicyDecision::require_approval(
                "a person decided this call while it was held, and their decision answers it",
            );
        }
        // Another spelling of a call the person denied.
        if rows.iter().any(|(fingerprint, approval)| {
            approval.as_deref().is_some_and(denied) && ours(fingerprint) && same_files(fingerprint)
        }) {
            remember_denial();
            return PolicyDecision::deny(format!(
                "the person denied this '{}' call, spelled another way, while it was held; do \
                 not retry it. Ask the person if it is still needed",
                request.tool_name
            ));
        }
        // A call waiting for a decision runs only on that decision, whatever
        // the mode or flags of the process that receives it again.
        if rows.iter().any(|(fingerprint, approval)| {
            approval.is_none()
                && ours(fingerprint)
                && (fingerprint.ends_with(&call) || same_files(fingerprint))
        }) {
            return PolicyDecision::deny(format!(
                "this '{}' call is held, waiting for a person's decision, and runs only on it: \
                 list it with `zavora-cli --session-id {} approvals list`, decide it with \
                 `approvals approve N` or `approvals deny N`, then make the call again",
                request.tool_name, request.session_id
            ));
        }
        PolicyDecision::Allow
    }

    fn policy_ref(&self) -> Option<String> {
        Some("zavora-decided-calls".to_string())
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
/// approval store, so a read in one project never licenses an edit of the
/// same path in another.
///
/// The file tools record a file by its path in their workspace, the working
/// directory, which may be a subdirectory of the project. Each path is kept
/// by its place in the project instead: `notes.md` read in `sub` is
/// `sub/notes.md`, so it never licenses an edit of the root's `notes.md` by a
/// run in the root.
pub(crate) struct ProjectReads {
    inner: Arc<dyn adk_devtools::ReadLedger>,
    project_root: PathBuf,
    /// The workspace's place in the project, `/`-separated; empty at its
    /// root, and the whole path for a workspace outside it.
    prefix: String,
}

impl ProjectReads {
    /// `inner`, as the file tools of `workspace` in `project_root`'s project
    /// see it.
    pub(crate) fn new(
        inner: Arc<dyn adk_devtools::ReadLedger>,
        project_root: &Path,
        workspace: &Path,
    ) -> Self {
        let prefix = match workspace.strip_prefix(project_root) {
            Ok(place) => place
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            // Absolute, so no place in the project spells it.
            Err(_) => workspace.to_string_lossy().into_owned(),
        };
        Self {
            inner,
            project_root: project_root.to_path_buf(),
            prefix,
        }
    }

    fn narrow(&self, scope: &adk_devtools::ReadScope) -> adk_devtools::ReadScope {
        adk_devtools::ReadScope::new(
            project_app(&scope.app, &self.project_root),
            scope.user.clone(),
            scope.session.clone(),
            scope.agent.clone(),
        )
    }

    /// `path`, a path in the workspace, as a path in the project.
    fn in_project(&self, path: &str) -> String {
        if self.prefix.is_empty() {
            path.to_string()
        } else {
            format!("{}/{path}", self.prefix)
        }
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
        self.inner
            .record(&self.narrow(scope), &self.in_project(path), sha256)
            .await
    }

    async fn digest(
        &self,
        scope: &adk_devtools::ReadScope,
        path: &str,
    ) -> adk_rust::Result<Option<String>> {
        self.inner
            .digest(&self.narrow(scope), &self.in_project(path))
            .await
    }

    async fn forget(&self, scope: &adk_devtools::ReadScope, path: &str) -> adk_rust::Result<()> {
        self.inner
            .forget(&self.narrow(scope), &self.in_project(path))
            .await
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

/// The durable read records of `project_root`'s project, as the file tools of
/// `workspace` see them, when this process holds or resumes calls.
pub fn read_records(
    project_root: &Path,
    workspace: &Path,
) -> Option<Arc<dyn adk_devtools::ReadLedger>> {
    READS.get().map(|(records, _)| {
        Arc::new(ProjectReads::new(
            records.clone() as Arc<dyn adk_devtools::ReadLedger>,
            project_root,
            workspace,
        )) as Arc<dyn adk_devtools::ReadLedger>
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
            // Where the call acts: it resumes only from the directory it was
            // held in, and a file tool's relative paths name files there.
            if let Some(directory) = held_directory(call) {
                let paths = super::sandbox::edit_paths(&call.request.tool_name, &entry["args"])
                    .iter()
                    .map(|path| super::sandbox::acted_on(&directory, path))
                    .collect::<Vec<_>>();
                entry["directory"] = json!(directory.display().to_string());
                if !paths.is_empty() {
                    entry["paths"] = json!(paths);
                }
            }
            // Why the approval reviewer passed the call on, when it did in this process.
            if let Some(note) = super::reviewer::peek_note(&call.fingerprint) {
                entry["reviewer"] = json!(note);
            }
            entry
        })
        .collect()
}

/// One entry of a text listing, from its JSON form: the arguments redacted
/// before they are cut, so a cut never leaves part of a secret, then where
/// the call acts and why the reviewer passed it on.
fn listed_line(call: &Value) -> String {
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
    let (args, more) = secrets::redact_json(&call["args"]);
    let mut line = format!(
        "  {}. {} {}",
        call["number"],
        call["tool"].as_str().unwrap_or("?"),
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
    if let Some(place) = place_line(call) {
        line.push_str(&place);
    }
    if let Some(note) = call["reviewer"].as_str() {
        line.push_str(&format!(
            "     the approval reviewer passed it to you: {}\n",
            crate::text::truncate(note, 200, "…")
        ));
    }
    line
}

/// Longest list of several paths kept on the `held in` line; a longer one
/// puts each path on a line of its own.
const PLACE_LINE_WIDTH: usize = 100;

/// The lines of a text listing that say where `call`, as [`pending_json`]
/// lists it, acts: the directory it was held in and, for a file tool, the
/// paths it names there, each in full. `None` for a call held before
/// directories were recorded.
pub fn place_line(call: &Value) -> Option<String> {
    let directory = call["directory"].as_str()?;
    let paths = call["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let joined = paths.join(", ");
    // A path is never cut: the protected one can be the last of a move chain.
    Some(if paths.is_empty() {
        format!("     held in {directory}\n")
    } else if paths.len() == 1
        || directory.chars().count() + joined.chars().count() <= PLACE_LINE_WIDTH
    {
        format!("     held in {directory}; acts on {joined}\n")
    } else {
        let mut lines = format!("     held in {directory}; acts on:\n");
        for path in paths {
            lines.push_str(&format!("       {path}\n"));
        }
        lines
    })
}

/// The heading of a listing of `count` calls held in `cfg`'s project.
fn held_heading(cfg: &RuntimeConfig, count: usize) -> String {
    format!(
        "Held for approval ({count}) in {}:\n",
        cfg.project_root.display()
    )
}

/// The held calls as text, with the project and directory they were held in
/// and the commands that continue `cfg`'s run there.
pub fn pending_text(cfg: &RuntimeConfig, pending: &[PendingApproval]) -> String {
    pending_text_from_json(cfg, &pending_json(pending))
}

/// [`pending_text`] from the output's JSON list.
pub fn pending_text_from_json(cfg: &RuntimeConfig, pending: &[Value]) -> String {
    let mut out = held_heading(cfg, pending.len());
    for call in pending {
        out.push_str(&listed_line(call));
    }
    let directories = pending
        .iter()
        .filter_map(|call| call["directory"].as_str())
        .collect::<Vec<_>>();
    out.push_str(&decide_hint(cfg, &directories));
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

/// How to decide and continue `cfg`'s held calls, held in `directories`: a
/// call is decided anywhere in its project and resumed only from the
/// directory it was held in.
fn decide_hint(cfg: &RuntimeConfig, directories: &[&str]) -> String {
    let command = approvals_command(cfg);
    let mut elsewhere = directories
        .iter()
        .copied()
        .filter(|directory| Path::new(directory) != cfg.work_dir)
        .collect::<Vec<_>>();
    elsewhere.sort_unstable();
    elsewhere.dedup();
    let from = if elsewhere.is_empty() {
        String::new()
    } else {
        format!(
            " from the directory the calls were held in ({})",
            elsewhere.join(", ")
        )
    };
    format!(
        "Decide in that project with `{command} approve N` or `{command} deny N`, then continue \
         with `{command} resume`{from}."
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
    let held_in = held_directory(&call);
    // `mcp serve` holds a call without a run to resume: its client calls the
    // tool again, and the decision answers that call where it was held.
    if call
        .request
        .function_call_id
        .as_deref()
        .is_some_and(|id| id.starts_with("mcp-call-"))
    {
        let through = held_in
            .map(|directory| {
                format!(
                    " through `mcp serve` in {}, the directory it was held in",
                    directory.display()
                )
            })
            .unwrap_or_default();
        return Ok(format!(
            "{decided} {}. The MCP client continues by calling the tool again with the same \
             arguments{through}.",
            call.request.tool_name
        ));
    }
    let from = held_in
        .filter(|directory| *directory != cfg.work_dir)
        .map(|directory| {
            format!(
                " from {}, the directory it was held in",
                directory.display()
            )
        })
        .unwrap_or_default();
    Ok(format!(
        "{decided} {}. Continue the run with `{} resume`{from}.",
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
/// denied and consumes the decisions, those of decided calls not yet resumed
/// included, so nothing is left held and nothing can authorize or refuse a
/// later call there. Returns how many there were. For a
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
    let store = project_store(project_root).await?;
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
    store
        .take_decided(&scope)
        .await
        .map_err(|error| anyhow!("failed to clear a held call: {error}"))?;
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
    // A decided call not yet resumed is still held: its copy stays. So does
    // a session a resume ended on an approved plan: the model acts on it only
    // at the session's next prompt, which the resume tells the person to send.
    let holding = holding
        || events_in(cfg, sessions.as_ref())
            .await
            .is_some_and(|events| {
                !adk_rust::held_tool_calls(&events, worker_agent_name(cfg), "").is_empty()
                    || ends_on_an_approved_plan(&events)
            });
    if !holding {
        // The next run starts a new conversation, which has read nothing. A
        // decision left for a call no session holds is dropped when the next
        // run of the session starts ([`runs_here`]): here it still tells
        // whether a refused call it was given for had been approved
        // ([`unfinished_approved_calls`]).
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

/// Whether the last event with content in `events` is an approved
/// `exit_plan_mode`'s response: the run ended before the model's next turn.
fn ends_on_an_approved_plan(events: &[adk_rust::Event]) -> bool {
    events
        .iter()
        .rev()
        .find_map(|event| {
            event
                .llm_response
                .content
                .as_ref()
                .filter(|content| !content.parts.is_empty())
        })
        .is_some_and(|content| {
            content.parts.iter().any(|part| {
                matches!(
                    part,
                    adk_rust::Part::FunctionResponse { function_response, .. }
                        if function_response.name == "exit_plan_mode"
                            && function_response.response["status"] == "approved"
                )
            })
        })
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

/// Checks that `cfg`'s session can be resumed from `cfg`'s working directory:
/// its history, in `sessions` or in the kept copy, has a call held for
/// approval, and no call that would run was held in another directory.
///
/// A held call the store keeps only under the key used before the project was
/// part of it (an earlier 2.2.0 build) is held again under the project's key,
/// recording this directory, and the resume stops so it is listed and decided
/// first. Its earlier entry, and any decision it had, is closed.
///
/// The errors name no file or database, as the server answers with them.
///
/// # Errors
///
/// Returns an error naming why not: no history in the backend the session was
/// held in, or no held call left in it; an [`input
/// error`](crate::error::input_error) naming the directory to resume from
/// when an approved or undecided call was held in another; or the
/// [`HELD_MESSAGE`] error when calls were held again under the project.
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
    let held = adk_rust::held_tool_calls(&events, worker_agent_name(cfg), "");
    if held.is_empty() {
        return Err(anyhow!(
            "session '{}' has no held call left to resume; `zavora-cli approvals list` shows \
             what is waiting for a decision",
            cfg.session_id
        ));
    }
    let adopted = hold_again(cfg, &held).await?;
    if adopted > 0 {
        return Err(anyhow!(
            "{HELD_MESSAGE}: {adopted} call(s) of session '{}' were held by an earlier 2.2.0 \
             build and are held again in {}; list and decide them (`{} list`), then resume",
            cfg.session_id,
            cfg.project_root.display(),
            approvals_command(cfg)
        ));
    }
    resumes_here(cfg, &held).await
}

/// Refuses a run of `cfg`'s session from its working directory when the
/// session holds a call, decided or not, that was held in another directory:
/// the run would resume it here, where its relative paths name other files.
/// The store says where each call was held, so the refusal does not depend on
/// this process holding the session's history; the history, in `sessions` or
/// in the kept copy, names the call when it is there. Otherwise it drops the
/// decisions of calls the session's history no longer holds, so they answer
/// no later call. A no-op in a process that keeps no held calls.
///
/// # Errors
///
/// Returns an [`input error`](crate::error::input_error) naming the directory
/// to run from, or an error when the store cannot be read.
pub async fn runs_here(cfg: &RuntimeConfig, sessions: &dyn SessionService) -> Result<()> {
    if STORE.get().is_none() {
        return Ok(());
    }
    let events = match events_in(cfg, sessions).await {
        Some(events) => Some(events),
        None if keeps_copies(cfg) => kept_events(cfg).await?,
        None => None,
    };
    let held = events
        .as_ref()
        .map(|events| adk_rust::held_tool_calls(events, worker_agent_name(cfg), ""));
    let elsewhere = held_elsewhere(cfg).await?;
    let Some(directory) = elsewhere.first() else {
        // A decision whose call the session no longer holds (its history is
        // gone, or the call was answered) would answer a later identical call
        // nobody decided: it ends with the hold. A history missing from a
        // SQLite store may be in another one, so only `memory` drops it there.
        if held.as_ref().map_or(keeps_copies(cfg), Vec::is_empty) {
            let taken = scoped_store(cfg).await?.take_decided(&scope(cfg)).await?;
            if taken > 0 {
                tracing::info!(
                    session.id = %cfg.session_id,
                    decisions = taken,
                    "dropped decisions whose calls the session no longer holds"
                );
            }
        }
        return Ok(());
    };
    if let Some(held) = held {
        resumes_here(cfg, &held).await?;
    }
    Err(crate::error::input_error(format!(
        "session '{}' holds a call that was held in {}, where its relative paths name files, so \
         the session continues only from there (this is {}). Resume it from {}",
        cfg.session_id,
        directory.display(),
        cfg.work_dir.display(),
        directory.display()
    )))
}

/// The directories other than `cfg`'s working directory that a call of its
/// session, still pending or decided, was held in.
async fn held_elsewhere(cfg: &RuntimeConfig) -> Result<Vec<PathBuf>> {
    let (_, pool) = opened().await?;
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT d.directory FROM zavora_held_directories d \
         WHERE d.app_name = ? AND d.user_id = ? AND d.session_id = ? \
         AND (EXISTS (SELECT 1 FROM adk_approval_pending p WHERE p.app_name = d.app_name \
             AND p.user_id = d.user_id AND p.session_id = d.session_id \
             AND p.fingerprint = d.fingerprint) \
           OR EXISTS (SELECT 1 FROM adk_approval_decisions a WHERE a.app_name = d.app_name \
             AND a.user_id = d.user_id AND a.session_id = d.session_id \
             AND a.fingerprint = d.fingerprint)) \
         ORDER BY d.directory",
    )
    .bind(project_app(&cfg.app_name, &cfg.project_root))
    .bind(&cfg.user_id)
    .bind(&cfg.session_id)
    .fetch_all(&pool)
    .await
    .map_err(|error| anyhow!("failed to read held calls: {error}"))?;
    let mut directories = rows
        .into_iter()
        .map(|(directory,)| PathBuf::from(directory))
        .filter(|directory| *directory != cfg.work_dir)
        .collect::<Vec<_>>();
    directories.dedup();
    Ok(directories)
}

/// Holds again under `cfg`'s project the calls of `held` that the store keeps
/// only under the key used before the project was part of it, recording
/// `cfg`'s working directory, and closes their earlier entries. A decision
/// made under the earlier key is not carried over: it was made without the
/// project or the directory, so the call is decided again. Returns how many
/// calls it held again.
async fn hold_again(cfg: &RuntimeConfig, held: &[adk_rust::HeldToolCall]) -> Result<usize> {
    let (inner, pool) = opened().await?;
    let earlier = scope(cfg);
    let store =
        ProjectApprovals::new(inner.clone(), &cfg.project_root).held_in(pool, &cfg.work_dir);
    let project = store.narrow(&earlier);
    let failed = |error: adk_rust::AdkError| anyhow!("failed to read held calls: {error}");
    let waiting_earlier = inner.pending(&earlier).await.map_err(failed)?;
    let waiting_here = inner.pending(&project).await.map_err(failed)?;
    let mut adopted = 0;
    for call in held {
        let fingerprint = call.request.fingerprint();
        let kept_earlier = waiting_earlier
            .iter()
            .any(|waiting| waiting.fingerprint == fingerprint)
            || inner
                .has_decision(&earlier, &fingerprint)
                .await
                .map_err(failed)?;
        let kept_here = waiting_here
            .iter()
            .any(|waiting| waiting.fingerprint == fingerprint)
            || inner
                .has_decision(&project, &fingerprint)
                .await
                .map_err(failed)?;
        if !kept_earlier || kept_here {
            continue;
        }
        let moved = |error: adk_rust::AdkError| anyhow!("failed to hold a call again: {error}");
        store
            .record_pending(&earlier, &call.request)
            .await
            .map_err(moved)?;
        inner
            .decide(
                &earlier,
                &fingerprint,
                ToolApproval::deny().with_message("held again under its project"),
            )
            .await
            .map_err(moved)?;
        inner
            .take_approval(&earlier, &fingerprint)
            .await
            .map_err(moved)?;
        adopted += 1;
    }
    Ok(adopted)
}

/// Refuses to resume `cfg`'s session from its working directory when a call
/// of `held`, decided or not, was held in another: its relative paths name
/// files in the directory it was held in, and the session continues only
/// there.
async fn resumes_here(cfg: &RuntimeConfig, held: &[adk_rust::HeldToolCall]) -> Result<()> {
    let (inner, pool) = opened().await?;
    let store = ProjectApprovals::new(inner, &cfg.project_root).with_directories(pool);
    let project = store.narrow(&scope(cfg));
    let failed = |error: anyhow::Error| anyhow!("failed to read held calls: {error}");
    for call in held {
        let fingerprint = call.request.fingerprint();
        let Some(directory) = store
            .directory_of(&project, &fingerprint)
            .await
            .map_err(|error| failed(error.into()))?
        else {
            continue;
        };
        if directory == cfg.work_dir {
            continue;
        }
        let tool = &call.request.tool_name;
        let paths = super::sandbox::edit_paths(tool, &call.request.args)
            .iter()
            .map(|path| super::sandbox::acted_on(&directory, path))
            .collect::<Vec<_>>();
        let acts = if paths.is_empty() {
            String::new()
        } else {
            format!(" on {}", paths.join(", "))
        };
        return Err(crate::error::input_error(format!(
            "session '{}' holds a {tool} call{acts} that was held in {}, and its relative paths \
             name files in that directory, so it resumes only from there (this is {}). Resume \
             it from {}",
            cfg.session_id,
            directory.display(),
            cfg.work_dir.display(),
            directory.display()
        )));
    }
    Ok(())
}

/// Where calls were held in directories that no longer exist, for `cfg`'s
/// application and user.
#[derive(Debug, Default)]
pub struct MissingDirectories {
    /// `(session, directory)` per call held in this project, in a directory
    /// since deleted or renamed: the listing shows the session's calls, but
    /// they resume only from that directory.
    pub here: Vec<(String, PathBuf)>,
    /// `(session, directory)` per call held while this project was at
    /// another path: it was moved or renamed, so neither place lists them.
    pub moved: Vec<(String, PathBuf)>,
}

/// Calls held in directories that no longer exist, in this project or in this
/// project before it was moved or renamed ([`MissingDirectories`]). A call
/// another project held is not reported here.
pub async fn held_in_missing_directories(cfg: &RuntimeConfig) -> MissingDirectories {
    let Ok((_, pool)) = opened().await else {
        return MissingDirectories::default();
    };
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT d.app_name, d.session_id, d.directory, d.root_id \
         FROM zavora_held_directories d \
         WHERE d.user_id = ? \
         AND (EXISTS (SELECT 1 FROM adk_approval_pending p WHERE p.app_name = d.app_name \
             AND p.user_id = d.user_id AND p.session_id = d.session_id \
             AND p.fingerprint = d.fingerprint) \
           OR EXISTS (SELECT 1 FROM adk_approval_decisions a WHERE a.app_name = d.app_name \
             AND a.user_id = d.user_id AND a.session_id = d.session_id \
             AND a.fingerprint = d.fingerprint)) \
         ORDER BY d.directory, d.session_id",
    )
    .bind(&cfg.user_id)
    .fetch_all(&pool)
    .await
    .unwrap_or_default();
    let this_project = project_app(&cfg.app_name, &cfg.project_root);
    let app = format!("{}#project:", cfg.app_name);
    let root = root_identity(&cfg.project_root);
    let mut missing = MissingDirectories::default();
    for (app_name, session, directory, root_id) in rows {
        let directory = PathBuf::from(directory);
        if directory.exists() {
            continue;
        }
        if app_name == this_project {
            missing.here.push((session, directory));
        } else if app_name.starts_with(&app) && root.is_some() && root_id == root {
            missing.moved.push((session, directory));
        }
    }
    missing
}
