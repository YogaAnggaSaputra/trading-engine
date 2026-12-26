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
//! 2. **Trend lane**: liquid pairs with a strong one-way 24h move still at
//!    its extreme are probed first, whatever their broad score.
//! 3. **Entries and exits**: `momentum::trend` decides on closed 1h bars;
//!    this module adapts it to the host signal, TP plan, timing and exit
//!    types. Mode, cost, risk, sizing and exchange-native protection gates
//!    all still apply. The former 5m setups were removed: they lost money
//!    before costs (docs/BACKTEST-RUN3-GROSS-EDGE.md).

use chrono::{DateTime, Utc};
use domain::{
    ExitMechanism, MarketRegime, OperationalMode, Position, Side, Symbol, ThesisHealth, TpPlan,
    TradeThesis,
};
use entry_intelligence::{EntryTimingAssessment, EntryTimingVerdict};
use momentum::discovery::{
    score_universe, select_funnel, FunnelQuotas, IgnitionWeights, Lane, RawIgnitionRow,
};
use momentum::trend::{TrendConfig, TrendSignal};
use opportunity::BroadScanCandidate;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use std::collections::HashMap;
use strategy::{SetupGrade, StrategySignal, TREND_BREAKOUT_STRATEGY_ID};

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

/// Fixed placeholders for Kelly sizing and the cost gate instead of the
/// uncalibrated 5m scenario model. They came from Run 4, which Run 9 later
/// corrected; over all 6 ATR signals of 2020-2026 the measured values are 36%
/// winners, payoff 1.78, gross +0.014R. Kept unchanged so the virtual run
/// sizes trades exactly as simulated; they must never justify live entries.
pub const TREND_WIN_PROB: f64 = 0.37;
pub const TREND_PAYOFF: f64 = 1.75;
pub const TREND_GROSS_EDGE_R: f64 = 0.065;

/// Net expectancy in R after round-trip cost; <= 0 means costs eat the edge.
pub fn trend_net_ev_r(roundtrip_cost_bps: f64, sl_dist_bps: f64) -> f64 {
    if sl_dist_bps <= 0.0 {
        return -1.0;
    }
    TREND_GROSS_EDGE_R - roundtrip_cost_bps / sl_dist_bps
}

pub fn trend_strategy_signal(
    symbol: &Symbol,
    t: &TrendSignal,
    regime: MarketRegime,
) -> StrategySignal {
    let cfg = TrendConfig::default();
    StrategySignal {
        strategy_id: TREND_BREAKOUT_STRATEGY_ID.into(),
        symbol: symbol.clone(),
        side: t.side,
        regime,
        entry_price: dec(t.entry_price).round_dp(10),
        suggested_hard_sl: dec(t.hard_sl).round_dp(10),
        confidence_0_100: 60.0,
        signal_expires_at: DateTime::from_timestamp_millis(t.bar_close_ms + cfg.max_signal_age_ms)
            .unwrap_or_else(Utc::now),
        max_hold_secs: cfg.max_hold_secs,
        max_z_overextension: f64::MAX,
        rationale: format!(
            "96h breakout {}: 24h move {:.1} ATR, volume {:.1}x, rank {:.2}, stop {} ATR(1h) trailing",
            t.side, t.move_atr, t.volume_ratio, t.rank, cfg.stop_atr
        ),
        setup_grade: SetupGrade::GradeB,
        confluence_score_0_100: 60.0,
        confluence_factors: vec![
            format!("move_atr:{:.1}", t.move_atr),
            format!("volume_ratio:{:.1}", t.volume_ratio),
        ],
        consensus_count: 1,
    }
}

/// Exits come from the trailing stop. The resting exchange take-profit is
/// only a windfall ceiling at 10R (never below 10% of entry for shorts).
pub fn trend_tp_plan(sig: &StrategySignal) -> TpPlan {
    let far = (sig.entry_price - sig.suggested_hard_sl) * Decimal::from(10);
    let price = (sig.entry_price + far)
        .max(sig.entry_price * Decimal::new(1, 1))
        .round_dp(10);
    TpPlan {
        tp1_price: price,
        tp1_close_pct: Decimal::from(100),
        tp1_first_passage_prob: 0.01,
        tp2_price: price,
        tp2_close_pct: Decimal::ZERO,
        tp2_first_passage_prob: 0.01,
        tp3_price: price,
        tp3_close_pct: Decimal::ZERO,
        tp3_first_passage_prob: 0.01,
        expected_rr: dec(TREND_PAYOFF).round_dp(2),
    }
}

