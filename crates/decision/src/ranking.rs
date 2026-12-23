//! Phase 5 ranking helpers (Adaptive Momentum overhaul).
//!
//! Deterministic, side-effect free. Fixes vs the audited ranking:
//! - Costs are SL-normalized (`cost_R = total_cost_bps / sl_dist_bps`); the
//!   arbitrary `0.25` factor from the opportunity layer is gone. A cost of
//!   X bps against a stop Y bps away consumes exactly X/Y of 1R.
//! - Funding is a *signed* cost: adverse funding penalizes, favourable
//!   funding credits (bounded, never more than half the other costs, so a
//!   funding credit alone can never manufacture edge).
//! - Negative net EV is a hard no-execute gate, not just a low score that a
//!   fused-score term can outvote in a tournament.
//! - Stage / extension penalties and tighter bounded session/symbol weights
//!   are explicit inputs with a full component breakdown for logging.

use domain::Side;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Momentum stage as classified upstream (Phase 3). `Unknown` is neutral so
/// callers without a classifier keep current behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MomentumStage {
    Early,
    Established,
    Exhausted,
    Unknown,
}

impl MomentumStage {
    /// Bounded stage multiplier. Exhausted is heavily penalized (practical
    /// no-chase) but not zero, so it stays visible in ranking logs.
    pub fn multiplier(self) -> f64 {
        match self {
            Self::Early => 1.05,
            Self::Established => 1.0,
            Self::Exhausted => 0.20,
            Self::Unknown => 1.0,
        }
    }
}

/// Bounds for learned session/symbol weights. Tighter than the historical
/// `[0.78, 1.18]` so a session/symbol can tilt ranking but never veto or
/// dominate it.
pub const SESSION_WEIGHT_MIN: f64 = 0.90;
pub const SESSION_WEIGHT_MAX: f64 = 1.10;
pub const SYMBOL_WEIGHT_MIN: f64 = 0.88;
pub const SYMBOL_WEIGHT_MAX: f64 = 1.10;

pub fn bounded_session_weight(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(SESSION_WEIGHT_MIN, SESSION_WEIGHT_MAX)
    } else {
        1.0
    }
}

pub fn bounded_symbol_weight(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(SYMBOL_WEIGHT_MIN, SYMBOL_WEIGHT_MAX)
    } else {
        1.0
    }
}

/// Decay a learned weight toward neutral 1.0 with a half-life, so stale
/// session/symbol evidence fades instead of demoting a pair forever.
/// `age_days`/`half_life_days` <= 0 (or non-finite) returns the bounded
/// weight unchanged.
pub fn decay_weight_toward_neutral(weight: f64, age_days: f64, half_life_days: f64) -> f64 {
    if !weight.is_finite() {
        return 1.0;
    }
    if !(age_days > 0.0) || !(half_life_days > 0.0) {
        return weight;
    }
    let keep = 0.5_f64.powf(age_days / half_life_days);
    1.0 + (weight - 1.0) * keep
}

/// Signed funding cost in bps over the expected holding period.
///
/// Convention: `funding_rate_bps` is the per-interval rate where a positive
/// rate means longs pay shorts. Long cost = +rate, short cost = -rate,
/// scaled by the expected number of funding intervals held (clamped to
/// `[0, 8]`). The result is signed: negative means a funding *credit*.
pub fn signed_funding_cost_bps(side: Side, funding_rate_bps: f64, expected_intervals: f64) -> f64 {
    if !funding_rate_bps.is_finite() {
        return 0.0;
    }
    let intervals = if expected_intervals.is_finite() {
        expected_intervals.clamp(0.0, 8.0)
    } else {
        0.0
    };
    let per_interval = match side {
        Side::Long => funding_rate_bps,
        Side::Short => -funding_rate_bps,
    };
    per_interval * intervals
}

