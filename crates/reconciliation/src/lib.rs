use chrono::{DateTime, Utc};
use domain::{
    ContractSpec, DomainError, ExitMechanism, LifecycleStage, MarketRegime, Position,
    PriorityLevel, Side, Symbol, ThesisHealth, TpPlan, TradeRecord, TradeThesis,
};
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
use tracing::{info, warn};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReconciliationReport {
    pub reconciled: bool,
    pub local_positions_loaded: usize,
    pub exchange_positions_found: usize,
    pub quantity_mismatches_fixed: usize,
    pub orphan_exchange_positions_adopted: usize,
    pub stale_local_positions_closed: usize,
    pub missing_sl_restored: usize,
    pub duplicate_orders_canceled: usize,
    pub actions: Vec<String>,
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
        let mut dup_canceled = 0usize;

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
                    // Position already closed on exchange (e.g. SL/exit executed during VPS downtime or disconnect)
                    if let Some(mut pos) = book.open_positions.remove(&sym) {
                        // Record the trade: exchange-side SL/TP closes used to
                        // vanish without a trades row or CLOSE notification.
                        let exit_px = pos.active_sl;
                        let gross = (exit_px - pos.entry_price) * pos.side.sign() * pos.quantity;
                        let _ = self.store.insert_trade(&TradeRecord {
                            trade_id: Uuid::new_v4(),
                            position_id: pos.position_id,
                            symbol: pos.symbol.clone(),
                            side: pos.side,
                            strategy_id: pos.strategy_id.clone(),
                            regime: pos.thesis.regime_at_entry,
                            entry_price: pos.entry_price,
                            final_exit_price: exit_px,
                            quantity: pos.quantity,
                            leverage: pos.leverage,
                            tp_source: "exchange_side_close".into(),
                            exit_reason: ExitMechanism::HardStopLoss,
                            gross_pnl: gross,
                            fees: pos.fees_paid,
                            funding: pos.funding_paid,
                            slippage_cost: Decimal::ZERO,
                            net_pnl: gross - pos.fees_paid - pos.funding_paid,
                            net_pnl_pct: Decimal::ZERO,
                            r_multiple: Decimal::ZERO,
                            mfe_r: pos.mfe_r,
                            mae_r: pos.mae_r,
                            duration_secs: (Utc::now() - pos.opened_at).num_seconds(),
                            partial_summary: "closed_on_exchange_reconciled".into(),
                            attribution: serde_json::json!({"source": "reconciliation"}),
                            opened_at: pos.opened_at,
                            closed_at: Utc::now(),
                        });
                        pos.remaining_quantity = Decimal::ZERO;
                        pos.stage = LifecycleStage::PostTrade;
                        pos.closed_at = Some(Utc::now());
                        pos.updated_at = Utc::now();
                        let _ = self.store.upsert_position(&pos);
                        stale_closed += 1;
                        actions.push(format!(
                            "Closed stale local position on {sym} (confirmed flat on exchange)"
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
                            let _ = self.store.upsert_position(local_pos);
                            qty_fixes += 1;
                            actions.push(format!(
                                "Synced {sym} quantity to exchange truth ({})",
                                ex_pos.quantity
                            ));
                        }

                        // Ensure P0 Exchange-Side Hard SL exists on exchange!
                        let has_sl = exch_orders.iter().any(|o| {
                            o.symbol == sym && (o.client_order_id.starts_with("HSL_") || o.client_order_id.starts_with("recon_sl_"))
                        });
                        if !has_sl && local_pos.remaining_quantity > Decimal::ZERO {
                            let key = format!("recon_sl_{}_{}", sym, Uuid::new_v4().simple());
                            if let Ok(sl_id) = self
                                .execution
                                .install_or_recover_exchange_sl(
                                    &sym,
                                    local_pos.side,
                                    local_pos.remaining_quantity,
                                    local_pos.active_sl,
                                    Some(local_pos.position_id),
                                    &spec,
                                    &key,
                                )
                                .await
                            {
                                local_pos.exchange_sl_order_id = Some(sl_id);
                                let _ = self.store.upsert_position(local_pos);
                                sl_restored += 1;
                                actions.push(format!(
                                    "Restored missing P0 exchange-side Hard SL on {sym} at {}",
                                    local_pos.active_sl
                                ));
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

                if let Some(existing_sl) = exch_orders
                    .iter()
                    .find(|o| &o.symbol == sym && (o.client_order_id.starts_with("HSL_") || o.client_order_id.starts_with("recon_sl_")))
                {
                    adopted.exchange_sl_order_id = Some(existing_sl.client_order_id.clone());
                } else {
                    let key = format!("adopt_sl_{}_{}", sym, Uuid::new_v4().simple());
                    if let Ok(sl_id) = self
                        .execution
                        .install_or_recover_exchange_sl(
                            sym,
                            side,
                            adopted.remaining_quantity,
                            fallback_sl,
                            Some(adopted.position_id),
                            &spec,
                            &key,
                        )
                        .await
                    {
                        adopted.exchange_sl_order_id = Some(sl_id);
                        sl_restored += 1;
                    }
                }
                let _ = self.store.upsert_position(&adopted);
                book.open_positions.insert(sym.clone(), adopted);
                orphans_adopted += 1;
                actions.push(format!(
                    "Adopted orphan exchange position on {sym} (qty={}) and attached emergency SL",
                    ex_pos.quantity
                ));
            }
        }

        // 5. Clean up duplicate or orphan protective SL (`HSL_`) & Windfall Ceiling (`WTP_`) orders
        let mut sl_orders_by_sym: HashMap<Symbol, Vec<(String, DateTime<Utc>)>> = HashMap::new();
        let mut wtp_orders_by_sym: HashMap<Symbol, Vec<(String, DateTime<Utc>)>> = HashMap::new();
        for ord in &exch_orders {
            if ord.client_order_id.starts_with("HSL_") {
                sl_orders_by_sym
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
                        let _ = self.store.upsert_position(pos);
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
                        let _ = self.store.upsert_position(pos);
                    }
                }
            }
        }

        let total_fixes = qty_fixes + orphans_adopted + stale_closed + sl_restored + dup_canceled;
        if total_fixes > 0 {
            self.metrics
                .mismatches_resolved
                .fetch_add(total_fixes as u64, Ordering::Relaxed);
            info!(total_fixes, "State reconciliation resolved discrepancies");
        }

        Ok(ReconciliationReport {
            reconciled: true,
            local_positions_loaded: local_count,
            exchange_positions_found: exch_positions.len(),
            quantity_mismatches_fixed: qty_fixes,
            orphan_exchange_positions_adopted: orphans_adopted,
            stale_local_positions_closed: stale_closed,
            missing_sl_restored: sl_restored,
            duplicate_orders_canceled: dup_canceled,
            actions,
            executed_at: Utc::now(),
        })
    }
}
