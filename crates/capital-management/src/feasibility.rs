//! Sizing-feasibility pre-check, per setup, before the tournament
//! (Gaby v2 §3). Cheap and deterministic: no new market data. A pair with
//! wide ATR may be infeasible for a breakout (wide SL) yet feasible for a
//! micro-consolidation (tight SL) — so feasibility is judged per
//! (symbol, side, setup), never per pair, and rejections are cached with
//! explicit re-check triggers instead of burning tournament slots every
//! cycle or locking the symbol out.

use domain::Side;
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeasibilityReason {
    Feasible,
    /// Exchange minimum notional exceeds the tier notional cap (hard fact).
    MinNotionalAboveCap,
    /// Risk-budget-sized notional lands below the exchange minimum and a
    /// bump to the minimum would exceed the hard risk cap.
    RiskSizeBelowMinNotional,
    /// Margin at the leverage cap cannot fund the minimum notional.
    LeverageCapBinding,
    /// SL distance is zero/negative or too tight to define risk.
    SlInvalid,
}

impl FeasibilityReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::Feasible => "FEASIBLE",
            Self::MinNotionalAboveCap => "min_notional_above_cap",
            Self::RiskSizeBelowMinNotional => "risk_size_below_min_notional",
            Self::LeverageCapBinding => "leverage_cap_binding",
            Self::SlInvalid => "sl_invalid",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct FeasibilityInputs {
    pub equity_usdt: Decimal,
    /// Risk budget for this trade in USDT (already factor-scaled upstream).
    pub risk_budget_usdt: Decimal,
    /// Hard per-trade risk cap in % of equity; a min-notional bump may
    /// never exceed it.
    pub hard_risk_cap_pct: Decimal,
    pub entry_price: Decimal,
    pub hard_sl: Decimal,
    pub min_notional_usdt: Decimal,
    /// Tier/operator notional ceiling for one position.
    pub cap_notional_usdt: Decimal,
    pub available_margin_usdt: Decimal,
    pub max_leverage: Decimal,
    /// Estimated friction (spread+slippage+fees) in bps, floored upstream.
    pub friction_bps: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct SizingFeasibility {
    pub feasible: bool,
    pub reason: FeasibilityReason,
    /// Notional the risk budget alone would buy.
    pub risk_notional_usdt: Decimal,
    /// Feasible notional interval `[low, high]` when feasible (low is the
    /// exchange minimum, high the binding cap); both zero when infeasible.
    pub feasible_notional_low: Decimal,
    pub feasible_notional_high: Decimal,
    /// Actual risk % if bumped to min-notional (for logging).
    pub bumped_risk_pct: Decimal,
}

pub fn check_sizing_feasibility(inp: &FeasibilityInputs) -> SizingFeasibility {
    let infeasible = |reason, risk_notional, bumped_risk_pct| SizingFeasibility {
        feasible: false,
        reason,
        risk_notional_usdt: risk_notional,
        feasible_notional_low: Decimal::ZERO,
        feasible_notional_high: Decimal::ZERO,
        bumped_risk_pct,
    };
    if inp.entry_price <= Decimal::ZERO || inp.equity_usdt <= Decimal::ZERO {
        return infeasible(FeasibilityReason::SlInvalid, Decimal::ZERO, Decimal::ZERO);
    }
    let sl_dist_pct = (inp.entry_price - inp.hard_sl).abs() / inp.entry_price;
    let friction_pct = if inp.friction_bps.is_finite() {
        Decimal::from_f64(inp.friction_bps.max(0.0) / 10_000.0).unwrap_or(Decimal::ZERO)
    } else {
        Decimal::ZERO
    };
    let unit_risk_pct = sl_dist_pct + friction_pct;
    if unit_risk_pct <= Decimal::ZERO || inp.hard_sl == inp.entry_price {
        return infeasible(FeasibilityReason::SlInvalid, Decimal::ZERO, Decimal::ZERO);
    }
    let risk_notional = if inp.risk_budget_usdt > Decimal::ZERO {
        inp.risk_budget_usdt / unit_risk_pct
    } else {
        Decimal::ZERO
    };
    let bumped_risk_pct =
        inp.min_notional_usdt * unit_risk_pct / inp.equity_usdt * Decimal::new(100, 0);

    if inp.min_notional_usdt > inp.cap_notional_usdt {
        return infeasible(FeasibilityReason::MinNotionalAboveCap, risk_notional, bumped_risk_pct);
    }
    // Margin needed for the minimum notional at the leverage cap.
    if inp.max_leverage <= Decimal::ZERO
        || inp.min_notional_usdt / inp.max_leverage.max(Decimal::ONE) > inp.available_margin_usdt
    {
        return infeasible(FeasibilityReason::LeverageCapBinding, risk_notional, bumped_risk_pct);
    }
    if risk_notional < inp.min_notional_usdt && bumped_risk_pct > inp.hard_risk_cap_pct {
        return infeasible(
            FeasibilityReason::RiskSizeBelowMinNotional,
            risk_notional,
            bumped_risk_pct,
        );
    }
    let margin_cap_notional = inp.available_margin_usdt * inp.max_leverage.max(Decimal::ONE);
    let high = inp
        .cap_notional_usdt
        .min(margin_cap_notional)
        .min(risk_notional.max(inp.min_notional_usdt));
    SizingFeasibility {
        feasible: true,
        reason: FeasibilityReason::Feasible,
        risk_notional_usdt: risk_notional.round_dp(4),
        feasible_notional_low: inp.min_notional_usdt,
        feasible_notional_high: high.round_dp(4),
        bumped_risk_pct: bumped_risk_pct.round_dp(4),
    }
}

/// Cached rejection for one (symbol, side, setup). Re-evaluate only when
/// SL distance moves >10%, equity/cap changes, or 15 minutes pass —
/// evaluation backoff, not a symbol lockout: other sides/setups proceed.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CachedFeasibilityRejection {
    pub reason: FeasibilityReason,
    pub sl_dist_pct: f64,
    pub equity_usdt: Decimal,
    pub cap_notional_usdt: Decimal,
    /// Unified effective risk cap at rejection time; a changed cap
    /// (e.g. streak decay step) forces re-evaluation immediately.
    #[serde(default)]
    pub effective_cap_pct: Decimal,
    pub cached_at_unix: i64,
}

