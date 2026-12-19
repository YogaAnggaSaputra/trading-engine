use domain::{Candle, MarketRegime};
use quantitative::{HmmRegimeProbs, SharedQuantFeatures};
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use statistics::{lower_tail_dependence, pearson_correlation, spearman_correlation};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RegimeAssessment {
    pub regime: MarketRegime,
    pub confidence: f64,
    pub shock_detected: bool,
    pub flash_crash_detected: bool,
    pub extreme_pump_detected: bool,
    pub shock_magnitude_sigma: f64,
    /// 3-State HMM Forward-Filter posterior probabilities [Trending, Sideways, HighVolShock].
    #[serde(default)]
    pub hmm_probs: HmmRegimeProbs,
    pub rationale: String,
}

/// Classifies market regime (`Trending`, `Sideways`, `Volatile`, `Transition`)
/// and detects flash crashes / extreme pumps (Crisis Scenarios #1 & #2).
pub fn assess_regime(features: &SharedQuantFeatures, candles: &[Candle]) -> RegimeAssessment {
    let last_bar_ret = if let Some(c) = candles.last() {
        let o = c.open.to_f64().unwrap_or(1.0).max(1e-9);
        let cl = c.close.to_f64().unwrap_or(o);
        (cl - o) / o
    } else {
        0.0
    };

    // Recent multi-bar displacement (last 3 bars) to catch fast cascades
    let three_bar_ret = if candles.len() >= 4 {
        let p0 = candles[candles.len() - 4].close.to_f64().unwrap_or(1.0).max(1e-9);
        let p1 = candles.last().unwrap().close.to_f64().unwrap_or(p0);
        (p1 - p0) / p0
    } else {
        last_bar_ret
    };

    let vol = features
        .garch_volatility
        .max(features.ewma_volatility)
        .max(0.002);
    let shock_sigma = (last_bar_ret.abs() / vol).max(three_bar_ret.abs() / (vol * 1.732));

    let flash_crash_detected = last_bar_ret <= -0.045
        || three_bar_ret <= -0.075
        || (last_bar_ret < -0.025 && shock_sigma >= 4.5);
    let extreme_pump_detected = last_bar_ret >= 0.055
        || three_bar_ret >= 0.095
        || (last_bar_ret > 0.03 && shock_sigma >= 4.5);
    let shock_detected = flash_crash_detected || extreme_pump_detected || shock_sigma >= 4.5;
    let hmm = &features.hmm_probs;

    let (regime, confidence, rationale) = if shock_detected
        || features.atr_pct > 0.028
        || hmm.p_high_vol_shock >= 0.72
        || (features.atr_percentile >= 0.92 && features.adx < 22.0)
    {
        (
            MarketRegime::Volatile,
            0.88_f64.max(hmm.p_high_vol_shock),
            format!(
                "High volatility/shock environment (ATR {:.2}%, GARCH {:.2}%, HMM-shock {:.0}%, shock {:.2} sigma).",
                features.atr_pct * 100.0,
                features.garch_volatility * 100.0,
                hmm.p_high_vol_shock * 100.0,
                shock_sigma
            ),
        )
    } else if features.page_hinkley_triggered || features.cusum_score > 3.2 || hmm.state_entropy > 0.93 {
        (
            MarketRegime::Transition,
            0.76,
            format!(
                "Change-point/transition detected (CUSUM {:.2}, PH={}, HMM-ent {:.2}); market transitioning regimes.",
                features.cusum_score, features.page_hinkley_triggered, hmm.state_entropy
            ),
        )
    } else if (features.hurst_exponent >= 0.54 && features.adx >= 22.0 && features.shannon_entropy < 0.85)
        || (hmm.p_trending >= 0.68 && features.adx >= 20.0)
    {
        (
            MarketRegime::Trending,
            ((0.55 + (features.adx / 100.0) * 0.25) * 0.6 + hmm.p_trending * 0.4).clamp(0.55, 0.96),
            format!(
                "Persistent trend (Hurst {:.2}, ADX {:.1}, HMM-trend {:.0}%, R2 {:.2}).",
                features.hurst_exponent,
                features.adx,
                hmm.p_trending * 100.0,
                features.regression_r2
            ),
        )
    } else if features.hurst_exponent <= 0.47 || features.adx < 18.0 || hmm.p_sideways >= 0.68 {
        (
            MarketRegime::Sideways,
            (0.65 * 0.5 + hmm.p_sideways * 0.5).clamp(0.58, 0.92),
            format!(
                "Mean-reverting/range conditions (Hurst {:.2}, ADX {:.1}, HMM-sideways {:.0}%).",
                features.hurst_exponent,
                features.adx,
                hmm.p_sideways * 100.0
            ),
        )
    } else {
        (
            MarketRegime::Transition,
            0.58,
            format!(
                "Mixed statistical signals (Hurst {:.2}, ADX {:.1}, HMM [{:.0}%/{:.0}%/{:.0}%]).",
                features.hurst_exponent,
                features.adx,
                hmm.p_trending * 100.0,
                hmm.p_sideways * 100.0,
                hmm.p_high_vol_shock * 100.0
            ),
        )
    };

    RegimeAssessment {
        regime,
        confidence,
        shock_detected,
        flash_crash_detected,
        extreme_pump_detected,
        shock_magnitude_sigma: shock_sigma,
        hmm_probs: hmm.clone(),
        rationale,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CrossAssetCorrelation {
    pub pearson: f64,
    pub spearman: f64,
    /// Empirical lower-tail co-crash dependence P(Y<=q10 | X<=q10) in [0, 1].
    pub lower_tail_dependence: f64,
    /// Conservative stress correlation: max(|pearson|, |spearman|, lower_tail_dependence).
    pub effective_stress_corr: f64,
    pub high_correlation_warning: bool,
}

/// Computes rolling cross-asset correlation & lower-tail dependence between two candle series.
pub fn compute_cross_asset_correlation(
    series_a: &[Candle],
    series_b: &[Candle],
    threshold: f64,
) -> CrossAssetCorrelation {
    let rets = |cs: &[Candle]| -> Vec<f64> {
        cs.windows(2)
            .filter_map(|w| {
                let p0 = w[0].close.to_f64()?;
                let p1 = w[1].close.to_f64()?;
                if p0 > 0.0 && p1 > 0.0 {
                    Some((p1 / p0).ln())
                } else {
                    None
                }
            })
            .collect()
    };
    let ra = rets(series_a);
    let rb = rets(series_b);
    let n = ra.len().min(rb.len());
    if n < 5 {
        return CrossAssetCorrelation {
            pearson: 0.0,
            spearman: 0.0,
            lower_tail_dependence: 0.0,
            effective_stress_corr: 0.0,
            high_correlation_warning: false,
        };
    }
    let sa = &ra[ra.len() - n..];
    let sb = &rb[rb.len() - n..];
    let p = pearson_correlation(sa, sb);
    let s = spearman_correlation(sa, sb);
    let ltd = lower_tail_dependence(sa, sb, 0.10);
    let stress = p.abs().max(s.abs()).max(ltd);
    CrossAssetCorrelation {
        pearson: p,
        spearman: s,
        lower_tail_dependence: ltd,
        effective_stress_corr: stress,
        high_correlation_warning: stress >= threshold,
    }
}

/// Real-time Cross-Asset Lead-Lag, Rolling OLS Beta & Idiosyncratic Residual Alpha vs BTC
/// (`market-correlation-trading` skill: aligned log returns, zero extra API calls).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CrossAssetAlphaContext {
    /// Rolling OLS sensitivity (`Cov(r_alt, r_btc) / Var(r_btc)`), clamped to [-0.5, 3.5].
    pub beta_to_btc: f64,
    /// Trailing 1h (12x 5m) idiosyncratic alpha `(r_alt - beta * r_btc)` in %.
    /// Positive = genuine rotation Leader; Negative = genuine weak Laggard.
    pub residual_alpha_5m_pct: f64,
    /// Trailing 6h (6x 1H) idiosyncratic alpha `(r_alt - beta * r_btc)` in %.
    pub residual_alpha_1h_pct: f64,
    /// Trailing 15m (3x 5m) BTC momentum return in % for intraday lead-lag alignment.
    pub btc_momentum_15m_pct: f64,
    /// Aligned return observation count used for the OLS beta estimate.
    pub sample_bars: usize,
}

/// Computes rolling OLS beta and idiosyncratic residual alpha vs BTC from aligned closed log-returns.
pub fn compute_cross_asset_alpha(
    alt_5m: &[Candle],
    btc_5m: &[Candle],
    alt_1h: &[Candle],
    btc_1h: &[Candle],
) -> CrossAssetAlphaContext {
    let closed_rets = |cs: &[Candle], max_bars: usize| -> Vec<f64> {
        let slice = if cs.len() >= 3 && !cs.last().unwrap().is_closed {
            &cs[..cs.len() - 1]
        } else {
            cs
        };
        let start = slice.len().saturating_sub(max_bars + 1);
        slice[start..]
            .windows(2)
            .filter_map(|w| {
                let p0 = w[0].close.to_f64()?;
                let p1 = w[1].close.to_f64()?;
                if p0 > 0.0 && p1 > 0.0 {
                    Some((p1 / p0).ln())
                } else {
                    None
                }
            })
            .collect()
    };

    let ra5 = closed_rets(alt_5m, 48);
    let rb5 = closed_rets(btc_5m, 48);
    let n5 = ra5.len().min(rb5.len());
    if n5 < 6 {
        return CrossAssetAlphaContext {
            beta_to_btc: 1.0,
            ..Default::default()
        };
    }
    let sa5 = &ra5[ra5.len() - n5..];
    let sb5 = &rb5[rb5.len() - n5..];

    let mean_a = sa5.iter().sum::<f64>() / n5 as f64;
    let mean_b = sb5.iter().sum::<f64>() / n5 as f64;
    let mut cov = 0.0;
    let mut var_b = 0.0;
    for i in 0..n5 {
        let da = sa5[i] - mean_a;
        let db = sb5[i] - mean_b;
        cov += da * db;
        var_b += db * db;
    }
    let beta = if var_b > 1e-12 {
        (cov / var_b).clamp(-0.5, 3.5)
    } else {
        1.0
    };

    let win5 = n5.min(12); // trailing 1h of 5m returns
    let cum_a5: f64 = sa5[n5 - win5..].iter().sum();
    let cum_b5: f64 = sb5[n5 - win5..].iter().sum();
    let alpha_5m_pct = (cum_a5 - beta * cum_b5) * 100.0;

    let btc_mom_bars = sb5.len().min(3);
    let btc_momentum_15m_pct = sb5[sb5.len() - btc_mom_bars..].iter().sum::<f64>() * 100.0;

    let ra1h = closed_rets(alt_1h, 24);
    let rb1h = closed_rets(btc_1h, 24);
    let n1h = ra1h.len().min(rb1h.len());
    let alpha_1h_pct = if n1h >= 3 {
        let w1 = n1h.min(6);
        let ca: f64 = ra1h[n1h - w1..].iter().sum();
        let cb: f64 = rb1h[n1h - w1..].iter().sum();
        (ca - beta * cb) * 100.0
    } else {
        alpha_5m_pct
    };

    CrossAssetAlphaContext {
        beta_to_btc: beta,
        residual_alpha_5m_pct: alpha_5m_pct,
        residual_alpha_1h_pct: alpha_1h_pct,
        btc_momentum_15m_pct,
        sample_bars: n5,
    }
}
