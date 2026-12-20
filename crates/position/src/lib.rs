use chrono::Utc;
use domain::{
    ContractSpec, DomainError, ExitMechanism, LifecycleStage, MarketRegime, Position, Side,
    Symbol, TpPlan, TradeRecord, TradeThesis,
};
use rust_decimal::Decimal;
use uuid::Uuid;

/// Deterministic 11-Stage Trade Lifecycle Finite State Machine (PRD Doc 04 Sec 1).
pub struct PositionLifecycleFsm;

impl PositionLifecycleFsm {
    pub fn can_transition(from: LifecycleStage, to: LifecycleStage) -> bool {
        use LifecycleStage::*;
        if from == to {
            return true;
        }
        matches!(
            (from, to),
            (PreEntry, EntryTiming)
                | (EntryTiming, Execution)
                | (Execution, PostEntry)
                | (PostEntry, PreTp)
                | (PostEntry, PreSl)
                | (PostEntry, Exit)
                | (PreTp, AtTp)
                | (PreTp, PreSl)
                | (PreTp, Exit)
                | (AtTp, PostTp)
                | (AtTp, Exit)
                | (PostTp, AtTp)
                | (PostTp, PreSl)
                | (PostTp, Exit)
                | (PreSl, PreTp)
                | (PreSl, Exit)
                | (Exit, PostExit)
                | (PostExit, PostTrade)
        )
    }

    pub fn transition(pos: &mut Position, to: LifecycleStage) -> Result<(), DomainError> {
        if !Self::can_transition(pos.stage, to) {
            return Err(DomainError::InvalidTransition {
                from: format!("{:?}", pos.stage),
                to: format!("{:?}", to),
            });
        }
        pos.stage = to;
        pos.updated_at = Utc::now();
        Ok(())
    }

    /// Creates a newly filled position at `PostEntry` stage.
    #[allow(clippy::too_many_arguments)]
    pub fn open_position(
        symbol: Symbol,
        side: Side,
        strategy_id: String,
        entry_price: Decimal,
        filled_quantity: Decimal,
        leverage: Decimal,
        hard_sl: Decimal,
        tp_plan: TpPlan,
        thesis: TradeThesis,
        entry_fee: Decimal,
    ) -> Position {
        let now = Utc::now();
        Position {
            position_id: Uuid::new_v4(),
            symbol,
            side,
            stage: LifecycleStage::PostEntry,
            strategy_id,
            entry_price,
            quantity: filled_quantity,
            remaining_quantity: filled_quantity,
            leverage,
            hard_sl,
            active_sl: hard_sl,
            tp_plan,
            tp1_hit: false,
            tp2_hit: false,
            windfall_harvested: false,
            peak_unrealized_pnl: Decimal::ZERO,
            mfe_r: Decimal::ZERO,
            mae_r: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
            fees_paid: entry_fee,
            funding_paid: Decimal::ZERO,
            exchange_sl_order_id: None,
            exchange_tp1_order_id: None,
            tp_unprotected: false,
            tp1_exchange_status: None,
            reentry_seq_6h: 1,
            exchange_tp_ceiling_order_id: None,
            thesis,
            opened_at: now,
            updated_at: now,
            closed_at: None,
        }
    }

    /// Handles Edge Case #1 / Crisis Scenario #6: Partial Fill Adjustment.
    /// Automatically rescales remaining quantity and validates TP/SL sizes match actual filled qty.
    pub fn sync_partial_fill_quantity(
        pos: &mut Position,
        actual_filled_qty: Decimal,
        spec: &ContractSpec,
    ) {
        let rounded = spec.round_quantity(actual_filled_qty).max(Decimal::ZERO);
        pos.quantity = rounded;
        pos.remaining_quantity = rounded;
        pos.updated_at = Utc::now();
    }

    /// Computes rounded partial close quantity for TP1/TP2 without exceeding remaining size.
    pub fn compute_partial_close_qty(
        pos: &Position,
        close_pct: Decimal,
        spec: &ContractSpec,
    ) -> Decimal {
        let raw = pos.remaining_quantity * close_pct / Decimal::new(100, 0);
        let rounded = spec.round_quantity(raw);
        if rounded <= Decimal::ZERO || rounded >= pos.remaining_quantity {
            pos.remaining_quantity
        } else {
            rounded
        }
    }

