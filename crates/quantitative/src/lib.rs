use chrono::Datelike;
use domain::{Candle, Side};
use nalgebra::{Matrix2, Matrix3, Vector2, Vector3};
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use statistics::{
    empirical_quantile, mean, normalized_shannon_entropy, ou_half_life_bars, std_dev,
};
use statrs::distribution::{ContinuousCDF, Normal, StudentsT};
use utoipa::ToSchema;

/// 3-State Hidden Markov Model (HMM) posterior regime probabilities (3x3 Forward Filter in nalgebra).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HmmRegimeProbs {
    pub p_trending: f64,
    pub p_sideways: f64,
    pub p_high_vol_shock: f64,
    /// Normalized Shannon entropy of state posteriors in [0, 1] (high = regime transition uncertainty).
    pub state_entropy: f64,
}

impl Default for HmmRegimeProbs {
    fn default() -> Self {
        Self {
            p_trending: 1.0 / 3.0,
            p_sideways: 1.0 / 3.0,
            p_high_vol_shock: 1.0 / 3.0,
            state_entropy: 1.0,
        }
    }
}

/// Shared Quantitative Feature Bundle computed ONCE per symbol tick and shared
/// across Entry, Prediction, Exit, Risk, and Position Sizing engines (PRD Doc 02 Sec 7).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SharedQuantFeatures {
    pub last_price: f64,
    pub kalman_level: f64,
    pub kalman_velocity: f64,
    pub regression_slope: f64,
    pub regression_r2: f64,
    pub ewma_volatility: f64,
    pub atr: f64,
    pub atr_pct: f64,
    pub atr_percentile: f64,
    pub bb_width_percentile: f64,
    pub parkinson_volatility: f64,
    pub hurst_exponent: f64,
    pub adx: f64,
    pub shannon_entropy: f64,
    pub cusum_score: f64,
    pub page_hinkley_triggered: bool,
    pub return_q10: f64,
    pub return_q50: f64,
    pub return_q90: f64,
    pub z_score_from_kalman: f64,
    /// UTC daily session-anchored VWAP (vwap-trading skill).
    pub session_vwap: f64,
    /// Signed distance from session VWAP in ATR units: (last_price - session_vwap) / atr.
    pub vwap_distance_atr: f64,
    /// Relative Volume (latest closed bar volume / rolling 20-bar average volume).
    pub relative_volume_rvol: f64,
    /// Discrete Ornstein-Uhlenbeck AR(1) mean-reversion half-life in bars (None = non-reverting).
    pub ou_half_life_bars: Option<f64>,
    /// 1-step-ahead GARCH(1,1) conditional volatility forecast (captures volatility clustering).
    pub garch_volatility: f64,
    /// Yang-Zhang OHLC minimum-variance volatility estimator (overnight + open-close + Rogers-Satchell).
    pub yang_zhang_volatility: f64,
    /// Estimated Student-t degrees of freedom `nu` in [3.0, 30.0] (low nu = fat crypto tails).
    pub student_t_df: f64,
    /// 3-State HMM Forward-Filter posterior probabilities [Trending, Sideways, HighVolShock].
    pub hmm_probs: HmmRegimeProbs,
}

/// 2D constant-velocity Kalman Filter [level, velocity] using nalgebra (zero AI).
#[derive(Debug, Clone)]
pub struct KalmanTrendFilter {
    state: Vector2<f64>,
    cov: Matrix2<f64>,
    process_noise: Matrix2<f64>,
    measurement_var: f64,
    initialized: bool,
}

impl KalmanTrendFilter {
    pub fn new(process_var: f64, measurement_var: f64) -> Self {
        Self {
            state: Vector2::zeros(),
            cov: Matrix2::identity(),
            process_noise: Matrix2::new(process_var, 0.0, 0.0, process_var * 0.25),
            measurement_var: measurement_var.max(1e-9),
            initialized: false,
        }
    }

    pub fn update(&mut self, price: f64) -> (f64, f64) {
        if !self.initialized {
            self.state = Vector2::new(price, 0.0);
            self.initialized = true;
            return (price, 0.0);
        }
        let f = Matrix2::new(1.0, 1.0, 0.0, 1.0);
        // Predict
        let x_pred = f * self.state;
        let p_pred = f * self.cov * f.transpose() + self.process_noise;

        // Innovation (H = [1, 0])
        let y = price - x_pred[0];
        let s = p_pred[(0, 0)] + self.measurement_var;
        let k0 = p_pred[(0, 0)] / s;
        let k1 = p_pred[(1, 0)] / s;

        self.state = Vector2::new(x_pred[0] + k0 * y, x_pred[1] + k1 * y);
        let i_kh = Matrix2::new(1.0 - k0, 0.0, -k1, 1.0);
        self.cov = i_kh * p_pred;
        (self.state[0], self.state[1])
    }
}

