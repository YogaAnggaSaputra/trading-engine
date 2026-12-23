use domain::{ContractSpec, DomainError, OperationalMode, RiskHardLimits};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use statistics::fractional_kelly_risk_fraction;
use utoipa::ToSchema;

pub mod feasibility;
pub use feasibility::{
    check_sizing_feasibility, CachedFeasibilityRejection, FeasibilityCache, FeasibilityInputs,
    FeasibilityReason, SizingFeasibility,
};

/// Autonomous account equity tier detected live from Binance wallet balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapitalTier {
    /// $5 .. $14.99 (e.g. IDR 100k ~ 6 USDT, 10 USDT): 1 pos, 5x isolated, 50/50% or 100% exits, $5-min alts.
    Nano,
    /// $15 .. $49.99 (e.g. 20 USDT): 1 pos, 5x isolated, 50/50% -> 3-stage when notional allows.
    Micro,
    /// $50 .. $199.99: up to 2 pos, 5x isolated, 200% exposure.
    Mini,
    /// $200 .. $749.99 (e.g. 300 USDT): up to 3 pos, 6x isolated, BTC/ETH unlocked.
    Small,
    /// $750 .. $4,999.99 (e.g. 1,000 USDT): up to 4 pos, 8x isolated, full 3-stage exits.
    Standard,
    /// >= $5,000 (e.g. 10,000+ USDT): up to 4 pos, institutional preservation risk (0.60%).
    Institutional,
}

/// Notional-aware partial take-profit schedule guaranteeing every split respects Binance `min_notional`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PartialExitMode {
    /// Position notional < 2.1x min_notional -> close 100% in 1 clean exit (zero `-4164` dust rejections).
    SingleStage100,
    /// Position notional in [2.1x, 4.2x) min_notional (e.g. $11..$21 on $5 pair) -> 2 stages (50% / 50%).
    TwoStage50_50,
    /// Position notional >= 4.2x min_notional (e.g. >= $21 on $5 pair) -> full 3 stages (40% / 35% / 25%).
    ThreeStage40_35_25,
}

/// Self-adapting trading parameters computed strictly INSIDE operator immutable `RiskHardLimits`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AdaptiveCapitalProfile {
    pub tier: CapitalTier,
    pub equity_usdt: Decimal,
    pub effective_max_risk_per_trade_pct: Decimal,
    pub effective_max_leverage: Decimal,
    pub effective_max_open_positions: usize,
    pub effective_max_portfolio_exposure_pct: Decimal,
    pub effective_margin_reserve_pct: Decimal,
    pub max_affordable_notional_usdt: Decimal,
    pub default_partial_exit_mode: PartialExitMode,
    pub summary: String,
}

/// Selects the safe partial-close schedule given actual position notional and contract `min_notional`.
pub fn choose_partial_exit_mode(
    position_notional_usdt: Decimal,
    min_notional_usdt: Decimal,
) -> PartialExitMode {
    let min_n = min_notional_usdt.max(Decimal::ONE);
    if position_notional_usdt >= min_n * Decimal::new(42, 1) {
        PartialExitMode::ThreeStage40_35_25
    } else if position_notional_usdt >= min_n * Decimal::new(21, 1) {
        PartialExitMode::TwoStage50_50
    } else {
        PartialExitMode::SingleStage100
    }
}

/// Automatically adapts position count, leverage ceiling, risk budget, margin reserve, affordable pair
/// threshold, and partial-close staging to live account equity ($5 -> $10 -> $20 -> $300 -> $1k -> $10k+).
/// HARD AUTONOMY INVARIANT: Never raises risk, leverage, exposure, or open positions above `limits`!
pub fn resolve_capital_profile(
    equity_usdt: Decimal,
    limits: &RiskHardLimits,
) -> AdaptiveCapitalProfile {
    let eq = equity_usdt.max(Decimal::ZERO);
    let (tier, raw_risk, raw_lev, raw_pos, raw_exp, raw_res) = if eq < Decimal::new(15, 0) {
        (
            CapitalTier::Nano,
            Decimal::new(50, 1),  // 5.0% (~$0.25-$0.50 risk on $5-$10)
            Decimal::new(5, 0),   // 5x isolated
            1usize,
            Decimal::new(300, 0), // 300% exposure -> $15-$30 notional on $5-$10
            Decimal::new(35, 0),  // 35% untouched fee/funding buffer
        )
    } else if eq < Decimal::new(50, 0) {
        (
            CapitalTier::Micro,
            Decimal::new(30, 1),  // 3.0% (~$0.60 on $20)
            Decimal::new(5, 0),   // 5x isolated
            1usize,
            Decimal::new(250, 0),
            Decimal::new(35, 0),
        )
    } else if eq < Decimal::new(200, 0) {
        (
            CapitalTier::Mini,
            Decimal::new(20, 1),  // 2.0%
            Decimal::new(5, 0),
            2usize,
            Decimal::new(200, 0),
            Decimal::new(30, 0),
        )
    } else if eq < Decimal::new(750, 0) {
        (
            CapitalTier::Small,
            Decimal::new(125, 2), // 1.25% (~$3.75 on $300 -> BTC/ETH unlocked!)
            Decimal::new(6, 0),
            3usize,
            Decimal::new(180, 0),
            Decimal::new(30, 0),
        )
    } else if eq < Decimal::new(5_000, 0) {
        (
            CapitalTier::Standard,
            Decimal::new(85, 2),  // 0.85% (~$8.50 on $1,000)
            Decimal::new(8, 0),
            4usize,
            Decimal::new(150, 0),
            Decimal::new(30, 0),
        )
    } else {
        (
            CapitalTier::Institutional,
            Decimal::new(60, 2),  // 0.60% ($60 on $10,000 -> capital preservation)
            Decimal::new(10, 0),
            4usize,
            Decimal::new(150, 0),
            Decimal::new(30, 0),
        )
    };

    // Enforce immutable operator Hard Risk Limits (can ONLY tighten, NEVER exceed!)
    let eff_risk = raw_risk.min(limits.max_risk_per_trade_pct);
    let eff_lev = raw_lev
        .min(limits.max_leverage_hard_cap)
        .max(limits.min_leverage_policy);
    let eff_pos = raw_pos.min(limits.max_open_positions).max(1);
    let eff_exp = raw_exp.min(limits.max_portfolio_exposure_pct);
    let eff_res = raw_res.max(limits.mandatory_margin_reserve_pct).min(Decimal::new(80, 0));

    let allocatable_frac = (Decimal::new(100, 0) - eff_res) / Decimal::new(100, 0);
    let max_by_margin = eq * allocatable_frac * eff_lev;
    let max_by_exp = eq * eff_exp / Decimal::new(100, 0);
    // Estimate typical single-position notional ceiling for pair affordability screening
    let max_affordable_notional = max_by_margin.min(max_by_exp).round_dp(2);
    let default_partial = choose_partial_exit_mode(max_affordable_notional, Decimal::new(5, 0));

    AdaptiveCapitalProfile {
        tier,
        equity_usdt: eq.round_dp(4),
        effective_max_risk_per_trade_pct: eff_risk,
        effective_max_leverage: eff_lev,
        effective_max_open_positions: eff_pos,
        effective_max_portfolio_exposure_pct: eff_exp,
        effective_margin_reserve_pct: eff_res,
        max_affordable_notional_usdt: max_affordable_notional,
        default_partial_exit_mode: default_partial,
        summary: format!(
            "Tier={:?} (equity={} USDT): risk<={}%, lev<={}x, max_pos={}, exp<={}%, reserve>={}%, max_notional={} USDT, partial={:?}",
            tier,
            eq.round_dp(2),
            eff_risk,
            eff_lev,
            eff_pos,
            eff_exp,
            eff_res,
            max_affordable_notional,
            default_partial
        ),
    }
}

