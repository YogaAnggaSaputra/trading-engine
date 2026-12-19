use chrono::{DateTime, Duration, Utc};
use derivatives::{DerivativesAnalysis, DerivativesDriver};
use domain::{MarketRegime, Side, Symbol};
use liquidity::LiquidityAnalysis;
use market_structure::{StructureAnalysis, StructureBias};
use order_flow::OrderFlowAnalysis;
use prediction::MultiScenarioPrediction;
use quantitative::SharedQuantFeatures;
use regime::RegimeAssessment;
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StrategyParams {
    pub sl_atr_multiplier: f64,
    pub min_confidence: f64,
    pub max_z_overextension: f64,
    pub min_momentum: f64,
    pub max_hold_secs: i64,
}

impl Default for StrategyParams {
    fn default() -> Self {
        Self {
            sl_atr_multiplier: 1.8,
            min_confidence: 48.0,
            max_z_overextension: 2.2,
            min_momentum: 38.0,
            max_hold_secs: 4 * 3600,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StrategySignal {
    pub strategy_id: String,
    pub symbol: Symbol,
    pub side: Side,
    pub regime: MarketRegime,
    pub entry_price: Decimal,
    pub suggested_hard_sl: Decimal,
    pub confidence_0_100: f64,
    pub signal_expires_at: DateTime<Utc>,
    pub max_hold_secs: i64,
    pub max_z_overextension: f64,
    pub rationale: String,
}

pub struct StrategyContext<'a> {
    pub symbol: &'a Symbol,
    pub features: &'a SharedQuantFeatures,
    pub structure: &'a StructureAnalysis,
    pub flow: &'a OrderFlowAnalysis,
    pub derivs: &'a DerivativesAnalysis,
    pub liquidity: &'a LiquidityAnalysis,
    pub regime: &'a RegimeAssessment,
    pub prediction: &'a MultiScenarioPrediction,
    pub signal_half_life_secs: i64,
}

pub trait QuantStrategy: Send + Sync {
    fn id(&self) -> &str;
    fn allowed_regimes(&self) -> &[MarketRegime];
    fn params(&self) -> &StrategyParams;
    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal>;

    /// Anti-Regime Mismatch check (PRD Doc 05 Sec 3.1).
    fn matches_regime(&self, regime: MarketRegime) -> bool {
        self.allowed_regimes().contains(&regime)
    }
}

/// 1. Trend Continuation Strategy (active ONLY in Trending regime).
pub struct TrendContinuationStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl TrendContinuationStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "trend_continuation_v1".into(),
            params: StrategyParams::default(),
        }
    }
}

impl QuantStrategy for TrendContinuationStrategy {
    fn id(&self) -> &str {
        &self.strategy_id
    }

    fn allowed_regimes(&self) -> &[MarketRegime] {
        &[MarketRegime::Trending]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime) || ctx.regime.shock_detected {
            return None;
        }
        let side = ctx.prediction.preferred_side?;
        if ctx.prediction.directional_confidence_0_100 < self.params.min_confidence {
            return None;
        }
        // Reject short-covering rallies for Longs & long-liquidation flush bottoms for Shorts (PRD Doc 03 Sec 2),
        // and refuse entering fresh trends directly into crowded squeeze setups!
        if side == Side::Long
            && (ctx.derivs.driver == DerivativesDriver::ShortCovering
                || ctx.derivs.long_squeeze_score >= 60.0)
        {
            return None;
        }
        if side == Side::Short
            && (ctx.derivs.driver == DerivativesDriver::LongLiquidationUnwind
                || ctx.derivs.short_squeeze_score >= 60.0)
        {
            return None;
        }
        let mtf_ok = match side {
            Side::Long => ctx.structure.mtf_aligned_long && !ctx.structure.bull_trap_detected,
            Side::Short => ctx.structure.mtf_aligned_short && !ctx.structure.bear_trap_detected,
        };
        if !mtf_ok || ctx.structure.momentum_score < self.params.min_momentum {
            return None;
        }
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            format!(
                "Trending continuation {} aligned across MTF (Hurst {:.2}, ADX {:.1}, Mom {:.0})",
                side, ctx.features.hurst_exponent, ctx.features.adx, ctx.structure.momentum_score
            ),
        )
    }
}

/// 2. Mean-Reversion Range Strategy (active ONLY in Sideways regime).
pub struct MeanReversionRangeStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl MeanReversionRangeStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "mean_reversion_range_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 1.5,
                min_confidence: 50.0,
                max_z_overextension: 3.0,
                min_momentum: 15.0,
                max_hold_secs: 2 * 3600,
            },
        }
    }
}

impl QuantStrategy for MeanReversionRangeStrategy {
    fn id(&self) -> &str {
        &self.strategy_id
    }

