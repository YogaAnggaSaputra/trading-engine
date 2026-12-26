use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{header, Extensions, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use backtesting::BacktestConfig;
use chrono::Utc;
use domain::{Symbol, Timeframe};
use serde::{Deserialize, Serialize};
use simulation::{generate_synthetic_candles, ExecutionCostModel};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;
use validation::run_walk_forward_validation;

use crate::{err_response, ApiState, BacktestRequest, StrategyProposalRequest};

#[derive(Debug, Deserialize)]
pub struct WalkForwardRequest {
    pub symbol: String,
    pub days: Option<u32>,
    pub folds: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct ObservatoryQuery {
    pub token: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct TailscaleViewerInfo {
    pub network: &'static str,
    pub peer_ip: String,
    pub tailscale_user: Option<String>,
    pub tailscale_node: Option<String>,
    pub read_only_core: bool,
}

#[derive(Debug, Serialize)]
pub struct ObservatoryEnvelope<T: Serialize> {
    pub viewer: TailscaleViewerInfo,
    pub data: T,
}

/// Returns true if `ip` belongs to localhost or the Tailscale CGNAT / ULA address space:
/// - Loopback: `127.0.0.0/8`, `::1`
/// - Tailscale IPv4 CGNAT: `100.64.0.0/10`
/// - Tailscale IPv6 ULA: `fd7a:115c:a1e0::/48`
pub fn is_tailscale_or_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return true;
            }
            let o = v4.octets();
            // 100.64.0.0/10 -> 100.64.0.0 ..= 100.127.255.255
            o[0] == 100 && (o[1] & 0b1100_0000) == 64
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_tailscale_or_loopback(IpAddr::V4(mapped));
            }
            let seg = v6.segments();
            seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
        }
    }
}

fn is_private_lan(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn peer_from_extensions(extensions: &Extensions) -> Option<SocketAddr> {
    extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0)
}

fn authorize_tailscale_viewer(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    query_token: Option<&str>,
    require_token: bool,
) -> Result<TailscaleViewerInfo, Response> {
    let allow_lan = std::env::var("OBSERVATORY_ALLOW_LAN")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let is_allowed_ip = |ip: IpAddr| -> bool {
        is_tailscale_or_loopback(ip) || (allow_lan && is_private_lan(ip))
    };

    // SECURITY: Always validate the real TCP peer first so a public direct caller can NEVER
    // spoof `X-Forwarded-For: 127.0.0.1` to bypass the Tailscale network gate!
    if let Some(sock) = peer {
        if !is_allowed_ip(sock.ip()) {
            return Err(err_response(
                StatusCode::FORBIDDEN,
                "TAILSCALE_NETWORK_REQUIRED",
                format!(
                    "Observatory UI is restricted to Tailscale (100.64.0.0/10, fd7a:115c:a1e0::/48) or loopback. Rejected peer {}.",
                    sock.ip()
                ),
            ));
        }
    }

    // Only inspect X-Forwarded-For / Tailscale-User headers when arriving via local reverse proxy
    // (loopback peer such as `tailscale serve` or Caddy) or in-process test harness (`peer == None`).
    let trusted_local_proxy = peer.map(|p| p.ip().is_loopback()).unwrap_or(true);
    let forwarded_ip = if trusted_local_proxy {
        headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
    } else {
        None
    };

    let effective_ip = forwarded_ip.or_else(|| peer.map(|p| p.ip()));
    let (allowed, network_label, peer_str) = match effective_ip {
        None => (true, "in-process", "local".to_string()),
        Some(ip) => {
            if is_tailscale_or_loopback(ip) {
                let net = if ip.is_loopback() {
                    if trusted_local_proxy && headers.contains_key("tailscale-user-login") {
                        "tailscale-serve"
                    } else {
                        "loopback"
                    }
                } else {
                    "tailscale-direct"
                };
                (true, net, ip.to_string())
            } else if allow_lan && is_private_lan(ip) {
                (true, "private-lan", ip.to_string())
            } else {
                (false, "blocked", ip.to_string())
            }
        }
    };

    if !allowed {
        return Err(err_response(
            StatusCode::FORBIDDEN,
            "TAILSCALE_NETWORK_REQUIRED",
            format!(
                "Observatory UI is restricted to Tailscale (100.64.0.0/10, fd7a:115c:a1e0::/48) or loopback. Rejected peer {peer_str}."
            ),
        ));
    }

    // Optional extra token gate for API endpoints if operator configures OBSERVATORY_ACCESS_TOKEN
    if require_token {
        if let Ok(expected) = std::env::var("OBSERVATORY_ACCESS_TOKEN") {
            let expected = expected.trim();
            if !expected.is_empty() {
                let provided = headers
                    .get("x-observatory-token")
                    .and_then(|v| v.to_str().ok())
                    .or_else(|| {
                        headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.strip_prefix("Bearer "))
                    })
                    .or(query_token);
                match provided {
                    Some(tok) if security::constant_time_hex_eq(expected, tok) => {}
                    _ => {
                        return Err(err_response(
                            StatusCode::UNAUTHORIZED,
                            "OBSERVATORY_TOKEN_REQUIRED",
                            "Valid OBSERVATORY_ACCESS_TOKEN required to access Observatory API.",
                        ));
                    }
                }
            }
        }
    }

    let tailscale_user = if trusted_local_proxy {
        headers
            .get("tailscale-user-login")
            .or_else(|| headers.get("tailscale-user-name"))
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
    } else {
        None
    };
    let tailscale_node = if trusted_local_proxy {
        headers
            .get("tailscale-node-name")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
    } else {
        None
    };

    Ok(TailscaleViewerInfo {
        network: network_label,
        peer_ip: peer_str,
        tailscale_user,
        tailscale_node,
        read_only_core: true,
    })
}

