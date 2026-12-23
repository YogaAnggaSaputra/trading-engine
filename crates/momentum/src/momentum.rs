//! Momentum classification in ATR units: early / established / exhausted.
//!
//! Every quantity is normalised by the symbol's own ATR, so thresholds are
//! adaptive per pair by construction — a volatile pair and a quiet pair are
//! measured with their own rulers. Exhausted is a no-chase state, never an
//! automatic reversal signal.

use crate::types::Side;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MomentumClass {
    Early,
    Established,
    Exhausted,
    None,
}

/// What a stage permits. `Exhausted` is **no-chase only** — never, by
/// itself, a counter-trend reversal signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryPermission {
    Allow,
    NoChase,
    NoTrade,
}

impl MomentumClass {
    pub fn entry_permission(&self) -> EntryPermission {
        match self {
            MomentumClass::Early | MomentumClass::Established => EntryPermission::Allow,
            MomentumClass::Exhausted => EntryPermission::NoChase,
            MomentumClass::None => EntryPermission::NoTrade,
        }
    }

    pub fn is_reversal_signal(&self) -> bool {
        false
    }

    /// Ranking stage factor hint (AUDIT §9 Phase 3).
    pub fn ranking_multiplier(&self) -> f64 {
        match self {
            MomentumClass::Early => 1.10,
            MomentumClass::Established => 1.15,
            MomentumClass::Exhausted => 0.0,
            MomentumClass::None => 0.70,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            MomentumClass::Early => "early",
            MomentumClass::Established => "established",
            MomentumClass::Exhausted => "exhausted",
            MomentumClass::None => "none",
        }
    }
}

/// Direction from weighted ROCs. `None` when the weighted sum is exactly
/// zero or non-finite (no direction = no momentum trade).
pub fn direction(roc5: f64, roc15: f64, roc60: f64) -> Option<Side> {
    let w = 0.3 * roc5 + 0.5 * roc15 + 0.2 * roc60;
    if !w.is_finite() || w == 0.0 {
        None
    } else if w > 0.0 {
        Some(Side::Long)
    } else {
        Some(Side::Short)
    }
}

/// Displacement in ATR units: how many "expected ATR moves for this window"
/// the price has actually travelled, signed along `side`.
/// D = side * ROC_n / (atr_pct * sqrt(n_minutes / 5))
/// where atr_pct is the 5-minute ATR as a fraction of price.
pub fn displacement_atr(roc_n: f64, atr_pct_5m: f64, n_minutes: f64, side: Side) -> Option<f64> {
    if !(atr_pct_5m > 0.0) || !roc_n.is_finite() || !(n_minutes > 0.0) {
        return None;
    }
    Some(crate::types::side_sign(side) * roc_n / (atr_pct_5m * (n_minutes / 5.0).sqrt()))
}

/// Extension from a mean (EMA/VWAP) in ATR units, signed along `side`.
pub fn extension_atr(price: f64, mean: f64, atr: f64, side: Side) -> Option<f64> {
    if !(atr > 0.0) || !price.is_finite() || !mean.is_finite() {
        return None;
    }
    Some(crate::types::side_sign(side) * (price - mean) / atr)
}

/// Deceleration evidence for exhaustion. Each flag is one independent-ish
/// sign; exhaustion requires at least `min_signals` of them on top of an
/// extreme displacement/extension. The pre-existing one-bar wick ratio
/// becomes just one flag here, not the whole definition.
#[derive(Debug, Clone, Copy, Default)]
pub struct DecelerationSignals {
    /// Acceleration negative beyond threshold for 2 consecutive cycles.
    pub acceleration_negative: bool,
    /// Price made a new extreme but RVOL shrank vs the prior extreme,
    /// or taker flow / OBV slope opposes the move.
    pub price_volume_divergence: bool,
    /// Directional efficiency fell materially from its 1h peak.
    pub efficiency_falling: bool,
    /// Volume climax followed by sharp contraction.
    pub volume_climax_fade: bool,
    /// Rejection wick against the move > 0.5 ATR (legacy wick ratio).
    pub rejection_wick: bool,
}

impl DecelerationSignals {
    pub fn count(&self) -> u32 {
        self.acceleration_negative as u32
            + self.price_volume_divergence as u32
            + self.efficiency_falling as u32
            + self.volume_climax_fade as u32
            + self.rejection_wick as u32
    }
}

/// All inputs already signed along the candidate side (see helpers above).
#[derive(Debug, Clone, Copy)]
pub struct MomentumInput {
    pub d5: f64,
    pub d15: f64,
    pub d60: f64,
    pub acceleration_atr: f64, // signed along side
    pub efficiency30: f64,     // 0..1
    pub rvol15: f64,
    pub extension_atr: f64, // signed along side, vs EMA20(5m)
    /// Depth of the last pullback in ATR; Established requires <= 1 ATR
    /// when known (Gaby §3). `None` = unknown, does not block.
    pub last_pullback_atr: Option<f64>,
    pub deceleration: DecelerationSignals,
}