    fn allowed_regimes(&self) -> &[MarketRegime] {
        &[MarketRegime::Sideways]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime) || ctx.regime.shock_detected {
            return None;
        }
        // Ornstein-Uhlenbeck (AR(1)) half-life stationarity gate (mean-reversion skill):
        // Reject fading non-reverting / slow-drifting repricing moves.
        match ctx.features.ou_half_life_bars {
            Some(hl) if !(1.5..=45.0).contains(&hl) => return None,
            None if ctx.features.hurst_exponent >= 0.48 => return None,
            _ => {}
        }
        let spot = Decimal::from_f64(ctx.features.last_price)?;
        let side = if ctx.features.z_score_from_kalman <= -1.25
            && (ctx.structure.bear_trap_detected || ctx.flow.absorption_detected || spot <= ctx.liquidity.volume_profile.val)
        {
            Side::Long
        } else if ctx.features.z_score_from_kalman >= 1.25
            && (ctx.structure.bull_trap_detected || ctx.flow.absorption_detected || spot >= ctx.liquidity.volume_profile.vah)
        {
            Side::Short
        } else {
            return None;
        };

        // Dynamic OU Half-Life Time-Based Exit horizon (~3x half-life on 5m bars = 87.5% theoretical reversion)
        let mut dyn_params = self.params.clone();
        if let Some(hl) = ctx.features.ou_half_life_bars {
            dyn_params.max_hold_secs = ((hl * 3.0 * 300.0) as i64).clamp(1800, 14_400);
        }
        let hl_note = ctx
            .features
            .ou_half_life_bars
            .map(|h| format!(", OU_HL={h:.1}b, max_hold={}m", dyn_params.max_hold_secs / 60))
            .unwrap_or_default();
        build_signal(
            self.id(),
            ctx,
            side,
            &dyn_params,
            format!(
                "Sideways range mean-reversion {} near value boundary (Z={:+.2}, Hurst {:.2}{})",
                side, ctx.features.z_score_from_kalman, ctx.features.hurst_exponent, hl_note
            ),
        )
    }
}

/// 3. Validated Breakout Strategy (active in Trending / Transition regimes).
pub struct BreakoutVolatilityStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl BreakoutVolatilityStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "breakout_validated_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 2.0,
                min_confidence: 55.0,
                max_z_overextension: 2.5,
                min_momentum: 45.0,
                max_hold_secs: 3 * 3600,
            },
        }
    }
}

impl QuantStrategy for BreakoutVolatilityStrategy {
    fn id(&self) -> &str {
        &self.strategy_id
    }

    fn allowed_regimes(&self) -> &[MarketRegime] {
        &[MarketRegime::Trending, MarketRegime::Transition]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime)
            || !ctx.structure.breakout_validated
            || ctx.regime.shock_detected
            || ctx.features.relative_volume_rvol < 1.15
        {
            return None;
        }
        let side = if ctx.structure.bos_bullish && ctx.flow.aggression_imbalance > 0.15 {
            Side::Long
        } else if ctx.structure.bos_bearish && ctx.flow.aggression_imbalance < -0.15 {
            Side::Short
        } else {
            return None;
        };
        let squeeze_note = if ctx.features.bb_width_percentile <= 0.25 {
            " [Volatility Squeeze Release]"
        } else {
            ""
        };
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            format!(
                "Validated breakout{} {} confirmed by RVOL {:.2}x & aggressive flow ({:+.2})",
                squeeze_note, side, ctx.features.relative_volume_rvol, ctx.flow.aggression_imbalance
            ),
        )
    }
}

/// 4. Squeeze Reversal Strategy (crowded positioning + liquidity sweep + reversal confirmation).
pub struct SqueezeReversalStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl SqueezeReversalStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "squeeze_reversal_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 1.7,
                min_confidence: 52.0,
                max_z_overextension: 2.6,
                min_momentum: 30.0,
                max_hold_secs: 2 * 3600,
            },
        }
    }
}

impl QuantStrategy for SqueezeReversalStrategy {
    fn id(&self) -> &str {
        &self.strategy_id
    }

    fn allowed_regimes(&self) -> &[MarketRegime] {
        &[MarketRegime::Transition, MarketRegime::Volatile]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime) || ctx.regime.flash_crash_detected || ctx.regime.extreme_pump_detected {
            return None;
        }
        let side = if ctx.derivs.short_squeeze_score >= 60.0
            && ctx.liquidity.liquidity_sweep_detected
            && ctx.structure.bias != StructureBias::Bearish
        {
            Side::Long
        } else if ctx.derivs.long_squeeze_score >= 60.0
            && ctx.liquidity.liquidity_sweep_detected
            && ctx.structure.bias != StructureBias::Bullish
        {
            Side::Short
        } else {
            return None;
        };
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            format!(
                "Crowded squeeze {} after liquidity sweep (short_sq={:.0}, long_sq={:.0})",
                side, ctx.derivs.short_squeeze_score, ctx.derivs.long_squeeze_score
            ),
        )
    }
}

