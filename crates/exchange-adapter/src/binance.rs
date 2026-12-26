use crate::rate_limit::AdaptiveRateLimiter;
use crate::traits::ExchangeAdapter;
use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use domain::{
    AccountBalance, Candle, ContractSpec, ContractStatus, DerivativesMetrics, DomainError,
    ExchangePositionSnapshot, ExchangeSection, LiquidationEvent, OrderBookDelta, OrderBookLevel,
    OrderBookSnapshot, OrderFill, OrderRequest, OrderSide, OrderStatus, OrderType, PriorityLevel,
    Side, Symbol, TickTrade, Ticker24h, TimeInForce, Timeframe, TriggerType,
};
use std::collections::HashMap;
use std::sync::RwLock;
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use rust_decimal::Decimal;
use security::{hmac_sha256_hex, SecretString};
use serde_json::Value;
use std::str::FromStr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tracing::{info, warn};

/// Production Binance USDT-M Futures REST + WebSocket Adapter.
/// Handles HMAC-SHA256 signing, server clock offset, adaptive P0-reserved rate limiting,
/// exchange-side STOP_MARKET Hard SL, `reduceOnly`, `newClientOrderId`, and WS auto-reconnect.
pub struct BinanceFuturesAdapter {
    client: Client,
    rest_base: String,
    ws_base: String,
    api_key: Option<SecretString>,
    api_secret: Option<SecretString>,
    recv_window_ms: u64,
    rate_limiter: AdaptiveRateLimiter,
    clock_offset_ms: AtomicI64,
    last_latency_ms: AtomicU64,
    prev_open_interest: RwLock<HashMap<Symbol, Decimal>>,
    allow_tradfi_perpetuals: bool,
}

#[derive(Debug, Clone)]
pub enum BinanceWsMessage {
    RawJson(Value),
    /// Valid data, but the other route is not delivering: use the prices
    /// (open positions need them) without calling the feed connected.
    DegradedJson(Value),
    Reconnected { attempt: u32 },
    Disconnected { reason: String },
}

/// USDⓈ-M routes. Since 2026-04-23 a stream on the wrong route (or on the old
/// unrouted URL) connects fine and then never sends anything.
const WS_ROUTES: [&str; 2] = ["public", "market"];

/// Index into `WS_ROUTES`: order book data is public, the rest is market.
fn ws_route_of(stream: &str) -> usize {
    usize::from(!(stream.contains("@depth") || stream.contains("@bookTicker")))
}

/// Joins both routes into one feed that is connected only while each route
/// has delivered data since its last (re)connect.
#[derive(Default)]
struct RouteMerge {
    live: [bool; 2],
    pending_reconnect: Option<u32>,
}

impl RouteMerge {
    fn on_message(&mut self, route: usize, msg: BinanceWsMessage) -> Vec<BinanceWsMessage> {
        match msg {
            BinanceWsMessage::RawJson(v) | BinanceWsMessage::DegradedJson(v) => {
                self.live[route] = true;
                if self.live != [true; 2] {
                    return vec![BinanceWsMessage::DegradedJson(v)];
                }
                let mut out = Vec::new();
                if let Some(attempt) = self.pending_reconnect.take() {
                    out.push(BinanceWsMessage::Reconnected { attempt });
                }
                out.push(BinanceWsMessage::RawJson(v));
                out
            }
            BinanceWsMessage::Reconnected { attempt } => {
                self.live[route] = false;
                self.pending_reconnect = Some(attempt);
                Vec::new()
            }
            BinanceWsMessage::Disconnected { reason } => {
                self.live[route] = false;
                vec![BinanceWsMessage::Disconnected {
                    reason: format!("/{} route: {reason}", WS_ROUTES[route]),
                }]
            }
        }
    }
}

struct AbortOnDrop(Vec<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.iter().for_each(|h| h.abort());
    }
}

/// Maximum streams packed into a single Binance Futures `SUBSCRIBE` / `UNSUBSCRIBE` control frame.
/// 60 streams = 10 symbols per frame -> 100 symbols subscribe cleanly in just 10 frames!
pub const BINANCE_WS_MAX_STREAMS_PER_FRAME: usize = 60;
/// Minimum spacing between outgoing WebSocket control frames (`>= 260ms` => `<= 3.84 frames/sec`),
/// staying strictly below Binance's hard 5 incoming messages/sec limit with headroom for PONG frames.
pub const BINANCE_WS_MIN_CONTROL_INTERVAL_MS: u64 = 260;

/// Deterministic batcher splitting a stream list into Binance Futures JSON control frames
/// (`{"method": ..., "params": [...], "id": ...}`) with at most `max_per_frame` streams per message.
pub fn batch_ws_control_frames(
    method: &str,
    streams: &[String],
    max_per_frame: usize,
    start_id: u64,
) -> Vec<(u64, Value)> {
    if streams.is_empty() {
        return Vec::new();
    }
    let chunk_size = max_per_frame.clamp(1, 200);
    let mut frames = Vec::with_capacity(streams.len().div_ceil(chunk_size));
    let mut id = start_id;
    let mut offset = 0usize;
    while offset < streams.len() {
        let end = (offset + chunk_size).min(streams.len());
        id = id.wrapping_add(1);
        frames.push((
            id,
            serde_json::json!({
                "method": method,
                "params": &streams[offset..end],
                "id": id
            }),
        ));
        offset = end;
    }
    frames
}

/// Classified Binance Futures WebSocket control reply frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsControlReply {
    /// Successful `SUBSCRIBE`/`UNSUBSCRIBE` ack (`{"result": null, "id": ...}`).
    Ack { id: u64 },
    /// Binance control error reply (`{"error": ...}` or `{"code": ...}`) — log warning & keep WS alive!
    Error {
        id: Option<u64>,
        code: i64,
        msg: String,
    },
}

/// Classifies Binance Futures WebSocket control replies vs normal market stream payloads:
/// - `Some(WsControlReply::Ack { id })` -> successful ack
/// - `Some(WsControlReply::Error { .. })` -> error reply (log warning, KEEP connection alive!)
/// - `None` -> normal market stream payload (`{"stream": "...", "data": {...}}`)
pub fn classify_ws_control_reply(val: &Value) -> Option<WsControlReply> {
    if val.get("stream").is_some() || val.get("e").is_some() {
        return None;
    }
    if let Some(err_obj) = val.get("error") {
        let id = val.get("id").and_then(|v| v.as_u64());
        let code = err_obj.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        let msg = err_obj
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown ws control error")
            .to_string();
        return Some(WsControlReply::Error { id, code, msg });
    }
    if let Some(code) = val.get("code").and_then(|v| v.as_i64()) {
        let id = val.get("id").and_then(|v| v.as_u64());
        let msg = val
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("binance ws error reply")
            .to_string();
        return Some(WsControlReply::Error { id, code, msg });
    }
    if let Some(id) = val.get("id").and_then(|v| v.as_u64()) {
        if val.get("result").is_some() {
            return Some(WsControlReply::Ack { id });
        }
    }
    None
}

/// Computes bounded exponential backoff with jitter (`1s -> 2s -> 4s -> 8s -> 16s -> 30s`)
/// for self-healing Binance WebSocket reconnects.
pub fn compute_ws_reconnect_backoff_ms(attempt: u32, jitter_seed: u64) -> u64 {
    let base_ms = (1_000u64 << attempt.min(5)).min(30_000);
    let max_jitter = (base_ms / 3).max(250);
    let jitter_ms = jitter_seed % max_jitter;
    base_ms + jitter_ms
}

/// Dynamic live control commands sent to the active Binance Futures Combined WebSocket stream
/// so Top-500 scanner-discovered open positions & deep-scan pairs get real-time feeds!
#[derive(Debug, Clone)]
pub enum WsControlCmd {
    Subscribe(Vec<String>),
    Unsubscribe(Vec<String>),
}

/// Parsed Binance Futures Private User Data Stream (`listenKey`) events for <100ms fill/SL/TP sync.
#[derive(Debug, Clone)]
pub enum BinanceUserDataEvent {
    OrderTradeUpdate {
        symbol: Symbol,
        client_order_id: String,
        order_status: String,
        order_type: String,
        avg_price: Decimal,
        filled_qty: Decimal,
        realized_profit: Decimal,
        commission: Decimal,
    },
    AccountUpdate {
        wallet_balance: Option<Decimal>,
        reason: String,
    },
    ListenKeyExpired,
    Connected,
    Disconnected { reason: String },
}

#[derive(Debug, Clone)]
pub enum ParsedBinanceStreamEvent {
    Candle(Candle),
    Trade(TickTrade),
    DepthDelta(OrderBookDelta),
    DepthSnapshot(OrderBookSnapshot),
    Liquidation(LiquidationEvent),
    MarkPrice {
        symbol: Symbol,
        mark_price: Decimal,
        index_price: Decimal,
        funding_rate: Decimal,
        next_funding_ms: i64,
    },
}

impl BinanceFuturesAdapter {
    pub fn new(
        cfg: &ExchangeSection,
        api_key: Option<String>,
        api_secret: Option<String>,
    ) -> Result<Self, DomainError> {
        let client = Client::builder()
            .use_rustls_tls()
            .timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| DomainError::Exchange(format!("http client init: {e}")))?;

