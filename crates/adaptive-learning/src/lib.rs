use chrono::{DateTime, Utc};
use domain::{MarketRegime, Symbol, TradeRecord};
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use utoipa::ToSchema;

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
}

/// Statistical Adaptive Learning Engine (Zero AI / Zero Neural Nets — PRD Doc 03 Sec 4).
/// Learns from realized net outcomes (after fees, funding, slippage) and missed opportunities,
/// adjusts per-regime evidence weights within strict bounds, and auto-suspends decaying strategies.
#[derive(Debug, Default)]
pub struct AdaptiveLearningEngine {
    history_by_key: HashMap<(String, MarketRegime), Vec<TradeOutcomeSample>>,
    missed_opportunities: Vec<MissedOpportunityRecord>,
    suspended: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct TradeOutcomeSample {
    r_multiple: f64,
    mfe_r: f64,
    mae_r: f64,
}

impl AdaptiveLearningEngine {
    pub fn new() -> Self {
        Self::default()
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
        // Keep bounded rolling memory (last 500 trades per strategy-regime)
        if entry.len() > 500 {
            entry.drain(0..entry.len() - 500);
        }

        // Anti-Strategy Decay detection: if last 10 trades have negative expectancy < -0.25R
        if entry.len() >= 10 {
            let recent = &entry[entry.len() - 10..];
            let recent_exp =
                recent.iter().map(|s| s.r_multiple).sum::<f64>() / (recent.len() as f64);
            if recent_exp < -0.25 {
                self.suspended.insert(
                    trade.strategy_id.clone(),
                    format!(
                        "Strategy decay detected in {:?}: rolling 10-trade expectancy {:+.2}R",
                        trade.regime, recent_exp
                    ),
                );
            }
        }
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
        self.suspended.insert(strategy_id.into(), reason.into());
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
        (1.0 + exp_r * 0.35).clamp(0.40, 1.35)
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
            let pf = if gl > 1e-9 { gp / gl } else if gp > 0.0 { 5.0 } else { 1.0 };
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
                    "Profit giveback signal on {} in {:?}: avg MFE {:.2}R vs net {:+.2}R; tighten trailing.",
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
        }
    }
}
