pub mod observatory;

use adaptive_learning::AdaptiveLearningSummary;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use backtesting::BacktestReport;
use chrono::{DateTime, Utc};
use derivatives::DerivativesAnalysis;
use domain::{EvidenceEnvelope, Position, Symbol};
use liquidity::EstimatedLiquidationZone;
use opportunity::RankedOpportunity;
use portfolio::PortfolioRiskSnapshot;
use runtime::{EngineRuntime, PerformanceSummary, SymbolFullAnalysis, SystemHealthReport};
use security::{ApiRateLimiter, ApiScope, AuthRegistry};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use strategy_evolution::StrategyCandidateRecord;
use tower_http::limit::RequestBodyLimitLayer;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi, ToSchema};
use uuid::Uuid;

#[derive(Clone)]
pub struct ApiState {
    pub runtime: Arc<EngineRuntime>,
    pub auth: Arc<RwLock<AuthRegistry>>,
    pub rate_limiter: Arc<ApiRateLimiter>,
    pub require_hmac: bool,
    pub hmac_window_secs: i64,
}

impl ApiState {
    pub fn new(
        runtime: Arc<EngineRuntime>,
        auth: Arc<RwLock<AuthRegistry>>,
        require_hmac: bool,
        hmac_window_secs: i64,
        rate_limit_rpm: u32,
    ) -> Self {
        Self {
            runtime,
            auth,
            rate_limiter: Arc::new(ApiRateLimiter::new(rate_limit_rpm)),
            require_hmac,
            hmac_window_secs,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ApiErrorBody {
    pub error: String,
    pub code: String,
    pub timestamp_utc: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BacktestRequest {
    pub symbol: String,
    pub days: Option<u32>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PaperSimulateRequest {
    pub symbol: String,
    pub days: Option<u32>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct StrategyProposalRequest {
    pub strategy_id: String,
    pub target_version: i64,
    pub rationale: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StrategyProposalResponse {
    pub proposal_id: Uuid,
    pub strategy_id: String,
    pub target_version: i64,
    pub status: String,
    pub note: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SqueezeOpportunity {
    pub symbol: Symbol,
    pub short_squeeze_score: f64,
    pub long_squeeze_score: f64,
    pub funding_rate_bps: f64,
    pub explanation: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WhaleActivityItem {
    pub symbol: Symbol,
    pub smart_money_proxy_score: f64,
    pub whale_trade_count: usize,
    pub cvd: f64,
    pub anomaly_hypothesis: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NoEntryDiagnostic {
    pub decision_id: Uuid,
    pub symbol: Symbol,
    pub reason_code: String,
    pub explanation: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NotificationItem {
    pub notification_id: Uuid,
    pub kind: String,
    pub symbol: Symbol,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct LimitQuery {
    pub limit: Option<usize>,
}

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer_auth",
                SecurityScheme::Http(
                    HttpBuilder::new()
                        .scheme(HttpAuthScheme::Bearer)
                        .bearer_format("ScopedToken + HMAC-SHA256")
                        .description(Some(
                            "Least-privilege Muse scoped Bearer token. Pair with X-Timestamp, optional X-Nonce, and X-Signature HMAC-SHA256 headers.",
                        ))
                        .build(),
                ),
            );
        }
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Autonomous Predictive Quantitative Trading Engine API",
        version = "0.1.0",
        description = "Headless, AI-independent, Zero-LLM Binance Futures quantitative trading engine OpenAPI connector for Muse from Meta and external diagnostic agents. Strict least-privilege read/research/paper scopes only; live order execution, kill-switch reset, secrets, SSH, and withdrawals are permanently prohibited."
    ),
    modifiers(&SecurityAddon),
    security(("bearer_auth" = [])),
    paths(
        get_system_health,
        get_market_analysis,
        get_market_drivers,
        get_liquidation_zones,
        get_scanner_opportunities,
        get_squeeze_intelligence,
        get_whale_activity,
        get_risk_portfolio,
        post_research_backtest,
        post_paper_simulate,
        get_no_entry_diagnostics,
        get_performance_summary,
        get_learning_summary,
        get_strategy_candidates,
        post_strategy_proposal,
        get_active_positions,
        get_recent_notifications,
        get_recent_counterfactuals,
        forbidden_live_execution
    ),
    components(schemas(
        ApiErrorBody,
        BacktestRequest,
        PaperSimulateRequest,
        StrategyProposalRequest,
        StrategyProposalResponse,
        SqueezeOpportunity,
        WhaleActivityItem,
        NoEntryDiagnostic,
        NotificationItem
    ))
)]
pub struct EngineOpenApiDoc;

pub fn openapi_json_pretty() -> String {
    EngineOpenApiDoc::openapi()
        .to_pretty_json()
        .unwrap_or_else(|_| "{}".to_string())
}

pub fn build_router(state: ApiState) -> Router {
    Router::new()
        .route("/openapi.json", get(get_openapi_spec))
        .route("/api/v1/system/health", get(get_system_health))
        .route("/api/v1/market/{pair}/analysis", get(get_market_analysis))
        .route("/api/v1/market/{pair}/drivers", get(get_market_drivers))
        .route(
            "/api/v1/market/{pair}/liquidation-zones",
            get(get_liquidation_zones),
        )
        .route(
            "/api/v1/scanner/opportunities",
            get(get_scanner_opportunities),
        )
        .route("/api/v1/intelligence/squeeze", get(get_squeeze_intelligence))
        .route(
            "/api/v1/intelligence/whale-activity",
            get(get_whale_activity),
        )
        .route("/api/v1/risk/portfolio", get(get_risk_portfolio))
        .route("/api/v1/research/backtest", post(post_research_backtest))
        .route("/api/v1/paper/simulate", post(post_paper_simulate))
        .route("/api/v1/diagnostics/no-entry", get(get_no_entry_diagnostics))
        .route("/api/v1/performance/summary", get(get_performance_summary))
        .route("/api/v1/learning/summary", get(get_learning_summary))
        .route("/api/v1/strategies/candidates", get(get_strategy_candidates))
        .route("/api/v1/strategies/propose", post(post_strategy_proposal))
        .route("/api/v1/positions/active", get(get_active_positions))
        .route("/api/v1/notifications/recent", get(get_recent_notifications))
        .route(
            "/api/v1/counterfactuals/recent",
            get(get_recent_counterfactuals),
        )
        // Explicit hard-deny trap routes proving Muse security boundaries (PRD Doc 06 Sec 2)
        .route("/api/v1/live/order", post(forbidden_live_execution))
        .route("/api/v1/system/kill-switch/reset", post(forbidden_live_execution))
        .route("/api/v1/exchange/secrets", get(forbidden_live_execution))
        .route("/api/v1/wallet/withdraw", post(forbidden_live_execution))
        .merge(observatory::observatory_routes())
        .layer(RequestBodyLimitLayer::new(256 * 1024))
        .with_state(state)
}

pub(crate) fn err_response(status: StatusCode, code: &str, msg: impl Into<String>) -> Response {
    (
        status,
        Json(ApiErrorBody {
            error: msg.into(),
            code: code.into(),
            timestamp_utc: Utc::now(),
        }),
    )
        .into_response()
}

fn authorize_and_audit(
    state: &ApiState,
    headers: &HeaderMap,
    method: &str,
    path: &str,
    raw_body_bytes: &[u8],
    required_scope: ApiScope,
    started: Instant,
) -> Result<String, Response> {
    let auth_header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| {
            let _ = state.runtime.store.insert_api_audit(
                "anonymous",
                &format!("{required_scope:?}"),
                method,
                path,
                401,
                started.elapsed().as_millis() as i64,
            );
            err_response(
                StatusCode::UNAUTHORIZED,
                "MISSING_BEARER_TOKEN",
                "Authorization: Bearer <scoped-token> header is required",
            )
        })?;

    let registry = state.auth.read().unwrap();
    let token = registry
        .authorize_bearer(auth_header, required_scope)
        .map_err(|e| {
            let _ = state.runtime.store.insert_api_audit(
                "unauthorized",
                &format!("{required_scope:?}"),
                method,
                path,
                403,
                started.elapsed().as_millis() as i64,
            );
            err_response(StatusCode::FORBIDDEN, "INSUFFICIENT_SCOPE", e.to_string())
        })?;

    // Per-token RPM rate limit enforcement (protects 2-core VPS CPU from abuse)
    if let Err(e) = state.rate_limiter.check_rate_limit(&token.token_id) {
        let _ = state.runtime.store.insert_api_audit(
            &token.token_id,
            &format!("{required_scope:?}"),
            method,
            path,
            429,
            started.elapsed().as_millis() as i64,
        );
        return Err(err_response(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMIT_EXCEEDED",
            e.to_string(),
        ));
    }

    if state.require_hmac {
        let ts = headers
            .get("x-timestamp")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(|| {
                let _ = state.runtime.store.insert_api_audit(
                    &token.token_id,
                    &format!("{required_scope:?}"),
                    method,
                    path,
                    401,
                    started.elapsed().as_millis() as i64,
                );
                err_response(
                    StatusCode::UNAUTHORIZED,
                    "MISSING_HMAC_TIMESTAMP",
                    "X-Timestamp header required",
                )
            })?;
        let sig = headers
            .get("x-signature")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                let _ = state.runtime.store.insert_api_audit(
                    &token.token_id,
                    &format!("{required_scope:?}"),
                    method,
                    path,
                    401,
                    started.elapsed().as_millis() as i64,
                );
                err_response(
                    StatusCode::UNAUTHORIZED,
                    "MISSING_HMAC_SIGNATURE",
                    "X-Signature header required",
                )
            })?;
        let nonce = headers.get("x-nonce").and_then(|v| v.to_str().ok());
        registry
            .verify_hmac_request(
                token,
                ts,
                nonce,
                method,
                path,
                raw_body_bytes,
                sig,
                state.hmac_window_secs,
            )
            .map_err(|e| {
                let _ = state.runtime.store.insert_api_audit(
                    &token.token_id,
                    &format!("{required_scope:?}"),
                    method,
                    path,
                    401,
                    started.elapsed().as_millis() as i64,
                );
                err_response(StatusCode::UNAUTHORIZED, "INVALID_HMAC", e.to_string())
            })?;
    }

    let _ = state.runtime.store.insert_api_audit(
        &token.token_id,
        &format!("{required_scope:?}"),
        method,
        path,
        200,
        started.elapsed().as_millis() as i64,
    );
    Ok(token.token_id.clone())
}

async fn get_openapi_spec() -> impl IntoResponse {
    (
        StatusCode::OK,
        [("content-type", "application/json")],
        openapi_json_pretty(),
    )
}

#[utoipa::path(
    get,
    path = "/api/v1/system/health",
    responses((status = 200, description = "System health, VPS resource telemetry, and operational mode"))
)]
async fn get_system_health(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/system/health",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let report: SystemHealthReport = state.runtime.system_health();
    Json(EvidenceEnvelope::factual(
        "vps_local_telemetry+sqlite_wal+binance_futures",
        "resource_guardian+sqlite_health_check",
        0.0,
        1.0,
        report,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/market/{pair}/analysis",
    params(("pair" = String, Path, description = "Binance Futures USDT pair, e.g. BTCUSDT")),
    responses((status = 200, description = "Compact structured multi-scenario quantitative analysis"))
)]
async fn get_market_analysis(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(pair): Path<String>,
) -> Response {
    let started = Instant::now();
    let path = format!("/api/v1/market/{pair}/analysis");
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        &path,
        b"",
        ApiScope::RunAnalysis,
        started,
    ) {
        return resp;
    }
    let sym = Symbol::new(pair);
    match state.runtime.analyze_symbol(&sym) {
        Ok(analysis) => {
            let uncert = analysis.prediction.uncertainty_score;
            let cal = analysis.prediction.calibration_multiplier;
            let env: EvidenceEnvelope<SymbolFullAnalysis> = EvidenceEnvelope::factual(
                "binance_futures_klines_depth_derivatives",
                "kalman+ewma+hurst+cusum+bayesian_multi_scenario",
                uncert,
                cal,
                analysis,
            );
            Json(env).into_response()
        }
        Err(e) => err_response(StatusCode::NOT_FOUND, "SYMBOL_UNAVAILABLE", e.to_string()),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/market/{pair}/drivers",
    params(("pair" = String, Path, description = "Futures pair e.g. SOLUSDT")),
    responses((status = 200, description = "Contextual price drivers (OI, funding, short covering vs fresh buildup)"))
)]
async fn get_market_drivers(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(pair): Path<String>,
) -> Response {
    let started = Instant::now();
    let path = format!("/api/v1/market/{pair}/drivers");
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        &path,
        b"",
        ApiScope::ReadMarket,
        started,
    ) {
        return resp;
    }
    let sym = Symbol::new(pair);
    match state.runtime.analyze_symbol(&sym) {
        Ok(a) => {
            let env: EvidenceEnvelope<DerivativesAnalysis> = EvidenceEnvelope::factual(
                "binance_futures_oi_funding_mark_price",
                "contextual_price_oi_funding_driver_matrix",
                a.prediction.uncertainty_score,
                a.prediction.calibration_multiplier,
                a.derivatives,
            );
            Json(env).into_response()
        }
        Err(e) => err_response(StatusCode::NOT_FOUND, "SYMBOL_UNAVAILABLE", e.to_string()),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/market/{pair}/liquidation-zones",
    params(("pair" = String, Path, description = "Futures pair e.g. ETHUSDT")),
    responses((status = 200, description = "Estimated liquidation heatmap clusters (explicitly flagged as statistical estimate)"))
)]
async fn get_liquidation_zones(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(pair): Path<String>,
) -> Response {
    let started = Instant::now();
    let path = format!("/api/v1/market/{pair}/liquidation-zones");
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        &path,
        b"",
        ApiScope::ReadMarket,
        started,
    ) {
        return resp;
    }
    let sym = Symbol::new(pair);
    match state.runtime.analyze_symbol(&sym) {
        Ok(a) => {
            let env: EvidenceEnvelope<Vec<EstimatedLiquidationZone>> = EvidenceEnvelope::estimate(
                "binance_futures_mark_price_leverage_tiers",
                "estimated_leverage_liquidation_cluster_model",
                0.35,
                0.70,
                a.liquidity.estimated_liquidation_zones,
            );
            Json(env).into_response()
        }
        Err(e) => err_response(StatusCode::NOT_FOUND, "SYMBOL_UNAVAILABLE", e.to_string()),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/scanner/opportunities",
    responses((status = 200, description = "Hierarchical scanner & opportunity-cost ranked futures setups"))
)]
async fn get_scanner_opportunities(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/scanner/opportunities",
        b"",
        ApiScope::RunAnalysis,
        started,
    ) {
        return resp;
    }
    match state.runtime.scan_opportunities().await {
        Ok(opps) => {
            let env: EvidenceEnvelope<Vec<RankedOpportunity>> = EvidenceEnvelope::factual(
                "binance_futures_universe",
                "hierarchical_scanner_300_50_10_opportunity_cost_ranking",
                0.25,
                0.85,
                opps,
            );
            Json(env).into_response()
        }
        Err(e) => err_response(StatusCode::BAD_GATEWAY, "SCANNER_ERROR", e.to_string()),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/intelligence/squeeze",
    responses((status = 200, description = "Short and long squeeze radar across scanned universe"))
)]
async fn get_squeeze_intelligence(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/intelligence/squeeze",
        b"",
        ApiScope::RunAnalysis,
        started,
    ) {
        return resp;
    }
    let syms = state.runtime.market_data.read().unwrap().all_symbols();
    let mut items = Vec::new();
    for s in syms {
        if let Ok(a) = state.runtime.analyze_symbol(&s) {
            items.push(SqueezeOpportunity {
                symbol: s,
                short_squeeze_score: a.derivatives.short_squeeze_score,
                long_squeeze_score: a.derivatives.long_squeeze_score,
                funding_rate_bps: a.derivatives.funding_rate_bps,
                explanation: a.derivatives.explanation,
            });
        }
    }
    items.sort_by(|a, b| {
        b.short_squeeze_score
            .max(b.long_squeeze_score)
            .partial_cmp(&a.short_squeeze_score.max(a.long_squeeze_score))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Json(EvidenceEnvelope::estimate(
        "binance_futures_funding_oi_liquidations",
        "crowding_and_squeeze_composite_score",
        0.30,
        0.78,
        items,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/intelligence/whale-activity",
    responses((status = 200, description = "Statistical Smart Money Proxy & large-ticket order flow estimate"))
)]
async fn get_whale_activity(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/intelligence/whale-activity",
        b"",
        ApiScope::RunAnalysis,
        started,
    ) {
        return resp;
    }
    let syms = state.runtime.market_data.read().unwrap().all_symbols();
    let mut items = Vec::new();
    for s in syms {
        if let Ok(a) = state.runtime.analyze_symbol(&s) {
            items.push(WhaleActivityItem {
                symbol: s,
                smart_money_proxy_score: a.order_flow.smart_money_proxy_score,
                whale_trade_count: a.order_flow.whale_trade_count,
                cvd: a.order_flow.cvd,
                anomaly_hypothesis: a.order_flow.anomaly_note,
            });
        }
    }
    Json(EvidenceEnvelope::estimate(
        "binance_futures_aggtrades_and_depth",
        "large_ticket_cvd_and_ofi_proxy",
        0.40,
        0.72,
        items,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/risk/portfolio",
    responses((status = 200, description = "Real-time portfolio exposure, drawdowns, margin reserve, and mode"))
)]
async fn get_risk_portfolio(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/risk/portfolio",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let snap: PortfolioRiskSnapshot = state.runtime.portfolio_snapshot();
    Json(EvidenceEnvelope::factual(
        "portfolio_book+risk_gateway",
        "mark_to_market_exposure_and_drawdown_ledger",
        0.0,
        1.0,
        snap,
    ))
    .into_response()
}

/// Verifies raw wire-byte HMAC BEFORE parsing JSON (closes canonicalization & pre-auth parsing risks).
#[utoipa::path(
    post,
    path = "/api/v1/research/backtest",
    request_body = BacktestRequest,
    responses((status = 200, description = "Cost-aware deterministic historical backtest summary"))
)]
async fn post_research_backtest(
    State(state): State<ApiState>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "POST",
        "/api/v1/research/backtest",
        &raw_body,
        ApiScope::RunBacktest,
        started,
    ) {
        return resp;
    }
    let req: BacktestRequest = match serde_json::from_slice(&raw_body) {
        Ok(r) => r,
        Err(e) => return err_response(StatusCode::BAD_REQUEST, "INVALID_JSON", e.to_string()),
    };
    let sym = Symbol::new(req.symbol);
    let report: BacktestReport = state
        .runtime
        .run_ondemand_backtest(&sym, req.days.unwrap_or(30));
    Json(EvidenceEnvelope::factual(
        "parquet_zstd_or_bounded_replay",
        "event_driven_cost_aware_backtest_fee_funding_slippage",
        0.20,
        0.85,
        report,
    ))
    .into_response()
}