#[derive(Debug, Clone, Copy)]
pub struct StageConfig {
    pub early_d15_min: f64,
    pub early_d15_max: f64,
    pub early_acc_min: f64,
    pub early_er_min: f64,
    pub early_rvol_min: f64,
    pub early_ext_max: f64,
    pub established_d15_min: f64,
    pub established_d15_max: f64,
    pub established_d60_min: f64,
    pub established_er_min: f64,
    pub established_acc_min: f64,
    pub established_ext_max: f64,
    pub exhausted_ext_min: f64,
    pub exhausted_d60_min: f64,
    pub exhausted_min_signals: u32,
    pub chop_er_max: f64,
    pub established_pullback_max_atr: f64,
    /// Hysteresis margins for `classify_with_hysteresis`.
    pub hysteresis_d_margin: f64,
    pub hysteresis_er_margin: f64,
    pub hysteresis_ext_margin: f64,
    pub hysteresis_acc_margin: f64,
    pub hysteresis_rvol_margin: f64,
}

/// Back-compat alias (Gaby Phase 3 name).
pub type MomentumConfig = StageConfig;
/// Back-compat alias: stage == class.
pub type MomentumStage = MomentumClass;

impl Default for StageConfig {
    fn default() -> Self {
        Self {
            early_d15_min: 0.8,
            early_d15_max: 1.8,
            early_acc_min: 0.25,
            early_er_min: 0.45,
            early_rvol_min: 1.5,
            early_ext_max: 1.5,
            established_d15_min: 1.5,
            established_d15_max: 3.0,
            established_d60_min: 2.0, // was 2.5: left a None gap for 90m ignition legs (d60~2.2, ext>early cap)
            established_er_min: 0.55,
            established_acc_min: -0.2,
            established_ext_max: 2.5,
            exhausted_ext_min: 2.8,
            exhausted_d60_min: 3.5,
            exhausted_min_signals: 2,
            chop_er_max: 0.3,
            established_pullback_max_atr: 1.0,
            hysteresis_d_margin: 0.15,
            hysteresis_er_margin: 0.05,
            hysteresis_ext_margin: 0.2,
            hysteresis_acc_margin: 0.1,
            hysteresis_rvol_margin: 0.2,
        }
    }
}

pub fn classify(input: &MomentumInput, cfg: &StageConfig) -> MomentumClass {
    let i = input;
    if ![i.d5, i.d15, i.d60, i.acceleration_atr, i.efficiency30, i.rvol15, i.extension_atr]
        .iter()
        .all(|x| x.is_finite())
    {
        return MomentumClass::None;
    }
    // Exhaustion first: an extreme, decelerating move must not be labelled
    // "established" just because displacement is large.
    let extreme = i.extension_atr > cfg.exhausted_ext_min || i.d60 > cfg.exhausted_d60_min;
    if extreme && i.deceleration.count() >= cfg.exhausted_min_signals {
        return MomentumClass::Exhausted;
    }
    if i.efficiency30 < cfg.chop_er_max {
        return MomentumClass::None; // chop: caller logs NoTradeReason::Chop
    }
    let established = ((i.d15 >= cfg.established_d15_min && i.d15 <= cfg.established_d15_max)
        || i.d60 >= cfg.established_d60_min)
        && i.efficiency30 > cfg.established_er_min
        && i.acceleration_atr > cfg.established_acc_min
        // Extension alone must not veto an established trend into
        // `None`: EMA lag makes ext>2.5 normal in a strong leg, and
        // exhaustion already requires deceleration evidence above.
        // Entry anti-chase (distance from trigger) is the guard
        // against buying the top, not a classifier veto.
        && (i.extension_atr <= cfg.established_ext_max
            || i.deceleration.count() < cfg.exhausted_min_signals)
        && i.last_pullback_atr
            .map(|p| p <= cfg.established_pullback_max_atr)
            .unwrap_or(true);
    if established {
        return MomentumClass::Established;
    }
    let early = i.d15 >= cfg.early_d15_min
        && i.d15 < cfg.early_d15_max
        && i.acceleration_atr > cfg.early_acc_min
        && i.efficiency30 > cfg.early_er_min
        && i.rvol15 > cfg.early_rvol_min
        && i.extension_atr < cfg.early_ext_max;
    if early {
        return MomentumClass::Early;
    }
    MomentumClass::None
}