        Ok(Self {
            client,
            rest_base: cfg.active_rest_url().trim_end_matches('/').to_string(),
            ws_base: cfg.active_ws_url().trim_end_matches('/').to_string(),
            api_key: api_key.filter(|s| !s.is_empty()).map(SecretString::new),
            api_secret: api_secret.filter(|s| !s.is_empty()).map(SecretString::new),
            recv_window_ms: cfg.recv_window_ms,
            rate_limiter: AdaptiveRateLimiter::new(
                cfg.max_weight_per_minute,
                cfg.reserved_p0_weight,
            ),
            clock_offset_ms: AtomicI64::new(0),
            last_latency_ms: AtomicU64::new(0),
            prev_open_interest: RwLock::new(HashMap::new()),
            allow_tradfi_perpetuals: cfg.allow_tradfi_perpetuals,
        })
    }

    /// Synchronizes local timestamp offset with Binance Futures server time (Edge Case #4).
    pub async fn sync_clock_offset(&self) -> Result<i64, DomainError> {
        let local_before = Utc::now().timestamp_millis();
        let server_ms = self.fetch_server_time_ms().await?;
        let local_after = Utc::now().timestamp_millis();
        let midpoint = (local_before + local_after) / 2;
        let offset = server_ms - midpoint;
        self.clock_offset_ms.store(offset, Ordering::Relaxed);
        Ok(offset)
    }

    /// Verifies that the Binance Futures account is configured in One-Way Position Mode
    /// (`dualSidePosition == false`), because `reduceOnly=true` orders are rejected in Hedge Mode.
    pub async fn verify_one_way_mode(&self) -> Result<(), DomainError> {
        let v = self
            .signed_request(
                reqwest::Method::GET,
                "/fapi/v1/positionSide/dual",
                vec![],
                30,
                PriorityLevel::P1,
            )
            .await?;
        if v["dualSidePosition"].as_bool() == Some(true) {
            return Err(DomainError::Config(
                "Binance Futures account is in HEDGE MODE (dualSidePosition=true). Switch Position Mode to ONE-WAY MODE in Binance Futures settings before live trading.".into(),
            ));
        }
        Ok(())
    }

    pub fn clock_offset_ms(&self) -> i64 {
        self.clock_offset_ms.load(Ordering::Relaxed)
    }

    pub fn ws_base_url(&self) -> &str {
        &self.ws_base
    }

    fn signed_timestamp_ms(&self) -> i64 {
        Utc::now().timestamp_millis() + self.clock_offset_ms.load(Ordering::Relaxed)
    }

    async fn get_public(
        &self,
        path: &str,
        query: &[(&str, String)],
        weight: u32,
        priority: PriorityLevel,
    ) -> Result<Value, DomainError> {
        self.rate_limiter.try_acquire(weight, priority)?;
        let url = format!("{}{}", self.rest_base, path);
        let start = Instant::now();
        let resp = self
            .client
            .get(&url)
            .query(query)
            .send()
            .await
            .map_err(|e| DomainError::Exchange(format!("GET {path} failed: {e}")))?;
        self.last_latency_ms
            .store(start.elapsed().as_millis() as u64, Ordering::Relaxed);

        if let Some(h) = resp
            .headers()
            .get("x-mbx-used-weight-1m")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u32>().ok())
        {
            self.rate_limiter.sync_from_header(h);
        }

        let status = resp.status();
        let retry_after_hdr = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let text = resp
            .text()
            .await
            .map_err(|e| DomainError::Exchange(format!("read body: {e}")))?;
        if status.as_u16() == 429 || status.as_u16() == 418 {
            let fallback_secs = if status.as_u16() == 418 { 3600 } else { 15 };
            let retry_secs = retry_after_hdr.unwrap_or(fallback_secs).clamp(5, 86_400);
            self.rate_limiter.record_rate_limit_backoff_kind(retry_secs, status.as_u16() == 418);
            warn!(
                status = status.as_u16(),
                path,
                retry_after_secs = retry_secs,
                "Binance HTTP 429/418 rate limit received; pausing non-P0 REST calls"
            );
            return Err(DomainError::RateLimited {
                retry_after_ms: retry_secs * 1000,
            });
        }
        if !status.is_success() {
            return Err(DomainError::Exchange(format!(
                "Binance HTTP {}: {}",
                status.as_u16(),
                text
            )));
        }
        serde_json::from_str(&text)
            .map_err(|e| DomainError::Exchange(format!("parse json {path}: {e}")))
    }

    async fn signed_request(
        &self,
        method: reqwest::Method,
        path: &str,
        params: Vec<(String, String)>,
        weight: u32,
        priority: PriorityLevel,
    ) -> Result<Value, DomainError> {
        let res = self
            .signed_request_once(method.clone(), path, params.clone(), weight, priority)
            .await;
        // Auto-recover from Binance `-1021` (timestamp outside recvWindow) by resyncing server clock
        // and retrying ONCE (prevents transient NTP drift from dropping live P0/P1 orders!).
        if let Err(DomainError::Exchange(ref msg)) = res {
            if msg.contains("-1021") || msg.contains("Timestamp for this request") {
                warn!(path, "Binance -1021 timestamp drift detected; resyncing clock offset & retrying once");
                if self.sync_clock_offset().await.is_ok() {
                    return self
                        .signed_request_once(method, path, params, weight, priority)
                        .await;
                }
            }
        }
        res
    }

    async fn signed_request_once(
        &self,
        method: reqwest::Method,
        path: &str,
        mut params: Vec<(String, String)>,
        weight: u32,
        priority: PriorityLevel,
    ) -> Result<Value, DomainError> {
        self.rate_limiter.try_acquire(weight, priority)?;
        let api_key = self
            .api_key
            .as_ref()
            .ok_or_else(|| DomainError::Security("Binance API key not configured".into()))?;
        let api_secret = self
            .api_secret
            .as_ref()
            .ok_or_else(|| DomainError::Security("Binance API secret not configured".into()))?;

        params.push(("recvWindow".into(), self.recv_window_ms.to_string()));
        params.push(("timestamp".into(), self.signed_timestamp_ms().to_string()));

        let query_string = params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        let signature = hmac_sha256_hex(api_secret.expose(), query_string.as_bytes());
        let full_url = format!("{}{}?{}&signature={}", self.rest_base, path, query_string, signature);

        let start = Instant::now();
        let resp = self
            .client
            .request(method, &full_url)
            .header("X-MBX-APIKEY", api_key.expose())
            .send()
            .await
            .map_err(|e| DomainError::Exchange(format!("signed {path} failed: {e}")))?;
        self.last_latency_ms
            .store(start.elapsed().as_millis() as u64, Ordering::Relaxed);

        if let Some(h) = resp
            .headers()
            .get("x-mbx-used-weight-1m")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u32>().ok())
        {
            self.rate_limiter.sync_from_header(h);
        }

        let status = resp.status();
        let retry_after_hdr = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let text = resp
            .text()
            .await
            .map_err(|e| DomainError::Exchange(format!("read signed body: {e}")))?;
        if status.as_u16() == 429 || status.as_u16() == 418 {
            let fallback_secs = if status.as_u16() == 418 { 3600 } else { 15 };
            let retry_secs = retry_after_hdr.unwrap_or(fallback_secs).clamp(5, 86_400);
            self.rate_limiter.record_rate_limit_backoff_kind(retry_secs, status.as_u16() == 418);
            warn!(
                status = status.as_u16(),
                path,
                retry_after_secs = retry_secs,
                "Binance signed HTTP 429/418 rate limit received; pausing non-P0 REST calls"
            );
            return Err(DomainError::RateLimited {
                retry_after_ms: retry_secs * 1000,
            });
        }
        if !status.is_success() {
            // Detect Binance Stop Loss immediate trigger rejection (-2021)
            if text.contains("-2021") || text.contains("would immediately trigger") {
                return Err(DomainError::StopLossRejected(text));
            }
            return Err(DomainError::Exchange(format!(
                "Binance signed HTTP {}: {}",
                status.as_u16(),
                text
            )));
        }
        serde_json::from_str(&text)
            .map_err(|e| DomainError::Exchange(format!("parse signed json {path}: {e}")))
    }

    /// Spawns a self-healing Binance Futures combined WebSocket stream task
    /// with exponential backoff + jitter on disconnects.
    pub fn spawn_combined_stream(
        ws_base: String,
        streams: Vec<String>,
        tx: mpsc::Sender<BinanceWsMessage>,
    ) -> tokio::task::JoinHandle<()> {
        let (_cmd_tx, cmd_rx) = mpsc::channel(16);
        Self::spawn_combined_stream_dynamic(ws_base, streams, tx, cmd_rx)
    }

    /// One logical market feed over the two routed connections (`/public`
    /// for order books, `/market` for everything else).
    pub fn spawn_combined_stream_dynamic(
        ws_base: String,
        initial_streams: Vec<String>,
        tx: mpsc::Sender<BinanceWsMessage>,
        mut cmd_rx: mpsc::Receiver<WsControlCmd>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut initial: [Vec<String>; 2] = Default::default();
            for s in initial_streams {
                initial[ws_route_of(&s)].push(s);
            }
            let (in_tx, mut in_rx) = mpsc::channel(4096);
            let mut tasks = AbortOnDrop(Vec::new());
            let mut cmd_txs = Vec::new();
            for (route, streams) in initial.into_iter().enumerate() {
                let (rtx, mut rrx) = mpsc::channel(1024);
                let (ctx, crx) = mpsc::channel(256);
                cmd_txs.push(ctx);
                let base = format!("{}/{}", ws_base.trim_end_matches('/'), WS_ROUTES[route]);
                tasks.0.push(Self::spawn_route_stream(base, streams, rtx, crx));
                let in_tx = in_tx.clone();
                tasks.0.push(tokio::spawn(async move {
                    while let Some(m) = rrx.recv().await {
                        if in_tx.send((route, m)).await.is_err() {
                            return;
                        }
                    }
                }));
            }
            tasks.0.push(tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    let (list, subscribe) = match cmd {
                        WsControlCmd::Subscribe(l) => (l, true),
                        WsControlCmd::Unsubscribe(l) => (l, false),
                    };
                    let mut split: [Vec<String>; 2] = Default::default();
                    for s in list {
                        split[ws_route_of(&s)].push(s);
                    }
                    for (ctx, l) in cmd_txs.iter().zip(split) {
                        if !l.is_empty() {
                            let c = if subscribe {
                                WsControlCmd::Subscribe(l)
                            } else {
                                WsControlCmd::Unsubscribe(l)
                            };
                            let _ = ctx.send(c).await;
                        }
                    }
                }
                // Keep the route command channels open for the stream's life.
                std::future::pending::<()>().await;
            }));
            let mut merge = RouteMerge::default();
            while let Some((route, msg)) = in_rx.recv().await {
                for m in merge.on_message(route, msg) {
                    if tx.send(m).await.is_err() {
                        return;
                    }
                }
            }
        })
    }

    /// Spawns a self-healing Binance Futures combined WebSocket stream supporting live
    /// `SUBSCRIBE` / `UNSUBSCRIBE` commands across up to 100 symbols (600 streams):
    /// - Connects via compact bootstrap URL (<= 6 streams) to avoid HTTP 414 URI Too Long on reconnect!
    /// - Batches outgoing control frames (`<= 60` streams/frame) and paces sends (`>= 260ms` interval,
    ///   strictly `<= 4` control msgs/sec — safely inside Binance's 5 msgs/sec hard cap).
    /// - Handles Binance control error replies (`{"error": ...}`) with warning logs WITHOUT killing the socket.
    /// - Reconnects with exponential backoff + jitter and automatically re-subscribes all active streams.
    fn spawn_route_stream(
        ws_base: String,
        initial_streams: Vec<String>,
        tx: mpsc::Sender<BinanceWsMessage>,
        mut cmd_rx: mpsc::Receiver<WsControlCmd>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut active_streams: std::collections::BTreeSet<String> =
                initial_streams.into_iter().collect();
            let mut attempt: u32 = 0;
            let mut req_id: u64 = 1;
            let min_ctrl_gap = Duration::from_millis(BINANCE_WS_MIN_CONTROL_INTERVAL_MS);

            loop {
                // Keep handshake URL short (<= 6 bootstrap streams, ~220 bytes) so reconnects
                // with 100 symbols (600 streams) NEVER hit HTTP 414 URI Too Long!
                let url_streams: Vec<String> = active_streams.iter().take(6).cloned().collect();
                let remaining_streams: Vec<String> =
                    active_streams.iter().skip(6).cloned().collect();
                let url = if url_streams.is_empty() {
                    format!("{}/stream", ws_base.trim_end_matches('/'))
                } else {
                    format!(
                        "{}/stream?streams={}",
                        ws_base.trim_end_matches('/'),
                        url_streams.join("/")
                    )
                };

                match connect_async(&url).await {
                    Ok((ws_stream, _)) => {
                        let (mut write, mut read) = ws_stream.split();
                        let mut last_ctrl_sent = Instant::now() - min_ctrl_gap;
                        let mut handshake_ok = true;

                        // Batch-subscribe all remaining active streams respecting <= 4 msgs/sec pacing
                        if !remaining_streams.is_empty() {
                            let frames = batch_ws_control_frames(
                                "SUBSCRIBE",
                                &remaining_streams,
                                BINANCE_WS_MAX_STREAMS_PER_FRAME,
                                req_id,
                            );
                            for (fid, frame) in frames {
                                req_id = fid;
                                let elapsed = last_ctrl_sent.elapsed();
                                if elapsed < min_ctrl_gap {
                                    tokio::time::sleep(min_ctrl_gap - elapsed).await;
                                }
                                if let Err(e) = write
                                    .send(tokio_tungstenite::tungstenite::Message::Text(
                                        frame.to_string(),
                                    ))
                                    .await
                                {
                                    warn!(error = %e, "Initial batched WS SUBSCRIBE failed; reconnecting");
                                    let _ = tx
                                        .send(BinanceWsMessage::Disconnected {
                                            reason: format!("initial batched subscribe failed: {e}"),
                                        })
                                        .await;
                                    handshake_ok = false;
                                    break;
                                }
                                last_ctrl_sent = Instant::now();
                            }
                        }

                        if !handshake_ok {
                            attempt = attempt.saturating_add(1);
                            let wait_ms =
                                compute_ws_reconnect_backoff_ms(attempt, rand::random::<u64>());
                            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                            continue;
                        }

                        if attempt > 0 {
                            let _ = tx.send(BinanceWsMessage::Reconnected { attempt }).await;
                        }
                        attempt = 0;
                        info!(
                            url_bootstrap_streams = url_streams.len(),
                            total_active_streams = active_streams.len(),
                            "Connected to Binance Futures Dynamic WebSocket stream"
                        );

                        loop {
                            tokio::select! {
                                maybe_cmd = cmd_rx.recv() => {
                                    if let Some(first_cmd) = maybe_cmd {
                                        // Coalesce burst commands arriving in the same scan cycle into
                                        // minimal batched SUBSCRIBE + UNSUBSCRIBE frames!
                                        let mut to_sub: Vec<String> = Vec::new();
                                        let mut to_unsub: Vec<String> = Vec::new();
                                        let mut apply_cmd = |cmd: WsControlCmd| {
                                            match cmd {
                                                WsControlCmd::Subscribe(list) => {
                                                    for s in list {
                                                        if active_streams.insert(s.clone()) {
                                                            to_sub.push(s);
                                                        }
                                                    }
                                                }
                                                WsControlCmd::Unsubscribe(list) => {
                                                    for s in list {
                                                        if active_streams.remove(&s) {
                                                            to_unsub.push(s);
                                                        }
                                                    }
                                                }
                                            }
                                        };
                                        apply_cmd(first_cmd);
                                        while let Ok(next_cmd) = cmd_rx.try_recv() {
                                            apply_cmd(next_cmd);
                                        }
                                        // Cancel out any stream that was queued for both in the same burst
                                        if !to_sub.is_empty() && !to_unsub.is_empty() {
                                            to_sub.retain(|s| active_streams.contains(s));
                                            to_unsub.retain(|s| !active_streams.contains(s));
                                        }

                                        let mut send_failed = false;
                                        for (method, batch_list) in [
                                            ("UNSUBSCRIBE", &to_unsub),
                                            ("SUBSCRIBE", &to_sub),
                                        ] {
                                            if batch_list.is_empty() {
                                                continue;
                                            }
                                            let frames = batch_ws_control_frames(
                                                method,
                                                batch_list,
                                                BINANCE_WS_MAX_STREAMS_PER_FRAME,
                                                req_id,
                                            );
                                            for (fid, frame) in frames {
                                                req_id = fid;
                                                let elapsed = last_ctrl_sent.elapsed();
                                                if elapsed < min_ctrl_gap {
                                                    tokio::time::sleep(min_ctrl_gap - elapsed).await;
                                                }
                                                if let Err(e) = write
                                                    .send(tokio_tungstenite::tungstenite::Message::Text(
                                                        frame.to_string(),
                                                    ))
                                                    .await
                                                {
                                                    warn!(error = %e, method, "Dynamic WS control frame failed; reconnecting");
                                                    let _ = tx
                                                        .send(BinanceWsMessage::Disconnected {
                                                            reason: format!("ws {method} failed: {e}"),
                                                        })
                                                        .await;
                                                    send_failed = true;
                                                    break;
                                                }
                                                last_ctrl_sent = Instant::now();
                                            }
                                            if send_failed {
                                                break;
                                            }
                                        }
                                        if send_failed {
                                            break;
                                        }
                                    }
                                }
                                frame = tokio::time::timeout(Duration::from_secs(60), read.next()) => {
                                    match frame {
                                        Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                                            if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                                                match classify_ws_control_reply(&val) {
                                                    Some(WsControlReply::Ack { .. }) => {
                                                        // Clean Binance SUBSCRIBE/UNSUBSCRIBE ack; keep running
                                                    }
                                                    Some(WsControlReply::Error { id: reply_id, code, msg }) => {
                                                        // Handle subscribe/unsubscribe error reply gracefully WITHOUT killing the WS!
                                                        warn!(
                                                            reply_id = ?reply_id,
                                                            code,
                                                            msg = %msg,
                                                            "Binance WS control reply returned error; ignoring bad stream & keeping connection alive"
                                                        );
                                                    }
                                                    None => {
                                                        if tx.send(BinanceWsMessage::RawJson(val)).await.is_err() {
                                                            return;
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Ping(payload)))) => {
                                            if let Err(e) = write
                                                .send(tokio_tungstenite::tungstenite::Message::Pong(payload))
                                                .await
                                            {
                                                warn!(error = %e, "Binance WS pong send failed");
                                                let _ = tx
                                                    .send(BinanceWsMessage::Disconnected {
                                                        reason: format!("pong failed: {e}"),
                                                    })
                                                    .await;
                                                break;
                                            }
                                        }
                                        Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Close(reason)))) => {
                                            let _ = tx
                                                .send(BinanceWsMessage::Disconnected {
                                                    reason: format!("{reason:?}"),
                                                })
                                                .await;
                                            break;
                                        }
                                        Ok(Some(Err(e))) => {
                                            warn!(error = %e, "Binance WS read error");
                                            let _ = tx
                                                .send(BinanceWsMessage::Disconnected {
                                                    reason: e.to_string(),
                                                })
                                                .await;
                                            break;
                                        }
                                        Ok(None) => {
                                            let _ = tx
                                                .send(BinanceWsMessage::Disconnected {
                                                    reason: "stream ended cleanly (e.g. 24h Binance rotation)".into(),
                                                })
                                                .await;
                                            break;
                                        }
                                        Err(_) => {
                                            warn!("Binance WS silent timeout (60s with no frame/ping) -> reconnecting");
                                            let _ = tx
                                                .send(BinanceWsMessage::Disconnected {
                                                    reason: "60s silent TCP blackhole timeout".into(),
                                                })
                                                .await;
                                            break;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!(attempt, error = %e, "Binance WS connect failed");
                        let _ = tx
                            .send(BinanceWsMessage::Disconnected {
                                reason: format!("ws connect failed (attempt {attempt}): {e}"),
                            })
                            .await;
                    }
                }
                attempt = attempt.saturating_add(1);
                let wait_ms = compute_ws_reconnect_backoff_ms(attempt, rand::random::<u64>());
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
        })
    }

    /// Spawns a self-healing Binance Futures Private User Data Stream (`listenKey`) receiving
    /// <100ms `ORDER_TRADE_UPDATE` & `ACCOUNT_UPDATE` notifications (Hard SL, Windfall TP, fills).
    pub fn spawn_user_data_stream(
        ws_base: String,
        exchange: std::sync::Arc<dyn ExchangeAdapter>,
        tx: mpsc::Sender<BinanceUserDataEvent>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut attempt: u32 = 0;
            loop {
                let listen_key = match exchange.create_user_data_listen_key().await {
                    Ok(Some(k)) if !k.is_empty() => k,
                    Ok(_) => {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        continue;
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed creating Binance User Data listenKey; retrying");
                        attempt = attempt.saturating_add(1);
                        let backoff = (2_000u64 << attempt.min(4)).min(30_000);
                        tokio::time::sleep(Duration::from_millis(backoff)).await;
                        continue;
                    }
                };
                // Without `/private` Binance accepts the socket but sends no events.
                let url = format!("{}/private/ws/{}", ws_base.trim_end_matches('/'), listen_key);
                match connect_async(&url).await {
                    Ok((ws_stream, _)) => {
                        attempt = 0;
                        info!("Connected to Binance Futures Private User Data Stream");
                        let _ = tx.send(BinanceUserDataEvent::Connected).await;
                        let (mut write, mut read) = ws_stream.split();
                        let mut keepalive = tokio::time::interval(Duration::from_secs(25 * 60));
                        keepalive.tick().await; // skip immediate first tick
                        loop {
                            tokio::select! {
                                _ = keepalive.tick() => {
                                    if let Err(e) = exchange.keepalive_user_data_listen_key().await {
                                        warn!(error = %e, "User Data listenKey keepalive failed; reconnecting");
                                        break;
                                    }
                                }
                                frame = tokio::time::timeout(Duration::from_secs(90), read.next()) => {
                                    match frame {
                                        Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                                            if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                                                if let Some(ev) = parse_binance_user_data_payload(&val) {
                                                    let expired = matches!(ev, BinanceUserDataEvent::ListenKeyExpired);
                                                    if tx.send(ev).await.is_err() {
                                                        return;
                                                    }
                                                    if expired {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                        Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Ping(p)))) => {
                                            if write.send(tokio_tungstenite::tungstenite::Message::Pong(p)).await.is_err() {
                                                break;
                                            }
                                        }
                                        Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))))
                                        | Ok(Some(Err(_)))
                                        | Ok(None) => {
                                            let _ = tx.send(BinanceUserDataEvent::Disconnected {
                                                reason: "user data stream closed".into(),
                                            }).await;
                                            break;
                                        }
                                        Err(_) => {
                                            // Quiet private stream is normal when no orders fire; send client ping
                                            if write.send(tokio_tungstenite::tungstenite::Message::Ping(vec![])).await.is_err() {
                                                break;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!(attempt, error = %e, "Binance User Data Stream connect failed");
                    }
                }
                attempt = attempt.saturating_add(1);
                let backoff = compute_ws_reconnect_backoff_ms(attempt, rand::random::<u64>());
                tokio::time::sleep(Duration::from_millis(backoff)).await;
            }
        })
    }

    /// Paginated historical kline fetcher (`/fapi/v1/klines` with optional `endTime` ms)
    /// used by `trading-engine-cli backfill-klines` to populate real Parquet history cleanly.
    pub async fn fetch_candles_before(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        end_time_ms: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Candle>, DomainError> {
        let interval = timeframe.as_binance_str();
        let clamped_limit = limit.clamp(1, 1500);
        let weight = match clamped_limit {
            1..=99 => 1,
            100..=499 => 2,
            500..=1000 => 5,
            _ => 10,
        };
        let mut params = vec![
            ("symbol", symbol.as_str().to_string()),
            ("interval", interval.to_string()),
            ("limit", clamped_limit.to_string()),
        ];
        if let Some(end_ms) = end_time_ms {
            params.push(("endTime", end_ms.to_string()));
        }
        let v = self
            .get_public("/fapi/v1/klines", &params, weight, PriorityLevel::P4)
            .await?;
        let arr = v
            .as_array()
            .ok_or_else(|| DomainError::Exchange("invalid klines response".into()))?;
        let now_ms = Utc::now().timestamp_millis();
        let mut out = Vec::with_capacity(arr.len());
        for row in arr {
            let Some(a) = row.as_array() else { continue };
            if a.len() < 9 {
                continue;
            }
            let open_ms = a[0].as_i64().unwrap_or(0);
            let close_ms = a[6].as_i64().unwrap_or(open_ms);
            out.push(Candle {
                symbol: symbol.clone(),
                timeframe,
                open_time: Utc.timestamp_millis_opt(open_ms).single().unwrap_or_else(Utc::now),
                close_time: Utc.timestamp_millis_opt(close_ms).single().unwrap_or_else(Utc::now),
                open: parse_dec_val(&a[1]),
                high: parse_dec_val(&a[2]),
                low: parse_dec_val(&a[3]),
                close: parse_dec_val(&a[4]),
                volume: parse_dec_val(&a[5]),
                quote_volume: parse_dec_val(&a[7]),
                trades: a[8].as_u64().unwrap_or(0),
                is_closed: close_ms <= now_ms,
            });
        }
        Ok(out)
    }
}

