//! Dynamic market discovery with an intraday ignition lane.
//!
//! Replaces 24h-only discovery + watchlist-first selection:
//! - Ignition score from intraday ROC/acceleration/RVOL (features.rs),
//!   normalised cross-sectionally by the caller via `robust_z_sigmoid`.
//! - The 500 -> 50 -> 10 -> 8 funnel sizes are unchanged; the 50 slots are
//!   filled by lane quotas so fresh candidates cannot starve.
//! - The absolute 25-50M quote-volume filter is replaced by liquidity
//!   requirements relative to the small-equity notional cap.

use crate::reasons::NoTradeReason;
use crate::types::clamp01;

/// Cross-sectionally normalised (0..1) ignition components for one symbol.
/// Caller computes each column over the whole universe with
/// `features::robust_z_sigmoid`, then zips rows back together.
/// Magnitudes only: discovery answers "where is movement", direction is
/// momentum.rs's job.
#[derive(Debug, Clone, Copy, Default)]
pub struct IgnitionComponents {
    pub velocity15: f64,    // s(|ROC15| / (atr_pct*sqrt(3)))
    pub acceleration: f64,  // s(|ACC|)
    pub rvol15: f64,        // s(relative volume, 15m vs median baseline)
    pub volume_expansion: f64, // s(d ln vol 5m)
    pub atr_expansion: f64, // s(fast/slow ATR)
    pub efficiency30: f64,  // s(directional efficiency 30m)
}

#[derive(Debug, Clone, Copy)]
pub struct IgnitionWeights {
    pub velocity15: f64,
    pub acceleration: f64,
    pub rvol15: f64,
    pub volume_expansion: f64,
    pub atr_expansion: f64,
    pub efficiency30: f64,
}

impl Default for IgnitionWeights {
    fn default() -> Self {
        // Sums to 1.0. Starting point for backtest sensitivity, not tuned.
        Self {
            velocity15: 0.25,
            acceleration: 0.20,
            rvol15: 0.20,
            volume_expansion: 0.15,
            atr_expansion: 0.10,
            efficiency30: 0.10,
        }
    }
}

pub fn ignition_score(c: &IgnitionComponents, w: &IgnitionWeights) -> f64 {
    clamp01(
        w.velocity15 * clamp01(c.velocity15)
            + w.acceleration * clamp01(c.acceleration)
            + w.rvol15 * clamp01(c.rvol15)
            + w.volume_expansion * clamp01(c.volume_expansion)
            + w.atr_expansion * clamp01(c.atr_expansion)
            + w.efficiency30 * clamp01(c.efficiency30),
    )
}

/// Execution-feasibility inputs for one symbol, measured against the cap.
#[derive(Debug, Clone, Copy)]
pub struct Feasibility {
    pub tradable: bool,
    pub data_age_ms: i64,
    pub spread_bps: f64,
    pub depth_25bps_quote: f64, // quote notional within +/-25bps of mid
    pub slippage_bps_at_cap: f64,
    pub quote_vol_24h: f64,
    pub min_notional: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct DiscoveryConfig {
    /// Small-equity tier notional cap (currency units). All liquidity
    /// requirements scale from this, not from absolute market size.
    pub cap_notional: f64,
    pub max_data_age_ms: i64,
    pub max_spread_bps: f64,
    pub max_slippage_bps_at_cap: f64,
    pub min_depth_multiple_of_cap: f64,
    pub min_quote_vol_24h_multiple_of_cap: f64,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            cap_notional: 100.0, // placeholder: host config must override
            max_data_age_ms: 10_000,
            max_spread_bps: 15.0,
            max_slippage_bps_at_cap: 8.0,
            min_depth_multiple_of_cap: 10.0,
            min_quote_vol_24h_multiple_of_cap: 200.0,
        }
    }
}

