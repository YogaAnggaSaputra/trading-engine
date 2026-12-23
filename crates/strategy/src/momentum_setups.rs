//! Structure detectors for the three adaptive-momentum setups.
//!
//! `momentum::entry::evaluate_*` judges trigger/anti-chase/invalidation
//! economics from structural levels; this module finds those levels in
//! closed host candles (the host-structure job in Gaby's integration
//! assumptions) and feeds the evaluators. All three setups are symmetric
//! LONG/SHORT by construction (direction-sign space).
//!
//! Bar semantics follow Gaby v1 §4 (1m bars: 30-bar Donchian, 5-20 bar
//! micro box). With 5m bars the caller must scale `DetectorConfig` bar
//! counts / `bar_minutes`; thresholds themselves are ATR-relative.

use domain::{Candle, Side};
use momentum::bundle::MomentumFeatures;
use momentum::entry::{
    evaluate_breakout, evaluate_micro, evaluate_pullback, BreakoutInput, EntryConfig,
    EntrySignal, MicroInput, PullbackInput, SetupKind,
};
use momentum::momentum::MomentumClass;
use momentum::reasons::NoTradeReason;
use momentum::types::{bars_from_candles, side_sign, Bar};

pub use momentum::entry::{setups_for_stage, stage_allows_setup};

#[derive(Debug, Clone, Copy)]
pub struct DetectorConfig {
    pub entry: EntryConfig,
    pub bar_minutes: f64,
    pub breakout_lookback_bars: usize,
    pub pullback_lookback_bars: usize,
    pub micro_min_bars: usize,
    pub micro_max_bars: usize,
    pub micro_impulse_lookback_bars: usize,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            entry: EntryConfig::default(),
            bar_minutes: 1.0,
            breakout_lookback_bars: 30,
            pullback_lookback_bars: 60,
            micro_min_bars: 5,
            micro_max_bars: 20,
            micro_impulse_lookback_bars: 30,
        }
    }
}

/// Map an existing strategy id to its adaptive-momentum setup family
/// (AUDIT §9 Phase 4 re-mapping; existing strategies are reused, not
/// replaced). `None` for range/reversal strategies outside this scope.
pub fn existing_strategy_setup(strategy_id: &str) -> Option<SetupKind> {
    let base = strategy_id.strip_suffix("_pullback").unwrap_or(strategy_id);
    match base {
        "breakout_validated_v1" | "volatility_squeeze_expansion_v1" | "trend_continuation_v1" => {
            Some(SetupKind::BreakoutContinuation)
        }
        "momentum_pullback_v1" | "vwap_fvg_pullback_v1" => Some(SetupKind::MomentumPullback),
        "micro_consolidation_breakout_v1" => Some(SetupKind::MicroConsolidationBreakout),
        _ => None,
    }
}

/// Existing strategy ids appropriate to evaluate for a momentum stage.
pub fn existing_strategy_ids_for_stage(class: MomentumClass) -> &'static [&'static str] {
    match class {
        MomentumClass::Early => &[
            "breakout_validated_v1",
            "volatility_squeeze_expansion_v1",
        ],
        MomentumClass::Established => &[
            "trend_continuation_v1",
            "breakout_validated_v1",
            "momentum_pullback_v1",
            "vwap_fvg_pullback_v1",
            "volatility_squeeze_expansion_v1",
        ],
        MomentumClass::Exhausted | MomentumClass::None => &[],
    }
}

fn dir_edge(bars: &[Bar], s: f64) -> f64 {
    if s > 0.0 {
        bars.iter().map(|b| b.high).fold(f64::MIN, f64::max)
    } else {
        bars.iter().map(|b| b.low).fold(f64::MAX, f64::min)
    }
}

fn opp_edge(bars: &[Bar], s: f64) -> f64 {
    if s > 0.0 {
        bars.iter().map(|b| b.low).fold(f64::MAX, f64::min)
    } else {
        bars.iter().map(|b| b.high).fold(f64::MIN, f64::max)
    }
}