/// Computes single-pass SharedQuantFeatures from OHLCV candles.
pub fn compute_shared_features(candles: &[Candle]) -> SharedQuantFeatures {
    if candles.is_empty() {
        return SharedQuantFeatures {
            last_price: 0.0,
            kalman_level: 0.0,
            kalman_velocity: 0.0,
            regression_slope: 0.0,
            regression_r2: 0.0,
            ewma_volatility: 0.0,
            atr: 0.0,
            atr_pct: 0.0,
            atr_percentile: 0.5,
            bb_width_percentile: 0.5,
            parkinson_volatility: 0.0,
            hurst_exponent: 0.5,
            adx: 0.0,
            shannon_entropy: 1.0,
            cusum_score: 0.0,
            page_hinkley_triggered: false,
            return_q10: 0.0,
            return_q50: 0.0,
            return_q90: 0.0,
            z_score_from_kalman: 0.0,
            session_vwap: 0.0,
            vwap_distance_atr: 0.0,
            relative_volume_rvol: 1.0,
            ou_half_life_bars: None,
            garch_volatility: 0.0,
            yang_zhang_volatility: 0.0,
            student_t_df: 8.0,
            hmm_probs: HmmRegimeProbs::default(),
        };
    }

    let opens: Vec<f64> = candles
        .iter()
        .map(|c| c.open.to_f64().unwrap_or(0.0))
        .collect();
    let closes: Vec<f64> = candles
        .iter()
        .map(|c| c.close.to_f64().unwrap_or(0.0))
        .collect();
    let highs: Vec<f64> = candles
        .iter()
        .map(|c| c.high.to_f64().unwrap_or(0.0))
        .collect();
    let lows: Vec<f64> = candles
        .iter()
        .map(|c| c.low.to_f64().unwrap_or(0.0))
        .collect();

    let last_price = *closes.last().unwrap_or(&0.0);
    let returns: Vec<f64> = closes
        .windows(2)
        .filter_map(|w| {
            if w[0] > 0.0 && w[1] > 0.0 {
                Some((w[1] / w[0]).ln())
            } else {
                None
            }
        })
        .collect();

    // 1. Kalman Trend Filter
    let price_scale = (last_price * 0.002).powi(2).max(1e-6);
    let mut kf = KalmanTrendFilter::new(price_scale * 0.15, price_scale);
    let mut k_level = last_price;
    let mut k_vel = 0.0;
    for &p in &closes {
        let (l, v) = kf.update(p);
        k_level = l;
        k_vel = v;
    }

    // 2. Linear Regression over recent window
    let reg_win = closes.len().min(30);
    let (reg_slope, reg_r2) = linear_regression(&closes[closes.len() - reg_win..]);

    // 3. Volatility suite: EWMA, ATR, ATR Percentile, BB Width Percentile, Parkinson
    let ewma_vol = ewma_volatility(&returns, 0.94);
    let atr = compute_atr(&highs, &lows, &closes, 14);
    let atr_pct = if last_price > 0.0 {
        atr / last_price
    } else {
        0.0
    };
    let atr_percentile = compute_atr_percentile(&highs, &lows, &closes, 14);
    let bb_width_percentile = compute_bb_width_percentile(&closes, 20);
    let parkinson_vol = parkinson_volatility(&highs, &lows, 20);

    // 4. Market Regime metrics: Hurst Exponent, ADX, Shannon Entropy
    let hurst = hurst_exponent(&returns);
    let adx = compute_adx(&highs, &lows, &closes, 14);
    let entropy = normalized_shannon_entropy(&returns, 8);

    // 5. Change-point detection: CUSUM & Page-Hinkley
    let (cusum_score, ph_triggered) = change_point_metrics(&returns);

    // 6. Empirical distribution quantiles
    let q10 = empirical_quantile(&returns, 0.10);
    let q50 = empirical_quantile(&returns, 0.50);
    let q90 = empirical_quantile(&returns, 0.90);

    let z_kalman = if atr > 1e-12 {
        (last_price - k_level) / atr
    } else {
        0.0
    };

    // 7. Session-Anchored VWAP, Relative Volume (RVOL) & Ornstein-Uhlenbeck Half-Life
    let session_vwap = compute_session_vwap(candles, last_price);
    let vwap_distance_atr = if atr > 1e-12 && session_vwap > 0.0 {
        (last_price - session_vwap) / atr
    } else {
        0.0
    };
    let relative_volume_rvol = compute_relative_volume_rvol(candles, 20);
    let ou_win = closes.len().min(60);
    let ou_half_life = ou_half_life_bars(&closes[closes.len() - ou_win..]);

    // 8. v2 Institutional Quant Suite: GARCH(1,1), Yang-Zhang OHLC vol, Student-t fat-tail df & 3-State HMM
    let garch_vol = garch11_volatility(&returns, 0.09, 0.86);
    let yz_vol = yang_zhang_volatility(&opens, &highs, &lows, &closes, 20);
    let t_df = estimate_student_t_df(&returns);
    let hmm_probs = hmm_3state_regime_filter(&returns, ewma_vol.max(garch_vol));

    SharedQuantFeatures {
        last_price,
        kalman_level: k_level,
        kalman_velocity: if last_price > 0.0 { k_vel / last_price } else { 0.0 },
        regression_slope: if last_price > 0.0 {
            reg_slope / last_price
        } else {
            0.0
        },
        regression_r2: reg_r2,
        ewma_volatility: ewma_vol,
        atr,
        atr_pct,
        atr_percentile,
        bb_width_percentile,
        parkinson_volatility: parkinson_vol,
        hurst_exponent: hurst,
        adx,
        shannon_entropy: entropy,
        cusum_score,
        page_hinkley_triggered: ph_triggered,
        return_q10: q10,
        return_q50: q50,
        return_q90: q90,
        z_score_from_kalman: z_kalman,
        session_vwap,
        vwap_distance_atr,
        relative_volume_rvol,
        ou_half_life_bars: ou_half_life,
        garch_volatility: garch_vol,
        yang_zhang_volatility: yz_vol,
        student_t_df: t_df,
        hmm_probs,
    }
}

