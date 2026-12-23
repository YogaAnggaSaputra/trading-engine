//! Comprehensive verification of all 15 Crisis Simulation Scenarios (PRD Doc 07 Sec 2).
//! Every single scenario must pass deterministically before live capital is permitted.

use chrono::{Duration, Utc};
use decision::{evaluate_entry_decision, TradeAction};
use derivatives::analyze_derivatives;
use domain::{
    ContractSpec, ContractStatus, DerivativesMetrics, EngineConfig, ExchangePositionSnapshot,
    ExitMechanism, LifecycleStage, OperationalMode, OrderBookDelta, OrderBookLevel,
    OrderBookSnapshot, OrderRequest, OrderSide, OrderType, PriorityLevel, Side, Symbol, TimeInForce,
    Timeframe, TriggerType,
};
use entry_intelligence::{evaluate_entry_timing, EntryTimingVerdict};
use exchange_adapter::{ExchangeAdapter, PaperExchangeAdapter};
use execution::ExecutionEngine;
use exit_intelligence::{
    build_predictive_tp_plan, evaluate_dynamic_exit, evaluate_trade_thesis, ExitAction,
};
use liquidity::analyze_liquidity;
use market_data::MarketDataStore;
use market_structure::analyze_market_structure;
use observability::InternalMetrics;
use order_flow::analyze_order_flow;
use persistence::{ParquetHistoricalStore, SqliteStore};
use portfolio::PortfolioBook;
use position::PositionLifecycleFsm;
use prediction::generate_prediction;
use profit_protection::evaluate_profit_protection;
use quantitative::compute_shared_features;
use reconciliation::ReconciliationEngine;
use regime::assess_regime;
use resource_guardian::{ResourceGuardian, ResourcePressure, ResourceSnapshot, ThrottleDecision};
use risk::RiskGateway;
use rust_decimal::Decimal;
use self_healing::{HealingTrigger, SelfHealingCoordinator};
use simulation::{generate_synthetic_candles, inject_extreme_pump, inject_flash_crash};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use strategy::StrategySignal;
use uuid::Uuid;

/// Crisis #1: BTC mengalami flash crash -> Market Shock Detection aktif, Emergency Mode terpicu,
/// proteksi posisi berjalan tanpa panik membuka posisi baru.
#[test]
fn crisis_01_btc_flash_crash_triggers_emergency_and_blocks_entries() {
    let mut candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 80, 90_000.0, 0.0002, 0.002);
    inject_flash_crash(&mut candles, 0.085); // -8.5% flash crash

    let features = compute_shared_features(&candles);
    let assessment = assess_regime(&features, &candles);
    assert!(assessment.flash_crash_detected, "Flash crash must be detected");
    assert!(assessment.shock_detected, "Market shock must be detected");

    let cfg = EngineConfig::default_paper();
    let mut risk = RiskGateway::new(cfg.risk.clone());
    let book = PortfolioBook::new(Decimal::new(10_000, 0));
    let snap = book.snapshot(&HashMap::new());
    let mode = risk.evaluate_operational_mode(&snap, assessment.shock_detected, true, true);
    assert_eq!(mode, OperationalMode::Emergency);
    assert!(!mode.allows_new_entries(), "Emergency mode must refuse new entries");
}

/// Crisis #2: Altcoin mengalami pump ekstrem -> Anti-FOMO & Volatility Filter menolak pengejaran harga.
#[test]
fn crisis_02_altcoin_extreme_pump_blocked_by_antifomo() {
    let mut candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 80, 150.0, 0.0005, 0.003);
    inject_extreme_pump(&mut candles, 0.14); // +14% parabolic pump

    let features = compute_shared_features(&candles);
    let structure = analyze_market_structure(&candles, &candles);
    let flow = analyze_order_flow(&[], None, 50_000.0);
    let regime = assess_regime(&features, &candles);
    assert!(regime.extreme_pump_detected);

    let last_px = candles.last().unwrap().close;
    let sig = StrategySignal {
        strategy_id: "trend_continuation_v1".into(),
        symbol: Symbol::new("SOLUSDT"),
        side: Side::Long,
        regime: regime.regime,
        entry_price: last_px,
        suggested_hard_sl: last_px * Decimal::new(97, 2),
        confidence_0_100: 80.0,
        signal_expires_at: Utc::now() + Duration::minutes(15),
        max_hold_secs: 3600,
        max_z_overextension: 2.2,
        rationale: "Synthetic pump test".into(),
        setup_grade: strategy::SetupGrade::GradeA,
        confluence_score_0_100: 78.0,
        confluence_factors: vec![],
        consensus_count: 1,
    };

    let timing = evaluate_entry_timing(&sig, &features, &structure, &flow, &regime, Utc::now(), 2.2);
    assert!(
        matches!(
            timing.verdict,
            EntryTimingVerdict::RejectTrapOrShock | EntryTimingVerdict::RejectFomoOverextended
        ),
        "Anti-FOMO / shock filter must block chasing parabolic pump, got {:?}",
        timing.verdict
    );
}