/// Entry timing for a trend signal: the no-chase rules already ran on the
/// signal itself, so only expiry and a shock against the trade reject here.
pub fn trend_entry_timing(
    sig: &StrategySignal,
    adverse_shock: bool,
    now: DateTime<Utc>,
) -> EntryTimingAssessment {
    let (verdict, reason) = if now > sig.signal_expires_at {
        (EntryTimingVerdict::RejectSignalExpired, "trend signal expired")
    } else if adverse_shock {
        (EntryTimingVerdict::RejectTrapOrShock, "market shock against the trend side")
    } else {
        (EntryTimingVerdict::ExecuteNow, "trend breakout within its no-chase window")
    };
    let thesis = (verdict == EntryTimingVerdict::ExecuteNow).then(|| TradeThesis {
        thesis_id: uuid::Uuid::new_v4(),
        strategy_id: sig.strategy_id.clone(),
        regime_at_entry: sig.regime,
        rationale: sig.rationale.clone(),
        structural_invalidation_price: sig.suggested_hard_sl,
        min_momentum_score: 0.0,
        min_order_flow_alignment: -1.0,
        max_hold_secs: sig.max_hold_secs,
        created_at: now,
        current_health: ThesisHealth::Intact,
        invalidation_reasons: Vec::new(),
    });
    EntryTimingAssessment {
        verdict,
        ideal_entry_price: sig.entry_price,
        overextension_z: 0.0,
        reason: reason.into(),
        thesis,
    }
}

/// Exit decision for a trend position: stop, trail, ceiling, time limit and
/// the account-level emergencies. No 5m thesis/regime exits, which would cut
/// the few large winners this style lives on.
pub fn trend_exit(
    pos: &Position,
    mark: Decimal,
    mode: OperationalMode,
    portfolio_breached: bool,
    trail_crossed: bool,
    now: DateTime<Utc>,
) -> Option<(ExitMechanism, String)> {
    let beyond = |level: Decimal| match pos.side {
        Side::Long => mark <= level,
        Side::Short => mark >= level,
    };
    let ceiling_hit = match pos.side {
        Side::Long => mark >= pos.tp_plan.tp3_price,
        Side::Short => mark <= pos.tp_plan.tp3_price,
    };
    if beyond(pos.hard_sl) {
        Some((ExitMechanism::HardStopLoss, format!("Hard SL {} hit at {mark}", pos.hard_sl)))
    } else if mode == OperationalMode::Emergency {
        Some((ExitMechanism::EmergencyExit, "Emergency mode".into()))
    } else if portfolio_breached {
        Some((ExitMechanism::PortfolioRiskExit, "Portfolio drawdown limit".into()))
    } else if trail_crossed || beyond(pos.active_sl) {
        Some((ExitMechanism::AdaptiveTrailing, format!("Trailing stop hit at {mark}")))
    } else if ceiling_hit {
        Some((ExitMechanism::StaticR, format!("10R ceiling reached at {mark}")))
    } else if (now - pos.opened_at).num_seconds() > pos.thesis.max_hold_secs {
        Some((ExitMechanism::TimeBasedExit, "Max trend hold reached".into()))
    } else {
        None
    }
}

