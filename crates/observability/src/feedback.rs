//! Phase 6 liveness / no-trade accounting / performance feedback.
//!
//! A system that is not trading must be able to prove it is alive,
//! scanning, and rejecting for named reasons. Everything here is
//! deterministic and bounded (fixed-size maps keyed by enum/segment).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;

// ---------------------------------------------------------------------------
// No-trade reasons
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NoTradeReason {
    NoMomentum,
    MomentumExhausted,
    SpreadTooWide,
    LowLiquidity,
    RiskBudgetUnavailable,
    PortfolioHeatFull,
    MinNotionalExceedsRisk,
    MinQtyExceedsRisk,
    LiquidationTooClose,
    ExchangeUnhealthy,
    ExchangeModeMismatch,
    SetupInvalid,
    StaleData,
    StaleSignal,
    DuplicateSignal,
    Cooldown,
    DailyLossLimit,
    MaxDrawdownHalt,
    ProtectionUnavailable,
    FeeDrag,
    Uncertainty,
    SizingRejected,
    NegativeEv,
    NotSelectedRanking,
    StrategySuspended,
    ModeBlocksEntry,
    Unknown,
}

impl NoTradeReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoMomentum => "NO_MOMENTUM",
            Self::MomentumExhausted => "MOMENTUM_EXHAUSTED",
            Self::SpreadTooWide => "SPREAD_TOO_WIDE",
            Self::LowLiquidity => "LOW_LIQUIDITY",
            Self::RiskBudgetUnavailable => "RISK_BUDGET_UNAVAILABLE",
            Self::PortfolioHeatFull => "PORTFOLIO_HEAT_FULL",
            Self::MinNotionalExceedsRisk => "MIN_NOTIONAL_EXCEEDS_RISK",
            Self::MinQtyExceedsRisk => "MIN_QTY_EXCEEDS_RISK",
            Self::LiquidationTooClose => "LIQUIDATION_TOO_CLOSE",
            Self::ExchangeUnhealthy => "EXCHANGE_UNHEALTHY",
            Self::ExchangeModeMismatch => "EXCHANGE_MODE_MISMATCH",
            Self::SetupInvalid => "SETUP_INVALID",
            Self::StaleData => "STALE_DATA",
            Self::StaleSignal => "STALE_SIGNAL",
            Self::DuplicateSignal => "DUPLICATE_SIGNAL",
            Self::Cooldown => "COOLDOWN",
            Self::DailyLossLimit => "DAILY_LOSS_LIMIT",
            Self::MaxDrawdownHalt => "MAX_DRAWDOWN_HALT",
            Self::ProtectionUnavailable => "PROTECTION_UNAVAILABLE",
            Self::FeeDrag => "FEE_DRAG",
            Self::Uncertainty => "UNCERTAINTY",
            Self::SizingRejected => "SIZING_REJECTED",
            Self::NegativeEv => "NEGATIVE_EV",
            Self::NotSelectedRanking => "NOT_SELECTED_RANKING",
            Self::StrategySuspended => "STRATEGY_SUSPENDED",
            Self::ModeBlocksEntry => "MODE_BLOCKS_ENTRY",
            Self::Unknown => "UNKNOWN",
        }
    }

    pub fn from_code(code: &str) -> Self {
        match code.trim().to_ascii_uppercase().as_str() {
            "NO_MOMENTUM" | "NO_VALID_SIGNAL" => Self::NoMomentum,
            "MOMENTUM_EXHAUSTED" | "ANTI_FOMO_REJECT" | "EXHAUSTED_NO_CHASE" | "CHASE_TOO_FAR" => {
                Self::MomentumExhausted
            }
            "SPREAD_TOO_WIDE" | "SPREAD_WIDENED_WAIT" => Self::SpreadTooWide,
            "LOW_LIQUIDITY" | "INSUFFICIENT_LIQUIDITY" => Self::LowLiquidity,
            "RISK_BUDGET_UNAVAILABLE" | "RISK_BUDGET_FULL" => Self::RiskBudgetUnavailable,
            "PORTFOLIO_HEAT_FULL" => Self::PortfolioHeatFull,
            "MIN_NOTIONAL_EXCEEDS_RISK" => Self::MinNotionalExceedsRisk,
            "MIN_QTY_EXCEEDS_RISK" => Self::MinQtyExceedsRisk,
            "LIQUIDATION_TOO_CLOSE" => Self::LiquidationTooClose,
            "EXCHANGE_UNHEALTHY" => Self::ExchangeUnhealthy,
            "EXCHANGE_MODE_MISMATCH" => Self::ExchangeModeMismatch,
            "SETUP_INVALID" | "INSUFFICIENT_RR" | "RR_TOO_LOW" | "SL_TOO_WIDE" | "INVALIDATED" => {
                Self::SetupInvalid
            }
            "STALE_DATA" => Self::StaleData,
            "STALE_SIGNAL" | "SIGNAL_EXPIRED" => Self::StaleSignal,
            "DUPLICATE_SIGNAL" => Self::DuplicateSignal,
            "COOLDOWN" | "COOLDOWN_ACTIVE" | "SETUP_COOLDOWN" => Self::Cooldown,
            "DAILY_LOSS_LIMIT" => Self::DailyLossLimit,
            "MAX_DRAWDOWN_HALT" | "MAX_DRAWDOWN" => Self::MaxDrawdownHalt,
            "PROTECTION_UNAVAILABLE" => Self::ProtectionUnavailable,
            "FEE_DRAG" | "FEE_DRAG_TOO_HIGH" | "HIDDEN_COST_TOO_HIGH" | "COST_EXCEEDS_EDGE"
            | "PRE_FUNDING_COST_WAIT" => Self::FeeDrag,
            "UNCERTAINTY" | "HIGH_UNCERTAINTY_WAIT" | "CHOP" => Self::Uncertainty,
            "SIZING_REJECTED" => Self::SizingRejected,
            "NEGATIVE_EV" => Self::NegativeEv,
            "NOT_SELECTED_RANKING" | "FUSED_SCORE_BELOW_THRESHOLD" => Self::NotSelectedRanking,
            "STRATEGY_SUSPENDED" | "STRATEGY_SUSPENDED_DECAY" => Self::StrategySuspended,
            "MODE_BLOCKS_ENTRY" | "GRADE_B_BLOCKED_IN_CAUTIOUS_MODE" => Self::ModeBlocksEntry,
            "WAIT_FOR_PULLBACK" | "NO_TIMING_ASSESSMENT" | "TRAP_OR_SHOCK_REJECT" => {
                Self::SetupInvalid
            }
            _ => Self::Unknown,
        }
    }

    /// Hard halts that must never be auto-relaxed by feedback loops.
    pub fn is_hard_halt(self) -> bool {
        matches!(
            self,
            Self::DailyLossLimit
                | Self::MaxDrawdownHalt
                | Self::ProtectionUnavailable
                | Self::ExchangeModeMismatch
        )
    }
}