/// Optional Fractional Kelly + Continuous Volatility Targeting inputs for precision sizing.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct KellyVolContext {
    /// Calibrated win probability `p` in (0, 1) (ideally Wilson-lower-bounded or accountability-calibrated).
    pub calibrated_win_prob: f64,
    /// Expected net payoff ratio `b` (R:R).
    pub expected_rr: f64,
    /// Fractional Kelly multiplier (default 0.25 = Quarter-Kelly; bounded in [0.05, 0.50]).
    pub kelly_fraction_mult: f64,
    /// Target per-bar volatility for continuous Volatility Targeting (default 0.008 = 0.8%/5m bar).
    pub target_bar_vol: f64,
    /// Current conditional forecast volatility (e.g. max(GARCH(1,1), EWMA, Yang-Zhang)).
    pub current_forecast_vol: f64,
    /// Setup quality scale (`1.0` for Grade A, `0.65` for Grade B reduced-risk probe; strictly `<= 1.0`).
    #[serde(default = "default_grade_risk_scale")]
    pub setup_grade_risk_scale: f64,
}

fn default_grade_risk_scale() -> f64 {
    1.0
}

impl KellyVolContext {
    pub fn quarter_kelly(win_prob: f64, expected_rr: f64, forecast_vol: f64) -> Self {
        Self {
            calibrated_win_prob: win_prob,
            expected_rr,
            kelly_fraction_mult: 0.25,
            target_bar_vol: 0.008,
            current_forecast_vol: forecast_vol,
            setup_grade_risk_scale: 1.0,
        }
    }

    /// Applies Setup Grade scaling (`GradeA = 1.0`, `GradeB = 0.65`) strictly `<= 1.0` (can ONLY reduce risk!).
    pub fn with_setup_grade_scale(mut self, scale: f64) -> Self {
        self.setup_grade_risk_scale = scale.clamp(0.25, 1.0);
        self
    }

    /// Tier-aware Kelly & Volatility Targeting:
    /// - On Nano/Micro accounts (`equity < $50`) when `losing_streak == 0` and `mode == Opportunity`,
    ///   uses **Half-Kelly (`0.50x`)** + `1.1%` target bar vol so clean setups utilize `$11-$15` notional
    ///   (unlocking `TwoStage50_50` and ~2x higher profit per win) strictly INSIDE the tier & Hard Risk caps!
    /// - Immediately reverts to conservative **Quarter-Kelly (`0.25x`)** on any loss (`losing_streak >= 1`),
    ///   defensive mode, or larger tiers (`Mini` -> `Institutional`).
    pub fn for_capital_tier(
        tier: CapitalTier,
        losing_streak: u32,
        mode: OperationalMode,
        win_prob: f64,
        expected_rr: f64,
        forecast_vol: f64,
    ) -> Self {
        let use_half_kelly = matches!(tier, CapitalTier::Nano | CapitalTier::Micro)
            && losing_streak == 0
            && mode == OperationalMode::Opportunity;
        Self {
            calibrated_win_prob: win_prob,
            expected_rr,
            kelly_fraction_mult: if use_half_kelly { 0.50 } else { 0.25 },
            target_bar_vol: if use_half_kelly { 0.011 } else { 0.008 },
            current_forecast_vol: forecast_vol,
            setup_grade_risk_scale: 1.0,
        }
    }
}

/// Estimated execution friction for sizing (Phase 5): spread + slippage
/// actually expected for this symbol/size, replacing the flat 20 bps.
/// A floor keeps a suspiciously perfect book from sizing as if free;
/// when no estimate is available the caller passes `None` and sizing
/// falls back to the conservative legacy 20 bps (labelled in notes).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct ExecutionCostEstimate {
    pub spread_bps: f64,
    pub slippage_bps: f64,
    /// Round-trip fee bps charged on the stop-out path (maker+taker).
    #[serde(default)]
    pub fee_bps: f64,
}