/// Classify with hysteresis against the previously held stage: the held
/// stage is retained while inputs stay within the configured margins past
/// its entry thresholds, preventing cycle-to-cycle flapping. Exhaustion
/// entry is never delayed by hysteresis.
pub fn classify_with_hysteresis(
    input: &MomentumInput,
    previous: MomentumClass,
    cfg: &StageConfig,
) -> MomentumClass {
    let fresh = classify(input, cfg);
    if fresh == previous || fresh == MomentumClass::Exhausted {
        return fresh;
    }
    let i = input;
    let retained = match previous {
        MomentumClass::Early => {
            i.d15 >= cfg.early_d15_min - cfg.hysteresis_d_margin
                && i.d15 < cfg.early_d15_max + cfg.hysteresis_d_margin
                && i.acceleration_atr > cfg.early_acc_min - cfg.hysteresis_acc_margin
                && i.efficiency30 > cfg.early_er_min - cfg.hysteresis_er_margin
                && i.rvol15 > cfg.early_rvol_min - cfg.hysteresis_rvol_margin
                && i.extension_atr < cfg.early_ext_max + cfg.hysteresis_ext_margin
        }
        MomentumClass::Established => {
            ((i.d15 >= cfg.established_d15_min - cfg.hysteresis_d_margin
                && i.d15 <= cfg.established_d15_max + cfg.hysteresis_d_margin)
                || i.d60 >= cfg.established_d60_min - cfg.hysteresis_d_margin)
                && i.efficiency30 > cfg.established_er_min - cfg.hysteresis_er_margin
                && i.acceleration_atr > cfg.established_acc_min - cfg.hysteresis_acc_margin
                && i.extension_atr <= cfg.established_ext_max + cfg.hysteresis_ext_margin
        }
        MomentumClass::Exhausted => {
            // Exit only once clearly reset.
            i.extension_atr > cfg.established_ext_max && i.deceleration.count() >= 1
        }
        MomentumClass::None => false,
    };
    if retained {
        previous
    } else {
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> MomentumInput {
        MomentumInput {
            d5: 0.5,
            d15: 1.2,
            d60: 1.0,
            acceleration_atr: 0.4,
            efficiency30: 0.6,
            rvol15: 2.0,
            extension_atr: 1.0,
            last_pullback_atr: Some(0.4),
            deceleration: DecelerationSignals::default(),
        }
    }

    #[test]
    fn direction_weighted() {
        assert_eq!(direction(0.01, 0.02, 0.0), Some(Side::Long));
        assert_eq!(direction(-0.01, -0.02, 0.0), Some(Side::Short));
        assert_eq!(direction(0.0, 0.0, 0.0), None);
    }

    #[test]
    fn displacement_is_atr_adaptive() {
        // Same 1% ROC15: a quiet pair (atr_pct 0.2%) travelled far more
        // ATRs than a wild pair (atr_pct 1%).
        let quiet = displacement_atr(0.01, 0.002, 15.0, Side::Long).unwrap();
        let wild = displacement_atr(0.01, 0.01, 15.0, Side::Long).unwrap();
        assert!(quiet > wild * 4.0);
        // Short side flips sign of a down-move to positive displacement.
        let short = displacement_atr(-0.01, 0.002, 15.0, Side::Short).unwrap();
        assert!((short - quiet).abs() < 1e-12);
    }

    #[test]
    fn classifies_early_established_exhausted_chop() {
        let cfg = StageConfig::default();
        assert_eq!(classify(&base(), &cfg), MomentumClass::Early);

        let mut est = base();
        est.d15 = 2.2;
        est.d60 = 2.8;
        est.acceleration_atr = 0.0;
        assert_eq!(classify(&est, &cfg), MomentumClass::Established);

        // Extreme + 2 deceleration signals = exhausted, even though
        // displacement alone would look "established".
        let mut exh = est;
        exh.extension_atr = 3.2;
        exh.deceleration.acceleration_negative = true;
        exh.deceleration.price_volume_divergence = true;
        assert_eq!(classify(&exh, &cfg), MomentumClass::Exhausted);

        // Extreme with only the legacy wick signal: NOT exhausted yet.
        let mut wick_only = est;
        wick_only.extension_atr = 3.2;
        wick_only.deceleration.rejection_wick = true;
        assert_ne!(classify(&wick_only, &cfg), MomentumClass::Exhausted);
        // Extended but not decelerating: still Established (anti-chase
        // at entry guards the top), never silently None.
        assert_eq!(classify(&wick_only, &cfg), MomentumClass::Established);

        let mut chop = base();
        chop.efficiency30 = 0.2;
        assert_eq!(classify(&chop, &cfg), MomentumClass::None);
    }

    #[test]
    fn hysteresis_retains_borderline_and_never_delays_exhaustion() {
        let cfg = StageConfig::default();
        let mut borderline = base();
        borderline.d15 = 2.0;
        borderline.efficiency30 = 0.52; // fails Established entry, within margin
        assert_eq!(classify(&borderline, &cfg), MomentumClass::None);
        assert_eq!(
            classify_with_hysteresis(&borderline, MomentumClass::Established, &cfg),
            MomentumClass::Established
        );
        let mut exh = borderline;
        exh.extension_atr = 3.2;
        exh.deceleration.acceleration_negative = true;
        exh.deceleration.price_volume_divergence = true;
        assert_eq!(
            classify_with_hysteresis(&exh, MomentumClass::Established, &cfg),
            MomentumClass::Exhausted
        );
        assert_eq!(
            MomentumClass::Exhausted.entry_permission(),
            EntryPermission::NoChase
        );
        assert!(!MomentumClass::Exhausted.is_reversal_signal());
    }

    #[test]
    fn nan_input_is_none_not_panic() {
        let mut i = base();
        i.d15 = f64::NAN;
        assert_eq!(classify(&i, &StageConfig::default()), MomentumClass::None);
    }
}