// ---------------------------------------------------------------------------
// Funnel counters
// ---------------------------------------------------------------------------

/// Per-cycle (or aggregated) funnel accounting. Every candidate that
/// enters the funnel must terminate as executed or rejected with a named
/// reason; `unaccounted()` exposes attrition blind spots instead of
/// hiding them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct FunnelCounters {
    pub scanned: u64,
    pub discovered: u64,
    pub deep_probed: u64,
    pub evaluated: u64,
    pub signals: u64,
    pub approved: u64,
    pub executed: u64,
    pub rejected_by_reason: BTreeMap<String, u64>,
}

impl FunnelCounters {
    pub fn record_rejection(&mut self, reason: NoTradeReason) {
        *self.rejected_by_reason.entry(reason.code().to_string()).or_insert(0) += 1;
    }

    pub fn record_rejection_code(&mut self, code: &str) {
        self.record_rejection(NoTradeReason::from_code(code));
    }

    pub fn total_rejected(&self) -> u64 {
        self.rejected_by_reason.values().sum()
    }

    /// Evaluated candidates neither executed nor rejected with a reason.
    /// Non-zero means a blind spot in the pipeline accounting.
    pub fn unaccounted(&self) -> i64 {
        self.evaluated as i64 - self.executed as i64 - self.total_rejected() as i64
    }

