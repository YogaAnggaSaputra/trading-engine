//! End-to-end Adaptive Momentum wiring (Phase 2-5 runtime integration).
//!
//! This module is what makes the `momentum` crate actually drive runtime
//! decisions instead of only logging classifications:
//!
//! 1. **Funnel**: broad candidates are re-scored cross-sectionally with
//!    `discovery::score_universe` and ordered by `discovery::select_funnel`
//!    lane quotas (ignition/established/liquidity/rotation). The resulting
//!    order is the deep-probe order in `scan_opportunities`, so a freshly
//!    igniting small pair can outrank a slow large pair for the scarce
//!    deep/evaluated slots (anti-starvation, Gaby v2 §2.2). Rotation uses
//!    the last cycle each symbol occupied a funnel slot.
//! 2. **Entries**: for every evaluated symbol the three momentum entry
//!    evaluators (breakout continuation, momentum pullback,
//!    micro-consolidation breakout) run on closed 5m bars with the
//!    Early/Established/Exhausted classifier. An admitted signal
//!    (dedup + per-(symbol,side,setup) cooldown) becomes a
//!    `StrategySignal` and takes precedence over the legacy strategy
//!    suite for that symbol/cycle; the legacy suite remains the fallback
//!    when no momentum setup triggers, and every downstream gate
//!    (decision, EV, sizing feasibility, risk, exchange-native
//!    protection) still applies unchanged. Exhausted momentum emits
//!    nothing: it is a no-chase state, never a reversal signal.
//!
//! Honest limits: at broad-funnel stage only 24h ticker data exists for
//! most symbols (no candles yet), so ignition inputs there are 24h
//! proxies (velocity/RS/range); true intraday ignition features are
//! computed at deep stage from candles and drive classification/entries.
//! Momentum signals are GradeB (65% risk probe, Opportunity mode only)
//! until backtest/paper validation promotes them.

use chrono::{DateTime, Duration, Utc};
use domain::{Candle, MarketRegime, Side, Symbol};
use momentum::discovery::{
    score_universe, select_funnel, FunnelQuotas, IgnitionWeights, Lane, RawIgnitionRow,
};
use momentum::entry::{
    evaluate_breakout, evaluate_micro, evaluate_pullback, setups_for_stage, BreakoutInput,
    EntryConfig, EntrySignal, MicroInput, PullbackInput, SetupKind,
};
use momentum::{compute_features, FeatureConfig, MomentumClass, StageConfig};
use opportunity::BroadScanCandidate;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use std::collections::HashMap;
use strategy::{SetupGrade, StrategySignal};

/// Lane + ignition score assigned to one funnel candidate.
#[derive(Debug, Clone, Copy)]
pub struct FunnelAssignment {
    pub lane: Lane,
    pub ignition: f64,
}

