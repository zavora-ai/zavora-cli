use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adk_rust::prelude::*;
use adk_session::SessionService;
use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router as AxumRouter};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::RuntimeConfig;
use crate::eval::round_metric;
use crate::guardrail::{apply_guardrail, enforce_prompt_limit};
use crate::provider::resolve_model;
use crate::retrieval::{RetrievalService, build_retrieval_service};
use crate::runner::{
    build_runner_with_session_service, build_single_agent_with_tools, resolve_runtime_tools,
    resolve_tool_confirmation_settings,
};
use crate::session::build_session_service;
use crate::streaming::run_prompt_with_retrieval;
use crate::telemetry::TelemetrySink;
#[derive(Clone)]
pub struct ServerState {
    pub cfg: RuntimeConfig,
    pub retrieval: Arc<dyn RetrievalService>,
    pub telemetry: TelemetrySink,
    pub server_agent: Arc<dyn Agent>,
    pub session_service: Arc<dyn SessionService>,
    pub run_config: RunConfig,
    pub provider_label: String,
    pub model_name: String,
    pub runner_cache: Arc<tokio::sync::RwLock<HashMap<String, Arc<Runner>>>>,
    pub auth_token: Option<String>,
    pub runner_cache_max: usize,
    /// The kill switch every runner of this server is governed by.
    pub governance: adk_rust::GovernanceControl,
}

#[derive(Debug, Serialize)]
pub struct ServerHealthResponse {
    pub status: &'static str,
    /// Withheld from unauthenticated callers. Requirement 11.4.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ServerAskRequest {
    pub prompt: String,
    pub session_id: Option<String>,
    pub user_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ServerAskResponse {
    pub answer: String,
    pub provider: String,
    pub model: String,
    pub session_id: String,
    pub user_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct A2aPingRequest {
    pub from_agent: String,
    pub to_agent: String,
    pub message_id: String,
    pub correlation_id: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Serialize)]
pub struct A2aPingResponse {
    pub from_agent: String,
    pub to_agent: String,
    pub message_id: String,
    pub correlation_id: String,
    pub acknowledged_message_id: String,
    pub status: String,
    pub payload: Value,
}

pub type ApiError = (StatusCode, Json<Value>);
pub type ApiResult<T> = std::result::Result<Json<T>, ApiError>;

pub fn api_error(status: StatusCode, message: impl Into<String>) -> ApiError {
    (status, Json(json!({ "error": message.into() })))
}

pub fn server_runner_cache_key(cfg: &RuntimeConfig) -> String {
    format!("{}::{}", cfg.user_id, cfg.session_id)
}

pub async fn get_or_build_server_runner(
    state: &ServerState,
    cfg: &RuntimeConfig,
) -> Result<(Arc<Runner>, &'static str)> {
    let key = server_runner_cache_key(cfg);
    if let Some(runner) = state.runner_cache.read().await.get(&key).cloned() {
        return Ok((runner, "hit"));
    }

    let runner = Arc::new(
        build_runner_with_session_service(
            state.server_agent.clone(),
            cfg,
            state.session_service.clone(),
            Some(state.run_config.clone()),
        )
        .await?,
    );

    let mut cache = state.runner_cache.write().await;
    if let Some(existing) = cache.get(&key).cloned() {
        return Ok((existing, "hit-race"));
    }

    // Evict oldest entry when cache is at capacity.
    if cache.len() >= state.runner_cache_max
        && !cache.is_empty()
        && let Some(evict_key) = cache.keys().next().cloned()
    {
        cache.remove(&evict_key);
        tracing::info!(evicted_key = %evict_key, cache_size = cache.len(), "server runner cache eviction");
    }

    cache.insert(key, runner.clone());
    Ok((runner, "miss"))
}

pub fn check_server_auth(
    state: &ServerState,
    headers: &axum::http::HeaderMap,
) -> Result<(), ApiError> {
    let Some(expected_token) = state.auth_token.as_deref() else {
        return Ok(()); // no token configured, auth disabled
    };

    let header_value = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();

    let provided_token = header_value
        .strip_prefix("Bearer ")
        .unwrap_or_default()
        .trim();

    if provided_token.is_empty() || !constant_time_eq(provided_token, expected_token) {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "missing or invalid Authorization bearer token",
        ));
    }

    Ok(())
}