    pub fn merge(&mut self, other: &FunnelCounters) {
        self.scanned += other.scanned;
        self.discovered += other.discovered;
        self.deep_probed += other.deep_probed;
        self.evaluated += other.evaluated;
        self.signals += other.signals;
        self.approved += other.approved;
        self.executed += other.executed;
        for (k, v) in &other.rejected_by_reason {
            *self.rejected_by_reason.entry(k.clone()).or_insert(0) += v;
        }
    }

    /// One structured log line per cycle (grep-able no-trade accounting).
    pub fn summary_line(&self, cycle_id: u64) -> String {
        let reasons: Vec<String> = self
            .rejected_by_reason
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        format!(
            "cycle={} scanned={} discovered={} deep={} evaluated={} signals={} approved={} executed={} rejected={} unaccounted={} reasons=[{}]",
            cycle_id,
            self.scanned,
            self.discovered,
            self.deep_probed,
            self.evaluated,
            self.signals,
            self.approved,
            self.executed,
            self.total_rejected(),
            self.unaccounted(),
            reasons.join(",")
        )
    }
}

// ---------------------------------------------------------------------------
// Heartbeat / health
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct HeartbeatState {
    pub last_scan_at: Option<DateTime<Utc>>,
    pub last_guardian_at: Option<DateTime<Utc>>,
    pub last_ws_frame_at: Option<DateTime<Utc>>,
    pub last_recon_at: Option<DateTime<Utc>>,
    pub started_at: DateTime<Utc>,
}

