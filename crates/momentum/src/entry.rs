//! Three symmetric LONG/SHORT entry setups with anti-chase, invalidation,
//! dedup and per-(symbol, side, setup) cooldown.
//!
//! Common preconditions are only: momentum class fits the setup, price has
//! actually triggered, and price is not too far past the trigger
//! (anti-chase). No stacked indicator confirmations — each condition here
//! is individually ablatable in backtest. Risk sizing, daily loss limit,
//! max drawdown and exchange-native protection belong to Alfi's layer and
//! gate whatever signal this module emits.

use crate::momentum::MomentumClass;
use crate::reasons::NoTradeReason;
use crate::types::Side;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetupKind {
    BreakoutContinuation,
    MomentumPullback,
    MicroConsolidationBreakout,
}

impl SetupKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SetupKind::BreakoutContinuation => "breakout_continuation",
            SetupKind::MomentumPullback => "momentum_pullback",
            SetupKind::MicroConsolidationBreakout => "micro_consolidation_breakout",
        }
    }
}

impl SetupKind {
    pub fn anti_chase_atr(&self, cfg: &EntryConfig) -> f64 {
        match self {
            SetupKind::BreakoutContinuation => cfg.breakout_anti_chase_atr,
            SetupKind::MomentumPullback => cfg.pullback_anti_chase_atr,
            SetupKind::MicroConsolidationBreakout => cfg.micro_anti_chase_atr,
        }
    }

    pub fn expiry_ms(&self, cfg: &EntryConfig) -> i64 {
        match self {
            SetupKind::BreakoutContinuation => cfg.breakout_expiry_ms,
            SetupKind::MomentumPullback => cfg.pullback_expiry_ms,
            SetupKind::MicroConsolidationBreakout => cfg.micro_expiry_ms,
        }
    }
}

/// Stage-aware setup mapping (AUDIT §9 Phase 4): which setups a stage
/// may evaluate. Exhausted/None evaluate nothing (no-chase / no-trade).
pub fn setups_for_stage(class: MomentumClass) -> &'static [SetupKind] {
    match class {
        MomentumClass::Early => &[
            SetupKind::BreakoutContinuation,
            SetupKind::MomentumPullback,
            SetupKind::MicroConsolidationBreakout,
        ],
        MomentumClass::Established => &[
            SetupKind::BreakoutContinuation,
            SetupKind::MomentumPullback,
            SetupKind::MicroConsolidationBreakout,
        ],
        MomentumClass::Exhausted | MomentumClass::None => &[],
    }
}

