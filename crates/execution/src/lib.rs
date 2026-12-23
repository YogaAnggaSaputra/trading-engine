pub mod protection;
pub use protection::*;
use domain::{
    ContractSpec, ContractStatus, DomainError, OrderFill, OrderRequest, OrderSide, OrderStatus,
    OrderType, Position, PriorityLevel, ProtectionSection, Side, Symbol, TimeInForce, TriggerType,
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
    /// Verified-resting Hard SL exchange/algo ids (None if not verified).
    #[serde(default)]
    pub exchange_sl_algo_id: Option<String>,
    /// "sl_verified" | "unprotected" | "emergency_closed" | "no_fill"
    #[serde(default)]
    pub protection_status: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedProtection {
    pub client_order_id: String,
    pub exchange_order_id: String,
    pub exchange_algo_id: Option<String>,
    pub trigger_price: Decimal,
    pub quantity: Decimal,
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
    protection: ProtectionSection,
}

impl ExecutionEngine {
    pub fn new(
        exchange: Arc<dyn ExchangeAdapter>,
        store: SqliteStore,
        metrics: Arc<InternalMetrics>,
        max_network_latency_ms: u64,
        use_exchange_side_hard_sl: bool,
    ) -> Self {
        Self::new_with_protection(exchange, store, metrics, max_network_latency_ms,
            use_exchange_side_hard_sl, ProtectionSection::default())
    }

    pub fn new_with_protection(
        exchange: Arc<dyn ExchangeAdapter>,
        store: SqliteStore,
        metrics: Arc<InternalMetrics>,
        max_network_latency_ms: u64,
        use_exchange_side_hard_sl: bool,
        protection: ProtectionSection,
    ) -> Self {
        Self { exchange, store, metrics, max_network_latency_ms, use_exchange_side_hard_sl, protection }
    }

    /// Generates an idempotent, collision-resistant Binance-compliant clientOrderId (<= 36 chars).
    /// Uses SHA-256 prefix so long idempotency keys (e.g. UUID + attempt suffix) NEVER collide on truncation!
    pub fn build_client_order_id(prefix: &str, idempotency_key: &str) -> String {
        deterministic_client_id(prefix, idempotency_key, 0)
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
                    self.metrics.min_notional_rejects.fetch_add(1, Ordering::Relaxed);
                }
                let class = classify_error(&e);
                self.record_reservation_outcome(&entry_req, match ReservationState::for_error(class) {
                    ReservationState::Failed => OrderStatus::Rejected,
                    _ => OrderStatus::Unknown,
                });
                // Ambiguous outcome: query by clientOrderId before giving
                // up / any fallback — the entry may have landed.
                if matches!(class, ErrorClass::Ambiguous | ErrorClass::Transient | ErrorClass::StateConflict) {
                    if let Ok(Some(found)) = self.exchange
                        .fetch_order_by_client_id(symbol, &entry_req.client_order_id).await {
                        if found.filled_qty > Decimal::ZERO {
                            warn!(symbol = %symbol, cid = %entry_req.client_order_id,
                                "entry landed despite submit error; adopting queried fill");
                            found
                        } else if found.status.is_resting() {
                            // Resting GTX: cancel+verify before declaring no-fill.
                            match self.cancel_and_verify_absent(symbol, &entry_req.client_order_id, PriorityLevel::P1).await {
                                Ok(true) => return Err(e),
                                _ => return Err(DomainError::Exchange(format!(
                                    "entry {} resting after ambiguous error and cancel unverified; NOT resubmitting", entry_req.client_order_id))),
                            }
                        } else {
                            return Err(e);
                        }
                    } else {
                        return Err(e);
                    }
                } else {
                    return Err(e);
                }
            }
        };

        // Post-Only Maker (GTX) Live Execution Handling with 1x Fast Top-of-Book Re-quote:
        // On live Binance Futures, GTX either rests (`OrderStatus::New`, filled=0) or expires immediately
        // if price crossed by 1 tick. Wait 1200ms; if still 0 filled, perform 1 fast re-quote at fresh
        // Best Bid (Long) / Best Ask (Short) for another 1200ms (~2.4s total bounded maker window) to maximize
        // 2 bps Maker fill rate (saving 60% fees on Nano/Micro accounts!), then fallback cleanly to Market IOC
        // so valid signals NEVER vanish!
        let mut actual_filled = spec.round_quantity(fill.filled_qty);
        // GTX partial fill: cancel resting remainder immediately so it
        // cannot fill later beyond the SL quantity, then re-read qty.
        if prefer_limit && actual_filled > Decimal::ZERO && actual_filled < qty
            && fill.status.is_resting() {
            match self.cancel_and_verify_absent(symbol, &entry_req.client_order_id, PriorityLevel::P1).await {
                Ok(true) => {
                    if let Ok(Some(found)) = self.exchange
                        .fetch_order_by_client_id(symbol, &entry_req.client_order_id).await {
                        if found.filled_qty > Decimal::ZERO {
                            actual_filled = spec.round_quantity(found.filled_qty);
                            fill.filled_qty = actual_filled;
                            if found.avg_price > Decimal::ZERO { fill.avg_price = found.avg_price; }
                        }
                    }
                    fill.status = OrderStatus::PartiallyFilled;
                }
                _ => {
                    error!(symbol = %symbol, cid = %entry_req.client_order_id,
                        "GTX partial remainder cancel UNVERIFIED; SL sized to filled qty, reconciliation must clean resting entry");
                }
            }
        }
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
                    match self.cancel_and_verify_absent(symbol, &entry_req.client_order_id, PriorityLevel::P1).await {
                        Ok(true) => {}
                        Ok(false) | Err(_) => {
                            return Err(DomainError::Exchange(format!(
                                "GTX entry {} cancel unverified; refusing requote/fallback (double-fill risk)",
                                entry_req.client_order_id)));
                        }
                    }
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
                                    match self.cancel_and_verify_absent(symbol, &rq_req.client_order_id, PriorityLevel::P1).await {
                                        Ok(true) => {}
                                        _ => return Err(DomainError::Exchange(format!(
                                            "GTX requote {} cancel unverified; refusing market fallback",
                                            rq_req.client_order_id))),
                                    }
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
                exchange_sl_algo_id: None,
                protection_status: "no_fill".into(),
            });
        }

        // P0 Protection: Install exchange-side Hard SL immediately after entry fill!
        if self.use_exchange_side_hard_sl {
            match self
                .install_exchange_sl_verified(
                    symbol, side, actual_filled, sl_px, sl_px, None, spec,
                    &format!("{idempotency_key}_sl"),
                )
                .await
            {
                Ok(verified) => {
                    return Ok(ExecutionReport {
                        fill,
                        exchange_sl_order_id: Some(verified.client_order_id),
                        slippage_bps,
                        emergency_closed_due_to_sl_failure: false,
                        exchange_sl_algo_id: verified.exchange_algo_id,
                        protection_status: "sl_verified".into(),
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
                    // Bounded retry + verify flat + cancel TP/WTP.
                    // Err propagates: caller must register/alert the
                    // unprotected position, never assume closed.
                    self.emergency_close_verified(
                        symbol, side, actual_filled, spec,
                        &format!("{idempotency_key}_emg_sl_close"),
                    ).await?;
                    return Ok(ExecutionReport {
                        fill,
                        exchange_sl_order_id: None,
                        slippage_bps,
                        emergency_closed_due_to_sl_failure: true,
                        exchange_sl_algo_id: None,
                        protection_status: "emergency_closed".into(),
                    });
                }
            }
        }

        // use_exchange_side_hard_sl=false: paper/internal only (live is
        // rejected by config validation). Report honestly unprotected.
        Ok(ExecutionReport {
            fill,
            exchange_sl_order_id: None,
            slippage_bps,
            emergency_closed_due_to_sl_failure: false,
            exchange_sl_algo_id: None,
            protection_status: "unprotected_internal_only".into(),
        })
    }

    /// Places P0 Hard SL (STOP_MARKET reduce-only MARK_PRICE, HSL_) and
    /// VERIFIES it rests. Baseline = stop_price (never widened).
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
        Ok(self.install_protective_verified(
            ProtectiveRole::HardSl, symbol, side, quantity, stop_price,
            Some(spec.round_price(stop_price)), position_id, spec,
            idempotency_base, PriorityLevel::P0).await?.client_order_id)
    }

    /// Like above, with hard baseline separate from (tightened) trigger.
    #[allow(clippy::too_many_arguments)]
    pub async fn install_exchange_sl_verified(
        &self,
        symbol: &Symbol,
        side: Side,
        quantity: Decimal,
        trigger_price: Decimal,
        hard_sl_baseline: Decimal,
        position_id: Option<Uuid>,
        spec: &ContractSpec,
        idempotency_base: &str,
    ) -> Result<VerifiedProtection, DomainError> {
        self.install_protective_verified(
            ProtectiveRole::HardSl, symbol, side, quantity, trigger_price,
            Some(hard_sl_baseline), position_id, spec,
            idempotency_base, PriorityLevel::P0).await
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

        match self.exchange.place_order(&req, priority).await {
            Ok(fill) => {
                if let Err(e) = self.store.record_order_fill(&fill) {
                    error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
                }
                Ok(fill)
            }
            Err(e) => {
                let class = classify_error(&e);
                self.record_reservation_outcome(&req, match ReservationState::for_error(class) {
                    ReservationState::Failed => OrderStatus::Rejected,
                    _ => OrderStatus::Unknown,
                });
                if matches!(class, ErrorClass::Ambiguous | ErrorClass::Transient) {
                    if let Ok(Some(found)) = self.exchange
                        .fetch_order_by_client_id(symbol, &req.client_order_id).await {
                        if found.filled_qty > Decimal::ZERO { return Ok(found); }
                    }
                }
                Err(e)
            }
        }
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
                if fill.status.is_resting() {
                    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                    match self.cancel_and_verify_absent(symbol, &req.client_order_id, PriorityLevel::P1).await {
                        Ok(true) => {}
                        _ => {
                            // Remainder may still fill: do NOT market-fallback
                            // (double-close risk). Return what filled.
                            error!(symbol = %symbol, cid = %req.client_order_id,
                                "smart TP GTX cancel unverified; refusing market fallback");
                            return Ok(fill);
                        }
                    }
                    // Exact client-id query for executed qty (never match
                    // recent fills by side — an SL fill is not a TP fill).
                    if let Ok(Some(found)) = self.exchange
                        .fetch_order_by_client_id(symbol, &req.client_order_id).await {
                        if found.filled_qty > fill.filled_qty {
                            fill.filled_qty = found.filled_qty.min(qty);
                            if found.avg_price > Decimal::ZERO { fill.avg_price = found.avg_price; }
                            fill.status = if fill.filled_qty >= qty {
                                OrderStatus::Filled
                            } else { OrderStatus::PartiallyFilled };
                            if let Err(e) = self.store.record_order_fill(&fill) {
                                error!(symbol = %fill.symbol, cid = %fill.client_order_id, error = %e, "SQLite record_order_fill failed");
                            }
                            if fill.filled_qty >= qty { return Ok(fill); }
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
        let key = deterministic_idempotency_key(&["replace_sl", &pos.position_id.to_string(), reason_tag, &new_sl_price.normalize().to_string(), &new_qty.normalize().to_string()]);
        // Install NEW SL first before cancelling old SL so position is NEVER left unprotected!
        // New SL verified resting FIRST; only then cancel old.
        // Failure here = KeepOldAndAlert semantics: caller must match on
        // Err (old SL untouched, active_sl NOT advanced).
        let verified = self.install_exchange_sl_verified(
            &pos.symbol, pos.side, new_qty, new_sl_price, pos.hard_sl,
            Some(pos.position_id), spec, &key).await
            .map_err(|e| {
                error!(symbol = %pos.symbol, error = %e,
                    "replace_protective_sl failed; OLD SL kept, active_sl unchanged (KeepOldAndAlert)");
                e
            })?;
        pos.exchange_sl_order_id = Some(verified.client_order_id.clone());
        pos.active_sl = new_sl_price;
        if let Err(e) = self.store.upsert_position(pos) {
            error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed");
        }
        if let Some(old_id) = old_sl_id {
            if old_id != verified.client_order_id {
                match self.cancel_and_verify_absent(&pos.symbol, &old_id, PriorityLevel::P1).await {
                    Ok(true) => {}
                    Ok(false) => {
                        error!(symbol = %pos.symbol, old = %old_id, "old SL still resting after cancel; duplicate SL, reconciliation must clean");
                        return Err(DomainError::Exchange(format!("old SL {old_id} still resting after replace")));
                    }
                    Err(e) => {
                        error!(symbol = %pos.symbol, old = %old_id, error = %e, "old SL cancel failed after replace");
                        return Err(e);
                    }
                }
            }
        }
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

    /// Installs TP1_ TAKE_PROFIT_MARKET and verifies resting.
    /// Failure = HoldWithAlert (Hard SL untouched, tp_unprotected=true,
    /// Ok(false)); never emergency-close for TP alone.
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
        let key = deterministic_idempotency_key(&["tp1", &pos.position_id.to_string(), reason_tag,
            &qty.normalize().to_string(), &tp1_px.normalize().to_string()]);
        match self.install_protective_verified(
            ProtectiveRole::Tp1, &pos.symbol, pos.side, qty, tp1_px, None,
            Some(pos.position_id), spec, &key, PriorityLevel::P1).await {
            Ok(verified) => {
                if let Some(old_id) = old_tp1_id {
                    if old_id != verified.client_order_id {
                        if let Err(e) = self.cancel_and_verify_absent(&pos.symbol, &old_id, PriorityLevel::P1).await {
                            warn!(symbol = %pos.symbol, old = %old_id, error = %e, "old TP1 cancel failed; reconciliation will clean duplicate");
                        }
                    }
                }
                pos.exchange_tp1_order_id = Some(verified.client_order_id);
                pos.tp_unprotected = false;
                pos.tp1_exchange_status = Some("resting".into());
                if let Err(e) = self.store.upsert_position(pos) {
                    error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed for TP1");
                }
                Ok(true)
            }
            Err(e) => {
                self.metrics.tp1_verification_failures.fetch_add(1, Ordering::Relaxed);
                pos.tp_unprotected = true;
                pos.tp1_exchange_status = Some("unprotected".into());
                if let Err(pe) = self.store.upsert_position(pos) {
                    error!(symbol = %pos.symbol, error = %pe, "SQLite upsert_position failed for TP1 failure");
                }
                error!(symbol = %pos.symbol, tp1 = %tp1_px, qty = %qty, error = %e,
                    "ALARM HoldWithAlert: TP1 not verified resting; Hard SL remains, reconciliation will restore");
                Ok(false)
            }
        }
    }

    /// Installs WTP_ windfall ceiling and VERIFIES resting. P1 non-fatal:
    /// failure = alert + Ok(None) (or verified old id), never emergency
    /// close, never claim an unverified old order is protection.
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
        let key = deterministic_idempotency_key(&["wtp", &pos.position_id.to_string(), reason_tag,
            &qty.normalize().to_string(), &ceiling_px.normalize().to_string()]);
        match self.install_protective_verified(
            ProtectiveRole::WindfallCeiling, &pos.symbol, pos.side, qty, ceiling_px, None,
            Some(pos.position_id), spec, &key, PriorityLevel::P1).await {
            Ok(verified) => {
                if let Some(old_id) = old_wtp_id {
                    if old_id != verified.client_order_id {
                        if let Err(e) = self.cancel_and_verify_absent(&pos.symbol, &old_id, PriorityLevel::P1).await {
                            warn!(symbol = %pos.symbol, old = %old_id, error = %e, "old WTP cancel failed; reconciliation will clean");
                        }
                    }
                }
                pos.exchange_tp_ceiling_order_id = Some(verified.client_order_id.clone());
                if let Err(e) = self.store.upsert_position(pos) {
                    error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed");
                }
                Ok(Some(verified.client_order_id))
            }
            Err(e) => {
                warn!(symbol = %pos.symbol, ceiling = %ceiling_px, error = %e,
                    "ALARM HoldWithAlert: WTP not verified resting (P1 non-fatal, Hard SL remains)");
                // Keep old id ONLY if it still verifies resting.
                if let Some(old_id) = old_wtp_id {
                    let intent = ProtectiveIntent { role: ProtectiveRole::WindfallCeiling,
                        client_order_id: old_id.clone(), symbol: pos.symbol.clone(),
                        side: pos.side.exit_order_side(), quantity: qty, trigger_price: ceiling_px };
                    if self.verify_intent_resting(&intent, spec).await.is_verified() {
                        return Ok(Some(old_id));
                    }
                    pos.exchange_tp_ceiling_order_id = None;
                    if let Err(pe) = self.store.upsert_position(pos) {
                        error!(symbol = %pos.symbol, error = %pe, "SQLite upsert_position failed clearing WTP");
                    }
                }
                Ok(None)
            }
        }
    }

    fn record_reservation_outcome(&self, req: &OrderRequest, status: OrderStatus) {
        // Transition reservation NEW -> FAILED/UNKNOWN/etc on failure so a
        // same-intent retry is resumable instead of permanently blocked.
        let fill = OrderFill {
            client_order_id: req.client_order_id.clone(),
            symbol: req.symbol.clone(),
            side: req.side,
            requested_qty: req.quantity,
            status,
            order_type: Some(req.order_type),
            reduce_only: Some(req.reduce_only),
            trigger_price: req.stop_price,
            ..Default::default()
        };
        if let Err(e) = self.store.record_order_fill(&fill) {
            error!(symbol = %req.symbol, cid = %req.client_order_id, error = %e, "record reservation outcome failed");
        }
    }

    async fn verify_intent_resting(&self, intent: &ProtectiveIntent, spec: &ContractSpec) -> Verification {
        // Bounded query retries: order may lag visibility after acceptance.
        let attempts = self.protection.verify_max_attempts.max(1);
        let mut last = Verification::NotFound;
        for attempt in 0..attempts {
            match self.exchange.fetch_open_orders(Some(&intent.symbol)).await {
                Ok(orders) => {
                    last = verify_resting(intent, &orders, spec.lot_size, spec.tick_size);
                    if last.is_verified() { return last; }
                    if matches!(last, Verification::Mismatch { .. }) { return last; }
                }
                Err(e) => {
                    warn!(symbol = %intent.symbol, cid = %intent.client_order_id, error = %e, "verify fetch_open_orders failed");
                    last = Verification::Mismatch { reasons: vec![format!("fetch_open_orders failed: {e}")] };
                }
            }
            if attempt + 1 < attempts {
                tokio::time::sleep(std::time::Duration::from_millis(
                    self.protection.backoff_for_retry(attempt + 1))).await;
            }
        }
        last
    }

    /// Install a protective conditional order and VERIFY it rests
    /// (exact cid/symbol/side/type/reduce-only/qty<=1lot/trigger<=1tick).
    /// Bounded retries with classification; ambiguity resolved by query
    /// before any resubmit; generation increments only after proven
    /// absent/terminal. Acceptance alone never returns Ok.
    #[allow(clippy::too_many_arguments)]
    pub async fn install_protective_verified(
        &self,
        role: ProtectiveRole,
        symbol: &Symbol,
        position_side: Side,
        quantity: Decimal,
        trigger_price: Decimal,
        hard_sl_baseline: Option<Decimal>,
        position_id: Option<Uuid>,
        spec: &ContractSpec,
        idempotency_base: &str,
        priority: PriorityLevel,
    ) -> Result<VerifiedProtection, DomainError> {
        let qty = spec.round_quantity(quantity);
        let base_trigger = spec.round_price(trigger_price);
        if qty <= Decimal::ZERO || base_trigger <= Decimal::ZERO {
            return Err(DomainError::Validation(format!("protective qty/trigger invalid: {qty}@{base_trigger}")));
        }
        let max_attempts = self.protection.verify_max_attempts.max(1);
        let mut generation: u32 = 0;
        let mut trigger = base_trigger;
        let mut last_err: Option<DomainError> = None;
        for attempt in 0..max_attempts {
            let key = format!("{idempotency_base}_a{generation}");
            let cid = deterministic_client_id(role.prefix(), &key, 0);
            let intent = ProtectiveIntent {
                role, client_order_id: cid.clone(), symbol: symbol.clone(),
                side: position_side.exit_order_side(), quantity: qty, trigger_price: trigger,
            };
            let req = OrderRequest {
                client_order_id: cid.clone(),
                idempotency_key: key,
                position_id,
                symbol: symbol.clone(),
                side: position_side.exit_order_side(),
                order_type: role.order_type(),
                quantity: qty,
                price: None,
                stop_price: Some(trigger),
                reduce_only: true,
                time_in_force: TimeInForce::Gtc,
                trigger_type: TriggerType::MarkPrice,
            };
            // Reserve BEFORE network (existing SQLite idempotency).
            if let Err(e) = self.store.reserve_order_idempotent(&req) {
                // Duplicate deterministic intent: maybe already resting.
                match self.verify_intent_resting(&intent, spec).await {
                    Verification::VerifiedResting { exchange_order_id, exchange_algo_id } => {
                        return Ok(VerifiedProtection { client_order_id: cid, exchange_order_id, exchange_algo_id, trigger_price: trigger, quantity: qty });
                    }
                    _ => {
                        // Proven not resting (or mismatch): next generation.
                        generation += 1;
                        last_err = Some(e);
                        continue;
                    }
                }
            }
            self.metrics.orders_submitted.fetch_add(1, Ordering::Relaxed);
            match self.exchange.place_order(&req, priority).await {
                Ok(mut fill) => {
                    if fill.client_order_id.is_empty() { fill.client_order_id = cid.clone(); }
                    if let Err(e) = self.store.record_order_fill(&fill) {
                        error!(symbol = %symbol, cid = %cid, error = %e, "record_order_fill failed");
                    }
                    match self.verify_intent_resting(&intent, spec).await {
                        Verification::VerifiedResting { exchange_order_id, exchange_algo_id } => {
                            info!(symbol = %symbol, role = ?role, trigger = %trigger, qty = %qty, cid = %cid,
                                "protective order VERIFIED RESTING");
                            return Ok(VerifiedProtection { client_order_id: cid, exchange_order_id, exchange_algo_id, trigger_price: trigger, quantity: qty });
                        }
                        Verification::NotFound => {
                            // Accepted but not resting: could have triggered
                            // instantly or vanished. Query terminal state.
                            match self.exchange.fetch_order_by_client_id(symbol, &cid).await {
                                Ok(Some(o)) if o.status == OrderStatus::Filled => {
                                    return Err(DomainError::Exchange(format!(
                                        "PROTECTIVE_ORDER_FILLED_IMMEDIATELY {cid} status={:?}", o.status)));
                                }
                                Ok(_) => {
                                    self.record_reservation_outcome(&req, OrderStatus::Unknown);
                                    generation += 1;
                                    last_err = Some(DomainError::Exchange(format!(
                                        "protective order {cid} accepted but NOT verified resting")));
                                }
                                Err(e) => { last_err = Some(e); }
                            }
                        }
                        Verification::Mismatch { reasons } => {
                            error!(symbol = %symbol, cid = %cid, reasons = ?reasons, "protective order resting MISMATCH");
                            return Err(DomainError::Exchange(format!(
                                "protective order {cid} mismatch: {}", reasons.join("; "))));
                        }
                    }
                }
                Err(e) => {
                    let class = classify_error(&e);
                    warn!(symbol = %symbol, attempt, class = ?class, error = %e, "protective place failed");
                    self.record_reservation_outcome(&req, match ReservationState::for_error(class) {
                        ReservationState::Failed => OrderStatus::Rejected,
                        _ => OrderStatus::Unknown,
                    });
                    match class {
                        ErrorClass::Permanent => return Err(e),
                        ErrorClass::ImmediateTrigger => {
                            // One tick toward entry (tightening), never widen
                            // past hard baseline; only one such shift.
                            let baseline = hard_sl_baseline.unwrap_or(base_trigger);
                            match sl_retry_trigger(position_side, trigger, baseline, spec.tick_size) {
                                Some(next) if attempt + 1 < max_attempts => {
                                    trigger = spec.round_price(next);
                                    generation += 1;
                                    last_err = Some(e);
                                }
                                _ => return Err(DomainError::StopLossRejected(format!(
                                    "protective trigger rejected (-2021) and no in-baseline retry: {e}"))),
                            }
                        }
                        ErrorClass::Ambiguous | ErrorClass::Transient | ErrorClass::RateLimited | ErrorClass::StateConflict => {
                            if let DomainError::RateLimited { retry_after_ms } = &e {
                                tokio::time::sleep(std::time::Duration::from_millis((*retry_after_ms).min(5_000))).await;
                            } else {
                                tokio::time::sleep(std::time::Duration::from_millis(
                                    self.protection.backoff_for_retry(attempt + 1))).await;
                            }
                            // Ambiguity: query by client id BEFORE resubmit.
                            let orders = self.exchange.fetch_open_orders(Some(symbol)).await.ok();
                            match resolve_submit_timeout(&intent, orders.as_deref(), spec.lot_size, spec.tick_size) {
                                TimeoutResolution::LandedVerified => {
                                    let o = orders.as_ref().unwrap().iter()
                                        .find(|o| o.client_order_id == cid).unwrap();
                                    return Ok(VerifiedProtection {
                                        client_order_id: cid,
                                        exchange_order_id: o.exchange_order_id.clone(),
                                        exchange_algo_id: o.exchange_algo_id.clone(),
                                        trigger_price: trigger, quantity: qty });
                                }
                                TimeoutResolution::ProvenAbsentSafeToRetry => {
                                    generation += 1;
                                    last_err = Some(e);
                                }
                                TimeoutResolution::StillUnknownDoNotRetry => {
                                    last_err = Some(e);
                                    // Do not resubmit this attempt; loop will
                                    // re-query via duplicate-reserve path only
                                    // if generation unchanged... break to be safe
                                    // unless attempts remain for query-only.
                                    if attempt + 1 >= max_attempts { break; }
                                    tokio::time::sleep(std::time::Duration::from_millis(
                                        self.protection.backoff_for_retry(attempt + 1))).await;
                                    match self.verify_intent_resting(&intent, spec).await {
                                        Verification::VerifiedResting { exchange_order_id, exchange_algo_id } => {
                                            return Ok(VerifiedProtection { client_order_id: cid, exchange_order_id, exchange_algo_id, trigger_price: trigger, quantity: qty });
                                        }
                                        Verification::NotFound => { generation += 1; }
                                        Verification::Mismatch { reasons } => {
                                            return Err(DomainError::Exchange(format!(
                                                "protective order {cid} mismatch after ambiguity: {}", reasons.join("; "))));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| DomainError::Exchange(format!(
            "protective order not verified resting after {max_attempts} attempts on {symbol}"))))
    }

    /// Cancel and verify the order is gone from resting orders.
    pub async fn cancel_and_verify_absent(&self, symbol: &Symbol, client_order_id: &str, priority: PriorityLevel) -> Result<bool, DomainError> {
        self.exchange.cancel_order(symbol, client_order_id, priority).await?;
        let orders = self.exchange.fetch_open_orders(Some(symbol)).await?;
        Ok(!orders.iter().any(|o| o.client_order_id == client_order_id))
    }

    /// Emergency close: bounded retry, verify flat, cancel TP/WTP/SL
    /// leftovers, verify no protective orders remain. Ok only if flat.
    pub async fn emergency_close_verified(
        &self,
        symbol: &Symbol,
        position_side: Side,
        quantity: Decimal,
        spec: &ContractSpec,
        idempotency_base: &str,
    ) -> Result<OrderFill, DomainError> {
        let max_attempts = self.protection.emergency_close_max_attempts.max(1);
        let mut remaining = spec.round_quantity(quantity);
        let mut last_fill: Option<OrderFill> = None;
        let mut last_err: Option<DomainError> = None;
        for attempt in 0..max_attempts {
            // Authoritative remaining from exchange when available.
            if let Ok(positions) = self.exchange.fetch_open_positions().await {
                match positions.iter().find(|p| &p.symbol == symbol && p.quantity > Decimal::ZERO) {
                    None => {
                        // Flat: cancel leftover TP/WTP/SL and verify gone.
                        self.exchange.cancel_all_orders(symbol, PriorityLevel::P0).await?;
                        let orders = self.exchange.fetch_open_orders(Some(symbol)).await?;
                        let leftovers: Vec<_> = orders.iter()
                            .filter(|o| ["HSL_", "TP1_", "WTP_"].iter().any(|p| o.client_order_id.starts_with(p)))
                            .collect();
                        if !leftovers.is_empty() {
                            return Err(DomainError::Exchange(format!(
                                "emergency close flat but {} protective orders remain on {symbol}", leftovers.len())));
                        }
                        return Ok(last_fill.unwrap_or(OrderFill {
                            symbol: symbol.clone(), side: position_side.exit_order_side(),
                            status: OrderStatus::Filled, order_type: Some(OrderType::Market),
                            reduce_only: Some(true), ..Default::default()
                        }));
                    }
                    Some(p) => {
                        if let Some(ex_side) = p.side {
                            if ex_side != position_side {
                                return Err(DomainError::Exchange(format!(
                                    "emergency close side mismatch on {symbol}: local {position_side:?} exchange {ex_side:?}")));
                            }
                        }
                        remaining = spec.round_quantity(p.quantity);
                    }
                }
            }
            if remaining <= Decimal::ZERO { remaining = spec.round_quantity(quantity); }
            let key = format!("{idempotency_base}_a{attempt}");
            match self.execute_reduce_only_exit(symbol, position_side, remaining, None, spec, &key, PriorityLevel::P0).await {
                Ok(fill) => {
                    match evaluate_close(remaining, fill.filled_qty, spec.lot_size) {
                        CloseOutcome::FullyClosed => { last_fill = Some(fill); }
                        CloseOutcome::PartiallyClosed { remaining_qty } => {
                            remaining = remaining_qty;
                            last_fill = Some(fill);
                        }
                        CloseOutcome::NoFill => {
                            last_err = Some(DomainError::Exchange(format!(
                                "emergency close zero fill on {symbol} status={:?}", fill.status)));
                            last_fill = Some(fill);
                        }
                        CloseOutcome::Overfilled { .. } => { last_fill = Some(fill); }
                    }
                }
                Err(e) => {
                    let class = classify_error(&e);
                    last_err = Some(e);
                    if class == ErrorClass::Permanent { break; }
                    // Ambiguous: loop re-queries position before resubmit.
                }
            }
            if attempt + 1 < max_attempts {
                tokio::time::sleep(std::time::Duration::from_millis(
                    self.protection.backoff_for_retry(attempt + 1))).await;
            }
        }
        // Final flat check before declaring failure.
        if let Ok(positions) = self.exchange.fetch_open_positions().await {
            if !positions.iter().any(|p| &p.symbol == symbol && p.quantity > spec.lot_size) {
                let _ = self.exchange.cancel_all_orders(symbol, PriorityLevel::P0).await;
                if let Some(fill) = last_fill { return Ok(fill); }
            }
        }
        Err(last_err.unwrap_or_else(|| DomainError::Exchange(format!(
            "emergency close not verified flat after {max_attempts} attempts on {symbol}"))))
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

// ---- Chaos / failure-injection tests (scripted fake exchange) ----
// No network, no credentials: FakeExchange is an in-memory
// ExchangeAdapter whose place_order outcomes are scripted per test
// (timeout-but-landed, timeout-absent, -2021, -4120, 429, partial
// fills, fetch failures). Assertions pin call counts so a duplicate
// submit / premature finalize / stripped SL fails the test.
#[cfg(test)]
mod chaos_tests {
    use super::*;
    use async_trait::async_trait;
    use domain::{
        ExchangePositionSnapshot, LifecycleStage, MarketRegime, ThesisHealth, TpPlan,
        TradeThesis,
    };
    use exchange_adapter::ExchangeAdapter;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    fn dec(v: i64, s: u32) -> Decimal { Decimal::new(v, s) }
    fn sym() -> Symbol { Symbol::new("BTCUSDT") }
    fn spec() -> ContractSpec { ContractSpec::default_usdt_perp("BTCUSDT") }

    #[derive(Clone, Copy)]
    enum PlaceOutcome {
        /// Conditional rests / market fills fully.
        Rest,
        /// Order lands and rests, but caller sees a timeout (ambiguous).
        TimeoutLanded,
        /// Caller sees a timeout and nothing landed.
        TimeoutAbsent,
        /// Exchange accepts (Ok) but the order never rests (vanishes).
        AcceptVanish,
        Reject2021,
        /// Exchange rejects duplicate clientOrderId (StateConflict).
        DuplicateReject,
        Reject4120,
        RateLimited,
        /// Market order fills exactly this qty (partial close).
        MarketFill(Decimal),
    }

    struct FakeState {
        open: Vec<OrderFill>,
        positions: Vec<ExchangePositionSnapshot>,
        script: VecDeque<PlaceOutcome>,
        place_calls: Vec<OrderRequest>,
        events: Vec<String>,
        fail_fetch_orders: usize,
        fetch_orders_calls: usize,
        cancel_all_calls: usize,
    }

    struct FakeExchange { st: Mutex<FakeState> }

    impl FakeExchange {
        fn new(script: Vec<PlaceOutcome>) -> Arc<Self> {
            Arc::new(Self { st: Mutex::new(FakeState {
                open: Vec::new(), positions: Vec::new(),
                script: script.into(), place_calls: Vec::new(), events: Vec::new(),
                fail_fetch_orders: 0, fetch_orders_calls: 0, cancel_all_calls: 0,
            }) })
        }
        fn with_position(self: &Arc<Self>, qty: Decimal) -> Arc<Self> {
            self.st.lock().unwrap().positions.push(ExchangePositionSnapshot {
                symbol: sym(), side: Some(Side::Long), quantity: qty,
                entry_price: dec(95000, 0), unrealized_pnl: Decimal::ZERO,
                leverage: dec(3, 0), liquidation_price: None,
                timestamp: chrono::Utc::now(),
            });
            Arc::clone(self)
        }
        fn seed_resting(&self, cid: &str, ty: OrderType, qty: Decimal, trigger: Decimal) {
            self.st.lock().unwrap().open.push(OrderFill {
                client_order_id: cid.into(), exchange_order_id: "seed-1".into(),
                symbol: sym(), side: OrderSide::Sell, requested_qty: qty,
                filled_qty: Decimal::ZERO, avg_price: Decimal::ZERO,
                fee_usdt: Decimal::ZERO, status: OrderStatus::New,
                timestamp: chrono::Utc::now(), order_type: Some(ty),
                reduce_only: Some(true), trigger_price: Some(trigger),
                exchange_algo_id: Some("seed-algo-1".into()),
            });
        }
        fn extend_script(&self, more: Vec<PlaceOutcome>) {
            self.st.lock().unwrap().script.extend(more);
        }
        fn place_calls(&self) -> Vec<OrderRequest> {
            self.st.lock().unwrap().place_calls.clone()
        }
        fn resting(&self) -> Vec<OrderFill> { self.st.lock().unwrap().open.clone() }
        fn events(&self) -> Vec<String> { self.st.lock().unwrap().events.clone() }
        fn cancel_all_calls(&self) -> usize { self.st.lock().unwrap().cancel_all_calls }
        fn fetch_orders_calls(&self) -> usize { self.st.lock().unwrap().fetch_orders_calls }
        fn position_qty(&self) -> Decimal {
            self.st.lock().unwrap().positions.iter()
                .filter(|p| p.symbol == sym()).map(|p| p.quantity).sum()
        }
    }

    fn resting_fill(req: &OrderRequest) -> OrderFill {
        OrderFill {
            client_order_id: req.client_order_id.clone(),
            exchange_order_id: format!("fake-{}", req.client_order_id),
            symbol: req.symbol.clone(), side: req.side,
            requested_qty: req.quantity, filled_qty: Decimal::ZERO,
            avg_price: Decimal::ZERO, fee_usdt: Decimal::ZERO,
            status: OrderStatus::New, timestamp: chrono::Utc::now(),
            order_type: Some(req.order_type), reduce_only: Some(req.reduce_only),
            trigger_price: req.stop_price,
            exchange_algo_id: Some(format!("algo-{}", req.client_order_id)),
        }
    }

    #[async_trait]
    impl ExchangeAdapter for FakeExchange {
        fn exchange_name(&self) -> &'static str { "chaos_fake" }
        async fn fetch_server_time_ms(&self) -> Result<i64, DomainError> { Ok(0) }
        async fn fetch_contract_specs(&self) -> Result<Vec<ContractSpec>, DomainError> {
            Ok(vec![spec()])
        }
        async fn fetch_24h_tickers(&self) -> Result<Vec<domain::Ticker24h>, DomainError> {
            Err(DomainError::Exchange("fake: unused".into()))
        }
        async fn fetch_candles(&self, _s: &Symbol, _t: domain::Timeframe, _l: usize)
            -> Result<Vec<domain::Candle>, DomainError> {
            Err(DomainError::Exchange("fake: unused".into()))
        }
        async fn fetch_order_book(&self, _s: &Symbol, _d: usize)
            -> Result<domain::OrderBookSnapshot, DomainError> {
            Err(DomainError::Exchange("fake: unused".into()))
        }
        async fn fetch_derivatives_metrics(&self, _s: &Symbol)
            -> Result<domain::DerivativesMetrics, DomainError> {
            Err(DomainError::Exchange("fake: unused".into()))
        }
        async fn fetch_account_balance(&self) -> Result<domain::AccountBalance, DomainError> {
            Err(DomainError::Exchange("fake: unused".into()))
        }
        async fn fetch_open_positions(&self)
            -> Result<Vec<ExchangePositionSnapshot>, DomainError> {
            Ok(self.st.lock().unwrap().positions.iter()
                .filter(|p| p.quantity > Decimal::ZERO).cloned().collect())
        }
        async fn fetch_open_orders(&self, symbol: Option<&Symbol>)
            -> Result<Vec<OrderFill>, DomainError> {
            let mut st = self.st.lock().unwrap();
            st.fetch_orders_calls += 1;
            if st.fail_fetch_orders > 0 {
                st.fail_fetch_orders -= 1;
                return Err(DomainError::Exchange(
                    "503 openAlgoOrders fetch failed (injected)".into()));
            }
            Ok(st.open.iter()
                .filter(|o| symbol.map(|s| &o.symbol == s).unwrap_or(true))
                .cloned().collect())
        }
        async fn set_margin_type(&self, _s: &Symbol, _m: &str) -> Result<(), DomainError> { Ok(()) }
        async fn set_leverage(&self, _s: &Symbol, _l: Decimal) -> Result<(), DomainError> { Ok(()) }
        async fn place_order(&self, req: &OrderRequest, _p: PriorityLevel)
            -> Result<OrderFill, DomainError> {
            let mut st = self.st.lock().unwrap();
            st.place_calls.push(req.clone());
            st.events.push(format!("place:{}", req.client_order_id));
            let outcome = st.script.pop_front().unwrap_or(PlaceOutcome::Rest);
            let conditional = matches!(req.order_type,
                OrderType::StopMarket | OrderType::TakeProfitMarket);
            match outcome {
                PlaceOutcome::DuplicateReject => Err(DomainError::DuplicateOrder(
                    "Exchange rejected duplicate clientOrderId (injected)".into())),
                PlaceOutcome::Reject2021 => Err(DomainError::StopLossRejected(
                    "-2021 Order would immediately trigger (injected)".into())),
                PlaceOutcome::Reject4120 => Err(DomainError::Exchange(
                    "{\"code\":-4120,\"msg\":\"Order type not supported\"}".into())),
                PlaceOutcome::RateLimited => Err(DomainError::RateLimited { retry_after_ms: 1 }),
                PlaceOutcome::TimeoutAbsent => Err(DomainError::Exchange(
                    "request timeout (injected)".into())),
                PlaceOutcome::TimeoutLanded => {
                    if conditional { st.open.push(resting_fill(req)); }
                    Err(DomainError::Exchange("request timeout (injected)".into()))
                }
                PlaceOutcome::AcceptVanish => Ok(resting_fill(req)),
                PlaceOutcome::Rest | PlaceOutcome::MarketFill(_) => {
                    if conditional {
                        let f = resting_fill(req);
                        st.open.push(f.clone());
                        Ok(f)
                    } else {
                        let filled = match outcome {
                            PlaceOutcome::MarketFill(q) => q.min(req.quantity),
                            _ => req.quantity,
                        };
                        if req.reduce_only {
                            for p in st.positions.iter_mut().filter(|p| p.symbol == req.symbol) {
                                p.quantity = (p.quantity - filled).max(Decimal::ZERO);
                            }
                        }
                        Ok(OrderFill {
                            filled_qty: filled,
                            avg_price: dec(95000, 0),
                            status: if filled >= req.quantity {
                                OrderStatus::Filled
                            } else { OrderStatus::PartiallyFilled },
                            ..resting_fill(req)
                        })
                    }
                }
            }
        }
        async fn cancel_order(&self, _s: &Symbol, cid: &str, _p: PriorityLevel)
            -> Result<(), DomainError> {
            let mut st = self.st.lock().unwrap();
            st.events.push(format!("cancel:{cid}"));
            st.open.retain(|o| o.client_order_id != cid);
            Ok(())
        }
        async fn cancel_all_orders(&self, symbol: &Symbol, _p: PriorityLevel)
            -> Result<(), DomainError> {
            let mut st = self.st.lock().unwrap();
            st.cancel_all_calls += 1;
            st.events.push(format!("cancel_all:{symbol}"));
            st.open.retain(|o| &o.symbol != symbol);
            Ok(())
        }
        fn last_latency_ms(&self) -> u64 { 0 }
    }

    fn engine(fake: &Arc<FakeExchange>) -> ExecutionEngine {
        engine_with_emergency_attempts(fake, 3)
    }
    fn engine_with_emergency_attempts(fake: &Arc<FakeExchange>, emergency: u32)
        -> ExecutionEngine {
        ExecutionEngine::new_with_protection(
            Arc::clone(fake) as Arc<dyn ExchangeAdapter>,
            SqliteStore::open_in_memory().unwrap(),
            InternalMetrics::shared(), 1500, true,
            ProtectionSection { verify_max_attempts: 3,
                verify_backoff_ms: vec![1, 1, 1],
                emergency_close_max_attempts: emergency })
    }

    fn position() -> Position {
        Position {
            position_id: Uuid::new_v4(), symbol: sym(), side: Side::Long,
            stage: LifecycleStage::PostEntry, strategy_id: "chaos".into(),
            entry_price: dec(95000, 0), quantity: dec(15, 1),
            remaining_quantity: dec(15, 1), leverage: dec(3, 0),
            hard_sl: dec(90000, 0), active_sl: dec(90000, 0),
            tp_plan: TpPlan { tp1_price: dec(99000, 0), tp1_close_pct: dec(40, 0),
                tp1_first_passage_prob: 0.5, tp2_price: dec(102000, 0),
                tp2_close_pct: dec(35, 0), tp2_first_passage_prob: 0.3,
                tp3_price: dec(106000, 0), tp3_close_pct: dec(25, 0),
                tp3_first_passage_prob: 0.15,
                expected_rr: dec(2, 0) },
            tp1_hit: false, tp2_hit: false, windfall_harvested: false,
            peak_unrealized_pnl: Decimal::ZERO, mfe_r: Decimal::ZERO,
            mae_r: Decimal::ZERO, realized_pnl: Decimal::ZERO,
            fees_paid: Decimal::ZERO, funding_paid: Decimal::ZERO,
            exchange_sl_order_id: Some("HSL_existing".into()),
            exchange_tp1_order_id: None, tp_unprotected: false,
            tp1_exchange_status: None, reentry_seq_6h: 0,
            exchange_tp_ceiling_order_id: None,
            thesis: TradeThesis { thesis_id: Uuid::new_v4(),
                strategy_id: "chaos".into(), regime_at_entry: MarketRegime::Trending,
                rationale: "chaos test".into(),
                structural_invalidation_price: dec(90000, 0),
                min_momentum_score: 0.0, min_order_flow_alignment: 0.0,
                max_hold_secs: 3600, created_at: chrono::Utc::now(),
                current_health: ThesisHealth::Intact, invalidation_reasons: Vec::new() },
            opened_at: chrono::Utc::now(), updated_at: chrono::Utc::now(),
            closed_at: None,
        }
    }

    /// SL submit times out but the order landed: query finds it resting,
    /// install succeeds with exactly ONE submit (no duplicate SL).
    #[tokio::test]
    async fn chaos_sl_timeout_but_accepted_no_duplicate() {
        let fake = FakeExchange::new(vec![PlaceOutcome::TimeoutLanded]);
        let eng = engine(&fake);
        let v = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-tl").await
            .expect("landed SL must be adopted, not resubmitted");
        assert!(v.client_order_id.starts_with("HSL_"));
        assert_eq!(fake.place_calls().len(), 1, "duplicate submit after timeout");
        assert_eq!(fake.resting().len(), 1);
    }

    /// SL submit times out and nothing landed, repeatedly: bounded retry
    /// (3 attempts, distinct generations), then Err; caller emergency
    /// close flattens the position and cancels leftovers.
    #[tokio::test]
    async fn chaos_sl_timeout_not_accepted_bounded_then_emergency_close() {
        let fake = FakeExchange::new(vec![PlaceOutcome::TimeoutAbsent; 3])
            .with_position(dec(15, 1));
        let eng = engine(&fake);
        let r = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-ta").await;
        assert!(r.is_err(), "unverifiable SL must not report success");
        let calls = fake.place_calls();
        assert_eq!(calls.len(), 3, "retry must be bounded by verify_max_attempts");
        let mut cids: Vec<_> = calls.iter().map(|c| &c.client_order_id).collect();
        cids.sort(); cids.dedup();
        assert_eq!(cids.len(), 3, "each retry is a new generation after proven absent");
        assert!(fake.resting().is_empty());
        fake.extend_script(vec![PlaceOutcome::MarketFill(dec(15, 1))]);
        eng.emergency_close_verified(&sym(), Side::Long, dec(15, 1), &spec(), "chaos-ta-emg")
            .await.expect("emergency close must flatten");
        assert_eq!(fake.position_qty(), Decimal::ZERO);
        assert!(fake.cancel_all_calls() >= 1);
    }

    /// -2021 on every attempt: trigger shifts one tick TOWARD entry per
    /// attempt (bounded by max_attempts), NEVER widens past the hard
    /// baseline; final failure is StopLossRejected -> emergency close.
    /// NOTE: lib.rs comment says "only one such shift"; the code shifts
    /// once per attempt. This test pins the actual bounded behavior.
    #[tokio::test]
    async fn chaos_sl_2021_tick_shift_never_widens_then_emergency() {
        let mut sp = spec(); sp.tick_size = dec(10, 0);
        let fake = FakeExchange::new(vec![PlaceOutcome::Reject2021; 3])
            .with_position(dec(15, 1));
        let eng = engine(&fake);
        let r = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &sp, "chaos-2021").await;
        assert!(matches!(r, Err(DomainError::StopLossRejected(_))), "{r:?}");
        let triggers: Vec<Decimal> = fake.place_calls().iter()
            .map(|c| c.stop_price.unwrap()).collect();
        assert_eq!(triggers, vec![dec(90000, 0), dec(90010, 0), dec(90020, 0)]);
        assert!(triggers.iter().all(|t| *t >= dec(90000, 0)),
            "retry trigger widened past hard baseline");
        fake.extend_script(vec![PlaceOutcome::MarketFill(dec(15, 1))]);
        eng.emergency_close_verified(&sym(), Side::Long, dec(15, 1), &sp, "chaos-2021-emg")
            .await.expect("emergency close after -2021 exhaustion");
        assert_eq!(fake.position_qty(), Decimal::ZERO);
    }

    /// -4120 is permanent (wrong endpoint): exactly one submit, no retry
    /// even though a later scripted attempt would have succeeded.
    #[tokio::test]
    async fn chaos_sl_4120_permanent_no_retry() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Reject4120, PlaceOutcome::Rest]);
        let eng = engine(&fake);
        let r = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-4120").await;
        assert!(r.is_err());
        assert_eq!(fake.place_calls().len(), 1, "-4120 must not be retried");
        assert!(fake.resting().is_empty());
    }

    /// Acceptance alone is not protection: Ok response but order never
    /// rests -> bounded retries, Err, nothing claimed resting.
    #[tokio::test]
    async fn chaos_sl_accepted_but_not_resting_bounded_error() {
        let fake = FakeExchange::new(vec![PlaceOutcome::AcceptVanish; 3]);
        let eng = engine(&fake);
        let r = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-vanish").await;
        assert!(r.is_err());
        assert_eq!(fake.place_calls().len(), 3);
        assert!(fake.resting().is_empty());
    }

    /// TP1 install fails: HoldWithAlert — Ok(false), tp_unprotected set,
    /// Hard SL order untouched (no cancel, no market close submitted).
    #[tokio::test]
    async fn chaos_tp1_fail_hold_with_alert_sl_untouched() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Reject4120]);
        fake.seed_resting("HSL_existing", OrderType::StopMarket, dec(15, 1), dec(90000, 0));
        let eng = engine(&fake);
        let mut pos = position();
        let ok = eng.install_or_replace_exchange_tp1(&mut pos, &spec(), "chaos-tp1")
            .await.expect("TP failure is non-fatal HoldWithAlert");
        assert!(!ok);
        assert!(pos.tp_unprotected);
        assert_eq!(pos.exchange_sl_order_id.as_deref(), Some("HSL_existing"));
        let resting = fake.resting();
        assert_eq!(resting.len(), 1);
        assert_eq!(resting[0].client_order_id, "HSL_existing");
        assert!(!fake.events().iter().any(|e| e.starts_with("cancel")),
            "SL must not be cancelled on TP failure: {:?}", fake.events());
        assert!(fake.place_calls().iter()
            .all(|c| c.order_type == OrderType::TakeProfitMarket),
            "no emergency market close for TP failure alone");
    }

    /// WTP ceiling missing -> installed and verified resting.
    #[tokio::test]
    async fn chaos_wtp_missing_restored() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Rest]);
        let eng = engine(&fake);
        let mut pos = position();
        let cid = eng.install_or_replace_windfall_tp_ceiling(&mut pos, &spec(), "chaos-wtp")
            .await.expect("WTP install").expect("WTP cid");
        assert!(cid.starts_with("WTP_"), "{cid}");
        let resting = fake.resting();
        assert_eq!(resting.len(), 1);
        assert_eq!(resting[0].requested_qty, dec(15, 1));
        assert_eq!(resting[0].trigger_price, Some(pos.windfall_ceiling_price()));
        assert_eq!(pos.exchange_tp_ceiling_order_id.as_deref(), Some(cid.as_str()));
    }

    /// WTP install fails: non-fatal Ok(None), no unverified id claimed.
    #[tokio::test]
    async fn chaos_wtp_failure_nonfatal_no_false_claim() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Reject4120]);
        let eng = engine(&fake);
        let mut pos = position();
        let r = eng.install_or_replace_windfall_tp_ceiling(&mut pos, &spec(), "chaos-wtp-f")
            .await.expect("WTP failure is non-fatal");
        assert_eq!(r, None);
        assert_eq!(pos.exchange_tp_ceiling_order_id, None);
    }

    /// Partial emergency-close fills: retries the remainder until flat;
    /// only then cancel-all/finalize.
    #[tokio::test]
    async fn chaos_partial_emergency_close_retries_until_flat() {
        let fake = FakeExchange::new(vec![
            PlaceOutcome::MarketFill(dec(1, 0)),
            PlaceOutcome::MarketFill(dec(1, 0)),
        ]).with_position(dec(2, 0));
        let eng = engine(&fake);
        eng.emergency_close_verified(&sym(), Side::Long, dec(2, 0), &spec(), "chaos-part")
            .await.expect("partial fills must be retried to flat");
        assert_eq!(fake.position_qty(), Decimal::ZERO);
        assert_eq!(fake.place_calls().len(), 2);
        assert_eq!(fake.cancel_all_calls(), 1);
    }

    /// Partial fills with attempts exhausted: Err, position remains open,
    /// and protection is NOT cancelled/finalized underneath it.
    #[tokio::test]
    async fn chaos_partial_emergency_close_exhausted_not_finalized() {
        let fake = FakeExchange::new(vec![
            PlaceOutcome::MarketFill(dec(5, 1)),
            PlaceOutcome::MarketFill(dec(5, 1)),
        ]).with_position(dec(2, 0));
        let eng = engine_with_emergency_attempts(&fake, 2);
        let r = eng.emergency_close_verified(&sym(), Side::Long, dec(2, 0), &spec(), "chaos-part-x")
            .await;
        assert!(r.is_err(), "not flat must not report closed");
        assert_eq!(fake.position_qty(), dec(1, 0));
        assert_eq!(fake.cancel_all_calls(), 0,
            "must not cancel protection while position remains");
    }

    /// Qty mismatch resize: new SL (smaller qty, tightened trigger) is
    /// installed+verified BEFORE the old SL is cancelled.
    #[tokio::test]
    async fn chaos_qty_mismatch_replace_new_before_cancel_old() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Rest]);
        fake.seed_resting("HSL_old", OrderType::StopMarket, dec(15, 1), dec(90000, 0));
        let eng = engine(&fake);
        let mut pos = position();
        pos.exchange_sl_order_id = Some("HSL_old".into());
        pos.remaining_quantity = dec(1, 0);
        eng.replace_protective_sl(&mut pos, &spec(), dec(90500, 0), dec(1, 0), "resize")
            .await.expect("replace SL");
        assert_eq!(pos.active_sl, dec(90500, 0));
        let resting = fake.resting();
        assert_eq!(resting.len(), 1, "exactly one SL after replace");
        assert_eq!(resting[0].requested_qty, dec(1, 0));
        assert_ne!(resting[0].client_order_id, "HSL_old");
        let events = fake.events();
        let place_idx = events.iter().position(|e| e.starts_with("place:HSL_")).unwrap();
        let cancel_idx = events.iter().position(|e| e == "cancel:HSL_old").unwrap();
        assert!(place_idx < cancel_idx,
            "new SL must rest before old is cancelled: {events:?}");
    }

    /// Duplicate client-id reservation: second identical install adopts
    /// the verified resting order; store-level duplicate is rejected.
    #[tokio::test]
    async fn chaos_duplicate_client_id_reservation_no_second_submit() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Rest]);
        let eng = engine(&fake);
        let a = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-dup").await.unwrap();
        let b = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-dup").await.unwrap();
        assert_eq!(a.client_order_id, b.client_order_id);
        assert_eq!(fake.place_calls().len(), 1, "duplicate intent resubmitted");
        assert_eq!(fake.resting().len(), 1);

        let store = SqliteStore::open_in_memory().unwrap();
        let req = ExecutionEngine::build_exit_order_request(
            sym(), Side::Long, dec(1, 0), "chaos-dup-key".into());
        store.reserve_order_idempotent(&req).unwrap();
        assert!(matches!(store.reserve_order_idempotent(&req),
            Err(DomainError::DuplicateOrder(_))));
    }

    /// Algo/open-orders fetch fails after an ambiguous submit: error
    /// propagates and NO second SL is submitted into unknown state.
    #[tokio::test]
    async fn chaos_algo_fetch_error_no_duplicate_submit() {
        let fake = FakeExchange::new(vec![PlaceOutcome::TimeoutAbsent, PlaceOutcome::Rest]);
        fake.st.lock().unwrap().fail_fetch_orders = 10;
        let eng = engine(&fake);
        let r = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-algo").await;
        assert!(r.is_err(), "unknown exchange state must propagate as error");
        assert_eq!(fake.place_calls().len(), 1,
            "must not resubmit while algo fetch is failing");
        assert!(fake.fetch_orders_calls() >= 2, "query-before-resubmit attempted");
    }

    /// Restart: open position, no SL resting -> restore installs a
    /// verified reduce-only STOP_MARKET at the hard trigger/qty.
    #[tokio::test]
    async fn chaos_restart_open_position_missing_sl_restored() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Rest])
            .with_position(dec(15, 1));
        let eng = engine(&fake);
        let cid = eng.install_or_recover_exchange_sl(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), None, &spec(), "chaos-restart").await
            .expect("restore missing SL");
        assert!(cid.starts_with("HSL_"), "{cid}");
        let resting = fake.resting();
        assert_eq!(resting.len(), 1);
        assert_eq!(resting[0].order_type, Some(OrderType::StopMarket));
        assert_eq!(resting[0].reduce_only, Some(true));
        assert_eq!(resting[0].requested_qty, dec(15, 1));
        assert_eq!(resting[0].trigger_price, Some(dec(90000, 0)));
    }

    /// Restart: missing SL cannot be restored (permanent reject) ->
    /// error surfaces and emergency close flattens instead of leaving
    /// the position naked.
    #[tokio::test]
    async fn chaos_restart_missing_sl_unrestorable_emergency_close() {
        let fake = FakeExchange::new(vec![PlaceOutcome::Reject4120])
            .with_position(dec(15, 1));
        let eng = engine(&fake);
        let r = eng.install_or_recover_exchange_sl(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), None, &spec(), "chaos-restart-x").await;
        assert!(r.is_err());
        assert_eq!(fake.place_calls().len(), 1);
        fake.extend_script(vec![PlaceOutcome::MarketFill(dec(15, 1))]);
        eng.emergency_close_verified(&sym(), Side::Long, dec(15, 1), &spec(), "chaos-restart-emg")
            .await.expect("emergency close unrestorable position");
        assert_eq!(fake.position_qty(), Decimal::ZERO);
    }

    /// 429 rate-limit on SL submit: backoff, query (absent), retry as a
    /// new generation, succeed — exactly two submits, one resting SL.
    #[tokio::test]
    async fn chaos_rate_limited_sl_retry_new_generation() {
        let fake = FakeExchange::new(vec![PlaceOutcome::RateLimited, PlaceOutcome::Rest]);
        let eng = engine(&fake);
        let v = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-429").await
            .expect("rate-limited SL retries to success");
        assert!(v.client_order_id.starts_with("HSL_"));
        let calls = fake.place_calls();
        assert_eq!(calls.len(), 2);
        assert_ne!(calls[0].client_order_id, calls[1].client_order_id);
        assert_eq!(fake.resting().len(), 1);
    }
    /// Exchange-side duplicate clientOrderId rejection (StateConflict):
    /// query first (absent), then retry as a new generation — never a
    /// blind resubmit of the same cid, exactly one resting SL at end.
    #[tokio::test]
    async fn chaos_exchange_duplicate_reject_queries_then_new_generation() {
        let fake = FakeExchange::new(vec![PlaceOutcome::DuplicateReject, PlaceOutcome::Rest]);
        let eng = engine(&fake);
        let v = eng.install_exchange_sl_verified(&sym(), Side::Long, dec(15, 1),
            dec(90000, 0), dec(90000, 0), None, &spec(), "chaos-exdup").await
            .expect("duplicate reject resolves via query + new generation");
        assert!(v.client_order_id.starts_with("HSL_"));
        let calls = fake.place_calls();
        assert_eq!(calls.len(), 2);
        assert_ne!(calls[0].client_order_id, calls[1].client_order_id);
        assert_eq!(fake.resting().len(), 1);
    }
}