/// Strategy #5: Liquidity Sweep & Reclaim (Stop-Hunt Reversal / Turtle Soup — `liquidity-zones` skill).
///
/// Captures high-R:R closed-bar sweeps of Sell-Side / Buy-Side liquidity clusters with rejection & flow/RSI confirmation.
pub struct LiquiditySweepReclaimStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl LiquiditySweepReclaimStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "liquidity_sweep_reclaim_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 1.5,
                min_confidence: 38.0,
                max_z_overextension: 2.8,
                min_momentum: 18.0,
                max_hold_secs: 3 * 3600,
            },
        }
    }
}

impl QuantStrategy for LiquiditySweepReclaimStrategy {
    fn id(&self) -> &str {
        &self.strategy_id
    }

    fn allowed_regimes(&self) -> &[MarketRegime] {
        &[
            MarketRegime::Sideways,
            MarketRegime::Transition,
            MarketRegime::Volatile,
        ]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime)
            || ctx.regime.flash_crash_detected
            || ctx.regime.extreme_pump_detected
        {
            return None;
        }
        if ctx.prediction.directional_confidence_0_100 < self.params.min_confidence {
            return None;
        }
        let side = if (ctx.structure.ssl_sweep_reclaim
            || (ctx.structure.bear_trap_detected && ctx.structure.bullish_regular_divergence))
            && !ctx.structure.bull_trap_detected
            && (ctx.flow.aggression_imbalance >= -0.05
                || ctx.flow.absorption_detected
                || ctx.structure.rsi_14 <= 42.0)
        {
            Side::Long
        } else if (ctx.structure.bsl_sweep_reclaim
            || (ctx.structure.bull_trap_detected && ctx.structure.bearish_regular_divergence))
            && !ctx.structure.bear_trap_detected
            && (ctx.flow.aggression_imbalance <= 0.05
                || ctx.flow.absorption_detected
                || ctx.structure.rsi_14 >= 58.0)
        {
            Side::Short
        } else {
            return None;
        };

        build_signal_with_anchor(
            self.id(),
            ctx,
            side,
            &self.params,
            ctx.structure.sweep_wick_extreme,
            format!(
                "Liquidity sweep reclaim {} (SSL={}, BSL={}, RSI={:.1}, flow={:+.2})",
                side,
                ctx.structure.ssl_sweep_reclaim,
                ctx.structure.bsl_sweep_reclaim,
                ctx.structure.rsi_14,
                ctx.flow.aggression_imbalance
            ),
        )
    }
}

/// Strategy #6: Session VWAP + 3-Candle FVG Pullback Reload (`fair-value-gaps` & `vwap-trading` skills).
///
/// Enters directional trend pullbacks precisely into unfilled 5m FVG or Session VWAP + hidden divergence.
pub struct VwapFvgPullbackStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl VwapFvgPullbackStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "vwap_fvg_pullback_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 1.6,
                min_confidence: 46.0,
                max_z_overextension: 2.3,
                min_momentum: 28.0,
                max_hold_secs: 4 * 3600,
            },
        }
    }
}

impl QuantStrategy for VwapFvgPullbackStrategy {
    fn id(&self) -> &str {
        &self.strategy_id
    }

    fn allowed_regimes(&self) -> &[MarketRegime] {
        &[MarketRegime::Trending, MarketRegime::Transition]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime) || ctx.regime.shock_detected {
            return None;
        }
        if ctx.prediction.directional_confidence_0_100 < self.params.min_confidence {
            return None;
        }
        let near_vwap_long = ctx.features.vwap_distance_atr >= -0.85
            && ctx.features.vwap_distance_atr <= 0.45;
        let near_vwap_short = ctx.features.vwap_distance_atr <= 0.85
            && ctx.features.vwap_distance_atr >= -0.45;