pub fn detect_breakout_continuation(
    symbol: &str,
    candles: &[Candle],
    features: &MomentumFeatures,
    class: MomentumClass,
    now_ms: i64,
    cfg: &DetectorConfig,
) -> Result<EntrySignal, NoTradeReason> {
    let bars = bars_from_candles(candles);
    let side = features.side.ok_or(NoTradeReason::NoMomentum)?;
    let s = side_sign(side);
    if bars.len() <= cfg.breakout_lookback_bars || features.atr <= 0.0 {
        return Err(NoTradeReason::InsufficientHistory);
    }
    let prior = &bars[bars.len() - 1 - cfg.breakout_lookback_bars..bars.len() - 1];
    let input = BreakoutInput {
        class,
        price: features.last_price,
        range_edge: dir_edge(prior, s),
        range_width_atr: (dir_edge(prior, s) - opp_edge(prior, s)).abs() / features.atr,
        rvol5: features.rvol_5.or(features.rvol_3).unwrap_or(0.0),
        efficiency30: features.efficiency.unwrap_or(0.0),
        atr5: features.atr,
    };
    evaluate_breakout(symbol, side, &input, now_ms, &cfg.entry)
}

pub fn detect_momentum_pullback(
    symbol: &str,
    candles: &[Candle],
    features: &MomentumFeatures,
    class: MomentumClass,
    now_ms: i64,
    cfg: &DetectorConfig,
) -> Result<EntrySignal, NoTradeReason> {
    let bars = bars_from_candles(candles);
    let side = features.side.ok_or(NoTradeReason::NoMomentum)?;
    let s = side_sign(side);
    if bars.len() < 10 || features.atr <= 0.0 {
        return Err(NoTradeReason::InsufficientHistory);
    }
    let start = bars.len().saturating_sub(cfg.pullback_lookback_bars);
    let window = &bars[start..];
    // Impulse extreme (directional close extreme) and its origin.
    let (extreme_idx, extreme) = window
        .iter()
        .enumerate()
        .max_by(|a, b| (s * a.1.close).partial_cmp(&(s * b.1.close)).unwrap())
        .map(|(i, b)| (i, b.close))
        .unwrap();
    if extreme_idx == 0 || extreme_idx >= window.len() - 1 {
        return Err(NoTradeReason::NoTrigger);
    }
    let origin = window[..extreme_idx]
        .iter()
        .map(|b| s * b.close)
        .fold(f64::MAX, f64::min);
    let impulse = s * extreme - origin;
    if impulse <= 0.0 {
        return Err(NoTradeReason::NoMomentum);
    }
    let pullback_bars = &window[extreme_idx + 1..];
    let pullback_extreme = if s > 0.0 {
        pullback_bars.iter().map(|b| b.low).fold(f64::MAX, f64::min)
    } else {
        pullback_bars.iter().map(|b| b.high).fold(f64::MIN, f64::max)
    };
    let depth = (s * extreme - s * pullback_extreme).max(0.0);
    let mean_qv = |bs: &[Bar]| {
        if bs.is_empty() {
            0.0
        } else {
            bs.iter().map(|b| b.quote_volume).sum::<f64>() / bs.len() as f64
        }
    };
    let impulse_qv = mean_qv(&window[..=extreme_idx]);
    let counter_ratio = if impulse_qv > 0.0 {
        mean_qv(pullback_bars) / impulse_qv
    } else {
        1.0
    };
    let prior_bar = &bars[bars.len() - 2];
    let input = PullbackInput {
        class,
        price: features.last_price,
        impulse_atr: impulse / features.atr,
        retrace_frac: depth / impulse,
        pullback_depth_atr: depth / features.atr,
        counter_volume_ratio: counter_ratio,
        micro_trigger: if s > 0.0 { prior_bar.high } else { prior_bar.low },
        pullback_extreme,
        acceleration_atr: features.acceleration_atr.unwrap_or(0.0),
        atr5: features.atr,
    };
    evaluate_pullback(symbol, side, &input, now_ms, &cfg.entry)
}

