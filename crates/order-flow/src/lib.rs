use domain::{OrderBookSnapshot, OrderSide, TickTrade};
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Microstructure & Order Flow analytics (PRD Doc 03 Sec 1 & 2).
/// Note: Smart Money Proxy & Manipulation Anomaly are explicitly statistical hypotheses,
/// never claims of knowing actor intent.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OrderFlowAnalysis {
    pub cvd: f64,
    pub buy_volume: f64,
    pub sell_volume: f64,
    pub aggression_imbalance: f64, // [-1, +1]
    pub ofi: f64,                  // Order Flow Imbalance [-1, +1]
    pub microprice: f64,
    pub absorption_detected: bool,
    pub smart_money_proxy_score: f64, // [-1, +1] statistical estimate of large-ticket flow
    pub whale_trade_count: usize,
    pub anomaly_hypothesis_flag: bool,
    pub anomaly_note: Option<String>,
}

pub fn analyze_order_flow(
    trades: &[TickTrade],
    book: Option<&OrderBookSnapshot>,
    whale_notional_threshold_usdt: f64,
) -> OrderFlowAnalysis {
    let mut buy_vol = 0.0;
    let mut sell_vol = 0.0;
    let mut whale_buy = 0.0;
    let mut whale_sell = 0.0;
    let mut whale_count = 0usize;

    for t in trades {
        let q = t.quantity.to_f64().unwrap_or(0.0);
        let px = t.price.to_f64().unwrap_or(0.0);
        let notional = q * px;
        match t.aggressor_side() {
            OrderSide::Buy => {
                buy_vol += q;
                if notional >= whale_notional_threshold_usdt {
                    whale_buy += notional;
                    whale_count += 1;
                }
            }
            OrderSide::Sell => {
                sell_vol += q;
                if notional >= whale_notional_threshold_usdt {
                    whale_sell += notional;
                    whale_count += 1;
                }
            }
        }
    }

    let cvd = buy_vol - sell_vol;
    let total_vol = (buy_vol + sell_vol).max(1e-9);
    let aggression_imbalance = (cvd / total_vol).clamp(-1.0, 1.0);

    let whale_total = whale_buy + whale_sell;
    let smart_money_proxy_score = if whale_total > 0.0 {
        ((whale_buy - whale_sell) / whale_total).clamp(-1.0, 1.0)
    } else {
        0.0
    };

    let (ofi, microprice, top_imbalance) = if let Some(b) = book {
        let bid_top = b.best_bid();
        let ask_top = b.best_ask();
        let bid_depth: f64 = b
            .bids
            .iter()
            .take(5)
            .map(|l| l.quantity.to_f64().unwrap_or(0.0))
            .sum();
        let ask_depth: f64 = b
            .asks
            .iter()
            .take(5)
            .map(|l| l.quantity.to_f64().unwrap_or(0.0))
            .sum();
        let ofi_val = if bid_depth + ask_depth > 1e-9 {
            ((bid_depth - ask_depth) / (bid_depth + ask_depth)).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let mp = match (bid_top, ask_top) {
            (Some(bid), Some(ask)) => {
                let bp = bid.price.to_f64().unwrap_or(0.0);
                let bq = bid.quantity.to_f64().unwrap_or(0.0);
                let ap = ask.price.to_f64().unwrap_or(0.0);
                let aq = ask.quantity.to_f64().unwrap_or(0.0);
                if bq + aq > 1e-9 {
                    (bp * aq + ap * bq) / (bq + aq)
                } else {
                    (bp + ap) / 2.0
                }
            }
            _ => 0.0,
        };
        (ofi_val, mp, ofi_val.abs())
    } else {
        (0.0, 0.0, 0.0)
    };

    // Volume absorption: strong aggressive imbalance with minimal price displacement
    let price_change_pct = if trades.len() >= 2 {
        let p0 = trades.first().unwrap().price.to_f64().unwrap_or(1.0).max(1e-9);
        let p1 = trades.last().unwrap().price.to_f64().unwrap_or(p0);
        ((p1 - p0) / p0).abs()
    } else {
        0.0
    };
    let absorption_detected = aggression_imbalance.abs() > 0.45 && price_change_pct < 0.0005;

    // Statistical anomaly hypothesis (e.g., extreme book wall diverging sharply from executed flow)
    let (anomaly_flag, anomaly_note) = if top_imbalance > 0.85 && (ofi * aggression_imbalance) < -0.35 {
        (
            true,
            Some("Statistical anomaly hypothesis: extreme order book imbalance opposes executed flow (possible spoofing/absorption pattern)".into()),
        )
    } else {
        (false, None)
    };

    OrderFlowAnalysis {
        cvd,
        buy_volume: buy_vol,
        sell_volume: sell_vol,
        aggression_imbalance,
        ofi,
        microprice,
        absorption_detected,
        smart_money_proxy_score,
        whale_trade_count: whale_count,
        anomaly_hypothesis_flag: anomaly_flag,
        anomaly_note,
    }
}
