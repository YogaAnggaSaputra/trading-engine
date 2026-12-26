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

pub mod momentum_setups;

/// Minimum objective confluence score `[0, 100]` for a full-size **Grade A** institutional setup.
pub const GRADE_A_CONFLUENCE_MIN: f64 = 72.0;
/// Minimum objective confluence score `[0, 100]` for a reduced-risk **Grade B** probe setup (0.65x risk).
pub const GRADE_B_CONFLUENCE_MIN: f64 = 56.0;

/// Tiered setup conviction grade separating elite full-size entries from valid reduced-risk probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupGrade {
    /// High-confluence setup (`>= 72/100`): full 100% capital-tier risk budget, allowed in Opportunity/Selective/Defensive.
    #[default]
    GradeA,
    /// Solid secondary setup (`56..72/100`): reduced 65% risk budget probe, allowed ONLY in `OperationalMode::Opportunity`.
    GradeB,
}

impl SetupGrade {
    /// Risk & Kelly fraction scale applied inside `capital-management` (never raises risk above tier/hard caps!).
    pub fn risk_scale(self) -> f64 {
        match self {
            Self::GradeA => 1.0,
            Self::GradeB => 0.65,
        }
    }

    /// Tournament priority bonus so `GradeA` setups outrank `GradeB` probes when competing in the same scan cycle.
    pub fn tournament_multiplier(self) -> f64 {
        match self {
            Self::GradeA => 1.15,
            Self::GradeB => 1.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GradeA => "Grade A",
            Self::GradeB => "Grade B",
        }
    }
}

fn default_confluence_score() -> f64 {
    GRADE_A_CONFLUENCE_MIN
}

fn default_consensus_count() -> u8 {
    1
}

/// Trend-breakout momentum on 1h bars. The id contains "breakout" so entry
/// routing pays taker, as its backtest assumed.
pub const TREND_BREAKOUT_STRATEGY_ID: &str = "momentum_trend_breakout_1h";

pub fn is_trend_breakout_strategy(strategy_id: &str) -> bool {
    strategy_id == TREND_BREAKOUT_STRATEGY_ID
}

/// Returns `true` when `strategy_id` is a range, sweep-reclaim, squeeze-reversal, or compression-release
/// strategy that naturally originates inside `Sideways` or `Transition` regimes.
pub fn is_range_or_reversal_strategy(strategy_id: &str) -> bool {
    let base = strategy_id.strip_suffix("_pullback").unwrap_or(strategy_id);
    matches!(
        base,
        "mean_reversion_range_v1"
            | "liquidity_sweep_reclaim_v1"
            | "squeeze_reversal_v1"
            | "volatility_squeeze_expansion_v1"
    )
}

/// Directed absorption: aggressive flow absorbed without price progress.
/// Aggressive *selling* absorbed by passive bids supports LONG;
/// aggressive *buying* absorbed by passive offers supports SHORT.
/// The undirected flag alone must never count for both sides (AUDIT §3.1).
pub fn absorption_supports_side(flow: &OrderFlowAnalysis, side: Side) -> bool {
    flow.absorption_detected
        && match side {
            Side::Long => flow.aggression_imbalance < -0.45,
            Side::Short => flow.aggression_imbalance > 0.45,
        }
}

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
            min_confidence: 38.0,
            max_z_overextension: 2.2,
            min_momentum: 20.0,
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
    /// Setup quality grade (`grade_a` = 100% size, `grade_b` = 65% reduced-risk probe).
    #[serde(default)]
    pub setup_grade: SetupGrade,
    /// Objective deterministic multi-factor confluence score in `[0, 100]`.
    #[serde(default = "default_confluence_score")]
    pub confluence_score_0_100: f64,
    /// Explainable checklist of confluence factors supporting or dampening this setup.
    #[serde(default)]
    pub confluence_factors: Vec<String>,
    /// Number of distinct strategies in the suite agreeing on this side (`>= 2` = Multi-Strategy Consensus).
    #[serde(default = "default_consensus_count")]
    pub consensus_count: u8,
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

