use adaptive_learning::AdaptiveLearningEngine;
use capital_management::KellyVolContext;
use chrono::{DateTime, Duration, TimeZone, Utc};
use decision::{evaluate_entry_decision, TradeAction};
use derivatives::{analyze_derivatives, estimate_funding_cost_usdt};
use domain::{
    Candle, ContractSpec, DerivativesMetrics, Position, RiskHardLimits, Side, Symbol, Timeframe,
    TradeRecord,
};
use entry_intelligence::{evaluate_entry_timing, EntryTimingVerdict, PullbackWatchlist};
use execution::decide_entry_order_routing;
use exit_intelligence::{
    adapt_tp_plan_for_notional, build_predictive_tp_plan, evaluate_dynamic_exit,
    evaluate_trade_thesis, ExitAction,
};
use liquidity::analyze_liquidity;
use market_structure::analyze_market_structure;
use order_flow::analyze_order_flow;
use portfolio::PortfolioBook;
use position::PositionLifecycleFsm;
use prediction::generate_prediction;
use profit_protection::evaluate_profit_protection_with_spike;
use quantitative::compute_shared_features;
use regime::assess_regime;
use risk::RiskGateway;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use simulation::ExecutionCostModel;
use std::collections::HashMap;
use strategy::{
    default_strategy_suite, evaluate_strategy_suite_with_consensus, is_range_or_reversal_strategy,
    QuantStrategy, StrategyContext,
};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProfitFactorStatus {
    Finite,
    NoLosses,
    UndefinedZeroGross,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BacktestConfig {
    pub symbol: Symbol,
    pub initial_equity_usdt: Decimal,
    pub cost_model: ExecutionCostModel,
    pub warmup_bars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BacktestReport {
    pub symbol: Symbol,
    pub bars_processed: usize,
    pub total_trades: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate: f64,
    pub gross_pnl_usdt: Decimal,
    pub total_fees_usdt: Decimal,
    pub total_funding_usdt: Decimal,
    pub total_slippage_usdt: Decimal,
    pub net_pnl_usdt: Decimal,
    pub final_equity_usdt: Decimal,
    pub max_drawdown_pct: Decimal,
    pub profit_factor: Option<f64>,
    pub profit_factor_status: ProfitFactorStatus,
    pub net_expectancy_r: f64,
    pub too_good_red_flag: bool,
    pub trades: Vec<TradeRecord>,
}

/// Aggregates lower-timeframe candles into real Higher-Timeframe bars (e.g. 12x 5m -> 1H)
/// so Multi-Timeframe validation in backtesting has zero lookahead and genuine HTF structure.
fn aggregate_htf(ltf: &[Candle], factor: usize) -> Vec<Candle> {
    let f = factor.max(2);
    if ltf.len() < f {
        return ltf.to_vec();
    }
    let mut out = Vec::with_capacity(ltf.len() / f);
    for chunk in ltf.chunks_exact(f) {
        let first = &chunk[0];
        let last = &chunk[f - 1];
        let high = chunk.iter().map(|c| c.high).max().unwrap_or(first.high);
        let low = chunk.iter().map(|c| c.low).min().unwrap_or(first.low);
        let vol: Decimal = chunk.iter().map(|c| c.volume).sum();
        let qvol: Decimal = chunk.iter().map(|c| c.quote_volume).sum();
        let trades: u64 = chunk.iter().map(|c| c.trades).sum();
        out.push(Candle {
            symbol: first.symbol.clone(),
            timeframe: Timeframe::H1,
            open_time: first.open_time,
            close_time: last.close_time,
            open: first.open,
            high,
            low,
            close: last.close,
            volume: vol,
            quote_volume: qvol,
            trades,
            is_closed: true,
        });
    }
    out
}

/// Checks whether a Binance Futures 8-hour UTC funding settlement (00:00, 08:00, 16:00 UTC)
/// occurred between the previous bar and the current bar.
fn crossed_8h_funding_boundary(prev: &Candle, curr: &Candle) -> bool {
    let prev_bucket = prev.close_time.timestamp() / (8 * 3600);
    let curr_bucket = curr.close_time.timestamp() / (8 * 3600);
    curr_bucket > prev_bucket
}

/// Computes the exact upcoming Binance Futures 8-hour UTC funding settlement (00:00, 08:00, or 16:00 UTC).
fn next_8h_funding_time(ts: DateTime<Utc>) -> DateTime<Utc> {
    let bucket_secs: i64 = 8 * 3600;
    let next_secs = ((ts.timestamp() / bucket_secs) + 1) * bucket_secs;
    Utc.timestamp_opt(next_secs, 0).single().unwrap_or(ts + Duration::hours(4))
}

/// Deterministic Event-Driven Backtesting Engine (zero lookahead, intrabar Hard SL & active trailing
/// stop checks, exact 8h UTC funding settlement, HTF aggregation, fees, spread, slippage & partial fills).
pub fn run_backtest(
    candles: &[Candle],
    cfg: &BacktestConfig,
    limits: &RiskHardLimits,
    custom_strategies: Option<&[Box<dyn QuantStrategy>]>,
) -> BacktestReport {
    run_backtest_with_spec(candles, cfg, limits, None, custom_strategies)
}

/// Same deterministic backtest engine accepting an optional real exchange `ContractSpec`
/// (accurate tickSize, lotSize, minNotional) instead of `default_usdt_perp`.
pub fn run_backtest_with_spec(
    candles: &[Candle],
    cfg: &BacktestConfig,
    limits: &RiskHardLimits,
    spec_override: Option<&ContractSpec>,
    custom_strategies: Option<&[Box<dyn QuantStrategy>]>,
) -> BacktestReport {
    let default_strats = default_strategy_suite();
    let strategies: &[Box<dyn QuantStrategy>] = custom_strategies.unwrap_or(&default_strats);

    let mut book = PortfolioBook::new(cfg.initial_equity_usdt);
    let mut risk = RiskGateway::new(limits.clone());
    let mut learning = AdaptiveLearningEngine::new();
    let spec = spec_override
        .cloned()
        .unwrap_or_else(|| ContractSpec::default_usdt_perp(cfg.symbol.as_str()));

    let mut active_pos: Option<Position> = None;
    let mut pullback_watchlist = PullbackWatchlist::default();
    let mut trades: Vec<TradeRecord> = Vec::new();
    let mut max_dd_pct = Decimal::ZERO;
    let warmup = cfg
        .warmup_bars
        .clamp(25, candles.len().saturating_sub(1).max(25));

    for i in warmup..candles.len() {
        let window_start = i.saturating_sub(144);
        let hist = &candles[window_start..=i];
        let htf_hist = aggregate_htf(hist, 12);
        let bar = &candles[i];
        let now = bar.close_time;

        let features = compute_shared_features(hist);
        let structure = analyze_market_structure(hist, &htf_hist);
        let flow = analyze_order_flow(&[], None, 50_000.0);
        let price_chg = if i > 0 {
            let p0 = candles[i - 1].close.to_f64().unwrap_or(1.0).max(1e-9);
            let p1 = bar.close.to_f64().unwrap_or(p0);
            ((p1 - p0) / p0) * 100.0
        } else {
            0.0
        };
        // Honest bar-only derivatives context: do NOT fabricate OI deltas (`price_chg * 1.2`)
        // or constant basisbps when historical OI/basis series are absent in OHLCV replay!
        let deriv_metrics = DerivativesMetrics {
            symbol: cfg.symbol.clone(),
            mark_price: bar.close,
            index_price: bar.close,
            last_price: bar.close,
            open_interest: Decimal::ZERO,
            open_interest_delta_pct: 0.0,
            funding_rate: cfg.cost_model.funding_rate_per_8h,
            next_funding_time: next_8h_funding_time(now),
            long_short_ratio: 1.0,
            basis_bps: 0.0,
            timestamp: now,
        };
        let derivs = analyze_derivatives(price_chg, &deriv_metrics, &[]);
        let liq = analyze_liquidity(hist, None, 12.0);
        let regime = assess_regime(&features, hist);
        let pred = generate_prediction(
            &cfg.symbol,
            &features,
            &structure,
            &flow,
            &derivs,
            &liq,
            &regime,
            1.0,
            limits.signal_half_life_secs,
        );

        let mut marks = HashMap::new();
        marks.insert(cfg.symbol.clone(), bar.close);
        let snap = book.snapshot(&marks);
        if snap.total_drawdown_pct > max_dd_pct {
            max_dd_pct = snap.total_drawdown_pct;
        }
        let mode = risk.evaluate_operational_mode(&snap, regime.flash_crash_detected, true, true);
        let breaker = risk.is_portfolio_circuit_breaker_tripped(&snap);

        // 1. Manage Open Position (P0/P1/P2 priority)
        if let Some(mut pos) = active_pos.take() {
            // Conservative intrabar stop check: check BOTH Hard SL AND active trailing/BE stop!
            let intra_hard_sl_hit = match pos.side {
                Side::Long => bar.low <= pos.hard_sl,
                Side::Short => bar.high >= pos.hard_sl,
            };
            let intra_active_sl_hit = match pos.side {
                Side::Long => bar.low <= pos.active_sl && pos.active_sl > pos.hard_sl,
                Side::Short => bar.high >= pos.active_sl && pos.active_sl < pos.hard_sl,
            };
            let eval_px = if intra_hard_sl_hit {
                pos.hard_sl
            } else if intra_active_sl_hit {
                pos.active_sl
            } else {
                bar.close
            };

            // Accrue funding ONLY on real 8h Binance UTC funding settlement crossings
            if i > 0 && crossed_8h_funding_boundary(&candles[i - 1], bar) {
                let f_cost = estimate_funding_cost_usdt(
                    pos.notional_remaining(bar.close),
                    pos.side,
                    cfg.cost_model.funding_rate_per_8h,
                    8.0,
                );
                pos.funding_paid += f_cost;
            }

            let _ = evaluate_trade_thesis(&mut pos, eval_px, &structure, &flow, &derivs, now);
            let roundtrip_cost_bps =
                cfg.cost_model.taker_fee_bps * Decimal::TWO + cfg.cost_model.base_spread_bps;
            let (pos_cont, _) = pred.position_continuation_and_reversal(
                pos.side,
                structure.momentum_score,
                structure.momentum_exhaustion,
            );
            let favorable_spike = match pos.side {
                Side::Long => regime.extreme_pump_detected,
                Side::Short => regime.flash_crash_detected,
            };
            let prot = evaluate_profit_protection_with_spike(
                &mut pos,
                eval_px,
                features.atr,
                pos_cont,
                roundtrip_cost_bps,
                favorable_spike,
            );

            let action = evaluate_dynamic_exit(
                &pos,
                eval_px,
                mode,
                breaker,
                &features,
                &structure,
                &flow,
                &derivs,
                &liq,
                &regime,
                &pred,
                &prot,
                now,
            );

            match action {
                ExitAction::Hold { .. } => {
                    book.open_positions.insert(cfg.symbol.clone(), pos.clone());
                    active_pos = Some(pos);
                }
                ExitAction::PromoteRunner {
                    min_lock_r,
                    trail_atr_mult,
                    mark_tp1,
                    mark_tp2,
                    ..
                } => {
                    if mark_tp1 {
                        pos.tp1_hit = true;
                    }
                    if mark_tp2 {
                        pos.tp2_hit = true;
                    }
                    pos.stage = domain::LifecycleStage::PostTp;
                    profit_protection::promote_runner_stop(
                        &mut pos,
                        eval_px,
                        features.atr,
                        min_lock_r,
                        trail_atr_mult,
                    );
                    book.open_positions.insert(cfg.symbol.clone(), pos.clone());
                    active_pos = Some(pos);
                }
                ExitAction::PartialClose {
                    close_pct, label, ..
                } => {
                    let close_qty = PositionLifecycleFsm::compute_partial_close_qty_notional_safe(
                        &pos, close_pct, eval_px, &spec,
                    );
                    let sim_fill = cfg.cost_model.simulate_fill(
                        eval_px,
                        close_qty,
                        pos.side.exit_order_side(),
                        false,
                    );
                    let is_tp1 = label.contains("TP1");
                    let is_tp2 = label.contains("TP2");
                    let is_windfall = label.contains("Windfall");
                    PositionLifecycleFsm::apply_partial_close(
                        &mut pos,
                        sim_fill.filled_qty,
                        sim_fill.exec_price,
                        sim_fill.fee_usdt,
                        is_tp1,
                        is_tp2,
                    );
                    if is_windfall {
                        pos.windfall_harvested = true;
                        let _ = evaluate_profit_protection_with_spike(
                            &mut pos,
                            eval_px,
                            features.atr,
                            pos_cont,
                            roundtrip_cost_bps,
                            true,
                        );
                    }
                    if pos.remaining_quantity > Decimal::ZERO {
                        book.open_positions.insert(cfg.symbol.clone(), pos.clone());
                        active_pos = Some(pos);
                    } else {
                        let reg_entry = pos.thesis.regime_at_entry;
                        let rec = PositionLifecycleFsm::finalize_trade(
                            &mut pos,
                            sim_fill.exec_price,
                            Decimal::ZERO,
                            sim_fill.slippage_usdt,
                            domain::ExitMechanism::PartialExit,
                            reg_entry,
                            serde_json::json!({ "backtest": true }),
                        );
                        book.record_closed_trade(&rec);
                        learning.record_trade(&rec);
                        trades.push(rec);
                    }
                }
                ExitAction::FullClose { mechanism, .. } => {
                    let sim_fill = cfg.cost_model.simulate_fill(
                        eval_px,
                        pos.remaining_quantity,
                        pos.side.exit_order_side(),
                        false,
                    );
                    let reg_entry = pos.thesis.regime_at_entry;
                    let rec = PositionLifecycleFsm::finalize_trade(
                        &mut pos,
                        sim_fill.exec_price,
                        sim_fill.fee_usdt,
                        sim_fill.slippage_usdt,
                        mechanism,
                        reg_entry,
                        serde_json::json!({ "backtest": true }),
                    );
                    book.record_closed_trade(&rec);
                    learning.record_trade(&rec);
                    trades.push(rec);
                }
            }
            continue;
        }

        // 2. Evaluate Deferred Pullback Watchlist first, then fresh Strategy Signals (full live parity!)
        let triggered_pullback = pullback_watchlist.try_trigger_for_symbol(
            &cfg.symbol,
            hist,
            &features,
            &structure,
            &flow,
            &regime,
            now,
        );
        let ctx = StrategyContext {
            symbol: &cfg.symbol,
            features: &features,
            structure: &structure,
            flow: &flow,
            derivs: &derivs,
            liquidity: &liq,
            regime: &regime,
            prediction: &pred,
            signal_half_life_secs: limits.signal_half_life_secs,
        };
        let mut signal = triggered_pullback
            .or_else(|| evaluate_strategy_suite_with_consensus(strategies, &ctx));
        if let Some(ref mut s) = signal {
            // Anchor signal TTL to historical bar time (never wall-clock time) in backtesting!
            if s.signal_expires_at > now + Duration::seconds(limits.signal_half_life_secs * 2) {
                s.signal_expires_at = now + Duration::seconds(limits.signal_half_life_secs);
            }
        }
        let Some(sig) = signal else {
            continue;
        };

        let timing = evaluate_entry_timing(
            &sig,
            &features,
            &structure,
            &flow,
            &regime,
            now,
            sig.max_z_overextension,
        );
        if timing.verdict == EntryTimingVerdict::WaitForPullback {
            pullback_watchlist.enqueue_from_wait(&sig, &timing, now);
        }
        let mut tp_plan = build_predictive_tp_plan(
            sig.entry_price,
            sig.suggested_hard_sl,
            sig.side,
            &features,
            &structure,
            &liq,
        );
        let dec = evaluate_entry_decision(
            &cfg.symbol,
            mode,
            limits,
            Some(&sig),
            Some(&timing),
            &pred,
            &liq,
            &learning,
            tp_plan.expected_rr,
            derivs.funding_rate_bps,
            cfg.cost_model.maker_fee_bps.to_f64().unwrap_or(2.0),
            cfg.cost_model.taker_fee_bps.to_f64().unwrap_or(5.0),
        );
        if matches!(dec.action, TradeAction::Wait) {
            continue;
        }

        let raw_win_prob = match sig.side {
            Side::Long => pred.scenarios.bullish_continuation,
            Side::Short => pred.scenarios.bearish_reversal,
        };
        let win_prob = if is_range_or_reversal_strategy(&sig.strategy_id)
            && matches!(
                sig.regime,
                domain::MarketRegime::Sideways | domain::MarketRegime::Transition
            )
        {
            let struct_p = raw_win_prob + pred.scenarios.sideways_consolidation * 0.30;
            let conf_p = (sig.confluence_score_0_100 / 135.0).clamp(0.40, 0.72);
            (struct_p * 0.55 + conf_p * 0.45)
                .max(raw_win_prob)
                .clamp(0.20, 0.82)
        } else {
            raw_win_prob
        };
        let forecast_vol = features
            .garch_volatility
            .max(features.yang_zhang_volatility)
            .max(features.ewma_volatility);
        let kelly_ctx = KellyVolContext::quarter_kelly(
            win_prob,
            tp_plan.expected_rr.to_f64().unwrap_or(1.8),
            forecast_vol,
        )
        .with_setup_grade_scale(sig.setup_grade.risk_scale());
        let approval = risk.approve_entry_with_kelly(
            &cfg.symbol,
            sig.side,
            sig.entry_price,
            sig.suggested_hard_sl,
            features.atr_pct,
            &spec,
            &book,
            &marks,
            Some(kelly_ctx),
        );
        if let Some(sizing) = approval.sizing {
            let routing = decide_entry_order_routing(
                &sig.strategy_id,
                liq.spread_bps,
                features.atr_pct,
                regime.shock_detected,
            );
            let entry_fill = cfg.cost_model.simulate_fill(
                bar.close,
                sizing.quantity,
                sig.side.entry_order_side(),
                routing.prefer_maker_limit,
            );
            if let Some(thesis) = dec.thesis {
                adapt_tp_plan_for_notional(
                    &mut tp_plan,
                    entry_fill.exec_price,
                    sig.suggested_hard_sl,
                    entry_fill.filled_qty * entry_fill.exec_price,
                    spec.min_notional,
                );
                let mut pos = PositionLifecycleFsm::open_position(
                    cfg.symbol.clone(),
                    sig.side,
                    sig.strategy_id,
                    entry_fill.exec_price,
                    entry_fill.filled_qty,
                    sizing.leverage,
                    sig.suggested_hard_sl,
                    tp_plan,
                    thesis,
                    entry_fill.fee_usdt,
                );
                pos.opened_at = now;
                pos.updated_at = now;
                let _ = PositionLifecycleFsm::transition(&mut pos, domain::LifecycleStage::PreTp);
                book.register_open_position(pos.clone());
                active_pos = Some(pos);
            }
        }
    }

    // Close any open position at end of replay for clean accounting
    if let Some(mut pos) = active_pos.take() {
        if let Some(last) = candles.last() {
            let sim_fill = cfg.cost_model.simulate_fill(
                last.close,
                pos.remaining_quantity,
                pos.side.exit_order_side(),
                false,
            );
            let reg_entry = pos.thesis.regime_at_entry;
            let rec = PositionLifecycleFsm::finalize_trade(
                &mut pos,
                sim_fill.exec_price,
                sim_fill.fee_usdt,
                sim_fill.slippage_usdt,
                domain::ExitMechanism::TimeBasedExit,
                reg_entry,
                serde_json::json!({ "end_of_backtest": true }),
            );
            book.record_closed_trade(&rec);
            trades.push(rec);
        }
    }

    summarize_backtest(
        cfg.symbol.clone(),
        candles.len(),
        book.equity_usdt,
        max_dd_pct,
        trades,
    )
}

fn summarize_backtest(
    symbol: Symbol,
    bars_processed: usize,
    final_equity_usdt: Decimal,
    max_drawdown_pct: Decimal,
    trades: Vec<TradeRecord>,
) -> BacktestReport {
    let total_trades = trades.len();
    let wins = trades.iter().filter(|t| t.net_pnl > Decimal::ZERO).count();
    let losses = trades.iter().filter(|t| t.net_pnl < Decimal::ZERO).count();
    let gross_pnl_usdt: Decimal = trades.iter().map(|t| t.gross_pnl).sum();
    let total_fees_usdt: Decimal = trades.iter().map(|t| t.fees).sum();
    let total_funding_usdt: Decimal = trades.iter().map(|t| t.funding).sum();
    let total_slippage_usdt: Decimal = trades.iter().map(|t| t.slippage_cost).sum();
    let net_pnl_usdt: Decimal = trades.iter().map(|t| t.net_pnl).sum();

    let gp: f64 = trades
        .iter()
        .filter(|t| t.net_pnl > Decimal::ZERO)
        .map(|t| t.net_pnl.to_f64().unwrap_or(0.0))
        .sum();
    let gl: f64 = trades
        .iter()
        .filter(|t| t.net_pnl < Decimal::ZERO)
        .map(|t| t.net_pnl.abs().to_f64().unwrap_or(0.0))
        .sum();
    let (profit_factor, profit_factor_status) = if gl > 1e-9 {
        (Some(gp / gl), ProfitFactorStatus::Finite)
    } else if gp > 0.0 {
        (None, ProfitFactorStatus::NoLosses)
    } else {
        (None, ProfitFactorStatus::UndefinedZeroGross)
    };
    let win_rate = if total_trades > 0 {
        wins as f64 / total_trades as f64
    } else {
        0.0
    };
    let net_expectancy_r = if total_trades > 0 {
        trades
            .iter()
            .map(|t| t.r_multiple.to_f64().unwrap_or(0.0))
            .sum::<f64>()
            / (total_trades as f64)
    } else {
        0.0
    };

    // Backtest-Expert red flag: >90% win rate with <5% max drawdown over >=10 trades requires look-ahead audit
    let too_good_red_flag =
        total_trades >= 10 && win_rate > 0.90 && max_drawdown_pct < Decimal::new(5, 0);

    BacktestReport {
        symbol,
        bars_processed,
        total_trades,
        wins,
        losses,
        win_rate,
        gross_pnl_usdt: gross_pnl_usdt.round_dp(4),
        total_fees_usdt: total_fees_usdt.round_dp(4),
        total_funding_usdt: total_funding_usdt.round_dp(4),
        total_slippage_usdt: total_slippage_usdt.round_dp(4),
        net_pnl_usdt: net_pnl_usdt.round_dp(4),
        final_equity_usdt: final_equity_usdt.round_dp(4),
        max_drawdown_pct: max_drawdown_pct.round_dp(2),
        profit_factor,
        profit_factor_status,
        net_expectancy_r,
        too_good_red_flag,
        trades,
    }
}