pub const FRICTION_FLOOR_BPS: f64 = 5.0;
pub const FRICTION_FALLBACK_BPS: f64 = 20.0;
pub const FRICTION_CAP_BPS: f64 = 100.0;

impl ExecutionCostEstimate {
    pub fn new(spread_bps: f64, slippage_bps: f64, fee_bps: f64) -> Self {
        Self { spread_bps, slippage_bps, fee_bps }
    }
    /// Floored, capped friction in bps. Non-finite/negative parts count as 0
    /// before the floor, so garbage input can never size friction-free.
    pub fn friction_bps(&self) -> f64 {
        let sum: f64 = [self.spread_bps, self.slippage_bps, self.fee_bps]
            .iter()
            .map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 })
            .sum();
        sum.clamp(FRICTION_FLOOR_BPS, FRICTION_CAP_BPS)
    }
}

/// Portfolio-state inputs for the unified effective risk cap. All fields
/// only ever reduce the cap (downward unification): feasibility and
/// actual sizing must read the SAME cap from `effective_risk_cap`, so a
/// candidate can never pass feasibility at the tier cap (e.g. 0.75%)
/// and then deterministically die in sizing at the streak-reduced cap
/// (streak 3, grade A: 0.75% * 0.45 = 0.3375%).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, ToSchema)]
pub struct RiskCapContext {
    pub daily_drawdown_pct: Decimal,
    pub weekly_drawdown_pct: Decimal,
    pub total_drawdown_pct: Decimal,
    /// Current portfolio heat: total notional exposure as % of equity.
    pub portfolio_exposure_pct: Decimal,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct EffectiveRiskCap {
    /// Unified cap in % of equity (bump ceiling + sizing budget base).
    pub cap_pct: Decimal,
    pub tier_cap_pct: Decimal,
    pub streak_mult: Decimal,
    pub grade_mult: Decimal,
    pub drawdown_mult: Decimal,
    pub volatility_mult: Decimal,
    pub heat_mult: Decimal,
    /// Drawdown at/over a hard limit: cap is 0, entries halt. Decay or
    /// any other factor can never relax this.
    pub hard_halt: bool,
}

pub fn streak_risk_multiplier(losing_streak: u32) -> Decimal {
    match losing_streak {
        0 => Decimal::ONE,
        1 => Decimal::new(85, 2),
        2 => Decimal::new(65, 2),
        3 => Decimal::new(45, 2),
        _ => Decimal::new(25, 2),
    }
}

/// Drawdown factor by worst drawdown fraction of its hard limit:
/// 1.0 below 35%, 0.75 from 35%, 0.50 from 65%, 0 (hard halt) at 100%.
pub fn drawdown_risk_multiplier(fraction_of_limit: Decimal) -> Decimal {
    if fraction_of_limit >= Decimal::ONE {
        Decimal::ZERO
    } else if fraction_of_limit >= Decimal::new(65, 2) {
        Decimal::new(50, 2)
    } else if fraction_of_limit >= Decimal::new(35, 2) {
        Decimal::new(75, 2)
    } else {
        Decimal::ONE
    }
}

/// Portfolio-heat factor by exposure fraction of the exposure cap:
/// 1.0 up to 50% heat, 0.75 to 75%, 0.50 below 100%, 0 at/over cap.
pub fn heat_risk_multiplier(fraction_of_cap: Decimal) -> Decimal {
    if fraction_of_cap >= Decimal::ONE {
        Decimal::ZERO
    } else if fraction_of_cap > Decimal::new(75, 2) {
        Decimal::new(50, 2)
    } else if fraction_of_cap > Decimal::new(50, 2) {
        Decimal::new(75, 2)
    } else {
        Decimal::ONE
    }
}

/// Volatility multiplier exactly as sizing applies it: continuous vol
/// targeting when a Kelly/vol context exists, ATR bands otherwise.
pub fn volatility_risk_multiplier(atr_pct: f64, kelly_ctx: Option<KellyVolContext>) -> Decimal {
    if let Some(kctx) = kelly_ctx {
        let target_v = kctx.target_bar_vol.max(0.002);
        let cur_v = kctx.current_forecast_vol.max(atr_pct * 0.5).max(0.002);
        Decimal::from_f64((target_v / cur_v).clamp(0.35, 1.0))
            .unwrap_or(Decimal::ONE)
            .round_dp(3)
    } else if atr_pct > 0.02 {
        Decimal::new(60, 2)
    } else if atr_pct > 0.012 {
        Decimal::new(80, 2)
    } else {
        Decimal::ONE
    }
}

/// THE unified effective risk cap. Feasibility (risk budget + bump
/// ceiling) and actual sizing (budget base + min-notional bump ceiling)
/// both call this with the same inputs; every factor is <= 1, so the
/// cap only ever moves down from the tier/hard cap, never up.
#[allow(clippy::too_many_arguments)]
pub fn effective_risk_cap(
    profile: &AdaptiveCapitalProfile,
    limits: &RiskHardLimits,
    losing_streak: u32,
    grade_scale: f64,
    atr_pct: f64,
    kelly_ctx: Option<KellyVolContext>,
    ctx: RiskCapContext,
) -> EffectiveRiskCap {
    let frac = |dd: Decimal, lim: Decimal| {
        if lim > Decimal::ZERO && dd > Decimal::ZERO {
            dd / lim
        } else {
            Decimal::ZERO
        }
    };
    let dd_frac = frac(ctx.daily_drawdown_pct, limits.max_daily_drawdown_pct)
        .max(frac(ctx.weekly_drawdown_pct, limits.max_weekly_drawdown_pct))
        .max(frac(ctx.total_drawdown_pct, limits.max_total_drawdown_pct));
    let drawdown_mult = drawdown_risk_multiplier(dd_frac);
    let heat_frac = if profile.effective_max_portfolio_exposure_pct > Decimal::ZERO
        && ctx.portfolio_exposure_pct > Decimal::ZERO
    {
        ctx.portfolio_exposure_pct / profile.effective_max_portfolio_exposure_pct
    } else {
        Decimal::ZERO
    };
    let heat_mult = heat_risk_multiplier(heat_frac);
    let streak_mult = streak_risk_multiplier(losing_streak);
    let grade_mult = Decimal::from_f64(grade_scale.clamp(0.25, 1.0))
        .unwrap_or(Decimal::ONE)
        .round_dp(3);
    let volatility_mult = volatility_risk_multiplier(atr_pct, kelly_ctx);
    let hard_halt = drawdown_mult <= Decimal::ZERO;
    let cap_pct = (profile.effective_max_risk_per_trade_pct
        * streak_mult
        * grade_mult
        * drawdown_mult
        * volatility_mult
        * heat_mult)
        .min(profile.effective_max_risk_per_trade_pct)
        .min(limits.max_risk_per_trade_pct);
    EffectiveRiskCap {
        cap_pct,
        tier_cap_pct: profile.effective_max_risk_per_trade_pct,
        streak_mult,
        grade_mult,
        drawdown_mult,
        volatility_mult,
        heat_mult,
        hard_halt,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SizingPlan {
    pub quantity: Decimal,
    pub notional_usdt: Decimal,
    pub required_margin_usdt: Decimal,
    pub leverage: Decimal,
    pub risk_usdt: Decimal,
    pub risk_pct_of_equity: Decimal,
    pub estimated_liquidation_distance_pct: Decimal,
    #[serde(default)]
    pub kelly_risk_pct_suggested: Option<Decimal>,
    #[serde(default)]
    pub vol_target_multiplier: Decimal,
    #[serde(default = "default_tier")]
    pub capital_tier: CapitalTier,
    #[serde(default = "default_partial_mode")]
    pub partial_exit_mode: PartialExitMode,
    /// Friction actually charged in sizing, bps of entry (spread+slippage estimate, floored).
    #[serde(default)]
    pub friction_bps: f64,
    #[serde(default)]
    pub bumped_to_min_notional: bool,
    pub notes: String,
}

fn default_tier() -> CapitalTier {
    CapitalTier::Standard
}

fn default_partial_mode() -> PartialExitMode {
    PartialExitMode::ThreeStage40_35_25
}

/// Intelligent Capital Management (PRD Doc 05 Sec 1):
/// - Dynamic Position Sizing from equity, risk budget, SL distance, volatility & mode multiplier.
/// - Adaptive Leverage calculated strictly from SL distance, volatility & liquidation safety buffer
///   (NEVER simply from high prediction confidence!).
/// - Mandatory Margin Reservation (e.g. 30% equity untouched).
/// - Anti-Revenge Trading: losing streaks strictly REDUCE risk, never increase it.
#[allow(clippy::too_many_arguments)]
pub fn compute_position_sizing(
    equity_usdt: Decimal,
    available_margin_usdt: Decimal,
    entry_price: Decimal,
    hard_sl: Decimal,
    atr_pct: f64,
    mode: OperationalMode,
    losing_streak: u32,
    limits: &RiskHardLimits,
    spec: &ContractSpec,
) -> Result<SizingPlan, DomainError> {
    compute_position_sizing_with_costs(
        equity_usdt,
        available_margin_usdt,
        entry_price,
        hard_sl,
        atr_pct,
        mode,
        losing_streak,
        limits,
        spec,
        None,
        None,
    )
}

/// Intelligent Capital Management with Quarter-Kelly (`0.25x`) & Continuous Volatility Targeting.
/// HARD INVARIANT: Kelly & Vol Targeting may ONLY optimize/compress risk within `(0, max_risk_per_trade_pct]` —
/// they can NEVER raise risk above the immutable `limits.max_risk_per_trade_pct`!
#[allow(clippy::too_many_arguments)]
pub fn compute_position_sizing_with_kelly(
    equity_usdt: Decimal,
    available_margin_usdt: Decimal,
    entry_price: Decimal,
    hard_sl: Decimal,
    atr_pct: f64,
    mode: OperationalMode,
    losing_streak: u32,
    limits: &RiskHardLimits,
    spec: &ContractSpec,
    kelly_ctx: Option<KellyVolContext>,
) -> Result<SizingPlan, DomainError> {
    compute_position_sizing_with_costs(
        equity_usdt,
        available_margin_usdt,
        entry_price,
        hard_sl,
        atr_pct,
        mode,
        losing_streak,
        limits,
        spec,
        kelly_ctx,
        None,
    )
}

/// Full sizing entry point (Phase 5): Kelly/vol context plus an estimated
/// spread+slippage friction. `cost_estimate=None` keeps the conservative
/// 20 bps fallback for callers that have no book estimate yet.
#[allow(clippy::too_many_arguments)]
pub fn compute_position_sizing_with_costs(
    equity_usdt: Decimal,
    available_margin_usdt: Decimal,
    entry_price: Decimal,
    hard_sl: Decimal,
    atr_pct: f64,
    mode: OperationalMode,
    losing_streak: u32,
    limits: &RiskHardLimits,
    spec: &ContractSpec,
    kelly_ctx: Option<KellyVolContext>,
    cost_estimate: Option<ExecutionCostEstimate>,
) -> Result<SizingPlan, DomainError> {
    compute_position_sizing_with_risk_context(
        equity_usdt, available_margin_usdt, entry_price, hard_sl, atr_pct, mode,
        losing_streak, limits, spec, kelly_ctx, cost_estimate, RiskCapContext::default(),
    )
}

/// Sizing with portfolio-state risk context (drawdown/heat). The unified
/// `effective_risk_cap` computed here is the same cap feasibility used.
#[allow(clippy::too_many_arguments)]
pub fn compute_position_sizing_with_risk_context(
    equity_usdt: Decimal,
    available_margin_usdt: Decimal,
    entry_price: Decimal,
    hard_sl: Decimal,
    atr_pct: f64,
    mode: OperationalMode,
    losing_streak: u32,
    limits: &RiskHardLimits,
    spec: &ContractSpec,
    kelly_ctx: Option<KellyVolContext>,
    cost_estimate: Option<ExecutionCostEstimate>,
    risk_ctx: RiskCapContext,
) -> Result<SizingPlan, DomainError> {
    if equity_usdt <= Decimal::ZERO || entry_price <= Decimal::ZERO {
        return Err(DomainError::RiskViolation("Equity and entry price must be positive".into()));
    }
    let sl_dist = (entry_price - hard_sl).abs();
    let sl_dist_pct = sl_dist / entry_price;
    if sl_dist_pct < Decimal::new(15, 4) {
        return Err(DomainError::RiskViolation(format!(
            "Stop loss distance {:.3}% is dangerously tight (< 0.15%)",
            sl_dist_pct * Decimal::new(100, 0)
        )));
    }

    let profile = resolve_capital_profile(equity_usdt, limits);

    let mode_mult = mode.risk_multiplier();
    if mode_mult <= Decimal::ZERO {
        return Err(DomainError::RiskViolation(format!(
            "Operational mode {:?} forbids allocating new risk capital",
            mode
        )));
    }

    // Unified effective cap (streak/grade/drawdown/volatility/heat),
    // identical to the feasibility cap. Downward only, never above tier.
    let grade_scale_f64 = kelly_ctx
        .map(|k| k.setup_grade_risk_scale.clamp(0.25, 1.0))
        .unwrap_or(1.0);
    let cap = effective_risk_cap(
        &profile, limits, losing_streak, grade_scale_f64, atr_pct, kelly_ctx, risk_ctx,
    );
    if cap.hard_halt {
        return Err(DomainError::RiskViolation(
            "NO_TRADE:DRAWDOWN_HARD_HALT drawdown at/over hard limit; streak decay cannot relax this".into(),
        ));
    }
    let grade_mult = cap.grade_mult;
    let vol_mult = cap.volatility_mult;
    let kelly_risk_suggested = if let Some(kctx) = kelly_ctx {
        let f_kelly = fractional_kelly_risk_fraction(
            kctx.calibrated_win_prob,
            kctx.expected_rr,
            kctx.kelly_fraction_mult * grade_scale_f64,
        );
        if f_kelly <= 0.0 {
            return Err(DomainError::RiskViolation(format!(
                "Fractional Kelly rejected trade: non-positive mathematical edge (p={:.2}, RR={:.2})",
                kctx.calibrated_win_prob, kctx.expected_rr
            )));
        }
        let k_pct = Decimal::from_f64((f_kelly * 100.0).min(25.0))
            .unwrap_or(profile.effective_max_risk_per_trade_pct)
            .round_dp(4);
        Some(k_pct)
    } else {
        None
    };

    // Mode multiplier applies to the raw budget only; the min-notional
    // bump ceiling is the unified cap itself (same as feasibility).
    let base_effective_risk_pct = (cap.cap_pct * mode_mult)
        .min(profile.effective_max_risk_per_trade_pct)
        .min(limits.max_risk_per_trade_pct);
    // Modulate by Fractional Kelly strictly INSIDE the tier & immutable Hard Risk cap!
    let effective_risk_pct = match kelly_risk_suggested {
        Some(k_pct) => base_effective_risk_pct
            .min(k_pct)
            .min(limits.max_risk_per_trade_pct),
        None => base_effective_risk_pct,
    };
    let risk_usdt = equity_usdt * effective_risk_pct / Decimal::new(100, 0);

    // Friction from the estimated spread+slippage+fees for this symbol/size
    // (floored), not a flat 20 bps: tight books size up to the same risk
    // budget, wide books size down. No estimate => conservative fallback.
    let friction_bps = cost_estimate
        .map(|c| c.friction_bps())
        .unwrap_or(FRICTION_FALLBACK_BPS);
    let friction_frac = Decimal::from_f64(friction_bps / 10_000.0).unwrap_or(Decimal::new(20, 4));
    let friction_per_unit = entry_price * friction_frac;
    let effective_sl_dist = sl_dist + friction_per_unit;

    // Raw position quantity from fixed risk budget: qty * (sl_dist + friction) = risk_usdt
    let raw_qty = risk_usdt / effective_sl_dist;

    // Adaptive Leverage: ensure liquidation price is at least 2.5x further than Hard SL
    // plus maintenance margin cushion, capped by BOTH CapitalTier and Hard Limits!
    let safety_liq_buffer = (sl_dist_pct * Decimal::new(25, 1)) + spec.maintenance_margin_rate;
    let safe_lev_from_sl = if safety_liq_buffer > Decimal::ZERO {
        (Decimal::ONE / safety_liq_buffer).floor()
    } else {
        limits.min_leverage_policy
    };
    let vol_lev_cap = Decimal::from_f64((0.06 / atr_pct.max(0.004)).floor())
        .unwrap_or(limits.min_leverage_policy)
        .max(limits.min_leverage_policy);

    let leverage = safe_lev_from_sl
        .min(vol_lev_cap)
        .min(profile.effective_max_leverage)
        .min(limits.max_leverage_hard_cap)
        .min(spec.max_leverage)
        .max(limits.min_leverage_policy);

    // Enforce Tier-Aware Capital Reservation (keep mandatory reserve untouched for fee & funding!)
    let reserve_usdt =
        equity_usdt * profile.effective_margin_reserve_pct / Decimal::new(100, 0);
    let allocatable_margin = (available_margin_usdt - reserve_usdt).max(Decimal::ZERO);
    if allocatable_margin <= Decimal::ZERO {
        return Err(DomainError::RiskViolation(
            "Insufficient free margin above mandatory capital reservation".into(),
        ));
    }

    let max_notional_by_margin = allocatable_margin * leverage;
    let max_notional_by_exposure =
        equity_usdt * profile.effective_max_portfolio_exposure_pct / Decimal::new(100, 0);
    let max_notional = max_notional_by_margin.min(max_notional_by_exposure);

    let capped_qty = raw_qty.min(max_notional / entry_price);
    let mut rounded_qty = spec.round_quantity(capped_qty);
    // Min-notional floor: bump up to the contract minimum ONLY if the bumped
    // actual risk stays within the unified effective cap (streak/grade/
    // drawdown/volatility/heat), the same cap feasibility checked. Phase 5 removed the old `max(cap, 1%)` exceedance:
    // a bump may never exceed the hard risk cap; infeasible => NO_TRADE.
    let mut bumped_to_min_notional = false;
    if rounded_qty * entry_price < spec.min_notional
        && spec.min_notional <= max_notional
        && spec.lot_size > Decimal::ZERO
    {
        let qty_needed = spec.min_notional / entry_price;
        let lot = spec.lot_size.normalize();
        let steps = (qty_needed / lot).ceil();
        let bumped_qty = (steps * lot).normalize();
        let bumped_notional = bumped_qty * entry_price;
        let bumped_risk_pct =
            (bumped_qty * effective_sl_dist / equity_usdt) * Decimal::new(100, 0);
        let tier_bump_cap = cap.cap_pct;
        if bumped_notional <= max_notional && bumped_risk_pct <= tier_bump_cap {
            rounded_qty = bumped_qty;
            bumped_to_min_notional = true;
        }
    }
    let final_notional = rounded_qty * entry_price;

    if !spec.is_valid_order(entry_price, rounded_qty) {
        // Structured NO_TRADE reason (funnel accounting): sizing rejected,
        // never forced. Runtime maps this prefix to SIZING_REJECTED /
        // MIN_NOTIONAL_EXCEEDS_RISK.
        return Err(DomainError::RiskViolation(format!(
            "NO_TRADE:SIZING_REJECTED:MIN_NOTIONAL_EXCEEDS_RISK qty={} notional={} min_notional={} status={:?} hard_risk_cap_pct={}",
            rounded_qty,
            final_notional.round_dp(2),
            spec.min_notional,
            spec.status,
            limits.max_risk_per_trade_pct
        )));
    }

    let actual_risk_usdt = rounded_qty * effective_sl_dist;
    let actual_risk_pct = (actual_risk_usdt / equity_usdt) * Decimal::new(100, 0);
    // Double-check hard risk cap invariant: no bump exception, ever.
    let hard_risk_cap = limits.max_risk_per_trade_pct;
    if actual_risk_pct > hard_risk_cap + Decimal::new(1, 4) {
        return Err(DomainError::RiskViolation(format!(
            "Actual trade risk (incl. fee/slippage friction) {:.3}% exceeded hard cap {:.3}%",
            actual_risk_pct, hard_risk_cap
        )));
    }

    let required_margin_usdt = (final_notional / leverage).round_dp(4);
    let est_liq_dist_pct = ((Decimal::ONE / leverage) - spec.maintenance_margin_rate)
        .max(Decimal::ZERO)
        * Decimal::new(100, 0);
    // Liquidation awareness check: stop loss MUST trigger strictly before estimated liquidation price!
    if est_liq_dist_pct <= sl_dist_pct * Decimal::new(125, 0) {
        return Err(DomainError::RiskViolation(format!(
            "Unsafe liquidation distance {:.2}% too close to SL distance {:.2}% at {}x leverage",
            est_liq_dist_pct,
            sl_dist_pct * Decimal::new(100, 0),
            leverage
        )));
    }

    let partial_exit_mode = choose_partial_exit_mode(final_notional, spec.min_notional);

    Ok(SizingPlan {
        quantity: rounded_qty,
        notional_usdt: final_notional.round_dp(4),
        required_margin_usdt,
        leverage,
        risk_usdt: actual_risk_usdt.round_dp(4),
        risk_pct_of_equity: actual_risk_pct.round_dp(4),
        estimated_liquidation_distance_pct: est_liq_dist_pct.round_dp(2),
        kelly_risk_pct_suggested: kelly_risk_suggested,
        vol_target_multiplier: vol_mult,
        capital_tier: profile.tier,
        partial_exit_mode,
        friction_bps,
        bumped_to_min_notional,
        notes: format!(
            "Tier={:?} Mode={:?} streak={} lev={}x vol_mult={} grade_scale={} partial={:?} friction={:.1}bps{} (SL dist {:.2}%, liq buffer {:.1}%)",
            profile.tier,
            mode,
            losing_streak,
            leverage,
            vol_mult,
            grade_mult,
            partial_exit_mode,
            friction_bps,
            if cost_estimate.is_none() { "(fallback)" } else { "" },
            sl_dist_pct * Decimal::new(100, 0),
            est_liq_dist_pct
        ),
    })
}

#[cfg(test)]
mod phase5_tests {
    use super::*;
    use domain::{ContractSpec, OperationalMode, RiskHardLimits};

    fn limits(hard_cap_pct: Decimal) -> RiskHardLimits {
        RiskHardLimits {
            max_risk_per_trade_pct: hard_cap_pct,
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
            max_uncertainty_for_entry: 0.7,
            min_net_rr_ratio: Decimal::new(12, 1),
            signal_half_life_secs: 900,
            kill_switch_enabled: false,
        }
    }

    #[test]
    fn friction_comes_from_estimate_with_floor() {
        assert_eq!(ExecutionCostEstimate::new(1.0, 1.0, 1.0).friction_bps(), FRICTION_FLOOR_BPS);
        assert_eq!(ExecutionCostEstimate::new(8.0, 6.0, 7.0).friction_bps(), 21.0);
        assert_eq!(ExecutionCostEstimate::new(f64::NAN, -5.0, 0.0).friction_bps(), FRICTION_FLOOR_BPS);

        let spec = ContractSpec::default_usdt_perp("SOLUSDT");
        let lim = limits(Decimal::new(5, 0));
        let tight = compute_position_sizing_with_costs(
            Decimal::new(1000, 0), Decimal::new(1000, 0), Decimal::new(100, 0),
            Decimal::new(98, 0), 0.01, OperationalMode::Opportunity, 0, &lim, &spec,
            None, Some(ExecutionCostEstimate::new(1.0, 1.0, 3.0)),
        ).unwrap();
        let wide = compute_position_sizing_with_costs(
            Decimal::new(1000, 0), Decimal::new(1000, 0), Decimal::new(100, 0),
            Decimal::new(98, 0), 0.01, OperationalMode::Opportunity, 0, &lim, &spec,
            None, Some(ExecutionCostEstimate::new(30.0, 20.0, 7.0)),
        ).unwrap();
        assert_eq!(tight.friction_bps, 5.0);
        assert_eq!(wide.friction_bps, 57.0);
        // Same risk budget: wider friction => smaller quantity, same risk cap.
        assert!(wide.quantity < tight.quantity);
        assert!(tight.risk_pct_of_equity <= lim.max_risk_per_trade_pct);
        assert!(wide.risk_pct_of_equity <= lim.max_risk_per_trade_pct);
    }

    #[test]
    fn min_notional_bump_never_exceeds_hard_cap() {
        // Nano $5.39, operator hard cap 0.75%: $5 bump at 2% SL risks ~1.9%
        // of equity. Old code allowed max(cap,1%)+tier cap; now NO_TRADE.
        let mut spec = ContractSpec::default_usdt_perp("SOLUSDT");
        spec.min_notional = Decimal::new(5, 0);
        spec.lot_size = Decimal::new(1, 2);
        let lim = limits(Decimal::new(75, 2));
        let err = compute_position_sizing(
            Decimal::new(539, 2), Decimal::new(539, 2), Decimal::new(100, 0),
            Decimal::new(98, 0), 0.015, OperationalMode::Opportunity, 0, &lim, &spec,
        ).unwrap_err();
        assert!(err.to_string().contains("NO_TRADE:SIZING_REJECTED"), "{err}");
        // With the operator cap actually at Nano tier level it still works.
        let lim5 = limits(Decimal::new(5, 0));
        let ok = compute_position_sizing(
            Decimal::new(539, 2), Decimal::new(539, 2), Decimal::new(100, 0),
            Decimal::new(98, 0), 0.015, OperationalMode::Opportunity, 0, &lim5, &spec,
        ).unwrap();
        assert!(ok.risk_pct_of_equity <= Decimal::new(5, 0));
    }

    #[test]
    fn unified_cap_streak3_grade_a_is_03375_and_feasibility_agrees_with_sizing() {
        // Nano equity 5.0124, hard/tier cap 0.75%, streak 3, grade A,
        // SL floor 0.15% + 20bps friction = 0.35% unit risk.
        // Bumped $5 risk = 0.3491% > unified cap 0.3375%: BOTH
        // feasibility and sizing must reject (old feasibility used
        // 0.75% and passed a candidate sizing then killed).
        let lim = limits(Decimal::new(75, 2));
        let eq = Decimal::new(50124, 4);
        let profile = resolve_capital_profile(eq, &lim);
        let cap = effective_risk_cap(
            &profile, &lim, 3, 1.0, 0.004, None, RiskCapContext::default(),
        );
        assert_eq!(cap.cap_pct, Decimal::new(3375, 4)); // 0.3375%
        let feas = check_sizing_feasibility(&FeasibilityInputs {
            equity_usdt: eq,
            risk_budget_usdt: eq * cap.cap_pct / Decimal::new(100, 0),
            hard_risk_cap_pct: cap.cap_pct,
            entry_price: Decimal::new(100, 0),
            hard_sl: Decimal::new(9985, 2),
            min_notional_usdt: Decimal::new(5, 0),
            cap_notional_usdt: profile.max_affordable_notional_usdt,
            available_margin_usdt: eq,
            max_leverage: Decimal::new(5, 0),
            friction_bps: 20.0,
        });
        assert!(!feas.feasible, "{feas:?}");
        assert_eq!(feas.reason, FeasibilityReason::RiskSizeBelowMinNotional);
        let spec = ContractSpec::default_usdt_perp("SOLUSDT");
        let err = compute_position_sizing(
            eq, eq, Decimal::new(100, 0), Decimal::new(9985, 2),
            0.004, OperationalMode::Opportunity, 3, &lim, &spec,
        ).unwrap_err();
        assert!(err.to_string().contains("MIN_NOTIONAL_EXCEEDS_RISK"), "{err}");
        // After one decay step (streak 2, cap 0.4875%) the same setup
        // is feasible in both gates.
        let cap2 = effective_risk_cap(
            &profile, &lim, 2, 1.0, 0.004, None, RiskCapContext::default(),
        );
        assert_eq!(cap2.cap_pct, Decimal::new(4875, 4));
        let ok = compute_position_sizing(
            eq, eq, Decimal::new(100, 0), Decimal::new(9985, 2),
            0.004, OperationalMode::Opportunity, 2, &lim, &spec,
        ).unwrap();
        assert!(ok.risk_pct_of_equity <= cap2.cap_pct + Decimal::new(1, 4));
    }

    #[test]
    fn unified_cap_all_factors_only_down_and_hard_halt() {
        let lim = limits(Decimal::new(75, 2));
        let profile = resolve_capital_profile(Decimal::new(10, 0), &lim);
        // Grade B + drawdown 65% of daily limit + vol band + heat >75%.
        let ctx = RiskCapContext {
            daily_drawdown_pct: Decimal::new(195, 2), // 1.95/3.0 = 65%
            weekly_drawdown_pct: Decimal::ZERO,
            total_drawdown_pct: Decimal::ZERO,
            portfolio_exposure_pct: Decimal::new(240, 0), // 240/300 = 80% heat
        };
        let cap = effective_risk_cap(&profile, &lim, 3, 0.65, 0.025, None, ctx);
        assert_eq!(cap.streak_mult, Decimal::new(45, 2));
        assert_eq!(cap.grade_mult, Decimal::new(65, 2));
        assert_eq!(cap.drawdown_mult, Decimal::new(50, 2));
        assert_eq!(cap.volatility_mult, Decimal::new(60, 2));
        assert_eq!(cap.heat_mult, Decimal::new(50, 2));
        assert!(cap.cap_pct < Decimal::new(3375, 4));
        assert!(!cap.hard_halt);
        // Drawdown at limit: hard halt, cap 0 regardless of streak 0.
        let halt = effective_risk_cap(
            &profile, &lim, 0, 1.0, 0.004, None,
            RiskCapContext { daily_drawdown_pct: Decimal::new(3, 0), ..Default::default() },
        );
        assert!(halt.hard_halt);
        assert_eq!(halt.cap_pct, Decimal::ZERO);
    }

    #[test]
    fn min_equity_sensitivity_bumped_5usdt_sl_floor() {
        // Bumped risk USDT = 5.0 * (0.15% SL + friction). Equity minimum
        // = bumped risk / cap fraction. Friction 20bps fallback.
        let bumped_risk = Decimal::new(5, 0) * Decimal::new(35, 4); // 0.0175
        let eq_min = |cap_pct: Decimal| bumped_risk / (cap_pct / Decimal::new(100, 0));
        assert_eq!(eq_min(Decimal::new(3375, 4)).round_dp(4), Decimal::new(51852, 4)); // streak 3
        assert_eq!(eq_min(Decimal::new(4875, 4)).round_dp(4), Decimal::new(35897, 4)); // streak 2
        assert_eq!(eq_min(Decimal::new(6375, 4)).round_dp(4), Decimal::new(27451, 4)); // streak 1
        assert_eq!(eq_min(Decimal::new(75, 2)).round_dp(4), Decimal::new(23333, 4)); // streak 0
    }

    #[test]
    fn cap_factor_table_per_streak_and_grade() {
        // Full factor table at tier/hard cap 0.75% with drawdown,
        // volatility and heat factors all 1.0. Grade A scale = 1.0,
        // grade B scale = 0.65 (SetupGrade sizing scale). Every cell is
        // tier_cap * streak_mult * grade_mult and never above tier cap.
        //   streak | streak_mult | cap A (%) | cap B (%)
        //        0 |        1.00 |    0.7500 |  0.487500
        //        1 |        0.85 |    0.6375 |  0.414375
        //        2 |        0.65 |    0.4875 |  0.316875
        //        3 |        0.45 |    0.3375 |  0.219375
        //       >=4 |        0.25 |    0.1875 |  0.121875
        let lim = limits(Decimal::new(75, 2));
        let profile = resolve_capital_profile(Decimal::new(50124, 4), &lim);
        assert_eq!(profile.effective_max_risk_per_trade_pct, Decimal::new(75, 2));
        let table: [(u32, Decimal, Decimal, Decimal); 6] = [
            (0, Decimal::ONE, Decimal::new(75, 2), Decimal::new(4875, 4)),
            (1, Decimal::new(85, 2), Decimal::new(6375, 4), Decimal::new(414375, 6)),
            (2, Decimal::new(65, 2), Decimal::new(4875, 4), Decimal::new(316875, 6)),
            (3, Decimal::new(45, 2), Decimal::new(3375, 4), Decimal::new(219375, 6)),
            (4, Decimal::new(25, 2), Decimal::new(1875, 4), Decimal::new(121875, 6)),
            (9, Decimal::new(25, 2), Decimal::new(1875, 4), Decimal::new(121875, 6)),
        ];
        for (streak, streak_mult, cap_a, cap_b) in table {
            assert_eq!(streak_risk_multiplier(streak), streak_mult, "streak {streak}");
            for (grade_scale, grade_mult, expected) in [
                (1.0_f64, Decimal::ONE, cap_a),
                (0.65_f64, Decimal::new(65, 2), cap_b),
            ] {
                let cap = effective_risk_cap(
                    &profile,
                    &lim,
                    streak,
                    grade_scale,
                    0.004,
                    None,
                    RiskCapContext::default(),
                );
                assert_eq!(cap.streak_mult, streak_mult, "streak {streak}");
                assert_eq!(cap.grade_mult, grade_mult, "streak {streak}");
                assert_eq!(cap.drawdown_mult, Decimal::ONE);
                assert_eq!(cap.volatility_mult, Decimal::ONE);
                assert_eq!(cap.heat_mult, Decimal::ONE);
                assert_eq!(cap.cap_pct, expected, "streak {streak} grade {grade_scale}");
                assert!(cap.cap_pct <= cap.tier_cap_pct);
                assert!(!cap.hard_halt);
            }
        }
        // Grade scale is clamped: above 1.0 cannot raise the cap, and
        // the floor is 0.25 even for a degenerate scale.
        let over = effective_risk_cap(
            &profile, &lim, 0, 2.0, 0.004, None, RiskCapContext::default(),
        );
        assert_eq!(over.grade_mult, Decimal::ONE);
        assert_eq!(over.cap_pct, Decimal::new(75, 2));
        let under = effective_risk_cap(
            &profile, &lim, 0, 0.0, 0.004, None, RiskCapContext::default(),
        );
        assert_eq!(under.grade_mult, Decimal::new(25, 2));
        assert_eq!(under.cap_pct, Decimal::new(1875, 4));
    }
}
