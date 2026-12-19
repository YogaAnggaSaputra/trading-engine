use chrono::{DateTime, Duration, Utc};
use derivatives::{DerivativesAnalysis, DerivativesDriver};
use domain::{MarketRegime, ScenarioDistribution, Side, Symbol};
use liquidity::LiquidityAnalysis;
use market_structure::{StructureAnalysis, StructureBias};
use order_flow::OrderFlowAnalysis;
use quantitative::{bayesian_update_3state, monte_carlo_student_t_quantiles, SharedQuantFeatures};
use regime::RegimeAssessment;
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// Complete Multi-Scenario Prediction output covering all 7 sub-components of PRD Doc 03 Sec 3.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MultiScenarioPrediction {
    pub prediction_id: Uuid,
    pub symbol: Symbol,
    pub regime: MarketRegime,
    pub scenarios: ScenarioDistribution,
    pub preferred_side: Option<Side>,
    pub directional_confidence_0_100: f64,
    pub continuation_score_0_100: f64,
    pub reversal_score_0_100: f64,
    pub uncertainty_score: f64, // [0, 1] -> high entropy / conflict triggers WAIT
    pub price_q10: Decimal,
    pub price_q50: Decimal,
    pub price_q90: Decimal,
    pub estimated_horizon_secs: i64,
    pub valid_until_utc: DateTime<Utc>,
    pub calibration_multiplier: f64,
    pub evidence_notes: Vec<String>,
}

impl MultiScenarioPrediction {
    /// Computes continuation and reversal scores strictly RELATIVE to an open position's side.
    /// Prevents opposite-direction market flips from masquerading as "strong continuation" for an open trade.
    pub fn position_continuation_and_reversal(
        &self,
        pos_side: Side,
        momentum_score: f64,
        momentum_exhaustion: f64,
    ) -> (f64, f64) {
        match pos_side {
            Side::Long => (
                (self.scenarios.bullish_continuation * 75.0 + momentum_score * 0.25)
                    .clamp(0.0, 100.0),
                (self.scenarios.bearish_reversal * 65.0 + momentum_exhaustion * 0.35)
                    .clamp(0.0, 100.0),
            ),
            Side::Short => (
                (self.scenarios.bearish_reversal * 75.0 + momentum_score * 0.25)
                    .clamp(0.0, 100.0),
                (self.scenarios.bullish_continuation * 65.0 + momentum_exhaustion * 0.35)
                    .clamp(0.0, 100.0),
            ),
        }
    }
}