/// Computes an objective, explainable 0–100 Confluence Score and `SetupGrade` (`GradeA` / `GradeB`)
/// from MTF structure, order flow, derivatives positioning, price-action structure, and Bayesian posterior.
/// Replaces brittle all-or-nothing binary cliffs while still strongly rejecting traps and conflicts.
pub fn compute_confluence_score(
    strategy_id: &str,
    ctx: &StrategyContext<'_>,
    side: Side,
    primary_trigger_bonus: f64,
) -> (f64, SetupGrade, Vec<String>) {
    let mut score = 36.0 + primary_trigger_bonus.clamp(0.0, 14.0);
    let mut factors = Vec::with_capacity(8);
    let is_long = side == Side::Long;
    let is_range_rev = is_range_or_reversal_strategy(strategy_id);
    let target_bias = if is_long {
        StructureBias::Bullish
    } else {
        StructureBias::Bearish
    };
    let opposing_bias = if is_long {
        StructureBias::Bearish
    } else {
        StructureBias::Bullish
    };

    // 1. Multi-Timeframe Structure Alignment (+0..+16 / -8)
    let mtf_aligned = if is_long {
        ctx.structure.mtf_aligned_long
    } else {
        ctx.structure.mtf_aligned_short
    };
    if mtf_aligned
        && ctx.structure.htf_1h_bias == target_bias
        && ctx.structure.mtf_15m_bias == target_bias
    {
        score += 16.0;
        factors.push("Full 3-tier MTF alignment (5m+15m+1H)".into());
    } else if mtf_aligned
        || (ctx.structure.htf_1h_bias == target_bias && ctx.structure.mtf_15m_bias != opposing_bias)
    {
        score += 10.0;
        factors.push("MTF bias supportive".into());
    } else if is_range_rev && ctx.structure.htf_1h_bias != opposing_bias {
        score += 8.0;
        factors.push("Range/reversal context (non-opposing 1H)".into());
    } else if ctx.structure.htf_1h_bias == opposing_bias && !is_range_rev {
        score -= 8.0;
        factors.push("Counter-1H penalty (-8)".into());
    }

    // 2. Order Flow & Microstructure (+0..+14 / -8)
    let raw_flow = (ctx.flow.aggression_imbalance * 0.65 + ctx.flow.ofi * 0.35).clamp(-1.0, 1.0);
    let aligned_flow = if is_long { raw_flow } else { -raw_flow };
    if aligned_flow >= 0.25 {
        score += 12.0;
        factors.push(format!("Strong aligned flow ({:+.2})", aligned_flow));
    } else if aligned_flow >= 0.08 {
        score += 7.0;
        factors.push(format!("Supportive flow ({:+.2})", aligned_flow));
    } else if aligned_flow >= -0.05 {
        score += 3.0;
    } else if aligned_flow < -0.22 {
        score -= 8.0;
        factors.push(format!("Opposing flow penalty ({:+.2})", aligned_flow));
    }
    if absorption_supports_side(ctx.flow, side)
        && (is_range_rev || strategy_id.contains("pullback"))
    {
        score += 4.0;
        factors.push("Passive absorption confirmed".into());
    }

    // 3. Derivatives & Funding Carry (+0..+12 / -10)
    let fresh_buildup = (is_long && ctx.derivs.driver == DerivativesDriver::FreshLongBuildup)
        || (!is_long && ctx.derivs.driver == DerivativesDriver::FreshShortBuildup);
    let weak_unwind = (is_long && ctx.derivs.driver == DerivativesDriver::ShortCovering)
        || (!is_long && ctx.derivs.driver == DerivativesDriver::LongLiquidationUnwind);
    let crowded_our_side = if is_long {
        ctx.derivs.long_squeeze_score
    } else {
        ctx.derivs.short_squeeze_score
    };
    let opposing_squeeze = if is_long {
        ctx.derivs.short_squeeze_score
    } else {
        ctx.derivs.long_squeeze_score
    };

    if fresh_buildup {
        score += 9.0;
        factors.push("Fresh directional OI buildup".into());
    } else if weak_unwind {
        score -= 6.0;
        factors.push("Unwind-only OI driver (-6)".into());
    }
    if opposing_squeeze >= 58.0 && is_range_rev {
        score += 6.0;
        factors.push(format!("Opposing squeeze fuel ({:.0})", opposing_squeeze));
    }
    if crowded_our_side >= 58.0 {
        score -= 10.0;
        factors.push(format!("Crowded side penalty ({:.0})", crowded_our_side));
    } else {
        let fav_funding = if is_long {
            -ctx.derivs.funding_rate_bps
        } else {
            ctx.derivs.funding_rate_bps
        };
        if fav_funding >= 1.0 {
            score += 4.0;
            factors.push(format!("Favorable funding carry (+{:.1}bps)", fav_funding));
        } else if fav_funding >= -5.0 {
            score += 2.0;
        }
    }

    // 4. Structure, Participation & Closed-Bar Conviction (+0..+18)
    let fvg_hit = (is_long && ctx.structure.price_in_bullish_fvg)
        || (!is_long && ctx.structure.price_in_bearish_fvg);
    if fvg_hit {
        score += 6.0;
        factors.push("Active 3-candle FVG retest".into());
    }
    let sweep_hit = (is_long && ctx.structure.ssl_sweep_reclaim)
        || (!is_long && ctx.structure.bsl_sweep_reclaim);
    if sweep_hit {
        score += 7.0;
        factors.push("Closed-bar liquidity sweep reclaim".into());
    }
    let div_hit = (is_long
        && (ctx.structure.bullish_regular_divergence || ctx.structure.bullish_hidden_divergence))
        || (!is_long
            && (ctx.structure.bearish_regular_divergence
                || ctx.structure.bearish_hidden_divergence));
    if div_hit {
        score += 6.0;
        factors.push("Pivot-aligned RSI divergence".into());
    }
    if ctx.features.relative_volume_rvol >= 1.15 {
        score += 5.0;
        factors.push(format!("RVOL expansion ({:.2}x)", ctx.features.relative_volume_rvol));
    } else if ctx.features.relative_volume_rvol >= 0.85 {
        score += 2.0;
    }
    if ctx.features.bb_width_percentile <= 0.28 {
        score += 4.0;
        factors.push("Volatility squeeze compression".into());
    }
    let candle_aligned = ctx.structure.last_candle_bullish == is_long;
    if candle_aligned && ctx.structure.last_candle_body_ratio >= 0.45 {
        score += 4.0;
        factors.push("Clean directional closed bar".into());
    }
    let signed_z = if is_long {
        ctx.features.z_score_from_kalman
    } else {
        -ctx.features.z_score_from_kalman
    };
    if signed_z <= 1.25 {
        score += 3.0;
    } else if signed_z > 2.0 {
        score -= 5.0;
        factors.push(format!("Extended Z penalty ({:+.2})", signed_z));
    }

    // 5. Bayesian Scenario Posterior Fit (+0..+8)
    let raw_p_side = if is_long {
        ctx.prediction.scenarios.bullish_continuation
    } else {
        ctx.prediction.scenarios.bearish_reversal
    };
    let eff_p = if is_range_rev && ctx.regime.regime == MarketRegime::Sideways {
        (raw_p_side + ctx.prediction.scenarios.sideways_consolidation * 0.35).min(0.85)
    } else {
        raw_p_side
    };
    if eff_p >= 0.55 {
        score += 8.0;
    } else if eff_p >= 0.42 {
        score += 5.0;
    } else if eff_p >= 0.30 {
        score += 2.0;
    }

    let final_score = score.clamp(0.0, 100.0);
    let grade = if final_score >= GRADE_A_CONFLUENCE_MIN {
        SetupGrade::GradeA
    } else {
        SetupGrade::GradeB
    };
    (final_score, grade, factors)
}