impl HeartbeatState {
    pub fn new(started_at: DateTime<Utc>) -> Self {
        Self {
            last_scan_at: None,
            last_guardian_at: None,
            last_ws_frame_at: None,
            last_recon_at: None,
            started_at,
        }
    }
    pub fn record_scan(&mut self, at: DateTime<Utc>) {
        self.last_scan_at = Some(at);
    }
    pub fn record_guardian(&mut self, at: DateTime<Utc>) {
        self.last_guardian_at = Some(at);
    }
    pub fn record_ws_frame(&mut self, at: DateTime<Utc>) {
        self.last_ws_frame_at = Some(at);
    }
    pub fn record_recon(&mut self, at: DateTime<Utc>) {
        self.last_recon_at = Some(at);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct HealthThresholds {
    pub max_scan_age_secs: i64,
    pub max_guardian_age_secs: i64,
    pub max_ws_age_secs: i64,
    pub max_recon_age_secs: i64,
}

impl Default for HealthThresholds {
    fn default() -> Self {
        Self {
            max_scan_age_secs: 60,
            max_guardian_age_secs: 30,
            max_ws_age_secs: 30,
            max_recon_age_secs: 180,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthReport {
    pub healthy: bool,
    /// Named degradation reasons; empty iff healthy. Never silently
    /// healthy while a loop is hung or data is stale.
    pub degraded_reasons: Vec<String>,
    pub scan_age_secs: Option<i64>,
    pub guardian_age_secs: Option<i64>,
    pub ws_age_secs: Option<i64>,
    pub recon_age_secs: Option<i64>,
}

/// Health = sqlite ∧ clock ∧ ¬kill-switch ∧ scan fresh ∧ guardian fresh
/// ∧ (WS fresh ∨ REST fallback fresh) ∧ recon fresh. A component that
/// has never reported is degraded once past its threshold since start.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_health(
    hb: &HeartbeatState,
    thresholds: &HealthThresholds,
    now: DateTime<Utc>,
    sqlite_ok: bool,
    clock_ok: bool,
    kill_switch_active: bool,
    rest_fallback_fresh: bool,
) -> HealthReport {
    let age = |t: Option<DateTime<Utc>>| t.map(|t| (now - t).num_seconds().max(0));
    let scan_age = age(hb.last_scan_at);
    let guardian_age = age(hb.last_guardian_at);
    let ws_age = age(hb.last_ws_frame_at);
    let recon_age = age(hb.last_recon_at);
    let since_start = (now - hb.started_at).num_seconds().max(0);

    let mut reasons: Vec<String> = Vec::new();
    if !sqlite_ok {
        reasons.push("sqlite_unhealthy".into());
    }
    if !clock_ok {
        reasons.push("clock_unhealthy".into());
    }
    if kill_switch_active {
        reasons.push("kill_switch_active".into());
    }
    let stale = |age: Option<i64>, max: i64| match age {
        Some(a) => a > max,
        None => since_start > max,
    };
    if stale(scan_age, thresholds.max_scan_age_secs) {
        reasons.push("scan_stale".into());
    }
    if stale(guardian_age, thresholds.max_guardian_age_secs) {
        reasons.push("guardian_stale".into());
    }
    if stale(ws_age, thresholds.max_ws_age_secs) && !rest_fallback_fresh {
        reasons.push("ws_stale_no_rest_fallback".into());
    }
    if stale(recon_age, thresholds.max_recon_age_secs) {
        reasons.push("recon_stale".into());
    }
    HealthReport {
        healthy: reasons.is_empty(),
        degraded_reasons: reasons,
        scan_age_secs: scan_age,
        guardian_age_secs: guardian_age,
        ws_age_secs: ws_age,
        recon_age_secs: recon_age,
    }
}

// ---------------------------------------------------------------------------
// Segmented performance metrics + missed opportunity
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TradeSide {
    Long,
    Short,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TradeOutcome {
    pub strategy_id: String,
    pub pair: String,
    pub side: TradeSide,
    /// Net PnL in currency, after fees and funding.
    pub net_pnl: f64,
    /// Net R multiple (net PnL / initial risk).
    pub r_multiple: f64,
    /// Realized slippage vs reference price, bps (signed cost).
    pub slippage_bps: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SegmentMetrics {
    pub trades: usize,
    pub wins: usize,
    pub win_rate: f64,
    pub avg_win: f64,
    pub avg_loss: f64,
    /// `None` when there are no losses (undefined, not infinite).
    pub profit_factor: Option<f64>,
    pub expectancy_currency: f64,
    pub expectancy_r: f64,
    pub net_pnl: f64,
    pub avg_slippage_bps: f64,
    /// Max drawdown of the segment's cumulative net-PnL curve (currency).
    pub max_drawdown_currency: f64,
    pub max_consecutive_losses: usize,
    pub current_consecutive_losses: usize,
}

fn segment_metrics(outcomes: &[&TradeOutcome]) -> SegmentMetrics {
    let trades = outcomes.len();
    if trades == 0 {
        return SegmentMetrics {
            trades: 0,
            wins: 0,
            win_rate: 0.0,
            avg_win: 0.0,
            avg_loss: 0.0,
            profit_factor: None,
            expectancy_currency: 0.0,
            expectancy_r: 0.0,
            net_pnl: 0.0,
            avg_slippage_bps: 0.0,
            max_drawdown_currency: 0.0,
            max_consecutive_losses: 0,
            current_consecutive_losses: 0,
        };
    }
    let wins = outcomes.iter().filter(|o| o.net_pnl > 0.0).count();
    let gross_profit: f64 = outcomes.iter().filter(|o| o.net_pnl > 0.0).map(|o| o.net_pnl).sum();
    let gross_loss: f64 = outcomes.iter().filter(|o| o.net_pnl < 0.0).map(|o| o.net_pnl.abs()).sum();
    let losses = outcomes.iter().filter(|o| o.net_pnl < 0.0).count();
    let net_pnl: f64 = outcomes.iter().map(|o| o.net_pnl).sum();
    let mut cum: f64 = 0.0;
    let mut peak: f64 = 0.0;
    let mut max_dd: f64 = 0.0;
    let mut cur_streak = 0usize;
    let mut max_streak = 0usize;
    for o in outcomes {
        cum += o.net_pnl;
        peak = peak.max(cum);
        max_dd = max_dd.max(peak - cum);
        if o.net_pnl < 0.0 {
            cur_streak += 1;
            max_streak = max_streak.max(cur_streak);
        } else if o.net_pnl > 0.0 {
            cur_streak = 0;
        }
    }
    SegmentMetrics {
        trades,
        wins,
        win_rate: wins as f64 / trades as f64,
        avg_win: if wins > 0 { gross_profit / wins as f64 } else { 0.0 },
        avg_loss: if losses > 0 { gross_loss / losses as f64 } else { 0.0 },
        profit_factor: if gross_loss > 1e-12 { Some(gross_profit / gross_loss) } else { None },
        expectancy_currency: net_pnl / trades as f64,
        expectancy_r: outcomes.iter().map(|o| o.r_multiple).sum::<f64>() / trades as f64,
        net_pnl,
        avg_slippage_bps: outcomes.iter().map(|o| o.slippage_bps).sum::<f64>() / trades as f64,
        max_drawdown_currency: max_dd,
        max_consecutive_losses: max_streak,
        current_consecutive_losses: cur_streak,
    }
}

/// Bounded outcome book with strategy / pair / LONG-SHORT segmentation and
/// missed-opportunity accounting by rejection reason.
#[derive(Debug, Default)]
pub struct PerformanceBook {
    outcomes: Vec<TradeOutcome>,
    missed: Vec<(NoTradeReason, f64)>,
}

pub const PERFORMANCE_BOOK_CAP: usize = 4096;

impl PerformanceBook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, outcome: TradeOutcome) {
        if self.outcomes.len() >= PERFORMANCE_BOOK_CAP {
            self.outcomes.drain(0..PERFORMANCE_BOOK_CAP / 4);
        }
        self.outcomes.push(outcome);
    }

    /// Hypothetical R of a rejected signal, evaluated forward with the
    /// same exit/cost rules (caller's job); aggregated by reason so a
    /// too-strict gate is measurable per reason, not in aggregate.
    pub fn record_missed_opportunity(&mut self, reason: NoTradeReason, hypothetical_r: f64) {
        if self.missed.len() >= PERFORMANCE_BOOK_CAP {
            self.missed.drain(0..PERFORMANCE_BOOK_CAP / 4);
        }
        if hypothetical_r.is_finite() {
            self.missed.push((reason, hypothetical_r));
        }
    }

    pub fn overall(&self) -> SegmentMetrics {
        segment_metrics(&self.outcomes.iter().collect::<Vec<_>>())
    }

    pub fn by_strategy(&self, strategy_id: &str) -> SegmentMetrics {
        segment_metrics(
            &self.outcomes.iter().filter(|o| o.strategy_id == strategy_id).collect::<Vec<_>>(),
        )
    }

    pub fn by_pair(&self, pair: &str) -> SegmentMetrics {
        segment_metrics(&self.outcomes.iter().filter(|o| o.pair == pair).collect::<Vec<_>>())
    }

    pub fn by_side(&self, side: TradeSide) -> SegmentMetrics {
        segment_metrics(&self.outcomes.iter().filter(|o| o.side == side).collect::<Vec<_>>())
    }

    pub fn by_strategy_pair_side(
        &self,
        strategy_id: &str,
        pair: &str,
        side: TradeSide,
    ) -> SegmentMetrics {
        segment_metrics(
            &self
                .outcomes
                .iter()
                .filter(|o| o.strategy_id == strategy_id && o.pair == pair && o.side == side)
                .collect::<Vec<_>>(),
        )
    }

    /// `(count, avg hypothetical R, sum R)` per rejection reason.
    pub fn missed_by_reason(&self) -> BTreeMap<String, (usize, f64, f64)> {
        let mut agg: BTreeMap<String, (usize, f64)> = BTreeMap::new();
        for (reason, r) in &self.missed {
            let e = agg.entry(reason.code().to_string()).or_insert((0, 0.0));
            e.0 += 1;
            e.1 += r;
        }
        agg.into_iter()
            .map(|(k, (n, sum))| (k, (n, sum / n as f64, sum)))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Parameter-adjustment guard (small-sample overfitting protection)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParameterAdjustment {
    /// Approved value (proposed, clamped to the bounded step).
    Approved { value: f64, clamped: bool },
    /// Below the minimum sample: descriptive only, no parameter change.
    RejectedInsufficientSample { sample: usize, min_sample: usize },
    RejectedInvalid,
}

pub const DEFAULT_MIN_SAMPLE_FOR_ADJUSTMENT: usize = 100;
pub const DEFAULT_MAX_STEP_FRACTION: f64 = 0.20;

/// Guard a deterministic parameter change: requires a minimum sample and
/// bounds the step to `max_step_fraction` of the current value (one
/// parameter at a time is the caller's contract). Never approves a jump
/// on a handful of trades.
pub fn guard_parameter_adjustment(
    sample_size: usize,
    min_sample: usize,
    current: f64,
    proposed: f64,
    max_step_fraction: f64,
) -> ParameterAdjustment {
    if !current.is_finite() || !proposed.is_finite() || current == 0.0 {
        return ParameterAdjustment::RejectedInvalid;
    }
    if sample_size < min_sample {
        return ParameterAdjustment::RejectedInsufficientSample {
            sample: sample_size,
            min_sample,
        };
    }
    let step_cap = current.abs() * max_step_fraction.clamp(0.0, 1.0);
    let delta = proposed - current;
    if delta.abs() <= step_cap {
        ParameterAdjustment::Approved { value: proposed, clamped: false }
    } else {
        ParameterAdjustment::Approved {
            value: current + step_cap * delta.signum(),
            clamped: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn reason_codes_round_trip_and_legacy_map() {
        for r in [
            NoTradeReason::NoMomentum,
            NoTradeReason::MomentumExhausted,
            NoTradeReason::SpreadTooWide,
            NoTradeReason::LowLiquidity,
            NoTradeReason::RiskBudgetUnavailable,
            NoTradeReason::ExchangeUnhealthy,
            NoTradeReason::SetupInvalid,
            NoTradeReason::FeeDrag,
            NoTradeReason::Uncertainty,
            NoTradeReason::SizingRejected,
            NoTradeReason::Cooldown,
            NoTradeReason::DailyLossLimit,
            NoTradeReason::MaxDrawdownHalt,
        ] {
            assert_eq!(NoTradeReason::from_code(r.code()), r);
        }
        assert_eq!(NoTradeReason::from_code("HIGH_UNCERTAINTY_WAIT"), NoTradeReason::Uncertainty);
        assert_eq!(NoTradeReason::from_code("whatever"), NoTradeReason::Unknown);
        assert!(NoTradeReason::DailyLossLimit.is_hard_halt());
        assert!(!NoTradeReason::Cooldown.is_hard_halt());
    }

    #[test]
    fn funnel_accounts_every_evaluated_candidate() {
        let mut f = FunnelCounters { scanned: 500, discovered: 50, deep_probed: 10, evaluated: 8, signals: 3, approved: 1, executed: 1, ..Default::default() };
        f.record_rejection(NoTradeReason::NoMomentum);
        f.record_rejection_code("SPREAD_WIDENED_WAIT");
        f.record_rejection(NoTradeReason::NegativeEv);
        f.record_rejection(NoTradeReason::SizingRejected);
        f.record_rejection(NoTradeReason::NotSelectedRanking);
        f.record_rejection(NoTradeReason::Cooldown);
        f.record_rejection(NoTradeReason::Uncertainty);
        assert_eq!(f.total_rejected(), 7);
        assert_eq!(f.unaccounted(), 0);
        let line = f.summary_line(42);
        assert!(line.contains("cycle=42") && line.contains("NO_MOMENTUM=1"));
        // A missing reason shows up as unaccounted, not silence.
        f.evaluated += 1;
        assert_eq!(f.unaccounted(), 1);
    }

    #[test]
    fn health_is_not_silently_healthy_when_loops_hang() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 23, 0, 0, 0).unwrap();
        let mut hb = HeartbeatState::new(t0);
        hb.record_scan(t0);
        hb.record_guardian(t0);
        hb.record_ws_frame(t0);
        hb.record_recon(t0);
        let th = HealthThresholds::default();
        let ok = evaluate_health(&hb, &th, t0 + chrono::Duration::seconds(5), true, true, false, false);
        assert!(ok.healthy, "{:?}", ok.degraded_reasons);
        // Scan hung for 5 minutes: degraded even though sqlite/clock fine.
        let hung = evaluate_health(&hb, &th, t0 + chrono::Duration::seconds(300), true, true, false, false);
        assert!(!hung.healthy);
        assert!(hung.degraded_reasons.iter().any(|r| r == "scan_stale"));
        assert!(hung.degraded_reasons.iter().any(|r| r == "guardian_stale"));
        // WS stale but REST fallback fresh: WS alone does not degrade.
        let mut hb2 = hb;
        hb2.record_scan(t0 + chrono::Duration::seconds(290));
        hb2.record_guardian(t0 + chrono::Duration::seconds(295));
        hb2.record_recon(t0 + chrono::Duration::seconds(250));
        let degraded = evaluate_health(&hb2, &th, t0 + chrono::Duration::seconds(300), true, true, false, true);
        assert!(degraded.healthy, "{:?}", degraded.degraded_reasons);
        let no_fallback = evaluate_health(&hb2, &th, t0 + chrono::Duration::seconds(300), true, true, false, false);
        assert!(!no_fallback.healthy);
    }

    fn outcome(strategy: &str, pair: &str, side: TradeSide, pnl: f64, r: f64) -> TradeOutcome {
        TradeOutcome {
            strategy_id: strategy.into(),
            pair: pair.into(),
            side,
            net_pnl: pnl,
            r_multiple: r,
            slippage_bps: 2.0,
        }
    }

    #[test]
    fn segmented_metrics_are_exact() {
        let mut book = PerformanceBook::new();
        book.record(outcome("breakout", "SOLUSDT", TradeSide::Long, 10.0, 2.0));
        book.record(outcome("breakout", "SOLUSDT", TradeSide::Long, -5.0, -1.0));
        book.record(outcome("breakout", "ETHUSDT", TradeSide::Short, -5.0, -1.0));
        book.record(outcome("pullback", "SOLUSDT", TradeSide::Long, 15.0, 1.5));

        let all = book.overall();
        assert_eq!(all.trades, 4);
        assert_eq!(all.wins, 2);
        assert!((all.win_rate - 0.5).abs() < 1e-9);
        assert!((all.net_pnl - 15.0).abs() < 1e-9);
        assert!((all.profit_factor.unwrap() - 2.5).abs() < 1e-9);
        assert!((all.expectancy_r - 0.375).abs() < 1e-9);
        assert!((all.max_drawdown_currency - 10.0).abs() < 1e-9);
        assert_eq!(all.max_consecutive_losses, 2);
        assert_eq!(all.current_consecutive_losses, 0);

        let seg = book.by_strategy_pair_side("breakout", "SOLUSDT", TradeSide::Long);
        assert_eq!(seg.trades, 2);
        assert!((seg.expectancy_currency - 2.5).abs() < 1e-9);
        assert_eq!(book.by_side(TradeSide::Short).trades, 1);
        assert_eq!(book.by_pair("BTCUSDT").trades, 0);
        assert!(book.by_pair("BTCUSDT").profit_factor.is_none());

        book.record_missed_opportunity(NoTradeReason::SpreadTooWide, 1.5);
        book.record_missed_opportunity(NoTradeReason::SpreadTooWide, 0.5);
        book.record_missed_opportunity(NoTradeReason::MomentumExhausted, -1.0);
        let missed = book.missed_by_reason();
        assert_eq!(missed["SPREAD_TOO_WIDE"].0, 2);
        assert!((missed["SPREAD_TOO_WIDE"].1 - 1.0).abs() < 1e-9);
        assert!((missed["MOMENTUM_EXHAUSTED"].2 - -1.0).abs() < 1e-9);
    }

    #[test]
    fn parameter_guard_needs_sample_and_bounds_step() {
        assert_eq!(
            guard_parameter_adjustment(20, 100, 1.0, 0.5, 0.20),
            ParameterAdjustment::RejectedInsufficientSample { sample: 20, min_sample: 100 }
        );
        assert_eq!(
            guard_parameter_adjustment(150, 100, 1.0, 0.5, 0.20),
            ParameterAdjustment::Approved { value: 0.8, clamped: true }
        );
        assert_eq!(
            guard_parameter_adjustment(150, 100, 1.0, 1.1, 0.20),
            ParameterAdjustment::Approved { value: 1.1, clamped: false }
        );
    }
}