impl CachedFeasibilityRejection {
    pub fn should_reevaluate(
        &self,
        now_unix: i64,
        sl_dist_pct: f64,
        equity_usdt: Decimal,
        cap_notional_usdt: Decimal,
    ) -> bool {
        self.should_reevaluate_with_cap(now_unix, sl_dist_pct, equity_usdt, cap_notional_usdt, self.effective_cap_pct)
    }

    pub fn should_reevaluate_with_cap(
        &self,
        now_unix: i64,
        sl_dist_pct: f64,
        equity_usdt: Decimal,
        cap_notional_usdt: Decimal,
        effective_cap_pct: Decimal,
    ) -> bool {
        if now_unix.saturating_sub(self.cached_at_unix) >= 900 {
            return true;
        }
        if equity_usdt != self.equity_usdt
            || cap_notional_usdt != self.cap_notional_usdt
            || effective_cap_pct != self.effective_cap_pct
        {
            return true;
        }
        if self.sl_dist_pct > 0.0 && sl_dist_pct.is_finite() {
            let rel = (sl_dist_pct - self.sl_dist_pct).abs() / self.sl_dist_pct;
            if rel > 0.10 {
                return true;
            }
        } else {
            return true;
        }
        false
    }
}

#[derive(Debug, Default)]
pub struct FeasibilityCache {
    entries: HashMap<(String, Side, String), CachedFeasibilityRejection>,
}