/// 1. Trend Continuation Strategy (matured: active in Trending & Transition with strict 1H/5m alignment).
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
        &[MarketRegime::Trending, MarketRegime::Transition]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime) || ctx.regime.shock_detected {
            return None;
        }
        let side = ctx.prediction.preferred_side.or_else(|| {
            if ctx.structure.mtf_aligned_long
                && ctx.structure.htf_1h_bias == StructureBias::Bullish
                && ctx.features.kalman_velocity > 0.0
            {
                Some(Side::Long)
            } else if ctx.structure.mtf_aligned_short
                && ctx.structure.htf_1h_bias == StructureBias::Bearish
                && ctx.features.kalman_velocity < 0.0
            {
                Some(Side::Short)
            } else {
                None
            }
        })?;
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
        // In Transition regime, require explicit 1H directional backing so we don't chase noisy chop
        if ctx.regime.regime == MarketRegime::Transition {
            let htf_matches = match side {
                Side::Long => ctx.structure.htf_1h_bias == StructureBias::Bullish,
                Side::Short => ctx.structure.htf_1h_bias == StructureBias::Bearish,
            };
            if !htf_matches {
                return None;
            }
        }
        if !mtf_ok || ctx.structure.momentum_score < self.params.min_momentum {
            return None;
        }
        let trigger_bonus = if ctx.structure.momentum_score >= 42.0 && ctx.features.adx >= 22.0 {
            8.0
        } else {
            4.0
        };
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            trigger_bonus,
            format!(
                "Trending continuation {} aligned across MTF (Hurst {:.2}, ADX {:.1}, Mom {:.0})",
                side, ctx.features.hurst_exponent, ctx.features.adx, ctx.structure.momentum_score
            ),
        )
    }
}

/// 2. Mean-Reversion Range Strategy (active ONLY in Sideways regime with strict OU Half-Life gate).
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
                min_confidence: 32.0,
                max_z_overextension: 3.0,
                min_momentum: 10.0,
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
        let long_extreme = ctx.structure.bear_trap_detected
            || absorption_supports_side(ctx.flow, Side::Long)
            || spot <= ctx.liquidity.volume_profile.val
            || ctx.features.vwap_distance_atr <= -1.15
            || ctx.structure.rsi_14 <= 34.0
            || ctx.structure.bullish_regular_divergence;
        let short_extreme = ctx.structure.bull_trap_detected
            || absorption_supports_side(ctx.flow, Side::Short)
            || spot >= ctx.liquidity.volume_profile.vah
            || ctx.features.vwap_distance_atr >= 1.15
            || ctx.structure.rsi_14 >= 66.0
            || ctx.structure.bearish_regular_divergence;

        let side = if ctx.features.z_score_from_kalman <= -1.05
            && !ctx.structure.bull_trap_detected
            && long_extreme
        {
            Side::Long
        } else if ctx.features.z_score_from_kalman >= 1.05
            && !ctx.structure.bear_trap_detected
            && short_extreme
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
        let trigger_bonus = if ctx.features.z_score_from_kalman.abs() >= 1.35 {
            10.0
        } else {
            6.0
        };
        build_signal(
            self.id(),
            ctx,
            side,
            &dyn_params,
            trigger_bonus,
            format!(
                "Sideways range mean-reversion {} near value boundary (Z={:+.2}, RSI={:.0}, Hurst {:.2}{})",
                side,
                ctx.features.z_score_from_kalman,
                ctx.structure.rsi_14,
                ctx.features.hurst_exponent,
                hl_note
            ),
        )
    }
}

