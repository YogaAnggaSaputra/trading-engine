//! Shadow fixture injection: deterministic positive control for a
//! true-shadow soak.
//!
//! Purpose: prove that a candidate which passes discovery, the scan
//! filter, decision, sizing and the EV gate stops exactly at the
//! shadow gate (`ShadowEnter` / `SHADOW_MODE_ENTRY_BLOCKED`) with zero
//! order reservations, zero `place_order` calls and zero
//! margin/leverage mutations. Organic soak candidates may never reach
//! that gate (e.g. every candidate rejected at sizing), which leaves
//! the gate itself unproven; the fixture closes that evidence gap.
//!
//! Honesty rules (what makes this a fixture, not a fake):
//! - The fixture candidate is injected AFTER discovery, into the same
//!   candidate list, and runs through the SAME scan filter, freshness,
//!   analysis, timing, decision, sizing-feasibility, risk-gateway, EV
//!   and tournament code as an organic candidate. No gate is bypassed,
//!   relaxed or special-cased for it.
//! - Market-derived gate inputs are real: contract spec, prediction
//!   uncertainty/confidence, liquidity/spread, funding, equity, tier,
//!   losing streak and operational mode all come from live state. If
//!   they reject the fixture, the funnel records the rejecting stage
//!   and no `ShadowEnter` is claimed.
//! - The only synthetic inputs are the declared fixture signal itself
//!   (strategy id, side chosen from the real prediction, entry at the
//!   real market price, SL distance searched inside an ATR-plausible
//!   band, confluence at the Grade-A floor) — and every log record it
//!   produces is tagged `source=fixture` so organic statistics can
//!   exclude it.
//! - Exactly one fixture is injected per run. Selection probes (real
//!   gate functions evaluated before injection to pick a candidate
//!   that can honestly pass) are not injections; they are recorded in
//!   the fixture funnel. Once injected, the fixture is consumed
//!   whatever the tournament outcome.
//! - Config interlock (domain::config::validate): fixture injection
//!   is only valid with `shadow_mode=true` AND
//!   `momentum_entries_enabled=true`; every other combination is a
//!   startup error, so the fixture can never run live.
//!
//! Synthetic variant (`shadow_fixture_synthetic_enabled`, stricter
//! interlock: shadow+momentum+fixture): at Nano equity with a
//! streak-reduced cap the real SL window is mathematically empty
//! (fee-drag floor > sizing ceiling at min_notional 5), so no honest
//! real-spec fixture can reach the shadow gate. The synthetic
//! fixture therefore dry-sizes against a DECLARED simulated equity
//! and simulated min_notional, tagged `SYNTHETIC` in the signal,
//! decision attribution, funnel and dry-sizing evidence, with real
//! equity/spec recorded alongside. Everything else stays real:
//! market data, analysis, timing, decision incl. uncertainty, EV,
//! tournament and the shadow gate; streak/drawdown state is carried
//! into the simulated book unchanged. Real config, risk limits,
//! equity and specs are never mutated, exactly one injection per
//! run, and a runtime guard blocks any fixture contender from
//! execution if shadow mode is somehow off (fail-closed).

use chrono::{DateTime, Duration, Utc};
use domain::{ContractSpec, ContractStatus, MarketRegime, Side, Symbol};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use strategy::{SetupGrade, StrategySignal};

/// Strategy id carried by the fixture signal. Deliberately not a real
/// strategy name so no organic per-strategy statistic can absorb it.
pub const FIXTURE_STRATEGY_ID: &str = "shadow_fixture_injection";
/// Value of the `source` tag on every fixture log/evidence record.
pub const FIXTURE_SOURCE: &str = "fixture";
/// Declared synthetic confluence: exactly the Grade-A floor (72), not
/// a fabricated perfect score. Fused score still blends the real
/// prediction confidence, so the decision gate can still reject.
pub const FIXTURE_CONFLUENCE: f64 = 72.0;
/// Contract specs older than this are not fresh enough for a fixture
/// (matches the 6h periodic exchangeInfo refresh cadence).
pub const SPEC_MAX_AGE_MS: i64 = 6 * 3_600_000;
/// Fixture symbol's min_notional must sit at or below this fraction
/// of the tier's max affordable notional (safety margin, so sizing
/// is not decided by rounding at the cap edge).
pub const MIN_NOTIONAL_CAP_MARGIN: f64 = 0.80;
/// Maximum expensive fixture probes (analysis + gate search) per
/// selection cycle. Cheap eligibility (spec/scan/freshness) is
/// evaluated over the whole pool first; this cap applies only to
/// candidates that already passed those checks.
pub const MAX_FIXTURE_PROBES: usize = 24;
/// Tag carried by every synthetic-fixture record.
pub const SYNTHETIC_TAG: &str = "SYNTHETIC";
/// Declared simulated equity floor (USDT) for synthetic dry-sizing.
/// 14 stays inside the Nano tier (<15) so the tier/risk profile is
/// the same one the real account faces; only the equity magnitude
/// inside that tier is simulated. Never below real equity.
pub const SYNTHETIC_EQUITY_FLOOR_USDT: i64 = 14;
/// Declared simulated min_notional (USDT): the value that reopens
/// the SL window at a streak-reduced cap (see fixture_sl_window).
pub const SYNTHETIC_MIN_NOTIONAL_USDT: i64 = 1;

