//! Sizing feasibility, checked BEFORE the tournament and per setup.
//!
//! Fixes the observed failure mode where 770 candidates passed the decision
//! gate and then died in internal sizing with no cooldown: feasibility is
//! cheap, deterministic, and known up front; infeasible candidates are
//! cached with a specific reason and only re-checked when something
//! material changes. This module never loosens cap/leverage/risk limits —
//! it only reports whether a compliant size exists.

use crate::reasons::NoTradeReason;

#[derive(Debug, Clone, Copy)]
pub struct SizingInput {
    /// Small-equity tier notional cap.
    pub cap_notional: f64,
    /// Exchange minimum notional for the symbol.
    pub min_notional: f64,
    /// Smallest notional increment (price * qty step). 0 = no increment.
    pub notional_step: f64,
    /// Risk budget for this trade in currency units (Alfi supplies:
    /// equity * risk-per-trade, already reduced by daily-loss state).
    pub risk_budget: f64,
    /// Stop distance as a fraction of entry price, for THIS setup.
    pub sl_distance_pct: f64,
    pub equity: f64,
    pub max_leverage: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SizingFeasible {
    /// Largest compliant notional, floored to the notional step.
    pub max_notional: f64,
    /// Which constraint binds at `max_notional` (for logs).
    pub binding: BindingConstraint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingConstraint {
    Cap,
    Risk,
    Leverage,
}

pub fn check_sizing(i: &SizingInput) -> Result<SizingFeasible, NoTradeReason> {
    if !(i.cap_notional > 0.0) || !(i.min_notional > 0.0) || !(i.sl_distance_pct > 0.0)
        || !(i.risk_budget > 0.0) || !(i.equity > 0.0) || !(i.max_leverage > 0.0)
    {
        return Err(NoTradeReason::RiskSizeBelowMinNotional);
    }
    if i.min_notional > i.cap_notional {
        return Err(NoTradeReason::MinNotionalAboveCap);
    }
    let by_risk = i.risk_budget / i.sl_distance_pct;
    let by_leverage = i.equity * i.max_leverage;
    let (mut max_notional, binding) = if i.cap_notional <= by_risk && i.cap_notional <= by_leverage {
        (i.cap_notional, BindingConstraint::Cap)
    } else if by_risk <= by_leverage {
        (by_risk, BindingConstraint::Risk)
    } else {
        (by_leverage, BindingConstraint::Leverage)
    };
    if i.notional_step > 0.0 {
        max_notional = (max_notional / i.notional_step).floor() * i.notional_step;
    }
    if max_notional < i.min_notional {
        return Err(match binding {
            BindingConstraint::Risk => NoTradeReason::RiskSizeBelowMinNotional,
            BindingConstraint::Leverage => NoTradeReason::LeverageCapBinding,
            // Cap binding but below min-notional was handled above; keep a
            // specific reason anyway for safety.
            BindingConstraint::Cap => NoTradeReason::MinNotionalAboveCap,
        });
    }
    Ok(SizingFeasible {
        max_notional,
        binding,
    })
}

/// Cache entry for an infeasible (symbol, setup) pair. Re-check only when
/// ATR/SL moved materially, the cap changed, or the TTL elapsed — instead
/// of re-evaluating the same dead candidate every 5-second cycle.
#[derive(Debug, Clone, Copy)]
pub struct InfeasibleCacheEntry {
    pub reason: NoTradeReason,
    pub atr5_at_check: f64,
    pub cap_at_check: f64,
    pub checked_ms: i64,
}

pub fn should_recheck(
    entry: &InfeasibleCacheEntry,
    atr5_now: f64,
    cap_now: f64,
    now_ms: i64,
    ttl_ms: i64,
) -> bool {
    if now_ms - entry.checked_ms >= ttl_ms {
        return true;
    }
    if cap_now != entry.cap_at_check {
        return true;
    }
    if entry.atr5_at_check > 0.0 {
        let change = (atr5_now - entry.atr5_at_check).abs() / entry.atr5_at_check;
        if change > 0.10 {
            return true;
        }
    }
    false
}

/// Backoff cache key for sizing rejections: narrow scope
/// `(symbol, side, setup, reason)` — a rejection for one setup/reason
/// must never back off another setup, side, or reason on the same
/// symbol. NOTE for runtime wiring: the coordinator's setup_guard keys
/// `symbol:side:strategy`; the `reason` component must be included
/// (append `reason.as_str()`) or distinct sizing reasons will collide
/// into one backoff.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SizingBackoffKey {
    pub symbol: String,
    pub side: crate::types::Side,
    pub setup: crate::entry::SetupKind,
    pub reason: NoTradeReason,
}

impl SizingBackoffKey {
    pub fn new(
        symbol: &str,
        side: crate::types::Side,
        setup: crate::entry::SetupKind,
        reason: NoTradeReason,
    ) -> Self {
        Self {
            symbol: symbol.to_string(),
            side,
            setup,
            reason,
        }
    }

