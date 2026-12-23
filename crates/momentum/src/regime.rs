//! Regime handling that cannot silently kill the trend/ignition lanes.
//!
//! Diagnosis this addresses (relay from Shafina via Milla, v12 basis):
//! a global Sideways regime switched the trend strategy off entirely, and
//! the uncertainty measure punished fresh displacement — exactly the
//! symbols an ignition lane exists to surface. Rules here:
//! 1. A global regime may *discount* a lane, never zero it.
//! 2. A symbol's own momentum class + directional efficiency override the
//!    global regime: a symbol demonstrably trending inside a sideways
//!    market is traded on its own evidence.
//! 3. Fresh displacement must not increase the uncertainty penalty.

use crate::momentum::MomentumClass;
use crate::types::clamp01;

/// Host regime type (domain): Trending / Sideways / Volatile / Transition.
/// `Transition` takes the role of Gaby's `Unknown` (mild discount).
pub use domain::MarketRegime;

/// Multiplier in (0, 1] applied to trend/ignition lane scores.
/// Never 0: a regime label is a prior, not a kill switch.
pub fn trend_lane_multiplier(
    regime: MarketRegime,
    class: MomentumClass,
    efficiency30: f64,
) -> f64 {
    let strong_own_evidence = matches!(class, MomentumClass::Early | MomentumClass::Established)
        && efficiency30 > 0.55;
    match regime {
        MarketRegime::Trending => 1.0,
        MarketRegime::Transition => 0.9,
        MarketRegime::Volatile => {
            if strong_own_evidence {
                0.9
            } else {
                0.7
            }
        }
        MarketRegime::Sideways => {
            if strong_own_evidence {
                // The symbol is trending even if the market is not.
                0.85
            } else if class == MomentumClass::Exhausted {
                0.3
            } else {
                // Discounted, not disabled: ignition candidates still get
                // evaluated and logged with their scores.
                0.5
            }
        }
    }
}

/// Effective regime-uncertainty fed to ranking's penalty. Invariant:
/// increasing fresh displacement (`d15_atr`) never increases the result.
/// When the symbol shows early/established momentum with decent
/// efficiency, uncertainty is capped — novelty of a move is the ignition
/// signal, not evidence against it. (v12 already removed the Selective
/// tightening 0.55 -> 0.4675; this cap prevents reintroducing the same
/// punishment through the ranking penalty.)
pub fn effective_regime_uncertainty(
    raw_uncertainty: f64,
    class: MomentumClass,
    efficiency30: f64,
    d15_atr: f64,
) -> f64 {
    let raw = clamp01(raw_uncertainty);
    let _ = d15_atr; // deliberately unused: displacement is not uncertainty
    if matches!(class, MomentumClass::Early | MomentumClass::Established)
        && efficiency30 > 0.55
    {
        raw.min(0.5)
    } else {
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sideways_discounts_but_never_kills() {
        for class in [
            MomentumClass::Early,
            MomentumClass::Established,
            MomentumClass::Exhausted,
            MomentumClass::None,
        ] {
            let m = trend_lane_multiplier(MarketRegime::Sideways, class, 0.6);
            assert!(m > 0.0 && m <= 1.0, "sideways multiplier {m} for {class:?}");
        }
    }

    #[test]
    fn own_momentum_overrides_global_sideways() {
        let trending_symbol =
            trend_lane_multiplier(MarketRegime::Sideways, MomentumClass::Established, 0.7);
        let flat_symbol =
            trend_lane_multiplier(MarketRegime::Sideways, MomentumClass::None, 0.2);
        assert!(trending_symbol > flat_symbol);
        assert!(trending_symbol >= 0.85);
    }

    #[test]
    fn fresh_displacement_never_raises_uncertainty_penalty() {
        let mut prev = f64::INFINITY;
        for d15 in [0.0, 0.5, 1.0, 1.5, 2.0, 3.0] {
            let u = effective_regime_uncertainty(0.9, MomentumClass::Early, 0.65, d15);
            assert!(u <= prev, "uncertainty rose with displacement {d15}");
            assert!(u <= 0.5, "early momentum uncertainty not capped: {u}");
            prev = u;
        }
        // Without momentum evidence the raw value passes through.
        assert_eq!(
            effective_regime_uncertainty(0.9, MomentumClass::None, 0.2, 0.0),
            0.9
        );
    }
}
