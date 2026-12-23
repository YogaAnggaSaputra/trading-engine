//! Phase 5 anti-lockout: failure classification, bounded cooldowns,
//! risk-budget factors with a recovery ladder, per-(symbol,side,setup)
//! cooldowns with re-arm, and the setup-guard ladder (incl. HoldWithAlert
//! for non-fatal protection issues such as WTP, which is P1 non-fatal).
//!
//! Principles: one normal loss never locks the system; consecutive losses
//! only ever scale risk down (no martingale / revenge sizing); execution
//! and connectivity failures carry no strategy penalty; daily-loss and
//! max-drawdown halts stay hard and are never auto-relaxed here.

use domain::Side;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use utoipa::ToSchema;

// ---------------------------------------------------------------------------
// Risk budget factors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct RiskBudgetFactors {
    pub drawdown_factor: f64,
    pub consecutive_factor: f64,
    pub volatility_factor: f64,
    /// Product, always in `[0, 1]`: factors only ever reduce risk.
    pub combined: f64,
    /// True when a hard halt applies (drawdown at/over limit): budget is 0
    /// regardless of the other factors.
    pub hard_halt: bool,
}

/// Drawdown factor from drawdown as a fraction of its limit
/// (`dd_pct / limit_pct`). 1.0 below 35% of limit, then 0.75 / 0.50,
/// and 0 (hard halt) at or over the limit.
pub fn drawdown_factor(dd_fraction_of_limit: f64) -> f64 {
    if !dd_fraction_of_limit.is_finite() || dd_fraction_of_limit <= 0.0 {
        return 1.0;
    }
    if dd_fraction_of_limit >= 1.0 {
        0.0
    } else if dd_fraction_of_limit >= 0.65 {
        0.50
    } else if dd_fraction_of_limit >= 0.35 {
        0.75
    } else {
        1.0
    }
}

/// Consecutive-loss factor: 0-1 losses full, then 0.75 / 0.50 / 0.25.
/// Monotonically non-increasing in the streak — recovery never raises
/// risk above the pre-loss level, and a win resets via the caller's
/// streak counter, not by inflating this factor past 1.
pub fn consecutive_factor(consecutive_losses: u32) -> f64 {
    match consecutive_losses {
        0 | 1 => 1.0,
        2 => 0.75,
        3 => 0.50,
        _ => 0.25,
    }
}

/// Extreme-volatility factor from ATR percentile in `[0, 1]`. Normal
/// volatility is already in the ATR-based SL distance, so only the
/// extreme tail cuts risk further (no double-counting).
pub fn volatility_factor(atr_percentile: f64) -> f64 {
    if !atr_percentile.is_finite() || atr_percentile < 0.90 {
        1.0
    } else if atr_percentile < 0.97 {
        0.75
    } else {
        0.50
    }
}

pub fn risk_budget_factors(
    daily_dd_pct: f64,
    daily_dd_limit_pct: f64,
    total_dd_pct: f64,
    total_dd_limit_pct: f64,
    consecutive_losses: u32,
    atr_percentile: f64,
) -> RiskBudgetFactors {
    let frac = |dd: f64, lim: f64| {
        if lim > 0.0 && dd.is_finite() {
            (dd / lim).max(0.0)
        } else {
            0.0
        }
    };
    let dd_frac = frac(daily_dd_pct, daily_dd_limit_pct).max(frac(total_dd_pct, total_dd_limit_pct));
    let drawdown = drawdown_factor(dd_frac);
    let consecutive = consecutive_factor(consecutive_losses);
    let volatility = volatility_factor(atr_percentile);
    RiskBudgetFactors {
        drawdown_factor: drawdown,
        consecutive_factor: consecutive,
        volatility_factor: volatility,
        combined: (drawdown * consecutive * volatility).clamp(0.0, 1.0),
        hard_halt: drawdown <= 0.0,
    }
}

// ---------------------------------------------------------------------------
// Recovery ladder
// ---------------------------------------------------------------------------

/// Bounded recovery ladder after a loss cluster. Level 0 = normal,
/// 1 = reduced (0.50x), 2 = probe (0.25x). Escalation is immediate on
/// qualifying failures; de-escalation needs evidence (shadow wins or
/// clean trades), one step at a time — never a timer-only full restore,
/// never above 1.0.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct RecoveryLadder {
    pub level: u8,
    pub shadow_wins_since_escalation: u32,
    pub clean_trades_since_escalation: u32,
}