/// Hard vetoes only: genuinely binary execution feasibility. Signal quality
/// is ranking's job (ranking.rs) — nothing here judges whether a move is
/// "good", only whether an order of cap size could execute sanely.
pub fn check_feasibility(f: &Feasibility, cfg: &DiscoveryConfig) -> Result<(), NoTradeReason> {
    if !f.tradable {
        return Err(NoTradeReason::NotTradable);
    }
    if f.data_age_ms > cfg.max_data_age_ms {
        return Err(NoTradeReason::StaleData);
    }
    if f.min_notional > cfg.cap_notional {
        return Err(NoTradeReason::MinNotionalAboveCap);
    }
    if !(f.spread_bps.is_finite() && f.spread_bps <= cfg.max_spread_bps) {
        return Err(NoTradeReason::SpreadTooWide);
    }
    if !(f.depth_25bps_quote >= cfg.min_depth_multiple_of_cap * cfg.cap_notional) {
        return Err(NoTradeReason::InsufficientLiquidity);
    }
    if !(f.slippage_bps_at_cap.is_finite()
        && f.slippage_bps_at_cap <= cfg.max_slippage_bps_at_cap)
    {
        return Err(NoTradeReason::SlippageTooHigh);
    }
    if !(f.quote_vol_24h >= cfg.min_quote_vol_24h_multiple_of_cap * cfg.cap_notional) {
        return Err(NoTradeReason::QuoteVolumeTooLow);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Ignition,
    Established,
    Liquidity,
    Rotation,
}

#[derive(Debug, Clone)]
pub struct FunnelCandidate {
    pub symbol: String,
    pub ignition: f64,    // 0..1
    pub established: f64, // 0..1, e.g. ramp(D15) * ER, caller-defined
    pub liquidity: f64,   // 0..1, depth/spread/cost quality
    /// Cycle index when this symbol last occupied a funnel slot.
    /// `None` = never selected (oldest possible for rotation).
    pub last_selected_cycle: Option<u64>,
    pub feasible: Result<(), NoTradeReason>,
}

#[derive(Debug, Clone, Copy)]
pub struct FunnelQuotas {
    pub ignition: usize,
    pub established: usize,
    pub liquidity: usize,
    pub rotation: usize,
}

impl Default for FunnelQuotas {
    fn default() -> Self {
        // Sums to the existing 50-slot funnel stage.
        Self {
            ignition: 20,
            established: 15,
            liquidity: 10,
            rotation: 5,
        }
    }
}

impl FunnelQuotas {
    pub fn total(&self) -> usize {
        self.ignition + self.established + self.liquidity + self.rotation
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunnelSelection {
    pub symbol: String,
    pub lane: Lane,
}

/// Fill the funnel slots by lane quotas. Infeasible candidates never occupy
/// a slot. A symbol selected in one lane does not consume another lane's
/// quota. Leftover slots (a lane ran dry) backfill by ignition score so the
/// funnel stays full when the market offers enough feasible symbols.
/// Deterministic: ties break by symbol name.
pub fn select_funnel(
    candidates: &[FunnelCandidate],
    quotas: &FunnelQuotas,
) -> Vec<FunnelSelection> {
    let feasible: Vec<&FunnelCandidate> =
        candidates.iter().filter(|c| c.feasible.is_ok()).collect();
    let mut selected: Vec<FunnelSelection> = Vec::with_capacity(quotas.total());
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();

    let fill = |lane: Lane,
                    quota: usize,
                    key: &dyn Fn(&FunnelCandidate) -> f64,
                    selected: &mut Vec<FunnelSelection>,
                    taken: &mut std::collections::HashSet<String>| {
        let mut pool: Vec<&FunnelCandidate> = feasible
            .iter()
            .copied()
            .filter(|c| !taken.contains(c.symbol.as_str()))
            .collect();
        pool.sort_by(|a, b| {
            key(b)
                .partial_cmp(&key(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.symbol.cmp(&b.symbol))
        });
        for c in pool.into_iter().take(quota) {
            taken.insert(c.symbol.clone());
            selected.push(FunnelSelection {
                symbol: c.symbol.clone(),
                lane,
            });
        }
    };

    fill(Lane::Ignition, quotas.ignition, &|c| c.ignition, &mut selected, &mut taken);
    fill(Lane::Established, quotas.established, &|c| c.established, &mut selected, &mut taken);
    fill(Lane::Liquidity, quotas.liquidity, &|c| c.liquidity, &mut selected, &mut taken);
    // Rotation: longest-unseen first. Never-selected counts as cycle 0
    // seen at "minus infinity": encode age as -(last cycle), None = +inf age.
    fill(
        Lane::Rotation,
        quotas.rotation,
        &|c| match c.last_selected_cycle {
            None => f64::INFINITY,
            Some(cycle) => -(cycle as f64),
        },
        &mut selected,
        &mut taken,
    );
    // Backfill any dry lane's slots by ignition.
    let remaining = quotas.total().saturating_sub(selected.len());
    if remaining > 0 {
        fill(Lane::Ignition, remaining, &|c| c.ignition, &mut selected, &mut taken);
    }
    selected
}


/// Raw (unnormalised) ignition inputs for one symbol; `score_universe`
/// robust-normalises each column cross-sectionally. Magnitudes only.
#[derive(Debug, Clone)]
pub struct RawIgnitionRow {
    pub symbol: String,
    pub velocity15: f64,
    pub abs_acceleration: f64,
    pub rvol15: f64,
    pub volume_expansion_ln: f64,
    pub atr_expansion: f64,
    pub efficiency30: f64,
    pub established: f64,
    pub liquidity: f64,
    pub last_selected_cycle: Option<u64>,
    pub feasible: Result<(), NoTradeReason>,
}

/// Normalise + score the whole universe into funnel candidates ready for
/// `select_funnel`. This is the two-lane merge entry point the runtime
/// calls each cycle: ignition lane (this score) + established/liquidity/
/// rotation lanes inside `select_funnel`, deduped by symbol.
pub fn score_universe(rows: &[RawIgnitionRow], w: &IgnitionWeights) -> Vec<FunnelCandidate> {
    let col = |f: &dyn Fn(&RawIgnitionRow) -> f64| {
        crate::features::robust_z_sigmoid(&rows.iter().map(f).collect::<Vec<_>>())
    };
    let vel = col(&|r| r.velocity15);
    let acc = col(&|r| r.abs_acceleration);
    let rvol = col(&|r| r.rvol15);
    let dvol = col(&|r| r.volume_expansion_ln);
    let atrx = col(&|r| r.atr_expansion);
    let er = col(&|r| r.efficiency30);
    rows.iter()
        .enumerate()
        .map(|(i, r)| FunnelCandidate {
            symbol: r.symbol.clone(),
            ignition: ignition_score(
                &IgnitionComponents {
                    velocity15: vel[i],
                    acceleration: acc[i],
                    rvol15: rvol[i],
                    volume_expansion: dvol[i],
                    atr_expansion: atrx[i],
                    efficiency30: er[i],
                },
                w,
            ),
            established: crate::types::clamp01(r.established),
            liquidity: crate::types::clamp01(r.liquidity),
            last_selected_cycle: r.last_selected_cycle,
            feasible: r.feasible,
        })
        .collect()
}

/// Liquidity-quality score 0..1 from execution measurements (the
/// liquidity lane + ranking input). Spread/depth/slippage/funding/cost
/// are quality here; the binary floors live in `check_feasibility`.
/// Missing measurements (`None`) score neutral 0.5, never fabricated-good.
pub fn liquidity_quality(
    spread_bps: Option<f64>,
    depth_multiple_of_cap: Option<f64>,
    slippage_bps_at_cap: Option<f64>,
    funding_adverse_bps: Option<f64>,
    execution_cost_bps: Option<f64>,
) -> f64 {
    use crate::types::ramp;
    let parts = [
        spread_bps.map(|v| 1.0 - ramp(v, 1.0, 15.0)),
        depth_multiple_of_cap.map(|v| ramp(v, 10.0, 100.0)),
        slippage_bps_at_cap.map(|v| 1.0 - ramp(v, 0.0, 8.0)),
        funding_adverse_bps.map(|v| 1.0 - ramp(v, 0.0, 10.0)),
        execution_cost_bps.map(|v| 1.0 - ramp(v, 5.0, 35.0)),
    ];
    let sum: f64 = parts.iter().map(|p| p.unwrap_or(0.5)).sum();
    crate::types::clamp01(sum / parts.len() as f64)
}

/// Tiered cadence respecting the existing rate-limit history (Gaby v2 §5):
/// no new REST in the hot loop; data depth follows funnel tier.
#[derive(Debug, Clone, Copy)]
pub struct DiscoveryCadenceConfig {
    pub scan_cycle_ms: i64,
    pub funnel_size: usize,
    pub deep_size: usize,
    pub evaluated_size: usize,
    /// Minimum ignition-lane members among evaluated (v2 §2.2).
    pub min_ignition_evaluated: usize,
    /// WS stream budget: 1 aggregate ticker + kline for funnel +
    /// depth20 only for deep; remainder is rotation reserve.
    pub ws_stream_budget: usize,
    pub ws_depth_streams: usize,
    /// Minimum WS residence before a symbol is evicted, unless the
    /// challenger scores > `residence_challenger_multiple` x incumbent.
    pub ws_min_residence_ms: i64,
    pub residence_challenger_multiple: f64,
    pub max_subscribe_changes_per_minute: usize,
    /// Deep-probe budget shrinks when API weight utilisation is high.
    pub api_weight_soft_limit: f64,
    pub deep_size_under_weight_pressure: usize,
}

impl Default for DiscoveryCadenceConfig {
    fn default() -> Self {
        Self {
            scan_cycle_ms: 5_000,
            funnel_size: 50,
            deep_size: 10,
            evaluated_size: 8,
            min_ignition_evaluated: 3,
            ws_stream_budget: 60,
            ws_depth_streams: 10,
            ws_min_residence_ms: 60_000,
            residence_challenger_multiple: 1.5,
            max_subscribe_changes_per_minute: 20,
            api_weight_soft_limit: 0.55,
            deep_size_under_weight_pressure: 6,
        }
    }
}

impl DiscoveryCadenceConfig {
    pub fn deep_budget(&self, api_weight_utilisation: f64) -> usize {
        if api_weight_utilisation >= self.api_weight_soft_limit {
            self.deep_size_under_weight_pressure
        } else {
            self.deep_size
        }
    }

    /// WS eviction hysteresis: keep the incumbent until residence expires
    /// or a challenger is decisively hotter.
    pub fn should_evict_incumbent(
        &self,
        incumbent_score: f64,
        challenger_score: f64,
        residence_ms: i64,
    ) -> bool {
        residence_ms >= self.ws_min_residence_ms
            || challenger_score > self.residence_challenger_multiple * incumbent_score.max(0.0)
    }
}

/// Pick the evaluated set from funnel selections, guaranteeing at least
/// `min_ignition` ignition-lane members when available (anti-starvation,
/// v2 §2.2). `ranked_symbols` is the caller's best-first order; lane
/// membership comes from `selection`.
pub fn select_evaluated_mix(
    selection: &[FunnelSelection],
    ranked_symbols: &[String],
    evaluated_size: usize,
    min_ignition: usize,
) -> Vec<String> {
    let lane_of = |sym: &str| selection.iter().find(|s| s.symbol == sym).map(|s| s.lane);
    let mut out: Vec<String> = Vec::new();
    // Reserve ignition slots first, in ranked order.
    for sym in ranked_symbols {
        if out.len() >= min_ignition.min(evaluated_size) {
            break;
        }
        if lane_of(sym) == Some(Lane::Ignition) && !out.contains(sym) {
            out.push(sym.clone());
        }
    }
    for sym in ranked_symbols {
        if out.len() >= evaluated_size {
            break;
        }
        if !out.contains(sym) {
            out.push(sym.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(symbol: &str, ignition: f64, established: f64, liquidity: f64) -> FunnelCandidate {
        FunnelCandidate {
            symbol: symbol.to_string(),
            ignition,
            established,
            liquidity,
            last_selected_cycle: Some(100),
            feasible: Ok(()),
        }
    }

    #[test]
    fn ignition_weights_sum_and_bounds() {
        let w = IgnitionWeights::default();
        let sum = w.velocity15 + w.acceleration + w.rvol15 + w.volume_expansion
            + w.atr_expansion + w.efficiency30;
        assert!((sum - 1.0).abs() < 1e-12);
        let hot = IgnitionComponents {
            velocity15: 1.0,
            acceleration: 1.0,
            rvol15: 1.0,
            volume_expansion: 1.0,
            atr_expansion: 1.0,
            efficiency30: 1.0,
        };
        assert!((ignition_score(&hot, &w) - 1.0).abs() < 1e-12);
        assert_eq!(ignition_score(&IgnitionComponents::default(), &w), 0.0);
    }

    #[test]
    fn feasibility_scales_with_cap_not_absolute_volume() {
        let cfg = DiscoveryConfig {
            cap_notional: 50.0,
            ..Default::default()
        };
        // A small pair: 24h volume 20k (far below the old 25M filter) but
        // deep and tight relative to a 50-unit cap -> feasible.
        let small_but_liquid = Feasibility {
            tradable: true,
            data_age_ms: 500,
            spread_bps: 4.0,
            depth_25bps_quote: 5_000.0,
            slippage_bps_at_cap: 2.0,
            quote_vol_24h: 20_000.0,
            min_notional: 5.0,
        };
        assert!(check_feasibility(&small_but_liquid, &cfg).is_ok());
        // Same pair, min-notional above cap -> hard block with named reason.
        let blocked = Feasibility {
            min_notional: 100.0,
            ..small_but_liquid
        };
        assert_eq!(
            check_feasibility(&blocked, &cfg),
            Err(NoTradeReason::MinNotionalAboveCap)
        );
    }

    #[test]
    fn funnel_quotas_prevent_watchlist_starvation() {
        // 60 established watchlist names with zero ignition, plus 5 fresh
        // igniting names. Watchlist-first would bury the fresh five;
        // quotas must surface all of them via the ignition lane.
        let mut cands: Vec<FunnelCandidate> = (0..60)
            .map(|i| cand(&format!("OLD{i:02}USDT"), 0.0, 0.9, 0.9))
            .collect();
        for i in 0..5 {
            cands.push(cand(&format!("NEW{i}USDT"), 0.95, 0.1, 0.5));
        }
        let sel = select_funnel(&cands, &FunnelQuotas::default());
        assert_eq!(sel.len(), 50);
        for i in 0..5 {
            assert!(
                sel.iter().any(|s| s.symbol == format!("NEW{i}USDT")),
                "fresh igniting symbol NEW{i} starved"
            );
        }
        // No duplicates.
        let mut names: Vec<&str> = sel.iter().map(|s| s.symbol.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), sel.len());
    }

    #[test]
    fn rotation_lane_picks_longest_unseen() {
        let quotas = FunnelQuotas {
            ignition: 0,
            established: 0,
            liquidity: 0,
            rotation: 2,
        };
        let mut a = cand("AUSDT", 0.5, 0.5, 0.5);
        a.last_selected_cycle = Some(90);
        let mut b = cand("BUSDT", 0.5, 0.5, 0.5);
        b.last_selected_cycle = None; // never seen
        let mut c = cand("CUSDT", 0.5, 0.5, 0.5);
        c.last_selected_cycle = Some(10);
        let sel = select_funnel(&[a, b, c], &quotas);
        let names: Vec<&str> = sel.iter().map(|s| s.symbol.as_str()).collect();
        assert_eq!(names, vec!["BUSDT", "CUSDT"]);
    }

    #[test]
    fn score_universe_and_evaluated_mix() {
        let rows: Vec<RawIgnitionRow> = (0..10)
            .map(|i| RawIgnitionRow {
                symbol: format!("S{i}USDT"),
                velocity15: i as f64,
                abs_acceleration: i as f64 * 0.1,
                rvol15: 1.0 + i as f64 * 0.2,
                volume_expansion_ln: i as f64 * 0.05,
                atr_expansion: 1.0,
                efficiency30: 0.5,
                established: 0.5,
                liquidity: 0.5,
                last_selected_cycle: Some(1),
                feasible: Ok(()),
            })
            .collect();
        let cands = score_universe(&rows, &IgnitionWeights::default());
        assert!(cands[9].ignition > cands[0].ignition);
        let sel = select_funnel(&cands, &FunnelQuotas::default());
        let ranked: Vec<String> = cands.iter().map(|c| c.symbol.clone()).collect();
        let evaluated = select_evaluated_mix(&sel, &ranked, 8, 3);
        assert_eq!(evaluated.len(), 8);
        let ignition_count = evaluated
            .iter()
            .filter(|s| {
                sel.iter()
                    .find(|x| &x.symbol == *s)
                    .map(|x| x.lane == Lane::Ignition)
                    .unwrap_or(false)
            })
            .count();
        assert!(ignition_count >= 3, "ignition members {ignition_count}");
    }

    #[test]
    fn cadence_hysteresis_and_weight_budget() {
        let cfg = DiscoveryCadenceConfig::default();
        assert_eq!(cfg.deep_budget(0.2), 10);
        assert_eq!(cfg.deep_budget(0.8), 6);
        assert!(!cfg.should_evict_incumbent(0.5, 0.6, 10_000));
        assert!(cfg.should_evict_incumbent(0.5, 0.8, 10_000));
        assert!(cfg.should_evict_incumbent(0.5, 0.51, 61_000));
    }

    #[test]
    fn infeasible_never_occupies_slot() {
        let mut hot = cand("HOTUSDT", 1.0, 1.0, 1.0);
        hot.feasible = Err(NoTradeReason::SpreadTooWide);
        let sel = select_funnel(&[hot, cand("OKUSDT", 0.1, 0.1, 0.1)], &FunnelQuotas::default());
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].symbol, "OKUSDT");
    }
}