/// Micro-consolidation detector: after an impulse, a tight box
/// (height <= 0.8 ATR, 5-20 bars) with volume dry-up, ATR contraction
/// and directional drift (higher lows / lower highs), broken on volume
/// expansion. Tries box lengths longest-first, deterministically.
pub fn detect_micro_consolidation_breakout(
    symbol: &str,
    candles: &[Candle],
    features: &MomentumFeatures,
    class: MomentumClass,
    now_ms: i64,
    cfg: &DetectorConfig,
) -> Result<EntrySignal, NoTradeReason> {
    let bars = bars_from_candles(candles);
    let side = features.side.ok_or(NoTradeReason::NoMomentum)?;
    let s = side_sign(side);
    if features.atr <= 0.0 || bars.len() <= cfg.micro_min_bars + 2 {
        return Err(NoTradeReason::InsufficientHistory);
    }
    let break_bar = bars.last().unwrap();
    let mut last_err = NoTradeReason::NoTrigger;
    for k in (cfg.micro_min_bars..=cfg.micro_max_bars).rev() {
        if bars.len() <= k + 2 {
            continue;
        }
        let box_bars = &bars[bars.len() - 1 - k..bars.len() - 1];
        let box_edge = dir_edge(box_bars, s);
        let box_opp = opp_edge(box_bars, s);
        let box_width_atr = (box_edge - box_opp).abs() / features.atr;
        if box_width_atr > 0.8 {
            last_err = NoTradeReason::BoxTooWide;
            continue;
        }
        // Drift: second-half pullback extremes hold vs first half.
        let half = k / 2;
        let drift_ok = {
            let first = opp_edge(&box_bars[..half.max(1)], s);
            let second = opp_edge(&box_bars[half..], s);
            s * second >= s * first - 0.10 * features.atr
        };
        // ATR contraction inside the box.
        let mean_range = |bs: &[Bar]| {
            bs.iter().map(|b| b.high - b.low).sum::<f64>() / bs.len().max(1) as f64
        };
        let contraction_ok =
            mean_range(&box_bars[half..]) <= mean_range(&box_bars[..half.max(1)]) * 1.05;
        if !drift_ok || !contraction_ok {
            last_err = NoTradeReason::NoTrigger;
            continue;
        }
        // Impulse into the box.
        let impulse_start = (bars.len() - 1 - k).saturating_sub(cfg.micro_impulse_lookback_bars);
        let impulse_bars = &bars[impulse_start..bars.len() - 1 - k];
        if impulse_bars.is_empty() {
            continue;
        }
        let impulse_extreme = impulse_bars
            .iter()
            .map(|b| s * b.close)
            .fold(f64::MIN, f64::max);
        let impulse_origin = impulse_bars
            .iter()
            .map(|b| s * b.close)
            .fold(f64::MAX, f64::min);
        let impulse = impulse_extreme - impulse_origin;
        if impulse <= 0.0 {
            continue;
        }
        let box_mid = (box_edge + box_opp) / 2.0;
        let retrace_frac = ((impulse_extreme - s * box_mid) / impulse).max(0.0);
        let mean_qv = |bs: &[Bar]| {
            bs.iter().map(|b| b.quote_volume).sum::<f64>() / bs.len().max(1) as f64
        };
        let box_qv_median = momentum::features::median(
            &box_bars.iter().map(|b| b.quote_volume).collect::<Vec<_>>(),
        )
        .unwrap_or(0.0);
        let input = MicroInput {
            class,
            price: features.last_price,
            impulse_atr: impulse / features.atr,
            box_width_atr,
            box_minutes: k as f64 * cfg.bar_minutes,
            box_volume_ratio: if mean_qv(impulse_bars) > 0.0 {
                mean_qv(box_bars) / mean_qv(impulse_bars)
            } else {
                1.0
            },
            break_volume_ratio: if box_qv_median > 0.0 {
                break_bar.quote_volume / box_qv_median
            } else {
                0.0
            },
            box_edge,
            box_opposite_edge: box_opp,
            retrace_frac,
            atr5: features.atr,
        };
        match evaluate_micro(symbol, side, &input, now_ms, &cfg.entry) {
            Ok(signal) => return Ok(signal),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Evaluate every setup the stage allows, returning per-setup results so
/// the funnel log keeps an explicit reason for each rejection.
pub fn detect_momentum_setups(
    symbol: &str,
    candles: &[Candle],
    features: &MomentumFeatures,
    class: MomentumClass,
    now_ms: i64,
    cfg: &DetectorConfig,
) -> Vec<(SetupKind, Result<EntrySignal, NoTradeReason>)> {
    setups_for_stage(class)
        .iter()
        .map(|setup| {
            let result = match setup {
                SetupKind::BreakoutContinuation => {
                    detect_breakout_continuation(symbol, candles, features, class, now_ms, cfg)
                }
                SetupKind::MomentumPullback => {
                    detect_momentum_pullback(symbol, candles, features, class, now_ms, cfg)
                }
                SetupKind::MicroConsolidationBreakout => {
                    detect_micro_consolidation_breakout(
                        symbol, candles, features, class, now_ms, cfg,
                    )
                }
            };
            (*setup, result)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use domain::{Symbol, Timeframe};
    use momentum::bundle::{compute_features, FeatureConfig};
    use rust_decimal::prelude::ToPrimitive;
    use rust_decimal::Decimal;

    fn candle(i: usize, open: f64, high: f64, low: f64, close: f64, qv: f64) -> Candle {
        let t = Utc.timestamp_opt(1_700_000_000 + (i as i64) * 60, 0).unwrap();
        Candle {
            symbol: Symbol::new("TESTUSDT"),
            timeframe: Timeframe::M1,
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

    /// Impulse 100 -> 110, tight dry box 109.7..110.2, volume break up.
    fn micro_long() -> Vec<Candle> {
        let mut bars = Vec::new();
        let mut price = 100.0;
        for i in 0..20 {
            let open = price;
            price += 0.5;
            bars.push(candle(i, open, price + 0.05, open - 0.05, price, 2_000.0));
        }
        // Box: higher lows, shrinking ranges, dry volume.
        for j in 0..10 {
            let low = 109.70 + j as f64 * 0.03;
            let high = 110.20 - j as f64 * 0.01;
            bars.push(candle(20 + j, 109.95, high, low, 110.0, 600.0));
        }
        bars.push(candle(30, 110.0, 110.45, 109.98, 110.40, 2_500.0));
        bars
    }

    fn mirror(bars: &[Candle]) -> Vec<Candle> {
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

    fn features_for(bars: &[Candle]) -> MomentumFeatures {
        let mut feat = compute_features(
            bars,
            &FeatureConfig {
                bar_minutes: 1.0,
                ..FeatureConfig::default()
            },
        )
        .unwrap();
        feat.atr = 1.0; // pin ATR so box width is 0.5 ATR in the fixture
        feat
    }

    #[test]
    fn micro_consolidation_detector_long_and_mirror_short() {
        let bars = micro_long();
        let feat = features_for(&bars);
        assert_eq!(feat.side, Some(Side::Long));
        let sig = detect_micro_consolidation_breakout(
            "TESTUSDT",
            &bars,
            &feat,
            MomentumClass::Established,
            0,
            &DetectorConfig::default(),
        )
        .unwrap();
        assert_eq!(sig.setup, SetupKind::MicroConsolidationBreakout);
        assert!(sig.sl_reference < sig.trigger_price);
        assert!(sig.distance_from_trigger_atr <= 0.25);

        let mirrored = mirror(&bars);
        let mfeat = features_for(&mirrored);
        assert_eq!(mfeat.side, Some(Side::Short));
        let msig = detect_micro_consolidation_breakout(
            "TESTUSDT",
            &mirrored,
            &mfeat,
            MomentumClass::Established,
            0,
            &DetectorConfig::default(),
        )
        .unwrap();
        assert_eq!(msig.side, Side::Short);
        assert!(msig.sl_reference > msig.trigger_price);
    }

    #[test]
    fn micro_rejects_wide_box_and_exhausted() {
        let mut bars = micro_long();
        // Blow the box wide.
        for c in bars.iter_mut().skip(20).take(10) {
            c.high = Decimal::from_f64_retain(112.0).unwrap();
            c.low = Decimal::from_f64_retain(108.0).unwrap();
        }
        let feat = features_for(&bars);
        assert!(detect_micro_consolidation_breakout(
            "TESTUSDT",
            &bars,
            &feat,
            MomentumClass::Established,
            0,
            &DetectorConfig::default(),
        )
        .is_err());
        let bars = micro_long();
        let feat = features_for(&bars);
        assert_eq!(
            detect_micro_consolidation_breakout(
                "TESTUSDT",
                &bars,
                &feat,
                MomentumClass::Exhausted,
                0,
                &DetectorConfig::default(),
            ),
            Err(NoTradeReason::ExhaustedNoChase)
        );
    }

    #[test]
    fn stage_mapping() {
        assert!(stage_allows_setup(
            MomentumClass::Early,
            SetupKind::BreakoutContinuation
        ));
        // Pullback accepts Early since 04f14e1 (classifier decays
        // during the pause on 5m bars; Established-only was dead).
        assert!(stage_allows_setup(
            MomentumClass::Early,
            SetupKind::MomentumPullback
        ));
        assert!(setups_for_stage(MomentumClass::Exhausted).is_empty());
        assert_eq!(
            existing_strategy_setup("momentum_pullback_v1"),
            Some(SetupKind::MomentumPullback)
        );
        assert_eq!(existing_strategy_setup("mean_reversion_range_v1"), None);
        assert!(existing_strategy_ids_for_stage(MomentumClass::Exhausted).is_empty());
    }
}