    /// Stable string form including reason, for setup_guard-style keys.
    pub fn as_key_string(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.symbol,
            crate::types::side_as_str(self.side),
            self.setup.as_str(),
            self.reason.as_str()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(sl_distance_pct: f64) -> SizingInput {
        SizingInput {
            cap_notional: 100.0,
            min_notional: 5.0,
            notional_step: 0.0,
            risk_budget: 1.0, // e.g. 1 unit risk per trade
            sl_distance_pct,
            equity: 50.0,
            max_leverage: 5.0,
        }
    }

    #[test]
    fn high_atr_pair_feasible_per_setup_not_per_pair() {
        // Breakout setup with a wide 3% stop: risk-sized notional 33.3,
        // feasible but risk-bound.
        let wide = check_sizing(&input(0.03)).unwrap();
        assert_eq!(wide.binding, BindingConstraint::Risk);
        assert!((wide.max_notional - 33.333).abs() < 0.01);
        // Micro setup on the SAME pair with a 0.8% stop: cap-bound at 100.
        let tight = check_sizing(&input(0.008)).unwrap();
        assert_eq!(tight.binding, BindingConstraint::Cap);
        assert_eq!(tight.max_notional, 100.0);
        // A very wide 30% stop: risk size 3.33 < min-notional 5.
        assert_eq!(
            check_sizing(&input(0.30)),
            Err(NoTradeReason::RiskSizeBelowMinNotional)
        );
    }

    #[test]
    fn min_notional_above_cap_is_named() {
        let mut i = input(0.01);
        i.min_notional = 150.0;
        assert_eq!(check_sizing(&i), Err(NoTradeReason::MinNotionalAboveCap));
    }

    #[test]
    fn step_flooring() {
        let mut i = input(0.008);
        i.notional_step = 7.0;
        let f = check_sizing(&i).unwrap();
        assert_eq!(f.max_notional, 98.0); // floor(100/7)*7
    }

    #[test]
    fn recheck_only_on_material_change() {
        let e = InfeasibleCacheEntry {
            reason: NoTradeReason::RiskSizeBelowMinNotional,
            atr5_at_check: 1.0,
            cap_at_check: 100.0,
            checked_ms: 0,
        };
        assert!(!should_recheck(&e, 1.05, 100.0, 60_000, 900_000));
        assert!(should_recheck(&e, 1.15, 100.0, 60_000, 900_000)); // ATR +15%
        assert!(should_recheck(&e, 1.0, 120.0, 60_000, 900_000)); // cap changed
        assert!(should_recheck(&e, 1.0, 100.0, 900_000, 900_000)); // TTL
    }

    #[test]
    fn backoff_key_scope_includes_reason() {
        use crate::entry::SetupKind;
        use crate::types::Side;
        let a = SizingBackoffKey::new(
            "XUSDT",
            Side::Long,
            SetupKind::BreakoutContinuation,
            NoTradeReason::RiskSizeBelowMinNotional,
        );
        let b = SizingBackoffKey::new(
            "XUSDT",
            Side::Long,
            SetupKind::BreakoutContinuation,
            NoTradeReason::LeverageCapBinding,
        );
        let c = SizingBackoffKey::new(
            "XUSDT",
            Side::Long,
            SetupKind::MicroConsolidationBreakout,
            NoTradeReason::RiskSizeBelowMinNotional,
        );
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.as_key_string().ends_with("risk_size_below_min_notional"));
    }
}