fn allowed_app_origin(headers: &HeaderMap) -> Option<HeaderValue> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    match origin {
        "https://localhost"
        | "http://localhost"
        | "capacitor://localhost"
        | "http://127.0.0.1:5173" => HeaderValue::from_str(origin).ok(),
        _ => None,
    }
}

/// Strictly scoped CORS middleware for `/ui/api/*` ONLY so the bundled Capacitor Android `.apk`
/// (`https://localhost` / `capacitor://localhost`) can reach the VPS directly over Tailscale.
/// Never emits wildcard `*` and never bypasses `authorize_tailscale_viewer`.
async fn observatory_app_cors(req: Request, next: Next) -> Response {
    let origin = allowed_app_origin(req.headers());
    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        if let Some(orig) = origin {
            let h = resp.headers_mut();
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, orig);
            h.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, POST, OPTIONS"),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("Content-Type, Accept, Authorization, X-Observatory-Token"),
            );
            h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
            h.insert(header::VARY, HeaderValue::from_static("Origin"));
        }
        return resp;
    }
    let mut resp = next.run(req).await;
    if let Some(orig) = origin {
        let h = resp.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, orig);
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    resp
}

async fn cors_preflight(headers: HeaderMap) -> Response {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if let Some(orig) = allowed_app_origin(&headers) {
        let h = resp.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, orig);
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Accept, Authorization, X-Observatory-Token"),
        );
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    resp
}

pub fn observatory_routes() -> Router<ApiState> {
    let api_router = Router::new()
        .route(
            "/ui/api/snapshot",
            get(get_observatory_snapshot).options(cors_preflight),
        )
        .route("/ui/api/pulse", get(get_pulse))
        .route("/ui/api/trades", get(get_pulse_trades))
        .route("/ui/api/places", get(get_places))
        .route("/ui/api/path/{pair}", get(get_path))
        .route("/ui/api/facts", get(get_facts))
        .route("/ui/api/market", get(get_market))
        .route("/ui/api/inside", get(get_inside))
        .route("/ui/api/live", get(get_live))
        .route(
            "/ui/api/stream",
            get(get_observatory_stream).options(cors_preflight),
        )
        .route(
            "/ui/api/market/{pair}/chart",
            get(get_symbol_chart).options(cors_preflight),
        )
        .route(
            "/ui/api/counterfactuals",
            get(get_observatory_counterfactuals).options(cors_preflight),
        )
        .route(
            "/ui/api/research/backtest",
            post(post_observatory_backtest).options(cors_preflight),
        )
        .route(
            "/ui/api/research/walk-forward",
            post(post_observatory_walk_forward).options(cors_preflight),
        )
        .route(
            "/ui/api/strategies/propose",
            post(post_observatory_strategy_proposal).options(cors_preflight),
        )
        .layer(middleware::from_fn(observatory_app_cors));

    Router::new()
        .merge(api_router)
        .route("/", get(serve_spa_root))
        .route("/assets/{*file}", get(serve_spa_asset))
        .route("/{*path}", get(serve_spa_fallback))
}