impl Default for RecoveryLadder {
    fn default() -> Self {
        Self { level: 0, shadow_wins_since_escalation: 0, clean_trades_since_escalation: 0 }
    }
}

pub const SHADOW_WINS_PER_STEP: u32 = 3;
pub const CLEAN_TRADES_PER_STEP: u32 = 2;

impl RecoveryLadder {
    pub fn risk_multiplier(&self) -> f64 {
        match self.level {
            0 => 1.0,
            1 => 0.50,
            _ => 0.25,
        }
    }

    /// Escalate one level (bounded at 2) and reset recovery evidence.
    pub fn escalate(&mut self) {
        self.level = (self.level + 1).min(2);
        self.shadow_wins_since_escalation = 0;
        self.clean_trades_since_escalation = 0;
    }

    /// Record a shadow outcome. Returns true when this stepped the ladder
    /// down. Shadow losses reset the win count but do not escalate further
    /// (shadow is evidence-gathering, not punishment).
    pub fn record_shadow_outcome(&mut self, win: bool) -> bool {
        if self.level == 0 {
            return false;
        }
        if win {
            self.shadow_wins_since_escalation += 1;
        } else {
            self.shadow_wins_since_escalation = 0;
        }
        self.maybe_step_down()
    }

    /// Record a clean live trade (executed and closed per plan, win or
    /// small loss within budget).
    pub fn record_clean_trade(&mut self) -> bool {
        if self.level == 0 {
            return false;
        }
        self.clean_trades_since_escalation += 1;
        self.maybe_step_down()
    }

