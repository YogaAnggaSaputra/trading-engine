//! Deterministic feature maths: ROC, acceleration, ATR, ATR expansion,
//! directional efficiency, relative volume, robust cross-sectional
//! normalisation. Pure functions over candle slices; no I/O, no allocation
//! in the per-symbol hot path except `robust_z_sigmoid` (once per cycle
//! over the universe, O(N log N) for the median sort — trivial at N≈500).

use crate::types::{clamp01, Bar};

fn sane_tail(candles: &[Bar], n: usize) -> Option<&[Bar]> {
    if candles.len() < n || n == 0 {
        return None;
    }
    let tail = &candles[candles.len() - n..];
    if tail.iter().all(|c| c.is_sane()) {
        Some(tail)
    } else {
        None
    }
}

/// Log return over the last `n` 1m candles: ln(close_t / close_{t-n}).
/// Needs n+1 candles. Log returns keep LONG/SHORT symmetric.
pub fn roc(candles: &[Bar], n: usize) -> Option<f64> {
    let tail = sane_tail(candles, n + 1)?;
    let (first, last) = (tail[0].close, tail[n].close);
    Some((last / first).ln())
}

/// Momentum acceleration in ATR units:
/// (ROC over the most recent `n` minutes − ROC over the `n` minutes before
/// that) / atr_pct. Positive = the move is speeding up.
pub fn acceleration_atr(candles: &[Bar], n: usize, atr_pct: f64) -> Option<f64> {
    if !(atr_pct > 0.0) || !atr_pct.is_finite() {
        return None;
    }
    let tail = sane_tail(candles, 2 * n + 1)?;
    let p0 = tail[0].close;
    let p1 = tail[n].close;
    let p2 = tail[2 * n].close;
    let recent = (p2 / p1).ln();
    let prior = (p1 / p0).ln();
    Some((recent - prior) / atr_pct)
}

/// Simple-mean ATR over the last `period` candles (true range vs prior
/// close). Deliberately not Wilder-smoothed: a plain mean over a known
/// window is easier to reproduce in backtest and audit. If the host engine
/// already computes ATR elsewhere, pass that value in instead of calling
/// this — one ATR definition per system, whichever it is.
pub fn atr(candles: &[Bar], period: usize) -> Option<f64> {
    let tail = sane_tail(candles, period + 1)?;
    let mut sum = 0.0;
    for i in 1..tail.len() {
        let (c, prev_close) = (&tail[i], tail[i - 1].close);
        let tr = (c.high - c.low)
            .max((c.high - prev_close).abs())
            .max((c.low - prev_close).abs());
        sum += tr;
    }
    Some(sum / period as f64)
}

/// ATR of `candles` resampled is the caller's job; this helper works on
/// whatever candle series it is given (pass 5m candles for ATR5).
pub fn atr_pct(candles: &[Bar], period: usize) -> Option<f64> {
    let a = atr(candles, period)?;
    let last = candles.last()?.close;
    if last > 0.0 {
        Some(a / last)
    } else {
        None
    }
}

/// ATR expansion: fast ATR / slow ATR on the same series. >1 = volatility
/// is blooming (ignition), <1 = contracting (consolidation).
pub fn atr_expansion(candles: &[Bar], fast: usize, slow: usize) -> Option<f64> {
    let f = atr(candles, fast)?;
    let s = atr(candles, slow)?;
    if s > 0.0 {
        Some(f / s)
    } else {
        None
    }
}

/// Kaufman directional efficiency over `n` minutes:
/// |net move| / sum of absolute 1m moves. 1 = straight line, 0 = chop.
pub fn directional_efficiency(candles: &[Bar], n: usize) -> Option<f64> {
    let tail = sane_tail(candles, n + 1)?;
    let net = (tail[n].close - tail[0].close).abs();
    let mut path = 0.0;
    for i in 1..tail.len() {
        path += (tail[i].close - tail[i - 1].close).abs();
    }
    if path > 0.0 {
        Some(clamp01(net / path))
    } else {
        Some(0.0)
    }
}

/// Relative volume: quote volume of the last `n` minutes vs the median
/// `n`-minute quote volume over the supplied baseline window (excluding the
/// current window). Caller supplies baseline window sums (e.g. 24h of
/// 15-minute buckets) so this stays allocation-free and testable.
pub fn relative_volume(current_window_quote_vol: f64, baseline_windows: &[f64]) -> Option<f64> {
    if baseline_windows.is_empty() || !current_window_quote_vol.is_finite() {
        return None;
    }
    let med = median(baseline_windows)?;
    if med > 0.0 {
        Some(current_window_quote_vol / med)
    } else {
        None
    }
}