/// Crisis #3: Exchange tidak merespons (timeout/5xx) -> Exponential backoff, safe mode, no duplicate orders.
#[tokio::test]
async fn crisis_03_exchange_unresponsive_triggers_backoff_and_safe_mode() {
    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    paper.faults.exchange_unavailable.store(true, Ordering::Relaxed);

    let store = SqliteStore::open_in_memory().unwrap();
    let metrics = InternalMetrics::shared();
    let exec = ExecutionEngine::new(paper.clone(), store.clone(), metrics.clone(), 1500, true);
    let spec = ContractSpec::default_usdt_perp("BTCUSDT");

    let err = exec
        .execute_entry_with_hard_sl(
            &Symbol::new("BTCUSDT"),
            Side::Long,
            Decimal::new(1, 2),
            Decimal::new(3, 0),
            Decimal::new(90_000, 0),
            Decimal::new(88_000, 0),
            &spec,
            "crisis3_key",
            false,
        )
        .await;
    assert!(err.is_err());

    let mut healing = SelfHealingCoordinator::new();
    let mut risk = RiskGateway::new(cfg.risk.clone());
    let mut md = MarketDataStore::new(64, 64, 64, 5000, 1000);

    let b1 = SelfHealingCoordinator::compute_backoff_ms(1);
    let b3 = SelfHealingCoordinator::compute_backoff_ms(3);
    assert!(b3 > b1, "Backoff must grow exponentially");

    let rec = healing.handle_trigger(
        HealingTrigger::ExchangeApiFailure {
            consecutive_errors: 3,
            detail: "503 Service Unavailable".into(),
        },
        &mut risk,
        &mut md,
        &store,
        None,
        &metrics,
    );
    assert_eq!(rec.resulting_mode, OperationalMode::Emergency);
    assert!(!risk.mode().allows_new_entries());
}

/// Crisis #4: VPS mati mendadak ketika posisi terbuka -> FSM pulih dari SQLite WAL & rekonsiliasi penuh berhasil.
#[tokio::test]
async fn crisis_04_vps_abrupt_restart_recovers_from_sqlite_and_reconciles() {
    let tmp_dir = std::env::temp_dir().join(format!("crisis04_{}", Uuid::new_v4().simple()));
    let db_path = tmp_dir.join("engine.db");
    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    let sym = Symbol::new("BTCUSDT");
    let spec = ContractSpec::default_usdt_perp("BTCUSDT");

    // Pre-crash daemon opens position and persists to SQLite WAL
    {
        let store = SqliteStore::open(&db_path).unwrap();
        let metrics = InternalMetrics::shared();
        let exec = ExecutionEngine::new(paper.clone(), store.clone(), metrics, 1500, true);
        let rep = exec
            .execute_entry_with_hard_sl(
                &sym,
                Side::Long,
                Decimal::new(5, 2),
                Decimal::new(3, 0),
                Decimal::new(90_000, 0),
                Decimal::new(88_000, 0),
                &spec,
                "pre_crash_pos",
                false,
            )
            .await
            .unwrap();
        let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 40, 90_000.0, 0.001, 0.002);
        let f = compute_shared_features(&candles);
        let s = analyze_market_structure(&candles, &candles);
        let l = analyze_liquidity(&candles, None, 12.0);
        let tp = build_predictive_tp_plan(rep.fill.avg_price, Decimal::new(88_000, 0), Side::Long, &f, &s, &l);
        let thesis = domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: domain::MarketRegime::Trending,
            rationale: "Pre-crash long".into(),
            structural_invalidation_price: Decimal::new(88_500, 0),
            min_momentum_score: 25.0,
            min_order_flow_alignment: -0.25,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        };
        let mut pos = PositionLifecycleFsm::open_position(
            sym.clone(),
            Side::Long,
            "trend_continuation_v1".into(),
            rep.fill.avg_price,
            rep.fill.filled_qty,
            Decimal::new(3, 0),
            Decimal::new(88_000, 0),
            tp,
            thesis,
            rep.fill.fee_usdt,
        );
        pos.exchange_sl_order_id = rep.exchange_sl_order_id;
        store.upsert_position(&pos).unwrap();
    } // Simulated abrupt VPS crash (in-memory state dropped)

    // Post-restart fresh daemon opens SQLite WAL and reconciles with Exchange
    let store_after = SqliteStore::open(&db_path).unwrap();
    let metrics = InternalMetrics::shared();
    let exec = Arc::new(ExecutionEngine::new(
        paper.clone(),
        store_after.clone(),
        metrics.clone(),
        1500,
        true,
    ));
    let recon = ReconciliationEngine::new(paper.clone(), store_after, exec, metrics);
    let mut fresh_book = PortfolioBook::new(Decimal::new(10_000, 0));
    let mut specs = HashMap::new();
    specs.insert(sym.clone(), spec);

    let report = recon.reconcile_all(&mut fresh_book, &specs).await.unwrap();
    assert!(report.reconciled);
    assert_eq!(report.local_positions_loaded, 1);
    assert!(fresh_book.open_positions.contains_key(&sym));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// Crisis #5: Stop loss ditolak oleh exchange -> Emergency Recovery langsung terpicu (reduce-only market close).