impl FeasibilityCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_rejection(
        &mut self,
        symbol: &str,
        side: Side,
        setup_id: &str,
        rejection: CachedFeasibilityRejection,
    ) {
        if self.entries.len() >= 1024 {
            self.entries.clear();
        }
        self.entries
            .insert((symbol.to_string(), side, setup_id.to_string()), rejection);
    }

    pub fn clear(&mut self, symbol: &str, side: Side, setup_id: &str) {
        self.entries
            .remove(&(symbol.to_string(), side, setup_id.to_string()));
    }

    /// `Some(reason)` when a cached rejection still applies (skip this
    /// setup this cycle); `None` when it must be re-evaluated.
    pub fn active_rejection(
        &self,
        symbol: &str,
        side: Side,
        setup_id: &str,
        now_unix: i64,
        sl_dist_pct: f64,
        equity_usdt: Decimal,
        cap_notional_usdt: Decimal,
    ) -> Option<FeasibilityReason> {
        self.active_rejection_with_cap(symbol, side, setup_id, now_unix, sl_dist_pct, equity_usdt, cap_notional_usdt, Decimal::ZERO)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn active_rejection_with_cap(
        &self,
        symbol: &str,
        side: Side,
        setup_id: &str,
        now_unix: i64,
        sl_dist_pct: f64,
        equity_usdt: Decimal,
        cap_notional_usdt: Decimal,
        effective_cap_pct: Decimal,
    ) -> Option<FeasibilityReason> {
        let cached = self
            .entries
            .get(&(symbol.to_string(), side, setup_id.to_string()))?;
        let cap_cmp = if effective_cap_pct == Decimal::ZERO { cached.effective_cap_pct } else { effective_cap_pct };
        if cached.should_reevaluate_with_cap(now_unix, sl_dist_pct, equity_usdt, cap_notional_usdt, cap_cmp) {
            None
        } else {
            Some(cached.reason)
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inp() -> FeasibilityInputs {
        FeasibilityInputs {
            equity_usdt: Decimal::new(100, 0),
            risk_budget_usdt: Decimal::new(75, 2), // 0.75
            hard_risk_cap_pct: Decimal::new(75, 2),
            entry_price: Decimal::new(100, 0),
            hard_sl: Decimal::new(98, 0), // 2% SL
            min_notional_usdt: Decimal::new(5, 0),
            cap_notional_usdt: Decimal::new(150, 0),
            available_margin_usdt: Decimal::new(70, 0),
            max_leverage: Decimal::new(5, 0),
            friction_bps: 10.0,
        }
    }

    #[test]
    fn feasible_setup_reports_interval() {
        let f = check_sizing_feasibility(&inp());
        assert!(f.feasible, "{f:?}");
        assert_eq!(f.feasible_notional_low, Decimal::new(5, 0));
        assert!(f.feasible_notional_high >= f.feasible_notional_low);
    }

    #[test]
    fn wide_sl_same_pair_infeasible_tight_sl_feasible() {
        // Nano equity, hard cap 0.75%: wide-SL setup cannot bump to $5.
        let mut wide = inp();
        wide.equity_usdt = Decimal::new(539, 2);
        wide.risk_budget_usdt = Decimal::new(4, 2);
        wide.available_margin_usdt = Decimal::new(4, 0);
        wide.cap_notional_usdt = Decimal::new(16, 0);
        wide.hard_sl = Decimal::new(94, 0); // 6% SL: bump risk ~5.6% >> cap
        let f = check_sizing_feasibility(&wide);
        assert!(!f.feasible);
        assert_eq!(f.reason, FeasibilityReason::RiskSizeBelowMinNotional);
        // Same pair, tight-SL setup: bump risk within cap.
        let mut tight = wide;
        tight.hard_sl = Decimal::new(995, 1); // 0.5% SL
        tight.hard_risk_cap_pct = Decimal::new(1, 0);
        assert!(check_sizing_feasibility(&tight).feasible);
    }

    #[test]
    fn min_notional_above_cap_is_hard_block() {
        let mut i = inp();
        i.min_notional_usdt = Decimal::new(100, 0);
        i.cap_notional_usdt = Decimal::new(16, 0);
        assert_eq!(
            check_sizing_feasibility(&i).reason,
            FeasibilityReason::MinNotionalAboveCap
        );
    }

    #[test]
    fn cache_rechecks_only_on_triggers_and_is_per_setup() {
        let mut cache = FeasibilityCache::new();
        cache.record_rejection(
            "SOLUSDT",
            Side::Long,
            "breakout",
            CachedFeasibilityRejection {
                reason: FeasibilityReason::RiskSizeBelowMinNotional,
                sl_dist_pct: 0.06,
                equity_usdt: Decimal::new(539, 2),
                cap_notional_usdt: Decimal::new(16, 0),
                effective_cap_pct: Decimal::new(3375, 4),
                cached_at_unix: 1_000,
            },
        );
        let eq = Decimal::new(539, 2);
        let cap = Decimal::new(16, 0);
        // Still cached for same setup/side; other setup and side unaffected.
        assert!(cache
            .active_rejection("SOLUSDT", Side::Long, "breakout", 1_100, 0.061, eq, cap)
            .is_some());
        assert!(cache
            .active_rejection("SOLUSDT", Side::Long, "micro_consolidation", 1_100, 0.061, eq, cap)
            .is_none());
        assert!(cache
            .active_rejection("SOLUSDT", Side::Short, "breakout", 1_100, 0.061, eq, cap)
            .is_none());
        // SL moved >10% or 15 min elapsed => re-evaluate.
        assert!(cache
            .active_rejection("SOLUSDT", Side::Long, "breakout", 1_100, 0.05, eq, cap)
            .is_none());
        assert!(cache
            .active_rejection("SOLUSDT", Side::Long, "breakout", 1_901, 0.06, eq, cap)
            .is_none());
    }
}