        let (side, anchor) = if ctx.structure.mtf_aligned_long
            && !ctx.structure.bull_trap_detected
            && ctx.derivs.driver != DerivativesDriver::ShortCovering
            && ctx.flow.aggression_imbalance >= -0.10
            && (ctx.structure.price_in_bullish_fvg
                || (near_vwap_long && ctx.structure.bullish_hidden_divergence))
        {
            (
                Side::Long,
                ctx.structure
                    .active_bullish_fvg
                    .map(|(lo, _)| lo)
                    .or(ctx.structure.nearest_fractal_swing_low),
            )
        } else if ctx.structure.mtf_aligned_short
            && !ctx.structure.bear_trap_detected
            && ctx.derivs.driver != DerivativesDriver::LongLiquidationUnwind
            && ctx.flow.aggression_imbalance <= 0.10
            && (ctx.structure.price_in_bearish_fvg
                || (near_vwap_short && ctx.structure.bearish_hidden_divergence))
        {
            (
                Side::Short,
                ctx.structure
                    .active_bearish_fvg
                    .map(|(_, hi)| hi)
                    .or(ctx.structure.nearest_fractal_swing_high),
            )
        } else {
            return None;
        };

        build_signal_with_anchor(
            self.id(),
            ctx,
            side,
            &self.params,
            anchor,
            format!(
                "MTF {:?}/{:?} VWAP+FVG reload {} (FVG_in={}, VWAP_z={:+.2}, RSI={:.1})",
                ctx.structure.mtf_15m_bias,
                ctx.structure.htf_1h_bias,
                side,
                side == Side::Long && ctx.structure.price_in_bullish_fvg
                    || side == Side::Short && ctx.structure.price_in_bearish_fvg,
                ctx.features.vwap_distance_atr,
                ctx.structure.rsi_14
            ),
        )
    }
}

fn build_signal(
    id: &str,
    ctx: &StrategyContext<'_>,
    side: Side,
    params: &StrategyParams,
    rationale: String,
) -> Option<StrategySignal> {
    let default_anchor = match side {
        Side::Long => ctx.structure.nearest_fractal_swing_low,
        Side::Short => ctx.structure.nearest_fractal_swing_high,
    };
    build_signal_with_anchor(id, ctx, side, params, default_anchor, rationale)
}

/// Structure-Anchored Smart Hard SL builder:
/// Places Hard SL cleanly behind confirmed fractal swing / sweep wick / FVG boundary (+ 0.28x ATR anti-wick buffer),
/// clamped strictly within `[1.15x ATR, 2.35x ATR]` and `>= 0.45%` floor so stops avoid stop-hunt pockets
/// WITHOUT ever blowing up per-trade risk or fee-to-risk ratios!
fn build_signal_with_anchor(
    id: &str,
    ctx: &StrategyContext<'_>,
    side: Side,
    params: &StrategyParams,
    structural_anchor: Option<Decimal>,
    rationale: String,
) -> Option<StrategySignal> {
    use rust_decimal::prelude::ToPrimitive;
    let spot = ctx.features.last_price;
    if spot <= 0.0 {
        return None;
    }
    let atr = ctx.features.atr.max(spot * 0.004);
    let base_sl_dist = atr * params.sl_atr_multiplier;
    let min_dist = (atr * 1.15).max(spot * 0.0045);
    let max_dist = (atr * 2.35).max(base_sl_dist * 1.15);

    let sl_dist = if let Some(anchor_f) = structural_anchor.and_then(|d| d.to_f64()) {
        let candidate_dist = match side {
            Side::Long if anchor_f < spot => (spot - anchor_f) + atr * 0.28,
            Side::Short if anchor_f > spot => (anchor_f - spot) + atr * 0.28,
            _ => base_sl_dist,
        };
        candidate_dist.clamp(min_dist, max_dist)
    } else {
        base_sl_dist.clamp(min_dist, max_dist)
    };

    let raw_sl = match side {
        Side::Long => (spot - sl_dist).max(spot * 0.85),
        Side::Short => (spot + sl_dist).min(spot * 1.15),
    };
    let entry_price = Decimal::from_f64(spot)?.round_dp(8);
    let suggested_hard_sl = Decimal::from_f64(raw_sl)?.round_dp(8);
    Some(StrategySignal {
        strategy_id: id.to_string(),
        symbol: ctx.symbol.clone(),
        side,
        regime: ctx.regime.regime,
        entry_price,
        suggested_hard_sl,
        confidence_0_100: ctx.prediction.directional_confidence_0_100,
        signal_expires_at: Utc::now() + Duration::seconds(ctx.signal_half_life_secs),
        max_hold_secs: params.max_hold_secs,
        max_z_overextension: params.max_z_overextension,
        rationale,
    })
}

pub fn default_strategy_suite() -> Vec<Box<dyn QuantStrategy>> {
    vec![
        Box::new(TrendContinuationStrategy::default_v1()),
        Box::new(VwapFvgPullbackStrategy::default_v1()),
        Box::new(MeanReversionRangeStrategy::default_v1()),
        Box::new(BreakoutVolatilityStrategy::default_v1()),
        Box::new(LiquiditySweepReclaimStrategy::default_v1()),
        Box::new(SqueezeReversalStrategy::default_v1()),
    ]
}
