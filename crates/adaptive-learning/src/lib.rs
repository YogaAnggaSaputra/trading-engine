use chrono::{DateTime, Timelike, Utc};
use domain::{MarketRegime, Symbol, TradeRecord};
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use utoipa::ToSchema;

/// Intraday UTC trading session buckets (`kill-zones` skill — non-blocking empirical edge tracking).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TradingSession {
    Asia,
    London,
    NewYork,
    LowLiq,
}

impl TradingSession {
    pub fn from_utc(dt: DateTime<Utc>) -> Self {
        match dt.hour() {
            0..=6 => Self::Asia,
            7..=12 => Self::London,
            13..=19 => Self::NewYork,
            _ => Self::LowLiq,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Asia => "Asia (00-07 UTC)",
            Self::London => "London (07-13 UTC)",
            Self::NewYork => "NY / Overlap (13-20 UTC)",
            Self::LowLiq => "Late / Low-Liq (20-00 UTC)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StrategyRegimeStats {
    pub strategy_id: String,
    pub regime: MarketRegime,
    pub total_trades: usize,
    pub wins: usize,
    pub win_rate: f64,
    pub gross_profit_r: f64,
    pub gross_loss_r: f64,
    pub profit_factor: f64,
    pub net_expectancy_r: f64,
    pub avg_mfe_r: f64,
    pub avg_mae_r: f64,
    pub rolling_recent_expectancy_r: f64,
    pub performance_weight: f64,
    pub suspended_due_to_decay: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SessionEdgeStat {
    pub session: TradingSession,
    pub label: String,
    pub total_trades: usize,
    pub win_rate: f64,
    pub net_expectancy_r: f64,
    pub empirical_weight: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SymbolEdgeStat {
    pub symbol: Symbol,
    pub total_trades: usize,
    pub win_rate: f64,
    pub net_expectancy_r: f64,
    pub empirical_weight: f64,
}

/// Closed-loop Counterfactual Auto-Tuner state (strictly bounded, zero AI, deterministic math).
/// Adjusts trailing ATR width and runner promotion sensitivity based on realized counterfactual regret.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SelfTuningState {
    /// Bounded offset added to normal adaptive trailing ATR multiplier in `[-0.25, +0.25]`.
    pub trailing_atr_delta: f64,
    /// Bounded offset added to runner promotion continuation threshold in `[-6.0, +6.0]`.
    pub runner_promo_cont_delta: f64,
    pub counterfactuals_analyzed: usize,
    pub avg_regret_r: f64,
    pub early_exit_rate: f64,
    pub giveback_rate: f64,
    pub last_adjustment_note: String,
}

impl Default for SelfTuningState {
    fn default() -> Self {
        Self {
            trailing_atr_delta: 0.0,
            runner_promo_cont_delta: 0.0,
            counterfactuals_analyzed: 0,
            avg_regret_r: 0.0,
            early_exit_rate: 0.0,
            giveback_rate: 0.0,
            last_adjustment_note: "Neutral baseline (awaiting >= 5 counterfactual samples)".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MissedOpportunityRecord {
    pub symbol: Symbol,
    pub blocked_reason: String,
    pub hypothetical_r: f64,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AdaptiveLearningSummary {
    pub total_trades_learned: usize,
    pub strategy_stats: Vec<StrategyRegimeStats>,
    pub suspended_strategies: Vec<String>,
    pub missed_opportunities_count: usize,
    pub avg_missed_r: f64,
    pub key_lessons: Vec<String>,
    /// Intraday session empirical edge breakdown (Asia / London / NY / Low-Liq).
    #[serde(default)]
    pub session_stats: Vec<SessionEdgeStat>,
    /// Per-symbol realized edge statistics (sorted by expectancy).
    #[serde(default)]
    pub symbol_stats: Vec<SymbolEdgeStat>,
    /// Live closed-loop counterfactual auto-tuning adjustments.
    #[serde(default)]
    pub self_tuning: SelfTuningState,
}

/// Statistical Adaptive Learning Engine (Zero AI / Zero Neural Nets — PRD Doc 03 Sec 4 + Deep Quant v3).
/// Learns from realized net outcomes (after fees, funding, slippage) & counterfactual replays,
/// computes Empirical Bayes weights by `(strategy, regime)`, UTC `TradingSession`, and `Symbol`,
/// auto-tunes trailing/runner exit offsets within hard bounds, and auto-suspends decaying strategies.
#[derive(Debug, Default)]
pub struct AdaptiveLearningEngine {
    history_by_key: HashMap<(String, MarketRegime), Vec<TradeOutcomeSample>>,
    history_by_session: HashMap<TradingSession, Vec<f64>>,
    history_by_symbol: HashMap<Symbol, Vec<f64>>,
    cf_samples: VecDeque<CounterfactualSample>,
    self_tuning: SelfTuningState,
    missed_opportunities: Vec<MissedOpportunityRecord>,
    suspended: HashMap<String, String>,
    /// Virtual trading: losses cost nothing and a suspended strategy would
    /// stop producing the evidence the run exists to collect.
    decay_suspension_off: bool,
    /// Post-suspension shadow outcomes (net R) per strategy, bounded.
    shadow_by_strategy: HashMap<String, VecDeque<f64>>,
    /// Remaining probation trades after rehabilitation (weight-capped).
    probation_trades: HashMap<String, u32>,
}

/// Minimum shadow trades before a suspended strategy can rehabilitate.
pub const REHAB_MIN_SHADOW_TRADES: usize = 20;
/// Shadow window evaluated for rehabilitation expectancy.
pub const REHAB_SHADOW_WINDOW: usize = 20;
pub const REHAB_PROBATION_TRADES: u32 = 10;
pub const REHAB_PROBATION_WEIGHT_CAP: f64 = 0.75;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RehabStatus {
    pub strategy_id: String,
    pub suspended: bool,
    pub shadow_trades: usize,
    pub shadow_expectancy_r: f64,
    pub probation_trades_remaining: u32,
    /// True when this recording just unsuspended the strategy.
    pub unsuspended_now: bool,
}

#[derive(Debug, Clone)]
struct TradeOutcomeSample {
    r_multiple: f64,
    mfe_r: f64,
    mae_r: f64,
}

#[derive(Debug, Clone)]
struct CounterfactualSample {
    actual_net_r: f64,
    mfe_r: f64,
    best_alternative: String,
    regret_r: f64,
}

impl AdaptiveLearningEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn disable_decay_suspension(&mut self) {
        self.decay_suspension_off = true;
    }

    pub fn record_trade(&mut self, trade: &TradeRecord) {
        let r = trade.r_multiple.to_f64().unwrap_or(0.0);
        let mfe = trade.mfe_r.to_f64().unwrap_or(0.0);
        let mae = trade.mae_r.to_f64().unwrap_or(0.0);
        let entry = self
            .history_by_key
            .entry((trade.strategy_id.clone(), trade.regime))
            .or_default();
        entry.push(TradeOutcomeSample {
            r_multiple: r,
            mfe_r: mfe,
            mae_r: mae,
        });
        if entry.len() > 500 {
            entry.drain(0..entry.len() - 500);
        }

        // Track UTC Session empirical edge
        let session = TradingSession::from_utc(trade.opened_at);
        let s_hist = self.history_by_session.entry(session).or_default();
        s_hist.push(r);
        if s_hist.len() > 300 {
            s_hist.drain(0..s_hist.len() - 300);
        }

        // Track per-Symbol empirical edge
        let sym_hist = self
            .history_by_symbol
            .entry(trade.symbol.clone())
            .or_default();
        sym_hist.push(r);
        if sym_hist.len() > 120 {
            sym_hist.drain(0..sym_hist.len() - 120);
        }

        // Anti-Strategy Decay detection: if last 10 trades have negative expectancy < -0.25R
        let decay_exp = if entry.len() >= 10 {
            let recent = &entry[entry.len() - 10..];
            Some(recent.iter().map(|s| s.r_multiple).sum::<f64>() / (recent.len() as f64))
        } else {
            None
        };
        if let Some(recent_exp) = decay_exp {
            if recent_exp < -0.25 && !self.decay_suspension_off && !self.suspended.contains_key(&trade.strategy_id) {
                self.suspend_strategy(
                    trade.strategy_id.clone(),
                    format!(
                        "Strategy decay detected in {:?}: rolling 10-trade expectancy {:+.2}R",
                        trade.regime, recent_exp
                    ),
                );
            }
        }
        // Probation countdown after rehabilitation.
        if let Some(remaining) = self.probation_trades.get_mut(&trade.strategy_id) {
            *remaining = remaining.saturating_sub(1);
        }
    }

    /// Feeds a post-trade CounterfactualEvaluation into the bounded Closed-Loop Auto-Tuner.
    pub fn record_counterfactual(
        &mut self,
        actual_net_r: f64,
        mfe_r: f64,
        best_alternative: &str,
        regret_r: f64,
    ) {
        if self.cf_samples.len() >= 30 {
            self.cf_samples.pop_front();
        }
        self.cf_samples.push_back(CounterfactualSample {
            actual_net_r,
            mfe_r,
            best_alternative: best_alternative.to_string(),
            regret_r: regret_r.max(0.0),
        });
        self.recompute_self_tuning();
    }

    fn recompute_self_tuning(&mut self) {
        let n = self.cf_samples.len();
        if n == 0 {
            return;
        }
        let avg_regret =
            self.cf_samples.iter().map(|c| c.regret_r).sum::<f64>() / n as f64;
        let early_exits = self
            .cf_samples
            .iter()
            .filter(|c| {
                (c.best_alternative == "hold_to_tp3"
                    || c.best_alternative == "adaptive_trailing_only")
                    && c.regret_r >= 0.35
            })
            .count();
        let givebacks = self
            .cf_samples
            .iter()
            .filter(|c| {
                (c.mfe_r >= 1.5 && c.actual_net_r < 0.45)
                    || (c.best_alternative == "full_close_tp1" && c.regret_r >= 0.35)
            })
            .count();

        let early_rate = early_exits as f64 / n as f64;
        let giveback_rate = givebacks as f64 / n as f64;

        let (trail_delta, promo_delta, note) = if n < 5 {
            (
                0.0,
                0.0,
                format!(
                    "Collecting counterfactual baseline ({n}/5 samples; avg regret {avg_regret:.2}R)"
                ),
            )
        } else {
            // Net pressure: positive = exiting too early (widen trail slightly & promote runners easier);
            // negative = giving back profits (tighten trail & demand higher continuation for runners).
            let pressure = (early_rate - giveback_rate).clamp(-1.0, 1.0);
            let td = (pressure * 0.28).clamp(-0.25, 0.25);
            let pd = (-pressure * 6.5).clamp(-6.0, 6.0);
            let note = if td > 0.04 {
                format!(
                    "Early-exit regret ({:.0}% vs {:.0}% giveback): widened trail {:+.2}x ATR & eased runner promo ({:+.1} cont)",
                    early_rate * 100.0,
                    giveback_rate * 100.0,
                    td,
                    pd
                )
            } else if td < -0.04 {
                format!(
                    "Profit giveback detected ({:.0}% vs {:.0}% early-exit): tightened trail {:+.2}x ATR & raised runner bar ({:+.1} cont)",
                    giveback_rate * 100.0,
                    early_rate * 100.0,
                    td,
                    pd
                )
            } else {
                format!(
                    "Exit policy well-calibrated across {} replays (avg regret {:.2}R)",
                    n, avg_regret
                )
            };
            (td, pd, note)
        };

        self.self_tuning = SelfTuningState {
            trailing_atr_delta: trail_delta,
            runner_promo_cont_delta: promo_delta,
            counterfactuals_analyzed: n,
            avg_regret_r: avg_regret,
            early_exit_rate: early_rate,
            giveback_rate,
            last_adjustment_note: note,
        };
    }

    pub fn self_tuning(&self) -> SelfTuningState {
        self.self_tuning.clone()
    }

    /// Empirical Bayes session multiplier in `[0.90, 1.10]` (Phase 5 tighter
    /// bound; prior pseudo-count n0=6 -> neutral 1.0).
    /// NEVER blocks entries outside named kill zones (`kill-zones` skill compliance).
    pub fn session_weight(&self, session: TradingSession) -> f64 {
        let Some(samples) = self.history_by_session.get(&session) else {
            return 1.0;
        };
        if samples.len() < 3 {
            return 1.0;
        }
        let recent = &samples[samples.len().saturating_sub(40)..];
        let n = recent.len() as f64;
        let sum_r: f64 = recent.iter().sum();
        let shrunk_exp = sum_r / (n + 6.0);
        (1.0 + shrunk_exp * 0.25).clamp(0.90, 1.10)
    }

    /// Empirical Bayes per-symbol multiplier in `[0.88, 1.10]` (Phase 5 tighter bound).
    pub fn symbol_weight(&self, symbol: &Symbol) -> f64 {
        let Some(samples) = self.history_by_symbol.get(symbol) else {
            return 1.0;
        };
        if samples.len() < 3 {
            return 1.0;
        }
        let recent = &samples[samples.len().saturating_sub(25)..];
        let n = recent.len() as f64;
        let sum_r: f64 = recent.iter().sum();
        let shrunk_exp = sum_r / (n + 6.0);
        (1.0 + shrunk_exp * 0.28).clamp(0.88, 1.10)
    }

    pub fn record_missed_opportunity(
        &mut self,
        symbol: Symbol,
        blocked_reason: impl Into<String>,
        hypothetical_r: f64,
    ) {
        self.missed_opportunities.push(MissedOpportunityRecord {
            symbol,
            blocked_reason: blocked_reason.into(),
            hypothetical_r,
            recorded_at: Utc::now(),
        });
        if self.missed_opportunities.len() > 256 {
            self.missed_opportunities.drain(0..64);
        }
    }

    pub fn is_strategy_suspended(&self, strategy_id: &str) -> bool {
        self.suspended.contains_key(strategy_id)
    }

    pub fn suspend_strategy(&mut self, strategy_id: impl Into<String>, reason: impl Into<String>) {
        let strategy_id = strategy_id.into();
        // Rehabilitation evidence counts only post-suspension shadow trades.
        self.shadow_by_strategy.remove(&strategy_id);
        self.probation_trades.remove(&strategy_id);
        self.suspended.insert(strategy_id, reason.into());
    }

    /// Record a shadow (non-executed) outcome for a strategy. A suspended
    /// strategy rehabilitates when its most recent >=20 shadow trades have
    /// positive net expectancy; it then returns on probation (weight
    /// capped) rather than at full weight. Bounded: shadow history is
    /// capped and probation always expires by trade count.
    pub fn record_shadow_trade(&mut self, strategy_id: &str, net_r: f64) -> RehabStatus {
        if net_r.is_finite() {
            let hist = self.shadow_by_strategy.entry(strategy_id.to_string()).or_default();
            hist.push_back(net_r);
            while hist.len() > 100 {
                hist.pop_front();
            }
        }
        let mut unsuspended_now = false;
        if self.is_strategy_suspended(strategy_id) {
            let status = self.rehab_status(strategy_id);
            if status.shadow_trades >= REHAB_MIN_SHADOW_TRADES && status.shadow_expectancy_r > 0.0 {
                self.suspended.remove(strategy_id);
                self.shadow_by_strategy.remove(strategy_id);
                self.probation_trades.insert(strategy_id.to_string(), REHAB_PROBATION_TRADES);
                unsuspended_now = true;
            }
        }
        let mut status = self.rehab_status(strategy_id);
        status.unsuspended_now = unsuspended_now;
        status
    }

    pub fn rehab_status(&self, strategy_id: &str) -> RehabStatus {
        let hist = self.shadow_by_strategy.get(strategy_id);
        let (n, exp) = match hist {
            Some(h) if !h.is_empty() => {
                let window: Vec<f64> = h.iter().rev().take(REHAB_SHADOW_WINDOW).copied().collect();
                (h.len(), window.iter().sum::<f64>() / window.len() as f64)
            }
            _ => (0, 0.0),
        };
        RehabStatus {
            strategy_id: strategy_id.to_string(),
            suspended: self.is_strategy_suspended(strategy_id),
            shadow_trades: n,
            shadow_expectancy_r: exp,
            probation_trades_remaining: self.probation_trades.get(strategy_id).copied().unwrap_or(0),
            unsuspended_now: false,
        }
    }

    pub fn performance_weight(&self, strategy_id: &str, regime: MarketRegime) -> f64 {
        if self.is_strategy_suspended(strategy_id) {
            return 0.0;
        }
        let Some(samples) = self.history_by_key.get(&(strategy_id.to_string(), regime)) else {
            return 1.0; // neutral prior
        };
        if samples.len() < 5 {
            return 1.0;
        }
        let recent = &samples[samples.len().saturating_sub(25)..];
        let exp_r = recent.iter().map(|s| s.r_multiple).sum::<f64>() / (recent.len() as f64);
        // Bounded adaptive multiplier in [0.40, 1.35] so no strategy ever explodes leverage/weight
        let weight = (1.0 + exp_r * 0.35).clamp(0.40, 1.35);
        if self.probation_trades.get(strategy_id).copied().unwrap_or(0) > 0 {
            weight.min(REHAB_PROBATION_WEIGHT_CAP)
        } else {
            weight
        }
    }

    pub fn summary(&self) -> AdaptiveLearningSummary {
        let mut stats = Vec::new();
        let mut total_trades = 0usize;
        let mut lessons = Vec::new();

        for ((strat, regime), samples) in &self.history_by_key {
            total_trades += samples.len();
            let wins = samples.iter().filter(|s| s.r_multiple > 0.0).count();
            let gp: f64 = samples
                .iter()
                .filter(|s| s.r_multiple > 0.0)
                .map(|s| s.r_multiple)
                .sum();
            let gl: f64 = samples
                .iter()
                .filter(|s| s.r_multiple < 0.0)
                .map(|s| s.r_multiple.abs())
                .sum();
            let pf = if gl > 1e-9 {
                gp / gl
            } else if gp > 0.0 {
                5.0
            } else {
                1.0
            };
            let exp_r =
                samples.iter().map(|s| s.r_multiple).sum::<f64>() / (samples.len().max(1) as f64);
            let avg_mfe =
                samples.iter().map(|s| s.mfe_r).sum::<f64>() / (samples.len().max(1) as f64);
            let avg_mae =
                samples.iter().map(|s| s.mae_r).sum::<f64>() / (samples.len().max(1) as f64);
            let recent = &samples[samples.len().saturating_sub(10)..];
            let recent_exp =
                recent.iter().map(|s| s.r_multiple).sum::<f64>() / (recent.len().max(1) as f64);
            let suspended = self.suspended.contains_key(strat);

            if exp_r < 0.0 && samples.len() >= 5 {
                lessons.push(format!(
                    "Negative net expectancy ({:+.2}R) for {} in {:?}; weight reduced/suspended.",
                    exp_r, strat, regime
                ));
            } else if avg_mfe > 1.8 && exp_r < 0.4 && samples.len() >= 5 {
                lessons.push(format!(
                    "Profit giveback signal on {} in {:?}: avg MFE {:.2}R vs net {:+.2}R; auto-tuner engaged.",
                    strat, regime, avg_mfe, exp_r
                ));
            }

            stats.push(StrategyRegimeStats {
                strategy_id: strat.clone(),
                regime: *regime,
                total_trades: samples.len(),
                wins,
                win_rate: wins as f64 / (samples.len().max(1) as f64),
                gross_profit_r: gp,
                gross_loss_r: gl,
                profit_factor: pf,
                net_expectancy_r: exp_r,
                avg_mfe_r: avg_mfe,
                avg_mae_r: avg_mae,
                rolling_recent_expectancy_r: recent_exp,
                performance_weight: self.performance_weight(strat, *regime),
                suspended_due_to_decay: suspended,
            });
        }

        let mut session_stats = Vec::with_capacity(4);
        for sess in [
            TradingSession::Asia,
            TradingSession::London,
            TradingSession::NewYork,
            TradingSession::LowLiq,
        ] {
            let samples = self
                .history_by_session
                .get(&sess)
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            let cnt = samples.len();
            let wins = samples.iter().filter(|&&r| r > 0.0).count();
            let exp_r = if cnt > 0 {
                samples.iter().sum::<f64>() / cnt as f64
            } else {
                0.0
            };
            session_stats.push(SessionEdgeStat {
                session: sess,
                label: sess.label().to_string(),
                total_trades: cnt,
                win_rate: if cnt > 0 { wins as f64 / cnt as f64 } else { 0.0 },
                net_expectancy_r: exp_r,
                empirical_weight: self.session_weight(sess),
            });
        }

        let mut symbol_stats: Vec<SymbolEdgeStat> = self
            .history_by_symbol
            .iter()
            .map(|(sym, samples)| {
                let cnt = samples.len();
                let wins = samples.iter().filter(|&&r| r > 0.0).count();
                let exp_r = if cnt > 0 {
                    samples.iter().sum::<f64>() / cnt as f64
                } else {
                    0.0
                };
                SymbolEdgeStat {
                    symbol: sym.clone(),
                    total_trades: cnt,
                    win_rate: if cnt > 0 { wins as f64 / cnt as f64 } else { 0.0 },
                    net_expectancy_r: exp_r,
                    empirical_weight: self.symbol_weight(sym),
                }
            })
            .collect();
        symbol_stats.sort_by(|a, b| {
            b.net_expectancy_r
                .partial_cmp(&a.net_expectancy_r)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        symbol_stats.truncate(16);

        if self.self_tuning.counterfactuals_analyzed >= 5 {
            lessons.push(format!("Auto-Tuner: {}", self.self_tuning.last_adjustment_note));
        }

        let avg_missed_r = if self.missed_opportunities.is_empty() {
            0.0
        } else {
            self.missed_opportunities
                .iter()
                .map(|m| m.hypothetical_r)
                .sum::<f64>()
                / (self.missed_opportunities.len() as f64)
        };

        AdaptiveLearningSummary {
            total_trades_learned: total_trades,
            strategy_stats: stats,
            suspended_strategies: self.suspended.keys().cloned().collect(),
            missed_opportunities_count: self.missed_opportunities.len(),
            avg_missed_r,
            key_lessons: lessons,
            session_stats,
            symbol_stats,
            self_tuning: self.self_tuning.clone(),
        }
    }
}

#[cfg(test)]
mod rehab_tests {
    use super::*;

    #[test]
    fn suspended_strategy_rehabilitates_after_20_positive_shadow_trades() {
        let mut e = AdaptiveLearningEngine::new();
        e.suspend_strategy("breakout", "decay");
        for i in 0..19 {
            let s = e.record_shadow_trade("breakout", 0.5);
            assert!(s.suspended && !s.unsuspended_now, "trade {i}");
        }
        let s = e.record_shadow_trade("breakout", 0.5);
        assert!(s.unsuspended_now);
        assert!(!e.is_strategy_suspended("breakout"));
        assert_eq!(s.probation_trades_remaining, REHAB_PROBATION_TRADES);
    }

    #[test]
    fn negative_shadow_expectancy_keeps_suspension() {
        let mut e = AdaptiveLearningEngine::new();
        e.suspend_strategy("breakout", "decay");
        for _ in 0..30 {
            e.record_shadow_trade("breakout", -0.2);
        }
        assert!(e.is_strategy_suspended("breakout"));
        // Recovery in the most recent window rehabilitates.
        let mut unsuspended = false;
        for _ in 0..20 {
            unsuspended |= e.record_shadow_trade("breakout", 0.4).unsuspended_now;
        }
        assert!(unsuspended);
        assert!(!e.is_strategy_suspended("breakout"));
    }

    #[test]
    fn shadow_before_suspension_does_not_count() {
        let mut e = AdaptiveLearningEngine::new();
        for _ in 0..25 {
            e.record_shadow_trade("breakout", 1.0);
        }
        e.suspend_strategy("breakout", "decay");
        assert_eq!(e.rehab_status("breakout").shadow_trades, 0);
        assert!(e.is_strategy_suspended("breakout"));
    }

    #[test]
    fn session_and_symbol_weights_are_tightly_bounded() {
        let mut e = AdaptiveLearningEngine::new();
        e.history_by_session.insert(TradingSession::NewYork, vec![5.0; 40]);
        assert!(e.session_weight(TradingSession::NewYork) <= 1.10);
        e.history_by_session.insert(TradingSession::Asia, vec![-5.0; 40]);
        assert!(e.session_weight(TradingSession::Asia) >= 0.90);
        e.history_by_symbol.insert(Symbol::new("SOLUSDT"), vec![-5.0; 25]);
        assert!(e.symbol_weight(&Symbol::new("SOLUSDT")) >= 0.88);
    }
}
