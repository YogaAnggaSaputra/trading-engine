use chrono::Utc;
use domain::{DerivativesMetrics, LiquidationEvent, OrderSide, Side};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use statistics::{hawkes_liquidation_intensity, ou_half_life_bars};
use utoipa::ToSchema;

/// Contextual derivatives classification directly implementing PRD Doc 03 Sec 2 example:
/// Price Up + OI Down + Negative Funding => ShortCovering (NOT fresh bullish long buildup!).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DerivativesDriver {
    FreshLongBuildup,
    FreshShortBuildup,
    ShortCovering,
    LongLiquidationUnwind,
    Neutral,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DerivativesAnalysis {
    pub driver: DerivativesDriver,
    pub explanation: String,
    pub oi_delta_pct: f64,
    pub funding_rate_bps: f64,
    pub annualized_funding_pct: f64,
    pub extreme_funding_flag: bool,
    pub crowding_side: Option<Side>,
    pub short_squeeze_score: f64, // 0..100
    pub long_squeeze_score: f64,  // 0..100
    pub basis_bps: f64,
    pub recent_liq_buy_usdt: f64,
    pub recent_liq_sell_usdt: f64,
    /// 1D Self-Exciting Hawkes Process intensity of BUY liquidations (shorts liquidated -> short squeeze cascade).
    #[serde(default)]
    pub hawkes_buy_liq_intensity: f64,
    /// 1D Self-Exciting Hawkes Process intensity of SELL liquidations (longs liquidated -> long dump cascade).
    #[serde(default)]
    pub hawkes_sell_liq_intensity: f64,
    /// True when Hawkes self-exciting liquidation cascade is firing rapidly in seconds.
    #[serde(default)]
    pub liquidation_cascade_active: bool,
    /// Ornstein-Uhlenbeck AR(1) mean-reversion half-life of perpetual futures basis (in snapshots).
    #[serde(default)]
    pub basis_ou_half_life: Option<f64>,
    /// Ornstein-Uhlenbeck AR(1) mean-reversion half-life of funding rate (in snapshots).
    #[serde(default)]
    pub funding_ou_half_life: Option<f64>,
}

pub fn analyze_derivatives(
    price_change_pct: f64,
    metrics: &DerivativesMetrics,
    liquidations: &[LiquidationEvent],
) -> DerivativesAnalysis {
    analyze_derivatives_with_history(price_change_pct, metrics, &[], liquidations)
}