#[async_trait]
impl ExchangeAdapter for BinanceFuturesAdapter {
    fn exchange_name(&self) -> &'static str {
        "binance_futures"
    }

    async fn fetch_server_time_ms(&self) -> Result<i64, DomainError> {
        let local_before = Utc::now().timestamp_millis();
        let v = self
            .get_public("/fapi/v1/time", &[], 1, PriorityLevel::P1)
            .await?;
        let local_after = Utc::now().timestamp_millis();
        let server_ms = v["serverTime"]
            .as_i64()
            .ok_or_else(|| DomainError::Exchange("missing serverTime".into()))?;
        let offset = server_ms - ((local_before + local_after) / 2);
        self.clock_offset_ms.store(offset, Ordering::Relaxed);
        Ok(server_ms)
    }

    async fn fetch_contract_specs(&self) -> Result<Vec<ContractSpec>, DomainError> {
        let v = self
            // P1: a stop can only be reinstalled after a restart with the real tick and lot size.
            .get_public("/fapi/v1/exchangeInfo", &[], 1, PriorityLevel::P1)
            .await?;
        let symbols = v["symbols"]
            .as_array()
            .ok_or_else(|| DomainError::Exchange("missing symbols array".into()))?;
        let mut specs = Vec::new();
        for s in symbols {
            let sym = s["symbol"].as_str().unwrap_or_default();
            let contract_type = s["contractType"].as_str().unwrap_or("PERPETUAL");
            let allowed_type = contract_type == "PERPETUAL"
                || (self.allow_tradfi_perpetuals && contract_type == "TRADIFI_PERPETUAL");
            if !sym.ends_with("USDT") || !allowed_type {
                continue;
            }
            let status = match s["status"].as_str().unwrap_or("") {
                "TRADING" => ContractStatus::Trading,
                "PENDING_TRADING" | "PRE_SETTLE" => ContractStatus::Maintenance,
                "SETTLING" | "PRE_DELIVERING" | "DELIVERING" => ContractStatus::PendingDelisting,
                _ => ContractStatus::Halted,
            };
            let mut tick_size = Decimal::new(1, 2);
            let mut lot_size = Decimal::new(1, 3);
            let mut min_qty = Decimal::ZERO;
            let mut market_lot_size: Option<Decimal> = None;
            let mut min_notional = Decimal::new(5, 0);
            if let Some(filters) = s["filters"].as_array() {
                for f in filters {
                    match f["filterType"].as_str().unwrap_or("") {
                        "PRICE_FILTER" => {
                            if let Some(t) = f["tickSize"].as_str().and_then(|x| Decimal::from_str(x).ok()) {
                                tick_size = t.normalize();
                            }
                        }
                        "LOT_SIZE" => {
                            if let Some(q) = f["stepSize"].as_str().and_then(|x| Decimal::from_str(x).ok()) {
                                lot_size = q.normalize();
                            }
                            if let Some(mq) = f["minQty"].as_str().and_then(|x| Decimal::from_str(x).ok()) {
                                min_qty = mq.normalize();
                            }
                        }
                        "MARKET_LOT_SIZE" => {
                            if let Some(mq) = f["stepSize"].as_str().and_then(|x| Decimal::from_str(x).ok()) {
                                if mq > Decimal::ZERO {
                                    market_lot_size = Some(mq.normalize());
                                }
                            }
                            if let Some(mmq) = f["minQty"].as_str().and_then(|x| Decimal::from_str(x).ok()) {
                                if mmq > min_qty {
                                    min_qty = mmq.normalize();
                                }
                            }
                        }
                        "MIN_NOTIONAL" => {
                            if let Some(n) = f["notional"].as_str().and_then(|x| Decimal::from_str(x).ok()) {
                                min_notional = n.normalize();
                            }
                        }
                        _ => {}
                    }
                }
            }
            specs.push(ContractSpec {
                symbol: Symbol::new(sym),
                tick_size,
                lot_size,
                min_qty,
                market_lot_size,
                min_notional,
                max_leverage: Decimal::new(20, 0),
                maintenance_margin_rate: Decimal::new(5, 3),
                status,
                requires_tradfi_agreement: contract_type == "TRADIFI_PERPETUAL",
                updated_at: Utc::now(),
            });
        }
        Ok(specs)
    }

    async fn fetch_24h_tickers(&self) -> Result<Vec<Ticker24h>, DomainError> {
        let v = self
            .get_public("/fapi/v1/ticker/24hr", &[], 40, PriorityLevel::P4)
            .await?;
        let arr = v
            .as_array()
            .ok_or_else(|| DomainError::Exchange("expected array for 24hr tickers".into()))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let sym = item["symbol"].as_str().unwrap_or_default();
            if !sym.ends_with("USDT") {
                continue;
            }
            out.push(Ticker24h {
                symbol: Symbol::new(sym),
                last_price: parse_dec_val(&item["lastPrice"]),
                price_change_pct_24h: item["priceChangePercent"]
                    .as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0),
                quote_volume_24h: parse_dec_val(&item["quoteVolume"]),
                high_24h: parse_dec_val(&item["highPrice"]),
                low_24h: parse_dec_val(&item["lowPrice"]),
                timestamp: Utc::now(),
            });
        }
        Ok(out)
    }

    async fn fetch_candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<Vec<Candle>, DomainError> {
        let lim = limit.clamp(1, 1500);
        // Official Binance USDT-M Futures `/fapi/v1/klines` weight table:
        // [1, 100) => 1, [100, 500) => 2, [500, 1000] => 5, above => 10
        let weight = match lim {
            ..100 => 1,
            100..500 => 2,
            500..=1000 => 5,
            _ => 10,
        };
        let v = self
            .get_public(
                "/fapi/v1/klines",
                &[
                    ("symbol", symbol.as_str().to_string()),
                    ("interval", timeframe.as_binance_str().to_string()),
                    ("limit", lim.to_string()),
                ],
                weight,
                PriorityLevel::P3,
            )
            .await?;
        let arr = v
            .as_array()
            .ok_or_else(|| DomainError::Exchange("expected klines array".into()))?;
        let now_ms = Utc::now().timestamp_millis();
        let mut candles = Vec::with_capacity(arr.len());
        for row in arr {
            let cols = match row.as_array() {
                Some(c) if c.len() >= 9 => c,
                _ => continue,
            };
            let open_ms = cols[0].as_i64().unwrap_or(now_ms);
            let close_ms = cols[6].as_i64().unwrap_or(now_ms);
            candles.push(Candle {
                symbol: symbol.clone(),
                timeframe,
                open_time: Utc.timestamp_millis_opt(open_ms).single().unwrap_or_else(Utc::now),
                close_time: Utc.timestamp_millis_opt(close_ms).single().unwrap_or_else(Utc::now),
                open: parse_dec_val(&cols[1]),
                high: parse_dec_val(&cols[2]),
                low: parse_dec_val(&cols[3]),
                close: parse_dec_val(&cols[4]),
                volume: parse_dec_val(&cols[5]),
                quote_volume: parse_dec_val(&cols[7]),
                trades: cols[8].as_u64().unwrap_or(0),
                is_closed: close_ms <= now_ms,
            });
        }
        Ok(candles)
    }

    async fn fetch_order_book(
        &self,
        symbol: &Symbol,
        depth: usize,
    ) -> Result<OrderBookSnapshot, DomainError> {
        let lim = match depth {
            0..=5 => 5,
            6..=10 => 10,
            11..=20 => 20,
            21..=50 => 50,
            _ => 100,
        };
        // Official Binance USDT-M Futures `/fapi/v1/depth` weight table:
        // limit 5/10/20/50 => 2, limit 100 => 5
        let weight = if lim <= 50 { 2 } else { 5 };
        let v = self
            .get_public(
                "/fapi/v1/depth",
                &[
                    ("symbol", symbol.as_str().to_string()),
                    ("limit", lim.to_string()),
                ],
                weight,
                PriorityLevel::P2,
            )
            .await?;
        let parse_levels = |key: &str| -> Vec<OrderBookLevel> {
            v[key]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|lvl| {
                            let pair = lvl.as_array()?;
                            Some(OrderBookLevel {
                                price: parse_dec_val(&pair[0]),
                                quantity: parse_dec_val(&pair[1]),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(OrderBookSnapshot {
            symbol: symbol.clone(),
            last_update_id: v["lastUpdateId"].as_u64().unwrap_or(0),
            bids: parse_levels("bids"),
            asks: parse_levels("asks"),
            timestamp: Utc::now(),
        })
    }

    async fn fetch_derivatives_metrics(
        &self,
        symbol: &Symbol,
    ) -> Result<DerivativesMetrics, DomainError> {
        let prem = self
            .get_public(
                "/fapi/v1/premiumIndex",
                &[("symbol", symbol.as_str().to_string())],
                1,
                PriorityLevel::P3,
            )
            .await?;
        let oi_val = self
            .get_public(
                "/fapi/v1/openInterest",
                &[("symbol", symbol.as_str().to_string())],
                1,
                PriorityLevel::P3,
            )
            .await?;

        let mark_price = parse_dec_val(&prem["markPrice"]);
        let index_price = parse_dec_val(&prem["indexPrice"]);
        let funding_rate = parse_dec_val(&prem["lastFundingRate"]);
        let next_ms = prem["nextFundingTime"].as_i64().unwrap_or(0);
        let open_interest = parse_dec_val(&oi_val["openInterest"]);
        let open_interest_delta_pct = {
            use rust_decimal::prelude::ToPrimitive;
            let mut prev_map = self.prev_open_interest.write().unwrap();
            let delta = prev_map
                .get(symbol)
                .and_then(|&prev| {
                    if prev > Decimal::ZERO {
                        (((open_interest - prev) / prev) * Decimal::new(100, 0)).to_f64()
                    } else {
                        None
                    }
                })
                .unwrap_or(0.0);
            if prev_map.len() < 512 || prev_map.contains_key(symbol) {
                prev_map.insert(symbol.clone(), open_interest);
            }
            delta
        };
        let basis_bps = if index_price > Decimal::ZERO {
            use rust_decimal::prelude::ToPrimitive;
            ((mark_price - index_price) / index_price)
                .to_f64()
                .unwrap_or(0.0)
                * 10_000.0
        } else {
            0.0
        };

        Ok(DerivativesMetrics {
            symbol: symbol.clone(),
            mark_price,
            index_price,
            last_price: mark_price,
            open_interest,
            open_interest_delta_pct,
            funding_rate,
            next_funding_time: Utc
                .timestamp_millis_opt(next_ms)
                .single()
                .unwrap_or_else(Utc::now),
            long_short_ratio: 1.0,
            basis_bps,
            timestamp: Utc::now(),
        })
    }

    async fn fetch_account_balance(&self) -> Result<AccountBalance, DomainError> {
        let v = self
            .signed_request(
                reqwest::Method::GET,
                "/fapi/v2/account",
                vec![],
                5,
                PriorityLevel::P1,
            )
            .await?;
        Ok(AccountBalance {
            total_wallet_balance: parse_dec_val(&v["totalWalletBalance"]),
            available_balance: parse_dec_val(&v["availableBalance"]),
            total_unrealized_pnl: parse_dec_val(&v["totalUnrealizedProfit"]),
            total_margin_balance: parse_dec_val(&v["totalMarginBalance"]),
            timestamp: Utc::now(),
        })
    }

    async fn fetch_open_positions(&self) -> Result<Vec<ExchangePositionSnapshot>, DomainError> {
        let v = self
            .signed_request(
                reqwest::Method::GET,
                "/fapi/v2/positionRisk",
                vec![],
                5,
                PriorityLevel::P1,
            )
            .await?;
        let arr = v
            .as_array()
            .ok_or_else(|| DomainError::Exchange("expected positionRisk array".into()))?;
        let mut out = Vec::new();
        for item in arr {
            let amt = parse_dec_val(&item["positionAmt"]);
            if amt == Decimal::ZERO {
                continue;
            }
            let side = if amt > Decimal::ZERO {
                Some(Side::Long)
            } else {
                Some(Side::Short)
            };
            out.push(ExchangePositionSnapshot {
                symbol: Symbol::new(item["symbol"].as_str().unwrap_or_default()),
                side,
                quantity: amt.abs(),
                entry_price: parse_dec_val(&item["entryPrice"]),
                unrealized_pnl: parse_dec_val(&item["unRealizedProfit"]),
                leverage: parse_dec_val(&item["leverage"]),
                liquidation_price: {
                    let liq = parse_dec_val(&item["liquidationPrice"]);
                    if liq > Decimal::ZERO { Some(liq) } else { None }
                },
                timestamp: Utc::now(),
            });
        }
        Ok(out)
    }

    async fn fetch_open_orders(&self, symbol: Option<&Symbol>) -> Result<Vec<OrderFill>, DomainError> {
        let mut params = vec![];
        if let Some(s) = symbol {
            params.push(("symbol".into(), s.as_str().to_string()));
        }
        let v = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/openOrders", params, 5, PriorityLevel::P1)
            .await?;
        let arr = v.as_array().ok_or_else(|| DomainError::Exchange("openOrders: expected array".into()))?;
        let mut orders: Vec<OrderFill> = arr.iter().map(parse_order_fill).collect::<Result<_, _>>()?;
        // Conditional SL/TP live on Algo API. Algo-fetch failure PROPAGATES:
        // swallowing it made reconciliation place duplicate protection.
        let mut algo_params = vec![];
        if let Some(s) = symbol {
            algo_params.push(("symbol".into(), s.as_str().to_string()));
        }
        let av = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/openAlgoOrders", algo_params, 5, PriorityLevel::P1)
            .await
            .map_err(|e| DomainError::Exchange(format!("openAlgoOrders fetch failed (protection state unknown): {e}")))?;
        let aarr = av.as_array().ok_or_else(|| DomainError::Exchange("openAlgoOrders: expected array".into()))?;
        orders.extend(aarr.iter().map(parse_order_fill).collect::<Result<Vec<_>, _>>()?);
        Ok(orders)
    }

    async fn fetch_order_by_client_id(&self, symbol: &Symbol, client_order_id: &str) -> Result<Option<OrderFill>, DomainError> {
        // Resting (ordinary+algo) first; error = unknown, propagate.
        let orders = self.fetch_open_orders(Some(symbol)).await?;
        if let Some(found) = orders.into_iter().find(|o| o.client_order_id == client_order_id) {
            return Ok(Some(found));
        }
        // Not resting: check ordinary terminal state. -2013 = proven absent.
        match self.signed_request(
            reqwest::Method::GET, "/fapi/v1/order",
            vec![("symbol".into(), symbol.as_str().to_string()),
                 ("origClientOrderId".into(), client_order_id.to_string())],
            1, PriorityLevel::P1).await {
            Ok(q) => Ok(Some(parse_order_fill(&q)?)),
            Err(e) if e.to_string().contains("-2013") => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn set_margin_type(&self, symbol: &Symbol, margin_type: &str) -> Result<(), DomainError> {
        let res = self
            .signed_request(
                reqwest::Method::POST,
                "/fapi/v1/marginType",
                vec![
                    ("symbol".into(), symbol.as_str().to_string()),
                    ("marginType".into(), margin_type.to_uppercase()),
                ],
                1,
                PriorityLevel::P1,
            )
            .await;
        match res {
            Ok(_) => Ok(()),
            // Binance error -4046 means symbol is already set to the requested margin type
            Err(DomainError::Exchange(msg)) if msg.contains("-4046") => Ok(()),
            // Binance error -4168 means Multi-Assets Mode is active (incompatible with Isolated Margin)
            Err(DomainError::Exchange(msg)) if msg.contains("-4168") => Err(DomainError::Config(
                "Binance Futures Multi-Assets Mode is enabled (-4168); disable Multi-Assets Mode to allow ISOLATED margin.".into(),
            )),
            Err(e) => Err(e),
        }
    }

    async fn set_leverage(&self, symbol: &Symbol, leverage: Decimal) -> Result<(), DomainError> {
        let requested = leverage.trunc().to_string().parse::<i64>().unwrap_or(1).max(1);
        // Step down strictly below requested leverage only if Binance rejects `-4028 Leverage is not valid`
        // (never raises leverage above caller's cap!).
        let mut candidates = vec![requested];
        for step in [20i64, 10, 5, 3, 2, 1] {
            if step < requested {
                candidates.push(step);
            }
        }
        let mut last_err = None;
        for lev in candidates {
            let res = self
                .signed_request(
                    reqwest::Method::POST,
                    "/fapi/v1/leverage",
                    vec![
                        ("symbol".into(), symbol.as_str().to_string()),
                        ("leverage".into(), lev.to_string()),
                    ],
                    1,
                    PriorityLevel::P1,
                )
                .await;
            match res {
                Ok(_) => {
                    if lev < requested {
                        warn!(
                            symbol = %symbol,
                            requested_lev = requested,
                            applied_lev = lev,
                            "Binance rejected -4028 leverage; stepped down safely"
                        );
                    }
                    return Ok(());
                }
                Err(DomainError::Exchange(msg)) if msg.contains("-4028") => {
                    last_err = Some(DomainError::Exchange(msg));
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or_else(|| DomainError::Exchange("failed setting leverage".into())))
    }

    async fn place_order(
        &self,
        req: &OrderRequest,
        priority: PriorityLevel,
    ) -> Result<OrderFill, DomainError> {
        let mut params = vec![
            ("symbol".into(), req.symbol.as_str().to_string()),
            ("side".into(), req.side.to_string()),
            (
                "type".into(),
                match req.order_type {
                    OrderType::Market => "MARKET",
                    OrderType::Limit => "LIMIT",
                    OrderType::StopMarket => "STOP_MARKET",
                    OrderType::TakeProfitMarket => "TAKE_PROFIT_MARKET",
                }
                .into(),
            ),
            ("quantity".into(), req.quantity.normalize().to_string()),
            ("newClientOrderId".into(), req.client_order_id.clone()),
            ("newOrderRespType".into(), "RESULT".into()),
        ];
        // Only transmit reduceOnly=true on exit/SL/TP orders; omit on entry orders per Binance API best practices
        if req.reduce_only {
            params.push(("reduceOnly".into(), "true".into()));
        }

        if let Some(p) = req.price {
            params.push(("price".into(), p.normalize().to_string()));
            params.push((
                "timeInForce".into(),
                match req.time_in_force {
                    TimeInForce::Gtc => "GTC",
                    TimeInForce::Ioc => "IOC",
                    TimeInForce::Fok => "FOK",
                    TimeInForce::Gtx => "GTX",
                }
                .into(),
            ));
        }
        let is_conditional = matches!(
            req.order_type,
            OrderType::StopMarket | OrderType::TakeProfitMarket
        );
        if let Some(sp) = req.stop_price {
            // Binance migrated conditional orders to the Algo Order API
            // (2025-12-09); /fapi/v1/order rejects them with -4120 and the
            // trigger field is triggerPrice, not stopPrice.
            let trigger_field = if is_conditional { "triggerPrice" } else { "stopPrice" };
            params.push((trigger_field.into(), sp.normalize().to_string()));
            params.push(("priceProtect".into(), "TRUE".into()));
            params.push((
                "workingType".into(),
                match req.trigger_type {
                    TriggerType::MarkPrice => "MARK_PRICE",
                    TriggerType::ContractPrice => "CONTRACT_PRICE",
                }
                .into(),
            ));
        }

        let endpoint = if is_conditional {
            params.push(("algoType".into(), "CONDITIONAL".into()));
            // clientAlgoId replaces newClientOrderId on the algo endpoint
            for p in params.iter_mut() {
                if p.0 == "newClientOrderId" {
                    p.0 = "clientAlgoId".into();
                }
            }
            params.retain(|p| p.0 != "newOrderRespType");
            "/fapi/v1/algoOrder"
        } else {
            "/fapi/v1/order"
        };
        let v = self
            .signed_request(reqwest::Method::POST, endpoint, params, 1, priority)
            .await?;
        // Strict parse, NO backfill from the request: cid/symbol/qty
        // "confirmation" must come from the exchange, not ourselves.
        // Compact algo responses are proven via fetch_open_orders
        // verify_resting with the exact requested client id.
        let mut fill = parse_order_fill(&v)?;
        // Market RESULT responses can carry avgPrice=0 and cumQuote=0.
        // Re-read the order so entry price is never recorded as zero
        // (a zero entry price collapses portfolio equity math and trips
        // the drawdown breaker, closing the position instantly).
        if !is_conditional && fill.filled_qty > Decimal::ZERO && fill.avg_price <= Decimal::ZERO {
            if let Ok(q) = self
                .signed_request(
                    reqwest::Method::GET,
                    "/fapi/v1/order",
                    vec![
                        ("symbol".into(), req.symbol.as_str().to_string()),
                        ("origClientOrderId".into(), req.client_order_id.clone()),
                    ],
                    1,
                    priority,
                )
                .await
            {
                if let Ok(qfill) = parse_order_fill(&q) {
                    if qfill.avg_price > Decimal::ZERO {
                        fill.avg_price = qfill.avg_price;
                    }
                }
            }
        }
        Ok(fill)
    }

    async fn cancel_order(
        &self,
        symbol: &Symbol,
        client_order_id: &str,
        priority: PriorityLevel,
    ) -> Result<(), DomainError> {
        // Conditional SL/TP live on the Algo Order API; cancel there first,
        // then fall back to the regular order endpoint.
        let algo = self
            .signed_request(
                reqwest::Method::DELETE,
                "/fapi/v1/algoOrder",
                vec![
                    ("symbol".into(), symbol.as_str().to_string()),
                    ("clientAlgoId".into(), client_order_id.to_string()),
                ],
                1,
                priority,
            )
            .await;
        if algo.is_ok() {
            return Ok(());
        }
        let _ = self
            .signed_request(
                reqwest::Method::DELETE,
                "/fapi/v1/order",
                vec![
                    ("symbol".into(), symbol.as_str().to_string()),
                    ("origClientOrderId".into(), client_order_id.to_string()),
                ],
                1,
                priority,
            )
            .await?;
        Ok(())
    }

    async fn cancel_all_orders(
        &self,
        symbol: &Symbol,
        priority: PriorityLevel,
    ) -> Result<(), DomainError> {
        let sym_str = symbol.as_str().to_string();
        let _ = self
            .signed_request(
                reqwest::Method::DELETE,
                "/fapi/v1/allOpenOrders",
                vec![("symbol".into(), sym_str.clone())],
                1,
                priority,
            )
            .await?;

        // Binance migrated conditional SL/TP orders to the Algo Order API (2025-12-09),
        // so /fapi/v1/allOpenOrders does NOT cancel resting STOP_MARKET / TAKE_PROFIT_MARKET
        // algo orders. Cancel them explicitly via /fapi/v1/algoOpenOrders with per-order fallback.
        let bulk_algo = self
            .signed_request(
                reqwest::Method::DELETE,
                "/fapi/v1/algoOpenOrders",
                vec![("symbol".into(), sym_str.clone())],
                1,
                priority,
            )
            .await;
        if let Err(bulk_err) = bulk_algo {
            warn!(
                symbol = %symbol,
                error = %bulk_err,
                "Bulk algoOpenOrders cancel declined; falling back to individual openAlgoOrders cleanup"
            );
            let av = self
                .signed_request(
                    reqwest::Method::GET,
                    "/fapi/v1/openAlgoOrders",
                    vec![("symbol".into(), sym_str.clone())],
                    5,
                    priority,
                )
                .await
                .map_err(|e| DomainError::Exchange(format!("cancel_all: openAlgoOrders fetch failed: {e}")))?;
            {
                if let Some(aarr) = av.as_array() {
                    for item in aarr {
                        let mut cancel_params = vec![("symbol".into(), sym_str.clone())];
                        if let Some(cid) = item["clientAlgoId"].as_str().filter(|s| !s.is_empty()) {
                            cancel_params.push(("clientAlgoId".into(), cid.to_string()));
                        } else if !item["algoId"].is_null() {
                            cancel_params.push((
                                "algoId".into(),
                                item["algoId"].to_string().trim_matches('"').to_string(),
                            ));
                        } else {
                            continue;
                        }
                        self.signed_request(
                                reqwest::Method::DELETE,
                                "/fapi/v1/algoOrder",
                                cancel_params,
                                1,
                                priority,
                            )
                            .await
                            .map_err(|e| DomainError::Exchange(format!("cancel_all: algo cancel failed: {e}")))?;
                    }
                }
            }
        }
        Ok(())
    }

    fn last_latency_ms(&self) -> u64 {
        self.last_latency_ms.load(Ordering::Relaxed)
    }

    fn rate_limit_used_weight(&self) -> u32 {
        self.rate_limiter.used_weight()
    }

    fn rate_limit_cooldown_ms(&self) -> Option<u64> {
        self.rate_limiter.cooldown_remaining_ms()
    }

    async fn fetch_recent_symbol_fills(
        &self,
        symbol: &Symbol,
        since_ms: i64,
    ) -> Result<Vec<OrderFill>, DomainError> {
        let mut params = vec![
            ("symbol".into(), symbol.as_str().to_string()),
            ("limit".into(), "50".into()),
        ];
        if since_ms > 0 {
            params.push(("startTime".into(), since_ms.to_string()));
        }
        let v = self
            .signed_request(
                reqwest::Method::GET,
                "/fapi/v1/userTrades",
                params,
                5,
                PriorityLevel::P1,
            )
            .await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(arr.len());
        for item in &arr {
            let side = match item["side"].as_str() {
                Some("SELL") => OrderSide::Sell,
                Some("BUY") => OrderSide::Buy,
                _ => continue, // malformed fill: never guess side
            };
            let qty = parse_dec_val(&item["qty"]);
            let px = parse_dec_val(&item["price"]);
            let fee = parse_dec_val(&item["commission"]).abs();
            let ts_ms = item["time"].as_i64().unwrap_or(0);
            out.push(OrderFill {
                client_order_id: item["orderId"].to_string().trim_matches('"').to_string(),
                exchange_order_id: item["id"].to_string().trim_matches('"').to_string(),
                symbol: symbol.clone(),
                side,
                requested_qty: qty,
                filled_qty: qty,
                avg_price: px,
                fee_usdt: fee,
                status: OrderStatus::Filled,
                timestamp: Utc
                    .timestamp_millis_opt(ts_ms)
                    .single()
                    .unwrap_or_else(Utc::now),
                order_type: None,
                reduce_only: None,
                trigger_price: None,
                exchange_algo_id: None,
            });
        }
        Ok(out)
    }

    async fn fetch_funding_history(
        &self,
        symbol: &Symbol,
        since_ms: i64,
    ) -> Result<Vec<(i64, Decimal)>, DomainError> {
        // Its own budget (500 calls per 5 minutes and address) is kept by the caller.
        let v = self
            .get_public(
                "/fapi/v1/fundingRate",
                &[
                    ("symbol", symbol.as_str().to_string()),
                    ("startTime", since_ms.to_string()),
                    ("limit", "1000".to_string()),
                ],
                1,
                PriorityLevel::P3,
            )
            .await?;
        let rows = v
            .as_array()
            .ok_or_else(|| DomainError::Exchange("expected funding rate array".into()))?;
        let mut out: Vec<(i64, Decimal)> = rows
            .iter()
            .filter_map(|r| Some((r["fundingTime"].as_i64()?, r["fundingRate"].as_str()?.parse().ok()?)))
            .collect();
        out.sort_by_key(|r| r.0);
        Ok(out)
    }

    async fn fetch_funding_income(
        &self,
        symbol: &Symbol,
        since_ms: i64,
    ) -> Result<Decimal, DomainError> {
        let mut params = vec![
            ("symbol".into(), symbol.as_str().to_string()),
            ("incomeType".into(), "FUNDING_FEE".into()),
            ("limit".into(), "100".into()),
        ];
        if since_ms > 0 {
            params.push(("startTime".into(), since_ms.to_string()));
        }
        let v = self
            .signed_request(
                reqwest::Method::GET,
                "/fapi/v1/income",
                params,
                30,
                PriorityLevel::P2,
            )
            .await?;
        let sum = v
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|row| parse_dec_val(&row["income"]))
                    .sum::<Decimal>()
            })
            .unwrap_or(Decimal::ZERO);
        Ok(sum)
    }

    async fn fetch_recent_transfers(&self, since_ms: i64) -> Result<Decimal, DomainError> {
        let mut params = vec![
            ("incomeType".into(), "TRANSFER".into()),
            ("limit".into(), "50".into()),
        ];
        if since_ms > 0 {
            params.push(("startTime".into(), since_ms.to_string()));
        }
        let v = self
            .signed_request(
                reqwest::Method::GET,
                "/fapi/v1/income",
                params,
                30,
                PriorityLevel::P2,
            )
            .await?;
        let sum = v
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|row| parse_dec_val(&row["income"]))
                    .sum::<Decimal>()
            })
            .unwrap_or(Decimal::ZERO);
        Ok(sum)
    }

    async fn create_user_data_listen_key(&self) -> Result<Option<String>, DomainError> {
        if self.api_key.is_none() {
            return Ok(None);
        }
        let api_key = self.api_key.as_ref().unwrap();
        self.rate_limiter.try_acquire(1, PriorityLevel::P1)?;
        let url = format!("{}/fapi/v1/listenKey", self.rest_base);
        let resp = self
            .client
            .post(&url)
            .header("X-MBX-APIKEY", api_key.expose())
            .send()
            .await
            .map_err(|e| DomainError::Exchange(format!("POST listenKey failed: {e}")))?;
        let text = resp
            .text()
            .await
            .map_err(|e| DomainError::Exchange(format!("read listenKey: {e}")))?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| DomainError::Exchange(format!("parse listenKey: {e}")))?;
        Ok(v["listenKey"].as_str().map(|s| s.to_string()))
    }

    async fn keepalive_user_data_listen_key(&self) -> Result<(), DomainError> {
        let Some(api_key) = self.api_key.as_ref() else {
            return Ok(());
        };
        self.rate_limiter.try_acquire(1, PriorityLevel::P1)?;
        let url = format!("{}/fapi/v1/listenKey", self.rest_base);
        let resp = self
            .client
            .put(&url)
            .header("X-MBX-APIKEY", api_key.expose())
            .send()
            .await
            .map_err(|e| DomainError::Exchange(format!("PUT listenKey failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(DomainError::Exchange(format!(
                "keepalive listenKey HTTP {}",
                resp.status().as_u16()
            )));
        }
        Ok(())
    }

    async fn fetch_recent_trades(
        &self,
        symbol: &Symbol,
        limit: usize,
    ) -> Result<Vec<TickTrade>, DomainError> {
        let lim = limit.clamp(10, 100);
        let v = self
            .get_public(
                "/fapi/v1/aggTrades",
                &[
                    ("symbol", symbol.as_str().to_string()),
                    ("limit", lim.to_string()),
                ],
                20,
                PriorityLevel::P3,
            )
            .await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let ts_ms = item["T"]
                .as_i64()
                .unwrap_or_else(|| Utc::now().timestamp_millis());
            out.push(TickTrade {
                symbol: symbol.clone(),
                trade_id: item["a"].as_u64().unwrap_or(0),
                price: parse_dec_val(&item["p"]),
                quantity: parse_dec_val(&item["q"]),
                buyer_is_maker: item["m"].as_bool().unwrap_or(false),
                timestamp: Utc
                    .timestamp_millis_opt(ts_ms)
                    .single()
                    .unwrap_or_else(Utc::now),
            });
        }
        Ok(out)
    }

    async fn fetch_open_interest_history(
        &self,
        symbol: &Symbol,
        limit: usize,
    ) -> Result<Vec<(i64, Decimal)>, DomainError> {
        let lim = limit.clamp(2, 24);
        let v = self
            .get_public(
                "/futures/data/openInterestHist",
                &[
                    ("symbol", symbol.as_str().to_string()),
                    ("period", "5m".to_string()),
                    ("limit", lim.to_string()),
                ],
                1,
                PriorityLevel::P3,
            )
            .await?;
        let arr = v.as_array().cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let ts_ms = item["timestamp"].as_i64().unwrap_or(0);
            let oi = parse_dec_val(&item["sumOpenInterest"]);
            if oi > Decimal::ZERO {
                out.push((ts_ms, oi));
            }
        }
        // Seed prev_open_interest from the prior 5m bar so fetch_derivatives_metrics immediately has real OI delta
        if out.len() >= 2 {
            let prev_oi = out[out.len() - 2].1;
            let mut prev_map = self.prev_open_interest.write().unwrap();
            if prev_map.len() < 512 || prev_map.contains_key(symbol) {
                prev_map.insert(symbol.clone(), prev_oi);
            }
        }
        Ok(out)
    }

    async fn fetch_long_short_ratio(&self, symbol: &Symbol) -> Result<f64, DomainError> {
        let v = self
            .get_public(
                "/futures/data/globalLongShortAccountRatio",
                &[
                    ("symbol", symbol.as_str().to_string()),
                    ("period", "5m".to_string()),
                    ("limit", "1".to_string()),
                ],
                1,
                PriorityLevel::P3,
            )
            .await?;
        let ratio = v
            .as_array()
            .and_then(|arr| arr.last())
            .and_then(|item| item["longShortRatio"].as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(1.0);
        Ok(ratio.clamp(0.1, 10.0))
    }
}

