use domain::{Candle, Side, Timeframe};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StructureBias {
    Bullish,
    Bearish,
    #[default]
    Neutral,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StructureAnalysis {
    pub bias: StructureBias,
    pub nearest_support: Decimal,
    pub nearest_resistance: Decimal,
    pub bos_bullish: bool,
    pub bos_bearish: bool,
    pub choch_bullish: bool,
    pub choch_bearish: bool,
    pub bull_trap_detected: bool,
    pub bear_trap_detected: bool,
    pub breakout_validated: bool,
    pub momentum_score: f64,      // 0..100
    pub momentum_exhaustion: f64, // 0..100
    pub mtf_aligned_long: bool,
    pub mtf_aligned_short: bool,
    /// Intermediate 15m timeframe bias locally aggregated from 5m candles (0 extra API calls).
    #[serde(default)]
    pub mtf_15m_bias: StructureBias,
    /// Higher timeframe (1H) EMA-slope + swing structure bias.
    #[serde(default)]
    pub htf_1h_bias: StructureBias,
    /// Confirmed 2-left/2-right fractal swing low (ideal structural SL anchor for Longs).
    #[serde(default)]
    pub nearest_fractal_swing_low: Option<Decimal>,
    /// Confirmed 2-left/2-right fractal swing high (ideal structural SL anchor for Shorts).
    #[serde(default)]
    pub nearest_fractal_swing_high: Option<Decimal>,
    /// Candidate Buy-Side Liquidity (BSL) equal-highs cluster level.
    #[serde(default)]
    pub equal_highs_level: Option<Decimal>,
    /// Candidate Sell-Side Liquidity (SSL) equal-lows cluster level.
    #[serde(default)]
    pub equal_lows_level: Option<Decimal>,
    /// Closed-candle Sell-Side Liquidity sweep & reclaim (bullish stop-hunt reversal).
    #[serde(default)]
    pub ssl_sweep_reclaim: bool,
    /// Closed-candle Buy-Side Liquidity sweep & reclaim (bearish stop-hunt reversal).
    #[serde(default)]
    pub bsl_sweep_reclaim: bool,
    /// Extreme tip of the most recent sweep wick (tight invalidation anchor).
    #[serde(default)]
    pub sweep_wick_extreme: Option<Decimal>,
    /// Active unfilled 3-candle Bullish Fair Value Gap `(low, high)` within last 18 bars.
    #[serde(default)]
    pub active_bullish_fvg: Option<(Decimal, Decimal)>,
    /// Active unfilled 3-candle Bearish Fair Value Gap `(low, high)` within last 18 bars.
    #[serde(default)]
    pub active_bearish_fvg: Option<(Decimal, Decimal)>,
    /// True when the latest closed candle tapped into an active bullish FVG and held its lower boundary.
    #[serde(default)]
    pub price_in_bullish_fvg: bool,
    /// True when the latest closed candle tapped into an active bearish FVG and held its upper boundary.
    #[serde(default)]
    pub price_in_bearish_fvg: bool,
    /// 14-period Wilder RSI on closed 5m candles.
    #[serde(default = "default_rsi")]
    pub rsi_14: f64,
    /// Objective confirmed-pivot bullish regular RSI divergence (Price LL + RSI HL).
    #[serde(default)]
    pub bullish_regular_divergence: bool,
    /// Objective confirmed-pivot bearish regular RSI divergence (Price HH + RSI LH).
    #[serde(default)]
    pub bearish_regular_divergence: bool,
    /// Objective confirmed-pivot bullish hidden RSI divergence (Price HL + RSI LL).
    #[serde(default)]
    pub bullish_hidden_divergence: bool,
    /// Objective confirmed-pivot bearish hidden RSI divergence (Price LH + RSI HH).
    #[serde(default)]
    pub bearish_hidden_divergence: bool,
    /// Closed-candle bullish breakout within last 1..=3 bars followed by a retest holding above broken swing high.
    #[serde(default)]
    pub recent_breakout_retest_long: bool,
    /// Closed-candle bearish breakdown within last 1..=3 bars followed by a retest holding below broken swing low.
    #[serde(default)]
    pub recent_breakout_retest_short: bool,
    /// Direction of the latest closed 5m candle (`close > open`).
    #[serde(default)]
    pub last_candle_bullish: bool,
    /// Body-to-range ratio `[0, 1]` of the latest closed 5m candle (conviction vs indecision wick).
    #[serde(default)]
    pub last_candle_body_ratio: f64,
    /// Count of trailing counter-trend/pullback bars (0..=5) immediately preceding the latest closed bar.
    #[serde(default)]
    pub pullback_bars_against_trend: u8,
}

fn default_rsi() -> f64 {
    50.0
}

/// Locally aggregates 3 consecutive 5m candles into synthetic 15m candles (zero extra API weight).
pub fn aggregate_5m_to_15m(m5: &[Candle]) -> Vec<Candle> {
    if m5.len() < 3 {
        return Vec::new();
    }
    let groups = m5.len() / 3;
    let mut out = Vec::with_capacity(groups);
    for g in 0..groups {
        let chunk = &m5[g * 3..g * 3 + 3];
        let open = chunk[0].open;
        let close = chunk[2].close;
        let high = chunk.iter().map(|c| c.high).max().unwrap_or(open);
        let low = chunk.iter().map(|c| c.low).min().unwrap_or(open);
        let volume: Decimal = chunk.iter().map(|c| c.volume).sum();
        let quote_volume: Decimal = chunk.iter().map(|c| c.quote_volume).sum();
        let trades: u64 = chunk.iter().map(|c| c.trades).sum();
        out.push(Candle {
            symbol: chunk[0].symbol.clone(),
            timeframe: Timeframe::M15,
            open_time: chunk[0].open_time,
            close_time: chunk[2].close_time,
            open,
            high,
            low,
            close,
            volume,
            quote_volume,
            trades,
            is_closed: chunk[2].is_closed,
        });
    }
    out
}

fn compute_ema(values: &[f64], period: usize) -> Vec<f64> {
    if values.is_empty() {
        return Vec::new();
    }
    let alpha = 2.0 / (period as f64 + 1.0);
    let mut out = Vec::with_capacity(values.len());
    let mut ema = values[0];
    out.push(ema);
    for &v in &values[1..] {
        ema = alpha * v + (1.0 - alpha) * ema;
        out.push(ema);
    }
    out
}

fn compute_rsi_series(closes: &[f64], period: usize) -> Vec<f64> {
    let n = closes.len();
    if n == 0 {
        return Vec::new();
    }
    let mut out = vec![50.0; n];
    if n <= period {
        return out;
    }
    let mut gain_sum = 0.0;
    let mut loss_sum = 0.0;
    for i in 1..=period {
        let diff = closes[i] - closes[i - 1];
        if diff > 0.0 {
            gain_sum += diff;
        } else {
            loss_sum += -diff;
        }
    }
    let mut avg_gain = gain_sum / period as f64;
    let mut avg_loss = loss_sum / period as f64;
    let rsi_from = |ag: f64, al: f64| -> f64 {
        if al <= 1e-12 {
            if ag <= 1e-12 {
                50.0
            } else {
                100.0
            }
        } else {
            100.0 - (100.0 / (1.0 + ag / al))
        }
    };
    out[period] = rsi_from(avg_gain, avg_loss);
    let p_f = period as f64;
    for i in (period + 1)..n {
        let diff = closes[i] - closes[i - 1];
        let g = diff.max(0.0);
        let l = (-diff).max(0.0);
        avg_gain = (avg_gain * (p_f - 1.0) + g) / p_f;
        avg_loss = (avg_loss * (p_f - 1.0) + l) / p_f;
        out[i] = rsi_from(avg_gain, avg_loss);
    }
    out
}

fn compute_simple_atr_f64(candles: &[Candle], period: usize) -> f64 {
    if candles.len() < 2 {
        return candles
            .last()
            .map(|c| (c.high - c.low).abs().to_f64().unwrap_or(0.0))
            .unwrap_or(0.0);
    }
    let start = candles.len().saturating_sub(period + 1);
    let slice = &candles[start..];
    let mut sum = 0.0;
    let mut cnt = 0usize;
    for w in slice.windows(2) {
        let hi = w[1].high.to_f64().unwrap_or(0.0);
        let lo = w[1].low.to_f64().unwrap_or(0.0);
        let prev_c = w[0].close.to_f64().unwrap_or(lo);
        let tr = (hi - lo).max((hi - prev_c).abs()).max((lo - prev_c).abs());
        sum += tr;
        cnt += 1;
    }
    if cnt > 0 {
        sum / cnt as f64
    } else {
        0.0
    }
}

/// Evaluates higher-timeframe trend bias using EMA-8 vs EMA-21 slope AND swing structure.
fn evaluate_tf_bias(candles: &[Candle]) -> StructureBias {
    let closed = if candles.len() >= 8 && !candles.last().unwrap().is_closed {
        &candles[..candles.len() - 1]
    } else {
        candles
    };
    if closed.len() < 6 {
        return StructureBias::Neutral;
    }
    let closes: Vec<f64> = closed
        .iter()
        .map(|c| c.close.to_f64().unwrap_or(0.0))
        .collect();
    let ema_fast = compute_ema(&closes, 8);
    let ema_slow = compute_ema(&closes, 21);
    let last_idx = closes.len() - 1;
    let prev_idx = last_idx.saturating_sub(3);
    let last_close = closes[last_idx];
    let f_now = ema_fast[last_idx];
    let f_prev = ema_fast[prev_idx];
    let s_now = ema_slow[last_idx];

    let slope_pct = if f_prev > 1e-12 {
        (f_now - f_prev) / f_prev
    } else {
        0.0
    };

    if f_now > s_now && last_close >= s_now && slope_pct > 0.0008 {
        StructureBias::Bullish
    } else if f_now < s_now && last_close <= s_now && slope_pct < -0.0008 {
        StructureBias::Bearish
    } else {
        // Fallback directional displacement over trailing 6 bars (+/-0.25%)
        let p0 = closes[closes.len().saturating_sub(6)];
        if p0 > 1e-12 && last_close > p0 * 1.0025 {
            StructureBias::Bullish
        } else if p0 > 1e-12 && last_close < p0 * 0.9975 {
            StructureBias::Bearish
        } else {
            StructureBias::Neutral
        }
    }
}

/// Signed directional efficiency over the last `window_bars` **closed**
/// bars: `(P_t - P_{t-w}) / sum |dP|` in [-1, 1] (Kaufman). Sign is the
/// net direction; a forming final bar never contributes. Mirrors
/// `momentum::signed_directional_efficiency` for callers that already
/// depend on market-structure.
pub fn signed_directional_efficiency(candles: &[Candle], window_bars: usize) -> Option<f64> {
    let bars = match candles.last() {
        Some(last) if !last.is_closed => &candles[..candles.len() - 1],
        _ => candles,
    };
    if window_bars == 0 || bars.len() <= window_bars {
        return None;
    }
    let w = &bars[bars.len() - 1 - window_bars..];
    let closes: Vec<f64> = w.iter().map(|c| c.close.to_f64().unwrap_or(0.0)).collect();
    let denom: f64 = closes.windows(2).map(|p| (p[1] - p[0]).abs()).sum();
    if denom <= 0.0 {
        return Some(0.0);
    }
    Some(((closes[closes.len() - 1] - closes[0]) / denom).clamp(-1.0, 1.0))
}

pub fn analyze_market_structure(ltf: &[Candle], htf: &[Candle]) -> StructureAnalysis {
    if ltf.len() < 10 {
        let px = ltf.last().map(|c| c.close).unwrap_or(Decimal::ZERO);
        return StructureAnalysis {
            bias: StructureBias::Neutral,
            nearest_support: px * Decimal::new(98, 2),
            nearest_resistance: px * Decimal::new(102, 2),
            bos_bullish: false,
            bos_bearish: false,
            choch_bullish: false,
            choch_bearish: false,
            bull_trap_detected: false,
            bear_trap_detected: false,
            breakout_validated: false,
            momentum_score: 50.0,
            momentum_exhaustion: 0.0,
            mtf_aligned_long: false,
            mtf_aligned_short: false,
            mtf_15m_bias: StructureBias::Neutral,
            htf_1h_bias: StructureBias::Neutral,
            nearest_fractal_swing_low: None,
            nearest_fractal_swing_high: None,
            equal_highs_level: None,
            equal_lows_level: None,
            ssl_sweep_reclaim: false,
            bsl_sweep_reclaim: false,
            sweep_wick_extreme: None,
            active_bullish_fvg: None,
            active_bearish_fvg: None,
            price_in_bullish_fvg: false,
            price_in_bearish_fvg: false,
            rsi_14: 50.0,
            bullish_regular_divergence: false,
            bearish_regular_divergence: false,
            bullish_hidden_divergence: false,
            bearish_hidden_divergence: false,
            recent_breakout_retest_long: false,
            recent_breakout_retest_short: false,
            last_candle_bullish: false,
            last_candle_body_ratio: 0.0,
            pullback_bars_against_trend: 0,
        };
    }

    // Closed-candle discipline (market-structure-shift & breakout-trading skills):
    // Ignore trailing unclosed forming candle from live WS streams when confirming BOS/CHoCH/traps/FVGs/pivots.
    let closed_ltf = if ltf.len() >= 11 && !ltf.last().unwrap().is_closed {
        &ltf[..ltf.len() - 1]
    } else {
        ltf
    };
    let last = closed_ltf.last().unwrap();
    let prev_window = &closed_ltf[closed_ltf.len().saturating_sub(21)..closed_ltf.len() - 1];
    let swing_high = prev_window
        .iter()
        .map(|c| c.high)
        .max()
        .unwrap_or(last.high);
    let swing_low = prev_window
        .iter()
        .map(|c| c.low)
        .min()
        .unwrap_or(last.low);

    let atr_f = compute_simple_atr_f64(closed_ltf, 14)
        .max(last.close.to_f64().unwrap_or(1.0) * 0.002);
    let atr_dec = Decimal::from_f64(atr_f).unwrap_or(Decimal::ZERO);

    // Mid-segment trend check for HH/HL vs LH/LL
    let half = prev_window.len() / 2;
    let first_high = prev_window[..half]
        .iter()
        .map(|c| c.high)
        .max()
        .unwrap_or(swing_high);
    let second_high = prev_window[half..]
        .iter()
        .map(|c| c.high)
        .max()
        .unwrap_or(swing_high);
    let first_low = prev_window[..half]
        .iter()
        .map(|c| c.low)
        .min()
        .unwrap_or(swing_low);
    let second_low = prev_window[half..]
        .iter()
        .map(|c| c.low)
        .min()
        .unwrap_or(swing_low);

    let prev_bias = if second_high > first_high && second_low >= first_low {
        StructureBias::Bullish
    } else if second_low < first_low && second_high <= first_high {
        StructureBias::Bearish
    } else {
        StructureBias::Neutral
    };

    let bos_bullish = last.close > swing_high;
    let bos_bearish = last.close < swing_low;

    let choch_bullish = prev_bias == StructureBias::Bearish && bos_bullish;
    let choch_bearish = prev_bias == StructureBias::Bullish && bos_bearish;

    // Trap & Fake Breakout Detection: wick pierces level, close rejects back inside range
    let bull_trap_detected = last.high > swing_high && last.close < swing_high;
    let bear_trap_detected = last.low < swing_low && last.close > swing_low;

    // Breakout validation requires closed-candle body breakout + above-average volume
    let avg_vol: f64 = prev_window
        .iter()
        .map(|c| c.volume.to_f64().unwrap_or(0.0))
        .sum::<f64>()
        / (prev_window.len().max(1) as f64);
    let last_vol = last.volume.to_f64().unwrap_or(0.0);
    let breakout_validated = (bos_bullish || bos_bearish)
        && last_vol > avg_vol * 1.25
        && !bull_trap_detected
        && !bear_trap_detected;

    // Momentum strength & exhaustion. Signed, closed-bar directional
    // efficiency (previously unsigned, body-based, and included the
    // forming bar — AUDIT §3.1).
    let efficiency = signed_directional_efficiency(closed_ltf, 5)
        .unwrap_or(0.0)
        .abs()
        .clamp(0.0, 1.0);
    let momentum_score = (efficiency * 100.0).clamp(0.0, 100.0);

    // Exhaustion: large wick rejection or shrinking body after extended run
    let body = (last.close - last.open).abs().to_f64().unwrap_or(0.0);
    let total_range = (last.high - last.low).to_f64().unwrap_or(1e-9).max(1e-9);
    let last_candle_bullish = last.close > last.open;
    let last_candle_body_ratio = (body / total_range).clamp(0.0, 1.0);
    let wick_ratio = (1.0 - last_candle_body_ratio).clamp(0.0, 1.0);
    let momentum_exhaustion = if wick_ratio > 0.65 && last_vol > avg_vol * 1.3 {
        (wick_ratio * 100.0).clamp(0.0, 100.0)
    } else {
        (wick_ratio * 45.0).clamp(0.0, 100.0)
    };

    // Recent 1..=3 bar breakout + retest holding broken resistance/support (closed-bar discipline)
    let mut recent_breakout_retest_long = false;
    let mut recent_breakout_retest_short = false;
    let retest_tol = atr_dec * Decimal::new(40, 2);
    let inv_tol = atr_dec * Decimal::new(15, 2);
    if closed_ltf.len() >= 15 {
        let last_i = closed_ltf.len() - 1;
        for bars_ago in 1..=3 {
            let brk_i = last_i - bars_ago;
            if brk_i < 12 {
                continue;
            }
            let prior = &closed_ltf[brk_i - 12..brk_i];
            let prior_hi = prior
                .iter()
                .map(|c| c.high)
                .max()
                .unwrap_or(closed_ltf[brk_i].high);
            let prior_lo = prior
                .iter()
                .map(|c| c.low)
                .min()
                .unwrap_or(closed_ltf[brk_i].low);

            if !recent_breakout_retest_long
                && closed_ltf[brk_i].close > prior_hi
                && !bull_trap_detected
            {
                let held = closed_ltf[brk_i + 1..=last_i]
                    .iter()
                    .all(|c| c.close >= prior_hi - inv_tol);
                let tapped = last.low <= prior_hi + retest_tol && last.close > prior_hi;
                if held && tapped {
                    recent_breakout_retest_long = true;
                }
            }
            if !recent_breakout_retest_short
                && closed_ltf[brk_i].close < prior_lo
                && !bear_trap_detected
            {
                let held = closed_ltf[brk_i + 1..=last_i]
                    .iter()
                    .all(|c| c.close <= prior_lo + inv_tol);
                let tapped = last.high >= prior_lo - retest_tol && last.close < prior_lo;
                if held && tapped {
                    recent_breakout_retest_short = true;
                }
            }
        }
    }

    let bias = if bos_bullish || (prev_bias == StructureBias::Bullish && !choch_bearish) {
        StructureBias::Bullish
    } else if bos_bearish || (prev_bias == StructureBias::Bearish && !choch_bullish) {
        StructureBias::Bearish
    } else {
        StructureBias::Neutral
    };

    // Trailing pullback bars against primary bias immediately preceding latest closed bar (0..=5)
    let mut pullback_bars_against_trend: u8 = 0;
    if closed_ltf.len() >= 3 && bias != StructureBias::Neutral {
        let mut idx = closed_ltf.len() - 2;
        for _ in 0..5 {
            let c = &closed_ltf[idx];
            let is_pullback_bar = match bias {
                StructureBias::Bullish => c.close <= c.open,
                StructureBias::Bearish => c.close >= c.open,
                StructureBias::Neutral => false,
            };
            if is_pullback_bar {
                pullback_bars_against_trend = pullback_bars_against_trend.saturating_add(1);
                if idx == 0 {
                    break;
                }
                idx -= 1;
            } else {
                break;
            }
        }
    }

    // --- Deep Quant v3 #1: Confirmed 2-Left / 2-Right Fractal Pivots (strictly excluding right edge!) ---
    let mut pivot_highs: Vec<(usize, Decimal)> = Vec::new();
    let mut pivot_lows: Vec<(usize, Decimal)> = Vec::new();
    let scan_start = closed_ltf.len().saturating_sub(48).max(2);
    let scan_end = closed_ltf.len().saturating_sub(2);
    for i in scan_start..scan_end {
        let h = closed_ltf[i].high;
        let l = closed_ltf[i].low;
        if h >= closed_ltf[i - 1].high
            && h >= closed_ltf[i - 2].high
            && h >= closed_ltf[i + 1].high
            && h >= closed_ltf[i + 2].high
        {
            pivot_highs.push((i, h));
        }
        if l <= closed_ltf[i - 1].low
            && l <= closed_ltf[i - 2].low
            && l <= closed_ltf[i + 1].low
            && l <= closed_ltf[i + 2].low
        {
            pivot_lows.push((i, l));
        }
    }
    let nearest_fractal_swing_low = pivot_lows
        .iter()
        .rev()
        .find(|(_, lv)| *lv < last.close)
        .map(|(_, lv)| *lv)
        .or_else(|| pivot_lows.last().map(|(_, lv)| *lv));
    let nearest_fractal_swing_high = pivot_highs
        .iter()
        .rev()
        .find(|(_, hv)| *hv > last.close)
        .map(|(_, hv)| *hv)
        .or_else(|| pivot_highs.last().map(|(_, hv)| *hv));

    // --- Deep Quant v3 #2: Candidate Equal Highs / Equal Lows & Liquidity Sweep Reclaim ---
    let eq_tol = atr_dec * Decimal::new(25, 2); // 0.25 ATR equality tolerance
    let equal_highs_level = pivot_highs.windows(2).rev().find_map(|w| {
        if (w[1].1 - w[0].1).abs() <= eq_tol && w[1].0.saturating_sub(w[0].0) >= 3 {
            Some(((w[0].1 + w[1].1) / Decimal::TWO).round_dp(8))
        } else {
            None
        }
    });
    let equal_lows_level = pivot_lows.windows(2).rev().find_map(|w| {
        if (w[1].1 - w[0].1).abs() <= eq_tol && w[1].0.saturating_sub(w[0].0) >= 3 {
            Some(((w[0].1 + w[1].1) / Decimal::TWO).round_dp(8))
        } else {
            None
        }
    });

    let lower_wick_ratio = ((last.open.min(last.close) - last.low)
        .to_f64()
        .unwrap_or(0.0)
        / total_range)
        .clamp(0.0, 1.0);
    let upper_wick_ratio = ((last.high - last.open.max(last.close))
        .to_f64()
        .unwrap_or(0.0)
        / total_range)
        .clamp(0.0, 1.0);

    let ssl_ref = equal_lows_level.unwrap_or(swing_low);
    let bsl_ref = equal_highs_level.unwrap_or(swing_high);
    let ssl_sweep_reclaim =
        last.low < ssl_ref && last.close > ssl_ref && lower_wick_ratio >= 0.35;
    let bsl_sweep_reclaim =
        last.high > bsl_ref && last.close < bsl_ref && upper_wick_ratio >= 0.35;
    let sweep_wick_extreme = if ssl_sweep_reclaim {
        Some(last.low)
    } else if bsl_sweep_reclaim {
        Some(last.high)
    } else {
        None
    };

    // --- Deep Quant v3 #3: Objective 3-Candle Fair Value Gap (FVG, expiry = 18 bars, min gap = 0.25 ATR) ---
    let min_fvg_gap = atr_dec * Decimal::new(25, 2);
    let fvg_lookback_start = closed_ltf.len().saturating_sub(18).max(2);
    let mut active_bullish_fvg: Option<(Decimal, Decimal)> = None;
    let mut active_bearish_fvg: Option<(Decimal, Decimal)> = None;
    for i in (fvg_lookback_start..closed_ltf.len()).rev() {
        let c1 = &closed_ltf[i - 2];
        let c3 = &closed_ltf[i];
        if active_bullish_fvg.is_none() && c3.low > c1.high && (c3.low - c1.high) >= min_fvg_gap {
            // Confirm no subsequent closed candle invalidated the lower boundary
            let invalidated = closed_ltf[i + 1..].iter().any(|c| c.close < c1.high);
            if !invalidated {
                active_bullish_fvg = Some((c1.high, c3.low));
            }
        }
        if active_bearish_fvg.is_none() && c1.low > c3.high && (c1.low - c3.high) >= min_fvg_gap {
            let invalidated = closed_ltf[i + 1..].iter().any(|c| c.close > c1.low);
            if !invalidated {
                active_bearish_fvg = Some((c3.high, c1.low));
            }
        }
        if active_bullish_fvg.is_some() && active_bearish_fvg.is_some() {
            break;
        }
    }
    let price_in_bullish_fvg = active_bullish_fvg
        .map(|(lo, hi)| last.low <= hi && last.close >= lo)
        .unwrap_or(false);
    let price_in_bearish_fvg = active_bearish_fvg
        .map(|(lo, hi)| last.high >= lo && last.close <= hi)
        .unwrap_or(false);

    // --- Deep Quant v3 #4: Objective Pivot-Aligned RSI Divergence (divergence-trading skill) ---
    let closes_f: Vec<f64> = closed_ltf
        .iter()
        .map(|c| c.close.to_f64().unwrap_or(0.0))
        .collect();
    let rsi_series = compute_rsi_series(&closes_f, 14);
    let rsi_14 = *rsi_series.last().unwrap_or(&50.0);

    let (bullish_regular_divergence, bullish_hidden_divergence) = if pivot_lows.len() >= 2 {
        let (i2, p2) = pivot_lows[pivot_lows.len() - 1];
        let (i1, p1) = pivot_lows[pivot_lows.len() - 2];
        let spacing = i2.saturating_sub(i1);
        let recency = closed_ltf.len().saturating_sub(1).saturating_sub(i2);
        if (4..=35).contains(&spacing) && recency <= 10 {
            let r1 = rsi_series[i1];
            let r2 = rsi_series[i2];
            let reg = p2 < p1 && r2 > r1 + 2.5 && r1 <= 42.0;
            let hid = p2 > p1 && r2 + 2.5 < r1 && bias == StructureBias::Bullish;
            (reg, hid)
        } else {
            (false, false)
        }
    } else {
        (false, false)
    };

    let (bearish_regular_divergence, bearish_hidden_divergence) = if pivot_highs.len() >= 2 {
        let (i2, p2) = pivot_highs[pivot_highs.len() - 1];
        let (i1, p1) = pivot_highs[pivot_highs.len() - 2];
        let spacing = i2.saturating_sub(i1);
        let recency = closed_ltf.len().saturating_sub(1).saturating_sub(i2);
        if (4..=35).contains(&spacing) && recency <= 10 {
            let r1 = rsi_series[i1];
            let r2 = rsi_series[i2];
            let reg = p2 > p1 && r2 + 2.5 < r1 && r1 >= 58.0;
            let hid = p2 < p1 && r2 > r1 + 2.5 && bias == StructureBias::Bearish;
            (reg, hid)
        } else {
            (false, false)
        }
    } else {
        (false, false)
    };

    // --- Deep Quant v3 #5: Real 3-Tier Multi-Timeframe Confluence (5m + Local 15m + 1H EMA/Swing) ---
    let candles_15m = aggregate_5m_to_15m(closed_ltf);
    let mtf_15m_bias = if candles_15m.len() >= 6 {
        evaluate_tf_bias(&candles_15m)
    } else {
        bias
    };
    let htf_1h_bias = if htf.len() >= 6 {
        evaluate_tf_bias(htf)
    } else {
        mtf_15m_bias
    };

    // Non-starving MTF alignment: 1H must not oppose, AND either 15m doesn't oppose OR 1H strongly confirms
    let mtf_aligned_long = htf_1h_bias != StructureBias::Bearish
        && bias == StructureBias::Bullish
        && (mtf_15m_bias != StructureBias::Bearish || htf_1h_bias == StructureBias::Bullish);
    let mtf_aligned_short = htf_1h_bias != StructureBias::Bullish
        && bias == StructureBias::Bearish
        && (mtf_15m_bias != StructureBias::Bullish || htf_1h_bias == StructureBias::Bearish);

    StructureAnalysis {
        bias,
        nearest_support: swing_low,
        nearest_resistance: swing_high,
        bos_bullish,
        bos_bearish,
        choch_bullish,
        choch_bearish,
        bull_trap_detected,
        bear_trap_detected,
        breakout_validated,
        momentum_score,
        momentum_exhaustion,
        mtf_aligned_long,
        mtf_aligned_short,
        mtf_15m_bias,
        htf_1h_bias,
        nearest_fractal_swing_low,
        nearest_fractal_swing_high,
        equal_highs_level,
        equal_lows_level,
        ssl_sweep_reclaim,
        bsl_sweep_reclaim,
        sweep_wick_extreme,
        active_bullish_fvg,
        active_bearish_fvg,
        price_in_bullish_fvg,
        price_in_bearish_fvg,
        rsi_14,
        bullish_regular_divergence,
        bearish_regular_divergence,
        bullish_hidden_divergence,
        bearish_hidden_divergence,
        recent_breakout_retest_long,
        recent_breakout_retest_short,
        last_candle_bullish,
        last_candle_body_ratio,
        pullback_bars_against_trend,
    }
}

pub fn structure_supports_side(s: &StructureAnalysis, side: Side) -> bool {
    match side {
        Side::Long => s.bias == StructureBias::Bullish && !s.choch_bearish && !s.bull_trap_detected,
        Side::Short => s.bias == StructureBias::Bearish && !s.choch_bullish && !s.bear_trap_detected,
    }
}
