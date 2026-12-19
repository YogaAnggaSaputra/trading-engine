use domain::{Candle, OrderBookSnapshot, OrderSide};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EstimatedLiquidationZone {
    pub price_level: Decimal,
    pub side_liquidated: String, // "longs" | "shorts"
    pub leverage_tier: String,   // "10x" | "25x" | "50x"
    pub relative_intensity: f64, // 0..100
    pub is_estimate: bool,       // Always true per PRD Doc 01 Sec 8
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VolumeProfileSummary {
    pub poc: Decimal,
    pub val: Decimal,
    pub vah: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LiquidityAnalysis {
    pub spread_bps: f64,
    pub spread_widened: bool,
    pub bid_depth_usdt_top10: f64,
    pub ask_depth_usdt_top10: f64,
    pub depth_imbalance: f64, // [-1, +1]
    /// Worst-case estimated slippage across both Buy (ask) and Sell (bid) sides for $10k notional.
    pub estimated_slippage_bps_10k: f64,
    #[serde(default)]
    pub estimated_buy_slippage_bps_10k: f64,
    #[serde(default)]
    pub estimated_sell_slippage_bps_10k: f64,
    /// Account-notional-aware slippage estimate (e.g. $50 for Nano vs $10k for Institutional).
    #[serde(default)]
    pub target_notional_usdt: f64,
    #[serde(default)]
    pub estimated_slippage_bps_target: f64,
    pub volume_profile: VolumeProfileSummary,
    pub estimated_liquidation_zones: Vec<EstimatedLiquidationZone>,
    pub liquidity_sweep_detected: bool,
    pub liquidity_trap_warning: bool,
}

impl LiquidityAnalysis {
    /// Returns account-notional-aware slippage when populated, falling back to `$10k` slippage.
    pub fn effective_slippage_bps(&self) -> f64 {
        if self.target_notional_usdt > 0.0 {
            self.estimated_slippage_bps_target
        } else {
            self.estimated_slippage_bps_10k
        }
    }
}

pub fn analyze_liquidity(
    candles: &[Candle],
    book: Option<&OrderBookSnapshot>,
    max_normal_spread_bps: f64,
) -> LiquidityAnalysis {
    analyze_liquidity_for_notional(candles, book, max_normal_spread_bps, 10_000.0)
}

/// Liquidity analysis parameterized by the account's actual order notional (clamped to [$50, $10,000])
/// so Nano/Micro accounts ($15-$50 orders) are NOT unfairly rejected for $10k institutional book impact.
pub fn analyze_liquidity_for_notional(
    candles: &[Candle],
    book: Option<&OrderBookSnapshot>,
    max_normal_spread_bps: f64,
    target_notional_usdt: f64,
) -> LiquidityAnalysis {
    let eff_notional = target_notional_usdt.clamp(50.0, 10_000.0);
    let vp = compute_volume_profile(candles);
    let last_px = candles
        .last()
        .map(|c| c.close)
        .unwrap_or(Decimal::new(100, 0));

    let (spread_bps, bid_usdt, ask_usdt, buy_slip_10k, sell_slip_10k, target_slip) = if let Some(b) = book {
        let sp = b
            .spread_bps()
            .and_then(|d| d.to_f64())
            .unwrap_or(5.0);
        let bd: f64 = b
            .bids
            .iter()
            .take(10)
            .map(|l| (l.price * l.quantity).to_f64().unwrap_or(0.0))
            .sum();
        let ad: f64 = b
            .asks
            .iter()
            .take(10)
            .map(|l| (l.price * l.quantity).to_f64().unwrap_or(0.0))
            .sum();
        let buy_slip = estimate_slippage_bps(b, OrderSide::Buy, 10_000.0);
        let sell_slip = estimate_slippage_bps(b, OrderSide::Sell, 10_000.0);
        let t_buy = estimate_slippage_bps(b, OrderSide::Buy, eff_notional);
        let t_sell = estimate_slippage_bps(b, OrderSide::Sell, eff_notional);
        (sp, bd, ad, buy_slip, sell_slip, t_buy.max(t_sell))
    } else {
        (5.0, 250_000.0, 250_000.0, 3.0, 3.0, 2.0)
    };
    let slip_10k = buy_slip_10k.max(sell_slip_10k);

    let depth_imbalance = if bid_usdt + ask_usdt > 1e-6 {
        ((bid_usdt - ask_usdt) / (bid_usdt + ask_usdt)).clamp(-1.0, 1.0)
    } else {
        0.0
    };

    let spread_widened = spread_bps > max_normal_spread_bps;

    // Detect liquidity sweep strictly on closed candles (avoid unclosed WS intrabar fake-outs)
    let closed_candles = if candles.len() >= 11 && !candles.last().unwrap().is_closed {
        &candles[..candles.len() - 1]
    } else {
        candles
    };
    let liquidity_sweep_detected = if closed_candles.len() >= 10 {
        let last = closed_candles.last().unwrap();
        let prev = &closed_candles[closed_candles.len() - 10..closed_candles.len() - 1];
        let max_h = prev.iter().map(|c| c.high).max().unwrap_or(last.high);
        let min_l = prev.iter().map(|c| c.low).min().unwrap_or(last.low);
        (last.high > max_h && last.close < max_h) || (last.low < min_l && last.close > min_l)
    } else {
        false
    };

    // For small accounts ($50-$250 target notional), require at least $10k top-10 depth on each side;
    // for larger accounts, enforce the institutional $25k minimum depth floor.
    let min_side_depth = if eff_notional <= 250.0 { 10_000.0 } else { 25_000.0 };
    let liquidity_trap_warning = spread_widened || (bid_usdt.min(ask_usdt) < min_side_depth);

    // Estimated Liquidation Heatmap Zones (explicitly tagged as estimates per PRD Doc 01 Sec 8!)
    let mut zones = Vec::new();
    for (lev_label, pct_dist, intensity) in [
        ("50x", 0.019, 65.0),
        ("25x", 0.038, 82.0),
        ("10x", 0.095, 92.0),
    ] {
        let up = last_px * Decimal::from_f64(1.0 + pct_dist).unwrap_or(Decimal::ONE);
        let down = last_px * Decimal::from_f64(1.0 - pct_dist).unwrap_or(Decimal::ONE);
        zones.push(EstimatedLiquidationZone {
            price_level: up.round_dp(8),
            side_liquidated: "shorts".into(),
            leverage_tier: lev_label.into(),
            relative_intensity: intensity,
            is_estimate: true,
        });
        zones.push(EstimatedLiquidationZone {
            price_level: down.round_dp(8),
            side_liquidated: "longs".into(),
            leverage_tier: lev_label.into(),
            relative_intensity: intensity,
            is_estimate: true,
        });
    }

    LiquidityAnalysis {
        spread_bps,
        spread_widened,
        bid_depth_usdt_top10: bid_usdt,
        ask_depth_usdt_top10: ask_usdt,
        depth_imbalance,
        estimated_slippage_bps_10k: slip_10k,
        estimated_buy_slippage_bps_10k: buy_slip_10k,
        estimated_sell_slippage_bps_10k: sell_slip_10k,
        target_notional_usdt: eff_notional,
        estimated_slippage_bps_target: target_slip,
        volume_profile: vp,
        estimated_liquidation_zones: zones,
        liquidity_sweep_detected,
        liquidity_trap_warning,
    }
}

pub fn compute_volume_profile(candles: &[Candle]) -> VolumeProfileSummary {
    if candles.is_empty() {
        return VolumeProfileSummary {
            poc: Decimal::ZERO,
            val: Decimal::ZERO,
            vah: Decimal::ZERO,
        };
    }
    let min_l = candles
        .iter()
        .map(|c| c.low.to_f64().unwrap_or(0.0))
        .fold(f64::INFINITY, f64::min);
    let max_h = candles
        .iter()
        .map(|c| c.high.to_f64().unwrap_or(0.0))
        .fold(f64::NEG_INFINITY, f64::max);
    let bins = 24usize;
    let range = (max_h - min_l).max(1e-6);
    let step = range / (bins as f64);
    let mut vol_bins = vec![0.0_f64; bins];

    for c in candles {
        let typical = (c.high + c.low + c.close).to_f64().unwrap_or(0.0) / 3.0;
        let idx = (((typical - min_l) / step).floor() as usize).min(bins - 1);
        vol_bins[idx] += c.volume.to_f64().unwrap_or(0.0);
    }

    let (poc_idx, _) = vol_bins
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap_or((bins / 2, &0.0));

    let total_vol: f64 = vol_bins.iter().sum();
    let target_va = total_vol * 0.70;
    let mut lo = poc_idx;
    let mut hi = poc_idx;
    let mut acc = vol_bins[poc_idx];
    while acc < target_va && (lo > 0 || hi + 1 < bins) {
        let left_v = if lo > 0 { vol_bins[lo - 1] } else { -1.0 };
        let right_v = if hi + 1 < bins { vol_bins[hi + 1] } else { -1.0 };
        if right_v >= left_v && hi + 1 < bins {
            hi += 1;
            acc += vol_bins[hi];
        } else if lo > 0 {
            lo -= 1;
            acc += vol_bins[lo];
        } else {
            break;
        }
    }

    let bin_mid = |i: usize| {
        Decimal::from_f64(min_l + (i as f64 + 0.5) * step)
            .unwrap_or(Decimal::ZERO)
            .round_dp(8)
    };
    VolumeProfileSummary {
        poc: bin_mid(poc_idx),
        val: bin_mid(lo),
        vah: bin_mid(hi),
    }
}

pub fn estimate_slippage_bps(book: &OrderBookSnapshot, side: OrderSide, target_notional_usdt: f64) -> f64 {
    let mid = match book.mid_price().and_then(|d| d.to_f64()) {
        Some(m) if m > 0.0 => m,
        _ => return 10.0,
    };
    let levels = match side {
        OrderSide::Buy => &book.asks,
        OrderSide::Sell => &book.bids,
    };
    let mut rem = target_notional_usdt.max(1.0);
    let mut weighted_px = 0.0;
    let mut filled_notional = 0.0;
    for lvl in levels {
        let px = lvl.price.to_f64().unwrap_or(mid);
        let qty = lvl.quantity.to_f64().unwrap_or(0.0);
        let lvl_notional = px * qty;
        let take = rem.min(lvl_notional);
        weighted_px += take * px;
        filled_notional += take;
        rem -= take;
        if rem <= 1e-6 {
            break;
        }
    }
    if filled_notional <= 1e-6 {
        return 50.0;
    }
    let avg_exec = weighted_px / filled_notional;
    let penalty = if rem > 0.0 { 25.0 } else { 0.0 };
    (((avg_exec - mid).abs() / mid) * 10_000.0 + penalty).min(500.0)
}