/// Declared simulated sizing context for the synthetic fixture.
/// Recorded verbatim in evidence; real values kept alongside so no
/// reader can mistake simulated sizing for real-account sizing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyntheticFixtureContext {
    pub tag: String,
    pub simulated_equity_usdt: Decimal,
    pub simulated_min_notional_usdt: Decimal,
    pub real_equity_usdt: Decimal,
    pub real_min_notional_usdt: Decimal,
}

impl SyntheticFixtureContext {
    pub fn new(real_equity_usdt: Decimal, real_min_notional_usdt: Decimal) -> Self {
        Self {
            tag: SYNTHETIC_TAG.into(),
            simulated_equity_usdt: synthetic_equity_usdt(real_equity_usdt),
            simulated_min_notional_usdt: Decimal::new(SYNTHETIC_MIN_NOTIONAL_USDT, 0),
            real_equity_usdt,
            real_min_notional_usdt,
        }
    }
    pub fn evidence(&self) -> serde_json::Value {
        serde_json::json!({
            "tag": self.tag,
            "synthetic": true,
            "simulated_equity_usdt": self.simulated_equity_usdt.to_string(),
            "simulated_min_notional_usdt": self.simulated_min_notional_usdt.to_string(),
            "real_equity_usdt": self.real_equity_usdt.to_string(),
            "real_min_notional_usdt": self.real_min_notional_usdt.to_string(),
            "note": "SYNTHETIC dry-sizing only: simulated equity/spec, real decision/uncertainty/EV/tournament/shadow gates, zero orders; not evidence the real account can size this entry",
        })
    }
}

/// Simulated equity: declared floor, never below real equity (a
/// larger real account is simulated as itself, only the spec's
/// min_notional is simulated then).
pub fn synthetic_equity_usdt(real_equity_usdt: Decimal) -> Decimal {
    real_equity_usdt.max(Decimal::new(SYNTHETIC_EQUITY_FLOOR_USDT, 0))
}

/// Simulated spec: clone of the real (fresh, trading, non-TradFi)
/// spec with ONLY min_notional replaced by the declared simulated
/// value. Tick/lot/min-qty/status/freshness stay exchange-real.
pub fn synthetic_spec(real: &ContractSpec) -> ContractSpec {
    let mut spec = real.clone();
    spec.min_notional = Decimal::new(SYNTHETIC_MIN_NOTIONAL_USDT, 0);
    spec
}

/// Runtime fail-closed predicate (defense in depth behind config
/// validation): synthetic fixture work is allowed only inside the
/// full shadow interlock.
pub fn synthetic_fixture_allowed(
    shadow_mode: bool,
    momentum_entries_enabled: bool,
    fixture_enabled: bool,
    synthetic_enabled: bool,
) -> bool {
    !synthetic_enabled || (shadow_mode && momentum_entries_enabled && fixture_enabled)
}