fn parse_dec_val(v: &Value) -> Decimal {
    if let Some(s) = v.as_str() {
        Decimal::from_str(s).unwrap_or(Decimal::ZERO)
    } else if let Some(n) = v.as_f64() {
        use rust_decimal::prelude::FromPrimitive;
        Decimal::from_f64(n).unwrap_or(Decimal::ZERO)
    } else {
        Decimal::ZERO
    }
}

/// Strict order parser. Missing/invalid side is an ERROR (never default
/// Buy); missing/unrecognised status is Unknown (never default New).
/// Order type / reduceOnly / trigger / algo id are carried through so
/// resting verification can check them; unreported = None = mismatch.
fn parse_order_fill(v: &Value) -> Result<OrderFill, DomainError> {
    let side = match v["side"].as_str() {
        Some("BUY") => OrderSide::Buy,
        Some("SELL") => OrderSide::Sell,
        other => return Err(DomainError::Exchange(format!("order payload missing/invalid side: {other:?}"))),
    };
    let status = match v["status"].as_str().or_else(|| v["algoStatus"].as_str()) {
        Some("NEW") => OrderStatus::New,
        Some("FILLED") | Some("FINISHED") => OrderStatus::Filled,
        Some("PARTIALLY_FILLED") => OrderStatus::PartiallyFilled,
        Some("CANCELED") | Some("CANCELLED") => OrderStatus::Canceled,
        Some("REJECTED") => OrderStatus::Rejected,
        Some("EXPIRED") => OrderStatus::Expired,
        _ => OrderStatus::Unknown,
    };
    let order_type = match v["type"].as_str().or_else(|| v["orderType"].as_str()) {
        Some("MARKET") => Some(OrderType::Market),
        Some("LIMIT") => Some(OrderType::Limit),
        Some("STOP_MARKET") => Some(OrderType::StopMarket),
        Some("TAKE_PROFIT_MARKET") => Some(OrderType::TakeProfitMarket),
        _ => None,
    };
    let reduce_only = match &v["reduceOnly"] {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    };
    let trigger_raw = {
        let t = parse_dec_val(&v["triggerPrice"]);
        if t > Decimal::ZERO { t } else { parse_dec_val(&v["stopPrice"]) }
    };
    let trigger_price = if trigger_raw > Decimal::ZERO { Some(trigger_raw) } else { None };
    let algo_id = if v["algoId"].is_null() { None }
        else { Some(v["algoId"].to_string().trim_matches('"').to_string()) };
    Ok(OrderFill {
        client_order_id: v["clientOrderId"].as_str()
            .or_else(|| v["clientAlgoId"].as_str()).unwrap_or_default().to_string(),
        exchange_order_id: if v["orderId"].is_null() {
            algo_id.clone().unwrap_or_default()
        } else {
            v["orderId"].to_string().trim_matches('"').to_string()
        },
        symbol: Symbol::new(v["symbol"].as_str().unwrap_or_default()),
        side,
        requested_qty: {
            let orig = parse_dec_val(&v["origQty"]);
            if orig > Decimal::ZERO { orig } else { parse_dec_val(&v["quantity"]) }
        },
        filled_qty: parse_dec_val(&v["executedQty"]),
        avg_price: {
            let avg = parse_dec_val(&v["avgPrice"]);
            if avg > Decimal::ZERO { avg } else {
                let cum_quote = parse_dec_val(&v["cumQuote"]);
                let exec_qty = parse_dec_val(&v["executedQty"]);
                if cum_quote > Decimal::ZERO && exec_qty > Decimal::ZERO {
                    cum_quote / exec_qty
                } else {
                    // Limit price only; trigger is NOT avg price anymore.
                    parse_dec_val(&v["price"])
                }
            }
        },
        fee_usdt: Decimal::ZERO,
        status,
        timestamp: v["updateTime"].as_i64()
            .or_else(|| v["createTime"].as_i64())
            .or_else(|| v["time"].as_i64())
            .and_then(|ms| Utc.timestamp_millis_opt(ms).single())
            .unwrap_or_else(Utc::now),
        order_type,
        reduce_only,
        trigger_price,
        exchange_algo_id: algo_id,
    })
}

