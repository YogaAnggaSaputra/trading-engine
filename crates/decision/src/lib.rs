use adaptive_learning::AdaptiveLearningEngine;
use chrono::{DateTime, Utc};
use domain::{OperationalMode, RiskHardLimits, Side, Symbol, TradeThesis};
use entry_intelligence::{EntryTimingAssessment, EntryTimingVerdict};
use liquidity::LiquidityAnalysis;
use prediction::MultiScenarioPrediction;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use strategy::StrategySignal;
use utoipa::ToSchema;
use uuid::Uuid;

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

    // 2. Uncertainty Intelligence Gate
    let max_uncert = if mode == OperationalMode::Selective {
        limits.max_uncertainty_for_entry * 0.85
    } else {
        limits.max_uncertainty_for_entry
    };
    if prediction.uncertainty_score > max_uncert {
        return make_wait(
            "HIGH_UNCERTAINTY_WAIT",
            format!(
                "Uncertainty {:.2} exceeds threshold {:.2}; choosing WAIT over low-conviction bet",
                prediction.uncertainty_score, max_uncert
            ),
            serde_json::json!({
                "uncertainty": prediction.uncertainty_score,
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

    // 7. Weighted Evidence Fusion with regime-conditioned adaptive weight
    let perf_weight = learning.performance_weight(&sig.strategy_id, sig.regime);
    let liq_factor = (1.0 - (liquidity.spread_bps / 50.0)).clamp(0.5, 1.0);
    let fused_score = (prediction.directional_confidence_0_100 * perf_weight * liq_factor).clamp(0.0, 100.0);

    let min_fused = match mode {
        OperationalMode::Opportunity => 52.0,
        OperationalMode::Selective => 65.0,
        OperationalMode::Defensive => 72.0,
        _ => 101.0,
    };
    if fused_score < min_fused {
        return make_wait(
            "FUSED_SCORE_BELOW_THRESHOLD",
            format!(
                "Fused evidence score {:.1}/100 below {:?} mode threshold {:.1}",
                fused_score, mode, min_fused
            ),
            serde_json::json!({ "fused_score": fused_score, "min_fused": min_fused, "perf_weight": perf_weight }),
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
            "{} via {} | Fused={:.1}/100 | R:R={:.2} | Cost={:.1}bps | {}",
            sig.side,
            sig.strategy_id,
            fused_score,
            estimated_rr.to_f64().unwrap_or(0.0),
            total_roundtrip_cost_bps,
            sig.rationale
        ),
        fused_score_0_100: fused_score,
        uncertainty_score: prediction.uncertainty_score,
        strategy_id: Some(sig.strategy_id.clone()),
        thesis: t.thesis.clone(),
        attribution: serde_json::json!({
            "strategy_id": sig.strategy_id,
            "regime": sig.regime,
            "perf_weight": perf_weight,
            "confidence": prediction.directional_confidence_0_100,
            "uncertainty": prediction.uncertainty_score,
            "estimated_rr": estimated_rr,
            "total_cost_bps": total_roundtrip_cost_bps,
            "scenarios": prediction.scenarios,
        }),
        decided_at: now,
    }
}