/// Compare two secrets without leaking their common prefix length through
/// timing. Requirement 11.3.
fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    // Length is not secret; comparing unequal lengths in constant time would
    // still reveal the mismatch, so short-circuit and keep the loop uniform.
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

pub async fn handle_server_health(
    State(state): State<Arc<ServerState>>,
    headers: axum::http::HeaderMap,
) -> Json<ServerHealthResponse> {
    // Liveness is safe to expose; the app name and profile are workspace detail.
    // They are included only when a token is actually configured *and* the caller
    // presented it — "no token configured" means there is no authentication, not
    // that everyone is authenticated. Requirement 11.4.
    let authenticated = state.auth_token.is_some() && check_server_auth(&state, &headers).is_ok();
    Json(ServerHealthResponse {
        status: "ok",
        app_name: authenticated.then(|| state.cfg.app_name.clone()),
        profile: authenticated.then(|| state.cfg.profile.clone()),
    })
}

pub async fn handle_server_ask(
    State(state): State<Arc<ServerState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<ServerAskRequest>,
) -> ApiResult<ServerAskResponse> {
    check_server_auth(&state, &headers)?;
    refuse_if_frozen(&state.governance)?;
    let started_at = Instant::now();
    let mut cfg = state.cfg.clone();
    if let Some(session_id) = request.session_id {
        cfg.session_id = session_id;
    }
    if let Some(user_id) = request.user_id {
        cfg.user_id = user_id;
    }

    let prompt = request.prompt.trim().to_string();
    if prompt.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "prompt cannot be empty for /v1/ask",
        ));
    }

    enforce_prompt_limit(&prompt, cfg.max_prompt_chars)
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err.to_string()))?;

    let guarded_prompt = apply_guardrail(
        &cfg,
        &state.telemetry,
        "input",
        cfg.guardrail_input_mode,
        &prompt,
    )
    .map_err(|err| api_error(StatusCode::BAD_REQUEST, err.to_string()))?;

    let (runner, cache_status) = get_or_build_server_runner(&state, &cfg)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?;

    let answer = run_prompt_with_retrieval(
        runner.as_ref(),
        &cfg,
        &guarded_prompt,
        state.retrieval.as_ref(),
        &state.telemetry,
    )
    .await
    .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?;
    let answer = apply_guardrail(
        &cfg,
        &state.telemetry,
        "output",
        cfg.guardrail_output_mode,
        &answer,
    )
    .map_err(|err| api_error(StatusCode::FORBIDDEN, err.to_string()))?;

    state.telemetry.emit(
        "server.ask.completed",
        json!({
            "provider": state.provider_label.clone(),
            "model": state.model_name.clone(),
            "session_id": cfg.session_id.clone(),
            "user_id": cfg.user_id.clone(),
            "runner_cache": cache_status,
            "latency_ms": round_metric(started_at.elapsed().as_secs_f64() * 1000.0)
        }),
    );

    Ok(Json(ServerAskResponse {
        answer,
        provider: state.provider_label.clone(),
        model: state.model_name.clone(),
        session_id: cfg.session_id,
        user_id: cfg.user_id,
    }))
}

pub fn process_a2a_ping(request: A2aPingRequest) -> Result<A2aPingResponse> {
    if request.from_agent.trim().is_empty() {
        return Err(anyhow::anyhow!("from_agent is required for A2A ping"));
    }
    if request.to_agent.trim().is_empty() {
        return Err(anyhow::anyhow!("to_agent is required for A2A ping"));
    }
    if request.message_id.trim().is_empty() {
        return Err(anyhow::anyhow!("message_id is required for A2A ping"));
    }

    let correlation_id = request
        .correlation_id
        .clone()
        .unwrap_or_else(|| request.message_id.clone());

    Ok(A2aPingResponse {
        from_agent: request.to_agent.clone(),
        to_agent: request.from_agent.clone(),
        message_id: format!("ack-{}", request.message_id),
        correlation_id,
        acknowledged_message_id: request.message_id,
        status: "acknowledged".to_string(),
        payload: json!({
            "accepted": true,
            "protocol": "zavora-a2a-v1"
        }),
    })
}