#[utoipa::path(
    post,
    path = "/api/v1/paper/simulate",
    request_body = PaperSimulateRequest,
    responses((status = 200, description = "Bounded paper trading simulation permitted for Muse"))
)]
async fn post_paper_simulate(
    State(state): State<ApiState>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "POST",
        "/api/v1/paper/simulate",
        &raw_body,
        ApiScope::PaperTrading,
        started,
    ) {
        return resp;
    }
    let req: PaperSimulateRequest = match serde_json::from_slice(&raw_body) {
        Ok(r) => r,
        Err(e) => return err_response(StatusCode::BAD_REQUEST, "INVALID_JSON", e.to_string()),
    };
    let sym = Symbol::new(req.symbol);
    let report = state
        .runtime
        .run_ondemand_backtest(&sym, req.days.unwrap_or(14));
    Json(EvidenceEnvelope::factual(
        "paper_sandbox_only",
        "bounded_paper_simulation",
        0.20,
        0.85,
        report,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/diagnostics/no-entry",
    responses((status = 200, description = "Explains why the engine chose WAIT instead of entering"))
)]
async fn get_no_entry_diagnostics(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(q): Query<LimitQuery>,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/diagnostics/no-entry",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let items: Vec<NoEntryDiagnostic> = state
        .runtime
        .recent_no_entry_diagnostics(q.limit.unwrap_or(20).min(100))
        .into_iter()
        .map(|d| NoEntryDiagnostic {
            decision_id: d.decision_id,
            symbol: d.symbol,
            reason_code: d.reason_code,
            explanation: d.explanation,
            created_at: d.created_at,
        })
        .collect();
    Json(EvidenceEnvelope::factual(
        "sqlite_wal_decision_logs",
        "decision_attribution_audit",
        0.0,
        1.0,
        items,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/performance/summary",
    responses((status = 200, description = "Net trading performance & Prediction Accountability (Brier score & calibration)"))
)]
async fn get_performance_summary(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/performance/summary",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let summary: PerformanceSummary = state.runtime.performance_summary();
    Json(EvidenceEnvelope::factual(
        "sqlite_wal_trades_and_predictions",
        "net_expectancy_and_brier_reliability_calibration",
        0.0,
        1.0,
        summary,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/learning/summary",
    responses((status = 200, description = "Statistical adaptive learning summary, strategy weights, and decay alerts"))
)]
async fn get_learning_summary(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/learning/summary",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let summary: AdaptiveLearningSummary = state.runtime.learning_summary();
    Json(EvidenceEnvelope::factual(
        "statistical_experience_store",
        "online_regime_expectancy_and_decay_detection",
        0.05,
        0.95,
        summary,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/strategies/candidates",
    responses((status = 200, description = "Rule-based strategy evolution pipeline: Candidates, Shadow, Challenger, Champion"))
)]
async fn get_strategy_candidates(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/strategies/candidates",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let cands: Vec<StrategyCandidateRecord> = state.runtime.strategy_candidates();
    Json(EvidenceEnvelope::factual(
        "strategy_evolution_registry",
        "walk_forward_shadow_champion_challenger",
        0.05,
        0.95,
        cands,
    ))
    .into_response()
}

#[utoipa::path(
    post,
    path = "/api/v1/strategies/propose",
    request_body = StrategyProposalRequest,
    responses((status = 202, description = "Strategy change proposal queued; requires separate local operator approval"))
)]
async fn post_strategy_proposal(
    State(state): State<ApiState>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    let started = Instant::now();
    let token_id = match authorize_and_audit(
        &state,
        &headers,
        "POST",
        "/api/v1/strategies/propose",
        &raw_body,
        ApiScope::ProposeStrategyChange,
        started,
    ) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let req: StrategyProposalRequest = match serde_json::from_slice(&raw_body) {
        Ok(r) => r,
        Err(e) => return err_response(StatusCode::BAD_REQUEST, "INVALID_JSON", e.to_string()),
    };

    match state.runtime.create_strategy_proposal(
        req.strategy_id,
        req.target_version,
        token_id,
        req.rationale,
    ) {
        Ok(rec) => (
            StatusCode::ACCEPTED,
            Json(StrategyProposalResponse {
                proposal_id: rec.proposal_id,
                strategy_id: rec.strategy_id,
                target_version: rec.target_version,
                status: rec.status,
                note: "Queued as PENDING_APPROVAL. External connectors cannot directly switch live strategies; approve via local operator CLI.".into(),
            }),
        )
            .into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "PROPOSAL_ERROR", e.to_string()),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/positions/active",
    responses((status = 200, description = "Currently open futures positions with live FSM stage & Trade Thesis"))
)]
async fn get_active_positions(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/positions/active",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let positions: Vec<Position> = state.runtime.active_positions();
    Json(EvidenceEnvelope::factual(
        "sqlite_wal_positions+exchange_reconciliation",
        "11_stage_lifecycle_fsm",
        0.0,
        1.0,
        positions,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/notifications/recent",
    responses((status = 200, description = "Recent structured SETUP/UPDATE/CLOSE reports"))
)]
async fn get_recent_notifications(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(q): Query<LimitQuery>,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/notifications/recent",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let items: Vec<NotificationItem> = state
        .runtime
        .recent_notifications(q.limit.unwrap_or(20).min(100))
        .into_iter()
        .map(|n| NotificationItem {
            notification_id: n.notification_id,
            kind: n.kind,
            symbol: n.symbol,
            body: n.body,
            created_at: n.created_at,
        })
        .collect();
    Json(EvidenceEnvelope::factual(
        "sqlite_wal_notifications",
        "structured_setup_update_close_reports",
        0.0,
        1.0,
        items,
    ))
    .into_response()
}

#[utoipa::path(
    get,
    path = "/api/v1/counterfactuals/recent",
    responses((status = 200, description = "Persisted post-trade counterfactual alternative exit comparisons"))
)]
async fn get_recent_counterfactuals(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(q): Query<LimitQuery>,
) -> Response {
    let started = Instant::now();
    if let Err(resp) = authorize_and_audit(
        &state,
        &headers,
        "GET",
        "/api/v1/counterfactuals/recent",
        b"",
        ApiScope::ReadPerformance,
        started,
    ) {
        return resp;
    }
    let items = state
        .runtime
        .recent_counterfactuals(q.limit.unwrap_or(20).min(100));
    Json(EvidenceEnvelope::factual(
        "sqlite_wal_counterfactuals",
        "post_trade_alternative_exit_regret",
        0.0,
        1.0,
        items,
    ))
    .into_response()
}

#[utoipa::path(
    post,
    path = "/api/v1/live/order",
    responses((status = 403, description = "Permanently forbidden for external/Muse connectors"))
)]
async fn forbidden_live_execution(
    State(state): State<ApiState>,
    method: Method,
    uri: Uri,
) -> Response {
    let _ = state.runtime.store.insert_api_audit(
        "external_forbidden_attempt",
        "FORBIDDEN_POLICY_TRAP",
        method.as_str(),
        uri.path(),
        403,
        0,
    );
    err_response(
        StatusCode::FORBIDDEN,
        "PERMANENTLY_FORBIDDEN_EXTERNAL_OP",
        "External/Muse OpenAPI connectors are permanently forbidden from executing live trades, resetting kill switch, reading exchange secrets, accessing SSH, or withdrawing funds.",
    )
}