#[cfg(test)]
mod parser_tests {
    use super::*;
    #[test] fn missing_side_is_error_not_buy() {
        let v = serde_json::json!({"status":"NEW","symbol":"BTCUSDT"});
        assert!(parse_order_fill(&v).is_err());
    }
    #[test] fn missing_status_is_unknown_not_new() {
        let v = serde_json::json!({"side":"SELL","symbol":"BTCUSDT"});
        assert_eq!(parse_order_fill(&v).unwrap().status, OrderStatus::Unknown);
    }
    #[test] fn algo_fields_carried() {
        let v = serde_json::json!({"side":"SELL","algoStatus":"NEW","symbol":"BTCUSDT",
            "clientAlgoId":"HSL_x","algoId":42,"type":"STOP_MARKET","reduceOnly":true,
            "triggerPrice":"90000","quantity":"1.5","executedQty":"0"});
        let f = parse_order_fill(&v).unwrap();
        assert_eq!(f.order_type, Some(OrderType::StopMarket));
        assert_eq!(f.reduce_only, Some(true));
        assert_eq!(f.trigger_price, Some(Decimal::new(90000,0)));
        assert_eq!(f.exchange_algo_id.as_deref(), Some("42"));
        assert_eq!(f.status, OrderStatus::New);
    }
}

