//! Trend momentum end to end against the paper exchange: discovery, entry,
//! exchange-side stop, trailing, and the bounded-retry rules around it.

use chrono::{DateTime, Duration, Utc};
use domain::{Candle, EngineConfig, ExecutionMode, OperationalMode, Side, Symbol, Timeframe};
use exchange_adapter::{ExchangeAdapter, PaperExchangeAdapter};
use persistence::{ParquetHistoricalStore, SqliteStore};
use runtime::EngineRuntime;
use rust_decimal::Decimal;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use strategy::TREND_BREAKOUT_STRATEGY_ID;

fn d(v: f64) -> Decimal {
    Decimal::from_f64_retain(v).unwrap().round_dp(4)
}

/// Quiet base, then a steady one-way move that breaks the 96h range on
/// volume one minute ago.
fn moving_market(sym: &Symbol, dir: f64, now: DateTime<Utc>) -> Vec<Candle> {
    let first_open = now - Duration::minutes(1) - Duration::hours(122);
    let mut price = 100.0;
    (0..122usize)
        .map(|i| {
            let open = price;
            price += if i >= 110 { dir * 3.0 } else if i % 2 == 0 { 0.9 } else { -0.9 };
            let quote = match i {
                121 => 20.0e6,
                110.. => 6.0e6,
                _ => 3.0e6,
            };
            let t = first_open + Duration::hours(i as i64);
            Candle {
                symbol: sym.clone(),
                timeframe: Timeframe::H1,
                open_time: t,
                close_time: t + Duration::hours(1),
                open: d(open),
                high: d(open.max(price) + 0.3),
                low: d(open.min(price) - 0.3),
                close: d(price),
                volume: d(quote / price),
                quote_volume: d(quote),
                trades: 100,
                is_closed: true,
            }
        })
        .collect()
}

struct Rig {
    rt: Arc<EngineRuntime>,
    paper: Arc<PaperExchangeAdapter>,
    store: SqliteStore,
    sym: Symbol,
    dir: std::path::PathBuf,
}

async fn rig(side: Side, shadow_mode: bool) -> Rig {
    rig_in(ExecutionMode::Live, side, shadow_mode).await
}

async fn rig_in(mode: ExecutionMode, side: Side, shadow_mode: bool) -> Rig {
    rig_with(mode, side, shadow_mode, &[]).await
}

/// `extra`: more moving pairs as (name, speed relative to MOVEUSDT).
async fn rig_with(mode: ExecutionMode, side: Side, shadow_mode: bool, extra: &[(String, f64)]) -> Rig {
    rig_custom(mode, side, shadow_mode, extra, Decimal::from(10_000), |_| {}).await
}

