use domain::{DomainError, Position, Side};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProtectionUpdate {
    pub new_active_sl: Decimal,
    pub moved_to_breakeven: bool,
    pub trailing_active: bool,
    pub ultra_tight_spike_trailing: bool,
    pub profit_giveback_breached: bool,
    pub reason: String,
}

/// Validates the Hard Stop Loss invariant:
/// A protective stop may ONLY tighten (reduce risk / lock profit), NEVER widen beyond `hard_sl` or `current_active_sl`!
pub fn assert_monotonic_stop(
    side: Side,
    hard_sl: Decimal,
    current_active_sl: Decimal,
    proposed_sl: Decimal,
) -> Result<Decimal, DomainError> {
    match side {
        Side::Long => {
            if proposed_sl < hard_sl {
                return Err(DomainError::HardSlViolation(format!(
                    "LONG proposed SL {proposed_sl} widens beyond Hard SL {hard_sl}"
                )));
            }
            if proposed_sl < current_active_sl {
                return Err(DomainError::HardSlViolation(format!(
                    "LONG proposed SL {proposed_sl} retreats below current active SL {current_active_sl}"
                )));
            }
            Ok(proposed_sl)
        }
        Side::Short => {
            if proposed_sl > hard_sl {
                return Err(DomainError::HardSlViolation(format!(
                    "SHORT proposed SL {proposed_sl} widens beyond Hard SL {hard_sl}"
                )));
            }
            if proposed_sl > current_active_sl {
                return Err(DomainError::HardSlViolation(format!(
                    "SHORT proposed SL {proposed_sl} retreats above current active SL {current_active_sl}"
                )));
            }
            Ok(proposed_sl)
        }
    }
}

/// Monotonically lifts a promoted Nano/Micro runner's protective stop to at least `+min_lock_r`
/// (or tighter `trail_atr_mult * atr` behind `mark_price`), strictly preserving `assert_monotonic_stop`.
pub fn promote_runner_stop(
    pos: &mut Position,
    mark_price: Decimal,
    atr: f64,
    min_lock_r: Decimal,
    trail_atr_mult: f64,
) -> Decimal {
    let risk_unit = pos.initial_risk_per_unit();
    let floor_sl = if risk_unit > Decimal::ZERO {
        match pos.side {
            Side::Long => (pos.entry_price + risk_unit * min_lock_r)
                .max(Decimal::new(1, 8))
                .round_dp(8),
            Side::Short => (pos.entry_price - risk_unit * min_lock_r)
                .max(Decimal::new(1, 8))
                .round_dp(8),
        }
    } else {
        pos.active_sl
    };
    let trail_dist = Decimal::from_f64((atr * trail_atr_mult).max(1e-8)).unwrap_or(Decimal::ZERO);
    let trail_sl = match pos.side {
        Side::Long => (mark_price - trail_dist).max(Decimal::new(1, 8)).round_dp(8),
        Side::Short => (mark_price + trail_dist).round_dp(8),
    };
    let best_candidate = match pos.side {
        Side::Long => floor_sl.max(trail_sl).min(mark_price - Decimal::new(1, 8)),
        Side::Short => floor_sl.min(trail_sl).max(mark_price + Decimal::new(1, 8)),
    };
    if let Ok(valid) = assert_monotonic_stop(pos.side, pos.hard_sl, pos.active_sl, best_candidate) {
        let on_safe_side = match pos.side {
            Side::Long => valid < mark_price,
            Side::Short => valid > mark_price,
        };
        if on_safe_side {
            pos.active_sl = valid;
        }
    }
    pos.active_sl
}

/// Computes cost-adjusted Break-Even price including round-trip fees, funding & slippage buffer (PRD Doc 04 Sec 6).
pub fn breakeven_price_with_costs(
    entry_price: Decimal,
    side: Side,
    roundtrip_cost_bps: Decimal,
) -> Decimal {
    let buffer = entry_price * roundtrip_cost_bps / Decimal::new(10_000, 0);
    match side {
        Side::Long => (entry_price + buffer).round_dp(8),
        Side::Short => (entry_price - buffer).max(Decimal::new(1, 8)).round_dp(8),
    }
}