/// Multi-Scenario Prediction Engine using Bayesian evidence fusion + Monte Carlo quantiles (Zero AI).
#[allow(clippy::too_many_arguments)]
pub fn generate_prediction(
    symbol: &Symbol,
    features: &SharedQuantFeatures,
    structure: &StructureAnalysis,
    flow: &OrderFlowAnalysis,
    derivs: &DerivativesAnalysis,
    liq: &LiquidityAnalysis,
    regime: &RegimeAssessment,
    calibration_multiplier: f64,
    signal_half_life_secs: i64,
) -> MultiScenarioPrediction {
    let mut notes = Vec::new();
    // Regime-conditioned prior [bullish_continuation, sideways_consolidation, bearish_reversal]
    let mut probs = match regime.regime {
        MarketRegime::Trending => [0.42, 0.24, 0.34],
        MarketRegime::Sideways => [0.22, 0.56, 0.22],
        MarketRegime::Volatile => [0.30, 0.20, 0.50],
        MarketRegime::Transition => [0.28, 0.44, 0.28],
    };

    // 1. Kalman velocity & linear regression evidence
    let trend_signal = (features.kalman_velocity * 400.0 + features.regression_slope * 400.0).clamp(-1.0, 1.0);
    if trend_signal > 0.15 {
        probs = bayesian_update_3state(probs, [1.0 + trend_signal * 0.9, 0.85, 0.65]);
        notes.push(format!("Kalman/Reg trend bullish ({:+.3})", trend_signal));
    } else if trend_signal < -0.15 {
        probs = bayesian_update_3state(probs, [0.65, 0.85, 1.0 + (-trend_signal) * 0.9]);
        notes.push(format!("Kalman/Reg trend bearish ({:+.3})", trend_signal));
    }

    // 2. Market structure & traps
    match structure.bias {
        StructureBias::Bullish if !structure.bull_trap_detected => {
            probs = bayesian_update_3state(probs, [1.35, 0.85, 0.70]);
        }
        StructureBias::Bearish if !structure.bear_trap_detected => {
            probs = bayesian_update_3state(probs, [0.70, 0.85, 1.35]);
        }
        _ => {
            probs = bayesian_update_3state(probs, [0.90, 1.25, 0.90]);
        }
    }
    if structure.bull_trap_detected {
        probs = bayesian_update_3state(probs, [0.45, 0.95, 1.50]);
        notes.push("Bull trap detected: penalizing bullish scenario".into());
    }
    if structure.bear_trap_detected {
        probs = bayesian_update_3state(probs, [1.50, 0.95, 0.45]);
        notes.push("Bear trap detected: penalizing bearish scenario".into());
    }
    if structure.ssl_sweep_reclaim {
        probs = bayesian_update_3state(probs, [1.55, 0.75, 0.65]);
        notes.push("SSL liquidity sweep & closed-bar reclaim supports bullish reversal".into());
    }
    if structure.bsl_sweep_reclaim {
        probs = bayesian_update_3state(probs, [0.65, 0.75, 1.55]);
        notes.push("BSL liquidity sweep & closed-bar reclaim supports bearish reversal".into());
    }
    if structure.price_in_bullish_fvg {
        probs = bayesian_update_3state(probs, [1.18, 0.95, 0.85]);
        notes.push("Price holding active 3-candle bullish FVG retest zone".into());
    }
    if structure.price_in_bearish_fvg {
        probs = bayesian_update_3state(probs, [0.85, 0.95, 1.18]);
        notes.push("Price rejecting active 3-candle bearish FVG retest zone".into());
    }
    if structure.bullish_regular_divergence || structure.bullish_hidden_divergence {
        probs = bayesian_update_3state(probs, [1.20, 0.92, 0.84]);
        notes.push(format!(
            "Confirmed-pivot bullish RSI divergence (RSI={:.1})",
            structure.rsi_14
        ));
    }
    if structure.bearish_regular_divergence || structure.bearish_hidden_divergence {
        probs = bayesian_update_3state(probs, [0.84, 0.92, 1.20]);
        notes.push(format!(
            "Confirmed-pivot bearish RSI divergence (RSI={:.1})",
            structure.rsi_14
        ));
    }

    // 3. Order flow (CVD + OFI)
    let flow_composite = (flow.aggression_imbalance * 0.65 + flow.ofi * 0.35).clamp(-1.0, 1.0);
    if flow_composite > 0.15 {
        probs = bayesian_update_3state(probs, [1.0 + flow_composite * 0.7, 0.9, 0.75]);
    } else if flow_composite < -0.15 {
        probs = bayesian_update_3state(probs, [0.75, 0.9, 1.0 + (-flow_composite) * 0.7]);
    }

    // 4. Derivatives contextual intelligence (e.g. short covering != fresh long buildup)
    match derivs.driver {
        DerivativesDriver::FreshLongBuildup => {
            probs = bayesian_update_3state(probs, [1.30, 0.85, 0.75]);
            notes.push("Fresh long OI buildup supports bullish continuation".into());
        }
        DerivativesDriver::FreshShortBuildup => {
            probs = bayesian_update_3state(probs, [0.75, 0.85, 1.30]);
            notes.push("Fresh short OI buildup supports bearish continuation".into());
        }
        DerivativesDriver::ShortCovering => {
            probs = bayesian_update_3state(probs, [0.85, 1.25, 1.05]);
            notes.push("Short covering rally detected (OI falling + negative funding): tempering bullish conviction".into());
        }
        DerivativesDriver::LongLiquidationUnwind => {
            probs = bayesian_update_3state(probs, [1.05, 1.20, 0.85]);
        }
        DerivativesDriver::Neutral => {}
    }

    // Apply reliability calibration damping (prevents overconfidence from Prediction Accountability)
    let cal = calibration_multiplier.clamp(0.55, 1.05);
    let uniform = 1.0 / 3.0;
    let calibrated = [
        uniform + (probs[0] - uniform) * cal,
        uniform + (probs[1] - uniform) * cal,
        uniform + (probs[2] - uniform) * cal,
    ];
    let scenarios = ScenarioDistribution::normalized(calibrated[0], calibrated[1], calibrated[2]);

    // Signal conflict & Top-2 dominance ambiguity -> Uncertainty Intelligence
    // Using 1 - (p1 - p2) instead of concave 3-state Shannon entropy gives clean dynamic range
    // across [0, 1] so clean trends (~0.60 dominance) pass <= 0.50 while noisy chop & shocks stay blocked.
    let mut uncertainty = scenarios.top2_ambiguity() * 0.52 + features.shannon_entropy * 0.20;
    if flow.anomaly_hypothesis_flag || liq.liquidity_trap_warning {
        uncertainty += 0.15;
        notes.push("Elevated microstructure/liquidity uncertainty".into());
    }
    if regime.shock_detected {
        uncertainty += 0.25;
        notes.push("Market shock elevates prediction uncertainty".into());
    }
    if derivs.liquidation_cascade_active {
        uncertainty += 0.12;
        notes.push(format!(
            "1D Hawkes self-exciting liquidation cascade active (buy={:.2}, sell={:.2})",
            derivs.hawkes_buy_liq_intensity, derivs.hawkes_sell_liq_intensity
        ));
    }
    if (trend_signal * flow_composite) < -0.15 {
        uncertainty += 0.15;
        notes.push("Signal conflict between price trend and aggressive order flow".into());
    }
    let uncertainty_score = uncertainty.clamp(0.0, 1.0);

    let preferred_side = if scenarios.bullish_continuation > scenarios.bearish_reversal
        && scenarios.bullish_continuation > scenarios.sideways_consolidation
        && scenarios.bullish_continuation >= 0.48
    {
        Some(Side::Long)
    } else if scenarios.bearish_reversal > scenarios.bullish_continuation
        && scenarios.bearish_reversal > scenarios.sideways_consolidation
        && scenarios.bearish_reversal >= 0.48
    {
        Some(Side::Short)
    } else {
        None
    };

    // Avoid double-taxing confidence (dominant_probability already drops under high ambiguity)
    let raw_conf = scenarios.dominant_probability() * (1.0 - 0.20 * uncertainty_score) * 100.0;
    let directional_confidence_0_100 = raw_conf.clamp(0.0, 100.0);

    let (continuation_score, reversal_score) = match preferred_side {
        Some(Side::Long) => (
            (scenarios.bullish_continuation * 75.0 + structure.momentum_score * 0.25).clamp(0.0, 100.0),
            (scenarios.bearish_reversal * 65.0 + structure.momentum_exhaustion * 0.35).clamp(0.0, 100.0),
        ),
        Some(Side::Short) => (
            (scenarios.bearish_reversal * 75.0 + structure.momentum_score * 0.25).clamp(0.0, 100.0),
            (scenarios.bullish_continuation * 65.0 + structure.momentum_exhaustion * 0.35).clamp(0.0, 100.0),
        ),
        None => (
            (structure.momentum_score * 0.5).clamp(0.0, 100.0),
            (50.0 + structure.momentum_exhaustion * 0.3).clamp(0.0, 100.0),
        ),
    };

    // Price range forecasting via Fat-Tail Student-t + GARCH(1,1) Monte Carlo (200 paths -> ultra light CPU)
    let seed = symbol
        .as_str()
        .bytes()
        .fold(42u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
    let forecast_vol = features
        .garch_volatility
        .max(features.yang_zhang_volatility)
        .max(features.ewma_volatility)
        .max(0.001);
    let (q10, q50, q90) = monte_carlo_student_t_quantiles(
        features.last_price.max(1e-8),
        features.kalman_velocity,
        forecast_vol,
        features.student_t_df,
        12,
        200,
        seed,
    );

    let now = Utc::now();
    MultiScenarioPrediction {
        prediction_id: Uuid::new_v4(),
        symbol: symbol.clone(),
        regime: regime.regime,
        scenarios,
        preferred_side,
        directional_confidence_0_100,
        continuation_score_0_100: continuation_score,
        reversal_score_0_100: reversal_score,
        uncertainty_score,
        price_q10: Decimal::from_f64(q10).unwrap_or(Decimal::ZERO).round_dp(8),
        price_q50: Decimal::from_f64(q50).unwrap_or(Decimal::ZERO).round_dp(8),
        price_q90: Decimal::from_f64(q90).unwrap_or(Decimal::ZERO).round_dp(8),
        estimated_horizon_secs: signal_half_life_secs * 4,
        valid_until_utc: now + Duration::seconds(signal_half_life_secs),
        calibration_multiplier: cal,
        evidence_notes: notes,
    }
}
