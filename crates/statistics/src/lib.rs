use rand::Rng;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Online numerically stable Welford mean & variance accumulator (O(1) memory).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WelfordStats {
    count: u64,
    mean: f64,
    m2: f64,
}

impl WelfordStats {
    pub fn update(&mut self, x: f64) {
        if !x.is_finite() {
            return;
        }
        self.count += 1;
        let delta = x - self.mean;
        self.mean += delta / (self.count as f64);
        let delta2 = x - self.mean;
        self.m2 += delta * delta2;
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn mean(&self) -> f64 {
        self.mean
    }

    pub fn variance(&self) -> f64 {
        if self.count < 2 {
            0.0
        } else {
            self.m2 / ((self.count - 1) as f64)
        }
    }

    pub fn std_dev(&self) -> f64 {
        self.variance().sqrt()
    }

    pub fn z_score(&self, x: f64) -> f64 {
        let sd = self.std_dev();
        if sd <= 1e-12 {
            0.0
        } else {
            (x - self.mean) / sd
        }
    }
}

pub fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.iter().sum::<f64>() / (xs.len() as f64)
}

pub fn std_dev(xs: &[f64]) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let m = mean(xs);
    let var = xs.iter().map(|&x| (x - m).powi(2)).sum::<f64>() / ((xs.len() - 1) as f64);
    var.sqrt()
}

/// Pearson correlation coefficient in [-1, 1].
pub fn pearson_correlation(x: &[f64], y: &[f64]) -> f64 {
    let n = x.len().min(y.len());
    if n < 3 {
        return 0.0;
    }
    let mx = mean(&x[..n]);
    let my = mean(&y[..n]);
    let mut num = 0.0;
    let mut dx = 0.0;
    let mut dy = 0.0;
    for i in 0..n {
        let vx = x[i] - mx;
        let vy = y[i] - my;
        num += vx * vy;
        dx += vx * vx;
        dy += vy * vy;
    }
    let denom = (dx * dy).sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (num / denom).clamp(-1.0, 1.0)
    }
}

/// Spearman rank correlation coefficient in [-1, 1].
pub fn spearman_correlation(x: &[f64], y: &[f64]) -> f64 {
    let n = x.len().min(y.len());
    if n < 3 {
        return 0.0;
    }
    let rx = ranks(&x[..n]);
    let ry = ranks(&y[..n]);
    pearson_correlation(&rx, &ry)
}

fn ranks(data: &[f64]) -> Vec<f64> {
    let mut indexed: Vec<(usize, f64)> = data.iter().copied().enumerate().collect();
    indexed.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = vec![0.0; data.len()];
    let mut i = 0;
    while i < indexed.len() {
        let mut j = i;
        while j + 1 < indexed.len() && (indexed[j + 1].1 - indexed[i].1).abs() < 1e-12 {
            j += 1;
        }
        let avg_rank = ((i + j) as f64) / 2.0 + 1.0;
        for k in i..=j {
            out[indexed[k].0] = avg_rank;
        }
        i = j + 1;
    }
    out
}

/// Empirical quantile in [0, 1] via linear interpolation.
pub fn empirical_quantile(data: &[f64], q: f64) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<f64> = data.iter().copied().filter(|x| x.is_finite()).collect();
    if sorted.is_empty() {
        return 0.0;
    }
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let qc = q.clamp(0.0, 1.0);
    let pos = qc * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - (lo as f64);
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

/// Normalized Shannon Entropy in [0, 1] over discretized return bins.
/// Values near 1.0 indicate high randomness / noise; values near 0.0 indicate structured drift.
pub fn normalized_shannon_entropy(values: &[f64], bins: usize) -> f64 {
    let bins = bins.max(2);
    if values.len() < bins {
        return 1.0;
    }
    let min_v = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let range = max_v - min_v;
    if range <= 1e-12 {
        return 0.0;
    }
    let mut counts = vec![0usize; bins];
    for &v in values {
        let idx = (((v - min_v) / range) * (bins as f64)).floor() as usize;
        counts[idx.min(bins - 1)] += 1;
    }
    let n = values.len() as f64;
    let entropy: f64 = counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = (c as f64) / n;
            -p * p.ln()
        })
        .sum();
    let max_entropy = (bins as f64).ln();
    (entropy / max_entropy).clamp(0.0, 1.0)
}

