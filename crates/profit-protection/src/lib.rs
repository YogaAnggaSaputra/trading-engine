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

    // 1. Break-Even + Cost Protection once TP1/Windfall is hit or MFE >= 0.7R (lowered from 1.0R 2026-12-18: TP1 sits ~1.5R away, so 1.0R armed too late)
    let be_px = breakeven_price_with_costs(pos.entry_price, pos.side, roundtrip_cost_bps);
    if pos.tp1_hit || pos.windfall_harvested || pos.mfe_r >= Decimal::new(7, 1) {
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
    if pos.tp1_hit || pos.mfe_r >= Decimal::new(125, 2) || spike_tight_mode {
        trailing_active = true;
        // Ultra-tight 0.45x ATR trailing locks windfall runner gains near peak without choking upside
        let atr_mult = if spike_tight_mode {
            ultra_tight = true;
            0.45
        } else if continuation_score >= 75.0 {
            1.45
        } else if continuation_score >= 55.0 {
            1.10
        } else {
            0.75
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