/// Move trend-lane symbols (strongest first, at most `max`) to the front of
/// the deep-probe order. Returns the lane.
pub fn promote_trend_lane(candidates: &mut Vec<BroadScanCandidate>, max: usize) -> Vec<Symbol> {
    let mut lane: Vec<(f64, Symbol)> = candidates
        .iter()
        .filter(|c| c.trend_score > 0.0)
        .map(|c| (c.trend_score, c.symbol.clone()))
        .collect();
    lane.sort_by(|a, b| b.0.total_cmp(&a.0));
    lane.truncate(max);
    let lane: Vec<Symbol> = lane.into_iter().map(|(_, s)| s).collect();
    candidates.sort_by_key(|c| lane.iter().position(|s| *s == c.symbol).unwrap_or(usize::MAX));
    lane
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(sym: &str, chg: f64, vol: f64, rs: f64) -> BroadScanCandidate {
        BroadScanCandidate {
            symbol: Symbol::new(sym),
            last_price: dec(100.0),
            price_change_pct_24h: chg,
            quote_volume_24h: dec(vol),
            relative_strength_vs_btc: rs,
            volume_to_range_efficiency: 2.0,
            broad_activity_score: vol.log10(),
            trend_score: 0.0,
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
    fn trend_lane_goes_first_strongest_first() {
        let mut cands: Vec<BroadScanCandidate> =
            (0..20).map(|i| candidate(&format!("SLOW{i}USDT"), 0.5, 5.0e8, 0.1)).collect();
        for (s, score) in [("AUSDT", 6.0), ("BUSDT", 12.0)] {
            let mut c = candidate(s, 12.0, 3.0e7, 10.0);
            c.trend_score = score;
            cands.push(c);
        }
        let lane = promote_trend_lane(&mut cands, 10);
        assert_eq!(lane, vec![Symbol::new("BUSDT"), Symbol::new("AUSDT")]);
        assert_eq!(cands[0].symbol.as_str(), "BUSDT");
        assert_eq!(cands[2].symbol.as_str(), "SLOW0USDT");
        assert_eq!(cands.len(), 22);
    }

    fn trend(side: Side) -> StrategySignal {
        let s = if side == Side::Long { 1.0 } else { -1.0 };
        trend_strategy_signal(
            &Symbol::new("TESTUSDT"),
            &TrendSignal {
                side, entry_price: 100.0, hard_sl: 100.0 - s * 15.0, atr: 6.0,
                move_atr: 8.0, volume_ratio: 3.0,
                bar_close_ms: Utc::now().timestamp_millis(),
                rank: 0.0,
            },
            MarketRegime::Trending,
        )
    }

    #[test]
    fn trend_plan_is_a_far_valid_ceiling_and_timing_respects_shock() {
        assert_eq!(trend_tp_plan(&trend(Side::Long)).tp1_price, dec(250.0));
        assert_eq!(trend_tp_plan(&trend(Side::Short)).tp1_price, dec(10.0), "short target stays positive");
        let sig = trend(Side::Long);
        let now = Utc::now();
        assert!(trend_entry_timing(&sig, false, now).thesis.is_some());
        assert_eq!(trend_entry_timing(&sig, true, now).verdict, EntryTimingVerdict::RejectTrapOrShock);
        let late = now + chrono::Duration::minutes(16);
        assert_eq!(trend_entry_timing(&sig, false, late).verdict, EntryTimingVerdict::RejectSignalExpired);
        assert!(trend_net_ev_r(14.0, 400.0) > 0.0 && trend_net_ev_r(30.0, 400.0) < 0.0);
    }

    #[test]
    fn trend_exit_only_on_stop_trail_time_or_account_limits() {
        for side in [Side::Long, Side::Short] {
            let sig = trend(side);
            let now = Utc::now();
            let mut pos = position::PositionLifecycleFsm::open_position(
                sig.symbol.clone(), side, sig.strategy_id.clone(), sig.entry_price,
                Decimal::ONE, Decimal::ONE, sig.suggested_hard_sl, trend_tp_plan(&sig),
                trend_entry_timing(&sig, false, now).thesis.unwrap(), Decimal::ZERO,
            );
            let ok = OperationalMode::Opportunity;
            let px = |r: i64| pos_px(&sig, r);
            let kind = |p: &Position, m, mode, br, cr, t| trend_exit(p, m, mode, br, cr, t).map(|e| e.0);
            assert_eq!(kind(&pos, px(5), ok, false, false, now), None, "winners keep running");
            assert_eq!(kind(&pos, px(-1), ok, false, false, now), Some(ExitMechanism::HardStopLoss));
            assert_eq!(kind(&pos, px(5), ok, false, true, now), Some(ExitMechanism::AdaptiveTrailing));
            assert_eq!(kind(&pos, px(1), ok, true, false, now), Some(ExitMechanism::PortfolioRiskExit));
            assert_eq!(kind(&pos, px(1), OperationalMode::Emergency, false, false, now), Some(ExitMechanism::EmergencyExit));
            let old = now + chrono::Duration::hours(73);
            assert_eq!(kind(&pos, px(1), ok, false, false, old), Some(ExitMechanism::TimeBasedExit));
            pos.active_sl = px(2);
            assert_eq!(kind(&pos, px(1), ok, false, false, now), Some(ExitMechanism::AdaptiveTrailing));
        }
    }

    fn pos_px(sig: &StrategySignal, r: i64) -> Decimal {
        sig.entry_price + (sig.entry_price - sig.suggested_hard_sl) * Decimal::from(r)
    }
}