    fn maybe_step_down(&mut self) -> bool {
        if self.level > 0
            && (self.shadow_wins_since_escalation >= SHADOW_WINS_PER_STEP
                || self.clean_trades_since_escalation >= CLEAN_TRADES_PER_STEP)
        {
            self.level -= 1;
            self.shadow_wins_since_escalation = 0;
            self.clean_trades_since_escalation = 0;
            true
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Failure classification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    NormalLoss,
    ConsecutiveLosses,
    RegimeChange,
    ExecutionFailure,
    ConnectivityFailure,
    RiskLimit,
    ProtectionFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProtectionKind {
    /// Exchange hard SL missing/unverified: halt entries until verified.
    HardStopLoss,
    /// TP1 missing/unverified: hold position, alert, no emergency close.
    TakeProfit,
    /// Windfall TP missing/unverified: P1 non-fatal, hold with alert.
    WindfallTakeProfit,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FailureSignals {
    pub consecutive_losses: u32,
    pub regime_changed: bool,
    pub execution_failed: bool,
    pub connectivity_failed: bool,
    pub daily_loss_limit_hit: bool,
    pub max_drawdown_hit: bool,
    pub protection: Option<ProtectionKind>,
}

/// Classify with safety priority: protection > risk limit > connectivity
/// > execution > regime > consecutive > normal.
pub fn classify_failure(s: &FailureSignals) -> FailureClass {
    if s.protection.is_some() {
        FailureClass::ProtectionFailure
    } else if s.daily_loss_limit_hit || s.max_drawdown_hit {
        FailureClass::RiskLimit
    } else if s.connectivity_failed {
        FailureClass::ConnectivityFailure
    } else if s.execution_failed {
        FailureClass::ExecutionFailure
    } else if s.regime_changed {
        FailureClass::RegimeChange
    } else if s.consecutive_losses >= 2 {
        FailureClass::ConsecutiveLosses
    } else {
        FailureClass::NormalLoss
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResumeCondition {
    /// Cooldown expiry plus a fresh setup from new data.
    CooldownAndFreshSetup,
    /// New impulse re-arms the setup (see CooldownBook).
    ImpulseRearm,
    /// Regime stable for N bars plus a valid new setup.
    RegimeStable,
    /// Health check passes (connectivity/execution recovered + recon clean).
    HealthCheckAndReconciliation,
    /// Next risk day (daily loss) — never auto-relaxed intraday.
    NextRiskDay,
    /// Manual review / operator decision (max DD, hard-SL protection).
    ManualReview,
    /// Position verified protected or flat, cause identified.
    ProtectionVerified,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct FailureResponse {
    pub class: FailureClass,
    /// Bounded cooldown in seconds; `None` = condition/manual gated only.
    pub cooldown_secs: Option<u64>,
    pub halt_new_entries: bool,
    /// Whether this counts against the strategy (execution/connectivity
    /// failures never do).
    pub strategy_penalty: bool,
    /// Risk multiplier to apply on resume, in `[0, 1]`.
    pub resume_risk_multiplier: f64,
    pub resume_condition: ResumeCondition,
    pub requires_manual_review: bool,
}

/// Distinct bounded response per failure class (Alfi §4 / AUDIT Phase 5).
pub fn failure_response(class: FailureClass, signals: &FailureSignals) -> FailureResponse {
    match class {
        FailureClass::NormalLoss => FailureResponse {
            class,
            // Symbol+side+setup only; opposite side / other setups proceed.
            cooldown_secs: Some(900),
            halt_new_entries: false,
            strategy_penalty: false,
            resume_risk_multiplier: 1.0,
            resume_condition: ResumeCondition::ImpulseRearm,
            requires_manual_review: false,
        },
        FailureClass::ConsecutiveLosses => {
            let (cooldown, mult) = match signals.consecutive_losses {
                0..=2 => (0, 0.75),
                3 => (3_600, 0.50),
                _ => (14_400, 0.25),
            };
            FailureResponse {
                class,
                cooldown_secs: Some(cooldown),
                halt_new_entries: signals.consecutive_losses >= 4,
                strategy_penalty: true,
                resume_risk_multiplier: mult,
                resume_condition: ResumeCondition::CooldownAndFreshSetup,
                requires_manual_review: signals.consecutive_losses >= 5,
            }
        }
        FailureClass::RegimeChange => FailureResponse {
            class,
            cooldown_secs: Some(1_800),
            halt_new_entries: false,
            strategy_penalty: false,
            resume_risk_multiplier: 0.75,
            resume_condition: ResumeCondition::RegimeStable,
            requires_manual_review: false,
        },
        FailureClass::ExecutionFailure => FailureResponse {
            class,
            cooldown_secs: Some(600),
            halt_new_entries: false,
            strategy_penalty: false,
            resume_risk_multiplier: 1.0,
            resume_condition: ResumeCondition::HealthCheckAndReconciliation,
            requires_manual_review: false,
        },
        FailureClass::ConnectivityFailure => FailureResponse {
            class,
            // No punitive cooldown: resume on stable connection + clean recon.
            cooldown_secs: Some(0),
            halt_new_entries: true,
            strategy_penalty: false,
            resume_risk_multiplier: 1.0,
            resume_condition: ResumeCondition::HealthCheckAndReconciliation,
            requires_manual_review: false,
        },
        FailureClass::RiskLimit => FailureResponse {
            class,
            cooldown_secs: if signals.max_drawdown_hit { None } else { Some(86_400) },
            halt_new_entries: true,
            strategy_penalty: false,
            resume_risk_multiplier: 0.0,
            resume_condition: if signals.max_drawdown_hit {
                ResumeCondition::ManualReview
            } else {
                ResumeCondition::NextRiskDay
            },
            requires_manual_review: signals.max_drawdown_hit,
        },
        FailureClass::ProtectionFailure => match signals.protection {
            Some(ProtectionKind::HardStopLoss) => FailureResponse {
                class,
                cooldown_secs: None,
                halt_new_entries: true,
                strategy_penalty: false,
                resume_risk_multiplier: 0.0,
                resume_condition: ResumeCondition::ProtectionVerified,
                requires_manual_review: true,
            },
            // TP/WTP protection gaps are non-fatal: hold + alert, entries
            // for other symbols are not halted by this alone.
            _ => FailureResponse {
                class,
                cooldown_secs: Some(300),
                halt_new_entries: false,
                strategy_penalty: false,
                resume_risk_multiplier: 1.0,
                resume_condition: ResumeCondition::ProtectionVerified,
                requires_manual_review: false,
            },
        },
    }
}

// ---------------------------------------------------------------------------
// Setup-guard ladder (incl. HoldWithAlert)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupGuardAction {
    Allow,
    /// Reduced-risk probe only (recovery ladder level >= 1).
    AllowReducedRisk,
    Cooldown,
    /// Keep the open position, alert the operator, do not emergency-close
    /// and do not add. Used for non-fatal protection gaps (TP/WTP).
    HoldWithAlert,
    HaltNewEntries,
}

/// Map a failure response (+ recovery ladder) to a guard action.
pub fn setup_guard_action(
    response: &FailureResponse,
    signals: &FailureSignals,
    ladder: &RecoveryLadder,
) -> SetupGuardAction {
    if response.class == FailureClass::ProtectionFailure
        && matches!(
            signals.protection,
            Some(ProtectionKind::TakeProfit) | Some(ProtectionKind::WindfallTakeProfit)
        )
    {
        return SetupGuardAction::HoldWithAlert;
    }
    if response.halt_new_entries {
        return SetupGuardAction::HaltNewEntries;
    }
    if response.cooldown_secs.map(|c| c > 0).unwrap_or(false)
        && matches!(
            response.class,
            FailureClass::NormalLoss | FailureClass::ConsecutiveLosses | FailureClass::RegimeChange
        )
    {
        return SetupGuardAction::Cooldown;
    }
    if ladder.level > 0 {
        return SetupGuardAction::AllowReducedRisk;
    }
    SetupGuardAction::Allow
}

// ---------------------------------------------------------------------------
// Per-(symbol, side, setup) cooldown with impulse re-arm
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct CooldownEntry {
    until_unix: i64,
    consecutive_losses: u32,
}

/// Cooldowns scoped to (symbol, side, setup) (Gaby v2 §6): a long loss
/// does not block a fresh short structure or a different setup. First
/// loss 15 min, second consecutive 30 min (bounded), and a new impulse
/// of >= 1 ATR re-arms immediately.
#[derive(Debug, Default)]
pub struct CooldownBook {
    entries: HashMap<(String, Side, String), CooldownEntry>,
}

impl CooldownBook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_loss(&mut self, symbol: &str, side: Side, setup_id: &str, now_unix: i64) -> u64 {
        let key = (symbol.to_string(), side, setup_id.to_string());
        let streak = self
            .entries
            .get(&key)
            .filter(|e| e.until_unix > now_unix - 3_600)
            .map(|e| e.consecutive_losses + 1)
            .unwrap_or(1);
        let cooldown = if streak >= 2 { 1_800 } else { 900 };
        if self.entries.len() >= 2048 {
            self.entries.retain(|_, e| e.until_unix > now_unix);
        }
        self.entries.insert(
            key,
            CooldownEntry { until_unix: now_unix + cooldown as i64, consecutive_losses: streak },
        );
        cooldown
    }

    /// Seconds remaining, 0 when not cooled. An impulse >= 1 ATR re-arms
    /// (clears) the cooldown: new structure, not the old signal revived.
    pub fn cooldown_remaining(
        &mut self,
        symbol: &str,
        side: Side,
        setup_id: &str,
        now_unix: i64,
        impulse_atr: Option<f64>,
    ) -> u64 {
        let key = (symbol.to_string(), side, setup_id.to_string());
        let Some(entry) = self.entries.get(&key).copied() else {
            return 0;
        };
        if entry.until_unix <= now_unix {
            self.entries.remove(&key);
            return 0;
        }
        if impulse_atr.map(|i| i.is_finite() && i >= 1.0).unwrap_or(false) {
            self.entries.remove(&key);
            return 0;
        }
        (entry.until_unix - now_unix) as u64
    }

    pub fn is_cooled(
        &mut self,
        symbol: &str,
        side: Side,
        setup_id: &str,
        now_unix: i64,
        impulse_atr: Option<f64>,
    ) -> bool {
        self.cooldown_remaining(symbol, side, setup_id, now_unix, impulse_atr) > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_factors_only_reduce_and_halt_at_limit() {
        let f = risk_budget_factors(0.5, 3.0, 1.0, 15.0, 0, 0.5);
        assert_eq!(f.combined, 1.0);
        assert!(!f.hard_halt);
        let f = risk_budget_factors(2.0, 3.0, 1.0, 15.0, 3, 0.99);
        assert_eq!(f.drawdown_factor, 0.50);
        assert_eq!(f.consecutive_factor, 0.50);
        assert_eq!(f.volatility_factor, 0.50);
        assert!((f.combined - 0.125).abs() < 1e-9);
        // Daily loss limit reached: hard halt, budget zero.
        let f = risk_budget_factors(3.0, 3.0, 1.0, 15.0, 0, 0.5);
        assert!(f.hard_halt);
        assert_eq!(f.combined, 0.0);
        // No martingale: factor monotonic non-increasing in streak.
        let mut prev = 1.0;
        for streak in 0..8 {
            let c = consecutive_factor(streak);
            assert!(c <= prev && c <= 1.0);
            prev = c;
        }
    }

    #[test]
    fn recovery_ladder_steps_down_on_evidence_only() {
        let mut l = RecoveryLadder::default();
        l.escalate();
        l.escalate();
        l.escalate(); // bounded
        assert_eq!(l.level, 2);
        assert_eq!(l.risk_multiplier(), 0.25);
        assert!(!l.record_shadow_outcome(true));
        assert!(!l.record_shadow_outcome(false)); // resets win count
        assert!(!l.record_shadow_outcome(true));
        assert!(!l.record_shadow_outcome(true));
        assert!(l.record_shadow_outcome(true)); // 3 straight wins: step down
        assert_eq!(l.level, 1);
        assert_eq!(l.risk_multiplier(), 0.50);
        assert!(!l.record_clean_trade());
        assert!(l.record_clean_trade());
        assert_eq!(l.level, 0);
        assert_eq!(l.risk_multiplier(), 1.0);
    }

    #[test]
    fn classification_priority_and_bounded_responses() {
        let s = FailureSignals { consecutive_losses: 1, ..Default::default() };
        assert_eq!(classify_failure(&s), FailureClass::NormalLoss);
        let r = failure_response(FailureClass::NormalLoss, &s);
        assert_eq!(r.cooldown_secs, Some(900));
        assert!(!r.halt_new_entries && !r.strategy_penalty);

        let s = FailureSignals {
            consecutive_losses: 5,
            execution_failed: true,
            protection: Some(ProtectionKind::HardStopLoss),
            ..Default::default()
        };
        assert_eq!(classify_failure(&s), FailureClass::ProtectionFailure);
        let r = failure_response(FailureClass::ProtectionFailure, &s);
        assert!(r.halt_new_entries && r.requires_manual_review);

        // WTP gap: non-fatal HoldWithAlert, no entry halt.
        let s = FailureSignals {
            protection: Some(ProtectionKind::WindfallTakeProfit),
            ..Default::default()
        };
        let r = failure_response(FailureClass::ProtectionFailure, &s);
        assert!(!r.halt_new_entries);
        assert_eq!(
            setup_guard_action(&r, &s, &RecoveryLadder::default()),
            SetupGuardAction::HoldWithAlert
        );

        // Execution/connectivity: no strategy penalty, bounded cooldown.
        for class in [FailureClass::ExecutionFailure, FailureClass::ConnectivityFailure] {
            let r = failure_response(class, &FailureSignals::default());
            assert!(!r.strategy_penalty);
            assert!(r.cooldown_secs.unwrap() <= 600);
        }
        // Risk limit: daily waits for next day; max DD needs manual review.
        let s = FailureSignals { daily_loss_limit_hit: true, ..Default::default() };
        let r = failure_response(FailureClass::RiskLimit, &s);
        assert_eq!(r.resume_condition, ResumeCondition::NextRiskDay);
        assert_eq!(r.resume_risk_multiplier, 0.0);
        let s = FailureSignals { max_drawdown_hit: true, ..Default::default() };
        let r = failure_response(FailureClass::RiskLimit, &s);
        assert!(r.requires_manual_review && r.cooldown_secs.is_none());
        // Consecutive: bounded cooldown + reduced resume risk.
        let s = FailureSignals { consecutive_losses: 9, ..Default::default() };
        let r = failure_response(FailureClass::ConsecutiveLosses, &s);
        assert!(r.cooldown_secs.unwrap() <= 14_400);
        assert_eq!(r.resume_risk_multiplier, 0.25);
    }

    #[test]
    fn cooldown_is_per_symbol_side_setup_with_rearm() {
        let mut book = CooldownBook::new();
        assert_eq!(book.record_loss("SOLUSDT", Side::Long, "breakout", 1_000), 900);
        assert!(book.is_cooled("SOLUSDT", Side::Long, "breakout", 1_100, None));
        // Opposite side and other setup unaffected.
        assert!(!book.is_cooled("SOLUSDT", Side::Short, "breakout", 1_100, None));
        assert!(!book.is_cooled("SOLUSDT", Side::Long, "pullback", 1_100, None));
        // Small impulse does not re-arm; >= 1 ATR does.
        assert!(book.is_cooled("SOLUSDT", Side::Long, "breakout", 1_100, Some(0.5)));
        assert!(!book.is_cooled("SOLUSDT", Side::Long, "breakout", 1_100, Some(1.2)));
        // Second consecutive loss: 30 min.
        book.record_loss("ETHUSDT", Side::Long, "breakout", 1_000);
        assert_eq!(book.record_loss("ETHUSDT", Side::Long, "breakout", 1_100), 1_800);
        assert!(!book.is_cooled("ETHUSDT", Side::Long, "breakout", 1_100 + 1_801, None));
    }
}