/// All-in round-trip cost in bps. Funding credit (negative signed funding)
/// may offset at most half of the non-funding costs.
pub fn total_cost_bps(
    maker_fee_bps: f64,
    taker_fee_bps: f64,
    spread_bps: f64,
    slippage_bps: f64,
    signed_funding_bps: f64,
) -> f64 {
    let base = [maker_fee_bps, taker_fee_bps, spread_bps, slippage_bps]
        .iter()
        .map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 })
        .sum::<f64>();
    let funding = if signed_funding_bps.is_finite() {
        signed_funding_bps.max(-0.5 * base)
    } else {
        0.0
    };
    (base + funding).max(0.0)
}

/// Inputs for net-EV / ranking computation. All bps are relative to entry
/// price; `rr` is the gross reward:risk multiple (target distance / SL
/// distance) before costs.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct RankingInputs {
    pub side: Side,
    /// Calibrated win probability in `[0, 1]` (clamped).
    pub p_win: f64,
    /// Gross reward:risk multiple.
    pub rr: f64,
    /// Stop distance in bps of entry price. Must be > 0.
    pub sl_dist_bps: f64,
    pub maker_fee_bps: f64,
    pub taker_fee_bps: f64,
    pub spread_bps: f64,
    pub slippage_bps: f64,
    /// Per-interval funding rate in bps (positive = longs pay).
    pub funding_rate_bps: f64,
    /// Expected funding intervals held.
    pub funding_intervals: f64,
    pub stage: MomentumStage,
    /// Distance already travelled from VWAP/EMA anchor, in ATR units.
    pub extension_atr: f64,
    /// Liquidity quality in `[0, 1]` (1 = deep/tight).
    pub liquidity_quality: f64,
    /// Correlation penalty in `[0, 1]` (0 = uncorrelated with open book).
    pub correlation_penalty: f64,
    /// Regime/model uncertainty in `[0, 1]` ONLY (Gaby v2 §4): data
    /// uncertainty is the stale veto below; volatility uncertainty is
    /// already in ATR/SL distance and must not be counted again here.
    pub uncertainty: f64,
    /// Data stale/unusable: hard veto, never a score penalty.
    pub data_stale: bool,
    /// Raw learned weights; bounded internally.
    pub session_weight: f64,
    pub symbol_weight: f64,
}