#[tokio::test]
async fn crisis_05_stop_loss_rejected_triggers_emergency_reduce_only_close() {
    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    paper.faults.reject_stop_loss.store(true, Ordering::Relaxed);

    let store = SqliteStore::open_in_memory().unwrap();
    let metrics = InternalMetrics::shared();
    let exec = ExecutionEngine::new(paper.clone(), store, metrics.clone(), 1500, true);
    let sym = Symbol::new("ETHUSDT");
    let spec = ContractSpec::default_usdt_perp("ETHUSDT");

    let rep = exec
        .execute_entry_with_hard_sl(
            &sym,
            Side::Long,
            Decimal::new(1, 0),
            Decimal::new(3, 0),
            Decimal::new(3_200, 0),
            Decimal::new(3_100, 0),
            &spec,
            "crisis5_sl_reject",
            false,
        )
        .await
        .unwrap();

    assert!(
        rep.emergency_closed_due_to_sl_failure,
        "Unprotected position after SL rejection MUST be emergency closed"
    );
    assert_eq!(metrics.sl_rejections_recovered.load(Ordering::Relaxed), 1);
    let exch_positions = paper.fetch_open_positions().await.unwrap();
    assert!(
        exch_positions.is_empty(),
        "Exchange must have zero unprotected exposure after emergency close"
    );
}

/// Crisis #6: Order terisi sebagian (partial fill) -> Ukuran TP & SL otomatis disesuaikan ke qty terisi aktual.
#[tokio::test]
async fn crisis_06_partial_fill_scales_sl_and_position_qty() {
    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    paper.faults.partial_fill_ratio_pct.store(50, Ordering::Relaxed); // 50% partial fill!

    let store = SqliteStore::open_in_memory().unwrap();
    let metrics = InternalMetrics::shared();
    let exec = ExecutionEngine::new(paper.clone(), store, metrics, 1500, true);
    let sym = Symbol::new("SOLUSDT");
    let spec = ContractSpec::default_usdt_perp("SOLUSDT");

    let rep = exec
        .execute_entry_with_hard_sl(
            &sym,
            Side::Long,
            Decimal::new(10, 0),
            Decimal::new(3, 0),
            Decimal::new(180, 0),
            Decimal::new(172, 0),
            &spec,
            "crisis6_partial",
            false,
        )
        .await
        .unwrap();

    assert_eq!(rep.fill.filled_qty, Decimal::new(5, 0));
    let open_orders = paper.fetch_open_orders(Some(&sym)).await.unwrap();
    assert_eq!(open_orders.len(), 1);
    assert_eq!(
        open_orders[0].requested_qty,
        Decimal::new(5, 0),
        "Exchange Hard SL quantity MUST match actual 50% filled qty, not requested qty"
    );
}

