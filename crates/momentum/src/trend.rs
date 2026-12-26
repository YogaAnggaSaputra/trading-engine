//! Trend-breakout momentum on closed 1h bars.
//!
//! Replaces the three 5m setups that backtest Run 3 showed to be
//! gross-negative. Entry rules are those of Run 4 (chosen on 2025). The stop
//! was widened from 2.5 to 6 ATR after Run 9
//! (`docs/BACKTEST-RUN9-WIDE-STOP.md`): on untouched 2017-2019 data 2.5 ATR
//! lost clearly (t -2.59) while 6 ATR gained without reaching the required
//! significance (t 1.34 < 1.65). NO proven edge: virtual (shadow) runs only.
//!
//! - Enter with the move, either side: 1h close beyond the prior 96h
//!   extreme, on >= 2x volume, after an efficient >= 6 ATR 24h move.
//! - No chase: a > 3 ATR vertical bar, a price already > 0.5 ATR past the
//!   signal close, or a signal older than 15 minutes is skipped.
//! - Exit by stop only: 6 ATR, trailed behind the best price, or after 72h.

use domain::{Candle, Side};
use rust_decimal::prelude::ToPrimitive;

const HOUR_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Copy)]
pub struct TrendConfig {
    pub lookback_bars: usize,
    pub stop_atr: f64,
    pub min_volume_ratio: f64,
    pub min_efficiency: f64,
    pub min_move_atr: f64,
    pub max_bar_range_atr: f64,
    pub min_quote_volume_24h: f64,
    pub min_atr_pct: f64,
    pub max_signal_age_ms: i64,
    pub max_chase_atr: f64,
    pub max_hold_secs: i64,
}