/// 3. Validated Breakout & Post-Breakout Retest Strategy (active in Trending / Transition regimes).
pub struct BreakoutVolatilityStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl BreakoutVolatilityStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "breakout_validated_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 1.9,
                min_confidence: 40.0,
                max_z_overextension: 2.5,
                min_momentum: 30.0,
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
        if !self.matches_regime(ctx.regime.regime) || ctx.regime.shock_detected {
            return None;
        }
        let squeeze_release = ctx.features.bb_width_percentile <= 0.28;
        let fresh_rvol_min = if squeeze_release { 0.90 } else { 1.05 };

        // Mode A: Fresh closed-bar BOS breakout with RVOL & supportive flow
        let fresh_long = ctx.structure.breakout_validated
            && ctx.structure.bos_bullish
            && ctx.features.relative_volume_rvol >= fresh_rvol_min
            && ctx.flow.aggression_imbalance >= 0.05;
        let fresh_short = ctx.structure.breakout_validated
            && ctx.structure.bos_bearish
            && ctx.features.relative_volume_rvol >= fresh_rvol_min
            && ctx.flow.aggression_imbalance <= -0.05;

        // Mode B: Clean 1..=3 bar post-breakout retest holding broken resistance/support!
        let retest_long = ctx.structure.recent_breakout_retest_long
            && !ctx.structure.bull_trap_detected
            && ctx.flow.aggression_imbalance >= -0.05
            && ctx.features.relative_volume_rvol >= 0.80;
        let retest_short = ctx.structure.recent_breakout_retest_short
            && !ctx.structure.bear_trap_detected
            && ctx.flow.aggression_imbalance <= 0.05
            && ctx.features.relative_volume_rvol >= 0.80;

        let (side, mode_tag, trigger_bonus) = if fresh_long {
            (Side::Long, "fresh BOS breakout", 9.0)
        } else if fresh_short {
            (Side::Short, "fresh BOS breakdown", 9.0)
        } else if retest_long {
            (Side::Long, "post-breakout retest hold", 10.0)
        } else if retest_short {
            (Side::Short, "post-breakdown retest hold", 10.0)
        } else {
            return None;
        };

        let squeeze_note = if squeeze_release {
            " [Volatility Squeeze Release]"
        } else {
            ""
        };
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            trigger_bonus,
            format!(
                "Validated {}{} {} (RVOL {:.2}x, flow {:+.2})",
                mode_tag,
                squeeze_note,
                side,
                ctx.features.relative_volume_rvol,
                ctx.flow.aggression_imbalance
            ),
        )
    }
}

/// 4. Squeeze Reversal Strategy (crowded positioning + liquidity sweep/trap + reversal confirmation).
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
                min_confidence: 35.0,
                max_z_overextension: 2.6,
                min_momentum: 20.0,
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
        &[
            MarketRegime::Transition,
            MarketRegime::Volatile,
            MarketRegime::Sideways,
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
        // Directed sweep only: the undirected liquidity-sweep flag must
        // not confirm both sides (AUDIT §3.1).
        let long_sweep = ctx.structure.ssl_sweep_reclaim
            || ctx.structure.bear_trap_detected;
        let short_sweep = ctx.structure.bsl_sweep_reclaim
            || ctx.structure.bull_trap_detected;

        let side = if ctx.derivs.short_squeeze_score >= 58.0
            && long_sweep
            && !ctx.structure.bull_trap_detected
            && ctx.structure.bias != StructureBias::Bearish
        {
            Side::Long
        } else if ctx.derivs.long_squeeze_score >= 58.0
            && short_sweep
            && !ctx.structure.bear_trap_detected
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
            9.0,
            format!(
                "Crowded squeeze {} after liquidity sweep (short_sq={:.0}, long_sq={:.0})",
                side, ctx.derivs.short_squeeze_score, ctx.derivs.long_squeeze_score
            ),
        )
    }
}

/// 5. Liquidity Sweep & Reclaim (Stop-Hunt Reversal / Turtle Soup — `liquidity-zones` skill).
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
                min_confidence: 30.0,
                max_z_overextension: 2.8,
                min_momentum: 15.0,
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
        let side = if (ctx.structure.ssl_sweep_reclaim
            || (ctx.structure.bear_trap_detected && ctx.structure.bullish_regular_divergence))
            && !ctx.structure.bull_trap_detected
            && (ctx.flow.aggression_imbalance >= -0.05
                || absorption_supports_side(ctx.flow, Side::Long)
                || ctx.structure.rsi_14 <= 44.0)
        {
            Side::Long
        } else if (ctx.structure.bsl_sweep_reclaim
            || (ctx.structure.bull_trap_detected && ctx.structure.bearish_regular_divergence))
            && !ctx.structure.bear_trap_detected
            && (ctx.flow.aggression_imbalance <= 0.05
                || absorption_supports_side(ctx.flow, Side::Short)
                || ctx.structure.rsi_14 >= 56.0)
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
            10.0,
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