/// Crisis #7: Market data tidak sinkron (stale / desync) -> Anti-Stale Data karantina feed & blokir entry.
#[test]
fn crisis_07_stale_or_desynced_orderbook_quarantined_and_blocks_entry() {
    let mut md = MarketDataStore::new(64, 64, 64, 3000, 500);
    let sym = Symbol::new("BTCUSDT");
    md.set_order_book_snapshot(OrderBookSnapshot {
        symbol: sym.clone(),
        last_update_id: 100,
        bids: vec![OrderBookLevel {
            price: Decimal::new(89_990, 0),
            quantity: Decimal::new(5, 0),
        }],
        asks: vec![OrderBookLevel {
            price: Decimal::new(90_000, 0),
            quantity: Decimal::new(5, 0),
        }],
        timestamp: Utc::now(),
    });

    // Inject sequence gap (pu = 105 != last_update_id 100)
    let bad_delta = OrderBookDelta {
        symbol: sym.clone(),
        first_update_id: 106,
        final_update_id: 108,
        prev_final_update_id: 105,
        bids: vec![],
        asks: vec![],
        timestamp: Utc::now(),
    };
    assert!(md.apply_order_book_delta(&bad_delta).is_err());
    assert!(
        md.validate_freshness(&sym, Utc::now()).is_err(),
        "Desynced symbol must be quarantined and fail freshness validation"
    );

    // Rebuild snapshot clears quarantine
    md.set_order_book_snapshot(OrderBookSnapshot {
        symbol: sym.clone(),
        last_update_id: 200,
        bids: vec![OrderBookLevel {
            price: Decimal::new(89_990, 0),
            quantity: Decimal::new(5, 0),
        }],
        asks: vec![OrderBookLevel {
            price: Decimal::new(90_000, 0),
            quantity: Decimal::new(5, 0),
        }],
        timestamp: Utc::now(),
    });
    assert!(md.validate_freshness(&sym, Utc::now()).is_ok());

    // Stale timestamp also fails validation
    assert!(md
        .validate_freshness(&sym, Utc::now() + Duration::seconds(15))
        .is_err());
}

