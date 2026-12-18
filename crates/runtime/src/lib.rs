use accountability::{AccountabilityReport, PredictionAccountabilityEngine};
use adaptive_learning::{AdaptiveLearningEngine, AdaptiveLearningSummary};
use backtesting::{run_backtest, BacktestConfig, BacktestReport};
use capital_management::{resolve_capital_profile, AdaptiveCapitalProfile, KellyVolContext};
use chrono::Utc;
use counterfactual::evaluate_counterfactual;
use decision::{evaluate_entry_decision, TradeAction};
use derivatives::{analyze_derivatives_with_history, DerivativesAnalysis};
use domain::{
    ContractSpec, DerivativesMetrics, DomainError, EngineConfig, OperationalMode, Position,
    PriorityLevel, Symbol, Timeframe,
};
use entry_intelligence::{evaluate_entry_timing, EntryTimingVerdict, PullbackWatchlist};
use event_bus::{EngineEvent, EventBus};
use exchange_adapter::{
    parse_binance_ws_payload, BinanceFuturesAdapter, BinanceWsMessage, ExchangeAdapter,
    ParsedBinanceStreamEvent,
};
use execution::{decide_entry_order_routing, ExecutionEngine};
use exit_intelligence::{
    adapt_tp_plan_for_notional, build_predictive_tp_plan, evaluate_dynamic_exit,
    evaluate_trade_thesis, ExitAction,
};
use liquidity::{analyze_liquidity, LiquidityAnalysis};
use market_data::MarketDataStore;
use market_structure::{analyze_market_structure, StructureAnalysis};
use notification::NotificationService;
use observability::{InternalMetrics, MetricsSnapshot};
use opportunity::{
    HierarchicalScanner, MarketBreadthContext, OpportunityInput, RankedOpportunity,
};
use order_flow::{analyze_order_flow, OrderFlowAnalysis};
use persistence::{
    DecisionLogRecord, ParquetHistoricalStore, SqliteStore, StoredNotification, StoredPrediction,
    StrategyProposalRecord,
};
use portfolio::{PortfolioBook, PortfolioRiskSnapshot};
use position::PositionLifecycleFsm;
use prediction::{generate_prediction, MultiScenarioPrediction};
use profit_protection::evaluate_profit_protection_with_spike;
use quantitative::{compute_shared_features, SharedQuantFeatures};
use reconciliation::{ReconciliationEngine, ReconciliationReport};
use regime::{assess_regime, compute_cross_asset_correlation, RegimeAssessment};
use resource_guardian::{ResourceGuardian, ResourceSnapshot, ThrottleDecision};
use risk::RiskGateway;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use self_healing::{HealingTrigger, SelfHealingCoordinator};
use serde::{Deserialize, Serialize};
use simulation::{generate_synthetic_candles, ExecutionCostModel};
use statistics::ewma_ledoit_wolf_covariance;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use strategy::{default_strategy_suite, QuantStrategy, StrategyContext};
use strategy_evolution::{StrategyCandidateRecord, StrategyEvolutionManager};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tracing::{error, info, warn};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SymbolFullAnalysis {
    pub symbol: Symbol,
    pub features: SharedQuantFeatures,
    pub structure: StructureAnalysis,
    pub order_flow: OrderFlowAnalysis,
    pub derivatives: DerivativesAnalysis,
    pub liquidity: LiquidityAnalysis,
    pub regime: RegimeAssessment,
    pub prediction: MultiScenarioPrediction,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SystemHealthReport {
    pub healthy: bool,
    pub engine_name: String,
    pub execution_mode: domain::ExecutionMode,
    pub operational_mode: OperationalMode,
    pub exchange_name: String,
    pub kill_switch_active: bool,
    pub sqlite_ok: bool,
    pub clock_healthy: bool,
    pub exchange_latency_ms: u64,
    pub resources: ResourceSnapshot,
    pub metrics: MetricsSnapshot,
    pub open_positions: usize,
    /// Live self-adapting Capital Tier profile ($5/$6/$10/$20/$300/$1k/$10k+).
    pub capital_profile: AdaptiveCapitalProfile,
    pub ai_dependency: &'static str,
    pub ai_token_cost: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PerformanceSummary {
    pub total_trades: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate: f64,
    pub total_net_pnl_usdt: Decimal,
    pub total_fees_usdt: Decimal,
    pub total_funding_usdt: Decimal,
    pub avg_r_multiple: f64,
    pub profit_factor: Option<f64>,
    pub profit_factor_status: backtesting::ProfitFactorStatus,
    pub accountability: AccountabilityReport,
}

/// Core Modular Monolith Orchestrator running 24/7 inside one Rust process.
pub struct EngineRuntime {
    pub config: EngineConfig,
    pub exchange: Arc<dyn ExchangeAdapter>,
    pub store: SqliteStore,
    pub parquet: ParquetHistoricalStore,
    pub bus: EventBus,
    pub metrics: Arc<InternalMetrics>,
    pub execution: Arc<ExecutionEngine>,
    pub reconciliation: Arc<ReconciliationEngine>,
    pub notifications: Arc<NotificationService>,
    pub market_data: RwLock<MarketDataStore>,
    pub portfolio: RwLock<PortfolioBook>,
    pub risk: RwLock<RiskGateway>,
    pub learning: RwLock<AdaptiveLearningEngine>,
    pub evolution: RwLock<StrategyEvolutionManager>,
    pub accountability: RwLock<PredictionAccountabilityEngine>,
    pub resource_guardian: RwLock<ResourceGuardian>,
    pub self_healing: RwLock<SelfHealingCoordinator>,
    pub scanner: HierarchicalScanner,
    pub strategies: Vec<Box<dyn QuantStrategy>>,
    pub specs: RwLock<HashMap<Symbol, ContractSpec>>,
    pub last_reconciliation: RwLock<Option<ReconciliationReport>>,
    pub pullback_watchlist: RwLock<PullbackWatchlist>,
    pub last_breadth: RwLock<MarketBreadthContext>,
    pub guardian_wakeup: Arc<Notify>,
    pub ws_fast_path_wakeups: Arc<AtomicU64>,
    last_book_rebuild_ms: RwLock<HashMap<Symbol, i64>>,
    trade_lock: AsyncMutex<()>,
}

impl EngineRuntime {
    pub fn new(
        config: EngineConfig,
        exchange: Arc<dyn ExchangeAdapter>,
        store: SqliteStore,
        parquet: ParquetHistoricalStore,
    ) -> Result<Arc<Self>, DomainError> {
        let (bus, _critical_rx) = EventBus::new(1024, 256);
        let metrics = InternalMetrics::shared();
        let execution = Arc::new(ExecutionEngine::new(
            exchange.clone(),
            store.clone(),
            metrics.clone(),
            config.engine.max_network_latency_ms,
            config.exchange.use_exchange_side_hard_sl,
        ));
        let reconciliation = Arc::new(ReconciliationEngine::new(
            exchange.clone(),
            store.clone(),
            execution.clone(),
            metrics.clone(),
        ));
        let notifications = Arc::new(NotificationService::new(
            store.clone(),
            config.notification.webhook_url.clone(),
            config.notification.enabled,
        ));

        let market_data = MarketDataStore::new(
            config.scanner.ring_buffer_candles,
            config.scanner.ring_buffer_trades,
            config.scanner.ring_buffer_snapshots,
            config.engine.stale_data_max_age_ms,
            config.engine.max_clock_drift_ms,
        );

        let portfolio = PortfolioBook::new(config.engine.initial_equity_usdt);
        let risk = RiskGateway::new(config.risk.clone());
        let resource_guardian =
            ResourceGuardian::new(config.resources.clone(), config.storage.clone());
        let scanner = HierarchicalScanner::new(config.scanner.clone());

        let mut specs_map = HashMap::new();
        for s in &config.exchange.universe {
            let sym = Symbol::new(s);
            specs_map.insert(sym, ContractSpec::default_usdt_perp(s));
        }

        // Load persisted trades into adaptive learning on startup
        let mut learning = AdaptiveLearningEngine::new();
        if let Ok(past_trades) = store.list_recent_trades(200) {
            for t in past_trades.iter().rev() {
                learning.record_trade(t);
            }
        }

        Ok(Arc::new(Self {
            config,
            exchange,
            store,
            parquet,
            bus,
            metrics,
            execution,
            reconciliation,
            notifications,
            market_data: RwLock::new(market_data),
            portfolio: RwLock::new(portfolio),
            risk: RwLock::new(risk),
            learning: RwLock::new(learning),
            evolution: RwLock::new(StrategyEvolutionManager::with_initial_champions()),
            accountability: RwLock::new(PredictionAccountabilityEngine::new()),
            resource_guardian: RwLock::new(resource_guardian),
            self_healing: RwLock::new(SelfHealingCoordinator::new()),
            scanner,
            strategies: default_strategy_suite(),
            specs: RwLock::new(specs_map),
            last_reconciliation: RwLock::new(None),
            pullback_watchlist: RwLock::new(PullbackWatchlist::default()),
            last_breadth: RwLock::new(MarketBreadthContext::default()),
            guardian_wakeup: Arc::new(Notify::new()),
            ws_fast_path_wakeups: Arc::new(AtomicU64::new(0)),
            last_book_rebuild_ms: RwLock::new(HashMap::new()),
            trade_lock: AsyncMutex::new(()),
        }))
    }

    /// Startup bootstrap: sync clock drift, load contract specs, ingest initial market data, and reconcile state.
    pub async fn bootstrap(&self) -> Result<ReconciliationReport, DomainError> {
        info!(
            exchange = self.exchange.exchange_name(),
            mode = ?self.config.engine.mode,
            "Bootstrapping Autonomous Predictive Quantitative Trading Engine (Zero AI)"
        );

        // 1. Clock drift check & authoritative exchange wallet balance sync
        if let Ok(server_ms) = self.exchange.fetch_server_time_ms().await {
            let drift = server_ms - Utc::now().timestamp_millis();
            self.market_data.write().unwrap().update_clock_drift_ms(drift);
        }
        if self.config.engine.mode != domain::ExecutionMode::Shadow {
            if let Ok(bal) = self.exchange.fetch_account_balance().await {
                if bal.total_wallet_balance > Decimal::ZERO {
                    let mut book = self.portfolio.write().unwrap();
                    book.equity_usdt = bal.total_wallet_balance;
                    book.peak_equity_usdt = bal.total_wallet_balance;
                    book.day_start_equity_usdt = bal.total_wallet_balance;
                    book.week_start_equity_usdt = bal.total_wallet_balance;
                    let profile = resolve_capital_profile(bal.total_wallet_balance, &self.config.risk);
                    info!(
                        wallet_balance_usdt = %bal.total_wallet_balance,
                        tier = ?profile.tier,
                        profile = %profile.summary,
                        "Synchronized authoritative exchange wallet balance & auto-adapted Capital Tier on startup"
                    );
                }
            }
        } else {
            let eq = self.portfolio.read().unwrap().equity_usdt;
            let profile = resolve_capital_profile(eq, &self.config.risk);
            info!(
                shadow_equity_usdt = %eq,
                tier = ?profile.tier,
                profile = %profile.summary,
                "Shadow mode online with LIVE Binance market data (zero private/order calls)"
            );
        }

        // 2. Contract specifications (tick size, lot size, delisting status)
        // Retry: a rate-limited specs fetch at boot silently left default
        // min_notional=5 for contracts whose real minimum is 20-50 USDT.
        let mut specs_result = self.exchange.fetch_contract_specs().await;
        for attempt in 0..3 {
            if specs_result.is_ok() {
                break;
            }
            warn!("contract specs fetch failed (attempt {}), retrying", attempt + 1);
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            specs_result = self.exchange.fetch_contract_specs().await;
        }
        match &specs_result {
            Ok(v) => info!("loaded {} contract specs", v.len()),
            Err(e) => warn!("contract specs unavailable after retries: {e}"),
        }
        if let Ok(all_specs) = specs_result {
            let mut spec_map = self.specs.write().unwrap();
            let mut md = self.market_data.write().unwrap();
            for sp in all_specs {
                if let Some(note) = md.update_contract_spec(sp.clone()) {
                    warn!("{note}");
                }
                spec_map.insert(sp.symbol.clone(), sp);
            }
        }

        // 3. Seed universe candles, order books & derivatives
        let universe: Vec<Symbol> = self
            .config
            .exchange
            .universe
            .iter()
            .map(Symbol::new)
            .collect();
        for sym in &universe {
            let _ = self.refresh_symbol_data(sym).await;
        }

        // 4. Reconcile SQLite WAL FSM state with authoritative Binance Futures positions
        if self.config.engine.mode == domain::ExecutionMode::Shadow {
            return Ok(ReconciliationReport {
                reconciled: true,
                local_positions_loaded: 0,
                exchange_positions_found: 0,
                quantity_mismatches_fixed: 0,
                orphan_exchange_positions_adopted: 0,
                stale_local_positions_closed: 0,
                missing_sl_restored: 0,
                duplicate_orders_canceled: 0,
                actions: vec!["Shadow mode: skipped private exchange reconciliation".into()],
                executed_at: Utc::now(),
            });
        }
        let report = self.run_reconciliation().await?;
        Ok(report)
    }

    pub async fn refresh_symbol_data(&self, symbol: &Symbol) -> Result<(), DomainError> {
        let start = Instant::now();
        let candles_5m = self
            .exchange
            .fetch_candles(symbol, Timeframe::M5, 120)
            .await?;
        let candles_1h = self
            .exchange
            .fetch_candles(symbol, Timeframe::H1, 48)
            .await?;
        let book = self.exchange.fetch_order_book(symbol, 20).await?;
        let deriv = self.exchange.fetch_derivatives_metrics(symbol).await?;

        {
            let mut md = self.market_data.write().unwrap();
            let mut all_candles_ok = true;
            for c in &candles_5m {
                if md.push_candle(c.clone()).is_err() {
                    all_candles_ok = false;
                }
            }
            for c in &candles_1h {
                if md.push_candle(c.clone()).is_err() {
                    all_candles_ok = false;
                }
            }
            md.set_order_book_snapshot(book);
            md.push_derivatives(deriv);
            // Auto-heal transient quarantine once a clean full REST refresh succeeds!
            if all_candles_ok {
                md.clear_quarantine(symbol);
            }
        }

        // Persist closed 5m candles periodically to Parquet Zstd storage
        if !candles_5m.is_empty() {
            let tag = Utc::now().format("%Y%m%d").to_string();
            let _ = self
                .parquet
                .write_candles(symbol, Timeframe::M5, &tag, &candles_5m);
        }

        self.metrics
            .market_events_processed
            .fetch_add(1, Ordering::Relaxed);
        self.metrics
            .record_latency_us(start.elapsed().as_micros() as u64);
        Ok(())
    }

    /// Runs single-pass shared quantitative & intelligence analysis for a symbol.
    pub fn analyze_symbol(&self, symbol: &Symbol) -> Result<SymbolFullAnalysis, DomainError> {
        let md = self.market_data.read().unwrap();
        let state = md
            .get(symbol)
            .ok_or_else(|| DomainError::StaleData(format!("No cached market state for {symbol}")))?;

        let ltf = state
            .candles_by_tf
            .get(&Timeframe::M5)
            .map(|b| b.as_vec())
            .unwrap_or_default();
        let htf = state
            .candles_by_tf
            .get(&Timeframe::H1)
            .map(|b| b.as_vec())
            .unwrap_or_else(|| ltf.clone());
        let trades = state.trades.as_vec();
        let liqs = state.liquidations.as_vec();
        let book_snap = state.order_book.as_ref().map(|b| b.to_snapshot(20));

        let features = compute_shared_features(&ltf);
        let structure = analyze_market_structure(&ltf, &htf);
        let order_flow = analyze_order_flow(&trades, book_snap.as_ref(), 50_000.0);

        let price_chg_pct = if ltf.len() >= 2 {
            let p0 = ltf[ltf.len() - 2].close.to_f64().unwrap_or(1.0).max(1e-9);
            let p1 = ltf.last().unwrap().close.to_f64().unwrap_or(p0);
            ((p1 - p0) / p0) * 100.0
        } else {
            0.0
        };
        let deriv_history = state.derivatives.as_vec();
        let deriv_metrics = deriv_history.last().cloned().unwrap_or(DerivativesMetrics {
            symbol: symbol.clone(),
            mark_price: state.latest_price().unwrap_or(Decimal::new(100, 0)),
            index_price: state.latest_price().unwrap_or(Decimal::new(100, 0)),
            last_price: state.latest_price().unwrap_or(Decimal::new(100, 0)),
            open_interest: Decimal::ZERO,
            open_interest_delta_pct: 0.0,
            funding_rate: Decimal::ZERO,
            next_funding_time: Utc::now(),
            long_short_ratio: 1.0,
            basis_bps: 0.0,
            timestamp: Utc::now(),
        });
        let derivatives =
            analyze_derivatives_with_history(price_chg_pct, &deriv_metrics, &deriv_history, &liqs);
        let liquidity = analyze_liquidity(
            &ltf,
            book_snap.as_ref(),
            self.config.scanner.max_spread_bps.to_f64().unwrap_or(12.0),
        );
        let regime = assess_regime(&features, &ltf);
        let cal_mult = self.accountability.read().unwrap().calibration_multiplier();
        let prediction = generate_prediction(
            symbol,
            &features,
            &structure,
            &order_flow,
            &derivatives,
            &liquidity,
            &regime,
            cal_mult,
            self.config.risk.signal_half_life_secs,
        );

        Ok(SymbolFullAnalysis {
            symbol: symbol.clone(),
            features,
            structure,
            order_flow,
            derivatives,
            liquidity,
            regime,
            prediction,
        })
    }

    /// Runs Hierarchical Market Scanner (Broad -> Candidate -> Deep -> Smart Opportunity Cost Ranked)
    /// enriched with Alt/BTC Relative Strength, Market Breadth, BTC Stress Gate, and Pairwise Lower-Tail Deduplication.
    pub async fn scan_opportunities(&self) -> Result<Vec<RankedOpportunity>, DomainError> {
        let now_refresh = Utc::now();
        let half_stale_ms = (self.config.engine.stale_data_max_age_ms * 9 / 10).max(2_000);
        // Keep BTC benchmark fresh BEFORE evaluating BTC shock gate & cross-asset correlations
        let btc_sym = Symbol::new("BTCUSDT");
        let btc_age_ms = self
            .market_data
            .read()
            .unwrap()
            .get(&btc_sym)
            .map(|s| (now_refresh - s.last_update_utc).num_milliseconds())
            .unwrap_or(i64::MAX);
        if btc_age_ms > half_stale_ms {
            let _ = self.refresh_symbol_data(&btc_sym).await;
        }

        let tickers = self.exchange.fetch_24h_tickers().await?;
        let btc_live_shock = self
            .analyze_symbol(&btc_sym)
            .map(|a| a.regime.flash_crash_detected)
            .unwrap_or(false);
        let specs_snap = self.specs.read().unwrap().clone();
        let live_eq = self.portfolio.read().unwrap().equity_usdt;
        let cap_profile = resolve_capital_profile(live_eq, &self.config.risk);
        let (candidates, breadth) = self.scanner.select_candidates_for_capital(
            &tickers,
            Some(&specs_snap),
            Some(cap_profile.max_affordable_notional_usdt),
            btc_live_shock,
        );
        *self.last_breadth.write().unwrap() = breadth.clone();
        let rs_map: HashMap<Symbol, f64> = candidates
            .iter()
            .map(|c| (c.symbol.clone(), c.relative_strength_vs_btc))
            .collect();
        let mut deep_syms = self.scanner.select_deep_symbols(&candidates);
        // Always deep-scan the configured universe majors too: at small equity
        // they are often the only symbols whose ATR-based stop is tight enough
        // for the risk budget to reach the exchange minimum notional.
        for u in &self.config.exchange.universe {
            let sym = Symbol::new(u);
            if !deep_syms.contains(&sym) {
                deep_syms.push(sym);
            }
        }

        // Refresh any deep-scanned candidate that is missing OR older than half the stale window!
        // (WS-streamed pairs stay <1s fresh so they incur ZERO extra REST weight, while
        // scanner-discovered pairs outside the initial 10 WS streams AND Paper mode stay continuously fresh!)
        // Refresh stale candidates in parallel: sequential REST refresh of
        // 10+ symbols made the whole scan cycle take minutes.
        let stale_syms: Vec<Symbol> = deep_syms
            .iter()
            .filter(|sym| {
                self.market_data
                    .read()
                    .unwrap()
                    .get(sym)
                    .map(|s| (now_refresh - s.last_update_utc).num_milliseconds())
                    .unwrap_or(i64::MAX)
                    > half_stale_ms
            })
            .cloned()
            .collect();
        futures_util::future::join_all(
            stale_syms.iter().map(|sym| self.refresh_symbol_data(sym)),
        )
        .await;

        // Refresh BTC + all pairwise Spearman/Lower-Tail Dependence stress correlations
        let pairwise_stress = self.refresh_pairwise_stress_correlations(&deep_syms);

        let mut inputs = Vec::new();
        for sym in &deep_syms {
            // Skip quarantined symbols so broken feeds NEVER hog Top-3 ranking slots!
            if self.market_data.read().unwrap().is_quarantined(sym) {
                continue;
            }
            if let Ok(a) = self.analyze_symbol(sym) {
                // Size-feasibility filter: skip candidates whose ATR-based stop
                // is so wide that the per-trade risk budget cannot reach the
                // contract minimum notional (order would be rejected downstream).
                let risk_budget = (cap_profile.equity_usdt
                    * cap_profile.effective_max_risk_per_trade_pct
                    / Decimal::new(100, 0))
                .to_f64()
                .unwrap_or(0.0);
                let min_notional = specs_snap
                    .get(sym)
                    .map(|sp| sp.min_notional.to_f64().unwrap_or(5.0))
                    .unwrap_or(5.0);
                let sl_pct = (a.features.atr_pct * 1.8).max(0.004);
                if specs_snap.get(sym).map(|sp| sp.requires_tradfi_agreement).unwrap_or(false) {
                    continue;
                }
                if min_notional > cap_profile.max_affordable_notional_usdt.to_f64().unwrap_or(0.0) {
                    continue;
                }
                if risk_budget > 0.0 && risk_budget / sl_pct < min_notional * 1.12 {
                    continue;
                }
                let max_corr = self.portfolio.read().unwrap().max_correlation_with_open(sym);
                let est_rr = if let Some(side) = a.prediction.preferred_side {
                    let spot = Decimal::try_from(a.features.last_price).unwrap_or(Decimal::ONE);
                    let sl_dist =
                        Decimal::try_from((a.features.atr * 1.8).max(a.features.last_price * 0.004))
                            .unwrap_or(Decimal::ONE);
                    let sl = match side {
                        domain::Side::Long => (spot - sl_dist).max(Decimal::new(1, 8)),
                        domain::Side::Short => spot + sl_dist,
                    };
                    build_predictive_tp_plan(spot, sl, side, &a.features, &a.structure, &a.liquidity)
                        .expected_rr
                        .to_f64()
                        .unwrap_or(1.8)
                } else {
                    1.8
                };
                inputs.push(OpportunityInput {
                    prediction: a.prediction,
                    liquidity: a.liquidity,
                    max_corr_with_open: max_corr,
                    est_rr,
                    relative_strength_vs_btc: rs_map.get(sym).copied().unwrap_or(0.0),
                });
            }
        }
        let taker_bps = self
            .config
            .exchange
            .taker_fee_bps
            .to_f64()
            .unwrap_or(5.0);
        Ok(self.scanner.rank_opportunities_smart(
            &inputs,
            &breadth,
            &pairwise_stress,
            taker_bps,
        ))
    }

    /// Computes conservative stress correlations (`max(|pearson|, |spearman|, lower_tail_dependence)`)
    /// across BTC and all pairwise deep-scanned symbols (bounded <= 45 pairs -> < 1 ms CPU).
    fn refresh_pairwise_stress_correlations(
        &self,
        symbols: &[Symbol],
    ) -> HashMap<(Symbol, Symbol), f64> {
        let btc = Symbol::new("BTCUSDT");
        let md = self.market_data.read().unwrap();
        let threshold = self.config.risk.correlation_threshold;

        let mut series_map: HashMap<Symbol, Vec<domain::Candle>> = HashMap::new();
        if let Some(btc_c) = md
            .get(&btc)
            .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
            .map(|b| b.as_vec())
        {
            series_map.insert(btc.clone(), btc_c);
        }
        for sym in symbols {
            if let Some(c) = md
                .get(sym)
                .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                .map(|b| b.as_vec())
            {
                series_map.insert(sym.clone(), c);
            }
        }
        drop(md);

        let mut pairwise_map = HashMap::new();
        let mut book = self.portfolio.write().unwrap();

        // 1. ALT vs BTC stress correlations
        if let Some(btc_c) = series_map.get(&btc) {
            for sym in symbols {
                if sym == &btc {
                    continue;
                }
                if let Some(c) = series_map.get(sym) {
                    let corr = compute_cross_asset_correlation(btc_c, c, threshold);
                    book.set_correlation(btc.clone(), sym.clone(), corr.effective_stress_corr);
                    pairwise_map.insert((btc.clone(), sym.clone()), corr.effective_stress_corr);
                    pairwise_map.insert((sym.clone(), btc.clone()), corr.effective_stress_corr);
                }
            }
        }

        // 2. All pairwise correlations among top deep symbols (for cluster deduplication & RiskGateway)
        for i in 0..symbols.len() {
            for j in (i + 1)..symbols.len() {
                let a = &symbols[i];
                let b = &symbols[j];
                if let (Some(ca), Some(cb)) = (series_map.get(a), series_map.get(b)) {
                    let corr = compute_cross_asset_correlation(ca, cb, threshold);
                    book.set_correlation(a.clone(), b.clone(), corr.effective_stress_corr);
                    pairwise_map.insert((a.clone(), b.clone()), corr.effective_stress_corr);
                    pairwise_map.insert((b.clone(), a.clone()), corr.effective_stress_corr);
                }
            }
        }

        // 3. Build Ledoit-Wolf Shrunk EWMA Covariance Matrix across BTC + deep + open positions
        let mut cov_assets = Vec::new();
        let mut cov_returns = Vec::new();
        for (sym, cs) in &series_map {
            let rets: Vec<f64> = cs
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
                .collect();
            if rets.len() >= 10 {
                cov_assets.push(sym.as_str().to_string());
                cov_returns.push(rets);
            }
        }
        if !cov_assets.is_empty() {
            let shrunk_cov = ewma_ledoit_wolf_covariance(&cov_assets, &cov_returns, 0.94);
            book.set_shrinkage_covariance(shrunk_cov);
        }
        pairwise_map
    }

    pub async fn run_reconciliation(&self) -> Result<ReconciliationReport, DomainError> {
        let _guard = self.trade_lock.lock().await;
        let specs = self.specs.read().unwrap().clone();
        let mut book = self.portfolio.read().unwrap().clone();
        let report = self.reconciliation.reconcile_all(&mut book, &specs).await?;
        // If exchange-side Hard SL or Windfall TP Ceiling closed a position between guardian ticks,
        // synchronize authoritative wallet balance so realized PnL, drawdown, and loss streak stay exact!
        if report.stale_local_positions_closed > 0 {
            if let Ok(bal) = self.exchange.fetch_account_balance().await {
                if bal.total_wallet_balance > Decimal::ZERO {
                    let delta =
                        book.sync_reconciled_wallet_balance(bal.total_wallet_balance, true);
                    info!(
                        closed = report.stale_local_positions_closed,
                        realized_delta = %delta,
                        new_equity = %book.equity_usdt,
                        consecutive_losses = book.consecutive_losses,
                        "Synced authoritative exchange wallet balance after exchange-side position close"
                    );
                }
            }
        }
        *self.portfolio.write().unwrap() = book;
        *self.last_reconciliation.write().unwrap() = Some(report.clone());
        Ok(report)
    }

    /// Real-Time Position Guardian tick (P0/P1/P2 priority):
    /// Monitors every active position's thesis, profit protection, adaptive trailing, and 13 exit triggers.
    pub async fn run_position_guardian_tick(&self) -> Result<(), DomainError> {
        let _guard = self.trade_lock.lock().await;
        let open_syms: Vec<Symbol> = self
            .portfolio
            .read()
            .unwrap()
            .open_positions
            .keys()
            .cloned()
            .collect();
        if open_syms.is_empty() {
            return Ok(());
        }

        // In Live mode, proactively refresh any open position whose cached data is stale
        // (essential for Top-500 scanner-discovered symbols outside the initial 10 WS streams!).
        if self.config.engine.mode == domain::ExecutionMode::Live {
            let now_chk = Utc::now();
            for sym in &open_syms {
                let age_ms = self
                    .market_data
                    .read()
                    .unwrap()
                    .get(sym)
                    .map(|s| (now_chk - s.last_update_utc).num_milliseconds())
                    .unwrap_or(i64::MAX);
                if age_ms > 15_000 {
                    let _ = self.refresh_symbol_data(sym).await;
                } else if age_ms > 2_000 {
                    if let Ok(deriv) = self.exchange.fetch_derivatives_metrics(sym).await {
                        self.market_data.write().unwrap().push_derivatives(deriv);
                    }
                }
            }
        }

        let marks = self.collect_mark_prices();
        let snap = self.portfolio.read().unwrap().snapshot(&marks);
        let sqlite_ok = self.store.health_check().is_ok();
        let clock_ok = self.market_data.read().unwrap().is_clock_healthy();
        let reconciled_ok = self
            .last_reconciliation
            .read()
            .unwrap()
            .as_ref()
            .map(|r| r.reconciled)
            .unwrap_or(true);
        // Asymmetric BTC Shock Separation:
        // - BTC Flash Crash triggers global Emergency Mode (protects all Longs & halts new entries).
        // - BTC Extreme Upward Pump does NOT panic-close profitable Longs into Emergency; instead it
        //   protects open Shorts asymmetrically while allowing Longs to run Windfall Spike Harvesting!
        let (btc_flash_crash, btc_extreme_pump) = self
            .analyze_symbol(&Symbol::new("BTCUSDT"))
            .map(|a| (a.regime.flash_crash_detected, a.regime.extreme_pump_detected))
            .unwrap_or((false, false));
        let (mode, breaker) = {
            let mut r = self.risk.write().unwrap();
            let m = r.evaluate_operational_mode(
                &snap,
                btc_flash_crash,
                sqlite_ok && clock_ok,
                reconciled_ok,
            );
            let b = r.is_portfolio_circuit_breaker_tripped(&snap);
            (m, b)
        };

        for sym in open_syms {
            let Ok(analysis) = self.analyze_symbol(&sym) else {
                continue;
            };
            let mark_px = *marks
                .get(&sym)
                .unwrap_or(&Decimal::new(100, 0));
            let spec = self
                .specs
                .read()
                .unwrap()
                .get(&sym)
                .cloned()
                .unwrap_or_else(|| ContractSpec::default_usdt_perp(sym.as_str()));

            let mut pos = match self.portfolio.read().unwrap().open_positions.get(&sym).cloned() {
                Some(p) => p,
                None => continue,
            };

            let mut eval_regime = analysis.regime.clone();
            if btc_extreme_pump && pos.side == domain::Side::Short {
                eval_regime.extreme_pump_detected = true;
                eval_regime.shock_detected = true;
            }
            let favorable_spike = match pos.side {
                domain::Side::Long => eval_regime.extreme_pump_detected,
                domain::Side::Short => eval_regime.flash_crash_detected,
            };

            let old_active_sl = pos.active_sl;
            let now = Utc::now();
            let _ = evaluate_trade_thesis(
                &mut pos,
                mark_px,
                &analysis.structure,
                &analysis.order_flow,
                &analysis.derivatives,
                now,
            );
            let roundtrip_cost_bps =
                self.config.exchange.taker_fee_bps * Decimal::TWO + Decimal::new(4, 0);
            let (pos_cont, _) = analysis.prediction.position_continuation_and_reversal(
                pos.side,
                analysis.structure.momentum_score,
                analysis.structure.momentum_exhaustion,
            );
            let prot = evaluate_profit_protection_with_spike(
                &mut pos,
                mark_px,
                analysis.features.atr,
                pos_cont,
                roundtrip_cost_bps,
                favorable_spike,
            );

            // Sync tightened exchange-side trailing SL if improved
            if pos.active_sl != old_active_sl {
                let new_sl = pos.active_sl;
                let rem_qty = pos.remaining_quantity;
                let _ = self
                    .execution
                    .replace_protective_sl(&mut pos, &spec, new_sl, rem_qty, "trail")
                    .await;
            }

            let exit_action = evaluate_dynamic_exit(
                &pos,
                mark_px,
                mode,
                breaker,
                &analysis.features,
                &analysis.structure,
                &analysis.order_flow,
                &analysis.derivatives,
                &analysis.liquidity,
                &eval_regime,
                &analysis.prediction,
                &prot,
                now,
            );

            match exit_action {
                ExitAction::Hold { .. } => {
                    let _ = self.store.upsert_position(&pos);
                    self.portfolio
                        .write()
                        .unwrap()
                        .open_positions
                        .insert(sym, pos);
                }
                ExitAction::PartialClose {
                    close_pct,
                    label,
                    continuation_score,
                    reversal_score,
                    note,
                    ..
                } => {
                    let close_qty = PositionLifecycleFsm::compute_partial_close_qty_notional_safe(
                        &pos, close_pct, mark_px, &spec,
                    );
                    let key = format!("tp_{}_{}", pos.position_id.simple(), Uuid::new_v4().simple());
                    if let Ok(fill) = self
                        .execution
                        .execute_reduce_only_exit(
                            &sym,
                            pos.side,
                            close_qty,
                            Some(pos.position_id),
                            &spec,
                            &key,
                            PriorityLevel::P1,
                        )
                        .await
                    {
                        let is_tp1 = label.contains("TP1");
                        let is_tp2 = label.contains("TP2");
                        let is_windfall = label.contains("Windfall");
                        let effective_fee = if fill.fee_usdt > Decimal::ZERO {
                            fill.fee_usdt
                        } else {
                            ((fill.filled_qty * fill.avg_price)
                                * self.config.exchange.taker_fee_bps
                                / Decimal::new(10_000, 0))
                            .round_dp(6)
                        };
                        PositionLifecycleFsm::apply_partial_close(
                            &mut pos,
                            fill.filled_qty,
                            fill.avg_price,
                            effective_fee,
                            is_tp1,
                            is_tp2,
                        );
                        if is_windfall {
                            pos.windfall_harvested = true;
                            // Immediately snap ultra-tight 0.45x ATR trailing SL on the 25% runner!
                            let _ = evaluate_profit_protection_with_spike(
                                &mut pos,
                                mark_px,
                                analysis.features.atr,
                                pos_cont,
                                roundtrip_cost_bps,
                                true,
                            );
                        }
                        let closed_pct = ((pos.quantity - pos.remaining_quantity)
                            / pos.quantity.max(Decimal::new(1, 8)))
                            * Decimal::new(100, 0);
                        let rem_pct = (Decimal::new(100, 0) - closed_pct).max(Decimal::ZERO);
                        let sl_mode_label = if pos.windfall_harvested {
                            "Ultra-Tight Windfall Trailing (0.45x ATR) + WTP Ceiling"
                        } else {
                            "Adaptive Trailing Active"
                        };
                        let body = NotificationService::format_update_report(
                            &pos,
                            &label,
                            closed_pct,
                            rem_pct,
                            continuation_score,
                            reversal_score,
                            if pos.remaining_quantity > Decimal::ZERO {
                                "Maintain Remaining Position"
                            } else {
                                "Full Close Completed"
                            },
                            sl_mode_label,
                            &note,
                        );
                        self.notifications
                            .emit("UPDATE", sym.clone(), Some(pos.position_id), body);

                        if pos.remaining_quantity > Decimal::ZERO {
                            let new_sl = pos.active_sl;
                            let rem_qty = pos.remaining_quantity;
                            let tag = if is_windfall { "windfall" } else { "post_tp" };
                            let _ = self
                                .execution
                                .replace_protective_sl(&mut pos, &spec, new_sl, rem_qty, tag)
                                .await;
                            let _ = self
                                .execution
                                .install_or_replace_windfall_tp_ceiling(&mut pos, &spec, tag)
                                .await;
                            let _ = self.store.upsert_position(&pos);
                            self.portfolio
                                .write()
                                .unwrap()
                                .open_positions
                                .insert(sym, pos);
                        } else {
                            // Partial close rounded to 100% of remaining quantity -> finalize cleanly!
                            let _ = self.exchange.cancel_all_orders(&sym, PriorityLevel::P1).await;
                            let slip = (fill.avg_price - mark_px).abs() * fill.filled_qty;
                            let regime_at_entry = pos.thesis.regime_at_entry;
                            let record = PositionLifecycleFsm::finalize_trade(
                                &mut pos,
                                fill.avg_price,
                                Decimal::ZERO,
                                slip,
                                domain::ExitMechanism::PartialExit,
                                regime_at_entry,
                                serde_json::json!({ "exit_note": note }),
                            );
                            let _ = self.store.upsert_position(&pos);
                            let _ = self.store.insert_trade(&record);
                            self.portfolio.write().unwrap().record_closed_trade(&record);
                            self.learning.write().unwrap().record_trade(&record);
                            let close_body = NotificationService::format_close_report(&record, &note);
                            self.notifications
                                .emit("CLOSE", sym.clone(), Some(record.position_id), close_body);
                            self.bus.publish(EngineEvent::TradeClosed(record));
                        }
                    }
                }
                ExitAction::FullClose { mechanism, note } => {
                    let key = format!("close_{}_{}", pos.position_id.simple(), Uuid::new_v4().simple());
                    let prio = match mechanism {
                        domain::ExitMechanism::HardStopLoss
                        | domain::ExitMechanism::EmergencyExit => PriorityLevel::P0,
                        _ => PriorityLevel::P1,
                    };
                    if let Ok(fill) = self
                        .execution
                        .execute_reduce_only_exit(
                            &sym,
                            pos.side,
                            pos.remaining_quantity,
                            Some(pos.position_id),
                            &spec,
                            &key,
                            prio,
                        )
                        .await
                    {
                        let _ = self.exchange.cancel_all_orders(&sym, PriorityLevel::P1).await;
                        let slip = (fill.avg_price - mark_px).abs() * fill.filled_qty;
                        let regime_at_entry = pos.thesis.regime_at_entry;
                        let hard_sl = pos.hard_sl;
                        let tp_plan = pos.tp_plan.clone();
                        let effective_fee = if fill.fee_usdt > Decimal::ZERO {
                            fill.fee_usdt
                        } else {
                            ((fill.filled_qty * fill.avg_price)
                                * self.config.exchange.taker_fee_bps
                                / Decimal::new(10_000, 0))
                            .round_dp(6)
                        };
                        let record = PositionLifecycleFsm::finalize_trade(
                            &mut pos,
                            fill.avg_price,
                            effective_fee,
                            slip,
                            mechanism,
                            regime_at_entry,
                            serde_json::json!({ "exit_note": note }),
                        );
                        let _ = self.store.upsert_position(&pos);
                        let _ = self.store.insert_trade(&record);
                        self.portfolio.write().unwrap().record_closed_trade(&record);
                        self.learning.write().unwrap().record_trade(&record);
                        let pred_prob = (analysis.prediction.directional_confidence_0_100 / 100.0).clamp(0.05, 0.95);
                        self.accountability
                            .write()
                            .unwrap()
                            .record_resolved(pred_prob, record.net_pnl > Decimal::ZERO);

                        // Counterfactual Intelligence post-trade evaluation
                        if let Some(candles) = self
                            .market_data
                            .read()
                            .unwrap()
                            .get(&sym)
                            .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                            .map(|b| b.as_vec())
                        {
                            let cf = evaluate_counterfactual(&record, hard_sl, &tp_plan, &candles, 0.05);
                            info!(
                                symbol = %sym,
                                actual_r = cf.actual_net_r,
                                best_alt = %cf.best_alternative,
                                regret_r = cf.regret_r,
                                "Counterfactual evaluation completed"
                            );
                        }

                        let body = NotificationService::format_close_report(&record, &note);
                        self.notifications
                            .emit("CLOSE", sym.clone(), Some(record.position_id), body);
                        self.bus.publish(EngineEvent::TradeClosed(record));
                        // In Live mode when flat after closing, reconcile exact Binance wallet balance (actual fee & funding)
                        if self.config.engine.mode == domain::ExecutionMode::Live
                            && self.portfolio.read().unwrap().open_positions.is_empty()
                        {
                            if let Ok(bal) = self.exchange.fetch_account_balance().await {
                                if bal.total_wallet_balance > Decimal::ZERO {
                                    self.portfolio
                                        .write()
                                        .unwrap()
                                        .sync_reconciled_wallet_balance(bal.total_wallet_balance, false);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Evaluates top ranked opportunities for new autonomous entry (P3 priority).
    pub async fn run_entry_scan_cycle(&self) -> Result<(), DomainError> {
        let res_snap = self.resource_guardian.write().unwrap().sample();
        if matches!(
            ResourceGuardian::evaluate_priority(res_snap.pressure, PriorityLevel::P3),
            ThrottleDecision::Pause
        ) {
            warn!("Resource Guardian paused P3 entry scan due to high VPS pressure");
            return Ok(());
        }

        let _guard = self.trade_lock.lock().await;
        let ranked = self.scan_opportunities().await?;
        let marks = self.collect_mark_prices();

        // Prune expired deferred pullback setups and assemble evaluation list:
        // active PullbackWatchlist symbols first, followed by top 3 non-redundant ranked opportunities.
        let now_scan = Utc::now();
        let wl_syms: Vec<Symbol> = {
            let mut wl = self.pullback_watchlist.write().unwrap();
            wl.prune_expired(now_scan);
            wl.list().into_iter().map(|s| s.symbol).collect()
        };
        // Proactively refresh stale PullbackWatchlist symbols so queued setups that temporarily dropped
        // below Top 10 in broad scan are still checked when price taps their VWAP pullback zone!
        let half_stale_ms = (self.config.engine.stale_data_max_age_ms * 9 / 10).max(2_000);
        for wsym in &wl_syms {
            let age_ms = self
                .market_data
                .read()
                .unwrap()
                .get(wsym)
                .map(|s| (now_scan - s.last_update_utc).num_milliseconds())
                .unwrap_or(i64::MAX);
            if age_ms > half_stale_ms {
                let _ = self.refresh_symbol_data(wsym).await;
            }
        }
        let mut candidate_syms = wl_syms;
        for opp in ranked {
            if !candidate_syms.contains(&opp.symbol) {
                candidate_syms.push(opp.symbol);
            }
        }

        // Evaluate up to 3 healthy, fresh candidates per cycle (plus any active watchlist items),
        // automatically falling back to #4, #5, ... if top candidates fail freshness/quarantine
        // AND explicitly logging warnings so scan skips are NEVER silent!
        let mut evaluated_count = 0usize;
        for sym in candidate_syms {
            if evaluated_count >= 8 {
                break;
            }
            if let Err(e) = self
                .market_data
                .read()
                .unwrap()
                .validate_freshness(&sym, Utc::now())
            {
                warn!(
                    symbol = %sym,
                    reason = %e,
                    "Skipped candidate in entry scan (trying next ranked fallback)"
                );
                continue;
            }
            let Ok(analysis) = self.analyze_symbol(&sym) else {
                continue;
            };
            evaluated_count += 1;
            let m5_candles = self
                .market_data
                .read()
                .unwrap()
                .get(&sym)
                .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                .map(|b| b.as_vec())
                .unwrap_or_default();

            // Log prediction BEFORE outcome is known (Prediction Accountability Engine)
            let ref_px = Decimal::try_from(analysis.features.last_price).unwrap_or(Decimal::ONE);
            self.accountability
                .write()
                .unwrap()
                .record_pre_outcome(&analysis.prediction, ref_px);
            let _ = self.store.insert_prediction(&StoredPrediction {
                prediction_id: analysis.prediction.prediction_id,
                symbol: sym.clone(),
                strategy_id: None,
                regime: analysis.regime.regime,
                predicted_direction: analysis
                    .prediction
                    .preferred_side
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "WAIT".into()),
                p_bullish: analysis.prediction.scenarios.bullish_continuation,
                p_sideways: analysis.prediction.scenarios.sideways_consolidation,
                p_bearish: analysis.prediction.scenarios.bearish_reversal,
                confidence: analysis.prediction.directional_confidence_0_100,
                uncertainty: analysis.prediction.uncertainty_score,
                horizon_secs: analysis.prediction.estimated_horizon_secs,
                entry_ref_price: ref_px,
                created_at: Utc::now(),
                resolved_at: None,
                actual_outcome: None,
                brier_score: None,
                realized_r: None,
            });

            // 1. Check if a deferred PullbackWatchlist setup triggered on closed-bar retest + resumption
            let triggered_pullback = self.pullback_watchlist.write().unwrap().try_trigger_for_symbol(
                &sym,
                &m5_candles,
                &analysis.features,
                &analysis.structure,
                &analysis.order_flow,
                &analysis.regime,
                Utc::now(),
            );

            let ctx = StrategyContext {
                symbol: &sym,
                features: &analysis.features,
                structure: &analysis.structure,
                flow: &analysis.order_flow,
                derivs: &analysis.derivatives,
                liquidity: &analysis.liquidity,
                regime: &analysis.regime,
                prediction: &analysis.prediction,
                signal_half_life_secs: self.config.risk.signal_half_life_secs,
            };
            let signal = triggered_pullback
                .or_else(|| self.strategies.iter().find_map(|s| s.evaluate(&ctx)));
            let timing = signal.as_ref().map(|sig| {
                evaluate_entry_timing(
                    sig,
                    &analysis.features,
                    &analysis.structure,
                    &analysis.order_flow,
                    &analysis.regime,
                    Utc::now(),
                    sig.max_z_overextension,
                )
            });

            // Persist valid WaitForPullback setups into Stateful PullbackWatchlist instead of discarding!
            if let (Some(sig), Some(t)) = (signal.as_ref(), timing.as_ref()) {
                if t.verdict == EntryTimingVerdict::WaitForPullback {
                    self.pullback_watchlist
                        .write()
                        .unwrap()
                        .enqueue_from_wait(sig, t, Utc::now());
                }
            }

            let tp_plan = signal.as_ref().map(|sig| {
                build_predictive_tp_plan(
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    sig.side,
                    &analysis.features,
                    &analysis.structure,
                    &analysis.liquidity,
                )
            });
            let est_rr = tp_plan
                .as_ref()
                .map(|p| p.expected_rr)
                .unwrap_or(Decimal::ZERO);

            let mode = self.risk.read().unwrap().mode();
            let dec = {
                let learning = self.learning.read().unwrap();
                evaluate_entry_decision(
                    &sym,
                    mode,
                    &self.config.risk,
                    signal.as_ref(),
                    timing.as_ref(),
                    &analysis.prediction,
                    &analysis.liquidity,
                    &learning,
                    est_rr,
                    analysis.derivatives.funding_rate_bps,
                    self.config.exchange.taker_fee_bps.to_f64().unwrap_or(5.0),
                )
            };

            let _ = self.store.insert_decision_log(&DecisionLogRecord {
                decision_id: dec.decision_id,
                symbol: sym.clone(),
                action: format!("{:?}", dec.action),
                reason_code: dec.reason_code.clone(),
                explanation: dec.explanation.clone(),
                evidence_json: dec.attribution.clone(),
                created_at: dec.decided_at,
            });

            if matches!(dec.action, TradeAction::Wait) {
                continue;
            }

            let Some(sig) = signal else { continue };
            let Some(mut plan) = tp_plan else { continue };
            let Some(thesis) = dec.thesis else { continue };

            let spec = self
                .specs
                .read()
                .unwrap()
                .get(&sym)
                .cloned()
                .unwrap_or_else(|| ContractSpec::default_usdt_perp(sym.as_str()));

            let win_prob = match sig.side {
                domain::Side::Long => analysis.prediction.scenarios.bullish_continuation,
                domain::Side::Short => analysis.prediction.scenarios.bearish_reversal,
            };
            let forecast_vol = analysis
                .features
                .garch_volatility
                .max(analysis.features.yang_zhang_volatility)
                .max(analysis.features.ewma_volatility);
            let kelly_ctx = KellyVolContext::quarter_kelly(
                win_prob,
                plan.expected_rr.to_f64().unwrap_or(1.8),
                forecast_vol,
            );
            let approval = {
                let risk = self.risk.read().unwrap();
                let book = self.portfolio.read().unwrap();
                risk.approve_entry_with_kelly(
                    &sym,
                    sig.side,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    analysis.features.atr_pct,
                    &spec,
                    &book,
                    &marks,
                    Some(kelly_ctx),
                )
            };

            if !approval.approved {
                let _ = self.store.insert_decision_log(&DecisionLogRecord {
                    decision_id: Uuid::new_v4(),
                    symbol: sym.clone(),
                    action: "Wait".into(),
                    reason_code: "RISK_GATEWAY_REJECTED".into(),
                    explanation: approval.rejection_reason.unwrap_or_default(),
                    evidence_json: serde_json::json!({ "mode": approval.mode }),
                    created_at: Utc::now(),
                });
                continue;
            }

            let Some(sizing) = approval.sizing else { continue };

            // In Shadow mode, evaluate and record simulated signal on REAL live market data without placing live orders
            if self.config.engine.mode == domain::ExecutionMode::Shadow {
                let note = format!(
                    "SHADOW SIGNAL: {} {} qty={} lev={}x entry={} sl={} (tier={:?}, partial={:?}, RR={})",
                    sym,
                    sig.side,
                    sizing.quantity,
                    sizing.leverage,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    sizing.capital_tier,
                    sizing.partial_exit_mode,
                    plan.expected_rr
                );
                info!(symbol = %sym, side = %sig.side, "{note}");
                let _ = self.store.insert_decision_log(&DecisionLogRecord {
                    decision_id: Uuid::new_v4(),
                    symbol: sym.clone(),
                    action: "ShadowEnter".into(),
                    reason_code: "SHADOW_SIGNAL_SIMULATED".into(),
                    explanation: note.clone(),
                    evidence_json: serde_json::json!({
                        "side": sig.side,
                        "strategy_id": sig.strategy_id,
                        "entry": sig.entry_price,
                        "sl": sig.suggested_hard_sl,
                        "qty": sizing.quantity,
                        "notional": sizing.notional_usdt,
                        "leverage": sizing.leverage,
                        "tier": sizing.capital_tier,
                        "partial_mode": sizing.partial_exit_mode
                    }),
                    created_at: Utc::now(),
                });
                self.notifications.emit("SHADOW_SETUP", sym.clone(), None, note);
                continue;
            }

            // Smart Maker Post-Only (GTX) vs Taker Market routing (market-microstructure-traditional skill)
            let routing = decide_entry_order_routing(
                &sig.strategy_id,
                analysis.liquidity.spread_bps,
                analysis.features.atr_pct,
                analysis.regime.shock_detected,
            );
            let key = format!("ent_{}_{}", sym, Uuid::new_v4().simple());
            match self
                .execution
                .execute_entry_with_hard_sl(
                    &sym,
                    sig.side,
                    sizing.quantity,
                    sizing.leverage,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    &spec,
                    &key,
                    routing.prefer_maker_limit,
                )
                .await
            {
                Ok(rep) if !rep.emergency_closed_due_to_sl_failure && rep.fill.filled_qty > Decimal::ZERO => {
                    let fee_rate_bps = if routing.prefer_maker_limit {
                        self.config.exchange.maker_fee_bps
                    } else {
                        self.config.exchange.taker_fee_bps
                    };
                    let effective_entry_fee = if rep.fill.fee_usdt > Decimal::ZERO {
                        rep.fill.fee_usdt
                    } else {
                        ((rep.fill.filled_qty * rep.fill.avg_price) * fee_rate_bps
                            / Decimal::new(10_000, 0))
                        .round_dp(6)
                    };
                    let rounded_hard_sl = spec.round_price(sig.suggested_hard_sl);
                    // Adapt TP partial schedule (1-stage 100% / 2-stage 50/50% / 3-stage 40/35/25%)
                    // strictly to actual filled notional vs Binance min_notional!
                    adapt_tp_plan_for_notional(
                        &mut plan,
                        rep.fill.avg_price,
                        rounded_hard_sl,
                        rep.fill.filled_qty * rep.fill.avg_price,
                        spec.min_notional,
                    );
                    let mut pos = PositionLifecycleFsm::open_position(
                        sym.clone(),
                        sig.side,
                        sig.strategy_id,
                        rep.fill.avg_price,
                        rep.fill.filled_qty,
                        sizing.leverage,
                        rounded_hard_sl,
                        plan,
                        thesis,
                        effective_entry_fee,
                    );
                    pos.exchange_sl_order_id = rep.exchange_sl_order_id;
                    let _ = PositionLifecycleFsm::transition(&mut pos, domain::LifecycleStage::PreTp);
                    // Install P1 exchange-side Windfall TP Ceiling (TAKE_PROFIT_MARKET reduceOnly)
                    // to catch ultra-fast (<500ms) parabolic wicks directly on Binance servers!
                    let _ = self
                        .execution
                        .install_or_replace_windfall_tp_ceiling(&mut pos, &spec, "init")
                        .await;
                    let _ = self.store.upsert_position(&pos);
                    self.portfolio.write().unwrap().register_open_position(pos.clone());

                    let setup_msg = NotificationService::format_setup_report(
                        &pos,
                        &self.config.risk,
                        analysis.regime.regime,
                        analysis.prediction.directional_confidence_0_100,
                        &format!("{} [routing={}]", sig.rationale, routing.reason),
                    );
                    self.notifications
                        .emit("SETUP", sym.clone(), Some(pos.position_id), setup_msg);
                    self.bus.publish(EngineEvent::PositionOpened(pos));
                }
                Ok(rep) if rep.emergency_closed_due_to_sl_failure => {
                    // Hard SL could not be installed and the position was
                    // emergency-closed. Halt new entries via self-healing so
                    // the scan cannot re-enter the same setup every cycle
                    // and bleed fees (observed 2026-12-18: 22 cycles/min).
                    error!(symbol = %sym, "Emergency close due to Hard SL failure; halting entries");
                    let mut healing = self.self_healing.write().unwrap();
                    let mut risk = self.risk.write().unwrap();
                    let mut md = self.market_data.write().unwrap();
                    healing.handle_trigger(
                        HealingTrigger::ExchangeApiFailure {
                            consecutive_errors: 3,
                            detail: "Hard SL placement failed; emergency close executed".into(),
                        },
                        &mut risk,
                        &mut md,
                        &self.store,
                        Some(&self.parquet),
                        &self.metrics,
                    );
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    error!(symbol = %sym, error = %e, "Entry execution failed");
                    let mut healing = self.self_healing.write().unwrap();
                    let mut risk = self.risk.write().unwrap();
                    let mut md = self.market_data.write().unwrap();
                    healing.handle_trigger(
                        HealingTrigger::ExchangeApiFailure {
                            consecutive_errors: 1,
                            detail: e.to_string(),
                        },
                        &mut risk,
                        &mut md,
                        &self.store,
                        Some(&self.parquet),
                        &self.metrics,
                    );
                }
            }
        }
        Ok(())
    }

    pub fn collect_mark_prices(&self) -> HashMap<Symbol, Decimal> {
        let md = self.market_data.read().unwrap();
        let mut out = HashMap::new();
        for sym in md.all_symbols() {
            if let Some(px) = md.get(&sym).and_then(|s| s.latest_price()) {
                out.insert(sym, px);
            }
        }
        out
    }

    pub fn portfolio_snapshot(&self) -> PortfolioRiskSnapshot {
        let marks = self.collect_mark_prices();
        self.portfolio.read().unwrap().snapshot(&marks)
    }

    pub fn active_positions(&self) -> Vec<Position> {
        self.portfolio
            .read()
            .unwrap()
            .open_positions
            .values()
            .cloned()
            .collect()
    }

    pub fn system_health(&self) -> SystemHealthReport {
        let res = self.resource_guardian.write().unwrap().sample();
        let sqlite_ok = self.store.health_check().is_ok();
        let clock_healthy = self.market_data.read().unwrap().is_clock_healthy();
        let risk = self.risk.read().unwrap();
        let (open_positions, equity_usdt) = {
            let book = self.portfolio.read().unwrap();
            (book.open_positions.len(), book.equity_usdt)
        };
        let capital_profile = resolve_capital_profile(equity_usdt, &self.config.risk);
        SystemHealthReport {
            healthy: sqlite_ok && clock_healthy && !risk.is_kill_switch_active(),
            engine_name: self.config.engine.name.clone(),
            execution_mode: self.config.engine.mode,
            operational_mode: risk.mode(),
            exchange_name: self.exchange.exchange_name().to_string(),
            kill_switch_active: risk.is_kill_switch_active(),
            sqlite_ok,
            clock_healthy,
            exchange_latency_ms: self.exchange.last_latency_ms(),
            resources: res,
            metrics: self.metrics.snapshot(),
            open_positions,
            capital_profile,
            ai_dependency: "NONE (100% code-driven Rust quant engine)",
            ai_token_cost: 0,
        }
    }

    /// Detects live external USDT deposits on Binance Futures while flat so the Capital Tier
    /// adapts automatically ($5/$6 -> $20 -> $300 -> $1,000 -> $10,000+) with ZERO restart!
    pub async fn sync_live_deposit_if_flat(&self) -> Option<AdaptiveCapitalProfile> {
        let bal = self.exchange.fetch_account_balance().await.ok()?;
        let mut book = self.portfolio.write().unwrap();
        if let Some(delta) = book.sync_external_deposit(bal.total_wallet_balance) {
            let profile = resolve_capital_profile(book.equity_usdt, &self.config.risk);
            info!(
                deposit_usdt = %delta,
                new_equity = %book.equity_usdt,
                tier = ?profile.tier,
                summary = %profile.summary,
                "Detected live deposit -> Capital Tier auto-adapted"
            );
            return Some(profile);
        }
        None
    }

    pub fn performance_summary(&self) -> PerformanceSummary {
        let trades = self.store.list_recent_trades(500).unwrap_or_default();
        let total = trades.len();
        let wins = trades.iter().filter(|t| t.net_pnl > Decimal::ZERO).count();
        let losses = trades.iter().filter(|t| t.net_pnl < Decimal::ZERO).count();
        let net_pnl: Decimal = trades.iter().map(|t| t.net_pnl).sum();
        let fees: Decimal = trades.iter().map(|t| t.fees).sum();
        let funding: Decimal = trades.iter().map(|t| t.funding).sum();
        let avg_r = if total > 0 {
            trades
                .iter()
                .map(|t| t.r_multiple.to_f64().unwrap_or(0.0))
                .sum::<f64>()
                / (total as f64)
        } else {
            0.0
        };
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
        let (pf, pf_status) = if gl > 1e-9 {
            (Some(gp / gl), backtesting::ProfitFactorStatus::Finite)
        } else if gp > 0.0 {
            (None, backtesting::ProfitFactorStatus::NoLosses)
        } else {
            (None, backtesting::ProfitFactorStatus::UndefinedZeroGross)
        };

        PerformanceSummary {
            total_trades: total,
            wins,
            losses,
            win_rate: if total > 0 { wins as f64 / total as f64 } else { 0.0 },
            total_net_pnl_usdt: net_pnl.round_dp(4),
            total_fees_usdt: fees.round_dp(4),
            total_funding_usdt: funding.round_dp(4),
            avg_r_multiple: avg_r,
            profit_factor: pf,
            profit_factor_status: pf_status,
            accountability: self.accountability.read().unwrap().report(),
        }
    }

    pub fn learning_summary(&self) -> AdaptiveLearningSummary {
        self.learning.read().unwrap().summary()
    }

    pub fn strategy_candidates(&self) -> Vec<StrategyCandidateRecord> {
        self.evolution.read().unwrap().list_records().to_vec()
    }

    pub fn recent_no_entry_diagnostics(&self, limit: usize) -> Vec<DecisionLogRecord> {
        self.store
            .list_recent_decisions(Some("Wait"), limit)
            .unwrap_or_default()
    }

    pub fn recent_notifications(&self, limit: usize) -> Vec<StoredNotification> {
        self.store.list_recent_notifications(limit).unwrap_or_default()
    }

    /// Runs an on-demand realistic backtest (used by OpenAPI `/api/v1/research/backtest` & CLI).
    pub fn run_ondemand_backtest(&self, symbol: &Symbol, days: u32) -> BacktestReport {
        let candles = {
            let md = self.market_data.read().unwrap();
            md.get(symbol)
                .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                .map(|b| b.as_vec())
                .filter(|v| v.len() >= 80)
                .unwrap_or_else(|| {
                    let bars = (days.clamp(3, 90) as usize * 12).clamp(120, 900);
                    generate_synthetic_candles(symbol.as_str(), Timeframe::M5, bars, 50_000.0, 0.0004, 0.004)
                })
        };
        let cfg = BacktestConfig {
            symbol: symbol.clone(),
            initial_equity_usdt: self.config.engine.initial_equity_usdt,
            cost_model: ExecutionCostModel::default(),
            warmup_bars: 30,
        };
        run_backtest(&candles, &cfg, &self.config.risk, None)
    }

    pub fn create_strategy_proposal(
        &self,
        strategy_id: String,
        target_version: i64,
        requested_by: String,
        rationale: String,
    ) -> Result<StrategyProposalRecord, DomainError> {
        let rec = StrategyProposalRecord {
            proposal_id: Uuid::new_v4(),
            strategy_id,
            target_version,
            requested_by,
            rationale,
            status: "PENDING_APPROVAL".into(),
            created_at: Utc::now(),
        };
        self.store.insert_strategy_proposal(&rec)?;
        Ok(rec)
    }

    /// O(1) Fast-Path check triggered on every WebSocket Trade / MarkPrice tick:
    /// wakes Position Guardian immediately (< 5 ms instead of waiting for the 500 ms timer)
    /// when a live tick crosses Hard SL, Active Trailing SL, TP1/TP2/TP3, or spikes >= 1.5R!
    pub fn should_trigger_fast_path_guardian(&self, symbol: &Symbol, live_price: Decimal) -> bool {
        let book = self.portfolio.read().unwrap();
        let Some(pos) = book.open_positions.get(symbol) else {
            return false;
        };
        if live_price <= Decimal::ZERO {
            return false;
        }
        let sl_crossed = match pos.side {
            domain::Side::Long => live_price <= pos.active_sl || live_price <= pos.hard_sl,
            domain::Side::Short => live_price >= pos.active_sl || live_price >= pos.hard_sl,
        };
        let tp_crossed = match pos.side {
            domain::Side::Long => {
                live_price >= pos.tp_plan.tp3_price
                    || (!pos.tp2_hit && live_price >= pos.tp_plan.tp2_price)
                    || (!pos.tp1_hit && live_price >= pos.tp_plan.tp1_price)
            }
            domain::Side::Short => {
                live_price <= pos.tp_plan.tp3_price
                    || (!pos.tp2_hit && live_price <= pos.tp_plan.tp2_price)
                    || (!pos.tp1_hit && live_price <= pos.tp_plan.tp1_price)
            }
        };
        let fast_windfall_jump =
            !pos.windfall_harvested && pos.unrealized_r(live_price) >= Decimal::new(15, 1);
        sl_crossed || tp_crossed || fast_windfall_jump
    }

    fn maybe_notify_fast_path(&self, symbol: &Symbol, live_price: Decimal) {
        if self.should_trigger_fast_path_guardian(symbol, live_price) {
            self.ws_fast_path_wakeups.fetch_add(1, Ordering::Relaxed);
            self.guardian_wakeup.notify_one();
        }
    }

    /// Ingests a parsed live Binance Futures WebSocket event into bounded in-memory state,
    /// quarantining and rebuilding any desynced order book automatically.
    pub async fn ingest_ws_message(&self, msg: BinanceWsMessage) {
        match msg {
            BinanceWsMessage::RawJson(val) => {
                if let Some(ev) = parse_binance_ws_payload(&val) {
                    self.metrics
                        .market_events_processed
                        .fetch_add(1, Ordering::Relaxed);
                    match ev {
                        ParsedBinanceStreamEvent::Candle(c) => {
                            let sym = c.symbol.clone();
                            let closed = c.is_closed;
                            let res = self.market_data.write().unwrap().push_candle(c.clone());
                            if res.is_ok() && closed {
                                self.bus.publish(EngineEvent::CandleClosed(c));
                            } else if let Err(e) = res {
                                warn!(symbol = %sym, error = %e, "Corrupt WS candle quarantined");
                            }
                        }
                        ParsedBinanceStreamEvent::Trade(t) => {
                            let sym = t.symbol.clone();
                            let px = t.price;
                            self.market_data.write().unwrap().push_trade(t.clone());
                            self.bus.publish(EngineEvent::TradeTick(t));
                            self.maybe_notify_fast_path(&sym, px);
                        }
                        ParsedBinanceStreamEvent::DepthSnapshot(snap) => {
                            self.market_data
                                .write()
                                .unwrap()
                                .set_order_book_snapshot(snap);
                        }
                        ParsedBinanceStreamEvent::DepthDelta(delta) => {
                            let sym = delta.symbol.clone();
                            let apply_res = self
                                .market_data
                                .write()
                                .unwrap()
                                .apply_order_book_delta(&delta);
                            if let Err(e) = apply_res {
                                // Debounce REST snapshot rebuilds to max 1x per 10s per symbol
                                // so desync bursts NEVER starve Binance REST rate-limit weight!
                                let now_ms = Utc::now().timestamp_millis();
                                let should_rebuild = {
                                    let mut map = self.last_book_rebuild_ms.write().unwrap();
                                    let last = map.get(&sym).copied().unwrap_or(0);
                                    if now_ms - last >= 10_000 {
                                        if map.len() >= 64 && !map.contains_key(&sym) {
                                            map.clear();
                                        }
                                        map.insert(sym.clone(), now_ms);
                                        true
                                    } else {
                                        false
                                    }
                                };
                                if should_rebuild {
                                    {
                                        let mut healing = self.self_healing.write().unwrap();
                                        let mut risk = self.risk.write().unwrap();
                                        let mut md = self.market_data.write().unwrap();
                                        healing.handle_trigger(
                                            HealingTrigger::CorruptOrDesyncData {
                                                symbol: sym.clone(),
                                                detail: e.to_string(),
                                            },
                                            &mut risk,
                                            &mut md,
                                            &self.store,
                                            Some(&self.parquet),
                                            &self.metrics,
                                        );
                                    }
                                    if let Ok(snap) = self.exchange.fetch_order_book(&sym, 20).await {
                                        self.market_data.write().unwrap().set_order_book_snapshot(snap);
                                    }
                                }
                            }
                        }
                        ParsedBinanceStreamEvent::Liquidation(liq) => {
                            self.market_data.write().unwrap().push_liquidation(liq.clone());
                            self.bus.publish(EngineEvent::LiquidationObserved(liq));
                        }
                        ParsedBinanceStreamEvent::MarkPrice {
                            symbol,
                            mark_price,
                            index_price,
                            funding_rate,
                            next_funding_ms,
                        } => {
                            use chrono::TimeZone;
                            let mut md = self.market_data.write().unwrap();
                            let prev_oi = md
                                .get(&symbol)
                                .and_then(|s| s.derivatives.latest())
                                .map(|d| (d.open_interest, d.open_interest_delta_pct, d.long_short_ratio))
                                .unwrap_or((Decimal::ZERO, 0.0, 1.0));
                            let basis_bps = if index_price > Decimal::ZERO {
                                ((mark_price - index_price) / index_price)
                                    .to_f64()
                                    .unwrap_or(0.0)
                                    * 10_000.0
                            } else {
                                0.0
                            };
                            let sym_for_fast_path = symbol.clone();
                            md.push_derivatives(DerivativesMetrics {
                                symbol,
                                mark_price,
                                index_price,
                                last_price: mark_price,
                                open_interest: prev_oi.0,
                                open_interest_delta_pct: prev_oi.1,
                                funding_rate,
                                next_funding_time: Utc
                                    .timestamp_millis_opt(next_funding_ms)
                                    .single()
                                    .unwrap_or_else(Utc::now),
                                long_short_ratio: prev_oi.2,
                                basis_bps,
                                timestamp: Utc::now(),
                            });
                            drop(md);
                            self.maybe_notify_fast_path(&sym_for_fast_path, mark_price);
                        }
                    }
                }
            }
            BinanceWsMessage::Disconnected { reason } => {
                let mut healing = self.self_healing.write().unwrap();
                let mut risk = self.risk.write().unwrap();
                let mut md = self.market_data.write().unwrap();
                healing.handle_trigger(
                    HealingTrigger::WebSocketDisconnected {
                        symbol: None,
                        reason,
                    },
                    &mut risk,
                    &mut md,
                    &self.store,
                    Some(&self.parquet),
                    &self.metrics,
                );
            }
            BinanceWsMessage::Reconnected { attempt } => {
                info!(attempt, "Binance WS reconnected -> refreshing snapshots");
                let syms: Vec<Symbol> = self
                    .config
                    .exchange
                    .universe
                    .iter()
                    .map(Symbol::new)
                    .collect();
                for sym in syms {
                    if let Ok(snap) = self.exchange.fetch_order_book(&sym, 20).await {
                        self.market_data.write().unwrap().set_order_book_snapshot(snap);
                    }
                }
            }
        }
    }

    /// Spawns the 24/7 headless background loops (P0-P1 Guardian, P3 Scanner, Reconciliation,
    /// Prediction Accountability Resolution, Live Binance WS Stream, and Resource Guardian).
    pub fn spawn_background_loops(self: &Arc<Self>) -> Vec<tokio::task::JoinHandle<()>> {
        let mut handles = Vec::new();

        // Loop 0: Live Binance Futures Combined WebSocket Stream (active in BOTH Live & Shadow modes!)
        if matches!(
            self.config.engine.mode,
            domain::ExecutionMode::Live | domain::ExecutionMode::Shadow
        ) {
            let mut streams = Vec::new();
            for s in self.config.exchange.universe.iter().take(10) {
                let lower = s.to_lowercase();
                streams.push(format!("{lower}@kline_5m"));
                streams.push(format!("{lower}@aggTrade"));
                // Use Partial Book Depth 20 @ 500ms (self-contained Top-20 snapshots:
                // ZERO `pu` sequence desyncs, ZERO REST rebuild storms, 5x lighter CPU on 2-core VPS!)
                streams.push(format!("{lower}@depth20@500ms"));
                streams.push(format!("{lower}@markPrice@1s"));
                streams.push(format!("{lower}@forceOrder"));
            }
            if !streams.is_empty() {
                let (ws_tx, mut ws_rx) = tokio::sync::mpsc::channel(2048);
                handles.push(BinanceFuturesAdapter::spawn_combined_stream(
                    self.config.exchange.active_ws_url().to_string(),
                    streams,
                    ws_tx,
                ));
                let rt = Arc::clone(self);
                handles.push(tokio::spawn(async move {
                    while let Some(msg) = ws_rx.recv().await {
                        rt.ingest_ws_message(msg).await;
                    }
                }));
            }
        }

        // Loop 1: Real-Time Position Guardian (P0/P1/P2) with Event-Driven WS Fast-Path Wakeup
        {
            let rt = Arc::clone(self);
            let interval_ms = rt.config.engine.position_guardian_interval_ms.max(200);
            handles.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
                let mut last_run = Instant::now() - Duration::from_secs(1);
                loop {
                    tokio::select! {
                        _ = ticker.tick() => {},
                        _ = rt.guardian_wakeup.notified() => {
                            // 50ms debounce floor prevents CPU spin during 100+ ticks/sec spikes on 2-core VPS
                            let elapsed = last_run.elapsed();
                            if elapsed < Duration::from_millis(50) {
                                tokio::time::sleep(Duration::from_millis(50) - elapsed).await;
                            }
                        }
                    }
                    last_run = Instant::now();
                    if let Err(e) = rt.run_position_guardian_tick().await {
                        warn!(error = %e, "Position guardian tick error");
                    }
                }
            }));
        }

        // Loop 2: Hierarchical Market Scanner & Entry Engine (P3/P4)
        {
            let rt = Arc::clone(self);
            let interval_ms = rt.config.engine.scan_interval_ms.max(1000);
            handles.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
                loop {
                    ticker.tick().await;
                    if let Err(e) = rt.run_entry_scan_cycle().await {
                        warn!(error = %e, "Entry scan cycle error");
                    }
                }
            }));
        }

        // Loop 3: Periodic Exchange Reconciliation, Clock Sync, Accountability Resolution & Resource Self-Healing (P1)
        {
            let rt = Arc::clone(self);
            let interval_secs = rt.config.engine.reconciliation_interval_secs.max(10);
            handles.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
                let mut loop_ticks: u64 = 0;
                loop {
                    ticker.tick().await;
                    loop_ticks = loop_ticks.wrapping_add(1);

                    // Re-sync Binance Futures server clock offset every ~10 ticks (~3 min)
                    // so 24/7 VPS uptime never drifts into Binance -1021 timestamp rejections!
                    if loop_ticks.is_multiple_of(10) {
                        if let Ok(server_ms) = rt.exchange.fetch_server_time_ms().await {
                            let drift = server_ms - Utc::now().timestamp_millis();
                            rt.market_data.write().unwrap().update_clock_drift_ms(drift);
                        }
                    }

                    // Resolve due pre-outcome predictions for live Brier Score & Reliability Calibration
                    let marks = rt.collect_mark_prices();
                    let now = Utc::now();
                    {
                        let mut acc = rt.accountability.write().unwrap();
                        for (sym, px) in &marks {
                            acc.resolve_due(sym, *px, now);
                        }
                    }

                    let res = rt.resource_guardian.write().unwrap().sample();
                    {
                        let mut healing = rt.self_healing.write().unwrap();
                        let mut risk = rt.risk.write().unwrap();
                        let mut md = rt.market_data.write().unwrap();
                        let _ = healing.evaluate_resource_health(
                            &res,
                            &mut risk,
                            &mut md,
                            &rt.store,
                            Some(&rt.parquet),
                            &rt.metrics,
                        );
                    }
                    if rt.config.engine.mode != domain::ExecutionMode::Shadow {
                        if let Err(e) = rt.run_reconciliation().await {
                            warn!(error = %e, "Periodic reconciliation error");
                        }
                        let _ = rt.sync_live_deposit_if_flat().await;
                    }
                }
            }));
        }

        handles
    }
}