/// Volume expansion: ln(vol of last n minutes / vol of prior n minutes).
pub fn volume_expansion(candles: &[Bar], n: usize) -> Option<f64> {
    let tail = sane_tail(candles, 2 * n)?;
    let prior: f64 = tail[..n].iter().map(|c| c.quote_volume).sum();
    let recent: f64 = tail[n..].iter().map(|c| c.quote_volume).sum();
    if prior > 0.0 && recent > 0.0 {
        Some((recent / prior).ln())
    } else {
        None
    }
}

/// EMA of closes with the standard k = 2/(period+1), seeded with the first
/// close of the supplied slice. Supply at least ~3×period candles for the
/// seed bias to wash out.
pub fn ema_close(candles: &[Bar], period: usize) -> Option<f64> {
    if period == 0 || candles.len() < period {
        return None;
    }
    if !candles.iter().all(|c| c.is_sane()) {
        return None;
    }
    let k = 2.0 / (period as f64 + 1.0);
    let mut ema = candles[0].close;
    for c in &candles[1..] {
        ema = c.close * k + ema * (1.0 - k);
    }
    Some(ema)
}

pub fn median(values: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = v.len() / 2;
    if v.len() % 2 == 1 {
        Some(v[mid])
    } else {
        Some((v[mid - 1] + v[mid]) / 2.0)
    }
}

/// Robust cross-sectional normalisation: for each x,
/// z = clip((x − median) / (1.4826·MAD), −4, 4), score = sigmoid(z).
/// Median/MAD (not mean/std) so one +300% pump cannot flatten everyone
/// else's score. Non-finite inputs score 0. If MAD is 0 (all equal),
/// everyone scores 0.5 — no information, no discrimination.
pub fn robust_z_sigmoid(values: &[f64]) -> Vec<f64> {
    let med = match median(values) {
        Some(m) => m,
        None => return vec![0.0; values.len()],
    };
    let deviations: Vec<f64> = values
        .iter()
        .filter(|x| x.is_finite())
        .map(|x| (x - med).abs())
        .collect();
    let mad = median(&deviations).unwrap_or(0.0);
    let scale = 1.4826 * mad;
    values
        .iter()
        .map(|x| {
            if !x.is_finite() {
                0.0
            } else if scale <= 0.0 {
                0.5
            } else {
                let z = ((x - med) / scale).clamp(-4.0, 4.0);
                1.0 / (1.0 + (-z).exp())
            }
        })
        .collect()
}


/// Signed Kaufman efficiency: net move / path, sign = net direction.
/// `directional_efficiency` is its magnitude. Closed bars only (caller
/// passes closed bars; see `types::bars_from_candles`).
pub fn signed_directional_efficiency(bars: &[Bar], n: usize) -> Option<f64> {
    let tail = sane_tail(bars, n + 1)?;
    let net = tail[n].close - tail[0].close;
    let path: f64 = tail.windows(2).map(|w| (w[1].close - w[0].close).abs()).sum();
    if path > 0.0 {
        Some((net / path).clamp(-1.0, 1.0))
    } else {
        Some(0.0)
    }
}

/// Multi-bar RVOL: mean quote volume of the last `window` bars over the
/// median single-bar quote volume of the preceding `baseline` bars.
pub fn rvol_multi(bars: &[Bar], window: usize, baseline: usize) -> Option<f64> {
    if window == 0 || bars.len() <= window {
        return None;
    }
    let split = bars.len() - window;
    let base_start = split.saturating_sub(baseline);
    let base = median(
        &bars[base_start..split]
            .iter()
            .map(|b| b.quote_volume)
            .collect::<Vec<_>>(),
    )?;
    if base <= 0.0 {
        return None;
    }
    let mean: f64 = bars[split..].iter().map(|b| b.quote_volume).sum::<f64>() / window as f64;
    Some(mean / base)
}

/// Volume acceleration = ln(mean vol last w / mean vol prior w).
/// Same quantity as `volume_expansion`; named for the AUDIT §9 feature.
pub fn volume_acceleration(bars: &[Bar], window: usize) -> Option<f64> {
    volume_expansion(bars, window)
}

