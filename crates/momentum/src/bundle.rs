//! Feature bundle: host `domain::Candle` series -> [`MomentumFeatures`]
//! -> classifier input, in one deterministic pass over closed bars.
//! Horizons are minutes, converted via `bar_minutes`, so the same code
//! serves the 1m feed (Gaby design) and the current 5m runtime feed.

use crate::features;
use crate::momentum::{
    classify, classify_with_hysteresis, direction, displacement_atr, DecelerationSignals,
    MomentumClass, MomentumInput, StageConfig,
};
use crate::types::{bars_from_candles, side_sign, Bar, Side};

#[derive(Debug, Clone, Copy)]
pub struct FeatureConfig {
    pub bar_minutes: f64,
    pub atr_period: usize,
    /// Fast/slow ATR periods (bars). AUDIT §9: 5/20 on 5m; Gaby: 7/50 on 1m.
    pub atr_fast_period: usize,
    pub atr_slow_period: usize,
    pub ema_period: usize,
    pub rvol_baseline_bars: usize,
}

impl Default for FeatureConfig {
    fn default() -> Self {
        Self {
            bar_minutes: 5.0,
            atr_period: 14,
            atr_fast_period: 5,
            atr_slow_period: 20,
            ema_period: 20,
            rvol_baseline_bars: 20,
        }
    }
}

impl FeatureConfig {
    pub fn one_minute() -> Self {
        Self {
            bar_minutes: 1.0,
            atr_fast_period: 7,
            atr_slow_period: 50,
            ..Self::default()
        }
    }

    fn bars_for_minutes(&self, minutes: f64) -> usize {
        ((minutes / self.bar_minutes.max(0.01)).round() as usize).max(1)
    }
}

#[derive(Debug, Clone)]
pub struct MomentumFeatures {
    pub side: Option<Side>,
    pub last_price: f64,
    pub atr: f64,
    pub atr_pct: f64,
    pub roc_5m: Option<f64>,
    pub roc_15m: Option<f64>,
    pub roc_60m: Option<f64>,
    pub roc_240m: Option<f64>,
    pub d_5m: Option<f64>,
    pub d_15m: Option<f64>,
    pub d_60m: Option<f64>,
    /// Acceleration in ATR units, signed along `side`.
    pub acceleration_atr: Option<f64>,
    pub atr_expansion: Option<f64>,
    pub range_expansion: Option<f64>,
    /// Signed Kaufman efficiency (30m), raw sign.
    pub signed_efficiency_30m: Option<f64>,
    /// Efficiency aligned to the momentum direction, 0..1 when aligned.
    pub efficiency: Option<f64>,
    pub rvol_1: Option<f64>,
    pub rvol_3: Option<f64>,
    pub rvol_5: Option<f64>,
    pub volume_expansion_ln: Option<f64>,
    pub price_volume_divergence: bool,
    /// Extension vs EMA in ATR, signed along `side`.
    pub extension_atr: Option<f64>,
    pub move_atr: Option<f64>,
    pub pullback_atr: Option<f64>,
    /// |ROC15| / (ATR% * sqrt(3)) — ignition velocity magnitude.
    pub velocity_atr: Option<f64>,
    pub bars_since_breakout: Option<usize>,
    pub deceleration: DecelerationSignals,
}

impl MomentumFeatures {
    pub fn classifier_input(&self) -> MomentumInput {
        MomentumInput {
            d5: self.d_5m.unwrap_or(0.0),
            d15: self.d_15m.unwrap_or(0.0),
            d60: self.d_60m.unwrap_or(0.0),
            acceleration_atr: self.acceleration_atr.unwrap_or(0.0),
            efficiency30: self.efficiency.unwrap_or(0.0).clamp(0.0, 1.0),
            rvol15: self.rvol_3.or(self.rvol_1).unwrap_or(0.0),
            extension_atr: self.extension_atr.unwrap_or(0.0),
            last_pullback_atr: self.pullback_atr,
            deceleration: self.deceleration,
        }
    }

    pub fn stage(&self, cfg: &StageConfig) -> MomentumClass {
        if self.side.is_none() {
            return MomentumClass::None;
        }
        classify(&self.classifier_input(), cfg)
    }

    pub fn stage_with_hysteresis(
        &self,
        previous: MomentumClass,
        cfg: &StageConfig,
    ) -> MomentumClass {
        if self.side.is_none() {
            return MomentumClass::None;
        }
        classify_with_hysteresis(&self.classifier_input(), previous, cfg)
    }
}

/// Compute features from host candles (forming final bar excluded).
pub fn compute_features(
    candles: &[domain::Candle],
    cfg: &FeatureConfig,
) -> Option<MomentumFeatures> {
    let bars = bars_from_candles(candles);
    compute_features_from_bars(&bars, cfg)
}