/// Contextual derivatives intelligence enriched with 1D Hawkes Process liquidation cascade detection
/// and Ornstein-Uhlenbeck (OU) mean-reversion half-life on perpetual basis & funding history.
pub fn analyze_derivatives_with_history(
    price_change_pct: f64,
    metrics: &DerivativesMetrics,
    history: &[DerivativesMetrics],
    liquidations: &[LiquidationEvent],
) -> DerivativesAnalysis {
    let funding_f64 = metrics.funding_rate.to_f64().unwrap_or(0.0);
    let funding_bps = funding_f64 * 10_000.0;
    let annualized_funding_pct = funding_f64 * 3.0 * 365.0 * 100.0;
    let oi_delta = metrics.open_interest_delta_pct;

    let mut liq_buy = 0.0;
    let mut liq_sell = 0.0;
    let mut hawkes_events = Vec::with_capacity(liquidations.len());
    let now_secs = Utc::now().timestamp_millis() as f64 / 1000.0;
    for l in liquidations {
        let n = l.notional_usdt.to_f64().unwrap_or(0.0);
        let ts = l.timestamp.timestamp_millis() as f64 / 1000.0;
        match l.side {
            OrderSide::Buy => {
                liq_buy += n; // shorts forced to buy back
                hawkes_events.push((ts, n, true));
            }
            OrderSide::Sell => {
                liq_sell += n; // longs forced to sell
                hawkes_events.push((ts, n, false));
            }
        }
    }
    // 1D Hawkes Process: mu = 0.05/s, alpha = 0.65, beta = 1/30s (30-second self-exciting cascade decay)
    let hawkes = hawkes_liquidation_intensity(&hawkes_events, now_secs, 0.05, 0.65, 1.0 / 30.0);

    // Ornstein-Uhlenbeck (OU) mean-reversion half-life on perpetual basis & funding rate history
    // Shift series positive (+1000 bps) before log-price AR(1) OLS so signed basis/funding works seamlessly
    let basis_shifted: Vec<f64> = history.iter().map(|h| (h.basis_bps + 1000.0).max(1.0)).collect();
    let funding_shifted: Vec<f64> = history
        .iter()
        .map(|h| (h.funding_rate.to_f64().unwrap_or(0.0) * 10_000.0 + 1000.0).max(1.0))
        .collect();
    let basis_ou_hl = ou_half_life_bars(&basis_shifted);
    let funding_ou_hl = ou_half_life_bars(&funding_shifted);

    let (driver, explanation) = if price_change_pct > 0.3 && oi_delta < -1.5 && funding_f64 < 0.0 {
        (
            DerivativesDriver::ShortCovering,
            format!(
                "Price +{:.2}% while OI {:.2}% and funding {:.4}% indicates short covering rather than fresh long inflow; await spot/volume confirmation.",
                price_change_pct, oi_delta, funding_f64 * 100.0
            ),
        )
    } else if price_change_pct > 0.3 && oi_delta > 1.0 {
        (
            DerivativesDriver::FreshLongBuildup,
            format!(
                "Price +{:.2}% accompanied by rising OI (+{:.2}%) supports fresh long participation.",
                price_change_pct, oi_delta
            ),
        )
    } else if price_change_pct < -0.3 && oi_delta > 1.0 {
        (
            DerivativesDriver::FreshShortBuildup,
            format!(
                "Price {:.2}% with rising OI (+{:.2}%) indicates fresh aggressive short buildup.",
                price_change_pct, oi_delta
            ),
        )
    } else if price_change_pct < -0.3 && oi_delta < -1.5 {
        (
            DerivativesDriver::LongLiquidationUnwind,
            format!(
                "Price {:.2}% with falling OI ({:.2}%) indicates long unwinding/liquidation.",
                price_change_pct, oi_delta
            ),
        )
    } else {
        (
            DerivativesDriver::Neutral,
            "Balanced derivatives positioning with no extreme OI/funding divergence.".into(),
        )
    };

    // Extreme funding threshold (> 0.08% per 8h = 8 bps per 8h, ~87% APR)
    let extreme_funding_flag = funding_bps.abs() >= 8.0;

    let crowding_side = if funding_bps >= 5.0 || metrics.long_short_ratio >= 1.65 {
        Some(Side::Long)
    } else if funding_bps <= -5.0 || metrics.long_short_ratio <= 0.65 {
        Some(Side::Short)
    } else {
        None
    };

    // Short squeeze potential: negative crowded funding + rising price/OI + short liquidations + Hawkes cascade
    let short_squeeze_score = {
        let mut s = 0.0;
        if funding_bps < -2.0 {
            s += ((-funding_bps) * 8.0).min(45.0);
        }
        if price_change_pct > 0.5 {
            s += (price_change_pct * 10.0).min(25.0);
        }
        if liq_buy > 50_000.0 {
            s += 20.0;
        }
        if hawkes.buy_liq_intensity >= 2.0 {
            s += (hawkes.buy_liq_intensity * 8.0).min(25.0);
        }
        if metrics.long_short_ratio < 0.85 {
            s += 10.0;
        }
        s.clamp(0.0, 100.0)
    };

    let long_squeeze_score = {
        let mut s = 0.0;
        if funding_bps > 2.0 {
            s += (funding_bps * 8.0).min(45.0);
        }
        if price_change_pct < -0.5 {
            s += ((-price_change_pct) * 10.0).min(25.0);
        }
        if liq_sell > 50_000.0 {
            s += 20.0;
        }
        if hawkes.sell_liq_intensity >= 2.0 {
            s += (hawkes.sell_liq_intensity * 8.0).min(25.0);
        }
        if metrics.long_short_ratio > 1.35 {
            s += 10.0;
        }
        s.clamp(0.0, 100.0)
    };

    DerivativesAnalysis {
        driver,
        explanation,
        oi_delta_pct: oi_delta,
        funding_rate_bps: funding_bps,
        annualized_funding_pct,
        extreme_funding_flag,
        crowding_side,
        short_squeeze_score,
        long_squeeze_score,
        basis_bps: metrics.basis_bps,
        recent_liq_buy_usdt: liq_buy,
        recent_liq_sell_usdt: liq_sell,
        hawkes_buy_liq_intensity: hawkes.buy_liq_intensity,
        hawkes_sell_liq_intensity: hawkes.sell_liq_intensity,
        liquidation_cascade_active: hawkes.cascade_active,
        basis_ou_half_life: basis_ou_hl,
        funding_ou_half_life: funding_ou_hl,
    }
}

/// Estimates net funding payment (positive = cost paid, negative = rebate earned) over expected hold hours.
pub fn estimate_funding_cost_usdt(
    notional_usdt: Decimal,
    side: Side,
    funding_rate: Decimal,
    expected_hold_hours: f64,
) -> Decimal {
    let intervals = Decimal::from((expected_hold_hours / 8.0).ceil().max(1.0) as i64);
    let signed_rate = match side {
        Side::Long => funding_rate,
        Side::Short => -funding_rate,
    };
    notional_usdt * signed_rate * intervals
}