/// Body of `POST /v1/admin/freeze`; every field is optional.
#[derive(Debug, Default, Deserialize)]
pub struct FreezeRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

/// The kill switch's state, as the admin endpoints report it.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct GovernanceResponse {
    pub frozen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn governance_state(control: &adk_rust::GovernanceControl) -> GovernanceResponse {
    GovernanceResponse {
        frozen: control.is_frozen(),
        reason: control.is_frozen().then(|| control.reason()).flatten(),
    }
}

/// Freeze `control` with `reason` (a default when empty) and report its state.
pub fn admin_freeze(
    control: &adk_rust::GovernanceControl,
    reason: Option<&str>,
) -> GovernanceResponse {
    let reason = reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or("frozen through POST /v1/admin/freeze");
    tracing::warn!(reason, "kill switch: freezing every run of this server");
    control.freeze(reason);
    governance_state(control)
}

/// Lift a freeze on `control` and report its state.
pub fn admin_unfreeze(control: &adk_rust::GovernanceControl) -> GovernanceResponse {
    tracing::info!("kill switch: lifting the freeze on this server");
    control.unfreeze();
    governance_state(control)
}

/// Refuse new work while the kill switch is on.
pub fn refuse_if_frozen(
    control: &adk_rust::GovernanceControl,
) -> std::result::Result<(), ApiError> {
    if control.is_frozen() {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "the kill switch is on ({}); no run starts until POST /v1/admin/unfreeze",
                control.reason().unwrap_or_else(|| "frozen".to_string())
            ),
        ));
    }
    Ok(())
}

/// `POST /v1/admin/freeze`: stop every run of this server before its next tool
/// or model call. Requires the bearer token when one is configured.
pub async fn handle_admin_freeze(
    State(state): State<Arc<ServerState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult<GovernanceResponse> {
    check_server_auth(&state, &headers)?;
    let request = if body.iter().all(u8::is_ascii_whitespace) {
        FreezeRequest::default()
    } else {
        serde_json::from_slice::<FreezeRequest>(&body).map_err(|error| {
            api_error(
                StatusCode::BAD_REQUEST,
                format!("invalid freeze request: {error}"),
            )
        })?
    };
    Ok(Json(admin_freeze(
        &state.governance,
        request.reason.as_deref(),
    )))
}

/// `POST /v1/admin/unfreeze`: lift the kill switch.
pub async fn handle_admin_unfreeze(
    State(state): State<Arc<ServerState>>,
    headers: axum::http::HeaderMap,
) -> ApiResult<GovernanceResponse> {
    check_server_auth(&state, &headers)?;
    Ok(Json(admin_unfreeze(&state.governance)))
}

#[derive(Debug, Deserialize)]
pub struct InterruptRequest {
    pub session_id: String,
}

#[derive(Debug, Serialize)]
pub struct InterruptResponse {
    pub interrupted: bool,
    pub session_id: String,
}

/// Interrupt a running agent session through the ADK-Rust v2 runner.
pub async fn handle_interrupt(
    State(state): State<Arc<ServerState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<InterruptRequest>,
) -> ApiResult<InterruptResponse> {
    check_server_auth(&state, &headers)?;

    let session_id = request.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "session_id is required for interrupt",
        ));
    }

    // Look up the runner for this session and call interrupt()
    let cache = state.runner_cache.read().await;
    let mut interrupted = false;
    for (key, runner) in cache.iter() {
        if key.ends_with(&format!("::{}", session_id)) {
            interrupted = runner.interrupt(&session_id);
            break;
        }
    }

    state.telemetry.emit(
        "server.interrupt",
        json!({
            "session_id": session_id,
            "interrupted": interrupted,
        }),
    );

    Ok(Json(InterruptResponse {
        interrupted,
        session_id,
    }))
}