/// Price/volume divergence along `side`: last close is a new directional
/// extreme vs the prior `window` bars, on < 0.7x the 3-bar quote volume
/// that accompanied the prior extreme. A weakening flag, never a veto.
pub fn price_volume_divergence(bars: &[Bar], window: usize, side: crate::types::Side) -> bool {
    let s = crate::types::side_sign(side);
    if bars.len() <= window + 3 || window == 0 {
        return false;
    }
    let prior = &bars[bars.len() - 1 - window..bars.len() - 1];
    let (idx, extreme) = prior
        .iter()
        .enumerate()
        .max_by(|a, b| (s * a.1.close).partial_cmp(&(s * b.1.close)).unwrap())
        .map(|(i, b)| (i, b.close))
        .unwrap();
    if s * bars.last().unwrap().close <= s * extreme {
        return false;
    }
    let vol_now: f64 = bars[bars.len() - 3..].iter().map(|b| b.quote_volume).sum();
    let abs_idx = bars.len() - 1 - window + idx;
    let vol_then: f64 = bars[abs_idx.saturating_sub(2)..=abs_idx]
        .iter()
        .map(|b| b.quote_volume)
        .sum();
    vol_then > 0.0 && vol_now < 0.7 * vol_then
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(ts: i64, close: f64, vol: f64) -> Bar {
        Bar {
            ts_ms: ts,
            open: close,
            high: close * 1.001,
            low: close * 0.999,
            close,
            quote_volume: vol,
            taker_buy_quote: None,
        }
    }

    fn series(closes: &[f64]) -> Vec<Bar> {
        closes
            .iter()
            .enumerate()
            .map(|(i, c)| candle(i as i64 * 60_000, *c, 1000.0))
            .collect()
    }

    #[test]
    fn roc_log_return() {
        let cs = series(&[100.0, 101.0, 102.0, 110.0]);
        let r = roc(&cs, 3).unwrap();
        assert!((r - (110.0f64 / 100.0).ln()).abs() < 1e-12);
        assert!(roc(&cs, 4).is_none());
    }

    #[test]
    fn acceleration_detects_speedup_and_slowdown() {
        // Flat then jump: positive acceleration.
        let up = series(&[100.0, 100.0, 100.0, 100.0, 100.0, 105.0]);
        assert!(acceleration_atr(&up, 2, 0.01).unwrap() > 0.0);
        // Jump then flat: negative acceleration (deceleration).
        let down = series(&[100.0, 100.0, 105.0, 105.0, 105.0, 105.0]);
        // prior window contains the jump, recent window is flat
        let a = acceleration_atr(&down, 2, 0.01).unwrap();
        assert!(a < 0.0, "expected deceleration, got {a}");
    }

    #[test]
    fn efficiency_straight_vs_chop() {
        let straight = series(&[100.0, 101.0, 102.0, 103.0, 104.0]);
        assert!((directional_efficiency(&straight, 4).unwrap() - 1.0).abs() < 1e-9);
        let chop = series(&[100.0, 102.0, 100.0, 102.0, 100.0]);
        assert!(directional_efficiency(&chop, 4).unwrap() < 0.01);
    }

    #[test]
    fn atr_and_expansion() {
        let mut cs = series(&[100.0; 60]);
        let base = atr(&cs, 14).unwrap();
        assert!(base > 0.0);
        // Widen the last 7 candles' ranges: fast ATR should exceed slow.
        for c in cs.iter_mut().rev().take(7) {
            c.high = c.close * 1.01;
            c.low = c.close * 0.99;
        }
        assert!(atr_expansion(&cs, 7, 50).unwrap() > 1.0);
    }

    #[test]
    fn relative_volume_vs_median_baseline() {
        let baseline = [100.0, 110.0, 90.0, 1000.0, 105.0]; // median 105, outlier-proof
        let rv = relative_volume(210.0, &baseline).unwrap();
        assert!((rv - 2.0).abs() < 1e-9);
    }

    #[test]
    fn robust_z_survives_outlier() {
        let values = [1.0, 1.1, 0.9, 1.05, 0.95, 300.0];
        let scores = robust_z_sigmoid(&values);
        // The pump scores ~1, but the ordinary spread still discriminates.
        assert!(scores[5] > 0.98);
        assert!(scores[1] > scores[2]);
        assert!(scores.iter().all(|s| (0.0..=1.0).contains(s)));
    }

    #[test]
    fn robust_z_all_equal_is_neutral() {
        let scores = robust_z_sigmoid(&[2.0, 2.0, 2.0]);
        assert!(scores.iter().all(|s| (*s - 0.5).abs() < 1e-12));
    }

    #[test]
    fn nan_feature_scores_zero_not_nan() {
        let scores = robust_z_sigmoid(&[1.0, f64::NAN, 2.0]);
        assert_eq!(scores[1], 0.0);
        assert!(scores.iter().all(|s| s.is_finite()));
    }
}