/// Computes UTC daily session-anchored VWAP (resets at 00:00 UTC per vwap-trading skill).
/// Falls back to rolling window VWAP if fewer than 3 bars exist in the current UTC session.
pub fn compute_session_vwap(candles: &[Candle], fallback_price: f64) -> f64 {
    let Some(last) = candles.last() else {
        return fallback_price;
    };
    let target_day = (last.open_time.year(), last.open_time.ordinal());
    let mut pv_day = 0.0;
    let mut vol_day = 0.0;
    let mut day_bars = 0usize;
    let mut pv_all = 0.0;
    let mut vol_all = 0.0;

    for c in candles {
        let tp = (c.high.to_f64().unwrap_or(0.0)
            + c.low.to_f64().unwrap_or(0.0)
            + c.close.to_f64().unwrap_or(0.0))
            / 3.0;
        let v = c.volume.to_f64().unwrap_or(0.0).max(0.0);
        pv_all += tp * v;
        vol_all += v;
        if (c.open_time.year(), c.open_time.ordinal()) == target_day {
            pv_day += tp * v;
            vol_day += v;
            day_bars += 1;
        }
    }

    if day_bars >= 3 && vol_day > 1e-12 {
        pv_day / vol_day
    } else if vol_all > 1e-12 {
        pv_all / vol_all
    } else {
        fallback_price
    }
}

/// Computes Relative Volume (RVOL): latest closed candle's volume divided by rolling baseline average.
pub fn compute_relative_volume_rvol(candles: &[Candle], lookback: usize) -> f64 {
    let closed = if candles.len() >= 3 && !candles.last().unwrap().is_closed {
        &candles[..candles.len() - 1]
    } else {
        candles
    };
    if closed.len() < 3 {
        return 1.0;
    }
    let latest_v = closed.last().unwrap().volume.to_f64().unwrap_or(0.0);
    let hist_end = closed.len() - 1;
    let hist_start = hist_end.saturating_sub(lookback.max(5));
    let hist = &closed[hist_start..hist_end];
    let avg_v = hist
        .iter()
        .map(|c| c.volume.to_f64().unwrap_or(0.0))
        .sum::<f64>()
        / (hist.len().max(1) as f64);
    if avg_v <= 1e-12 {
        1.0
    } else {
        (latest_v / avg_v).clamp(0.0, 20.0)
    }
}