pub fn compute_features_from_bars(bars: &[Bar], cfg: &FeatureConfig) -> Option<MomentumFeatures> {
    if bars.len() < 2 {
        return None;
    }
    let last_price = bars.last()?.close;
    if last_price <= 0.0 {
        return None;
    }
    let atr_v = features::atr(bars, cfg.atr_period)?;
    if atr_v <= 0.0 {
        return None;
    }
    let atr_pct = atr_v / last_price;
    let lag = |m: f64| cfg.bars_for_minutes(m);

    let roc_5m = features::roc(bars, lag(5.0));
    let roc_15m = features::roc(bars, lag(15.0));
    let roc_60m = features::roc(bars, lag(60.0));
    let roc_240m = features::roc(bars, lag(240.0));

    let side = match (roc_5m, roc_15m, roc_60m) {
        (Some(a), Some(b), Some(c)) => direction(a, b, c),
        _ => {
            let w = 0.5 * roc_15m.unwrap_or(0.0)
                + 0.3 * roc_5m.unwrap_or(0.0)
                + 0.2 * roc_60m.unwrap_or(0.0);
            if w > 0.0 {
                Some(Side::Long)
            } else if w < 0.0 {
                Some(Side::Short)
            } else {
                None
            }
        }
    };
    let s = side.map(side_sign).unwrap_or(0.0);

    let disp = |roc: Option<f64>, minutes: f64| {
        side.and_then(|sd| roc.and_then(|r| displacement_atr(r, atr_pct, minutes, sd)))
    };
    let d_5m = disp(roc_5m, 5.0);
    let d_15m = disp(roc_15m, 15.0);
    let d_60m = disp(roc_60m, 60.0);

    let acceleration = features::acceleration_atr(bars, lag(5.0), atr_pct).map(|a| s * a);
    let prev_acceleration = if bars.len() > lag(5.0) {
        features::acceleration_atr(&bars[..bars.len() - lag(5.0)], lag(5.0), atr_pct)
            .map(|a| s * a)
    } else {
        None
    };

    let eff_window = lag(30.0);
    let signed_eff = features::signed_directional_efficiency(bars, eff_window);
    let efficiency = signed_eff.map(|e| s * e);
    let er_peak = {
        let mut peak: Option<f64> = None;
        let span = lag(60.0).min(bars.len().saturating_sub(eff_window + 1));
        for back in 0..=span {
            if let Some(e) =
                features::signed_directional_efficiency(&bars[..bars.len() - back], eff_window)
            {
                let aligned = s * e;
                peak = Some(peak.map_or(aligned, |p: f64| p.max(aligned)));
            }
        }
        peak
    };

    let base = cfg.rvol_baseline_bars;
    let volume_expansion_ln = features::volume_expansion(bars, lag(5.0));
    let pv_divergence = side
        .map(|sd| features::price_volume_divergence(bars, lag(30.0), sd))
        .unwrap_or(false);

    let extension = features::ema_close(bars, cfg.ema_period)
        .map(|ema| s * (last_price - ema) / atr_v);

    let (move_atr, pullback_atr) = {
        let w = lag(60.0).min(bars.len());
        let window = &bars[bars.len() - w..];
        if s == 0.0 {
            (None, None)
        } else {
            let dir_extreme = window.iter().map(|b| s * b.close).fold(f64::MIN, f64::max);
            let opp_extreme = window.iter().map(|b| s * b.close).fold(f64::MAX, f64::min);
            (
                Some((s * last_price - opp_extreme) / atr_v),
                Some(((dir_extreme - s * last_price) / atr_v).max(0.0)),
            )
        }
    };

    let last_bar = bars.last().unwrap();
    let rejection_wick = if s > 0.0 {
        (last_bar.high - last_bar.close.max(last_bar.open)) / atr_v > 0.5
    } else if s < 0.0 {
        (last_bar.close.min(last_bar.open) - last_bar.low) / atr_v > 0.5
    } else {
        false
    };
    let climax_then_drop = {
        let spike = (0..6.min(bars.len().saturating_sub(1)))
            .filter_map(|back| features::rvol_multi(&bars[..bars.len() - back], 1, base))
            .any(|r| r > 2.5);
        spike && volume_expansion_ln.map(|v| v < -0.5).unwrap_or(false)
    };

    let deceleration = DecelerationSignals {
        acceleration_negative: acceleration.map(|a| a < -0.3).unwrap_or(false)
            && prev_acceleration.map(|a| a < -0.3).unwrap_or(false),
        price_volume_divergence: pv_divergence,
        efficiency_falling: match (efficiency, er_peak) {
            (Some(now), Some(peak)) => peak - now > 0.15,
            _ => false,
        },
        volume_climax_fade: climax_then_drop,
        rejection_wick,
    };

    let bars_since_breakout = {
        let w = lag(30.0);
        let mut found = None;
        if s != 0.0 && bars.len() > w {
            for i in (w..bars.len()).rev() {
                let prior_edge = bars[i - w..i]
                    .iter()
                    .map(|b| s * b.close)
                    .fold(f64::MIN, f64::max);
                let before_ok = i == w || s * bars[i - 1].close <= prior_edge;
                if s * bars[i].close > prior_edge && before_ok {
                    found = Some(bars.len() - 1 - i);
                    break;
                }
            }
        }
        found
    };

    Some(MomentumFeatures {
        side,
        last_price,
        atr: atr_v,
        atr_pct,
        roc_5m,
        roc_15m,
        roc_60m,
        roc_240m,
        d_5m,
        d_15m,
        d_60m,
        acceleration_atr: acceleration,
        atr_expansion: features::atr_expansion(bars, cfg.atr_fast_period, cfg.atr_slow_period),
        range_expansion: Some((last_bar.high - last_bar.low) / atr_v),
        signed_efficiency_30m: signed_eff,
        efficiency,
        rvol_1: features::rvol_multi(bars, 1, base),
        rvol_3: features::rvol_multi(bars, 3, base),
        rvol_5: features::rvol_multi(bars, 5, base),
        volume_expansion_ln,
        price_volume_divergence: pv_divergence,
        extension_atr: extension,
        move_atr,
        pullback_atr,
        velocity_atr: d_15m.map(|d| d.abs()),
        bars_since_breakout,
        deceleration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use domain::{Symbol, Timeframe};
    use rust_decimal::Decimal;

    fn candle(i: usize, open: f64, high: f64, low: f64, close: f64, qv: f64) -> domain::Candle {
        let t = Utc.timestamp_opt(1_700_000_000 + (i as i64) * 300, 0).unwrap();
        domain::Candle {
            symbol: Symbol::new("TESTUSDT"),
            timeframe: Timeframe::M5,
            open_time: t,
            close_time: t,
            open: Decimal::from_f64_retain(open).unwrap(),
            high: Decimal::from_f64_retain(high).unwrap(),
            low: Decimal::from_f64_retain(low).unwrap(),
            close: Decimal::from_f64_retain(close).unwrap(),
            volume: Decimal::from_f64_retain(qv / close).unwrap(),
            quote_volume: Decimal::from_f64_retain(qv).unwrap(),
            trades: 10,
            is_closed: true,
        }
    }

    fn uptrend(n: usize) -> Vec<domain::Candle> {
        let mut price = 100.0;
        (0..n)
            .map(|i| {
                let open = price;
                price *= 1.002;
                candle(
                    i,
                    open,
                    price * 1.0005,
                    open * 0.9995,
                    price,
                    1_000.0 + i as f64 * 20.0,
                )
            })
            .collect()
    }

    fn mirror(bars: &[domain::Candle]) -> Vec<domain::Candle> {
        use rust_decimal::prelude::ToPrimitive;
        let k2 = 10_000.0_f64;
        let f = |d: Decimal| d.to_f64().unwrap();
        bars.iter()
            .enumerate()
            .map(|(i, c)| {
                candle(
                    i,
                    k2 / f(c.open),
                    k2 / f(c.low),
                    k2 / f(c.high),
                    k2 / f(c.close),
                    f(c.quote_volume),
                )
            })
            .collect()
    }

    #[test]
    fn long_short_mirror_symmetry() {
        let bars = uptrend(80);
        let cfg = FeatureConfig::default();
        let long = compute_features(&bars, &cfg).unwrap();
        let short = compute_features(&mirror(&bars), &cfg).unwrap();
        assert_eq!(long.side, Some(Side::Long));
        assert_eq!(short.side, Some(Side::Short));
        for (a, b, name) in [
            (long.d_15m, short.d_15m, "d15"),
            (long.d_60m, short.d_60m, "d60"),
            (long.acceleration_atr, short.acceleration_atr, "acc"),
            (long.efficiency, short.efficiency, "er"),
            (long.rvol_3, short.rvol_3, "rvol3"),
        ] {
            let (a, b) = (a.unwrap(), b.unwrap());
            assert!((a - b).abs() < 0.05 * a.abs().max(1.0), "{name}: {a} vs {b}");
        }
        assert!((long.roc_15m.unwrap() + short.roc_15m.unwrap()).abs() < 1e-9);
        assert_eq!(
            long.stage(&StageConfig::default()),
            short.stage(&StageConfig::default())
        );
    }

    #[test]
    fn forming_bar_excluded_and_features_sane() {
        let mut bars = uptrend(40);
        let before = compute_features(&bars, &FeatureConfig::default()).unwrap();
        assert!(before.efficiency.unwrap() > 0.9);
        assert!(before.rvol_3.unwrap() > 1.0);
        let mut forming = bars.last().unwrap().clone();
        forming.is_closed = false;
        forming.close = Decimal::from_f64_retain(50.0).unwrap();
        bars.push(forming);
        let after = compute_features(&bars, &FeatureConfig::default()).unwrap();
        assert_eq!(before.last_price, after.last_price);
        assert_eq!(before.roc_15m, after.roc_15m);
    }
}