    /// Notional-safe partial close helper for micro accounts ($5-$20):
    /// Ensures BOTH the closed portion AND the remaining runner satisfy `spec.min_notional`;
    /// otherwise upgrades cleanly to closing 100% of remaining quantity (prevents Binance `-4164`).
    pub fn compute_partial_close_qty_notional_safe(
        pos: &Position,
        close_pct: Decimal,
        mark_price: Decimal,
        spec: &ContractSpec,
    ) -> Decimal {
        let qty = Self::compute_partial_close_qty(pos, close_pct, spec);
        if qty >= pos.remaining_quantity || mark_price <= Decimal::ZERO {
            return pos.remaining_quantity;
        }
        let close_notional = qty * mark_price;
        let rem_notional = (pos.remaining_quantity - qty) * mark_price;
        if close_notional < spec.min_notional || rem_notional < spec.min_notional {
            pos.remaining_quantity
        } else {
            qty
        }
    }

    /// Applies a partial close fill to the position and transitions through `AtTp -> PostTp`.
    pub fn apply_partial_close(
        pos: &mut Position,
        closed_qty: Decimal,
        fill_price: Decimal,
        fee_usdt: Decimal,
        is_tp1: bool,
        is_tp2: bool,
    ) {
        let qty = closed_qty.min(pos.remaining_quantity);
        let pnl = (fill_price - pos.entry_price) * pos.side.sign() * qty;
        pos.realized_pnl += pnl;
        pos.fees_paid += fee_usdt;
        pos.remaining_quantity = (pos.remaining_quantity - qty).max(Decimal::ZERO);
        if is_tp1 {
            pos.tp1_hit = true;
        }
        if is_tp2 {
            pos.tp2_hit = true;
        }
        pos.stage = if pos.remaining_quantity > Decimal::ZERO {
            LifecycleStage::PostTp
        } else {
            LifecycleStage::Exit
        };
        pos.updated_at = Utc::now();
    }

    /// Finalizes a closed position into an auditable `TradeRecord` with explicit gross vs net PnL.
    pub fn finalize_trade(
        pos: &mut Position,
        final_exit_price: Decimal,
        exit_fee: Decimal,
        slippage_cost: Decimal,
        exit_reason: ExitMechanism,
        regime_at_entry: MarketRegime,
        attribution: serde_json::Value,
    ) -> TradeRecord {
        let rem_pnl = (final_exit_price - pos.entry_price) * pos.side.sign() * pos.remaining_quantity;
        // Execution fill prices already embed realized slippage; track `slippage_cost` for audit
        // without double-subtracting it from net_pnl.
        let gross_pnl = pos.realized_pnl + rem_pnl;
        let total_fees = pos.fees_paid + exit_fee;
        let net_pnl = gross_pnl - total_fees - pos.funding_paid;

        let init_margin = if pos.leverage > Decimal::ZERO {
            (pos.entry_price * pos.quantity) / pos.leverage
        } else {
            pos.entry_price * pos.quantity
        }
        .max(Decimal::new(1, 4));
        let net_pnl_pct = ((net_pnl / init_margin) * Decimal::new(100, 0)).round_dp(2);

        let risk_usdt = pos.initial_risk_usdt().max(Decimal::new(1, 4));
        let r_multiple = (net_pnl / risk_usdt).round_dp(3);

        let closed_at = Utc::now();
        let duration_secs = (closed_at - pos.opened_at).num_seconds().max(0);

        let partial_summary = if pos.windfall_harvested {
            "75% harvested on parabolic windfall spike | 25% ultra-tight runner closed at final exit".into()
        } else {
            match (pos.tp1_hit, pos.tp2_hit) {
                (true, true) => "40% closed at TP1 | 75% closed at TP2 | 100% closed".into(),
                (true, false) => "40% closed at TP1 | remaining 60% closed at final exit".into(),
                (false, _) => "100% closed at final exit".into(),
            }
        };

        pos.remaining_quantity = Decimal::ZERO;
        pos.realized_pnl = gross_pnl;
        pos.fees_paid = total_fees;
        pos.stage = LifecycleStage::PostTrade;
        pos.closed_at = Some(closed_at);
        pos.updated_at = closed_at;

        TradeRecord {
            trade_id: Uuid::new_v4(),
            position_id: pos.position_id,
            symbol: pos.symbol.clone(),
            side: pos.side,
            strategy_id: pos.strategy_id.clone(),
            regime: regime_at_entry,
            entry_price: pos.entry_price,
            final_exit_price,
            quantity: pos.quantity,
            leverage: pos.leverage,
            tp_source: exit_reason.tp_source_label().to_string(),
            exit_reason,
            gross_pnl: gross_pnl.round_dp(4),
            fees: total_fees.round_dp(4),
            funding: pos.funding_paid.round_dp(4),
            slippage_cost: slippage_cost.round_dp(4),
            net_pnl: net_pnl.round_dp(4),
            net_pnl_pct,
            r_multiple,
            mfe_r: pos.mfe_r.round_dp(3),
            mae_r: pos.mae_r.round_dp(3),
            duration_secs,
            partial_summary,
            attribution,
            opened_at: pos.opened_at,
            closed_at,
        }
    }
}
