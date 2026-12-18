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
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            format!(
                "Validated breakout {} confirmed by RVOL {:.2}x & aggressive flow ({:+.2})",
                side, ctx.features.relative_volume_rvol, ctx.flow.aggression_imbalance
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

fn build_signal(
    id: &str,
    ctx: &StrategyContext<'_>,
    side: Side,
    params: &StrategyParams,
    rationale: String,
) -> Option<StrategySignal> {
    let spot = ctx.features.last_price;
    if spot <= 0.0 {
        return None;
    }
    let atr = ctx.features.atr.max(spot * 0.004);
    let sl_dist = atr * params.sl_atr_multiplier;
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
        Box::new(MeanReversionRangeStrategy::default_v1()),
        Box::new(BreakoutVolatilityStrategy::default_v1()),
        Box::new(SqueezeReversalStrategy::default_v1()),
    ]
}