impl RankingInputs {
    /// Neutral-penalty inputs for callers that only have EV ingredients.
    pub fn basic(side: Side, p_win: f64, rr: f64, sl_dist_bps: f64) -> Self {
        Self {
            side,
            p_win,
            rr,
            sl_dist_bps,
            maker_fee_bps: 0.0,
            taker_fee_bps: 0.0,
            spread_bps: 0.0,
            slippage_bps: 0.0,
            funding_rate_bps: 0.0,
            funding_intervals: 0.0,
            stage: MomentumStage::Unknown,
            extension_atr: 0.0,
            liquidity_quality: 1.0,
            correlation_penalty: 0.0,
            uncertainty: 0.0,
            data_stale: false,
            session_weight: 1.0,
            symbol_weight: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct RankingBreakdown {
    /// `p*rr - (1-p)` before costs.
    pub gross_ev_r: f64,
    pub signed_funding_bps: f64,
    pub total_cost_bps: f64,
    /// SL-normalized cost: `total_cost_bps / sl_dist_bps`.
    pub cost_r: f64,
    /// `gross_ev_r - cost_r`.
    pub net_ev_r: f64,
    pub stage_multiplier: f64,
    pub extension_multiplier: f64,
    pub liquidity_multiplier: f64,
    pub correlation_multiplier: f64,
    pub uncertainty_multiplier: f64,
    pub session_weight: f64,
    pub symbol_weight: f64,
    /// `net_ev_r` scaled by every multiplier. Negative EV stays negative:
    /// penalties can only shrink magnitude toward zero, never flip sign
    /// into a positive tournament score.
    pub ranking_score: f64,
}

/// Extension (anti-chase) multiplier: full credit up to 1.5 ATR from the
/// anchor, decaying linearly to a 0.30 floor at 3.5 ATR.
pub fn extension_multiplier(extension_atr: f64) -> f64 {
    if !extension_atr.is_finite() || extension_atr <= 1.5 {
        return 1.0;
    }
    let t = ((extension_atr - 1.5) / 2.0).clamp(0.0, 1.0);
    1.0 - 0.70 * t
}

fn unit(v: f64, default: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        default
    }
}

/// Full ranking breakdown, or `None` when the inputs cannot define an R
/// (non-positive/non-finite SL distance or RR). Callers must treat `None`
/// as no-execute (`SETUP_INVALID`), never as zero cost.
pub fn ranking_breakdown(inputs: &RankingInputs) -> Option<RankingBreakdown> {
    if !(inputs.sl_dist_bps > 0.0) || !inputs.sl_dist_bps.is_finite() {
        return None;
    }
    if !(inputs.rr > 0.0) || !inputs.rr.is_finite() || !inputs.p_win.is_finite() {
        return None;
    }
    let p = inputs.p_win.clamp(0.0, 1.0);
    let gross_ev_r = p * inputs.rr - (1.0 - p);
    let funding = signed_funding_cost_bps(inputs.side, inputs.funding_rate_bps, inputs.funding_intervals);
    let cost_bps = total_cost_bps(
        inputs.maker_fee_bps,
        inputs.taker_fee_bps,
        inputs.spread_bps,
        inputs.slippage_bps,
        funding,
    );
    let cost_r = cost_bps / inputs.sl_dist_bps;
    let net_ev_r = gross_ev_r - cost_r;

    let stage_multiplier = inputs.stage.multiplier();
    let extension_multiplier = extension_multiplier(inputs.extension_atr);
    // Liquidity/uncertainty tilt, bounded so they cannot zero a candidate
    // on their own (hard liquidity/spread gates live upstream).
    let liquidity_multiplier = 0.70 + 0.30 * unit(inputs.liquidity_quality, 1.0);
    let correlation_multiplier = 1.0 - 0.50 * unit(inputs.correlation_penalty, 0.0);
    let uncertainty_multiplier = 1.0 - 0.50 * unit(inputs.uncertainty, 0.0);
    let session_weight = bounded_session_weight(inputs.session_weight);
    let symbol_weight = bounded_symbol_weight(inputs.symbol_weight);

    let ranking_score = net_ev_r
        * stage_multiplier
        * extension_multiplier
        * liquidity_multiplier
        * correlation_multiplier
        * uncertainty_multiplier
        * session_weight
        * symbol_weight;

    Some(RankingBreakdown {
        gross_ev_r,
        signed_funding_bps: funding,
        total_cost_bps: cost_bps,
        cost_r,
        net_ev_r,
        stage_multiplier,
        extension_multiplier,
        liquidity_multiplier,
        correlation_multiplier,
        uncertainty_multiplier,
        session_weight,
        symbol_weight,
        ranking_score,
    })
}

/// Net EV in R units (SL-normalized costs), `None` on invalid inputs.
pub fn net_ev_r(inputs: &RankingInputs) -> Option<f64> {
    ranking_breakdown(inputs).map(|b| b.net_ev_r)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvGateVerdict {
    Execute,
    /// Net EV at or below the configured floor: hard no-execute.
    NegativeEv,
    /// Inputs cannot define an R (bad SL/RR/p): hard no-execute.
    InvalidInputs,
    /// Stale data: hard veto (uncertainty split, Gaby v2 §4).
    StaleData,
}

impl EvGateVerdict {
    pub fn allows_execution(self) -> bool {
        matches!(self, Self::Execute)
    }
    /// Stable no-trade reason code for funnel accounting.
    pub fn reason_code(self) -> &'static str {
        match self {
            Self::Execute => "APPROVED_FOR_RISK_GATEWAY",
            Self::NegativeEv => "NEGATIVE_EV",
            Self::InvalidInputs => "SETUP_INVALID",
            Self::StaleData => "STALE_DATA",
        }
    }
}

/// Negative-EV gate. `min_net_ev_r` defaults to 0.0 at call sites that want
/// the plain rule; a small positive floor (e.g. 0.05R) is a config choice.
pub fn ev_gate(inputs: &RankingInputs, min_net_ev_r: f64) -> (EvGateVerdict, Option<RankingBreakdown>) {
    if inputs.data_stale {
        return (EvGateVerdict::StaleData, ranking_breakdown(inputs));
    }
    match ranking_breakdown(inputs) {
        None => (EvGateVerdict::InvalidInputs, None),
        Some(b) => {
            let floor = if min_net_ev_r.is_finite() { min_net_ev_r } else { 0.0 };
            if b.net_ev_r <= floor {
                (EvGateVerdict::NegativeEv, Some(b))
            } else {
                (EvGateVerdict::Execute, Some(b))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> RankingInputs {
        let mut i = RankingInputs::basic(Side::Long, 0.5, 2.0, 100.0);
        i.maker_fee_bps = 2.0;
        i.taker_fee_bps = 5.0;
        i.spread_bps = 2.0;
        i.slippage_bps = 1.0;
        i
    }

    #[test]
    fn cost_is_sl_normalized_without_arbitrary_factor() {
        // 10 bps cost vs 100 bps stop = 0.10R exactly (not 0.25-scaled).
        let b = ranking_breakdown(&base()).unwrap();
        assert!((b.total_cost_bps - 10.0).abs() < 1e-9);
        assert!((b.cost_r - 0.10).abs() < 1e-9);
        assert!((b.gross_ev_r - 0.5).abs() < 1e-9);
        assert!((b.net_ev_r - 0.4).abs() < 1e-9);
        // Halving the stop doubles cost_R.
        let mut tight = base();
        tight.sl_dist_bps = 50.0;
        assert!((ranking_breakdown(&tight).unwrap().cost_r - 0.20).abs() < 1e-9);
    }

    #[test]
    fn funding_is_signed_both_directions() {
        // Positive funding: long pays, short receives.
        assert_eq!(signed_funding_cost_bps(Side::Long, 10.0, 1.0), 10.0);
        assert_eq!(signed_funding_cost_bps(Side::Short, 10.0, 1.0), -10.0);
        // Negative funding flips both.
        assert_eq!(signed_funding_cost_bps(Side::Long, -10.0, 2.0), -20.0);
        assert_eq!(signed_funding_cost_bps(Side::Short, -10.0, 2.0), 20.0);

        let mut adverse = base();
        adverse.funding_rate_bps = 10.0;
        adverse.funding_intervals = 1.0;
        let mut favourable = base();
        favourable.side = Side::Short;
        favourable.funding_rate_bps = 10.0;
        favourable.funding_intervals = 1.0;
        let neutral = ranking_breakdown(&base()).unwrap().net_ev_r;
        assert!(ranking_breakdown(&adverse).unwrap().net_ev_r < neutral);
        assert!(ranking_breakdown(&favourable).unwrap().net_ev_r > neutral);
    }

    #[test]
    fn funding_credit_is_bounded() {
        // Huge credit offsets at most half the 10 bps base cost.
        assert_eq!(total_cost_bps(2.0, 5.0, 2.0, 1.0, -1_000.0), 5.0);
    }

    #[test]
    fn negative_ev_never_executes_and_stays_negative_in_ranking() {
        let mut i = base();
        i.p_win = 0.30; // gross EV = 0.6 - 0.7 = -0.1R before costs
        let (verdict, b) = ev_gate(&i, 0.0);
        assert_eq!(verdict, EvGateVerdict::NegativeEv);
        assert!(!verdict.allows_execution());
        assert!(b.unwrap().ranking_score < 0.0);
        // Even max favourable weights cannot flip it positive.
        i.session_weight = 99.0;
        i.symbol_weight = 99.0;
        i.stage = MomentumStage::Early;
        assert!(ranking_breakdown(&i).unwrap().ranking_score < 0.0);
        // Positive-EV twin executes; a positive floor can still block it.
        let (v2, _) = ev_gate(&base(), 0.0);
        assert_eq!(v2, EvGateVerdict::Execute);
        let (v3, _) = ev_gate(&base(), 0.45);
        assert_eq!(v3, EvGateVerdict::NegativeEv);
    }

    #[test]
    fn invalid_inputs_are_no_execute() {
        let mut i = base();
        i.sl_dist_bps = 0.0;
        assert_eq!(ev_gate(&i, 0.0).0, EvGateVerdict::InvalidInputs);
        i.sl_dist_bps = 100.0;
        i.rr = f64::NAN;
        assert_eq!(ev_gate(&i, 0.0).0, EvGateVerdict::InvalidInputs);
    }

    #[test]
    fn stage_and_extension_penalties_apply() {
        let mut exhausted = base();
        exhausted.stage = MomentumStage::Exhausted;
        exhausted.extension_atr = 3.5;
        let b = ranking_breakdown(&exhausted).unwrap();
        assert!((b.stage_multiplier - 0.20).abs() < 1e-9);
        assert!((b.extension_multiplier - 0.30).abs() < 1e-9);
        assert!(b.ranking_score < ranking_breakdown(&base()).unwrap().ranking_score * 0.1);
        assert_eq!(extension_multiplier(1.5), 1.0);
        assert!((extension_multiplier(99.0) - 0.30).abs() < 1e-9);
    }

    #[test]
    fn weights_are_bounded_and_decay() {
        assert_eq!(bounded_session_weight(2.0), SESSION_WEIGHT_MAX);
        assert_eq!(bounded_session_weight(0.1), SESSION_WEIGHT_MIN);
        assert_eq!(bounded_symbol_weight(f64::NAN), 1.0);
        let decayed = decay_weight_toward_neutral(0.90, 30.0, 30.0);
        assert!((decayed - 0.95).abs() < 1e-9);
        assert_eq!(decay_weight_toward_neutral(0.90, 0.0, 30.0), 0.90);
    }
}

/// Uncertainty split (Gaby v2 §4). Only regime/model uncertainty enters the
/// score, once. Data uncertainty is a veto; volatility uncertainty is
/// already represented by ATR/SL distance (counting it again double-counts).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct UncertaintySplit {
    pub data_stale: bool,
    pub regime_model: f64,
    /// Carried for logging only; deliberately never applied as a penalty.
    pub volatility: f64,
}

impl UncertaintySplit {
    pub fn score_multiplier(&self) -> f64 {
        1.0 - 0.50 * unit(self.regime_model, 0.0)
    }
    pub fn is_veto(&self) -> bool {
        self.data_stale
    }
}

/// Net RR with costs counted exactly once (Gaby v2 §4): the separate
/// fee-drag veto is removed because fees/spread/slippage/funding already
/// live inside `net_target`. The only veto from this family is
/// `net_target <= 0` (no mathematical edge), surfaced via `ev_gate`.
/// Returns `(net_target_bps, net_rr)`; `None` on invalid SL/RR.
pub fn net_rr(inputs: &RankingInputs) -> Option<(f64, f64)> {
    let b = ranking_breakdown(inputs)?;
    let net_target_bps = inputs.rr * inputs.sl_dist_bps - b.total_cost_bps;
    Some((net_target_bps, net_target_bps / inputs.sl_dist_bps))
}

/// Weighted confluence (Gaby v2 §4): independent sources contribute
/// weighted score components instead of an AND of vetoes. A missing/weak
/// source lowers the score; it does not block. Scores are 0..=100,
/// weights positive; result normalized to 0..=100. Empty => 0.
pub fn weighted_confluence(components: &[(f64, f64)]) -> f64 {
    let mut num = 0.0;
    let mut den = 0.0;
    for (score, weight) in components {
        if score.is_finite() && weight.is_finite() && *weight > 0.0 {
            num += score.clamp(0.0, 100.0) * weight;
            den += weight;
        }
    }
    if den > 0.0 { num / den } else { 0.0 }
}

/// Cap-relative liquidity feasibility (Gaby v2 §2.3), replacing absolute
/// 24h-volume floors: what must be protected is execution at the tier's
/// notional cap, not institutional size. Returns the first failing reason
/// code, or `None` when feasible.
pub fn cap_relative_liquidity_rejection(
    depth_25bps_usdt: f64,
    spread_bps: f64,
    slippage_bps_at_cap: f64,
    quote_volume_24h_usdt: f64,
    cap_notional_usdt: f64,
) -> Option<&'static str> {
    if !(cap_notional_usdt > 0.0) || !cap_notional_usdt.is_finite() {
        return Some("LOW_LIQUIDITY");
    }
    if !depth_25bps_usdt.is_finite() || depth_25bps_usdt < 10.0 * cap_notional_usdt {
        return Some("LOW_LIQUIDITY");
    }
    if !spread_bps.is_finite() || spread_bps > 15.0 {
        return Some("SPREAD_TOO_WIDE");
    }
    if !slippage_bps_at_cap.is_finite() || slippage_bps_at_cap > 8.0 {
        return Some("LOW_LIQUIDITY");
    }
    // Sanity floor only: pair is not totally dead relative to our size.
    if !quote_volume_24h_usdt.is_finite() || quote_volume_24h_usdt < 200.0 * cap_notional_usdt {
        return Some("LOW_LIQUIDITY");
    }
    None
}

#[cfg(test)]
mod v2_tests {
    use super::*;

    #[test]
    fn uncertainty_split_veto_vs_penalty_vs_ignored() {
        let stale = UncertaintySplit { data_stale: true, regime_model: 0.0, volatility: 0.0 };
        assert!(stale.is_veto());
        let model = UncertaintySplit { data_stale: false, regime_model: 0.6, volatility: 0.0 };
        assert!((model.score_multiplier() - 0.70).abs() < 1e-9);
        // Volatility uncertainty changes nothing (already in ATR/SL).
        let vol = UncertaintySplit { data_stale: false, regime_model: 0.6, volatility: 1.0 };
        assert_eq!(vol.score_multiplier(), model.score_multiplier());
        // Stale vetoes at the gate even with great EV.
        let mut i = RankingInputs::basic(Side::Long, 0.9, 3.0, 100.0);
        i.data_stale = true;
        assert_eq!(ev_gate(&i, 0.0).0, EvGateVerdict::StaleData);
    }

    #[test]
    fn net_rr_counts_costs_once() {
        let mut i = RankingInputs::basic(Side::Long, 0.5, 2.0, 100.0);
        i.maker_fee_bps = 2.0; i.taker_fee_bps = 5.0; i.spread_bps = 2.0; i.slippage_bps = 1.0;
        let (net_target, net_rr) = net_rr(&i).unwrap();
        assert!((net_target - 190.0).abs() < 1e-9);
        assert!((net_rr - 1.9).abs() < 1e-9);
        // No separate fee-drag veto: high cost share alone does not block
        // when net EV is still positive.
        let mut tight = i;
        tight.sl_dist_bps = 40.0; // cost = 25% of 1R, old fee-drag veto zone
        tight.p_win = 0.6;
        assert_eq!(ev_gate(&tight, 0.0).0, EvGateVerdict::Execute);
    }

    #[test]
    fn confluence_is_weighted_not_and() {
        // One dead source lowers but does not zero the score.
        let s = weighted_confluence(&[(90.0, 2.0), (80.0, 1.0), (0.0, 1.0)]);
        assert!((s - 65.0).abs() < 1e-9);
        assert_eq!(weighted_confluence(&[]), 0.0);
    }

    #[test]
    fn liquidity_is_relative_to_cap_not_absolute_volume() {
        // Nano cap $16: pair with $10k depth and $100k 24h volume passes,
        // though it would fail an absolute 25M floor.
        assert_eq!(cap_relative_liquidity_rejection(10_000.0, 5.0, 3.0, 100_000.0, 16.0), None);
        assert_eq!(cap_relative_liquidity_rejection(100.0, 5.0, 3.0, 100_000.0, 16.0), Some("LOW_LIQUIDITY"));
        assert_eq!(cap_relative_liquidity_rejection(10_000.0, 20.0, 3.0, 100_000.0, 16.0), Some("SPREAD_TOO_WIDE"));
        assert_eq!(cap_relative_liquidity_rejection(10_000.0, 5.0, 3.0, 1_000.0, 16.0), Some("LOW_LIQUIDITY"));
    }
}