pub async fn handle_a2a_ping(
    State(state): State<Arc<ServerState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<A2aPingRequest>,
) -> ApiResult<A2aPingResponse> {
    check_server_auth(&state, &headers)?;
    state.telemetry.emit(
        "a2a.ping.received",
        json!({
            "from_agent": request.from_agent.clone(),
            "to_agent": request.to_agent.clone(),
            "message_id": request.message_id.clone()
        }),
    );
    let response = process_a2a_ping(request)
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err.to_string()))?;
    state.telemetry.emit(
        "a2a.ping.responded",
        json!({
            "message_id": response.message_id,
            "status": response.status
        }),
    );
    Ok(Json(response))
}

pub fn build_server_router(state: Arc<ServerState>) -> AxumRouter {
    AxumRouter::new()
        .route("/healthz", get(handle_server_health))
        .route("/v1/ask", post(handle_server_ask))
        .route("/v1/interrupt", post(handle_interrupt))
        .route("/v1/admin/freeze", post(handle_admin_freeze))
        .route("/v1/admin/unfreeze", post(handle_admin_unfreeze))
        .route("/v1/a2a/ping", post(handle_a2a_ping))
        .with_state(state)
}

pub async fn run_server(
    cfg: RuntimeConfig,
    host: String,
    port: u16,
    telemetry: &TelemetrySink,
) -> Result<()> {
    let addr = format!("{host}:{port}")
        .parse::<SocketAddr>()
        .with_context(|| format!("invalid server bind address '{}:{}'", host, port))?;
    let retrieval = build_retrieval_service(&cfg)?;
    let runtime_tools = resolve_runtime_tools(&cfg).await;
    let tool_confirmation = resolve_tool_confirmation_settings(&cfg, &runtime_tools);
    let (model, resolved_provider, model_name) = resolve_model(&cfg)?;
    let provider_label = format!("{:?}", resolved_provider).to_ascii_lowercase();
    telemetry.emit(
        "model.resolved",
        json!({
            "provider": provider_label.clone(),
            "model": model_name.clone(),
            "path": "server"
        }),
    );
    let server_agent = build_single_agent_with_tools(
        model,
        runtime_tools.tools(),
        tool_confirmation.policy.clone(),
        Duration::from_secs(cfg.tool_timeout_secs),
        Some(&cfg),
    )?;
    let session_service = build_session_service(&cfg).await?;
    let warm_runner = Arc::new(
        build_runner_with_session_service(
            server_agent.clone(),
            &cfg,
            session_service.clone(),
            Some(tool_confirmation.run_config.clone()),
        )
        .await?,
    );
    let mut runner_cache = HashMap::new();
    runner_cache.insert(server_runner_cache_key(&cfg), warm_runner);
    let state = Arc::new(ServerState {
        cfg: cfg.clone(),
        retrieval,
        telemetry: telemetry.clone(),
        server_agent,
        session_service,
        run_config: tool_confirmation.run_config.clone(),
        provider_label: provider_label.clone(),
        model_name: model_name.clone(),
        runner_cache: Arc::new(tokio::sync::RwLock::new(runner_cache)),
        auth_token: std::env::var("ZAVORA_SERVER_AUTH_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        runner_cache_max: cfg.server_runner_cache_max.max(1),
        governance: crate::governance::process_control().clone(),
    });

    telemetry.emit(
        "server.started",
        json!({
            "host": host,
            "port": port,
            "profile": cfg.profile,
            "session_backend": format!("{:?}", cfg.session_backend),
            "provider": provider_label,
            "model": model_name
        }),
    );

    println!(
        "Server mode listening on http://{} (health: /healthz, ask: /v1/ask, interrupt: /v1/interrupt, a2a: /v1/a2a/ping)",
        addr
    );

    // Requirement 11.2: a non-loopback bind with no token is an unauthenticated
    // remote tool-execution endpoint. Refuse rather than warn, because the
    // failure mode is silent and the blast radius is the whole workspace.
    if !addr.ip().is_loopback() && state.auth_token.is_none() {
        anyhow::bail!(
            "refusing to bind {addr}: tool execution would be unauthenticated.\n\
             Set ZAVORA_SERVER_AUTH_TOKEN to require a bearer token, or bind 127.0.0.1."
        );
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("failed to bind server listener")?;
    axum::serve(listener, build_server_router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("server runtime failed")
}

pub async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => { println!("\nReceived Ctrl+C, shutting down gracefully..."); }
        _ = terminate => { println!("\nReceived SIGTERM, shutting down gracefully..."); }
    }
}

pub fn run_a2a_smoke(telemetry: &TelemetrySink) -> Result<()> {
    let request = A2aPingRequest {
        from_agent: "sales-agent".to_string(),
        to_agent: "procurement-agent".to_string(),
        message_id: "msg-001".to_string(),
        correlation_id: Some("corr-001".to_string()),
        payload: json!({ "intent": "supply-check" }),
    };
    let response = process_a2a_ping(request.clone())?;

    if response.acknowledged_message_id != request.message_id {
        return Err(anyhow::anyhow!(
            "a2a smoke failed: ack id '{}' does not match request id '{}'",
            response.acknowledged_message_id,
            request.message_id
        ));
    }
    if response.correlation_id != "corr-001" {
        return Err(anyhow::anyhow!(
            "a2a smoke failed: expected correlation_id corr-001 but got '{}'",
            response.correlation_id
        ));
    }

    telemetry.emit(
        "a2a.smoke.passed",
        json!({
            "from_agent": request.from_agent,
            "to_agent": request.to_agent,
            "message_id": request.message_id
        }),
    );
    println!("A2A smoke passed: basic request/ack contract is valid.");
    Ok(())
}

#[cfg(test)]
mod exposure_tests {
    use super::*;

    /// Requirement 11.3: token comparison must not leak a common prefix through
    /// timing, and must still be correct.
    #[test]
    fn constant_time_comparison_is_correct() {
        assert!(constant_time_eq("secret-token", "secret-token"));
        assert!(!constant_time_eq("secret-token", "secret-tokeN"));
        assert!(!constant_time_eq("secret", "secret-token"));
        assert!(!constant_time_eq("", "x"));
        assert!(constant_time_eq("", ""));
    }

    /// Requirement 11.2: the guard that refuses an unauthenticated non-loopback
    /// bind must distinguish loopback from routable addresses.
    #[test]
    fn only_loopback_may_bind_without_a_token() {
        use std::net::SocketAddr;

        for loopback in ["127.0.0.1:8787", "[::1]:8787"] {
            let addr: SocketAddr = loopback.parse().expect("valid address");
            assert!(
                addr.ip().is_loopback(),
                "{loopback} should be recognized as loopback"
            );
        }

        for routable in ["0.0.0.0:8787", "192.168.1.10:8787", "[::]:8787"] {
            let addr: SocketAddr = routable.parse().expect("valid address");
            assert!(
                !addr.ip().is_loopback(),
                "{routable} must not be treated as loopback"
            );
        }
    }
}

#[cfg(test)]
mod kill_switch_tests {
    use super::*;

    /// The admin endpoints freeze and lift the server's kill switch, and a
    /// frozen server refuses new asks with 503 and the reason.
    #[test]
    fn freeze_refuses_new_runs_until_unfrozen() {
        let control = adk_rust::GovernanceControl::new();
        assert!(refuse_if_frozen(&control).is_ok());

        let frozen = admin_freeze(&control, Some("  incident 12  "));
        assert_eq!(
            frozen,
            GovernanceResponse {
                frozen: true,
                reason: Some("incident 12".to_string()),
            }
        );
        let (status, Json(body)) = refuse_if_frozen(&control).expect_err("frozen");
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            body["error"].as_str().unwrap().contains("incident 12"),
            "{body}"
        );

        assert_eq!(
            admin_unfreeze(&control),
            GovernanceResponse {
                frozen: false,
                reason: None,
            }
        );
        assert!(refuse_if_frozen(&control).is_ok());
    }

    #[test]
    fn an_empty_reason_gets_a_default() {
        let control = adk_rust::GovernanceControl::new();
        let frozen = admin_freeze(&control, Some(""));
        assert_eq!(
            frozen.reason.as_deref(),
            Some("frozen through POST /v1/admin/freeze")
        );
    }
}