/// 6. Session VWAP + 3-Candle FVG Pullback Reload (`fair-value-gaps` & `vwap-trading` skills).
///
/// Enters directional trend pullbacks precisely into unfilled 5m FVG or Session VWAP + hidden divergence / resumption.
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
                min_confidence: 36.0,
                max_z_overextension: 2.3,
                min_momentum: 18.0,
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
        let near_vwap_long =
            ctx.features.vwap_distance_atr >= -0.90 && ctx.features.vwap_distance_atr <= 0.50;
        let near_vwap_short =
            ctx.features.vwap_distance_atr <= 0.90 && ctx.features.vwap_distance_atr >= -0.50;
        let bullish_resumption =
            ctx.structure.last_candle_bullish && ctx.structure.last_candle_body_ratio >= 0.35;
        let bearish_resumption =
            !ctx.structure.last_candle_bullish && ctx.structure.last_candle_body_ratio >= 0.35;

        let (side, anchor, trigger_bonus) = if ctx.structure.mtf_aligned_long
            && !ctx.structure.bull_trap_detected
            && ctx.derivs.driver != DerivativesDriver::ShortCovering
            && ctx.flow.aggression_imbalance >= -0.10
            && (ctx.structure.price_in_bullish_fvg
                || (near_vwap_long
                    && (ctx.structure.bullish_hidden_divergence || bullish_resumption)))
        {
            (
                Side::Long,
                ctx.structure
                    .active_bullish_fvg
                    .map(|(lo, _)| lo)
                    .or(ctx.structure.nearest_fractal_swing_low),
                if ctx.structure.price_in_bullish_fvg {
                    10.0
                } else {
                    7.0
                },
            )
        } else if ctx.structure.mtf_aligned_short
            && !ctx.structure.bear_trap_detected
            && ctx.derivs.driver != DerivativesDriver::LongLiquidationUnwind
            && ctx.flow.aggression_imbalance <= 0.10
            && (ctx.structure.price_in_bearish_fvg
                || (near_vwap_short
                    && (ctx.structure.bearish_hidden_divergence || bearish_resumption)))
        {
            (
                Side::Short,
                ctx.structure
                    .active_bearish_fvg
                    .map(|(_, hi)| hi)
                    .or(ctx.structure.nearest_fractal_swing_high),
                if ctx.structure.price_in_bearish_fvg {
                    10.0
                } else {
                    7.0
                },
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
            trigger_bonus,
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

/// 7. Momentum Pullback Continuation Strategy (`pullback-trading` skill — bread-and-butter daily workhorse).
///
/// Captures high-R:R pullbacks into the Kalman/Session-VWAP value zone inside an intact 1H/15m directional
/// trend, confirming resumption via a clean closed-bar candle body or supportive order flow!
pub struct MomentumPullbackStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl MomentumPullbackStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "momentum_pullback_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 1.65,
                min_confidence: 35.0,
                max_z_overextension: 2.1,
                min_momentum: 15.0,
                max_hold_secs: 4 * 3600,
            },
        }
    }
}

impl QuantStrategy for MomentumPullbackStrategy {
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
        // Pullback value pocket: price cooled near Kalman level (not chasing > +0.95 ATR, not crashed < -0.95 ATR)
        let long_trend = (ctx.structure.htf_1h_bias == StructureBias::Bullish
            && ctx.structure.mtf_15m_bias != StructureBias::Bearish)
            || (ctx.structure.mtf_aligned_long && ctx.structure.mtf_15m_bias == StructureBias::Bullish);
        let short_trend = (ctx.structure.htf_1h_bias == StructureBias::Bearish
            && ctx.structure.mtf_15m_bias != StructureBias::Bullish)
            || (ctx.structure.mtf_aligned_short && ctx.structure.mtf_15m_bias == StructureBias::Bearish);

        let long_zone = (-0.95..=0.95).contains(&ctx.features.z_score_from_kalman)
            && ctx.features.vwap_distance_atr <= 1.25
            && ctx.structure.rsi_14 >= 38.0
            && ctx.structure.rsi_14 <= 66.0;
        let short_zone = (-0.95..=0.95).contains(&(-ctx.features.z_score_from_kalman))
            && ctx.features.vwap_distance_atr >= -1.25
            && ctx.structure.rsi_14 >= 34.0
            && ctx.structure.rsi_14 <= 62.0;

        let long_resume = (ctx.structure.last_candle_bullish
            && ctx.structure.last_candle_body_ratio >= 0.30)
            || ctx.flow.aggression_imbalance >= 0.12
            || ctx.structure.bullish_hidden_divergence;
        let short_resume = (!ctx.structure.last_candle_bullish
            && ctx.structure.last_candle_body_ratio >= 0.30)
            || ctx.flow.aggression_imbalance <= -0.12
            || ctx.structure.bearish_hidden_divergence;