async fn rig_custom(
    mode: ExecutionMode, side: Side, shadow_mode: bool, extra: &[(String, f64)], usdt: Decimal,
    tweak: impl Fn(&mut EngineConfig),
) -> Rig {
    let dir = std::env::temp_dir().join(format!("qengine_trend_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.mode = mode;
    cfg.engine.shadow_mode = shadow_mode;
    // Config validation forbids this outside shadow mode; the runtime is built
    // directly here to exercise the order path against the paper exchange.
    cfg.engine.momentum_entries_enabled = true;
    cfg.resources.cpu_throttle_threshold_pct = 99.9;
    cfg.resources.cpu_critical_threshold_pct = 100.0;
    cfg.resources.ram_throttle_threshold_pct = 99.9;
    cfg.resources.ram_critical_threshold_pct = 100.0;
    cfg.resources.total_vps_ram_mb = 1_048_576;
    cfg.resources.app_ram_budget_mb = 1_048_576;
    cfg.storage.min_free_storage_gb = 0.0;
    tweak(&mut cfg);
    let store = SqliteStore::open(dir.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(dir.join("pq"), 7).unwrap();
    let sym = Symbol::new("MOVEUSDT");
    let mut names: Vec<String> = vec!["BTCUSDT".into(), "ETHUSDT".into(), "MOVEUSDT".into()];
    names.extend(extra.iter().map(|(n, _)| n.clone()));
    let paper = Arc::new(PaperExchangeAdapter::new(usdt, &names));
    let s = if side == Side::Long { 1.0 } else { -1.0 };
    paper.set_candles(&sym, moving_market(&sym, s, Utc::now()));
    for (name, speed) in extra {
        let sym = Symbol::new(name.clone());
        paper.set_candles(&sym, moving_market(&sym, s * speed, Utc::now()));
    }
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();
    Rig { rt, paper, store, sym, dir }
}

#[tokio::test]
async fn follows_the_move_both_ways_with_exchange_stop_and_trail() {
    for side in [Side::Long, Side::Short] {
        let r = rig(side, false).await;
        r.rt.run_entry_scan_cycle().await.unwrap();
        let pos = r.rt.portfolio.read().unwrap().open_positions.get(&r.sym).cloned();
        let trace = r.rt.latest_cycle.read().unwrap().clone();
        let pos = pos.unwrap_or_else(|| {
            panic!("{side}: no position; {:?}", trace.map(|t| t
                .evaluations.iter()
                .map(|e| (e.symbol.to_string(), e.terminal_stage.clone(), e.decision_explanation.clone(),
                    e.risk_rejection_reason.clone(), e.execution_outcome.clone()))
                .collect::<Vec<_>>()))
        });
        assert_eq!(pos.strategy_id, TREND_BREAKOUT_STRATEGY_ID);
        assert_eq!(pos.side, side);

        let sl_id = pos.exchange_sl_order_id.clone().expect("exchange SL id");
        let resting = |orders: &[domain::OrderFill], id: &str| {
            orders.iter().find(|o| o.client_order_id == id || o.exchange_order_id == id).cloned()
        };
        let orders = r.paper.fetch_open_orders(Some(&r.sym)).await.unwrap();
        let sl = resting(&orders, &sl_id).expect("SL must rest on the exchange");
        assert_eq!(sl.trigger_price, Some(pos.active_sl));
        assert_eq!(sl.reduce_only, Some(true));

        // Two more ATRs in our favour, one more closed hour: the stop follows
        // on the exchange and the winner is not cut.
        let s = side.sign();
        let mut candles = moving_market(&r.sym, if side == Side::Long { 1.0 } else { -1.0 }, Utc::now());
        let mut next = candles.last().unwrap().clone();
        next.open_time += Duration::hours(1);
        next.close_time += Duration::hours(1);
        next.open = next.close;
        next.close += s * Decimal::from(6);
        next.high = next.open.max(next.close);
        next.low = next.open.min(next.close);
        candles.push(next.clone());
        r.paper.set_price(&r.sym, next.close);
        {
            let mut md = r.rt.market_data.write().unwrap();
            md.merge_candles(&candles[candles.len() - 1..]).unwrap();
        }
        r.rt.run_position_guardian_tick().await.unwrap();
        let after = r.rt.portfolio.read().unwrap().open_positions.get(&r.sym).cloned()
            .expect("winner stays open");
        assert!((after.active_sl - pos.active_sl) * s > Decimal::ZERO,
            "{side}: stop must trail: {} -> {}", pos.active_sl, after.active_sl);
        let orders = r.paper.fetch_open_orders(Some(&r.sym)).await.unwrap();
        let sl = resting(&orders, after.exchange_sl_order_id.as_deref().unwrap()).expect("trailed SL rests");
        assert_eq!(sl.trigger_price, Some(after.active_sl));

        // Reconciliation keeps the position exactly once, with its own stop.
        r.rt.run_reconciliation().await.unwrap();
        let book = r.rt.portfolio.read().unwrap().open_positions.clone();
        assert_eq!(book.len(), 1);
        assert_eq!(book[&r.sym].active_sl, after.active_sl);
        let _ = std::fs::remove_dir_all(&r.dir);
    }
}

#[tokio::test]
async fn shadow_mode_records_the_signal_and_sends_nothing() {
    let r = rig(Side::Long, true).await;
    r.rt.run_entry_scan_cycle().await.unwrap();
    let rows = r.store.list_recent_decisions(Some("ShadowEnter"), 20).unwrap();
    assert_eq!(rows.iter().filter(|x| x.symbol == r.sym).count(), 1);
    assert!(r.paper.fetch_open_orders(None).await.unwrap().is_empty());
    assert!(r.paper.fetch_open_positions().await.unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[tokio::test]
async fn rejected_stop_flattens_pauses_and_never_repeats_the_same_entry() {
    let r = rig(Side::Long, false).await;
    r.paper.faults.reject_stop_loss.store(true, Ordering::Relaxed);
    r.rt.run_entry_scan_cycle().await.unwrap();
    assert!(r.paper.fetch_open_positions().await.unwrap().iter().all(|p| p.quantity.is_zero()),
        "an entry without a stop must not stay open");
    assert!(r.rt.portfolio.read().unwrap().open_positions.is_empty());
    let now = Utc::now();
    let (mode, _) = r.rt.refresh_operational_mode(now);
    assert_eq!(mode, OperationalMode::Recovery);
    assert!(!r.rt.risk.read().unwrap().is_kill_switch_active(), "one failure pauses, it does not latch");
    assert!(r.rt.symbol_cooldown_remaining(&r.sym, now).unwrap().0 > 23 * 3600);

    // A second one within 24h is systemic and needs the operator.
    assert!(r.rt.record_sl_install_failure(&Symbol::new("ETHUSDT"), now));
    assert!(r.rt.risk.read().unwrap().is_kill_switch_active());
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[tokio::test]
async fn failed_entries_back_off_per_symbol_and_reset_after_a_quiet_day() {
    let r = rig(Side::Long, true).await;
    let now = Utc::now();
    let mins: Vec<i64> = (0..6).map(|_| r.rt.record_entry_failure(&r.sym, now, "test")).collect();
    assert_eq!(mins, vec![5, 15, 45, 135, 240, 240]);
    assert!(r.rt.symbol_cooldown_remaining(&r.sym, now).is_some());
    assert!(r.rt.symbol_cooldown_remaining(&Symbol::new("ETHUSDT"), now).is_none());
    assert_eq!(r.rt.record_entry_failure(&r.sym, now + Duration::hours(25), "test"), 5);
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[tokio::test]
async fn history_older_than_the_first_live_bar_is_merged() {
    let r = rig(Side::Long, true).await;
    let sym = Symbol::new("LATEUSDT");
    let all = moving_market(&sym, 1.0, Utc::now());
    let mut md = r.rt.market_data.write().unwrap();
    md.push_candle(all.last().unwrap().clone()).unwrap();
    md.merge_candles(&all).unwrap();
    let bars = md.get(&sym).unwrap().candles_by_tf[&Timeframe::H1].as_vec();
    assert_eq!(bars.len(), all.len());
    assert!(bars.windows(2).all(|w| w[0].open_time < w[1].open_time));
    drop(md);
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// Reconciliation runs on our own order events, i.e. in the middle of an
/// entry. It must neither lose the new position nor adopt it twice.
#[tokio::test]
async fn reconciliation_during_an_entry_keeps_one_owned_position() {
    let r = rig(Side::Long, false).await;
    let done = std::sync::atomic::AtomicBool::new(false);
    let entry = async {
        r.rt.run_entry_scan_cycle().await.unwrap();
        done.store(true, Ordering::Relaxed);
    };
    let reconcile = async {
        while !done.load(Ordering::Relaxed) {
            r.rt.run_reconciliation().await.unwrap();
            tokio::task::yield_now().await;
        }
    };
    tokio::join!(entry, reconcile);
    r.rt.run_reconciliation().await.unwrap();
    let book = r.rt.portfolio.read().unwrap().open_positions.clone();
    assert_eq!(book.len(), 1);
    assert_eq!(book[&r.sym].strategy_id, TREND_BREAKOUT_STRATEGY_ID, "not re-adopted as an orphan");
    let stops = r.paper.fetch_open_orders(Some(&r.sym)).await.unwrap().into_iter()
        .filter(|o| o.order_type == Some(domain::OrderType::StopMarket)).count();
    assert_eq!(stops, 1);
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[test]
fn a_real_mover_survives_a_cut_full_of_slow_majors() {
    let ticker = |s: String, chg: f64, vol: i64, last: i64, hi: i64, lo: i64| domain::Ticker24h {
        symbol: Symbol::new(s),
        last_price: Decimal::from(last),
        price_change_pct_24h: chg,
        quote_volume_24h: Decimal::from(vol),
        high_24h: Decimal::from(hi),
        low_24h: Decimal::from(lo),
        timestamp: Utc::now(),
    };
    let mut tickers: Vec<_> = (0..120)
        .map(|i| ticker(format!("SLOW{i}USDT"), 4.0, 5_000_000_000, 1000, 1080, 960))
        .collect();
    tickers.push(ticker("UPUSDT".into(), 5.0, 30_000_000, 1050, 1052, 1000));
    tickers.push(ticker("DOWNUSDT".into(), -5.0, 30_000_000, 950, 1000, 948));
    let mut cfg = EngineConfig::default_paper().scanner;
    cfg.candidate_limit = 50;
    let limit = cfg.candidate_limit;
    let (picked, _) = opportunity::HierarchicalScanner::new(cfg)
        .select_candidates_with_context(&tickers, false);
    assert_eq!(picked.len(), limit);
    for s in ["UPUSDT", "DOWNUSDT"] {
        assert!(picked.iter().any(|c| c.symbol.as_str() == s && c.trend_score > 0.0), "{s} was cut");
    }
}

#[tokio::test]
async fn virtual_mode_runs_the_full_trade_with_costs_and_no_orders() {
    for side in [Side::Long, Side::Short] {
        let r = rig_in(ExecutionMode::Shadow, side, false).await;
        let s = side.sign();
        r.rt.run_entry_scan_cycle().await.unwrap();
        let pos = r.rt.portfolio.read().unwrap().open_positions.get(&r.sym).cloned()
            .expect("virtual position opened");
        assert_eq!(pos.strategy_id, TREND_BREAKOUT_STRATEGY_ID);

        // Funding time passes while holding: positive rate, longs pay.
        let mark = |px: Decimal, due: DateTime<Utc>| domain::DerivativesMetrics {
            symbol: r.sym.clone(), mark_price: px, index_price: px, last_price: px,
            open_interest: Decimal::ONE, open_interest_delta_pct: 0.0,
            funding_rate: Decimal::new(1, 3), next_funding_time: due,
            long_short_ratio: 1.0, basis_bps: 0.0, timestamp: Utc::now(),
        };
        let due = Utc::now() + Duration::milliseconds(300);
        r.rt.market_data.write().unwrap().push_derivatives(mark(pos.entry_price, due));
        r.rt.run_position_guardian_tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        r.rt.run_position_guardian_tick().await.unwrap();
        let held = r.rt.portfolio.read().unwrap().open_positions[&r.sym].clone();
        assert!(held.funding_paid * s > Decimal::ZERO, "{side}: funding {}", held.funding_paid);
        r.rt.run_position_guardian_tick().await.unwrap();
        assert_eq!(r.rt.portfolio.read().unwrap().open_positions[&r.sym].funding_paid,
            held.funding_paid, "charged once");

        // Price reaches the stop: the loss is worse than -1R by the costs.
        let stop = pos.active_sl;
        r.paper.set_price(&r.sym, stop);
        r.rt.market_data.write().unwrap()
            .push_derivatives(mark(stop, Utc::now() + Duration::hours(8)));
        r.rt.run_position_guardian_tick().await.unwrap();
        let trades = r.store.list_recent_trades(5).unwrap();
        assert_eq!(trades.len(), 1, "{side}");
        assert!((trades[0].final_exit_price - stop) * s < Decimal::ZERO, "slippage against us");
        assert!(trades[0].fees > Decimal::ZERO);
        assert!(trades[0].r_multiple < -Decimal::ONE);
        assert!(r.paper.fetch_open_orders(None).await.unwrap().is_empty());
        assert!(r.paper.fetch_open_positions().await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&r.dir);
    }
}

/// Stands in for the built-in suite: proposes a long on every symbol.
struct AlwaysLong(strategy::StrategyParams);

impl strategy::QuantStrategy for AlwaysLong {
    fn id(&self) -> &str { "always_long_v1" }
    fn allowed_regimes(&self) -> &[domain::MarketRegime] { &[] }
    fn params(&self) -> &strategy::StrategyParams { &self.0 }
    fn evaluate(&self, ctx: &strategy::StrategyContext<'_>) -> Option<strategy::StrategySignal> {
        let px = d(ctx.features.last_price);
        Some(strategy::StrategySignal {
            strategy_id: self.id().into(),
            symbol: ctx.symbol.clone(),
            side: Side::Long,
            regime: ctx.regime.regime,
            entry_price: px,
            suggested_hard_sl: px * Decimal::new(98, 2),
            confidence_0_100: 80.0,
            signal_expires_at: Utc::now() + Duration::minutes(15),
            max_hold_secs: 3600,
            max_z_overextension: 3.0,
            rationale: "test".into(),
            setup_grade: strategy::SetupGrade::GradeA,
            confluence_score_0_100: 90.0,
            confluence_factors: vec![],
            consensus_count: 1,
        })
    }
}

#[tokio::test]
async fn legacy_switch_off_leaves_only_the_trend_lane() {
    for legacy in [true, false] {
        let mut r = rig_in(ExecutionMode::Shadow, Side::Long, false).await;
        let mut cfg = r.rt.config.clone();
        cfg.engine.legacy_entries_enabled = legacy;
        let parquet = ParquetHistoricalStore::new(r.dir.join("pq2"), 7).unwrap();
        let store = SqliteStore::open(r.dir.join("e2.db")).unwrap();
        r.rt = EngineRuntime::new(cfg, r.paper.clone(), store, parquet).unwrap();
        r.rt.bootstrap().await.unwrap();
        *r.rt.strategies.write().unwrap() = vec![Box::new(AlwaysLong(Default::default()))];
        r.rt.run_entry_scan_cycle().await.unwrap();
        let trace = r.rt.latest_cycle.read().unwrap().clone().unwrap();
        let used = |id: &str| trace.evaluations.iter()
            .any(|e| e.matched_strategy.as_deref() == Some(id));
        assert_eq!(used("always_long_v1"), legacy);
        assert!(used(TREND_BREAKOUT_STRATEGY_ID));
        assert!(r.rt.portfolio.read().unwrap().open_positions.contains_key(&r.sym));
        let _ = std::fs::remove_dir_all(&r.dir);
    }
}

#[tokio::test]
async fn no_entry_on_guessed_contract_specs() {
    let r = rig(Side::Long, false).await;
    let specs = std::mem::take(&mut *r.rt.specs.write().unwrap());
    r.rt.run_entry_scan_cycle().await.unwrap();
    assert!(r.rt.portfolio.read().unwrap().open_positions.is_empty());
    *r.rt.specs.write().unwrap() = specs;
    r.rt.run_entry_scan_cycle().await.unwrap();
    assert!(r.rt.portfolio.read().unwrap().open_positions.contains_key(&r.sym));
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[tokio::test]
async fn hourly_bars_lost_in_an_outage_are_refilled_for_a_held_position() {
    let r = rig_in(ExecutionMode::Shadow, Side::Long, false).await;
    r.rt.run_entry_scan_cycle().await.unwrap();
    assert!(r.rt.portfolio.read().unwrap().open_positions.contains_key(&r.sym));
    let (tx, _rx) = tokio::sync::mpsc::channel(64);
    r.rt.set_ws_control_sender(tx);
    r.rt.set_ws_connected(true);
    r.rt.reconcile_deep_scan_ws_pool(std::slice::from_ref(&r.sym), Utc::now());

    // The stream is fresh again right after the outage.
    let needs = |now: DateTime<Utc>| {
        r.rt.market_data.write().unwrap().push_derivatives(domain::DerivativesMetrics {
            symbol: r.sym.clone(), mark_price: Decimal::from(130), index_price: Decimal::from(130),
            last_price: Decimal::from(130), open_interest: Decimal::ONE, open_interest_delta_pct: 0.0,
            funding_rate: Decimal::ZERO, next_funding_time: now + Duration::hours(4),
            long_short_ratio: 1.0, basis_bps: 0.0, timestamp: now,
        });
        r.rt.symbol_needs_rest_refresh(&r.sym, now)
    };
    let soon = Utc::now() + Duration::minutes(6);
    assert!(!needs(soon), "gapless bars from a live stream need no REST call");

    let mut late = moving_market(&r.sym, 1.0, Utc::now()).pop().unwrap();
    late.open_time += Duration::hours(2);
    late.close_time += Duration::hours(2);
    r.rt.market_data.write().unwrap().merge_candles(&[late]).unwrap();
    assert!(needs(soon + Duration::hours(2)), "the missing hour must be fetched");
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[tokio::test]
async fn every_pair_is_judged_and_the_strongest_signal_wins() {
    // 30 pairs signal at once; the strongest is last in the list and far
    // outside the 10 pairs of the deep probe's ticker ranking.
    let extra: Vec<(String, f64)> = (1..30)
        .map(|i| (format!("PAIR{i:02}USDT"), if i == 29 { 1.6 } else { 1.0 }))
        .collect();
    let r = rig_with(ExecutionMode::Shadow, Side::Long, false, &extra).await;
    r.rt.scan_opportunities().await.unwrap();
    let hour = Utc::now().timestamp_millis() / 3_600_000 * 3_600_000;
    let at = |ms: i64| DateTime::<Utc>::from_timestamp_millis(hour + ms).unwrap();
    assert_eq!(r.rt.sweep_trend_universe(at(1_000)).await, 0, "bar not final yet");
    assert_eq!(r.rt.sweep_trend_universe(at(16 * 60_000)).await, 0, "entry window over");
    assert_eq!(r.rt.sweep_trend_universe(at(60_000)).await, 32, "all pairs, majors included");
    assert_eq!(r.rt.sweep_trend_universe(at(65_000)).await, 0, "once per hour");

    let found = r.rt.collect_trend_signals(Utc::now(), true);
    assert_eq!(found.len(), 30, "no cap on the number of pairs");
    assert_eq!(found[0].0.as_str(), "PAIR29USDT");

    r.rt.run_entry_scan_cycle().await.unwrap();
    let book = r.rt.portfolio.read().unwrap().open_positions.clone();
    assert!(book.contains_key(&Symbol::new("PAIR29USDT")), "strongest first, got {:?}", book.keys());
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// Config says 10,000, the wallet says otherwise. A first run must measure losses from the
/// wallet; a later run must keep the old reference, or a real drawdown would be forgotten.
#[tokio::test]
async fn first_run_measures_losses_from_the_real_wallet() {
    for wallet in [700i64, 50_000] {
        let r = rig(Side::Long, false).await;
        let boot = |balance: i64| {
            let paper = Arc::new(PaperExchangeAdapter::new(Decimal::from(balance), &["BTCUSDT".into()]));
            let parquet = ParquetHistoricalStore::new(r.dir.join("pq3"), 7).unwrap();
            let store = SqliteStore::open(r.dir.join("e3.db")).unwrap();
            EngineRuntime::new(r.rt.config.clone(), paper, store, parquet).unwrap()
        };
        let anchors = |rt: &EngineRuntime| {
            let b = rt.portfolio.read().unwrap();
            (b.equity_usdt, b.peak_equity_usdt, b.day_start_equity_usdt, b.week_start_equity_usdt)
        };
        assert!(boot(0).bootstrap().await.is_err(), "an empty wallet is not a reference");
        let w = Decimal::from(wallet);
        let first = boot(wallet);
        first.bootstrap().await.unwrap();
        assert_eq!(anchors(&first), (w, w, w, w));
        let half = Decimal::from(wallet / 2);
        let second = boot(wallet / 2);
        second.bootstrap().await.unwrap();
        assert_eq!(anchors(&second), (half, w, w, w), "a real loss is not forgotten");
        let _ = std::fs::remove_dir_all(&r.dir);
    }
}

/// Every new stop needs a new order id. A stop that keeps vanishing must still come back each time.
#[tokio::test]
async fn a_stop_that_keeps_vanishing_is_always_reinstalled() {
    let r = rig(Side::Long, false).await;
    r.rt.run_entry_scan_cycle().await.unwrap();
    for round in 1..=7 {
        r.paper.cancel_all_orders(&r.sym, domain::PriorityLevel::P0).await.unwrap();
        r.rt.run_reconciliation().await.unwrap();
        let pos = r.rt.portfolio.read().unwrap().open_positions[&r.sym].clone();
        let stops: Vec<_> = r.paper.fetch_open_orders(Some(&r.sym)).await.unwrap().into_iter()
            .filter(|o| o.client_order_id.starts_with("HSL_")).collect();
        assert_eq!(stops.len(), 1, "round {round}: exactly one stop");
        assert_eq!(stops[0].trigger_price, Some(pos.active_sl), "round {round}");
        assert_eq!(stops[0].requested_qty, pos.remaining_quantity, "round {round}");
    }
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// Sixty days of hourly bars that end with the last closed hour: a random walk with bursts, so
/// that breakouts of every quality exist. `push` drives the last twelve hours.
fn long_market(seed: u64, push: f64, hour: i64) -> Vec<momentum::ranker::HourBar> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as f64 / (1u64 << 53) as f64 - 0.5
    };
    let cut = |v: f64| (v * 1e4).round() / 1e4;
    let (n, mut price, mut drift) = (1500usize, 100.0f64, 0.0f64);
    (0..n)
        .map(|i| {
            if i % 30 == 0 {
                drift = rnd() * 0.012;
            }
            let last = i + 12 >= n;
            let open = price;
            price = cut(price * (1.0 + if last { push } else { drift } + rnd() * 0.01));
            let q = if last && i + 1 == n { 9.0e6 } else { 3.0e6 * (1.0 + drift.abs() * 60.0 + rnd()) };
            momentum::ranker::HourBar {
                t: (hour - (n - i) as i64 * 3600) * 1000,
                h: cut(open.max(price) * 1.002),
                l: cut(open.min(price) * 0.998),
                c: price,
                q: cut(q),
            }
        })
        .collect()
}

/// With the ranker installed the bot trades exactly the pairs it chose, best score first, and
/// nothing before the hour is ranked.
#[tokio::test]
async fn the_ranker_decides_which_breakouts_are_traded() {
    use momentum::ranker::{candidates, HourBar, Model};
    use runtime::trend_ranker::{Progress, TrendRanker};
    let extra: Vec<(String, f64)> = (0..20).map(|i| (format!("RANK{i:02}USDT"), 1.0)).collect();
    let r = rig_with(ExecutionMode::Live, Side::Long, false, &extra).await;
    let now = Utc::now();
    let hour = now.timestamp() / 3600 * 3600;
    let at = |s: i64| DateTime::<Utc>::from_timestamp(hour + s, 0).unwrap();
    let (since, model) = ((hour - 31 * 86_400) * 1000, Model::builtin().unwrap());
    let btc: Vec<(i64, f64)> = r.paper.fetch_candles(&Symbol::new("BTCUSDT"), Timeframe::D1, 90).await.unwrap().iter()
        .map(|c| (c.open_time.timestamp() / 86_400, c.close.try_into().unwrap())).collect();
    let paid = r.paper.fetch_funding_history(&Symbol::new(extra[0].0.clone()), since - 86_400_000).await.unwrap();
    let paid: Vec<(i64, f64)> = paid.iter().map(|f| (f.0, f.1.try_into().unwrap())).collect();
    // Many random markets have no pair in the top tenth this hour: take the first that does.
    let (market, mut want) = (0..200u64)
        .find_map(|world| {
            let market: Vec<Vec<HourBar>> = (0..extra.len() as u64)
                .map(|i| {
                    // A quarter of the pairs breaks up, a quarter down, the rest does nothing special.
                    let dir = [1.0, 0.0, -1.0, 0.0][i as usize % 4];
                    long_market(world * 100 + i + 1, dir * 0.001 * (1 + i % 9) as f64, hour)
                })
                .collect();
            let all = extra.iter().zip(&market).flat_map(|((n, _), b)| candidates(n, b, &paid, since)).collect();
            let now: Vec<_> = model.score_all(all, &btc).into_iter().filter(|s| s.cand.close_ms == hour * 1000).collect();
            let want: Vec<(Symbol, f64)> =
                now.iter().filter(|s| s.selected()).map(|s| (Symbol::new(s.cand.symbol.clone()), s.score)).collect();
            (!want.is_empty() && want.len() < now.len()).then_some((market, want))
        })
        .expect("a market with a chosen and a rejected pair");
    want.sort_by(|a, b| b.1.total_cmp(&a.1));
    for ((name, _), bars) in extra.iter().zip(&market) {
        let sym = Symbol::new(name.clone());
        let candles = bars.iter().map(|b| {
            let t = DateTime::<Utc>::from_timestamp_millis(b.t).unwrap();
            Candle {
                symbol: sym.clone(), timeframe: Timeframe::H1, open_time: t, close_time: t + Duration::hours(1),
                open: d(b.c), high: d(b.h), low: d(b.l), close: d(b.c), volume: d(b.q / b.c), quote_volume: d(b.q),
                trades: 100, is_closed: true,
            }
        });
        r.paper.set_candles(&sym, candles.collect());
        r.paper.set_price(&sym, d(bars.last().unwrap().c));
    }

    let ranker = Arc::new(TrendRanker::new(r.paper.clone()).unwrap());
    r.rt.use_trend_ranker(ranker.clone());
    r.rt.scan_opportunities().await.unwrap();
    assert!(r.rt.collect_trend_signals(at(60), true).is_empty(), "nothing before the hour is ranked");
    let mut steps = 0;
    while ranker.step(at(60)).await.unwrap() != Progress::Done {
        steps += 1;
        assert!(steps < 12, "never ranked");
    }
    // MOVEUSDT of the shared rig has too little history to be judged.
    let got: Vec<(Symbol, f64)> = r.rt.collect_trend_signals(at(60), true).into_iter().map(|g| (g.0, g.1.rank)).collect();
    assert_eq!(got, want);
    assert_eq!(r.rt.sweep_trend_universe(at(60)).await, 0, "the fixed rule no longer loads bars");
    assert!(ranker.current(at(3600 + 60)).is_none(), "an old verdict is not used in the next hour");
    assert!(r.rt.collect_trend_signals(at(3600 + 60), true).is_empty());
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// The limits of config/live-5usd.toml, the only config that trades real money.
fn five_dollar_risk() -> domain::RiskHardLimits {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/live-5usd.toml");
    EngineConfig::from_file(path).expect("config/live-5usd.toml is valid").risk
}

/// A $5 account trades the exchange's smallest order with one verified stop, risks no more than
/// the operator's ceiling, and a losing streak cannot lock it out. The drawdown limit still can.
#[tokio::test]
async fn a_five_dollar_account_trades_the_smallest_order_within_its_ceiling() {
    let five = Decimal::from(5);
    let run = |losses: u32, equity: Decimal, tweak: fn(&mut domain::RiskHardLimits)| async move {
        let r = rig_custom(ExecutionMode::Live, Side::Long, false, &[], five, |c| {
            c.risk = five_dollar_risk();
            tweak(&mut c.risk);
        })
        .await;
        {
            let mut book = r.rt.portfolio.write().unwrap();
            assert_eq!(book.equity_usdt, five, "measured from the wallet");
            book.equity_usdt = equity;
            book.consecutive_losses = losses;
            book.streak_decay_anchor_at = Some(Utc::now());
        }
        r.rt.run_entry_scan_cycle().await.unwrap();
        let pos = r.rt.portfolio.read().unwrap().open_positions.get(&r.sym).cloned();
        let why = r.rt.latest_cycle.read().unwrap().as_ref().map(|t| {
            t.evaluations.iter().map(|e| (e.symbol.to_string(), e.terminal_stage.clone(),
                e.decision_explanation.clone(), e.risk_rejection_reason.clone())).collect::<Vec<_>>()
        });
        let orders = r.paper.fetch_open_orders(Some(&r.sym)).await.unwrap();
        let _ = std::fs::remove_dir_all(&r.dir);
        (pos, orders, why)
    };

    // The stop of this setup costs a bit over 10% of $5, the owner's ceiling, and fits at $6.
    let six = Decimal::from(6);
    let ceiling = five_dollar_risk().min_order_risk_pct;
    assert_eq!(ceiling, Decimal::from(10), "chosen by the owner on 2026-12-26");
    let (pos, orders, _) = run(0, five, |_| {}).await;
    assert!(pos.is_none() && orders.is_empty(), "a stop that costs more than the ceiling is skipped");

    for losses in [0, 3] {
        let (pos, orders, why) = run(losses, six, |_| {}).await;
        let pos = pos.unwrap_or_else(|| panic!("{losses} losses: no position; {why:?}"));
        let notional = pos.quantity * pos.entry_price;
        let risk = pos.quantity * (pos.entry_price - pos.hard_sl).abs() / six * Decimal::from(100);
        assert!(notional >= five && notional < Decimal::new(53, 1), "smallest order, got {notional}");
        assert!(risk > Decimal::from(5) && risk <= ceiling, "risk {risk}%");
        assert!(pos.leverage <= five, "leverage {}", pos.leverage);
        let sl_id = pos.exchange_sl_order_id.clone().expect("exchange SL id");
        let stop = orders.iter().find(|o| o.client_order_id == sl_id || o.exchange_order_id == sl_id);
        assert_eq!(stop.expect("SL must rest on the exchange").trigger_price, Some(pos.active_sl));
    }

    let (pos, _, _) = run(0, six, |r| r.min_order_risk_pct = Decimal::ZERO).await;
    assert!(pos.is_none(), "without the ceiling the order does not fit");
    let (pos, _, _) = run(0, five, |r| r.min_order_risk_pct = Decimal::from(15)).await;
    assert!(pos.is_some(), "at $5 only the ceiling was in the way");
    let (pos, _, _) = run(4, six, |_| {}).await;
    assert!(pos.is_none(), "four losses in a row pause new entries");
    // At $3.70 the stop costs more than the ceiling, so lift it: only the loss of
    // the day (26%) is left to stop the trade.
    let lifted = |r: &mut domain::RiskHardLimits| r.min_order_risk_pct = Decimal::from(50);
    let (pos, _, _) = run(0, Decimal::new(37, 1), lifted).await;
    assert!(pos.is_none(), "the daily loss limit still stops new entries");
    let (pos, _, why) = run(0, Decimal::new(39, 1), lifted).await;
    assert!(pos.is_some(), "22% down on the day still trades; {why:?}");
}