pub fn stage_allows_setup(class: MomentumClass, setup: SetupKind) -> bool {
    setups_for_stage(class).contains(&setup)
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntrySignal {
    pub symbol: String,
    pub side: Side,
    pub setup: SetupKind,
    pub trigger_price: f64,
    /// Price at evaluation (last closed close / mark supplied by caller).
    pub entry_price: f64,
    /// Structural invalidation level: a close beyond it kills the setup.
    pub invalidation_price: f64,
    pub distance_from_trigger_atr: f64,
    pub anti_chase_max_atr: f64,
    /// Structural stop reference. Execution/protection (exchange-native,
    /// verified) is Alfi's layer; this is only the level the setup's
    /// invalidation is defined against.
    pub sl_reference: f64,
    pub momentum_class: MomentumClass,
    pub created_ms: i64,
    pub expiry_ms: i64,
    /// Stable idempotency/dedup key: same structure re-evaluated produces
    /// the same id, so retries downstream cannot double-enter one setup.
    pub signal_id: String,
}

impl EntrySignal {
    pub fn is_expired(&self, now_ms: i64) -> bool {
        now_ms > self.expiry_ms
    }
    /// Stop distance as a fraction of trigger price.
    pub fn sl_distance_pct(&self) -> f64 {
        if self.trigger_price > 0.0 {
            (self.trigger_price - self.sl_reference).abs() / self.trigger_price
        } else {
            f64::INFINITY
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EntryConfig {
    pub breakout_anti_chase_atr: f64,
    pub pullback_anti_chase_atr: f64,
    pub micro_anti_chase_atr: f64,
    pub breakout_expiry_ms: i64,
    pub pullback_expiry_ms: i64,
    pub micro_expiry_ms: i64,
    pub max_sl_distance_atr: f64,
    pub min_sl_distance_atr: f64,
}

impl Default for EntryConfig {
    fn default() -> Self {
        Self {
            breakout_anti_chase_atr: 0.35,
            pullback_anti_chase_atr: 0.30,
            micro_anti_chase_atr: 0.25,
            breakout_expiry_ms: 5 * 60_000,
            pullback_expiry_ms: 15 * 60_000,
            micro_expiry_ms: 10 * 60_000,
            max_sl_distance_atr: 1.2,
            min_sl_distance_atr: 0.25,
        }
    }
}

fn signal_id(symbol: &str, side: Side, setup: SetupKind, trigger: f64, atr5: f64) -> String {
    // Bucket the trigger level in 0.25-ATR steps so tick noise around the
    // same structure dedups to one signal.
    let bucket = if atr5 > 0.0 {
        (trigger / (0.25 * atr5)).floor() as i64
    } else {
        0
    };
    format!("{}:{}:{}:{}", symbol, crate::types::side_as_str(side), setup.as_str(), bucket)
}

/// Shared trigger/anti-chase/SL sanity. `trigger` is the level price must
/// have crossed in the trade direction; `sl_reference` the structural stop.
#[allow(clippy::too_many_arguments)]
fn build_signal(
    symbol: &str,
    side: Side,
    setup: SetupKind,
    class: MomentumClass,
    price: f64,
    trigger: f64,
    sl_reference: f64,
    atr5: f64,
    anti_chase_atr: f64,
    invalidation_price: f64,
    expiry_ms: i64,
    now_ms: i64,
    cfg: &EntryConfig,
) -> Result<EntrySignal, NoTradeReason> {
    if !(atr5 > 0.0) || !price.is_finite() || !trigger.is_finite() {
        return Err(NoTradeReason::InsufficientHistory);
    }
    if class == MomentumClass::Exhausted {
        return Err(NoTradeReason::ExhaustedNoChase);
    }
    // Has price actually crossed the trigger in the trade direction?
    let beyond = crate::types::side_sign(side) * (price - trigger);
    if beyond < 0.0 {
        return Err(NoTradeReason::NoTrigger);
    }
    if beyond / atr5 > anti_chase_atr {
        return Err(NoTradeReason::ChaseTooFar);
    }
    // SL must sit on the correct side of the trigger, at a sane distance.
    let sl_dist_atr = crate::types::side_sign(side) * (trigger - sl_reference) / atr5;
    if sl_dist_atr <= 0.0 {
        return Err(NoTradeReason::Invalidated);
    }
    if sl_dist_atr > cfg.max_sl_distance_atr {
        return Err(NoTradeReason::SlTooWide);
    }
    // Enforce a minimum stop distance against microstructure noise by
    // widening the reference (ranking then judges the resulting RR).
    let sl_reference = if sl_dist_atr < cfg.min_sl_distance_atr {
        trigger - crate::types::side_sign(side) * cfg.min_sl_distance_atr * atr5
    } else {
        sl_reference
    };
    Ok(EntrySignal {
        symbol: symbol.to_string(),
        side,
        setup,
        trigger_price: trigger,
        entry_price: price,
        invalidation_price,
        distance_from_trigger_atr: beyond / atr5,
        anti_chase_max_atr: anti_chase_atr,
        sl_reference,
        momentum_class: class,
        created_ms: now_ms,
        expiry_ms: now_ms + expiry_ms,
        signal_id: signal_id(symbol, side, setup, trigger, atr5),
    })
}

// ---------------------------------------------------------------- breakout

#[derive(Debug, Clone, Copy)]
pub struct BreakoutInput {
    pub class: MomentumClass,
    pub price: f64,
    /// Donchian/swing edge in the trade direction (range high for LONG,
    /// range low for SHORT), from the caller's structure detection.
    pub range_edge: f64,
    pub range_width_atr: f64,
    pub rvol5: f64,
    pub efficiency30: f64,
    pub atr5: f64,
}

pub fn evaluate_breakout(
    symbol: &str,
    side: Side,
    i: &BreakoutInput,
    now_ms: i64,
    cfg: &EntryConfig,
) -> Result<EntrySignal, NoTradeReason> {
    if !matches!(i.class, MomentumClass::Early | MomentumClass::Established) {
        return Err(if i.class == MomentumClass::Exhausted {
            NoTradeReason::ExhaustedNoChase
        } else {
            NoTradeReason::NoMomentum
        });
    }
    // A too-narrow range is the micro-consolidation setup, not this one.
    if i.range_width_atr < 0.5 {
        return Err(NoTradeReason::BoxTooWide); // reason reused: wrong structure
    }
    if i.rvol5 <= 1.8 || i.efficiency30 <= 0.45 {
        return Err(NoTradeReason::NoTrigger);
    }
    let trigger = i.range_edge + crate::types::side_sign(side) * 0.05 * i.atr5;
    // Structural stop 0.8 ATR beyond the edge: 0.10 ATR sat inside
    // one bar of noise (backtest median hold 0 bars, SL ~25bps vs
    // ~14bps round-trip cost). Invalidation stays tighter.
    let sl = i.range_edge - crate::types::side_sign(side) * 0.80 * i.atr5;
    build_signal(
        symbol, side, SetupKind::BreakoutContinuation, i.class, i.price, trigger, sl,
        i.atr5, cfg.breakout_anti_chase_atr,
        i.range_edge - crate::types::side_sign(side) * 0.30 * i.atr5,
        cfg.breakout_expiry_ms, now_ms, cfg,
    )
}

// ---------------------------------------------------------------- pullback

#[derive(Debug, Clone, Copy)]
pub struct PullbackInput {
    pub class: MomentumClass,
    pub price: f64,
    /// Impulse leg magnitude in ATR units (>= 1.5 for a real impulse).
    pub impulse_atr: f64,
    /// Retracement fraction of the impulse at the pullback extreme.
    pub retrace_frac: f64,
    /// Pullback depth in ATR units.
    pub pullback_depth_atr: f64,
    /// Volume of the pullback leg / volume of the impulse leg (<1 = the
    /// counter-move is running out of fuel).
    pub counter_volume_ratio: f64,
    /// Micro-structure trigger: last pullback candle's edge in trade
    /// direction (higher-low confirmation level for LONG).
    pub micro_trigger: f64,
    /// Pullback extreme (low for LONG, high for SHORT): SL reference base.
    pub pullback_extreme: f64,
    pub acceleration_atr: f64, // signed along side; must be back above 0
    pub atr5: f64,
}

pub fn evaluate_pullback(
    symbol: &str,
    side: Side,
    i: &PullbackInput,
    now_ms: i64,
    cfg: &EntryConfig,
) -> Result<EntrySignal, NoTradeReason> {
    // Early accepted too: on 5m bars the classifier decays out of
    // Established during the pullback pause itself (backtest: 0 of
    // 11,572 pullback candidates were Established), which made this
    // setup dead code. Impulse/retrace/volume gates still apply.
    if !matches!(i.class, MomentumClass::Early | MomentumClass::Established) {
        return Err(if i.class == MomentumClass::Exhausted {
            NoTradeReason::ExhaustedNoChase
        } else {
            NoTradeReason::NoMomentum
        });
    }
    if i.impulse_atr < 1.5 {
        return Err(NoTradeReason::NoMomentum);
    }
    if i.retrace_frac > 0.75 || i.pullback_depth_atr > 1.0 {
        // Momentum leg is done, not resting.
        return Err(NoTradeReason::PullbackTooDeep);
    }
    if !(0.3..=0.6).contains(&i.retrace_frac) {
        return Err(NoTradeReason::NoTrigger);
    }
    if i.counter_volume_ratio >= 1.0 {
        return Err(NoTradeReason::NoTrigger);
    }
    if i.acceleration_atr <= 0.0 {
        return Err(NoTradeReason::NoTrigger);
    }
    let sl = i.pullback_extreme - crate::types::side_sign(side) * 0.10 * i.atr5;
    build_signal(
        symbol, side, SetupKind::MomentumPullback, i.class, i.price, i.micro_trigger, sl,
        i.atr5, cfg.pullback_anti_chase_atr,
        i.pullback_extreme - crate::types::side_sign(side) * 0.15 * i.atr5,
        cfg.pullback_expiry_ms, now_ms, cfg,
    )
}

// ------------------------------------------------------- micro consolidation

#[derive(Debug, Clone, Copy)]
pub struct MicroInput {
    pub class: MomentumClass,
    pub price: f64,
    pub impulse_atr: f64,
    pub box_width_atr: f64,
    pub box_minutes: f64,
    /// Box volume / impulse volume (< 0.7 = dry-up).
    pub box_volume_ratio: f64,
    /// Break candle volume / median box candle volume (> 1.8 = expansion).
    pub break_volume_ratio: f64,
    /// Box edge in trade direction; opposite edge for the SL reference.
    pub box_edge: f64,
    pub box_opposite_edge: f64,
    /// Retracement of the impulse at the box (must stay <= 0.5: the box
    /// sits in the impulse's favour, it is a pause, not a reversal).
    pub retrace_frac: f64,
    pub atr5: f64,
}

pub fn evaluate_micro(
    symbol: &str,
    side: Side,
    i: &MicroInput,
    now_ms: i64,
    cfg: &EntryConfig,
) -> Result<EntrySignal, NoTradeReason> {
    if !matches!(i.class, MomentumClass::Early | MomentumClass::Established) {
        return Err(if i.class == MomentumClass::Exhausted {
            NoTradeReason::ExhaustedNoChase
        } else {
            NoTradeReason::NoMomentum
        });
    }
    if i.impulse_atr < 1.2 {
        return Err(NoTradeReason::NoMomentum);
    }
    if i.box_width_atr > 0.8 || !(5.0..=20.0).contains(&i.box_minutes) {
        return Err(NoTradeReason::BoxTooWide);
    }
    if i.retrace_frac > 0.5 {
        return Err(NoTradeReason::PullbackTooDeep);
    }
    if i.box_volume_ratio >= 0.7 || i.break_volume_ratio <= 1.8 {
        return Err(NoTradeReason::NoTrigger);
    }
    let trigger = i.box_edge + crate::types::side_sign(side) * 0.05 * i.atr5;
    let sl = i.box_opposite_edge - crate::types::side_sign(side) * 0.05 * i.atr5;
    build_signal(
        symbol, side, SetupKind::MicroConsolidationBreakout, i.class, i.price, trigger, sl,
        i.atr5, cfg.micro_anti_chase_atr,
        (i.box_edge + i.box_opposite_edge) / 2.0,
        cfg.micro_expiry_ms, now_ms, cfg,
    )
}

// ------------------------------------------------------------------ dedup

/// Remembers live signal ids until expiry; re-evaluating the same structure
/// yields `DuplicateSignal` instead of a second entry. Prune on each call
/// so memory stays bounded by live signals.
#[derive(Debug, Default)]
pub struct SignalDedup {
    live: HashMap<String, i64>, // signal_id -> expiry_ms
}

impl SignalDedup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn admit(&mut self, signal: &EntrySignal, now_ms: i64) -> Result<(), NoTradeReason> {
        self.live.retain(|_, expiry| *expiry >= now_ms);
        if signal.is_expired(now_ms) {
            return Err(NoTradeReason::SignalExpired);
        }
        if self.live.contains_key(&signal.signal_id) {
            return Err(NoTradeReason::DuplicateSignal);
        }
        self.live.insert(signal.signal_id.clone(), signal.expiry_ms);
        Ok(())
    }

    pub fn live_count(&self) -> usize {
        self.live.len()
    }
}

// ---------------------------------------------------------------- cooldown

#[derive(Debug, Clone, Copy)]
pub struct CooldownConfig {
    pub after_invalidation_ms: i64,
    pub after_first_loss_ms: i64,
    pub after_second_loss_ms: i64,
    /// A fresh impulse at least this large (ATR units) re-arms a tactical
    /// cooldown: new structure = new opportunity. This never overrides
    /// account-level risk limits, which live in Alfi's layer.
    pub rearm_impulse_atr: f64,
}

impl Default for CooldownConfig {
    fn default() -> Self {
        Self {
            after_invalidation_ms: 10 * 60_000,
            after_first_loss_ms: 15 * 60_000,
            after_second_loss_ms: 30 * 60_000,
            rearm_impulse_atr: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct CooldownState {
    until_ms: i64,
    consecutive_losses: u32,
}

/// Cooldown scoped to (symbol, side, setup) — replacing the symbol-wide
/// two-sided 20-30 minute lockout. The opposite side and other setups on
/// the same symbol stay tradeable (while flat; One-Way position handling
/// is Alfi's layer).
#[derive(Debug, Default)]
pub struct Cooldowns {
    map: HashMap<(String, Side, SetupKind), CooldownState>,
    cfg: CooldownConfig,
}

impl Cooldowns {
    pub fn new(cfg: CooldownConfig) -> Self {
        Self {
            map: HashMap::new(),
            cfg,
        }
    }

    fn key(symbol: &str, side: Side, setup: SetupKind) -> (String, Side, SetupKind) {
        (symbol.to_string(), side, setup)
    }

    pub fn record_invalidation(&mut self, symbol: &str, side: Side, setup: SetupKind, now_ms: i64) {
        let st = self.map.entry(Self::key(symbol, side, setup)).or_default();
        st.until_ms = st.until_ms.max(now_ms + self.cfg.after_invalidation_ms);
    }

    pub fn record_loss(&mut self, symbol: &str, side: Side, setup: SetupKind, now_ms: i64) {
        let st = self.map.entry(Self::key(symbol, side, setup)).or_default();
        st.consecutive_losses += 1;
        let wait = if st.consecutive_losses >= 2 {
            self.cfg.after_second_loss_ms
        } else {
            self.cfg.after_first_loss_ms
        };
        st.until_ms = st.until_ms.max(now_ms + wait);
    }

    pub fn record_win(&mut self, symbol: &str, side: Side, setup: SetupKind) {
        if let Some(st) = self.map.get_mut(&Self::key(symbol, side, setup)) {
            st.consecutive_losses = 0;
        }
    }

    /// `fresh_impulse_atr`: magnitude of a new impulse in the trade
    /// direction since the cooldown started (0 if none).
    pub fn check(
        &self,
        symbol: &str,
        side: Side,
        setup: SetupKind,
        now_ms: i64,
        fresh_impulse_atr: f64,
    ) -> Result<(), NoTradeReason> {
        match self.map.get(&Self::key(symbol, side, setup)) {
            Some(st) if now_ms < st.until_ms => {
                if fresh_impulse_atr >= self.cfg.rearm_impulse_atr {
                    Ok(())
                } else {
                    Err(NoTradeReason::SetupCooldown)
                }
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn breakout(price: f64) -> BreakoutInput {
        BreakoutInput {
            class: MomentumClass::Early,
            price,
            range_edge: 100.0,
            range_width_atr: 1.0,
            rvol5: 2.5,
            efficiency30: 0.6,
            atr5: 1.0,
        }
    }

    #[test]
    fn breakout_long_and_short_symmetric() {
        let cfg = EntryConfig::default();
        // Trigger = 100 + 0.05 = 100.05; price 100.2 is 0.15 ATR beyond.
        let long = evaluate_breakout("XUSDT", Side::Long, &breakout(100.2), 0, &cfg).unwrap();
        assert!(long.sl_reference < long.trigger_price);
        // Mirror image for SHORT: edge at 100, price below it.
        let short = evaluate_breakout("XUSDT", Side::Short, &breakout(99.8), 0, &cfg).unwrap();
        assert!(short.sl_reference > short.trigger_price);
        assert!((long.sl_distance_pct() - short.sl_distance_pct()).abs() < 0.01);
    }

    #[test]
    fn anti_chase_blocks_late_entry() {
        let cfg = EntryConfig::default();
        // 0.95 ATR past the trigger: the move already happened.
        assert_eq!(
            evaluate_breakout("XUSDT", Side::Long, &breakout(101.0), 0, &cfg),
            Err(NoTradeReason::ChaseTooFar)
        );
        // Not yet triggered.
        assert_eq!(
            evaluate_breakout("XUSDT", Side::Long, &breakout(99.9), 0, &cfg),
            Err(NoTradeReason::NoTrigger)
        );
    }

    #[test]
    fn exhausted_never_enters() {
        let cfg = EntryConfig::default();
        let mut i = breakout(100.2);
        i.class = MomentumClass::Exhausted;
        assert_eq!(
            evaluate_breakout("XUSDT", Side::Long, &i, 0, &cfg),
            Err(NoTradeReason::ExhaustedNoChase)
        );
    }

    #[test]
    fn pullback_requires_established_and_shallow_retrace() {
        let cfg = EntryConfig::default();
        let i = PullbackInput {
            class: MomentumClass::Established,
            price: 104.1,
            impulse_atr: 2.0,
            retrace_frac: 0.45,
            pullback_depth_atr: 0.9,
            counter_volume_ratio: 0.6,
            micro_trigger: 104.0,
            pullback_extreme: 103.2,
            acceleration_atr: 0.2,
            atr5: 1.0,
        };
        assert!(evaluate_pullback("XUSDT", Side::Long, &i, 0, &cfg).is_ok());
        let deep = PullbackInput {
            retrace_frac: 0.8,
            ..i
        };
        assert_eq!(
            evaluate_pullback("XUSDT", Side::Long, &deep, 0, &cfg),
            Err(NoTradeReason::PullbackTooDeep)
        );
    }

    #[test]
    fn micro_box_rules() {
        let cfg = EntryConfig::default();
        let i = MicroInput {
            class: MomentumClass::Established,
            price: 105.15,
            impulse_atr: 1.8,
            box_width_atr: 0.6,
            box_minutes: 12.0,
            box_volume_ratio: 0.5,
            break_volume_ratio: 2.4,
            box_edge: 105.0,
            box_opposite_edge: 104.4,
            retrace_frac: 0.3,
            atr5: 1.0,
        };
        let sig = evaluate_micro("XUSDT", Side::Long, &i, 0, &cfg).unwrap();
        // Raw SL distance 0.7 ATR: above the 0.25 minimum, kept as-is.
        assert!((sig.trigger_price - sig.sl_reference - 0.70).abs() < 1e-9);
        let wide = MicroInput {
            box_width_atr: 1.4,
            ..i
        };
        assert_eq!(
            evaluate_micro("XUSDT", Side::Long, &wide, 0, &cfg),
            Err(NoTradeReason::BoxTooWide)
        );
    }

    #[test]
    fn dedup_same_structure_once() {
        let cfg = EntryConfig::default();
        let sig = evaluate_breakout("XUSDT", Side::Long, &breakout(100.2), 0, &cfg).unwrap();
        let mut dedup = SignalDedup::new();
        assert!(dedup.admit(&sig, 0).is_ok());
        assert_eq!(dedup.admit(&sig, 1_000), Err(NoTradeReason::DuplicateSignal));
        // After expiry the id is pruned (and the stale signal itself refused).
        assert_eq!(
            dedup.admit(&sig, sig.expiry_ms + 1),
            Err(NoTradeReason::SignalExpired)
        );
        assert_eq!(dedup.live_count(), 0);
    }

    #[test]
    fn cooldown_is_scoped_not_symbol_wide() {
        let mut cd = Cooldowns::new(CooldownConfig::default());
        cd.record_loss("XUSDT", Side::Long, SetupKind::BreakoutContinuation, 0);
        // Same triple: cooling down.
        assert_eq!(
            cd.check("XUSDT", Side::Long, SetupKind::BreakoutContinuation, 60_000, 0.0),
            Err(NoTradeReason::SetupCooldown)
        );
        // Opposite side and other setups: free (the old two-sided symbol
        // lockout would have blocked both).
        assert!(cd
            .check("XUSDT", Side::Short, SetupKind::BreakoutContinuation, 60_000, 0.0)
            .is_ok());
        assert!(cd
            .check("XUSDT", Side::Long, SetupKind::MomentumPullback, 60_000, 0.0)
            .is_ok());
        // A fresh 1-ATR impulse re-arms the tactical cooldown.
        assert!(cd
            .check("XUSDT", Side::Long, SetupKind::BreakoutContinuation, 60_000, 1.2)
            .is_ok());
        // And time alone expires it.
        assert!(cd
            .check("XUSDT", Side::Long, SetupKind::BreakoutContinuation, 16 * 60_000, 0.0)
            .is_ok());
    }
}