/// Crisis #8: Seluruh posisi bergerak melawan prediksi -> Trade Thesis & Hard SL membatasi kerugian.
#[test]
fn crisis_08_all_positions_move_against_prediction_bounded_by_hard_sl_and_thesis() {
    let mut candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, -0.002, 0.002);
    let features = compute_shared_features(&candles);
    let structure = analyze_market_structure(&candles, &candles);
    let flow = analyze_order_flow(&[], None, 50_000.0);
    let derivs = analyze_derivatives(
        -2.5,
        &DerivativesMetrics {
            symbol: Symbol::new("BTCUSDT"),
            mark_price: Decimal::new(87_000, 0),
            index_price: Decimal::new(87_000, 0),
            last_price: Decimal::new(87_000, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 4.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now() + Duration::hours(4),
            long_short_ratio: 1.1,
            basis_bps: 0.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let liq = analyze_liquidity(&candles, None, 12.0);
    let reg = assess_regime(&features, &candles);
    let pred = generate_prediction(&Symbol::new("BTCUSDT"), &features, &structure, &flow, &derivs, &liq, &reg, 1.0, 900);
    let tp = build_predictive_tp_plan(Decimal::new(90_000, 0), Decimal::new(88_000, 0), Side::Long, &features, &structure, &liq);
    let thesis = domain::TradeThesis {
        thesis_id: Uuid::new_v4(),
        strategy_id: "trend_continuation_v1".into(),
        regime_at_entry: domain::MarketRegime::Trending,
        rationale: "Long test".into(),
        structural_invalidation_price: Decimal::new(88_500, 0),
        min_momentum_score: 25.0,
        min_order_flow_alignment: -0.25,
        max_hold_secs: 3600,
        created_at: Utc::now(),
        current_health: domain::ThesisHealth::Intact,
        invalidation_reasons: vec![],
    };
    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("BTCUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(90_000, 0),
        Decimal::new(1, 1),
        Decimal::new(3, 0),
        Decimal::new(88_000, 0),
        tp,
        thesis,
        Decimal::new(4, 0),
    );

    let crash_px = Decimal::new(87_900, 0);
    let _ = evaluate_trade_thesis(&mut pos, crash_px, &structure, &flow, &derivs, Utc::now());
    let prot = evaluate_profit_protection(&mut pos, crash_px, features.atr, 20.0, Decimal::new(12, 0));
    let action = evaluate_dynamic_exit(
        &pos,
        crash_px,
        OperationalMode::Opportunity,
        false,
        &features,
        &structure,
        &flow,
        &derivs,
        &liq,
        &reg,
        &pred,
        &prot,
        Utc::now(),
    );
    match action {
        ExitAction::FullClose { mechanism, .. } => {
            assert_eq!(mechanism, ExitMechanism::HardStopLoss);
        }
        other => panic!("Expected HardStopLoss full close, got {other:?}"),
    }
    candles.clear();
}

/// Crisis #9: Strategi mengalami kerugian beruntun -> Losing Streak Protection menurunkan risiko & masuk Defensive/CapitalPreservation.
#[test]
fn crisis_09_losing_streak_switches_mode_and_cuts_position_size() {
    let cfg = EngineConfig::default_paper();
    let mut risk = RiskGateway::new(cfg.risk.clone());
    let mut book = PortfolioBook::new(Decimal::new(10_000, 0));
    let spec = ContractSpec::default_usdt_perp("BTCUSDT");

    let base_sizing = capital_management::compute_position_sizing(
        Decimal::new(10_000, 0),
        Decimal::new(10_000, 0),
        Decimal::new(90_000, 0),
        Decimal::new(88_200, 0),
        0.008,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
    )
    .unwrap();

    // Simulate 3 consecutive losses -> Defensive mode + smaller risk size (Anti-Revenge!)
    book.consecutive_losses = 3;
    let snap3 = book.snapshot(&HashMap::new());
    let mode3 = risk.evaluate_operational_mode(&snap3, false, true, true);
    assert_eq!(mode3, OperationalMode::Defensive);

    let streak_sizing = capital_management::compute_position_sizing(
        Decimal::new(10_000, 0),
        Decimal::new(10_000, 0),
        Decimal::new(90_000, 0),
        Decimal::new(88_200, 0),
        0.008,
        mode3,
        3,
        &cfg.risk,
        &spec,
    )
    .unwrap();
    assert!(
        streak_sizing.risk_usdt < base_sizing.risk_usdt,
        "Anti-revenge must shrink risk during losing streak ({} < {})",
        streak_sizing.risk_usdt,
        base_sizing.risk_usdt
    );

    // 5 consecutive losses -> Capital Preservation Mode (halts all new entries)
    book.consecutive_losses = 5;
    let snap5 = book.snapshot(&HashMap::new());
    let mode5 = risk.evaluate_operational_mode(&snap5, false, true, true);
    assert_eq!(mode5, OperationalMode::CapitalPreservation);
    assert!(!mode5.allows_new_entries());
}

/// Crisis #10: Spread melebar secara ekstrem -> Hidden Cost Analysis menolak entry baru.
#[test]
fn crisis_10_extreme_spread_widening_blocks_new_entry() {
    let cfg = EngineConfig::default_paper();
    let candles = generate_synthetic_candles("ETHUSDT", Timeframe::M5, 60, 3_200.0, 0.001, 0.002);
    let wide_book = OrderBookSnapshot {
        symbol: Symbol::new("ETHUSDT"),
        last_update_id: 1,
        bids: vec![OrderBookLevel {
            price: Decimal::new(3_180, 0),
            quantity: Decimal::new(10, 0),
        }],
        asks: vec![OrderBookLevel {
            price: Decimal::new(3_220, 0), // 125 bps spread!
            quantity: Decimal::new(10, 0),
        }],
        timestamp: Utc::now(),
    };
    let liq = analyze_liquidity(&candles, Some(&wide_book), 12.0);
    assert!(liq.spread_widened, "125 bps spread must be flagged as widened");

    let features = compute_shared_features(&candles);
    let structure = analyze_market_structure(&candles, &candles);
    let flow = analyze_order_flow(&[], Some(&wide_book), 50_000.0);
    let derivs = analyze_derivatives(
        1.0,
        &DerivativesMetrics {
            symbol: Symbol::new("ETHUSDT"),
            mark_price: Decimal::new(3_200, 0),
            index_price: Decimal::new(3_200, 0),
            last_price: Decimal::new(3_200, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now() + Duration::hours(4),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let reg = assess_regime(&features, &candles);
    let pred = generate_prediction(&Symbol::new("ETHUSDT"), &features, &structure, &flow, &derivs, &liq, &reg, 1.0, 900);
    let learning = adaptive_learning::AdaptiveLearningEngine::new();

    let dec = evaluate_entry_decision(
        &Symbol::new("ETHUSDT"),
        OperationalMode::Opportunity,
        &cfg.risk,
        None,
        None,
        &pred,
        &liq,
        &learning,
        Decimal::new(25, 1),
        1.0,
        2.0,
        5.0,
    );
    assert_eq!(dec.action, TradeAction::Wait);
}

/// Crisis #11: Storage VPS penuh -> Resource Guardian menjeda P5-P7, bersih-bersih retensi, P0-P1 tetap hidup!
#[test]
fn crisis_11_storage_full_pauses_research_and_protects_p0_p1() {
    let cfg = EngineConfig::default_paper();
    let mut guardian = ResourceGuardian::new(cfg.resources.clone(), cfg.storage.clone());
    guardian.set_synthetic_snapshot(Some(ResourceSnapshot {
        cpu_usage_pct: 55.0,
        total_ram_mb: 4096,
        used_ram_mb: 1800,
        process_ram_mb: 420,
        ram_usage_pct: 44.0,
        disk_free_gb: 2.0, // Below 15 GB reserve!
        disk_used_gb: 58.0,
        pressure: ResourcePressure::Critical,
        storage_critical: true,
        captured_at: Utc::now(),
    }));
    let snap = guardian.sample();
    assert!(snap.storage_critical);
    assert_eq!(
        ResourceGuardian::evaluate_priority(snap.pressure, PriorityLevel::P0),
        ThrottleDecision::Run
    );
    assert_eq!(
        ResourceGuardian::evaluate_priority(snap.pressure, PriorityLevel::P1),
        ThrottleDecision::Run
    );
    assert_eq!(
        ResourceGuardian::evaluate_priority(snap.pressure, PriorityLevel::P6),
        ThrottleDecision::Pause
    );
    assert_eq!(
        ResourceGuardian::evaluate_priority(snap.pressure, PriorityLevel::P7),
        ThrottleDecision::Pause
    );

    let tmp_dir = std::env::temp_dir().join(format!("crisis11_{}", Uuid::new_v4().simple()));
    let pq = ParquetHistoricalStore::new(&tmp_dir, 0).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    let mut healing = SelfHealingCoordinator::new();
    let mut risk = RiskGateway::new(cfg.risk.clone());
    let mut md = MarketDataStore::new(64, 64, 64, 5000, 1000);
    let metrics = InternalMetrics::shared();

    let action = healing
        .evaluate_resource_health(&snap, &mut risk, &mut md, &store, Some(&pq), &metrics)
        .expect("Storage critical must trigger cleanup healing action");
    // Honest flags (phase6): the coordinator performed the retention
    // prune, but storage-full is NOT resolved until a free-space
    // recheck passes, and pausing P5-P7 research is the Resource
    // Guardian's evaluate_priority decision asserted above, not an
    // action this coordinator itself performs. Claiming resolved
    // here would be the old dishonest flag.
    assert!(action.action_performed, "retention prune must actually run");
    assert!(!action.resolved, "resolved requires a passing free-space recheck");
    assert!(action.action_taken.contains("recheck"));
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// Crisis #12: Koneksi terputus ketika proses exit -> Reconnect + rekonsiliasi selesaikan exit tanpa duplikasi.
#[tokio::test]
async fn crisis_12_disconnect_during_exit_recovers_cleanly_without_duplicates() {
    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    let store = SqliteStore::open_in_memory().unwrap();
    let metrics = InternalMetrics::shared();
    let exec = Arc::new(ExecutionEngine::new(
        paper.clone(),
        store.clone(),
        metrics.clone(),
        1500,
        true,
    ));
    let sym = Symbol::new("BNBUSDT");
    let spec = ContractSpec::default_usdt_perp("BNBUSDT");

    // Open position first
    let entry_rep = exec
        .execute_entry_with_hard_sl(
            &sym,
            Side::Long,
            Decimal::new(2, 0),
            Decimal::new(3, 0),
            Decimal::new(620, 0),
            Decimal::new(600, 0),
            &spec,
            "crisis12_open",
            false,
        )
        .await
        .unwrap();
    assert_eq!(entry_rep.fill.filled_qty, Decimal::new(2, 0));

    // Inject network drop during exit attempt #1
    paper.faults.disconnect_on_exit.store(true, Ordering::Relaxed);
    let failed_exit = exec
        .execute_reduce_only_exit(
            &sym,
            Side::Long,
            Decimal::new(2, 0),
            None,
            &spec,
            "crisis12_exit_attempt1",
            PriorityLevel::P1,
        )
        .await;
    assert!(failed_exit.is_err());

    // Connection returns -> reconcile confirms position is still open on exchange, then retry exit with fresh key
    paper.faults.disconnect_on_exit.store(false, Ordering::Relaxed);
    let recon = ReconciliationEngine::new(paper.clone(), store.clone(), exec.clone(), metrics.clone());
    let mut book = PortfolioBook::new(Decimal::new(10_000, 0));
    let mut specs = HashMap::new();
    specs.insert(sym.clone(), spec.clone());
    let r = recon.reconcile_all(&mut book, &specs).await.unwrap();
    assert_eq!(r.exchange_positions_found, 1);

    let recovered_exit = exec
        .execute_reduce_only_exit(
            &sym,
            Side::Long,
            Decimal::new(2, 0),
            None,
            &spec,
            "crisis12_exit_recovered",
            PriorityLevel::P0,
        )
        .await
        .unwrap();
    assert_eq!(recovered_exit.filled_qty, Decimal::new(2, 0));
    assert!(paper.fetch_open_positions().await.unwrap().is_empty());
}

/// Crisis #13: Funding rate melonjak ekstrem -> Derivatives & Hidden Cost menghitung ulang ekspektasi & mengevaluasi exit.
#[test]
fn crisis_13_extreme_funding_spike_flags_cost_and_triggers_reassessment() {
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, 0.0, 0.001);
    let features = compute_shared_features(&candles);
    let structure = analyze_market_structure(&candles, &candles);
    let flow = analyze_order_flow(&[], None, 50_000.0);
    let liq = analyze_liquidity(&candles, None, 12.0);
    let reg = assess_regime(&features, &candles);

    // Extreme funding: +0.20% per 8h = +20 bps/8h (~219% APR!)
    let derivs = analyze_derivatives(
        0.05,
        &DerivativesMetrics {
            symbol: Symbol::new("BTCUSDT"),
            mark_price: Decimal::new(90_000, 0),
            index_price: Decimal::new(89_800, 0),
            last_price: Decimal::new(90_000, 0),
            open_interest: Decimal::new(80_000, 0),
            open_interest_delta_pct: 5.0,
            funding_rate: Decimal::new(20, 4), // 0.0020 = 20 bps
            next_funding_time: Utc::now() + Duration::minutes(30),
            long_short_ratio: 1.9,
            basis_bps: 22.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    assert!(derivs.extreme_funding_flag);
    assert_eq!(derivs.crowding_side, Some(Side::Long));

    let pred = generate_prediction(&Symbol::new("BTCUSDT"), &features, &structure, &flow, &derivs, &liq, &reg, 1.0, 900);
    let tp = build_predictive_tp_plan(Decimal::new(90_000, 0), Decimal::new(88_000, 0), Side::Long, &features, &structure, &liq);
    let thesis = domain::TradeThesis {
        thesis_id: Uuid::new_v4(),
        strategy_id: "trend_continuation_v1".into(),
        regime_at_entry: domain::MarketRegime::Sideways,
        rationale: "Long under funding spike".into(),
        structural_invalidation_price: Decimal::new(88_000, 0),
        min_momentum_score: 20.0,
        min_order_flow_alignment: -0.3,
        max_hold_secs: 7200,
        created_at: Utc::now(),
        current_health: domain::ThesisHealth::Intact,
        invalidation_reasons: vec![],
    };
    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("BTCUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(90_000, 0),
        Decimal::new(1, 1),
        Decimal::new(3, 0),
        Decimal::new(88_000, 0),
        tp,
        thesis,
        Decimal::new(4, 0),
    );
    let prot = evaluate_profit_protection(&mut pos, Decimal::new(90_010, 0), features.atr, 50.0, Decimal::new(12, 0));
    let action = evaluate_dynamic_exit(
        &pos,
        Decimal::new(90_010, 0),
        OperationalMode::Opportunity,
        false,
        &features,
        &structure,
        &flow,
        &derivs,
        &liq,
        &reg,
        &pred,
        &prot,
        Utc::now(),
    );
    assert!(
        matches!(action, ExitAction::FullClose { mechanism: ExitMechanism::DynamicStatistical, .. }),
        "Extreme adverse funding on stalled long should trigger DynamicStatistical exit, got {action:?}"
    );
}

/// Crisis #14: Perubahan spesifikasi kontrak (tick/lot/delisting) -> Sistem mendeteksi & menolak order tidak valid.
#[tokio::test]
async fn crisis_14_contract_spec_change_and_delisting_prevent_invalid_orders() {
    let mut md = MarketDataStore::new(64, 64, 64, 5000, 1000);
    let sym = Symbol::new("XRPUSDT");
    let orig = ContractSpec::default_usdt_perp("XRPUSDT");
    assert!(md.update_contract_spec(orig.clone()).is_none());

    let mut delisting = orig;
    delisting.status = ContractStatus::PendingDelisting;
    delisting.tick_size = Decimal::new(1, 4);
    let change = md.update_contract_spec(delisting.clone());
    assert!(change.is_some(), "Contract specification change must be detected");

    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    let store = SqliteStore::open_in_memory().unwrap();
    let metrics = InternalMetrics::shared();
    let exec = ExecutionEngine::new(paper, store, metrics, 1500, true);

    let res = exec
        .execute_entry_with_hard_sl(
            &sym,
            Side::Long,
            Decimal::new(100, 0),
            Decimal::new(2, 0),
            Decimal::new(1, 0),
            Decimal::new(95, 2),
            &delisting,
            "crisis14_delist",
            false,
        )
        .await;
    assert!(res.is_err(), "Delisting contract must block new orders");
}

/// Crisis #15: Beberapa order tercatat ganda -> Idempotency memblokir duplikasi & rekonsiliasi membersihkan order ganda.
#[tokio::test]
async fn crisis_15_duplicate_orders_blocked_by_idempotency_and_cleaned_by_reconciliation() {
    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    let store = SqliteStore::open_in_memory().unwrap();
    let metrics = InternalMetrics::shared();
    let exec = Arc::new(ExecutionEngine::new(
        paper.clone(),
        store.clone(),
        metrics.clone(),
        1500,
        true,
    ));
    let sym = Symbol::new("BTCUSDT");
    let spec = ContractSpec::default_usdt_perp("BTCUSDT");

    // 1. Duplicate idempotency_key blocked immediately before network!
    let _first = exec
        .execute_entry_with_hard_sl(
            &sym,
            Side::Long,
            Decimal::new(2, 2),
            Decimal::new(3, 0),
            Decimal::new(90_000, 0),
            Decimal::new(88_000, 0),
            &spec,
            "identical_order_key",
            false,
        )
        .await
        .unwrap();

    let second = exec
        .execute_entry_with_hard_sl(
            &sym,
            Side::Long,
            Decimal::new(2, 2),
            Decimal::new(3, 0),
            Decimal::new(90_000, 0),
            Decimal::new(88_000, 0),
            &spec,
            "identical_order_key",
            false,
        )
        .await;
    assert!(second.is_err(), "Duplicate order with same idempotency key must be rejected");
    assert_eq!(metrics.duplicate_orders_blocked.load(Ordering::Relaxed), 1);

    // 2. Inject a second redundant protective SL directly on exchange -> reconciliation cancels extra duplicate!
    let dup_sl = OrderRequest {
        client_order_id: "HSL_manual_dup_999".into(),
        idempotency_key: "manual_dup_999".into(),
        position_id: None,
        symbol: sym.clone(),
        side: OrderSide::Sell,
        order_type: OrderType::StopMarket,
        quantity: Decimal::new(2, 2),
        price: None,
        stop_price: Some(Decimal::new(88_000, 0)),
        reduce_only: true,
        time_in_force: TimeInForce::Gtc,
        trigger_type: TriggerType::MarkPrice,
    };
    paper.place_order(&dup_sl, PriorityLevel::P0).await.unwrap();
    assert_eq!(paper.fetch_open_orders(Some(&sym)).await.unwrap().len(), 2);

    let recon = ReconciliationEngine::new(paper.clone(), store, exec, metrics);
    let mut book = PortfolioBook::new(Decimal::new(10_000, 0));
    let mut specs = HashMap::new();
    specs.insert(sym.clone(), spec);
    let report = recon.reconcile_all(&mut book, &specs).await.unwrap();
    assert_eq!(
        report.duplicate_orders_canceled, 1,
        "Reconciliation must cancel redundant duplicate protective SL order"
    );
    assert_eq!(paper.fetch_open_orders(Some(&sym)).await.unwrap().len(), 1);
}

#[allow(dead_code)]
fn _unused_types_check(_: (LifecycleStage, ExchangePositionSnapshot)) {}