impl Default for TrendConfig {
    fn default() -> Self {
        Self {
            lookback_bars: 96,
            stop_atr: 6.0,
            min_volume_ratio: 2.0,
            min_efficiency: 0.4,
            min_move_atr: 6.0,
            max_bar_range_atr: 3.0,
            min_quote_volume_24h: 25_000_000.0,
            min_atr_pct: 0.002,
            max_signal_age_ms: 15 * 60_000,
            max_chase_atr: 0.5,
            max_hold_secs: 72 * 3_600,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrendReject {
    InsufficientHistory,
    StaleSignal,
    LowLiquidity,
    NoVolatility,
    NoBreakout,
    WeakVolume,
    Choppy,
    MoveTooSmall,
    VerticalBar,
    PriceRanAway,
    BreakoutFailed,
    LowRank,
}

impl TrendReject {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InsufficientHistory => "TREND_INSUFFICIENT_HISTORY",
            Self::StaleSignal => "TREND_STALE_SIGNAL",
            Self::LowLiquidity => "TREND_LOW_LIQUIDITY",
            Self::NoVolatility => "TREND_NO_VOLATILITY",
            Self::NoBreakout => "TREND_NO_BREAKOUT",
            Self::WeakVolume => "TREND_WEAK_VOLUME",
            Self::Choppy => "TREND_CHOPPY",
            Self::MoveTooSmall => "TREND_MOVE_TOO_SMALL",
            Self::VerticalBar => "TREND_VERTICAL_BAR_NO_CHASE",
            Self::PriceRanAway => "TREND_PRICE_RAN_AWAY_NO_CHASE",
            Self::BreakoutFailed => "TREND_BREAKOUT_FAILED",
            Self::LowRank => "TREND_RANK_BELOW_CUT",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TrendSignal {
    pub side: Side,
    pub entry_price: f64,
    pub hard_sl: f64,
    pub atr: f64,
    pub move_atr: f64,
    pub volume_ratio: f64,
    /// Close time of the breakout bar: identity of the signal.
    pub bar_close_ms: i64,
    /// Order among simultaneous signals, highest first: the ranker's score,
    /// or the 24h move in ATR under the fixed rule.
    pub rank: f64,
}

struct Bar {
    t: i64,
    h: f64,
    l: f64,
    c: f64,
    q: f64,
}

fn closed_bars(candles: &[Candle]) -> Vec<Bar> {
    let f = |d: rust_decimal::Decimal| d.to_f64().unwrap_or(0.0);
    let n = candles.len();
    candles
        .iter()
        .enumerate()
        // A bar with a successor is closed even if its final WS frame was lost.
        .filter(|(i, c)| c.is_closed || i + 1 < n)
        .map(|(_, c)| Bar {
            t: c.open_time.timestamp_millis(),
            h: f(c.high),
            l: f(c.low),
            c: f(c.close),
            q: f(c.quote_volume),
        })
        .collect()
}

/// Wilder ATR over 24 bars.
/// True when an hourly bar is missing inside the lookback window. After a
/// connection loss the stream never resends it, so it needs a REST refill.
pub fn has_hourly_gap(candles: &[Candle]) -> bool {
    let tail = &candles[candles.len().saturating_sub(TrendConfig::default().lookback_bars + 2)..];
    tail.windows(2).any(|w| (w[1].open_time - w[0].open_time).num_milliseconds() != HOUR_MS)
}

fn atr(bars: &[Bar]) -> f64 {
    let mut a = 0.0;
    for (i, b) in bars.iter().enumerate() {
        let tr = if i == 0 {
            b.h - b.l
        } else {
            let pc = bars[i - 1].c;
            (b.h - b.l).max((b.h - pc).abs()).max((b.l - pc).abs())
        };
        a = if i == 0 { tr } else { a + (tr - a) / 24.0 };
    }
    a
}

/// Net 12-bar move over path length, signed by the net direction.
fn efficiency(bars: &[Bar]) -> f64 {
    let w = &bars[bars.len() - 13..];
    let path: f64 = w.windows(2).map(|p| (p[1].c - p[0].c).abs()).sum();
    if path > 0.0 { (w[12].c - w[0].c) / path } else { 0.0 }
}

pub fn evaluate_trend_breakout(
    candles: &[Candle],
    live_price: f64,
    now_ms: i64,
    cfg: &TrendConfig,
) -> Result<TrendSignal, TrendReject> {
    let bars = closed_bars(candles);
    let n = bars.len();
    if n < cfg.lookback_bars + 1 || live_price <= 0.0 {
        return Err(TrendReject::InsufficientHistory);
    }
    let last = &bars[n - 1];
    // A gap would silently stretch the lookback window.
    if last.t - bars[n - 1 - cfg.lookback_bars].t != cfg.lookback_bars as i64 * HOUR_MS {
        return Err(TrendReject::InsufficientHistory);
    }
    let bar_close_ms = last.t + HOUR_MS;
    if !(0..=cfg.max_signal_age_ms).contains(&(now_ms - bar_close_ms)) {
        return Err(TrendReject::StaleSignal);
    }
    let q24: f64 = bars[n - 24..].iter().map(|b| b.q).sum();
    if q24 < cfg.min_quote_volume_24h {
        return Err(TrendReject::LowLiquidity);
    }
    let a = atr(&bars);
    if a <= 0.0 || a / last.c < cfg.min_atr_pct {
        return Err(TrendReject::NoVolatility);
    }
    let prior = &bars[n - 1 - cfg.lookback_bars..n - 1];
    let hi = prior.iter().map(|b| b.h).fold(f64::MIN, f64::max);
    let lo = prior.iter().map(|b| b.l).fold(f64::MAX, f64::min);
    let (side, s) = if last.c > hi {
        (Side::Long, 1.0)
    } else if last.c < lo {
        (Side::Short, -1.0)
    } else {
        return Err(TrendReject::NoBreakout);
    };
    if last.h - last.l > cfg.max_bar_range_atr * a {
        return Err(TrendReject::VerticalBar);
    }
    let volume_ratio = last.q / (q24 / 24.0);
    if volume_ratio < cfg.min_volume_ratio {
        return Err(TrendReject::WeakVolume);
    }
    if s * efficiency(&bars) < cfg.min_efficiency {
        return Err(TrendReject::Choppy);
    }
    let move_atr = s * (last.c - bars[n - 25].c) / a;
    if move_atr < cfg.min_move_atr {
        return Err(TrendReject::MoveTooSmall);
    }
    let drift = s * (live_price - last.c) / a;
    if drift > cfg.max_chase_atr {
        return Err(TrendReject::PriceRanAway);
    }
    if drift < -cfg.max_chase_atr {
        return Err(TrendReject::BreakoutFailed);
    }
    let hard_sl = live_price - s * cfg.stop_atr * a;
    if hard_sl <= 0.0 {
        return Err(TrendReject::NoVolatility);
    }
    Ok(TrendSignal {
        side,
        entry_price: live_price,
        hard_sl,
        atr: a,
        move_atr,
        volume_ratio,
        bar_close_ms,
        rank: move_atr,
    })
}

/// Direction of a clear 24h trend (>= 3 ATR and efficient), used to keep
/// other strategies from fighting it. `None` = no clear trend.
pub fn trend_direction(candles: &[Candle]) -> Option<Side> {
    let bars = closed_bars(candles);
    let n = bars.len();
    if n < 36 {
        return None;
    }
    let a = atr(&bars);
    if a <= 0.0 {
        return None;
    }
    let mv = (bars[n - 1].c - bars[n - 25].c) / a;
    let eff = efficiency(&bars);
    if mv >= 3.0 && eff >= 0.3 {
        Some(Side::Long)
    } else if mv <= -3.0 && eff <= -0.3 {
        Some(Side::Short)
    } else {
        None
    }
}

/// Chandelier stop from bars closed since entry. Returns the tightest of
/// the proposed and current stop, so it can never loosen protection.
pub fn chandelier_stop(
    candles: &[Candle],
    side: Side,
    entry_price: f64,
    opened_ms: i64,
    current_stop: f64,
    cfg: &TrendConfig,
) -> f64 {
    let bars = closed_bars(candles);
    // Entry lands within the first minutes of its bar, so that bar counts.
    let since = bars.iter().filter(|b| b.t >= opened_ms - cfg.max_signal_age_ms);
    let a = atr(&bars);
    if a <= 0.0 {
        return current_stop;
    }
    match side {
        Side::Long => {
            let mut held = since.peekable();
            if held.peek().is_none() {
                return current_stop;
            }
            let best = held.map(|b| b.h).fold(entry_price, f64::max);
            (best - cfg.stop_atr * a).max(current_stop)
        }
        Side::Short => {
            let mut held = since.peekable();
            if held.peek().is_none() {
                return current_stop;
            }
            let best = held.map(|b| b.l).fold(entry_price, f64::min);
            (best + cfg.stop_atr * a).min(current_stop)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use domain::{Symbol, Timeframe};
    use rust_decimal::Decimal;

    const T0: i64 = 1_760_000_400_000 / HOUR_MS * HOUR_MS;

    fn bar(i: usize, o: f64, h: f64, l: f64, c: f64, q: f64) -> Candle {
        let d = |v: f64| Decimal::from_f64_retain(v).unwrap();
        let t = Utc.timestamp_millis_opt(T0 + i as i64 * HOUR_MS).unwrap();
        Candle {
            symbol: Symbol::new("TESTUSDT"),
            timeframe: Timeframe::H1,
            open_time: t,
            close_time: t + chrono::Duration::hours(1),
            open: d(o), high: d(h), low: d(l), close: d(c),
            volume: d(q / c), quote_volume: d(q), trades: 1, is_closed: true,
        }
    }

    /// 110 quiet bars, then 12 steady trend bars; `dir` = +1 / -1.
    fn series(dir: f64) -> Vec<Candle> {
        let mut out = Vec::new();
        let mut p = 100.0;
        for i in 0..122usize {
            let o = p;
            let (step, q) = if i < 110 {
                (if i % 2 == 0 { 0.3 } else { -0.3 }, 1.5e6)
            } else {
                (dir * 1.0, 3.0e6)
            };
            p += step;
            let q = if i == 121 { 8.0e6 } else { q };
            out.push(bar(i, o, o.max(p) + 0.1, o.min(p) - 0.1, p, q));
        }
        out
    }
    fn end(c: &[Candle]) -> (f64, i64) {
        (c.last().unwrap().close.to_f64().unwrap(), c.last().unwrap().open_time.timestamp_millis() + HOUR_MS)
    }

    #[test]
    fn follows_momentum_both_ways_with_wide_stop() {
        for (dir, side) in [(1.0, Side::Long), (-1.0, Side::Short)] {
            let c = series(dir);
            let (px, t) = end(&c);
            let s = evaluate_trend_breakout(&c, px, t + 5_000, &TrendConfig::default()).unwrap();
            assert_eq!(s.side, side);
            assert!(((s.entry_price - s.hard_sl).abs() - 6.0 * s.atr).abs() < 1e-9);
            assert_eq!(dir > 0.0, s.hard_sl < s.entry_price);
            assert_eq!(trend_direction(&c), Some(side));
        }
    }

    #[test]
    fn never_chases_stale_or_runaway_or_vertical() {
        let c = series(1.0);
        let (px, t) = end(&c);
        let cfg = TrendConfig::default();
        let s = evaluate_trend_breakout(&c, px, t, &cfg).unwrap();
        let ev = |c: &[Candle], p, now| evaluate_trend_breakout(c, p, now, &cfg).unwrap_err();
        assert_eq!(ev(&c, px, t + 16 * 60_000), TrendReject::StaleSignal);
        assert_eq!(ev(&c, px + 0.6 * s.atr, t), TrendReject::PriceRanAway);
        assert_eq!(ev(&c, px - 0.6 * s.atr, t), TrendReject::BreakoutFailed);
        let mut v = c.clone();
        let last = v.last_mut().unwrap();
        last.close += Decimal::from(12);
        last.high = last.close;
        assert_eq!(ev(&v, px + 12.0, t), TrendReject::VerticalBar);
    }

    #[test]
    fn flat_market_thin_volume_and_gaps_are_rejected() {
        let cfg = TrendConfig::default();
        let c = series(1.0);
        let flat = &c[..110];
        let (px, t) = end(flat);
        assert_eq!(evaluate_trend_breakout(flat, px, t, &cfg).unwrap_err(), TrendReject::NoBreakout);
        assert_eq!(trend_direction(flat), None);
        let (px, t) = end(&c);
        let mut thin = c.clone();
        thin.last_mut().unwrap().quote_volume = Decimal::from(1_500_000);
        assert_eq!(evaluate_trend_breakout(&thin, px, t, &cfg).unwrap_err(), TrendReject::WeakVolume);
        let mut gap = c.clone();
        assert!(!has_hourly_gap(&gap));
        gap.remove(60);
        assert!(has_hourly_gap(&gap));
        assert_eq!(evaluate_trend_breakout(&gap, px, t, &cfg).unwrap_err(), TrendReject::InsufficientHistory);
    }

    #[test]
    fn chandelier_only_tightens() {
        let cfg = TrendConfig::default();
        for (dir, side) in [(1.0, Side::Long), (-1.0, Side::Short)] {
            let c = series(dir);
            let entry = 100.0 + dir * 3.0;
            let opened = T0 + 113 * HOUR_MS;
            let start = entry - dir * 2.0;
            let moved = chandelier_stop(&c, side, entry, opened, start, &cfg);
            assert!(dir * (moved - start) > 0.0, "trails in profit");
            let tight = 100.0 + dir * 50.0;
            assert_eq!(chandelier_stop(&c, side, entry, opened, tight, &cfg), tight);
            // No bar closed since entry: unchanged.
            assert_eq!(chandelier_stop(&c, side, entry, T0 + 500 * HOUR_MS, start, &cfg), start);
        }
    }
}
