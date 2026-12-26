use adaptive_learning::AdaptiveLearningEngine;
use chrono::{DateTime, Utc};
use domain::{OperationalMode, RiskHardLimits, Side, Symbol, TradeThesis};
use entry_intelligence::{EntryTimingAssessment, EntryTimingVerdict};
use liquidity::LiquidityAnalysis;
use prediction::MultiScenarioPrediction;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use strategy::{is_range_or_reversal_strategy, SetupGrade, StrategySignal, GRADE_B_CONFLUENCE_MIN};
use utoipa::ToSchema;
use uuid::Uuid;

pub mod ranking;
pub use ranking::{
    bounded_session_weight, bounded_symbol_weight, decay_weight_toward_neutral, ev_gate,
    extension_multiplier, net_ev_r, ranking_breakdown, signed_funding_cost_bps, total_cost_bps,
    EvGateVerdict, MomentumStage, RankingBreakdown, RankingInputs,
};
pub use ranking::{
    cap_relative_liquidity_rejection, net_rr, weighted_confluence, UncertaintySplit,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TradeAction {
    EnterLong,
    EnterShort,
    Wait,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DecisionOutput {
    pub decision_id: Uuid,
    pub symbol: Symbol,
    pub action: TradeAction,
    pub reason_code: String,
    pub explanation: String,
    pub fused_score_0_100: f64,
    pub uncertainty_score: f64,
    pub strategy_id: Option<String>,
    pub thesis: Option<TradeThesis>,
    pub attribution: serde_json::Value,
    pub decided_at: DateTime<Utc>,
}

/// Effective uncertainty ceiling for entry. v12: identical in every mode
/// (the old Selective `* 0.85` tightening was removed by operator choice).
pub fn effective_max_uncertainty(_mode: OperationalMode, limits: &RiskHardLimits) -> f64 {
    limits.max_uncertainty_for_entry
}

/// Trading Eligibility Engine + Weighted Evidence Fusion + Signal Conflict Resolution (PRD Doc 01 & 05).
/// Embodies Fundamental Intelligence #2 ("Knowing when to wait") and #5 ("Knowing when it is wrong").
#[allow(clippy::too_many_arguments)]
pub fn evaluate_entry_decision(
    symbol: &Symbol,
    mode: OperationalMode,
    limits: &RiskHardLimits,
    signal: Option<&StrategySignal>,
    timing: Option<&EntryTimingAssessment>,
    prediction: &MultiScenarioPrediction,
    liquidity: &LiquidityAnalysis,
    learning: &AdaptiveLearningEngine,
    estimated_rr: Decimal,
    funding_cost_bps: f64,
    maker_fee_bps: f64,
    taker_fee_bps: f64,
) -> DecisionOutput {
    evaluate_entry_decision_full(
        symbol,
        mode,
        limits,
        signal,
        timing,
        prediction,
        liquidity,
        learning,
        estimated_rr,
        funding_cost_bps,
        maker_fee_bps,
        taker_fee_bps,
        None,
        None,
    )
}

/// Full entry eligibility gate adding:
/// - Account-notional-aware slippage (`liquidity.effective_slippage_bps()`)
/// - Fee-to-Risk Ratio Guard (`FEE_DRAG_TOO_HIGH`: prevents tight SLs where fees eat >18% of 1R)
/// - Pre-Funding Window Guard (`PRE_FUNDING_COST_WAIT`: defers entries <= 15m before expensive funding payout)
#[allow(clippy::too_many_arguments)]
pub fn evaluate_entry_decision_full(
    symbol: &Symbol,
    mode: OperationalMode,
    limits: &RiskHardLimits,
    signal: Option<&StrategySignal>,
    timing: Option<&EntryTimingAssessment>,
    prediction: &MultiScenarioPrediction,
    liquidity: &LiquidityAnalysis,
    learning: &AdaptiveLearningEngine,
    estimated_rr: Decimal,
    funding_cost_bps: f64,
    maker_fee_bps: f64,
    taker_fee_bps: f64,
    sl_dist_bps: Option<f64>,
    secs_to_next_funding: Option<i64>,
) -> DecisionOutput {
    let now = Utc::now();
    let make_wait = |code: &str, explanation: String, attr: serde_json::Value| DecisionOutput {
        decision_id: Uuid::new_v4(),
        symbol: symbol.clone(),
        action: TradeAction::Wait,
        reason_code: code.to_string(),
        explanation,
        fused_score_0_100: 0.0,
        uncertainty_score: prediction.uncertainty_score,
        strategy_id: signal.map(|s| s.strategy_id.clone()),
        thesis: None,
        attribution: attr,
        decided_at: now,
    };

    // 1. Operational Mode Eligibility
    if !mode.allows_new_entries() || limits.kill_switch_enabled {
        return make_wait(
            "MODE_BLOCKS_ENTRY",
            format!(
                "Operational mode {:?} (kill_switch={}) prohibits opening new positions",
                mode, limits.kill_switch_enabled
            ),
            serde_json::json!({ "mode": mode, "kill_switch": limits.kill_switch_enabled }),
        );
    }

    // 2. Uncertainty Intelligence Gate (with Strategy-Aware Sideways/Transition Adjustment)
    // Preserves ALL shock, liquidity-trap, Hawkes cascade, and trend-flow conflict penalties unconditionally,
    // while preventing Sideways/Transition range/sweep/squeeze strategies from being falsely blocked solely
    // because the 3-state directional prior assigns high weight to `sideways_consolidation`.
    // v12 baseline: Selective mode no longer tightens the uncertainty
    // ceiling (0.55 stays 0.55, not 0.4675). Mode still gates via fused
    // score / grade rules below; uncertainty uses the operator limit as-is.
    let max_uncert = effective_max_uncertainty(mode, limits);
    let has_hard_uncertainty_penalty = prediction.evidence_notes.iter().any(|n| {
        n.contains("Market shock")
            || n.contains("microstructure/liquidity uncertainty")
            || n.contains("liquidation cascade")
            || n.contains("Signal conflict")
    });
    let eff_uncertainty = if let Some(sig) = signal {
        if is_range_or_reversal_strategy(&sig.strategy_id)
            && matches!(
                sig.regime,
                domain::MarketRegime::Sideways | domain::MarketRegime::Transition
            )
            && prediction.scenarios.sideways_consolidation >= 0.40
            && !has_hard_uncertainty_penalty
            && sig.confluence_score_0_100 >= GRADE_B_CONFLUENCE_MIN
        {
            let conf_factor =
                ((sig.confluence_score_0_100 - GRADE_B_CONFLUENCE_MIN) / 44.0).clamp(0.0, 1.0);
            let sideways_relief = 0.08 + 0.10 * conf_factor; // bounded max 0.18 relief when zero shock/trap/conflict
            (prediction.uncertainty_score - sideways_relief).max(0.18)
        } else {
            prediction.uncertainty_score
        }
    } else {
        prediction.uncertainty_score
    };
    // The trend breakout carries its own tested entry rules. The 5m scenario
    // model behind uncertainty/fused score/grade is not calibrated for a
    // 1h trend and would veto it exactly when price moves; mode, cost,
    // funding, spread, suspension, risk and sizing gates still apply.
    let is_trend = signal.is_some_and(|s| strategy::is_trend_breakout_strategy(&s.strategy_id));
    if !is_trend && eff_uncertainty > max_uncert {
        return make_wait(
            "HIGH_UNCERTAINTY_WAIT",
            format!(
                "Uncertainty {:.2} exceeds threshold {:.2}; choosing WAIT over low-conviction bet",
                eff_uncertainty, max_uncert
            ),
            serde_json::json!({
                "uncertainty": prediction.uncertainty_score,
                "effective_uncertainty": eff_uncertainty,
                "max_uncertainty": max_uncert,
                "notes": prediction.evidence_notes
            }),
        );
    }

    // 3. Spread & Hidden Cost Filter (Crisis Scenario #10 & #13)
    if liquidity.spread_widened {
        return make_wait(
            "SPREAD_WIDENED_WAIT",
            format!(
                "Spread widened abnormally ({:.2} bps); deferring entry to avoid execution drag",
                liquidity.spread_bps
            ),
            serde_json::json!({ "spread_bps": liquidity.spread_bps }),
        );
    }
    // Directional funding cost: Longs pay positive funding; Shorts pay negative funding!
    let directional_funding_cost_bps = match signal.map(|s| s.side) {
        Some(Side::Long) => funding_cost_bps.max(0.0),
        Some(Side::Short) => (-funding_cost_bps).max(0.0),
        None => funding_cost_bps.abs(),
    };
    // Pre-Funding Window Guard: avoid entering right before an expensive 8h funding payout (<= 15 min)
    if let Some(secs_left) = secs_to_next_funding {
        if (0..=900).contains(&secs_left) && directional_funding_cost_bps >= 5.0 {
            return make_wait(
                "PRE_FUNDING_COST_WAIT",
                format!(
                    "Adverse funding ({:.1} bps) settles in {}s (<= 15m); waiting until post-funding window",
                    directional_funding_cost_bps, secs_left
                ),
                serde_json::json!({
                    "secs_to_next_funding": secs_left,
                    "directional_funding_cost_bps": directional_funding_cost_bps
                }),
            );
        }
    }
    let eff_slippage_bps = liquidity.effective_slippage_bps();
    // Entry rests as a maker (GTX) limit order and the protective exit pays taker,
    // so charge each leg at the rate it actually pays: maker entry + taker exit.
    let total_roundtrip_cost_bps =
        maker_fee_bps + taker_fee_bps + liquidity.spread_bps + eff_slippage_bps + directional_funding_cost_bps;
    if total_roundtrip_cost_bps > 35.0 {
        return make_wait(
            "HIDDEN_COST_TOO_HIGH",
            format!(
                "Estimated all-in cost {:.1} bps (fees+spread+slippage {:.1}bps+directional funding {:.1}bps) erodes edge",
                total_roundtrip_cost_bps, eff_slippage_bps, directional_funding_cost_bps
            ),
            serde_json::json!({
                "total_cost_bps": total_roundtrip_cost_bps,
                "effective_slippage_bps": eff_slippage_bps,
                "directional_funding_cost_bps": directional_funding_cost_bps
            }),
        );
    }
    // Fee-to-Risk Ratio Guard (crucial on Nano/Micro accounts): reject tight SLs where fees/spread consume >18% of 1R!
    if let Some(sl_bps) = sl_dist_bps {
        if sl_bps > 0.0 {
            let cost_to_risk = total_roundtrip_cost_bps / sl_bps;
            if cost_to_risk > 0.18 {
                return make_wait(
                    "FEE_DRAG_TOO_HIGH",
                    format!(
                        "Round-trip cost {:.1} bps consumes {:.1}% of 1R (SL {:.1} bps > 18% fee-drag ceiling)",
                        total_roundtrip_cost_bps,
                        cost_to_risk * 100.0,
                        sl_bps
                    ),
                    serde_json::json!({
                        "total_cost_bps": total_roundtrip_cost_bps,
                        "sl_dist_bps": sl_bps,
                        "cost_to_risk_pct": cost_to_risk * 100.0
                    }),
                );
            }
        }
    }

    // 4. Signal existence & Adaptive Learning decay gate
    let Some(sig) = signal else {
        return make_wait(
            "NO_VALID_SIGNAL",
            "No regime-matched quantitative strategy produced an actionable signal".into(),
            serde_json::json!({ "regime": prediction.regime, "scenarios": prediction.scenarios }),
        );
    };
    if learning.is_strategy_suspended(&sig.strategy_id) {
        return make_wait(
            "STRATEGY_SUSPENDED_DECAY",
            format!("Strategy '{}' is suspended due to statistical decay", sig.strategy_id),
            serde_json::json!({ "strategy_id": sig.strategy_id }),
        );
    }
    // Grade B reduced-risk probes are ONLY permitted in healthy Opportunity mode;
    // during Selective / Defensive modes (drawdown or losing streak), enforce Grade A exclusively!
    if !is_trend && sig.setup_grade == SetupGrade::GradeB && mode != OperationalMode::Opportunity {
        return make_wait(
            "GRADE_B_BLOCKED_IN_CAUTIOUS_MODE",
            format!(
                "Grade B setup (confluence {:.0}/100) deferred in {:?} mode; only Grade A entries allowed until recovery",
                sig.confluence_score_0_100, mode
            ),
            serde_json::json!({
                "mode": mode,
                "setup_grade": sig.setup_grade,
                "confluence_score": sig.confluence_score_0_100
            }),
        );
    }

    // 5. Entry Timing Intelligence Gate
    let Some(t) = timing else {
        return make_wait(
            "NO_TIMING_ASSESSMENT",
            "Entry timing assessment unavailable".into(),
            serde_json::json!({}),
        );
    };
    if t.verdict != EntryTimingVerdict::ExecuteNow {
        return make_wait(
            match t.verdict {
                EntryTimingVerdict::WaitForPullback => "WAIT_FOR_PULLBACK",
                EntryTimingVerdict::RejectFomoOverextended => "ANTI_FOMO_REJECT",
                EntryTimingVerdict::RejectSignalExpired => "SIGNAL_EXPIRED",
                EntryTimingVerdict::RejectTrapOrShock => "TRAP_OR_SHOCK_REJECT",
                EntryTimingVerdict::ExecuteNow => unreachable!(),
            },
            t.reason.clone(),
            serde_json::json!({ "overextension_z": t.overextension_z, "ideal_entry": t.ideal_entry_price }),
        );
    }

    // 6. Net Expectancy & Minimum R:R Check
    if estimated_rr < limits.min_net_rr_ratio {
        return make_wait(
            "INSUFFICIENT_RR",
            format!(
                "Expected net R:R {} is below policy minimum {}",
                estimated_rr.round_dp(2),
                limits.min_net_rr_ratio
            ),
            serde_json::json!({ "estimated_rr": estimated_rr, "min_rr": limits.min_net_rr_ratio }),
        );
    }

    // 7. Weighted Evidence Fusion blending Bayesian directional conviction + Multi-Factor Confluence
    //    (eliminates the triple-penalty trap while preserving strict mode-tiered quality gates!).
    let perf_weight = learning.performance_weight(&sig.strategy_id, sig.regime);
    let liq_factor = (1.0 - (liquidity.spread_bps / 100.0)).clamp(0.75, 1.0);
    let blended_signal_strength = if is_range_or_reversal_strategy(&sig.strategy_id)
        && matches!(
            sig.regime,
            domain::MarketRegime::Sideways | domain::MarketRegime::Transition
        )
    {
        prediction.directional_confidence_0_100 * 0.35 + sig.confluence_score_0_100 * 0.65
    } else {
        prediction.directional_confidence_0_100 * 0.50 + sig.confluence_score_0_100 * 0.50
    };
    let fused_score = if is_trend {
        sig.confluence_score_0_100
    } else {
        (blended_signal_strength * perf_weight * liq_factor).clamp(0.0, 100.0)
    };

    let min_fused = match mode {
        OperationalMode::Opportunity => 50.0,
        OperationalMode::Selective => 62.0,
        OperationalMode::Defensive => 70.0,
        _ => 101.0,
    };
    if !is_trend && fused_score < min_fused {
        return make_wait(
            "FUSED_SCORE_BELOW_THRESHOLD",
            format!(
                "Fused evidence score {:.1}/100 (conf={:.0}, confluence={:.0}) below {:?} mode threshold {:.1}",
                fused_score,
                prediction.directional_confidence_0_100,
                sig.confluence_score_0_100,
                mode,
                min_fused
            ),
            serde_json::json!({
                "fused_score": fused_score,
                "min_fused": min_fused,
                "perf_weight": perf_weight,
                "setup_grade": sig.setup_grade,
                "confluence_score": sig.confluence_score_0_100
            }),
        );
    }

    let action = match sig.side {
        Side::Long => TradeAction::EnterLong,
        Side::Short => TradeAction::EnterShort,
    };

    DecisionOutput {
        decision_id: Uuid::new_v4(),
        symbol: symbol.clone(),
        action,
        reason_code: "APPROVED_FOR_RISK_GATEWAY".into(),
        explanation: format!(
            "{} [{}] via {} | Fused={:.1}/100 (Confluence={:.0}, {}x) | R:R={:.2} | Cost={:.1}bps | {}",
            sig.side,
            sig.setup_grade.label(),
            sig.strategy_id,
            fused_score,
            sig.confluence_score_0_100,
            sig.consensus_count,
            estimated_rr.to_f64().unwrap_or(0.0),
            total_roundtrip_cost_bps,
            sig.rationale
        ),
        fused_score_0_100: fused_score,
        uncertainty_score: eff_uncertainty,
        strategy_id: Some(sig.strategy_id.clone()),
        thesis: t.thesis.clone(),
        attribution: serde_json::json!({
            "strategy_id": sig.strategy_id,
            "setup_grade": sig.setup_grade,
            "confluence_score": sig.confluence_score_0_100,
            "confluence_factors": sig.confluence_factors,
            "consensus_count": sig.consensus_count,
            "regime": sig.regime,
            "perf_weight": perf_weight,
            "confidence": prediction.directional_confidence_0_100,
            "uncertainty": prediction.uncertainty_score,
            "effective_uncertainty": eff_uncertainty,
            "estimated_rr": estimated_rr,
            "total_cost_bps": total_roundtrip_cost_bps,
            "scenarios": prediction.scenarios,
        }),
        decided_at: now,
    }
}

#[cfg(test)]
mod v12_tests {
    use super::*;
    use rust_decimal::Decimal;

    fn limits() -> RiskHardLimits {
        RiskHardLimits {
            min_order_risk_pct: Decimal::ZERO,
            max_risk_per_trade_pct: Decimal::new(75, 2),
            max_daily_drawdown_pct: Decimal::new(3, 0),
            max_weekly_drawdown_pct: Decimal::new(7, 0),
            max_total_drawdown_pct: Decimal::new(15, 0),
            max_leverage_hard_cap: Decimal::new(10, 0),
            min_leverage_policy: Decimal::ONE,
            max_open_positions: 4,
            max_portfolio_exposure_pct: Decimal::new(300, 0),
            mandatory_margin_reserve_pct: Decimal::new(30, 0),
            max_correlated_exposure_pct: Decimal::new(150, 0),
            correlation_threshold: 0.8,
            max_trades_per_day: 10,
            losing_streak_defensive_threshold: 3,
            losing_streak_preservation_threshold: 5,
            losing_streak_decay_secs: 86_400,
            losing_streak_decay_floor: 0,
            max_uncertainty_for_entry: 0.55,
            min_net_rr_ratio: Decimal::new(12, 1),
            signal_half_life_secs: 900,
            kill_switch_enabled: false,
        }
    }

    #[test]
    fn selective_mode_does_not_tighten_uncertainty_v12() {
        let lim = limits();
        assert_eq!(effective_max_uncertainty(OperationalMode::Selective, &lim), 0.55);
        assert_eq!(effective_max_uncertainty(OperationalMode::Opportunity, &lim), 0.55);
        assert_eq!(effective_max_uncertainty(OperationalMode::Defensive, &lim), 0.55);
    }
}
