use chrono::{DateTime, Utc};
use domain::{
    ContractSpec, DomainError, ExitMechanism, LifecycleStage, MarketRegime, Position,
    PriorityLevel, Side, Symbol, ThesisHealth, TpPlan, TradeRecord, TradeThesis,
};
use execution::protection::{verify_resting, ProtectiveIntent, ProtectiveRole};
use exchange_adapter::ExchangeAdapter;
use execution::ExecutionEngine;
use observability::InternalMetrics;
use persistence::SqliteStore;
use portfolio::PortfolioBook;
use position::PositionLifecycleFsm;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tracing::{error, info, warn};
use utoipa::ToSchema;
use uuid::Uuid;

/// Entry-time metadata preserved for exchange-side reconciled closes so Counterfactual
/// Intelligence and Closed-Loop Auto-Tuner learn from Hard SL & Windfall TP fills too!
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReconciledCloseMeta {
    pub trade_id: Uuid,
    pub hard_sl: Decimal,
    pub tp_plan: TpPlan,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReconciliationReport {
    pub reconciled: bool,
    pub local_positions_loaded: usize,
    pub exchange_positions_found: usize,
    pub quantity_mismatches_fixed: usize,
    pub orphan_exchange_positions_adopted: usize,
    pub stale_local_positions_closed: usize,
    pub missing_sl_restored: usize,
    #[serde(default)]
    pub missing_tp1_restored: usize,
    #[serde(default)]
    pub missing_wtp_restored: usize,
    #[serde(default)]
    pub unknown_entry_orders_canceled: usize,
    #[serde(default)]
    pub failures: usize,
    pub duplicate_orders_canceled: usize,
    pub actions: Vec<String>,
    #[serde(default)]
    pub closed_trades: Vec<TradeRecord>,
    #[serde(default)]
    pub closed_meta: Vec<ReconciledCloseMeta>,
    pub executed_at: DateTime<Utc>,
}

/// Authoritative State Reconciliation Engine (PRD Doc 05 Edge Cases #3, #16 & Crisis Scenarios #4, #12, #15).
/// Runs immediately after VPS restart, periodically, and after any disconnect during exit.
/// Treats Binance Futures Exchange state as the single source of truth.
pub struct ReconciliationEngine {
    exchange: Arc<dyn ExchangeAdapter>,
    store: SqliteStore,
    execution: Arc<ExecutionEngine>,
    metrics: Arc<InternalMetrics>,
}

impl ReconciliationEngine {
    pub fn new(
        exchange: Arc<dyn ExchangeAdapter>,
        store: SqliteStore,
        execution: Arc<ExecutionEngine>,
        metrics: Arc<InternalMetrics>,
    ) -> Self {
        Self {
            exchange,
            store,
            execution,
            metrics,
        }
    }

    pub async fn reconcile_all(
        &self,
        book: &mut PortfolioBook,
        specs: &HashMap<Symbol, ContractSpec>,
    ) -> Result<ReconciliationReport, DomainError> {
        self.metrics
            .reconciliations_run
            .fetch_add(1, Ordering::Relaxed);
        let mut actions = Vec::new();
        let mut qty_fixes = 0usize;
        let mut orphans_adopted = 0usize;
        let mut stale_closed = 0usize;
        let mut sl_restored = 0usize;
        let mut tp1_restored = 0usize;
        let mut wtp_restored = 0usize;
        let mut unknown_entry_canceled = 0usize;
        let mut failures = 0usize;
        let mut dup_canceled = 0usize;
        let mut closed_trades: Vec<TradeRecord> = Vec::new();
        let mut closed_meta: Vec<ReconciledCloseMeta> = Vec::new();

        // 1. Recover persisted FSM state from SQLite WAL (handles abrupt VPS restart!)
        let persisted = self.store.load_open_positions()?;
        for p in &persisted {
            book.open_positions
                .entry(p.symbol.clone())
                .or_insert_with(|| p.clone());
        }
        let local_count = book.open_positions.len();

        // 2. Fetch authoritative Exchange positions & open orders
        let exch_positions = self.exchange.fetch_open_positions().await?;
        let exch_orders = self.exchange.fetch_open_orders(None).await?;
        let exch_map: HashMap<Symbol, _> = exch_positions
            .iter()
            .map(|p| (p.symbol.clone(), p.clone()))
            .collect();

        // 3. Reconcile local open positions against Exchange truth
        let local_syms: Vec<Symbol> = book.open_positions.keys().cloned().collect();
        for sym in local_syms {
            let spec = specs
                .get(&sym)
                .cloned()
                .unwrap_or_else(|| ContractSpec::default_usdt_perp(sym.as_str()));
            match exch_map.get(&sym) {
                None => {
                    // Position already closed on exchange (e.g. Hard SL, Trailing SL, or Windfall TP Ceiling
                    // triggered between guardian ticks or during VPS downtime).
                    // Query authoritative Binance userTrades & funding income so Windfall TP Ceiling (+4.5R)
                    // closes are NEVER misrecorded as Hard SL losses!
                    if let Some(mut pos) = book.open_positions.remove(&sym) {
                        let since_ms = pos.opened_at.timestamp_millis().saturating_sub(5_000);
                        let exit_side = pos.side.exit_order_side();
                        let recent_fills = self
                            .exchange
                            .fetch_recent_symbol_fills(&sym, since_ms)
                            .await
                            .unwrap_or_default();
                        let exit_fills: Vec<_> = recent_fills
                            .into_iter()
                            .filter(|f| f.side == exit_side && f.filled_qty > Decimal::ZERO && f.avg_price > Decimal::ZERO)
                            .collect();

                        let (exit_px, exact_exit_fee, exit_basis) = if !exit_fills.is_empty() {
                            let tot_qty: Decimal = exit_fills.iter().map(|f| f.filled_qty).sum();
                            let tot_notional: Decimal = exit_fills
                                .iter()
                                .map(|f| f.filled_qty * f.avg_price)
                                .sum();
                            let tot_fee: Decimal = exit_fills.iter().map(|f| f.fee_usdt).sum();
                            let wavg = if tot_qty > Decimal::ZERO {
                                (tot_notional / tot_qty).round_dp(8)
                            } else {
                                pos.active_sl
                            };
                            (wavg, Some(tot_fee), "exchange_user_trades")
                        } else {
                            (pos.active_sl, None, "active_sl_snapshot")
                        };

                        // Sync realized funding paid/earned from exchange (`incomeType=FUNDING_FEE`)
                        if let Ok(funding_income) = self.exchange.fetch_funding_income(&sym, since_ms).await {
                            // Binance income is negative when paid, positive when received; `funding_paid` is positive cost
                            let realized_funding_cost = -funding_income;
                            if realized_funding_cost != Decimal::ZERO {
                                pos.funding_paid = realized_funding_cost;
                            }
                        }

                        let profitable_exit = match pos.side {
                            Side::Long => exit_px > pos.entry_price,
                            Side::Short => exit_px < pos.entry_price,
                        };
                        let hit_windfall = match pos.side {
                            Side::Long => exit_px >= pos.windfall_ceiling_price() * Decimal::new(995, 3),
                            Side::Short => exit_px <= pos.windfall_ceiling_price() * Decimal::new(1005, 3),
                        };
                        let hit_tp1 = match pos.side {
                            Side::Long => exit_px >= pos.tp_plan.tp1_price * Decimal::new(997, 3),
                            Side::Short => exit_px <= pos.tp_plan.tp1_price * Decimal::new(1003, 3),
                        };
                        let tightened_stop = match pos.side {
                            Side::Long => pos.active_sl > pos.hard_sl,
                            Side::Short => pos.active_sl < pos.hard_sl,
                        };
                        let (mechanism, tp_source_label) = if hit_windfall {
                            (ExitMechanism::VolatilityExit, "exchange_windfall_tp_ceiling")
                        } else if profitable_exit && hit_tp1 {
                            (ExitMechanism::StaticR, "exchange_limit_tp")
                        } else if tightened_stop || profitable_exit {
                            (ExitMechanism::AdaptiveTrailing, "exchange_trailing_sl")
                        } else {
                            (ExitMechanism::HardStopLoss, "exchange_hard_sl")
                        };
                        let exit_fee = exact_exit_fee.unwrap_or_else(|| {
                            ((pos.remaining_quantity * exit_px)
                                * Decimal::new(50, 1)
                                / Decimal::new(10_000, 0))
                            .round_dp(6)
                        });
                        let regime_at_entry = pos.thesis.regime_at_entry;
                        let entry_hard_sl = pos.hard_sl;
                        let entry_tp_plan = pos.tp_plan.clone();
                        let mut record = PositionLifecycleFsm::finalize_trade(
                            &mut pos,
                            exit_px,
                            exit_fee,
                            Decimal::ZERO,
                            mechanism,
                            regime_at_entry,
                            serde_json::json!({
                                "source": "reconciliation",
                                "exchange_side_close": true,
                                "exit_price_basis": exit_basis
                            }),
                        );
                        record.tp_source = tp_source_label.into();
                        record.partial_summary = format!(
                            "{} (reconciled {})",
                            record.partial_summary, tp_source_label
                        );
                        if let Err(e) = self.store.insert_trade(&record) {
                            error!(symbol = %record.symbol, error = %e, "SQLite insert_trade failed during reconciliation");
                        }
                        if let Err(e) = self.store.upsert_position(&pos) {
                            error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed during reconciliation");
                        }
                        closed_meta.push(ReconciledCloseMeta {
                            trade_id: record.trade_id,
                            hard_sl: entry_hard_sl,
                            tp_plan: entry_tp_plan,
                        });
                        closed_trades.push(record);
                        stale_closed += 1;
                        actions.push(format!(
                            "Closed stale local position on {sym} via {tp_source_label} @ {exit_px} (basis={exit_basis})"
                        ));
                    }
                }
                Some(ex_pos) => {
                    if let Some(local_pos) = book.open_positions.get_mut(&sym) {
                        // Quantity mismatch (partial fill or external partial close)
                        if (local_pos.remaining_quantity - ex_pos.quantity).abs() >= spec.lot_size {
                            warn!(
                                symbol = %sym,
                                local = %local_pos.remaining_quantity,
                                exchange = %ex_pos.quantity,
                                "Position quantity mismatch detected -> syncing to exchange truth"
                            );
                            PositionLifecycleFsm::sync_partial_fill_quantity(
                                local_pos,
                                ex_pos.quantity,
                                &spec,
                            );
                            if let Err(e) = self.store.upsert_position(local_pos) {
                                error!(symbol = %local_pos.symbol, error = %e, "SQLite upsert_position failed during reconciliation");
                            }
                            qty_fixes += 1;
                            actions.push(format!(
                                "Synced {sym} quantity to exchange truth ({})",
                                ex_pos.quantity
                            ));
                        }

                        // Side mismatch: never install protection for the
                        // wrong side; flag unreconciled for operator/runtime.
                        if let Some(ex_side) = ex_pos.side {
                            if ex_side != local_pos.side {
                                failures += 1;
                                actions.push(format!(
                                    "ALARM: side mismatch on {sym}: local {:?} exchange {:?}; protection NOT touched",
                                    local_pos.side, ex_side));
                                continue;
                            }
                        }

                        // Hard SL: full verify_resting (cid/symbol/side/type/
                        // reduce-only/qty<=1lot/trigger<=1tick/status), not prefix.
                        if local_pos.remaining_quantity > Decimal::ZERO {
                            let sl_orders: Vec<_> = exch_orders.iter()
                                .filter(|o| o.symbol == sym && o.client_order_id.starts_with("HSL_"))
                                .collect();
                            let tracked = local_pos.exchange_sl_order_id.clone()
                                .filter(|id| sl_orders.iter().any(|o| &o.client_order_id == id))
                                .or_else(|| sl_orders.first().map(|o| o.client_order_id.clone()));
                            let verified_cid = tracked.as_ref().and_then(|cid| {
                                let intent = ProtectiveIntent {
                                    role: ProtectiveRole::HardSl,
                                    client_order_id: cid.clone(),
                                    symbol: sym.clone(),
                                    side: local_pos.side.exit_order_side(),
                                    quantity: spec.round_quantity(local_pos.remaining_quantity),
                                    trigger_price: spec.round_price(local_pos.active_sl),
                                };
                                if verify_resting(&intent, &exch_orders, spec.lot_size, spec.tick_size).is_verified() {
                                    Some(cid.clone())
                                } else { None }
                            });
                            if let Some(cid) = verified_cid {
                                if local_pos.exchange_sl_order_id.as_deref() != Some(&cid) {
                                    local_pos.exchange_sl_order_id = Some(cid);
                                    let _ = self.store.upsert_position(local_pos);
                                }
                            } else {
                                // Missing/mismatched: install+verify new first,
                                // then cancel stale SL orders.
                                let key = execution::protection::deterministic_idempotency_key(&[
                                    "recon_sl", &local_pos.position_id.to_string(),
                                    &local_pos.remaining_quantity.normalize().to_string(),
                                    &local_pos.active_sl.normalize().to_string()]);
                                match self.execution.install_exchange_sl_verified(
                                    &sym, local_pos.side, local_pos.remaining_quantity,
                                    local_pos.active_sl, local_pos.hard_sl,
                                    Some(local_pos.position_id), &spec, &key).await {
                                    Ok(verified) => {
                                        local_pos.exchange_sl_order_id = Some(verified.client_order_id.clone());
                                        let _ = self.store.upsert_position(local_pos);
                                        sl_restored += 1;
                                        actions.push(format!(
                                            "Restored/resized verified Hard SL on {sym} at {} qty {}",
                                            local_pos.active_sl, local_pos.remaining_quantity));
                                        for stale in &sl_orders {
                                            if stale.client_order_id != verified.client_order_id {
                                                match self.execution.cancel_and_verify_absent(
                                                    &sym, &stale.client_order_id, PriorityLevel::P0).await {
                                                    Ok(true) => { dup_canceled += 1; }
                                                    _ => { failures += 1; actions.push(format!(
                                                        "ALARM: stale SL {} on {sym} cancel unverified", stale.client_order_id)); }
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        failures += 1;
                                        actions.push(format!(
                                            "ALARM: Hard SL restore FAILED on {sym} at {}: {e}", local_pos.active_sl));
                                    }
                                }
                            }
                        }

                        // TP1: verify_resting with real trigger check.
                        if !local_pos.tp1_hit
                            && local_pos.tp_plan.tp1_close_pct > Decimal::ZERO
                            && local_pos.remaining_quantity > Decimal::ZERO
                        {
                            let expected_qty = ExecutionEngine::expected_tp1_qty(local_pos, &spec);
                            let expected_px = spec.round_price(local_pos.tp_plan.tp1_price);
                            let tp1_orders: Vec<_> = exch_orders.iter()
                                .filter(|o| o.symbol == sym && o.client_order_id.starts_with("TP1_"))
                                .collect();
                            let matching = tp1_orders.iter().find(|o| {
                                let intent = ProtectiveIntent {
                                    role: ProtectiveRole::Tp1,
                                    client_order_id: o.client_order_id.clone(),
                                    symbol: sym.clone(),
                                    side: local_pos.side.exit_order_side(),
                                    quantity: expected_qty,
                                    trigger_price: expected_px,
                                };
                                verify_resting(&intent, &exch_orders, spec.lot_size, spec.tick_size).is_verified()
                            });
                            if let Some(valid_tp1) = matching {
                                let keep_cid = valid_tp1.client_order_id.clone();
                                for extra in &tp1_orders {
                                    if extra.client_order_id != keep_cid {
                                        match self.execution.cancel_and_verify_absent(
                                            &sym, &extra.client_order_id, PriorityLevel::P1).await {
                                            Ok(true) => { dup_canceled += 1; }
                                            _ => { failures += 1; }
                                        }
                                    }
                                }
                                if local_pos.exchange_tp1_order_id.as_deref() != Some(&keep_cid)
                                    || local_pos.tp_unprotected {
                                    local_pos.exchange_tp1_order_id = Some(keep_cid);
                                    local_pos.tp_unprotected = false;
                                    local_pos.tp1_exchange_status = Some("resting".into());
                                    let _ = self.store.upsert_position(local_pos);
                                }
                            } else {
                                let stale_ids: Vec<String> = tp1_orders.iter()
                                    .map(|o| o.client_order_id.clone()).collect();
                                match self.execution
                                    .install_or_replace_exchange_tp1(local_pos, &spec, "recon").await {
                                    Ok(true) => {
                                        tp1_restored += 1;
                                        let kept = local_pos.exchange_tp1_order_id.clone();
                                        for sid in stale_ids {
                                            if kept.as_deref() != Some(sid.as_str()) {
                                                match self.execution.cancel_and_verify_absent(
                                                    &sym, &sid, PriorityLevel::P1).await {
                                                    Ok(true) => { dup_canceled += 1; }
                                                    _ => { failures += 1; }
                                                }
                                            }
                                        }
                                        actions.push(format!(
                                            "Restored verified TP1 on {sym} at {expected_px} qty {expected_qty}"));
                                    }
                                    Ok(false) | Err(_) => {
                                        failures += 1;
                                        local_pos.tp_unprotected = true;
                                        local_pos.tp1_exchange_status = Some("unprotected".into());
                                        actions.push(format!(
                                            "ALARM HoldWithAlert: TP1 restore failed on {sym} at {expected_px}"));
                                    }
                                }
                            }
                        }

                        // WTP windfall ceiling: verify + restore (P1 non-fatal,
                        // failure = alert + reconciled=false, not emergency close).
                        if local_pos.remaining_quantity > Decimal::ZERO {
                            let expected_qty = spec.round_quantity(local_pos.remaining_quantity);
                            let expected_px = spec.round_price(local_pos.windfall_ceiling_price());
                            let wtp_orders: Vec<_> = exch_orders.iter()
                                .filter(|o| o.symbol == sym && o.client_order_id.starts_with("WTP_"))
                                .collect();
                            let matching = wtp_orders.iter().find(|o| {
                                let intent = ProtectiveIntent {
                                    role: ProtectiveRole::WindfallCeiling,
                                    client_order_id: o.client_order_id.clone(),
                                    symbol: sym.clone(),
                                    side: local_pos.side.exit_order_side(),
                                    quantity: expected_qty,
                                    trigger_price: expected_px,
                                };
                                verify_resting(&intent, &exch_orders, spec.lot_size, spec.tick_size).is_verified()
                            });
                            if let Some(valid) = matching {
                                let keep = valid.client_order_id.clone();
                                if local_pos.exchange_tp_ceiling_order_id.as_deref() != Some(&keep) {
                                    local_pos.exchange_tp_ceiling_order_id = Some(keep);
                                    let _ = self.store.upsert_position(local_pos);
                                }
                            } else {
                                match self.execution
                                    .install_or_replace_windfall_tp_ceiling(local_pos, &spec, "recon").await {
                                    Ok(Some(_)) => {
                                        wtp_restored += 1;
                                        actions.push(format!(
                                            "Restored verified WTP ceiling on {sym} at {expected_px} qty {expected_qty}"));
                                    }
                                    Ok(None) | Err(_) => {
                                        failures += 1;
                                        actions.push(format!(
                                            "ALARM HoldWithAlert: WTP restore failed on {sym} at {expected_px}"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 4. Detect orphan positions on exchange unknown locally -> adopt and protect with Hard SL!
        for (sym, ex_pos) in &exch_map {
            if !book.open_positions.contains_key(sym) && ex_pos.quantity > Decimal::ZERO {
                let side = ex_pos.side.unwrap_or(Side::Long);
                let spec = specs
                    .get(sym)
                    .cloned()
                    .unwrap_or_else(|| ContractSpec::default_usdt_perp(sym.as_str()));
                let fallback_sl = match side {
                    Side::Long => spec.round_price(ex_pos.entry_price * Decimal::new(98, 2)),
                    Side::Short => spec.round_price(ex_pos.entry_price * Decimal::new(102, 2)),
                };
                let mut adopted = Position {
                    position_id: Uuid::new_v4(),
                    symbol: sym.clone(),
                    side,
                    stage: LifecycleStage::PostEntry,
                    strategy_id: "adopted_reconciled".into(),
                    entry_price: ex_pos.entry_price,
                    quantity: ex_pos.quantity,
                    remaining_quantity: ex_pos.quantity,
                    leverage: ex_pos.leverage.max(Decimal::ONE),
                    hard_sl: fallback_sl,
                    active_sl: fallback_sl,
                    tp_plan: TpPlan {
                        tp1_price: ex_pos.entry_price * (Decimal::ONE + side.sign() * Decimal::new(2, 2)),
                        tp1_close_pct: Decimal::new(40, 0),
                        tp1_first_passage_prob: 0.5,
                        tp2_price: ex_pos.entry_price * (Decimal::ONE + side.sign() * Decimal::new(4, 2)),
                        tp2_close_pct: Decimal::new(35, 0),
                        tp2_first_passage_prob: 0.35,
                        tp3_price: ex_pos.entry_price * (Decimal::ONE + side.sign() * Decimal::new(6, 2)),
                        tp3_close_pct: Decimal::new(25, 0),
                        tp3_first_passage_prob: 0.2,
                        expected_rr: Decimal::new(20, 1),
                    },
                    tp1_hit: false,
                    tp2_hit: false,
                    windfall_harvested: false,
                    peak_unrealized_pnl: Decimal::ZERO,
                    mfe_r: Decimal::ZERO,
                    mae_r: Decimal::ZERO,
                    realized_pnl: Decimal::ZERO,
                    fees_paid: Decimal::ZERO,
                    funding_paid: Decimal::ZERO,
                    exchange_sl_order_id: None,
                    exchange_tp1_order_id: None,
                    tp_unprotected: false,
                    tp1_exchange_status: None,
                    reentry_seq_6h: 1,
                    exchange_tp_ceiling_order_id: None,
                    thesis: TradeThesis {
                        thesis_id: Uuid::new_v4(),
                        strategy_id: "adopted_reconciled".into(),
                        regime_at_entry: MarketRegime::Transition,
                        rationale: "Orphan exchange position adopted during reconciliation".into(),
                        structural_invalidation_price: fallback_sl,
                        min_momentum_score: 20.0,
                        min_order_flow_alignment: -0.3,
                        max_hold_secs: 3600,
                        created_at: Utc::now(),
                        current_health: ThesisHealth::Weakening,
                        invalidation_reasons: vec!["Adopted after restart/mismatch".into()],
                    },
                    opened_at: Utc::now(),
                    updated_at: Utc::now(),
                    closed_at: None,
                };

                // Existing SL only counts if it VERIFIES (qty/side/type/
                // reduce-only/trigger/status); adopt its trigger as baseline.
                let existing_verified = exch_orders.iter()
                    .filter(|o| &o.symbol == sym && o.client_order_id.starts_with("HSL_"))
                    .find(|o| {
                        let Some(trigger) = o.trigger_price else { return false };
                        let intent = ProtectiveIntent {
                            role: ProtectiveRole::HardSl,
                            client_order_id: o.client_order_id.clone(),
                            symbol: sym.clone(),
                            side: side.exit_order_side(),
                            quantity: spec.round_quantity(adopted.remaining_quantity),
                            trigger_price: trigger,
                        };
                        verify_resting(&intent, &exch_orders, spec.lot_size, spec.tick_size).is_verified()
                    })
                    .map(|o| (o.client_order_id.clone(), o.trigger_price.unwrap()));
                let mut sl_verified = false;
                if let Some((cid, trigger)) = existing_verified {
                    adopted.exchange_sl_order_id = Some(cid);
                    adopted.hard_sl = trigger;
                    adopted.active_sl = trigger;
                    sl_verified = true;
                } else if ex_pos.entry_price > Decimal::ZERO && fallback_sl > Decimal::ZERO {
                    let key = execution::protection::deterministic_idempotency_key(&[
                        "adopt_sl", sym.as_str(),
                        &adopted.remaining_quantity.normalize().to_string(),
                        &fallback_sl.normalize().to_string()]);
                    match self.execution.install_exchange_sl_verified(
                        sym, side, adopted.remaining_quantity, fallback_sl, fallback_sl,
                        Some(adopted.position_id), &spec, &key).await {
                        Ok(verified) => {
                            adopted.exchange_sl_order_id = Some(verified.client_order_id);
                            sl_restored += 1;
                            sl_verified = true;
                        }
                        Err(e) => {
                            failures += 1;
                            actions.push(format!(
                                "ALARM: adopted orphan on {sym} WITHOUT verified SL: {e}"));
                        }
                    }
                } else {
                    failures += 1;
                    actions.push(format!(
                        "ALARM: adopted orphan on {sym} entry_price={} cannot derive SL; WITHOUT verified SL",
                        ex_pos.entry_price));
                }
                if let Err(e) = self.store.upsert_position(&adopted) {
                    error!(symbol = %adopted.symbol, error = %e, "SQLite upsert_position failed for adopted orphan");
                }
                book.open_positions.insert(sym.clone(), adopted);
                orphans_adopted += 1;
                actions.push(format!(
                    "Adopted orphan exchange position on {sym} (qty={}) sl_verified={sl_verified}",
                    ex_pos.quantity
                ));
            }
        }

        // 4b. Unknown resting ENTRY orders (non-reduce-only, not protective):
        // a leftover GTX entry filling after restart would be unprotected.
        for ord in &exch_orders {
            let protective = ["HSL_", "TP1_", "WTP_"].iter()
                .any(|p| ord.client_order_id.starts_with(p));
            if !protective && ord.status.is_resting() && ord.reduce_only != Some(true) {
                actions.push(format!(
                    "Unknown resting entry order {} on {} side={:?} qty={} reduce_only={:?}; canceling",
                    ord.client_order_id, ord.symbol, ord.side, ord.requested_qty, ord.reduce_only));
                match self.execution.cancel_and_verify_absent(
                    &ord.symbol, &ord.client_order_id, PriorityLevel::P1).await {
                    Ok(true) => { unknown_entry_canceled += 1; }
                    _ => {
                        failures += 1;
                        actions.push(format!(
                            "ALARM: unknown entry order {} on {} cancel unverified",
                            ord.client_order_id, ord.symbol));
                    }
                }
            }
        }

        // 5. Clean up duplicate or orphan protective SL (`HSL_`), TP1 (`TP1_` / `recon_tp1_`), & Windfall Ceiling (`WTP_`) orders
        let mut sl_orders_by_sym: HashMap<Symbol, Vec<(String, DateTime<Utc>)>> = HashMap::new();
        let mut tp1_orders_by_sym: HashMap<Symbol, Vec<(String, DateTime<Utc>)>> = HashMap::new();
        let mut wtp_orders_by_sym: HashMap<Symbol, Vec<(String, DateTime<Utc>)>> = HashMap::new();
        for ord in &exch_orders {
            if ord.client_order_id.starts_with("HSL_") {
                sl_orders_by_sym
                    .entry(ord.symbol.clone())
                    .or_default()
                    .push((ord.client_order_id.clone(), ord.timestamp));
            } else if ord.client_order_id.starts_with("TP1_")
                || ord.client_order_id.starts_with("recon_tp1_")
            {
                tp1_orders_by_sym
                    .entry(ord.symbol.clone())
                    .or_default()
                    .push((ord.client_order_id.clone(), ord.timestamp));
            } else if ord.client_order_id.starts_with("WTP_") {
                wtp_orders_by_sym
                    .entry(ord.symbol.clone())
                    .or_default()
                    .push((ord.client_order_id.clone(), ord.timestamp));
            }
        }
        // Cancel any lingering orphan TP1_ orders on flat symbols or positions where TP1 already filled
        for (sym, orders) in tp1_orders_by_sym {
            let should_clear = match book.open_positions.get(&sym) {
                None => true,
                Some(pos) => pos.tp1_hit,
            };
            if should_clear {
                for (orphan_id, _) in orders {
                    if self
                        .exchange
                        .cancel_order(&sym, &orphan_id, PriorityLevel::P1)
                        .await
                        .is_ok()
                    {
                        dup_canceled += 1;
                        actions.push(format!(
                            "Canceled orphan/post-hit TP1 order {orphan_id} on {sym}"
                        ));
                    }
                }
                if let Some(pos) = book.open_positions.get_mut(&sym) {
                    if pos.tp1_hit && pos.exchange_tp1_order_id.is_some() {
                        pos.exchange_tp1_order_id = None;
                        pos.tp_unprotected = false;
                        pos.tp1_exchange_status = Some("filled".into());
                        if let Err(e) = self.store.upsert_position(pos) {
                            error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed clearing post-hit TP1");
                        }
                    }
                }
            }
        }
        for (sym, mut orders) in sl_orders_by_sym {
            if !book.open_positions.contains_key(&sym) {
                // Cancel lingering orphan protective SL orders when position is already flat
                for (orphan_id, _) in orders {
                    if self
                        .exchange
                        .cancel_order(&sym, &orphan_id, PriorityLevel::P1)
                        .await
                        .is_ok()
                    {
                        dup_canceled += 1;
                        actions.push(format!(
                            "Canceled orphan protective order {orphan_id} on flat symbol {sym}"
                        ));
                    }
                }
                continue;
            }
            if orders.len() > 1 {
                // Prefer preserving the actively tracked SL order; otherwise keep the newest by timestamp
                let tracked_id = book
                    .open_positions
                    .get(&sym)
                    .and_then(|p| p.exchange_sl_order_id.clone());
                let keep_id = tracked_id
                    .filter(|tid| orders.iter().any(|(id, _)| id == tid))
                    .unwrap_or_else(|| {
                        orders.sort_by_key(|(_, ts)| *ts);
                        orders.last().map(|(id, _)| id.clone()).unwrap_or_default()
                    });
                for (ord_id, _) in &orders {
                    if ord_id != &keep_id
                        && self
                            .exchange
                            .cancel_order(&sym, ord_id, PriorityLevel::P1)
                            .await
                            .is_ok()
                    {
                        dup_canceled += 1;
                        actions.push(format!(
                            "Canceled duplicate protective order {ord_id} on {sym} (kept {keep_id})"
                        ));
                    }
                }
                if let Some(pos) = book.open_positions.get_mut(&sym) {
                    if pos.exchange_sl_order_id.as_deref() != Some(&keep_id) {
                        pos.exchange_sl_order_id = Some(keep_id);
                        if let Err(e) = self.store.upsert_position(pos) {
                            error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed during reconciliation");
                        }
                    }
                }
            }
        }
        for (sym, mut orders) in wtp_orders_by_sym {
            if !book.open_positions.contains_key(&sym) {
                for (orphan_id, _) in orders {
                    if self
                        .exchange
                        .cancel_order(&sym, &orphan_id, PriorityLevel::P1)
                        .await
                        .is_ok()
                    {
                        dup_canceled += 1;
                        actions.push(format!(
                            "Canceled orphan windfall ceiling order {orphan_id} on flat symbol {sym}"
                        ));
                    }
                }
                continue;
            }
            if orders.len() > 1 {
                let tracked_id = book
                    .open_positions
                    .get(&sym)
                    .and_then(|p| p.exchange_tp_ceiling_order_id.clone());
                let keep_id = tracked_id
                    .filter(|tid| orders.iter().any(|(id, _)| id == tid))
                    .unwrap_or_else(|| {
                        orders.sort_by_key(|(_, ts)| *ts);
                        orders.last().map(|(id, _)| id.clone()).unwrap_or_default()
                    });
                for (ord_id, _) in &orders {
                    if ord_id != &keep_id
                        && self
                            .exchange
                            .cancel_order(&sym, ord_id, PriorityLevel::P1)
                            .await
                            .is_ok()
                    {
                        dup_canceled += 1;
                        actions.push(format!(
                            "Canceled duplicate windfall ceiling order {ord_id} on {sym} (kept {keep_id})"
                        ));
                    }
                }
                if let Some(pos) = book.open_positions.get_mut(&sym) {
                    if pos.exchange_tp_ceiling_order_id.as_deref() != Some(&keep_id) {
                        pos.exchange_tp_ceiling_order_id = Some(keep_id);
                        if let Err(e) = self.store.upsert_position(pos) {
                            error!(symbol = %pos.symbol, error = %e, "SQLite upsert_position failed during reconciliation");
                        }
                    }
                }
            }
        }

        let total_fixes = qty_fixes + orphans_adopted + stale_closed + sl_restored
            + tp1_restored + wtp_restored + dup_canceled + unknown_entry_canceled;
        if total_fixes > 0 {
            self.metrics
                .mismatches_resolved
                .fetch_add(total_fixes as u64, Ordering::Relaxed);
            info!(total_fixes, "State reconciliation resolved discrepancies");
        }

        Ok(ReconciliationReport {
            // Honest: any failed fix/alarm above means NOT reconciled.
            reconciled: failures == 0,
            local_positions_loaded: local_count,
            exchange_positions_found: exch_positions.len(),
            quantity_mismatches_fixed: qty_fixes,
            orphan_exchange_positions_adopted: orphans_adopted,
            stale_local_positions_closed: stale_closed,
            missing_sl_restored: sl_restored,
            missing_tp1_restored: tp1_restored,
            missing_wtp_restored: wtp_restored,
            unknown_entry_orders_canceled: unknown_entry_canceled,
            failures,
            duplicate_orders_canceled: dup_canceled,
            actions,
            closed_trades,
            closed_meta,
            executed_at: Utc::now(),
        })
    }
}