        let side = if long_trend
            && long_zone
            && long_resume
            && !ctx.structure.bull_trap_detected
            && ctx.derivs.driver != DerivativesDriver::ShortCovering
            && ctx.derivs.long_squeeze_score < 60.0
            && ctx.flow.aggression_imbalance >= -0.12
        {
            Side::Long
        } else if short_trend
            && short_zone
            && short_resume
            && !ctx.structure.bear_trap_detected
            && ctx.derivs.driver != DerivativesDriver::LongLiquidationUnwind
            && ctx.derivs.short_squeeze_score < 60.0
            && ctx.flow.aggression_imbalance <= 0.12
        {
            Side::Short
        } else {
            return None;
        };

        let pb_bonus = if (1..=3).contains(&ctx.structure.pullback_bars_against_trend) {
            9.0
        } else {
            6.0
        };
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            pb_bonus,
            format!(
                "Momentum pullback {} into value zone (Z={:+.2}, VWAP={:+.2}ATR, 1H={:?}, pb_bars={}, body={:.0}%)",
                side,
                ctx.features.z_score_from_kalman,
                ctx.features.vwap_distance_atr,
                ctx.structure.htf_1h_bias,
                ctx.structure.pullback_bars_against_trend,
                ctx.structure.last_candle_body_ratio * 100.0
            ),
        )
    }
}

/// 8. Volatility Squeeze Expansion Strategy (`bollinger-bands` & `breakout-trading` skills).
///
/// Catches bar-1 directional expansion erupting out of tight multi-bar Bollinger/ATR compression
/// (works even in `Sideways` BEFORE lagging ADX/Hurst flip to `Trending`, capturing clean early R:R!).
pub struct VolatilitySqueezeExpansionStrategy {
    pub strategy_id: String,
    pub params: StrategyParams,
}

impl VolatilitySqueezeExpansionStrategy {
    pub fn default_v1() -> Self {
        Self {
            strategy_id: "volatility_squeeze_expansion_v1".into(),
            params: StrategyParams {
                sl_atr_multiplier: 1.75,
                min_confidence: 34.0,
                max_z_overextension: 2.4,
                min_momentum: 20.0,
                max_hold_secs: 3 * 3600,
            },
        }
    }
}

impl QuantStrategy for VolatilitySqueezeExpansionStrategy {
    fn id(&self) -> &str {
        &self.strategy_id
    }

    fn allowed_regimes(&self) -> &[MarketRegime] {
        &[
            MarketRegime::Sideways,
            MarketRegime::Transition,
            MarketRegime::Trending,
        ]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
        if !self.matches_regime(ctx.regime.regime) || ctx.regime.shock_detected {
            return None;
        }
        // Tight volatility compression prerequisite + expansion bar with volume participation
        if ctx.features.bb_width_percentile > 0.30 || ctx.features.atr_percentile > 0.52 {
            return None;
        }
        if ctx.features.relative_volume_rvol < 1.05 || ctx.structure.last_candle_body_ratio < 0.48 {
            return None;
        }

        let side = if ctx.structure.last_candle_bullish
            && !ctx.structure.bull_trap_detected
            && (ctx.features.kalman_velocity > 0.0
                || ctx.structure.bos_bullish
                || ctx.features.z_score_from_kalman >= 0.40)
            && ctx.flow.aggression_imbalance >= -0.05
            && ctx.derivs.long_squeeze_score < 62.0
        {
            Side::Long
        } else if !ctx.structure.last_candle_bullish
            && !ctx.structure.bear_trap_detected
            && (ctx.features.kalman_velocity < 0.0
                || ctx.structure.bos_bearish
                || ctx.features.z_score_from_kalman <= -0.40)
            && ctx.flow.aggression_imbalance <= 0.05
            && ctx.derivs.short_squeeze_score < 62.0
        {
            Side::Short
        } else {
            return None;
        };

        let trigger_bonus = if ctx.features.bb_width_percentile <= 0.18
            && ctx.features.relative_volume_rvol >= 1.25
        {
            12.0
        } else {
            8.0
        };
        build_signal(
            self.id(),
            ctx,
            side,
            &self.params,
            trigger_bonus,
            format!(
                "Volatility squeeze expansion {} (BB_pct={:.0}%, ATR_pct={:.0}%, RVOL={:.2}x, body={:.0}%)",
                side,
                ctx.features.bb_width_percentile * 100.0,
                ctx.features.atr_percentile * 100.0,
                ctx.features.relative_volume_rvol,
                ctx.structure.last_candle_body_ratio * 100.0
            ),
        )
    }
}

fn build_signal(
    id: &str,
    ctx: &StrategyContext<'_>,
    side: Side,
    params: &StrategyParams,
    primary_trigger_bonus: f64,
    rationale: String,
) -> Option<StrategySignal> {
    let default_anchor = match side {
        Side::Long => ctx.structure.nearest_fractal_swing_low,
        Side::Short => ctx.structure.nearest_fractal_swing_high,
    };
    build_signal_with_anchor(
        id,
        ctx,
        side,
        params,
        default_anchor,
        primary_trigger_bonus,
        rationale,
    )
}