async fn get_observatory_snapshot(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    let viewer = match authorize_tailscale_viewer(
        peer_from_extensions(&extensions),
        &headers,
        q.token.as_deref(),
        true,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let snap = state.runtime.observatory_snapshot();
    Json(ObservatoryEnvelope { viewer, data: snap }).into_response()
}

/// Runs `read` off the async threads (it touches SQLite) once the viewer is allowed in.
async fn read_only<T, F>(
    state: ApiState,
    extensions: Extensions,
    headers: HeaderMap,
    token: Option<String>,
    read: F,
) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&runtime::EngineRuntime) -> T + Send + 'static,
{
    let peer = peer_from_extensions(&extensions);
    let viewer = match authorize_tailscale_viewer(peer, &headers, token.as_deref(), true) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match tokio::task::spawn_blocking(move || read(&state.runtime)).await {
        Ok(data) => Json(ObservatoryEnvelope { viewer, data }).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "READ_FAILED", e.to_string()),
    }
}

/// Everything the phone app polls: account, positions, ranking, health.
async fn get_pulse(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    read_only(state, extensions, headers, q.token, |rt| rt.pulse()).await
}

async fn get_pulse_trades(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(100).min(300);
    read_only(state, extensions, headers, q.token, move |rt| rt.pulse_trades(limit)).await
}

/// Where every ranked pair stands in its 96h range; changes once an hour.
async fn get_places(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    read_only(state, extensions, headers, q.token, |rt| {
        rt.ranker().map(|r| r.places()).unwrap_or_default()
    })
    .await
}

/// Closed hourly bars of one pair as `[open time ms, high, low, close]`.
async fn get_path(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Path(pair): Path<String>,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(120).min(744);
    read_only(state, extensions, headers, q.token, move |rt| {
        let bars = rt.ranker().map(|r| r.path(&Symbol::new(pair), limit)).unwrap_or_default();
        bars.iter().map(|b| (b.t, b.h, b.l, b.c)).collect::<Vec<_>>()
    })
    .await
}

/// Why every ranked pair got its score; changes once an hour.
async fn get_facts(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    read_only(state, extensions, headers, q.token, |rt| {
        rt.ranker().map(|r| r.facts()).unwrap_or_default()
    })
    .await
}

/// Last price, 24h change and volume of the whole market.
async fn get_market(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    read_only(state, extensions, headers, q.token, |rt| rt.market_view()).await
}

/// Orders, decisions, checks and settings: the parts `pulse` leaves out.
async fn get_inside(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    read_only(state, extensions, headers, q.token, |rt| rt.inside_view()).await
}

/// The phone app's live line: one `beat` a second, plus `market` whenever the
/// prices of all pairs were read again. Ends when the phone hangs up.
async fn get_live(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    if let Err(resp) =
        authorize_tailscale_viewer(peer_from_extensions(&extensions), &headers, q.token.as_deref(), true)
    {
        return resp;
    }
    let rt = state.runtime.clone();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(4);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut seen = None;
        let mut market_at = None;
        loop {
            tick.tick().await;
            let beat = rt.beat(seen);
            seen = Some(beat.feed_seq);
            let Ok(event) = Event::default().event("beat").json_data(&beat) else { return };
            if tx.send(Ok(event)).await.is_err() {
                return;
            }
            let at = rt.market_view_at();
            if at.is_some() && at != market_at {
                market_at = at;
                let Ok(event) = Event::default().event("market").json_data(rt.market_view()) else { return };
                if tx.send(Ok(event)).await.is_err() {
                    return;
                }
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) });
    let mut resp = Sse::new(stream).into_response();
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-transform"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