/// Shortlist fixture probes from the full pool.
///
/// Regression guard for the 2026-12-23 soak: the pool was truncated
/// to the first 24 symbols BEFORE eligibility checks, and those 24
/// were exactly 19 stale + 5 not-trading, so valid candidates later
/// in the pool were never probed and dry-sizing was unreachable.
/// Here every pool entry is cheap-checked in order until `limit`
/// eligible candidates are found or the pool is exhausted; blocked
/// entries examined along the way are returned with their reason for
/// funnel/histogram evidence. Order is preserved (ranked discovery
/// candidates first). Fail-closed: an entry is shortlisted only when
/// `block_reason` returns `None`; the caller still re-runs every
/// real gate on shortlisted candidates.
pub fn fixture_probe_shortlist<T, F>(
    pool: impl IntoIterator<Item = T>,
    limit: usize,
    mut block_reason: F,
) -> (Vec<T>, Vec<(T, &'static str)>)
where
    F: FnMut(&T) -> Option<&'static str>,
{
    let mut shortlist = Vec::new();
    let mut skipped = Vec::new();
    if limit == 0 {
        return (shortlist, skipped);
    }
    for item in pool {
        match block_reason(&item) {
            None => {
                shortlist.push(item);
                if shortlist.len() >= limit {
                    break;
                }
            }
            Some(reason) => skipped.push((item, reason)),
        }
    }
    (shortlist, skipped)
}

/// SL distance search band, in ATR multiples. The fixture SL must be
/// a plausible strategy stop for the symbol's current volatility,
/// not an arbitrary distance chosen only to satisfy sizing.
pub const SL_ATR_MIN_MULT: f64 = 0.8;
pub const SL_ATR_MAX_MULT: f64 = 2.5;

/// Deterministic per-run seed (FNV-1a over process start + pid). The
/// same run always yields the same fixture id; a new run gets a new
/// one, so soak reports can tell fixture records apart by run.
pub fn fixture_seed(started_at: DateTime<Utc>, pid: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&started_at.timestamp_millis().to_le_bytes());
    mix(&pid.to_le_bytes());
    mix(b"shadow-fixture");
    hash
}

pub fn fixture_id(seed: u64) -> String {
    format!("fixture-{seed:016x}")
}

/// One recorded funnel stage for the fixture (selection probe or
/// injected tournament run).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureFunnelStage {
    pub stage: String,
    pub passed: bool,
    pub detail: String,
}