/// Computes Brier score: mean((p_i - y_i)^2) where y_i in {0.0, 1.0}. Lower is better (0.25 = coin flip).
pub fn brier_score(predictions: &[(f64, bool)]) -> f64 {
    if predictions.is_empty() {
        return 0.25;
    }
    let sum: f64 = predictions
        .iter()
        .map(|&(p, y)| {
            let yi = if y { 1.0 } else { 0.0 };
            (p.clamp(0.0, 1.0) - yi).powi(2)
        })
        .sum();
    sum / (predictions.len() as f64)
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CalibrationBin {
    pub bucket_low: f64,
    pub bucket_high: f64,
    pub count: usize,
    pub mean_predicted: f64,
    pub empirical_rate: f64,
    pub calibration_gap: f64,
}

/// Computes reliability calibration bins to detect overconfidence (PRD Doc 03 Sec 5).
pub fn reliability_calibration(predictions: &[(f64, bool)], num_bins: usize) -> Vec<CalibrationBin> {
    let k = num_bins.max(2);
    let mut buckets: Vec<Vec<(f64, bool)>> = vec![Vec::new(); k];
    for &(p, y) in predictions {
        let pc = p.clamp(0.0, 1.0);
        let idx = ((pc * (k as f64)).floor() as usize).min(k - 1);
        buckets[idx].push((pc, y));
    }
    buckets
        .into_iter()
        .enumerate()
        .map(|(i, items)| {
            let lo = (i as f64) / (k as f64);
            let hi = ((i + 1) as f64) / (k as f64);
            let count = items.len();
            if count == 0 {
                CalibrationBin {
                    bucket_low: lo,
                    bucket_high: hi,
                    count: 0,
                    mean_predicted: (lo + hi) / 2.0,
                    empirical_rate: (lo + hi) / 2.0,
                    calibration_gap: 0.0,
                }
            } else {
                let mp = items.iter().map(|(p, _)| *p).sum::<f64>() / (count as f64);
                let er = items.iter().filter(|(_, y)| *y).count() as f64 / (count as f64);
                CalibrationBin {
                    bucket_low: lo,
                    bucket_high: hi,
                    count,
                    mean_predicted: mp,
                    empirical_rate: er,
                    calibration_gap: mp - er,
                }
            }
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BootstrapSummary {
    pub mean_estimate: f64,
    pub ci_low_95: f64,
    pub ci_high_95: f64,
    pub prob_positive: f64,
    pub samples: usize,
}

/// Deterministic Moving Block Bootstrap preserving autocorrelation in time-series trade returns.
pub fn block_bootstrap_mean(
    series: &[f64],
    block_size: usize,
    iterations: usize,
    seed: u64,
) -> BootstrapSummary {
    if series.is_empty() {
        return BootstrapSummary {
            mean_estimate: 0.0,
            ci_low_95: 0.0,
            ci_high_95: 0.0,
            prob_positive: 0.0,
            samples: 0,
        };
    }
    let n = series.len();
    let b = block_size.clamp(1, n);
    let iters = iterations.clamp(50, 5000);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut means = Vec::with_capacity(iters);

    for _ in 0..iters {
        let mut sum = 0.0;
        let mut count = 0usize;
        while count < n {
            let start = rng.gen_range(0..n);
            for offset in 0..b {
                if count >= n {
                    break;
                }
                sum += series[(start + offset) % n];
                count += 1;
            }
        }
        means.push(sum / (n as f64));
    }

    let pos = means.iter().filter(|&&m| m > 0.0).count() as f64 / (iters as f64);
    BootstrapSummary {
        mean_estimate: mean(&means),
        ci_low_95: empirical_quantile(&means, 0.025),
        ci_high_95: empirical_quantile(&means, 0.975),
        prob_positive: pos,
        samples: iters,
    }
}

/// Empirical symmetric Lower-Tail Dependence coefficient in [0, 1] (correlation-analysis skill):
/// Measures co-crash probability `0.5 * (P(Y <= Q_y(q) | X <= Q_x(q)) + P(X <= Q_x(q) | Y <= Q_y(q)))`.
/// Captures crypto pairs that appear loosely correlated normally but crash simultaneously under stress.
pub fn lower_tail_dependence(x: &[f64], y: &[f64], q: f64) -> f64 {
    let n = x.len().min(y.len());
    if n < 20 {
        return 0.0;
    }
    let xs = &x[x.len() - n..];
    let ys = &y[y.len() - n..];
    let qc = q.clamp(0.02, 0.25);
    let qx = empirical_quantile(xs, qc);
    let qy = empirical_quantile(ys, qc);

    let mut count_x = 0usize;
    let mut count_y = 0usize;
    let mut count_both = 0usize;
    for i in 0..n {
        let bx = xs[i] <= qx;
        let by = ys[i] <= qy;
        if bx {
            count_x += 1;
        }
        if by {
            count_y += 1;
        }
        if bx && by {
            count_both += 1;
        }
    }
    if count_x == 0 || count_y == 0 {
        return 0.0;
    }
    let p_y_given_x = count_both as f64 / count_x as f64;
    let p_x_given_y = count_both as f64 / count_y as f64;
    (0.5 * (p_y_given_x + p_x_given_y)).clamp(0.0, 1.0)
}

/// Discrete Ornstein-Uhlenbeck AR(1) Mean-Reversion Half-Life estimator in bars (mean-reversion skill).
/// Fits `Delta y_t = alpha + beta * y_{t-1} + eps_t` on log-prices via OLS.
/// Returns `None` if `beta >= 0` (non-stationary / random walk / trending — NOT mean-reverting).
pub fn ou_half_life_bars(prices: &[f64]) -> Option<f64> {
    let log_p: Vec<f64> = prices
        .iter()
        .copied()
        .filter(|&p| p.is_finite() && p > 0.0)
        .map(f64::ln)
        .collect();
    if log_p.len() < 16 {
        return None;
    }
    let m = log_p.len() - 1;
    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    for i in 0..m {
        sum_x += log_p[i];
        sum_y += log_p[i + 1] - log_p[i];
    }
    let mx = sum_x / (m as f64);
    let my = sum_y / (m as f64);

    let mut num = 0.0;
    let mut den = 0.0;
    for i in 0..m {
        let dx = log_p[i] - mx;
        let dy = (log_p[i + 1] - log_p[i]) - my;
        num += dx * dy;
        den += dx * dx;
    }
    if den <= 1e-12 {
        return None;
    }
    let beta = num / den;
    // Mean reversion requires strictly negative beta in (-1, 0)
    if beta >= -1e-5 {
        return None;
    }
    let phi = 1.0 + beta;
    let hl = if phi > 1e-6 {
        -2.0_f64.ln() / phi.ln()
    } else {
        1.0
    };
    if hl.is_finite() && hl > 0.0 {
        Some(hl.min(500.0))
    } else {
        None
    }
}

/// Lower bound of the Wilson Score confidence interval for empirical win rate (kelly-criterion skill).
/// Automatically penalizes small trade samples to prevent Kelly overbetting.
pub fn wilson_lower_bound(wins: usize, total: usize, z: f64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let n = total as f64;
    let p = (wins as f64 / n).clamp(0.0, 1.0);
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = p + z2 / (2.0 * n);
    let spread = z * ((p * (1.0 - p) + z2 / (4.0 * n)) / n).max(0.0).sqrt();
    ((center - spread) / denom).clamp(0.0, 1.0)
}

/// Fractional Kelly optimal bet fraction `f = mult * max(0, (p*b - (1-p)) / b)` (kelly-criterion skill).
/// Recommended `kelly_mult` is `0.25` (Quarter-Kelly) to `0.50` (Half-Kelly); returns `0.0` if edge <= 0.
pub fn fractional_kelly_risk_fraction(win_prob: f64, payoff_rr: f64, kelly_mult: f64) -> f64 {
    if !win_prob.is_finite() || !payoff_rr.is_finite() || payoff_rr <= 1e-6 {
        return 0.0;
    }
    let p = win_prob.clamp(0.0, 1.0);
    let q = 1.0 - p;
    let edge = p * payoff_rr - q;
    if edge <= 0.0 {
        return 0.0;
    }
    let full_kelly = edge / payoff_rr;
    (full_kelly * kelly_mult.clamp(0.05, 0.50)).clamp(0.0, 0.25)
}

/// Positive-definite EWMA Covariance Matrix stabilized with Ledoit-Wolf Constant-Correlation Shrinkage.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ShrinkageCovarianceMatrix {
    pub assets: Vec<String>,
    pub matrix: Vec<Vec<f64>>,
    pub shrinkage_intensity: f64,
    pub sample_length: usize,
}

/// Computes an EWMA (`lambda` e.g. 0.94) sample covariance matrix across multiple aligned return series,
/// then applies Ledoit-Wolf constant-correlation shrinkage `Sigma = (1 - delta) * S + delta * F`
/// for stable portfolio risk budgeting during short windows & crypto crash regimes.
pub fn ewma_ledoit_wolf_covariance(
    asset_names: &[String],
    return_series: &[Vec<f64>],
    lambda: f64,
) -> ShrinkageCovarianceMatrix {
    let p = asset_names.len().min(return_series.len());
    if p == 0 {
        return ShrinkageCovarianceMatrix {
            assets: vec![],
            matrix: vec![],
            shrinkage_intensity: 0.0,
            sample_length: 0,
        };
    }
    let n = return_series[..p]
        .iter()
        .map(|s| s.len())
        .min()
        .unwrap_or(0);
    if n < 5 {
        let diag = (0..p)
            .map(|i| {
                let mut row = vec![0.0; p];
                row[i] = 0.0004;
                row
            })
            .collect();
        return ShrinkageCovarianceMatrix {
            assets: asset_names[..p].to_vec(),
            matrix: diag,
            shrinkage_intensity: 1.0,
            sample_length: n,
        };
    }

    let lam = lambda.clamp(0.80, 0.99);
    // Align trailing `n` returns and compute exponentially weighted means
    let slices: Vec<&[f64]> = return_series[..p]
        .iter()
        .map(|s| &s[s.len() - n..])
        .collect();

    let mut weights = Vec::with_capacity(n);
    let mut w_sum = 0.0;
    for t in 0..n {
        let w = lam.powi((n - 1 - t) as i32);
        weights.push(w);
        w_sum += w;
    }
    for w in &mut weights {
        *w /= w_sum.max(1e-12);
    }

    let mut means = vec![0.0; p];
    for i in 0..p {
        let mut m = 0.0;
        for t in 0..n {
            m += weights[t] * slices[i][t];
        }
        means[i] = m;
    }

    // EWMA sample covariance S
    let mut s_mat = vec![vec![0.0; p]; p];
    for i in 0..p {
        for j in i..p {
            let mut cov = 0.0;
            for t in 0..n {
                cov += weights[t] * (slices[i][t] - means[i]) * (slices[j][t] - means[j]);
            }
            s_mat[i][j] = cov;
            s_mat[j][i] = cov;
        }
        s_mat[i][i] = s_mat[i][i].max(1e-10);
    }

    // Ledoit-Wolf constant-correlation target F:
    // F_ii = S_ii, F_ij = r_bar * sqrt(S_ii * S_jj)
    let mut corr_sum = 0.0;
    let mut corr_cnt = 0usize;
    for i in 0..p {
        for j in (i + 1)..p {
            let denom = (s_mat[i][i] * s_mat[j][j]).sqrt().max(1e-12);
            corr_sum += (s_mat[i][j] / denom).clamp(-1.0, 1.0);
            corr_cnt += 1;
        }
    }
    let r_bar = if corr_cnt > 0 {
        (corr_sum / corr_cnt as f64).clamp(-0.95, 0.95)
    } else {
        0.0
    };

    // Adaptive shrinkage intensity delta in [0.15, 0.85] (stronger shrinkage when p/n ratio is high)
    let delta = (((p as f64) + 2.0) / ((n as f64) + (p as f64) + 2.0)).clamp(0.15, 0.85);
    let mut shrunk = vec![vec![0.0; p]; p];
    for i in 0..p {
        for j in 0..p {
            let f_ij = if i == j {
                s_mat[i][i]
            } else {
                r_bar * (s_mat[i][i] * s_mat[j][j]).sqrt()
            };
            shrunk[i][j] = (1.0 - delta) * s_mat[i][j] + delta * f_ij;
        }
    }

    ShrinkageCovarianceMatrix {
        assets: asset_names[..p].to_vec(),
        matrix: shrunk,
        shrinkage_intensity: delta,
        sample_length: n,
    }
}

/// Computes exact portfolio return volatility `sigma_p = sqrt(w^T * Sigma * w)` (correlation-risk skill).
pub fn portfolio_volatility(weights: &[f64], cov: &[Vec<f64>]) -> f64 {
    let p = weights.len().min(cov.len());
    if p == 0 {
        return 0.0;
    }
    let mut var = 0.0;
    for i in 0..p {
        if cov[i].len() < p {
            continue;
        }
        for j in 0..p {
            var += weights[i] * cov[i][j] * weights[j];
        }
    }
    var.max(0.0).sqrt()
}

/// 1D Self-Exciting Hawkes Process output for real-time Liquidation Cascade detection.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HawkesIntensityResult {
    /// Self-exciting intensity of forced BUY liquidations (shorts getting liquidated -> short squeeze cascade).
    pub buy_liq_intensity: f64,
    /// Self-exciting intensity of forced SELL liquidations (longs getting liquidated -> long dump cascade).
    pub sell_liq_intensity: f64,
    pub total_intensity: f64,
    pub branching_ratio: f64,
    pub cascade_active: bool,
}

/// Evaluates 1D exponential-kernel Hawkes Process intensity `lambda(t) = mu + sum alpha * w_i * exp(-beta * (t - t_i))`
/// over recent liquidation events `(timestamp_secs, notional_usdt, is_buy_liquidation)`.
/// Detects self-exciting liquidation cascades within seconds in O(N) time.
pub fn hawkes_liquidation_intensity(
    events: &[(f64, f64, bool)],
    now_secs: f64,
    mu: f64,
    alpha: f64,
    beta: f64,
) -> HawkesIntensityResult {
    let beta_safe = beta.max(1e-4);
    let mut buy_exc = 0.0;
    let mut sell_exc = 0.0;

    for &(ts, notional, is_buy) in events {
        let dt = (now_secs - ts).max(0.0);
        // Ignore events older than 10 decay half-lives (~5 minutes for beta = 1/30s)
        if dt * beta_safe > 10.0 {
            continue;
        }
        let size_weight = (notional / 50_000.0).clamp(0.25, 8.0);
        let contrib = alpha * size_weight * (-beta_safe * dt).exp();
        if is_buy {
            buy_exc += contrib;
        } else {
            sell_exc += contrib;
        }
    }

    let buy_intensity = mu + buy_exc;
    let sell_intensity = mu + sell_exc;
    let total = mu + buy_exc + sell_exc;
    let branching_ratio = (alpha / beta_safe).min(0.99);
    let cascade_active = buy_intensity >= 2.2 || sell_intensity >= 2.2 || total >= 2.8;

    HawkesIntensityResult {
        buy_liq_intensity: buy_intensity,
        sell_liq_intensity: sell_intensity,
        total_intensity: total,
        branching_ratio,
        cascade_active,
    }
}