/// Parses Binance Futures combined stream JSON payload (`{"stream": "...", "data": {...}}`)
/// into strongly-typed domain events (kline, aggTrade, depthUpdate, markPriceUpdate, forceOrder).
pub fn parse_binance_ws_payload(raw: &Value) -> Option<ParsedBinanceStreamEvent> {
    let data = raw.get("data").unwrap_or(raw);
    let event_type = data.get("e")?.as_str()?;
    match event_type {
        "kline" => {
            let k = data.get("k")?;
            let sym = Symbol::new(k.get("s")?.as_str()?);
            let tf = match k.get("i")?.as_str()? {
                "1m" => Timeframe::M1,
                "5m" => Timeframe::M5,
                "15m" => Timeframe::M15,
                "1h" => Timeframe::H1,
                "4h" => Timeframe::H4,
                _ => Timeframe::D1,
            };
            let open_ms = k.get("t")?.as_i64()?;
            let close_ms = k.get("T")?.as_i64()?;
            Some(ParsedBinanceStreamEvent::Candle(Candle {
                symbol: sym,
                timeframe: tf,
                open_time: Utc.timestamp_millis_opt(open_ms).single().unwrap_or_else(Utc::now),
                close_time: Utc.timestamp_millis_opt(close_ms).single().unwrap_or_else(Utc::now),
                open: parse_dec_val(&k["o"]),
                high: parse_dec_val(&k["h"]),
                low: parse_dec_val(&k["l"]),
                close: parse_dec_val(&k["c"]),
                volume: parse_dec_val(&k["v"]),
                quote_volume: parse_dec_val(&k["q"]),
                trades: k["n"].as_u64().unwrap_or(0),
                is_closed: k["x"].as_bool().unwrap_or(false),
            }))
        }
        "aggTrade" => {
            let sym = Symbol::new(data.get("s")?.as_str()?);
            let ts_ms = data.get("T").and_then(|v| v.as_i64()).unwrap_or_else(|| Utc::now().timestamp_millis());
            Some(ParsedBinanceStreamEvent::Trade(TickTrade {
                symbol: sym,
                trade_id: data["a"].as_u64().unwrap_or(0),
                price: parse_dec_val(&data["p"]),
                quantity: parse_dec_val(&data["q"]),
                buyer_is_maker: data["m"].as_bool().unwrap_or(false),
                timestamp: Utc.timestamp_millis_opt(ts_ms).single().unwrap_or_else(Utc::now),
            }))
        }
        "depthUpdate" => {
            let sym = Symbol::new(data.get("s")?.as_str()?);
            let parse_side = |key: &str| -> Vec<OrderBookLevel> {
                data.get(key)
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|lvl| {
                                let pair = lvl.as_array()?;
                                if pair.len() < 2 {
                                    return None;
                                }
                                Some(OrderBookLevel {
                                    price: parse_dec_val(&pair[0]),
                                    quantity: parse_dec_val(&pair[1]),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let ts_ms = data.get("E").and_then(|v| v.as_i64()).unwrap_or_else(|| Utc::now().timestamp_millis());
            let ts = Utc.timestamp_millis_opt(ts_ms).single().unwrap_or_else(Utc::now);
            let stream_name = raw.get("stream").and_then(|v| v.as_str()).unwrap_or("");
            // Partial Book Depth Streams (`depth5@`, `depth10@`, `depth20@`) deliver self-contained
            // Top-N orderbook snapshots every 500ms with ZERO `pu` sequence desyncs!
            if stream_name.contains("@depth20")
                || stream_name.contains("@depth10")
                || stream_name.contains("@depth5")
            {
                return Some(ParsedBinanceStreamEvent::DepthSnapshot(OrderBookSnapshot {
                    symbol: sym,
                    last_update_id: data["u"].as_u64().unwrap_or(0),
                    bids: parse_side("b"),
                    asks: parse_side("a"),
                    timestamp: ts,
                }));
            }
            Some(ParsedBinanceStreamEvent::DepthDelta(OrderBookDelta {
                symbol: sym,
                first_update_id: data["U"].as_u64().unwrap_or(0),
                final_update_id: data["u"].as_u64().unwrap_or(0),
                prev_final_update_id: data["pu"].as_u64().unwrap_or(0),
                bids: parse_side("b"),
                asks: parse_side("a"),
                timestamp: ts,
            }))
        }
        "markPriceUpdate" => {
            let sym = Symbol::new(data.get("s")?.as_str()?);
            Some(ParsedBinanceStreamEvent::MarkPrice {
                symbol: sym,
                mark_price: parse_dec_val(&data["p"]),
                index_price: parse_dec_val(&data["i"]),
                funding_rate: parse_dec_val(&data["r"]),
                next_funding_ms: data["T"].as_i64().unwrap_or(0),
            })
        }
        "forceOrder" => {
            let o = data.get("o")?;
            let sym = Symbol::new(o.get("s")?.as_str()?);
            let side = if o["S"].as_str() == Some("BUY") {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            let price = parse_dec_val(&o["ap"]);
            let qty = parse_dec_val(&o["q"]);
            let ts_ms = o.get("T").and_then(|v| v.as_i64()).unwrap_or_else(|| Utc::now().timestamp_millis());
            Some(ParsedBinanceStreamEvent::Liquidation(LiquidationEvent {
                symbol: sym,
                side,
                price,
                quantity: qty,
                notional_usdt: price * qty,
                timestamp: Utc.timestamp_millis_opt(ts_ms).single().unwrap_or_else(Utc::now),
            }))
        }
        _ => None,
    }
}

/// Parses Binance Futures Private User Data Stream payloads (`ORDER_TRADE_UPDATE`,
/// `ACCOUNT_UPDATE`, `listenKeyExpired`).
pub fn parse_binance_user_data_payload(raw: &Value) -> Option<BinanceUserDataEvent> {
    let ev = raw.get("e")?.as_str()?;
    match ev {
        "ORDER_TRADE_UPDATE" => {
            let o = raw.get("o")?;
            let sym = Symbol::new(o.get("s")?.as_str()?);
            Some(BinanceUserDataEvent::OrderTradeUpdate {
                symbol: sym,
                client_order_id: o["c"].as_str().unwrap_or_default().to_string(),
                order_status: o["X"].as_str().unwrap_or_default().to_string(),
                order_type: o["o"].as_str().unwrap_or_default().to_string(),
                avg_price: parse_dec_val(&o["ap"]),
                filled_qty: parse_dec_val(&o["z"]),
                realized_profit: parse_dec_val(&o["rp"]),
                commission: parse_dec_val(&o["n"]).abs(),
            })
        }
        "ACCOUNT_UPDATE" => {
            let a = raw.get("a")?;
            let reason = a["m"].as_str().unwrap_or("UPDATE").to_string();
            let wallet = a["B"].as_array().and_then(|arr| {
                arr.iter()
                    .find(|b| b["a"].as_str() == Some("USDT"))
                    .map(|b| parse_dec_val(&b["wb"]))
            });
            Some(BinanceUserDataEvent::AccountUpdate {
                wallet_balance: wallet,
                reason,
            })
        }
        "listenKeyExpired" => Some(BinanceUserDataEvent::ListenKeyExpired),
        _ => None,
    }
}

#[cfg(test)]
mod ws_route_tests {
    use super::*;

    #[test]
    fn streams_go_to_the_route_that_serves_them() {
        for s in ["btcusdt@depth20@500ms", "btcusdt@bookTicker"] {
            assert_eq!(WS_ROUTES[ws_route_of(s)], "public", "{s}");
        }
        for s in ["btcusdt@aggTrade", "btcusdt@kline_1h", "btcusdt@markPrice@1s", "btcusdt@forceOrder"] {
            assert_eq!(WS_ROUTES[ws_route_of(s)], "market", "{s}");
        }
    }

    #[test]
    fn feed_is_connected_only_while_both_routes_deliver() {
        let mut m = RouteMerge::default();
        let raw = || BinanceWsMessage::RawJson(Value::Null);
        // The 2026-04 failure: books flow, candles and mark price are silent.
        for _ in 0..3 {
            assert!(matches!(m.on_message(0, raw())[..], [BinanceWsMessage::DegradedJson(_)]));
        }
        assert!(matches!(m.on_message(1, raw())[..], [BinanceWsMessage::RawJson(_)]));
        let down = BinanceWsMessage::Disconnected { reason: "x".into() };
        assert!(matches!(m.on_message(1, down)[..], [BinanceWsMessage::Disconnected { .. }]));
        assert!(matches!(m.on_message(0, raw())[..], [BinanceWsMessage::DegradedJson(_)]));
        // A socket that reconnects but stays silent is not a recovery.
        assert!(m.on_message(1, BinanceWsMessage::Reconnected { attempt: 2 }).is_empty());
        assert!(matches!(m.on_message(0, raw())[..], [BinanceWsMessage::DegradedJson(_)]));
        assert!(matches!(
            m.on_message(1, raw())[..],
            [BinanceWsMessage::Reconnected { attempt: 2 }, BinanceWsMessage::RawJson(_)]
        ));
    }
}