impl FixtureFunnelStage {
    pub fn pass(stage: &str, detail: String) -> Self {
        Self { stage: stage.into(), passed: true, detail }
    }
    pub fn fail(stage: &str, detail: String) -> Self {
        Self { stage: stage.into(), passed: false, detail }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixtureStatus {
    /// Not yet injected; selection probes run each scan cycle.
    Pending,
    /// Injected into the tournament candidate list exactly once.
    Injected,
    /// Tournament finished (shadow-blocked or rejected downstream);
    /// the one-per-run fixture is consumed.
    Completed,
}

/// Per-run fixture state held by the runtime.
#[derive(Debug, Clone)]
pub struct ShadowFixtureState {
    pub seed: u64,
    pub fixture_id: String,
    pub status: FixtureStatus,
    /// Scan cycles in which selection probes ran without finding a
    /// candidate that honestly passes every gate.
    pub selection_attempts: u64,
    /// Funnel of the most recent selection probe round (per-stage
    /// rejection histogram is derived from this at persist time).
    pub last_selection_funnel: Vec<FixtureFunnelStage>,
    /// Injected candidate (set once, at injection).
    pub symbol: Option<Symbol>,
    pub side: Option<Side>,
    /// Declared fixture signal handed to the tournament loop.
    pub signal: Option<StrategySignal>,
    /// Funnel stages recorded for the injected run.
    pub funnel: Vec<FixtureFunnelStage>,
    pub outcome: Option<String>,
    /// Dry-sizing proof recorded at selection: fresh spec, market
    /// price at selection, Nano risk budget, qty vs min-qty and
    /// notional vs tier cap with its safety margin.
    pub dry_sizing: Option<serde_json::Value>,
    /// Legitimate decision features recorded at selection (real
    /// uncertainty/confidence/spread/cost/RR/funding/regime/class),
    /// proving the uncertainty gate was passed on data, not disabled.
    pub decision_features: Option<serde_json::Value>,
    /// Declared simulated sizing context when the synthetic variant
    /// injected this fixture; `None` for a real-spec fixture.
    pub synthetic: Option<SyntheticFixtureContext>,
}

impl ShadowFixtureState {
    pub fn new(started_at: DateTime<Utc>, pid: u32) -> Self {
        let seed = fixture_seed(started_at, pid);
        Self {
            seed,
            fixture_id: fixture_id(seed),
            status: FixtureStatus::Pending,
            selection_attempts: 0,
            last_selection_funnel: Vec::new(),
            symbol: None,
            side: None,
            signal: None,
            funnel: Vec::new(),
            outcome: None,
            dry_sizing: None,
            decision_features: None,
            synthetic: None,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.status == FixtureStatus::Pending
    }

    /// True when `sym` is the injected fixture candidate whose signal
    /// the tournament loop must use instead of organic strategies.
    pub fn is_injected_symbol(&self, sym: &Symbol) -> bool {
        self.status == FixtureStatus::Injected
            && self.symbol.as_ref() == Some(sym)
            && self.signal.is_some()
    }
}

/// Fixture symbol eligibility beyond the organic scan filter:
/// non-TradFi, `CONTRACT_TRADING`, fresh non-fallback spec, and
/// min_notional inside the tier cap with a safety margin. Returns a
/// block reason code, or `None` when eligible.
///
/// `specs_len < 100` outside paper mode means the full exchangeInfo
/// spec set never loaded (boot fetch failed and only configured
/// universe fallback specs exist), so spec values cannot be trusted
/// as exchange truth.
pub fn fixture_spec_block_reason(
    spec: Option<&ContractSpec>,
    specs_len: usize,
    specs_refresh_age_ms: i64,
    now: DateTime<Utc>,
    cap_notional_usdt: Decimal,
    paper_mode: bool,
) -> Option<&'static str> {
    let Some(sp) = spec else {
        return Some("FIXTURE_SPEC_MISSING");
    };
    if sp.requires_tradfi_agreement {
        return Some("FIXTURE_TRADFI_EXCLUDED");
    }
    if sp.status != ContractStatus::Trading {
        return Some("FIXTURE_CONTRACT_NOT_TRADING");
    }
    let spec_age_ms = (now - sp.updated_at).num_milliseconds();
    if specs_refresh_age_ms > SPEC_MAX_AGE_MS || spec_age_ms > SPEC_MAX_AGE_MS {
        return Some("FIXTURE_SPEC_STALE");
    }
    if specs_len < 100 && !paper_mode {
        return Some("FIXTURE_SPEC_FALLBACK_SUSPECT");
    }
    let cap = cap_notional_usdt.to_f64().unwrap_or(0.0);
    let min_notional = sp.min_notional.to_f64().unwrap_or(f64::MAX);
    if cap <= 0.0 || min_notional > cap * MIN_NOTIONAL_CAP_MARGIN {
        return Some("FIXTURE_MIN_NOTIONAL_TOO_CLOSE_TO_CAP");
    }
    None
}

/// Analytic feasible SL window (bps of entry) for fixture
/// construction, intersecting every hard bound BEFORE probing:
///
/// - ATR-plausible band `[0.8, 2.5] x ATR`
/// - decision fee-drag floor: `cost / sl <= 0.18` (with 5% margin)
/// - sizing hard minimum 0.15% (16 bps with margin)
/// - dry-sizing ceiling: a min-notional bump must stay inside the
///   real effective risk cap, i.e.
///   `min_notional * (sl + friction) / equity <= cap_pct`, so
///   `sl <= cap_pct * equity / min_notional - friction` (bps).
///
/// 2026-12-24 shortlist soak shape: equity 5.0124, streak 3 cap
/// 0.3375%, min_notional 5, cost >= 7 bps (maker+taker alone) gives
/// fee-drag floor >= 38.9 bps but sizing ceiling <= 26.8 bps — the
/// window is mathematically empty, so no SL construction can pass
/// both gates and waiting for streak decay was the only thing that
/// would change it. Recording the empty window explicitly (instead
/// of 58 opaque `sl_window` rejections with no dry-sizing record)
/// is the honest evidence; a symbol with a smaller min_notional
/// reopens the window, which is why shortlist ranking by
/// min_notional matters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixtureSlWindow {
    pub lo_bps: f64,
    pub hi_bps: f64,
    pub atr_lo_bps: f64,
    pub atr_hi_bps: f64,
    pub fee_drag_floor_bps: f64,
    pub sizing_ceiling_bps: f64,
}

impl FixtureSlWindow {
    pub fn feasible(&self) -> bool {
        self.lo_bps.is_finite() && self.hi_bps.is_finite() && self.lo_bps <= self.hi_bps
    }
    /// Width of the window; negative when infeasible (how far the
    /// bounds miss each other). Used to keep the closest attempt.
    pub fn margin_bps(&self) -> f64 {
        self.hi_bps - self.lo_bps
    }
}

pub fn fixture_sl_window(
    atr_pct: f64,
    total_cost_bps: f64,
    equity_usdt: f64,
    cap_pct: f64,
    min_notional_usdt: f64,
    friction_bps: f64,
) -> FixtureSlWindow {
    let atr_bps = if atr_pct.is_finite() && atr_pct > 0.0 {
        atr_pct * 10_000.0
    } else {
        0.0
    };
    let atr_lo_bps = atr_bps * SL_ATR_MIN_MULT;
    let atr_hi_bps = atr_bps * SL_ATR_MAX_MULT;
    let fee_drag_floor_bps = if total_cost_bps.is_finite() && total_cost_bps > 0.0 {
        total_cost_bps / 0.18 * 1.05
    } else {
        0.0
    };
    // cap_pct is % of equity; unit-risk budget in bps of notional:
    // (cap_pct/100 * equity / min_notional) * 10_000.
    let sizing_ceiling_bps = if equity_usdt > 0.0 && min_notional_usdt > 0.0 && cap_pct > 0.0 {
        cap_pct * equity_usdt / min_notional_usdt * 100.0
            - if friction_bps.is_finite() { friction_bps.max(0.0) } else { 0.0 }
    } else {
        f64::NEG_INFINITY
    };
    FixtureSlWindow {
        lo_bps: atr_lo_bps.max(fee_drag_floor_bps).max(16.0),
        hi_bps: atr_hi_bps.min(sizing_ceiling_bps),
        atr_lo_bps,
        atr_hi_bps,
        fee_drag_floor_bps,
        sizing_ceiling_bps,
    }
}

/// Deterministic SL-distance candidates (bps of entry) inside a
/// feasible window: exact lower bound first (the sizing-friendliest
/// legal distance), then 5 bps steps, exact upper bound last.
/// Empty when the window is infeasible.
pub fn fixture_sl_candidates_in_window(window: &FixtureSlWindow) -> Vec<f64> {
    if !window.feasible() {
        return Vec::new();
    }
    let mut out = vec![window.lo_bps];
    let mut v = (window.lo_bps / 5.0).ceil() * 5.0;
    while v < window.hi_bps && out.len() < 64 {
        if (v - window.lo_bps).abs() > f64::EPSILON {
            out.push(v);
        }
        v += 5.0;
    }
    if (window.hi_bps - *out.last().unwrap()).abs() > f64::EPSILON {
        out.push(window.hi_bps);
    }
    out
}

/// Deterministic SL-distance candidates (bps of entry) for the
/// fixture construction search: inside the ATR-plausible band,
/// above the decision fee-drag floor (`cost / sl <= 0.18`) and above
/// the sizing hard minimum (0.15%). Ascending, 5 bps steps. Empty
/// when the band cannot satisfy the floors — an honest infeasible
/// window, recorded in the funnel instead of worked around.
pub fn fixture_sl_candidates_bps(atr_pct: f64, total_cost_bps: f64) -> Vec<f64> {
    // No sizing ceiling: equity/cap/min_notional chosen so the
    // ceiling never binds (legacy ATR+fee-drag-only behaviour).
    let window = fixture_sl_window(atr_pct, total_cost_bps, 1e12, 100.0, 1.0, 0.0);
    fixture_sl_candidates_in_window(&window)
}

/// Rank eligible fixture probes by min_notional ascending (stable:
/// pool order preserved within equal min_notional), then cap.
///
/// The dry-sizing ceiling scales inversely with min_notional, so
/// the smallest-minimum symbols are the only ones whose SL window
/// can be non-empty at a streak-reduced cap. Capping the shortlist
/// in pool order (2026-12-24 soak) could spend all 24 probes on
/// min_notional=5 symbols while a feasible smaller-minimum symbol
/// sat behind them unprobed.
pub fn fixture_rank_probes_by_min_notional<T, F>(
    mut eligible: Vec<T>,
    limit: usize,
    mut min_notional: F,
) -> Vec<T>
where
    F: FnMut(&T) -> f64,
{
    eligible.sort_by(|a, b| {
        min_notional(a)
            .partial_cmp(&min_notional(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    eligible.truncate(limit);
    eligible
}

/// Build the declared fixture signal at the real market price.
/// TP is not set here: the tournament loop derives the TP plan from
/// entry/SL with the same predictive TP builder as organic setups
/// (1.5R base TP1), so the R distance is the strategy's own.
pub fn fixture_signal(
    fixture_id: &str,
    symbol: &Symbol,
    side: Side,
    regime: MarketRegime,
    entry_price: Decimal,
    sl_bps: f64,
    now: DateTime<Utc>,
) -> StrategySignal {
    let dist = entry_price * Decimal::from_f64(sl_bps / 10_000.0).unwrap_or(Decimal::ZERO);
    let hard_sl = match side {
        Side::Long => entry_price - dist,
        Side::Short => entry_price + dist,
    };
    StrategySignal {
        strategy_id: FIXTURE_STRATEGY_ID.into(),
        symbol: symbol.clone(),
        side,
        regime,
        entry_price,
        suggested_hard_sl: hard_sl,
        confidence_0_100: FIXTURE_CONFLUENCE,
        signal_expires_at: now + Duration::seconds(900),
        max_hold_secs: 4 * 3600,
        max_z_overextension: 2.5,
        rationale: format!(
            "shadow fixture positive control source=fixture fixture_id={fixture_id} \
             sl_bps={sl_bps:.0} declared confluence={FIXTURE_CONFLUENCE:.0}"
        ),
        setup_grade: SetupGrade::GradeA,
        confluence_score_0_100: FIXTURE_CONFLUENCE,
        confluence_factors: vec!["source=fixture".into(), format!("fixture_id={fixture_id}")],
        consensus_count: 1,
    }
}

/// Tag a fixture signal as SYNTHETIC (rationale + confluence
/// factors), so decision logs/statistics can never absorb it as a
/// real-spec fixture, let alone organic.
pub fn tag_signal_synthetic(sig: &mut StrategySignal, ctx: &SyntheticFixtureContext) {
    sig.rationale = format!(
        "{} SYNTHETIC simulated_equity_usdt={} simulated_min_notional_usdt={} real_equity_usdt={} real_min_notional_usdt={}",
        sig.rationale, ctx.simulated_equity_usdt, ctx.simulated_min_notional_usdt,
        ctx.real_equity_usdt, ctx.real_min_notional_usdt);
    sig.confluence_factors.push(SYNTHETIC_TAG.into());
    sig.confluence_factors.push(format!(
        "simulated_equity_usdt={}", ctx.simulated_equity_usdt));
    sig.confluence_factors.push(format!(
        "simulated_min_notional_usdt={}", ctx.simulated_min_notional_usdt));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(min_notional: i64, tradfi: bool, status: ContractStatus, age_secs: i64) -> ContractSpec {
        ContractSpec {
            symbol: Symbol::new("BTCUSDT"),
            tick_size: Decimal::new(1, 2),
            lot_size: Decimal::new(1, 3),
            min_qty: Decimal::ZERO,
            market_lot_size: None,
            min_notional: Decimal::new(min_notional, 0),
            max_leverage: Decimal::new(20, 0),
            maintenance_margin_rate: Decimal::new(5, 3),
            status,
            requires_tradfi_agreement: tradfi,
            updated_at: Utc::now() - Duration::seconds(age_secs),
        }
    }

    #[test]
    fn fixture_id_deterministic_per_run_seed() {
        let t = Utc::now();
        assert_eq!(fixture_seed(t, 42), fixture_seed(t, 42));
        assert_ne!(fixture_seed(t, 42), fixture_seed(t, 43));
        assert!(fixture_id(fixture_seed(t, 42)).starts_with("fixture-"));
    }

    #[test]
    fn spec_eligibility_rules() {
        let now = Utc::now();
        let cap = Decimal::new(808, 2); // Nano cap 8.08
        let ok = spec(5, false, ContractStatus::Trading, 60);
        assert_eq!(fixture_spec_block_reason(Some(&ok), 919, 60_000, now, cap, false), None);
        // TradFi excluded even though organic filter might allow it.
        let tradfi = spec(5, true, ContractStatus::Trading, 60);
        assert_eq!(
            fixture_spec_block_reason(Some(&tradfi), 919, 60_000, now, cap, false),
            Some("FIXTURE_TRADFI_EXCLUDED"));
        // Not trading.
        let halted = spec(5, false, ContractStatus::Halted, 60);
        assert_eq!(
            fixture_spec_block_reason(Some(&halted), 919, 60_000, now, cap, false),
            Some("FIXTURE_CONTRACT_NOT_TRADING"));
        // Stale spec / stale refresh.
        let stale = spec(5, false, ContractStatus::Trading, 7 * 3600);
        assert_eq!(
            fixture_spec_block_reason(Some(&stale), 919, 60_000, now, cap, false),
            Some("FIXTURE_SPEC_STALE"));
        assert_eq!(
            fixture_spec_block_reason(Some(&ok), 919, SPEC_MAX_AGE_MS + 1, now, cap, false),
            Some("FIXTURE_SPEC_STALE"));
        // Fallback-suspect spec set outside paper; allowed in paper mock.
        assert_eq!(
            fixture_spec_block_reason(Some(&ok), 5, 60_000, now, cap, false),
            Some("FIXTURE_SPEC_FALLBACK_SUSPECT"));
        assert_eq!(fixture_spec_block_reason(Some(&ok), 5, 60_000, now, cap, true), None);
        // Min-notional margin: 5 <= 0.8*8.08 ok; 7 > 6.464 blocked.
        let big = spec(7, false, ContractStatus::Trading, 60);
        assert_eq!(
            fixture_spec_block_reason(Some(&big), 919, 60_000, now, cap, false),
            Some("FIXTURE_MIN_NOTIONAL_TOO_CLOSE_TO_CAP"));
        assert_eq!(
            fixture_spec_block_reason(None, 919, 60_000, now, cap, false),
            Some("FIXTURE_SPEC_MISSING"));
    }

    #[test]
    fn probe_shortlist_skips_stale_and_not_trading_to_reach_valid() {
        // Soak regression shape: first 24 pool entries are blocked
        // (19 stale + 5 not-trading); valid candidates sit behind
        // them and must still be shortlisted.
        let mut pool: Vec<(&str, Option<&'static str>)> = Vec::new();
        for _ in 0..19 {
            pool.push(("STALE", Some("STALE_DATA")));
        }
        for _ in 0..5 {
            pool.push(("HALTED", Some("CONTRACT_NOT_TRADING")));
        }
        pool.push(("VALID_A", None));
        pool.push(("VALID_B", None));
        let (shortlist, skipped) =
            fixture_probe_shortlist(pool, MAX_FIXTURE_PROBES, |(_, reason)| *reason);
        assert_eq!(
            shortlist.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            vec!["VALID_A", "VALID_B"]
        );
        assert_eq!(skipped.len(), 24);
        assert_eq!(skipped.iter().filter(|(_, r)| *r == "STALE_DATA").count(), 19);
        assert_eq!(
            skipped.iter().filter(|(_, r)| *r == "CONTRACT_NOT_TRADING").count(),
            5
        );
    }

    #[test]
    fn probe_shortlist_fail_closed_and_capped() {
        // All blocked -> empty shortlist, never a fallback pick.
        let pool = vec![("A", Some("STALE_DATA")), ("B", Some("FIXTURE_SPEC_STALE"))];
        let (shortlist, skipped) = fixture_probe_shortlist(pool, 24, |(_, r)| *r);
        assert!(shortlist.is_empty());
        assert_eq!(skipped.len(), 2);
        // Cap applies to eligible probes, order preserved.
        let pool: Vec<(u32, Option<&'static str>)> =
            (0..30).map(|i| (i, None)).collect();
        let (shortlist, skipped) = fixture_probe_shortlist(pool, 24, |(_, r)| *r);
        assert_eq!(shortlist.len(), 24);
        assert_eq!(shortlist.first().unwrap().0, 0);
        assert_eq!(shortlist.last().unwrap().0, 23);
        assert!(skipped.is_empty());
        // Zero limit probes nothing.
        let (shortlist, skipped) =
            fixture_probe_shortlist(vec![("A", None)], 0, |(_, r)| *r);
        assert!(shortlist.is_empty() && skipped.is_empty());
    }

    #[test]
    fn sl_candidates_respect_atr_band_and_fee_drag_floor() {
        // ATR 0.40% = 40bps, cost 9bps -> fee floor 52.5bps, band 32..100.
        let c = fixture_sl_candidates_bps(0.004, 9.0);
        assert!(!c.is_empty());
        assert!(c.iter().all(|&v| (52.5..=100.0).contains(&v)), "{c:?}");
        // ATR too small: band 8..25bps cannot clear fee-drag floor.
        assert!(fixture_sl_candidates_bps(0.001, 9.0).is_empty());
        // No ATR -> no candidates, never a fabricated distance.
        assert!(fixture_sl_candidates_bps(0.0, 9.0).is_empty());
    }

    #[test]
    fn sl_window_soak_shape_empty_at_streak3_min_notional_5() {
        // 2026-12-24 shortlist soak: equity 5.0124, streak-3 cap
        // 0.3375%, min_notional 5, cost 9 bps, ATR 0.40%.
        // Fee-drag floor 52.5 bps > sizing ceiling ~24.8 bps:
        // window empty, recorded explicitly, no candidate invented.
        let w = fixture_sl_window(0.004, 9.0, 5.0124, 0.3375, 5.0, 9.0);
        assert!(!w.feasible(), "{w:?}");
        assert!((w.fee_drag_floor_bps - 52.5).abs() < 0.01);
        assert!((w.sizing_ceiling_bps - 24.83).abs() < 0.1, "{w:?}");
        assert!(w.margin_bps() < 0.0);
        assert!(fixture_sl_candidates_in_window(&w).is_empty());
        // Even at the cheapest possible cost (maker+taker = 7 bps,
        // zero spread/slippage) the window stays empty at min 5.
        let cheapest = fixture_sl_window(0.004, 7.0, 5.0124, 0.3375, 5.0, 7.0);
        assert!(!cheapest.feasible(), "{cheapest:?}");
    }

    #[test]
    fn sl_window_opens_for_smaller_min_notional_same_cap() {
        // Same streak-3 cap/equity/cost, min_notional 1: ceiling
        // ~160 bps, window [52.5, 100] feasible, exact bounds in grid.
        let w = fixture_sl_window(0.004, 9.0, 5.0124, 0.3375, 1.0, 9.0);
        assert!(w.feasible(), "{w:?}");
        let grid = fixture_sl_candidates_in_window(&w);
        assert_eq!(grid.first().copied(), Some(52.5));
        assert_eq!(grid.last().copied(), Some(100.0));
        assert!(grid.iter().all(|v| *v >= w.lo_bps && *v <= w.hi_bps));
        // Narrow window the old 5 bps ceil grid would have skipped:
        // lo 52.5, sizing ceiling 54 -> exact bounds both probed.
        let narrow = FixtureSlWindow {
            lo_bps: 52.5, hi_bps: 54.0, atr_lo_bps: 32.0, atr_hi_bps: 100.0,
            fee_drag_floor_bps: 52.5, sizing_ceiling_bps: 54.0,
        };
        assert_eq!(fixture_sl_candidates_in_window(&narrow), vec![52.5, 54.0]);
    }

    #[test]
    fn rank_probes_smallest_min_notional_first() {
        // 24 min-5 symbols in front, one min-1 behind: ranking must
        // surface the feasible-window symbol inside the probe cap.
        let mut pool: Vec<(&str, f64)> = (0..24).map(|_| ("MIN5", 5.0)).collect();
        pool.push(("MIN1", 1.0));
        let ranked = fixture_rank_probes_by_min_notional(pool, 24, |(_, m)| *m);
        assert_eq!(ranked.len(), 24);
        assert_eq!(ranked.first().unwrap().0, "MIN1");
    }

    #[test]
    fn synthetic_window_opens_at_soak_shape_and_is_tagged() {
        // Soak shape (streak-3 cap 0.3375%, real equity 5.0124,
        // real min 5, cost 9): real window empty (proven above);
        // declared simulation (equity 14 Nano, min 1) opens it.
        let ctx = SyntheticFixtureContext::new(
            Decimal::new(50124, 4), Decimal::new(5, 0));
        assert_eq!(ctx.simulated_equity_usdt, Decimal::new(14, 0));
        assert_eq!(ctx.simulated_min_notional_usdt, Decimal::ONE);
        let w = fixture_sl_window(0.004, 9.0,
            ctx.simulated_equity_usdt.to_f64().unwrap(), 0.3375,
            ctx.simulated_min_notional_usdt.to_f64().unwrap(), 9.0);
        assert!(w.feasible(), "{w:?}");
        assert!(!fixture_sl_candidates_in_window(&w).is_empty());
        // Simulated equity never below real equity.
        assert_eq!(synthetic_equity_usdt(Decimal::new(100, 0)), Decimal::new(100, 0));
        // Spec clone changes ONLY min_notional.
        let real = spec(5, false, ContractStatus::Trading, 60);
        let sim = synthetic_spec(&real);
        assert_eq!(sim.min_notional, Decimal::ONE);
        assert_eq!(sim.tick_size, real.tick_size);
        assert_eq!(sim.lot_size, real.lot_size);
        assert_eq!(sim.status, real.status);
        assert_eq!(sim.updated_at, real.updated_at);
        // Evidence + signal carry the SYNTHETIC tag and both values.
        let ev = ctx.evidence();
        assert_eq!(ev["tag"], "SYNTHETIC");
        assert_eq!(ev["real_equity_usdt"], "5.0124");
        let sym = Symbol::new("BTCUSDT");
        let mut sig = fixture_signal("fixture-abc", &sym, Side::Long,
            MarketRegime::Trending, Decimal::new(100_000, 0), 60.0, Utc::now());
        tag_signal_synthetic(&mut sig, &ctx);
        assert!(sig.rationale.contains("SYNTHETIC"));
        assert!(sig.confluence_factors.iter().any(|f| f == "SYNTHETIC"));
    }

    #[test]
    fn synthetic_allowed_only_inside_full_shadow_interlock() {
        // Fail-closed matrix: synthetic on requires shadow+momentum+
        // fixture; synthetic off never blocks the real fixture path.
        for bits in 0..16u8 {
            let (shadow, momentum, fixture, synthetic) = (
                bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            assert_eq!(
                synthetic_fixture_allowed(shadow, momentum, fixture, synthetic),
                !synthetic || (shadow && momentum && fixture),
                "shadow={shadow} momentum={momentum} fixture={fixture} synthetic={synthetic}");
        }
    }

    #[test]
    fn fixture_signal_geometry_and_tagging() {
        let sym = Symbol::new("BTCUSDT");
        let long = fixture_signal("fixture-abc", &sym, Side::Long,
            MarketRegime::Trending, Decimal::new(100_000, 0), 50.0, Utc::now());
        assert_eq!(long.suggested_hard_sl, Decimal::new(99_500, 0));
        assert_eq!(long.strategy_id, FIXTURE_STRATEGY_ID);
        assert!(long.rationale.contains("source=fixture"));
        let short = fixture_signal("fixture-abc", &sym, Side::Short,
            MarketRegime::Trending, Decimal::new(100_000, 0), 50.0, Utc::now());
        assert_eq!(short.suggested_hard_sl, Decimal::new(100_500, 0));
    }
}