/// Profit Protection Intelligence (PRD Doc 04 Sec 6):
/// - Peak Profit Tracking (MFE)
/// - Profit Giveback Control
/// - Break-Even Protection (+ fees, funding, slippage)
/// - Adaptive Volatility/Momentum Trailing Stop (plus Ultra-Tight 0.45x ATR Windfall Spike Trailing)
pub fn evaluate_profit_protection(
    pos: &mut Position,
    mark_price: Decimal,
    atr: f64,
    continuation_score: f64,
    roundtrip_cost_bps: Decimal,
) -> ProtectionUpdate {
    evaluate_profit_protection_with_spike(
        pos,
        mark_price,
        atr,
        continuation_score,
        roundtrip_cost_bps,
        false,
    )
}

/// Extended profit protection supporting Ultra-Tight `0.45x ATR` trailing for the 25% runner
/// after a Parabolic Windfall Spike Harvest (`windfall_harvested` or active favorable spike).
pub fn evaluate_profit_protection_with_spike(
    pos: &mut Position,
    mark_price: Decimal,
    atr: f64,
    continuation_score: f64,
    roundtrip_cost_bps: Decimal,
    favorable_spike_active: bool,
) -> ProtectionUpdate {
    evaluate_profit_protection_tuned(
        pos,
        mark_price,
        atr,
        continuation_score,
        roundtrip_cost_bps,
        favorable_spike_active,
        0.0,
    )
}