async fn get_observatory_stream(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    let viewer = match authorize_tailscale_viewer(
        peer_from_extensions(&extensions),
        &headers,
        q.token.as_deref(),
        true,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let rt = state.runtime.clone();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(32);

    tokio::spawn(async move {
        let mut bus_rx = rt.bus.subscribe();
        let mut snap_tick = tokio::time::interval(Duration::from_millis(2000));
        snap_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut hb_tick = tokio::time::interval(Duration::from_secs(10));
        hb_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Compute initial snapshot on blocking thread pool so SQLite + quant work NEVER stalls Tokio!
        let rt_init = rt.clone();
        let init_snap = tokio::task::spawn_blocking(move || rt_init.observatory_snapshot()).await;
        if let Ok(snap) = init_snap {
            let init_payload = serde_json::json!({
                "viewer": viewer,
                "data": snap,
            });
            if tx
                .send(Ok(Event::default()
                    .retry(Duration::from_secs(3))
                    .event("snapshot")
                    .data(init_payload.to_string())))
                .await
                .is_err()
            {
                return;
            }
        }
        // Skip immediate ticks since initial snapshot was just emitted
        snap_tick.tick().await;
        hb_tick.tick().await;

        loop {
            tokio::select! {
                _ = hb_tick.tick() => {
                    let hb = serde_json::json!({
                        "server_time_utc": Utc::now(),
                        "ws_connected": rt.is_ws_connected(),
                        "ws_subscribed_symbols": rt.ws_subscribed_symbols().len(),
                        "rest_refreshes_last_min": rt.rest_refreshes_last_min(),
                    });
                    if tx
                        .send(Ok(Event::default().event("heartbeat").data(hb.to_string())))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                _ = snap_tick.tick() => {
                    let rt_clone = rt.clone();
                    let snap_res = tokio::task::spawn_blocking(move || rt_clone.observatory_snapshot()).await;
                    if let Ok(snap) = snap_res {
                        let payload = serde_json::json!({
                            "viewer": viewer,
                            "data": snap,
                        });
                        if tx
                            .send(Ok(Event::default().event("snapshot").data(payload.to_string())))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                ev = bus_rx.recv() => {
                    match ev {
                        Ok(engine_ev) => {
                            let label = match &engine_ev {
                                event_bus::EngineEvent::PositionOpened(p) => Some(("position_opened", p.symbol.as_str().to_string())),
                                event_bus::EngineEvent::TradeClosed(t) => Some(("trade_closed", t.symbol.as_str().to_string())),
                                event_bus::EngineEvent::CandleClosed(c) => Some(("candle_closed", c.symbol.as_str().to_string())),
                                event_bus::EngineEvent::LiquidationObserved(l) => Some(("liquidation", l.symbol.as_str().to_string())),
                                event_bus::EngineEvent::ModeChanged { .. } => Some(("mode_changed", "ENGINE".into())),
                                _ => None,
                            };
                            if let Some((kind, sym)) = label {
                                let msg = serde_json::json!({
                                    "kind": kind,
                                    "symbol": sym,
                                    "at": Utc::now(),
                                });
                                if tx.send(Ok(Event::default().event("engine_event").data(msg.to_string()))).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });

    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text("ping"),
    );

    // Explicit anti-buffering headers prevent Tailscale Serve / Nginx / Caddy from buffering or
    // timing out long-lived SSE connections!
    let mut resp = sse.into_response();
    let hdrs = resp.headers_mut();
    hdrs.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    hdrs.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        header::HeaderValue::from_static("no"),
    );
    resp
}

async fn get_symbol_chart(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Path(pair): Path<String>,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    let viewer = match authorize_tailscale_viewer(
        peer_from_extensions(&extensions),
        &headers,
        q.token.as_deref(),
        true,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let sym = Symbol::new(pair);
    match state.runtime.symbol_chart_payload(&sym) {
        Ok(payload) => Json(ObservatoryEnvelope {
            viewer,
            data: payload,
        })
        .into_response(),
        Err(e) => err_response(StatusCode::NOT_FOUND, "SYMBOL_UNAVAILABLE", e.to_string()),
    }
}

async fn get_observatory_counterfactuals(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
) -> Response {
    let viewer = match authorize_tailscale_viewer(
        peer_from_extensions(&extensions),
        &headers,
        q.token.as_deref(),
        true,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let items = state
        .runtime
        .recent_counterfactuals(q.limit.unwrap_or(40).min(200));
    Json(ObservatoryEnvelope {
        viewer,
        data: items,
    })
    .into_response()
}

async fn post_observatory_backtest(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
    Json(req): Json<BacktestRequest>,
) -> Response {
    let viewer = match authorize_tailscale_viewer(
        peer_from_extensions(&extensions),
        &headers,
        q.token.as_deref(),
        true,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let sym = Symbol::new(req.symbol);
    let days = req.days.unwrap_or(14).clamp(1, 90);
    let (report, data_source, bars_loaded) = state
        .runtime
        .run_ondemand_backtest_with_source(&sym, days);
    Json(ObservatoryEnvelope {
        viewer,
        data: serde_json::json!({
            "data_source": data_source,
            "bars_loaded": bars_loaded,
            "report": report,
        }),
    })
    .into_response()
}

async fn post_observatory_walk_forward(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
    Json(req): Json<WalkForwardRequest>,
) -> Response {
    let viewer = match authorize_tailscale_viewer(
        peer_from_extensions(&extensions),
        &headers,
        q.token.as_deref(),
        true,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let sym = Symbol::new(req.symbol);
    let days = req.days.unwrap_or(21).clamp(3, 90);
    let folds = req.folds.unwrap_or(4).clamp(2, 6);
    let max_bars = (days as usize * 288).clamp(360, 2000);
    let parquet_candles = state
        .runtime
        .parquet
        .read_candles_for_symbol(&sym, Timeframe::M5, max_bars)
        .unwrap_or_default();
    let (candles, data_source) = if parquet_candles.len() >= 180 {
        (parquet_candles, "parquet_historical")
    } else {
        (
            generate_synthetic_candles(sym.as_str(), Timeframe::M5, 600, 90_000.0, 0.0005, 0.0035),
            "synthetic_fallback",
        )
    };
    let bars_loaded = candles.len();
    let cfg = BacktestConfig {
        symbol: sym,
        initial_equity_usdt: state.runtime.config.engine.initial_equity_usdt,
        cost_model: ExecutionCostModel::default(),
        warmup_bars: 30,
    };
    let report = run_walk_forward_validation(&candles, &cfg, &state.runtime.config.risk, folds, 3);
    Json(ObservatoryEnvelope {
        viewer,
        data: serde_json::json!({
            "data_source": data_source,
            "bars_loaded": bars_loaded,
            "walk_forward": report,
        }),
    })
    .into_response()
}

async fn post_observatory_strategy_proposal(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<ObservatoryQuery>,
    Json(req): Json<StrategyProposalRequest>,
) -> Response {
    let viewer = match authorize_tailscale_viewer(
        peer_from_extensions(&extensions),
        &headers,
        q.token.as_deref(),
        true,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if req.strategy_id.trim().is_empty() || req.rationale.trim().is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "INVALID_PROPOSAL",
            "strategy_id and rationale are required.",
        );
    }
    let actor = viewer
        .tailscale_user
        .clone()
        .map(|u| format!("tailscale:{u}"))
        .unwrap_or_else(|| format!("observatory:{}", viewer.peer_ip));
    match state.runtime.create_strategy_proposal(
        req.strategy_id.trim().to_string(),
        req.target_version,
        actor,
        req.rationale.trim().to_string(),
    ) {
        Ok(rec) => (
            StatusCode::ACCEPTED,
            Json(ObservatoryEnvelope { viewer, data: rec }),
        )
            .into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "PROPOSAL_ERROR", e.to_string()),
    }
}

fn resolve_web_dist_dir(state: &ApiState) -> Option<PathBuf> {
    if !state.runtime.config.api.enable_observatory_ui {
        return None;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref dir) = state.runtime.config.api.web_dist_dir {
        if !dir.trim().is_empty() {
            candidates.push(PathBuf::from(dir));
        }
    }
    if let Ok(env_dir) = std::env::var("OBSERVATORY_WEB_DIR") {
        if !env_dir.trim().is_empty() {
            candidates.push(PathBuf::from(env_dir));
        }
    }
    candidates.push(PathBuf::from("web/dist"));
    candidates.push(PathBuf::from("/opt/trading-engine/web/dist"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("web/dist"));
            if let Some(grand) = parent.parent() {
                candidates.push(grand.join("web/dist"));
            }
        }
    }
    candidates.into_iter().find(|p| p.join("index.html").is_file())
}

fn mime_for_path(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "json" => "application/json; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn sanitize_rel_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.contains('\\') || trimmed.contains('\0') {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in std::path::Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

async fn serve_file_from_dist(
    dist: &std::path::Path,
    rel: &str,
    immutable: bool,
) -> Option<Response> {
    let safe_rel = sanitize_rel_path(rel)?;
    let full = dist.join(safe_rel);
    if !full.is_file() {
        return None;
    }
    let bytes = tokio::fs::read(&full).await.ok()?;
    let mime = mime_for_path(&full);
    let cache = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache, must-revalidate"
    };
    Some(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, cache)
            .header("x-content-type-options", "nosniff")
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    )
}

fn missing_bundle_response() -> Response {
    let html = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Trading Engine Observatory — Build Required</title>
<style>body{font-family:system-ui,sans-serif;background:#0b121c;color:#edf2f8;padding:48px;max-width:680px;margin:0 auto;line-height:1.6}code{background:#162336;padding:3px 7px;border-radius:4px;font-family:ui-monospace,monospace}</style>
</head>
<body>
<h1>Trading Engine Live Observatory</h1>
<p>Static UI bundle <code>web/dist/index.html</code> was not found.</p>
<p>Build the frontend once with <code>cd web &amp;&amp; npm install &amp;&amp; npm run build</code>, or set <code>OBSERVATORY_WEB_DIR</code> to the compiled <code>dist</code> directory.</p>
<p>Live JSON API is active at <a style="color:#4a90e2" href="/ui/api/snapshot">/ui/api/snapshot</a>.</p>
</body></html>"#;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Body::from(html))
        .unwrap()
}

async fn serve_spa_root(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) =
        authorize_tailscale_viewer(peer_from_extensions(&extensions), &headers, None, false)
    {
        return resp;
    }
    let Some(dist) = resolve_web_dist_dir(&state) else {
        return missing_bundle_response();
    };
    serve_file_from_dist(&dist, "index.html", false)
        .await
        .unwrap_or_else(missing_bundle_response)
}

async fn serve_spa_asset(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    if let Err(resp) =
        authorize_tailscale_viewer(peer_from_extensions(&extensions), &headers, None, false)
    {
        return resp;
    }
    let Some(dist) = resolve_web_dist_dir(&state) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let rel = format!("assets/{file}");
    serve_file_from_dist(&dist, &rel, true)
        .await
        .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

async fn serve_spa_fallback(
    State(state): State<ApiState>,
    extensions: Extensions,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let p = uri.path();
    // Never mask missing API endpoints with index.html
    if p.starts_with("/api/") || p.starts_with("/ui/api/") {
        return err_response(StatusCode::NOT_FOUND, "NOT_FOUND", "Endpoint not found");
    }
    if let Err(resp) =
        authorize_tailscale_viewer(peer_from_extensions(&extensions), &headers, None, false)
    {
        return resp;
    }
    let Some(dist) = resolve_web_dist_dir(&state) else {
        return missing_bundle_response();
    };
    if let Some(resp) = serve_file_from_dist(&dist, p, false).await {
        return resp;
    }
    serve_file_from_dist(&dist, "index.html", false)
        .await
        .unwrap_or_else(missing_bundle_response)
}