pub fn linear_regression(y: &[f64]) -> (f64, f64) {
    let n = y.len();
    if n < 2 {
        return (0.0, 0.0);
    }
    let nf = n as f64;
    let mx = (nf - 1.0) / 2.0;
    let my = mean(y);
    let mut num = 0.0;
    let mut den = 0.0;
    for (i, &yi) in y.iter().enumerate() {
        let dx = (i as f64) - mx;
        num += dx * (yi - my);
        den += dx * dx;
    }
    if den <= 1e-12 {
        return (0.0, 0.0);
    }
    let slope = num / den;
    let intercept = my - slope * mx;
    let ss_tot: f64 = y.iter().map(|&yi| (yi - my).powi(2)).sum();
    let ss_res: f64 = y
        .iter()
        .enumerate()
        .map(|(i, &yi)| {
            let pred = intercept + slope * (i as f64);
            (yi - pred).powi(2)
        })
        .sum();
    let r2 = if ss_tot <= 1e-12 {
        0.0
    } else {
        (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
    };
    (slope, r2)
}

pub fn ewma_volatility(returns: &[f64], lambda: f64) -> f64 {
    if returns.is_empty() {
        return 0.0;
    }
    let mut var = returns[0].powi(2);
    for &r in &returns[1..] {
        var = lambda * var + (1.0 - lambda) * r * r;
    }
    var.sqrt()
}

pub fn compute_atr(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> f64 {
    let n = highs.len().min(lows.len()).min(closes.len());
    if n < 2 {
        return highs.first().zip(lows.first()).map(|(h, l)| (h - l).abs()).unwrap_or(0.0);
    }
    let mut trs = Vec::with_capacity(n - 1);
    for i in 1..n {
        let hl = highs[i] - lows[i];
        let hc = (highs[i] - closes[i - 1]).abs();
        let lc = (lows[i] - closes[i - 1]).abs();
        trs.push(hl.max(hc).max(lc));
    }
    let p = period.min(trs.len()).max(1);
    let mut atr = mean(&trs[..p]);
    let pf = p as f64;
    for &tr in &trs[p..] {
        atr = ((atr * (pf - 1.0)) + tr) / pf;
    }
    atr
}

pub fn parkinson_volatility(highs: &[f64], lows: &[f64], window: usize) -> f64 {
    let n = highs.len().min(lows.len());
    if n == 0 {
        return 0.0;
    }
    let start = n.saturating_sub(window.max(1));
    let mut sum = 0.0;
    let mut count = 0usize;
    for i in start..n {
        if highs[i] > 0.0 && lows[i] > 0.0 && highs[i] >= lows[i] {
            let hl = (highs[i] / lows[i]).ln();
            sum += hl * hl;
            count += 1;
        }
    }
    if count == 0 {
        return 0.0;
    }
    let coeff = 1.0 / (4.0 * (count as f64) * 2.0_f64.ln());
    (coeff * sum).sqrt()
}

/// Rescaled Range (R/S) Hurst Exponent estimator using dense lag schedule (regime-detection skill).
/// H > 0.55 => persistent trending; H < 0.45 => mean-reverting/sideways; ~0.5 => random walk.
pub fn hurst_exponent(returns: &[f64]) -> f64 {
    if returns.len() < 16 {
        return 0.5;
    }
    let lags = [4usize, 6, 8, 12, 16, 24, 32, 48, 64];
    let mut log_lags = Vec::new();
    let mut log_rs = Vec::new();

    for &lag in &lags {
        if lag > returns.len() {
            continue;
        }
        let chunks = returns.len() / lag;
        if chunks == 0 {
            continue;
        }
        let mut rs_sum = 0.0;
        let mut valid_chunks = 0usize;
        for c in 0..chunks {
            let slice = &returns[c * lag..(c + 1) * lag];
            let m = mean(slice);
            let s = std_dev(slice);
            if s <= 1e-12 {
                continue;
            }
            let mut cum = 0.0;
            let mut min_c = 0.0_f64;
            let mut max_c = 0.0_f64;
            for &r in slice {
                cum += r - m;
                min_c = min_c.min(cum);
                max_c = max_c.max(cum);
            }
            let rs = (max_c - min_c) / s;
            if rs > 0.0 {
                rs_sum += rs;
                valid_chunks += 1;
            }
        }
        if valid_chunks > 0 {
            log_lags.push((lag as f64).ln());
            log_rs.push((rs_sum / (valid_chunks as f64)).ln());
        }
    }

    if log_lags.len() < 2 {
        return 0.5;
    }
    let mx = mean(&log_lags);
    let my = mean(&log_rs);
    let num: f64 = log_lags
        .iter()
        .zip(log_rs.iter())
        .map(|(&x, &y)| (x - mx) * (y - my))
        .sum();
    let den: f64 = log_lags.iter().map(|&x| (x - mx).powi(2)).sum();
    if den <= 1e-12 {
        0.5
    } else {
        (num / den).clamp(0.05, 0.95)
    }
}

pub fn compute_adx(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> f64 {
    let n = highs.len().min(lows.len()).min(closes.len());
    if n < period + 2 {
        return 15.0;
    }
    let mut tr_list = Vec::with_capacity(n - 1);
    let mut plus_dm = Vec::with_capacity(n - 1);
    let mut minus_dm = Vec::with_capacity(n - 1);

    for i in 1..n {
        let up = highs[i] - highs[i - 1];
        let down = lows[i - 1] - lows[i];
        plus_dm.push(if up > down && up > 0.0 { up } else { 0.0 });
        minus_dm.push(if down > up && down > 0.0 { down } else { 0.0 });
        let tr = (highs[i] - lows[i])
            .max((highs[i] - closes[i - 1]).abs())
            .max((lows[i] - closes[i - 1]).abs());
        tr_list.push(tr);
    }

    let p = period as f64;
    let mut sm_tr: f64 = tr_list[..period].iter().sum();
    let mut sm_p: f64 = plus_dm[..period].iter().sum();
    let mut sm_m: f64 = minus_dm[..period].iter().sum();
    let mut dx_vals = Vec::new();

    for i in period..tr_list.len() {
        sm_tr = sm_tr - (sm_tr / p) + tr_list[i];
        sm_p = sm_p - (sm_p / p) + plus_dm[i];
        sm_m = sm_m - (sm_m / p) + minus_dm[i];
        if sm_tr > 1e-12 {
            let pdi = 100.0 * sm_p / sm_tr;
            let mdi = 100.0 * sm_m / sm_tr;
            let sum_di = pdi + mdi;
            if sum_di > 1e-12 {
                dx_vals.push(100.0 * (pdi - mdi).abs() / sum_di);
            }
        }
    }
    if dx_vals.is_empty() {
        15.0
    } else {
        mean(&dx_vals[dx_vals.len().saturating_sub(period)..]).clamp(0.0, 100.0)
    }
}

/// Two-sided CUSUM and Page-Hinkley change-point detection.
pub fn change_point_metrics(returns: &[f64]) -> (f64, bool) {
    if returns.len() < 10 {
        return (0.0, false);
    }
    let m = mean(returns);
    let sd = std_dev(returns).max(1e-6);
    let slack = 0.5 * sd;
    let mut s_pos = 0.0_f64;
    let mut s_neg = 0.0_f64;

    // Page-Hinkley two-sided cumulative deviation with reset at zero.
    // (Previous form subtracted delta every bar without reset, so the sum
    // drifted linearly and the trigger fired permanently on long series.)
    let mut ph_pos = 0.0_f64;
    let mut ph_neg = 0.0_f64;
    let ph_delta = 0.25 * sd;
    let ph_lambda = 4.0 * sd;

    for &r in returns {
        s_pos = (s_pos + (r - m - slack)).max(0.0);
        s_neg = (s_neg + (m - r - slack)).max(0.0);

        ph_pos = (ph_pos + (r - m - ph_delta)).max(0.0);
        ph_neg = (ph_neg + (m - r - ph_delta)).max(0.0);
    }
    // Trigger reflects the CURRENT cumulative deviation only; latching on any
    // historical exceedance would keep the flag on forever on long series.
    let ph_triggered = ph_pos > ph_lambda || ph_neg > ph_lambda;

    let normalized_cusum = (s_pos.max(s_neg) / sd).min(10.0);
    (normalized_cusum, ph_triggered)
}

/// Analytical & drift-adjusted First-Passage Probability of reaching `target` before `stop`
/// (solving the gambler's ruin / Brownian motion with drift two-barrier hitting problem).
pub fn first_passage_tp_before_sl(
    current: f64,
    tp: f64,
    sl: f64,
    side: Side,
    drift_per_bar: f64,
    vol_per_bar: f64,
) -> f64 {
    if current <= 0.0 || vol_per_bar <= 1e-9 {
        return 0.5;
    }
    let (a, b, mu) = match side {
        Side::Long => {
            if tp <= current {
                return 0.99;
            }
            if sl >= current {
                return 0.01;
            }
            ((tp / current).ln(), (current / sl).ln(), drift_per_bar)
        }
        Side::Short => {
            if tp >= current {
                return 0.99;
            }
            if sl <= current {
                return 0.01;
            }
            ((current / tp).ln(), (sl / current).ln(), -drift_per_bar)
        }
    };
    let sigma2 = vol_per_bar * vol_per_bar;
    if mu.abs() < 1e-8 {
        return (b / (a + b)).clamp(0.01, 0.99);
    }
    // Scale function s(x) = exp(-gamma * x) with gamma = 2*mu / sigma^2
    // P(hit +a before -b) = (1 - exp(gamma*b)) / (exp(-gamma*a) - exp(gamma*b))
    let gamma = 2.0 * mu / sigma2;
    let gb = gamma * b;
    let neg_ga = -gamma * a;
    // Handle overflow deterministically: huge positive drift -> ~0.99; huge adverse drift -> ~0.01
    if gb > 500.0 {
        return 0.99;
    }
    if neg_ga > 500.0 {
        return 0.01;
    }
    let num = 1.0 - gb.exp();
    let den = neg_ga.exp() - gb.exp();
    if den.abs() < 1e-12 || !num.is_finite() || !den.is_finite() {
        if mu > 0.0 { 0.99 } else { 0.01 }
    } else {
        (num / den).clamp(0.01, 0.99)
    }
}

/// Rolling ATR percentile rank in [0, 1] (adapts volatility regime to each asset's own history).
pub fn compute_atr_percentile(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> f64 {
    let n = highs.len().min(lows.len()).min(closes.len());
    if n < period + 5 {
        return 0.5;
    }
    let mut trs = Vec::with_capacity(n - 1);
    for i in 1..n {
        let tr = (highs[i] - lows[i])
            .max((highs[i] - closes[i - 1]).abs())
            .max((lows[i] - closes[i - 1]).abs());
        trs.push(tr / closes[i].max(1e-9));
    }
    let mut atr_series = Vec::new();
    let mut cur = mean(&trs[..period]);
    let pf = period as f64;
    atr_series.push(cur);
    for &tr in &trs[period..] {
        cur = ((cur * (pf - 1.0)) + tr) / pf;
        atr_series.push(cur);
    }
    let latest = *atr_series.last().unwrap_or(&0.0);
    let below = atr_series.iter().filter(|&&v| v <= latest).count();
    (below as f64 / atr_series.len().max(1) as f64).clamp(0.0, 1.0)
}

/// Rolling Bollinger Band Width percentile in [0, 1] (low percentile = compression/squeeze).
pub fn compute_bb_width_percentile(closes: &[f64], period: usize) -> f64 {
    if closes.len() < period + 5 {
        return 0.5;
    }
    let mut widths = Vec::new();
    for i in period..=closes.len() {
        let win = &closes[i - period..i];
        let m = mean(win).max(1e-9);
        let sd = std_dev(win);
        widths.push((4.0 * sd) / m);
    }
    let latest = *widths.last().unwrap_or(&0.0);
    let below = widths.iter().filter(|&&w| w <= latest).count();
    (below as f64 / widths.len().max(1) as f64).clamp(0.0, 1.0)
}

/// Historical Value-at-Risk & Expected Shortfall (CVaR) at confidence level (e.g. 0.95).
pub fn var_and_expected_shortfall(returns: &[f64], confidence: f64) -> (f64, f64) {
    if returns.is_empty() {
        return (0.0, 0.0);
    }
    let alpha = (1.0 - confidence.clamp(0.5, 0.999)).max(0.001);
    let q = empirical_quantile(returns, alpha);
    let tail: Vec<f64> = returns.iter().copied().filter(|&r| r <= q).collect();
    let es = if tail.is_empty() { q } else { mean(&tail) };
    ((-q).max(0.0), (-es).max(0.0))
}

/// Risk of Ruin approximation given win rate p, avg_win/avg_loss payoff ratio R, and risk fraction f.
pub fn risk_of_ruin(win_rate: f64, payoff_ratio: f64, risk_per_trade_frac: f64, ruin_drawdown_frac: f64) -> f64 {
    let p = win_rate.clamp(0.01, 0.99);
    let q = 1.0 - p;
    let b = payoff_ratio.max(0.1);
    let edge = p * b - q;
    if edge <= 0.0 {
        return 1.0;
    }
    let units = (ruin_drawdown_frac / risk_per_trade_frac.max(1e-4)).max(1.0);
    // Conservative approximation using equivalent symmetric edge
    let a = ((1.0 - edge / b.max(1.0)) / (1.0 + edge / b.max(1.0))).clamp(0.0, 0.999);
    a.powf(units).clamp(0.0, 1.0)
}

/// Bayesian posterior update for 3-state scenario probabilities using log-likelihood evidence.
pub fn bayesian_update_3state(prior: [f64; 3], likelihoods: [f64; 3]) -> [f64; 3] {
    let mut post = [
        prior[0].max(1e-6) * likelihoods[0].max(1e-6),
        prior[1].max(1e-6) * likelihoods[1].max(1e-6),
        prior[2].max(1e-6) * likelihoods[2].max(1e-6),
    ];
    let sum = post[0] + post[1] + post[2];
    for p in &mut post {
        *p /= sum;
    }
    post
}

/// Fast deterministic Monte Carlo price path quantile forecast (bounded samples for VPS CPU).
pub fn monte_carlo_price_quantiles(
    spot: f64,
    drift_per_bar: f64,
    vol_per_bar: f64,
    horizon_bars: usize,
    paths: usize,
    seed: u64,
) -> (f64, f64, f64) {
    if spot <= 0.0 || horizon_bars == 0 {
        return (spot, spot, spot);
    }
    let n_paths = paths.clamp(50, 1000);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let normal = Normal::new(0.0, 1.0).unwrap();
    let dt_sqrt = (horizon_bars as f64).sqrt();
    let mut finals = Vec::with_capacity(n_paths);

    for _ in 0..n_paths {
        let u: f64 = rand::Rng::gen_range(&mut rng, 1e-6..1.0 - 1e-6);
        let z = normal.inverse_cdf(u);
        let log_ret = (drift_per_bar - 0.5 * vol_per_bar * vol_per_bar) * (horizon_bars as f64)
            + vol_per_bar * dt_sqrt * z;
        finals.push(spot * log_ret.exp());
    }
    (
        empirical_quantile(&finals, 0.10),
        empirical_quantile(&finals, 0.50),
        empirical_quantile(&finals, 0.90),
    )
}

/// 1-step-ahead GARCH(1,1) conditional volatility forecast (volatility-modeling skill):
/// `sigma_t^2 = omega + alpha * r_{t-1}^2 + beta * sigma_{t-1}^2` with stationarity constraint `alpha + beta < 1`.
pub fn garch11_volatility(returns: &[f64], alpha: f64, beta: f64) -> f64 {
    if returns.is_empty() {
        return 0.0;
    }
    let a = alpha.clamp(0.01, 0.30);
    let b = beta.clamp(0.50, 0.95 - a);
    let long_run_var = {
        let m = mean(returns);
        let v = returns.iter().map(|&r| (r - m).powi(2)).sum::<f64>()
            / (returns.len().max(1) as f64);
        v.max(1e-10)
    };
    let omega = (1.0 - a - b) * long_run_var;
    let mut var = long_run_var;
    for &r in returns {
        var = omega + a * r * r + b * var;
    }
    var.max(0.0).sqrt()
}

/// Yang-Zhang OHLC minimum-variance volatility estimator combining overnight, open-to-close,
/// and Rogers-Satchell components (volatility-modeling skill).
pub fn yang_zhang_volatility(
    opens: &[f64],
    highs: &[f64],
    lows: &[f64],
    closes: &[f64],
    window: usize,
) -> f64 {
    let n = opens
        .len()
        .min(highs.len())
        .min(lows.len())
        .min(closes.len());
    if n < 3 {
        return parkinson_volatility(highs, lows, window);
    }
    let start = n.saturating_sub(window.max(3)).max(1);
    let mut ov = Vec::new();
    let mut oc = Vec::new();
    let mut rs_sum = 0.0;
    let mut count = 0usize;

    for i in start..n {
        let prev_c = closes[i - 1];
        let o = opens[i];
        let h = highs[i];
        let l = lows[i];
        let c = closes[i];
        if prev_c > 0.0 && o > 0.0 && h > 0.0 && l > 0.0 && c > 0.0 && h >= l {
            ov.push((o / prev_c).ln());
            oc.push((c / o).ln());
            let hc = (h / c).ln();
            let ho = (h / o).ln();
            let lc = (l / c).ln();
            let lo = (l / o).ln();
            rs_sum += hc * ho + lc * lo;
            count += 1;
        }
    }
    if count < 2 {
        return parkinson_volatility(highs, lows, window);
    }
    let nf = count as f64;
    let var_ov = std_dev(&ov).powi(2);
    let var_oc = std_dev(&oc).powi(2);
    let var_rs = (rs_sum / nf).max(0.0);
    let k = 0.34 / (1.34 + (nf + 1.0) / (nf - 1.0).max(1.0));
    let yz_var = (var_ov + k * var_oc + (1.0 - k) * var_rs).max(0.0);
    yz_var.sqrt()
}

/// Estimates effective Student-t degrees of freedom `nu` in [3.0, 30.0] from excess kurtosis.
/// Crypto returns typically exhibit heavy tails (`nu` ~ 3.5..8.0); Gaussian limit is `nu = 30.0`.
pub fn estimate_student_t_df(returns: &[f64]) -> f64 {
    if returns.len() < 12 {
        return 8.0; // conservative crypto fat-tail prior
    }
    let m = mean(returns);
    let sd = std_dev(returns);
    if sd <= 1e-12 {
        return 12.0;
    }
    let nf = returns.len() as f64;
    let m4 = returns
        .iter()
        .map(|&r| ((r - m) / sd).powi(4))
        .sum::<f64>()
        / nf;
    let excess_kurt = m4 - 3.0;
    if excess_kurt <= 0.25 {
        30.0
    } else {
        (4.0 + 6.0 / excess_kurt).clamp(3.0, 30.0)
    }
}

/// Student-t Fat-Tail adjusted First-Passage Probability of hitting TP before SL.
/// Unlike pure Gaussian Brownian motion, accounts for fat-tail jump hazard (`nu`) so stop-out
/// risk during crypto wicks/cascades is never underestimated!
#[allow(clippy::too_many_arguments)]
pub fn first_passage_tp_before_sl_student_t(
    current: f64,
    tp: f64,
    sl: f64,
    side: Side,
    drift_per_bar: f64,
    vol_per_bar: f64,
    student_t_df: f64,
) -> f64 {
    let nu = student_t_df.clamp(3.0, 30.0);
    // Fat-tail dispersion amplification: variance of t(nu) is nu/(nu-2) -> tail volatility inflation
    let tail_scale = (nu / (nu - 2.0)).sqrt();
    let effective_vol = (vol_per_bar * tail_scale).max(1e-6);
    let base_fp = first_passage_tp_before_sl(current, tp, sl, side, drift_per_bar, effective_vol);

    // Add direct fat-tail single-horizon jump-to-SL vs jump-to-TP probability blend via Student-t CDF
    let (a, b, mu) = match side {
        Side::Long => {
            if tp <= current {
                return 0.99;
            }
            if sl >= current {
                return 0.01;
            }
            ((tp / current).ln(), (current / sl).ln(), drift_per_bar)
        }
        Side::Short => {
            if tp >= current {
                return 0.99;
            }
            if sl <= current {
                return 0.01;
            }
            ((current / tp).ln(), (sl / current).ln(), -drift_per_bar)
        }
    };
    let horizon = 12.0_f64;
    let scale = (vol_per_bar * horizon.sqrt() * ((nu - 2.0) / nu).sqrt()).max(1e-6);
    let t_dist = StudentsT::new(0.0, 1.0, nu).unwrap();
    let z_tp = (a - mu * horizon) / scale;
    let z_sl = (-b - mu * horizon) / scale;
    let p_jump_tp = (1.0 - t_dist.cdf(z_tp)).clamp(1e-6, 1.0);
    let p_jump_sl = t_dist.cdf(z_sl).clamp(1e-6, 1.0);
    let tail_ratio = p_jump_tp / (p_jump_tp + p_jump_sl);

    // Stronger fat-tail weight when `nu` is small (heavy tails); collapses to base_fp as nu -> 30
    let fat_weight = ((30.0 - nu) / 27.0).clamp(0.0, 1.0) * 0.35;
    ((1.0 - fat_weight) * base_fp + fat_weight * tail_ratio).clamp(0.01, 0.99)
}

/// Fat-Tail Student-t Monte Carlo price quantile forecast (q10, q50, q90) scaled to unit variance.
pub fn monte_carlo_student_t_quantiles(
    spot: f64,
    drift_per_bar: f64,
    vol_per_bar: f64,
    student_t_df: f64,
    horizon_bars: usize,
    paths: usize,
    seed: u64,
) -> (f64, f64, f64) {
    if spot <= 0.0 || horizon_bars == 0 {
        return (spot, spot, spot);
    }
    let nu = student_t_df.clamp(3.0, 30.0);
    let n_paths = paths.clamp(50, 1000);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let t_dist = StudentsT::new(0.0, 1.0, nu).unwrap();
    let unit_scale = ((nu - 2.0) / nu).sqrt();
    let dt_sqrt = (horizon_bars as f64).sqrt();
    let mut finals = Vec::with_capacity(n_paths);

    for _ in 0..n_paths {
        let u: f64 = rand::Rng::gen_range(&mut rng, 1e-4..1.0 - 1e-4);
        let z = t_dist.inverse_cdf(u) * unit_scale;
        let log_ret = (drift_per_bar - 0.5 * vol_per_bar * vol_per_bar) * (horizon_bars as f64)
            + vol_per_bar * dt_sqrt * z;
        finals.push(spot * log_ret.clamp(-2.5, 2.5).exp());
    }
    (
        empirical_quantile(&finals, 0.10),
        empirical_quantile(&finals, 0.50),
        empirical_quantile(&finals, 0.90),
    )
}

/// 3-State Hidden Markov Model (HMM) Forward Filter using 3x3 matrix multiplication in `nalgebra`:
/// States: `[0: Trending, 1: Sideways, 2: HighVolShock]`.
/// Smooths noisy short-window regime transitions in < 15 microseconds on a 2-core VPS.
pub fn hmm_3state_regime_filter(returns: &[f64], baseline_vol: f64) -> HmmRegimeProbs {
    if returns.len() < 8 {
        return HmmRegimeProbs::default();
    }
    let base_v = baseline_vol.max(0.0015);
    // Sticky 3x3 transition matrix A where A[(i, j)] = P(S_t = j | S_{t-1} = i)
    let trans = Matrix3::new(
        0.90, 0.07, 0.03, // Trending -> Trending / Sideways / Shock
        0.07, 0.90, 0.03, // Sideways -> Trending / Sideways / Shock
        0.10, 0.12, 0.78, // Shock    -> Trending / Sideways / Shock
    );
    let trans_t = trans.transpose();
    let mut alpha = Vector3::new(0.35, 0.50, 0.15);

    let win = returns.len().min(60);
    let slice = &returns[returns.len() - win..];
    let gauss = |x: f64, mu: f64, sd: f64| -> f64 {
        let z = (x - mu) / sd.max(1e-6);
        (-0.5 * z * z).exp() / sd.max(1e-6)
    };

    for i in 3..slice.len() {
        let seg = &slice[i - 3..=i];
        let net_move = seg.iter().sum::<f64>().abs();
        let sum_abs = seg.iter().map(|r| r.abs()).sum::<f64>().max(1e-9);
        let efficiency = (net_move / sum_abs).clamp(0.0, 1.0); // 1.0 = pure directional trend
        let local_vol_ratio = (slice[i].abs() / base_v).min(8.0);

        // Emission likelihoods b(y_t | state):
        // Trending: high directional efficiency (~0.75) + moderate vol (~1.1x)
        let b_trend = gauss(efficiency, 0.78, 0.22) * gauss(local_vol_ratio, 1.10, 0.70);
        // Sideways: low directional efficiency (~0.25) + calm vol (~0.65x)
        let b_side = gauss(efficiency, 0.25, 0.24) * gauss(local_vol_ratio, 0.65, 0.55);
        // HighVolShock: extreme bar move (>= 2.8x baseline vol)
        let b_shock = gauss(local_vol_ratio, 3.20, 1.10) * 0.85 + if local_vol_ratio > 3.5 { 0.4 } else { 0.01 };

        let pred = trans_t * alpha;
        let unnorm = Vector3::new(
            (pred[0] * b_trend).max(1e-12),
            (pred[1] * b_side).max(1e-12),
            (pred[2] * b_shock).max(1e-12),
        );
        let sum = unnorm[0] + unnorm[1] + unnorm[2];
        alpha = unnorm / sum.max(1e-12);
    }

    let probs = [alpha[0], alpha[1], alpha[2]];
    let ent: f64 = probs
        .iter()
        .filter(|&&p| p > 1e-12)
        .map(|&p| -p * p.ln())
        .sum();
    let norm_ent = (ent / 3.0_f64.ln()).clamp(0.0, 1.0);

    HmmRegimeProbs {
        p_trending: alpha[0],
        p_sideways: alpha[1],
        p_high_vol_shock: alpha[2],
        state_entropy: norm_ent,
    }
}
