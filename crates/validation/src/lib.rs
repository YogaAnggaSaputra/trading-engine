use backtesting::{run_backtest_with_spec, BacktestConfig};
use domain::{Candle, ContractSpec, RiskHardLimits};
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use statistics::{block_bootstrap_mean, mean, std_dev, BootstrapSummary};
use statrs::distribution::{ContinuousCDF, Normal};
use strategy::QuantStrategy;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WalkForwardFold {
    pub fold_index: usize,
    pub train_bars: usize,
    pub embargo_bars: usize,
    pub test_bars: usize,
    pub oos_trades: usize,
    pub oos_net_expectancy_r: f64,
    pub oos_profit_factor: Option<f64>,
    pub oos_max_drawdown_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WalkForwardValidationReport {
    pub folds: Vec<WalkForwardFold>,
    pub total_oos_trades: usize,
    pub aggregate_oos_expectancy_r: f64,
    /// Real realized aggregate OOS profit factor (`sum(winning_net_pnl) / sum(|losing_net_pnl|)`),
    /// eliminating any linear approximation in `research-worker`.
    #[serde(default)]
    pub aggregate_oos_profit_factor: Option<f64>,
    pub observed_sharpe_per_trade: f64,
    /// Bailey & Lopez de Prado Probabilistic Sharpe Ratio P(SR > 0) adjusting for skewness & kurtosis.
    pub probabilistic_sharpe_pvalue: f64,
    /// Deflated Sharpe Ratio P(SR > E[max SR]) adjusting for multiple testing (`num_trials`).
    pub deflated_sharpe_pvalue: f64,
    pub bootstrap: BootstrapSummary,
    pub embargo_bars_per_fold: usize,
    pub too_good_red_flag: bool,
    pub passed_gate: bool,
    pub summary: String,
}

/// Computes Bailey & Lopez de Prado Probabilistic Sharpe Ratio `PSR(SR*) = Phi((SR - SR*) / sigma_SR)`
/// accounting for non-normal skewness & excess kurtosis in crypto return distributions.
pub fn probabilistic_sharpe_ratio(returns: &[f64], benchmark_sr: f64) -> f64 {
    let n = returns.len();
    if n < 5 {
        return 0.0;
    }
    let m = mean(returns);
    let sd = std_dev(returns);
    if sd <= 1e-12 {
        return 0.0;
    }
    let sr = m / sd;
    let nf = n as f64;
    let m3 = returns.iter().map(|&r| ((r - m) / sd).powi(3)).sum::<f64>() / nf;
    let m4 = returns.iter().map(|&r| ((r - m) / sd).powi(4)).sum::<f64>() / nf;
    let kurt = m4.max(1.0);
    let sr_var = ((1.0 - m3 * sr + ((kurt - 1.0) / 4.0) * sr * sr) / (nf - 1.0)).max(1e-9);
    let norm = Normal::new(0.0, 1.0).unwrap();
    norm.cdf((sr - benchmark_sr) / sr_var.sqrt()).clamp(0.0, 1.0)
}

/// Computes Lopez de Prado Deflated Sharpe Ratio (DSR) probability (walk-forward-validation skill).
/// Adjusts observed Sharpe ratio for multiple testing (`num_trials`), sample length, skewness & kurtosis.
pub fn deflated_sharpe_ratio(returns: &[f64], num_trials: usize) -> (f64, f64) {
    let n = returns.len();
    if n < 5 {
        return (0.0, 0.0);
    }
    let m = mean(returns);
    let sd = std_dev(returns);
    if sd <= 1e-12 {
        return (0.0, 0.0);
    }
    let sr = m / sd;

    // Sample skewness and kurtosis (non-excess)
    let nf = n as f64;
    let m3 = returns.iter().map(|&r| ((r - m) / sd).powi(3)).sum::<f64>() / nf;
    let m4 = returns.iter().map(|&r| ((r - m) / sd).powi(4)).sum::<f64>() / nf;
    let kurt = m4.max(1.0);

    let sr_var = ((1.0 - m3 * sr + ((kurt - 1.0) / 4.0) * sr * sr) / (nf - 1.0)).max(1e-9);
    let sr_std = sr_var.sqrt();

    let norm = Normal::new(0.0, 1.0).unwrap();
    let trials = num_trials.max(1) as f64;
    let expected_max_sr = if trials <= 1.0 {
        0.0
    } else {
        let euler = std::f64::consts::EULER_GAMMA;
        let p1 = (1.0 - 1.0 / trials).clamp(1e-6, 1.0 - 1e-6);
        let p2 = (1.0 - 1.0 / (trials * std::f64::consts::E)).clamp(1e-6, 1.0 - 1e-6);
        ((1.0 - euler) * norm.inverse_cdf(p1) + euler * norm.inverse_cdf(p2)) * sr_std
    };

    let dsr = norm.cdf((sr - expected_max_sr) / sr_std);
    (sr, dsr.clamp(0.0, 1.0))
}

/// Purged & Embargoed Walk-Forward + Block Bootstrap + Deflated Sharpe Validation Engine
/// (implements `walk-forward-validation` & `backtest-expert` skills + PRD Doc 07 Sec 1).
pub fn run_walk_forward_validation(
    candles: &[Candle],
    cfg: &BacktestConfig,
    limits: &RiskHardLimits,
    num_folds: usize,
    variants_tested_for_overfit_penalty: usize,
) -> WalkForwardValidationReport {
    run_walk_forward_validation_with_strategies(
        candles,
        cfg,
        limits,
        num_folds,
        variants_tested_for_overfit_penalty,
        None,
        None,
    )
}

/// Evaluates a specific candidate `custom_strategies` suite (with optional real `ContractSpec`)
/// across purged/embargoed out-of-sample walk-forward folds and computes exact aggregate Profit Factor.
pub fn run_walk_forward_validation_with_strategies(
    candles: &[Candle],
    cfg: &BacktestConfig,
    limits: &RiskHardLimits,
    num_folds: usize,
    variants_tested_for_overfit_penalty: usize,
    spec_override: Option<&ContractSpec>,
    custom_strategies: Option<&[Box<dyn QuantStrategy>]>,
) -> WalkForwardValidationReport {
    let k = num_folds.clamp(2, 8);
    // Embargo gap between train and test to remove serial correlation / label overlap leakage
    // (12-48 bars on 5m candles per walk-forward-validation skill)
    let embargo_bars = (candles.len() / 32).clamp(12, 48);
    let usable = candles.len().saturating_sub(embargo_bars * k);
    let fold_size = usable / (k + 1);

    let mut folds = Vec::new();
    let mut all_oos_r: Vec<f64> = Vec::new();
    let mut agg_gross_profit = 0.0_f64;
    let mut agg_gross_loss = 0.0_f64;
    let mut any_too_good = false;

    if fold_size >= 40 {
        for f in 0..k {
            let train_end = fold_size * (f + 1);
            let test_start = (train_end + embargo_bars).min(candles.len());
            let test_end = (test_start + fold_size).min(candles.len());
            if test_end <= test_start + 30 {
                break;
            }
            let test_slice = &candles[test_start..test_end];
            let rep = run_backtest_with_spec(test_slice, cfg, limits, spec_override, custom_strategies);
            if rep.too_good_red_flag {
                any_too_good = true;
            }
            for t in &rep.trades {
                all_oos_r.push(t.r_multiple.to_f64().unwrap_or(0.0));
                let pnl = t.net_pnl.to_f64().unwrap_or(0.0);
                if pnl > 0.0 {
                    agg_gross_profit += pnl;
                } else if pnl < 0.0 {
                    agg_gross_loss += pnl.abs();
                }
            }
            folds.push(WalkForwardFold {
                fold_index: f + 1,
                train_bars: train_end,
                embargo_bars,
                test_bars: test_slice.len(),
                oos_trades: rep.total_trades,
                oos_net_expectancy_r: rep.net_expectancy_r,
                oos_profit_factor: rep.profit_factor,
                oos_max_drawdown_pct: rep.max_drawdown_pct.to_f64().unwrap_or(0.0),
            });
        }
    }

    let total_oos_trades = all_oos_r.len();
    let raw_exp = if total_oos_trades > 0 {
        all_oos_r.iter().sum::<f64>() / (total_oos_trades as f64)
    } else {
        0.0
    };
    let aggregate_oos_profit_factor = if agg_gross_loss > 1e-9 {
        Some(agg_gross_profit / agg_gross_loss)
    } else {
        None
    };

    let psr_p = probabilistic_sharpe_ratio(&all_oos_r, 0.0);
    let (observed_sr, dsr_p) = deflated_sharpe_ratio(&all_oos_r, variants_tested_for_overfit_penalty);
    let bootstrap = block_bootstrap_mean(&all_oos_r, 3, 400, 1337);

    // Strict production qualification gate (backtest-expert + walk-forward-validation skills):
    // - Absolute minimum 30 OOS trades
    // - Positive net expectancy after all costs
    // - Probabilistic Sharpe Ratio >= 0.90 & Deflated Sharpe Ratio >= 0.85 (accounts for multiple testing!)
    // - Block Bootstrap probability of positive mean >= 75%
    // - Must NOT trigger "too good to be true" look-ahead red flag
    let passed_gate = total_oos_trades >= 30
        && raw_exp > 0.05
        && psr_p >= 0.90
        && dsr_p >= 0.85
        && bootstrap.prob_positive >= 0.75
        && !any_too_good;

    let summary = if passed_gate {
        format!(
            "PASSED Purged Walk-Forward (embargo={embargo_bars} bars): {total_oos_trades} OOS trades, E[R]={raw_exp:+.3}, PSR={psr_p:.2}, DSR={dsr_p:.2}, Bootstrap P(>0)={:.0}%",
            bootstrap.prob_positive * 100.0
        )
    } else {
        format!(
            "NOT YET QUALIFIED (embargo={embargo_bars} bars): {total_oos_trades} OOS trades (min 30), E[R]={raw_exp:+.3}, PSR={psr_p:.2}, DSR={dsr_p:.2}, Bootstrap P(>0)={:.0}%, too_good_flag={any_too_good}",
            bootstrap.prob_positive * 100.0
        )
    };

    WalkForwardValidationReport {
        folds,
        total_oos_trades,
        aggregate_oos_expectancy_r: raw_exp,
        aggregate_oos_profit_factor,
        observed_sharpe_per_trade: observed_sr,
        probabilistic_sharpe_pvalue: psr_p,
        deflated_sharpe_pvalue: dsr_p,
        bootstrap,
        embargo_bars_per_fold: embargo_bars,
        too_good_red_flag: any_too_good,
        passed_gate,
        summary,
    }
}
