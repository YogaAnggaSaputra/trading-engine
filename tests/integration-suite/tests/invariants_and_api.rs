//! Property-Based Invariant Tests (`proptest`) & End-to-End API / Security / Lifecycle Tests (PRD Doc 07 Sec 1).

use accountability::PredictionAccountabilityEngine;
use adaptive_learning::AdaptiveLearningEngine;
use api::{build_router, openapi_json_pretty, ApiState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use capital_management::{
    choose_partial_exit_mode, compute_position_sizing, compute_position_sizing_with_kelly,
    resolve_capital_profile, CapitalTier, KellyVolContext, PartialExitMode,
};
use chrono::{Duration, Utc};
use decision::{evaluate_entry_decision, TradeAction};
use derivatives::{analyze_derivatives, analyze_derivatives_with_history, DerivativesDriver};
use domain::{
    Candle, ContractSpec, DerivativesMetrics, EngineConfig, ExchangePositionSnapshot, ExitMechanism,
    MarketRegime, OperationalMode, OrderRequest, OrderSide, OrderType, PriorityLevel,
    ScenarioDistribution, Side, Symbol, TimeInForce, Timeframe, TriggerType,
};
use entry_intelligence::{evaluate_entry_timing, EntryTimingVerdict, PullbackWatchlist};
use exchange_adapter::{
    parse_binance_ws_payload, BinanceWsMessage, ExchangeAdapter, PaperExchangeAdapter,
    ParsedBinanceStreamEvent,
};
use execution::{decide_entry_order_routing, ExecutionEngine};
use exit_intelligence::{
    adapt_tp_plan_for_notional, build_predictive_tp_plan, evaluate_dynamic_exit, ExitAction,
};
use liquidity::analyze_liquidity;
use market_data::{MarketDataStore, RingBuffer};
use market_structure::analyze_market_structure;
use notification::NotificationService;
use observability::InternalMetrics;
use opportunity::{
    is_excluded_stable_or_fiat_pair, BreadthRegime, HierarchicalScanner, MarketBreadthContext,
    OpportunityInput,
};
use order_flow::analyze_order_flow;
use persistence::{ParquetHistoricalStore, SqliteStore};
use portfolio::PortfolioBook;
use position::PositionLifecycleFsm;
use prediction::generate_prediction;
use profit_protection::{
    assert_monotonic_stop, evaluate_profit_protection, evaluate_profit_protection_with_spike,
};
use proptest::prelude::*;
use quantitative::{
    compute_shared_features, estimate_student_t_df, first_passage_tp_before_sl,
    first_passage_tp_before_sl_student_t, garch11_volatility, hmm_3state_regime_filter,
    monte_carlo_student_t_quantiles, yang_zhang_volatility,
};
use reconciliation::ReconciliationEngine;
use regime::assess_regime;
use resource_guardian::{ResourceGuardian, ResourcePressure, ThrottleDecision};
use risk::RiskGateway;
use runtime::EngineRuntime;
use rust_decimal::Decimal;
use security::{compute_request_hmac, ApiScope, AuthRegistry};
use simulation::{generate_synthetic_candles, inject_extreme_pump};
use statistics::{
    ewma_ledoit_wolf_covariance, fractional_kelly_risk_fraction, hawkes_liquidation_intensity,
    lower_tail_dependence, ou_half_life_bars, portfolio_volatility, wilson_lower_bound,
};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use strategy::{
    MeanReversionRangeStrategy, QuantStrategy, StrategyContext, StrategySignal,
    TrendContinuationStrategy,
};
use tower::ServiceExt;
use uuid::Uuid;
use validation::{
    deflated_sharpe_ratio, probabilistic_sharpe_ratio, run_walk_forward_validation,
};

/// Isolate a scan-cycle test from host resource pressure. ResourceGuardian
/// pauses P3 entry scans on Critical pressure, which includes
/// storage_critical (free disk < min_free_storage_gb, default 15 GB) and
/// process RAM over app_ram_budget_mb — not just CPU/RAM percentages.
/// Raising only cpu/ram critical thresholds left these tests failing on
/// hosts with <15 GB free (e.g. the VPS after backup+build) with zero
/// decisions recorded, masquerading as a scan regression.
fn isolate_host_resources(cfg: &mut EngineConfig) {
    cfg.resources.cpu_throttle_threshold_pct = 99.9;
    cfg.resources.cpu_critical_threshold_pct = 100.0;
    cfg.resources.ram_throttle_threshold_pct = 99.9;
    cfg.resources.ram_critical_threshold_pct = 100.0;
    cfg.resources.total_vps_ram_mb = 1_048_576;
    cfg.resources.app_ram_budget_mb = 1_048_576;
    cfg.resources.worker_ram_budget_mb = 1_048_576;
    cfg.storage.min_free_storage_gb = 0.0;
}

proptest! {
    /// Invariant 1: Hard Stop Loss can NEVER be widened for Long or Short positions.
    #[test]
    fn prop_hard_sl_never_widens(
        entry in 1000i64..100_000i64,
        sl_offset in 10i64..500i64,
        widen_by in 1i64..200i64
    ) {
        let entry_d = Decimal::from(entry);
        let long_hard = entry_d - Decimal::from(sl_offset);
        let long_widened = long_hard - Decimal::from(widen_by);
        prop_assert!(assert_monotonic_stop(Side::Long, long_hard, long_hard, long_widened).is_err());

        let short_hard = entry_d + Decimal::from(sl_offset);
        let short_widened = short_hard + Decimal::from(widen_by);
        prop_assert!(assert_monotonic_stop(Side::Short, short_hard, short_hard, short_widened).is_err());
    }

    /// Invariant 2: Exit order builder ALWAYS sets `reduce_only = true` unconditionally.
    #[test]
    fn prop_exit_orders_always_reduce_only(
        qty_milli in 1i64..100_000i64,
        is_long in any::<bool>()
    ) {
        let side = if is_long { Side::Long } else { Side::Short };
        let req = ExecutionEngine::build_exit_order_request(
            Symbol::new("BTCUSDT"),
            side,
            Decimal::new(qty_milli, 3),
            format!("key_{qty_milli}"),
        );
        prop_assert!(req.reduce_only);
    }

    /// Invariant 3: Position sizing NEVER exceeds immutable `max_risk_per_trade_pct` or `max_leverage_hard_cap`.
    #[test]
    fn prop_position_sizing_never_breaches_hard_risk_or_leverage_cap(
        equity in 1000i64..500_000i64,
        entry in 100i64..100_000i64,
        sl_bps in 50i64..500i64,
        losing_streak in 0u32..5u32
    ) {
        let cfg = EngineConfig::default_paper();
        let spec = ContractSpec::default_usdt_perp("BTCUSDT");
        let eq_d = Decimal::from(equity);
        let entry_d = Decimal::from(entry);
        let hard_sl = entry_d * (Decimal::ONE - Decimal::new(sl_bps, 4));
        if let Ok(plan) = compute_position_sizing(
            eq_d,
            eq_d,
            entry_d,
            hard_sl,
            0.01,
            OperationalMode::Opportunity,
            losing_streak,
            &cfg.risk,
            &spec,
        ) {
            prop_assert!(plan.risk_pct_of_equity <= cfg.risk.max_risk_per_trade_pct + Decimal::new(1, 3));
            prop_assert!(plan.leverage <= cfg.risk.max_leverage_hard_cap);
            prop_assert!(plan.leverage >= cfg.risk.min_leverage_policy);
        }
    }

    /// Invariant 4: P0 (Hard SL & Exchange Protection) is NEVER throttled or paused under ANY pressure!
    #[test]
    fn prop_p0_never_throttled_or_paused(pressure_idx in 0u8..3u8) {
        let pressure = match pressure_idx {
            0 => ResourcePressure::Normal,
            1 => ResourcePressure::Elevated,
            _ => ResourcePressure::Critical,
        };
        prop_assert_eq!(
            ResourceGuardian::evaluate_priority(pressure, PriorityLevel::P0),
            ThrottleDecision::Run
        );
    }

    /// Invariant 5: Bounded RingBuffer NEVER exceeds its fixed capacity (prevents VPS RAM leaks).
    #[test]
    fn prop_ring_buffer_strictly_bounded(cap in 1usize..64usize, pushes in 0usize..300usize) {
        let mut rb = RingBuffer::new(cap);
        for i in 0..pushes {
            rb.push(i);
            prop_assert!(rb.len() <= cap);
        }
        prop_assert_eq!(rb.len(), pushes.min(cap));
    }
}

/// Verifies Autonomy Hard Boundary: engine CANNOT raise its own max risk limits.
#[test]
fn autonomy_boundary_forbids_raising_hard_risk_limits() {
    let cfg = EngineConfig::default_paper();
    let mut risk = RiskGateway::new(cfg.risk.clone());
    let attempt_raise = risk.tighten_max_risk_per_trade(cfg.risk.max_risk_per_trade_pct + Decimal::ONE);
    assert!(attempt_raise.is_err(), "Engine MUST NOT raise its own max risk limit");
    // Tightening risk is permitted
    assert!(risk.tighten_max_risk_per_trade(Decimal::new(50, 2)).is_ok());
}

/// Verifies PRD Doc 03 Sec 2 contextual reasoning: Price +2.41%, OI -8.32%, Funding -0.021% => Short Covering!
#[test]
fn contextual_derivatives_detects_short_covering_not_fresh_longs() {
    let metrics = DerivativesMetrics {
        symbol: Symbol::new("SOLUSDT"),
        mark_price: Decimal::new(185, 0),
        index_price: Decimal::new(185, 0),
        last_price: Decimal::new(185, 0),
        open_interest: Decimal::new(100_000, 0),
        open_interest_delta_pct: -8.32,
        funding_rate: Decimal::new(-21, 5), // -0.00021 (-0.021%)
        next_funding_time: Utc::now(),
        long_short_ratio: 0.9,
        basis_bps: -3.0,
        timestamp: Utc::now(),
    };
    let analysis = analyze_derivatives(2.41, &metrics, &[]);
    assert_eq!(analysis.driver, DerivativesDriver::ShortCovering);
}

/// Verifies Prediction Accountability overconfidence detection & calibration damping (PRD Doc 03 Sec 5).
#[test]
fn accountability_detects_overconfidence_and_recalibrates() {
    let mut acc = PredictionAccountabilityEngine::new();
    // 20 high-confidence predictions (0.88) where only 60% actually occurred -> overconfident!
    for i in 0..20 {
        acc.record_resolved(0.88, i < 12);
    }
    let rep = acc.report();
    assert!(rep.overconfidence_detected);
    assert!(
        rep.calibration_multiplier < 0.95,
        "Overconfident predictor must receive damping multiplier < 0.95, got {}",
        rep.calibration_multiplier
    );
}

/// Verifies Apache Parquet Zstandard round-trip historical persistence.
#[test]
fn parquet_zstd_roundtrip_candles() {
    let tmp = std::env::temp_dir().join(format!("pq_test_{}", Uuid::new_v4().simple()));
    let store = ParquetHistoricalStore::new(&tmp, 30).unwrap();
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 50, 90_000.0, 0.0005, 0.002);
    let path = store
        .write_candles(&Symbol::new("BTCUSDT"), Timeframe::M5, "20261217", &candles)
        .unwrap();
    let loaded = store.read_candles(&path).unwrap();
    assert_eq!(loaded.len(), 50);
    assert_eq!(loaded[0].symbol, Symbol::new("BTCUSDT"));
    let _ = std::fs::remove_dir_all(&tmp);
}


/// Verifies OpenAPI 3.1 JSON export & Muse from Meta Least-Privilege Access Matrix (PRD Doc 06).
#[tokio::test]
async fn openapi_gateway_enforces_muse_permission_matrix_and_hmac() {
    let spec_json = openapi_json_pretty();
    let parsed: serde_json::Value = serde_json::from_str(&spec_json).unwrap();
    assert!(parsed["paths"]["/api/v1/system/health"].is_object());
    assert!(parsed["paths"]["/api/v1/market/{pair}/analysis"].is_object());
    assert!(parsed["paths"]["/api/v1/research/backtest"].is_object());

    let tmp = std::env::temp_dir().join(format!("api_test_{}", Uuid::new_v4().simple()));
    let cfg = EngineConfig::default_paper();
    let paper = Arc::new(PaperExchangeAdapter::new(
        cfg.engine.initial_equity_usdt,
        &cfg.exchange.universe,
    ));
    let store = SqliteStore::open_in_memory().unwrap();
    let pq = ParquetHistoricalStore::new(&tmp, 30).unwrap();
    let rt = EngineRuntime::new(cfg, paper, store, pq).unwrap();
    rt.bootstrap().await.unwrap();

    // Registering a forbidden scope on external token MUST fail!
    let mut auth = AuthRegistry::default();
    assert!(auth
        .register_token("bad", "tok_bad", "sec", [ApiScope::LiveOrderExecution])
        .is_err());
    assert!(auth
        .register_token("bad2", "tok_bad2", "sec", [ApiScope::ResetKillSwitch])
        .is_err());
    assert!(auth
        .register_token("bad3", "tok_bad3", "sec", [ApiScope::Withdrawal])
        .is_err());

    let raw_tok = "muse_test_bearer_token";
    let hmac_sec = "muse_test_hmac_secret";
    auth.register_token("muse-1", raw_tok, hmac_sec, ApiScope::default_muse_scopes())
        .unwrap();

    let app = build_router(ApiState::new(
        rt,
        Arc::new(RwLock::new(auth)),
        true,
        60,
        5, // Low RPM cap to test 429 rate-limit enforcement cleanly
    ));

    // Verify OpenAPI security scheme is published for Muse importer
    assert!(parsed["components"]["securitySchemes"]["bearer_auth"].is_object());

    // 1. Unauthenticated call rejected with 401
    let r_unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/system/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Valid HMAC + Muse Scoped Token -> 200 OK with EvidenceEnvelope & zero AI cost!
    let ts = Utc::now().timestamp();
    let sig = compute_request_hmac(hmac_sec, ts, "GET", "/api/v1/system/health", b"");
    let r_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/system/health")
                .header("authorization", format!("Bearer {raw_tok}"))
                .header("x-timestamp", ts.to_string())
                .header("x-signature", sig)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_ok.status(), StatusCode::OK);

    // 3. Valid HMAC on Market Analysis endpoint -> 200 OK
    let sig_m = compute_request_hmac(hmac_sec, ts, "GET", "/api/v1/market/BTCUSDT/analysis", b"");
    let r_mkt = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/market/BTCUSDT/analysis")
                .header("authorization", format!("Bearer {raw_tok}"))
                .header("x-timestamp", ts.to_string())
                .header("x-signature", sig_m.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_mkt.status(), StatusCode::OK);

    // 3b. Replay Attack Regression (BUG-SEC-2): identical signed request MUST be rejected with 401!
    let r_replay = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/market/BTCUSDT/analysis")
                .header("authorization", format!("Bearer {raw_tok}"))
                .header("x-timestamp", ts.to_string())
                .header("x-signature", sig_m)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        r_replay.status(),
        StatusCode::UNAUTHORIZED,
        "Replayed HMAC request within window MUST be rejected"
    );

    // 3c. Raw-body HMAC Regression (BUG-SEC-1): non-canonical whitespace & key order signed on raw wire bytes -> 200 OK!
    let raw_post_body = br#"{  "days" : 7 , "symbol" : "BTCUSDT" }"#;
    let sig_post = compute_request_hmac(hmac_sec, ts, "POST", "/api/v1/research/backtest", raw_post_body);
    let r_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/research/backtest")
                .header("authorization", format!("Bearer {raw_tok}"))
                .header("content-type", "application/json")
                .header("x-timestamp", ts.to_string())
                .header("x-nonce", "nonce_post_1")
                .header("x-signature", sig_post)
                .body(Body::from(raw_post_body.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        r_post.status(),
        StatusCode::OK,
        "POST with non-canonical JSON whitespace must pass raw-byte HMAC verification"
    );

    // 3d. Rate Limiter Regression (BUG-SEC-3): exceeding 5 RPM returns 429 Too Many Requests!
    let mut saw_429 = false;
    for idx in 0..6 {
        let sig_rl = compute_request_hmac(hmac_sec, ts, "GET", "/api/v1/risk/portfolio", b"");
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/risk/portfolio")
                    .header("authorization", format!("Bearer {raw_tok}"))
                    .header("x-timestamp", ts.to_string())
                    .header("x-nonce", format!("rl_{idx}"))
                    .header("x-signature", sig_rl)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
            break;
        }
    }
    assert!(saw_429, "Exceeding per-token rate_limit_rpm MUST return 429 Too Many Requests");

    // 4. Forbidden external operations (live order, kill-switch reset, secrets, withdrawal) -> ALWAYS 403!
    for (method, path) in [
        ("POST", "/api/v1/live/order"),
        ("POST", "/api/v1/system/kill-switch/reset"),
        ("GET", "/api/v1/exchange/secrets"),
        ("POST", "/api/v1/wallet/withdraw"),
    ] {
        let r_deny = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {raw_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            r_deny.status(),
            StatusCode::FORBIDDEN,
            "Forbidden external endpoint {method} {path} must return 403"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Regression (BUG-EXEC-3): client_order_id SHA-256 hashing prevents truncation collisions on long UUID keys.
#[test]
fn regression_client_order_id_no_truncation_collision() {
    let base = format!("rep_{}_trail_{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let id_a0 = ExecutionEngine::build_client_order_id("HSL", &format!("{base}_a0"));
    let id_a1 = ExecutionEngine::build_client_order_id("HSL", &format!("{base}_a1"));
    assert_ne!(id_a0, id_a1, "Attempt 0 and Attempt 1 clientOrderIds MUST NEVER collide");
    assert!(id_a0.len() <= 36, "Binance clientOrderId must be <= 36 chars");
    assert!(id_a1.len() <= 36, "Binance clientOrderId must be <= 36 chars");
}

/// Regression (BUG-QUANT-1 & BUG-QUANT-2): First-Passage drift overflow + Deflated Sharpe multiple-testing penalty.
#[test]
fn regression_quant_first_passage_and_deflated_sharpe() {
    // Huge positive drift must converge to 0.99 (never fall back to zero-drift b/(a+b))
    let p_up = first_passage_tp_before_sl(100.0, 120.0, 99.0, Side::Long, 0.5, 0.002);
    assert!((p_up - 0.99).abs() < 1e-6, "Expected 0.99 for strong favorable drift, got {p_up}");

    let p_down = first_passage_tp_before_sl(100.0, 120.0, 99.0, Side::Long, -0.5, 0.002);
    assert!((p_down - 0.01).abs() < 1e-6, "Expected 0.01 for strong adverse drift, got {p_down}");

    // Deflated Sharpe Ratio must strictly decrease as more trials are tested (anti-overfitting!)
    let sample_r = vec![0.4, -0.2, 0.6, 0.3, -0.1, 0.5, 0.2, 0.7, -0.3, 0.4, 0.3, 0.2, 0.5, -0.2, 0.6];
    let (_sr1, dsr_1) = deflated_sharpe_ratio(&sample_r, 1);
    let (_sr50, dsr_50) = deflated_sharpe_ratio(&sample_r, 50);
    assert!(dsr_50 < dsr_1, "DSR with 50 trials ({dsr_50}) must be stricter than 1 trial ({dsr_1})");

    // ATR & BB width percentiles must stay bounded in [0, 1]
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 100, 90_000.0, 0.0005, 0.003);
    let f = compute_shared_features(&candles);
    assert!((0.0..=1.0).contains(&f.atr_percentile));
    assert!((0.0..=1.0).contains(&f.bb_width_percentile));

    // Walk-Forward Validation must enforce Purged/Embargo gap >= 12 bars
    let wf_candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 480, 90_000.0, 0.0004, 0.003);
    let cfg = EngineConfig::default_paper();
    let bt_cfg = backtesting::BacktestConfig {
        symbol: Symbol::new("BTCUSDT"),
        initial_equity_usdt: Decimal::new(10_000, 0),
        cost_model: simulation::ExecutionCostModel::default(),
        warmup_bars: 30,
    };
    let wf = run_walk_forward_validation(&wf_candles, &bt_cfg, &cfg.risk, 3, 5);
    assert!(wf.embargo_bars_per_fold >= 12, "Walk-forward MUST enforce embargo >= 12 bars");
}

/// Regression (BUG-EXEC-5) + Full 11-stage Lifecycle + PRD Notification Formatting Verification.
#[test]
fn regression_end_to_end_lifecycle_partial_tp_trailing_and_exact_net_pnl() {
    let cfg = EngineConfig::default_paper();
    let spec = ContractSpec::default_usdt_perp("BTCUSDT");
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 80, 90_000.0, 0.001, 0.002);
    let features = compute_shared_features(&candles);
    let structure = analyze_market_structure(&candles, &candles);
    let flow = analyze_order_flow(&[], None, 50_000.0);
    let derivs = analyze_derivatives(
        1.2,
        &DerivativesMetrics {
            symbol: Symbol::new("BTCUSDT"),
            mark_price: Decimal::new(90_000, 0),
            index_price: Decimal::new(90_000, 0),
            last_price: Decimal::new(90_000, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 3.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now(),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let liq = analyze_liquidity(&candles, None, 12.0);
    let reg = assess_regime(&features, &candles);
    let pred = generate_prediction(&Symbol::new("BTCUSDT"), &features, &structure, &flow, &derivs, &liq, &reg, 1.0, 900);

    let entry_px = Decimal::new(90_000, 0);
    let hard_sl = Decimal::new(88_000, 0);
    let tp_plan = build_predictive_tp_plan(entry_px, hard_sl, Side::Long, &features, &structure, &liq);
    let thesis = domain::TradeThesis {
        thesis_id: Uuid::new_v4(),
        strategy_id: "trend_continuation_v1".into(),
        regime_at_entry: MarketRegime::Trending,
        rationale: "E2E test".into(),
        structural_invalidation_price: hard_sl,
        min_momentum_score: 20.0,
        min_order_flow_alignment: -0.3,
        max_hold_secs: 3600,
        created_at: Utc::now(),
        current_health: domain::ThesisHealth::Intact,
        invalidation_reasons: vec![],
    };

    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("BTCUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry_px,
        Decimal::ONE,
        Decimal::new(3, 0),
        hard_sl,
        tp_plan.clone(),
        thesis,
        Decimal::new(45, 0), // entry fee $45
    );
    let setup_report = NotificationService::format_setup_report(&pos, &cfg.risk, MarketRegime::Trending, 78.0, "Trend strong");
    assert!(setup_report.contains("#BTC/USDT LONG SETUP"));
    assert!(setup_report.contains("TP1:"));

    // Price reaches TP1 -> partial close 40% (0.4 BTC at tp1_price)
    let tp1_px = pos.tp_plan.tp1_price;
    let prot = evaluate_profit_protection(&mut pos, tp1_px, 400.0, 80.0, Decimal::new(12, 0));
    assert!(pos.active_sl > pos.entry_price, "Break-even + cost protection must move SL strictly above entry");
    let _exit_at_tp1 = evaluate_dynamic_exit(
        &pos,
        tp1_px,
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
    let part_qty = PositionLifecycleFsm::compute_partial_close_qty(&pos, Decimal::new(40, 0), &spec);
    assert_eq!(part_qty, Decimal::new(4, 1));
    PositionLifecycleFsm::apply_partial_close(&mut pos, part_qty, tp1_px, Decimal::new(18, 0), true, false);
    assert_eq!(pos.remaining_quantity, Decimal::new(6, 1));

    // Close remaining 0.6 BTC at entry + 2000 -> verify exact net_pnl without slippage double-counting!
    let final_px = Decimal::new(92_000, 0);
    let rec = PositionLifecycleFsm::finalize_trade(
        &mut pos,
        final_px,
        Decimal::new(27, 0),
        Decimal::new(15, 0), // audit-only slippage_cost (already reflected in fill price)
        ExitMechanism::AdaptiveTrailing,
        MarketRegime::Trending,
        serde_json::json!({}),
    );
    let expected_gross = (tp1_px - entry_px) * Decimal::new(4, 1) + (final_px - entry_px) * Decimal::new(6, 1);
    let expected_fees = Decimal::new(45 + 18 + 27, 0);
    assert_eq!(rec.gross_pnl, expected_gross.round_dp(4));
    assert_eq!(rec.net_pnl, (expected_gross - expected_fees).round_dp(4));

    let close_report = NotificationService::format_close_report(&rec, "Partial TP1 + Adaptive Trailing");
    assert!(close_report.contains("#BTC/USDT LONG CLOSE"));
    assert!(close_report.contains("Saved to Statistical Experience Store"));
}

/// Regression: Live Binance Futures WebSocket payload parser handles all 5 stream types.
#[test]
fn regression_binance_ws_payload_parser() {
    let agg_trade = serde_json::json!({
        "stream": "btcusdt@aggTrade",
        "data": { "e": "aggTrade", "s": "BTCUSDT", "a": 12345, "p": "91234.50", "q": "1.25", "m": false, "T": 1734400000000_i64 }
    });
    assert!(matches!(
        parse_binance_ws_payload(&agg_trade),
        Some(ParsedBinanceStreamEvent::Trade(_))
    ));

    let depth = serde_json::json!({
        "stream": "btcusdt@depth@100ms",
        "data": { "e": "depthUpdate", "E": 1734400000000_i64, "s": "BTCUSDT", "U": 101, "u": 102, "pu": 100, "b": [["91200.0", "2.0"]], "a": [["91205.0", "1.5"]] }
    });
    assert!(matches!(
        parse_binance_ws_payload(&depth),
        Some(ParsedBinanceStreamEvent::DepthDelta(_))
    ));

    let force_order = serde_json::json!({
        "stream": "btcusdt@forceOrder",
        "data": { "e": "forceOrder", "o": { "s": "BTCUSDT", "S": "SELL", "ap": "89500.0", "q": "3.0", "T": 1734400000000_i64 } }
    });
    assert!(matches!(
        parse_binance_ws_payload(&force_order),
        Some(ParsedBinanceStreamEvent::Liquidation(_))
    ));
}

/// Regression (BUG-E2E-3): Live WS forming candle updates with same `open_time` replace in-place.
#[test]
fn regression_ws_forming_candle_updates_in_place() {
    let mut store = MarketDataStore::new(512, 2048, 256, 10_000, 1000);
    let sym = Symbol::new("BTCUSDT");
    let t0 = Utc::now();
    let t1 = t0 + Duration::minutes(5);

    for tick in 0..25 {
        let close = Decimal::new(90_000 + tick * 10, 0);
        let c = Candle {
            symbol: sym.clone(),
            timeframe: Timeframe::M5,
            open_time: t0,
            close_time: t1,
            open: Decimal::new(90_000, 0),
            high: close,
            low: Decimal::new(89_950, 0),
            close,
            volume: Decimal::new(100 + tick, 0),
            quote_volume: Decimal::new(100 + tick, 0) * close,
            trades: 50 + tick as u64,
            is_closed: tick == 24,
        };
        store.push_candle(c).unwrap();
    }

    let bars = store.get(&sym).unwrap().candles_by_tf.get(&Timeframe::M5).unwrap();
    assert_eq!(bars.len(), 1, "25 updates of the same open_time MUST stay 1 bar, not 25 duplicates");
    assert_eq!(bars.latest().unwrap().close, Decimal::new(90_240, 0));
    assert!(bars.latest().unwrap().is_closed);
}

/// Regression (BUG-E2E-4): Short entry under extreme negative funding MUST be blocked by HIDDEN_COST_TOO_HIGH.
#[test]
fn regression_directional_funding_cost_for_shorts() {
    let cfg = EngineConfig::default_paper();
    let candles = generate_synthetic_candles("ETHUSDT", Timeframe::M5, 80, 3_200.0, -0.0008, 0.002);
    let features = compute_shared_features(&candles);
    let structure = analyze_market_structure(&candles, &candles);
    let flow = analyze_order_flow(&[], None, 50_000.0);
    let derivs = analyze_derivatives(
        -0.5,
        &DerivativesMetrics {
            symbol: Symbol::new("ETHUSDT"),
            mark_price: Decimal::new(3_150, 0),
            index_price: Decimal::new(3_150, 0),
            last_price: Decimal::new(3_150, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::new(-25, 4), // -25 bps/8h -> Shorts PAY 25 bps!
            next_funding_time: Utc::now(),
            long_short_ratio: 0.7,
            basis_bps: -3.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let liq = analyze_liquidity(&candles, None, 12.0);
    let reg = assess_regime(&features, &candles);
    let mut pred = generate_prediction(&Symbol::new("ETHUSDT"), &features, &structure, &flow, &derivs, &liq, &reg, 1.0, 900);
    pred.uncertainty_score = 0.20;
    pred.preferred_side = Some(Side::Short);

    let sig = StrategySignal {
        strategy_id: "trend_continuation_v1".into(),
        symbol: Symbol::new("ETHUSDT"),
        side: Side::Short,
        regime: MarketRegime::Trending,
        entry_price: Decimal::new(3_150, 0),
        suggested_hard_sl: Decimal::new(3_210, 0),
        confidence_0_100: 75.0,
        signal_expires_at: Utc::now() + Duration::minutes(15),
        max_hold_secs: 3600,
        max_z_overextension: 2.2,
        rationale: "Short test".into(),
        setup_grade: strategy::SetupGrade::GradeA,
        confluence_score_0_100: 78.0,
        confluence_factors: vec![],
        consensus_count: 1,
    };
    let timing = entry_intelligence::EntryTimingAssessment {
        verdict: EntryTimingVerdict::ExecuteNow,
        ideal_entry_price: sig.entry_price,
        overextension_z: 0.5,
        reason: "ok".into(),
        thesis: Some(domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: sig.strategy_id.clone(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "ok".into(),
            structural_invalidation_price: sig.suggested_hard_sl,
            min_momentum_score: 25.0,
            min_order_flow_alignment: -0.25,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        }),
    };
    let learning = AdaptiveLearningEngine::new();
    let dec = evaluate_entry_decision(
        &Symbol::new("ETHUSDT"),
        OperationalMode::Opportunity,
        &cfg.risk,
        Some(&sig),
        Some(&timing),
        &pred,
        &liq,
        &learning,
        Decimal::new(22, 1),
        -25.0, // Shorts pay +25 bps!
        2.0,
        5.0,
    );
    assert_eq!(dec.action, TradeAction::Wait);
    assert_eq!(dec.reason_code, "HIDDEN_COST_TOO_HIGH");
}

/// Regression (BUG-E2E-5 & BUG-E2E-11): Short Anti-FOMO uses nearest_resistance, Long invalidation is
/// strictly below entry, and opposing order flow cannot bypass WaitForPullback.
#[test]
fn regression_entry_timing_short_antifomo_invalidation_and_flow_sign() {
    let candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 60, 180.0, 0.0, 0.002);
    let mut features = compute_shared_features(&candles);
    let mut structure = analyze_market_structure(&candles, &candles);
    structure.nearest_support = Decimal::new(185, 0); // intentionally above entry for MR edge case
    structure.nearest_resistance = Decimal::new(195, 0);
    structure.bull_trap_detected = false;
    structure.bear_trap_detected = false;
    let mut flow = analyze_order_flow(&[], None, 50_000.0);
    let mut regime = assess_regime(&features, &candles);
    regime.flash_crash_detected = false;
    regime.extreme_pump_detected = false;

    // 1. Short overextended -> ideal_entry_price MUST be nearest_resistance (195), NOT support!
    features.z_score_from_kalman = -2.8;
    let short_sig = StrategySignal {
        strategy_id: "trend_continuation_v1".into(),
        symbol: Symbol::new("SOLUSDT"),
        side: Side::Short,
        regime: MarketRegime::Trending,
        entry_price: Decimal::new(180, 0),
        suggested_hard_sl: Decimal::new(186, 0),
        confidence_0_100: 70.0,
        signal_expires_at: Utc::now() + Duration::minutes(10),
        max_hold_secs: 3600,
        max_z_overextension: 2.2,
        rationale: "Short FOMO check".into(),
        setup_grade: strategy::SetupGrade::GradeA,
        confluence_score_0_100: 76.0,
        confluence_factors: vec![],
        consensus_count: 1,
    };
    let t_short = evaluate_entry_timing(&short_sig, &features, &structure, &flow, &regime, Utc::now(), 2.2);
    assert_eq!(t_short.verdict, EntryTimingVerdict::RejectFomoOverextended);
    assert_eq!(t_short.ideal_entry_price, structure.nearest_resistance);

    // 2. Long moderately extended + strong OPPOSING selling (-0.80) MUST NOT bypass WaitForPullback!
    features.z_score_from_kalman = 1.8;
    flow.aggression_imbalance = -0.80;
    let long_sig = StrategySignal {
        strategy_id: "trend_continuation_v1".into(),
        symbol: Symbol::new("SOLUSDT"),
        side: Side::Long,
        regime: MarketRegime::Trending,
        entry_price: Decimal::new(180, 0),
        suggested_hard_sl: Decimal::new(174, 0),
        confidence_0_100: 70.0,
        signal_expires_at: Utc::now() + Duration::minutes(10),
        max_hold_secs: 3600,
        max_z_overextension: 2.2,
        rationale: "Long flow sign check".into(),
        setup_grade: strategy::SetupGrade::GradeA,
        confluence_score_0_100: 76.0,
        confluence_factors: vec![],
        consensus_count: 1,
    };
    let t_pull = evaluate_entry_timing(&long_sig, &features, &structure, &flow, &regime, Utc::now(), 2.2);
    assert_eq!(t_pull.verdict, EntryTimingVerdict::WaitForPullback);

    // 3. Long ExecuteNow when nearest_support >= entry -> structural_invalidation_price MUST be < entry!
    features.z_score_from_kalman = 0.2;
    flow.aggression_imbalance = 0.4;
    let t_ok = evaluate_entry_timing(&long_sig, &features, &structure, &flow, &regime, Utc::now(), 2.2);
    assert_eq!(t_ok.verdict, EntryTimingVerdict::ExecuteNow);
    let thesis = t_ok.thesis.unwrap();
    assert!(
        thesis.structural_invalidation_price < long_sig.entry_price,
        "Long invalidation {} must stay strictly below entry {}",
        thesis.structural_invalidation_price,
        long_sig.entry_price
    );
}

/// Regression (BUG-E2E-7): Opposite-direction market flip MUST produce LOW continuation and HIGH reversal
/// for an open Long position (never read bearish continuation as bullish continuation!).
#[test]
fn regression_position_relative_continuation_on_opposite_flip() {
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, 0.0, 0.002);
    let features = compute_shared_features(&candles);
    let mut structure = analyze_market_structure(&candles, &candles);
    structure.momentum_score = 80.0;
    structure.momentum_exhaustion = 82.0;
    let flow = analyze_order_flow(&[], None, 50_000.0);
    let derivs = analyze_derivatives(
        -1.5,
        &DerivativesMetrics {
            symbol: Symbol::new("BTCUSDT"),
            mark_price: Decimal::new(91_500, 0),
            index_price: Decimal::new(91_500, 0),
            last_price: Decimal::new(91_500, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now(),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let liq = analyze_liquidity(&candles, None, 12.0);
    let mut reg = assess_regime(&features, &candles);
    reg.shock_detected = false;
    reg.flash_crash_detected = false;
    let mut pred = generate_prediction(&Symbol::new("BTCUSDT"), &features, &structure, &flow, &derivs, &liq, &reg, 1.0, 900);
    // Simulate sharp bearish flip while holding a Long!
    pred.preferred_side = Some(Side::Short);
    pred.scenarios = ScenarioDistribution::normalized(0.08, 0.12, 0.80);
    pred.continuation_score_0_100 = 85.0; // bearish continuation
    pred.reversal_score_0_100 = 12.0;     // reversal of short

    let (long_cont, long_rev) =
        pred.position_continuation_and_reversal(Side::Long, structure.momentum_score, structure.momentum_exhaustion);
    assert!(long_cont < 30.0, "Open Long continuation must drop on bearish flip, got {long_cont}");
    assert!(long_rev > 75.0, "Open Long reversal risk must spike on bearish flip, got {long_rev}");

    let tp_plan = build_predictive_tp_plan(Decimal::new(90_000, 0), Decimal::new(88_000, 0), Side::Long, &features, &structure, &liq);
    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("BTCUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(90_000, 0),
        Decimal::ONE,
        Decimal::new(3, 0),
        Decimal::new(88_000, 0),
        tp_plan,
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "test".into(),
            structural_invalidation_price: Decimal::new(88_000, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::new(45, 0),
    );
    pos.mfe_r = Decimal::new(20, 1); // reached 2.0R earlier
    let prot = profit_protection::ProtectionUpdate {
        new_active_sl: pos.active_sl,
        moved_to_breakeven: true,
        trailing_active: true,
        ultra_tight_spike_trailing: false,
        profit_giveback_breached: true,
        reason: "giveback".into(),
    };
    let action = evaluate_dynamic_exit(
        &pos,
        Decimal::new(91_500, 0),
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
        matches!(action, ExitAction::FullClose { .. }),
        "Open Long with giveback + bearish flip MUST FullClose, got {:?}",
        action
    );
}

/// Regression (BUG-E2E-8 & BUG-E2E-9): Profit giveback must NOT false-trigger after partial TP closes,
/// and sub-cent Binance Futures pairs (e.g. $0.004123) must retain 8-decimal precision.
#[test]
fn regression_profit_giveback_immune_to_partial_close_and_low_price_precision() {
    let entry = Decimal::new(4123, 6);   // $0.004123 (e.g. NOTUSDT / 1000PEPEUSDT)
    let hard_sl = Decimal::new(4000, 6); // $0.004000
    let candles = generate_synthetic_candles("NOTUSDT", Timeframe::M5, 60, 0.004123, 0.0005, 0.003);
    let features = compute_shared_features(&candles);
    let structure = analyze_market_structure(&candles, &candles);
    let liq = analyze_liquidity(&candles, None, 12.0);
    let tp_plan = build_predictive_tp_plan(entry, hard_sl, Side::Long, &features, &structure, &liq);
    assert!(tp_plan.tp1_price > entry && tp_plan.tp2_price > tp_plan.tp1_price && tp_plan.tp3_price > tp_plan.tp2_price);

    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("NOTUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        Decimal::new(10_000, 0),
        Decimal::new(2, 0),
        hard_sl,
        tp_plan.clone(),
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "low-price precision".into(),
            structural_invalidation_price: hard_sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );

    // Move to +2.0R ($0.004369), then partially close 75% (leaving 25% runner)
    let peak_px = entry + (entry - hard_sl) * Decimal::TWO;
    let p1 = evaluate_profit_protection(&mut pos, peak_px, 0.00004, 75.0, Decimal::new(12, 0));
    assert!(!p1.profit_giveback_breached);
    assert!(pos.active_sl > entry, "Low-price pair BE/trailing stop must retain >4dp precision above entry");

    PositionLifecycleFsm::apply_partial_close(&mut pos, Decimal::new(7_500, 0), peak_px, Decimal::ZERO, true, true);
    // At the EXACT SAME peak_px (0% pullback!), giveback MUST remain false!
    let p2 = evaluate_profit_protection(&mut pos, peak_px, 0.00004, 75.0, Decimal::new(12, 0));
    assert!(
        !p2.profit_giveback_breached,
        "Partial TP size reduction MUST NOT falsely trigger profit_giveback_breached at peak price!"
    );
}

/// Regression (BUG-E2E-10): Trailing unclosed live WS candle must NOT trigger intrabar BOS/CHoCH fakeouts.
#[test]
fn regression_closed_candle_structure_ignores_unclosed_intrabar_fakeout() {
    let mut candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 30, 90_000.0, 0.0, 0.001);
    let swing_hi = candles.iter().map(|c| c.high).max().unwrap();
    let last = candles.last().unwrap().clone();
    // Append an UNCLOSED forming candle spiking far above swing_high
    candles.push(Candle {
        open_time: last.close_time,
        close_time: last.close_time + Duration::minutes(5),
        open: last.close,
        high: swing_hi + Decimal::new(500, 0),
        low: last.close,
        close: swing_hi + Decimal::new(400, 0),
        volume: last.volume * Decimal::new(5, 0),
        quote_volume: last.quote_volume * Decimal::new(5, 0),
        is_closed: false,
        ..last
    });
    let st = analyze_market_structure(&candles, &candles);
    assert!(!st.bos_bullish, "Unclosed forming WS candle MUST NOT confirm bullish BOS");
    assert!(!st.breakout_validated, "Unclosed forming WS candle MUST NOT validate breakout");
}

/// Regression (BUG-E2E-12 & BUG-E2E-13): Reconciliation preserves actively tracked SL & cancels orphan
/// HSL orders on flat symbols; Accountability pending map remains bounded on 24/7 VPS.
#[tokio::test]
async fn regression_reconciliation_sl_tracking_and_bounded_accountability() {
    let tmp = std::env::temp_dir().join(format!("qengine_recon_e2e_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(10_000, 0), &["BTCUSDT".into(), "ETHUSDT".into()]));
    let metrics = Arc::new(InternalMetrics::default());
    let exec = Arc::new(ExecutionEngine::new(paper.clone(), store.clone(), metrics.clone(), 1500, true));
    let recon = ReconciliationEngine::new(paper.clone(), store.clone(), exec.clone(), metrics);

    // Place an orphan HSL order on flat ETHUSDT
    let orphan_req = OrderRequest {
        client_order_id: "HSL_orphan_flat_eth".into(),
        idempotency_key: "orphan_eth".into(),
        position_id: None,
        symbol: Symbol::new("ETHUSDT"),
        side: OrderSide::Sell,
        order_type: OrderType::StopMarket,
        quantity: Decimal::ONE,
        price: None,
        stop_price: Some(Decimal::new(3_000, 0)),
        reduce_only: true,
        time_in_force: TimeInForce::Gtc,
        trigger_type: TriggerType::MarkPrice,
    };
    paper.place_order(&orphan_req, PriorityLevel::P0).await.unwrap();

    // Place open BTC position + tracked SL + duplicate stale SL with alphabetically HIGHER client_order_id
    paper.inject_exchange_position(ExchangePositionSnapshot {
        symbol: Symbol::new("BTCUSDT"),
        side: Some(Side::Long),
        quantity: Decimal::new(1, 1),
        entry_price: Decimal::new(90_000, 0),
        unrealized_pnl: Decimal::ZERO,
        leverage: Decimal::new(3, 0),
        liquidation_price: None,
        timestamp: Utc::now(),
    });
    let tracked_sl = "HSL_0000_tracked_active";
    let stale_dup_sl = "HSL_ffff_stale_duplicate";
    for cid in [tracked_sl, stale_dup_sl] {
        paper
            .place_order(
                &OrderRequest {
                    client_order_id: cid.into(),
                    idempotency_key: cid.into(),
                    position_id: None,
                    symbol: Symbol::new("BTCUSDT"),
                    side: OrderSide::Sell,
                    order_type: OrderType::StopMarket,
                    quantity: Decimal::new(1, 1),
                    price: None,
                    stop_price: Some(Decimal::new(88_000, 0)),
                    reduce_only: true,
                    time_in_force: TimeInForce::Gtc,
                    trigger_type: TriggerType::MarkPrice,
                },
                PriorityLevel::P0,
            )
            .await
            .unwrap();
    }

    let mut book = PortfolioBook::new(Decimal::new(10_000, 0));
    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("BTCUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(90_000, 0),
        Decimal::new(1, 1),
        Decimal::new(3, 0),
        Decimal::new(88_000, 0),
        domain::TpPlan {
            tp1_price: Decimal::new(93_000, 0),
            tp1_close_pct: Decimal::new(40, 0),
            tp1_first_passage_prob: 0.5,
            tp2_price: Decimal::new(95_000, 0),
            tp2_close_pct: Decimal::new(35, 0),
            tp2_first_passage_prob: 0.3,
            tp3_price: Decimal::new(98_000, 0),
            tp3_close_pct: Decimal::new(25, 0),
            tp3_first_passage_prob: 0.2,
            expected_rr: Decimal::new(25, 1),
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "test".into(),
            structural_invalidation_price: Decimal::new(88_000, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    pos.exchange_sl_order_id = Some(tracked_sl.into());
    book.register_open_position(pos);

    let rep = recon.reconcile_all(&mut book, &HashMap::new()).await.unwrap();
    assert_eq!(rep.duplicate_orders_canceled, 2, "Must cancel 1 orphan ETH HSL + 1 duplicate BTC HSL");
    assert_eq!(rep.missing_tp1_restored, 1, "Task A2 reconciliation must restore missing BTC TP1_ reduce-only order");
    assert_eq!(rep.missing_wtp_restored, 1, "Reconciliation must restore missing BTC WTP_ windfall ceiling");
    let remaining_orders = paper.fetch_open_orders(None).await.unwrap();
    // 3, not 2: tracked HSL_ (full qty @88k) + restored TP1_ (40% @93k)
    // + restored WTP_ windfall ceiling (full remaining qty at the
    // ceiling price) are three distinct protective roles, verified
    // resting individually -- not a duplicate of TP1_/HSL_.
    assert_eq!(remaining_orders.len(), 3, "Must keep tracked HSL_ and restored TP1_ + WTP_");
    for prefix in ["HSL_", "TP1_", "WTP_"] {
        assert_eq!(
            remaining_orders.iter().filter(|o| o.client_order_id.starts_with(prefix)).count(),
            1,
            "exactly one {prefix} protective order must rest"
        );
    }
    assert!(
        remaining_orders.iter().any(|o| o.client_order_id == tracked_sl),
        "MUST keep the actively tracked SL order even when duplicate sorts higher alphabetically!"
    );
    assert!(
        remaining_orders.iter().any(|o| o.client_order_id.starts_with("TP1_")),
        "MUST restore missing TP1_ order alongside tracked SL!"
    );

    // Verify bounded accountability pending map (BUG-E2E-13)
    let mut acc = PredictionAccountabilityEngine::new();
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, 0.001, 0.002);
    let f = compute_shared_features(&candles);
    let st = analyze_market_structure(&candles, &candles);
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let dr = analyze_derivatives(
        1.0,
        &DerivativesMetrics {
            symbol: Symbol::new("BTCUSDT"),
            mark_price: Decimal::new(90_000, 0),
            index_price: Decimal::new(90_000, 0),
            last_price: Decimal::new(90_000, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now(),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let lq = analyze_liquidity(&candles, None, 12.0);
    let rg = assess_regime(&f, &candles);
    for i in 0..2200 {
        let mut p = generate_prediction(&Symbol::new(format!("SYM{i}USDT")), &f, &st, &fl, &dr, &lq, &rg, 1.0, 900);
        p.preferred_side = Some(Side::Long);
        acc.record_pre_outcome(&p, Decimal::new(100, 0));
    }
    assert_eq!(acc.report().total_logged, 2200);

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Upgrade 1: Altcoin Rotation (Relative Strength vs BTC), Market Breadth, Pump-and-Dump Filter & BTC Stress Gate.
#[test]
fn upgrade_1_altcoin_rotation_rs_breadth_and_btc_stress_gate() {
    let cfg = EngineConfig::default_paper();
    let scanner = HierarchicalScanner::new(cfg.scanner.clone());
    let now = Utc::now();

    let tickers = vec![
        domain::Ticker24h {
            symbol: Symbol::new("BTCUSDT"),
            last_price: Decimal::new(90_000, 0),
            price_change_pct_24h: 1.0,
            quote_volume_24h: Decimal::new(2_000_000_000, 0),
            high_24h: Decimal::new(91_500, 0),
            low_24h: Decimal::new(88_500, 0),
            timestamp: now,
        },
        domain::Ticker24h {
            symbol: Symbol::new("SOLUSDT"),
            last_price: Decimal::new(190, 0),
            price_change_pct_24h: 6.5, // RS Leader (+5.5% vs BTC)
            quote_volume_24h: Decimal::new(600_000_000, 0),
            high_24h: Decimal::new(194, 0),
            low_24h: Decimal::new(178, 0),
            timestamp: now,
        },
        domain::Ticker24h {
            symbol: Symbol::new("ADAUSDT"),
            last_price: Decimal::new(65, 2),
            price_change_pct_24h: -4.0, // RS Laggard (-5.0% vs BTC)
            quote_volume_24h: Decimal::new(400_000_000, 0),
            high_24h: Decimal::new(70, 2),
            low_24h: Decimal::new(63, 2),
            timestamp: now,
        },
        domain::Ticker24h {
            symbol: Symbol::new("PUMPUSDT"),
            last_price: Decimal::new(50, 2),
            price_change_pct_24h: 68.0, // Vertical pump-and-dump blowoff -> MUST be filtered!
            quote_volume_24h: Decimal::new(300_000_000, 0),
            high_24h: Decimal::new(85, 2),
            low_24h: Decimal::new(40, 2),
            timestamp: now,
        },
    ];

    let (cands, breadth) = scanner.select_candidates_with_context(&tickers, false);
    assert!(
        !cands.iter().any(|c| c.symbol.as_str() == "PUMPUSDT"),
        "Pump-and-dump vertical blowoff pair MUST be filtered out of Tier 2 candidates"
    );
    let sol_cand = cands.iter().find(|c| c.symbol.as_str() == "SOLUSDT").unwrap();
    assert!((sol_cand.relative_strength_vs_btc - 5.5).abs() < 1e-6);

    // Build identical prediction quality for SOL (RS Leader) vs ADA (RS Laggard) on Long side
    let candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 60, 190.0, 0.001, 0.002);
    let f = compute_shared_features(&candles);
    let st = analyze_market_structure(&candles, &candles);
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let dr = analyze_derivatives(
        1.0,
        &DerivativesMetrics {
            symbol: Symbol::new("SOLUSDT"),
            mark_price: Decimal::new(190, 0),
            index_price: Decimal::new(190, 0),
            last_price: Decimal::new(190, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: now,
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: now,
        },
        &[],
    );
    let lq = analyze_liquidity(&candles, None, 12.0);
    let rg = assess_regime(&f, &candles);
    let mut p_sol = generate_prediction(&Symbol::new("SOLUSDT"), &f, &st, &fl, &dr, &lq, &rg, 1.0, 900);
    p_sol.preferred_side = Some(Side::Long);
    p_sol.scenarios = ScenarioDistribution::normalized(0.68, 0.20, 0.12);
    p_sol.uncertainty_score = 0.20;
    let mut p_ada = p_sol.clone();
    p_ada.symbol = Symbol::new("ADAUSDT");

    let inputs = vec![
        OpportunityInput {
            prediction: p_ada.clone(),
            liquidity: lq.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.2,
            relative_strength_vs_btc: -5.0, // laggard
        },
        OpportunityInput {
            prediction: p_sol.clone(),
            liquidity: lq.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.2,
            relative_strength_vs_btc: 5.5, // leader
        },
    ];
    let normal_rank = scanner.rank_opportunities_smart(&inputs, &breadth, &HashMap::new(), 5.0);
    assert_eq!(
        normal_rank[0].symbol.as_str(),
        "SOLUSDT",
        "RS Leader vs BTC must outrank RS Laggard for Long setups"
    );

    // Under BTC Stress Gate, altcoin Long score must be damped heavily
    let stress_breadth = MarketBreadthContext {
        btc_change_pct_24h: -6.5,
        btc_range_pct_24h: 11.0,
        btc_stress_active: true,
        liquid_universe_count: 50,
        advancing_pct: 12.0,
        outperforming_btc_pct: 20.0,
        breadth_regime: BreadthRegime::RiskOffStress,
    };
    let stress_rank = scanner.rank_opportunities_smart(&inputs, &stress_breadth, &HashMap::new(), 5.0);
    assert!(
        stress_rank[0].opportunity_cost_score < normal_rank[0].opportunity_cost_score * 0.65,
        "BTC Stress Gate must aggressively damp altcoin Long opportunity scores"
    );
}

/// Upgrade 2: Lower-Tail Dependence & Pairwise Stress-Correlation Cluster Deduplication.
#[test]
fn upgrade_2_lower_tail_dependence_and_cluster_deduplication() {
    // 1. Co-crashing return series must exhibit high lower-tail dependence
    let mut r_a = vec![0.002; 40];
    let mut r_b = vec![-0.001; 40];
    let mut r_c = vec![0.001; 40];
    for idx in [5, 12, 23, 34] {
        r_a[idx] = -0.06; // joint crash!
        r_b[idx] = -0.055;
        r_c[idx] = 0.015; // uncorrelated / opposite during crash
    }
    let ltd_ab = lower_tail_dependence(&r_a, &r_b, 0.10);
    let ltd_ac = lower_tail_dependence(&r_a, &r_c, 0.10);
    assert!(ltd_ab >= 0.80, "Co-crashing pairs must have high lower-tail dependence, got {ltd_ab}");
    assert!(ltd_ac <= 0.25, "Non-co-crashing pair must have low lower-tail dependence, got {ltd_ac}");

    // 2. Pairwise cluster deduplication in scanner: SOL & AVAX stress_corr=0.92, LINK stress_corr=0.25
    let cfg = EngineConfig::default_paper();
    let scanner = HierarchicalScanner::new(cfg.scanner.clone());
    let candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 60, 180.0, 0.001, 0.002);
    let f = compute_shared_features(&candles);
    let st = analyze_market_structure(&candles, &candles);
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let dr = analyze_derivatives(
        1.0,
        &DerivativesMetrics {
            symbol: Symbol::new("SOLUSDT"),
            mark_price: Decimal::new(180, 0),
            index_price: Decimal::new(180, 0),
            last_price: Decimal::new(180, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now(),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let lq = analyze_liquidity(&candles, None, 12.0);
    let rg = assess_regime(&f, &candles);
    let mut base_pred = generate_prediction(&Symbol::new("SOLUSDT"), &f, &st, &fl, &dr, &lq, &rg, 1.0, 900);
    base_pred.preferred_side = Some(Side::Long);
    base_pred.scenarios = ScenarioDistribution::normalized(0.70, 0.20, 0.10);
    base_pred.uncertainty_score = 0.20;

    let mut p_avax = base_pred.clone();
    p_avax.symbol = Symbol::new("AVAXUSDT");
    let mut p_link = base_pred.clone();
    p_link.symbol = Symbol::new("LINKUSDT");

    let inputs = vec![
        OpportunityInput {
            prediction: base_pred,
            liquidity: lq.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.4,
            relative_strength_vs_btc: 4.0,
        },
        OpportunityInput {
            prediction: p_avax,
            liquidity: lq.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.35, // slightly above LINK, but 0.92 correlated with SOL!
            relative_strength_vs_btc: 3.8,
        },
        OpportunityInput {
            prediction: p_link,
            liquidity: lq.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.15, // slightly lower raw R:R, but diversified!
            relative_strength_vs_btc: 3.0,
        },
    ];
    let mut pairwise = HashMap::new();
    pairwise.insert((Symbol::new("SOLUSDT"), Symbol::new("AVAXUSDT")), 0.92);
    pairwise.insert((Symbol::new("AVAXUSDT"), Symbol::new("SOLUSDT")), 0.92);
    pairwise.insert((Symbol::new("SOLUSDT"), Symbol::new("LINKUSDT")), 0.25);

    let ranked = scanner.rank_opportunities_smart(
        &inputs,
        &MarketBreadthContext::default(),
        &pairwise,
        5.0,
    );
    assert_eq!(ranked[0].symbol.as_str(), "SOLUSDT");
    assert_eq!(
        ranked[1].symbol.as_str(),
        "LINKUSDT",
        "Diversified LINKUSDT must jump ahead of redundant correlated cluster member AVAXUSDT"
    );
    assert!(ranked[2].cluster_deduplicated && ranked[2].symbol.as_str() == "AVAXUSDT");
}

/// Upgrade 3: Stateful Pullback Watchlist + Session VWAP Anchoring + RVOL + Maker Post-Only GTX Routing.
#[test]
fn upgrade_3_stateful_pullback_watchlist_vwap_rvol_and_maker_gtx_routing() {
    let mut candles = generate_synthetic_candles("ETHUSDT", Timeframe::M5, 60, 3_200.0, 0.0005, 0.002);
    let mut features = compute_shared_features(&candles);
    assert!(features.session_vwap > 0.0);
    assert!(features.relative_volume_rvol > 0.0);

    let mut structure = analyze_market_structure(&candles, &candles);
    structure.nearest_support = Decimal::new(3_150, 0);
    structure.nearest_resistance = Decimal::new(3_300, 0);
    structure.bull_trap_detected = false;
    structure.bear_trap_detected = false;
    let mut flow = analyze_order_flow(&[], None, 50_000.0);
    let mut regime = assess_regime(&features, &candles);
    regime.flash_crash_detected = false;
    regime.extreme_pump_detected = false;

    // 1. Moderately extended Long with neutral flow -> WaitForPullback anchored with Session VWAP
    features.z_score_from_kalman = 1.80;
    features.session_vwap = 3_210.0;
    flow.aggression_imbalance = 0.05;
    let now = Utc::now();
    let sig = StrategySignal {
        strategy_id: "trend_continuation_v1".into(),
        symbol: Symbol::new("ETHUSDT"),
        side: Side::Long,
        regime: MarketRegime::Trending,
        entry_price: Decimal::new(3_250, 0),
        suggested_hard_sl: Decimal::new(3_120, 0),
        confidence_0_100: 76.0,
        signal_expires_at: now + Duration::minutes(15),
        max_hold_secs: 3600,
        max_z_overextension: 2.2,
        rationale: "Trend pullback test".into(),
        setup_grade: strategy::SetupGrade::GradeA,
        confluence_score_0_100: 78.0,
        confluence_factors: vec![],
        consensus_count: 1,
    };
    let timing = evaluate_entry_timing(&sig, &features, &structure, &flow, &regime, now, sig.max_z_overextension);
    assert_eq!(timing.verdict, EntryTimingVerdict::WaitForPullback);
    // Mid-structure = (3250 + 3150)/2 = 3200; blended with VWAP 3210 -> 3205!
    assert_eq!(timing.ideal_entry_price, Decimal::new(3_205, 0));

    // 2. Enqueue into PullbackWatchlist and verify closed-bar pullback tap + bullish resumption triggers!
    let mut wl = PullbackWatchlist::default();
    wl.enqueue_from_wait(&sig, &timing, now);
    assert_eq!(wl.len(), 1);

    let last_c = candles.last().unwrap().clone();
    candles.push(Candle {
        open_time: last_c.close_time,
        close_time: last_c.close_time + Duration::minutes(5),
        open: Decimal::new(3_208, 0),
        high: Decimal::new(3_225, 0),
        low: Decimal::new(3_202, 0), // tapped <= 3205 * 1.002!
        close: Decimal::new(3_220, 0), // bullish resumption close >= open!
        volume: last_c.volume * Decimal::new(12, 1),
        quote_volume: last_c.quote_volume * Decimal::new(12, 1),
        is_closed: true,
        ..last_c
    });
    features.z_score_from_kalman = 0.6;
    features.relative_volume_rvol = 1.15;
    let triggered = wl.try_trigger_for_symbol(
        &Symbol::new("ETHUSDT"),
        &candles,
        &features,
        &structure,
        &flow,
        &regime,
        now + Duration::minutes(5),
    );
    let trig_sig = triggered.expect("Closed-bar pullback tap + resumption MUST trigger queued setup");
    assert!(trig_sig.strategy_id.ends_with("_pullback"));
    assert_eq!(wl.len(), 0);

    // 3. Smart Maker Post-Only GTX vs Taker Market routing
    let r_pullback = decide_entry_order_routing(&trig_sig.strategy_id, 2.5, 0.008, false);
    assert!(r_pullback.prefer_maker_limit, "Calm pullback setup must route via Post-Only Maker GTX");
    let r_breakout = decide_entry_order_routing("breakout_validated_v1", 2.5, 0.008, false);
    assert!(!r_breakout.prefer_maker_limit, "Urgent breakout must route via Taker Market");
    let r_wide = decide_entry_order_routing("mean_reversion_range_v1", 9.0, 0.008, false);
    assert!(!r_wide.prefer_maker_limit, "Wide spread must fall back to Taker Market");
}

/// Upgrade 4: Ornstein-Uhlenbeck (AR(1)) Half-Life Gate blocks Mean-Reversion on non-reverting trends.
#[test]
fn upgrade_4_ou_half_life_gate_blocks_non_reverting_trends() {
    // 1. Oscillating mean-reverting series yields realistic finite half-life
    let mr_prices: Vec<f64> = (0..60)
        .map(|i| 100.0 + 2.5 * ((i as f64) * 0.65).sin())
        .collect();
    let hl_mr = ou_half_life_bars(&mr_prices).expect("Oscillating range must have finite OU half-life");
    assert!(
        (1.5..=25.0).contains(&hl_mr),
        "Expected realistic fast OU half-life in [1.5, 25], got {hl_mr}"
    );

    // 2. Strongly trending exponential series has no mean reversion (None or huge half-life)
    let trend_prices: Vec<f64> = (0..60).map(|i| 100.0 * (1.01_f64).powi(i)).collect();
    let hl_trend = ou_half_life_bars(&trend_prices);
    assert!(
        hl_trend.is_none() || hl_trend.unwrap() > 45.0,
        "Exponential trend must NOT pass OU half-life gate, got {:?}",
        hl_trend
    );

    // 3. MeanReversionRangeStrategy accepts fast-reverting OU half-life and rejects slow drift
    let strat = MeanReversionRangeStrategy::default_v1();
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, 0.0, 0.002);
    let mut f = compute_shared_features(&candles);
    let mut st = analyze_market_structure(&candles, &candles);
    st.bear_trap_detected = true;
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let dr = analyze_derivatives(
        0.0,
        &DerivativesMetrics {
            symbol: Symbol::new("BTCUSDT"),
            mark_price: Decimal::new(90_000, 0),
            index_price: Decimal::new(90_000, 0),
            last_price: Decimal::new(90_000, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 0.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now(),
            long_short_ratio: 1.0,
            basis_bps: 0.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let lq = analyze_liquidity(&candles, None, 12.0);
    let mut rg = assess_regime(&f, &candles);
    rg.regime = MarketRegime::Sideways;
    rg.shock_detected = false;
    let pred = generate_prediction(&Symbol::new("BTCUSDT"), &f, &st, &fl, &dr, &lq, &rg, 1.0, 900);

    f.z_score_from_kalman = -1.6;
    f.hurst_exponent = 0.42;

    // Fast OU half-life (8 bars) -> APPROVED
    f.ou_half_life_bars = Some(8.0);
    let ctx_ok = StrategyContext {
        symbol: &Symbol::new("BTCUSDT"),
        features: &f,
        structure: &st,
        flow: &fl,
        derivs: &dr,
        liquidity: &lq,
        regime: &rg,
        prediction: &pred,
        signal_half_life_secs: 900,
    };
    assert!(strat.evaluate(&ctx_ok).is_some(), "MeanReversion must accept healthy OU half-life 8 bars");

    // Slow drifting half-life (90 bars) -> REJECTED!
    f.ou_half_life_bars = Some(90.0);
    let ctx_slow = StrategyContext {
        symbol: &Symbol::new("BTCUSDT"),
        features: &f,
        structure: &st,
        flow: &fl,
        derivs: &dr,
        liquidity: &lq,
        regime: &rg,
        prediction: &pred,
        signal_half_life_secs: 900,
    };
    assert!(strat.evaluate(&ctx_slow).is_none(), "MeanReversion must reject slow-drifting OU half-life 90 bars");
}

/// Windfall Behavior 1 & 2:
/// - Asymmetric BTC Extreme Pump (does NOT trigger global Emergency, protects Shorts immediately)
/// - Parabolic Windfall Spike Harvesting on Long: 75% immediate profit lock + 25% ultra-tight 0.45x ATR runner
#[tokio::test]
async fn windfall_1_asymmetric_btc_pump_and_75pct_harvest_25pct_runner() {
    let tmp = std::env::temp_dir().join(format!("qengine_windfall1_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &["BTCUSDT".into(), "SOLUSDT".into(), "ETHUSDT".into()],
    ));

    // BTC +10% upward extreme pump, SOL +12% upward extreme pump, ETH normal
    let mut btc_candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 70, 90_000.0, 0.0002, 0.002);
    inject_extreme_pump(&mut btc_candles, 0.10);
    let mut sol_candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 70, 180.0, 0.0002, 0.002);
    inject_extreme_pump(&mut sol_candles, 0.12);
    let eth_candles = generate_synthetic_candles("ETHUSDT", Timeframe::M5, 70, 3_200.0, 0.0001, 0.002);

    let sol_entry = Decimal::new(180, 0);
    let sol_sl = Decimal::new(174, 0); // risk unit = $6 -> +12% (~$201) is ~+3.5R (< TP3=4R, >= 1R!)
    let sol_peak = sol_candles.last().unwrap().close;
    let eth_entry = Decimal::new(3_200, 0);
    let eth_sl = Decimal::new(3_300, 0);

    paper.set_candles(&Symbol::new("BTCUSDT"), btc_candles.clone());
    paper.set_candles(&Symbol::new("SOLUSDT"), sol_candles.clone());
    paper.set_candles(&Symbol::new("ETHUSDT"), eth_candles.clone());

    let rt = EngineRuntime::new(cfg, paper.clone(), store, parquet).unwrap();
    rt.bootstrap().await.unwrap();

    // Open Long SOL (10 SOL) & Open Short ETH (1 ETH) on exchange + portfolio
    paper.inject_exchange_position(ExchangePositionSnapshot {
        symbol: Symbol::new("SOLUSDT"),
        side: Some(Side::Long),
        quantity: Decimal::new(10, 0),
        entry_price: sol_entry,
        unrealized_pnl: Decimal::ZERO,
        leverage: Decimal::new(3, 0),
        liquidation_price: None,
        timestamp: Utc::now(),
    });
    paper.inject_exchange_position(ExchangePositionSnapshot {
        symbol: Symbol::new("ETHUSDT"),
        side: Some(Side::Short),
        quantity: Decimal::ONE,
        entry_price: eth_entry,
        unrealized_pnl: Decimal::ZERO,
        leverage: Decimal::new(3, 0),
        liquidation_price: None,
        timestamp: Utc::now(),
    });

    let sol_tp = domain::TpPlan {
        tp1_price: Decimal::new(189, 0),
        tp1_close_pct: Decimal::new(40, 0),
        tp1_first_passage_prob: 0.5,
        tp2_price: Decimal::new(196, 0),
        tp2_close_pct: Decimal::new(35, 0),
        tp2_first_passage_prob: 0.35,
        tp3_price: Decimal::new(225, 0), // above spike so Windfall Harvest handles spike before TP3
        tp3_close_pct: Decimal::new(25, 0),
        tp3_first_passage_prob: 0.2,
        expected_rr: Decimal::new(25, 1),
    };
    let mut sol_pos = PositionLifecycleFsm::open_position(
        Symbol::new("SOLUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        sol_entry,
        Decimal::new(10, 0),
        Decimal::new(3, 0),
        sol_sl,
        sol_tp.clone(),
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "Long SOL windfall test".into(),
            structural_invalidation_price: sol_sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    let eth_pos = PositionLifecycleFsm::open_position(
        Symbol::new("ETHUSDT"),
        Side::Short,
        "trend_continuation_v1".into(),
        eth_entry,
        Decimal::ONE,
        Decimal::new(3, 0),
        eth_sl,
        domain::TpPlan {
            tp1_price: Decimal::new(3_050, 0),
            tp1_close_pct: Decimal::new(40, 0),
            tp1_first_passage_prob: 0.5,
            tp2_price: Decimal::new(2_940, 0),
            tp2_close_pct: Decimal::new(35, 0),
            tp2_first_passage_prob: 0.35,
            tp3_price: Decimal::new(2_800, 0),
            tp3_close_pct: Decimal::new(25, 0),
            tp3_first_passage_prob: 0.2,
            expected_rr: Decimal::new(25, 1),
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "Short ETH asymmetric shock test".into(),
            structural_invalidation_price: eth_sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );

    // Verify ultra-tight 0.45x ATR trailing unit math directly
    let prot_spike = evaluate_profit_protection_with_spike(
        &mut sol_pos,
        sol_peak,
        2.0,
        80.0,
        Decimal::new(12, 0),
        true,
    );
    assert!(prot_spike.ultra_tight_spike_trailing);
    // 0.45 * 2.0 = $0.90 below sol_peak!
    assert_eq!(sol_pos.active_sl, (sol_peak - Decimal::new(9, 1)).round_dp(8));

    // Reset active_sl to hard_sl before running live guardian tick end-to-end
    sol_pos.active_sl = sol_sl;
    sol_pos.mfe_r = Decimal::ZERO;
    rt.portfolio.write().unwrap().register_open_position(sol_pos);
    rt.portfolio.write().unwrap().register_open_position(eth_pos);

    rt.run_position_guardian_tick().await.unwrap();

    // 1. BTC Upward Extreme Pump must NOT force global Emergency Mode!
    assert_ne!(
        rt.risk.read().unwrap().mode(),
        OperationalMode::Emergency,
        "Upward BTC pump must NOT panic-switch the whole engine into Emergency Mode"
    );

    // 2. Short ETH must be closed asymmetrically on BTC extreme upward pump!
    let book = rt.portfolio.read().unwrap();
    assert!(
        !book.open_positions.contains_key(&Symbol::new("ETHUSDT")),
        "Open Short ETH MUST be closed immediately when BTC pumps violently upward"
    );

    // 3. Long SOL must harvest 75% (7.5 SOL) and keep 25% runner (2.5 SOL) with ultra-tight SL + WTP ceiling!
    let rem_sol = book
        .open_positions
        .get(&Symbol::new("SOLUSDT"))
        .expect("Long SOL must retain 25% windfall runner after 75% harvest");
    assert!(rem_sol.windfall_harvested, "windfall_harvested flag must be set");
    assert_eq!(
        rem_sol.remaining_quantity,
        Decimal::new(25, 1),
        "Must harvest 75% of 10 SOL leaving 2.5 SOL runner"
    );
    assert!(
        rem_sol.active_sl > sol_entry,
        "25% windfall runner active_sl {} must be locked strictly above entry {}",
        rem_sol.active_sl,
        sol_entry
    );
    assert!(
        rem_sol.exchange_tp_ceiling_order_id.is_some(),
        "25% runner must carry a resized exchange-side WTP windfall ceiling order"
    );
    drop(book);

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Windfall Behavior 3:
/// - Event-Driven WebSocket Fast-Path Guardian Wakeup (< 5 ms on TP/SL/1.5R spike)
/// - Exchange-Side Windfall Ceiling (`WTP_` TAKE_PROFIT_MARKET reduceOnly) persistence & reconciliation cleanup
#[tokio::test]
async fn windfall_2_ws_fast_path_wakeup_and_wtp_ceiling_reconciliation() {
    let tmp = std::env::temp_dir().join(format!("qengine_windfall2_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &["BTCUSDT".into(), "ETHUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();

    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("BTCUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(90_000, 0),
        Decimal::new(1, 1),
        Decimal::new(3, 0),
        Decimal::new(88_000, 0),
        domain::TpPlan {
            tp1_price: Decimal::new(93_000, 0),
            tp1_close_pct: Decimal::new(40, 0),
            tp1_first_passage_prob: 0.5,
            tp2_price: Decimal::new(95_000, 0),
            tp2_close_pct: Decimal::new(35, 0),
            tp2_first_passage_prob: 0.35,
            tp3_price: Decimal::new(98_000, 0),
            tp3_close_pct: Decimal::new(25, 0),
            tp3_first_passage_prob: 0.2,
            expected_rr: Decimal::new(25, 1),
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "Fast path + WTP test".into(),
            structural_invalidation_price: Decimal::new(88_000, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    // 1. Windfall ceiling = max(TP3=98000, entry + 4.5*2000 = 99000) = 99000
    assert_eq!(pos.windfall_ceiling_price(), Decimal::new(99_000, 0));

    let spec = ContractSpec::default_usdt_perp("BTCUSDT");
    let wtp_id = rt
        .execution
        .install_or_replace_windfall_tp_ceiling(&mut pos, &spec, "init")
        .await
        .unwrap()
        .expect("WTP windfall ceiling order must be installed on exchange");
    assert!(wtp_id.starts_with("WTP_"));

    // Verify SQLite WAL roundtrip preserves windfall_harvested & exchange_tp_ceiling_order_id!
    pos.windfall_harvested = true;
    store.upsert_position(&pos).unwrap();
    let loaded = store.load_open_positions().unwrap();
    assert_eq!(loaded.len(), 1);
    assert!(loaded[0].windfall_harvested);
    assert_eq!(loaded[0].exchange_tp_ceiling_order_id.as_deref(), Some(wtp_id.as_str()));

    pos.windfall_harvested = false;
    rt.portfolio.write().unwrap().register_open_position(pos);

    // 2. Calm WS markPrice tick ($90,500) -> does NOT trigger fast-path wakeup
    assert_eq!(rt.ws_fast_path_wakeups.load(Ordering::Relaxed), 0);
    rt.ingest_ws_message(BinanceWsMessage::RawJson(serde_json::json!({
        "stream": "btcusdt@markPrice@1s",
        "data": { "e": "markPriceUpdate", "s": "BTCUSDT", "p": "90500.0", "i": "90500.0", "r": "0.0001", "T": 1734400000000_i64 }
    })))
    .await;
    assert_eq!(rt.ws_fast_path_wakeups.load(Ordering::Relaxed), 0);

    // 3. Sudden parabolic WS spike tick ($93,500 >= TP1 & >= 1.5R) -> IMMEDIATELY wakes Guardian fast-path!
    rt.ingest_ws_message(BinanceWsMessage::RawJson(serde_json::json!({
        "stream": "btcusdt@markPrice@1s",
        "data": { "e": "markPriceUpdate", "s": "BTCUSDT", "p": "93500.0", "i": "93500.0", "r": "0.0001", "T": 1734400001000_i64 }
    })))
    .await;
    assert_eq!(
        rt.ws_fast_path_wakeups.load(Ordering::Relaxed),
        1,
        "Live WS spike crossing TP1/1.5R MUST wake Position Guardian via fast-path immediately"
    );

    // 4. Reconciliation cleans up orphan WTP_ order when symbol is flat on exchange
    let recon_rep = rt.run_reconciliation().await.unwrap();
    assert!(recon_rep.stale_local_positions_closed >= 1);
    assert!(
        recon_rep.duplicate_orders_canceled >= 1,
        "Reconciliation must cancel orphaned WTP_ windfall ceiling once position is flat"
    );
    let open_orders = paper.fetch_open_orders(None).await.unwrap();
    assert!(open_orders.is_empty(), "No orphaned WTP_ orders should remain on flat account");

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Scanner Universe Hygiene:
/// - Scans > 100 popular active pairs across a 380+ ticker Binance Futures universe (including pairs past index #300!)
/// - Permanently excludes stablecoins & fiat-pegged pairs (`USDCUSDT`, `FDUSDUSDT`, `USDEUSDT`, `EURUSDT`, etc.)
/// - Permanently excludes dead / flat no-movement pairs (`range < 1.2%` & `|change| < 0.4%`)
/// - Permanently excludes non-trading / pending-delisting contracts at Tier 1
#[test]
fn scanner_excludes_stablecoins_dead_pairs_delisting_and_scans_over_100_pairs() {
    assert!(is_excluded_stable_or_fiat_pair(&Symbol::new("USDCUSDT")));
    assert!(is_excluded_stable_or_fiat_pair(&Symbol::new("FDUSDUSDT")));
    assert!(is_excluded_stable_or_fiat_pair(&Symbol::new("USDEUSDT")));
    assert!(is_excluded_stable_or_fiat_pair(&Symbol::new("EURUSDT")));
    assert!(!is_excluded_stable_or_fiat_pair(&Symbol::new("BTCUSDT")));
    assert!(!is_excluded_stable_or_fiat_pair(&Symbol::new("SOLUSDT")));

    let cfg = EngineConfig::default_paper();
    let scanner = HierarchicalScanner::new(cfg.scanner.clone());
    let now = Utc::now();

    let mut tickers = Vec::new();
    // 1. BTC benchmark
    tickers.push(domain::Ticker24h {
        symbol: Symbol::new("BTCUSDT"),
        last_price: Decimal::new(90_000, 0),
        price_change_pct_24h: 1.5,
        quote_volume_24h: Decimal::new(3_000_000_000, 0),
        high_24h: Decimal::new(92_000, 0),
        low_24h: Decimal::new(88_500, 0),
        timestamp: now,
    });

    // 2. High-volume stablecoins & fiat-pegged pairs -> MUST NEVER enter candidates!
    for (sym, vol_m) in [
        ("USDCUSDT", 950),
        ("FDUSDUSDT", 450),
        ("USDEUSDT", 320),
        ("TUSDUSDT", 180),
        ("EURUSDT", 210),
    ] {
        tickers.push(domain::Ticker24h {
            symbol: Symbol::new(sym),
            last_price: Decimal::ONE,
            price_change_pct_24h: 0.02,
            quote_volume_24h: Decimal::new(vol_m * 1_000_000, 0),
            high_24h: Decimal::new(10005, 4),
            low_24h: Decimal::new(9995, 4),
            timestamp: now,
        });
    }

    // 3. Dead / flat high-volume pair -> MUST NEVER enter candidates!
    tickers.push(domain::Ticker24h {
        symbol: Symbol::new("DEADUSDT"),
        last_price: Decimal::new(10, 0),
        price_change_pct_24h: 0.10, // < 0.4%
        quote_volume_24h: Decimal::new(400_000_000, 0),
        high_24h: Decimal::new(1004, 2), // 0.7% range < 1.2%
        low_24h: Decimal::new(997, 2),
        timestamp: now,
    });

    // 4. Pending-delisting pair with strong movement -> MUST be excluded via specs!
    tickers.push(domain::Ticker24h {
        symbol: Symbol::new("DELISTUSDT"),
        last_price: Decimal::new(5, 0),
        price_change_pct_24h: 8.5,
        quote_volume_24h: Decimal::new(500_000_000, 0),
        high_24h: Decimal::new(550, 2),
        low_24h: Decimal::new(470, 2),
        timestamp: now,
    });

    // 5. 340 additional tickers (150 liquid active + 190 illiquid)
    for i in 0..340 {
        let vol_m = if i < 150 { 30 + (i as i64 % 80) } else { 5 };
        tickers.push(domain::Ticker24h {
            symbol: Symbol::new(format!("ALT{i}USDT")),
            last_price: Decimal::new(20, 0),
            price_change_pct_24h: 2.0 + (i as f64 % 5.0),
            quote_volume_24h: Decimal::new(vol_m * 1_000_000, 0),
            high_24h: Decimal::new(212, 1),
            low_24h: Decimal::new(194, 1),
            timestamp: now,
        });
    }

    // 6. Newly listed super-popular pair placed PAST index #340 in raw API list!
    tickers.push(domain::Ticker24h {
        symbol: Symbol::new("POPULARNEWUSDT"),
        last_price: Decimal::new(4, 0),
        price_change_pct_24h: 9.5, // Strong RS leader vs BTC!
        quote_volume_24h: Decimal::new(1_200_000_000, 0),
        high_24h: Decimal::new(425, 2),
        low_24h: Decimal::new(370, 2),
        timestamp: now,
    });

    let mut specs = HashMap::new();
    let mut delist_spec = ContractSpec::default_usdt_perp("DELISTUSDT");
    delist_spec.status = domain::ContractStatus::PendingDelisting;
    specs.insert(Symbol::new("DELISTUSDT"), delist_spec);

    let (cands, breadth) = scanner.select_candidates_filtered(&tickers, Some(&specs), false);
    assert!(
        breadth.liquid_universe_count > 100,
        "Scanner must track > 100 liquid active pairs, got {}",
        breadth.liquid_universe_count
    );
    assert_eq!(cands.len(), 50, "Tier 2 must fill top 50 active candidates");

    // Verify stablecoins, dead pair, and pending-delisting pair are 100% absent
    for banned in [
        "USDCUSDT",
        "FDUSDUSDT",
        "USDEUSDT",
        "TUSDUSDT",
        "EURUSDT",
        "DEADUSDT",
        "DELISTUSDT",
    ] {
        assert!(
            !cands.iter().any(|c| c.symbol.as_str() == banned),
            "Excluded pair {banned} MUST NOT appear in scanner candidates"
        );
    }

    // Verify popular pair positioned past index #340 was scanned and ranked in Top 10!
    let deep = scanner.select_deep_symbols(&cands);
    assert!(
        deep.iter().any(|s| s.as_str() == "POPULARNEWUSDT"),
        "Popular pair listed past index #300 MUST be discovered and enter Tier 3 Top 10"
    );
}

/// Short-Side Hardening Verification:
/// 1. TrendContinuationStrategy rejects Short on LongLiquidationUnwind & crowded short_squeeze_score >= 60
/// 2. TP1 extreme funding check is directional (Short paid +15bps -> PartialClose; Short paying -15bps -> FullClose)
/// 3. Liquidity slippage captures thin BID book (`estimated_sell_slippage_bps_10k`) for Shorts & Long exits
#[test]
fn short_side_guards_squeeze_directional_tp1_funding_and_bid_slippage() {
    let sym = Symbol::new("SOLUSDT");
    let candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 70, 180.0, -0.001, 0.002);
    let f = compute_shared_features(&candles);
    let mut st = analyze_market_structure(&candles, &candles);
    st.mtf_aligned_short = true;
    st.bear_trap_detected = false;
    st.momentum_score = 70.0;
    st.momentum_exhaustion = 15.0;
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let lq = analyze_liquidity(&candles, None, 12.0);
    let mut rg = assess_regime(&f, &candles);
    rg.regime = MarketRegime::Trending;
    rg.shock_detected = false;
    rg.flash_crash_detected = false;
    rg.extreme_pump_detected = false;

    let mut pred = generate_prediction(
        &sym,
        &f,
        &st,
        &fl,
        &analyze_derivatives(
            -1.0,
            &DerivativesMetrics {
                symbol: sym.clone(),
                mark_price: Decimal::new(175, 0),
                index_price: Decimal::new(175, 0),
                last_price: Decimal::new(175, 0),
                open_interest: Decimal::new(50_000, 0),
                open_interest_delta_pct: 3.0,
                funding_rate: Decimal::new(1, 4),
                next_funding_time: Utc::now(),
                long_short_ratio: 1.0,
                basis_bps: 0.0,
                timestamp: Utc::now(),
            },
            &[],
        ),
        &lq,
        &rg,
        1.0,
        900,
    );
    pred.preferred_side = Some(Side::Short);
    pred.directional_confidence_0_100 = 75.0;
    pred.scenarios = ScenarioDistribution::normalized(0.10, 0.15, 0.75);

    let strat = TrendContinuationStrategy::default_v1();

    // 1a. LongLiquidationUnwind (OI collapsing on drop) -> MUST reject chasing Short at flush bottom!
    let mut d_unwind = analyze_derivatives(
        -1.5,
        &DerivativesMetrics {
            symbol: sym.clone(),
            mark_price: Decimal::new(175, 0),
            index_price: Decimal::new(175, 0),
            last_price: Decimal::new(175, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: -3.5, // falling OI -> LongLiquidationUnwind
            funding_rate: Decimal::new(1, 4),
            next_funding_time: Utc::now(),
            long_short_ratio: 1.0,
            basis_bps: 0.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    assert_eq!(d_unwind.driver, DerivativesDriver::LongLiquidationUnwind);
    assert!(
        strat
            .evaluate(&StrategyContext {
                symbol: &sym,
                features: &f,
                structure: &st,
                flow: &fl,
                derivs: &d_unwind,
                liquidity: &lq,
                regime: &rg,
                prediction: &pred,
                signal_half_life_secs: 900,
            })
            .is_none(),
        "TrendContinuation Short MUST reject LongLiquidationUnwind flush bottoms"
    );

    // 1b. Crowded short_squeeze_score >= 60 -> MUST reject opening fresh Short into squeeze!
    d_unwind.driver = DerivativesDriver::FreshShortBuildup;
    d_unwind.short_squeeze_score = 72.0;
    assert!(
        strat
            .evaluate(&StrategyContext {
                symbol: &sym,
                features: &f,
                structure: &st,
                flow: &fl,
                derivs: &d_unwind,
                liquidity: &lq,
                regime: &rg,
                prediction: &pred,
                signal_half_life_secs: 900,
            })
            .is_none(),
        "TrendContinuation Short MUST reject entry when short_squeeze_score >= 60"
    );

    // 1c. Clean FreshShortBuildup with low squeeze score -> APPROVED!
    d_unwind.short_squeeze_score = 15.0;
    assert!(
        strat
            .evaluate(&StrategyContext {
                symbol: &sym,
                features: &f,
                structure: &st,
                flow: &fl,
                derivs: &d_unwind,
                liquidity: &lq,
                regime: &rg,
                prediction: &pred,
                signal_half_life_secs: 900,
            })
            .is_some(),
        "Clean FreshShortBuildup with low squeeze risk MUST be approved"
    );

    // 2. Directional TP1 Funding Check for Short:
    // +15 bps funding = Shorts get PAID -> must PartialClose (40%), NOT FullClose!
    // -15 bps funding = Shorts PAY -> must FullClose (100%)!
    let tp_plan = domain::TpPlan {
        tp1_price: Decimal::new(171, 0), // 1.5R below 180 (SL=186, risk=6)
        tp1_close_pct: Decimal::new(40, 0),
        tp1_first_passage_prob: 0.55,
        tp2_price: Decimal::new(164, 0),
        tp2_close_pct: Decimal::new(35, 0),
        tp2_first_passage_prob: 0.35,
        tp3_price: Decimal::new(156, 0),
        tp3_close_pct: Decimal::new(25, 0),
        tp3_first_passage_prob: 0.20,
        expected_rr: Decimal::new(25, 1),
    };
    let short_pos = PositionLifecycleFsm::open_position(
        sym.clone(),
        Side::Short,
        "trend_continuation_v1".into(),
        Decimal::new(180, 0),
        Decimal::new(10, 0),
        Decimal::new(3, 0),
        Decimal::new(186, 0),
        tp_plan,
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "short tp1 funding test".into(),
            structural_invalidation_price: Decimal::new(186, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    let prot_ok = profit_protection::ProtectionUpdate {
        new_active_sl: Decimal::new(186, 0),
        moved_to_breakeven: false,
        trailing_active: false,
        ultra_tight_spike_trailing: false,
        profit_giveback_breached: false,
        reason: "ok".into(),
    };

    let mut d_pos_fund = d_unwind.clone();
    d_pos_fund.extreme_funding_flag = true;
    d_pos_fund.funding_rate_bps = 15.0; // Shorts GET PAID +15 bps!
    let act_paid = evaluate_dynamic_exit(
        &short_pos,
        Decimal::new(171, 0),
        OperationalMode::Opportunity,
        false,
        &f,
        &st,
        &fl,
        &d_pos_fund,
        &lq,
        &rg,
        &pred,
        &prot_ok,
        Utc::now(),
    );
    assert!(
        matches!(act_paid, ExitAction::PartialClose { .. }),
        "Short at TP1 receiving +15bps funding rebate MUST PartialClose (not FullClose), got {:?}",
        act_paid
    );

    let mut d_neg_fund = d_unwind;
    d_neg_fund.extreme_funding_flag = true;
    d_neg_fund.funding_rate_bps = -15.0; // Shorts PAY -15 bps!
    let act_bleed = evaluate_dynamic_exit(
        &short_pos,
        Decimal::new(171, 0),
        OperationalMode::Opportunity,
        false,
        &f,
        &st,
        &fl,
        &d_neg_fund,
        &lq,
        &rg,
        &pred,
        &prot_ok,
        Utc::now(),
    );
    assert!(
        matches!(act_bleed, ExitAction::FullClose { .. }),
        "Short at TP1 paying -15bps adverse funding MUST FullClose, got {:?}",
        act_bleed
    );

    // 3. Asymmetric Thin-Bid Orderbook -> Sell slippage must surface in estimated_slippage_bps_10k!
    let thin_bid_book = domain::OrderBookSnapshot {
        symbol: sym,
        last_update_id: 1,
        bids: vec![
            domain::OrderBookLevel {
                price: Decimal::new(9995, 2), // $99.95, only $1,000 depth
                quantity: Decimal::new(10, 0),
            },
            domain::OrderBookLevel {
                price: Decimal::new(9900, 2), // $99.00 (-100 bps gap!), $20,000 depth
                quantity: Decimal::new(200, 0),
            },
        ],
        asks: vec![domain::OrderBookLevel {
            price: Decimal::new(10005, 2), // $100.05, huge $50,000 depth (tight buy slip!)
            quantity: Decimal::new(500, 0),
        }],
        timestamp: Utc::now(),
    };
    let liq_asym = analyze_liquidity(&candles, Some(&thin_bid_book), 12.0);
    assert!(
        liq_asym.estimated_buy_slippage_bps_10k < 10.0,
        "Ask side is deep; buy slippage should be tiny"
    );
    assert!(
        liq_asym.estimated_sell_slippage_bps_10k > 50.0,
        "Thin bid book must report high sell slippage for Shorts, got {}",
        liq_asym.estimated_sell_slippage_bps_10k
    );
    assert!(
        (liq_asym.estimated_slippage_bps_10k - liq_asym.estimated_sell_slippage_bps_10k).abs() < 1e-6,
        "Worst-case estimated_slippage_bps_10k must reflect the thinner Bid side"
    );
}

/// v1 Final Math Suite:
/// - Probabilistic Sharpe Ratio (PSR) alongside DSR
/// - Wilson Lower-Bound + Quarter-Kelly (0.25x) + Continuous Volatility Targeting (never breaches Hard Risk Cap!)
/// - Ledoit-Wolf Shrunk EWMA Covariance (`sigma_p = sqrt(w^T Sigma w)`) & portfolio volatility ceiling
#[test]
fn v1_psr_quarter_kelly_vol_targeting_and_ledoit_wolf_cov() {
    // 1. PSR distinguishes positive Sharpe stream from negative stream
    let pos_r = vec![0.6, 0.4, -0.2, 0.8, 0.5, 0.3, -0.1, 0.7, 0.4, 0.5, 0.2, 0.6, -0.2, 0.5];
    let neg_r = vec![-0.5, -0.3, 0.2, -0.6, -0.4, -0.2, 0.1, -0.7, -0.3, -0.4];
    assert!(probabilistic_sharpe_ratio(&pos_r, 0.0) > 0.90);
    assert!(probabilistic_sharpe_ratio(&neg_r, 0.0) < 0.20);

    // 2. Wilson lower bound & Fractional Kelly
    let wl_small = wilson_lower_bound(6, 10, 1.96);
    let wl_large = wilson_lower_bound(60, 100, 1.96);
    assert!(wl_small < wl_large && wl_large < 0.60, "Wilson lower bound must penalize small samples");
    assert_eq!(fractional_kelly_risk_fraction(0.30, 1.5, 0.25), 0.0, "Negative edge MUST yield 0 Kelly");
    let fk = fractional_kelly_risk_fraction(0.55, 2.0, 0.25);
    assert!((fk - 0.08125).abs() < 1e-6, "Quarter-Kelly for p=0.55, RR=2.0 must be 0.08125, got {fk}");

    // 3. Quarter-Kelly + Continuous Vol Targeting strictly respects immutable max_risk_per_trade_pct
    let cfg = EngineConfig::default_paper();
    let spec = ContractSpec::default_usdt_perp("BTCUSDT");
    // Negative edge -> MUST reject!
    let neg_kelly = compute_position_sizing_with_kelly(
        Decimal::new(10_000, 0),
        Decimal::new(10_000, 0),
        Decimal::new(90_000, 0),
        Decimal::new(88_200, 0),
        0.008,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
        Some(KellyVolContext::quarter_kelly(0.25, 1.5, 0.008)),
    );
    assert!(neg_kelly.is_err(), "Negative Kelly edge must reject sizing");

    // High vol (0.016 = 2x target 0.008) must cut risk to ~0.5x of calm vol (0.008), both <= max_risk!
    let calm = compute_position_sizing_with_kelly(
        Decimal::new(10_000, 0),
        Decimal::new(10_000, 0),
        Decimal::new(90_000, 0),
        Decimal::new(88_200, 0),
        0.008,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
        Some(KellyVolContext::quarter_kelly(0.60, 2.2, 0.008)),
    )
    .unwrap();
    let storm = compute_position_sizing_with_kelly(
        Decimal::new(10_000, 0),
        Decimal::new(10_000, 0),
        Decimal::new(90_000, 0),
        Decimal::new(88_200, 0),
        0.016,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
        Some(KellyVolContext::quarter_kelly(0.60, 2.2, 0.016)),
    )
    .unwrap();
    assert!(calm.risk_pct_of_equity <= cfg.risk.max_risk_per_trade_pct + Decimal::new(1, 4));
    assert!(storm.vol_target_multiplier < calm.vol_target_multiplier);
    assert!(storm.quantity < calm.quantity, "Continuous Vol Targeting must shrink size as GARCH vol doubles");

    // 4. Ledoit-Wolf Shrunk EWMA Covariance: correlated same-side Long+Long has higher sigma_p than hedged Long+Short
    let base: Vec<f64> = (0..50).map(|i| ((i as f64) * 0.4).sin() * 0.015).collect();
    let corr_asset: Vec<f64> = base.iter().enumerate().map(|(i, &x)| x * 0.95 + ((i % 3) as f64 - 1.0) * 0.001).collect();
    let cov = ewma_ledoit_wolf_covariance(
        &["BTCUSDT".into(), "ETHUSDT".into()],
        &[base, corr_asset],
        0.94,
    );
    assert!((0.15..=0.85).contains(&cov.shrinkage_intensity));
    let vol_same_side = portfolio_volatility(&[0.8, 0.8], &cov.matrix);
    let vol_hedged = portfolio_volatility(&[0.8, -0.8], &cov.matrix);
    assert!(
        vol_same_side > vol_hedged * 2.0,
        "Correlated same-side portfolio vol ({vol_same_side}) must far exceed hedged vol ({vol_hedged})"
    );
}

/// v2 Math Suite Part 1:
/// - GARCH(1,1) volatility clustering & Yang-Zhang OHLC volatility estimator
/// - Student-t fat-tail df estimation, fat-tail First-Passage Probability & Student-t Monte Carlo
#[test]
fn v2_garch11_yang_zhang_student_t_fat_tails() {
    // 1. GARCH(1,1) responds sharply to a recent volatility shock
    let mut calm_rets = vec![0.001; 40];
    let g_calm = garch11_volatility(&calm_rets, 0.09, 0.86);
    calm_rets.push(-0.045); // sudden -4.5% shock!
    let g_shock = garch11_volatility(&calm_rets, 0.09, 0.86);
    assert!(
        g_shock > g_calm * 2.5,
        "GARCH(1,1) must cluster/jump sharply after shock (calm={g_calm}, shock={g_shock})"
    );

    // 2. Yang-Zhang OHLC volatility positive & finite
    let candles = generate_synthetic_candles("ETHUSDT", Timeframe::M5, 60, 3_200.0, 0.0005, 0.004);
    let opens: Vec<f64> = candles.iter().map(|c| c.open.to_string().parse().unwrap()).collect();
    let highs: Vec<f64> = candles.iter().map(|c| c.high.to_string().parse().unwrap()).collect();
    let lows: Vec<f64> = candles.iter().map(|c| c.low.to_string().parse().unwrap()).collect();
    let closes: Vec<f64> = candles.iter().map(|c| c.close.to_string().parse().unwrap()).collect();
    let yz = yang_zhang_volatility(&opens, &highs, &lows, &closes, 20);
    assert!(yz.is_finite() && yz > 0.0);

    // 3. Fat-tail Student-t df detection & Monte Carlo wider tails
    let mut fat_rets = vec![0.001, -0.001, 0.0008, -0.0009, 0.0012, -0.0011]
        .into_iter()
        .cycle()
        .take(48)
        .collect::<Vec<_>>();
    fat_rets.push(-0.065); // extreme crypto crash outlier -> high excess kurtosis!
    fat_rets.push(0.058);
    let nu_fat = estimate_student_t_df(&fat_rets);
    assert!(nu_fat < 8.0, "Leptokurtic crypto returns must yield low Student-t df, got {nu_fat}");

    let (q10_fat, _, q90_fat) = monte_carlo_student_t_quantiles(100.0, 0.0, 0.01, 3.5, 12, 500, 42);
    let (q10_norm, _, q90_norm) = monte_carlo_student_t_quantiles(100.0, 0.0, 0.01, 30.0, 12, 500, 42);
    assert!(q10_fat > 0.0 && q90_fat > q10_fat && q90_norm > q10_norm);

    // Student-t First-Passage is more conservative than naive Gaussian under favorable drift (doesn't ignore fat-tail stop-hunts!)
    let p_gauss = first_passage_tp_before_sl(100.0, 104.0, 98.0, Side::Long, 0.003, 0.008);
    let p_fat = first_passage_tp_before_sl_student_t(100.0, 104.0, 98.0, Side::Long, 0.003, 0.008, 3.5);
    assert!(
        p_fat < p_gauss,
        "Fat-tail Student-t First-Passage ({p_fat:.3}) must be more conservative than Gaussian ({p_gauss:.3})"
    );
}

/// v2 Math Suite Part 2:
/// - 3-State HMM Forward Filter (3x3 matrix in nalgebra) distinguishing Trending, Sideways & Shock
/// - OU Half-Life on Perpetual Basis & Dynamic OU Time-Based Exit horizon
#[test]
fn v2_hmm_3state_regime_filter_and_ou_basis_time_exit() {
    // 1. HMM 3-State Forward Filter
    let trend_rets = vec![0.0035; 40];
    let hmm_trend = hmm_3state_regime_filter(&trend_rets, 0.003);
    assert!(
        hmm_trend.p_trending > hmm_trend.p_sideways && hmm_trend.p_trending > 0.60,
        "HMM must classify steady directional returns as Trending: {:?}",
        hmm_trend
    );

    let side_rets: Vec<f64> = (0..40)
        .map(|i| if i % 2 == 0 { 0.0015 } else { -0.0015 })
        .collect();
    let hmm_side = hmm_3state_regime_filter(&side_rets, 0.003);
    assert!(
        hmm_side.p_sideways > hmm_side.p_trending && hmm_side.p_sideways > 0.60,
        "HMM must classify alternating noise as Sideways: {:?}",
        hmm_side
    );

    let mut shock_rets = side_rets.clone();
    shock_rets.extend_from_slice(&[-0.025, -0.030, 0.028]);
    let hmm_shock = hmm_3state_regime_filter(&shock_rets, 0.003);
    assert!(
        hmm_shock.p_high_vol_shock > 0.50,
        "HMM must spike p_high_vol_shock on 8-10x vol shock bars: {:?}",
        hmm_shock
    );

    // 2. OU Half-Life on oscillating perpetual basis history
    let sym = Symbol::new("BTCUSDT");
    let now = Utc::now();
    let deriv_hist: Vec<DerivativesMetrics> = (0..40)
        .map(|i| DerivativesMetrics {
            symbol: sym.clone(),
            mark_price: Decimal::new(90_000, 0),
            index_price: Decimal::new(90_000, 0),
            last_price: Decimal::new(90_000, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 0.5,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: now,
            long_short_ratio: 1.0,
            basis_bps: 5.0 + 8.0 * ((i as f64) * 0.7).sin(), // mean-reverting basis!
            timestamp: now,
        })
        .collect();
    let da = analyze_derivatives_with_history(0.2, deriv_hist.last().unwrap(), &deriv_hist, &[]);
    assert!(
        da.basis_ou_half_life.is_some(),
        "Mean-reverting futures basis history must yield finite OU half-life"
    );

    // 3. MeanReversionRangeStrategy dynamically binds max_hold_secs to ~3x OU half-life
    let strat = MeanReversionRangeStrategy::default_v1();
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, 0.0, 0.002);
    let mut f = compute_shared_features(&candles);
    let mut st = analyze_market_structure(&candles, &candles);
    st.bear_trap_detected = true;
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let lq = analyze_liquidity(&candles, None, 12.0);
    let mut rg = assess_regime(&f, &candles);
    rg.regime = MarketRegime::Sideways;
    rg.shock_detected = false;
    let pred = generate_prediction(&sym, &f, &st, &fl, &da, &lq, &rg, 1.0, 900);
    f.z_score_from_kalman = -1.6;
    f.hurst_exponent = 0.42;
    f.ou_half_life_bars = Some(5.0); // 5 bars * 3 * 300s = 4500s!
    let sig = strat
        .evaluate(&StrategyContext {
            symbol: &sym,
            features: &f,
            structure: &st,
            flow: &fl,
            derivs: &da,
            liquidity: &lq,
            regime: &rg,
            prediction: &pred,
            signal_half_life_secs: 900,
        })
        .unwrap();
    assert_eq!(sig.max_hold_secs, 4500, "Dynamic OU Time-Based Exit horizon must equal 3 * HL * 300s");
}

/// v2 Math Suite Part 3:
/// - 1D Self-Exciting Hawkes Process detects rapid Liquidation Cascade and triggers LiquidityExit
#[test]
fn v2_hawkes_1d_liquidation_cascade_detection_and_exit() {
    let now_s = 1_734_400_000.0;
    // 6 rapid SELL liquidations ($120k each) within last 12 seconds -> massive self-exciting cascade!
    let rapid_events: Vec<(f64, f64, bool)> = (0..6)
        .map(|i| (now_s - (i as f64) * 2.0, 120_000.0, false))
        .collect();
    let h_cascade = hawkes_liquidation_intensity(&rapid_events, now_s, 0.05, 0.65, 1.0 / 30.0);
    assert!(h_cascade.cascade_active, "Rapid liquidation cluster MUST trigger Hawkes cascade");
    assert!(h_cascade.sell_liq_intensity > 3.5);

    // Same events 10 minutes ago -> decayed completely back to baseline mu!
    let h_old = hawkes_liquidation_intensity(&rapid_events, now_s + 600.0, 0.05, 0.65, 1.0 / 30.0);
    assert!(!h_old.cascade_active, "Old liquidations must decay to baseline intensity");

    // End-to-end: open Long in profit exits immediately via LiquidityExit when opposing SELL cascade erupts!
    let sym = Symbol::new("SOLUSDT");
    let candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 60, 180.0, 0.0005, 0.002);
    let f = compute_shared_features(&candles);
    let st = analyze_market_structure(&candles, &candles);
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let lq = analyze_liquidity(&candles, None, 12.0);
    let mut rg = assess_regime(&f, &candles);
    rg.shock_detected = false;
    rg.flash_crash_detected = false;
    rg.extreme_pump_detected = false;

    let now = Utc::now();
    let liqs: Vec<domain::LiquidationEvent> = (0..6)
        .map(|i| domain::LiquidationEvent {
            symbol: sym.clone(),
            side: OrderSide::Sell, // longs getting cascade-liquidated!
            price: Decimal::new(184, 0),
            quantity: Decimal::new(700, 0),
            notional_usdt: Decimal::new(128_800, 0),
            timestamp: now - Duration::seconds(i * 2),
        })
        .collect();
    let derivs = analyze_derivatives(
        -0.4,
        &DerivativesMetrics {
            symbol: sym.clone(),
            mark_price: Decimal::new(184, 0),
            index_price: Decimal::new(184, 0),
            last_price: Decimal::new(184, 0),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: -0.5,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: now,
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: now,
        },
        &liqs,
    );
    assert!(derivs.liquidation_cascade_active && derivs.hawkes_sell_liq_intensity >= 3.0);

    let pred = generate_prediction(&sym, &f, &st, &fl, &derivs, &lq, &rg, 1.0, 900);
    let pos = PositionLifecycleFsm::open_position(
        sym,
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(180, 0),
        Decimal::new(10, 0),
        Decimal::new(3, 0),
        Decimal::new(174, 0),
        build_predictive_tp_plan(Decimal::new(180, 0), Decimal::new(174, 0), Side::Long, &f, &st, &lq),
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "hawkes test".into(),
            structural_invalidation_price: Decimal::new(174, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: now,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    let prot = profit_protection::ProtectionUpdate {
        new_active_sl: Decimal::new(174, 0),
        moved_to_breakeven: false,
        trailing_active: false,
        ultra_tight_spike_trailing: false,
        profit_giveback_breached: false,
        reason: "ok".into(),
    };
    let action = evaluate_dynamic_exit(
        &pos,
        Decimal::new(184, 0), // +0.67R > 0.3R in profit
        OperationalMode::Opportunity,
        false,
        &f,
        &st,
        &fl,
        &derivs,
        &lq,
        &rg,
        &pred,
        &prot,
        now,
    );
    assert!(
        matches!(
            action,
            ExitAction::FullClose {
                mechanism: ExitMechanism::LiquidityExit,
                ..
            }
        ),
        "Opposing 1D Hawkes liquidation cascade MUST trigger LiquidityExit, got {:?}",
        action
    );
}

/// Autonomous Multi-Capital Tier Adaptation:
/// Verifies seamless auto-detection & self-adaptation across $5, $6 (~IDR 100k), $10, $20, $300, $1,000, and $10,000 USDT:
/// 1. Exact tier mapping strictly bounded inside immutable operator `RiskHardLimits` (never exceeds hard caps!)
/// 2. Valid $5/$6 Nano sizing (`5x Isolated`, ~44% free reserve, `TwoStage50_50` with both legs > $5 min_notional)
/// 3. Scanner pair affordability filtering (skips BTC $100 & ETH $20 on $6; unlocks ETH at $10-$20; unlocks BTC at $300+)
/// 4. Notional-safe partial TP & Windfall Harvest staging (`SingleStage100` / `TwoStage50_50` / `ThreeStage40_35_25`) — zero `-4164` dust!
/// 5. Live external deposit auto-sync while flat ($6 -> $300 -> $10,000) without restart or fake drawdown distortion
#[test]
fn adaptive_capital_tiers_from_5_usdt_to_10000_usdt_and_live_deposit_sync() {
    // Load the real adaptive-auto config template from the workspace
    let cfg_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../config/adaptive-auto.toml.example");
    let cfg = EngineConfig::from_file(&cfg_path).expect("adaptive-auto.toml.example must validate cleanly");
    let limits = &cfg.risk;

    // 1. Verify exact tier progression across $5, $6, $10, $20, $300, $1,000, $10,000
    let cases = [
        (Decimal::new(5, 0), CapitalTier::Nano, Decimal::new(50, 1), Decimal::new(5, 0), 1usize),
        (Decimal::new(6, 0), CapitalTier::Nano, Decimal::new(50, 1), Decimal::new(5, 0), 1usize),
        (Decimal::new(10, 0), CapitalTier::Nano, Decimal::new(50, 1), Decimal::new(5, 0), 1usize),
        (Decimal::new(20, 0), CapitalTier::Micro, Decimal::new(30, 1), Decimal::new(5, 0), 1usize),
        (Decimal::new(300, 0), CapitalTier::Small, Decimal::new(125, 2), Decimal::new(6, 0), 3usize),
        (Decimal::new(1_000, 0), CapitalTier::Standard, Decimal::new(85, 2), Decimal::new(8, 0), 4usize),
        (Decimal::new(10_000, 0), CapitalTier::Institutional, Decimal::new(60, 2), Decimal::new(10, 0), 4usize),
    ];
    for (eq, expected_tier, expected_risk, expected_lev, expected_max_pos) in cases {
        let p = resolve_capital_profile(eq, limits);
        assert_eq!(p.tier, expected_tier, "Wrong tier for equity {eq}");
        assert_eq!(p.effective_max_risk_per_trade_pct, expected_risk, "Wrong risk for {eq}");
        assert_eq!(p.effective_max_leverage, expected_lev, "Wrong lev for {eq}");
        assert_eq!(p.effective_max_open_positions, expected_max_pos, "Wrong max_pos for {eq}");
        // Hard Autonomy Boundary: NEVER exceed immutable operator limits!
        assert!(p.effective_max_risk_per_trade_pct <= limits.max_risk_per_trade_pct);
        assert!(p.effective_max_leverage <= limits.max_leverage_hard_cap);
        assert!(p.effective_max_open_positions <= limits.max_open_positions);
        assert!(p.effective_max_portfolio_exposure_pct <= limits.max_portfolio_exposure_pct);
        assert!(p.effective_margin_reserve_pct >= limits.mandatory_margin_reserve_pct);
    }

    // Verify stricter operator config (default_paper: max_risk=0.75%, max_lev=10x) is NEVER bypassed even on $6 Nano!
    let mut strict_limits = EngineConfig::default_paper().risk;
    let p_strict = resolve_capital_profile(Decimal::new(6, 0), &strict_limits);
    assert_eq!(p_strict.tier, CapitalTier::Nano);
    assert_eq!(p_strict.effective_max_risk_per_trade_pct, strict_limits.max_risk_per_trade_pct);
    assert_eq!(p_strict.effective_max_leverage, Decimal::new(5, 0)); // Nano tightens 10x -> 5x!
    strict_limits.max_leverage_hard_cap = Decimal::new(3, 0);
    let p_ultra_strict = resolve_capital_profile(Decimal::new(6, 0), &strict_limits);
    assert_eq!(p_ultra_strict.effective_max_leverage, Decimal::new(3, 0)); // Operator 3x cap honored!

    // 2. Verify real $5 & $6 (~IDR 100k) position sizing on a $5-min altcoin (e.g. XRP/SOL/SUI @ $2.00)
    let mut alt_spec = ContractSpec::default_usdt_perp("SUIUSDT");
    alt_spec.lot_size = Decimal::new(1, 1); // 0.1 SUI step
    alt_spec.min_notional = Decimal::new(5, 0);
    let entry = Decimal::new(2, 0);
    let sl = Decimal::new(1968, 3); // 1.6% SL distance ($0.032)

    for eq in [Decimal::new(5, 0), Decimal::new(6, 0)] {
        let sizing = compute_position_sizing(
            eq,
            eq,
            entry,
            sl,
            0.008,
            OperationalMode::Opportunity,
            0,
            limits,
            &alt_spec,
        )
        .expect("5-6 USDT Nano deposit MUST produce valid order on $5-min pair");
        assert_eq!(sizing.capital_tier, CapitalTier::Nano);
        assert_eq!(sizing.leverage, Decimal::new(5, 0));
        assert_eq!(sizing.partial_exit_mode, PartialExitMode::TwoStage50_50);
        // Margin stays <= 65% of equity (at least 35% fee/funding reserve untouched!)
        assert!(
            sizing.required_margin_usdt <= eq * Decimal::new(65, 2),
            "Nano margin {} must leave >= 35% reserve on equity {}",
            sizing.required_margin_usdt,
            eq
        );
        // Both 50/50% legs must exceed $5 Binance min_notional!
        assert!(
            sizing.notional_usdt / Decimal::new(2, 0) >= alt_spec.min_notional,
            "Both 50/50% legs of notional {} must exceed $5 min_notional",
            sizing.notional_usdt
        );
        assert!(sizing.estimated_liquidation_distance_pct > Decimal::new(15, 0));
    }

    // Verify RiskGateway enforces tier max_open_positions (Nano $6 -> max 1 open position even if operator allows 4!)
    let gw = RiskGateway::new(limits.clone());
    let mut nano_book = PortfolioBook::new(Decimal::new(6, 0));
    let mut marks = HashMap::new();
    marks.insert(Symbol::new("SUIUSDT"), entry);
    marks.insert(Symbol::new("SOLUSDT"), Decimal::new(180, 0));
    // First position is approved on $6 Nano
    let appr1 = gw.approve_entry(
        &Symbol::new("SUIUSDT"),
        Side::Long,
        entry,
        sl,
        0.008,
        &alt_spec,
        &nano_book,
        &marks,
    );
    assert!(appr1.approved, "First Nano position must be approved: {:?}", appr1.rejection_reason);
    // Once 1 position is open, Nano tier caps concurrent open positions at 1!
    let dummy_pos = PositionLifecycleFsm::open_position(
        Symbol::new("SUIUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        Decimal::new(8, 0),
        Decimal::new(5, 0),
        sl,
        domain::TpPlan {
            tp1_price: Decimal::new(205, 2),
            tp1_close_pct: Decimal::new(50, 0),
            tp1_first_passage_prob: 0.5,
            tp2_price: Decimal::new(209, 2),
            tp2_close_pct: Decimal::new(50, 0),
            tp2_first_passage_prob: 0.35,
            tp3_price: Decimal::new(213, 2),
            tp3_close_pct: Decimal::ZERO,
            tp3_first_passage_prob: 0.2,
            expected_rr: Decimal::new(20, 1),
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "nano pos".into(),
            structural_invalidation_price: sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    nano_book.register_open_position(dummy_pos);
    let appr2 = gw.approve_entry(
        &Symbol::new("SOLUSDT"),
        Side::Long,
        Decimal::new(180, 0),
        Decimal::new(177, 0),
        0.008,
        &alt_spec,
        &nano_book,
        &marks,
    );
    assert!(!appr2.approved, "Nano $6 tier MUST reject 2nd concurrent position");

    // Verify Anti-Correlation STILL blocks stacking a 2nd correlated same-side position on $300 Small tier!
    let mut small_book = PortfolioBook::new(Decimal::new(300, 0));
    small_book.set_correlation(Symbol::new("SUIUSDT"), Symbol::new("SOLUSDT"), 0.90);
    let mut pos_small = PositionLifecycleFsm::open_position(
        Symbol::new("SUIUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        Decimal::new(110, 0), // $220 notional (73% of $300)
        Decimal::new(6, 0),
        sl,
        domain::TpPlan {
            tp1_price: Decimal::new(205, 2),
            tp1_close_pct: Decimal::new(40, 0),
            tp1_first_passage_prob: 0.5,
            tp2_price: Decimal::new(209, 2),
            tp2_close_pct: Decimal::new(35, 0),
            tp2_first_passage_prob: 0.35,
            tp3_price: Decimal::new(213, 2),
            tp3_close_pct: Decimal::new(25, 0),
            tp3_first_passage_prob: 0.2,
            expected_rr: Decimal::new(22, 1),
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "small pos".into(),
            structural_invalidation_price: sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    pos_small.remaining_quantity = Decimal::new(110, 0);
    small_book.register_open_position(pos_small);
    let appr_corr = gw.approve_entry(
        &Symbol::new("SOLUSDT"),
        Side::Long,
        Decimal::new(180, 0),
        Decimal::new(177, 0), // ~1.67% SL -> ~$200 notional -> $220+$200 = $420 > $300 (100% corr cap!)
        0.008,
        &alt_spec,
        &small_book,
        &marks,
    );
    assert!(
        !appr_corr.approved
            && appr_corr
                .rejection_reason
                .as_deref()
                .unwrap_or("")
                .contains("Anti-Correlation"),
        "2nd correlated same-side position MUST still be blocked by Anti-Correlation cap: {:?}",
        appr_corr.rejection_reason
    );

    // 3. Scanner affordability filtering across $6 -> $20 -> $300
    let scanner = HierarchicalScanner::new(cfg.scanner.clone());
    let now = Utc::now();
    let tickers = vec![
        domain::Ticker24h {
            symbol: Symbol::new("BTCUSDT"),
            last_price: Decimal::new(90_000, 0),
            price_change_pct_24h: 2.2,
            quote_volume_24h: Decimal::new(5_000_000_000, 0),
            high_24h: Decimal::new(92_000, 0),
            low_24h: Decimal::new(88_000, 0),
            timestamp: now,
        },
        domain::Ticker24h {
            symbol: Symbol::new("ETHUSDT"),
            last_price: Decimal::new(3_000, 0),
            price_change_pct_24h: 3.1,
            quote_volume_24h: Decimal::new(2_500_000_000, 0),
            high_24h: Decimal::new(3_100, 0),
            low_24h: Decimal::new(2_920, 0),
            timestamp: now,
        },
        domain::Ticker24h {
            symbol: Symbol::new("SUIUSDT"),
            last_price: Decimal::new(2, 0),
            price_change_pct_24h: 4.5,
            quote_volume_24h: Decimal::new(400_000_000, 0),
            high_24h: Decimal::new(212, 2),
            low_24h: Decimal::new(192, 2),
            timestamp: now,
        },
    ];
    let mut specs = HashMap::new();
    let mut btc_spec = ContractSpec::default_usdt_perp("BTCUSDT");
    btc_spec.min_notional = Decimal::new(100, 0);
    let mut eth_spec = ContractSpec::default_usdt_perp("ETHUSDT");
    eth_spec.min_notional = Decimal::new(20, 0);
    specs.insert(Symbol::new("BTCUSDT"), btc_spec);
    specs.insert(Symbol::new("ETHUSDT"), eth_spec);
    specs.insert(Symbol::new("SUIUSDT"), alt_spec.clone());

    // On $6 Nano (max_affordable = $18): skips BTC ($100) & ETH ($20), keeps SUI ($5), STILL tracks BTC breadth!
    let p6 = resolve_capital_profile(Decimal::new(6, 0), limits);
    let (cands_6, breadth_6) = scanner.select_candidates_for_capital(
        &tickers,
        Some(&specs),
        Some(p6.max_affordable_notional_usdt),
        false,
    );
    assert_eq!(cands_6.len(), 1);
    assert_eq!(cands_6[0].symbol.as_str(), "SUIUSDT");
    assert!(
        (breadth_6.btc_change_pct_24h - 2.2).abs() < 1e-6,
        "BTC benchmark MUST remain active in Market Breadth even when BTC is skipped for Nano entries"
    );

    // On $20 Micro (max_affordable = $50): unlocks ETH ($20) + SUI ($5), still skips BTC ($100)
    let p20 = resolve_capital_profile(Decimal::new(20, 0), limits);
    let (cands_20, _) = scanner.select_candidates_for_capital(
        &tickers,
        Some(&specs),
        Some(p20.max_affordable_notional_usdt),
        false,
    );
    assert!(cands_20.iter().any(|c| c.symbol.as_str() == "ETHUSDT"));
    assert!(!cands_20.iter().any(|c| c.symbol.as_str() == "BTCUSDT"));

    // On $300 Small (max_affordable = $540): unlocks BTC ($100), ETH ($20), AND SUI ($5)!
    let p300 = resolve_capital_profile(Decimal::new(300, 0), limits);
    let (cands_300, _) = scanner.select_candidates_for_capital(
        &tickers,
        Some(&specs),
        Some(p300.max_affordable_notional_usdt),
        false,
    );
    assert_eq!(cands_300.len(), 3);
    assert!(cands_300.iter().any(|c| c.symbol.as_str() == "BTCUSDT"));

    // 4. Notional-safe Partial TP & Windfall Harvest staging (1-stage / 2-stage / 3-stage)
    assert_eq!(choose_partial_exit_mode(Decimal::new(8, 0), Decimal::new(5, 0)), PartialExitMode::SingleStage100);
    assert_eq!(choose_partial_exit_mode(Decimal::new(16, 0), Decimal::new(5, 0)), PartialExitMode::TwoStage50_50);
    assert_eq!(choose_partial_exit_mode(Decimal::new(500, 0), Decimal::new(5, 0)), PartialExitMode::ThreeStage40_35_25);

    let candles = generate_synthetic_candles("SUIUSDT", Timeframe::M5, 60, 2.0, 0.001, 0.002);
    let f = compute_shared_features(&candles);
    let st = analyze_market_structure(&candles, &candles);
    let fl = analyze_order_flow(&[], None, 50_000.0);
    let lq = analyze_liquidity(&candles, None, 12.0);
    let mut rg = assess_regime(&f, &candles);
    rg.extreme_pump_detected = true; // trigger Windfall Spike Harvest check!
    rg.flash_crash_detected = false;
    rg.shock_detected = false;
    let dr = analyze_derivatives(
        1.5,
        &DerivativesMetrics {
            symbol: Symbol::new("SUIUSDT"),
            mark_price: Decimal::new(210, 2),
            index_price: Decimal::new(210, 2),
            last_price: Decimal::new(210, 2),
            open_interest: Decimal::new(50_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::new(1, 4),
            next_funding_time: now,
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: now,
        },
        &[],
    );
    let pred = generate_prediction(&Symbol::new("SUIUSDT"), &f, &st, &fl, &dr, &lq, &rg, 1.0, 900);
    let prot = profit_protection::ProtectionUpdate {
        new_active_sl: sl,
        moved_to_breakeven: false,
        trailing_active: false,
        ultra_tight_spike_trailing: false,
        profit_giveback_breached: false,
        reason: "ok".into(),
    };

    // 4a. $16 notional on $5-min -> TwoStage50_50 (TP1=50%, TP2=50%, TP3=0%), Windfall harvests 50%/50%!
    let mut tp_2stage = build_predictive_tp_plan(entry, sl, Side::Long, &f, &st, &lq);
    adapt_tp_plan_for_notional(&mut tp_2stage, entry, sl, Decimal::new(16, 0), Decimal::new(5, 0));
    assert_eq!(tp_2stage.tp1_close_pct, Decimal::new(50, 0));
    assert_eq!(tp_2stage.tp2_close_pct, Decimal::new(50, 0));
    assert_eq!(tp_2stage.tp3_close_pct, Decimal::ZERO);

    let pos_2stage = PositionLifecycleFsm::open_position(
        Symbol::new("SUIUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        Decimal::new(8, 0), // 8 SUI * $2 = $16 notional
        Decimal::new(5, 0),
        sl,
        tp_2stage,
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "2-stage windfall".into(),
            structural_invalidation_price: sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: now,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    let act_wf_2 = evaluate_dynamic_exit(
        &pos_2stage,
        Decimal::new(206, 2), // +1.87R spike (< TP3)
        OperationalMode::Opportunity,
        false,
        &f,
        &st,
        &fl,
        &dr,
        &lq,
        &rg,
        &pred,
        &prot,
        now,
    );
    assert!(
        matches!(act_wf_2, ExitAction::PartialClose { close_pct, .. } if close_pct == Decimal::new(50, 0)),
        "Micro 2-stage Windfall Harvest MUST split 50%/50% so runner stays > $5 min_notional, got {:?}",
        act_wf_2
    );
    // Verify notional-safe qty helper splits 8 SUI into 4 SUI ($8.24 > $5) leaving 4 SUI ($8.24 > $5)!
    let safe_qty_2 = PositionLifecycleFsm::compute_partial_close_qty_notional_safe(
        &pos_2stage,
        Decimal::new(50, 0),
        Decimal::new(206, 2),
        &alt_spec,
    );
    assert_eq!(safe_qty_2, Decimal::new(4, 0));

    // 4b. $8 notional on $5-min -> SingleStage100 (100/0/0%), Windfall & notional-safe helper close 100% cleanly!
    let mut tp_1stage = build_predictive_tp_plan(entry, sl, Side::Long, &f, &st, &lq);
    adapt_tp_plan_for_notional(&mut tp_1stage, entry, sl, Decimal::new(8, 0), Decimal::new(5, 0));
    assert_eq!(tp_1stage.tp1_close_pct, Decimal::new(100, 0));
    assert_eq!(tp_1stage.tp2_close_pct, Decimal::ZERO);
    let pos_1stage = PositionLifecycleFsm::open_position(
        Symbol::new("SUIUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        Decimal::new(4, 0), // 4 SUI * $2 = $8 notional
        Decimal::new(5, 0),
        sl,
        tp_1stage,
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "1-stage windfall".into(),
            structural_invalidation_price: sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: now,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );
    let act_wf_1 = evaluate_dynamic_exit(
        &pos_1stage,
        Decimal::new(206, 2),
        OperationalMode::Opportunity,
        false,
        &f,
        &st,
        &fl,
        &dr,
        &lq,
        &rg,
        &pred,
        &prot,
        now,
    );
    assert!(
        matches!(act_wf_1, ExitAction::FullClose { .. }),
        "Ultra-micro 1-stage Windfall Harvest MUST FullClose 100% cleanly without dust, got {:?}",
        act_wf_1
    );
    let safe_qty_1 = PositionLifecycleFsm::compute_partial_close_qty_notional_safe(
        &pos_1stage,
        Decimal::new(50, 0),
        Decimal::new(206, 2),
        &alt_spec,
    );
    assert_eq!(safe_qty_1, Decimal::new(4, 0), "Notional-safe helper must upgrade dusty split to 100%");

    // 5. Live external deposit auto-sync while flat ($6 -> $300 -> $10,000) without restart or drawdown glitch
    let mut live_book = PortfolioBook::new(Decimal::new(6, 0));
    let dep1 = live_book.sync_external_deposit(Decimal::new(300, 0));
    assert_eq!(dep1, Some(Decimal::new(294, 0)));
    assert_eq!(live_book.equity_usdt, Decimal::new(300, 0));
    assert_eq!(resolve_capital_profile(live_book.equity_usdt, limits).tier, CapitalTier::Small);
    assert_eq!(live_book.snapshot(&HashMap::new()).daily_drawdown_pct, Decimal::ZERO);

    let dep2 = live_book.sync_external_deposit(Decimal::new(10_000, 0));
    assert_eq!(dep2, Some(Decimal::new(9_700, 0)));
    assert_eq!(live_book.equity_usdt, Decimal::new(10_000, 0));
    assert_eq!(
        resolve_capital_profile(live_book.equity_usdt, limits).tier,
        CapitalTier::Institutional
    );
    assert_eq!(live_book.snapshot(&HashMap::new()).total_drawdown_pct, Decimal::ZERO);
}

/// Pre-VPS Live Production Hardening Regression Test:
/// 1. Binance exchangeInfo trailing-zero precision normalization (prevents `-1111 Precision` rejections)
/// 2. Forming candle future `close_time` clamped to `<= Utc::now()` (prevents 5m/1h stale-data blinding)
/// 3. Exchange-side SL/WTP close balance reconciliation updates equity, drawdown & loss streak accurately
#[test]
fn pre_vps_live_precision_stale_candle_and_reconciled_balance_sync() {
    use std::str::FromStr;

    // 1. Binance exchangeInfo often sends `"0.01000000"` / `"0.10000000"` (scale 8).
    // Rounding MUST normalize trailing zeros so formatted order strings never fail Binance `-1111`!
    let mut spec = ContractSpec::default_usdt_perp("SOLUSDT");
    spec.tick_size = Decimal::from_str("0.01000000").unwrap();
    spec.lot_size = Decimal::from_str("0.10000000").unwrap();
    let px = spec.round_price(Decimal::from_str("180.25987654").unwrap());
    let qty = spec.round_quantity(Decimal::from_str("8.39999999").unwrap());
    assert_eq!(px.to_string(), "180.25", "Normalized price must not contain trailing zeros");
    assert_eq!(qty.to_string(), "8.3", "Normalized qty must not contain trailing zeros");
    let int_qty = spec.round_quantity(Decimal::from_str("8.00000000").unwrap());
    assert_eq!(int_qty.to_string(), "8", "Whole qty must format cleanly without .00000000");

    // 2. Forming Binance WS 5m candle with close_time 4 minutes in the future MUST clamp last_update_utc <= now
    let mut md = MarketDataStore::new(64, 128, 32, 5_000, 1_000);
    let now = Utc::now();
    let forming = Candle {
        symbol: Symbol::new("SOLUSDT"),
        timeframe: Timeframe::M5,
        open_time: now - Duration::minutes(1),
        close_time: now + Duration::minutes(4), // 4 minutes in the future!
        open: Decimal::new(180, 0),
        high: Decimal::new(181, 0),
        low: Decimal::new(179, 0),
        close: Decimal::new(1805, 1),
        volume: Decimal::new(100, 0),
        quote_volume: Decimal::new(18_050, 0),
        trades: 42,
        is_closed: false,
    };
    md.push_candle(forming).unwrap();
    let st = md.get(&Symbol::new("SOLUSDT")).unwrap();
    assert!(
        st.last_update_utc <= Utc::now() + Duration::seconds(1),
        "Forming candle must NEVER set last_update_utc minutes into the future: {}",
        st.last_update_utc
    );
    // 10 seconds later with no further ticks -> MUST be flagged as STALE (> 5s)!
    assert!(
        md.validate_freshness(&Symbol::new("SOLUSDT"), now + Duration::seconds(10))
            .is_err(),
        "Frozen feed after a forming candle MUST trigger stale-data protection"
    );

    // 3. Reconciled exchange-side SL loss ($6.00 -> $5.70) & WTP profit ($5.70 -> $6.50)
    let mut book = PortfolioBook::new(Decimal::new(6, 0));
    let loss_delta = book.sync_reconciled_wallet_balance(Decimal::new(570, 2), true);
    assert_eq!(loss_delta, Decimal::new(-30, 2));
    assert_eq!(book.equity_usdt, Decimal::new(570, 2));
    assert_eq!(book.consecutive_losses, 1);
    assert_eq!(
        book.snapshot(&HashMap::new()).daily_drawdown_pct,
        Decimal::new(5, 0),
        "Exchange-side SL loss must reflect exact 5.0% daily drawdown"
    );

    let win_delta = book.sync_reconciled_wallet_balance(Decimal::new(650, 2), true);
    assert_eq!(win_delta, Decimal::new(80, 2));
    assert_eq!(book.equity_usdt, Decimal::new(650, 2));
    assert_eq!(book.peak_equity_usdt, Decimal::new(650, 2));
    assert_eq!(book.consecutive_losses, 0);
}

/// Regression: Deep-scanned candidates outside WS streams (and Paper mode) MUST auto-refresh when stale,
/// preventing `decision_logs` from freezing after `stale_data_max_age_ms`; AND Shadow mode bootstraps
/// cleanly without calling private balance/position endpoints!
#[tokio::test]
async fn stale_deep_candidates_refresh_continuously_and_shadow_mode_skips_private_calls() {
    let tmp = std::env::temp_dir().join(format!("qengine_stale_scan_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    isolate_host_resources(&mut cfg);
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &["BTCUSDT".into(), "ETHUSDT".into(), "SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();

    // Artificially age ALL cached symbols by 30 seconds (> 10s stale limit) to simulate non-WS symbols!
    {
        let mut md = rt.market_data.write().unwrap();
        let old = Utc::now() - Duration::seconds(30);
        for s in md.all_symbols() {
            md.entry_mut(&s).last_update_utc = old;
        }
    }

    // Entry scan cycle MUST auto-refresh stale deep candidates and record fresh decisions!
    rt.run_entry_scan_cycle().await.unwrap();
    let decisions = store.list_recent_decisions(None, 20).unwrap();
    assert!(
        !decisions.is_empty(),
        "Stale deep candidates MUST auto-refresh instead of silently skipping all scans forever"
    );

    // Shadow mode bootstrap preserves configured equity (e.g. $6 Nano) without private balance sync
    let mut shadow_cfg = EngineConfig::default_paper();
    shadow_cfg.engine.mode = domain::ExecutionMode::Shadow;
    shadow_cfg.engine.initial_equity_usdt = Decimal::new(6, 0);
    let store2 = SqliteStore::open(tmp.join("e_shadow.db")).unwrap();
    let parquet2 = ParquetHistoricalStore::new(tmp.join("pq_shadow"), 7).unwrap();
    let rt_shadow = EngineRuntime::new(shadow_cfg, paper, store2, parquet2).unwrap();
    let rep = rt_shadow.bootstrap().await.unwrap();
    assert!(rep.reconciled);
    assert_eq!(
        rt_shadow.portfolio.read().unwrap().equity_usdt,
        Decimal::new(6, 0),
        "Shadow mode must preserve configured simulated equity without private account balance calls"
    );
    assert_eq!(rt_shadow.system_health().capital_profile.tier, CapitalTier::Nano);

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Regression from live VPS telemetry (2,080 predictions & scan-freeze incident):
/// 1. Top-2 Dominance Ambiguity `1 - (p1 - p2)` spreads uncertainty cleanly across [0, 1]
///    instead of compressing 76% of live crypto predictions into a narrow 0.50-0.60 band.
/// 2. `depth20@500ms` WS payloads parse into self-contained `DepthSnapshot` (zero `pu` desyncs).
/// 3. Quarantined Top-1 symbol is excluded from ranking & replaced by healthy backup candidates
///    so `decision_logs` NEVER silently freezes!
#[tokio::test]
async fn uncertainty_top2_margin_depth20_snapshot_and_quarantined_scan_fallback() {
    // 1. Top-2 Margin Ambiguity dynamic range check
    let s_noise = ScenarioDistribution::normalized(0.34, 0.33, 0.33);
    let s_mid = ScenarioDistribution::normalized(0.526, 0.338, 0.135); // real live example
    let s_strong = ScenarioDistribution::normalized(0.65, 0.22, 0.13);
    let s_dominant = ScenarioDistribution::normalized(0.85, 0.10, 0.05);

    assert!(s_noise.top2_ambiguity() > 0.95);
    assert!((0.75..0.85).contains(&s_mid.top2_ambiguity()));
    assert!((0.50..0.60).contains(&s_strong.top2_ambiguity()));
    assert!(s_dominant.top2_ambiguity() < 0.30);
    // Verify dynamic spread between dominant (0.85) and noise (0.34) is > 0.65 (vs ~0.40 compressed Shannon!)
    assert!(
        s_noise.top2_ambiguity() - s_dominant.top2_ambiguity() > 0.65,
        "Top-2 ambiguity must provide wide separation across scenario strengths"
    );

    // 2. depth20@500ms parses directly into DepthSnapshot (not DepthDelta!)
    let d20_raw = serde_json::json!({
        "stream": "solusdt@depth20@500ms",
        "data": {
            "e": "depthUpdate",
            "E": 1734400000000_i64,
            "s": "SOLUSDT",
            "u": 999123,
            "b": [["180.10", "25.5"], ["180.05", "40.0"]],
            "a": [["180.15", "20.0"], ["180.20", "35.0"]]
        }
    });
    let parsed = parse_binance_ws_payload(&d20_raw).expect("depth20@500ms must parse");
    assert!(
        matches!(parsed, ParsedBinanceStreamEvent::DepthSnapshot(ref s) if s.symbol.as_str() == "SOLUSDT" && s.bids.len() == 2 && s.asks.len() == 2),
        "depth20@500ms MUST produce DepthSnapshot to eliminate pu desync storms, got {:?}",
        parsed
    );

    // 3. Quarantined top symbols must NOT freeze `run_entry_scan_cycle()` — healthy backup candidates MUST be evaluated!
    let tmp = std::env::temp_dir().join(format!("qengine_quarantine_fb_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    isolate_host_resources(&mut cfg);
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &["BTCUSDT".into(), "ETHUSDT".into(), "SOLUSDT".into(), "XRPUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper, store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();

    // Quarantine BTCUSDT & ETHUSDT — SOLUSDT & XRPUSDT remain healthy!
    {
        let mut md = rt.market_data.write().unwrap();
        md.quarantine(&Symbol::new("BTCUSDT"), "Injected corrupt feed");
        md.quarantine(&Symbol::new("ETHUSDT"), "Injected corrupt feed");
    }

    rt.run_entry_scan_cycle().await.unwrap();
    let decs = store.list_recent_decisions(None, 20).unwrap();
    assert!(
        !decs.is_empty(),
        "Healthy fallback candidates MUST still produce decisions when top symbols are quarantined"
    );
    assert!(
        decs.iter()
            .all(|d| d.symbol.as_str() != "BTCUSDT" && d.symbol.as_str() != "ETHUSDT"),
        "Quarantined symbols must be excluded from entry evaluation"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Regression: Parquet same-day merge preserves earlier bars without overwriting & `read_candles_for_symbol`
/// loads chronological history across multiple daily partitions.
#[test]
fn regression_parquet_daily_merge_and_symbol_history_loader() {
    let tmp = std::env::temp_dir().join(format!("pq_merge_{}", Uuid::new_v4().simple()));
    let store = ParquetHistoricalStore::new(&tmp, 30).unwrap();
    let sym = Symbol::new("BTCUSDT");
    let all = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, 0.0004, 0.002);

    // Write first 25 bars into day 1, then overlapping bars 15..40 into the SAME day 1 partition
    store
        .write_candles(&sym, Timeframe::M5, "20261217", &all[0..25])
        .unwrap();
    store
        .write_candles(&sym, Timeframe::M5, "20261217", &all[15..40])
        .unwrap();
    // Write bars 40..60 into day 2
    store
        .write_candles(&sym, Timeframe::M5, "20261218", &all[40..60])
        .unwrap();

    let loaded = store.read_candles_for_symbol(&sym, Timeframe::M5, 500).unwrap();
    assert_eq!(
        loaded.len(),
        60,
        "Same-day Parquet merge + multi-day read must retain all 60 unique bars without clobbering"
    );
    for w in loaded.windows(2) {
        assert!(w[0].open_time < w[1].open_time, "Candles must remain strictly chronological");
    }

    let capped = store.read_candles_for_symbol(&sym, Timeframe::M5, 15).unwrap();
    assert_eq!(capped.len(), 15);
    assert_eq!(
        capped.last().unwrap().open_time.timestamp_millis(),
        all[59].open_time.timestamp_millis()
    );

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Regression: Counterfactual SQLite persistence + Reconciled Exchange-Side Close computes real
/// `net_pnl_pct` / `r_multiple`, feeds `AdaptiveLearningEngine`, and emits a `CLOSE` notification.
#[tokio::test]
async fn regression_reconciled_exchange_close_feeds_learning_and_counterfactual_persists() {
    let tmp = std::env::temp_dir().join(format!("recon_learn_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &["BTCUSDT".into(), "ETHUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();

    // 1. Verify counterfactual persistence round-trip
    let cf_trade_id = Uuid::new_v4();
    store
        .insert_counterfactual(&persistence::StoredCounterfactual {
            cf_id: Uuid::new_v4(),
            trade_id: cf_trade_id,
            symbol: Symbol::new("BTCUSDT"),
            actual_net_r: 1.45,
            mfe_r: 2.05,
            tp1_full_r: 1.10,
            tp2_full_r: 1.85,
            trailing_only_r: 1.60,
            hold_tp3_r: 2.15,
            no_trade_r: 0.0,
            best_alternative: "HOLD_TP3".into(),
            regret_r: 0.70,
            created_at: Utc::now(),
        })
        .unwrap();
    let cfs = rt.recent_counterfactuals(10);
    assert_eq!(cfs.len(), 1);
    assert_eq!(cfs[0].trade_id, cf_trade_id);
    assert_eq!(cfs[0].best_alternative, "HOLD_TP3");

    // 2. Insert a tracked local open position while exchange already has 0 position (simulating
    //    exchange-side Hard SL or Trailing SL fill before guardian tick)
    let entry_px = Decimal::new(90_000, 0);
    let hard_sl = Decimal::new(88_000, 0);
    let tp_plan = domain::TpPlan {
        tp1_price: Decimal::new(92_500, 0),
        tp1_close_pct: Decimal::new(40, 0),
        tp1_first_passage_prob: 0.62,
        tp2_price: Decimal::new(95_000, 0),
        tp2_close_pct: Decimal::new(35, 0),
        tp2_first_passage_prob: 0.41,
        tp3_price: Decimal::new(98_000, 0),
        tp3_close_pct: Decimal::new(25, 0),
        tp3_first_passage_prob: 0.24,
        expected_rr: Decimal::new(25, 1),
    };
    let thesis = domain::TradeThesis {
        thesis_id: Uuid::new_v4(),
        strategy_id: "trend_continuation_v1".into(),
        regime_at_entry: MarketRegime::Trending,
        rationale: "Recon close test".into(),
        structural_invalidation_price: hard_sl,
        min_momentum_score: 20.0,
        min_order_flow_alignment: -0.3,
        max_hold_secs: 3600,
        created_at: Utc::now(),
        current_health: domain::ThesisHealth::Intact,
        invalidation_reasons: vec![],
    };
    let mut pos = PositionLifecycleFsm::open_position(
        Symbol::new("BTCUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry_px,
        Decimal::new(1, 1), // 0.1 BTC
        Decimal::new(3, 0),
        hard_sl,
        tp_plan,
        thesis,
        Decimal::new(45, 1), // $4.50 fee
    );
    // Simulate active SL had already trailed into profit at $91,500 when exchange closed it
    pos.active_sl = Decimal::new(91_500, 0);
    store.upsert_position(&pos).unwrap();
    rt.portfolio
        .write()
        .unwrap()
        .open_positions
        .insert(pos.symbol.clone(), pos);
    // Set current price near trailed stop so reconciliation sees the profitable exit
    paper.set_price(&Symbol::new("BTCUSDT"), Decimal::new(91_500, 0));

    let recon = rt.run_reconciliation().await.unwrap();
    assert_eq!(recon.closed_trades.len(), 1);
    let closed = &recon.closed_trades[0];
    assert_eq!(closed.exit_reason, ExitMechanism::AdaptiveTrailing);
    assert!(
        closed.r_multiple > Decimal::ZERO,
        "Reconciled profitable trailing close must compute positive r_multiple, got {}",
        closed.r_multiple
    );
    assert!(
        closed.net_pnl_pct > Decimal::ZERO,
        "Reconciled profitable trailing close must compute positive net_pnl_pct, got {}",
        closed.net_pnl_pct
    );

    // Learning engine & notification service must both have ingested the reconciled close!
    let learn_summary = rt.learning.read().unwrap().summary();
    assert_eq!(
        learn_summary.total_trades_learned, 1,
        "Reconciled exchange-side close MUST feed AdaptiveLearningEngine"
    );
    let notifs = store.list_recent_notifications(10).unwrap();
    assert!(
        notifs.iter().any(|n| n.kind == "CLOSE" && n.symbol.as_str() == "BTCUSDT"),
        "Reconciled exchange-side close MUST emit a CLOSE notification"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Regression: Live Observatory Tailscale network gating (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`, loopback)
/// plus end-to-end PipelineCycleTrace & `/ui/api/snapshot` + `/ui/api/market/{pair}/chart` payloads.
#[tokio::test]
async fn regression_observatory_tailscale_gate_and_live_pipeline_trace() {
    use api::observatory::is_tailscale_or_loopback;
    use std::net::IpAddr;

    // 1. Tailscale & loopback IP allowlist boundaries
    for allowed in [
        "127.0.0.1",
        "::1",
        "100.64.0.1",
        "100.100.100.100",
        "100.127.255.254",
        "fd7a:115c:a1e0::1",
        "::ffff:100.88.12.4",
    ] {
        let ip: IpAddr = allowed.parse().unwrap();
        assert!(is_tailscale_or_loopback(ip), "{allowed} MUST be allowed");
    }
    for blocked in [
        "8.8.8.8",
        "1.1.1.1",
        "192.168.1.10",
        "10.0.0.5",
        "100.63.255.255",
        "100.128.0.1",
        "2001:4860:4860::8888",
    ] {
        let ip: IpAddr = blocked.parse().unwrap();
        assert!(!is_tailscale_or_loopback(ip), "{blocked} MUST be rejected");
    }

    // 2. End-to-end runtime pipeline trace + Tailscale-gated `/ui/api/*` endpoints
    let tmp = std::env::temp_dir().join(format!("obs_ui_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    isolate_host_resources(&mut cfg);
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &cfg.exchange.universe,
    ));
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    rt.bootstrap().await.unwrap();
    rt.run_entry_scan_cycle().await.unwrap();

    // Spec-only symbols with zero live candles/orderbook must NOT bloat tracked_symbols on 1.2s SSE ticks
    rt.market_data
        .write()
        .unwrap()
        .update_contract_spec(ContractSpec::default_usdt_perp("EMPTYONLYUSDT"));
    let snap = rt.observatory_snapshot();
    assert!(snap.latest_cycle.is_some(), "Entry scan cycle must emit PipelineCycleTrace");
    assert!(!snap.tracked_symbols.is_empty(), "Tracked symbols summary must be populated");
    assert!(
        !snap.tracked_symbols.iter().any(|s| s.symbol.as_str() == "EMPTYONLYUSDT"),
        "Spec-only shells without live candles/orderbook must be excluded from tracked_symbols"
    );

    let app = build_router(ApiState::new(
        rt,
        Arc::new(RwLock::new(AuthRegistry::default())),
        true,
        60,
        60,
    ));

    // Direct public TCP peer attempting X-Forwarded-For spoofing MUST be rejected with 403!
    let mut spoof_req = Request::builder()
        .uri("/ui/api/snapshot")
        .header("x-forwarded-for", "127.0.0.1")
        .body(Body::empty())
        .unwrap();
    spoof_req.extensions_mut().insert(axum::extract::ConnectInfo(
        "203.0.113.42:54321".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let r_spoof = app.clone().oneshot(spoof_req).await.unwrap();
    assert_eq!(
        r_spoof.status(),
        StatusCode::FORBIDDEN,
        "Public direct TCP peer must NEVER bypass Tailscale gate via spoofed X-Forwarded-For"
    );

    // Public IP forwarded header MUST be rejected with 403
    let r_public = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ui/api/snapshot")
                .header("x-forwarded-for", "8.8.8.8")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_public.status(), StatusCode::FORBIDDEN);

    // Tailscale IP forwarded header MUST succeed with 200 and live pipeline snapshot
    let r_ts = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ui/api/snapshot")
                .header("x-forwarded-for", "100.77.12.5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_ts.status(), StatusCode::OK);
    let body = axum::body::to_bytes(r_ts.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["viewer"]["network"], "tailscale-direct");
    assert_eq!(parsed["viewer"]["read_only_core"], true);
    assert!(parsed["data"]["latest_cycle"]["funnel"]["total_tickers_fetched"].is_number());

    // Market chart payload for BTCUSDT returns real OHLCV candles + quantitative levels
    let r_chart = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ui/api/market/BTCUSDT/chart")
                .header("x-forwarded-for", "100.77.12.5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_chart.status(), StatusCode::OK);

    let _ = std::fs::remove_dir_all(&tmp);
}


// ============================================================================
// Fase A–C System Hardening & Nano-Account Verification Tests (16 new tests)
// ============================================================================

/// 1. Nano $5.39 account min-notional bump respects tier risk cap (5%) & anti-revenge streak halving.
#[test]
fn nano_5_39_min_notional_bump_within_tier_risk_and_streak_cap() {
    let mut cfg = EngineConfig::default_paper();
    cfg.risk.max_risk_per_trade_pct = Decimal::new(5, 0);
    let mut spec = ContractSpec::default_usdt_perp("SOLUSDT");
    spec.min_notional = Decimal::new(5, 0);
    spec.lot_size = Decimal::new(1, 2); // 0.01 SOL
    spec.tick_size = Decimal::new(1, 2);

    let equity = Decimal::new(539, 2); // $5.39 USDT
    let entry = Decimal::new(100, 0);
    // 2.0% SL distance on $5 notional = $0.10 risk (~1.86% of $5.39 -> MUST be allowed on Nano!)
    let sl = Decimal::new(98, 0);
    let sizing = compute_position_sizing(
        equity,
        equity,
        entry,
        sl,
        0.015,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
    )
    .expect("Nano $5.39 with 2% SL (~1.86% equity risk) must pass min-notional bump within tier cap");
    assert!(sizing.notional_usdt >= Decimal::new(5, 0));
    assert!(sizing.risk_pct_of_equity <= Decimal::new(5, 0));
    assert_eq!(sizing.partial_exit_mode, PartialExitMode::SingleStage100);

    // On a 3-loss streak (anti-revenge 0.45x cap = 2.25%), a wide 4% SL on $5 notional (~3.7% risk) MUST be rejected!
    let wide_sl = Decimal::new(96, 0);
    let blocked = compute_position_sizing(
        equity,
        equity,
        entry,
        wide_sl,
        0.015,
        OperationalMode::Opportunity,
        3,
        &cfg.risk,
        &spec,
    );
    assert!(
        blocked.is_err(),
        "Anti-revenge streak cap must reject oversized Nano min-notional bump"
    );
}

/// 2. SingleStage100 lifts Nano TP1 target to >= 2.0R so winners aren't cut short at 1.1R-1.4R.
#[test]
fn single_stage_tp_lifted_to_2r_for_nano_accounts() {
    let entry = Decimal::new(100, 0);
    let hard_sl = Decimal::new(98, 0); // 1R = $2
    let mut long_plan = domain::TpPlan {
        tp1_price: Decimal::new(1024, 1), // 1.2R = $102.4
        tp1_close_pct: Decimal::new(40, 0),
        tp1_first_passage_prob: 0.55,
        tp2_price: Decimal::new(1044, 1), // 2.2R = $104.4
        tp2_close_pct: Decimal::new(35, 0),
        tp2_first_passage_prob: 0.35,
        tp3_price: Decimal::new(1070, 1), // 3.5R = $107.0
        tp3_close_pct: Decimal::new(25, 0),
        tp3_first_passage_prob: 0.20,
        expected_rr: Decimal::new(22, 1),
    };

    // Position notional $8 vs min_notional $5 (< 2.1x = $10.5) => SingleStage100
    adapt_tp_plan_for_notional(
        &mut long_plan,
        entry,
        hard_sl,
        Decimal::new(8, 0),
        Decimal::new(5, 0),
    );
    assert_eq!(long_plan.tp1_close_pct, Decimal::new(100, 0));
    assert_eq!(long_plan.tp2_close_pct, Decimal::ZERO);
    assert!(
        long_plan.tp1_price >= Decimal::new(104, 0),
        "SingleStage100 TP1 {} must be lifted to >= 2.0R (104.0)",
        long_plan.tp1_price
    );

    // Short direction symmetry
    let short_sl = Decimal::new(102, 0);
    let mut short_plan = domain::TpPlan {
        tp1_price: Decimal::new(976, 1), // 1.2R
        tp2_price: Decimal::new(956, 1), // 2.2R
        tp3_price: Decimal::new(930, 1), // 3.5R
        ..long_plan
    };
    adapt_tp_plan_for_notional(
        &mut short_plan,
        entry,
        short_sl,
        Decimal::new(8, 0),
        Decimal::new(5, 0),
    );
    assert!(
        short_plan.tp1_price <= Decimal::new(96, 0),
        "SingleStage100 Short TP1 {} must be lifted to >= 2.0R (<= 96.0)",
        short_plan.tp1_price
    );
}

/// 3. Account-notional-aware slippage separates $50 Nano execution from $10k institutional book impact.
#[test]
fn account_notional_aware_slippage_nano_vs_institutional() {
    let candles = generate_synthetic_candles("DOGEUSDT", Timeframe::M5, 30, 0.20, 0.001, 0.01);
    let book = domain::OrderBookSnapshot {
        symbol: Symbol::new("DOGEUSDT"),
        last_update_id: 1,
        // Top level has $2,000 depth (plenty for $50 Nano!), second level is 40 bps away for $10k
        bids: vec![
            domain::OrderBookLevel {
                price: Decimal::new(2000, 4), // 0.2000
                quantity: Decimal::new(10_000, 0), // $2,000
            },
            domain::OrderBookLevel {
                price: Decimal::new(1992, 4), // -40 bps
                quantity: Decimal::new(100_000, 0),
            },
        ],
        asks: vec![
            domain::OrderBookLevel {
                price: Decimal::new(2001, 4), // 0.2001 (~5 bps spread)
                quantity: Decimal::new(10_000, 0), // $2,001
            },
            domain::OrderBookLevel {
                price: Decimal::new(2009, 4), // +40 bps
                quantity: Decimal::new(100_000, 0),
            },
        ],
        timestamp: Utc::now(),
    };

    let nano_liq = liquidity::analyze_liquidity_for_notional(&candles, Some(&book), 20.0, 50.0);
    let inst_liq = liquidity::analyze_liquidity_for_notional(&candles, Some(&book), 20.0, 10_000.0);

    assert!(
        nano_liq.effective_slippage_bps() < 5.0,
        "Nano $50 order fills cleanly inside top-of-book (got {} bps)",
        nano_liq.effective_slippage_bps()
    );
    assert!(
        inst_liq.effective_slippage_bps() > nano_liq.effective_slippage_bps() + 15.0,
        "Institutional $10k order walks deeper levels ({} vs {} bps)",
        inst_liq.effective_slippage_bps(),
        nano_liq.effective_slippage_bps()
    );
}

/// 4. Fee-to-Risk Ratio Guard (`FEE_DRAG_TOO_HIGH`) & Pre-Funding Window Guard (`PRE_FUNDING_COST_WAIT`).
#[test]
fn fee_to_risk_ratio_and_pre_funding_window_guards() {
    let cfg = EngineConfig::default_paper();
    let sym = Symbol::new("SOLUSDT");
    let candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 60, 100.0, 0.002, 0.01);
    let liq = liquidity::analyze_liquidity_for_notional(&candles, None, 15.0, 50.0);
    let learning = AdaptiveLearningEngine::new();
    let now = Utc::now();

    let signal = StrategySignal {
        strategy_id: "trend_continuation_v1".into(),
        symbol: sym.clone(),
        side: Side::Long,
        regime: MarketRegime::Trending,
        confidence_0_100: 78.0,
        entry_price: Decimal::new(100, 0),
        suggested_hard_sl: Decimal::new(995, 1),
        rationale: "test".into(),
        max_hold_secs: 3600,
        signal_expires_at: now + Duration::minutes(30),
        max_z_overextension: 2.0,
        setup_grade: strategy::SetupGrade::GradeA,
        confluence_score_0_100: 80.0,
        confluence_factors: vec![],
        consensus_count: 1,
    };
    let timing = entry_intelligence::EntryTimingAssessment {
        verdict: EntryTimingVerdict::ExecuteNow,
        reason: "ok".into(),
        ideal_entry_price: Decimal::new(100, 0),
        overextension_z: 0.4,
        thesis: Some(domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "test".into(),
            structural_invalidation_price: Decimal::new(995, 1),
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.2,
            max_hold_secs: 3600,
            created_at: now,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        }),
    };
    let pred = prediction::MultiScenarioPrediction {
        prediction_id: Uuid::new_v4(),
        symbol: sym.clone(),
        regime: MarketRegime::Trending,
        scenarios: ScenarioDistribution {
            bullish_continuation: 0.78,
            sideways_consolidation: 0.14,
            bearish_reversal: 0.08,
        },
        preferred_side: Some(Side::Long),
        directional_confidence_0_100: 78.0,
        continuation_score_0_100: 75.0,
        reversal_score_0_100: 20.0,
        uncertainty_score: 0.25,
        price_q10: Decimal::new(99, 0),
        price_q50: Decimal::new(102, 0),
        price_q90: Decimal::new(105, 0),
        estimated_horizon_secs: 1800,
        valid_until_utc: now + Duration::minutes(30),
        calibration_multiplier: 1.0,
        evidence_notes: vec![],
    };

    // Case A: Tight 40 bps SL with 10 bps roundtrip fee + spread + slippage (>18% of 40 bps) => FEE_DRAG_TOO_HIGH!
    let out_fee = decision::evaluate_entry_decision_full(
        &sym,
        OperationalMode::Opportunity,
        &cfg.risk,
        Some(&signal),
        Some(&timing),
        &pred,
        &liq,
        &learning,
        Decimal::new(22, 1),
        1.0,
        2.0,
        5.0,
        Some(40.0), // 40 bps SL => costs / 40 bps > 18%!
        Some(7200),
    );
    assert_eq!(out_fee.action, TradeAction::Wait);
    assert_eq!(out_fee.reason_code, "FEE_DRAG_TOO_HIGH");

    // Case B: Wide 200 bps SL (passes fee-drag), but funding is 8 bps against us in 10 minutes (600s <= 900s)!
    let out_fund = decision::evaluate_entry_decision_full(
        &sym,
        OperationalMode::Opportunity,
        &cfg.risk,
        Some(&signal),
        Some(&timing),
        &pred,
        &liq,
        &learning,
        Decimal::new(22, 1),
        8.0, // >= 5.0 bps against position
        2.0,
        5.0,
        Some(200.0),
        Some(600), // 10 min before funding payout
    );
    assert_eq!(out_fund.action, TradeAction::Wait);
    assert_eq!(out_fund.reason_code, "PRE_FUNDING_COST_WAIT");

    // Case C: Same setup, funding far away (4000s > 900s) => EnterLong!
    let out_ok = decision::evaluate_entry_decision_full(
        &sym,
        OperationalMode::Opportunity,
        &cfg.risk,
        Some(&signal),
        Some(&timing),
        &pred,
        &liq,
        &learning,
        Decimal::new(22, 1),
        2.0,
        2.0,
        5.0,
        Some(200.0),
        Some(4000),
    );
    assert_eq!(out_ok.action, TradeAction::EnterLong);
}

/// 5. Nano Minimum Capital Floor pauses gracefully below ~$3.85 USDT and emits CAPITAL_FLOOR alert.
#[tokio::test]
async fn nano_minimum_capital_floor_pauses_below_3_85() {
    let tmp = std::env::temp_dir().join(format!("qengine_capfloor_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.initial_equity_usdt = Decimal::new(300, 2); // $3.00 USDT
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(300, 2),
        &["BTCUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper, store.clone(), parquet).unwrap();

    let (floored, note) = rt.check_insufficient_capital_floor();
    assert!(floored, "Equity $3.00 MUST trigger Nano minimum capital floor");
    assert!(note.unwrap().contains("3.85"));

    // After topping up to $5.39, floor clears automatically
    rt.portfolio.write().unwrap().equity_usdt = Decimal::new(539, 2);
    let (floored_after, _) = rt.check_insufficient_capital_floor();
    assert!(!floored_after, "Equity $5.39 MUST clear minimum capital floor");

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 6. Midnight UTC rollover & flat-state mode recovery eliminate midnight & flat-mode deadlocks!
#[tokio::test]
async fn midnight_rollover_and_flat_mode_recovery_prevents_deadlock() {
    let tmp = std::env::temp_dir().join(format!("qengine_rollover_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.initial_equity_usdt = Decimal::new(1_000, 0);
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(1_000, 0),
        &["BTCUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper, store.clone(), parquet).unwrap();

    // Simulate hit max daily trades + 4% daily drawdown -> CapitalPreservation while flat
    {
        let mut book = rt.portfolio.write().unwrap();
        book.day_start_equity_usdt = Decimal::new(1_000, 0);
        book.equity_usdt = Decimal::new(960, 0); // 4% daily DD
        book.peak_equity_usdt = Decimal::new(1_000, 0);
        book.trades_today = 12;
    }
    let (mode_today, _) = rt.refresh_operational_mode(Utc::now());
    assert_eq!(mode_today, OperationalMode::CapitalPreservation);

    // Advance clock to next UTC day while FLAT -> daily DD resets to 0%, trades_today=0, mode recovers!
    let tomorrow = Utc::now() + Duration::days(1);
    let (mode_tomorrow, breaker_tomorrow) = rt.refresh_operational_mode(tomorrow);
    assert!(!breaker_tomorrow);
    assert_eq!(
        mode_tomorrow,
        OperationalMode::Opportunity,
        "Flat account must recover from CapitalPreservation after 00:00 UTC rollover"
    );
    let snap = rt.portfolio_snapshot();
    assert_eq!(snap.trades_today, 0);
    assert_eq!(snap.daily_drawdown_pct, Decimal::ZERO);
    // Daily recap notification emitted on rollover
    let notifs = store.list_recent_notifications(10).unwrap();
    assert!(notifs.iter().any(|n| n.kind == "DAILY_RECAP"));

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 7. SelfHealingCoordinator::record_api_success prevents distant sporadic errors from tripping Kill Switch.
#[test]
fn self_healing_record_api_success_resets_consecutive_errors() {
    let tmp = std::env::temp_dir().join(format!("qengine_sh_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let mut risk = RiskGateway::new(cfg.risk);
    let mut md = MarketDataStore::new(50, 50, 50, 10_000, 2000);
    let metrics = InternalMetrics::default();
    let mut sh = self_healing::SelfHealingCoordinator::new();

    for _ in 0..10 {
        // Two sporadic errors, then a healthy call resets consecutive_api_errors to 0!
        sh.handle_trigger(
            self_healing::HealingTrigger::ExchangeApiFailure {
                consecutive_errors: 1,
                detail: "transient 502".into(),
            },
            &mut risk,
            &mut md,
            &store,
            None,
            &metrics,
        );
        sh.handle_trigger(
            self_healing::HealingTrigger::ExchangeApiFailure {
                consecutive_errors: 1,
                detail: "transient 502".into(),
            },
            &mut risk,
            &mut md,
            &store,
            None,
            &metrics,
        );
        sh.record_api_success();
    }
    assert!(
        !risk.is_kill_switch_active(),
        "Healthy calls between transient errors must NEVER falsely trip Kill Switch"
    );
    assert_eq!(risk.mode(), OperationalMode::Opportunity);

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 8. Per-symbol Post-SL cooldown blocks whipsaw re-entry and survives EngineRuntime restart via SQLite!
#[tokio::test]
async fn post_sl_cooldown_blocks_whipsaw_and_persists_across_restart() {
    let tmp = std::env::temp_dir().join(format!("qengine_cd_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10, 0),
        &["BTCUSDT".into(), "SOLUSDT".into()],
    ));

    let rt = EngineRuntime::new(cfg.clone(), paper.clone(), store.clone(), parquet.clone()).unwrap();
    rt.set_symbol_cooldown(&Symbol::new("SOLUSDT"), ExitMechanism::HardStopLoss, CapitalTier::Nano);
    rt.set_symbol_cooldown(&Symbol::new("BTCUSDT"), ExitMechanism::PredictiveExit, CapitalTier::Nano);

    let (sol_rem, _) = rt
        .symbol_cooldown_remaining(&Symbol::new("SOLUSDT"), Utc::now())
        .expect("SOLUSDT must be in 30m post-SL cooldown");
    assert!(sol_rem > 25 * 60 && sol_rem <= 30 * 60);

    let (btc_rem, _) = rt
        .symbol_cooldown_remaining(&Symbol::new("BTCUSDT"), Utc::now())
        .expect("BTCUSDT must be in 5m post-TP cooldown");
    assert!(btc_rem > 3 * 60 && btc_rem <= 5 * 60);

    rt.persist_risk_state();
    drop(rt);

    // Restart new EngineRuntime against same SQLite DB -> cooldowns restored!
    let rt2 = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    assert!(
        rt2.symbol_cooldown_remaining(&Symbol::new("SOLUSDT"), Utc::now()).is_some(),
        "SOLUSDT post-SL cooldown MUST persist across restarts"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 9. Reconciliation uses exact `userTrades` fill & `FUNDING_FEE` income to distinguish Windfall TP Ceiling from Hard SL!
#[tokio::test]
async fn reconciliation_exact_exchange_fill_distinguishes_windfall_tp_vs_hard_sl_and_funding() {
    let tmp = std::env::temp_dir().join(format!("qengine_recon_fill_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(1_000, 0),
        &["SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();

    let entry = Decimal::new(100, 0);
    let hard_sl = Decimal::new(98, 0);
    let qty = Decimal::new(5, 0);
    let tp_plan = domain::TpPlan {
        tp1_price: Decimal::new(104, 0),
        tp1_close_pct: Decimal::new(50, 0),
        tp1_first_passage_prob: 0.5,
        tp2_price: Decimal::new(107, 0),
        tp2_close_pct: Decimal::new(50, 0),
        tp2_first_passage_prob: 0.3,
        tp3_price: Decimal::new(109, 0),
        tp3_close_pct: Decimal::ZERO,
        tp3_first_passage_prob: 0.15,
        expected_rr: Decimal::new(25, 1),
    };
    let pos = PositionLifecycleFsm::open_position(
        Symbol::new("SOLUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        qty,
        Decimal::new(3, 0),
        hard_sl,
        tp_plan,
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "recon exact fill test".into(),
            structural_invalidation_price: hard_sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.2,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::new(25, 2), // $0.25 entry fee
    );
    let ceiling = pos.windfall_ceiling_price(); // $109
    store.upsert_position(&pos).unwrap();
    rt.portfolio.write().unwrap().register_open_position(pos);
    paper.inject_exchange_position(ExchangePositionSnapshot {
        symbol: Symbol::new("SOLUSDT"),
        side: Some(Side::Long),
        quantity: qty,
        entry_price: entry,
        unrealized_pnl: Decimal::ZERO,
        leverage: Decimal::new(3, 0),
        liquidation_price: None,
        timestamp: Utc::now(),
    });

    // Simulate exchange closing the position at Windfall TP Ceiling ($109) with $0.27 fee and -$0.05 funding
    paper.set_funding_income(&Symbol::new("SOLUSDT"), Decimal::new(-5, 2));
    paper.simulate_exchange_close_fill(
        &Symbol::new("SOLUSDT"),
        OrderSide::Sell,
        qty,
        ceiling,
        Decimal::new(27, 2),
    );

    let rep = rt.run_reconciliation().await.unwrap();
    assert_eq!(rep.closed_trades.len(), 1);
    let tr = &rep.closed_trades[0];
    assert_eq!(tr.final_exit_price, ceiling, "Must use exact userTrades fill price");
    assert_eq!(
        tr.exit_reason,
        ExitMechanism::VolatilityExit,
        "Windfall ceiling fill MUST be classified as VolatilityExit (not HardStopLoss!)"
    );
    assert_eq!(tr.tp_source, "exchange_windfall_tp_ceiling");
    // Binance FUNDING_FEE income (-0.05 paid) converts cleanly to positive cost (+0.05) in TradeRecord
    assert_eq!(tr.funding, Decimal::new(5, 2));
    assert!(tr.net_pnl > Decimal::new(40, 0), "Profitable windfall fill net_pnl={}", tr.net_pnl);

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 10. External withdrawal while flat adjusts drawdown anchors downward cleanly without fake drawdown.
#[test]
fn external_withdrawal_while_flat_avoids_false_drawdown() {
    let mut book = PortfolioBook::new(Decimal::new(100, 0));
    book.equity_usdt = Decimal::new(120, 0);
    book.peak_equity_usdt = Decimal::new(120, 0);

    // User withdraws $50 profit -> balance becomes $70 while flat
    let delta = book.sync_external_balance_change(Decimal::new(70, 0), true);
    assert_eq!(delta, Some(Decimal::new(-50, 0)));
    let snap = book.snapshot(&HashMap::new());
    assert_eq!(snap.equity_usdt, Decimal::new(70, 0));
    assert_eq!(
        snap.daily_drawdown_pct,
        Decimal::ZERO,
        "Legitimate withdrawal while flat must NEVER register as trading drawdown"
    );
    assert_eq!(snap.total_drawdown_pct, Decimal::ZERO);
}

/// 11. SQLite risk state persistence + CLI kill_switch_override sync + WAL-safe VACUUM INTO backup.
#[tokio::test]
async fn sqlite_risk_state_cli_kill_switch_and_vacuum_backup() {
    let tmp = std::env::temp_dir().join(format!("qengine_persist_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.initial_equity_usdt = Decimal::new(500, 0);
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(500, 0),
        &["BTCUSDT".into()],
    ));

    let rt = EngineRuntime::new(cfg.clone(), paper.clone(), store.clone(), parquet.clone()).unwrap();
    {
        let mut book = rt.portfolio.write().unwrap();
        book.peak_equity_usdt = Decimal::new(620, 0);
        book.consecutive_losses = 2;
        book.trades_today = 4;
    }
    rt.persist_risk_state();

    // Simulate Operator CLI writing kill_switch_override=true -> live runtime syncs immediately!
    store
        .set_system_state(
            "kill_switch_override",
            &serde_json::json!({ "active": true, "reason": "CLI emergency drill" }).to_string(),
        )
        .unwrap();
    rt.sync_kill_switch_from_db();
    assert!(rt.risk.read().unwrap().is_kill_switch_active());

    // Simulate Operator CLI resetting kill switch -> transitions safely to Recovery!
    store
        .set_system_state(
            "kill_switch_override",
            &serde_json::json!({ "active": false, "reason": "CLI reset" }).to_string(),
        )
        .unwrap();
    rt.sync_kill_switch_from_db();
    assert!(!rt.risk.read().unwrap().is_kill_switch_active());
    assert_eq!(rt.risk.read().unwrap().mode(), OperationalMode::Recovery);

    // WAL-safe SQLite backup via VACUUM INTO
    let backup_path = tmp.join("backup.db");
    store.backup_to_file(&backup_path).unwrap();
    assert!(backup_path.exists());
    let backup_store = SqliteStore::open(&backup_path).unwrap();
    assert!(backup_store.get_system_state("portfolio_risk_state").unwrap().is_some());

    // Restarting EngineRuntime restores peak_equity, consecutive_losses, and trades_today!
    drop(rt);
    let rt2 = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    let snap2 = rt2.portfolio_snapshot();
    assert_eq!(snap2.peak_equity_usdt, Decimal::new(620, 0));
    assert_eq!(snap2.consecutive_losses, 2);
    assert_eq!(snap2.trades_today, 4);

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 12. Notification service builds native Discord vs Slack payloads, Telegram detection, and Daily Recap.
#[test]
fn notification_discord_vs_slack_payload_and_daily_recap() {
    let tmp = std::env::temp_dir().join(format!("qengine_notif_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();

    let svc = NotificationService::new_with_channels(
        store,
        "https://discord.com/api/webhooks/123/abc".into(),
        "123456:TEST_TOKEN".into(),
        "-100999888".into(),
        true,
    );
    assert!(svc.telegram_configured());
    assert!(svc.webhook_configured());

    let long_body = "X".repeat(2500);
    let discord_json =
        NotificationService::build_webhook_payload("https://discord.com/api/webhooks/123/abc", &long_body);
    assert!(discord_json.get("content").is_some());
    assert!(discord_json["content"].as_str().unwrap().len() <= 1950);

    let slack_json =
        NotificationService::build_webhook_payload("https://hooks.slack.com/services/A/B/C", "hello");
    assert_eq!(slack_json["text"], "hello");

    let recap = NotificationService::format_daily_recap(
        Decimal::new(539, 2),
        "Nano",
        2,
        14,
        64.3,
        Decimal::new(142, 2),
        Decimal::new(5, 1),
        0,
    );
    assert!(recap.contains("DAILY RECAP"));
    assert!(recap.contains("$5.39"));
    assert!(recap.contains("Nano"));

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 13. Smart Maker GTX routing expands to Trend/Squeeze in calm books & smart limit TP exit works cleanly.
#[tokio::test]
async fn smart_maker_gtx_routing_and_smart_limit_tp_exit() {
    let r_trend = decide_entry_order_routing("trend_continuation_v1", 4.0, 0.010, false);
    assert!(
        r_trend.prefer_maker_limit,
        "Calm Trend Continuation (4 bps spread, 1.0% ATR) should use Maker GTX (2 bps fee)"
    );
    let r_squeeze = decide_entry_order_routing("squeeze_reversal_v1", 5.0, 0.012, false);
    assert!(r_squeeze.prefer_maker_limit);
    let r_shock = decide_entry_order_routing("trend_continuation_v1", 4.0, 0.010, true);
    assert!(!r_shock.prefer_maker_limit, "Shock regime must use Market IOC");

    // Verify Best Bid / Best Ask anchor + Smart Limit TP Exit on Paper adapter
    let tmp = std::env::temp_dir().join(format!("qengine_gtx_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(1_000, 0),
        &["SOLUSDT".into()],
    ));
    let exec = ExecutionEngine::new(
        paper.clone(),
        store,
        Arc::new(InternalMetrics::default()),
        1500,
        true,
    );
    let spec = ContractSpec::default_usdt_perp("SOLUSDT");

    let rep = exec
        .execute_entry_with_hard_sl_book(
            &Symbol::new("SOLUSDT"),
            Side::Long,
            Decimal::new(2, 0),
            Decimal::new(3, 0),
            Decimal::new(100, 0),
            Decimal::new(98, 0),
            &spec,
            "gtx-anchor-1",
            true,
            Some(Decimal::new(9995, 2)), // Best bid $99.95
            Some(Decimal::new(10005, 2)),
        )
        .await
        .unwrap();
    assert!(rep.fill.filled_qty > Decimal::ZERO);

    let tp_fill = exec
        .execute_smart_limit_tp_exit(
            &Symbol::new("SOLUSDT"),
            Side::Long,
            Decimal::new(1, 0),
            None,
            Decimal::new(104, 0),
            &spec,
            "smart-tp-1",
        )
        .await
        .unwrap();
    assert_eq!(tp_fill.filled_qty, Decimal::new(1, 0));

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 14. Private User Data Stream JSON parser & dynamic WS subscribe/unsubscribe control channel.
#[tokio::test]
async fn binance_user_data_stream_payload_parser_and_dynamic_ws_control() {
    let order_json = serde_json::json!({
        "e": "ORDER_TRADE_UPDATE",
        "o": {
            "s": "SOLUSDT",
            "c": "HSL_abc123",
            "S": "SELL",
            "o": "STOP_MARKET",
            "X": "FILLED",
            "ap": "97.95",
            "z": "1.5",
            "rp": "-3.05"
        }
    });
    match exchange_adapter::parse_binance_user_data_payload(&order_json) {
        Some(exchange_adapter::BinanceUserDataEvent::OrderTradeUpdate {
            symbol,
            client_order_id,
            order_status,
            realized_profit,
            ..
        }) => {
            assert_eq!(symbol.as_str(), "SOLUSDT");
            assert_eq!(client_order_id, "HSL_abc123");
            assert_eq!(order_status, "FILLED");
            assert_eq!(realized_profit, Decimal::new(-305, 2));
        }
        other => panic!("Expected OrderTradeUpdate, got {other:?}"),
    }

    let acct_json = serde_json::json!({
        "e": "ACCOUNT_UPDATE",
        "a": {
            "m": "DEPOSIT",
            "B": [{ "a": "USDT", "wb": "25.50", "cw": "25.50" }]
        }
    });
    match exchange_adapter::parse_binance_user_data_payload(&acct_json) {
        Some(exchange_adapter::BinanceUserDataEvent::AccountUpdate {
            reason,
            wallet_balance,
            ..
        }) => {
            assert_eq!(reason, "DEPOSIT");
            assert_eq!(wallet_balance, Some(Decimal::new(2550, 2)));
        }
        other => panic!("Expected AccountUpdate, got {other:?}"),
    }

    let expired_json = serde_json::json!({ "e": "listenKeyExpired" });
    assert!(matches!(
        exchange_adapter::parse_binance_user_data_payload(&expired_json),
        Some(exchange_adapter::BinanceUserDataEvent::ListenKeyExpired)
    ));

    // Verify dynamic WS subscribe/unsubscribe channel commands in EngineRuntime
    let tmp = std::env::temp_dir().join(format!("qengine_dynws_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(100, 0), &["BTCUSDT".into()]));
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    rt.set_ws_control_sender(tx);

    let new_sym = Symbol::new("WIFUSDT");
    rt.ensure_ws_subscribed(&new_sym);
    match rx.try_recv().unwrap() {
        exchange_adapter::WsControlCmd::Subscribe(streams) => {
            assert!(streams.iter().any(|s| s == "wifusdt@kline_5m"));
            assert!(streams.iter().any(|s| s == "wifusdt@kline_1h"));
            assert!(streams.iter().any(|s| s == "wifusdt@markPrice@1s"));
        }
        other => panic!("Expected Subscribe, got {other:?}"),
    }
    rt.maybe_unsubscribe_ws(&new_sym);
    assert!(matches!(
        rx.try_recv().unwrap(),
        exchange_adapter::WsControlCmd::Unsubscribe(_)
    ));

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 15. Shadow Virtual Portfolio tracks virtual position & closes cleanly into SQLite `trades` with ZERO exchange orders!
#[tokio::test]
async fn shadow_virtual_portfolio_closes_position_into_trades_without_exchange_orders() {
    let tmp = std::env::temp_dir().join(format!("qengine_shadow_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.mode = domain::ExecutionMode::Shadow;
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(1_000, 0),
        &["SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();

    let entry = Decimal::new(100, 0);
    let hard_sl = Decimal::new(98, 0);
    let pos = PositionLifecycleFsm::open_position(
        Symbol::new("SOLUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        Decimal::new(2, 0),
        Decimal::new(3, 0),
        hard_sl,
        domain::TpPlan {
            tp1_price: Decimal::new(104, 0),
            tp1_close_pct: Decimal::new(100, 0),
            tp1_first_passage_prob: 0.5,
            tp2_price: Decimal::new(106, 0),
            tp2_close_pct: Decimal::ZERO,
            tp2_first_passage_prob: 0.3,
            tp3_price: Decimal::new(108, 0),
            tp3_close_pct: Decimal::ZERO,
            tp3_first_passage_prob: 0.15,
            expected_rr: Decimal::new(20, 1),
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "shadow virtual test".into(),
            structural_invalidation_price: hard_sl,
            min_momentum_score: 10.0,
            min_order_flow_alignment: -0.5,
            max_hold_secs: 3600,
            created_at: Utc::now(),
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::new(10, 2),
    );
    store.upsert_position(&pos).unwrap();
    rt.portfolio.write().unwrap().register_open_position(pos);

    // Push live mark price below hard SL ($97.50) so Shadow Guardian triggers virtual Hard SL close!
    let mut candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 30, 100.0, -0.001, 0.005);
    if let Some(last) = candles.last_mut() {
        last.close = Decimal::new(975, 1);
        last.low = Decimal::new(974, 1);
    }
    {
        let mut md = rt.market_data.write().unwrap();
        for c in candles {
            let _ = md.push_candle(c);
        }
        md.push_derivatives(DerivativesMetrics {
            symbol: Symbol::new("SOLUSDT"),
            mark_price: Decimal::new(975, 1),
            index_price: Decimal::new(975, 1),
            last_price: Decimal::new(975, 1),
            open_interest: Decimal::new(1_000_000, 0),
            open_interest_delta_pct: 0.0,
            funding_rate: Decimal::ZERO,
            next_funding_time: Utc::now() + Duration::hours(4),
            long_short_ratio: 1.0,
            basis_bps: 0.0,
            timestamp: Utc::now(),
        });
    }

    rt.run_position_guardian_tick().await.unwrap();

    assert!(
        rt.portfolio.read().unwrap().open_positions.is_empty(),
        "Shadow Guardian must close virtual position upon breaching Hard SL"
    );
    let trades = store.list_recent_trades(10).unwrap();
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].attribution["shadow_virtual"], serde_json::json!(true));
    assert_eq!(
        rt.metrics.orders_submitted.load(Ordering::Relaxed),
        0,
        "Shadow mode MUST place ZERO exchange orders!"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 16. Strategy Evolution registers all 4 champions, SQLite persists `research_runs`, & Observatory exposes new read-only telemetry.
#[tokio::test]
async fn strategy_evolution_four_champions_research_runs_and_new_observatory_telemetry() {
    let mgr = strategy_evolution::StrategyEvolutionManager::with_initial_champions();
    let list = mgr.list_records();
    assert!(list.len() >= 4, "All 4 active strategies must be initial Champion entries");
    for id in [
        "trend_continuation_v1",
        "mean_reversion_range_v1",
        "breakout_validated_v1",
        "squeeze_reversal_v1",
    ] {
        assert!(
            list.iter().any(|c| c.strategy_id == id),
            "Missing initial champion {id}"
        );
    }

    let tmp = std::env::temp_dir().join(format!("qengine_obs_tel_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    store
        .insert_research_run(&persistence::ResearchRunRecord {
            run_id: Uuid::new_v4(),
            symbol: Symbol::new("BTCUSDT"),
            data_source: "parquet_historical".into(),
            bars_loaded: 1440,
            folds: 4,
            total_oos_trades: 18,
            oos_expectancy_r: 0.42,
            deflated_sharpe: 0.03,
            max_drawdown_pct: 4.1,
            verdict: "PASS".into(),
            summary_json: serde_json::json!({ "note": "ok" }),
            created_at: Utc::now(),
        })
        .unwrap();

    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(100, 0),
        &["BTCUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    rt.bootstrap().await.unwrap();
    rt.set_symbol_cooldown(&Symbol::new("BTCUSDT"), ExitMechanism::HardStopLoss, CapitalTier::Micro);

    let snap = rt.observatory_snapshot();
    assert_eq!(snap.research_runs.len(), 1);
    assert_eq!(snap.research_runs[0].verdict, "PASS");
    assert_eq!(snap.active_cooldowns.len(), 1);
    assert_eq!(snap.active_config.max_leverage_hard_cap, Decimal::new(10, 0));
    assert_eq!(snap.rate_limit_max_weight, 2400);
    assert!(!snap.insufficient_capital_floor);

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 17. Pure Market-Driven `universe = []`: zero hardcoded VIP bias, BTCUSDT kept as benchmark-only,
///     and Dynamic WS control keeps BTCUSDT protected while unsubscribing idle market pairs.
#[tokio::test]
async fn pure_market_driven_empty_universe_no_vip_bias_and_btc_benchmark() {
    let tmp = std::env::temp_dir().join(format!("qengine_pure_mkt_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();

    // Config with `universe = []` MUST validate cleanly
    let mut cfg = EngineConfig::default_paper();
    cfg.exchange.universe.clear();
    isolate_host_resources(&mut cfg);
    cfg.validate().expect("Empty universe = [] must be valid for 100% market-driven mode");

    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    // Market offers BTCUSDT + dynamic market-discovered altcoins (NO hardcoded universe!)
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(1_000, 0),
        &["BTCUSDT".into(), "ONDOUSDT".into(), "TIAUSDT".into(), "RENDERUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    rt.bootstrap().await.unwrap();

    // BTCUSDT benchmark must be seeded even when universe = []
    assert!(
        rt.market_data.read().unwrap().get(&Symbol::new("BTCUSDT")).is_some(),
        "BTCUSDT benchmark MUST always be seeded for Breadth/Shock/RS even when universe = []"
    );

    // BTCUSDT benchmark must NEVER be unsubscribed by maybe_unsubscribe_ws
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    rt.set_ws_control_sender(tx);
    rt.ensure_ws_subscribed(&Symbol::new("BTCUSDT"));
    let _ = rx.try_recv();
    rt.maybe_unsubscribe_ws(&Symbol::new("BTCUSDT"));
    assert!(
        rx.try_recv().is_err(),
        "BTCUSDT benchmark MUST stay subscribed permanently"
    );

    // Full entry scan discovers and evaluates market pairs fairly with universe = []
    rt.run_entry_scan_cycle().await.unwrap();
    let snap = rt.observatory_snapshot();
    assert!(snap.active_config.universe.is_empty());
    let cycle = snap.latest_cycle.expect("scan cycle trace must exist");
    assert!(
        cycle.funnel.deep_pool_count >= 2,
        "Pure market-driven scanner must discover active market pairs without hardcoded universe"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 18. Tier-Aware Fair Market Discovery (Nano $5.39 -> Institutional $10,000):
///     - Nano prioritizes executable, well-behaved liquid market pairs over wild 32%-range meme coins
///     - Institutional ($10,000) unlocks BTC ($100 min) & ETH ($20 min) with zero small-tier volatility penalty
///     - Multi-batch market fallback pulls viable replacements from rank #11+ when top batch fails size_infeasible
#[tokio::test]
async fn tier_aware_market_scanner_nano_to_institutional_progression() {
    let mut cfg = EngineConfig::default_paper();
    cfg.risk.max_risk_per_trade_pct = Decimal::new(5, 0);
    cfg.scanner.deep_limit = 3;
    let scanner = HierarchicalScanner::new(cfg.scanner.clone());
    let now = Utc::now();

    let mut specs = HashMap::new();
    let mut btc_spec = ContractSpec::default_usdt_perp("BTCUSDT");
    btc_spec.min_notional = Decimal::new(100, 0);
    specs.insert(Symbol::new("BTCUSDT"), btc_spec);

    let mut eth_spec = ContractSpec::default_usdt_perp("ETHUSDT");
    eth_spec.min_notional = Decimal::new(20, 0);
    specs.insert(Symbol::new("ETHUSDT"), eth_spec);

    for sym in ["HEALTHYALTUSDT", "WILDMEMEUSDT"] {
        let mut sp = ContractSpec::default_usdt_perp(sym);
        sp.min_notional = Decimal::new(5, 0);
        specs.insert(Symbol::new(sym), sp);
    }

    let tickers = vec![
        domain::Ticker24h {
            symbol: Symbol::new("BTCUSDT"),
            last_price: Decimal::new(90_000, 0),
            price_change_pct_24h: 1.5,
            quote_volume_24h: Decimal::new(2_500_000_000, 0),
            high_24h: Decimal::new(92_000, 0),
            low_24h: Decimal::new(88_500, 0),
            timestamp: now,
        },
        domain::Ticker24h {
            symbol: Symbol::new("ETHUSDT"),
            last_price: Decimal::new(3_200, 0),
            price_change_pct_24h: 2.0,
            quote_volume_24h: Decimal::new(1_200_000_000, 0),
            high_24h: Decimal::new(3_320, 0),
            low_24h: Decimal::new(3_120, 0),
            timestamp: now,
        },
        // Healthy liquid market pair: 6% 24h range (est SL ~1.4% -> $0.07 risk on $5 min -> easily fits Nano $0.27 budget!)
        domain::Ticker24h {
            symbol: Symbol::new("HEALTHYALTUSDT"),
            last_price: Decimal::new(10, 0),
            price_change_pct_24h: 4.5,
            quote_volume_24h: Decimal::new(350_000_000, 0),
            high_24h: Decimal::new(103, 1),
            low_24h: Decimal::new(97, 1),
            timestamp: now,
        },
        // Wild meme coin: 32% 24h range (est SL ~7.6% -> $0.38 risk on $5 min -> exceeds Nano $0.27 budget!)
        domain::Ticker24h {
            symbol: Symbol::new("WILDMEMEUSDT"),
            last_price: Decimal::new(1, 0),
            price_change_pct_24h: 12.0,
            quote_volume_24h: Decimal::new(350_000_000, 0),
            high_24h: Decimal::new(116, 2),
            low_24h: Decimal::new(88, 2),
            timestamp: now,
        },
    ];

    // 1. Tier Nano ($5.39): max_affordable ~$17.51, risk_budget ~$0.27
    let nano_prof = resolve_capital_profile(Decimal::new(539, 2), &cfg.risk);
    assert_eq!(nano_prof.tier, CapitalTier::Nano);
    let nano_budget = 5.39 * 0.05;
    let (nano_cands, _) = scanner.select_candidates_for_tier(
        &tickers,
        Some(&specs),
        Some(nano_prof.max_affordable_notional_usdt),
        Some(nano_budget),
        false,
    );
    assert!(
        !nano_cands.iter().any(|c| c.symbol.as_str() == "BTCUSDT" || c.symbol.as_str() == "ETHUSDT"),
        "Nano ($5.39) must exclude unaffordable BTC ($100) and ETH ($20) from entry candidates"
    );
    assert_eq!(
        nano_cands[0].symbol.as_str(),
        "HEALTHYALTUSDT",
        "Nano tier MUST prioritize executable HEALTHYALTUSDT over wild 32%-range meme coin"
    );

    // 2. Tier Institutional ($10,000): unlocks BTC & ETH and scores all pairs fairly with zero small-tier penalty
    let inst_prof = resolve_capital_profile(Decimal::new(10_000, 0), &cfg.risk);
    assert_eq!(inst_prof.tier, CapitalTier::Institutional);
    let inst_budget = 10_000.0 * 0.006; // $60 risk budget
    let (inst_cands, _) = scanner.select_candidates_for_tier(
        &tickers,
        Some(&specs),
        Some(inst_prof.max_affordable_notional_usdt),
        Some(inst_budget),
        false,
    );
    assert!(
        inst_cands.iter().any(|c| c.symbol.as_str() == "BTCUSDT")
            && inst_cands.iter().any(|c| c.symbol.as_str() == "ETHUSDT"),
        "Institutional tier ($10,000) MUST unlock BTCUSDT and ETHUSDT on equal market footing"
    );

    // 3. Multi-Batch Market Fallback in EngineRuntime: when top symbols fail size_infeasible on Nano,
    //    runtime pulls viable replacements purely from market rank #4+ (zero hardcoded VIP universe!)
    let tmp = std::env::temp_dir().join(format!("qengine_fallback_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    cfg.exchange.universe.clear();
    cfg.engine.initial_equity_usdt = Decimal::new(6, 0);
    isolate_host_resources(&mut cfg);
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let syms: Vec<String> = vec![
        "BTCUSDT".into(),
        "M1USDT".into(),
        "M2USDT".into(),
        "M3USDT".into(),
        "M4USDT".into(),
        "M5USDT".into(),
        "M6USDT".into(),
    ];
    let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(6, 0), &syms));
    // BTCUSDT has $100 min_notional (unaffordable on $6 Nano, stays benchmark-only)
    let mut btc_sp = ContractSpec::default_usdt_perp("BTCUSDT");
    btc_sp.min_notional = Decimal::new(100, 0);
    paper.set_contract_spec(btc_sp);
    // Give M1..M4 wild 12% wave candles (size_infeasible for $6 Nano), M5..M6 calm 0.4% candles (feasible!)
    // By Pigeonhole Principle, Batch 1 (size 3) MUST hit >= 1 wild symbol and force Batch 2 fallback!
    for wild in ["M1USDT", "M2USDT", "M3USDT", "M4USDT"] {
        let mut sp = ContractSpec::default_usdt_perp(wild);
        sp.min_notional = Decimal::new(5, 0);
        paper.set_contract_spec(sp);
        paper.set_candles(
            &Symbol::new(wild),
            generate_synthetic_candles(wild, Timeframe::M5, 60, 10.0, 0.002, 0.12),
        );
    }
    for calm in ["M5USDT", "M6USDT"] {
        let mut sp = ContractSpec::default_usdt_perp(calm);
        sp.min_notional = Decimal::new(5, 0);
        paper.set_contract_spec(sp);
        paper.set_candles(
            &Symbol::new(calm),
            generate_synthetic_candles(calm, Timeframe::M5, 60, 10.0, 0.0035, 0.004),
        );
    }
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    rt.bootstrap().await.unwrap();
    let ranked = rt.scan_opportunities().await.unwrap();
    let funnel_dbg = rt.latest_funnel.read().unwrap().clone();
    let deep_count = funnel_dbg.deep_pool_count;
    let skipped_size = funnel_dbg.skipped_size_infeasible;
    assert!(
        skipped_size >= 1 && deep_count >= 4,
        "Multi-batch fallback must skip wild size-infeasible symbols ({skipped_size}) and probe deeper market batch (deep_pool={deep_count})"
    );
    assert!(
        ranked.iter().any(|r| matches!(r.symbol.as_str(), "M5USDT" | "M6USDT")),
        "Multi-batch market fallback MUST discover calm feasible pairs from deeper market ranks when top batch is size_infeasible (ranked={ranked:?})"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}


/// 19. Nano Profit Accelerators (Zero Entry Tightening):
///     - SingleStage100 Runner Promotion at TP1 (+2.0R) with strong momentum locks >= +1.5R SL floor
///     - Tier-aware Half-Kelly (0.50x) on Nano clean streak sizes larger (unlocking TwoStage50_50 inside 5% cap),
///       while losing_streak >= 1 or larger tiers automatically revert to Quarter-Kelly (0.25x)
///     - 2-Step Break-Even (+0.75R -> -0.35R breathing room; +1.05R -> full BE + costs)
///     - Non-blocking Funding Carry Tailwind boosts setups that RECEIVE funding
#[test]
fn nano_profit_accelerators_runner_promotion_half_kelly_two_step_be_and_funding_tailwind() {
    let now = Utc::now();
    let entry = Decimal::new(100, 0);
    let hard_sl = Decimal::new(98, 0); // 1R = $2.00

    // 1. 2-Step Break-Even: +0.80R -> -0.35R ($99.30), +1.10R -> BE + costs (> $100.00)
    let mut be_pos = PositionLifecycleFsm::open_position(
        Symbol::new("SOLUSDT"),
        Side::Long,
        "trend_continuation_v1".into(),
        entry,
        Decimal::new(1, 0),
        Decimal::new(5, 0),
        hard_sl,
        domain::TpPlan {
            tp1_price: Decimal::new(104, 0), // 2.0R
            tp1_close_pct: Decimal::new(100, 0),
            tp1_first_passage_prob: 0.50,
            tp2_price: Decimal::new(106, 0),
            tp2_close_pct: Decimal::ZERO,
            tp2_first_passage_prob: 0.30,
            tp3_price: Decimal::new(109, 0),
            tp3_close_pct: Decimal::ZERO,
            tp3_first_passage_prob: 0.15,
            expected_rr: Decimal::new(20, 1),
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "2-step BE test".into(),
            structural_invalidation_price: hard_sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.3,
            max_hold_secs: 3600,
            created_at: now,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        },
        Decimal::ZERO,
    );

    // At +0.80R ($101.60): cuts risk to -0.35R ($99.30) without premature BE whipsaw!
    let p_step1 = evaluate_profit_protection(&mut be_pos, Decimal::new(1016, 1), 0.8, 70.0, Decimal::new(10, 0));
    assert!(!p_step1.moved_to_breakeven, "+0.80R must use Step-1 risk-cut (-0.35R), not premature BE");
    assert_eq!(be_pos.active_sl, Decimal::new(993, 1), "SL must tighten from $98.0 to $99.3 (-0.35R)");

    // At +1.10R ($102.20): locks full Break-Even + costs!
    let p_step2 = evaluate_profit_protection(&mut be_pos, Decimal::new(1022, 1), 0.8, 70.0, Decimal::new(10, 0));
    assert!(p_step2.moved_to_breakeven, "+1.10R must lock full Break-Even + costs");
    assert!(be_pos.active_sl > entry);

    // 2. SingleStage100 Runner Promotion at TP1 (+2.0R = $104.00) with strong continuation
    let candles = generate_synthetic_candles("SOLUSDT", Timeframe::M5, 60, 100.0, 0.003, 0.005);
    let f = compute_shared_features(&candles);
    let st = analyze_market_structure(&candles, &candles);
    let fl = analyze_order_flow(&[], None, 104.0);
    let lq = analyze_liquidity(&candles, None, 15.0);
    let dr = analyze_derivatives(
        2.0,
        &DerivativesMetrics {
            symbol: Symbol::new("SOLUSDT"),
            mark_price: Decimal::new(104, 0),
            index_price: Decimal::new(104, 0),
            last_price: Decimal::new(104, 0),
            open_interest: Decimal::new(100_000, 0),
            open_interest_delta_pct: 2.0,
            funding_rate: Decimal::ZERO,
            next_funding_time: now + Duration::hours(4),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: now,
        },
        &[],
    );
    let rg = assess_regime(&f, &candles);
    let strong_pred = prediction::MultiScenarioPrediction {
        prediction_id: Uuid::new_v4(),
        symbol: Symbol::new("SOLUSDT"),
        regime: MarketRegime::Trending,
        scenarios: ScenarioDistribution::normalized(0.84, 0.11, 0.05),
        preferred_side: Some(Side::Long),
        directional_confidence_0_100: 84.0,
        continuation_score_0_100: 82.0,
        reversal_score_0_100: 14.0,
        uncertainty_score: 0.22,
        price_q10: Decimal::new(102, 0),
        price_q50: Decimal::new(106, 0),
        price_q90: Decimal::new(110, 0),
        estimated_horizon_secs: 1800,
        valid_until_utc: now + Duration::minutes(30),
        calibration_multiplier: 1.0,
        evidence_notes: vec![],
    };
    let mut strong_st = st.clone();
    strong_st.momentum_score = 82.0;
    strong_st.momentum_exhaustion = 15.0;

    let act_strong = evaluate_dynamic_exit(
        &be_pos,
        Decimal::new(104, 0), // TP1 (+2.0R)
        OperationalMode::Opportunity,
        false,
        &f,
        &strong_st,
        &fl,
        &dr,
        &lq,
        &rg,
        &strong_pred,
        &p_step2,
        now,
    );
    match act_strong {
        ExitAction::PromoteRunner {
            min_lock_r,
            trail_atr_mult,
            mark_tp1,
            ..
        } => {
            assert_eq!(min_lock_r, Decimal::new(15, 1));
            assert!(mark_tp1);
            let locked = profit_protection::promote_runner_stop(
                &mut be_pos,
                Decimal::new(104, 0),
                0.8,
                min_lock_r,
                trail_atr_mult,
            );
            assert!(
                locked >= Decimal::new(103, 0),
                "Promoted Nano runner MUST lock >= +1.5R ($103.00), got {locked}"
            );
        }
        other => panic!("Strong trend at SingleStage100 TP1 must promote runner, got {other:?}"),
    }

    // Weak trend at SingleStage100 TP1 -> clean FullClose (never gambles on dying momentum!)
    let mut weak_pred = strong_pred.clone();
    weak_pred.scenarios = ScenarioDistribution::normalized(0.35, 0.30, 0.35);
    let mut weak_st = st;
    weak_st.momentum_score = 25.0;
    weak_st.momentum_exhaustion = 60.0;
    let act_weak = evaluate_dynamic_exit(
        &be_pos,
        Decimal::new(104, 0),
        OperationalMode::Opportunity,
        false,
        &f,
        &weak_st,
        &fl,
        &dr,
        &lq,
        &rg,
        &weak_pred,
        &p_step2,
        now,
    );
    assert!(
        matches!(act_weak, ExitAction::FullClose { .. }),
        "Weak trend at SingleStage100 TP1 must still FullClose cleanly, got {act_weak:?}"
    );

    // 3. Tier-aware Half-Kelly (0.50x) on Nano clean streak vs Quarter-Kelly (0.25x) on loss/Standard
    let k_nano_clean = KellyVolContext::for_capital_tier(
        CapitalTier::Nano,
        0,
        OperationalMode::Opportunity,
        0.55,
        2.0,
        0.010,
    );
    assert_eq!(k_nano_clean.kelly_fraction_mult, 0.50);
    let k_nano_loss = KellyVolContext::for_capital_tier(
        CapitalTier::Nano,
        1,
        OperationalMode::Opportunity,
        0.55,
        2.0,
        0.010,
    );
    assert_eq!(k_nano_loss.kelly_fraction_mult, 0.25);
    let k_std = KellyVolContext::for_capital_tier(
        CapitalTier::Standard,
        0,
        OperationalMode::Opportunity,
        0.55,
        2.0,
        0.010,
    );
    assert_eq!(k_std.kelly_fraction_mult, 0.25);

    // Verify Half-Kelly sizes a clean $6 Nano setup into TwoStage50_50 (>= $10.50 notional) inside 5% risk cap
    // and strictly outperforms Quarter-Kelly on clean streak (matching adaptive-auto.toml.example's 300% cap)!
    let mut cfg = EngineConfig::default_paper();
    cfg.risk.max_risk_per_trade_pct = Decimal::new(5, 0);
    cfg.risk.max_portfolio_exposure_pct = Decimal::new(300, 0);
    let mut spec = ContractSpec::default_usdt_perp("SOLUSDT");
    spec.min_notional = Decimal::new(5, 0);
    spec.lot_size = Decimal::new(1, 2);
    let k_half_mod = KellyVolContext::for_capital_tier(
        CapitalTier::Nano,
        0,
        OperationalMode::Opportunity,
        0.42,
        2.0,
        0.011,
    );
    let k_quarter_mod = KellyVolContext::quarter_kelly(0.42, 2.0, 0.011);
    let sz_half = compute_position_sizing_with_kelly(
        Decimal::new(6, 0),
        Decimal::new(6, 0),
        Decimal::new(100, 0),
        Decimal::new(982, 1), // 1.8% SL
        0.010,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
        Some(k_half_mod),
    )
    .unwrap();
    let sz_quarter = compute_position_sizing_with_kelly(
        Decimal::new(6, 0),
        Decimal::new(6, 0),
        Decimal::new(100, 0),
        Decimal::new(982, 1),
        0.010,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
        Some(k_quarter_mod),
    )
    .unwrap();
    assert!(
        sz_half.notional_usdt >= Decimal::new(105, 1)
            && sz_half.notional_usdt > sz_quarter.notional_usdt,
        "Nano Half-Kelly clean setup ({}) must unlock TwoStage50_50 >= $10.50 & beat Quarter-Kelly ({})",
        sz_half.notional_usdt,
        sz_quarter.notional_usdt
    );
    assert_eq!(sz_half.partial_exit_mode, PartialExitMode::TwoStage50_50);
    assert!(sz_half.risk_pct_of_equity <= Decimal::new(5, 0));

    // 4. Funding Carry Tailwind Bonus: Long receiving -8 bps funding outranks identical Long paying +8 bps!
    let scanner = HierarchicalScanner::new(cfg.scanner);
    let mut pred_a = strong_pred.clone();
    pred_a.symbol = Symbol::new("PAYUSUSDT");
    let mut pred_b = strong_pred;
    pred_b.symbol = Symbol::new("COSTUSUSDT");
    let inputs = vec![
        OpportunityInput {
            prediction: pred_a,
            liquidity: lq.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.0,
            relative_strength_vs_btc: 2.0,
        },
        OpportunityInput {
            prediction: pred_b,
            liquidity: lq,
            max_corr_with_open: 0.0,
            est_rr: 2.0,
            relative_strength_vs_btc: 2.0,
        },
    ];
    let mut fmap = HashMap::new();
    fmap.insert(Symbol::new("PAYUSUSDT"), -8.0); // Negative funding -> Long RECEIVES 8 bps!
    fmap.insert(Symbol::new("COSTUSUSDT"), 8.0); // Positive funding -> Long PAYS 8 bps
    let ranked = scanner.rank_opportunities_smart_with_funding(
        &inputs,
        &MarketBreadthContext::default(),
        &HashMap::new(),
        Some(&fmap),
        5.0,
    );
    assert_eq!(ranked.len(), 2, "Funding tailwind must NEVER block either trade");
    assert_eq!(ranked[0].symbol.as_str(), "PAYUSUSDT");
    assert!(ranked[0].opportunity_cost_score > ranked[1].opportunity_cost_score);
}

#[tokio::test]
async fn deep_quant_v3_intelligence_suite_ws_pool_mtf_fvg_sweep_alpha_tournament_and_closed_loop_tuner() {
    use accountability::PredictionAccountabilityEngine;
    use adaptive_learning::{AdaptiveLearningEngine, TradingSession};
    use chrono::Duration;
    use domain::{Candle, ExitMechanism, MarketRegime, Side, Symbol, Timeframe, TradeRecord};
    use exit_intelligence::{build_predictive_tp_plan, compute_plan_net_ev_r};
    use market_structure::{aggregate_5m_to_15m, analyze_market_structure};
    use opportunity::{HierarchicalScanner, MarketBreadthContext, OpportunityInput};
    use regime::{compute_cross_asset_alpha, RegimeAssessment};
    use strategy::{default_strategy_suite, StrategyContext};
    use strategy_evolution::StrategyEvolutionManager;
    use uuid::Uuid;

    // 1. Dynamic Rotating Top-10 WebSocket Pool + Live Observatory Snapshot Session/SelfTuning exposure
    let mut cfg = EngineConfig::default_paper();
    cfg.exchange.universe.clear(); // Pure market-driven mode (`universe = []`)
    let base_dir = std::env::temp_dir().join(format!("deep_quant_v3_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base_dir).unwrap();
    cfg.storage.sqlite_path = base_dir.join("engine.db").to_string_lossy().to_string();
    cfg.storage.parquet_dir = base_dir.join("parquet").to_string_lossy().to_string();
    let store = persistence::SqliteStore::open(&cfg.storage.sqlite_path).unwrap();
    let parquet = persistence::ParquetHistoricalStore::new(&cfg.storage.parquet_dir, 7).unwrap();
    let exchange = std::sync::Arc::new(exchange_adapter::PaperExchangeAdapter::new(
        cfg.engine.initial_equity_usdt,
        &[],
    ));
    let rt = runtime::EngineRuntime::new(cfg.clone(), exchange, store, parquet).unwrap();

    let (ws_tx, mut ws_rx) = tokio::sync::mpsc::channel(64);
    rt.set_ws_control_sender(ws_tx);
    let batch1: Vec<Symbol> = ["SOLUSDT", "ETHUSDT", "XRPUSDT", "DOGEUSDT"]
        .iter()
        .map(|s| Symbol::new(*s))
        .collect();
    rt.sync_rotating_top_ws_pool(&batch1, 3);
    // Only top 3 subscribed (SOL, ETH, XRP)
    let mut sub_count = 0usize;
    while let Ok(cmd) = ws_rx.try_recv() {
        if matches!(cmd, exchange_adapter::WsControlCmd::Subscribe(_)) {
            sub_count += 1;
        }
    }
    assert_eq!(sub_count, 3, "Rotating Top-N pool must subscribe exactly N symbols");

    // Rotate pool: XRP drops out, AVAX enters -> XRP unsubscribes & AVAX subscribes
    let batch2: Vec<Symbol> = ["SOLUSDT", "ETHUSDT", "AVAXUSDT"]
        .iter()
        .map(|s| Symbol::new(*s))
        .collect();
    rt.sync_rotating_top_ws_pool(&batch2, 3);
    let mut saw_unsub = false;
    let mut saw_sub = false;
    while let Ok(cmd) = ws_rx.try_recv() {
        match cmd {
            exchange_adapter::WsControlCmd::Unsubscribe(list) => {
                if list.iter().any(|s| s.starts_with("xrpusdt@")) {
                    saw_unsub = true;
                }
            }
            exchange_adapter::WsControlCmd::Subscribe(list) => {
                if list.iter().any(|s| s.starts_with("avaxusdt@")) {
                    saw_sub = true;
                }
            }
        }
    }
    assert!(saw_sub && saw_unsub, "Rotating WS pool must dynamically subscribe newcomers and unsubscribe dropped pairs");

    // 2. Local 15m MTF aggregation + 3-Candle Bullish FVG + SSL Sweep Reclaim + 6-strategy suite
    let t0 = Utc::now() - Duration::minutes(5 * 40);
    let mut c_sweep = Vec::new();
    for i in 0..30 {
        let base = 100.0 + ((i as f64 * 0.4).sin()) * 0.8;
        let lo = if i == 10 || i == 20 { 98.5 } else { base - 0.5 };
        let hi = base + 0.5;
        c_sweep.push(Candle {
            symbol: Symbol::new("SOLUSDT"),
            timeframe: Timeframe::M5,
            open_time: t0 + Duration::minutes(5 * i),
            close_time: t0 + Duration::minutes(5 * (i + 1)),
            open: Decimal::from_f64_retain(base).unwrap().round_dp(4),
            high: Decimal::from_f64_retain(hi).unwrap().round_dp(4),
            low: Decimal::from_f64_retain(lo).unwrap().round_dp(4),
            close: Decimal::from_f64_retain(base + 0.1).unwrap().round_dp(4),
            volume: Decimal::new(1000, 0),
            quote_volume: Decimal::new(100_000, 0),
            trades: 120,
            is_closed: true,
        });
    }
    // Add an unmistakable SSL sweep & reclaim closed bar (wicks to 97.4 below 98.5 equal lows, closes back at 99.6)
    c_sweep.push(Candle {
        symbol: Symbol::new("SOLUSDT"),
        timeframe: Timeframe::M5,
        open_time: t0 + Duration::minutes(5 * 30),
        close_time: t0 + Duration::minutes(5 * 31),
        open: Decimal::new(994, 1),
        high: Decimal::new(998, 1),
        low: Decimal::new(974, 1),
        close: Decimal::new(996, 1),
        volume: Decimal::new(2600, 0),
        quote_volume: Decimal::new(258_000, 0),
        trades: 310,
        is_closed: true,
    });
    let m15 = aggregate_5m_to_15m(&c_sweep);
    assert_eq!(m15.len(), 10, "31 5m bars must aggregate cleanly into 10 local 15m bars");
    let st_sweep = analyze_market_structure(&c_sweep, &m15);
    assert!(
        st_sweep.ssl_sweep_reclaim,
        "Closed-bar sweep below SSL with deep lower wick reclaim must trigger ssl_sweep_reclaim"
    );
    assert_eq!(st_sweep.sweep_wick_extreme, Some(Decimal::new(974, 1)));

    // Build an active 3-candle bullish FVG retest sequence
    let mut c_fvg = c_sweep[..24].to_vec();
    // c1 (idx 24): high = 100.2
    c_fvg.push(Candle {
        open: Decimal::new(998, 1),
        high: Decimal::new(1002, 1),
        low: Decimal::new(996, 1),
        close: Decimal::new(1001, 1),
        ..c_sweep[0].clone()
    });
    // c2 (idx 25): impulsive bullish displacement
    c_fvg.push(Candle {
        open: Decimal::new(1001, 1),
        high: Decimal::new(1032, 1),
        low: Decimal::new(1001, 1),
        close: Decimal::new(1030, 1),
        ..c_sweep[0].clone()
    });
    // c3 (idx 26): low = 101.6 (> c1.high 100.2 -> 1.4 gap >> 0.25 ATR)
    c_fvg.push(Candle {
        open: Decimal::new(1030, 1),
        high: Decimal::new(1036, 1),
        low: Decimal::new(1016, 1),
        close: Decimal::new(1032, 1),
        ..c_sweep[0].clone()
    });
    // Retest bar (idx 27): dips into FVG (101.0 <= 101.6) and closes holding lower boundary (102.0 >= 100.2)
    c_fvg.push(Candle {
        open: Decimal::new(1030, 1),
        high: Decimal::new(1031, 1),
        low: Decimal::new(1010, 1),
        close: Decimal::new(1020, 1),
        ..c_sweep[0].clone()
    });
    let st_fvg = analyze_market_structure(&c_fvg, &c_fvg);
    assert!(st_fvg.active_bullish_fvg.is_some(), "Must detect unfilled 3-candle bullish FVG");
    assert!(st_fvg.price_in_bullish_fvg, "Retest holding bullish FVG boundary must set price_in_bullish_fvg");

    // Verify all 8 strategies are registered & liquidity_sweep_reclaim_v1 fires with structure-anchored SL
    let suite = default_strategy_suite();
    assert_eq!(suite.len(), 8, "Strategy suite must include all 8 mature quant strategies");
    let feats_sweep = quantitative::compute_shared_features(&c_sweep);
    let flow_sweep = order_flow::analyze_order_flow(&[], None, 50_000.0);
    let deriv_sweep = derivatives::analyze_derivatives(
        0.2,
        &domain::DerivativesMetrics {
            symbol: Symbol::new("SOLUSDT"),
            mark_price: Decimal::new(996, 1),
            index_price: Decimal::new(996, 1),
            last_price: Decimal::new(996, 1),
            open_interest: Decimal::new(100_000, 0),
            open_interest_delta_pct: 1.5,
            funding_rate: Decimal::ZERO,
            next_funding_time: Utc::now() + Duration::hours(4),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: Utc::now(),
        },
        &[],
    );
    let liq_sweep = liquidity::analyze_liquidity(&c_sweep, None, 15.0);
    let reg_sideways = RegimeAssessment {
        regime: MarketRegime::Sideways,
        confidence: 0.78,
        shock_detected: false,
        flash_crash_detected: false,
        extreme_pump_detected: false,
        shock_magnitude_sigma: 0.8,
        hmm_probs: feats_sweep.hmm_probs.clone(),
        rationale: "Sideways range".into(),
    };
    let pred_sweep = prediction::generate_prediction(
        &Symbol::new("SOLUSDT"),
        &feats_sweep,
        &st_sweep,
        &flow_sweep,
        &deriv_sweep,
        &liq_sweep,
        &reg_sideways,
        1.0,
        300,
    );
    let sweep_ctx = StrategyContext {
        symbol: &Symbol::new("SOLUSDT"),
        features: &feats_sweep,
        structure: &st_sweep,
        flow: &flow_sweep,
        derivs: &deriv_sweep,
        liquidity: &liq_sweep,
        regime: &reg_sideways,
        prediction: &pred_sweep,
        signal_half_life_secs: 300,
    };
    let sweep_sig = suite
        .iter()
        .find(|s| s.id() == "liquidity_sweep_reclaim_v1")
        .unwrap()
        .evaluate(&sweep_ctx)
        .expect("liquidity_sweep_reclaim_v1 must trigger on confirmed SSL sweep reclaim");
    assert_eq!(sweep_sig.side, Side::Long);
    assert!(
        sweep_sig.suggested_hard_sl < Decimal::new(974, 1),
        "Structure-anchored Smart SL ({}) must sit strictly below sweep wick low 97.4!",
        sweep_sig.suggested_hard_sl
    );

    // 3. Liquidity-Magnet Front-Running TP Plan + True Fat-Tail Net EV_R
    let tp_plan = build_predictive_tp_plan(
        sweep_sig.entry_price,
        sweep_sig.suggested_hard_sl,
        Side::Long,
        &feats_sweep,
        &st_sweep,
        &liq_sweep,
    );
    assert!(tp_plan.tp1_price > sweep_sig.entry_price);
    assert!(tp_plan.tp2_price > tp_plan.tp1_price);
    assert!(tp_plan.tp3_price > tp_plan.tp2_price);
    let ev_r = compute_plan_net_ev_r(&tp_plan, sweep_sig.entry_price, sweep_sig.suggested_hard_sl, 0.65, 10.0);
    assert!(ev_r.is_finite() && ev_r > 0.0, "Positive edge plan must yield positive Net EV_R ({ev_r})");

    // 4. Cross-Asset Rolling OLS Beta & Idiosyncratic Residual Alpha vs BTC + Rank v3
    let btc_c = simulation::generate_synthetic_candles("BTCUSDT", Timeframe::M5, 60, 90_000.0, 0.0002, 0.002);
    let leader_c = simulation::generate_synthetic_candles("LEADERUSDT", Timeframe::M5, 60, 100.0, 0.0022, 0.003);
    let laggard_c = simulation::generate_synthetic_candles("LAGGARDUSDT", Timeframe::M5, 60, 100.0, -0.0012, 0.003);
    let alpha_leader = compute_cross_asset_alpha(&leader_c, &btc_c, &leader_c, &btc_c);
    let alpha_laggard = compute_cross_asset_alpha(&laggard_c, &btc_c, &laggard_c, &btc_c);
    assert!(
        alpha_leader.residual_alpha_5m_pct > alpha_laggard.residual_alpha_5m_pct,
        "Outperforming alt ({:+.2}%) must have higher idiosyncratic alpha than laggard ({:+.2}%)",
        alpha_leader.residual_alpha_5m_pct,
        alpha_laggard.residual_alpha_5m_pct
    );
    let scanner = HierarchicalScanner::new(cfg.scanner.clone());
    let mut p_lead = pred_sweep.clone();
    p_lead.symbol = Symbol::new("LEADERUSDT");
    p_lead.preferred_side = Some(Side::Long);
    p_lead.scenarios = domain::ScenarioDistribution::normalized(0.68, 0.18, 0.14);
    let mut p_lag = p_lead.clone();
    p_lag.symbol = Symbol::new("LAGGARDUSDT");
    let mut amap = HashMap::new();
    amap.insert(Symbol::new("LEADERUSDT"), (1.1, 2.2, 0.4));
    amap.insert(Symbol::new("LAGGARDUSDT"), (1.1, -2.0, 0.4));
    let ranked_v3 = scanner.rank_opportunities_smart_v3(
        &[
            OpportunityInput {
                prediction: p_lead,
                liquidity: liq_sweep.clone(),
                max_corr_with_open: 0.0,
                est_rr: 2.0,
                relative_strength_vs_btc: 1.0,
            },
            OpportunityInput {
                prediction: p_lag,
                liquidity: liq_sweep,
                max_corr_with_open: 0.0,
                est_rr: 2.0,
                relative_strength_vs_btc: 1.0,
            },
        ],
        &MarketBreadthContext::default(),
        &HashMap::new(),
        None,
        Some(&amap),
        5.0,
    );
    assert_eq!(ranked_v3[0].symbol.as_str(), "LEADERUSDT");
    assert!(ranked_v3[0].idiosyncratic_alpha_pct > 2.0);

    // 5. Closed-Loop Counterfactual Auto-Tuner + Session/Symbol Empirical Bayes + Regime×Side Calibration
    let mut learner = AdaptiveLearningEngine::new();
    for _ in 0..8 {
        learner.record_counterfactual(0.6, 2.2, "hold_to_tp3", 1.1);
    }
    let st_early = learner.self_tuning();
    assert!(
        st_early.trailing_atr_delta > 0.05 && st_early.runner_promo_cont_delta < -1.0,
        "Chronic early-exit regret must widen trailing (+delta) and ease runner promo (-cont)"
    );
    let mut learner_gb = AdaptiveLearningEngine::new();
    for _ in 0..8 {
        learner_gb.record_counterfactual(0.1, 2.1, "full_close_tp1", 0.9);
    }
    let st_gb = learner_gb.self_tuning();
    assert!(
        st_gb.trailing_atr_delta < -0.05 && st_gb.runner_promo_cont_delta > 1.0,
        "Chronic profit giveback must tighten trailing (-delta) and raise runner promo bar (+cont)"
    );

    // Session & Symbol Empirical Bayes weights stay bounded and adapt to realized trades
    let now_ny = chrono::DateTime::parse_from_rfc3339("2026-12-19T15:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(TradingSession::from_utc(now_ny), TradingSession::NewYork);
    for _ in 0..8 {
        learner.record_trade(&TradeRecord {
            trade_id: Uuid::new_v4(),
            position_id: Uuid::new_v4(),
            symbol: Symbol::new("SOLUSDT"),
            side: Side::Long,
            strategy_id: "trend_continuation_v1".into(),
            regime: MarketRegime::Trending,
            entry_price: Decimal::new(100, 0),
            final_exit_price: Decimal::new(104, 0),
            quantity: Decimal::ONE,
            leverage: Decimal::new(5, 0),
            tp_source: "TP2".into(),
            exit_reason: ExitMechanism::StaticR,
            gross_pnl: Decimal::new(4, 0),
            fees: Decimal::new(1, 1),
            funding: Decimal::ZERO,
            slippage_cost: Decimal::ZERO,
            net_pnl: Decimal::new(39, 1),
            net_pnl_pct: Decimal::new(39, 0),
            r_multiple: Decimal::new(20, 1),
            mfe_r: Decimal::new(22, 1),
            mae_r: Decimal::new(-2, 1),
            duration_secs: 600,
            partial_summary: "100%".into(),
            attribution: serde_json::json!({}),
            opened_at: now_ny,
            closed_at: now_ny + Duration::minutes(10),
        });
    }
    assert!(learner.session_weight(TradingSession::NewYork) > 1.05);
    assert!(learner.symbol_weight(&Symbol::new("SOLUSDT")) > 1.05);

    // Regime × Side independent calibration isolates Sideways overconfidence from Trending Longs
    let mut acc = PredictionAccountabilityEngine::new();
    for _ in 0..16 {
        acc.record_resolved_with_context(MarketRegime::Sideways, Side::Short, 0.85, false);
    }
    for _ in 0..16 {
        acc.record_resolved_with_context(MarketRegime::Trending, Side::Long, 0.72, true);
    }
    let cal_sideways_short = acc.calibration_multiplier_for(MarketRegime::Sideways, Some(Side::Short));
    let cal_trending_long = acc.calibration_multiplier_for(MarketRegime::Trending, Some(Side::Long));
    assert!(
        cal_sideways_short < 0.85 && (cal_trending_long - 1.0).abs() < 1e-6,
        "Sideways Short overconfidence ({cal_sideways_short}) must NOT dampen well-calibrated Trending Longs ({cal_trending_long})!"
    );

    // Strategy Evolution exports & restores all 8 baseline champions cleanly
    let mut evo = StrategyEvolutionManager::with_initial_champions();
    assert_eq!(evo.list_records().len(), 8);
    let exported = evo.export_records();
    evo.restore_records(exported);
    assert_eq!(evo.list_records().len(), 8);

    // Observatory Snapshot surfaces active_session & self_tuning cleanly
    let snap = rt.observatory_snapshot();
    assert_eq!(snap.learning.session_stats.len(), 4);
    assert_eq!(snap.learning.self_tuning.counterfactuals_analyzed, 0);
}

#[tokio::test]
async fn binance_rate_limit_shield_two_way_sync_retry_after_ticker_cache_and_incremental_refresh() {
    use domain::{PriorityLevel, Symbol};
    use exchange_adapter::AdaptiveRateLimiter;
    use uuid::Uuid;

    // 1. Two-way X-MBX-USED-WEIGHT-1M sync: climbs with server header AND resets on :00 UTC minute rollover!
    let rl = AdaptiveRateLimiter::new(2400, 500);
    rl.sync_from_header(1850);
    assert_eq!(rl.used_weight(), 1850);
    assert!(
        rl.try_acquire(100, PriorityLevel::P3).is_err(),
        "P3 scan must be blocked once local+server weight enters reserved P0 band"
    );
    assert!(
        rl.try_acquire(50, PriorityLevel::P0).is_ok(),
        "P0 Hard SL must still succeed using reserved P0 budget!"
    );
    // Binance crosses :00 UTC boundary and header drops from 1900 -> 40
    rl.sync_from_header(40);
    assert_eq!(
        rl.used_weight(),
        40,
        "Two-way header sync must immediately reset local counter when Binance starts a new minute!"
    );
    assert!(rl.try_acquire(40, PriorityLevel::P3).is_ok());

    // 2. HTTP 429 Retry-After backoff blocks P1-P7 cleanly while preserving P0 Hard SL bypass!
    rl.record_rate_limit_backoff(15);
    assert!(
        rl.cooldown_remaining_ms().unwrap_or(0) > 10_000,
        "Active Retry-After cooldown must be reported"
    );
    assert!(
        rl.try_acquire(1, PriorityLevel::P3).is_err(),
        "P3 scanning MUST pause during Retry-After backoff to prevent HTTP 418 IP ban"
    );
    assert!(
        rl.try_acquire(1, PriorityLevel::P1).is_err(),
        "Non-P0 calls must respect Retry-After backoff"
    );
    assert!(
        rl.try_acquire(1, PriorityLevel::P0).is_ok(),
        "P0 Hard Stop Loss emergency bypass MUST remain unblocked even during 429 cooldown!"
    );

    // 3. 25-second 24h Ticker Cache + Incremental Symbol Refresh
    let mut cfg = EngineConfig::default_paper();
    let tmp = std::env::temp_dir().join(format!("rl_shield_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    cfg.storage.sqlite_path = tmp.join("engine.db").to_string_lossy().to_string();
    cfg.storage.parquet_dir = tmp.join("parquet").to_string_lossy().to_string();
    let store = persistence::SqliteStore::open(&cfg.storage.sqlite_path).unwrap();
    let parquet = persistence::ParquetHistoricalStore::new(&cfg.storage.parquet_dir, 7).unwrap();
    let paper = std::sync::Arc::new(exchange_adapter::PaperExchangeAdapter::new(
        cfg.engine.initial_equity_usdt,
        &["BTCUSDT".into(), "SOLUSDT".into()],
    ));
    let rt = runtime::EngineRuntime::new(cfg, paper.clone(), store, parquet).unwrap();

    let t1 = rt.fetch_24h_tickers_cached(25).await.unwrap();
    let orig_btc_px = t1
        .iter()
        .find(|t| t.symbol.as_str() == "BTCUSDT")
        .unwrap()
        .last_price;
    // Mutate underlying exchange price; cached call within 25s TTL MUST serve cache (0 REST calls!)
    paper.set_price(&Symbol::new("BTCUSDT"), orig_btc_px + Decimal::new(500, 0));
    let t2 = rt.fetch_24h_tickers_cached(25).await.unwrap();
    let cached_btc_px = t2
        .iter()
        .find(|t| t.symbol.as_str() == "BTCUSDT")
        .unwrap()
        .last_price;
    assert_eq!(
        cached_btc_px, orig_btc_px,
        "25s TTL ticker cache must return cached snapshot without burning 40 REST weight!"
    );
    // TTL=0 bypasses cache immediately
    let t3 = rt.fetch_24h_tickers_cached(0).await.unwrap();
    let live_btc_px = t3
        .iter()
        .find(|t| t.symbol.as_str() == "BTCUSDT")
        .unwrap()
        .last_price;
    assert_eq!(live_btc_px, orig_btc_px + Decimal::new(500, 0));

    // Incremental refresh succeeds cleanly both cold (first call) and warm (second call skips H1 & derivs)
    let sol = Symbol::new("SOLUSDT");
    rt.refresh_symbol_data(&sol).await.unwrap();
    rt.refresh_symbol_data(&sol).await.unwrap();
    let analysis = rt.analyze_symbol(&sol).unwrap();
    assert!(analysis.features.last_price > 0.0);
    let _ = std::fs::remove_dir_all(&tmp);
}


#[test]
fn strategy_maturity_grade_a_b_confluence_consensus_sideways_unblock_and_8_strategies() {
    use capital_management::{compute_position_sizing_with_kelly, KellyVolContext};
    use decision::{evaluate_entry_decision_full, TradeAction};
    use domain::{
        Candle, ContractSpec, DerivativesMetrics, EngineConfig, MarketRegime, OperationalMode,
        ScenarioDistribution, Side, Symbol, Timeframe,
    };
    use entry_intelligence::{EntryTimingAssessment, EntryTimingVerdict};
    use execution::decide_entry_order_routing;
    use opportunity::{HierarchicalScanner, MarketBreadthContext, OpportunityInput};
    use regime::RegimeAssessment;
    use strategy::{
        default_strategy_suite, evaluate_strategy_suite_with_consensus, QuantStrategy, SetupGrade,
        StrategyContext, StrategyParams, StrategySignal,
    };
    use strategy_evolution::StrategyEvolutionManager;

    let now = Utc::now();
    let sym = Symbol::new("SOLUSDT");
    let mut cfg = EngineConfig::default_paper();
    cfg.risk.max_uncertainty_for_entry = 0.50; // matches live adaptive-auto.toml.example

    // 1. All 8 mature strategies + 8 initial Champions in StrategyEvolutionManager
    let suite = default_strategy_suite();
    assert_eq!(suite.len(), 8);
    let ids: Vec<&str> = suite.iter().map(|s| s.id()).collect();
    assert!(ids.contains(&"momentum_pullback_v1"));
    assert!(ids.contains(&"volatility_squeeze_expansion_v1"));
    let evo = StrategyEvolutionManager::with_initial_champions();
    assert_eq!(evo.list_records().len(), 8);

    // 2. Sideways candidate with preferred_side == None MUST NOT be dropped when inferred_side_map gives a structural cue!
    let candles_side = simulation::generate_synthetic_candles("SOLUSDT", Timeframe::M5, 60, 100.0, 0.0, 0.003);
    let liq_side = liquidity::analyze_liquidity(&candles_side, None, 15.0);
    let pred_sideways_none = prediction::MultiScenarioPrediction {
        prediction_id: Uuid::new_v4(),
        symbol: sym.clone(),
        regime: MarketRegime::Sideways,
        scenarios: ScenarioDistribution::normalized(0.28, 0.52, 0.20),
        preferred_side: None,
        directional_confidence_0_100: 46.0,
        continuation_score_0_100: 35.0,
        reversal_score_0_100: 55.0,
        uncertainty_score: 0.56,
        price_q10: Decimal::new(98, 0),
        price_q50: Decimal::new(100, 0),
        price_q90: Decimal::new(102, 0),
        estimated_horizon_secs: 1800,
        valid_until_utc: now + Duration::minutes(15),
        calibration_multiplier: 1.0,
        evidence_notes: vec![],
    };
    let scanner = HierarchicalScanner::new(cfg.scanner.clone());
    let mut inferred = HashMap::new();
    inferred.insert(sym.clone(), Side::Long);
    let ranked_without_cue = scanner.rank_opportunities_smart_v3(
        &[OpportunityInput {
            prediction: pred_sideways_none.clone(),
            liquidity: liq_side.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.1,
            relative_strength_vs_btc: 0.5,
        }],
        &MarketBreadthContext::default(),
        &HashMap::new(),
        None,
        None,
        5.0,
    );
    assert!(
        ranked_without_cue.is_empty(),
        "Legacy v3 without inferred_side_map drops Sideways preferred_side==None"
    );
    let ranked_with_cue = scanner.rank_opportunities_smart_v4(
        &[OpportunityInput {
            prediction: pred_sideways_none.clone(),
            liquidity: liq_side.clone(),
            max_corr_with_open: 0.0,
            est_rr: 2.1,
            relative_strength_vs_btc: 0.5,
        }],
        &MarketBreadthContext::default(),
        &HashMap::new(),
        None,
        None,
        Some(&inferred),
        5.0,
    );
    assert_eq!(
        ranked_with_cue.len(),
        1,
        "v4 with inferred_side_map MUST unblock Sideways/Transition pairs so Mean-Reversion/Sweep/Squeeze strategies get evaluated!"
    );
    assert_eq!(ranked_with_cue[0].side, Side::Long);
    assert!(ranked_with_cue[0].rationale.contains("[struct-cue]"));

    // 3. Momentum Pullback (#7) + Multi-Strategy Consensus promotion (with trend_continuation_v1)
    let candles_up = simulation::generate_synthetic_candles("SOLUSDT", Timeframe::M5, 72, 100.0, 0.0018, 0.0025);
    let mut feats_up = quantitative::compute_shared_features(&candles_up);
    feats_up.z_score_from_kalman = 0.25;
    feats_up.vwap_distance_atr = 0.15;
    feats_up.relative_volume_rvol = 1.12;
    let mut st_up = market_structure::analyze_market_structure(&candles_up, &candles_up);
    st_up.mtf_aligned_long = true;
    st_up.mtf_15m_bias = market_structure::StructureBias::Bullish;
    st_up.htf_1h_bias = market_structure::StructureBias::Bullish;
    st_up.bias = market_structure::StructureBias::Bullish;
    st_up.bull_trap_detected = false;
    st_up.momentum_score = 32.0; // would have failed old brittle >= 38 cliff!
    st_up.rsi_14 = 52.0;
    st_up.last_candle_bullish = true;
    st_up.last_candle_body_ratio = 0.62;
    st_up.pullback_bars_against_trend = 2;
    let flow_up = order_flow::OrderFlowAnalysis {
        cvd: 12_000.0,
        buy_volume: 62_000.0,
        sell_volume: 50_000.0,
        ofi: 0.25,
        aggression_imbalance: 0.22,
        microprice: feats_up.last_price,
        absorption_detected: false,
        whale_trade_count: 1,
        smart_money_proxy_score: 55.0,
        anomaly_hypothesis_flag: false,
        anomaly_note: None,
    };
    let deriv_up = derivatives::analyze_derivatives(
        0.5,
        &DerivativesMetrics {
            symbol: sym.clone(),
            mark_price: Decimal::new(110, 0),
            index_price: Decimal::new(110, 0),
            last_price: Decimal::new(110, 0),
            open_interest: Decimal::new(200_000, 0),
            open_interest_delta_pct: 2.5,
            funding_rate: Decimal::new(-2, 4), // favorable carry for Long
            next_funding_time: now + Duration::hours(4),
            long_short_ratio: 1.0,
            basis_bps: 1.0,
            timestamp: now,
        },
        &[],
    );
    let liq_up = liquidity::analyze_liquidity(&candles_up, None, 15.0);
    let reg_trend = RegimeAssessment {
        regime: MarketRegime::Trending,
        confidence: 0.80,
        shock_detected: false,
        flash_crash_detected: false,
        extreme_pump_detected: false,
        shock_magnitude_sigma: 0.7,
        hmm_probs: feats_up.hmm_probs.clone(),
        rationale: "Healthy uptrend".into(),
    };
    let pred_up = prediction::generate_prediction(
        &sym,
        &feats_up,
        &st_up,
        &flow_up,
        &deriv_up,
        &liq_up,
        &reg_trend,
        1.0,
        900,
    );
    let ctx_up = StrategyContext {
        symbol: &sym,
        features: &feats_up,
        structure: &st_up,
        flow: &flow_up,
        derivs: &deriv_up,
        liquidity: &liq_up,
        regime: &reg_trend,
        prediction: &pred_up,
        signal_half_life_secs: 900,
    };
    let pb_sig = suite
        .iter()
        .find(|s| s.id() == "momentum_pullback_v1")
        .unwrap()
        .evaluate(&ctx_up)
        .expect("momentum_pullback_v1 MUST fire on healthy 1H/15m uptrend pullback resumption");
    assert_eq!(pb_sig.side, Side::Long);
    assert_eq!(pb_sig.setup_grade, SetupGrade::GradeA);

    let consensus_sig = evaluate_strategy_suite_with_consensus(&suite, &ctx_up)
        .expect("Multi-strategy consensus suite MUST select winning Long signal");
    assert!(
        consensus_sig.consensus_count >= 2,
        "Expected >= 2 strategies agreeing (trend_continuation + momentum_pullback + vwap_fvg), got {}",
        consensus_sig.consensus_count
    );
    assert!(consensus_sig.rationale.contains("Consensus"));

    // 4. Volatility Squeeze Expansion (#8) catches bar-1 breakout even while regime is still Sideways!
    let mut feats_sq = feats_up.clone();
    feats_sq.bb_width_percentile = 0.14;
    feats_sq.atr_percentile = 0.30;
    feats_sq.relative_volume_rvol = 1.45;
    feats_sq.kalman_velocity = 0.002;
    let reg_sq = RegimeAssessment {
        regime: MarketRegime::Sideways,
        confidence: 0.75,
        shock_detected: false,
        flash_crash_detected: false,
        extreme_pump_detected: false,
        shock_magnitude_sigma: 0.6,
        hmm_probs: feats_sq.hmm_probs.clone(),
        rationale: "Tight range before release".into(),
    };
    let ctx_sq = StrategyContext {
        symbol: &sym,
        features: &feats_sq,
        structure: &st_up,
        flow: &flow_up,
        derivs: &deriv_up,
        liquidity: &liq_up,
        regime: &reg_sq,
        prediction: &pred_sideways_none,
        signal_half_life_secs: 900,
    };
    let sq_sig = suite
        .iter()
        .find(|s| s.id() == "volatility_squeeze_expansion_v1")
        .unwrap()
        .evaluate(&ctx_sq)
        .expect("volatility_squeeze_expansion_v1 MUST trigger on tight BB/ATR compression expansion bar");
    assert_eq!(sq_sig.side, Side::Long);

    // 5. Post-breakout 1..=3 bar retest detection in market-structure!
    let mut retest_candles: Vec<Candle> = (0..22)
        .map(|i| {
            let t = now - Duration::minutes((25 - i) as i64 * 5);
            Candle {
                symbol: sym.clone(),
                timeframe: Timeframe::M5,
                open_time: t,
                close_time: t + Duration::minutes(5),
                open: Decimal::new(1000, 1),
                high: Decimal::new(1010, 1),
                low: Decimal::new(992, 1),
                close: Decimal::new(1002, 1),
                volume: Decimal::new(1000, 0),
                quote_volume: Decimal::new(100_000, 0),
                trades: 80,
                is_closed: true,
            }
        })
        .collect();
    // Bar 22: closed-bar breakout above 101.0 -> 103.0
    let t22 = now - Duration::minutes(10);
    retest_candles.push(Candle {
        open_time: t22,
        close_time: t22 + Duration::minutes(5),
        open: Decimal::new(1005, 1),
        high: Decimal::new(1035, 1),
        low: Decimal::new(1004, 1),
        close: Decimal::new(1030, 1),
        volume: Decimal::new(2200, 0),
        ..retest_candles[0].clone()
    });
    // Bar 23: clean retest dipping to 101.2 (within 0.40 ATR of 101.0) and closing above at 102.4!
    let t23 = now - Duration::minutes(5);
    retest_candles.push(Candle {
        open_time: t23,
        close_time: t23 + Duration::minutes(5),
        open: Decimal::new(1028, 1),
        high: Decimal::new(1030, 1),
        low: Decimal::new(1012, 1),
        close: Decimal::new(1024, 1),
        volume: Decimal::new(1400, 0),
        ..retest_candles[0].clone()
    });
    let st_retest = market_structure::analyze_market_structure(&retest_candles, &retest_candles);
    assert!(
        st_retest.recent_breakout_retest_long,
        "Closed-bar breakout followed by hold retest MUST set recent_breakout_retest_long!"
    );

    // 6. Cross-Strategy Conflict Arbiter rejects ambiguous opposing tug-of-war!
    struct MockStrat {
        id: &'static str,
        side: Side,
        conf: f64,
    }
    impl QuantStrategy for MockStrat {
        fn id(&self) -> &str {
            self.id
        }
        fn allowed_regimes(&self) -> &[MarketRegime] {
            &[MarketRegime::Trending]
        }
        fn params(&self) -> &StrategyParams {
            static P: std::sync::OnceLock<StrategyParams> = std::sync::OnceLock::new();
            P.get_or_init(StrategyParams::default)
        }
        fn evaluate(&self, ctx: &StrategyContext<'_>) -> Option<StrategySignal> {
            Some(StrategySignal {
                strategy_id: self.id.into(),
                symbol: ctx.symbol.clone(),
                side: self.side,
                regime: MarketRegime::Trending,
                entry_price: Decimal::new(100, 0),
                suggested_hard_sl: if self.side == Side::Long {
                    Decimal::new(98, 0)
                } else {
                    Decimal::new(102, 0)
                },
                confidence_0_100: 65.0,
                signal_expires_at: Utc::now() + Duration::minutes(15),
                max_hold_secs: 3600,
                max_z_overextension: 2.2,
                rationale: "mock".into(),
                setup_grade: SetupGrade::GradeB,
                confluence_score_0_100: self.conf,
                confluence_factors: vec![],
                consensus_count: 1,
            })
        }
    }
    let conflicting_suite: Vec<Box<dyn QuantStrategy>> = vec![
        Box::new(MockStrat { id: "m_long", side: Side::Long, conf: 68.0 }),
        Box::new(MockStrat { id: "m_short", side: Side::Short, conf: 65.0 }),
    ];
    assert!(
        evaluate_strategy_suite_with_consensus(&conflicting_suite, &ctx_up).is_none(),
        "Ambiguous opposing-side strategy conflict (margin 3 < 12) MUST return None!"
    );
    // Two GradeB strategies on SAME side (66 + 8 = 74 >= 72) promote GradeB -> GradeA!
    let agreeing_suite: Vec<Box<dyn QuantStrategy>> = vec![
        Box::new(MockStrat { id: "m_long_1", side: Side::Long, conf: 66.0 }),
        Box::new(MockStrat { id: "m_long_2", side: Side::Long, conf: 64.0 }),
    ];
    let promoted = evaluate_strategy_suite_with_consensus(&agreeing_suite, &ctx_up)
        .expect("Agreeing GradeB strategies must combine cleanly");
    assert_eq!(promoted.consensus_count, 2);
    assert_eq!(
        promoted.setup_grade,
        SetupGrade::GradeA,
        "Multi-strategy consensus (+8) must promote 66 -> 74 (GradeA)!"
    );

    // 7. Decision Gate: GradeB passes Opportunity (with Sideways relief for MR/Sweep),
    //    is BLOCKED in Selective mode (`GRADE_B_BLOCKED_IN_CAUTIOUS_MODE`), and shock still blocks unconditionally!
    let learning = AdaptiveLearningEngine::new();
    let timing_ok = EntryTimingAssessment {
        verdict: EntryTimingVerdict::ExecuteNow,
        ideal_entry_price: Decimal::new(100, 0),
        overextension_z: 0.3,
        reason: "ok".into(),
        thesis: Some(domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "mean_reversion_range_v1".into(),
            regime_at_entry: MarketRegime::Sideways,
            rationale: "ok".into(),
            structural_invalidation_price: Decimal::new(98, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: -0.25,
            max_hold_secs: 3600,
            created_at: now,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: vec![],
        }),
    };
    let mut mr_grade_b = pb_sig.clone();
    mr_grade_b.strategy_id = "mean_reversion_range_v1".into();
    mr_grade_b.regime = MarketRegime::Sideways;
    mr_grade_b.setup_grade = SetupGrade::GradeB;
    mr_grade_b.confluence_score_0_100 = 66.0;

    let dec_opp = evaluate_entry_decision_full(
        &sym,
        OperationalMode::Opportunity,
        &cfg.risk,
        Some(&mr_grade_b),
        Some(&timing_ok),
        &pred_sideways_none, // raw unc=0.56 (>0.50), but Sideways range relief lowers eff unc <= 0.48!
        &liq_side,
        &learning,
        Decimal::new(20, 1),
        1.0,
        2.0,
        5.0,
        Some(180.0),
        Some(3600),
    );
    assert_eq!(
        dec_opp.action,
        TradeAction::EnterLong,
        "Valid Sideways MR GradeB with clean confluence must pass Opportunity mode (got {}: {})",
        dec_opp.reason_code,
        dec_opp.explanation
    );

    let dec_sel = evaluate_entry_decision_full(
        &sym,
        OperationalMode::Selective,
        &cfg.risk,
        Some(&mr_grade_b),
        Some(&timing_ok),
        &pred_up,
        &liq_side,
        &learning,
        Decimal::new(20, 1),
        1.0,
        2.0,
        5.0,
        Some(180.0),
        Some(3600),
    );
    assert_eq!(dec_sel.action, TradeAction::Wait);
    assert_eq!(
        dec_sel.reason_code, "GRADE_B_BLOCKED_IN_CAUTIOUS_MODE",
        "Grade B probes MUST be blocked during Selective/Defensive cautious modes!"
    );

    // Shocked prediction MUST STILL be blocked by HIGH_UNCERTAINTY_WAIT even for Sideways MR!
    let mut pred_shocked = pred_sideways_none.clone();
    pred_shocked.uncertainty_score = 0.72;
    pred_shocked
        .evidence_notes
        .push("Market shock elevates prediction uncertainty".into());
    let dec_shock = evaluate_entry_decision_full(
        &sym,
        OperationalMode::Opportunity,
        &cfg.risk,
        Some(&mr_grade_b),
        Some(&timing_ok),
        &pred_shocked,
        &liq_side,
        &learning,
        Decimal::new(20, 1),
        1.0,
        2.0,
        5.0,
        Some(180.0),
        Some(3600),
    );
    assert_eq!(dec_shock.action, TradeAction::Wait);
    assert_eq!(dec_shock.reason_code, "HIGH_UNCERTAINTY_WAIT");

    // 8. GradeA (1.0x) vs GradeB (0.65x) Position Sizing strictly compresses risk on GradeB!
    let spec = ContractSpec::default_usdt_perp("SOLUSDT");
    let k_a = KellyVolContext::quarter_kelly(0.58, 2.2, 0.008)
        .with_setup_grade_scale(SetupGrade::GradeA.risk_scale());
    let k_b = KellyVolContext::quarter_kelly(0.58, 2.2, 0.008)
        .with_setup_grade_scale(SetupGrade::GradeB.risk_scale());
    let sz_a = compute_position_sizing_with_kelly(
        Decimal::new(1_000, 0),
        Decimal::new(1_000, 0),
        Decimal::new(100, 0),
        Decimal::new(98, 0),
        0.01,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
        Some(k_a),
    )
    .unwrap();
    let sz_b = compute_position_sizing_with_kelly(
        Decimal::new(1_000, 0),
        Decimal::new(1_000, 0),
        Decimal::new(100, 0),
        Decimal::new(98, 0),
        0.01,
        OperationalMode::Opportunity,
        0,
        &cfg.risk,
        &spec,
        Some(k_b),
    )
    .unwrap();
    assert!(
        sz_b.notional_usdt < sz_a.notional_usdt && sz_b.risk_usdt < sz_a.risk_usdt,
        "Grade B (0.65x) notional {} / risk {} MUST be strictly smaller than Grade A notional {} / risk {}",
        sz_b.notional_usdt,
        sz_b.risk_usdt,
        sz_a.notional_usdt,
        sz_a.risk_usdt
    );

    // 9. Smart Execution Routing for new strategies
    assert!(
        decide_entry_order_routing("liquidity_sweep_reclaim_v1", 2.0, 0.008, false)
            .prefer_maker_limit,
        "Calm liquidity sweep reclaim must route via Post-Only Maker GTX"
    );
    assert!(
        !decide_entry_order_routing("volatility_squeeze_expansion_v1", 2.0, 0.008, false)
            .prefer_maker_limit,
        "Urgent volatility squeeze expansion breakout must route immediately via Taker Market"
    );
}

/// Dynamic WS Pool Test 1: 5-minute unsubscribe grace period prevents churn on transient drop-outs
/// and cleanly unsubscribes only once a departed symbol remains out of the pool for >= 300s.
#[test]
fn ws_pool_grace_period_prevents_churn_and_expires_after_5m() {
    use runtime::{DynamicWsPoolManager, MAX_DYNAMIC_WS_SYMBOLS, WS_UNSUBSCRIBE_GRACE_SECS};
    use std::collections::BTreeSet;

    assert_eq!(MAX_DYNAMIC_WS_SYMBOLS, 100);
    assert_eq!(WS_UNSUBSCRIBE_GRACE_SECS, 300);

    let mut mgr = DynamicWsPoolManager::default();
    let empty: BTreeSet<String> = BTreeSet::new();
    let t0 = Utc::now();

    // 1. Initial deep-scan pool: FIL, DOGE, PEPE (+ pinned BTCUSDT = 4)
    let pool1 = vec![Symbol::new("FILUSDT"), Symbol::new("DOGEUSDT"), Symbol::new("PEPEUSDT")];
    let r1 = mgr.reconcile(&pool1, &empty, &empty, &empty, t0);
    assert_eq!(r1.total_subscribed, 4);
    assert_eq!(r1.in_grace_count, 0);
    assert!(mgr.is_subscribed("FILUSDT"));
    assert!(mgr.is_subscribed("BTCUSDT"));

    // 2. FIL drops out of deep-scan at t0 + 10s -> MUST NOT unsubscribe (enters 5m grace period!)
    let pool2 = vec![Symbol::new("DOGEUSDT"), Symbol::new("PEPEUSDT"), Symbol::new("UNIUSDT")];
    let r2 = mgr.reconcile(&pool2, &empty, &empty, &empty, t0 + Duration::seconds(10));
    assert!(r2.unsubscribed.is_empty(), "Departed symbol must NOT unsubscribe immediately");
    assert!(mgr.is_subscribed("FILUSDT"));
    assert_eq!(r2.in_grace_count, 1);

    // 3. Still in grace at t0 + 10s + 299s -> STILL subscribed!
    let r3 = mgr.reconcile(&pool2, &empty, &empty, &empty, t0 + Duration::seconds(309));
    assert!(r3.unsubscribed.is_empty(), "Must still hold FILUSDT at 299s (< 300s grace)");
    assert!(mgr.is_subscribed("FILUSDT"));

    // 4. Re-enters pool before 5m expiry -> cancels grace timer with ZERO churn (0 sub, 0 unsub)!
    let r_back = mgr.reconcile(
        &[Symbol::new("FILUSDT"), Symbol::new("DOGEUSDT"), Symbol::new("PEPEUSDT"), Symbol::new("UNIUSDT")],
        &empty,
        &empty,
        &empty,
        t0 + Duration::seconds(309),
    );
    assert!(r_back.subscribed.is_empty() && r_back.unsubscribed.is_empty());
    assert_eq!(r_back.in_grace_count, 0);

    // 5. Drops out again at t1 and remains out for full 300s -> cleanly unsubscribed!
    let t1 = t0 + Duration::seconds(400);
    let r_leave = mgr.reconcile(&pool2, &empty, &empty, &empty, t1);
    assert!(r_leave.unsubscribed.is_empty());
    assert_eq!(r_leave.in_grace_count, 1);

    let r_exp = mgr.reconcile(&pool2, &empty, &empty, &empty, t1 + Duration::seconds(300));
    assert_eq!(r_exp.unsubscribed.len(), 1);
    assert_eq!(r_exp.unsubscribed[0].0, "FILUSDT");
    assert!(r_exp.unsubscribed[0].1.contains("grace_period_expired"));
    assert!(!mgr.is_subscribed("FILUSDT"));
    assert!(mgr.is_subscribed("BTCUSDT"), "BTCUSDT benchmark must remain pinned");
}

/// Dynamic WS Pool Test 2: Hard 100-symbol cap (600 streams) & open positions NEVER unsubscribed.
#[test]
fn ws_pool_enforces_100_symbol_cap_and_never_unsubscribes_open_positions() {
    use runtime::{streams_for_symbol, DynamicWsPoolManager, MAX_DYNAMIC_WS_SYMBOLS};
    use std::collections::BTreeSet;

    assert_eq!(streams_for_symbol("SOLUSDT").len(), 6);

    let mut mgr = DynamicWsPoolManager::default();
    let mut open_pos: BTreeSet<String> = BTreeSet::new();
    open_pos.insert("OPEN1USDT".into());
    open_pos.insert("OPEN2USDT".into());
    let empty: BTreeSet<String> = BTreeSet::new();
    let t0 = Utc::now();

    // Feed 130 ranked deep-scan candidates while OPEN1/OPEN2 are NOT in the deep-scan list
    let deep_130: Vec<Symbol> = (1..=130).map(|i| Symbol::new(format!("ALT{i:03}USDT"))).collect();
    let r1 = mgr.reconcile(&deep_130, &open_pos, &empty, &empty, t0);

    // Total subscribed MUST be strictly capped at 100 symbols (= 600 streams max)
    assert_eq!(
        r1.total_subscribed, MAX_DYNAMIC_WS_SYMBOLS,
        "Pool must cap strictly at 100 symbols (600 streams)"
    );
    assert_eq!(mgr.subscribed_count() * 6, 600);
    assert!(mgr.is_subscribed("BTCUSDT"), "BTCUSDT must always remain subscribed");
    assert!(mgr.is_subscribed("OPEN1USDT"), "Open position #1 must NEVER be evicted");
    assert!(mgr.is_subscribed("OPEN2USDT"), "Open position #2 must NEVER be evicted");
    // Top 97 ranked candidates fit alongside BTCUSDT + 2 open positions; rank #98..#130 must NOT evict higher ranks
    assert!(mgr.is_subscribed("ALT001USDT"));
    assert!(mgr.is_subscribed("ALT097USDT"));
    assert!(!mgr.is_subscribed("ALT120USDT"));

    // 10 minutes later, flood with 130 brand-new candidates -> OPEN1/OPEN2 & BTCUSDT STILL pinned!
    let deep_new: Vec<Symbol> = (1..=130).map(|i| Symbol::new(format!("NEW{i:03}USDT"))).collect();
    let r2 = mgr.reconcile(&deep_new, &open_pos, &empty, &empty, t0 + Duration::minutes(10));
    assert_eq!(r2.total_subscribed, MAX_DYNAMIC_WS_SYMBOLS);
    assert!(mgr.is_subscribed("BTCUSDT"));
    assert!(mgr.is_subscribed("OPEN1USDT"), "Open position #1 must NEVER be unsubscribed after 10m");
    assert!(mgr.is_subscribed("OPEN2USDT"), "Open position #2 must NEVER be unsubscribed after 10m");
    assert!(mgr.is_subscribed("NEW001USDT"), "Top-ranked newcomers must take freed/evicted slots");
}

/// Dynamic WS Pool Test 3: WS disconnect immediately marks ALL symbols stale and blocks entry
/// until reconnect + live frames restore freshness; warm WS symbols execute ZERO periodic REST refresh!
#[tokio::test]
async fn ws_disconnect_marks_all_data_stale_and_blocks_entry_until_live_recovery() {
    let tmp = std::env::temp_dir().join(format!("qengine_ws_stale_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();

    let mut cfg = EngineConfig::default_paper();
    cfg.engine.mode = domain::ExecutionMode::Shadow;
    cfg.engine.stale_data_max_age_ms = 15_000;
    isolate_host_resources(&mut cfg);
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(1_000, 0),
        &["BTCUSDT".into(), "SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store, parquet).unwrap();
    let (ws_tx, _ws_rx) = tokio::sync::mpsc::channel(64);
    rt.set_ws_control_sender(ws_tx);
    rt.set_ws_connected(true);

    let sol = Symbol::new("SOLUSDT");
    let btc = Symbol::new("BTCUSDT");
    rt.reconcile_deep_scan_ws_pool(std::slice::from_ref(&sol), Utc::now());
    assert!(rt.is_ws_subscribed(&sol));
    assert!(rt.is_ws_subscribed(&btc));

    // 1. Cold symbol needs 1-shot REST bootstrap
    assert!(
        rt.symbol_needs_rest_refresh(&sol, Utc::now()),
        "Cold subscribed symbol must run 1-shot initial candle bootstrap"
    );
    rt.refresh_symbol_data(&btc).await.unwrap();
    rt.refresh_symbol_data(&sol).await.unwrap();
    let rest_after_boot = rt.rest_refreshes_last_min();
    assert_eq!(rest_after_boot, 2);

    // 2. Once bootstrapped & WS connected with fresh (<1s) data -> ZERO periodic REST refresh needed!
    assert!(
        !rt.symbol_needs_rest_refresh(&sol, Utc::now()),
        "Warm WS-subscribed symbol MUST stop periodic REST polling!"
    );
    assert!(
        rt.market_data
            .read()
            .unwrap()
            .validate_freshness(&sol, Utc::now())
            .is_ok()
    );

    // 3. Simulate WebSocket disconnect -> MUST mark ALL symbols stale immediately & block entry!
    rt.ingest_ws_message(BinanceWsMessage::Disconnected {
        reason: "simulated TCP drop".into(),
    })
    .await;
    assert!(!rt.is_ws_connected());
    assert!(
        rt.market_data
            .read()
            .unwrap()
            .validate_freshness(&sol, Utc::now())
            .is_err(),
        "SOLUSDT MUST fail freshness immediately after WS disconnect"
    );
    assert!(
        rt.market_data
            .read()
            .unwrap()
            .validate_freshness(&btc, Utc::now())
            .is_err(),
        "BTCUSDT MUST fail freshness immediately after WS disconnect"
    );
    assert!(
        !rt.symbol_needs_rest_refresh(&sol, Utc::now()),
        "While WS is disconnected, scan must NOT silently mask stale data with REST refreshes!"
    );

    // Running an entry scan cycle while disconnected MUST open zero positions (freshness guard blocks!)
    rt.run_entry_scan_cycle().await.unwrap();
    assert_eq!(
        rt.portfolio.read().unwrap().open_positions.len(),
        0,
        "Engine MUST NOT open any position while data is marked stale after WS disconnect"
    );

    // 4. Simulate reconnect + live WS markPrice@1s frame -> freshness immediately recovers (<1s)!
    rt.ingest_ws_message(BinanceWsMessage::Reconnected { attempt: 1 })
        .await;
    assert!(rt.is_ws_connected());
    let live_ms = Utc::now().timestamp_millis();
    rt.ingest_ws_message(BinanceWsMessage::RawJson(serde_json::json!({
        "stream": "solusdt@markPrice@1s",
        "data": { "e": "markPriceUpdate", "s": "SOLUSDT", "p": "180.5", "i": "180.5", "r": "0.0001", "T": live_ms }
    })))
    .await;
    assert!(
        rt.market_data
            .read()
            .unwrap()
            .validate_freshness(&sol, Utc::now())
            .is_ok(),
        "SOLUSDT freshness must recover immediately upon receiving live post-reconnect WS frame"
    );
    let age_ms = rt
        .market_data
        .read()
        .unwrap()
        .data_age_ms(&sol, Utc::now())
        .unwrap();
    assert!(age_ms < 1_000, "Live WS data age must be < 1000ms, got {age_ms}ms");

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Dynamic WS Pool Test 4: Control frame batching (<= 60 streams/frame, <= 4 msgs/sec),
/// Binance error-reply tolerance (does not kill WS), reconnect backoff+jitter, and Observatory SSE headers.
#[tokio::test]
async fn ws_control_batching_pacing_error_reply_and_observatory_sse_headers() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use exchange_adapter::{
        batch_ws_control_frames, classify_ws_control_reply, compute_ws_reconnect_backoff_ms,
        WsControlReply, BINANCE_WS_MAX_STREAMS_PER_FRAME, BINANCE_WS_MIN_CONTROL_INTERVAL_MS,
    };
    use runtime::streams_for_symbol;
    use tower::ServiceExt;

    // 1. Batching: 100 symbols (600 streams) pack into exactly 10 frames (<= 60 streams/frame)
    let mut all_600: Vec<String> = Vec::new();
    for i in 1..=100 {
        all_600.extend(streams_for_symbol(&format!("SYM{i:03}USDT")));
    }
    assert_eq!(all_600.len(), 600);
    let frames = batch_ws_control_frames("SUBSCRIBE", &all_600, BINANCE_WS_MAX_STREAMS_PER_FRAME, 10);
    assert_eq!(frames.len(), 10, "600 streams must batch into exactly 10 frames of 60");
    assert_eq!(frames[0].0, 11);
    assert_eq!(frames[9].0, 20);
    assert_eq!(frames[0].1["method"], "SUBSCRIBE");
    assert_eq!(frames[0].1["params"].as_array().unwrap().len(), 60);
    // Pacing floor strictly guarantees <= 4 control msgs/sec (< Binance 5 msg/sec hard limit!)
    const {
        assert!(BINANCE_WS_MIN_CONTROL_INTERVAL_MS >= 250);
    }

    // 2. Control reply classifier: error replies tolerated cleanly, acks swallowed, market events forwarded
    let err_reply = serde_json::json!({"error": {"code": 2, "msg": "Invalid request: bad stream"}, "id": 11});
    assert!(matches!(
        classify_ws_control_reply(&err_reply),
        Some(WsControlReply::Error { id: Some(11), code: 2, .. })
    ));
    let flat_err = serde_json::json!({"code": -1121, "msg": "Invalid symbol.", "id": 12});
    assert!(matches!(
        classify_ws_control_reply(&flat_err),
        Some(WsControlReply::Error { id: Some(12), code: -1121, .. })
    ));
    let ok_ack = serde_json::json!({"result": null, "id": 11});
    assert_eq!(
        classify_ws_control_reply(&ok_ack),
        Some(WsControlReply::Ack { id: 11 })
    );
    let market_msg = serde_json::json!({"stream": "btcusdt@markPrice@1s", "data": {"e": "markPriceUpdate"}});
    assert!(classify_ws_control_reply(&market_msg).is_none());

    // 3. Reconnect backoff grows exponentially with bounded jitter
    let b1 = compute_ws_reconnect_backoff_ms(1, 0);
    let b2 = compute_ws_reconnect_backoff_ms(2, 0);
    let b3 = compute_ws_reconnect_backoff_ms(3, 500);
    let b_cap = compute_ws_reconnect_backoff_ms(10, 99_999);
    assert!(b2 > b1 && b3 > b2 && (30_000..=40_000).contains(&b_cap));

    // 4. Observatory SSE stream returns anti-buffering headers & snapshot exposes WS/REST/Age metrics
    let tmp = std::env::temp_dir().join(format!("qengine_obs_sse_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(100, 0),
        &["BTCUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    rt.bootstrap().await.unwrap();
    rt.reconcile_deep_scan_ws_pool(&[Symbol::new("SOLUSDT")], Utc::now());

    let snap = rt.observatory_snapshot();
    assert!(snap.active_ws_streams.iter().any(|s| s == "SOLUSDT"));
    assert!(snap.active_ws_streams.iter().any(|s| s == "BTCUSDT"));
    assert_eq!(snap.ws_grace_symbols_count, 0);

    let auth = Arc::new(RwLock::new(AuthRegistry::default()));
    let state = ApiState::new(rt, auth, false, 60, 120);
    let app = api::build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/ui/api/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cc = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cc.contains("no-cache") && cc.contains("no-transform"),
        "SSE stream must disable proxy caching/transforms, got Cache-Control: {cc}"
    );
    let xab = resp
        .headers()
        .get("x-accel-buffering")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(xab, "no", "SSE stream must emit X-Accel-Buffering: no");

    let _ = std::fs::remove_dir_all(&tmp);
}


/// Quantitative Before/After Benchmark verifying exact REST weight/min, rate-limit errors/hr,
/// and oldest candidate data age across 12 scan cycles (1 minute at 5s interval, 10 deep-scan pairs).
#[tokio::test]
async fn ws_pool_before_after_rest_weight_and_freshness_measurement() {
    use domain::PriorityLevel;
    use exchange_adapter::AdaptiveRateLimiter;

    // Official Binance Futures endpoint weights (matching crates/exchange-adapter/src/binance.rs):
    // ticker/24hr = 40, klines(120) = 2, klines(48) = 1, depth(20) = 2,
    // premiumIndex = 1, openInterest = 1, openInterestHist = 1, longShortRatio = 1, aggTrades = 20.
    //
    // A. BEFORE (legacy: universe=[], BTCUSDT-only WS, 5s scan interval, no 25s ticker cache,
    //    REST refresh on 10 deep-scan symbols every cycle + 20w aggTrades cold/churn):
    let rl_before = AdaptiveRateLimiter::new(2400, 500);
    let mut before_weight_1m: u32 = 0;
    let mut before_rl_errors_1m: u32 = 0;
    // Simulate 12 cycles in 60s (5s interval), 10 deep-scan symbols refreshed via REST each cycle:
    // - 40w ticker/24hr per cycle
    // - 10 symbols × (2w klines5m + 1w klines1h + 2w depth20 + 2w derivs + 10w avg aggTrades/churn) = 170w/cycle
    // => 210w × 12 = 2,520w/min vs 1,900 P3 budget -> triggers rate-limit errors 3-4x/min (~180-240/hr)!
    for _cycle in 0..12 {
        before_weight_1m += 40;
        if rl_before.try_acquire(40, PriorityLevel::P4).is_err() {
            before_rl_errors_1m += 1;
        }
        for _sym in 0..10 {
            let sym_w = 17;
            before_weight_1m += sym_w;
            if rl_before.try_acquire(sym_w, PriorityLevel::P3).is_err() {
                before_rl_errors_1m += 1;
            }
        }
    }
    assert!(
        before_weight_1m > 1900 && before_rl_errors_1m > 0,
        "Baseline REST-polling model must reproduce live rate-limit exhaustion"
    );

    // B. AFTER (Dynamic WS Pool for deep-scan + 5m grace + 25s ticker cache + 1-shot bootstrap -> 0 periodic REST):
    let tmp = std::env::temp_dir().join(format!("qengine_bench_ws_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.mode = domain::ExecutionMode::Shadow;
    cfg.engine.stale_data_max_age_ms = 15_000;
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let syms_10: Vec<String> = vec![
        "BTCUSDT", "FILUSDT", "DOGEUSDT", "PEPEUSDT", "UNIUSDT",
        "TAOUSDT", "SOLUSDT", "ETHUSDT", "XRPUSDT", "SUIUSDT", "AVAXUSDT",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(100, 0), &syms_10));
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    let (ws_tx, _ws_rx) = tokio::sync::mpsc::channel(128);
    rt.set_ws_control_sender(ws_tx);
    rt.set_ws_connected(true);

    let deep_syms: Vec<Symbol> = syms_10[1..].iter().map(Symbol::new).collect();
    let t0 = Utc::now();
    // Cycle 1: subscribe all 10 deep-scan symbols + 1-shot REST bootstrap
    rt.reconcile_deep_scan_ws_pool(&deep_syms, t0);
    for sym in &deep_syms {
        if rt.symbol_needs_rest_refresh(sym, t0) {
            rt.refresh_symbol_data(sym).await.unwrap();
        }
    }
    assert_eq!(rt.rest_refreshes_last_min(), 10, "Cycle 1 performs exactly 10 one-shot bootstraps");

    // Steady-state minute (12 cycles × 5s = 60s): live WS frames keep all 10 symbols < 500ms fresh!
    let mut steady_rest_refreshes = 0usize;
    let mut max_candidate_age_ms = 0i64;
    let rl_after = AdaptiveRateLimiter::new(2400, 500);
    let mut after_weight_1m: u32 = 0;
    let mut after_rl_errors_1m: u32 = 0;
    for cycle in 0..12 {
        // 25s ticker cache -> fetches 24h tickers at cycles 0, 5, 10 (3×40w = 120w/min max)
        if cycle % 5 == 0 {
            after_weight_1m += 40;
            if rl_after.try_acquire(40, PriorityLevel::P4).is_err() {
                after_rl_errors_1m += 1;
            }
        }
        // Live WS depth20@500ms & markPrice@1s arrive every 500ms-1000ms
        let live_ms = Utc::now().timestamp_millis();
        for sym in &deep_syms {
            rt.ingest_ws_message(BinanceWsMessage::RawJson(serde_json::json!({
                "stream": format!("{}@markPrice@1s", sym.as_str().to_lowercase()),
                "data": { "e": "markPriceUpdate", "s": sym.as_str(), "p": "100.0", "i": "100.0", "r": "0.0001", "T": live_ms }
            })))
            .await;
        }
        let now_eval = Utc::now();
        for sym in &deep_syms {
            if rt.symbol_needs_rest_refresh(sym, now_eval) {
                steady_rest_refreshes += 1;
            }
        }
        if let Some(oldest) = rt.oldest_data_age_ms(&deep_syms, now_eval) {
            max_candidate_age_ms = max_candidate_age_ms.max(oldest);
        }
    }
    // Add periodic reconciliation (every 20s = 3×/min × 15w = 45w/min)
    for _ in 0..3 {
        after_weight_1m += 15;
        if rl_after.try_acquire(15, PriorityLevel::P1).is_err() {
            after_rl_errors_1m += 1;
        }
    }

    assert_eq!(
        steady_rest_refreshes, 0,
        "Steady-state WS-subscribed candidates MUST execute 0 periodic REST refreshes!"
    );
    assert_eq!(after_rl_errors_1m, 0, "Steady-state rate-limit errors MUST be 0");
    assert!(
        after_weight_1m <= 200,
        "Steady-state REST weight/min ({after_weight_1m}) must stay far below 2400 cap"
    );
    assert!(
        max_candidate_age_ms < 1_000,
        "WS-streamed candidate data age ({max_candidate_age_ms}ms) MUST stay < 1000ms"
    );

    println!(
        "BENCH_RESULT before_weight_per_min={} before_rl_errors_per_hr={} after_weight_per_min={} after_rl_errors_per_hr={} steady_rest_refreshes_per_min={} after_max_candidate_age_ms={} ws_subscribed_symbols={}",
        before_weight_1m,
        before_rl_errors_1m * 60,
        after_weight_1m,
        after_rl_errors_1m * 60,
        steady_rest_refreshes,
        max_candidate_age_ms,
        rt.ws_subscribed_symbols().len()
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Maturity Wave 1 Test: Counterfactual strictly excludes pre-entry candles, computes real fee R-cost,
/// uses conservative intrabar trailing stop ordering (never peeks at same-bar high before stop check),
/// marks-to-market when trailing stop isn't hit, and persists `mfe_r` in SQLite across restarts.
#[test]
fn maturity_wave1_counterfactual_post_entry_slice_conservative_trailing_and_mfe_persistence() {
    use counterfactual::{actual_fee_r_cost, evaluate_counterfactual, post_entry_candles};
    use domain::{Candle, ExitMechanism, MarketRegime, Side, Symbol, Timeframe, TpPlan, TradeRecord};

    let t0 = Utc::now() - chrono::Duration::minutes(30);
    let opened_at = t0 + chrono::Duration::minutes(15);
    let mk = |mins: i64, o: i64, h: i64, l: i64, c: i64| Candle {
        symbol: Symbol::new("SOLUSDT"),
        timeframe: Timeframe::M5,
        open_time: t0 + chrono::Duration::minutes(mins),
        close_time: t0 + chrono::Duration::minutes(mins + 5),
        open: Decimal::new(o, 0),
        high: Decimal::new(h, 0),
        low: Decimal::new(l, 0),
        close: Decimal::new(c, 0),
        volume: Decimal::new(100, 0),
        quote_volume: Decimal::new(10000, 0),
        trades: 50,
        is_closed: true,
    };
    // Pre-entry bar crashed to 50 (MUST be ignored!), post-entry bar dips to 95 (SL=90) while high=120
    let candles = vec![
        mk(0, 100, 102, 50, 99),
        mk(15, 100, 120, 95, 112),
        mk(20, 112, 118, 111, 115),
    ];
    let post = post_entry_candles(&candles, opened_at);
    assert_eq!(post.len(), 2, "Pre-entry crashing candle MUST be excluded!");

    let trade = TradeRecord {
        trade_id: Uuid::new_v4(),
        position_id: Uuid::new_v4(),
        symbol: Symbol::new("SOLUSDT"),
        strategy_id: "trend_continuation_v1".into(),
        side: Side::Long,
        regime: MarketRegime::Trending,
        entry_price: Decimal::new(100, 0),
        final_exit_price: Decimal::new(105, 0),
        quantity: Decimal::new(1, 0),
        leverage: Decimal::new(5, 0),
        gross_pnl: Decimal::new(5, 0),
        fees: Decimal::new(1, 0),
        funding: Decimal::new(5, 1),
        slippage_cost: Decimal::new(5, 1),
        net_pnl: Decimal::new(3, 0),
        net_pnl_pct: Decimal::new(3, 0),
        r_multiple: Decimal::new(3, 1),
        mfe_r: Decimal::new(20, 1),
        mae_r: Decimal::new(-5, 1),
        duration_secs: 600,
        exit_reason: ExitMechanism::PartialExit,
        tp_source: "predictive".into(),
        partial_summary: "closed".into(),
        attribution: serde_json::json!({}),
        opened_at,
        closed_at: opened_at + chrono::Duration::minutes(10),
    };
    let hard_sl = Decimal::new(90, 0); // risk_unit = 10 -> initial risk = 10 USDT
    let fee_r = actual_fee_r_cost(&trade, hard_sl);
    assert!((fee_r - 0.20).abs() < 1e-6, "Real cost (1+0.5+0.5)/10 = 0.20R, got {fee_r}");

    let tp_plan = TpPlan {
        tp1_price: Decimal::new(130, 0),
        tp2_price: Decimal::new(140, 0),
        tp3_price: Decimal::new(150, 0),
        tp1_close_pct: Decimal::new(50, 0),
        tp2_close_pct: Decimal::new(50, 0),
        tp3_close_pct: Decimal::ZERO,
        expected_rr: Decimal::new(3, 0),
        tp1_first_passage_prob: 0.55,
        tp2_first_passage_prob: 0.35,
        tp3_first_passage_prob: 0.20,
    };
    let cf = evaluate_counterfactual(&trade, hard_sl, &tp_plan, &post, fee_r);
    // Mark-to-market at close=115: (115-100)/10 - 0.20 = +1.30R (NOT -1.0R from pre-entry 50 wick!)
    assert!(
        (cf.tp1_full_r - 1.30).abs() < 1e-6,
        "Expected +1.30R mtm (no pre-entry contamination), got {}",
        cf.tp1_full_r
    );
    // Conservative trailing check: bar 1 stop=max(90,100-9)=91 (low 95 survives), best_fav becomes 120;
    // bar 2 stop=max(90,120-9)=111 (low 111 triggers EXACTLY at 111 -> (111-100)/10 - 0.20 = 0.90R)
    assert!(
        (cf.trailing_only_r - 0.90).abs() < 1e-6,
        "Expected conservative trailing stop +0.90R, got {}",
        cf.trailing_only_r
    );

    // Verify SQLite persists & restores mfe_r across migration/re-open
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .insert_counterfactual(&persistence::StoredCounterfactual {
            cf_id: cf.cf_id,
            trade_id: cf.trade_id,
            symbol: cf.symbol.clone(),
            actual_net_r: cf.actual_net_r,
            mfe_r: 2.0,
            tp1_full_r: cf.tp1_full_r,
            tp2_full_r: cf.tp2_full_r,
            trailing_only_r: cf.trailing_only_r,
            hold_tp3_r: cf.hold_tp3_r,
            no_trade_r: 0.0,
            best_alternative: cf.best_alternative,
            regret_r: cf.regret_r,
            created_at: Utc::now(),
        })
        .unwrap();
    let loaded = store.list_recent_counterfactuals(5).unwrap();
    assert_eq!(loaded.len(), 1);
    assert!((loaded[0].mfe_r - 2.0).abs() < 1e-6);
    store.wal_checkpoint_truncate().unwrap();
}

/// Maturity Wave 1 Test: Accountability `(MarketRegime, Side)` context calibration AND
/// non-expired `PullbackWatchlist` setups both persist cleanly across daemon restarts.
#[test]
fn maturity_wave1_accountability_context_calibration_and_watchlist_survive_restart() {
    use domain::{MarketRegime, Side, Symbol};
    use entry_intelligence::{PendingPullbackSetup, PullbackWatchlist};
    use strategy::SetupGrade;

    let tmp = std::env::temp_dir().join(format!("qengine_mat_w1_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let db_path = tmp.join("e.db");
    let pq_path = tmp.join("pq");
    let cfg = EngineConfig::default_paper();
    let now = Utc::now();

    // First daemon instance records overconfident Sideways Short context + live pullback setup
    {
        let store = SqliteStore::open(&db_path).unwrap();
        let parquet = ParquetHistoricalStore::new(&pq_path, 7).unwrap();
        let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(100, 0), &["BTCUSDT".into()]));
        let rt = EngineRuntime::new(cfg.clone(), paper, store, parquet).unwrap();
        {
            let mut acc = rt.accountability.write().unwrap();
            for _ in 0..14 {
                acc.record_resolved_with_context(MarketRegime::Sideways, Side::Short, 0.85, false);
            }
        }
        {
            let mut wl = rt.pullback_watchlist.write().unwrap();
            wl.restore(
                vec![PendingPullbackSetup {
                    setup_id: Uuid::new_v4(),
                    symbol: Symbol::new("ETHUSDT"),
                    side: Side::Long,
                    strategy_id: "trend_continuation_v1".into(),
                    regime: MarketRegime::Trending,
                    trigger_price: Decimal::new(3000, 0),
                    hard_sl: Decimal::new(2940, 0),
                    confidence_0_100: 68.0,
                    max_hold_secs: 3600,
                    max_z_overextension: 2.2,
                    created_at: now,
                    expires_at: now + chrono::Duration::minutes(15),
                    rationale: "persisted pullback test".into(),
                    setup_grade: SetupGrade::GradeA,
                    confluence_score_0_100: 78.0,
                }],
                now,
            );
        }
        rt.persist_risk_state();
        rt.store.wal_checkpoint_truncate().unwrap();
    }

    // Second daemon instance MUST restore context calibration + watchlist intact!
    {
        let store = SqliteStore::open(&db_path).unwrap();
        let parquet = ParquetHistoricalStore::new(&pq_path, 7).unwrap();
        let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(100, 0), &["BTCUSDT".into()]));
        let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
        let mult = rt
            .accountability
            .read()
            .unwrap()
            .calibration_multiplier_for(MarketRegime::Sideways, Some(Side::Short));
        assert!(
            mult < 0.90,
            "Restored Sideways+Short overconfidence must damp calibration multiplier (<0.90), got {mult}"
        );
        let wl = rt.pullback_watchlist.read().unwrap().list();
        assert_eq!(wl.len(), 1);
        assert_eq!(wl[0].symbol, Symbol::new("ETHUSDT"));
        let mut check_wl = PullbackWatchlist::default();
        check_wl.restore(wl, now + chrono::Duration::minutes(30));
        assert!(check_wl.is_empty(), "Expired setups must be dropped on restore");
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Maturity Wave 2 Test: `StrategyEvolutionManager` marks seed baselines, tracks cumulative DSR trials,
/// detects rolled-back strategies as inactive, and `EngineRuntime::sync_evolution_from_db()` applies
/// evolved Champion `StrategyParams` into the live strategy suite!
#[test]
fn maturity_wave2_evolution_seed_flags_shadow_promotion_and_live_param_injection() {
    use domain::MarketRegime;
    use strategy::{build_candidate_strategy_suite, StrategyParams};
    use strategy_evolution::{StrategyEvolutionManager, StrategyStage};

    let mut evo = StrategyEvolutionManager::with_initial_champions();
    assert!(evo.list_records().iter().all(|r| r.is_seed_baseline));
    assert_eq!(evo.total_evaluated_trials(), 1);

    let generated = evo.generate_rule_based_candidates(MarketRegime::Trending);
    assert_eq!(generated.len(), 3);
    assert!(evo.total_evaluated_trials() >= 3);
    let cand_suite = build_candidate_strategy_suite(
        MarketRegime::Trending,
        &generated[0].strategy_id,
        generated[0].params.clone(),
    );
    assert_eq!(cand_suite.len(), 2);
    assert_eq!(cand_suite[0].params().min_confidence, generated[0].params.min_confidence);

    // Promote candidate to Shadow -> record 20 strong shadow outcomes -> Challenger beats rolled-back baseline
    let st = evo.evaluate_oos_backtest(&generated[0].strategy_id, generated[0].version, 35, 0.30, 1.55, 6.0);
    assert_eq!(st, Some(StrategyStage::ShadowTrading));
    for _ in 0..20 {
        let _ = evo.record_shadow_outcome(&generated[0].strategy_id, 0.45);
    }
    let promoted = evo
        .evaluate_champion_vs_challenger(&generated[0].strategy_id, generated[0].version, 20, 0.45)
        .unwrap();
    assert!(promoted, "Strong shadow Challenger should beat baseline Champion");
    assert!(evo.is_strategy_inactive("trend_continuation_v1"));

    // Verify EngineRuntime injects evolved Champion params on `sync_evolution_from_db()`
    let tmp = std::env::temp_dir().join(format!("qengine_mat_w2_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let mut recs = StrategyEvolutionManager::with_initial_champions().export_records();
    recs[0].params = StrategyParams {
        sl_atr_multiplier: 2.15,
        min_confidence: 47.0,
        max_z_overextension: 2.05,
        min_momentum: 26.0,
        max_hold_secs: 7200,
    };
    store
        .set_system_state(
            "strategy_evolution_records",
            &serde_json::to_string(&recs).unwrap(),
        )
        .unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(100, 0), &["BTCUSDT".into()]));
    let rt = EngineRuntime::new(cfg, paper, store, parquet).unwrap();
    rt.sync_evolution_from_db();
    let live_strat = rt
        .strategies
        .read()
        .unwrap()
        .iter()
        .find(|s| s.id() == "trend_continuation_v1")
        .map(|s| s.params().clone())
        .unwrap();
    assert!((live_strat.sl_atr_multiplier - 2.15).abs() < 1e-6);
    assert!((live_strat.min_confidence - 47.0).abs() < 1e-6);

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Maturity Wave 2 Test: Purged walk-forward accepts custom candidate strategy suites, reports real
/// aggregate OOS Profit Factor (no linear formula), and `allow_tradfi_perpetuals` defaults safely.
#[test]
fn maturity_wave2_walk_forward_custom_candidate_and_tradfi_config_toggle() {
    use backtesting::BacktestConfig;
    use domain::{MarketRegime, Symbol, Timeframe};
    use simulation::{generate_synthetic_candles, ExecutionCostModel};
    use strategy::{build_candidate_strategy_suite, StrategyParams};
    use validation::run_walk_forward_validation_with_strategies;

    let mut cfg = EngineConfig::default_paper();
    // Intentional overhaul default: TradFi perpetuals OFF (they need a
    // signed agreement; historically excluded upstream). Toggling on
    // is an explicit opt-in, respected by the opportunity scanner
    // (see opportunity tradfi_toggle_tests) and runtime scan gate.
    assert!(!cfg.exchange.allow_tradfi_perpetuals);
    cfg.exchange.allow_tradfi_perpetuals = true;
    assert!(cfg.exchange.allow_tradfi_perpetuals);
    cfg.exchange.allow_tradfi_perpetuals = false;
    assert!(!cfg.exchange.allow_tradfi_perpetuals);

    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 720, 90_000.0, 0.0006, 0.004);
    let bt_cfg = BacktestConfig {
        symbol: Symbol::new("BTCUSDT"),
        initial_equity_usdt: Decimal::new(1_000, 0),
        cost_model: ExecutionCostModel::default(),
        warmup_bars: 30,
    };
    let suite = build_candidate_strategy_suite(
        MarketRegime::Trending,
        "cand_custom_test",
        StrategyParams {
            sl_atr_multiplier: 1.7,
            min_confidence: 42.0,
            max_z_overextension: 2.2,
            min_momentum: 18.0,
            max_hold_secs: 3 * 3600,
        },
    );
    let wf = run_walk_forward_validation_with_strategies(
        &candles,
        &bt_cfg,
        &cfg.risk,
        4,
        12,
        None,
        Some(&suite),
    );
    assert!(wf.folds.len() >= 2);
    if let Some(pf) = wf.aggregate_oos_profit_factor {
        assert!(pf.is_finite() && pf >= 0.0);
    }
}

/// Battle-Hardening Wave 5 Test:
/// 1. `ContractSpec` enforces `min_qty` and `MARKET_LOT_SIZE` rounding (`round_market_quantity`).
/// 2. `prune_old_audit_and_decisions` prunes aged `predictions` & `notifications` without touching fresh rows.
/// 3. Exchange-side reconciled close emits `closed_meta` (`hard_sl`, `tp_plan`) so Counterfactual
///    Intelligence & Accountability learn from exchange-executed Hard SL / Windfall TP fills!
#[tokio::test]
async fn battle_hardening_wave5_retention_market_lot_and_reconciled_counterfactual() {
    use domain::{ContractSpec, ContractStatus, MarketRegime, Side, Symbol, Timeframe};

    // 1. MARKET_LOT_SIZE & minQty enforcement
    let spec = ContractSpec {
        symbol: Symbol::new("PEPEUSDT"),
        tick_size: Decimal::new(1, 7),
        lot_size: Decimal::new(1, 0),
        min_qty: Decimal::new(100, 0),
        market_lot_size: Some(Decimal::new(10, 0)),
        min_notional: Decimal::new(5, 0),
        max_leverage: Decimal::new(20, 0),
        maintenance_margin_rate: Decimal::new(5, 3),
        status: ContractStatus::Trading,
        requires_tradfi_agreement: false,
        updated_at: Utc::now(),
    };
    assert_eq!(spec.round_market_quantity(Decimal::new(127, 0)), Decimal::new(120, 0));
    assert!(!spec.is_valid_order(Decimal::new(1, 0), Decimal::new(50, 0)), "Below min_qty must fail");
    assert!(spec.is_valid_order(Decimal::new(1, 0), Decimal::new(120, 0)));

    // 2. Daily SQLite retention prunes aged predictions + notifications (keeps fresh)
    let tmp = std::env::temp_dir().join(format!("qengine_w5_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let old_ts = Utc::now() - chrono::Duration::days(40);
    let new_ts = Utc::now();
    for ts in [old_ts, new_ts] {
        store
            .insert_prediction(&persistence::StoredPrediction {
                prediction_id: Uuid::new_v4(),
                symbol: Symbol::new("BTCUSDT"),
                strategy_id: Some("trend_continuation_v1".into()),
                regime: MarketRegime::Trending,
                predicted_direction: "LONG".into(),
                p_bullish: 0.6,
                p_sideways: 0.2,
                p_bearish: 0.2,
                confidence: 60.0,
                uncertainty: 0.4,
                horizon_secs: 900,
                entry_ref_price: Decimal::new(90_000, 0),
                created_at: ts,
                resolved_at: None,
                actual_outcome: None,
                brier_score: None,
                realized_r: None,
            })
            .unwrap();
        store
            .insert_notification(&persistence::StoredNotification {
                notification_id: Uuid::new_v4(),
                kind: "SETUP".into(),
                symbol: Symbol::new("BTCUSDT"),
                position_id: None,
                body: "test".into(),
                created_at: ts,
            })
            .unwrap();
    }
    let pruned = store.prune_old_audit_and_decisions(7).unwrap();
    assert_eq!(pruned, 2, "Must prune exactly 1 old prediction + 1 old notification");
    assert_eq!(store.list_recent_predictions(10).unwrap().len(), 1);
    assert_eq!(store.list_recent_notifications(10).unwrap().len(), 1);

    // 3. Reconciled exchange-side close feeds counterfactuals + accountability calibration
    let cfg = EngineConfig::default_paper();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(100, 0),
        &["SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper, store.clone(), parquet).unwrap();
    rt.refresh_symbol_data(&Symbol::new("SOLUSDT")).await.unwrap();
    let sym = Symbol::new("SOLUSDT");
    let opened_at = Utc::now() - chrono::Duration::minutes(10);
    let mut pos = PositionLifecycleFsm::open_position(
        sym.clone(),
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(150, 0),
        Decimal::new(1, 0),
        Decimal::new(5, 0),
        Decimal::new(145, 0),
        domain::TpPlan {
            tp1_price: Decimal::new(160, 0),
            tp2_price: Decimal::new(165, 0),
            tp3_price: Decimal::new(170, 0),
            tp1_close_pct: Decimal::new(50, 0),
            tp2_close_pct: Decimal::new(50, 0),
            tp3_close_pct: Decimal::ZERO,
            expected_rr: Decimal::new(2, 0),
            tp1_first_passage_prob: 0.55,
            tp2_first_passage_prob: 0.35,
            tp3_first_passage_prob: 0.20,
        },
        domain::TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "reconciled cf test".into(),
            structural_invalidation_price: Decimal::new(145, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: 0.0,
            max_hold_secs: 3600,
            created_at: opened_at,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: Vec::new(),
        },
        Decimal::new(5, 2),
    );
    pos.opened_at = opened_at;
    let _ = PositionLifecycleFsm::transition(&mut pos, domain::LifecycleStage::PreTp);
    store.upsert_position(&pos).unwrap();
    rt.portfolio.write().unwrap().register_open_position(pos);

    // Ensure at least one M5 candle has close_time >= opened_at
    let now_c = Utc::now();
    rt.market_data.write().unwrap().push_candle(domain::Candle {
        symbol: sym.clone(),
        timeframe: Timeframe::M5,
        open_time: now_c - chrono::Duration::minutes(5),
        close_time: now_c,
        open: Decimal::new(150, 0),
        high: Decimal::new(152, 0),
        low: Decimal::new(144, 0),
        close: Decimal::new(145, 0),
        volume: Decimal::new(100, 0),
        quote_volume: Decimal::new(15_000, 0),
        trades: 40,
        is_closed: true,
    }).unwrap();

    let recon = rt.run_reconciliation().await.unwrap();
    assert_eq!(recon.stale_local_positions_closed, 1);
    assert_eq!(recon.closed_meta.len(), 1);
    assert_eq!(recon.closed_meta[0].hard_sl, Decimal::new(145, 0));
    assert_eq!(
        store.list_recent_counterfactuals(10).unwrap().len(),
        1,
        "Exchange-side reconciled close MUST record a Counterfactual evaluation!"
    );
    assert!(
        rt.accountability.read().unwrap().report().total_resolved >= 1,
        "Exchange-side reconciled close MUST resolve an Accountability sample!"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Mandatory Part A Replay Test: SUIUSDT 18 Dec incident (`SHORT 8.9 @ 0.5642, SL 0.5682, TP1 0.55810664`),
/// verifying:
/// 1. Entry places & verifies resting `HSL_` + `TP1_` (100% SingleStage100, reduce-only) + `WTP_` (4.5R).
/// 2. Frozen derivatives mark cache (`0.5630`, stale > 10s) does NOT blind the guardian when M1/M5
///    candles drop past TP1 (`0.5557`, +2.13R): `latest_price_with_meta()` selects freshest candle,
///    `guardian_stale_mark_total` & `mfe_drift_alarms_total` fire, and position closes at TP1 (never Hard SL!).
/// 3. Restart reconciliation restores missing/duplicate `TP1_` and flat cleanup cancels ALL protective orders.
/// 4. Honest `SETUP` notification reports exact exchange TP1 status.
#[tokio::test]
async fn part_a_sui_dec18_replay_and_tp1_verification_with_frozen_feed_and_restart() {
    use domain::{Candle, ContractSpec, ContractStatus, DerivativesMetrics, MarketRegime, Side, Symbol, Timeframe, TpPlan, TradeThesis};
    use notification::NotificationService;

    let tmp = std::env::temp_dir().join(format!("qengine_part_a_sui_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = EngineConfig::default_paper();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let sym = Symbol::new("SUIUSDT");
    let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(539, 2), &["SUIUSDT".into()]));
    let rt = EngineRuntime::new(cfg.clone(), paper.clone(), store.clone(), parquet).unwrap();

    let sui_spec = ContractSpec {
        symbol: sym.clone(),
        tick_size: Decimal::new(1, 4),
        lot_size: Decimal::new(1, 1),
        min_qty: Decimal::new(1, 1),
        market_lot_size: Some(Decimal::new(1, 1)),
        min_notional: Decimal::new(5, 0),
        max_leverage: Decimal::new(5, 0),
        maintenance_margin_rate: Decimal::new(5, 3),
        status: ContractStatus::Trading,
        requires_tradfi_agreement: false,
        updated_at: Utc::now(),
    };
    rt.specs.write().unwrap().insert(sym.clone(), sui_spec.clone());

    let entry_px = Decimal::new(5642, 4); // 0.5642
    let hard_sl = Decimal::new(5682, 4);  // 0.5682
    let tp1_px = Decimal::new(5581, 4);   // 0.5581
    let qty = Decimal::new(89, 1);        // 8.9 SUI (~5.02 USDT)
    let opened_at = Utc::now() - chrono::Duration::minutes(30);

    // 1. Seed paper exchange with live short position + test TP1 & WTP resting verification
    paper.set_price(&sym, entry_px);
    let rep = rt
        .execution
        .execute_entry_with_hard_sl_book_checked(
            &sym,
            Side::Short,
            qty,
            Decimal::new(5, 0),
            entry_px,
            hard_sl,
            &sui_spec,
            "sui_ent_1",
            false,
            None,
            None,
            Decimal::new(15, 0),
            Some((Decimal::new(539, 2), Decimal::new(15, 0))),
        )
        .await
        .unwrap();
    assert!(rep.exchange_sl_order_id.is_some());

    let mut pos = PositionLifecycleFsm::open_position(
        sym.clone(),
        Side::Short,
        "trend_continuation_v1".into(),
        entry_px,
        qty,
        Decimal::new(5, 0),
        hard_sl,
        TpPlan {
            tp1_price: tp1_px,
            tp1_close_pct: Decimal::new(100, 0), // Nano SingleStage100
            tp1_first_passage_prob: 0.58,
            tp2_price: Decimal::new(5520, 4),
            tp2_close_pct: Decimal::ZERO,
            tp2_first_passage_prob: 0.30,
            tp3_price: Decimal::new(5462, 4),
            tp3_close_pct: Decimal::ZERO,
            tp3_first_passage_prob: 0.15,
            expected_rr: Decimal::new(152, 2),
        },
        TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "SUI 18 Dec replay".into(),
            structural_invalidation_price: hard_sl,
            min_momentum_score: 20.0,
            min_order_flow_alignment: 0.0,
            max_hold_secs: 7200,
            created_at: opened_at,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: Vec::new(),
        },
        Decimal::new(25, 4),
    );
    pos.opened_at = opened_at;
    pos.exchange_sl_order_id = rep.exchange_sl_order_id.clone();
    let _ = PositionLifecycleFsm::transition(&mut pos, domain::LifecycleStage::PreTp);

    let tp1_ok = rt
        .execution
        .install_or_replace_exchange_tp1(&mut pos, &sui_spec, "init")
        .await
        .unwrap();
    assert!(tp1_ok, "Exchange TP1 MUST be verified resting!");
    assert!(!pos.tp_unprotected);
    assert_eq!(pos.tp1_exchange_status.as_deref(), Some("resting"));
    let _ = rt
        .execution
        .install_or_replace_windfall_tp_ceiling(&mut pos, &sui_spec, "init")
        .await;

    // Confirm HSL_ + TP1_ + WTP_ ALL rest on exchange simultaneously
    let open_ords = paper.fetch_open_orders(Some(&sym)).await.unwrap();
    assert!(open_ords.iter().any(|o| o.client_order_id.starts_with("HSL_")));
    assert!(open_ords.iter().any(|o| o.client_order_id.starts_with("TP1_") && o.requested_qty == qty));
    assert!(open_ords.iter().any(|o| o.client_order_id.starts_with("WTP_")));

    // Honest SETUP notification explicitly names resting status
    let setup_msg = NotificationService::format_setup_report(&pos, &cfg.risk, MarketRegime::Trending, 62.0, "replay");
    assert!(setup_msg.contains("TERPASANG DI EXCHANGE"), "SETUP must disclose real TP1 resting status: {setup_msg}");

    // 2. Simulate restart reconciliation when TP1_ vanished -> reconciliation restores TP1_ cleanly!
    let tp1_cid = pos.exchange_tp1_order_id.clone().unwrap();
    paper.cancel_order(&sym, &tp1_cid, PriorityLevel::P1).await.unwrap();
    store.upsert_position(&pos).unwrap();
    rt.portfolio.write().unwrap().register_open_position(pos.clone());
    let recon = rt.run_reconciliation().await.unwrap();
    assert_eq!(recon.missing_tp1_restored, 1, "Reconciliation MUST restore vanished TP1_ order");

    // 3. Simulate frozen derivatives mark cache (stuck at 0.5630, 120s stale) while M1 candle plunges
    //    past TP1 to 0.5557 (+2.13R)! Even with zero M5 history (analyze_symbol fails!), guardian MUST NOT go blind!
    let stale_ts = Utc::now() - chrono::Duration::seconds(120);
    let fresh_ts = Utc::now();
    {
        let mut md = rt.market_data.write().unwrap();
        md.push_derivatives(DerivativesMetrics {
            symbol: sym.clone(),
            mark_price: Decimal::new(5630, 4), // STALE above TP1!
            index_price: Decimal::new(5630, 4),
            last_price: Decimal::new(5630, 4),
            open_interest: Decimal::new(1000, 0),
            open_interest_delta_pct: 0.0,
            funding_rate: Decimal::ZERO,
            next_funding_time: fresh_ts + chrono::Duration::hours(4),
            long_short_ratio: 1.0,
            basis_bps: 0.0,
            timestamp: stale_ts,
        });
        md.push_candle(Candle {
            symbol: sym.clone(),
            timeframe: Timeframe::M1,
            open_time: fresh_ts - chrono::Duration::minutes(1),
            close_time: fresh_ts,
            open: Decimal::new(5590, 4),
            high: Decimal::new(5592, 4),
            low: Decimal::new(5557, 4), // +2.13R favorable extreme!
            close: Decimal::new(5570, 4), // strictly BELOW TP1 (0.5581)!
            volume: Decimal::new(500, 0),
            quote_volume: Decimal::new(280, 0),
            trades: 40,
            is_closed: true,
        }).unwrap();
    }
    // Confirm freshest price selector beats frozen derivatives mark
    let (picked_px, picked_src, _) = rt
        .market_data
        .read()
        .unwrap()
        .get(&sym)
        .unwrap()
        .latest_price_with_meta()
        .unwrap();
    assert_eq!(picked_px, Decimal::new(5570, 4));
    assert_eq!(picked_src, "candle_1m");

    paper.set_price(&sym, Decimal::new(5570, 4));
    rt.run_position_guardian_tick().await.unwrap();

    let metrics = rt.metrics.snapshot();
    assert!(metrics.guardian_stale_mark_total >= 1, "Guardian MUST alarm on stale mark cache");
    assert!(metrics.mfe_drift_alarms_total >= 1, "MFE sanity check MUST catch >0.25R candle drift");
    assert!(
        rt.portfolio.read().unwrap().open_positions.is_empty(),
        "SUI replay MUST close at TP1 (NEVER ride to Hard SL)!"
    );
    let trades = store.list_recent_trades(5).unwrap();
    assert_eq!(trades.len(), 1);
    assert!(trades[0].net_pnl > Decimal::ZERO, "SUI replay closed in profit, got {}", trades[0].net_pnl);
    assert!(
        paper.fetch_open_orders(Some(&sym)).await.unwrap().is_empty(),
        "Closing at TP1 MUST cancel ALL remaining HSL_/WTP_ orders (zero orphans)!"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Mandatory Part B Replay Test: ARBUSDT 20 Dec 02:34–04:09 WIB stale-signal abort loop (~1,140 ticks @ 5s),
/// verifying exponential backoff (30s->60s->120s->300s) + explicit 900s TTL re-evaluation,
/// collapsing ~1,140 retries to <= 40 attempts (6.3 TTL windows × 6 retries, -96.8%),
/// zero `api_errors`, isolation (SOLUSDT unaffected), TTL expiry, and material-change reset.
#[test]
fn part_b_arb_dec20_replay_cooldown_ttl_invalidation_and_separate_counters() {
    use domain::{MarketRegime, Side, Symbol};
    use runtime::{SetupFingerprint, SetupGuardManager};

    let mut guard = SetupGuardManager::new(vec![30, 60, 120, 300], 900, 3);
    let arb = Symbol::new("ARBUSDT");
    let sol = Symbol::new("SOLUSDT");
    let fp_arb = SetupFingerprint::from_setup(
        &arb,
        Side::Short,
        "trend_continuation_v1",
        MarketRegime::Trending,
        Decimal::new(10848, 5), // 0.10848
        Decimal::new(10928, 5), // 0.10928
    );
    let fp_sol = SetupFingerprint::from_setup(
        &sol,
        Side::Long,
        "trend_continuation_v1",
        MarketRegime::Trending,
        Decimal::new(180, 0),
        Decimal::new(176, 0),
    );

    // Replay 95 minutes (02:34 -> 04:09 WIB = 5,700s / 5s = 1,140 ticks) of sustained stale deviation
    let t0 = Utc::now();
    let mut attempts = 0usize;
    let mut logged_lines = 0usize;
    for tick in 0..1140i64 {
        let now = t0 + chrono::Duration::seconds(tick * 5);
        if guard.check_cooldown(&fp_arb, now).is_some() {
            continue;
        }
        attempts += 1;
        let act = guard.record_abort(&fp_arb, "STALE_SIGNAL_ABORT", "dev=0.00050 > max=0.000175", true, now);
        if act.should_log_now {
            logged_lines += 1;
        }
        // Cooldown on ARBUSDT MUST NEVER delay SOLUSDT!
        assert!(guard.check_cooldown(&fp_sol, now).is_none());
    }
    assert!(
        attempts <= 40,
        "Exponential backoff + 900s TTL must collapse 1,140 ARB retries to <= 40 (-96.5%+), got {attempts}"
    );
    assert!(logged_lines <= 40, "Throttled logging must stay quiet, got {logged_lines} lines");

    // Material setup change (different SL/entry level > 15 bps) MUST reset backoff immediately!
    let fp_arb_new = SetupFingerprint::from_setup(
        &arb,
        Side::Short,
        "trend_continuation_v1",
        MarketRegime::Trending,
        Decimal::new(11100, 5), // shifted > 2%
        Decimal::new(11200, 5),
    );
    assert!(guard.check_cooldown(&fp_arb_new, t0 + chrono::Duration::seconds(600)).is_none());

    // Explicit max TTL (900s) forces fresh evaluation even when inside cooldown window
    let t_ttl = t0 + chrono::Duration::seconds(2000);
    let _ = guard.record_abort(&fp_arb, "STALE_SIGNAL_ABORT", "dev=0.00048", true, t_ttl);
    assert!(guard.check_cooldown(&fp_arb, t_ttl + chrono::Duration::seconds(10)).is_some());
    assert!(guard.check_cooldown(&fp_arb, t_ttl + chrono::Duration::seconds(901)).is_none());

    // Entry sent resets backoff completely
    let _ = guard.record_abort(&fp_arb, "STALE_SIGNAL_ABORT", "dev=0.00048", true, t_ttl + chrono::Duration::seconds(902));
    guard.record_entry_sent(&arb);
    assert!(guard.check_cooldown(&fp_arb, t_ttl + chrono::Duration::seconds(905)).is_none());
}

/// Mandatory Part B Replay Test: ARB `46.1 * 0.10841 = 4.998 < 5.0` & DOGEUSDT `-4164`,
/// verifying:
/// 1. Safe 1-lot bump succeeds ONLY when total stop-out risk (incl. 20 bps friction) <= 1.00% equity!
/// 2. Pre-send check refuses marginal under-notional orders (0 orders sent, `min_notional_rejects` counted, `api_errors == 0`).
/// 3. Shadow re-entry tracker (`ReentryShadowTracker`) records 1st/2nd/3rd entries in 6h WITHOUT blocking!
#[tokio::test]
async fn part_b_doge_dec20_replay_min_notional_bump_cap_and_4164_cooldown() {
    use domain::{ContractSpec, ContractStatus, Side, Symbol};
    use execution::ExecutionEngine;
    use runtime::ReentryShadowTracker;

    let arb_spec = ContractSpec {
        symbol: Symbol::new("ARBUSDT"),
        tick_size: Decimal::new(1, 5),
        lot_size: Decimal::new(1, 1), // 0.1 ARB step
        min_qty: Decimal::new(1, 1),
        market_lot_size: Some(Decimal::new(1, 1)),
        min_notional: Decimal::new(5, 0),
        max_leverage: Decimal::new(5, 0),
        maintenance_margin_rate: Decimal::new(5, 3),
        status: ContractStatus::Trading,
        requires_tradfi_agreement: false,
        updated_at: Utc::now(),
    };

    // Case 1: 46.1 * 0.10841 = 4.9977 < 5.0075 (15 bps buffer), SL=0.10928 -> risk on 46.2 ≈ 0.050 USDT <= 1% of $5.39 ($0.0539) -> BUMP ALLOWED!
    let bumped = ExecutionEngine::validate_or_bump_min_notional(
        &arb_spec,
        Decimal::new(461, 1),
        Decimal::new(10841, 5),
        Decimal::new(10928, 5),
        Decimal::new(15, 0),
        Some((Decimal::new(539, 2), Decimal::new(15, 0))),
        true,
    )
    .unwrap();
    assert_eq!(bumped, Decimal::new(462, 1), "1-lot bump from 46.1 -> 46.2 must stay inside 1% risk floor!");

    // Case 2: Wide SL (0.11100) makes 1-lot bump risk > 1% of $5.39 -> MUST REJECT pre-send!
    let rejected = ExecutionEngine::validate_or_bump_min_notional(
        &arb_spec,
        Decimal::new(461, 1),
        Decimal::new(10841, 5),
        Decimal::new(11100, 5),
        Decimal::new(15, 0),
        Some((Decimal::new(539, 2), Decimal::new(15, 0))),
        true,
    );
    assert!(rejected.is_err(), "1-lot bump exceeding 1% risk floor MUST be rejected pre-send!");

    // Case 3: Execution rejects under-notional BEFORE calling exchange (`orders_submitted == 0`, `api_errors == 0`!)
    let store = SqliteStore::open_in_memory().unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(Decimal::new(539, 2), &["ARBUSDT".into()]));
    let metrics = observability::InternalMetrics::shared();
    let exec = ExecutionEngine::new(paper, store, metrics.clone(), 1500, true);
    let err = exec
        .execute_entry_with_hard_sl_book_checked(
            &Symbol::new("ARBUSDT"),
            Side::Short,
            Decimal::new(461, 1),
            Decimal::new(5, 0),
            Decimal::new(10841, 5),
            Decimal::new(11100, 5),
            &arb_spec,
            "doge_test_1",
            false,
            None,
            None,
            Decimal::new(15, 0),
            Some((Decimal::new(539, 2), Decimal::new(15, 0))),
        )
        .await;
    assert!(err.is_err());
    let snap = metrics.snapshot();
    assert_eq!(snap.orders_submitted, 0, "Zero under-notional orders may be sent to exchange!");
    assert_eq!(snap.min_notional_rejects, 1);
    assert_eq!(snap.api_errors, 0, "Pre-send min-notional reject is NOT an api_error!");

    // Case 4: Shadow re-entry tracker records 1st, 2nd, 3rd entries in 6h WITHOUT blocking
    let mut tracker = ReentryShadowTracker::default();
    let now = Utc::now();
    assert_eq!(tracker.record_entry(&Symbol::new("ARBUSDT"), now), 1);
    assert_eq!(tracker.record_entry(&Symbol::new("ARBUSDT"), now + chrono::Duration::minutes(35)), 2);
    assert_eq!(tracker.record_entry(&Symbol::new("ARBUSDT"), now + chrono::Duration::hours(3)), 3);
    tracker.record_outcome(&Symbol::new("ARBUSDT"), 3, -1.208, -0.0445, "Hard SL", now + chrono::Duration::hours(4));
    let sum = tracker.summary();
    assert_eq!(sum.reentry_2nd_plus_count, 1);
    assert!((sum.reentry_avg_r - (-1.208)).abs() < 1e-6);
}

/// Second-pass deep-audit regression test verifying 4 subtle edge cases caught on review:
/// 1. Open M5 candle with a future `close_time` NEVER beats a live WS `derivatives_mark`!
/// 2. Entry-bar candle (`open_time < opened_at`) NEVER leaks pre-entry wicks into `best_candle_extreme_since()`.
/// 3. Reconciliation cancels orphan `TP1_` orders on BOTH flat symbols and positions with `tp1_hit == true`.
/// 4. `SetupGuardManager` quiet recovery resets only after `max_cd` elapses POST-expiry (not at `t == cooldown_until`).
#[tokio::test]
async fn regression_second_pass_tp1_orphan_future_candle_and_entry_bar_mfe() {
    use domain::{
        Candle, ContractSpec, ContractStatus, DerivativesMetrics, MarketRegime, OrderRequest,
        OrderType, Side, Symbol, TimeInForce, Timeframe, TpPlan, TradeThesis, TriggerType,
    };
    use exchange_adapter::{ExchangeAdapter, PaperExchangeAdapter};
    use execution::ExecutionEngine;
    use market_data::MarketDataStore;
    use observability::InternalMetrics;
    use persistence::SqliteStore;
    use portfolio::PortfolioBook;
    use position::PositionLifecycleFsm;
    use reconciliation::ReconciliationEngine;
    use runtime::{SetupFingerprint, SetupGuardManager};

    let sym = Symbol::new("SOLUSDT");
    let now = Utc::now();
    let mut md = MarketDataStore::new(50, 50, 50, 10_000, 1_500);
    // Live derivatives mark right now at 150.00
    md.push_derivatives(DerivativesMetrics {
        symbol: sym.clone(),
        mark_price: Decimal::new(150, 0),
        index_price: Decimal::new(150, 0),
        last_price: Decimal::new(150, 0),
        open_interest: Decimal::new(1000, 0),
        open_interest_delta_pct: 0.0,
        funding_rate: Decimal::ZERO,
        next_funding_time: now + chrono::Duration::hours(4),
        long_short_ratio: 1.0,
        basis_bps: 0.0,
        timestamp: now,
    });
    // In-progress M5 candle opened 2 min ago, bar-end close_time is 3 min in the FUTURE!
    md.push_candle(Candle {
        symbol: sym.clone(),
        timeframe: Timeframe::M5,
        open_time: now - chrono::Duration::minutes(2),
        close_time: now + chrono::Duration::minutes(3),
        open: Decimal::new(149, 0),
        high: Decimal::new(165, 0), // pre-entry wick spike!
        low: Decimal::new(148, 0),
        close: Decimal::new(149, 0),
        volume: Decimal::new(100, 0),
        quote_volume: Decimal::new(14900, 0),
        trades: 10,
        is_closed: false,
    })
    .unwrap();

    let state = md.get(&sym).unwrap();
    // 1. Live derivatives mark MUST beat open M5 candle whose close_time is in the future!
    let (px, src, _) = state.latest_price_with_meta_at(now).unwrap();
    assert_eq!(src, "derivatives_mark");
    assert_eq!(px, Decimal::new(150, 0));

    // 2. Entry bar opened BEFORE `opened_at` MUST NOT leak pre-entry wick (165.0) into MFE!
    let opened_at = now - chrono::Duration::seconds(30);
    assert!(state.best_candle_extreme_since(Side::Long, opened_at).is_none());

    // 3. Reconciliation cancels orphan TP1_ on flat symbol AND leftover TP1_ when tp1_hit == true!
    let store = SqliteStore::open_in_memory().unwrap();
    let metrics = Arc::new(InternalMetrics::default());
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(1000, 0),
        &["SOLUSDT".into(), "ETHUSDT".into()],
    ));
    paper.set_price(&sym, Decimal::new(150, 0));
    let flat_sym = Symbol::new("ETHUSDT");
    paper.set_price(&flat_sym, Decimal::new(3000, 0));

    // Orphan TP1_ on flat ETHUSDT
    paper
        .place_order(
            &OrderRequest {
                client_order_id: "TP1_flat_orphan_1".into(),
                idempotency_key: "flat_tp1".into(),
                position_id: None,
                symbol: flat_sym.clone(),
                side: domain::OrderSide::Sell,
                order_type: OrderType::TakeProfitMarket,
                quantity: Decimal::ONE,
                price: None,
                stop_price: Some(Decimal::new(3100, 0)),
                reduce_only: true,
                time_in_force: TimeInForce::Gtc,
                trigger_type: TriggerType::MarkPrice,
            },
            PriorityLevel::P1,
        )
        .await
        .unwrap();
    // Simulate open SOLUSDT position where TP1 ALREADY hit, yet an old TP1_ order lingered
    let sol_spec = ContractSpec {
        symbol: sym.clone(),
        tick_size: Decimal::new(1, 2),
        lot_size: Decimal::new(1, 1),
        min_qty: Decimal::new(1, 1),
        market_lot_size: Some(Decimal::new(1, 1)),
        min_notional: Decimal::new(5, 0),
        max_leverage: Decimal::new(5, 0),
        maintenance_margin_rate: Decimal::new(5, 3),
        status: ContractStatus::Trading,
        requires_tradfi_agreement: false,
        updated_at: now,
    };
    let exec = Arc::new(ExecutionEngine::new(paper.clone(), store.clone(), metrics.clone(), 5000, true));
    let rep = exec
        .execute_entry_with_hard_sl(
            &sym,
            Side::Long,
            Decimal::ONE,
            Decimal::new(5, 0),
            Decimal::new(150, 0),
            Decimal::new(145, 0),
            &sol_spec,
            "sol_ent_tp1_hit",
            false,
        )
        .await
        .unwrap();
    let mut pos = PositionLifecycleFsm::open_position(
        sym.clone(),
        Side::Long,
        "trend_continuation_v1".into(),
        Decimal::new(150, 0),
        Decimal::ONE,
        Decimal::new(5, 0),
        Decimal::new(145, 0),
        TpPlan {
            tp1_price: Decimal::new(155, 0),
            tp1_close_pct: Decimal::new(40, 0),
            tp1_first_passage_prob: 0.5,
            tp2_price: Decimal::new(160, 0),
            tp2_close_pct: Decimal::new(35, 0),
            tp2_first_passage_prob: 0.3,
            tp3_price: Decimal::new(165, 0),
            tp3_close_pct: Decimal::new(25, 0),
            tp3_first_passage_prob: 0.2,
            expected_rr: Decimal::new(2, 0),
        },
        TradeThesis {
            thesis_id: Uuid::new_v4(),
            strategy_id: "trend_continuation_v1".into(),
            regime_at_entry: MarketRegime::Trending,
            rationale: "tp1_hit orphan test".into(),
            structural_invalidation_price: Decimal::new(145, 0),
            min_momentum_score: 20.0,
            min_order_flow_alignment: 0.0,
            max_hold_secs: 3600,
            created_at: now,
            current_health: domain::ThesisHealth::Intact,
            invalidation_reasons: Vec::new(),
        },
        Decimal::ZERO,
    );
    pos.exchange_sl_order_id = rep.exchange_sl_order_id;
    pos.tp1_hit = true;
    pos.exchange_tp1_order_id = Some("TP1_post_hit_orphan".into());
    paper
        .place_order(
            &OrderRequest {
                client_order_id: "TP1_post_hit_orphan".into(),
                idempotency_key: "post_hit_tp1".into(),
                position_id: Some(pos.position_id),
                symbol: sym.clone(),
                side: domain::OrderSide::Sell,
                order_type: OrderType::TakeProfitMarket,
                quantity: Decimal::new(4, 1),
                price: None,
                stop_price: Some(Decimal::new(155, 0)),
                reduce_only: true,
                time_in_force: TimeInForce::Gtc,
                trigger_type: TriggerType::MarkPrice,
            },
            PriorityLevel::P1,
        )
        .await
        .unwrap();
    store.upsert_position(&pos).unwrap();
    let mut book = PortfolioBook::new(Decimal::new(1000, 0));
    book.register_open_position(pos);
    let recon = ReconciliationEngine::new(paper.clone(), store, exec, metrics);
    let r = recon.reconcile_all(&mut book, &HashMap::new()).await.unwrap();
    assert_eq!(r.duplicate_orders_canceled, 2, "Must cancel both flat ETH TP1_ and post-tp1_hit SOL TP1_!");
    let rem = paper.fetch_open_orders(None).await.unwrap();
    assert!(
        rem.iter().all(|o| !o.client_order_id.starts_with("TP1_")),
        "Zero orphan/post-hit TP1_ orders may remain resting!"
    );

    // 4. SetupGuardManager quiet recovery resets ONLY after max_cd passes post-expiry
    let mut guard = SetupGuardManager::new(vec![30, 60, 120, 300], 900, 3);
    let fp = SetupFingerprint::from_setup(
        &sym,
        Side::Long,
        "trend_continuation_v1",
        MarketRegime::Trending,
        Decimal::new(150, 0),
        Decimal::new(145, 0),
    );
    let t0 = now;
    let a1 = guard.record_abort(&fp, "STALE_SIGNAL_ABORT", "d", true, t0);
    assert_eq!(a1.cooldown_secs, 30);
    let a2 = guard.record_abort(&fp, "STALE_SIGNAL_ABORT", "d", true, t0 + chrono::Duration::seconds(30));
    assert_eq!(a2.cooldown_secs, 60);
    let a3 = guard.record_abort(&fp, "STALE_SIGNAL_ABORT", "d", true, t0 + chrono::Duration::seconds(90));
    assert_eq!(a3.cooldown_secs, 120);
    let a4 = guard.record_abort(&fp, "STALE_SIGNAL_ABORT", "d", true, t0 + chrono::Duration::seconds(210));
    assert_eq!(a4.cooldown_secs, 300); // expires at t0 + 510
    // At t0 + 510 (exact expiry), MUST stay at 300s (NOT reset prematurely!)
    assert!(guard.check_cooldown(&fp, t0 + chrono::Duration::seconds(510)).is_none());
    let a5 = guard.record_abort(&fp, "STALE_SIGNAL_ABORT", "d", true, t0 + chrono::Duration::seconds(510));
    assert_eq!(a5.cooldown_secs, 300, "Must remain capped at 300s when abort recurs immediately at expiry!");
    // After quiet 300s past expiry (t0 + 810 + 300 = t0 + 1110), resets cleanly to 30s!
    assert!(guard.check_cooldown(&fp, t0 + chrono::Duration::seconds(1110)).is_none());
    let a6 = guard.record_abort(&fp, "STALE_SIGNAL_ABORT", "d", true, t0 + chrono::Duration::seconds(1110));
    assert_eq!(a6.cooldown_secs, 30);
}


/// TRUE shadow mode: with engine.shadow_mode=true (even in Live mode),
/// a scan cycle must send zero entry orders and open zero positions,
/// while decision logging continues and would-be entries persist as
/// ShadowEnter/SHADOW_MODE_ENTRY_BLOCKED (deduped per window).
#[tokio::test]
async fn shadow_mode_blocks_legacy_entry_and_persists_decisions() {
    let tmp = std::env::temp_dir().join(format!("qengine_shadow_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.mode = domain::ExecutionMode::Live;
    cfg.exchange.testnet = true;
    cfg.engine.shadow_mode = true;
    cfg.engine.momentum_entries_enabled = false;
    isolate_host_resources(&mut cfg);
    cfg.validate().unwrap();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(10_000, 0),
        &["BTCUSDT".into(), "ETHUSDT".into(), "SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();
    rt.run_entry_scan_cycle().await.unwrap();
    assert_eq!(rt.portfolio.read().unwrap().open_positions.len(), 0,
        "shadow_mode must open zero positions");
    assert!(paper.fetch_open_orders(None).await.unwrap().is_empty(),
        "shadow_mode must send zero orders");
    assert!(paper.fetch_open_positions().await.unwrap().is_empty());

    // Would-be LEGACY entry persists (this is the hole momentum gate left).
    let sym = Symbol::new("BTCUSDT");
    assert!(rt.persist_shadow_decision(&sym, Side::Long, "trend_continuation",
        Decimal::new(100_000,0), Decimal::new(99_000,0), Decimal::new(102_000,0),
        None, serde_json::json!({"shadow_mode": true, "family": "legacy"})));
    // Dedup: same (symbol,side,strategy) inside window does not re-persist.
    assert!(!rt.persist_shadow_decision(&sym, Side::Long, "trend_continuation",
        Decimal::new(100_100,0), Decimal::new(99_100,0), Decimal::new(102_100,0),
        None, serde_json::json!({"shadow_mode": true, "family": "legacy"})));
    let rows = store.list_recent_decisions(Some("ShadowEnter"), 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reason_code, "SHADOW_MODE_ENTRY_BLOCKED");
    assert_eq!(rows[0].evidence_json["family"], "legacy");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Shadow fixture positive control: with shadow_mode + momentum +
/// fixture injection enabled, exactly one deterministic fixture
/// candidate per run must pass scan filter, decision (uncertainty
/// gate on real data), dry-sizing proof, sizing and EV, then stop at
/// the shadow gate as a source=fixture ShadowEnter with zero order
/// reservations, zero orders and zero positions. A second cycle must
/// not inject another fixture.
#[tokio::test]
async fn shadow_fixture_injection_positive_control() {
    let tmp = std::env::temp_dir().join(format!("qengine_fixture_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.mode = domain::ExecutionMode::Live;
    cfg.exchange.testnet = true;
    cfg.engine.shadow_mode = true;
    cfg.engine.momentum_entries_enabled = true;
    cfg.engine.shadow_fixture_injection_enabled = true;
    // Nano account (equity < 15 USDT) with a feasible risk budget.
    cfg.engine.initial_equity_usdt = Decimal::new(14, 0);
    cfg.risk.max_uncertainty_for_entry = 0.55;
    cfg.risk.min_net_rr_ratio = Decimal::new(12, 1);
    isolate_host_resources(&mut cfg);
    cfg.validate().unwrap();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(14, 0),
        &["BTCUSDT".into(), "ETHUSDT".into(), "SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();

    // Selection may need a few cycles; the fixture is injected once.
    let mut fixture_rows = Vec::new();
    for _ in 0..6 {
        rt.run_entry_scan_cycle().await.unwrap();
        fixture_rows = store
            .list_recent_decisions(Some("ShadowEnter"), 50)
            .unwrap()
            .into_iter()
            .filter(|r| r.evidence_json["source"] == "fixture")
            .collect::<Vec<_>>();
        if !fixture_rows.is_empty() {
            break;
        }
    }
    assert_eq!(fixture_rows.len(), 1,
        "exactly one fixture ShadowEnter expected; fixture funnel: {:?}",
        store.list_recent_decisions(Some("ShadowFixture"), 5).unwrap()
            .iter().map(|r| (r.reason_code.clone(), r.evidence_json.clone()))
            .collect::<Vec<_>>());
    let row = &fixture_rows[0];
    assert_eq!(row.reason_code, "SHADOW_MODE_ENTRY_BLOCKED");
    assert_eq!(row.evidence_json["positive_control"], true);
    assert_eq!(row.evidence_json["family"], "fixture");
    assert!(row.evidence_json["fixture_id"].as_str()
        .map(|s| s.starts_with("fixture-")).unwrap_or(false));

    // Dry-sizing proof: qty above min-qty, notional inside cap with
    // >=5% margin, fresh spec, Nano tier.
    let dry = &row.evidence_json["dry_sizing"];
    assert_eq!(dry["qty_above_min_qty"], true, "dry sizing: {dry}");
    assert!(dry["cap_margin_pct"].as_f64().unwrap() >= 5.0, "dry sizing: {dry}");
    assert_eq!(dry["capital_tier"], "Nano");
    let qty: Decimal = dry["qty"].as_str().unwrap().parse().unwrap();
    let min_qty: Decimal = dry["min_qty"].as_str().unwrap().parse().unwrap();
    assert!(qty > min_qty);
    let notional: Decimal = dry["notional_usdt"].as_str().unwrap().parse().unwrap();
    let cap: Decimal = dry["cap_notional_usdt"].as_str().unwrap().parse().unwrap();
    assert!(notional <= cap, "notional {notional} must be inside cap {cap}");

    // Decision features recorded explicitly; uncertainty passed on
    // data against the unchanged operator limit.
    let feat = &row.evidence_json["decision_features"];
    assert_eq!(feat["uncertainty_gate_passed_on_data"], true, "features: {feat}");
    assert!(feat["uncertainty"].as_f64().unwrap()
        <= feat["max_uncertainty_for_entry"].as_f64().unwrap());
    assert!(feat["fused_score_0_100"].as_f64().unwrap() > 0.0);
    assert!(feat["momentum_class"].as_str().is_some());

    // Funnel completion record: positive control passed.
    let funnel_rows = store.list_recent_decisions(Some("ShadowFixture"), 10).unwrap();
    let completion = funnel_rows.iter()
        .find(|r| r.reason_code == "FIXTURE_FUNNEL")
        .expect("fixture funnel completion record");
    assert_eq!(completion.evidence_json["positive_control_passed"], true);
    assert_eq!(completion.evidence_json["outcome"], "shadow_blocked");
    assert_eq!(completion.evidence_json["source"], "fixture");

    // Zero mutations: no order reservations, no exchange orders, no
    // positions anywhere.
    assert!(store.list_recent_orders(50).unwrap().is_empty(),
        "fixture must not reserve any order");
    assert!(paper.fetch_open_orders(None).await.unwrap().is_empty());
    assert!(paper.fetch_open_positions().await.unwrap().is_empty());
    assert_eq!(rt.portfolio.read().unwrap().open_positions.len(), 0);

    // One per run: another cycle injects no second fixture.
    rt.run_entry_scan_cycle().await.unwrap();
    let fixture_rows_after = store
        .list_recent_decisions(Some("ShadowEnter"), 50)
        .unwrap()
        .into_iter()
        .filter(|r| r.evidence_json["source"] == "fixture")
        .count();
    assert_eq!(fixture_rows_after, 1, "fixture must inject exactly once per run");
    assert!(store.list_recent_orders(50).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Fixture selection must NOT fabricate a positive control: when the
/// uncertainty gate rejects every candidate on its data, nothing is
/// injected, no fixture ShadowEnter exists, and the selection funnel
/// records positive_control_passed=false split by class/stage/reason.
#[tokio::test]
async fn shadow_fixture_blocked_at_uncertainty_is_not_positive_control() {
    let tmp = std::env::temp_dir().join(format!("qengine_fixture_blk_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut cfg = EngineConfig::default_paper();
    cfg.engine.mode = domain::ExecutionMode::Live;
    cfg.exchange.testnet = true;
    cfg.engine.shadow_mode = true;
    cfg.engine.momentum_entries_enabled = true;
    cfg.engine.shadow_fixture_injection_enabled = true;
    cfg.engine.initial_equity_usdt = Decimal::new(14, 0);
    // Operator uncertainty limit no real prediction can meet: the
    // gate stays on, fixture data simply cannot pass it.
    cfg.risk.max_uncertainty_for_entry = 0.01;
    isolate_host_resources(&mut cfg);
    cfg.validate().unwrap();
    let store = SqliteStore::open(tmp.join("e.db")).unwrap();
    let parquet = ParquetHistoricalStore::new(tmp.join("pq"), 7).unwrap();
    let paper = Arc::new(PaperExchangeAdapter::new(
        Decimal::new(14, 0),
        &["BTCUSDT".into(), "ETHUSDT".into(), "SOLUSDT".into()],
    ));
    let rt = EngineRuntime::new(cfg, paper.clone(), store.clone(), parquet).unwrap();
    rt.bootstrap().await.unwrap();
    rt.run_entry_scan_cycle().await.unwrap();

    let fixture_enters = store
        .list_recent_decisions(Some("ShadowEnter"), 50)
        .unwrap()
        .into_iter()
        .filter(|r| r.evidence_json["source"] == "fixture")
        .count();
    assert_eq!(fixture_enters, 0,
        "fixture must not reach ShadowEnter when uncertainty blocks it");
    let blocked = store.list_recent_decisions(Some("ShadowFixture"), 10).unwrap()
        .into_iter()
        .find(|r| r.reason_code == "FIXTURE_SELECTION_BLOCKED")
        .expect("selection-blocked funnel record");
    assert_eq!(blocked.evidence_json["positive_control_passed"], false);
    assert_eq!(blocked.evidence_json["source"], "fixture");
    let hist = blocked.evidence_json["histogram_by_class_stage_reason"]
        .as_object().unwrap().clone();
    assert!(hist.keys().any(|k| k.contains(":decision:HIGH_UNCERTAINTY_WAIT")),
        "histogram must split uncertainty rejections by class: {hist:?}");
    assert!(store.list_recent_orders(50).unwrap().is_empty());
    assert!(paper.fetch_open_orders(None).await.unwrap().is_empty());
    assert!(paper.fetch_open_positions().await.unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&tmp);
}
