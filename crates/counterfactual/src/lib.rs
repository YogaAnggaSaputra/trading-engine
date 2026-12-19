use chrono::{DateTime, Utc};
use domain::{Candle, Side, Symbol, TpPlan, TradeRecord};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CounterfactualEvaluation {
    pub cf_id: Uuid,
    pub trade_id: Uuid,
    pub symbol: Symbol,
    pub actual_net_r: f64,
    pub tp1_full_r: f64,
    pub tp2_full_r: f64,
    pub trailing_only_r: f64,
    pub hold_tp3_r: f64,
    pub no_trade_r: f64,
    pub best_alternative: String,
    pub regret_r: f64,
    pub created_at: DateTime<Utc>,
}

/// Filters strictly to candles overlapping or following trade entry (`c.close_time >= opened_at`),
/// guaranteeing pre-entry price action never contaminates counterfactual replay.
pub fn post_entry_candles(candles: &[Candle], opened_at: DateTime<Utc>) -> Vec<Candle> {
    candles
        .iter()
        .filter(|c| c.close_time >= opened_at)
        .cloned()
        .collect()
}

/// Computes actual realized fee+funding+slippage cost expressed in R-multiples relative to initial risk.
pub fn actual_fee_r_cost(trade: &TradeRecord, hard_sl: Decimal) -> f64 {
    let risk_unit = (trade.entry_price - hard_sl).abs();
    let initial_risk_usdt = (risk_unit * trade.quantity).to_f64().unwrap_or(0.0);
    if initial_risk_usdt <= 1e-8 {
        return 0.05;
    }
    let total_cost = (trade.fees.abs() + trade.funding.abs() + trade.slippage_cost.abs())
        .to_f64()
        .unwrap_or(0.0);
    (total_cost / initial_risk_usdt).clamp(0.0, 1.5)
}

/// Counterfactual Intelligence Engine (PRD Doc 04 Sec 7.2):
/// Replays post-entry candles against 5 predefined non-hindsight alternative exit policies
/// to calibrate partial exit / trailing thresholds objectively.
pub fn evaluate_counterfactual(
    trade: &TradeRecord,
    hard_sl: Decimal,
    tp_plan: &TpPlan,
    subsequent_candles: &[Candle],
    fee_r_cost: f64,
) -> CounterfactualEvaluation {
    let actual_net_r = trade.r_multiple.to_f64().unwrap_or(0.0);
    let risk_unit = (trade.entry_price - hard_sl)
        .abs()
        .to_f64()
        .unwrap_or(1.0)
        .max(1e-6);
    let entry_f = trade.entry_price.to_f64().unwrap_or(1.0);
    let sl_f = hard_sl.to_f64().unwrap_or(entry_f);
    let tp1_f = tp_plan.tp1_price.to_f64().unwrap_or(entry_f);
    let tp2_f = tp_plan.tp2_price.to_f64().unwrap_or(entry_f);
    let tp3_f = tp_plan.tp3_price.to_f64().unwrap_or(entry_f);

    let sim_fixed_target = |target_px: f64| -> f64 {
        for c in subsequent_candles {
            let hi = c.high.to_f64().unwrap_or(entry_f);
            let lo = c.low.to_f64().unwrap_or(entry_f);
            match trade.side {
                Side::Long => {
                    if lo <= sl_f {
                        return -1.0 - fee_r_cost;
                    }
                    if hi >= target_px {
                        return ((target_px - entry_f) / risk_unit) - fee_r_cost;
                    }
                }
                Side::Short => {
                    if hi >= sl_f {
                        return -1.0 - fee_r_cost;
                    }
                    if lo <= target_px {
                        return ((entry_f - target_px) / risk_unit) - fee_r_cost;
                    }
                }
            }
        }
        let end_px = subsequent_candles
            .last()
            .and_then(|c| c.close.to_f64())
            .unwrap_or(entry_f);
        let dir = if trade.side == Side::Long { 1.0 } else { -1.0 };
        ((end_px - entry_f) * dir / risk_unit) - fee_r_cost
    };

    // Conservative intrabar trailing simulation:
    // Check stop computed from PRIOR bars' extreme BEFORE updating `best_favorable` with this bar's high/low
    // (eliminates optimistic intrabar look-ahead), and mark-to-market at end close if stop never hit.
    let sim_trailing = || -> f64 {
        let mut best_favorable = entry_f;
        let trail_dist = risk_unit * 0.9;
        for c in subsequent_candles {
            let hi = c.high.to_f64().unwrap_or(entry_f);
            let lo = c.low.to_f64().unwrap_or(entry_f);
            match trade.side {
                Side::Long => {
                    let stop = sl_f.max(best_favorable - trail_dist);
                    if lo <= stop {
                        return ((stop - entry_f) / risk_unit) - fee_r_cost;
                    }
                    if hi > best_favorable {
                        best_favorable = hi;
                    }
                }
                Side::Short => {
                    let stop = sl_f.min(best_favorable + trail_dist);
                    if hi >= stop {
                        return ((entry_f - stop) / risk_unit) - fee_r_cost;
                    }
                    if lo < best_favorable {
                        best_favorable = lo;
                    }
                }
            }
        }
        let end_px = subsequent_candles
            .last()
            .and_then(|c| c.close.to_f64())
            .unwrap_or(entry_f);
        let dir = if trade.side == Side::Long { 1.0 } else { -1.0 };
        ((end_px - entry_f) * dir / risk_unit) - fee_r_cost
    };

    let tp1_full_r = sim_fixed_target(tp1_f);
    let tp2_full_r = sim_fixed_target(tp2_f);
    let hold_tp3_r = sim_fixed_target(tp3_f);
    let trailing_only_r = sim_trailing();
    let no_trade_r = 0.0;

    let candidates = [
        ("actual_exit", actual_net_r),
        ("full_close_tp1", tp1_full_r),
        ("full_close_tp2", tp2_full_r),
        ("adaptive_trailing_only", trailing_only_r),
        ("hold_to_tp3", hold_tp3_r),
        ("no_trade", no_trade_r),
    ];
    let (best_name, best_val) = candidates
        .iter()
        .copied()
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap_or(("actual_exit", actual_net_r));

    CounterfactualEvaluation {
        cf_id: Uuid::new_v4(),
        trade_id: trade.trade_id,
        symbol: trade.symbol.clone(),
        actual_net_r,
        tp1_full_r,
        tp2_full_r,
        trailing_only_r,
        hold_tp3_r,
        no_trade_r,
        best_alternative: best_name.to_string(),
        regret_r: (best_val - actual_net_r).max(0.0),
        created_at: Utc::now(),
    }
}
