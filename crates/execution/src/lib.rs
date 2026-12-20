use domain::{
    ContractSpec, ContractStatus, DomainError, OrderFill, OrderRequest, OrderSide, OrderStatus,
    OrderType, Position, PriorityLevel, Side, Symbol, TimeInForce, TriggerType,
};
use exchange_adapter::ExchangeAdapter;
use observability::InternalMetrics;
use persistence::SqliteStore;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tracing::{error, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub fill: OrderFill,
    pub exchange_sl_order_id: Option<String>,
    pub slippage_bps: Decimal,
    pub emergency_closed_due_to_sl_failure: bool,
}

/// Smart Maker Post-Only vs Taker Market routing decision (market-microstructure-traditional skill).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionRoutingDecision {
    pub prefer_maker_limit: bool,
    pub reason: &'static str,
}

/// Selects Post-Only Maker Limit (`GTX`) vs Taker Market (`IOC`) based on spread, volatility, and urgency.
/// Saves ~60% entry fees (2 bps vs 5 bps + spread) on calm pullback, mean-reversion, trend, and
/// squeeze-reversal entries without sacrificing fill certainty on urgent breakouts/shocks.
pub fn decide_entry_order_routing(
    strategy_id: &str,
    spread_bps: f64,
    atr_pct: f64,
    shock_detected: bool,
) -> ExecutionRoutingDecision {
    let is_urgent_breakout =
        strategy_id.contains("breakout") || strategy_id.contains("expansion");
    let is_passive_friendly = strategy_id.contains("mean_reversion")
        || strategy_id.contains("pullback")
        || strategy_id.contains("trend")
        || strategy_id.contains("sweep")
        || strategy_id.contains("squeeze");
    if !is_urgent_breakout && is_passive_friendly && !shock_detected && spread_bps <= 6.0 && atr_pct <= 0.015 {
        ExecutionRoutingDecision {
            prefer_maker_limit: true,
            reason: "calm_spread_passive_maker_gtx",
        }
    } else {
        ExecutionRoutingDecision {
            prefer_maker_limit: false,
            reason: "urgent_or_volatile_taker_market",
        }
    }
}

/// Safe Exchange Execution Engine implementing all 18 Binance Futures Edge Cases (PRD Doc 05 Sec 4):
/// - Tick/lot/min-notional precision validation & contract status/delisting checks
/// - Deterministic idempotency key & unique `client_order_id` persisted in SQLite WAL
/// - Unconditional `reduce_only = true` on all exit/TP/SL orders
/// - Network latency guard before entries
/// - P0 Exchange-Side Hard SL placement with automatic Emergency Recovery on SL rejection
pub struct ExecutionEngine {
    exchange: Arc<dyn ExchangeAdapter>,
    store: SqliteStore,
    metrics: Arc<InternalMetrics>,
    max_network_latency_ms: u64,
    use_exchange_side_hard_sl: bool,
}

impl ExecutionEngine {
    pub fn new(
        exchange: Arc<dyn ExchangeAdapter>,
        store: SqliteStore,
        metrics: Arc<InternalMetrics>,
        max_network_latency_ms: u64,
        use_exchange_side_hard_sl: bool,
    ) -> Self {
        Self {
            exchange,
            store,
            metrics,
            max_network_latency_ms,
            use_exchange_side_hard_sl,
        }
    }

    /// Generates an idempotent, collision-resistant Binance-compliant clientOrderId (<= 36 chars).
    /// Uses SHA-256 prefix so long idempotency keys (e.g. UUID + attempt suffix) NEVER collide on truncation!
    pub fn build_client_order_id(prefix: &str, idempotency_key: &str) -> String {
        let digest = security::sha256_hex(idempotency_key.as_bytes());
        format!("{prefix}_{}", &digest[..28])
    }

