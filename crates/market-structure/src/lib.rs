use domain::{Candle, Side};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StructureBias {
    Bullish,
    Bearish,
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
    pub momentum_score: f64,          // 0..100
    pub momentum_exhaustion: f64,     // 0..100
    pub mtf_aligned_long: bool,
    pub mtf_aligned_short: bool,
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
        };
    }

    // Closed-candle discipline (market-structure-shift & breakout-trading skills):
    // Ignore trailing unclosed forming candle from live WS streams when confirming BOS/CHoCH/traps.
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

    // Mid-segment trend check for HH/HL vs LH/LL
    let half = prev_window.len() / 2;
    let first_high = prev_window[..half].iter().map(|c| c.high).max().unwrap_or(swing_high);
    let second_high = prev_window[half..].iter().map(|c| c.high).max().unwrap_or(swing_high);
    let first_low = prev_window[..half].iter().map(|c| c.low).min().unwrap_or(swing_low);
    let second_low = prev_window[half..].iter().map(|c| c.low).min().unwrap_or(swing_low);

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

    // Momentum strength & exhaustion
    let recent_5 = &ltf[ltf.len().saturating_sub(5)..];
    let net_move = (recent_5.last().unwrap().close - recent_5.first().unwrap().open)
        .to_f64()
        .unwrap_or(0.0);
    let sum_abs: f64 = recent_5
        .iter()
        .map(|c| (c.close - c.open).abs().to_f64().unwrap_or(0.0))
        .sum::<f64>()
        .max(1e-9);
    let efficiency = (net_move.abs() / sum_abs).clamp(0.0, 1.0);
    let momentum_score = (efficiency * 100.0).clamp(0.0, 100.0);

    // Exhaustion: large wick rejection or shrinking body after extended run
    let body = (last.close - last.open).abs().to_f64().unwrap_or(0.0);
    let total_range = (last.high - last.low).to_f64().unwrap_or(1e-9).max(1e-9);
    let wick_ratio = (1.0 - (body / total_range)).clamp(0.0, 1.0);
    let momentum_exhaustion = if wick_ratio > 0.65 && last_vol > avg_vol * 1.3 {
        (wick_ratio * 100.0).clamp(0.0, 100.0)
    } else {
        (wick_ratio * 45.0).clamp(0.0, 100.0)
    };

    let bias = if bos_bullish || (prev_bias == StructureBias::Bullish && !choch_bearish) {
        StructureBias::Bullish
    } else if bos_bearish || (prev_bias == StructureBias::Bearish && !choch_bullish) {
        StructureBias::Bearish
    } else {
        StructureBias::Neutral
    };

    // Multi-Timeframe Validation
    let htf_bias = if htf.len() >= 6 {
        let h_first = htf[htf.len() - 6].close;
        let h_last = htf.last().unwrap().close;
        if h_last > h_first * Decimal::new(1002, 3) {
            StructureBias::Bullish
        } else if h_last < h_first * Decimal::new(998, 3) {
            StructureBias::Bearish
        } else {
            StructureBias::Neutral
        }
    } else {
        bias
    };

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
        mtf_aligned_long: htf_bias != StructureBias::Bearish && bias == StructureBias::Bullish,
        mtf_aligned_short: htf_bias != StructureBias::Bullish && bias == StructureBias::Bearish,
    }
}

pub fn structure_supports_side(s: &StructureAnalysis, side: Side) -> bool {
    match side {
        Side::Long => s.bias == StructureBias::Bullish && !s.choch_bearish && !s.bull_trap_detected,
        Side::Short => s.bias == StructureBias::Bearish && !s.choch_bullish && !s.bear_trap_detected,
    }
}