/// Deep Quant v3 Closed-Loop Profit Protection applying the Counterfactual Auto-Tuner's
/// strictly bounded `trailing_atr_delta` (`[-0.25, +0.25]`) to normal/promoted trailing stops.
pub fn evaluate_profit_protection_tuned(
    pos: &mut Position,
    mark_price: Decimal,
    atr: f64,
    continuation_score: f64,
    roundtrip_cost_bps: Decimal,
    favorable_spike_active: bool,
    trailing_atr_delta: f64,
) -> ProtectionUpdate {
    let upnl = pos.unrealized_pnl(mark_price);
    let r_now = pos.unrealized_r(mark_price);

    // Update MFE / MAE / Peak Profit
    if upnl > pos.peak_unrealized_pnl {
        pos.peak_unrealized_pnl = upnl;
    }
    if r_now > pos.mfe_r {
        pos.mfe_r = r_now;
    }
    if r_now < pos.mae_r {
        pos.mae_r = r_now;
    }

    let mut candidate_sl = pos.active_sl;
    let mut moved_to_be = false;
    let mut trailing_active = false;
    let mut ultra_tight = false;
    let mut reason = "Holding existing protective stop".to_string();

    // 1a. Step-1 Risk-Cut Protection (MFE >= 0.75R): trim worst-case loss from -1.0R to -0.35R
    //     so normal 5m crypto retests have breathing room instead of stopping out winners at $0!
    let risk_unit = pos.initial_risk_per_unit();
    if !pos.tp1_hit && !pos.windfall_harvested && pos.mfe_r >= Decimal::new(75, 2) && risk_unit > Decimal::ZERO {
        let reduced_risk_sl = match pos.side {
            Side::Long => (pos.entry_price - risk_unit * Decimal::new(35, 2))
                .max(Decimal::new(1, 8))
                .round_dp(8),
            Side::Short => (pos.entry_price + risk_unit * Decimal::new(35, 2)).round_dp(8),
        };
        let improves = match pos.side {
            Side::Long => reduced_risk_sl > candidate_sl && mark_price > reduced_risk_sl,
            Side::Short => reduced_risk_sl < candidate_sl && mark_price < reduced_risk_sl,
        };
        if improves {
            candidate_sl = reduced_risk_sl;
            reason = format!("Step-1 risk reduction (-0.35R) locked at {reduced_risk_sl}");
        }
    }

    // 1b. Step-2 Full Break-Even + Cost Protection once TP1/Windfall is hit or MFE >= 1.05R
    let be_px = breakeven_price_with_costs(pos.entry_price, pos.side, roundtrip_cost_bps);
    if pos.tp1_hit || pos.windfall_harvested || pos.mfe_r >= Decimal::new(105, 2) {
        let improves = match pos.side {
            Side::Long => be_px > candidate_sl && mark_price > be_px,
            Side::Short => be_px < candidate_sl && mark_price < be_px,
        };
        if improves {
            candidate_sl = be_px;
            moved_to_be = true;
            reason = format!("Break-even protection (+costs) locked at {be_px}");
        }
    }

    // 2. Adaptive Trailing Stop once TP1/Windfall hit or MFE >= 1.25R (or favorable spike at >= 1.0R)
    let spike_tight_mode =
        (pos.windfall_harvested || favorable_spike_active) && pos.mfe_r >= Decimal::ONE;
    let promoted_nano_runner =
        (pos.tp1_hit && pos.tp_plan.tp1_close_pct >= Decimal::new(100, 0))
            || (pos.tp2_hit && pos.tp_plan.tp3_close_pct <= Decimal::ZERO);
    if pos.tp1_hit || pos.mfe_r >= Decimal::new(125, 2) || spike_tight_mode {
        trailing_active = true;
        // Ultra-tight 0.45x ATR for windfall spikes; tight 0.65x ATR for promoted Nano/Micro runners,
        // adjusted within strict bounds by the closed-loop Counterfactual Auto-Tuner (`trailing_atr_delta`).
        let bounded_delta = trailing_atr_delta.clamp(-0.25, 0.25);
        let atr_mult = if spike_tight_mode {
            ultra_tight = true;
            0.45
        } else if promoted_nano_runner {
            (0.65 + bounded_delta * 0.5).clamp(0.50, 0.85)
        } else if continuation_score >= 75.0 {
            (1.45 + bounded_delta).clamp(1.15, 1.75)
        } else if continuation_score >= 55.0 {
            (1.10 + bounded_delta).clamp(0.85, 1.35)
        } else {
            (0.75 + bounded_delta * 0.6).clamp(0.55, 0.95)
        };
        let min_trail = mark_price.to_f64().unwrap_or(1.0) * 0.0005;
        let trail_dist =
            Decimal::from_f64((atr * atr_mult).max(min_trail).max(1e-8)).unwrap_or(Decimal::ZERO);
        let trail_sl = match pos.side {
            Side::Long => (mark_price - trail_dist).max(Decimal::new(1, 8)).round_dp(8),
            Side::Short => (mark_price + trail_dist).round_dp(8),
        };
        let improves = match pos.side {
            Side::Long => trail_sl > candidate_sl && trail_sl < mark_price,
            Side::Short => trail_sl < candidate_sl && trail_sl > mark_price,
        };
        if improves {
            candidate_sl = trail_sl;
            reason = if ultra_tight {
                format!(
                    "Ultra-tight Windfall Spike trailing locked at {trail_sl} (ATR*{atr_mult:.2})"
                )
            } else {
                format!(
                    "Adaptive trailing tightened to {trail_sl} (ATR*{atr_mult:.2}, cont={continuation_score:.0})"
                )
            };
        }
    }

    // 3. Profit Giveback Control: scale-invariant R-multiple comparison (immune to partial TP size reductions!)
    // Triggers if peak MFE >= 1.5R and > 45% of peak R excursion has been given back.
    let giveback_breached = if pos.mfe_r >= Decimal::new(15, 1) {
        let retained_ratio = r_now / pos.mfe_r;
        retained_ratio < Decimal::new(55, 2)
    } else {
        false
    };

    // Enforce Hard SL monotonic invariant before mutating active_sl
    if let Ok(valid_sl) = assert_monotonic_stop(pos.side, pos.hard_sl, pos.active_sl, candidate_sl) {
        pos.active_sl = valid_sl;
    }

    ProtectionUpdate {
        new_active_sl: pos.active_sl,
        moved_to_breakeven: moved_to_be,
        trailing_active,
        ultra_tight_spike_trailing: ultra_tight,
        profit_giveback_breached: giveback_breached,
        reason,
    }
}