    /// Executes an entry order with full safety guards + immediate P0 exchange-side Hard SL.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_entry_with_hard_sl(
        &self,
        symbol: &Symbol,
        side: Side,
        quantity: Decimal,
        leverage: Decimal,
        reference_price: Decimal,
        hard_sl: Decimal,
        spec: &ContractSpec,
        idempotency_key: &str,
        prefer_limit: bool,
    ) -> Result<ExecutionReport, DomainError> {
        self.execute_entry_with_hard_sl_book(
            symbol,
            side,
            quantity,
            leverage,
            reference_price,
            hard_sl,
            spec,
            idempotency_key,
            prefer_limit,
            None,
            None,
        )
        .await
    }

    /// Executes an entry order using Best Bid (Long) / Best Ask (Short) when `prefer_limit = true`
    /// so Post-Only GTX orders rest cleanly on top-of-book (2 bps maker fee) instead of crossing
    /// the spread and expiring, with bounded 1.5s fallback to Market IOC + immediate P0 Hard SL.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_entry_with_hard_sl_book(
        &self,
        symbol: &Symbol,
        side: Side,
        quantity: Decimal,
        leverage: Decimal,
        reference_price: Decimal,
        hard_sl: Decimal,
        spec: &ContractSpec,
        idempotency_key: &str,
        prefer_limit: bool,
        best_bid: Option<Decimal>,
        best_ask: Option<Decimal>,
    ) -> Result<ExecutionReport, DomainError> {
        self.execute_entry_with_hard_sl_book_checked(
            symbol,
            side,
            quantity,
            leverage,
            reference_price,
            hard_sl,
            spec,
            idempotency_key,
            prefer_limit,
            best_bid,
            best_ask,
            Decimal::new(15, 0),
            None,
        )
        .await
    }

    /// Pre-send live notional check & safe 1-lot bump guard (Task B4):
    /// - Validates `qty * live_px >= spec.min_notional * (1 + buffer_bps / 10_000)`.
    /// - If slightly below threshold (e.g. `4.998 < 5.0`), bumps by **at most 1 lot step** ONLY IF:
    ///   1. total stop-out risk including conservative 20 bps round-trip friction stays `<= equity * 1%`
    ///      (strict Nano min-notional floor cap — NEVER exceeded!), AND
    ///   2. resulting notional stays `<= max_exposure_notional`.
    /// - Otherwise returns `Err(...)` BEFORE sending any order to Binance!
    pub fn validate_or_bump_min_notional(
        spec: &ContractSpec,
        qty: Decimal,
        live_px: Decimal,
        hard_sl: Decimal,
        buffer_bps: Decimal,
        risk_caps: Option<(Decimal, Decimal)>,
        is_market: bool,
    ) -> Result<Decimal, String> {
        let rounded_px = spec.round_price(live_px);
        let base_qty = if is_market {
            spec.round_market_quantity(qty)
        } else {
            spec.round_quantity(qty)
        };
        if spec.status != ContractStatus::Trading || rounded_px <= Decimal::ZERO || base_qty <= Decimal::ZERO {
            return Err(format!(
                "Order violates contract status/precision: qty={base_qty}, px={rounded_px}, status={:?}",
                spec.status
            ));
        }
        let mult = Decimal::ONE + (buffer_bps.max(Decimal::ZERO) / Decimal::new(10_000, 0));
        let required_notional = spec.min_notional * mult;
        let current_notional = base_qty * rounded_px;

        if base_qty >= spec.min_qty && current_notional >= required_notional {
            return Ok(base_qty);
        }

        // Try raising qty by exactly 1 lot step strictly inside 1% risk & exposure caps!
        let step = if is_market {
            spec.market_lot_size.unwrap_or(spec.lot_size).normalize()
        } else {
            spec.lot_size.normalize()
        };
        if step > Decimal::ZERO {
            if let Some((equity_usdt, max_exposure_notional)) = risk_caps {
                let bumped = (base_qty + step).normalize();
                let bumped_notional = bumped * rounded_px;
                let sl_dist = (rounded_px - hard_sl).abs();
                let friction_per_unit = rounded_px * Decimal::new(20, 4); // 20 bps RT fee + slippage
                let total_risk_usdt = bumped * (sl_dist + friction_per_unit);
                let max_floor_risk_usdt = equity_usdt * Decimal::new(1, 2); // HARD 1.00% min-notional floor cap!
                if bumped >= spec.min_qty
                    && bumped_notional >= required_notional
                    && total_risk_usdt <= max_floor_risk_usdt
                    && bumped_notional <= max_exposure_notional
                {
                    return Ok(bumped);
                }
                return Err(format!(
                    "MIN_NOTIONAL_PRE_SEND_REJECT: qty={base_qty}*{rounded_px}={current_notional:.4} < required {required_notional:.4} (min={}, buf={}bps); 1-lot bump to {bumped} ({bumped_notional:.4} USDT, risk={total_risk_usdt:.4}) exceeds cap (1%={max_floor_risk_usdt:.4}, exp={max_exposure_notional:.4})",
                    spec.min_notional, buffer_bps
                ));
            }
        }
        Err(format!(
            "MIN_NOTIONAL_PRE_SEND_REJECT: qty={base_qty}*{rounded_px}={current_notional:.4} < required {required_notional:.4} (min={}, min_qty={}, buf={}bps)",
            spec.min_notional, spec.min_qty, buffer_bps
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_entry_with_hard_sl_book_checked(
        &self,
        symbol: &Symbol,
        side: Side,
        quantity: Decimal,
        leverage: Decimal,
        reference_price: Decimal,
        hard_sl: Decimal,
        spec: &ContractSpec,
        idempotency_key: &str,
        prefer_limit: bool,
        best_bid: Option<Decimal>,
        best_ask: Option<Decimal>,
        min_notional_buffer_bps: Decimal,
        bump_risk_caps: Option<(Decimal, Decimal)>,
    ) -> Result<ExecutionReport, DomainError> {
        // Edge Case #14: Contract status & delisting guard
        if spec.status != ContractStatus::Trading {
            return Err(DomainError::RiskViolation(format!(
                "Contract {} is not tradable (status={:?})",
                symbol, spec.status
            )));
        }

        // Edge Case #13: Network latency guard before opening new risk
        let observed_latency = self.exchange.last_latency_ms();
        if observed_latency > self.max_network_latency_ms {
            return Err(DomainError::Exchange(format!(
                "Network latency {}ms exceeds safe entry threshold {}ms",
                observed_latency, self.max_network_latency_ms
            )));
        }

        // Edge Cases #6 & #7: Price & quantity precision rounding
        // For Post-Only GTX maker entries, anchor to top-of-book (Best Bid for Long / Best Ask for Short)
        // so Binance doesn't immediately reject/expire the maker order for crossing the spread.
        let maker_anchor = if prefer_limit {
            match side {
                Side::Long => best_bid.filter(|&b| b > Decimal::ZERO).unwrap_or(reference_price),
                Side::Short => best_ask.filter(|&a| a > Decimal::ZERO).unwrap_or(reference_price),
            }
        } else {
            reference_price
        };
        // Stale-signal guard (2026-12-19 SOL incident): sizing/SL/TP were computed
        // from the signal reference price, but the live top-of-book had already
        // moved ~1.1% away, silently doubling the actual SL risk. Refuse to
        // chase when the executable anchor deviates from the reference by more
        // than max(15 bps, 25% of the planned SL distance).
        let sl_dist = (reference_price - hard_sl).abs();
        let deviation = (maker_anchor - reference_price).abs();
        let max_deviation = (reference_price * Decimal::new(15, 4)).max(sl_dist / Decimal::new(4, 0));
        if deviation > max_deviation {
            self.metrics
                .stale_guard_aborts
                .fetch_add(1, Ordering::Relaxed);
            return Err(DomainError::RiskViolation(format!(
                "STALE_SIGNAL_ABORT: live anchor {maker_anchor} deviates {deviation} from signal reference {reference_price} (max {max_deviation})"
            )));
        }
        let px = spec.round_price(maker_anchor);
        let sl_px = spec.round_price(hard_sl);
        let qty = match Self::validate_or_bump_min_notional(
            spec,
            quantity,
            px,
            sl_px,
            min_notional_buffer_bps,
            bump_risk_caps,
            !prefer_limit,
        ) {
            Ok(q) => q,
            Err(reason) => {
                self.metrics
                    .min_notional_rejects
                    .fetch_add(1, Ordering::Relaxed);
                return Err(DomainError::Validation(reason));
            }
        };

        // Configure isolated margin & safe leverage before entry (leverage-management skill)
        self.exchange.set_margin_type(symbol, "ISOLATED").await?;
        self.exchange.set_leverage(symbol, leverage).await?;

        let entry_req = OrderRequest {
            client_order_id: Self::build_client_order_id("ENT", idempotency_key),
            idempotency_key: idempotency_key.to_string(),
            position_id: None,
            symbol: symbol.clone(),
            side: side.entry_order_side(),
            order_type: if prefer_limit {
                OrderType::Limit
            } else {
                OrderType::Market
            },
            quantity: qty,
            price: if prefer_limit { Some(px) } else { None },
            stop_price: None,
            reduce_only: false,
            time_in_force: if prefer_limit {
                TimeInForce::Gtx
            } else {
                TimeInForce::Ioc
            },
            trigger_type: TriggerType::MarkPrice,
        };

        // Edge Case #2: Reserve idempotency key in SQLite BEFORE hitting network
        if let Err(e) = self.store.reserve_order_idempotent(&entry_req) {
            self.metrics
                .duplicate_orders_blocked
                .fetch_add(1, Ordering::Relaxed);
            return Err(e);
        }
        self.metrics.orders_submitted.fetch_add(1, Ordering::Relaxed);

        let mut fill = match self.exchange.place_order(&entry_req, PriorityLevel::P1).await {
            Ok(f) => {
                if let Err(e) = self.store.record_order_fill(&f) {
                    error!(symbol = %f.symbol, cid = %f.client_order_id, error = %e, "SQLite record_order_fill failed");
                }
                f
            }
            Err(e) => {
                self.metrics.orders_rejected.fetch_add(1, Ordering::Relaxed);
                if e.to_string().contains("-4164") {
                    self.metrics
                        .min_notional_rejects
                        .fetch_add(1, Ordering::Relaxed);
                }
                return Err(e);
            }
        };

        // Post-Only Maker (GTX) Live Execution Handling with 1x Fast Top-of-Book Re-quote:
        // On live Binance Futures, GTX either rests (`OrderStatus::New`, filled=0) or expires immediately
        // if price crossed by 1 tick. Wait 1200ms; if still 0 filled, perform 1 fast re-quote at fresh
        // Best Bid (Long) / Best Ask (Short) for another 1200ms (~2.4s total bounded maker window) to maximize
        // 2 bps Maker fill rate (saving 60% fees on Nano/Micro accounts!), then fallback cleanly to Market IOC
        // so valid signals NEVER vanish!
        let mut actual_filled = spec.round_quantity(fill.filled_qty);
        if prefer_limit && actual_filled <= Decimal::ZERO {
            if fill.status == OrderStatus::New {
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                let still_open = self
                    .exchange
                    .fetch_open_orders(Some(symbol))
                    .await
                    .map(|orders| {
                        orders
                            .iter()
                            .any(|o| o.client_order_id == entry_req.client_order_id)
                    })
                    .unwrap_or(true);
                if still_open {
                    let _ = self
                        .exchange
                        .cancel_order(symbol, &entry_req.client_order_id, PriorityLevel::P1)
                        .await;
                }
                if let Ok(ex_positions) = self.exchange.fetch_open_positions().await {
                    if let Some(ex_pos) = ex_positions.into_iter().find(|p| &p.symbol == symbol && p.quantity > Decimal::ZERO) {
                        actual_filled = spec.round_quantity(ex_pos.quantity);
                        fill.filled_qty = actual_filled;
                        if ex_pos.entry_price > Decimal::ZERO {
                            fill.avg_price = ex_pos.entry_price;
                        }
                        fill.status = if actual_filled >= qty {
                            OrderStatus::Filled
                        } else {
                            OrderStatus::PartiallyFilled
                        };
                        if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                    }
                }
            }

            // 1x Fast Re-quote at fresh top-of-book (Best Bid for Long / Best Ask for Short) if still 0 filled
            if actual_filled <= Decimal::ZERO
                && matches!(fill.status, OrderStatus::New | OrderStatus::Expired | OrderStatus::Canceled)
            {
                let fresh_px = self
                    .exchange
                    .fetch_order_book(symbol, 5)
                    .await
                    .ok()
                    .and_then(|snap| match side {
                        Side::Long => snap.bids.first().map(|l| l.price),
                        Side::Short => snap.asks.first().map(|l| l.price),
                    })
                    .map(|p| spec.round_price(p))
                    .filter(|&p| p > Decimal::ZERO && p != px);

                if let Some(rq_px) = fresh_px {
                    let rq_key = format!("{idempotency_key}_gtx_rq1");
                    let rq_req = OrderRequest {
                        client_order_id: Self::build_client_order_id("ENT", &rq_key),
                        idempotency_key: rq_key,
                        position_id: None,
                        symbol: symbol.clone(),
                        side: side.entry_order_side(),
                        order_type: OrderType::Limit,
                        quantity: qty,
                        price: Some(rq_px),
                        stop_price: None,
                        reduce_only: false,
                        time_in_force: TimeInForce::Gtx,
                        trigger_type: TriggerType::MarkPrice,
                    };
                    if self.store.reserve_order_idempotent(&rq_req).is_ok() {
                        self.metrics.orders_submitted.fetch_add(1, Ordering::Relaxed);
                        if let Ok(rq_fill) = self.exchange.place_order(&rq_req, PriorityLevel::P1).await {
                            if let Err(e) = self.store.record_order_fill(&rq_fill) {
            error!(symbol = %rq_fill.symbol, cid = %rq_fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                            fill = rq_fill;
                            actual_filled = spec.round_quantity(fill.filled_qty);
                            if actual_filled <= Decimal::ZERO && fill.status == OrderStatus::New {
                                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                                let still_open = self
                                    .exchange
                                    .fetch_open_orders(Some(symbol))
                                    .await
                                    .map(|orders| {
                                        orders
                                            .iter()
                                            .any(|o| o.client_order_id == rq_req.client_order_id)
                                    })
                                    .unwrap_or(true);
                                if still_open {
                                    let _ = self
                                        .exchange
                                        .cancel_order(symbol, &rq_req.client_order_id, PriorityLevel::P1)
                                        .await;
                                }
                                if let Ok(ex_positions) = self.exchange.fetch_open_positions().await {
                                    if let Some(ex_pos) = ex_positions
                                        .into_iter()
                                        .find(|p| &p.symbol == symbol && p.quantity > Decimal::ZERO)
                                    {
                                        actual_filled = spec.round_quantity(ex_pos.quantity);
                                        fill.filled_qty = actual_filled;
                                        if ex_pos.entry_price > Decimal::ZERO {
                                            fill.avg_price = ex_pos.entry_price;
                                        }
                                        fill.status = if actual_filled >= qty {
                                            OrderStatus::Filled
                                        } else {
                                            OrderStatus::PartiallyFilled
                                        };
                                        if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Still 0 filled (GTX expired post-only or unfilled after maker + 1x re-quote window) -> clean Taker Market fallback!
            if actual_filled <= Decimal::ZERO
                && matches!(fill.status, OrderStatus::New | OrderStatus::Expired | OrderStatus::Canceled)
            {
                let fb_key = format!("{idempotency_key}_mkt_fb");
                let fb_req = OrderRequest {
                    client_order_id: Self::build_client_order_id("ENT", &fb_key),
                    idempotency_key: fb_key,
                    position_id: None,
                    symbol: symbol.clone(),
                    side: side.entry_order_side(),
                    order_type: OrderType::Market,
                    quantity: qty,
                    price: None,
                    stop_price: None,
                    reduce_only: false,
                    time_in_force: TimeInForce::Ioc,
                    trigger_type: TriggerType::MarkPrice,
                };
                if self.store.reserve_order_idempotent(&fb_req).is_ok() {
                    self.metrics.orders_submitted.fetch_add(1, Ordering::Relaxed);
                    match self.exchange.place_order(&fb_req, PriorityLevel::P1).await {
                        Ok(fb_fill) => {
                            if let Err(e) = self.store.record_order_fill(&fb_fill) {
            error!(symbol = %fb_fill.symbol, cid = %fb_fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                            fill = fb_fill;
                            actual_filled = spec.round_quantity(fill.filled_qty);
                        }
                        Err(e) => {
                            self.metrics.orders_rejected.fetch_add(1, Ordering::Relaxed);
                            return Err(e);
                        }
                    }
                }
            }
        }

        // Edge Case #1: Partial fill -> immediately scale protective SL quantity to ACTUAL filled qty!
        let slippage_bps = if reference_price > Decimal::ZERO && fill.avg_price > Decimal::ZERO {
            (((fill.avg_price - reference_price).abs() / reference_price) * Decimal::new(10_000, 0))
                .round_dp(2)
        } else {
            Decimal::ZERO
        };

        if actual_filled <= Decimal::ZERO {
            return Ok(ExecutionReport {
                fill,
                exchange_sl_order_id: None,
                slippage_bps,
                emergency_closed_due_to_sl_failure: false,
            });
        }

        // P0 Protection: Install exchange-side Hard SL immediately after entry fill!
        if self.use_exchange_side_hard_sl {
            match self
                .install_or_recover_exchange_sl(
                    symbol,
                    side,
                    actual_filled,
                    sl_px,
                    None,
                    spec,
                    &format!("{idempotency_key}_sl"),
                )
                .await
            {
                Ok(sl_order_id) => {
                    return Ok(ExecutionReport {
                        fill,
                        exchange_sl_order_id: Some(sl_order_id),
                        slippage_bps,
                        emergency_closed_due_to_sl_failure: false,
                    });
                }
                Err(sl_err) => {
                    // Edge Case #17 / Crisis Scenario #5:
                    // If exchange rejects Hard SL even after retry, execute immediate reduce-only emergency close!
                    error!(
                        symbol = %symbol,
                        error = %sl_err,
                        "CRITICAL: Exchange Hard SL rejected after retries -> executing emergency reduce_only market close"
                    );
                    self.metrics
                        .sl_rejections_recovered
                        .fetch_add(1, Ordering::Relaxed);
                    let _ = self
                        .execute_reduce_only_exit(
                            symbol,
                            side,
                            actual_filled,
                            None,
                            spec,
                            &format!("{idempotency_key}_emg_sl_close"),
                            PriorityLevel::P0,
                        )
                        .await?;
                    return Ok(ExecutionReport {
                        fill,
                        exchange_sl_order_id: None,
                        slippage_bps,
                        emergency_closed_due_to_sl_failure: true,
                    });
                }
            }
        }

        Ok(ExecutionReport {
            fill,
            exchange_sl_order_id: None,
            slippage_bps,
            emergency_closed_due_to_sl_failure: false,
        })
    }

    /// Places P0 exchange-side `STOP_MARKET` with `reduce_only = true` & `MARK_PRICE` trigger.
    /// Retries once with a slight tick adjustment if rejected due to immediate trigger boundary.
    #[allow(clippy::too_many_arguments)]
    pub async fn install_or_recover_exchange_sl(
        &self,
        symbol: &Symbol,
        side: Side,
        quantity: Decimal,
        stop_price: Decimal,
        position_id: Option<Uuid>,
        spec: &ContractSpec,
        idempotency_base: &str,
    ) -> Result<String, DomainError> {
        let qty = spec.round_quantity(quantity);
        let base_sl = spec.round_price(stop_price);

        for attempt in 0..2u8 {
            let adjusted_sl = if attempt == 0 {
                base_sl
            } else {
                // On retry, shift slightly toward safer non-immediate trigger tick without widening Hard SL
                match side {
                    Side::Long => spec.round_price(base_sl + spec.tick_size),
                    Side::Short => spec.round_price((base_sl - spec.tick_size).max(spec.tick_size)),
                }
            };

            let key = format!("{idempotency_base}_a{attempt}");
            let sl_req = OrderRequest {
                client_order_id: Self::build_client_order_id("HSL", &key),
                idempotency_key: key,
                position_id,
                symbol: symbol.clone(),
                side: side.exit_order_side(),
                order_type: OrderType::StopMarket,
                quantity: qty,
                price: None,
                stop_price: Some(adjusted_sl),
                reduce_only: true, // Edge Case #18 INVARIANT: ALWAYS true on SL/exits!
                time_in_force: TimeInForce::Gtc,
                trigger_type: TriggerType::MarkPrice, // Edge Case #9: Mark Price protects against wick manipulation
            };

            self.store.reserve_order_idempotent(&sl_req)?;
            match self.exchange.place_order(&sl_req, PriorityLevel::P0).await {
                Ok(fill) => {
                    if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                    info!(
                        symbol = %symbol,
                        sl = %adjusted_sl,
                        qty = %qty,
                        order_id = %fill.exchange_order_id,
                        "P0 Exchange-side Hard SL installed"
                    );
                    return Ok(fill.client_order_id);
                }
                Err(DomainError::StopLossRejected(msg)) => {
                    warn!(attempt, symbol = %symbol, msg = %msg, "Exchange rejected Hard SL order");
                }
                Err(e) => return Err(e),
            }
        }

        Err(DomainError::StopLossRejected(format!(
            "Hard SL rejected by exchange after retries on {symbol}"
        )))
    }

    /// Executes a partial or full exit order.
    /// HARD INVARIANT (Edge Case #18): `reduce_only` is ALWAYS unconditionally `true`!
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_reduce_only_exit(
        &self,
        symbol: &Symbol,
        position_side: Side,
        close_qty: Decimal,
        position_id: Option<Uuid>,
        spec: &ContractSpec,
        idempotency_key: &str,
        priority: PriorityLevel,
    ) -> Result<OrderFill, DomainError> {
        let qty = spec.round_quantity(close_qty);
        if qty <= Decimal::ZERO {
            return Err(DomainError::Validation(
                "Exit quantity rounded to zero".into(),
            ));
        }

        let req = OrderRequest {
            client_order_id: Self::build_client_order_id("EXT", idempotency_key),
            idempotency_key: idempotency_key.to_string(),
            position_id,
            symbol: symbol.clone(),
            side: position_side.exit_order_side(),
            order_type: OrderType::Market,
            quantity: qty,
            price: None,
            stop_price: None,
            reduce_only: true, // STRICT INVARIANT: exit orders can NEVER flip into a new opposing position
            time_in_force: TimeInForce::Ioc,
            trigger_type: TriggerType::MarkPrice,
        };

        // Ensure idempotency before hitting exchange
        if let Err(e) = self.store.reserve_order_idempotent(&req) {
            self.metrics
                .duplicate_orders_blocked
                .fetch_add(1, Ordering::Relaxed);
            return Err(e);
        }
        self.metrics.orders_submitted.fetch_add(1, Ordering::Relaxed);

        let fill = self.exchange.place_order(&req, priority).await?;
        if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
        Ok(fill)
    }

    /// Smart Maker Limit (`GTX`, `reduce_only = true`) take-profit exit saving ~60% fees on calm TP fills:
    /// posts on Best Ask (closing Long) or Best Bid (closing Short) for up to `1200ms`, then cleanly cancels
    /// and falls back to `execute_reduce_only_exit` (Market IOC) for any unfilled remainder.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_smart_limit_tp_exit(
        &self,
        symbol: &Symbol,
        position_side: Side,
        close_qty: Decimal,
        position_id: Option<Uuid>,
        limit_price: Decimal,
        spec: &ContractSpec,
        idempotency_key: &str,
    ) -> Result<OrderFill, DomainError> {
        let qty = spec.round_quantity(close_qty);
        let px = spec.round_price(limit_price);
        if qty <= Decimal::ZERO || px <= Decimal::ZERO {
            return self
                .execute_reduce_only_exit(
                    symbol,
                    position_side,
                    close_qty,
                    position_id,
                    spec,
                    idempotency_key,
                    PriorityLevel::P1,
                )
                .await;
        }
        let lim_key = format!("{idempotency_key}_tp_gtx");
        let req = OrderRequest {
            client_order_id: Self::build_client_order_id("LTP", &lim_key),
            idempotency_key: lim_key,
            position_id,
            symbol: symbol.clone(),
            side: position_side.exit_order_side(),
            order_type: OrderType::Limit,
            quantity: qty,
            price: Some(px),
            stop_price: None,
            reduce_only: true,
            time_in_force: TimeInForce::Gtx,
            trigger_type: TriggerType::MarkPrice,
        };
        if self.store.reserve_order_idempotent(&req).is_ok() {
            self.metrics.orders_submitted.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut fill) = self.exchange.place_order(&req, PriorityLevel::P1).await {
                if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                if fill.filled_qty >= qty {
                    return Ok(fill);
                }
                if fill.status == OrderStatus::New {
                    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                    let _ = self
                        .exchange
                        .cancel_order(symbol, &req.client_order_id, PriorityLevel::P1)
                        .await;
                    // Re-check recent fills in case maker order filled during the 1.2s window
                    if let Ok(fills) = self
                        .exchange
                        .fetch_recent_symbol_fills(symbol, chrono::Utc::now().timestamp_millis() - 5_000)
                        .await
                    {
                        let matched_qty: Decimal = fills
                            .iter()
                            .filter(|f| f.side == req.side)
                            .map(|f| f.filled_qty)
                            .sum();
                        if matched_qty >= qty {
                            fill.filled_qty = qty;
                            fill.status = OrderStatus::Filled;
                            if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                            return Ok(fill);
                        }
                    }
                }
                let rem = spec.round_quantity((qty - fill.filled_qty).max(Decimal::ZERO));
                if rem <= Decimal::ZERO {
                    return Ok(fill);
                }
                // Fallback remaining qty to guaranteed reduce-only Market IOC
                return self
                    .execute_reduce_only_exit(
                        symbol,
                        position_side,
                        rem,
                        position_id,
                        spec,
                        &format!("{idempotency_key}_tp_fb"),
                        PriorityLevel::P1,
                    )
                    .await;
            }
        }
        self.execute_reduce_only_exit(
            symbol,
            position_side,
            close_qty,
            position_id,
            spec,
            &format!("{idempotency_key}_tp_mkt"),
            PriorityLevel::P1,
        )
        .await
    }

    /// Replaces exchange-side SL safely when trailing stop tightens or after partial TP close.
    pub async fn replace_protective_sl(
        &self,
        pos: &mut Position,
        spec: &ContractSpec,
        new_sl_price: Decimal,
        new_qty: Decimal,
        reason_tag: &str,
    ) -> Result<(), DomainError> {
        // Double-check Hard SL non-widening invariant before touching exchange orders
        let widens = match pos.side {
            Side::Long => new_sl_price < pos.hard_sl,
            Side::Short => new_sl_price > pos.hard_sl,
        };
        if widens {
            return Err(DomainError::HardSlViolation(format!(
                "Refused to widen exchange SL to {new_sl_price} past Hard SL {}",
                pos.hard_sl
            )));
        }

        let old_sl_id = pos.exchange_sl_order_id.clone();
        let key = format!("rep_{}_{}_{}", pos.position_id.simple(), reason_tag, Uuid::new_v4().simple());
        // Install NEW SL first before cancelling old SL so position is NEVER left unprotected!
        let new_sl_id = self
            .install_or_recover_exchange_sl(
                &pos.symbol,
                pos.side,
                new_qty,
                new_sl_price,
                Some(pos.position_id),
                spec,
                &key,
            )
            .await?;

        if let Some(old_id) = old_sl_id {
            let _ = self
                .exchange
                .cancel_order(&pos.symbol, &old_id, PriorityLevel::P1)
                .await;
        }
        pos.exchange_sl_order_id = Some(new_sl_id);
        pos.active_sl = new_sl_price;
        if let Err(e) = self.store.upsert_position(pos) {
            error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed");
        }
        Ok(())
    }

    /// Computes expected exchange-side TP1 quantity respecting `tp_plan.tp1_close_pct`
    /// (100% of remaining quantity for Nano `SingleStage100` plans).
    pub fn expected_tp1_qty(pos: &Position, spec: &ContractSpec) -> Decimal {
        let pct = pos.tp_plan.tp1_close_pct.clamp(Decimal::ZERO, Decimal::new(100, 0));
        if pct >= Decimal::new(100, 0) {
            return spec.round_quantity(pos.remaining_quantity);
        }
        let q = spec.round_quantity(pos.remaining_quantity * pct / Decimal::new(100, 0));
        if q <= Decimal::ZERO || q > pos.remaining_quantity {
            spec.round_quantity(pos.remaining_quantity)
        } else {
            q
        }
    }

    /// Installs (or replaces) a verified exchange-side `TP1_` reduce-only `TAKE_PROFIT_MARKET`
    /// order (`MARK_PRICE` trigger) AND verifies resting status via `fetch_open_orders` (Task A1/A2).
    /// - On failure or missing verification: logs `error!`, increments `tp1_verification_failures`,
    ///   marks `pos.tp_unprotected = true`, sets `pos.tp1_exchange_status = Some("unprotected")`,
    ///   persists state, and returns `Ok(false)` (never drops Hard SL!).
    pub async fn install_or_replace_exchange_tp1(
        &self,
        pos: &mut Position,
        spec: &ContractSpec,
        reason_tag: &str,
    ) -> Result<bool, DomainError> {
        let qty = Self::expected_tp1_qty(pos, spec);
        let tp1_px = spec.round_price(pos.tp_plan.tp1_price);
        if qty <= Decimal::ZERO || tp1_px <= Decimal::ZERO || pos.tp1_hit {
            return Ok(false);
        }

        let old_tp1_id = pos.exchange_tp1_order_id.clone();
        let key = format!(
            "tp1_{}_{}_{}",
            pos.position_id.simple(),
            reason_tag,
            Uuid::new_v4().simple()
        );
        let cid = Self::build_client_order_id("TP1", &key);
        let req = OrderRequest {
            client_order_id: cid.clone(),
            idempotency_key: key,
            position_id: Some(pos.position_id),
            symbol: pos.symbol.clone(),
            side: pos.side.exit_order_side(),
            order_type: OrderType::TakeProfitMarket,
            quantity: qty,
            price: None,
            stop_price: Some(tp1_px),
            reduce_only: true, // HARD INVARIANT: TP1 can NEVER open an opposite position
            time_in_force: TimeInForce::Gtc,
            trigger_type: TriggerType::MarkPrice,
        };

        if let Err(e) = self.store.reserve_order_idempotent(&req) {
            warn!(symbol = %pos.symbol, error = %e, "Skipped duplicate TP1 order reservation");
            return Ok(pos.exchange_tp1_order_id.is_some() && !pos.tp_unprotected);
        }

        let place_res = self.exchange.place_order(&req, PriorityLevel::P1).await;
        match place_res {
            Ok(fill) => {
                if let Err(e) = self.store.record_order_fill(&fill) {
                    error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed for TP1");
                }
                // Explicitly verify THIS exact TP1 order is resting via open algo orders query
                // (never match a stale/old TP1_ order and mistakenly cancel it afterwards!).
                let verified_resting = match self.exchange.fetch_open_orders(Some(&pos.symbol)).await {
                    Ok(open) => open.iter().any(|o| {
                        let cid_ok = o.client_order_id == fill.client_order_id;
                        let qty_ok = (o.requested_qty - qty).abs() <= spec.lot_size;
                        let px_ok = o.avg_price <= Decimal::ZERO
                            || (o.avg_price - tp1_px).abs() <= spec.tick_size;
                        cid_ok && qty_ok && px_ok
                    }),
                    Err(e) => {
                        warn!(symbol = %pos.symbol, error = %e, "Failed verifying TP1 resting order via fetch_open_orders");
                        false
                    }
                };
                if verified_resting {
                    if let Some(old_id) = old_tp1_id {
                        if old_id != fill.client_order_id {
                            let _ = self
                                .exchange
                                .cancel_order(&pos.symbol, &old_id, PriorityLevel::P1)
                                .await;
                        }
                    }
                    pos.exchange_tp1_order_id = Some(fill.client_order_id.clone());
                    pos.tp_unprotected = false;
                    pos.tp1_exchange_status = Some("resting".into());
                    if let Err(e) = self.store.upsert_position(pos) {
                        error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed for TP1");
                    }
                    info!(
                        symbol = %pos.symbol,
                        tp1 = %tp1_px,
                        qty = %qty,
                        order_id = %fill.client_order_id,
                        "P1 Exchange-side TP1 verified RESTING on Binance"
                    );
                    Ok(true)
                } else {
                    self.metrics
                        .tp1_verification_failures
                        .fetch_add(1, Ordering::Relaxed);
                    pos.tp_unprotected = true;
                    pos.tp1_exchange_status = Some("unprotected".into());
                    if let Err(e) = self.store.upsert_position(pos) {
                        error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed for tp_unprotected");
                    }
                    error!(
                        symbol = %pos.symbol,
                        tp1 = %tp1_px,
                        qty = %qty,
                        cid = %fill.client_order_id,
                        "ALARM: TP1 order submitted but NOT verified resting in open algo orders! Marked tp_unprotected=true"
                    );
                    Ok(false)
                }
            }
            Err(e) => {
                self.metrics
                    .tp1_verification_failures
                    .fetch_add(1, Ordering::Relaxed);
                pos.tp_unprotected = true;
                pos.tp1_exchange_status = Some("failed".into());
                if let Err(pe) = self.store.upsert_position(pos) {
                    error!(symbol = %pos.symbol, error = %pe, "SQLite upsert_position failed for TP1 failure");
                }
                error!(
                    symbol = %pos.symbol,
                    tp1 = %tp1_px,
                    qty = %qty,
                    error = %e,
                    "ALARM: Exchange rejected/failed TP1 placement! Marked tp_unprotected=true (Hard SL remains resting)"
                );
                Ok(false)
            }
        }
    }

    /// Installs or resizes a P1 exchange-side Windfall Ceiling (`TAKE_PROFIT_MARKET`, `reduce_only = true`,
    /// `MARK_PRICE` trigger) at `pos.windfall_ceiling_price()` (max(TP3, 4.5R)).
    /// Captures ultra-fast (<500ms) parabolic flash wicks directly on Binance Futures servers!
    /// Non-fatal on rejection (unlike P0 Hard SL): logs warning without closing a healthy position.
    pub async fn install_or_replace_windfall_tp_ceiling(
        &self,
        pos: &mut Position,
        spec: &ContractSpec,
        reason_tag: &str,
    ) -> Result<Option<String>, DomainError> {
        let qty = spec.round_quantity(pos.remaining_quantity);
        let ceiling_px = spec.round_price(pos.windfall_ceiling_price());
        if qty <= Decimal::ZERO || ceiling_px <= Decimal::ZERO {
            return Ok(None);
        }

        let old_wtp_id = pos.exchange_tp_ceiling_order_id.clone();
        let key = format!(
            "wtp_{}_{}_{}",
            pos.position_id.simple(),
            reason_tag,
            Uuid::new_v4().simple()
        );
        let req = OrderRequest {
            client_order_id: Self::build_client_order_id("WTP", &key),
            idempotency_key: key,
            position_id: Some(pos.position_id),
            symbol: pos.symbol.clone(),
            side: pos.side.exit_order_side(),
            order_type: OrderType::TakeProfitMarket,
            quantity: qty,
            price: None,
            stop_price: Some(ceiling_px),
            reduce_only: true, // HARD INVARIANT: windfall ceiling can NEVER open an opposite position
            time_in_force: TimeInForce::Gtc,
            trigger_type: TriggerType::MarkPrice,
        };

        if let Err(e) = self.store.reserve_order_idempotent(&req) {
            warn!(symbol = %pos.symbol, error = %e, "Skipped duplicate WTP windfall ceiling reservation");
            return Ok(pos.exchange_tp_ceiling_order_id.clone());
        }

        match self.exchange.place_order(&req, PriorityLevel::P1).await {
            Ok(fill) => {
                if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
        }
                if let Some(old_id) = old_wtp_id {
                    let _ = self
                        .exchange
                        .cancel_order(&pos.symbol, &old_id, PriorityLevel::P1)
                        .await;
                }
                pos.exchange_tp_ceiling_order_id = Some(fill.client_order_id.clone());
                if let Err(e) = self.store.upsert_position(pos) {
            error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed");
        }
                info!(
                    symbol = %pos.symbol,
                    ceiling = %ceiling_px,
                    qty = %qty,
                    order_id = %fill.client_order_id,
                    "P1 Exchange-side Windfall TP Ceiling installed"
                );
                Ok(Some(fill.client_order_id))
            }
            Err(e) => {
                warn!(
                    symbol = %pos.symbol,
                    ceiling = %ceiling_px,
                    error = %e,
                    "Non-fatal: exchange declined Windfall TP Ceiling (P0 Hard SL & Fast-Path Guardian remain active)"
                );
                Ok(pos.exchange_tp_ceiling_order_id.clone())
            }
        }
    }

    /// Helper enforcing reduce_only invariant check for property-based testing.
    pub fn build_exit_order_request(
        symbol: Symbol,
        position_side: Side,
        qty: Decimal,
        idempotency_key: String,
    ) -> OrderRequest {
        OrderRequest {
            client_order_id: Self::build_client_order_id("EXT", &idempotency_key),
            idempotency_key,
            position_id: None,
            symbol,
            side: position_side.exit_order_side(),
            order_type: OrderType::Market,
            quantity: qty,
            price: None,
            stop_price: None,
            reduce_only: true,
            time_in_force: TimeInForce::Ioc,
            trigger_type: TriggerType::MarkPrice,
        }
    }
}

#[allow(dead_code)]
fn _keep_order_types(_: (OrderSide, OrderStatus)) {}
