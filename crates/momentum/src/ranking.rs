//! Risk-adjusted opportunity ranking.
//!
//! Replaces the stacked uncertainty / RR / cost / confluence vetoes with one
//! continuous score in which execution cost is counted exactly once (inside
//! the net target). The only economic vetoes left are mathematical:
//! net target <= 0, or net RR below the configured floor.

use crate::entry::{EntrySignal, SetupKind};
use crate::momentum::MomentumClass;
use crate::reasons::NoTradeReason;
use crate::types::{clamp01, ramp, Side};

/// Execution cost in bps, counted once. Funding only counts when it works
/// against the trade direction over the expected holding horizon.
#[derive(Debug, Clone, Copy, Default)]
pub struct CostBps {
    pub taker_fee_bps_round_trip: f64,
    pub spread_bps: f64,
    pub slippage_bps_at_cap: f64,
    pub funding_adverse_bps: f64, // >= 0; caller zeroes favourable funding
}

impl CostBps {
    pub fn total(&self) -> f64 {
        self.taker_fee_bps_round_trip.max(0.0)
            + self.spread_bps.max(0.0)
            + self.slippage_bps_at_cap.max(0.0)
            + self.funding_adverse_bps.max(0.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RankingInput {
    pub d15: f64,               // signed along side, ATR units
    pub acceleration_atr: f64,  // signed along side
    pub efficiency30: f64,      // 0..1
    pub rvol15: f64,
    /// Distance from price to trigger, as a fraction of the setup's
    /// anti-chase allowance (0 = at trigger, 1 = at the chase limit).
    pub entry_distance_frac: f64,
    /// Gross target distance in bps (e.g. min(1.5*ATR%, next liquidity
    /// level), caller's estimate), before costs.
    pub gross_target_bps: f64,
    pub sl_distance_bps: f64,
    pub cost: CostBps,
    /// depth_25bps / cap_notional.
    pub depth_multiple_of_cap: f64,
    /// ATR% percentile within the current universe, 0..1.
    pub atr_pct_percentile: f64,
    /// Regime/model uncertainty 0..1. This is the ONLY uncertainty that
    /// enters the score: data uncertainty is the stale-data veto, and
    /// volatility uncertainty is already in ATR/SL distance.
    pub regime_uncertainty: f64,
    /// Volatility uncertainty: accepted for logging, **deliberately not
    /// scored** — it is already represented by ATR/SL distance, and
    /// counting it again is the double-count v2 §4 removes.
    pub volatility_uncertainty: f64,
    /// Weighted confluence 0..1 (independent sources averaged by weight,
    /// never an AND of indicators). See `weighted_confluence`.
    pub confluence: f64,
    /// Data age; stale data is a hard veto, not a score penalty.
    pub data_age_ms: i64,
    /// Open positions already in this correlation cluster (Alfi supplies).
    pub cluster_positions_open: u32,
    pub class: MomentumClass,
}

#[derive(Debug, Clone, Copy)]
pub struct RankingConfig {
    pub w_momentum: f64,
    pub w_acceleration: f64,
    pub w_efficiency: f64,
    pub w_rvol: f64,
    pub w_entry_distance: f64,
    pub w_net_rr: f64,
    pub w_liquidity: f64,
    pub w_vol_suitability: f64,
    pub w_cost: f64,
    pub w_confluence: f64,
    pub max_data_age_ms: i64,
    pub min_net_rr: f64,
    pub penalty_exhausted: f64,
    pub penalty_regime_uncertainty: f64, // multiplied by uncertainty 0..1
    pub penalty_per_cluster_position: f64,
    /// If LONG and SHORT scores for one symbol differ by less than this,
    /// the symbol is chopping: penalise the winner instead of treating
    /// both directions as opportunities.
    pub chop_margin: f64,
    pub chop_penalty: f64,
}

impl Default for RankingConfig {
    fn default() -> Self {
        // Weights sum to 100. Starting point for sensitivity analysis.
        Self {
            w_momentum: 15.0,
            w_acceleration: 10.0,
            w_efficiency: 10.0,
            w_rvol: 10.0,
            w_entry_distance: 10.0,
            w_net_rr: 15.0,
            w_liquidity: 10.0,
            w_vol_suitability: 5.0,
            w_cost: 5.0,
            w_confluence: 10.0,
            max_data_age_ms: 10_000,
            min_net_rr: 1.0,
            penalty_exhausted: 30.0,
            penalty_regime_uncertainty: 10.0,
            penalty_per_cluster_position: 10.0,
            chop_margin: 5.0,
            chop_penalty: 10.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoreBreakdown {
    pub total: f64, // 0..100 after penalties, floored at 0
    pub momentum: f64,
    pub acceleration: f64,
    pub efficiency: f64,
    pub rvol: f64,
    pub entry_distance: f64,
    pub net_rr_component: f64,
    pub liquidity: f64,
    pub vol_suitability: f64,
    pub cost_component: f64,
    pub confluence_component: f64,
    pub penalties: f64,
    pub net_target_bps: f64,
    pub net_rr: f64,
}

/// Volatility suitability: inverted-U over the ATR% percentile. Too quiet
/// and fees eat the move; too wild and slippage/SL dominate. Peak plateau
/// at the 40th-80th percentile.
fn vol_suitability(percentile: f64) -> f64 {
    let p = clamp01(percentile);
    if p < 0.4 {
        ramp(p, 0.05, 0.4)
    } else if p <= 0.8 {
        1.0
    } else {
        1.0 - ramp(p, 0.8, 0.99)
    }
}

/// Weighted confluence: sources `(weight, value 0..1)` averaged by
/// weight. One absent/zero source lowers the score; it never vetoes
/// (the old AND-of-indicators behaviour). Empty input = neutral 0.5.
pub fn weighted_confluence(sources: &[(f64, f64)]) -> f64 {
    let total_weight: f64 = sources.iter().map(|(w, _)| w.max(0.0)).sum();
    if total_weight <= 0.0 {
        return 0.5;
    }
    clamp01(
        sources
            .iter()
            .map(|(w, v)| w.max(0.0) * clamp01(*v))
            .sum::<f64>()
            / total_weight,
    )
}

pub fn score(input: &RankingInput, cfg: &RankingConfig) -> Result<ScoreBreakdown, NoTradeReason> {
    if input.data_age_ms > cfg.max_data_age_ms {
        return Err(NoTradeReason::StaleData);
    }
    let cost_bps = input.cost.total();
    let net_target_bps = input.gross_target_bps - cost_bps;
    if !(net_target_bps > 0.0) {
        return Err(NoTradeReason::NetTargetNonPositive);
    }
    if !(input.sl_distance_bps > 0.0) {
        return Err(NoTradeReason::SlTooWide);
    }
    let net_rr = net_target_bps / input.sl_distance_bps;
    if net_rr < cfg.min_net_rr {
        return Err(NoTradeReason::RrTooLow);
    }

    let momentum = cfg.w_momentum * ramp(input.d15, 0.0, 3.0);
    let acceleration = cfg.w_acceleration * ramp(input.acceleration_atr, -0.2, 0.8);
    let efficiency = cfg.w_efficiency * clamp01(input.efficiency30);
    let rvol = cfg.w_rvol * ramp(input.rvol15, 0.5, 3.0);
    let entry_distance = cfg.w_entry_distance * (1.0 - clamp01(input.entry_distance_frac));
    let net_rr_component = cfg.w_net_rr * ramp(net_rr, cfg.min_net_rr, 2.5);
    let liquidity = cfg.w_liquidity * ramp(input.depth_multiple_of_cap, 10.0, 100.0);
    let vol = cfg.w_vol_suitability * vol_suitability(input.atr_pct_percentile);
    // Cost component rewards cheap execution relative to the gross target.
    let cost_component = cfg.w_cost * (1.0 - clamp01(cost_bps / input.gross_target_bps.max(1.0)));

    let mut penalties = cfg.penalty_regime_uncertainty * clamp01(input.regime_uncertainty)
        + cfg.penalty_per_cluster_position * input.cluster_positions_open as f64;
    if input.class == MomentumClass::Exhausted {
        penalties += cfg.penalty_exhausted;
    }

    let confluence_component = cfg.w_confluence * clamp01(input.confluence);
    let raw = momentum + acceleration + efficiency + rvol + entry_distance + net_rr_component
        + liquidity + vol + cost_component + confluence_component;
    Ok(ScoreBreakdown {
        total: (raw - penalties).max(0.0),
        momentum,
        acceleration,
        efficiency,
        rvol,
        entry_distance,
        net_rr_component,
        liquidity,
        vol_suitability: vol,
        cost_component,
        confluence_component,
        penalties,
        net_target_bps,
        net_rr,
    })
}

#[derive(Debug, Clone)]
pub struct RankedCandidate {
    pub signal: EntrySignal,
    pub score: ScoreBreakdown,
}

/// Score every candidate, drop economic vetoes (returning their reasons for
/// the funnel log), and sort best-first. Deterministic tie-break:
/// score desc, then symbol, side, setup.
pub fn rank(
    candidates: Vec<(EntrySignal, RankingInput)>,
    cfg: &RankingConfig,
) -> (Vec<RankedCandidate>, Vec<(String, Side, SetupKind, NoTradeReason)>) {
    let mut ranked = Vec::new();
    let mut rejected = Vec::new();
    for (signal, input) in candidates {
        match score(&input, cfg) {
            Ok(s) => ranked.push(RankedCandidate { signal, score: s }),
            Err(reason) => rejected.push((signal.symbol.clone(), signal.side, signal.setup, reason)),
        }
    }
    ranked.sort_by(|a, b| {
        b.score
            .total
            .partial_cmp(&a.score.total)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.signal.symbol.cmp(&b.signal.symbol))
            .then_with(|| crate::types::side_as_str(a.signal.side).cmp(crate::types::side_as_str(b.signal.side)))
            .then_with(|| a.signal.setup.as_str().cmp(b.signal.setup.as_str()))
    });
    (ranked, rejected)
}

/// Pick the winning direction for one symbol (One-Way account). Returns the
/// side and the score to use, with the chop penalty applied when both
/// directions look equally good.
pub fn choose_direction(
    long_score: Option<f64>,
    short_score: Option<f64>,
    cfg: &RankingConfig,
) -> Option<(Side, f64)> {
    match (long_score, short_score) {
        (Some(l), Some(s)) => {
            let (side, best) = if l >= s { (Side::Long, l) } else { (Side::Short, s) };
            let adjusted = if (l - s).abs() < cfg.chop_margin {
                (best - cfg.chop_penalty).max(0.0)
            } else {
                best
            };
            Some((side, adjusted))
        }
        (Some(l), None) => Some((Side::Long, l)),
        (None, Some(s)) => Some((Side::Short, s)),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> RankingInput {
        RankingInput {
            d15: 2.0,
            acceleration_atr: 0.4,
            efficiency30: 0.65,
            rvol15: 2.2,
            entry_distance_frac: 0.3,
            gross_target_bps: 120.0,
            sl_distance_bps: 60.0,
            cost: CostBps {
                taker_fee_bps_round_trip: 10.0,
                spread_bps: 4.0,
                slippage_bps_at_cap: 3.0,
                funding_adverse_bps: 0.0,
            },
            depth_multiple_of_cap: 60.0,
            atr_pct_percentile: 0.6,
            regime_uncertainty: 0.2,
            volatility_uncertainty: 0.5,
            confluence: 0.7,
            data_age_ms: 500,
            cluster_positions_open: 0,
            class: MomentumClass::Established,
        }
    }

    #[test]
    fn weights_sum_to_100() {
        let c = RankingConfig::default();
        let sum = c.w_momentum + c.w_acceleration + c.w_efficiency + c.w_rvol
            + c.w_entry_distance + c.w_net_rr + c.w_liquidity + c.w_vol_suitability + c.w_cost
            + c.w_confluence;
        assert!((sum - 100.0).abs() < 1e-12);
    }

    #[test]
    fn cost_counted_once_inside_net_target() {
        let s = score(&input(), &RankingConfig::default()).unwrap();
        // 120 gross - (10+4+3+0) cost = 103 net; RR = 103/60.
        assert!((s.net_target_bps - 103.0).abs() < 1e-9);
        assert!((s.net_rr - 103.0 / 60.0).abs() < 1e-9);
        assert!(s.total > 50.0 && s.total <= 100.0);
    }

    #[test]
    fn economic_vetoes_are_mathematical() {
        let cfg = RankingConfig::default();
        let mut eaten = input();
        eaten.gross_target_bps = 15.0; // costs 17 > target
        assert_eq!(score(&eaten, &cfg), Err(NoTradeReason::NetTargetNonPositive));
        let mut bad_rr = input();
        bad_rr.sl_distance_bps = 200.0; // net RR 0.515 < 1.0
        assert_eq!(score(&bad_rr, &cfg), Err(NoTradeReason::RrTooLow));
    }

    #[test]
    fn uncertainty_is_penalty_not_veto() {
        let cfg = RankingConfig::default();
        let calm = score(&input(), &cfg).unwrap();
        let mut unsure = input();
        unsure.regime_uncertainty = 1.0;
        let unsure = score(&unsure, &cfg).unwrap();
        // Still scored (no veto), just 8 points lower (0.8 * 10).
        assert!((calm.total - unsure.total - 8.0).abs() < 1e-9);
    }

    #[test]
    fn exhausted_and_cluster_penalties_apply() {
        let cfg = RankingConfig::default();
        let base = score(&input(), &cfg).unwrap();
        let mut i = input();
        i.class = MomentumClass::Exhausted;
        i.cluster_positions_open = 1;
        let penalised = score(&i, &cfg).unwrap();
        assert!((base.total - penalised.total - 40.0).abs() < 1e-9);
    }

    #[test]
    fn choose_direction_chop_penalty() {
        let cfg = RankingConfig::default();
        // Clear winner: no penalty.
        assert_eq!(choose_direction(Some(80.0), Some(40.0), &cfg), Some((Side::Long, 80.0)));
        // Both directions strong: chop, winner penalised.
        assert_eq!(choose_direction(Some(80.0), Some(78.0), &cfg), Some((Side::Long, 70.0)));
        assert_eq!(choose_direction(None, Some(55.0), &cfg), Some((Side::Short, 55.0)));
        assert_eq!(choose_direction(None, None, &cfg), None);
    }

    #[test]
    fn uncertainty_split_no_double_count_and_stale_veto() {
        let cfg = RankingConfig::default();
        let base = score(&input(), &cfg).unwrap();
        // Volatility uncertainty must not move the score (already in ATR/SL).
        let mut vol = input();
        vol.volatility_uncertainty = 1.0;
        assert_eq!(score(&vol, &cfg).unwrap().total, base.total);
        // Stale data is a veto, not a penalty.
        let mut stale = input();
        stale.data_age_ms = 60_000;
        assert_eq!(score(&stale, &cfg), Err(NoTradeReason::StaleData));
        // Confluence is weighted, not AND: one zero source still scores.
        assert!(weighted_confluence(&[(1.0, 0.0), (1.0, 1.0)]) > 0.0);
        assert_eq!(weighted_confluence(&[]), 0.5);
    }

    #[test]
    fn vol_suitability_inverted_u() {
        assert!(vol_suitability(0.6) > vol_suitability(0.05));
        assert!(vol_suitability(0.6) > vol_suitability(0.99));
        assert_eq!(vol_suitability(0.6), 1.0);
    }
}