/// Structure-Anchored Smart Hard SL & Graded Confluence Signal builder:
/// - Places Hard SL cleanly behind confirmed fractal swing / sweep wick / FVG boundary (+ 0.28x ATR anti-wick buffer),
///   clamped strictly within `[1.15x ATR, 2.35x ATR]` and `>= 0.45%` floor.
/// - Grades setup via objective `compute_confluence_score`:
///   `>= 72` -> `GradeA` (100% size), `56..72` -> `GradeB` (65% probe size), `< 56` -> rejected (`None`).
fn build_signal_with_anchor(
    id: &str,
    ctx: &StrategyContext<'_>,
    side: Side,
    params: &StrategyParams,
    structural_anchor: Option<Decimal>,
    primary_trigger_bonus: f64,
    rationale: String,
) -> Option<StrategySignal> {
    use rust_decimal::prelude::ToPrimitive;
    let spot = ctx.features.last_price;
    if spot <= 0.0 {
        return None;
    }

    let (confluence_score, setup_grade, confluence_factors) =
        compute_confluence_score(id, ctx, side, primary_trigger_bonus);
    if confluence_score < GRADE_B_CONFLUENCE_MIN {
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
    let graded_rationale = format!(
        "[{} · Conf {:.0}/100] {}",
        setup_grade.label(),
        confluence_score,
        rationale
    );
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
        rationale: graded_rationale,
        setup_grade,
        confluence_score_0_100: confluence_score,
        confluence_factors,
        consensus_count: 1,
    })
}

/// Evaluates ALL strategies in `strategies` on `ctx` instead of stopping at the first match:
/// - **Multi-Strategy Consensus**: when `>= 2` distinct strategies agree on the same side, boosts
///   confluence (`+8` per extra strategy, max `+14`), potentially promoting `GradeB -> GradeA`!
/// - **Cross-Strategy Conflict Arbiter**: when Long and Short strategies fire simultaneously,
///   rejects ambiguous tug-of-war (margin `< 12`) or dampens the stronger side by `-6` points!
pub fn evaluate_strategy_suite_with_consensus(
    strategies: &[Box<dyn QuantStrategy>],
    ctx: &StrategyContext<'_>,
) -> Option<StrategySignal> {
    evaluate_strategy_suite_adaptive(strategies, ctx, |_| false, |_, _| 1.0)
}