/// Reorder broad candidates by momentum funnel quotas.
///
/// Returns the reordered candidates (selected first, in lane-fill order,
/// then the unselected remainder in original broad-score order) and the
/// per-symbol lane/ignition assignment for logging and the evaluated mix.
pub fn funnel_reorder(
    candidates: Vec<BroadScanCandidate>,
    last_selected_cycle: &HashMap<String, u64>,
    quotas: FunnelQuotas,
) -> (Vec<BroadScanCandidate>, HashMap<String, FunnelAssignment>) {
    if candidates.is_empty() {
        return (candidates, HashMap::new());
    }
    let rows: Vec<RawIgnitionRow> = candidates
        .iter()
        .map(|c| {
            let vol = c.quote_volume_24h.to_f64().unwrap_or(1.0).max(1.0);
            let vol_log = vol.log10();
            RawIgnitionRow {
                symbol: c.symbol.as_str().to_string(),
                // 24h proxies until candles exist at deep stage.
                velocity15: c.price_change_pct_24h.abs(),
                abs_acceleration: c.relative_strength_vs_btc.abs(),
                rvol15: vol_log,
                volume_expansion_ln: c.volume_to_range_efficiency,
                atr_expansion: (c.price_change_pct_24h.abs() / 5.0).min(3.0),
                efficiency30: (c.relative_strength_vs_btc.abs() / 10.0).min(1.0),
                established: ((c.price_change_pct_24h.abs() / 12.0).min(1.0)
                    * (vol_log / 10.0).min(1.0))
                .clamp(0.0, 1.0),
                liquidity: ((vol_log - 6.0) / 4.0).clamp(0.0, 1.0),
                last_selected_cycle: last_selected_cycle.get(c.symbol.as_str()).copied(),
                feasible: Ok(()),
            }
        })
        .collect();
    let scored = score_universe(&rows, &IgnitionWeights::default());
    let ignition_by_symbol: HashMap<String, f64> =
        scored.iter().map(|c| (c.symbol.clone(), c.ignition)).collect();
    let selection = select_funnel(&scored, &quotas);
    let mut assignments: HashMap<String, FunnelAssignment> = HashMap::new();
    for sel in &selection {
        assignments.insert(
            sel.symbol.clone(),
            FunnelAssignment {
                lane: sel.lane,
                ignition: ignition_by_symbol.get(&sel.symbol).copied().unwrap_or(0.0),
            },
        );
    }
    let mut by_symbol: HashMap<String, BroadScanCandidate> = candidates
        .into_iter()
        .map(|c| (c.symbol.as_str().to_string(), c))
        .collect();
    let mut ordered: Vec<BroadScanCandidate> = Vec::with_capacity(by_symbol.len());
    for sel in &selection {
        if let Some(c) = by_symbol.remove(&sel.symbol) {
            ordered.push(c);
        }
    }
    // Unselected remainder keeps broad-score order (fallback pool).
    let mut rest: Vec<BroadScanCandidate> = by_symbol.into_values().collect();
    rest.sort_by(|a, b| {
        b.broad_activity_score
            .partial_cmp(&a.broad_activity_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    ordered.extend(rest);
    (ordered, assignments)
}

fn dec(v: f64) -> Decimal {
    Decimal::from_f64_retain(v).unwrap_or(Decimal::ZERO)
}

fn f(d: Decimal) -> f64 {
    d.to_f64().unwrap_or(0.0)
}

/// Outcome of running the momentum entry evaluators for one symbol.
#[derive(Debug, Clone)]
pub struct MomentumEntryOutcome {
    pub class: MomentumClass,
    pub side: Option<Side>,
    pub signal: Option<EntrySignal>,
    /// Per-setup no-trade reason codes when nothing triggered.
    pub rejections: Vec<(SetupKind, &'static str)>,
}

/// Run classifier + three entry evaluators on closed 5m bars.
///
/// Structure inputs are derived deterministically from the bars:
/// breakout edge = prior 30m Donchian edge (excluding last bar),
/// pullback from impulse/pullback ATR features + last-bar micro trigger,
/// micro box = last 15m range with volume dry-up/expansion ratios.
pub fn evaluate_momentum_entries(
    symbol: &Symbol,
    candles: &[Candle],
    now_ms: i64,
) -> Option<MomentumEntryOutcome> {
    let features = compute_features(candles, &FeatureConfig::default())?;
    let mut class = features.stage(&StageConfig::default());
    // Impulse-peak class memory: on 5m bars the classifier decays to
    // None during a pullback/box pause (backtest: 0 of 11,572 pullback
    // candidates classified Early/Established at resume), making two
    // setups dead code. If the current bar is None but the same side
    // was Early/Established within the last 30m, evaluate setups with
    // that remembered class. Exhausted is never remembered away: a
    // current Exhausted reading stands.
    if class == MomentumClass::None {
        let closed_count = candles.iter().filter(|c| c.is_closed).count();
        for back in 1..=6usize {
            if closed_count <= back + 12 {
                break;
            }
            let prefix = &candles[..candles.len() - back];
            if let Some(pf) = compute_features(prefix, &FeatureConfig::default()) {
                let pc = pf.stage(&StageConfig::default());
                if matches!(pc, MomentumClass::Early | MomentumClass::Established)
                    && pf.side == features.side
                {
                    class = pc;
                    break;
                }
            }
        }
    }
    let side = features.side;
    let mut outcome = MomentumEntryOutcome {
        class,
        side,
        signal: None,
        rejections: Vec::new(),
    };
    let Some(side) = side else {
        return Some(outcome);
    };
    if setups_for_stage(class).is_empty() {
        return Some(outcome);
    }
    let closed: Vec<&Candle> = candles.iter().filter(|c| c.is_closed).collect();
    if closed.len() < 12 || features.atr <= 0.0 {
        return Some(outcome);
    }
    let s = match side {
        Side::Long => 1.0,
        Side::Short => -1.0,
    };
    let price = features.last_price;
    let atr = features.atr;
    let cfg = EntryConfig::default();
    let sym = symbol.as_str();

    // --- Breakout continuation: prior 6 bars (30m) Donchian edge.
    let prior = &closed[closed.len() - 7..closed.len() - 1];
    let edge = prior
        .iter()
        .map(|c| s * f(if side == Side::Long { c.high } else { c.low }))
        .fold(f64::MIN, f64::max)
        * s;
    let prior_hi = prior.iter().map(|c| f(c.high)).fold(f64::MIN, f64::max);
    let prior_lo = prior.iter().map(|c| f(c.low)).fold(f64::MAX, f64::min);
    let breakout = evaluate_breakout(
        sym,
        side,
        &BreakoutInput {
            class,
            price,
            range_edge: edge,
            range_width_atr: (prior_hi - prior_lo) / atr,
            rvol5: features.rvol_5.unwrap_or(0.0),
            efficiency30: features.efficiency.unwrap_or(0.0),
            atr5: atr,
        },
        now_ms,
        &cfg,
    );

    // --- Momentum pullback (Established only, enforced by evaluator).
    let impulse_atr = features.move_atr.unwrap_or(0.0);
    let pullback_depth = features.pullback_atr.unwrap_or(0.0);
    let retrace = if impulse_atr > 0.0 {
        (pullback_depth / impulse_atr).clamp(0.0, 1.5)
    } else {
        1.5
    };
    let last = closed[closed.len() - 1];
    let prev = closed[closed.len() - 2];
    let micro_trigger = if side == Side::Long {
        f(prev.high)
    } else {
        f(prev.low)
    };
    let pullback_extreme = closed[closed.len() - 6..]
        .iter()
        .map(|c| s * f(if side == Side::Long { c.low } else { c.high }))
        .fold(f64::MAX, f64::min)
        * s;
    let counter_volume_ratio = {
        let qv = |c: &Candle| f(c.quote_volume);
        let recent: f64 = closed[closed.len() - 3..].iter().map(|c| qv(c)).sum();
        let earlier: f64 = closed[closed.len() - 9..closed.len() - 3]
            .iter()
            .map(|c| qv(c))
            .sum();
        if earlier > 0.0 {
            (recent / 3.0) / (earlier / 6.0)
        } else {
            1.0
        }
    };
    let pullback = evaluate_pullback(
        sym,
        side,
        &PullbackInput {
            class,
            price,
            impulse_atr,
            retrace_frac: retrace,
            pullback_depth_atr: pullback_depth,
            counter_volume_ratio,
            micro_trigger,
            pullback_extreme,
            acceleration_atr: features.acceleration_atr.unwrap_or(0.0),
            atr5: atr,
        },
        now_ms,
        &cfg,
    );

    // --- Micro-consolidation breakout: last 3 bars (15m) box before last.
    let box_bars = &closed[closed.len() - 4..closed.len() - 1];
    let box_hi = box_bars.iter().map(|c| f(c.high)).fold(f64::MIN, f64::max);
    let box_lo = box_bars.iter().map(|c| f(c.low)).fold(f64::MAX, f64::min);
    let (box_edge, box_opposite) = if side == Side::Long {
        (box_hi, box_lo)
    } else {
        (box_lo, box_hi)
    };
    let box_vol: f64 = box_bars.iter().map(|c| f(c.quote_volume)).sum::<f64>() / 3.0;
    let impulse_vol: f64 = closed[closed.len() - 10..closed.len() - 4]
        .iter()
        .map(|c| f(c.quote_volume))
        .sum::<f64>()
        / 6.0;
    let micro = evaluate_micro(
        sym,
        side,
        &MicroInput {
            class,
            price,
            impulse_atr,
            box_width_atr: (box_hi - box_lo) / atr,
            box_minutes: 15.0,
            box_volume_ratio: if impulse_vol > 0.0 {
                box_vol / impulse_vol
            } else {
                1.0
            },
            break_volume_ratio: if box_vol > 0.0 {
                f(last.quote_volume) / box_vol
            } else {
                0.0
            },
            box_edge,
            box_opposite_edge: box_opposite,
            retrace_frac: retrace.min(1.0),
            atr5: atr,
        },
        now_ms,
        &cfg,
    );

    for (setup, result) in [
        (SetupKind::BreakoutContinuation, breakout),
        (SetupKind::MomentumPullback, pullback),
        (SetupKind::MicroConsolidationBreakout, micro),
    ] {
        if !momentum::entry::stage_allows_setup(class, setup) {
            continue;
        }
        match result {
            Ok(signal) => {
                outcome.signal = Some(signal);
                return Some(outcome);
            }
            Err(reason) => outcome.rejections.push((setup, reason.as_str())),
        }
    }
    Some(outcome)
}

/// Convert an admitted momentum entry into the host `StrategySignal` so
/// decision/EV/sizing/risk/protection gates apply unchanged. GradeB
/// until validated: 65% risk probe, Opportunity mode only.
pub fn momentum_strategy_signal(
    symbol: &Symbol,
    entry: &EntrySignal,
    regime: MarketRegime,
    now: DateTime<Utc>,
) -> StrategySignal {
    let (confidence, confluence) = match entry.momentum_class {
        MomentumClass::Established => (68.0, 68.0),
        MomentumClass::Early => (62.0, 60.0),
        _ => (55.0, 56.0),
    };
    StrategySignal {
        strategy_id: format!("momentum_{}", entry.setup.as_str()),
        symbol: symbol.clone(),
        side: entry.side,
        regime,
        entry_price: dec(entry.entry_price),
        suggested_hard_sl: dec(entry.sl_reference),
        confidence_0_100: confidence,
        signal_expires_at: now + Duration::milliseconds((entry.expiry_ms - entry.created_ms).max(60_000)),
        max_hold_secs: 4 * 3600,
        max_z_overextension: 2.5,
        rationale: format!(
            "adaptive momentum {} {} stage={} trigger={:.8} dist={:.2}ATR signal_id={}",
            entry.setup.as_str(),
            entry.side,
            entry.momentum_class.as_str(),
            entry.trigger_price,
            entry.distance_from_trigger_atr,
            entry.signal_id
        ),
        setup_grade: SetupGrade::GradeB,
        confluence_score_0_100: confluence,
        confluence_factors: vec![
            format!("momentum_stage:{}", entry.momentum_class.as_str()),
            format!("setup:{}", entry.setup.as_str()),
        ],
        consensus_count: 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use domain::Timeframe;

    fn candle(i: usize, open: f64, high: f64, low: f64, close: f64, qv: f64) -> Candle {
        let t = Utc.timestamp_opt(1_700_000_000 + (i as i64) * 300, 0).unwrap();
        Candle {
            symbol: Symbol::new("TESTUSDT"),
            timeframe: Timeframe::M5,
            open_time: t,
            close_time: t,
            open: dec(open),
            high: dec(high),
            low: dec(low),
            close: dec(close),
            volume: dec(qv / close),
            quote_volume: dec(qv),
            trades: 10,
            is_closed: true,
        }
    }

    fn candidate(sym: &str, chg: f64, vol: f64, rs: f64) -> BroadScanCandidate {
        BroadScanCandidate {
            symbol: Symbol::new(sym),
            last_price: dec(100.0),
            price_change_pct_24h: chg,
            quote_volume_24h: dec(vol),
            relative_strength_vs_btc: rs,
            volume_to_range_efficiency: 2.0,
            broad_activity_score: vol.log10(),
        }
    }

    #[test]
    fn funnel_ignition_lane_surfaces_fresh_mover_over_slow_major() {
        let mut cands: Vec<BroadScanCandidate> = (0..30)
            .map(|i| candidate(&format!("SLOW{i}USDT"), 0.5, 5.0e8, 0.1))
            .collect();
        cands.push(candidate("IGNITEUSDT", 14.0, 3.0e7, 12.0));
        let quotas = FunnelQuotas {
            ignition: 5,
            established: 5,
            liquidity: 5,
            rotation: 5,
        };
        let (ordered, assignments) = funnel_reorder(cands, &HashMap::new(), quotas);
        let pos = ordered
            .iter()
            .position(|c| c.symbol.as_str() == "IGNITEUSDT")
            .unwrap();
        assert!(pos < 5, "igniting pair must enter ignition lane, pos={pos}");
        assert_eq!(assignments["IGNITEUSDT"].lane, Lane::Ignition);
        assert_eq!(ordered.len(), 31);
    }

    #[test]
    fn funnel_rotation_prefers_longest_unseen() {
        let cands: Vec<BroadScanCandidate> = (0..10)
            .map(|i| candidate(&format!("P{i}USDT"), 1.0, 1.0e8, 0.5))
            .collect();
        let mut last: HashMap<String, u64> = (0..10)
            .map(|i| (format!("P{i}USDT"), 100u64))
            .collect();
        last.remove("P7USDT");
        let quotas = FunnelQuotas {
            ignition: 0,
            established: 0,
            liquidity: 0,
            rotation: 1,
        };
        let (ordered, assignments) = funnel_reorder(cands, &last, quotas);
        assert_eq!(ordered[0].symbol.as_str(), "P7USDT");
        assert_eq!(assignments["P7USDT"].lane, Lane::Rotation);
    }

    #[test]
    fn exhausted_or_flat_series_emits_no_entry() {
        // Flat series: no momentum side / None class, no signal.
        let bars: Vec<Candle> = (0..60)
            .map(|i| candle(i, 100.0, 100.05, 99.95, 100.0, 1000.0))
            .collect();
        let out = evaluate_momentum_entries(&Symbol::new("TESTUSDT"), &bars, 1_700_100_000_000)
            .unwrap();
        assert!(out.signal.is_none());
    }

    #[test]
    fn steady_uptrend_classifies_and_evaluates_setups() {
        let mut price = 100.0;
        let bars: Vec<Candle> = (0..80)
            .map(|i| {
                let open = price;
                // Quiet base, then an accelerating ignition leg.
                price *= if i < 62 { 1.0003 } else { 1.006 };
                let qv = if i < 62 { 1000.0 } else { 4000.0 };
                candle(i, open, price * 1.002, open * 0.998, price, qv)
            })
            .collect();
        let out = evaluate_momentum_entries(&Symbol::new("TESTUSDT"), &bars, 1_700_100_000_000)
            .unwrap();
        assert_eq!(out.side, Some(Side::Long));
        assert!(matches!(
            out.class,
            MomentumClass::Early | MomentumClass::Established | MomentumClass::Exhausted
        ));
        // Either a signal or explicit per-setup rejection reasons: never silent.
        assert!(out.signal.is_some() || !out.rejections.is_empty() || out.class == MomentumClass::Exhausted);
        if let Some(sig) = &out.signal {
            assert_eq!(sig.side, Side::Long);
            assert!(sig.sl_reference < sig.entry_price);
            let host = momentum_strategy_signal(
                &Symbol::new("TESTUSDT"),
                sig,
                MarketRegime::Trending,
                Utc::now(),
            );
            assert!(host.strategy_id.starts_with("momentum_"));
            assert_eq!(host.setup_grade, SetupGrade::GradeB);
        }
    }

    #[test]
    fn downtrend_mirror_evaluates_short_side() {
        let mut price = 100.0;
        let bars: Vec<Candle> = (0..80)
            .map(|i| {
                let open = price;
                price *= if i < 62 { 0.9997 } else { 0.994 };
                let qv = if i < 62 { 1000.0 } else { 4000.0 };
                candle(i, open, open * 1.002, price * 0.998, price, qv)
            })
            .collect();
        let out = evaluate_momentum_entries(&Symbol::new("TESTUSDT"), &bars, 1_700_100_000_000)
            .unwrap();
        assert_eq!(out.side, Some(Side::Short));
        if let Some(sig) = &out.signal {
            assert_eq!(sig.side, Side::Short);
            assert!(sig.sl_reference > sig.entry_price);
        }
    }
}