/// Adaptive consensus evaluator honoring runtime learning suspensions & Empirical Bayes weights:
/// - Skips any strategy where `is_suspended(id)` is `true` (e.g., auto-suspended due to decay or RolledBack).
/// - Scales effective confluence ranking gently via bounded `weight_fn(id, regime)` (`[0.40, 1.35]`)
///   so proven strategies win close tournaments while weak ones gracefully yield.
pub fn evaluate_strategy_suite_adaptive<F, W>(
    strategies: &[Box<dyn QuantStrategy>],
    ctx: &StrategyContext<'_>,
    is_suspended: F,
    weight_fn: W,
) -> Option<StrategySignal>
where
    F: Fn(&str) -> bool,
    W: Fn(&str, MarketRegime) -> f64,
{
    let mut longs: Vec<StrategySignal> = Vec::new();
    let mut shorts: Vec<StrategySignal> = Vec::new();

    for strat in strategies {
        let sid = strat.id();
        if is_suspended(sid) {
            continue;
        }
        if let Some(mut sig) = strat.evaluate(ctx) {
            let w = weight_fn(sid, ctx.regime.regime).clamp(0.40, 1.35);
            if (w - 1.0).abs() > 1e-4 {
                // Smooth bounded adjustment in roughly [-7, +5] confluence points (never overrides traps!)
                let adj = ((w - 1.0) * 12.0).clamp(-8.0, 5.0);
                sig.confluence_score_0_100 = (sig.confluence_score_0_100 + adj).clamp(0.0, 100.0);
                sig.confluence_factors
                    .push(format!("Adaptive weight {w:.2}x ({adj:+.1})"));
            }
            match sig.side {
                Side::Long => longs.push(sig),
                Side::Short => shorts.push(sig),
            }
        }
    }

    if longs.is_empty() && shorts.is_empty() {
        return None;
    }

    let sort_desc = |v: &mut Vec<StrategySignal>| {
        v.sort_by(|a, b| {
            b.confluence_score_0_100
                .partial_cmp(&a.confluence_score_0_100)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    };
    sort_desc(&mut longs);
    sort_desc(&mut shorts);

    let (mut winners, opposing_conflict) = match (longs.first(), shorts.first()) {
        (Some(l), Some(s)) => {
            let diff = l.confluence_score_0_100 - s.confluence_score_0_100;
            if diff.abs() < 12.0 {
                // Ambiguous cross-strategy conflict -> refuse trade cleanly!
                return None;
            } else if diff > 0.0 {
                (longs, true)
            } else {
                (shorts, true)
            }
        }
        (Some(_), None) => (longs, false),
        (None, Some(_)) => (shorts, false),
        (None, None) => return None,
    };

    let count = winners.len();
    let agreeing_ids: Vec<String> = winners.iter().map(|s| s.strategy_id.clone()).collect();
    let mut best = winners.remove(0);
    best.consensus_count = count.min(u8::MAX as usize) as u8;

    if count >= 2 {
        let boost = (((count - 1) as f64) * 8.0).min(14.0);
        best.confluence_score_0_100 = (best.confluence_score_0_100 + boost).clamp(0.0, 100.0);
        best.confluence_factors.push(format!(
            "Multi-strategy consensus ({count}x: +{})",
            boost as u32
        ));
        best.rationale.push_str(&format!(
            " [Consensus {}x: {}]",
            count,
            agreeing_ids.join("+")
        ));
    }

    if opposing_conflict {
        best.confluence_score_0_100 = (best.confluence_score_0_100 - 6.0).clamp(0.0, 100.0);
        best.confluence_factors
            .push("Opposing strategy conflict dampened (-6)".into());
        best.rationale
            .push_str(" [cross-strategy conflict dampened]");
    }

    if best.confluence_score_0_100 < GRADE_B_CONFLUENCE_MIN {
        return None;
    }
    best.setup_grade = if best.confluence_score_0_100 >= GRADE_A_CONFLUENCE_MIN {
        SetupGrade::GradeA
    } else {
        SetupGrade::GradeB
    };
    Some(best)
}

pub fn default_strategy_suite() -> Vec<Box<dyn QuantStrategy>> {
    build_strategy_suite_with_overrides(&[])
}

/// Builds the full 8-strategy suite applying any evolved/promoted Champion `StrategyParams` overrides
/// keyed by `strategy_id` (so `StrategyEvolutionManager` actually drives live strategy behavior!).
pub fn build_strategy_suite_with_overrides(
    overrides: &[(String, StrategyParams)],
) -> Vec<Box<dyn QuantStrategy>> {
    let find_params = |id: &str| -> Option<StrategyParams> {
        overrides
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, p)| p.clone())
    };
    let mut s1 = TrendContinuationStrategy::default_v1();
    if let Some(p) = find_params(&s1.strategy_id) {
        s1.params = p;
    }
    let mut s2 = VwapFvgPullbackStrategy::default_v1();
    if let Some(p) = find_params(&s2.strategy_id) {
        s2.params = p;
    }
    let mut s3 = MomentumPullbackStrategy::default_v1();
    if let Some(p) = find_params(&s3.strategy_id) {
        s3.params = p;
    }
    let mut s4 = VolatilitySqueezeExpansionStrategy::default_v1();
    if let Some(p) = find_params(&s4.strategy_id) {
        s4.params = p;
    }
    let mut s5 = BreakoutVolatilityStrategy::default_v1();
    if let Some(p) = find_params(&s5.strategy_id) {
        s5.params = p;
    }
    let mut s6 = MeanReversionRangeStrategy::default_v1();
    if let Some(p) = find_params(&s6.strategy_id) {
        s6.params = p;
    }
    let mut s7 = LiquiditySweepReclaimStrategy::default_v1();
    if let Some(p) = find_params(&s7.strategy_id) {
        s7.params = p;
    }
    let mut s8 = SqueezeReversalStrategy::default_v1();
    if let Some(p) = find_params(&s8.strategy_id) {
        s8.params = p;
    }
    vec![
        Box::new(s1),
        Box::new(s2),
        Box::new(s3),
        Box::new(s4),
        Box::new(s5),
        Box::new(s6),
        Box::new(s7),
        Box::new(s8),
    ]
}

/// Builds a regime-matched single-candidate strategy suite with `params` so `research-worker`
/// and purged walk-forward validation evaluate each evolved candidate's ACTUAL parameters!
pub fn build_candidate_strategy_suite(
    target_regime: MarketRegime,
    strategy_id: &str,
    params: StrategyParams,
) -> Vec<Box<dyn QuantStrategy>> {
    match target_regime {
        MarketRegime::Trending => vec![
            Box::new(TrendContinuationStrategy {
                strategy_id: strategy_id.to_string(),
                params: params.clone(),
            }),
            Box::new(MomentumPullbackStrategy {
                strategy_id: format!("{strategy_id}_mpb"),
                params,
            }),
        ],
        MarketRegime::Sideways => vec![
            Box::new(MeanReversionRangeStrategy {
                strategy_id: strategy_id.to_string(),
                params: params.clone(),
            }),
            Box::new(LiquiditySweepReclaimStrategy {
                strategy_id: format!("{strategy_id}_lsw"),
                params,
            }),
        ],
        MarketRegime::Transition => vec![
            Box::new(BreakoutVolatilityStrategy {
                strategy_id: strategy_id.to_string(),
                params: params.clone(),
            }),
            Box::new(VolatilitySqueezeExpansionStrategy {
                strategy_id: format!("{strategy_id}_vse"),
                params,
            }),
        ],
        MarketRegime::Volatile => vec![
            Box::new(SqueezeReversalStrategy {
                strategy_id: strategy_id.to_string(),
                params: params.clone(),
            }),
            Box::new(LiquiditySweepReclaimStrategy {
                strategy_id: format!("{strategy_id}_lsw"),
                params,
            }),
        ],
    }
}
