pub mod momentum_wiring;
pub mod observatory;
pub mod phone;
pub mod shadow_fixture;
pub mod setup_guard;
pub mod trend_ranker;
pub mod ws_pool;
pub use observatory::*;
pub use setup_guard::*;
pub use ws_pool::*;

use accountability::{AccountabilityReport, PredictionAccountabilityEngine};
use adaptive_learning::{AdaptiveLearningEngine, AdaptiveLearningSummary, TradingSession};
use backtesting::{run_backtest, BacktestConfig, BacktestReport};
use capital_management::{
    check_sizing_feasibility, effective_risk_cap, resolve_capital_profile, AdaptiveCapitalProfile,
    CachedFeasibilityRejection, CapitalTier, FeasibilityCache, FeasibilityInputs, KellyVolContext,
    RiskCapContext,
};
use chrono::{Datelike, DateTime, Utc};
use counterfactual::{actual_fee_r_cost, evaluate_counterfactual, post_entry_candles};
use decision::ranking::{ev_gate, MomentumStage as RankingStage, RankingInputs};
use decision::{evaluate_entry_decision_full, TradeAction};
use derivatives::{analyze_derivatives_with_history, DerivativesAnalysis};
use domain::{
    ContractSpec, ContractStatus, DerivativesMetrics, DomainError, EngineConfig, OperationalMode,
    Position, PriorityLevel, Symbol, Timeframe,
};
use entry_intelligence::{evaluate_entry_timing, EntryTimingVerdict, PullbackWatchlist};
use event_bus::{EngineEvent, EventBus};
use exchange_adapter::{
    parse_binance_ws_payload, BinanceFuturesAdapter, BinanceUserDataEvent, BinanceWsMessage,
    ExchangeAdapter, ParsedBinanceStreamEvent, WsControlCmd,
};
use execution::protection::{evaluate_close, CloseOutcome};
use execution::{decide_entry_order_routing, ExecutionEngine};
use exit_intelligence::{
    adapt_tp_plan_for_notional, build_predictive_tp_plan, compute_plan_net_ev_r,
    evaluate_dynamic_exit_tuned, evaluate_trade_thesis, ExitAction,
};
use liquidity::{analyze_liquidity_for_notional, LiquidityAnalysis};
use market_data::MarketDataStore;
use market_structure::{analyze_market_structure, StructureAnalysis};
use notification::NotificationService;
use observability::feedback::NoTradeReason as ObsNoTradeReason;
use observability::{InternalMetrics, MetricsSnapshot};
use opportunity::{
    is_excluded_stable_or_fiat_pair, HierarchicalScanner, MarketBreadthContext, OpportunityInput,
    RankedOpportunity,
};
use order_flow::{analyze_order_flow, OrderFlowAnalysis};
use persistence::{
    DecisionLogRecord, ParquetHistoricalStore, SqliteStore, StoredCounterfactual,
    StoredNotification, StoredPrediction, StrategyProposalRecord,
};
use portfolio::{PersistedRiskState, PortfolioBook, PortfolioRiskSnapshot};
use position::PositionLifecycleFsm;
use prediction::{generate_prediction, MultiScenarioPrediction};
use profit_protection::evaluate_profit_protection_tuned;
use quantitative::{compute_shared_features, SharedQuantFeatures};
use reconciliation::{ReconciliationEngine, ReconciliationReport};
use regime::{
    assess_regime, compute_cross_asset_alpha, compute_cross_asset_correlation,
    CrossAssetAlphaContext, RegimeAssessment,
};
use resource_guardian::{ResourceGuardian, ResourceSnapshot, ThrottleDecision};
use risk::RiskGateway;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use self_healing::{HealingTrigger, SelfHealingCoordinator};
use serde::{Deserialize, Serialize};
use simulation::{generate_synthetic_candles, ExecutionCostModel};
use statistics::ewma_ledoit_wolf_covariance;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use strategy::{
    build_strategy_suite_with_overrides, evaluate_strategy_suite_adaptive,
    is_range_or_reversal_strategy, QuantStrategy, StrategyContext,
};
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
    /// Real-time Cross-Asset Rolling OLS Beta & Idiosyncratic Residual Alpha vs BTCUSDT.
    #[serde(default)]
    pub alpha_vs_btc: CrossAssetAlphaContext,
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
    pub strategies: RwLock<Vec<Box<dyn QuantStrategy>>>,
    pub specs: RwLock<HashMap<Symbol, ContractSpec>>,
    pub last_reconciliation: RwLock<Option<ReconciliationReport>>,
    pub pullback_watchlist: RwLock<PullbackWatchlist>,
    pub last_breadth: RwLock<MarketBreadthContext>,
    pub latest_funnel: RwLock<ScannerFunnelSummary>,
    pub latest_cycle: RwLock<Option<PipelineCycleTrace>>,
    pub recent_cycles: RwLock<VecDeque<PipelineCycleSummary>>,
    pub live_feed: RwLock<VecDeque<LiveEventFeedItem>>,
    cycle_counter: AtomicU64,
    feed_seq: AtomicU64,
    pub guardian_wakeup: Arc<Notify>,
    pub ws_fast_path_wakeups: Arc<AtomicU64>,
    last_book_rebuild_ms: RwLock<HashMap<Symbol, i64>>,
    symbol_cooldowns: RwLock<HashMap<Symbol, (DateTime<Utc>, String)>>,
    ws_cmd_tx: RwLock<Option<tokio::sync::mpsc::Sender<WsControlCmd>>>,
    /// Authoritative Dynamic WebSocket Subscription Pool Manager (max 100 symbols = 600 streams,
    /// 5-minute grace period before unsubscribing departed candidates, open positions & BTCUSDT pinned).
    ws_pool: RwLock<DynamicWsPoolManager>,
    /// Legacy rotating pool set kept solely for backward-compatible `sync_rotating_top_ws_pool` callers.
    rotating_ws_pool: RwLock<BTreeSet<String>>,
    /// True once Binance Futures combined WS is connected and streaming (false after disconnect until reconnect).
    ws_connected: AtomicBool,
    /// Rolling 60-second timestamps of symbol REST refreshes (`refresh_symbol_data`) for Observatory metrics.
    rest_refresh_timestamps: RwLock<VecDeque<DateTime<Utc>>>,
    /// 25-second 24h ticker cache in Live/Shadow mode (cuts `/fapi/v1/ticker/24hr` weight by >80%).
    cached_tickers_24h: RwLock<Option<(DateTime<Utc>, Vec<domain::Ticker24h>)>>,
    /// Per-symbol `(last_h1_refresh_ms, last_deriv_refresh_ms)` for incremental REST weight savings.
    symbol_refresh_timestamps: RwLock<HashMap<Symbol, (i64, i64)>>,
    started_at: DateTime<Utc>,
    last_daily_recap_ordinal: AtomicU64,
    insufficient_capital_notified: AtomicBool,
    /// Per-symbol + setup-fingerprint stale/min-notional cooldown backoff, TTL & throttled log guard (Tasks B1-B3).
    pub setup_guard: RwLock<SetupGuardManager>,
    /// Shadow-only 6h re-entry sequence & outcome tracker (Task B5 — NEVER blocks entries!).
    pub reentry_shadow: RwLock<ReentryShadowTracker>,
    last_contract_specs_refresh_ms: AtomicI64,
    last_deriv_oi_refresh_ms: AtomicI64,
    last_retention_prune_ms: AtomicI64,
    /// Guardian + reconciliation lock (protection path; never queued behind entry scans).
    guardian_lock: AsyncMutex<()>,
    /// Entry-scan lock (discovery/evaluation/tournament).
    scan_lock: AsyncMutex<()>,
    last_scan_cycle_ms: AtomicI64,
    last_guardian_tick_ms: AtomicI64,
    last_ws_frame_ms: AtomicI64,
    /// Persisted drawdown anchors (`drawdown_anchors_v1`); merged on
    /// bootstrap balance sync, never reset to current balance.
    pub drawdown_anchors: RwLock<domain::DrawdownAnchors>,
    /// Per-(symbol, side, setup) sizing-feasibility rejection cache.
    feasibility_cache: RwLock<FeasibilityCache>,
    /// Latest momentum classification per deep-scanned symbol (stage,
    /// momentum side, velocity_atr, extension_atr) for tournament/mix.
    momentum_cache: RwLock<HashMap<Symbol, MomentumSnapshot>>,
    /// Last cycle each symbol occupied a momentum funnel slot (rotation lane).
    funnel_last_selected: RwLock<HashMap<String, u64>>,
    funnel_cycle: AtomicU64,
    /// Liquid one-way movers of the latest scan, strongest first.
    trend_lane: RwLock<Vec<Symbol>>,
    /// Breakout bar (close ms) already acted on per symbol: one attempt per signal.
    trend_taken: RwLock<HashMap<Symbol, i64>>,
    /// Hour of the current trend sweep and the fetch attempts per symbol
    /// (`TREND_SWEEP_DONE` = bars loaded).
    trend_sweep: RwLock<(i64, HashMap<Symbol, u8>)>,
    /// When set, the learned ranker chooses the breakouts instead of the fixed rule.
    trend_ranker: std::sync::OnceLock<Arc<trend_ranker::TrendRanker>>,
    /// Serializes "send entry + register position" against reconciliation,
    /// which snapshots and later overwrites the portfolio. Lock order:
    /// entry_book_lock, then guardian_lock.
    entry_book_lock: AsyncMutex<()>,
    /// Consecutive failed entries per symbol, for escalating cooldowns.
    entry_failures: RwLock<HashMap<Symbol, (u32, DateTime<Utc>)>>,
    /// Entries flattened because the hard SL could not be installed.
    sl_install_failures: RwLock<Vec<DateTime<Utc>>>,
    /// Failed trailing-SL replacements per symbol: (count, next attempt).
    sl_replace_backoff: RwLock<HashMap<Symbol, (u32, DateTime<Utc>)>>,
    /// Virtual positions: next funding time and its rate, per symbol.
    virtual_funding: RwLock<HashMap<Symbol, (DateTime<Utc>, Decimal)>>,
    /// Last persisted shadow decision per (symbol|side|strategy) key,
    /// epoch secs. Bounds decision_logs growth during shadow soak:
    /// a repeated would-be entry persists at most once per window.
    shadow_last_persisted: RwLock<HashMap<String, i64>>,
    /// Shadow fixture positive-control state (one injection per run;
    /// only active when shadow_fixture_injection_enabled, which config
    /// validation restricts to shadow_mode + momentum on).
    shadow_fixture: RwLock<shadow_fixture::ShadowFixtureState>,
}

/// Cached momentum classification for one symbol (runtime wiring).
#[derive(Debug, Clone, Copy)]
pub struct MomentumSnapshot {
    pub class: momentum::MomentumClass,
    pub side: Option<domain::Side>,
    pub velocity_atr: f64,
    pub extension_atr: f64,
}

/// TradFi scan gate: restricted contracts are skipped unless the operator
/// explicitly enabled them in config (signed agreement is then assumed).
pub fn tradfi_scan_blocked(requires_tradfi_agreement: bool, allow_tradfi_perpetuals: bool) -> bool {
    requires_tradfi_agreement && !allow_tradfi_perpetuals
}

/// Scan-stage eligibility filter, applied before deep analysis AND
/// before tournament evaluation (watchlist symbols bypass the deep
/// scan, so both stages must check). Returns a block reason code:
/// - `CONTRACT_SPEC_MISSING`: specs are loaded from exchangeInfo but
///   this symbol has none — contracts the account cannot trade (e.g.
///   TradFi perps without a signed agreement, excluded from specs
///   when allow_tradfi_perpetuals=false) look exactly like this.
///   Previously such symbols (SOXX-like) fell through with a default
///   spec and reached the tournament.
/// - `TRADFI_AGREEMENT_REQUIRED`: spec requires a signed TradFi
///   agreement and the operator has not enabled TradFi perps.
/// - `CONTRACT_NOT_TRADING`: halted/maintenance/pending delisting.
/// - `MIN_NOTIONAL_EXCEEDS_TIER_CAP`: contract min_notional exceeds
///   the account tier's max affordable notional, so sizing can never
///   succeed at this equity; do not waste a tournament slot.
pub fn scan_candidate_block_reason(
    spec: Option<&ContractSpec>,
    specs_loaded: bool,
    allow_tradfi_perpetuals: bool,
    max_affordable_notional_usdt: Decimal,
) -> Option<&'static str> {
    match spec {
        None => {
            if specs_loaded {
                Some("CONTRACT_SPEC_MISSING")
            } else {
                None
            }
        }
        Some(sp) => {
            if tradfi_scan_blocked(sp.requires_tradfi_agreement, allow_tradfi_perpetuals) {
                Some("TRADFI_AGREEMENT_REQUIRED")
            } else if sp.status != ContractStatus::Trading {
                Some("CONTRACT_NOT_TRADING")
            } else if sp.min_notional > max_affordable_notional_usdt {
                Some("MIN_NOTIONAL_EXCEEDS_TIER_CAP")
            } else {
                None
            }
        }
    }
}

/// Fetch attempts per pair and hour in the trend sweep, and the "loaded" mark.
const TREND_SWEEP_MAX_TRIES: u8 = 3;
const TREND_SWEEP_DONE: u8 = u8::MAX;

/// TRUE shadow gate: when `shadow_mode` is on, NO entry execution is
/// allowed for any strategy family (legacy, pullback, momentum).
/// Returns the block reason code, or None when execution may proceed.
/// Applied at the single tournament execution choke point, before both
/// the Shadow-virtual and live order paths. Protection of existing
/// positions never passes through this gate.
pub fn shadow_entry_block_reason(shadow_mode: bool) -> Option<&'static str> {
    if shadow_mode { Some("SHADOW_MODE_ENTRY_BLOCKED") } else { None }
}

/// Minimum seconds between persisted shadow decisions for the same
/// (symbol, side, strategy): one analyzable record per signal
/// half-life window instead of one per 5s scan cycle.
pub const SHADOW_PERSIST_WINDOW_SECS: i64 = 900;

/// Finalize/cancel-all is allowed only when the fill covers the remaining
/// quantity (within one lot) or a flat re-query proves the exchange
/// position is gone despite a partial reported fill. A no-fill is never
/// finalized here (reconciliation owns exchange-side closes).
pub fn close_may_finalize(outcome: &CloseOutcome, exchange_flat: Option<bool>) -> bool {
    match outcome {
        CloseOutcome::FullyClosed => true,
        CloseOutcome::PartiallyClosed { .. } | CloseOutcome::Overfilled { .. } => {
            exchange_flat == Some(true)
        }
        CloseOutcome::NoFill => false,
    }
}

/// After a failed `replace_protective_sl`: if the exchange SL id changed,
/// the new SL verified resting and only the old-cancel failed, so the
/// attempted price stands; otherwise the old SL is still the protection
/// and `active_sl` must revert to the pre-attempt price.
pub fn sl_price_after_replace_error(
    old_sl_id: &Option<String>,
    current_sl_id: &Option<String>,
    revert_price: Decimal,
    attempted_price: Decimal,
) -> Decimal {
    if current_sl_id.is_some() && current_sl_id != old_sl_id {
        attempted_price
    } else {
        revert_price
    }
}

/// Merge a bootstrap balance into persisted anchors and return the
/// (peak, day, week) anchors to apply to the portfolio book. Peak/day/
/// week are never reset to the current balance except on calendar roll.
pub fn merge_bootstrap_anchors(
    anchors: &mut domain::DrawdownAnchors,
    balance: Decimal,
    now: DateTime<Utc>,
) -> (Decimal, Decimal, Decimal) {
    anchors.merge_balance(balance, Decimal::ZERO, now);
    (
        anchors.peak_equity_usdt,
        anchors.day_start_equity_usdt,
        anchors.week_start_equity_usdt,
    )
}

/// Map momentum class to the decision-ranking stage.
pub fn ranking_stage(class: momentum::MomentumClass) -> RankingStage {
    match class {
        momentum::MomentumClass::Early => RankingStage::Early,
        momentum::MomentumClass::Established => RankingStage::Established,
        momentum::MomentumClass::Exhausted => RankingStage::Exhausted,
        momentum::MomentumClass::None => RankingStage::Unknown,
    }
}

/// Tournament stage multiplier. Exhausted aligned with the trade side is
/// blocked before this; exhausted counter-trend (reversal) stays neutral
/// instead of the crate's 0.0 no-chase factor.
pub fn stage_tournament_multiplier(class: momentum::MomentumClass, aligned: bool) -> f64 {
    match class {
        momentum::MomentumClass::Early => 1.10,
        momentum::MomentumClass::Established => 1.15,
        momentum::MomentumClass::Exhausted => {
            if aligned {
                0.20
            } else {
                1.0
            }
        }
        momentum::MomentumClass::None => 0.85,
    }
}

/// Order ranked symbols so at least `min_ignition` ignition-lane symbols
/// are inside the evaluated set (anti-starvation), preserving ranked
/// order otherwise. Lanes come from the caller.
pub fn evaluated_mix_order(
    ranked: &[(String, momentum::discovery::Lane)],
    evaluated_size: usize,
    min_ignition: usize,
) -> Vec<String> {
    let selection: Vec<momentum::discovery::FunnelSelection> = ranked
        .iter()
        .map(|(symbol, lane)| momentum::discovery::FunnelSelection {
            symbol: symbol.clone(),
            lane: *lane,
        })
        .collect();
    let symbols: Vec<String> = ranked.iter().map(|(s, _)| s.clone()).collect();
    momentum::discovery::select_evaluated_mix(&selection, &symbols, evaluated_size, min_ignition)
}

/// Interval between exchangeInfo refreshes.
const CONTRACT_SPECS_REFRESH_MS: i64 = 6 * 3_600_000;

/// Errors that say something about the exchange or account as a whole.
/// Order-specific rejections (bad quantity, margin, state conflict) only
/// cool the symbol down.
fn entry_error_is_systemic(e: &DomainError) -> bool {
    use execution::protection::{classify_error, ErrorClass};
    e.to_string().contains("-2015")
        || matches!(
            classify_error(e),
            ErrorClass::Transient | ErrorClass::Ambiguous | ErrorClass::RateLimited
        )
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
        let execution = Arc::new(ExecutionEngine::new_with_protection(
            exchange.clone(),
            store.clone(),
            metrics.clone(),
            config.engine.max_network_latency_ms,
            config.exchange.use_exchange_side_hard_sl,
            config.protection.clone(),
        ));
        let reconciliation = Arc::new(ReconciliationEngine::new(
            exchange.clone(),
            store.clone(),
            execution.clone(),
            metrics.clone(),
        ));
        let notifications = Arc::new(NotificationService::new_with_channels(
            store.clone(),
            config.notification.webhook_url.clone(),
            config.notification.telegram_bot_token.clone(),
            config.notification.telegram_chat_id.clone(),
            config.notification.enabled,
        ));

        let market_data = MarketDataStore::new(
            config.scanner.ring_buffer_candles,
            config.scanner.ring_buffer_trades,
            config.scanner.ring_buffer_snapshots,
            config.engine.stale_data_max_age_ms,
            config.engine.max_clock_drift_ms,
        );

        let now = Utc::now();
        let mut portfolio = PortfolioBook::new(config.engine.initial_equity_usdt);
        portfolio.set_streak_decay_policy(
            config.risk.losing_streak_decay_secs,
            config.risk.losing_streak_decay_floor,
        );
        if let Ok(Some(raw_risk)) = store.get_system_state("portfolio_risk_state") {
            if let Ok(persisted) = serde_json::from_str::<PersistedRiskState>(&raw_risk) {
                portfolio.restore_persisted_state(&persisted, now);
            }
        }
        // Drawdown anchors: persisted `drawdown_anchors_v1` wins; fall back
        // to the restored portfolio anchors so a first run after upgrade
        // does not reset peak/day/week to initial equity.
        let drawdown_anchors = match store.get_system_state(domain::DRAWDOWN_ANCHORS_STATE_KEY) {
            Ok(Some(raw)) => match domain::DrawdownAnchors::from_json(&raw) {
                Ok(a) => a,
                Err(e) => {
                    error!(error = %e, "Persisted drawdown_anchors_v1 unparseable; seeding from portfolio anchors");
                    domain::DrawdownAnchors {
                        peak_equity_usdt: portfolio.peak_equity_usdt,
                        day_start_equity_usdt: portfolio.day_start_equity_usdt,
                        week_start_equity_usdt: portfolio.week_start_equity_usdt,
                        day_key: domain::DrawdownAnchors::day_key(now),
                        week_key: domain::DrawdownAnchors::week_key(now),
                        updated_at: now,
                    }
                }
            },
            _ => domain::DrawdownAnchors {
                peak_equity_usdt: portfolio.peak_equity_usdt,
                day_start_equity_usdt: portfolio.day_start_equity_usdt,
                week_start_equity_usdt: portfolio.week_start_equity_usdt,
                day_key: domain::DrawdownAnchors::day_key(now),
                week_key: domain::DrawdownAnchors::week_key(now),
                updated_at: now,
            },
        };
        // Anchors are authoritative for the book's drawdown references.
        if drawdown_anchors.peak_equity_usdt > Decimal::ZERO {
            portfolio.peak_equity_usdt = drawdown_anchors.peak_equity_usdt.max(portfolio.equity_usdt);
        }
        if drawdown_anchors.day_start_equity_usdt > Decimal::ZERO {
            portfolio.day_start_equity_usdt = drawdown_anchors.day_start_equity_usdt;
        }
        if drawdown_anchors.week_start_equity_usdt > Decimal::ZERO {
            portfolio.week_start_equity_usdt = drawdown_anchors.week_start_equity_usdt;
        }
        let mut risk = RiskGateway::new(config.risk.clone());
        if let Ok(Some(raw_ks)) = store.get_system_state("kill_switch_override") {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw_ks) {
                if v["active"].as_bool() == Some(true) {
                    let reason = v["reason"]
                        .as_str()
                        .unwrap_or("Local operator CLI kill switch")
                        .to_string();
                    risk.trigger_emergency(reason);
                }
            }
        }
        let resource_guardian =
            ResourceGuardian::new(config.resources.clone(), config.storage.clone());
        let scanner = HierarchicalScanner::new(config.scanner.clone())
            .with_allow_tradfi_perpetuals(config.exchange.allow_tradfi_perpetuals);

        let mut specs_map = HashMap::new();
        for s in &config.exchange.universe {
            let sym = Symbol::new(s);
            specs_map.insert(sym, ContractSpec::default_usdt_perp(s));
        }

        // Load persisted trades & counterfactuals into adaptive learning on startup (closed-loop memory)
        let mut learning = AdaptiveLearningEngine::new();
        if config.engine.mode == domain::ExecutionMode::Shadow {
            learning.disable_decay_suspension();
        }
        if let Ok(past_trades) = store.list_recent_trades(200) {
            for t in past_trades.iter().rev() {
                learning.record_trade(t);
            }
        }
        if let Ok(past_cfs) = store.list_recent_counterfactuals(30) {
            for cf in past_cfs.iter().rev() {
                learning.record_counterfactual(
                    cf.actual_net_r,
                    cf.mfe_r,
                    &cf.best_alternative,
                    cf.regret_r,
                );
            }
        }
        let mut evolution = StrategyEvolutionManager::with_initial_champions();
        if let Ok(Some(raw_evo)) = store.get_system_state("strategy_evolution_records") {
            if let Ok(persisted) = serde_json::from_str::<Vec<StrategyCandidateRecord>>(&raw_evo) {
                evolution.restore_records(persisted);
            }
        }
        let active_champ_overrides = evolution.active_champion_params();
        let initial_strategies = build_strategy_suite_with_overrides(&active_champ_overrides);

        let mut accountability = PredictionAccountabilityEngine::new();
        if let Ok(Some(raw_acc)) = store.get_system_state("accountability_resolved") {
            if let Ok(items) = serde_json::from_str::<Vec<(f64, bool)>>(&raw_acc) {
                accountability.restore_resolved(items);
            }
        }
        if let Ok(Some(raw_acc_ctx)) = store.get_system_state("accountability_context_resolved") {
            if let Ok(ctx_items) =
                serde_json::from_str::<Vec<accountability::ContextResolvedBucket>>(&raw_acc_ctx)
            {
                accountability.restore_context_resolved(ctx_items);
            }
        }
        if let Ok(Some(raw_total)) = store.get_system_state("accountability_total_logged") {
            if let Ok(total_n) = raw_total.parse::<usize>() {
                accountability.restore_total_logged(total_n);
            }
        }
        let mut pullback_watchlist = PullbackWatchlist::default();
        if let Ok(Some(raw_wl)) = store.get_system_state("pullback_watchlist") {
            if let Ok(items) = serde_json::from_str::<Vec<entry_intelligence::PendingPullbackSetup>>(&raw_wl) {
                pullback_watchlist.restore(items, now);
            }
        }
        let mut restored_cooldowns: HashMap<Symbol, (DateTime<Utc>, String)> = HashMap::new();
        if let Ok(Some(raw_cd)) = store.get_system_state("symbol_cooldowns") {
            if let Ok(list) = serde_json::from_str::<Vec<(String, DateTime<Utc>, String)>>(&raw_cd) {
                for (sym_s, exp, reason) in list {
                    if exp > now {
                        restored_cooldowns.insert(Symbol::new(sym_s), (exp, reason));
                    }
                }
            }
        }

        let setup_guard = SetupGuardManager::new(
            config.engine.setup_abort_backoff_secs.clone(),
            config.engine.setup_max_ttl_secs,
            config.engine.setup_sustained_invalid_ticks,
        );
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
            evolution: RwLock::new(evolution),
            accountability: RwLock::new(accountability),
            resource_guardian: RwLock::new(resource_guardian),
            self_healing: RwLock::new(SelfHealingCoordinator::new()),
            scanner,
            strategies: RwLock::new(initial_strategies),
            specs: RwLock::new(specs_map),
            last_reconciliation: RwLock::new(None),
            pullback_watchlist: RwLock::new(pullback_watchlist),
            last_breadth: RwLock::new(MarketBreadthContext::default()),
            latest_funnel: RwLock::new(ScannerFunnelSummary::default()),
            latest_cycle: RwLock::new(None),
            recent_cycles: RwLock::new(VecDeque::with_capacity(24)),
            live_feed: RwLock::new(VecDeque::with_capacity(120)),
            cycle_counter: AtomicU64::new(0),
            feed_seq: AtomicU64::new(0),
            guardian_wakeup: Arc::new(Notify::new()),
            ws_fast_path_wakeups: Arc::new(AtomicU64::new(0)),
            last_book_rebuild_ms: RwLock::new(HashMap::new()),
            symbol_cooldowns: RwLock::new(restored_cooldowns),
            ws_cmd_tx: RwLock::new(None),
            ws_pool: RwLock::new(DynamicWsPoolManager::default()),
            rotating_ws_pool: RwLock::new(BTreeSet::new()),
            ws_connected: AtomicBool::new(false),
            rest_refresh_timestamps: RwLock::new(VecDeque::with_capacity(128)),
            cached_tickers_24h: RwLock::new(None),
            symbol_refresh_timestamps: RwLock::new(HashMap::new()),
            started_at: now,
            last_daily_recap_ordinal: AtomicU64::new(now.ordinal() as u64),
            insufficient_capital_notified: AtomicBool::new(false),
            setup_guard: RwLock::new(setup_guard),
            reentry_shadow: RwLock::new(ReentryShadowTracker::default()),
            last_contract_specs_refresh_ms: AtomicI64::new(now.timestamp_millis()),
            last_deriv_oi_refresh_ms: AtomicI64::new(now.timestamp_millis()),
            last_retention_prune_ms: AtomicI64::new(now.timestamp_millis()),
            guardian_lock: AsyncMutex::new(()),
            scan_lock: AsyncMutex::new(()),
            last_scan_cycle_ms: AtomicI64::new(0),
            last_guardian_tick_ms: AtomicI64::new(0),
            last_ws_frame_ms: AtomicI64::new(0),
            drawdown_anchors: RwLock::new(drawdown_anchors),
            feasibility_cache: RwLock::new(FeasibilityCache::new()),
            momentum_cache: RwLock::new(HashMap::new()),
            funnel_last_selected: RwLock::new(HashMap::new()),
            funnel_cycle: AtomicU64::new(0),
            trend_lane: RwLock::new(Vec::new()),
            trend_taken: RwLock::new(HashMap::new()),
            trend_sweep: RwLock::new((0, HashMap::new())),
            trend_ranker: std::sync::OnceLock::new(),
            entry_book_lock: AsyncMutex::new(()),
            entry_failures: RwLock::new(HashMap::new()),
            sl_install_failures: RwLock::new(Vec::new()),
            sl_replace_backoff: RwLock::new(HashMap::new()),
            virtual_funding: RwLock::new(HashMap::new()),
            shadow_last_persisted: RwLock::new(HashMap::new()),
            shadow_fixture: RwLock::new(shadow_fixture::ShadowFixtureState::new(
                now,
                std::process::id(),
            )),
        }))
    }

    /// Persists portfolio drawdown anchors, trade counts, losing streak, accountability samples
    /// (global + regime/side context), pullback watchlist, evolution records, and per-symbol cooldowns
    /// into SQLite `system_state` so restarts NEVER wipe risk/learning memory!
    pub fn persist_risk_state(&self) {
        // Keep persisted drawdown anchors in step with the live book:
        // peak only rises, day/week follow the book (calendar rollover and
        // external-transfer adjustments happen in the book), keys refresh.
        {
            let (book_peak, book_day, book_week) = {
                let book = self.portfolio.read().unwrap();
                (
                    book.peak_equity_usdt,
                    book.day_start_equity_usdt,
                    book.week_start_equity_usdt,
                )
            };
            let now = Utc::now();
            let mut anchors = self.drawdown_anchors.write().unwrap();
            anchors.peak_equity_usdt = anchors.peak_equity_usdt.max(book_peak);
            if book_day > Decimal::ZERO {
                anchors.day_start_equity_usdt = book_day;
            }
            if book_week > Decimal::ZERO {
                anchors.week_start_equity_usdt = book_week;
            }
            anchors.day_key = domain::DrawdownAnchors::day_key(now);
            anchors.week_key = domain::DrawdownAnchors::week_key(now);
            anchors.updated_at = now;
            match anchors.to_json() {
                Ok(json) => {
                    if let Err(e) =
                        self.store.set_system_state(domain::DRAWDOWN_ANCHORS_STATE_KEY, &json)
                    {
                        error!(error = %e, "Failed persisting drawdown_anchors_v1 to SQLite");
                    }
                }
                Err(e) => error!(error = %e, "Failed serializing drawdown anchors"),
            }
        }
        let risk_state = self.portfolio.read().unwrap().to_persisted_state();
        if let Ok(json) = serde_json::to_string(&risk_state) {
            if let Err(e) = self.store.set_system_state("portfolio_risk_state", &json) {
                error!(error = %e, "Failed persisting portfolio_risk_state to SQLite");
            }
        }
        {
            let acc = self.accountability.read().unwrap();
            let acc_samples = acc.export_resolved();
            if !acc_samples.is_empty() {
                if let Ok(json) = serde_json::to_string(&acc_samples) {
                    if let Err(e) = self.store.set_system_state("accountability_resolved", &json) {
                        error!(error = %e, "Failed persisting accountability_resolved to SQLite");
                    }
                }
            }
            let acc_ctx = acc.export_context_resolved();
            if !acc_ctx.is_empty() {
                if let Ok(json) = serde_json::to_string(&acc_ctx) {
                    if let Err(e) = self
                        .store
                        .set_system_state("accountability_context_resolved", &json)
                    {
                        error!(error = %e, "Failed persisting accountability_context_resolved to SQLite");
                    }
                }
            }
            let total_logged = acc.export_total_logged();
            if total_logged > 0 {
                if let Err(e) = self
                    .store
                    .set_system_state("accountability_total_logged", &total_logged.to_string())
                {
                    error!(error = %e, "Failed persisting accountability_total_logged to SQLite");
                }
            }
        }
        let now = Utc::now();
        let cd_list: Vec<(String, DateTime<Utc>, String)> = self
            .symbol_cooldowns
            .read()
            .unwrap()
            .iter()
            .filter(|(_, (exp, _))| *exp > now)
            .map(|(s, (exp, r))| (s.as_str().to_string(), *exp, r.clone()))
            .collect();
        if let Ok(json) = serde_json::to_string(&cd_list) {
            if let Err(e) = self.store.set_system_state("symbol_cooldowns", &json) {
                error!(error = %e, "Failed persisting symbol_cooldowns to SQLite");
            }
        }
        let wl_list = self.pullback_watchlist.read().unwrap().list();
        if let Ok(json) = serde_json::to_string(&wl_list) {
            if let Err(e) = self.store.set_system_state("pullback_watchlist", &json) {
                error!(error = %e, "Failed persisting pullback_watchlist to SQLite");
            }
        }
        let evo_records = self.evolution.read().unwrap().export_records();
        if !evo_records.is_empty() {
            if let Ok(json) = serde_json::to_string(&evo_records) {
                if let Err(e) = self
                    .store
                    .set_system_state("strategy_evolution_records", &json)
                {
                    error!(error = %e, "Failed persisting strategy_evolution_records to SQLite");
                }
            }
        }
        let mode = self.risk.read().unwrap().mode();
        if let Err(e) = self.store.save_operational_mode(mode) {
            error!(error = %e, "Failed persisting operational_mode to SQLite");
        }
    }

    /// Synchronizes DSR-validated Challengers persisted by the scheduled `research-worker` into
    /// live memory AND rebuilds active strategy suite parameters from promoted Champions.
    pub fn sync_evolution_from_db(&self) {
        if let Ok(Some(raw_evo)) = self.store.get_system_state("strategy_evolution_records") {
            if let Ok(persisted) = serde_json::from_str::<Vec<StrategyCandidateRecord>>(&raw_evo) {
                let overrides = {
                    let mut evo = self.evolution.write().unwrap();
                    for rec in persisted {
                        evo.upsert_record(rec);
                    }
                    evo.active_champion_params()
                };
                *self.strategies.write().unwrap() = build_strategy_suite_with_overrides(&overrides);
            }
        }
    }

    /// Synchronizes local operator CLI `trigger-kill-switch` / `reset-kill-switch` commands
    /// recorded in SQLite `system_state` into the live `RiskGateway`.
    pub fn sync_kill_switch_from_db(&self) {
        if let Ok(Some(raw)) = self.store.get_system_state("kill_switch_override") {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                let mut risk = self.risk.write().unwrap();
                match v["active"].as_bool() {
                    Some(true) if !risk.is_kill_switch_active() => {
                        let reason = v["reason"]
                            .as_str()
                            .unwrap_or("Local operator CLI kill switch")
                            .to_string();
                        risk.trigger_emergency(reason.clone());
                        drop(risk);
                        self.notifications.emit(
                            "SYSTEM_ALERT",
                            Symbol::new("PORTFOLIO"),
                            None,
                            format!("KILL SWITCH ACTIVATED: {reason}. All new entries halted."),
                        );
                    }
                    Some(false) if risk.is_kill_switch_active() => {
                        risk.operator_reset_to_recovery();
                    }
                    _ => {}
                }
            }
        }
    }

    /// Registers a per-symbol anti-whipsaw cooldown after closing a trade:
    /// - Post-SL / Emergency / Risk exit: 30m on Nano/Micro, 20m on larger tiers
    /// - Post-TP / Trailing profit exit: 5m so the engine doesn't immediately chase the top
    pub fn set_symbol_cooldown(
        &self,
        sym: &Symbol,
        mechanism: domain::ExitMechanism,
        tier: CapitalTier,
    ) {
        let is_loss_exit = matches!(
            mechanism,
            domain::ExitMechanism::HardStopLoss
                | domain::ExitMechanism::EmergencyExit
                | domain::ExitMechanism::PortfolioRiskExit
        );
        let mins = if is_loss_exit {
            if matches!(tier, CapitalTier::Nano | CapitalTier::Micro) {
                30
            } else {
                20
            }
        } else {
            5
        };
        let exp = Utc::now() + chrono::Duration::minutes(mins);
        let reason = if is_loss_exit {
            format!("Post-{mechanism:?} anti-whipsaw cooldown ({mins}m)")
        } else {
            format!("Post-TP cooldown ({mins}m)")
        };
        self.symbol_cooldowns
            .write()
            .unwrap()
            .insert(sym.clone(), (exp, reason));
    }

    /// Never shortens a longer cooldown already in force.
    fn extend_symbol_cooldown(&self, sym: &Symbol, until: DateTime<Utc>, reason: String) {
        let mut map = self.symbol_cooldowns.write().unwrap();
        if map.get(sym).is_none_or(|(cur, _)| until > *cur) {
            map.insert(sym.clone(), (until, reason));
        }
    }

    /// Escalating per-symbol cooldown after a failed entry: 5m, 15m, 45m,
    /// 135m, then 4h. Restarts from 5m after 24h without a failure.
    pub fn record_entry_failure(&self, sym: &Symbol, now: DateTime<Utc>, why: &str) -> i64 {
        let count = {
            let mut map = self.entry_failures.write().unwrap();
            map.retain(|_, (_, at)| now - *at < chrono::Duration::hours(24));
            let e = map.entry(sym.clone()).or_insert((0, now));
            *e = (e.0 + 1, now);
            e.0
        };
        let mins = (5 * 3i64.pow((count - 1).min(4))).min(240);
        self.extend_symbol_cooldown(
            sym,
            now + chrono::Duration::minutes(mins),
            format!("Entry failed {count}x ({why}); retry in {mins}m"),
        );
        self.persist_risk_state();
        mins
    }

    /// The hard SL could not be installed and the entry was flattened. First
    /// time: 24h block on the symbol and a 15m entry pause. Second within
    /// 24h is systemic: latch the kill switch for the operator.
    pub fn record_sl_install_failure(&self, sym: &Symbol, now: DateTime<Utc>) -> bool {
        let systemic = {
            let mut v = self.sl_install_failures.write().unwrap();
            v.retain(|at| now - *at < chrono::Duration::hours(24));
            v.push(now);
            v.len() >= 2
        };
        self.extend_symbol_cooldown(
            sym,
            now + chrono::Duration::hours(24),
            "Hard SL could not be installed; symbol blocked 24h".into(),
        );
        if systemic {
            let mut healing = self.self_healing.write().unwrap();
            let mut risk = self.risk.write().unwrap();
            let mut md = self.market_data.write().unwrap();
            healing.handle_trigger(
                HealingTrigger::StopLossRejection {
                    symbol: sym.clone(),
                    detail: "second Hard SL installation failure within 24h".into(),
                },
                &mut risk,
                &mut md,
                &self.store,
                Some(&self.parquet),
                &self.metrics,
            );
        } else {
            self.risk.write().unwrap().trigger_transient_halt(
                format!("Hard SL installation failed on {sym}; entry flattened"),
                now + chrono::Duration::minutes(15),
            );
        }
        self.persist_risk_state();
        systemic
    }

    /// Virtual taker fill: half the spread plus estimated slippage against
    /// us (at least 2 bps), so shadow results carry real execution cost.
    fn virtual_taker_price(
        &self,
        px: Decimal,
        buy: bool,
        liquidity: Option<&LiquidityAnalysis>,
        spec: &ContractSpec,
    ) -> Decimal {
        let bps = liquidity
            .map(|l| l.spread_bps / 2.0 + l.effective_slippage_bps())
            .unwrap_or(10.0)
            .clamp(2.0, 100.0);
        let shift = px * Decimal::from_f64_retain(bps / 10_000.0).unwrap_or(Decimal::new(1, 3));
        spec.round_price(if buy { px + shift } else { px - shift })
    }

    /// Charges funding to a virtual position when a funding time passes, at
    /// the last rate seen before it. Funding missed while down is not charged.
    fn accrue_virtual_funding(&self, pos: &mut Position, mark: Decimal, now: DateTime<Utc>) {
        let latest = self
            .market_data
            .read()
            .unwrap()
            .get(&pos.symbol)
            .and_then(|s| s.derivatives.latest())
            .map(|d| (d.next_funding_time, d.funding_rate));
        let mut map = self.virtual_funding.write().unwrap();
        if let Some((due, rate)) = map.get(&pos.symbol).copied() {
            if now >= due {
                if pos.opened_at < due {
                    pos.funding_paid += pos.remaining_quantity * mark * rate * pos.side.sign();
                }
                map.remove(&pos.symbol);
            }
        }
        if let Some((due, rate)) = latest.filter(|(due, _)| *due > now) {
            map.insert(pos.symbol.clone(), (due, rate));
        }
    }

    /// Makes the periodic exchangeInfo refresh due again in one minute.
    fn schedule_contract_specs_retry(&self, now: DateTime<Utc>) {
        self.last_contract_specs_refresh_ms.store(
            now.timestamp_millis() - CONTRACT_SPECS_REFRESH_MS + 60_000,
            Ordering::Relaxed,
        );
    }

    fn h1_candles(&self, sym: &Symbol) -> Vec<domain::Candle> {
        self.market_data
            .read()
            .unwrap()
            .get(sym)
            .and_then(|s| s.candles_by_tf.get(&Timeframe::H1))
            .map(|b| b.as_vec())
            .unwrap_or_default()
    }

    /// Every pair that can meet the trend rule. All pairs pass the same checks:
    /// tradable, affordable, and close to the rule's own volume floor (the exact
    /// floor is applied on closed bars). No ranking and no limit on the count.
    fn trend_universe(&self, tickers: &[domain::Ticker24h], max_notional: Decimal) -> Vec<Symbol> {
        let floor = momentum::trend::TrendConfig::default().min_quote_volume_24h * 0.8;
        let specs = self.specs.read().unwrap();
        let specs_loaded =
            self.config.engine.mode != domain::ExecutionMode::Paper && specs.len() >= 100;
        tickers
            .iter()
            .filter(|t| {
                t.quote_volume_24h.to_f64().unwrap_or(0.0) >= floor
                    && !is_excluded_stable_or_fiat_pair(&t.symbol)
                    && scan_candidate_block_reason(
                        specs.get(&t.symbol),
                        specs_loaded,
                        self.config.exchange.allow_tradfi_perpetuals,
                        max_notional,
                    )
                    .is_none()
            })
            .map(|t| t.symbol.clone())
            .collect()
    }

    /// Lets the learned ranker choose the breakouts from now on. Call before
    /// `spawn_background_loops`, which keeps its data up to date.
    pub fn use_trend_ranker(&self, ranker: Arc<trend_ranker::TrendRanker>) {
        let _ = self.trend_ranker.set(ranker);
    }

    /// Loads the hourly bars of the whole trend universe once per hour, right
    /// after the close. Returns how many pairs were loaded by this call.
    /// Failed pairs get at most `TREND_SWEEP_MAX_TRIES` tries per hour.
    pub async fn sweep_trend_universe(&self, now: DateTime<Utc>) -> usize {
        use futures_util::StreamExt;
        // The ranker loads its own, longer history.
        if self.trend_ranker.get().is_some()
            || !(self.config.engine.momentum_entries_enabled || self.config.engine.shadow_mode)
        {
            return 0;
        }
        let now_ms = now.timestamp_millis();
        let hour = now_ms - now_ms.rem_euclid(3_600_000);
        let max_age = momentum::trend::TrendConfig::default().max_signal_age_ms;
        // Three seconds let the exchange finalize the closed bar.
        if !(3_000..=max_age).contains(&(now_ms - hour)) {
            return 0;
        }
        let due: Vec<Symbol> = {
            let mut sweep = self.trend_sweep.write().unwrap();
            if sweep.0 != hour {
                *sweep = (hour, HashMap::new());
            }
            self.trend_lane
                .read()
                .unwrap()
                .iter()
                .filter(|s| sweep.1.get(*s).copied().unwrap_or(0) < TREND_SWEEP_MAX_TRIES)
                .cloned()
                .collect()
        };
        let fetched: Vec<(Symbol, Result<Vec<domain::Candle>, DomainError>)> =
            futures_util::stream::iter(due.into_iter().map(|sym| async move {
                // Out of API budget: leave the pair for the next cycle.
                if self.api_weight_utilization() >= 0.65 {
                    return None;
                }
                let bars = self.exchange.fetch_candles(&sym, Timeframe::H1, 150).await;
                Some((sym, bars))
            }))
            .buffer_unordered(8)
            .filter_map(|x| async move { x })
            .collect()
            .await;
        let mut loaded = 0;
        for (sym, bars) in fetched {
            let ok = match bars {
                Ok(b) => self.market_data.write().unwrap().merge_candles(&b).is_ok(),
                Err(e) => {
                    warn!(symbol = %sym, error = %e, "Trend sweep could not load hourly bars");
                    false
                }
            };
            let mut sweep = self.trend_sweep.write().unwrap();
            let tries = sweep.1.entry(sym).or_insert(0);
            *tries = if ok { TREND_SWEEP_DONE } else { *tries + 1 };
            loaded += ok as usize;
        }
        loaded
    }

    /// Trend breakouts across the whole trend universe, strongest move first.
    /// `detail` logs the verdict of every pair, otherwise only the totals.
    pub fn collect_trend_signals(
        &self,
        now: DateTime<Utc>,
        detail: bool,
    ) -> Vec<(Symbol, momentum::trend::TrendSignal)> {
        let cfg = momentum::trend::TrendConfig::default();
        let mut lane = self.trend_lane.read().unwrap().clone();
        // Until the hour is ranked there is no signal at all.
        let ranked = self.trend_ranker.get().map(|r| r.current(now).unwrap_or_default());
        if let Some(ranked) = &ranked {
            let chosen = ranked.values().filter(|s| s.selected()).count();
            lane.retain(|s| ranked.contains_key(s));
            let reachable = lane.iter().filter(|s| ranked[*s].selected()).count();
            if chosen > reachable {
                info!(chosen, reachable, "Some chosen pairs cannot be traded here (volume, contract or order size)");
            }
        }
        // Pairs without a live stream are priced from the 25s ticker feed.
        let ticker_px: HashMap<Symbol, Decimal> = self
            .cached_tickers_24h
            .read()
            .unwrap()
            .as_ref()
            .map(|(_, ts)| ts.iter().map(|t| (t.symbol.clone(), t.last_price)).collect())
            .unwrap_or_default();
        let mut found = Vec::new();
        let mut totals: std::collections::BTreeMap<&'static str, usize> = Default::default();
        let mut rejected: Vec<String> = Vec::new();
        for sym in &lane {
            let live = self
                .market_data
                .read()
                .unwrap()
                .get(sym)
                .and_then(|s| s.latest_price_with_meta())
                .filter(|(_, _, at)| (now - *at).num_seconds() < 30)
                .map(|(px, _, _)| px)
                .or_else(|| ticker_px.get(sym).copied())
                .and_then(|p| p.to_f64())
                .unwrap_or(0.0);
            let now_ms = now.timestamp_millis();
            let verdict = match &ranked {
                Some(r) => momentum::ranker::to_signal(&r[sym], live, now_ms, &cfg),
                None => momentum::trend::evaluate_trend_breakout(&self.h1_candles(sym), live, now_ms, &cfg),
            };
            let reason = match verdict {
                Ok(t) if self.trend_taken.read().unwrap().get(sym) == Some(&t.bar_close_ms) => {
                    "TREND_ALREADY_TAKEN"
                }
                Ok(t) => {
                    found.push((sym.clone(), t));
                    continue;
                }
                Err(r) => r.as_str(),
            };
            *totals.entry(reason).or_default() += 1;
            if detail {
                rejected.push(format!("{sym}:{reason}"));
            }
        }
        found.sort_by(|a, b| b.1.rank.total_cmp(&a.1.rank));
        info!(pairs = lane.len(), signals = found.len(), totals = ?totals, "Trend lane evaluated");
        if detail {
            let hits: Vec<String> =
                found.iter().map(|(s, t)| format!("{s}:{}:{:.1}ATR", t.side, t.move_atr)).collect();
            info!(signals = ?hits, rejected = ?rejected, "Trend sweep verdicts");
        }
        found
    }

    pub fn symbol_cooldown_remaining(&self, sym: &Symbol, now: DateTime<Utc>) -> Option<(i64, String)> {
        let mut map = self.symbol_cooldowns.write().unwrap();
        map.retain(|_, (exp, _)| *exp > now);
        map.get(sym)
            .map(|(exp, reason)| ((*exp - now).num_seconds().max(0), reason.clone()))
    }

    pub fn set_ws_control_sender(&self, tx: tokio::sync::mpsc::Sender<WsControlCmd>) {
        *self.ws_cmd_tx.write().unwrap() = Some(tx);
    }

    pub fn is_ws_connected(&self) -> bool {
        self.ws_connected.load(Ordering::Relaxed)
    }

    pub fn set_ws_connected(&self, connected: bool) {
        self.ws_connected.store(connected, Ordering::Relaxed);
    }

    pub fn is_ws_subscribed(&self, sym: &Symbol) -> bool {
        self.ws_pool.read().unwrap().is_subscribed(sym.as_str())
    }

    pub fn ws_subscribed_symbols(&self) -> Vec<String> {
        self.ws_pool.read().unwrap().subscribed_symbols()
    }

    /// Records a symbol REST refresh event and returns the rolling count over the last 60 seconds.
    fn record_rest_refresh(&self, now: DateTime<Utc>) -> usize {
        let cutoff = now - chrono::Duration::seconds(60);
        let mut q = self.rest_refresh_timestamps.write().unwrap();
        while q.front().map(|t| *t < cutoff).unwrap_or(false) {
            q.pop_front();
        }
        q.push_back(now);
        q.len()
    }

    pub fn rest_refreshes_last_min(&self) -> usize {
        let cutoff = Utc::now() - chrono::Duration::seconds(60);
        let mut q = self.rest_refresh_timestamps.write().unwrap();
        while q.front().map(|t| *t < cutoff).unwrap_or(false) {
            q.pop_front();
        }
        q.len()
    }

    /// Computes oldest candidate data age (ms) across `symbols` at `now`.
    pub fn oldest_data_age_ms(&self, symbols: &[Symbol], now: DateTime<Utc>) -> Option<i64> {
        let md = self.market_data.read().unwrap();
        symbols
            .iter()
            .filter_map(|sym| md.data_age_ms(sym, now))
            .max()
    }

    /// Determines whether `symbol` requires a REST refresh:
    /// - In Live/Shadow with active WebSocket streaming: ONLY for 1-shot initial candle/book/OI bootstrap
    ///   OR genuine stale recovery (`age_ms > stale_data_max_age_ms`). Periodic REST polling STOPS!
    /// - When the live WS stream is disconnected, returns `false` so stale data is NEVER masked by REST
    ///   (preserving the hard stale-data entry block until WS reconnects!).
    /// - In Paper mode (or standalone tests without spawned WS loop), refreshes when `< 20` bars or half-stale.
    pub fn symbol_needs_rest_refresh(&self, sym: &Symbol, now: DateTime<Utc>) -> bool {
        let stale_max_ms = self.config.engine.stale_data_max_age_ms;
        let half_stale_ms = (stale_max_ms * 9 / 10).max(2_000);
        // Trend-lane and held symbols need 97+ gapless hourly bars (entry window
        // and trailing stop); the 5-minute H1 refresh interval bounds retries
        // for young listings.
        let h1_due = self.config.engine.mode != domain::ExecutionMode::Paper
            && (self.trend_lane.read().unwrap().contains(sym)
                || self.portfolio.read().unwrap().open_positions.contains_key(sym))
            && now.timestamp_millis().saturating_sub(
                self.symbol_refresh_timestamps.read().unwrap().get(sym).map(|t| t.0).unwrap_or(0),
            ) >= 300_000;
        let (m5_len, h1_len, has_book, has_deriv, age_ms) = {
            let md = self.market_data.read().unwrap();
            match md.get(sym) {
                Some(s) => (
                    s.candles_by_tf
                        .get(&Timeframe::M5)
                        .map(|b| b.len())
                        .unwrap_or(0),
                    s.candles_by_tf
                        .get(&Timeframe::H1)
                        .map(|b| b.len())
                        .unwrap_or(0),
                    s.order_book.is_some(),
                    !s.derivatives.is_empty(),
                    if s.last_update_utc <= DateTime::<Utc>::UNIX_EPOCH {
                        i64::MAX
                    } else {
                        (now - s.last_update_utc).num_milliseconds()
                    },
                ),
                None => (0, 0, false, false, i64::MAX),
            }
        };

        if self.config.engine.mode == domain::ExecutionMode::Paper {
            return m5_len < 20 || age_ms > half_stale_ms;
        }

        let ws_loop_active = self.ws_cmd_tx.read().unwrap().is_some();
        if ws_loop_active {
            if !self.ws_connected.load(Ordering::Relaxed) {
                // WS is currently disconnected -> NEVER mask stale data with REST polling!
                return false;
            }
            if self.is_ws_subscribed(sym) {
                let needs_bootstrap = m5_len < 20
                    || h1_len < 12
                    || (h1_due && (h1_len < 110 || momentum::trend::has_hourly_gap(&self.h1_candles(sym))))
                    || !has_book
                    || !has_deriv;
                let needs_stale_recovery = age_ms > stale_max_ms;
                return needs_bootstrap || needs_stale_recovery;
            }
        }
        m5_len < 20 || age_ms > half_stale_ms
    }

    /// Reconciles the Dynamic WebSocket Subscription Pool against the latest deep-scan pool:
    /// - Subscribes all 6 streams (`aggTrade`, `depth20@500ms`, `forceOrder`, `kline_5m`, `kline_1h`, `markPrice@1s`)
    /// - Retains departed symbols for a 5-minute grace period (no churn!)
    /// - Caps total concurrent subscriptions at 100 symbols (600 streams), prioritizing highest-ranked
    ///   candidates and permanently pinning `BTCUSDT`, all open positions, and active watchlist setups
    /// - Emits batched `WsControlCmd::Subscribe` / `Unsubscribe` frames (respecting Binance <= 5 msg/s limit)
    /// - Logs every subscribe/unsubscribe with explicit `(symbol, reason)`.
    pub fn reconcile_deep_scan_ws_pool(
        &self,
        deep_pool_ranked: &[Symbol],
        now: DateTime<Utc>,
    ) -> WsPoolReconcileResult {
        let open_positions: BTreeSet<String> = self
            .portfolio
            .read()
            .unwrap()
            .open_positions
            .keys()
            .map(|s| s.as_str().to_uppercase())
            .collect();
        let watchlist: BTreeSet<String> = self
            .pullback_watchlist
            .read()
            .unwrap()
            .list()
            .into_iter()
            .map(|w| w.symbol.as_str().to_uppercase())
            .collect();
        let configured: BTreeSet<String> = self
            .config
            .exchange
            .universe
            .iter()
            .take(10)
            .map(|s| s.to_uppercase())
            .collect();

        let delta = self.ws_pool.write().unwrap().reconcile(
            deep_pool_ranked,
            &open_positions,
            &watchlist,
            &configured,
            now,
        );

        let mut sub_streams: Vec<String> = Vec::new();
        for (sym_s, reason) in &delta.subscribed {
            info!(
                symbol = %sym_s,
                reason = %reason,
                total_ws_symbols = delta.total_subscribed,
                "Dynamic WS SUBSCRIBE"
            );
            sub_streams.extend(streams_for_symbol(sym_s));
        }

        let mut unsub_streams: Vec<String> = Vec::new();
        for (sym_s, reason) in &delta.unsubscribed {
            info!(
                symbol = %sym_s,
                reason = %reason,
                total_ws_symbols = delta.total_subscribed,
                "Dynamic WS UNSUBSCRIBE"
            );
            unsub_streams.extend(streams_for_symbol(sym_s));
        }

        if let Some(tx) = self.ws_cmd_tx.read().unwrap().as_ref() {
            if !unsub_streams.is_empty() {
                let _ = tx.try_send(WsControlCmd::Unsubscribe(unsub_streams));
            }
            if !sub_streams.is_empty() {
                let _ = tx.try_send(WsControlCmd::Subscribe(sub_streams));
            }
        }

        if !delta.subscribed.is_empty() || !delta.unsubscribed.is_empty() {
            let sub_names: Vec<&str> = delta.subscribed.iter().map(|(s, _)| s.as_str()).collect();
            let unsub_names: Vec<&str> =
                delta.unsubscribed.iter().map(|(s, _)| s.as_str()).collect();
            self.push_live_event(
                "stream",
                "info",
                None,
                format!(
                    "WS pool updated: {} active ({} grace)",
                    delta.total_subscribed, delta.in_grace_count
                ),
                format!(
                    "+{} [{}] / -{} [{}]",
                    sub_names.len(),
                    sub_names.join(","),
                    unsub_names.len(),
                    unsub_names.join(",")
                ),
            );
        }

        delta
    }

    /// Dynamically subscribes a symbol immediately (e.g. newly opened position or PullbackWatchlist entry)
    /// so it receives all 6 real-time Binance Futures streams with <5ms Fast-Path protection.
    pub fn ensure_ws_subscribed(&self, sym: &Symbol) {
        let sym_s = sym.as_str().to_uppercase();
        let inserted = {
            let mut pool = self.ws_pool.write().unwrap();
            if pool.is_subscribed(&sym_s) {
                false
            } else {
                pool.seed_subscribed(&sym_s, Utc::now());
                true
            }
        };
        if !inserted {
            return;
        }
        info!(symbol = %sym_s, reason = "ensure_ws_subscribed", "Dynamic WS SUBSCRIBE");
        if let Some(tx) = self.ws_cmd_tx.read().unwrap().as_ref() {
            let _ = tx.try_send(WsControlCmd::Subscribe(streams_for_symbol(&sym_s)));
        }
    }

    /// Unsubscribes a dynamic WS symbol when it has no open position, is not in PullbackWatchlist,
    /// is not the BTCUSDT market benchmark, is not pinned in configured universe, and is not in rotating pool.
    pub fn maybe_unsubscribe_ws(&self, sym: &Symbol) {
        if sym.as_str().eq_ignore_ascii_case("BTCUSDT") {
            return;
        }
        let is_base = self
            .config
            .exchange
            .universe
            .iter()
            .take(10)
            .any(|u| u.eq_ignore_ascii_case(sym.as_str()));
        if is_base {
            return;
        }
        let still_open = self.portfolio.read().unwrap().open_positions.contains_key(sym);
        let still_wl = self
            .pullback_watchlist
            .read()
            .unwrap()
            .list()
            .iter()
            .any(|w| &w.symbol == sym);
        let in_rotating_pool = self
            .rotating_ws_pool
            .read()
            .unwrap()
            .contains(sym.as_str());
        if still_open || still_wl || in_rotating_pool {
            return;
        }
        let sym_s = sym.as_str().to_uppercase();
        let removed = {
            let mut pool = self.ws_pool.write().unwrap();
            if pool.is_active_deep_scan(&sym_s) {
                false
            } else {
                pool.remove_symbol(&sym_s)
            }
        };
        if removed {
            info!(symbol = %sym_s, reason = "position_or_watchlist_closed", "Dynamic WS UNSUBSCRIBE");
            if let Some(tx) = self.ws_cmd_tx.read().unwrap().as_ref() {
                let _ = tx.try_send(WsControlCmd::Unsubscribe(streams_for_symbol(&sym_s)));
            }
        }
    }

    /// Backward-compatible rotating pool helper (production `scan_opportunities()` now calls
    /// `reconcile_deep_scan_ws_pool` with 5-minute grace period and 100-symbol cap).
    pub fn sync_rotating_top_ws_pool(&self, top_symbols: &[Symbol], max_pool: usize) {
        let cap = max_pool.clamp(1, MAX_DYNAMIC_WS_SYMBOLS);
        let desired: BTreeSet<String> = top_symbols
            .iter()
            .take(cap)
            .map(|s| s.as_str().to_string())
            .collect();
        let prev = {
            let mut pool = self.rotating_ws_pool.write().unwrap();
            let old = pool.clone();
            *pool = desired.clone();
            old
        };
        for sym_s in &desired {
            self.ensure_ws_subscribed(&Symbol::new(sym_s));
        }
        for old_s in prev.difference(&desired) {
            self.maybe_unsubscribe_ws(&Symbol::new(old_s));
        }
    }

    /// Evaluates daily/weekly rollover (prevents midnight deadlock when flat!), emits 00:00 UTC
    /// Daily Recap, syncs CLI kill-switch override, and updates `RiskGateway` operational mode
    /// EVEN WHEN FLAT (fixes flat-state operational-mode deadlock!).
    pub fn refresh_operational_mode(&self, now: DateTime<Utc>) -> (OperationalMode, bool) {
        self.sync_kill_switch_from_db();
        // Anti-lockout streak decay: materialize + log + persist. Daily
        // loss / max drawdown hard halts are evaluated from drawdown
        // anchors below and are never relaxed by decay.
        let decay_event = self.portfolio.write().unwrap().apply_streak_decay(now);
        if let Some(ev) = decay_event {
            info!(
                streak_before = ev.before,
                streak_after = ev.after,
                decay_steps = ev.steps,
                decay_secs = self.config.risk.losing_streak_decay_secs,
                "Losing streak decayed after no-trade period (anti-lockout)"
            );
            self.persist_risk_state();
        }
        let rolled_day = {
            let mut book = self.portfolio.write().unwrap();
            let prev_day = book.last_day_ordinal;
            book.rollover_periods(now);
            book.last_day_ordinal != prev_day
        };
        if rolled_day {
            let cur_ord = now.ordinal() as u64;
            let prev_recap = self.last_daily_recap_ordinal.swap(cur_ord, Ordering::Relaxed);
            if prev_recap != cur_ord {
                let perf = self.performance_summary();
                let snap = self.portfolio_snapshot();
                let cap = resolve_capital_profile(snap.equity_usdt, &self.config.risk);
                let recap = NotificationService::format_daily_recap(
                    snap.equity_usdt,
                    &format!("{:?}", cap.tier),
                    snap.trades_today,
                    perf.total_trades,
                    perf.win_rate * 100.0,
                    perf.total_net_pnl_usdt,
                    snap.daily_drawdown_pct,
                    snap.open_positions_count,
                );
                self.notifications
                    .emit("DAILY_RECAP", Symbol::new("PORTFOLIO"), None, recap);
                self.persist_risk_state();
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
        let btc_flash_crash = self
            .analyze_symbol(&Symbol::new("BTCUSDT"))
            .map(|a| a.regime.flash_crash_detected)
            .unwrap_or(false);

        let (mode, breaker) = {
            let mut r = self.risk.write().unwrap();
            let prev_mode = r.mode();
            let m = r.evaluate_operational_mode(
                &snap,
                btc_flash_crash,
                sqlite_ok && clock_ok,
                reconciled_ok,
            );
            if m != prev_mode {
                self.bus.publish(EngineEvent::ModeChanged {
                    previous: prev_mode,
                    current: m,
                    reason: format!(
                        "dd={}%, streak={}, btc_crash={}",
                        snap.daily_drawdown_pct, snap.consecutive_losses, btc_flash_crash
                    ),
                    at: now,
                });
            }
            let b = r.is_portfolio_circuit_breaker_tripped(&snap);
            (m, b)
        };
        (mode, breaker)
    }

    /// Returns `(true, Some(note))` when the account is flat AND equity has fallen below the
    /// minimum safe floor to open even a $5 notional futures contract while keeping mandatory reserve.
    pub fn check_insufficient_capital_floor(&self) -> (bool, Option<String>) {
        let (eq, open_cnt) = {
            let book = self.portfolio.read().unwrap();
            (book.equity_usdt, book.open_positions.len())
        };
        let cap = resolve_capital_profile(eq, &self.config.risk);
        if open_cnt == 0 && cap.max_affordable_notional_usdt < Decimal::new(5, 0) {
            let note = format!(
                "Saldo ${} tidak cukup membuka kontrak minimum $5 USDT dengan cadangan margin {}% & leverage {}x (max affordable ${}). Top-up >= $3.85 untuk melanjutkan Nano trading.",
                eq.round_dp(2),
                cap.effective_margin_reserve_pct,
                cap.effective_max_leverage,
                cap.max_affordable_notional_usdt
            );
            if !self.insufficient_capital_notified.swap(true, Ordering::Relaxed) {
                self.notifications.emit(
                    "CAPITAL_FLOOR",
                    Symbol::new("PORTFOLIO"),
                    None,
                    note.clone(),
                );
                self.push_live_event(
                    "risk",
                    "warn",
                    None,
                    "Nano Minimum Capital Floor reached",
                    note.clone(),
                );
            }
            (true, Some(note))
        } else {
            self.insufficient_capital_notified
                .store(false, Ordering::Relaxed);
            (false, None)
        }
    }

    /// Refreshes Binance Futures `exchangeInfo` contract specs (tickSize, lotSize, minNotional, delisting).
    pub async fn refresh_contract_specs_from_exchange(&self) -> Result<usize, DomainError> {
        let all_specs = self.exchange.fetch_contract_specs().await?;
        let count = all_specs.len();
        let mut spec_map = self.specs.write().unwrap();
        let mut md = self.market_data.write().unwrap();
        for sp in all_specs {
            if let Some(note) = md.update_contract_spec(sp.clone()) {
                warn!("{note}");
            }
            spec_map.insert(sp.symbol.clone(), sp);
        }
        self.last_contract_specs_refresh_ms
            .store(Utc::now().timestamp_millis(), Ordering::Relaxed);
        Ok(count)
    }

    /// Handles real-time Private User Data Stream events (<100ms fill/SL/TP/balance updates).
    pub async fn handle_user_data_event(&self, ev: BinanceUserDataEvent) {
        match ev {
            BinanceUserDataEvent::OrderTradeUpdate {
                symbol,
                client_order_id,
                order_status,
                order_type,
                avg_price,
                filled_qty,
                realized_profit,
                ..
            } => {
                // PARTIALLY_FILLED / CANCELED / REJECTED on a protective or
                // entry order (or any order while a position is open) can
                // leave protection/quantity stale: reconcile, don't wait
                // for the periodic tick.
                let protective_or_entry = ["HSL_", "TP1_", "WTP_", "ENT_"]
                    .iter()
                    .any(|p| client_order_id.starts_with(p));
                let has_open = self.portfolio.read().unwrap().open_positions.contains_key(&symbol);
                if matches!(
                    order_status.as_str(),
                    "FILLED" | "EXPIRED" | "PARTIALLY_FILLED" | "CANCELED" | "REJECTED"
                ) && (has_open || protective_or_entry)
                {
                    self.push_live_event(
                        "execution",
                        if realized_profit >= Decimal::ZERO {
                            "success"
                        } else {
                            "warn"
                        },
                        Some(symbol.clone()),
                        format!("Exchange {order_type} {order_status} ({client_order_id})"),
                        format!("qty={filled_qty} @ {avg_price} | rp={realized_profit} USDT"),
                    );
                    if let Err(e) = self.run_reconciliation().await {
                        warn!(symbol = %symbol, status = %order_status, error = %e,
                            "User-data triggered reconciliation failed");
                    }
                }
            }
            BinanceUserDataEvent::AccountUpdate {
                wallet_balance,
                reason,
            } => {
                if let Some(wb) = wallet_balance {
                    if wb > Decimal::ZERO && self.portfolio.read().unwrap().open_positions.is_empty() {
                        let is_transfer = reason.eq_ignore_ascii_case("DEPOSIT")
                            || reason.eq_ignore_ascii_case("WITHDRAW");
                        if let Some(delta) = self
                            .portfolio
                            .write()
                            .unwrap()
                            .sync_external_balance_change(wb, is_transfer)
                        {
                            self.push_live_event(
                                "account",
                                "info",
                                None,
                                format!("Account balance synced ({reason})"),
                                format!("Delta {delta} USDT -> Equity ${}", wb.round_dp(2)),
                            );
                            self.persist_risk_state();
                        }
                    }
                }
            }
            BinanceUserDataEvent::Connected => {
                self.push_live_event(
                    "stream",
                    "success",
                    None,
                    "Private User Data Stream connected",
                    "Real-time <100ms ORDER_TRADE_UPDATE & ACCOUNT_UPDATE active",
                );
                // Reconcile immediately after (re)connect so no fills/SL/TP during any disconnect gap are missed!
                if let Err(e) = self.run_reconciliation().await {
                    warn!(error = %e, "Post-reconnect reconciliation after User Data Stream connect failed");
                }
            }
            BinanceUserDataEvent::ListenKeyExpired => {
                warn!("Binance listenKey expired; re-establishing Private User Data Stream");
            }
            BinanceUserDataEvent::Disconnected { reason } => {
                warn!(reason = %reason, "Binance Private User Data Stream disconnected");
                self.notifications.emit(
                    "SYSTEM_ALERT",
                    Symbol::new("PORTFOLIO"),
                    None,
                    format!("ALERT: Private User Data Stream disconnected ({reason}). Reconnecting with jittered backoff."),
                );
            }
        }
    }

    pub fn push_live_event(
        &self,
        category: &str,
        severity: &str,
        symbol: Option<Symbol>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let seq = self.feed_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let item = LiveEventFeedItem {
            seq,
            timestamp: Utc::now(),
            category: category.to_string(),
            severity: severity.to_string(),
            symbol,
            title: title.into(),
            detail: detail.into(),
        };
        let mut q = self.live_feed.write().unwrap();
        if q.len() >= 120 {
            q.pop_front();
        }
        q.push_back(item);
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
            // Nothing persisted yet = first run on this database: the anchors
            // still hold `initial_equity_usdt`, a config guess. Measured against
            // it, a smaller wallet looks like a drawdown (positions closed,
            // entries halted for good) and a larger one hides a real loss.
            let first_run = matches!(self.store.get_system_state(domain::DRAWDOWN_ANCHORS_STATE_KEY), Ok(None))
                && matches!(self.store.get_system_state("portfolio_risk_state"), Ok(None));
            let mut balance = self.exchange.fetch_account_balance().await;
            if first_run {
                // The loss limits need a real reference: no balance, no start.
                let bal = balance?;
                if bal.total_wallet_balance <= Decimal::ZERO {
                    return Err(DomainError::Validation("the futures wallet is empty; deposit before the first start".into()));
                }
                balance = Ok(bal);
            }
            if let Ok(bal) = balance {
                if bal.total_wallet_balance > Decimal::ZERO {
                    // Merge into persisted anchors: NEVER reset peak/day/week
                    // to the current balance (that would mask drawdown).
                    let (peak, day, week) = {
                        let mut anchors = self.drawdown_anchors.write().unwrap();
                        if first_run {
                            *anchors = domain::DrawdownAnchors::new(bal.total_wallet_balance, Utc::now());
                        }
                        merge_bootstrap_anchors(&mut anchors, bal.total_wallet_balance, Utc::now())
                    };
                    let mut book = self.portfolio.write().unwrap();
                    book.equity_usdt = bal.total_wallet_balance;
                    book.peak_equity_usdt = peak.max(bal.total_wallet_balance);
                    book.day_start_equity_usdt = day;
                    book.week_start_equity_usdt = week;
                    drop(book);
                    self.persist_risk_state();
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
        if self.config.engine.mode == domain::ExecutionMode::Live {
            // A held position cannot be protected with guessed tick and lot
            // sizes: the daemon waits and starts over instead.
            specs_result = Ok(specs_result?);
        }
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
            Err(e) => {
                warn!("contract specs unavailable after retries: {e}; entries held, retrying every minute");
                self.schedule_contract_specs_retry(Utc::now());
            }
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

        // 3. Seed BTCUSDT benchmark (always required for Breadth / Shock / RS vs BTC) plus any optional
        //    configured universe symbols & already-open SQLite positions.
        let mut seed_syms: Vec<Symbol> = vec![Symbol::new("BTCUSDT")];
        for u in &self.config.exchange.universe {
            let sym = Symbol::new(u);
            if !seed_syms.contains(&sym) {
                seed_syms.push(sym);
            }
        }
        if let Ok(saved_open) = self.store.load_open_positions() {
            for p in saved_open {
                if !seed_syms.contains(&p.symbol) {
                    seed_syms.push(p.symbol);
                }
            }
        }
        futures_util::future::join_all(
            seed_syms.iter().map(|sym| self.refresh_symbol_data(sym)),
        )
        .await;
        let universe = seed_syms;

        // 4. Reconcile SQLite WAL FSM state with authoritative Binance Futures positions
        if self.config.engine.mode == domain::ExecutionMode::Shadow {
            self.push_live_event(
                "reconcile",
                "info",
                None,
                "Shadow bootstrap online",
                "Connected to live Binance public feeds; private exchange calls disabled",
            );
            return Ok(ReconciliationReport {
                reconciled: true,
                local_positions_loaded: 0,
                exchange_positions_found: 0,
                quantity_mismatches_fixed: 0,
                orphan_exchange_positions_adopted: 0,
                stale_local_positions_closed: 0,
                missing_sl_restored: 0,
                missing_tp1_restored: 0,
                missing_wtp_restored: 0,
                unknown_entry_orders_canceled: 0,
                failures: 0,
                duplicate_orders_canceled: 0,
                actions: vec!["Shadow mode: skipped private exchange reconciliation".into()],
                closed_trades: Vec::new(),
                closed_meta: Vec::new(),
                executed_at: Utc::now(),
            });
        }
        let report = self.run_reconciliation().await?;
        self.push_live_event(
            "reconcile",
            "success",
            None,
            "Engine bootstrap complete",
            format!(
                "Loaded {} contract specs, {} universe symbols, reconciled {} exchange positions",
                self.specs.read().unwrap().len(),
                universe.len(),
                report.exchange_positions_found
            ),
        );
        Ok(report)
    }

    /// Returns current 1-minute Binance REST API weight utilization ratio in `[0.0, 1.0+]`.
    pub fn api_weight_utilization(&self) -> f64 {
        let used = self.exchange.rate_limit_used_weight() as f64;
        let max_w = self.config.exchange.max_weight_per_minute.max(1) as f64;
        used / max_w
    }

    /// Fetches `/fapi/v1/ticker/24hr` (40 weight) with an in-memory TTL cache (25s in Live/Shadow mode),
    /// slashing ticker polling cost by >80% with zero impact on 5m strategy accuracy.
    pub async fn fetch_24h_tickers_cached(
        &self,
        ttl_secs: i64,
    ) -> Result<Vec<domain::Ticker24h>, DomainError> {
        if ttl_secs > 0 {
            let now = Utc::now();
            if let Some((fetched_at, ref tickers)) = *self.cached_tickers_24h.read().unwrap() {
                if (now - fetched_at).num_seconds() < ttl_secs && !tickers.is_empty() {
                    return Ok(tickers.clone());
                }
            }
        }
        let tickers = self.exchange.fetch_24h_tickers().await?;
        *self.cached_tickers_24h.write().unwrap() = Some((Utc::now(), tickers.clone()));
        Ok(tickers)
    }

    pub async fn refresh_symbol_data(&self, symbol: &Symbol) -> Result<(), DomainError> {
        let start = Instant::now();
        let now_utc = Utc::now();
        let now_ms = now_utc.timestamp_millis();
        self.record_rest_refresh(now_utc);
        let api_util = self.api_weight_utilization();
        let ws_streaming_this_sym = self.is_ws_subscribed(symbol) && self.is_ws_connected();
        let (m5_len, h1_len, trades_len, deriv_len, has_fresh_book) = {
            let md = self.market_data.read().unwrap();
            match md.get(symbol) {
                Some(s) => (
                    s.candles_by_tf
                        .get(&Timeframe::M5)
                        .map(|b| b.len())
                        .unwrap_or(0),
                    s.candles_by_tf
                        .get(&Timeframe::H1)
                        .map(|b| b.len())
                        .unwrap_or(0),
                    s.trades.len(),
                    s.derivatives.len(),
                    s.order_book
                        .as_ref()
                        .map(|b| b.synced && (now_utc - b.updated_at).num_milliseconds() < 5_000)
                        .unwrap_or(false),
                ),
                None => (0, 0, 0, 0, false),
            }
        };
        let (last_h1_ms, last_deriv_ms) = self
            .symbol_refresh_timestamps
            .read()
            .unwrap()
            .get(symbol)
            .copied()
            .unwrap_or((0, 0));

        // WS-First One-Shot Bootstrap + Incremental REST Refresh:
        // - Newly subscribed symbols run 1-shot REST bootstrap for historical candles + OI once;
        //   afterward live WS streams (`aggTrade`, `depth20@500ms`, `forceOrder`, `kline_5m`, `kline_1h`,
        //   `markPrice@1s`) maintain <1s freshness with ZERO periodic REST calls!
        // - When WS is already streaming this symbol, skip 20-weight `/fapi/v1/aggTrades` and skip
        //   `/fapi/v1/depth` if WS `@depth20@500ms` already populated a synced <5s snapshot!
        let m5_limit = if m5_len >= 80 && self.config.engine.mode != domain::ExecutionMode::Paper {
            5
        } else {
            120
        };
        let need_h1 = h1_len < 36 || now_ms.saturating_sub(last_h1_ms) >= 300_000;
        let need_deriv = deriv_len < 2 || now_ms.saturating_sub(last_deriv_ms) >= 45_000;
        let need_oi_seed = deriv_len < 3 && api_util < 0.60;
        let need_trades_seed = !ws_streaming_this_sym && trades_len < 15 && api_util < 0.50;
        let need_book_rest = !(ws_streaming_this_sym && has_fresh_book);

        let candles_5m = self
            .exchange
            .fetch_candles(symbol, Timeframe::M5, m5_limit)
            .await?;
        let candles_1h = if need_h1 {
            self.exchange
                .fetch_candles(symbol, Timeframe::H1, 150)
                .await?
        } else {
            Vec::new()
        };
        let book_opt = if need_book_rest {
            Some(self.exchange.fetch_order_book(symbol, 20).await?)
        } else {
            None
        };

        // Seed 5m Open Interest history + Long/Short ratio ONCE on cold symbols so OI delta,
        // crowding/squeeze detection, and OU basis/funding half-life wake up immediately!
        let oi_hist = if need_oi_seed {
            self.exchange
                .fetch_open_interest_history(symbol, 12)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let ls_ratio = if need_oi_seed {
            self.exchange
                .fetch_long_short_ratio(symbol)
                .await
                .unwrap_or(1.0)
        } else {
            self.market_data
                .read()
                .unwrap()
                .get(symbol)
                .and_then(|s| s.derivatives.latest())
                .map(|d| d.long_short_ratio)
                .unwrap_or(1.0)
        };
        let deriv_opt = if need_deriv {
            let mut d = self.exchange.fetch_derivatives_metrics(symbol).await?;
            if (d.long_short_ratio - 1.0).abs() < 1e-6 && (ls_ratio - 1.0).abs() > 1e-6 {
                d.long_short_ratio = ls_ratio;
            }
            if d.open_interest_delta_pct.abs() < 1e-6 && oi_hist.len() >= 2 {
                let prev_oi = oi_hist[oi_hist.len() - 2].1;
                let cur_oi = if d.open_interest > Decimal::ZERO {
                    d.open_interest
                } else {
                    oi_hist.last().unwrap().1
                };
                if prev_oi > Decimal::ZERO {
                    d.open_interest_delta_pct = (((cur_oi - prev_oi) / prev_oi)
                        * Decimal::new(100, 0))
                    .to_f64()
                    .unwrap_or(0.0);
                }
            }
            Some(d)
        } else {
            None
        };

        // Seed recent aggTrades ONCE on cold symbols when API budget has comfortable headroom (< 50%)
        let seeded_trades = if need_trades_seed {
            self.exchange
                .fetch_recent_trades(symbol, 80)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        {
            let mut md = self.market_data.write().unwrap();
            let mut all_candles_ok = true;
            for c in &candles_5m {
                if md.push_candle(c.clone()).is_err() {
                    all_candles_ok = false;
                }
            }
            if md.merge_candles(&candles_1h).is_err() {
                all_candles_ok = false;
            }
            if let Some(deriv) = deriv_opt {
                if oi_hist.len() >= 2 {
                    for w in oi_hist.windows(2) {
                        let prev_oi = w[0].1;
                        let (ts_ms, cur_oi) = w[1];
                        let delta_pct = if prev_oi > Decimal::ZERO {
                            (((cur_oi - prev_oi) / prev_oi) * Decimal::new(100, 0))
                                .to_f64()
                                .unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        let ts = chrono::TimeZone::timestamp_millis_opt(&Utc, ts_ms)
                            .single()
                            .unwrap_or_else(Utc::now);
                        md.push_derivatives(DerivativesMetrics {
                            symbol: symbol.clone(),
                            mark_price: deriv.mark_price,
                            index_price: deriv.index_price,
                            last_price: deriv.last_price,
                            open_interest: cur_oi,
                            open_interest_delta_pct: delta_pct,
                            funding_rate: deriv.funding_rate,
                            next_funding_time: deriv.next_funding_time,
                            long_short_ratio: deriv.long_short_ratio,
                            basis_bps: deriv.basis_bps,
                            timestamp: ts,
                        });
                    }
                }
                for t in seeded_trades {
                    md.push_trade(t);
                }
                // Apply live order book & live derivatives LAST so `last_update_utc` reflects `Utc::now()`
                if let Some(book) = book_opt {
                    md.set_order_book_snapshot(book);
                }
                md.push_derivatives(deriv);
            } else {
                for t in seeded_trades {
                    md.push_trade(t);
                }
                if let Some(book) = book_opt {
                    md.set_order_book_snapshot(book);
                }
            }
            // Auto-heal transient quarantine once a clean REST refresh succeeds!
            if all_candles_ok {
                md.clear_quarantine(symbol);
            }
        }

        // Update bounded incremental refresh timestamps
        {
            let mut ts_map = self.symbol_refresh_timestamps.write().unwrap();
            if ts_map.len() >= 512 && !ts_map.contains_key(symbol) {
                ts_map.clear();
            }
            let new_h1 = if need_h1 { now_ms } else { last_h1_ms };
            let new_deriv = if need_deriv { now_ms } else { last_deriv_ms };
            ts_map.insert(symbol.clone(), (new_h1, new_deriv));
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

        // Cross-Asset Beta & Idiosyncratic Residual Alpha vs BTCUSDT (0 extra API calls!)
        let alpha_vs_btc = if symbol.as_str() == "BTCUSDT" {
            CrossAssetAlphaContext {
                beta_to_btc: 1.0,
                ..Default::default()
            }
        } else {
            let btc_sym = Symbol::new("BTCUSDT");
            if let Some(btc_state) = md.get(&btc_sym) {
                let btc_5m = btc_state
                    .candles_by_tf
                    .get(&Timeframe::M5)
                    .map(|b| b.as_vec())
                    .unwrap_or_default();
                let btc_1h = btc_state
                    .candles_by_tf
                    .get(&Timeframe::H1)
                    .map(|b| b.as_vec())
                    .unwrap_or_else(|| btc_5m.clone());
                compute_cross_asset_alpha(&ltf, &btc_5m, &htf, &btc_1h)
            } else {
                CrossAssetAlphaContext {
                    beta_to_btc: 1.0,
                    ..Default::default()
                }
            }
        };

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
        let live_eq = self.portfolio.read().unwrap().equity_usdt;
        let target_notional = resolve_capital_profile(live_eq, &self.config.risk)
            .max_affordable_notional_usdt
            .to_f64()
            .unwrap_or(50.0);
        let liquidity = analyze_liquidity_for_notional(
            &ltf,
            book_snap.as_ref(),
            self.config.scanner.max_spread_bps.to_f64().unwrap_or(12.0),
            target_notional,
        );
        let regime = assess_regime(&features, &ltf);
        // Regime-aware reliability calibration (isolates Sideways noise from Trending conviction!)
        let cal_mult = self
            .accountability
            .read()
            .unwrap()
            .calibration_multiplier_for(regime.regime, None);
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
            alpha_vs_btc,
        })
    }

    /// Runs Hierarchical Market Scanner (Broad -> Candidate -> Deep -> Smart Opportunity Cost Ranked)
    /// enriched with Alt/BTC Relative Strength, Market Breadth, BTC Stress Gate, and Pairwise Lower-Tail Deduplication.
    /// Momentum features + stage classification for one symbol from its
    /// M5 candles; caches the snapshot for tournament/mix. `None` =
    /// insufficient history (caller keeps the existing pipeline fallback).
    pub fn momentum_snapshot(&self, sym: &Symbol) -> Option<MomentumSnapshot> {
        let candles = self
            .market_data
            .read()
            .unwrap()
            .get(sym)
            .and_then(|st| st.candles_by_tf.get(&Timeframe::M5))
            .map(|b| b.as_vec())
            .unwrap_or_default();
        let features = momentum::compute_features(&candles, &momentum::FeatureConfig::default())?;
        let class = features.stage(&momentum::StageConfig::default());
        let snap = MomentumSnapshot {
            class,
            side: features.side,
            velocity_atr: features.velocity_atr.unwrap_or(0.0),
            extension_atr: features.extension_atr.unwrap_or(0.0),
        };
        self.momentum_cache.write().unwrap().insert(sym.clone(), snap);
        Some(snap)
    }

    /// Sizing-feasibility pre-check (per symbol/side/setup, cached
    /// rejections) before tournament. `Err(code)` = skip this setup;
    /// other sides/setups for the symbol are unaffected.
    #[allow(clippy::too_many_arguments)]
    pub fn sizing_feasibility_gate(
        &self,
        sym: &Symbol,
        side: domain::Side,
        setup_id: &str,
        entry_price: Decimal,
        hard_sl: Decimal,
        spec: &ContractSpec,
        equity_usdt: Decimal,
        cap_profile: &AdaptiveCapitalProfile,
        friction_bps: f64,
        atr_pct: f64,
        grade_scale: f64,
        kelly_ctx: Option<KellyVolContext>,
    ) -> Result<(), String> {
        let sl_dist_pct = if entry_price > Decimal::ZERO {
            ((entry_price - hard_sl).abs() / entry_price).to_f64().unwrap_or(0.0)
        } else {
            0.0
        };
        let now_unix = Utc::now().timestamp();
        // Unified effective cap: identical function/inputs as sizing
        // (streak effective after decay, grade, drawdown, volatility,
        // heat). Feasibility budget and bump ceiling both use it.
        let snap = self.portfolio.read().unwrap().snapshot(&HashMap::new());
        let cap = effective_risk_cap(
            cap_profile,
            &self.config.risk,
            snap.consecutive_losses,
            grade_scale,
            atr_pct,
            kelly_ctx,
            RiskCapContext {
                daily_drawdown_pct: snap.daily_drawdown_pct,
                weekly_drawdown_pct: snap.weekly_drawdown_pct,
                total_drawdown_pct: snap.total_drawdown_pct,
                portfolio_exposure_pct: snap.exposure_pct_of_equity,
            },
        );
        if cap.hard_halt {
            return Err("drawdown_hard_halt".to_string());
        }
        {
            let cache = self.feasibility_cache.read().unwrap();
            if let Some(reason) = cache.active_rejection_with_cap(
                sym.as_str(),
                side,
                setup_id,
                now_unix,
                sl_dist_pct,
                equity_usdt,
                cap_profile.max_affordable_notional_usdt,
                cap.cap_pct,
            ) {
                return Err(format!("cached:{}", reason.code()));
            }
        }
        let available_margin = snap.available_margin_usdt;
        let inputs = FeasibilityInputs {
            equity_usdt,
            risk_budget_usdt: equity_usdt * cap.cap_pct / Decimal::new(100, 0),
            hard_risk_cap_pct: cap.min_order_cap_pct,
            entry_price,
            hard_sl,
            min_notional_usdt: spec.min_notional,
            cap_notional_usdt: cap_profile.max_affordable_notional_usdt,
            available_margin_usdt: available_margin,
            max_leverage: cap_profile.effective_max_leverage.min(spec.max_leverage),
            friction_bps,
        };
        let verdict = check_sizing_feasibility(&inputs);
        if verdict.feasible {
            self.feasibility_cache
                .write()
                .unwrap()
                .clear(sym.as_str(), side, setup_id);
            Ok(())
        } else {
            self.feasibility_cache.write().unwrap().record_rejection(
                sym.as_str(),
                side,
                setup_id,
                CachedFeasibilityRejection {
                    reason: verdict.reason,
                    sl_dist_pct,
                    equity_usdt,
                    cap_notional_usdt: cap_profile.max_affordable_notional_usdt,
                    effective_cap_pct: cap.cap_pct,
                    cached_at_unix: now_unix,
                },
            );
            Err(verdict.reason.code().to_string())
        }
    }

    pub async fn scan_opportunities(&self) -> Result<Vec<RankedOpportunity>, DomainError> {
        let now_refresh = Utc::now();
        // Keep BTC benchmark fresh BEFORE evaluating BTC shock gate & cross-asset correlations
        // (WS-subscribed BTCUSDT skips periodic REST refresh completely while healthy!).
        let btc_sym = Symbol::new("BTCUSDT");
        if self.symbol_needs_rest_refresh(&btc_sym, now_refresh) {
            let _ = self.refresh_symbol_data(&btc_sym).await;
        }

        let ticker_ttl_secs = if self.config.engine.mode == domain::ExecutionMode::Paper {
            0
        } else {
            25
        };
        let tickers = self.fetch_24h_tickers_cached(ticker_ttl_secs).await?;
        self.self_healing.write().unwrap().record_api_success();
        let btc_live_shock = self
            .analyze_symbol(&btc_sym)
            .map(|a| a.regime.flash_crash_detected)
            .unwrap_or(false);
        let specs_snap = self.specs.read().unwrap().clone();
        let live_eq = self.portfolio.read().unwrap().equity_usdt;
        let cap_profile = resolve_capital_profile(live_eq, &self.config.risk);

        // Compute exact Stage 1->2 hygiene breakdown for glass-box observability
        let mut ex_stable = 0usize;
        let mut ex_non_trading = 0usize;
        let mut ex_unaffordable = 0usize;
        let mut ex_low_vol = 0usize;
        let mut ex_dead = 0usize;
        let mut ex_blowoff = 0usize;
        for t in &tickers {
            if is_excluded_stable_or_fiat_pair(&t.symbol) {
                ex_stable += 1;
                continue;
            }
            if let Some(sp) = specs_snap.get(&t.symbol) {
                if sp.status != ContractStatus::Trading {
                    ex_non_trading += 1;
                    continue;
                }
                if sp.min_notional > cap_profile.max_affordable_notional_usdt {
                    ex_unaffordable += 1;
                    continue;
                }
            }
            if t.quote_volume_24h < self.config.scanner.min_24h_quote_volume_usdt
                || t.last_price <= Decimal::ZERO
                || t.low_24h <= Decimal::ZERO
                || t.high_24h < t.low_24h
            {
                ex_low_vol += 1;
                continue;
            }
            let range_pct = ((t.high_24h - t.low_24h) / t.low_24h)
                .to_f64()
                .unwrap_or(0.0)
                * 100.0;
            let abs_chg = t.price_change_pct_24h.abs();
            if range_pct < 1.2 && abs_chg < 0.4 {
                ex_dead += 1;
                continue;
            }
            if abs_chg > 45.0 && range_pct > 55.0 {
                ex_blowoff += 1;
            }
        }

        let risk_budget = (cap_profile.equity_usdt
            * cap_profile.effective_max_risk_per_trade_pct
            / Decimal::new(100, 0))
        .to_f64()
        .unwrap_or(0.0);

        // 100% Pure Market-Driven Tier-Aware Selection (Nano -> Micro -> Mini -> Small -> Standard -> Institutional):
        // ZERO hardcoded VIP pair injection — majors (BTC, ETH, SOL, XRP, DOGE, etc.) compete on equal footing
        // with every active Binance Futures perpetual!
        let (candidates, breadth) = self.scanner.select_candidates_for_tier(
            &tickers,
            Some(&specs_snap),
            Some(cap_profile.max_affordable_notional_usdt),
            Some(risk_budget),
            btc_live_shock,
        );
        *self.last_breadth.write().unwrap() = breadth.clone();
        // Adaptive Momentum funnel: cross-sectional ignition scoring +
        // lane quotas (20/15/10/5 scaled to candidate_limit) order the
        // deep-probe pool. Fresh ignition can outrank slow majors;
        // rotation guarantees longest-unseen symbols re-enter.
        let candidates = {
            let cycle = self.funnel_cycle.fetch_add(1, Ordering::Relaxed) + 1;
            let total = candidates.len().max(1) as f64;
            let scale = |share: f64| ((total * share).round() as usize).max(1);
            let quotas = momentum::discovery::FunnelQuotas {
                ignition: scale(0.40),
                established: scale(0.30),
                liquidity: scale(0.20),
                rotation: scale(0.10),
            };
            let last = self.funnel_last_selected.read().unwrap().clone();
            let (ordered, assignments) =
                momentum_wiring::funnel_reorder(candidates, &last, quotas);
            {
                let mut last = self.funnel_last_selected.write().unwrap();
                for sym in assignments.keys() {
                    last.insert(sym.clone(), cycle);
                }
            }
            let lane_count = |lane: momentum::discovery::Lane| {
                assignments.values().filter(|a| a.lane == lane).count()
            };
            info!(
                cycle,
                ignition = lane_count(momentum::discovery::Lane::Ignition),
                established = lane_count(momentum::discovery::Lane::Established),
                liquidity = lane_count(momentum::discovery::Lane::Liquidity),
                rotation = lane_count(momentum::discovery::Lane::Rotation),
                top_ignition = ordered.first().map(|c| c.symbol.as_str()).unwrap_or("-"),
                "Momentum funnel quotas ordered deep-probe pool"
            );
            // Warm up likely movers first. This only orders the deep probe; the
            // trend rule itself runs on every pair of `trend_universe`.
            let mut ordered = ordered;
            momentum_wiring::promote_trend_lane(&mut ordered, self.config.scanner.deep_limit);
            *self.trend_lane.write().unwrap() =
                self.trend_universe(&tickers, cap_profile.max_affordable_notional_usdt);
            ordered
        };
        let rs_map: HashMap<Symbol, f64> = candidates
            .iter()
            .map(|c| (c.symbol.clone(), c.relative_strength_vs_btc))
            .collect();

        // Adaptive Multi-Batch Market Fallback (budget-aware so API weight stays far below 429):
        // When API weight utilization >= 55%, restrict probe to Top-10 deep_limit (no extra batch bursts!).
        let target_viable = self.config.scanner.deep_limit.max(1).min(candidates.len());
        let api_util_scan = self.api_weight_utilization();
        let max_deep_probe = if api_util_scan >= 0.55 {
            target_viable
        } else {
            candidates
                .len()
                .min(self.config.scanner.deep_limit.max(10) * 3)
                .min(30)
        };
        let mut cursor = 0usize;
        let mut deep_syms_probed: Vec<Symbol> = Vec::new();
        let mut viable_syms: Vec<Symbol> = Vec::new();
        let mut funding_rates_bps: HashMap<Symbol, f64> = HashMap::new();
        let mut alpha_context_map: HashMap<Symbol, (f64, f64, f64)> = HashMap::new();
        let mut inferred_side_map: HashMap<Symbol, domain::Side> = HashMap::new();
        let mut inputs = Vec::new();
        let mut skipped_quarantined = 0usize;
        let mut skipped_tradfi = 0usize;
        let mut skipped_size_infeasible = 0usize;
        let mut skipped_exhausted = 0usize;

        while cursor < max_deep_probe && inputs.len() < target_viable {
            let batch_size = if cursor == 0 {
                self.config.scanner.deep_limit.max(1)
            } else {
                8
            };
            let end = (cursor + batch_size).min(max_deep_probe);
            let batch_syms: Vec<Symbol> = candidates[cursor..end]
                .iter()
                .map(|c| c.symbol.clone())
                .collect();
            cursor = end;
            if batch_syms.is_empty() {
                break;
            }
            deep_syms_probed.extend(batch_syms.iter().cloned());

            // Dynamic WS Subscribe FIRST (1-shot subscribe with 5-minute grace period, up to 100 symbols):
            // Ensures newly discovered deep-scan candidates immediately attach to Binance WS streams,
            // while already-subscribed warm symbols skip REST refresh completely!
            if matches!(
                self.config.engine.mode,
                domain::ExecutionMode::Live | domain::ExecutionMode::Shadow
            ) {
                self.reconcile_deep_scan_ws_pool(&deep_syms_probed, now_refresh);
            }

            // Refresh ONLY symbols needing 1-shot initial candle bootstrap or genuine stale recovery
            // (warm WS-subscribed symbols execute ZERO REST calls!).
            let stale_syms: Vec<Symbol> = batch_syms
                .iter()
                .filter(|sym| self.symbol_needs_rest_refresh(sym, now_refresh))
                .cloned()
                .collect();
            if !stale_syms.is_empty() {
                futures_util::future::join_all(
                    stale_syms.iter().map(|sym| self.refresh_symbol_data(sym)),
                )
                .await;
            }

            for sym in &batch_syms {
                if inputs.len() >= target_viable {
                    break;
                }
                // Skip quarantined symbols so broken feeds NEVER hog Top-3 ranking slots!
                if self.market_data.read().unwrap().is_quarantined(sym) {
                    skipped_quarantined += 1;
                    continue;
                }
                if let Some(code) = scan_candidate_block_reason(
                    specs_snap.get(sym),
                    self.config.engine.mode != domain::ExecutionMode::Paper
                        && specs_snap.len() >= 100,
                    self.config.exchange.allow_tradfi_perpetuals,
                    cap_profile.max_affordable_notional_usdt,
                ) {
                    if code == "MIN_NOTIONAL_EXCEEDS_TIER_CAP" {
                        skipped_size_infeasible += 1;
                    } else {
                        skipped_tradfi += 1;
                    }
                    info!(symbol = %sym, reason = code, "Scan-stage filter excluded deep candidate");
                    continue;
                }
                if let Ok(a) = self.analyze_symbol(sym) {
                    if a.features.last_price <= 0.0 || a.features.atr_pct <= 0.0 {
                        continue;
                    }
                    let max_corr = self.portfolio.read().unwrap().max_correlation_with_open(sym);
                    // Structural-Cue Side Inference for Sideways/Transition symbols where 3-state `preferred_side` is None:
                    // Prevents Mean-Reversion, Liquidity Sweep Reclaim, Squeeze Reversal & Volatility Squeeze Expansion
                    // candidates from being silently dropped before Stage 06 strategy evaluation!
                    let inferred_side = if a.prediction.preferred_side.is_some() {
                        None
                    } else if a.structure.ssl_sweep_reclaim
                        || a.structure.bear_trap_detected
                        || a.structure.price_in_bullish_fvg
                        || a.structure.bullish_regular_divergence
                        || a.structure.recent_breakout_retest_long
                        || a.derivatives.short_squeeze_score >= 58.0
                    {
                        Some(domain::Side::Long)
                    } else if a.structure.bsl_sweep_reclaim
                        || a.structure.bull_trap_detected
                        || a.structure.price_in_bearish_fvg
                        || a.structure.bearish_regular_divergence
                        || a.structure.recent_breakout_retest_short
                        || a.derivatives.long_squeeze_score >= 58.0
                    {
                        Some(domain::Side::Short)
                    } else if a.features.z_score_from_kalman <= -1.0 {
                        Some(domain::Side::Long)
                    } else if a.features.z_score_from_kalman >= 1.0 {
                        Some(domain::Side::Short)
                    } else if a.features.bb_width_percentile <= 0.30
                        && a.structure.last_candle_body_ratio >= 0.45
                    {
                        Some(if a.structure.last_candle_bullish {
                            domain::Side::Long
                        } else {
                            domain::Side::Short
                        })
                    } else if a.structure.mtf_aligned_long {
                        Some(domain::Side::Long)
                    } else if a.structure.mtf_aligned_short {
                        Some(domain::Side::Short)
                    } else {
                        None
                    };
                    if let Some(inferred) = inferred_side {
                        inferred_side_map.insert(sym.clone(), inferred);
                    }
                    let effective_side = a.prediction.preferred_side.or(inferred_side);
                    let est_rr = if let Some(side) = effective_side {
                        let spot = Decimal::try_from(a.features.last_price).unwrap_or(Decimal::ONE);
                        let sl_dist = Decimal::try_from(
                            (a.features.atr * 1.8).max(a.features.last_price * 0.004),
                        )
                        .unwrap_or(Decimal::ONE);
                        let sl = match side {
                            domain::Side::Long => (spot - sl_dist).max(Decimal::new(1, 8)),
                            domain::Side::Short => spot + sl_dist,
                        };
                        build_predictive_tp_plan(
                            spot,
                            sl,
                            side,
                            &a.features,
                            &a.structure,
                            &a.liquidity,
                        )
                        .expected_rr
                        .to_f64()
                        .unwrap_or(1.8)
                    } else {
                        1.8
                    };
                    // Momentum stage (deep candidates): log stage + reason
                    // every cycle; exhausted aligned with the trade side
                    // blocks chase entries. No snapshot = insufficient
                    // history, existing pipeline continues as fallback.
                    match self.momentum_snapshot(sym) {
                        Some(snap) => {
                            let aligned = snap.side.is_some()
                                && effective_side.is_some()
                                && snap.side == effective_side;
                            info!(
                                symbol = %sym,
                                momentum_stage = snap.class.as_str(),
                                momentum_side = ?snap.side,
                                velocity_atr = snap.velocity_atr,
                                extension_atr = snap.extension_atr,
                                no_trade_reason = if snap.class == momentum::MomentumClass::Exhausted && aligned {
                                    momentum::NoTradeReason::ExhaustedNoChase.as_str()
                                } else if snap.class == momentum::MomentumClass::None {
                                    momentum::NoTradeReason::Chop.as_str()
                                } else {
                                    "none"
                                },
                                "Momentum classification (deep candidate)"
                            );
                            if snap.class == momentum::MomentumClass::Exhausted && aligned {
                                skipped_exhausted += 1;
                                continue;
                            }
                        }
                        None => {
                            info!(
                                symbol = %sym,
                                no_trade_reason = momentum::NoTradeReason::InsufficientHistory.as_str(),
                                "Momentum features unavailable; pipeline fallback"
                            );
                        }
                    }
                    // Sizing-feasibility pre-check per candidate (cached).
                    {
                        let entry_dec =
                            Decimal::try_from(a.features.last_price).unwrap_or(Decimal::ONE);
                        let sl_dist_dec = Decimal::try_from(
                            (a.features.atr * 1.8).max(a.features.last_price * 0.004),
                        )
                        .unwrap_or(Decimal::ONE);
                        let gate_side = effective_side.unwrap_or(domain::Side::Long);
                        let hard_sl_dec = match gate_side {
                            domain::Side::Long => (entry_dec - sl_dist_dec).max(Decimal::new(1, 8)),
                            domain::Side::Short => entry_dec + sl_dist_dec,
                        };
                        let spec_for_gate = specs_snap
                            .get(sym)
                            .cloned()
                            .unwrap_or_else(|| ContractSpec::default_usdt_perp(sym.as_str()));
                        let friction_bps = self.config.exchange.taker_fee_bps.to_f64().unwrap_or(5.0)
                            * 2.0
                            + a.liquidity.spread_bps
                            + a.liquidity.effective_slippage_bps();
                        if let Err(code) = self.sizing_feasibility_gate(
                            sym,
                            gate_side,
                            "scan_atr18",
                            entry_dec,
                            hard_sl_dec,
                            &spec_for_gate,
                            live_eq,
                            &cap_profile,
                            friction_bps,
                            a.features.atr_pct,
                            1.0,
                            None,
                        ) {
                            skipped_size_infeasible += 1;
                            info!(
                                symbol = %sym, side = ?gate_side, reason = %code,
                                no_trade_reason = ObsNoTradeReason::MinNotionalExceedsRisk.code(),
                                "Sizing feasibility pre-check rejected deep candidate"
                            );
                            continue;
                        }
                    }
                    viable_syms.push(sym.clone());
                    funding_rates_bps.insert(sym.clone(), a.derivatives.funding_rate_bps);
                    alpha_context_map.insert(
                        sym.clone(),
                        (
                            a.alpha_vs_btc.beta_to_btc,
                            a.alpha_vs_btc.residual_alpha_5m_pct,
                            a.alpha_vs_btc.btc_momentum_15m_pct,
                        ),
                    );
                    inputs.push(OpportunityInput {
                        prediction: a.prediction,
                        liquidity: a.liquidity,
                        max_corr_with_open: max_corr,
                        est_rr,
                        relative_strength_vs_btc: rs_map.get(sym).copied().unwrap_or(0.0),
                    });
                }
            }
        }

        // Refresh BTC + all pairwise Spearman/Lower-Tail Dependence stress correlations on viable pool
        let corr_pool = if !viable_syms.is_empty() {
            &viable_syms
        } else {
            &deep_syms_probed
        };
        // Finalize Dynamic WS pool reconciliation (5-minute grace period, max 100 symbols = 600 streams,
        // permanently pinning BTCUSDT, open positions, and active PullbackWatchlist setups).
        let ws_reconcile = self.reconcile_deep_scan_ws_pool(corr_pool, Utc::now());
        let oldest_cand_age = self.oldest_data_age_ms(corr_pool, Utc::now());
        let rest_per_min = self.rest_refreshes_last_min();
        let pairwise_stress = self.refresh_pairwise_stress_correlations(corr_pool);
        let deep_syms = deep_syms_probed;
        let taker_bps = self
            .config
            .exchange
            .taker_fee_bps
            .to_f64()
            .unwrap_or(5.0);
        info!(
            skipped_tradfi,
            skipped_size_infeasible,
            skipped_exhausted,
            skipped_quarantined,
            viable = viable_syms.len(),
            "Scan funnel no-trade accounting (tradfi/size/exhausted/quarantine)"
        );
        let ranked = self.scanner.rank_opportunities_smart_v4(
            &inputs,
            &breadth,
            &pairwise_stress,
            Some(&funding_rates_bps),
            Some(&alpha_context_map),
            Some(&inferred_side_map),
            taker_bps,
        );

        let mut pair_list: Vec<PairwiseCorrEntry> = pairwise_stress
            .iter()
            .filter(|((a, b), _)| a.as_str() < b.as_str())
            .map(|((a, b), &c)| PairwiseCorrEntry {
                symbol_a: a.clone(),
                symbol_b: b.clone(),
                stress_corr: c,
            })
            .collect();
        pair_list.sort_by(|a, b| {
            b.stress_corr
                .partial_cmp(&a.stress_corr)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        pair_list.truncate(20);

        let (cov_shrink, cov_assets, cov_matrix) = {
            let book = self.portfolio.read().unwrap();
            match &book.shrinkage_cov {
                Some(cov) => (
                    Some(cov.shrinkage_intensity),
                    cov.assets.clone(),
                    cov.matrix.clone(),
                ),
                None => (None, Vec::new(), Vec::new()),
            }
        };

        let funnel = ScannerFunnelSummary {
            total_tickers_fetched: tickers.len(),
            excluded_stable_or_fiat: ex_stable,
            excluded_non_trading: ex_non_trading,
            excluded_unaffordable_notional: ex_unaffordable,
            excluded_low_volume_or_invalid: ex_low_vol,
            excluded_dead_or_flat: ex_dead,
            excluded_blowoff: ex_blowoff,
            candidates_selected: candidates.len(),
            deep_pool_count: deep_syms.len(),
            skipped_quarantined,
            skipped_tradfi,
            skipped_size_infeasible,
            ranked_opportunities: ranked.len(),
            cluster_deduplicated_count: ranked.iter().filter(|r| r.cluster_deduplicated).count(),
            breadth,
            top_candidates: candidates.into_iter().take(20).collect(),
            ranked: ranked.clone(),
            pairwise_top_correlations: pair_list,
            cov_shrinkage_intensity: cov_shrink,
            cov_assets,
            cov_matrix,
            ws_subscribed_symbols_count: ws_reconcile.total_subscribed,
            ws_grace_symbols_count: ws_reconcile.in_grace_count,
            ws_connected: self.is_ws_connected(),
            oldest_candidate_data_age_ms: oldest_cand_age,
            rest_refreshes_last_min: rest_per_min,
        };
        *self.latest_funnel.write().unwrap() = funnel;

        Ok(ranked)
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
        let _entry_guard = self.entry_book_lock.lock().await;
        let _guard = self.guardian_lock.lock().await;
        let specs = self.specs.read().unwrap().clone();
        let mut book = self.portfolio.read().unwrap().clone();
        let report = self.reconciliation.reconcile_all(&mut book, &specs).await?;
        self.self_healing.write().unwrap().record_api_success();
        // If exchange-side Hard SL or Windfall TP Ceiling closed a position between guardian ticks,
        // synchronize authoritative wallet balance so realized PnL, drawdown, and loss streak stay exact,
        // and feed every reconciled trade into adaptive learning, evolution rollback, cooldowns, notifications, and live event bus!
        let mut closed_syms_for_ws: Vec<Symbol> = Vec::new();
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
            let tier = resolve_capital_profile(book.equity_usdt, &self.config.risk).tier;
            for record in &report.closed_trades {
                closed_syms_for_ws.push(record.symbol.clone());
                self.set_symbol_cooldown(&record.symbol, record.exit_reason, tier);
                let rolling_exp = {
                    let mut learning = self.learning.write().unwrap();
                    learning.record_trade(record);
                    learning
                        .summary()
                        .strategy_stats
                        .into_iter()
                        .find(|s| s.strategy_id == record.strategy_id && s.regime == record.regime)
                        .map(|s| (s.total_trades, s.rolling_recent_expectancy_r))
                };
                if let Some((cnt, exp_r)) = rolling_exp {
                    if cnt >= 10 {
                        let _ = self
                            .evolution
                            .write()
                            .unwrap()
                            .check_auto_rollback(&record.strategy_id, exp_r);
                    }
                }
                // Feed exchange-side reconciled closes (Hard SL / Windfall TP / Trailing SL) into
                // Counterfactual Intelligence, Closed-Loop Auto-Tuner & Accountability Calibration too!
                if let Some(meta) = report.closed_meta.iter().find(|m| m.trade_id == record.trade_id) {
                    self.reentry_shadow.write().unwrap().record_outcome(
                        &record.symbol,
                        record
                            .attribution
                            .get("reentry_seq_6h")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(1) as u32,
                        record.r_multiple.to_f64().unwrap_or(0.0),
                        record.net_pnl.to_f64().unwrap_or(0.0),
                        record.exit_reason.as_report_reason(),
                        record.closed_at,
                    );
                    if let Some(candles) = self
                        .market_data
                        .read()
                        .unwrap()
                        .get(&record.symbol)
                        .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                        .map(|b| b.as_vec())
                    {
                        let post_candles = post_entry_candles(&candles, record.opened_at);
                        let fee_r = actual_fee_r_cost(record, meta.hard_sl);
                        let cf = evaluate_counterfactual(
                            record,
                            meta.hard_sl,
                            &meta.tp_plan,
                            &post_candles,
                            fee_r,
                        );
                        let mfe_f = record.mfe_r.to_f64().unwrap_or(0.0);
                        self.learning.write().unwrap().record_counterfactual(
                            cf.actual_net_r,
                            mfe_f,
                            &cf.best_alternative,
                            cf.regret_r,
                        );
                        if let Err(e) = self.store.insert_counterfactual(&StoredCounterfactual {
                            cf_id: cf.cf_id,
                            trade_id: cf.trade_id,
                            symbol: cf.symbol.clone(),
                            actual_net_r: cf.actual_net_r,
                            mfe_r: mfe_f,
                            tp1_full_r: cf.tp1_full_r,
                            tp2_full_r: cf.tp2_full_r,
                            trailing_only_r: cf.trailing_only_r,
                            hold_tp3_r: cf.hold_tp3_r,
                            no_trade_r: cf.no_trade_r,
                            best_alternative: cf.best_alternative.clone(),
                            regret_r: cf.regret_r,
                            created_at: cf.created_at,
                        }) {
                            error!(symbol = %record.symbol, error = %e, "Failed persisting reconciled counterfactual to SQLite");
                        }
                    }
                    let pred_prob = self
                        .analyze_symbol(&record.symbol)
                        .map(|a| (a.prediction.directional_confidence_0_100 / 100.0).clamp(0.05, 0.95))
                        .unwrap_or(0.55);
                    self.accountability
                        .write()
                        .unwrap()
                        .record_resolved_with_context(
                            record.regime,
                            record.side,
                            pred_prob,
                            record.net_pnl > Decimal::ZERO,
                        );
                }
                let close_body = NotificationService::format_close_report(
                    record,
                    "Closed on exchange (detected and reconciled against Binance positions)",
                );
                self.notifications.emit(
                    "CLOSE",
                    record.symbol.clone(),
                    Some(record.position_id),
                    close_body,
                );
                self.push_live_event(
                    "trade",
                    if record.net_pnl >= Decimal::ZERO {
                        "success"
                    } else {
                        "warn"
                    },
                    Some(record.symbol.clone()),
                    format!("Reconciled exchange close ({:?})", record.exit_reason),
                    format!(
                        "{} net={} USDT ({}R)",
                        record.side, record.net_pnl, record.r_multiple
                    ),
                );
                self.bus.publish(EngineEvent::TradeClosed(record.clone()));
            }
        }
        *self.portfolio.write().unwrap() = book;
        for sym in closed_syms_for_ws {
            self.maybe_unsubscribe_ws(&sym);
        }
        if report.stale_local_positions_closed > 0 {
            self.persist_risk_state();
        }
        *self.last_reconciliation.write().unwrap() = Some(report.clone());
        Ok(report)
    }

    /// Real-Time Position Guardian tick (P0/P1/P2 priority):
    /// Monitors every active position's thesis, profit protection, adaptive trailing, and 13 exit triggers.
    /// Also refreshes operational mode & daily rollover even when flat so mode recovery never deadlocks!
    /// Flat re-query: `Some(true)` only when the exchange reports no
    /// position (or dust <= 1 lot) for `sym`; `None` when unknown.
    async fn exchange_flat(&self, sym: &Symbol, lot_size: Decimal) -> Option<bool> {
        match self.exchange.fetch_open_positions().await {
            Ok(positions) => Some(
                positions
                    .iter()
                    .filter(|p| &p.symbol == sym)
                    .all(|p| p.quantity.abs() <= lot_size.abs()),
            ),
            Err(e) => {
                warn!(symbol = %sym, error = %e, "Flat re-query failed; treating exchange state as unknown");
                None
            }
        }
    }

    /// Replace protective SL; on error log + alarm and revert `active_sl`
    /// to `revert_price` unless the new SL verified resting (id changed).
    /// Returns true when the attempted price is the live protection.
    async fn replace_sl_or_alarm(
        &self,
        pos: &mut Position,
        spec: &ContractSpec,
        target_sl: Decimal,
        qty: Decimal,
        tag: &str,
        revert_price: Decimal,
    ) -> bool {
        let old_sl_id = pos.exchange_sl_order_id.clone();
        match self
            .execution
            .replace_protective_sl(pos, spec, target_sl, qty, tag)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                let live_price = sl_price_after_replace_error(
                    &old_sl_id,
                    &pos.exchange_sl_order_id,
                    revert_price,
                    target_sl,
                );
                pos.active_sl = live_price;
                error!(
                    symbol = %pos.symbol, error = %e, tag,
                    attempted_sl = %target_sl, live_sl = %live_price,
                    "ALARM: replace_protective_sl failed; active_sl NOT advanced past verified protection"
                );
                self.notifications.emit(
                    "SYSTEM_ALERT",
                    pos.symbol.clone(),
                    Some(pos.position_id),
                    format!(
                        "ALARM: SL replace ({tag}) failed on {}: {e}. Live active_sl={} (attempted {}).",
                        pos.symbol, live_price, target_sl
                    ),
                );
                self.push_live_event(
                    "guardian",
                    "danger",
                    Some(pos.symbol.clone()),
                    format!("SL replace failed on {} ({tag})", pos.symbol),
                    format!("{e} | live active_sl={live_price}, attempted={target_sl}"),
                );
                live_price == target_sl
            }
        }
    }

    /// Cancel the resting exchange TP1 after an internal partial TP1 fill
    /// so a stale-quantity TP1 cannot double-close the runner.
    async fn cancel_resting_exchange_tp1(&self, pos: &mut Position) {
        if let Some(old_tp1) = pos.exchange_tp1_order_id.take() {
            match self
                .exchange
                .cancel_order(&pos.symbol, &old_tp1, PriorityLevel::P1)
                .await
            {
                Ok(()) => {
                    pos.tp1_exchange_status = Some("canceled_after_partial_fill".into());
                }
                Err(e) => {
                    error!(symbol = %pos.symbol, tp1 = %old_tp1, error = %e,
                        "ALARM: failed cancelling resting exchange TP1 after partial TP1 fill; reconciliation must clean");
                    pos.tp1_exchange_status = Some("cancel_failed".into());
                    self.notifications.emit(
                        "SYSTEM_ALERT",
                        pos.symbol.clone(),
                        Some(pos.position_id),
                        format!("ALARM: resting TP1 cancel failed on {} ({old_tp1}): {e}", pos.symbol),
                    );
                }
            }
        }
    }

    pub async fn run_position_guardian_tick(&self) -> Result<(), DomainError> {
        self.last_guardian_tick_ms
            .store(Utc::now().timestamp_millis(), Ordering::Relaxed);
        let _guard = self.guardian_lock.lock().await;
        let (mode, breaker) = self.refresh_operational_mode(Utc::now());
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
        let is_shadow = self.config.engine.mode == domain::ExecutionMode::Shadow;

        // In Live/Shadow mode, open positions are permanently pinned on WS (receiving 500ms book &
        // 1s markPrice updates). Only invoke REST recovery if an open position genuinely goes stale
        // (> stale_data_max_age_ms), and poll OI gently every 120s when API weight has headroom.
        if matches!(
            self.config.engine.mode,
            domain::ExecutionMode::Live | domain::ExecutionMode::Shadow
        ) {
            let now_chk = Utc::now();
            let now_chk_ms = now_chk.timestamp_millis();
            for sym in &open_syms {
                let last_deriv_ms = self
                    .symbol_refresh_timestamps
                    .read()
                    .unwrap()
                    .get(sym)
                    .map(|&(_, d)| d)
                    .unwrap_or(0);
                if self.symbol_needs_rest_refresh(sym, now_chk) {
                    let _ = self.refresh_symbol_data(sym).await;
                } else if now_chk_ms.saturating_sub(last_deriv_ms) >= 120_000
                    && self.api_weight_utilization() < 0.50
                {
                    if let Ok(deriv) = self.exchange.fetch_derivatives_metrics(sym).await {
                        self.market_data.write().unwrap().push_derivatives(deriv);
                        let mut ts_map = self.symbol_refresh_timestamps.write().unwrap();
                        let prev_h1 = ts_map.get(sym).map(|&(h, _)| h).unwrap_or(0);
                        ts_map.insert(sym.clone(), (prev_h1, now_chk_ms));
                    }
                }
            }
        }

        let marks = self.collect_mark_prices();
        // Asymmetric BTC Shock Separation:
        // - BTC Flash Crash triggers global Emergency Mode (protects all Longs & halts new entries).
        // - BTC Extreme Upward Pump does NOT panic-close profitable Longs into Emergency; instead it
        //   protects open Shorts asymmetrically while allowing Longs to run Windfall Spike Harvesting!
        let btc_extreme_pump = self
            .analyze_symbol(&Symbol::new("BTCUSDT"))
            .map(|a| a.regime.extreme_pump_detected)
            .unwrap_or(false);

        for sym in open_syms {
            let now = Utc::now();
            // Task A3: Check derivatives mark price freshness independently of candles/scanner!
            // If mark price went stale (> configured threshold, default 10s), alarm loudly & force REST refresh!
            let stale_mark_limit_ms = self.config.engine.guardian_stale_mark_max_age_ms.max(1_000);
            let mark_age_opt = self
                .market_data
                .read()
                .unwrap()
                .get(&sym)
                .and_then(|s| s.mark_price_age_ms(now));
            let mark_is_stale = mark_age_opt
                .map(|age| age > stale_mark_limit_ms)
                .unwrap_or(true);
            if mark_is_stale && !is_shadow {
                self.metrics
                    .guardian_stale_mark_total
                    .fetch_add(1, Ordering::Relaxed);
                warn!(
                    symbol = %sym,
                    mark_age_ms = ?mark_age_opt,
                    threshold_ms = stale_mark_limit_ms,
                    "ALARM: Guardian detected stale derivatives mark price on open position -> forcing REST refresh"
                );
                if let Ok(deriv) = self.exchange.fetch_derivatives_metrics(&sym).await {
                    self.market_data.write().unwrap().push_derivatives(deriv);
                }
            }

            let fresh_meta = self
                .market_data
                .read()
                .unwrap()
                .get(&sym)
                .and_then(|s| s.latest_price_with_meta());
            let Some(mark_px) = fresh_meta
                .as_ref()
                .map(|(px, _, _)| *px)
                .or_else(|| marks.get(&sym).copied())
            else {
                // No price at all: an invented one would fire false exits.
                // The exchange-side SL keeps protecting the position.
                error!(symbol = %sym, "ALARM: no price for open position; internal exits skipped, exchange SL stays active");
                continue;
            };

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
            if is_shadow {
                self.accrue_virtual_funding(&mut pos, mark_px, now);
            }

            // Task A4: Honest MFE sanity check against M1/M5 candle extremes since entry!
            if let Some(candle_ext) = self
                .market_data
                .read()
                .unwrap()
                .get(&sym)
                .and_then(|s| s.best_candle_extreme_since(pos.side, pos.opened_at))
            {
                let ext_r = pos.unrealized_r(candle_ext);
                if ext_r > pos.mfe_r + Decimal::new(25, 2) {
                    self.metrics
                        .mfe_drift_alarms_total
                        .fetch_add(1, Ordering::Relaxed);
                    warn!(
                        symbol = %sym,
                        recorded_mfe_r = %pos.mfe_r,
                        candle_extreme_r = %ext_r.round_dp(3),
                        candle_extreme_px = %candle_ext,
                        "ALARM: MFE drift > 0.25R detected vs M1/M5 candle extreme -> updating MFE honestly"
                    );
                    pos.mfe_r = ext_r;
                    let ext_pnl = pos.unrealized_pnl(candle_ext);
                    if ext_pnl > pos.peak_unrealized_pnl {
                        pos.peak_unrealized_pnl = ext_pnl;
                    }
                    if let Err(e) = self.store.upsert_position(&pos) {
                        error!(symbol = %sym, error = %e, "Failed persisting MFE-corrected position");
                    }
                    self.portfolio
                        .write()
                        .unwrap()
                        .open_positions
                        .insert(sym.clone(), pos.clone());
                }
            }

            // Task A3: If `analyze_symbol` fails on an open position, DO NOT `continue` past protection!
            // Log the exact reason and still enforce internal SL / TP1 / MFE protection from freshest mark!
            let analysis = match self.analyze_symbol(&sym) {
                Ok(a) => a,
                Err(e) => {
                    warn!(
                        symbol = %sym,
                        error = %e,
                        mark_px = %mark_px,
                        mark_src = fresh_meta.as_ref().map(|(_, s, _)| *s).unwrap_or("fallback"),
                        "Guardian analyze_symbol failed on open position -> running fallback direct SL/TP1/MFE protection"
                    );
                    let cur_r = pos.unrealized_r(mark_px);
                    if cur_r > pos.mfe_r {
                        pos.mfe_r = cur_r;
                    }
                    if cur_r < pos.mae_r {
                        pos.mae_r = cur_r;
                    }
                    let cur_pnl = pos.unrealized_pnl(mark_px);
                    if cur_pnl > pos.peak_unrealized_pnl {
                        pos.peak_unrealized_pnl = cur_pnl;
                    }
                    let sl_hit = match pos.side {
                        domain::Side::Long => mark_px <= pos.active_sl,
                        domain::Side::Short => mark_px >= pos.active_sl,
                    };
                    let tp1_hit_now = !pos.tp1_hit
                        && match pos.side {
                            domain::Side::Long => mark_px >= pos.tp_plan.tp1_price,
                            domain::Side::Short => mark_px <= pos.tp_plan.tp1_price,
                        };
                    if sl_hit || tp1_hit_now {
                        let key = format!("fb_exit_{}_{}", pos.position_id.simple(), Uuid::new_v4().simple());
                        let qty = if sl_hit || pos.tp_plan.tp1_close_pct >= Decimal::new(100, 0) {
                            pos.remaining_quantity
                        } else {
                            PositionLifecycleFsm::compute_partial_close_qty_notional_safe(
                                &pos,
                                pos.tp_plan.tp1_close_pct,
                                mark_px,
                                &spec,
                            )
                        };
                        let prio = if sl_hit { PriorityLevel::P0 } else { PriorityLevel::P1 };
                        let remaining_before = pos.remaining_quantity;
                        let fill_res = if is_shadow {
                            let exit_px = self.virtual_taker_price(
                                mark_px, pos.side == domain::Side::Short, None, &spec,
                            );
                            Ok(domain::OrderFill {
                                client_order_id: format!("SHD_{}", &Uuid::new_v4().simple().to_string()[..16]),
                                exchange_order_id: "SHADOW-VIRTUAL".into(),
                                symbol: sym.clone(),
                                side: pos.side.exit_order_side(),
                                requested_qty: qty,
                                filled_qty: qty,
                                avg_price: exit_px,
                                fee_usdt: (qty * exit_px * self.config.exchange.taker_fee_bps
                                    / Decimal::new(10_000, 0))
                                .round_dp(6),
                                status: domain::OrderStatus::Filled,
                                timestamp: now,
                                order_type: Some(domain::OrderType::Market),
                                reduce_only: Some(true),
                                trigger_price: None,
                                exchange_algo_id: None,
                            })
                        } else {
                            self.execution
                                .execute_reduce_only_exit(
                                    &sym,
                                    pos.side,
                                    qty,
                                    Some(pos.position_id),
                                    &spec,
                                    &key,
                                    prio,
                                )
                                .await
                        };
                        if let Ok(fill) = fill_res {
                            // Finalize/cancel-all ONLY on a fill covering the
                            // remaining qty or a flat re-query; intent
                            // (sl_hit) alone never finalizes a partial fill.
                            let outcome =
                                evaluate_close(remaining_before, fill.filled_qty, spec.lot_size);
                            let flat = if !matches!(outcome, CloseOutcome::FullyClosed)
                                && !is_shadow
                                && fill.filled_qty > Decimal::ZERO
                            {
                                self.exchange_flat(&sym, spec.lot_size).await
                            } else {
                                None
                            };
                            let is_full_close = close_may_finalize(&outcome, flat);
                            if !is_full_close
                                && matches!(outcome, CloseOutcome::NoFill)
                            {
                                error!(symbol = %sym, sl_hit,
                                    "ALARM: guardian fallback exit filled ZERO; position left open, NOT finalized");
                                self.notifications.emit(
                                    "SYSTEM_ALERT", sym.clone(), Some(pos.position_id),
                                    format!("ALARM: fallback exit on {sym} filled zero; position still open."),
                                );
                                if let Err(pe) = self.store.upsert_position(&pos) {
                                    error!(symbol = %sym, error = %pe, "Failed persisting fallback no-fill position");
                                }
                                self.portfolio.write().unwrap().open_positions.insert(sym.clone(), pos);
                            } else if is_full_close {
                                if !is_shadow {
                                    let _ = self.exchange.cancel_all_orders(&sym, PriorityLevel::P1).await;
                                }
                                let mech = if sl_hit {
                                    domain::ExitMechanism::HardStopLoss
                                } else {
                                    domain::ExitMechanism::StaticR
                                };
                                let regime_at_entry = pos.thesis.regime_at_entry;
                                let rec = PositionLifecycleFsm::finalize_trade(
                                    &mut pos,
                                    fill.avg_price,
                                    fill.fee_usdt,
                                    Decimal::ZERO,
                                    mech,
                                    regime_at_entry,
                                    serde_json::json!({ "guardian_fallback": true, "reason": e.to_string() }),
                                );
                                if let Err(pe) = self.store.upsert_position(&pos) {
                                    error!(symbol = %sym, error = %pe, "Failed persisting fallback closed position");
                                }
                                if let Err(pe) = self.store.insert_trade(&rec) {
                                    error!(symbol = %sym, error = %pe, "Failed persisting fallback closed trade");
                                }
                                self.portfolio.write().unwrap().record_closed_trade(&rec);
                                self.reentry_shadow.write().unwrap().record_outcome(
                                    &sym,
                                    pos.reentry_seq_6h,
                                    rec.r_multiple.to_f64().unwrap_or(0.0),
                                    rec.net_pnl.to_f64().unwrap_or(0.0),
                                    rec.exit_reason.as_report_reason(),
                                    rec.closed_at,
                                );
                                self.persist_risk_state();
                            } else {
                                // Partial fill (TP1 or SL): NEVER cancel-all or
                                // finalize. Record the partial, cancel any
                                // resting exchange TP1 (stale qty), resize SL.
                                let is_tp1_partial = tp1_hit_now && !sl_hit;
                                error!(symbol = %sym, outcome = ?outcome,
                                    filled = %fill.filled_qty, remaining_before = %remaining_before,
                                    "ALARM: guardian fallback exit only PARTIALLY filled; position remains open");
                                self.notifications.emit(
                                    "SYSTEM_ALERT", sym.clone(), Some(pos.position_id),
                                    format!("ALARM: fallback exit on {sym} partially filled ({}/{}); runner remains open.", fill.filled_qty, remaining_before),
                                );
                                let pre_partial_sl = pos.active_sl;
                                PositionLifecycleFsm::apply_partial_close(
                                    &mut pos,
                                    fill.filled_qty,
                                    fill.avg_price,
                                    fill.fee_usdt,
                                    is_tp1_partial,
                                    false,
                                );
                                if !is_shadow {
                                    self.cancel_resting_exchange_tp1(&mut pos).await;
                                }
                                if is_tp1_partial {
                                    pos.tp_unprotected = false;
                                    if pos.tp1_exchange_status.is_none() {
                                        pos.tp1_exchange_status = Some("filled".into());
                                    }
                                    let be_sl = spec.round_price(pos.entry_price);
                                    let tighten_be = match pos.side {
                                        domain::Side::Long => be_sl > pos.active_sl,
                                        domain::Side::Short => be_sl < pos.active_sl,
                                    };
                                    if tighten_be {
                                        pos.active_sl = be_sl;
                                    }
                                }
                                if !is_shadow && pos.remaining_quantity > Decimal::ZERO {
                                    let target_sl = pos.active_sl;
                                    let rem_qty = pos.remaining_quantity;
                                    self.replace_sl_or_alarm(
                                        &mut pos, &spec, target_sl, rem_qty, "fb_be", pre_partial_sl,
                                    )
                                    .await;
                                }
                                if let Err(pe) = self.store.upsert_position(&pos) {
                                    error!(symbol = %sym, error = %pe, "Failed persisting fallback partial TP1 position");
                                }
                                self.portfolio
                                    .write()
                                    .unwrap()
                                    .open_positions
                                    .insert(sym.clone(), pos);
                                self.persist_risk_state();
                            }
                        } else if let Err(ex_e) = fill_res {
                            let em = ex_e.to_string();
                            if em.contains("-2022") || em.contains("ReduceOnly") {
                                // Cannot call run_reconciliation here: guardian
                                // holds guardian_lock (re-entrant deadlock).
                                // Periodic/user-data reconciliation will run.
                                error!(symbol = %sym, error = %em,
                                    "ALARM: fallback exit ReduceOnly rejected; reconciliation deferred to periodic/user-data path");
                            }
                        }
                    } else {
                        if let Err(pe) = self.store.upsert_position(&pos) {
                            error!(symbol = %sym, error = %pe, "Failed persisting fallback position MFE");
                        }
                        self.portfolio
                            .write()
                            .unwrap()
                            .open_positions
                            .insert(sym.clone(), pos);
                    }
                    continue;
                }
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
            let is_trend = strategy::is_trend_breakout_strategy(&pos.strategy_id);
            if !is_trend {
                let _ = evaluate_trade_thesis(
                    &mut pos,
                    mark_px,
                    &analysis.structure,
                    &analysis.order_flow,
                    &analysis.derivatives,
                    now,
                );
            }
            let roundtrip_cost_bps =
                self.config.exchange.taker_fee_bps * Decimal::TWO + Decimal::new(4, 0);
            let (pos_cont, _) = analysis.prediction.position_continuation_and_reversal(
                pos.side,
                analysis.structure.momentum_score,
                analysis.structure.momentum_exhaustion,
            );
            let self_tuning = self.learning.read().unwrap().self_tuning();
            let mut trail_crossed = false;
            let prot = if is_trend {
                let r_now = pos.unrealized_r(mark_px);
                pos.mfe_r = pos.mfe_r.max(r_now);
                pos.mae_r = pos.mae_r.min(r_now);
                pos.peak_unrealized_pnl = pos.peak_unrealized_pnl.max(pos.unrealized_pnl(mark_px));
                let next = momentum::trend::chandelier_stop(
                    &self.h1_candles(&sym),
                    pos.side,
                    pos.entry_price.to_f64().unwrap_or(0.0),
                    pos.opened_at.timestamp_millis(),
                    pos.active_sl.to_f64().unwrap_or(0.0),
                    &momentum::trend::TrendConfig::default(),
                );
                let next = spec.round_price(Decimal::from_f64_retain(next).unwrap_or(pos.active_sl));
                let (tighter, crossed) = match pos.side {
                    domain::Side::Long => (next > pos.active_sl, mark_px <= next),
                    domain::Side::Short => (next < pos.active_sl, mark_px >= next),
                };
                if tighter && crossed {
                    // Price is already past the new stop: exit at market, the
                    // exchange would reject the order (-2021).
                    trail_crossed = true;
                } else if tighter {
                    pos.active_sl = next;
                }
                profit_protection::ProtectionUpdate {
                    new_active_sl: pos.active_sl,
                    moved_to_breakeven: false,
                    trailing_active: tighter,
                    ultra_tight_spike_trailing: false,
                    profit_giveback_breached: false,
                    reason: "ATR(1h) trend trail".into(),
                }
            } else {
                evaluate_profit_protection_tuned(
                    &mut pos,
                    mark_px,
                    analysis.features.atr,
                    pos_cont,
                    roundtrip_cost_bps,
                    favorable_spike,
                    self_tuning.trailing_atr_delta,
                )
            };
            // After a failed SL replacement wait (5s doubling to 5m) instead of
            // resending the same order every tick; the verified SL stays live.
            if pos.active_sl != old_active_sl
                && !is_shadow
                && self
                    .sl_replace_backoff
                    .read()
                    .unwrap()
                    .get(&sym)
                    .is_some_and(|(_, next_try)| now < *next_try)
            {
                pos.active_sl = old_active_sl;
            }

            // Sync tightened exchange-side trailing SL if improved (skip private exchange calls in Shadow mode)
            if pos.active_sl != old_active_sl {
                let new_sl = pos.active_sl;
                let rem_qty = pos.remaining_quantity;
                self.push_live_event(
                    "position",
                    "info",
                    Some(sym.clone()),
                    if prot.moved_to_breakeven {
                        "Break-even SL locked (1.05R+)"
                    } else if prot.ultra_tight_spike_trailing {
                        "Ultra-tight Windfall trailing SL (0.45x ATR)"
                    } else if prot.reason.contains("Step-1") {
                        "Step-1 risk reduction SL locked (-0.35R)"
                    } else {
                        "Adaptive trailing SL tightened"
                    },
                    format!("{} -> {} ({})", old_active_sl, new_sl, prot.reason),
                );
                if !is_shadow {
                    // On failure active_sl reverts to old_active_sl inside
                    // the helper; the tightened price is never persisted
                    // as if it were verified exchange protection.
                    let replaced = self
                        .replace_sl_or_alarm(&mut pos, &spec, new_sl, rem_qty, "trail", old_active_sl)
                        .await;
                    let mut backoff = self.sl_replace_backoff.write().unwrap();
                    if replaced {
                        backoff.remove(&sym);
                    } else {
                        let n = backoff.get(&sym).map(|(n, _)| *n).unwrap_or(0);
                        let secs = (5i64 << n.min(6)).min(300);
                        backoff.insert(sym.clone(), (n + 1, Utc::now() + chrono::Duration::seconds(secs)));
                    }
                }
            }

            let exit_action = if is_trend {
                match momentum_wiring::trend_exit(&pos, mark_px, mode, breaker, trail_crossed, now) {
                    Some((mechanism, note)) => ExitAction::FullClose { mechanism, note },
                    None => ExitAction::Hold { note: "trend trail holding".into() },
                }
            } else { evaluate_dynamic_exit_tuned(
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
                self_tuning.runner_promo_cont_delta,
            ) };

            match exit_action {
                ExitAction::Hold { .. } => {
                    if let Err(e) = self.store.upsert_position(&pos) {
                        error!(symbol = %sym, error = %e, "Failed persisting held position state to SQLite");
                    }
                    self.portfolio
                        .write()
                        .unwrap()
                        .open_positions
                        .insert(sym, pos);
                }
                ExitAction::PromoteRunner {
                    min_lock_r,
                    trail_atr_mult,
                    mark_tp1,
                    mark_tp2,
                    continuation_score,
                    reversal_score,
                    note,
                } => {
                    if mark_tp1 {
                        pos.tp1_hit = true;
                    }
                    if mark_tp2 {
                        pos.tp2_hit = true;
                    }
                    pos.stage = domain::LifecycleStage::PostTp;
                    let sl_before_promo = pos.active_sl;
                    let locked_sl = profit_protection::promote_runner_stop(
                        &mut pos,
                        mark_px,
                        analysis.features.atr,
                        min_lock_r,
                        trail_atr_mult,
                    );
                    let rem_qty = pos.remaining_quantity;
                    if !is_shadow && locked_sl != sl_before_promo {
                        // promote_runner_stop already advanced active_sl;
                        // verify on exchange, revert on failure.
                        self.replace_sl_or_alarm(
                            &mut pos, &spec, locked_sl, rem_qty, "promo", sl_before_promo,
                        )
                        .await;
                    }
                    let update_body = NotificationService::format_update_report(
                        &pos,
                        "Runner Promoted",
                        Decimal::ZERO,
                        Decimal::new(100, 0),
                        continuation_score,
                        reversal_score,
                        "Hold Promoted Runner to TP3/WTP",
                        &format!("Profit Floor +{min_lock_r}R & Tight {trail_atr_mult}x ATR Trail"),
                        &note,
                    );
                    self.notifications.emit(
                        "UPDATE",
                        sym.clone(),
                        Some(pos.position_id),
                        update_body,
                    );
                    self.push_live_event(
                        "guardian",
                        "success",
                        Some(sym.clone()),
                        format!("Runner Promoted on {sym} (SL locked @ {locked_sl})"),
                        note,
                    );
                    if let Err(e) = self.store.upsert_position(&pos) {
                        error!(symbol = %sym, error = %e, "Failed persisting promoted runner position to SQLite");
                    }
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
                    let is_windfall = label.contains("Windfall");
                    let remaining_before = pos.remaining_quantity;
                    let sl_before_partial = pos.active_sl;
                    let key = format!("tp_{}_{}", pos.position_id.simple(), Uuid::new_v4().simple());
                    let fill_res = if is_shadow {
                        let sim_fee = ((close_qty * mark_px)
                            * self.config.exchange.maker_fee_bps
                            / Decimal::new(10_000, 0))
                        .round_dp(6);
                        Ok(domain::OrderFill {
                            client_order_id: format!("SHD_{}", &Uuid::new_v4().simple().to_string()[..16]),
                            exchange_order_id: "SHADOW-VIRTUAL".into(),
                            symbol: sym.clone(),
                            side: pos.side.exit_order_side(),
                            requested_qty: close_qty,
                            filled_qty: close_qty,
                            avg_price: mark_px,
                            fee_usdt: sim_fee,
                            status: domain::OrderStatus::Filled,
                            timestamp: Utc::now(),
                            order_type: Some(domain::OrderType::Market),
                            reduce_only: Some(true),
                            trigger_price: None,
                            exchange_algo_id: None,
                        })
                    } else if !is_windfall && !eval_regime.shock_detected {
                        // Calm TP1/TP2 partial exit: try Post-Only Limit (2 bps Maker fee) at top-of-book
                        // with automatic 1.2s fallback to guaranteed reduce-only Market IOC!
                        let book_px = self
                            .market_data
                            .read()
                            .unwrap()
                            .get(&sym)
                            .and_then(|s| s.order_book.as_ref())
                            .and_then(|b| {
                                let snap = b.to_snapshot(1);
                                match pos.side {
                                    domain::Side::Long => snap.asks.first().map(|l| l.price),
                                    domain::Side::Short => snap.bids.first().map(|l| l.price),
                                }
                            })
                            .unwrap_or(mark_px);
                        self.execution
                            .execute_smart_limit_tp_exit(
                                &sym,
                                pos.side,
                                close_qty,
                                Some(pos.position_id),
                                book_px,
                                &spec,
                                &key,
                            )
                            .await
                    } else {
                        self.execution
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
                    };
                    if let Ok(fill) = fill_res {
                        if fill.filled_qty <= Decimal::ZERO {
                            // Zero fill must not mark TP1/TP2 hit or finalize.
                            error!(symbol = %sym, label = %label,
                                "ALARM: partial-close exit filled ZERO; position unchanged, NOT finalized");
                            self.notifications.emit(
                                "SYSTEM_ALERT", sym.clone(), Some(pos.position_id),
                                format!("ALARM: partial exit ({label}) on {sym} filled zero; position still open."),
                            );
                            if let Err(e) = self.store.upsert_position(&pos) {
                                error!(symbol = %sym, error = %e, "Failed persisting partial no-fill position");
                            }
                            self.portfolio.write().unwrap().open_positions.insert(sym, pos);
                            continue;
                        }
                        let outcome =
                            evaluate_close(remaining_before, fill.filled_qty, spec.lot_size);
                        let flat = if !matches!(outcome, CloseOutcome::FullyClosed) && !is_shadow {
                            self.exchange_flat(&sym, spec.lot_size).await
                        } else {
                            None
                        };
                        let may_finalize = close_may_finalize(&outcome, flat);
                        if !may_finalize
                            && matches!(outcome, CloseOutcome::PartiallyClosed { .. })
                            && fill.filled_qty < close_qty - spec.lot_size.abs()
                        {
                            error!(symbol = %sym, filled = %fill.filled_qty, intended = %close_qty,
                                "ALARM: partial-close under-filled; runner remains open, TP stage not marked complete");
                        }
                        let is_tp1 = label.contains("TP1")
                            && fill.filled_qty >= close_qty - spec.lot_size.abs();
                        let is_tp2 = label.contains("TP2")
                            && fill.filled_qty >= close_qty - spec.lot_size.abs();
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
                        if label.contains("TP1") && !is_shadow && !may_finalize {
                            // Resting exchange TP1 now has stale qty and
                            // could double-close the runner: cancel it.
                            self.cancel_resting_exchange_tp1(&mut pos).await;
                        }
                        if is_windfall {
                            pos.windfall_harvested = true;
                            // Immediately snap ultra-tight 0.45x ATR trailing SL on the runner!
                            let _ = evaluate_profit_protection_tuned(
                                &mut pos,
                                mark_px,
                                analysis.features.atr,
                                pos_cont,
                                roundtrip_cost_bps,
                                true,
                                0.0,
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
                            if may_finalize {
                                "Full Close Completed"
                            } else {
                                "Maintain Remaining Position"
                            },
                            sl_mode_label,
                            &note,
                        );
                        self.notifications
                            .emit("UPDATE", sym.clone(), Some(pos.position_id), body);

                        if !may_finalize {
                            let new_sl = pos.active_sl;
                            let rem_qty = pos.remaining_quantity;
                            let tag = if is_windfall { "windfall" } else { "post_tp" };
                            if !is_shadow {
                                self.replace_sl_or_alarm(
                                    &mut pos, &spec, new_sl, rem_qty, tag, sl_before_partial,
                                )
                                .await;
                                if let Err(e) = self
                                    .execution
                                    .install_or_replace_windfall_tp_ceiling(&mut pos, &spec, tag)
                                    .await
                                {
                                    error!(symbol = %sym, error = %e,
                                        "ALARM: windfall TP ceiling install/replace failed after partial close");
                                    self.notifications.emit(
                                        "SYSTEM_ALERT", sym.clone(), Some(pos.position_id),
                                        format!("ALARM: WTP ceiling failed on {sym}: {e}"),
                                    );
                                }
                            }
                            if let Err(e) = self.store.upsert_position(&pos) {
                                error!(symbol = %sym, error = %e, "Failed persisting post-partial-TP position to SQLite");
                            }
                            self.portfolio
                                .write()
                                .unwrap()
                                .open_positions
                                .insert(sym, pos);
                        } else {
                            // Partial close rounded to 100% of remaining quantity -> finalize cleanly!
                            if !is_shadow {
                                let _ = self.exchange.cancel_all_orders(&sym, PriorityLevel::P1).await;
                            }
                            let slip = (fill.avg_price - mark_px).abs() * fill.filled_qty;
                            let regime_at_entry = pos.thesis.regime_at_entry;
                            let hard_sl = pos.hard_sl;
                            let tp_plan = pos.tp_plan.clone();
                            let record = PositionLifecycleFsm::finalize_trade(
                                &mut pos,
                                fill.avg_price,
                                Decimal::ZERO,
                                slip,
                                domain::ExitMechanism::PartialExit,
                                regime_at_entry,
                                serde_json::json!({ "exit_note": note, "shadow_virtual": is_shadow }),
                            );
                            if let Err(e) = self.store.upsert_position(&pos) {
                                error!(symbol = %sym, error = %e, "Failed persisting partial-TP closed position to SQLite");
                            }
                            if let Err(e) = self.store.insert_trade(&record) {
                                error!(symbol = %sym, error = %e, "Failed persisting partial-TP closed trade to SQLite");
                            }
                            self.portfolio.write().unwrap().record_closed_trade(&record);
                            let tier = resolve_capital_profile(
                                self.portfolio.read().unwrap().equity_usdt,
                                &self.config.risk,
                            )
                            .tier;
                            self.set_symbol_cooldown(&sym, record.exit_reason, tier);
                            let rolling_exp = {
                                let mut learning = self.learning.write().unwrap();
                                learning.record_trade(&record);
                                learning
                                    .summary()
                                    .strategy_stats
                                    .into_iter()
                                    .find(|s| s.strategy_id == record.strategy_id && s.regime == record.regime)
                                    .map(|s| (s.total_trades, s.rolling_recent_expectancy_r))
                            };
                            if let Some((cnt, exp_r)) = rolling_exp {
                                if cnt >= 10 {
                                    let _ = self
                                        .evolution
                                        .write()
                                        .unwrap()
                                        .check_auto_rollback(&record.strategy_id, exp_r);
                                }
                            }
                            if is_shadow {
                                let r_f = record.r_multiple.to_f64().unwrap_or(0.0);
                                let mut evo = self.evolution.write().unwrap();
                                if let Some((ver, sh_cnt, sh_exp)) =
                                    evo.record_shadow_outcome(&record.strategy_id, r_f)
                                {
                                    let base_id = record
                                        .strategy_id
                                        .strip_suffix("_pullback")
                                        .unwrap_or(&record.strategy_id);
                                    let _ = evo.evaluate_champion_vs_challenger(
                                        base_id, ver, sh_cnt, sh_exp,
                                    );
                                }
                            }
                            if let Some(candles) = self
                                .market_data
                                .read()
                                .unwrap()
                                .get(&sym)
                                .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                                .map(|b| b.as_vec())
                            {
                                let post_candles = post_entry_candles(&candles, record.opened_at);
                                let fee_r = actual_fee_r_cost(&record, hard_sl);
                                let cf = evaluate_counterfactual(
                                    &record,
                                    hard_sl,
                                    &tp_plan,
                                    &post_candles,
                                    fee_r,
                                );
                                let mfe_f = record.mfe_r.to_f64().unwrap_or(0.0);
                                self.learning.write().unwrap().record_counterfactual(
                                    cf.actual_net_r,
                                    mfe_f,
                                    &cf.best_alternative,
                                    cf.regret_r,
                                );
                                if let Err(e) =
                                    self.store.insert_counterfactual(&StoredCounterfactual {
                                        cf_id: cf.cf_id,
                                        trade_id: cf.trade_id,
                                        symbol: cf.symbol.clone(),
                                        actual_net_r: cf.actual_net_r,
                                        mfe_r: mfe_f,
                                        tp1_full_r: cf.tp1_full_r,
                                        tp2_full_r: cf.tp2_full_r,
                                        trailing_only_r: cf.trailing_only_r,
                                        hold_tp3_r: cf.hold_tp3_r,
                                        no_trade_r: cf.no_trade_r,
                                        best_alternative: cf.best_alternative.clone(),
                                        regret_r: cf.regret_r,
                                        created_at: cf.created_at,
                                    })
                                {
                                    error!(symbol = %sym, error = %e, "Failed persisting partial-TP counterfactual to SQLite");
                                }
                            }
                            self.reentry_shadow.write().unwrap().record_outcome(
                                &sym,
                                pos.reentry_seq_6h,
                                record.r_multiple.to_f64().unwrap_or(0.0),
                                record.net_pnl.to_f64().unwrap_or(0.0),
                                record.exit_reason.as_report_reason(),
                                record.closed_at,
                            );
                            let tp1_tag = pos.tp1_exchange_status.as_deref().unwrap_or("unknown");
                            let honest_note = format!("{note} [TP1 exchange status: {tp1_tag}]");
                            let close_body = NotificationService::format_close_report(&record, &honest_note);
                            self.notifications
                                .emit("CLOSE", sym.clone(), Some(record.position_id), close_body);
                            self.push_live_event(
                                "trade",
                                if record.net_pnl >= Decimal::ZERO { "success" } else { "warn" },
                                Some(sym.clone()),
                                format!("Closed {} via Partial TP", record.side),
                                format!("Net {} USDT ({}R) — {}", record.net_pnl, record.r_multiple, note),
                            );
                            self.bus.publish(EngineEvent::TradeClosed(record));
                            self.maybe_unsubscribe_ws(&sym);
                            self.persist_risk_state();
                        }
                    } else if let Err(e) = fill_res {
                        let msg = e.to_string();
                        warn!(symbol = %sym, error = %msg, "Partial close exit failed");
                        if msg.contains("-2022") || msg.contains("ReduceOnly") {
                            error!(symbol = %sym,
                                "ALARM: partial exit ReduceOnly rejected; reconciliation deferred (guardian_lock held)");
                        }
                    }
                }
                ExitAction::FullClose { mechanism, note } => {
                    let remaining_before = pos.remaining_quantity;
                    let key = format!("close_{}_{}", pos.position_id.simple(), Uuid::new_v4().simple());
                    let prio = match mechanism {
                        domain::ExitMechanism::HardStopLoss
                        | domain::ExitMechanism::EmergencyExit => PriorityLevel::P0,
                        _ => PriorityLevel::P1,
                    };
                    let fill_res = if is_shadow {
                        let exit_px = self.virtual_taker_price(
                            mark_px,
                            pos.side == domain::Side::Short,
                            Some(&analysis.liquidity),
                            &spec,
                        );
                        let sim_fee = ((pos.remaining_quantity * exit_px)
                            * self.config.exchange.taker_fee_bps
                            / Decimal::new(10_000, 0))
                        .round_dp(6);
                        Ok(domain::OrderFill {
                            client_order_id: format!("SHD_{}", &Uuid::new_v4().simple().to_string()[..16]),
                            exchange_order_id: "SHADOW-VIRTUAL".into(),
                            symbol: sym.clone(),
                            side: pos.side.exit_order_side(),
                            requested_qty: pos.remaining_quantity,
                            filled_qty: pos.remaining_quantity,
                            avg_price: exit_px,
                            fee_usdt: sim_fee,
                            status: domain::OrderStatus::Filled,
                            timestamp: Utc::now(),
                            order_type: Some(domain::OrderType::Market),
                            reduce_only: Some(true),
                            trigger_price: None,
                            exchange_algo_id: None,
                        })
                    } else if matches!(mechanism, domain::ExitMechanism::StaticR)
                        && !eval_regime.shock_detected
                    {
                        let book_px = self
                            .market_data
                            .read()
                            .unwrap()
                            .get(&sym)
                            .and_then(|s| s.order_book.as_ref())
                            .and_then(|b| {
                                let snap = b.to_snapshot(1);
                                match pos.side {
                                    domain::Side::Long => snap.asks.first().map(|l| l.price),
                                    domain::Side::Short => snap.bids.first().map(|l| l.price),
                                }
                            })
                            .unwrap_or(mark_px);
                        self.execution
                            .execute_smart_limit_tp_exit(
                                &sym,
                                pos.side,
                                pos.remaining_quantity,
                                Some(pos.position_id),
                                book_px,
                                &spec,
                                &key,
                            )
                            .await
                    } else {
                        self.execution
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
                    };
                    if let Ok(fill) = fill_res {
                        // Finalize/cancel-all ONLY when filled >= remaining
                        // (within a lot) or flat re-query proves closure.
                        let outcome =
                            evaluate_close(remaining_before, fill.filled_qty, spec.lot_size);
                        let flat = if !matches!(outcome, CloseOutcome::FullyClosed)
                            && !is_shadow
                            && fill.filled_qty > Decimal::ZERO
                        {
                            self.exchange_flat(&sym, spec.lot_size).await
                        } else {
                            None
                        };
                        if !close_may_finalize(&outcome, flat) {
                            error!(symbol = %sym, outcome = ?outcome,
                                filled = %fill.filled_qty, remaining_before = %remaining_before,
                                mechanism = ?mechanism,
                                "ALARM: full-close exit did NOT fully fill; position remains open, NOT finalized, orders NOT cancelled");
                            self.notifications.emit(
                                "SYSTEM_ALERT", sym.clone(), Some(pos.position_id),
                                format!(
                                    "ALARM: full close ({mechanism:?}) on {sym} filled {}/{}; runner remains open with protection intact.",
                                    fill.filled_qty, remaining_before
                                ),
                            );
                            if fill.filled_qty > Decimal::ZERO {
                                let fee = if fill.fee_usdt > Decimal::ZERO {
                                    fill.fee_usdt
                                } else {
                                    ((fill.filled_qty * fill.avg_price)
                                        * self.config.exchange.taker_fee_bps
                                        / Decimal::new(10_000, 0))
                                    .round_dp(6)
                                };
                                PositionLifecycleFsm::apply_partial_close(
                                    &mut pos, fill.filled_qty, fill.avg_price, fee, false, false,
                                );
                                if !is_shadow && pos.remaining_quantity > Decimal::ZERO {
                                    let target_sl = pos.active_sl;
                                    let rem_qty = pos.remaining_quantity;
                                    self.replace_sl_or_alarm(
                                        &mut pos, &spec, target_sl, rem_qty,
                                        "post_partial_full_close", target_sl,
                                    )
                                    .await;
                                }
                            }
                            if let Err(e) = self.store.upsert_position(&pos) {
                                error!(symbol = %sym, error = %e, "Failed persisting under-filled full-close position");
                            }
                            self.portfolio.write().unwrap().open_positions.insert(sym, pos);
                            self.persist_risk_state();
                            continue;
                        }
                        if !is_shadow {
                            if let Err(e) =
                                self.exchange.cancel_all_orders(&sym, PriorityLevel::P1).await
                            {
                                error!(symbol = %sym, error = %e,
                                    "ALARM: cancel-all after verified full close failed; reconciliation must clean resting orders");
                            }
                            // Sync realized funding income paid/earned during position lifetime
                            if let Ok(fund_inc) = self
                                .exchange
                                .fetch_funding_income(&sym, pos.opened_at.timestamp_millis().saturating_sub(5_000))
                                .await
                            {
                                let cost = -fund_inc;
                                if cost != Decimal::ZERO {
                                    pos.funding_paid = cost;
                                }
                            }
                        }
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
                            serde_json::json!({ "exit_note": note, "shadow_virtual": is_shadow }),
                        );
                        if let Err(e) = self.store.upsert_position(&pos) {
                            error!(symbol = %sym, error = %e, "Failed persisting closed position to SQLite");
                        }
                        if let Err(e) = self.store.insert_trade(&record) {
                            error!(symbol = %sym, error = %e, "Failed persisting closed trade to SQLite");
                        }
                        self.portfolio.write().unwrap().record_closed_trade(&record);
                        let tier = resolve_capital_profile(
                            self.portfolio.read().unwrap().equity_usdt,
                            &self.config.risk,
                        )
                        .tier;
                        self.set_symbol_cooldown(&sym, record.exit_reason, tier);
                        let rolling_exp = {
                            let mut learning = self.learning.write().unwrap();
                            learning.record_trade(&record);
                            learning
                                .summary()
                                .strategy_stats
                                .into_iter()
                                .find(|s| s.strategy_id == record.strategy_id && s.regime == record.regime)
                                .map(|s| (s.total_trades, s.rolling_recent_expectancy_r))
                        };
                        if let Some((cnt, exp_r)) = rolling_exp {
                            if cnt >= 10 {
                                let _ = self
                                    .evolution
                                    .write()
                                    .unwrap()
                                    .check_auto_rollback(&record.strategy_id, exp_r);
                            }
                        }
                        if is_shadow {
                            let r_f = record.r_multiple.to_f64().unwrap_or(0.0);
                            let mut evo = self.evolution.write().unwrap();
                            if let Some((ver, sh_cnt, sh_exp)) =
                                evo.record_shadow_outcome(&record.strategy_id, r_f)
                            {
                                let base_id = record
                                    .strategy_id
                                    .strip_suffix("_pullback")
                                    .unwrap_or(&record.strategy_id);
                                let _ = evo.evaluate_champion_vs_challenger(
                                    base_id, ver, sh_cnt, sh_exp,
                                );
                            }
                        }
                        let pred_prob = (analysis.prediction.directional_confidence_0_100 / 100.0).clamp(0.05, 0.95);
                        self.accountability
                            .write()
                            .unwrap()
                            .record_resolved_with_context(
                                record.regime,
                                record.side,
                                pred_prob,
                                record.net_pnl > Decimal::ZERO,
                            );

                        // Counterfactual Intelligence post-trade evaluation -> strictly post-entry candles,
                        // real fee/funding/slippage R-cost, persisted with MFE & fed into Closed-Loop Auto-Tuner!
                        if let Some(candles) = self
                            .market_data
                            .read()
                            .unwrap()
                            .get(&sym)
                            .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                            .map(|b| b.as_vec())
                        {
                            let post_candles = post_entry_candles(&candles, record.opened_at);
                            let fee_r = actual_fee_r_cost(&record, hard_sl);
                            let cf = evaluate_counterfactual(
                                &record,
                                hard_sl,
                                &tp_plan,
                                &post_candles,
                                fee_r,
                            );
                            let mfe_f = record.mfe_r.to_f64().unwrap_or(0.0);
                            self.learning.write().unwrap().record_counterfactual(
                                cf.actual_net_r,
                                mfe_f,
                                &cf.best_alternative,
                                cf.regret_r,
                            );
                            if let Err(e) =
                                self.store.insert_counterfactual(&StoredCounterfactual {
                                    cf_id: cf.cf_id,
                                    trade_id: cf.trade_id,
                                    symbol: cf.symbol.clone(),
                                    actual_net_r: cf.actual_net_r,
                                    mfe_r: mfe_f,
                                    tp1_full_r: cf.tp1_full_r,
                                    tp2_full_r: cf.tp2_full_r,
                                    trailing_only_r: cf.trailing_only_r,
                                    hold_tp3_r: cf.hold_tp3_r,
                                    no_trade_r: cf.no_trade_r,
                                    best_alternative: cf.best_alternative.clone(),
                                    regret_r: cf.regret_r,
                                    created_at: cf.created_at,
                                })
                            {
                                error!(symbol = %sym, error = %e, "Failed persisting counterfactual to SQLite");
                            }
                            info!(
                                symbol = %sym,
                                actual_r = cf.actual_net_r,
                                mfe_r = mfe_f,
                                fee_r = fee_r,
                                post_bars = post_candles.len(),
                                best_alt = %cf.best_alternative,
                                regret_r = cf.regret_r,
                                "Counterfactual evaluation completed, persisted & fed into Closed-Loop Auto-Tuner"
                            );
                        }

                        self.reentry_shadow.write().unwrap().record_outcome(
                            &sym,
                            pos.reentry_seq_6h,
                            record.r_multiple.to_f64().unwrap_or(0.0),
                            record.net_pnl.to_f64().unwrap_or(0.0),
                            record.exit_reason.as_report_reason(),
                            record.closed_at,
                        );
                        let tp1_tag = pos.tp1_exchange_status.as_deref().unwrap_or("unknown");
                        let honest_note = format!("{note} [TP1 exchange status: {tp1_tag}]");
                        let body = NotificationService::format_close_report(&record, &honest_note);
                        self.notifications
                            .emit("CLOSE", sym.clone(), Some(record.position_id), body);
                        self.push_live_event(
                            "trade",
                            if record.net_pnl >= Decimal::ZERO { "success" } else { "danger" },
                            Some(sym.clone()),
                            format!(
                                "Closed {} ({:?}){}",
                                record.side,
                                record.exit_reason,
                                if is_shadow { " [SHADOW]" } else { "" }
                            ),
                            format!("Net {} USDT ({}R) — {}", record.net_pnl, record.r_multiple, note),
                        );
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
                        self.maybe_unsubscribe_ws(&sym);
                        self.persist_risk_state();
                    } else if let Err(e) = fill_res {
                        let msg = e.to_string();
                        warn!(symbol = %sym, error = %msg, "Full close exit failed");
                        if msg.contains("-2022") || msg.contains("ReduceOnly") {
                            error!(symbol = %sym,
                                "ALARM: full exit ReduceOnly rejected; reconciliation deferred (guardian_lock held)");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Persist a would-be entry blocked by true shadow mode into the
    /// existing decision_logs table (no migration needed), at most once
    /// per SHADOW_PERSIST_WINDOW_SECS per (symbol, side, strategy) so a
    /// 24h soak yields analyzable records without flooding the DB.
    /// Returns true when a record was written.
    pub fn persist_shadow_decision(
        &self,
        sym: &Symbol,
        side: domain::Side,
        strategy_id: &str,
        entry_price: Decimal,
        hard_sl: Decimal,
        tp1_price: Decimal,
        sizing: Option<&capital_management::SizingPlan>,
        mut evidence: serde_json::Value,
    ) -> bool {
        let now = Utc::now();
        let key = format!("{}|{:?}|{}", sym.as_str(), side, strategy_id);
        {
            let mut seen = self.shadow_last_persisted.write().unwrap();
            if let Some(&last) = seen.get(&key) {
                if now.timestamp() - last < SHADOW_PERSIST_WINDOW_SECS {
                    return false;
                }
            }
            seen.insert(key, now.timestamp());
            // Bound memory: drop stale keys opportunistically.
            if seen.len() > 4096 {
                let cutoff = now.timestamp() - SHADOW_PERSIST_WINDOW_SECS;
                seen.retain(|_, &mut t| t >= cutoff);
            }
        }
        if let Some(obj) = evidence.as_object_mut() {
            obj.insert("side".into(), serde_json::json!(format!("{side:?}")));
            obj.insert("strategy_id".into(), serde_json::json!(strategy_id));
            obj.insert("entry".into(), serde_json::json!(entry_price.to_string()));
            obj.insert("sl".into(), serde_json::json!(hard_sl.to_string()));
            obj.insert("tp1".into(), serde_json::json!(tp1_price.to_string()));
            if let Some(sz) = sizing {
                obj.insert("qty".into(), serde_json::json!(sz.quantity.to_string()));
                obj.insert("notional".into(), serde_json::json!(sz.notional_usdt.to_string()));
                obj.insert("leverage".into(), serde_json::json!(sz.leverage.to_string()));
                obj.insert("risk_pct".into(), serde_json::json!(sz.risk_pct_of_equity.to_string()));
            }
        }
        let rec = DecisionLogRecord {
            decision_id: Uuid::new_v4(),
            symbol: sym.clone(),
            action: "ShadowEnter".into(),
            reason_code: "SHADOW_MODE_ENTRY_BLOCKED".into(),
            explanation: format!(
                "shadow_mode=true: would-be {side:?} entry via {strategy_id} at {entry_price} blocked, no order sent"
            ),
            evidence_json: evidence,
            created_at: now,
        };
        match self.store.insert_decision_log(&rec) {
            Ok(()) => true,
            Err(e) => {
                error!(symbol = %sym, error = %e, "Failed persisting shadow decision");
                false
            }
        }
    }

    /// Persist a sizing rejection under shadow mode as its OWN
    /// decision_logs category (action ShadowSizingRejected, reason
    /// SHADOW_SIZING_REJECTED) so soak analysis can separate
    /// "would have entered" (ShadowEnter) from "could not size at
    /// this equity/tier". Same per-(symbol,side,strategy) dedup
    /// window as ShadowEnter. No-op outside shadow mode.
    pub fn persist_shadow_sizing_rejection(
        &self,
        sym: &Symbol,
        side: domain::Side,
        strategy_id: &str,
        entry_price: Decimal,
        rejection_code: &str,
        mut evidence: serde_json::Value,
    ) -> bool {
        if !self.config.engine.shadow_mode {
            return false;
        }
        let now = Utc::now();
        let key = format!("sizing|{}|{:?}|{}", sym.as_str(), side, strategy_id);
        {
            let mut seen = self.shadow_last_persisted.write().unwrap();
            if let Some(&last) = seen.get(&key) {
                if now.timestamp() - last < SHADOW_PERSIST_WINDOW_SECS {
                    return false;
                }
            }
            seen.insert(key, now.timestamp());
            if seen.len() > 4096 {
                let cutoff = now.timestamp() - SHADOW_PERSIST_WINDOW_SECS;
                seen.retain(|_, &mut t| t >= cutoff);
            }
        }
        if let Some(obj) = evidence.as_object_mut() {
            obj.insert("shadow_mode".into(), serde_json::json!(true));
            obj.insert("category".into(), serde_json::json!("sizing_rejected"));
            obj.insert("side".into(), serde_json::json!(format!("{side:?}")));
            obj.insert("strategy_id".into(), serde_json::json!(strategy_id));
            obj.insert("entry".into(), serde_json::json!(entry_price.to_string()));
            obj.insert("rejection_code".into(), serde_json::json!(rejection_code));
        }
        let rec = DecisionLogRecord {
            decision_id: Uuid::new_v4(),
            symbol: sym.clone(),
            action: "ShadowSizingRejected".into(),
            reason_code: "SHADOW_SIZING_REJECTED".into(),
            explanation: format!(
                "shadow_mode=true: {side:?} setup via {strategy_id} rejected at sizing ({rejection_code}), no order sent"
            ),
            evidence_json: evidence,
            created_at: now,
        };
        match self.store.insert_decision_log(&rec) {
            Ok(()) => true,
            Err(e) => {
                error!(symbol = %sym, error = %e, "Failed persisting shadow sizing rejection");
                false
            }
        }
    }

    /// TP plan for a signal, identical construction for organic
    /// candidates and the shadow fixture (predictive builder +
    /// notional adaptation at the tier's estimated size).
    fn tp_plan_for_signal(
        &self,
        sig: &strategy::StrategySignal,
        analysis: &SymbolFullAnalysis,
        spec: &ContractSpec,
        equity_usdt: Decimal,
        cap_prof: &AdaptiveCapitalProfile,
    ) -> domain::TpPlan {
        if strategy::is_trend_breakout_strategy(&sig.strategy_id) {
            return momentum_wiring::trend_tp_plan(sig);
        }
        let mut plan = build_predictive_tp_plan(
            sig.entry_price,
            sig.suggested_hard_sl,
            sig.side,
            &analysis.features,
            &analysis.structure,
            &analysis.liquidity,
        );
        let sl_pct_est = ((sig.entry_price - sig.suggested_hard_sl).abs()
            / sig.entry_price.max(Decimal::new(1, 8)))
            + Decimal::new(20, 4);
        let risk_budget = equity_usdt
            * cap_prof.effective_max_risk_per_trade_pct
            / Decimal::new(100, 0);
        let est_notional = if sl_pct_est > Decimal::ZERO {
            (risk_budget / sl_pct_est)
                .min(cap_prof.max_affordable_notional_usdt)
                .max(spec.min_notional)
        } else {
            cap_prof.max_affordable_notional_usdt.max(spec.min_notional)
        };
        adapt_tp_plan_for_notional(
            &mut plan,
            sig.entry_price,
            sig.suggested_hard_sl,
            est_notional,
            spec.min_notional,
        );
        plan
    }

    /// Win probability + Kelly/vol context, identical construction
    /// for organic candidates and the shadow fixture.
    fn kelly_ctx_for(
        &self,
        sig: &strategy::StrategySignal,
        analysis: &SymbolFullAnalysis,
        plan: &domain::TpPlan,
        cap_prof: &AdaptiveCapitalProfile,
    ) -> (f64, KellyVolContext) {
        let raw_win_prob = match sig.side {
            domain::Side::Long => analysis.prediction.scenarios.bullish_continuation,
            domain::Side::Short => analysis.prediction.scenarios.bearish_reversal,
        };
        let win_prob = if strategy::is_trend_breakout_strategy(&sig.strategy_id) {
            momentum_wiring::TREND_WIN_PROB
        } else if is_range_or_reversal_strategy(&sig.strategy_id)
            && matches!(
                sig.regime,
                domain::MarketRegime::Sideways | domain::MarketRegime::Transition
            )
        {
            let struct_p =
                raw_win_prob + analysis.prediction.scenarios.sideways_consolidation * 0.30;
            let conf_p = (sig.confluence_score_0_100 / 135.0).clamp(0.40, 0.72);
            (struct_p * 0.55 + conf_p * 0.45)
                .max(raw_win_prob)
                .clamp(0.20, 0.82)
        } else {
            raw_win_prob
        };
        let forecast_vol = analysis
            .features
            .garch_volatility
            .max(analysis.features.yang_zhang_volatility)
            .max(analysis.features.ewma_volatility);
        let (losing_streak_now, live_mode_now) = (
            self.portfolio
                .read()
                .unwrap()
                .effective_consecutive_losses_at(Utc::now()),
            self.risk.read().unwrap().mode(),
        );
        let kelly_ctx = KellyVolContext::for_capital_tier(
            cap_prof.tier,
            losing_streak_now,
            live_mode_now,
            win_prob,
            plan.expected_rr.to_f64().unwrap_or(1.5),
            forecast_vol,
        )
        .with_setup_grade_scale(sig.setup_grade.risk_scale());
        (win_prob, kelly_ctx)
    }

    /// Persist a fixture funnel record (`action='ShadowFixture'`),
    /// always tagged `source=fixture`. Selection-blocked records are
    /// deduped per SHADOW_PERSIST_WINDOW_SECS; the injected run's
    /// completion record is always written exactly once.
    fn persist_shadow_fixture_funnel(
        &self,
        reason_code: &str,
        symbol: &Symbol,
        mut evidence: serde_json::Value,
        dedup: bool,
    ) -> bool {
        let now = Utc::now();
        if dedup {
            let key = format!("fixture|{reason_code}");
            let mut seen = self.shadow_last_persisted.write().unwrap();
            if let Some(&last) = seen.get(&key) {
                if now.timestamp() - last < SHADOW_PERSIST_WINDOW_SECS {
                    return false;
                }
            }
            seen.insert(key, now.timestamp());
        }
        if let Some(obj) = evidence.as_object_mut() {
            obj.insert("source".into(), serde_json::json!(shadow_fixture::FIXTURE_SOURCE));
            obj.insert("shadow_mode".into(), serde_json::json!(true));
        }
        let rec = DecisionLogRecord {
            decision_id: Uuid::new_v4(),
            symbol: symbol.clone(),
            action: "ShadowFixture".into(),
            reason_code: reason_code.into(),
            explanation: format!(
                "shadow fixture funnel source=fixture reason={reason_code} (positive control; excluded from organic statistics)"
            ),
            evidence_json: evidence,
            created_at: now,
        };
        match self.store.insert_decision_log(&rec) {
            Ok(()) => true,
            Err(e) => {
                error!(error = %e, "Failed persisting shadow fixture funnel");
                false
            }
        }
    }

    /// Simulated book for synthetic-fixture dry-sizing ONLY: equity
    /// anchors scaled by the same ratio (drawdown % preserved),
    /// streak/positions/trades carried unchanged. The real book is
    /// never mutated; caller must hold the shadow interlock.
    fn synthetic_fixture_book(&self, simulated_equity: Decimal) -> PortfolioBook {
        let mut book = self.portfolio.read().unwrap().clone();
        if book.equity_usdt > Decimal::ZERO && simulated_equity > Decimal::ZERO {
            let ratio = simulated_equity / book.equity_usdt;
            book.peak_equity_usdt *= ratio;
            book.day_start_equity_usdt *= ratio;
            book.week_start_equity_usdt *= ratio;
            book.equity_usdt = simulated_equity;
        }
        book
    }

    /// Shadow fixture selection + injection. Runs after discovery and
    /// candidate assembly, before the tournament loop's scan filter.
    ///
    /// Selection probes evaluate the REAL gate functions (scan filter,
    /// freshness, analysis, timing, decision incl. uncertainty,
    /// sizing feasibility, risk gateway, EV) for discovered
    /// candidates and pick the first that honestly passes all of
    /// them, with a dry-sizing proof (fresh spec, current price,
    /// Nano risk budget, qty above min-qty, notional inside the tier
    /// cap with >=5% margin). Exactly one candidate is then injected
    /// at the front of `candidate_syms`; the tournament loop re-runs
    /// every gate on it and the shadow gate blocks execution. If no
    /// candidate passes (e.g. every candidate stops at uncertainty
    /// or sizing), nothing is injected, the funnel histogram split by
    /// momentum class (early/established/exhausted/unclassified) and
    /// rejection reason is persisted, and selection retries next
    /// cycle. Stopping at uncertainty is NOT a passed positive
    /// control; only a fixture `ShadowEnter` is.
    fn maybe_inject_shadow_fixture(
        &self,
        candidate_syms: &mut Vec<Symbol>,
        marks: &HashMap<Symbol, Decimal>,
        active_session: TradingSession,
        cycle_id: u64,
    ) {
        if !self.config.engine.shadow_fixture_injection_enabled {
            return;
        }
        // Runtime fail-closed (defense in depth behind config
        // validation): synthetic sizing never runs outside the full
        // shadow interlock, whatever the config object holds.
        if !shadow_fixture::synthetic_fixture_allowed(
            self.config.engine.shadow_mode,
            self.config.engine.momentum_entries_enabled,
            self.config.engine.shadow_fixture_injection_enabled,
            self.config.engine.shadow_fixture_synthetic_enabled,
        ) {
            error!("SYNTHETIC fixture blocked: shadow interlock not satisfied (fail-closed, no injection)");
            return;
        }
        let synthetic_enabled = self.config.engine.shadow_fixture_synthetic_enabled;
        let (fixture_id, attempts) = {
            let mut st = self.shadow_fixture.write().unwrap();
            if !st.is_pending() {
                return;
            }
            st.selection_attempts += 1;
            (st.fixture_id.clone(), st.selection_attempts)
        };
        let now = Utc::now();
        let real_equity = self.portfolio.read().unwrap().equity_usdt;
        // Synthetic variant dry-sizes against declared simulated
        // equity (tagged SYNTHETIC everywhere); real equity/config/
        // risk are untouched. Flat-only: simulated exposure against
        // real open positions would misstate the risk gateway.
        if synthetic_enabled
            && !self.portfolio.read().unwrap().open_positions.is_empty()
        {
            warn!("SYNTHETIC fixture selection skipped: real open positions present (flat-only positive control)");
            return;
        }
        let equity = if synthetic_enabled {
            shadow_fixture::synthetic_equity_usdt(real_equity)
        } else {
            real_equity
        };
        let cap_prof = resolve_capital_profile(equity, &self.config.risk);
        let mode = self.risk.read().unwrap().mode();
        let taker_bps = self.config.exchange.taker_fee_bps.to_f64().unwrap_or(5.0);
        // Same entry-leg fee as the evaluation loop charges for this id.
        let maker_bps = if decide_entry_order_routing(
            shadow_fixture::FIXTURE_STRATEGY_ID, 0.0, 0.0, false,
        )
        .prefer_maker_limit
        {
            self.config.exchange.maker_fee_bps.to_f64().unwrap_or(2.0)
        } else {
            taker_bps
        };
        let specs_refresh_age_ms =
            now.timestamp_millis() - self.last_contract_specs_refresh_ms.load(Ordering::Relaxed);
        let paper_mode = self.config.engine.mode == domain::ExecutionMode::Paper
            || self.exchange.is_paper();
        let specs_guard = self.specs.read().unwrap();
        let specs_len = specs_guard.len();
        let specs_loaded = self.config.engine.mode != domain::ExecutionMode::Paper
            && specs_len >= 100;

        let mut funnel: Vec<shadow_fixture::FixtureFunnelStage> = Vec::new();
        // Histogram key: "{momentum_class}:{stage}:{reason}".
        let mut histogram: HashMap<String, u64> = HashMap::new();
        let record = |funnel: &mut Vec<shadow_fixture::FixtureFunnelStage>,
                          histogram: &mut HashMap<String, u64>,
                          class: &str,
                          stage: &str,
                          reason: &str,
                          detail: String| {
            *histogram
                .entry(format!("{class}:{stage}:{reason}"))
                .or_insert(0) += 1;
            funnel.push(shadow_fixture::FixtureFunnelStage::fail(
                stage,
                format!("class={class} reason={reason} {detail}"),
            ));
        };

        // Probe pool: ranked discovery candidates first, then other
        // symbols already in market data (deep-probed this cycle).
        // The deep scan's ATR-distance sizing pre-check can reject
        // every Nano candidate before ranking; the fixture must still
        // be able to prove sizing with its own SL construction, so
        // its pool is not limited to ranked survivors. Injection
        // still happens after discovery, before the tournament scan
        // filter, and every gate below applies unchanged.
        let mut probe_pool: Vec<Symbol> = candidate_syms.clone();
        {
            let mut extra = self.market_data.read().unwrap().all_symbols();
            extra.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            for sym in extra {
                if !probe_pool.contains(&sym) {
                    probe_pool.push(sym);
                }
            }
        }
        if probe_pool.is_empty() {
            record(&mut funnel, &mut histogram, "unclassified", "discovery",
                "DISCOVERY_EMPTY", "no ranked candidates and no market-data symbols".into());
        }
        // Cheap eligibility over the WHOLE pool before capping
        // expensive probes: truncating to the first 24 first let
        // 19 stale + 5 not-trading symbols exhaust the probe budget
        // while valid candidates sat behind them (2026-12-23 soak,
        // dry-sizing unreachable). Shortlisted candidates still
        // re-run spec/scan/freshness and every downstream gate in
        // the loop below, unchanged.
        let (eligible_probes, probe_skipped) = {
            let market_guard = self.market_data.read().unwrap();
            shadow_fixture::fixture_probe_shortlist(
                probe_pool,
                usize::MAX,
                |sym| {
                    let real_spec = specs_guard.get(sym);
                    let eff_spec = real_spec.map(|sp| {
                        if synthetic_enabled {
                            shadow_fixture::synthetic_spec(sp)
                        } else {
                            sp.clone()
                        }
                    });
                    let spec = eff_spec.as_ref();
                    if let Some(code) = shadow_fixture::fixture_spec_block_reason(
                        spec,
                        specs_len,
                        specs_refresh_age_ms,
                        now,
                        cap_prof.max_affordable_notional_usdt,
                        paper_mode,
                    ) {
                        return Some(code);
                    }
                    if let Some(code) = scan_candidate_block_reason(
                        spec,
                        specs_loaded,
                        self.config.exchange.allow_tradfi_perpetuals,
                        cap_prof.max_affordable_notional_usdt,
                    ) {
                        return Some(code);
                    }
                    if market_guard.validate_freshness(sym, now).is_err() {
                        return Some("STALE_DATA");
                    }
                    None
                },
            )
        };
        for (sym, code) in probe_skipped {
            let class_label = match self.momentum_snapshot(&sym).map(|s| s.class) {
                Some(momentum::MomentumClass::Early) => "early",
                Some(momentum::MomentumClass::Established) => "established",
                Some(momentum::MomentumClass::Exhausted) => "exhausted",
                _ => "unclassified",
            };
            let stage = if code == "STALE_DATA" {
                "freshness"
            } else if code.starts_with("FIXTURE_") {
                "spec"
            } else {
                "scan_filter"
            };
            record(&mut funnel, &mut histogram, class_label, stage, code,
                format!("symbol={sym} prefilter_skipped"));
        }
        // Rank ALL eligible probes by min_notional ascending before
        // capping expensive probes: the dry-sizing ceiling scales
        // inversely with min_notional, so smallest-minimum symbols
        // are the only ones whose SL window can be non-empty at a
        // streak-reduced cap (2026-12-24 soak: 72 probes in pool
        // order, all gugur SL/decision, dry-sizing never recorded).
        let eligible_total = eligible_probes.len();
        let probe_shortlist = shadow_fixture::fixture_rank_probes_by_min_notional(
            eligible_probes,
            shadow_fixture::MAX_FIXTURE_PROBES,
            |sym| {
                specs_guard
                    .get(sym)
                    .and_then(|s| s.min_notional.to_f64())
                    .unwrap_or(f64::MAX)
            },
        );
        if eligible_total > probe_shortlist.len() {
            record(&mut funnel, &mut histogram, "unclassified", "probe_cap",
                "ELIGIBLE_BEYOND_PROBE_CAP",
                format!("eligible_total={eligible_total} probed={} ranked_by=min_notional_asc",
                    probe_shortlist.len()));
        }
        // Closest dry-sizing attempt this cycle, recorded in the
        // blocked evidence even when no candidate passes.
        let mut dry_sizing_best: Option<serde_json::Value> = None;
        let mut dry_sizing_best_margin = f64::NEG_INFINITY;
        for sym in probe_shortlist {
            let snap = self.momentum_snapshot(&sym);
            let class_label = match snap.map(|s| s.class) {
                Some(momentum::MomentumClass::Early) => "early",
                Some(momentum::MomentumClass::Established) => "established",
                Some(momentum::MomentumClass::Exhausted) => "exhausted",
                _ => "unclassified",
            };
            // 1. Fixture spec eligibility (non-TradFi, trading, fresh
            //    non-fallback spec, min-notional margin vs cap).
            let spec = specs_guard.get(&sym).cloned().map(|sp| {
                if synthetic_enabled {
                    shadow_fixture::synthetic_spec(&sp)
                } else {
                    sp
                }
            });
            if let Some(code) = shadow_fixture::fixture_spec_block_reason(
                spec.as_ref(),
                specs_len,
                specs_refresh_age_ms,
                now,
                cap_prof.max_affordable_notional_usdt,
                paper_mode,
            ) {
                record(&mut funnel, &mut histogram, class_label, "spec", code,
                    format!("symbol={sym}"));
                continue;
            }
            let spec = spec.expect("eligible spec present");
            let synthetic_ctx = synthetic_enabled.then(|| {
                shadow_fixture::SyntheticFixtureContext::new(
                    real_equity,
                    specs_guard.get(&sym).map(|sp| sp.min_notional)
                        .unwrap_or(spec.min_notional))
            });
            // 2. Organic scan filter, same call as the tournament loop.
            if let Some(code) = scan_candidate_block_reason(
                Some(&spec),
                specs_loaded,
                self.config.exchange.allow_tradfi_perpetuals,
                cap_prof.max_affordable_notional_usdt,
            ) {
                record(&mut funnel, &mut histogram, class_label, "scan_filter", code,
                    format!("symbol={sym}"));
                continue;
            }
            // 3. Freshness + real analysis.
            if let Err(e) = self.market_data.read().unwrap().validate_freshness(&sym, now) {
                record(&mut funnel, &mut histogram, class_label, "freshness",
                    "STALE_DATA", format!("symbol={sym} {e}"));
                continue;
            }
            let analysis = match self.analyze_symbol(&sym) {
                Ok(a) => a,
                Err(e) => {
                    record(&mut funnel, &mut histogram, class_label, "analysis",
                        "ANALYSIS_FAILED", format!("symbol={sym} {e}"));
                    continue;
                }
            };
            if self.symbol_cooldown_remaining(&sym, now).is_some() {
                record(&mut funnel, &mut histogram, class_label, "cooldown",
                    "SYMBOL_IN_COOLDOWN", format!("symbol={sym}"));
                continue;
            }
            // Side from the real prediction (preferred side, else the
            // stronger directional scenario).
            let side = analysis.prediction.preferred_side.unwrap_or_else(|| {
                if analysis.prediction.scenarios.bullish_continuation
                    >= analysis.prediction.scenarios.bearish_reversal
                {
                    domain::Side::Long
                } else {
                    domain::Side::Short
                }
            });
            if let Some(s) = snap {
                if s.class == momentum::MomentumClass::Exhausted && s.side == Some(side) {
                    record(&mut funnel, &mut histogram, class_label, "momentum",
                        "EXHAUSTED_NO_CHASE", format!("symbol={sym} side={side:?}"));
                    continue;
                }
            }
            let entry_price = Decimal::try_from(analysis.features.last_price)
                .unwrap_or(Decimal::ZERO);
            if entry_price <= Decimal::ZERO {
                record(&mut funnel, &mut histogram, class_label, "analysis",
                    "NO_MARKET_PRICE", format!("symbol={sym}"));
                continue;
            }
            let total_cost_bps = maker_bps
                + taker_bps
                + analysis.liquidity.spread_bps
                + analysis.liquidity.effective_slippage_bps();
            // Analytic SL window intersecting ATR band, fee-drag
            // floor and the dry-sizing ceiling at the REAL effective
            // cap (streak/grade/drawdown/vol/heat; kelly omitted so
            // cap is an upper bound — downstream gates still decide).
            // Empty window = explicit dry-sizing record, not an
            // opaque sl_window rejection with no sizing evidence.
            let cap_snap = self.portfolio.read().unwrap().snapshot(&HashMap::new());
            let eff_cap = effective_risk_cap(
                &cap_prof,
                &self.config.risk,
                cap_snap.consecutive_losses,
                1.0,
                analysis.features.atr_pct,
                None,
                RiskCapContext {
                    daily_drawdown_pct: cap_snap.daily_drawdown_pct,
                    weekly_drawdown_pct: cap_snap.weekly_drawdown_pct,
                    total_drawdown_pct: cap_snap.total_drawdown_pct,
                    portfolio_exposure_pct: cap_snap.exposure_pct_of_equity,
                },
            );
            let sl_window = shadow_fixture::fixture_sl_window(
                analysis.features.atr_pct,
                total_cost_bps,
                equity.to_f64().unwrap_or(0.0),
                eff_cap.cap_pct.to_f64().unwrap_or(0.0),
                spec.min_notional.to_f64().unwrap_or(f64::MAX),
                total_cost_bps,
            );
            let dry_attempt = serde_json::json!({
                "source": shadow_fixture::FIXTURE_SOURCE,
                "fixture_id": fixture_id,
                "symbol": sym.as_str(),
                "dry_sizing_recorded": true,
                "window_feasible": sl_window.feasible(),
                "sl_lo_bps": sl_window.lo_bps,
                "sl_hi_bps": sl_window.hi_bps,
                "window_margin_bps": sl_window.margin_bps(),
                "atr_lo_bps": sl_window.atr_lo_bps,
                "atr_hi_bps": sl_window.atr_hi_bps,
                "fee_drag_floor_bps": sl_window.fee_drag_floor_bps,
                "sizing_ceiling_bps": sl_window.sizing_ceiling_bps,
                "atr_pct": analysis.features.atr_pct,
                "total_cost_bps": total_cost_bps,
                "equity_usdt": equity.to_string(),
                "effective_cap_pct_upper_bound": eff_cap.cap_pct.to_string(),
                "consecutive_losses": cap_snap.consecutive_losses,
                "min_notional_usdt": spec.min_notional.to_string(),
                "synthetic": synthetic_ctx.as_ref().map(|c| c.evidence())
                    .unwrap_or(serde_json::Value::Null),
            });
            if sl_window.margin_bps() > dry_sizing_best_margin {
                dry_sizing_best_margin = sl_window.margin_bps();
                dry_sizing_best = Some(dry_attempt);
            }
            let sl_grid = shadow_fixture::fixture_sl_candidates_in_window(&sl_window);
            if sl_grid.is_empty() {
                record(&mut funnel, &mut histogram, class_label, "dry_sizing",
                    "DRY_SIZING_WINDOW_EMPTY",
                    format!("symbol={sym} sl_lo_bps={:.1} sl_hi_bps={:.1} fee_drag_floor_bps={:.1} sizing_ceiling_bps={:.1} atr_pct={:.5} cost_bps={total_cost_bps:.1} equity={equity} cap_pct={} min_notional={} dry_sizing_recorded=true",
                        sl_window.lo_bps, sl_window.hi_bps,
                        sl_window.fee_drag_floor_bps, sl_window.sizing_ceiling_bps,
                        analysis.features.atr_pct, eff_cap.cap_pct,
                        spec.min_notional));
                continue;
            }
            // 4. SL-distance construction search: every candidate
            //    distance runs the real timing/decision/sizing/risk/EV
            //    gates. First fully-passing construction wins.
            let mut deepest: (&str, String, String) = (
                "sl_window",
                "NO_SL_PASSED".into(),
                format!("symbol={sym}"),
            );
            let mut injected: Option<(
                strategy::StrategySignal,
                serde_json::Value,
                serde_json::Value,
                Option<shadow_fixture::SyntheticFixtureContext>,
            )> = None;
            for sl_bps in sl_grid {
                let mut sig = shadow_fixture::fixture_signal(
                    &fixture_id, &sym, side, analysis.regime.regime,
                    entry_price, sl_bps, now,
                );
                if let Some(ctx) = &synthetic_ctx {
                    shadow_fixture::tag_signal_synthetic(&mut sig, ctx);
                }
                let timing = evaluate_entry_timing(
                    &sig, &analysis.features, &analysis.structure,
                    &analysis.order_flow, &analysis.regime, now,
                    sig.max_z_overextension,
                );
                if timing.verdict != EntryTimingVerdict::ExecuteNow {
                    deepest = ("timing", format!("{:?}", timing.verdict),
                        format!("symbol={sym} {}", timing.reason));
                    break; // timing does not depend on SL distance
                }
                let plan = self.tp_plan_for_signal(&sig, &analysis, &spec, equity, &cap_prof);
                let secs_to_next_funding = self
                    .market_data
                    .read()
                    .unwrap()
                    .get(&sym)
                    .and_then(|s| s.derivatives.latest())
                    .map(|d| (d.next_funding_time - now).num_seconds());
                let dec = {
                    let learning = self.learning.read().unwrap();
                    evaluate_entry_decision_full(
                        &sym, mode, &self.config.risk, Some(&sig), Some(&timing),
                        &analysis.prediction, &analysis.liquidity, &learning,
                        plan.expected_rr, analysis.derivatives.funding_rate_bps,
                        maker_bps, taker_bps, Some(sl_bps), secs_to_next_funding,
                    )
                };
                if matches!(dec.action, TradeAction::Wait) {
                    deepest = ("decision", dec.reason_code.clone(),
                        format!("symbol={sym} sl_bps={sl_bps:.0} uncertainty={:.3} max_uncertainty={:.3} fused={:.1} {}",
                            analysis.prediction.uncertainty_score,
                            self.config.risk.max_uncertainty_for_entry,
                            dec.fused_score_0_100, dec.explanation));
                    continue;
                }
                let friction_bps = total_cost_bps;
                let (win_prob, kelly_ctx) =
                    self.kelly_ctx_for(&sig, &analysis, &plan, &cap_prof);
                if let Err(code) = self.sizing_feasibility_gate(
                    &sym, side, &sig.strategy_id, sig.entry_price,
                    sig.suggested_hard_sl, &spec, equity, &cap_prof, friction_bps,
                    analysis.features.atr_pct, sig.setup_grade.risk_scale(), Some(kelly_ctx),
                ) {
                    deepest = ("sizing_feasibility", code.clone(),
                        format!("symbol={sym} sl_bps={sl_bps:.0}"));
                    continue;
                }
                let approval = {
                    let risk = self.risk.read().unwrap();
                    // Synthetic: simulated book (drawdown %/streak
                    // preserved); real book never mutated.
                    let book = if synthetic_enabled {
                        self.synthetic_fixture_book(equity)
                    } else {
                        self.portfolio.read().unwrap().clone()
                    };
                    risk.approve_entry_with_kelly(
                        &sym, side, sig.entry_price, sig.suggested_hard_sl,
                        analysis.features.atr_pct, &spec, &book, marks,
                        Some(kelly_ctx),
                    )
                };
                if !approval.approved {
                    deepest = ("risk", "RISK_GATEWAY_REJECTED".into(),
                        format!("symbol={sym} sl_bps={sl_bps:.0} {}",
                            approval.rejection_reason.clone().unwrap_or_default()));
                    continue;
                }
                let Some(sizing) = approval.sizing else {
                    deepest = ("risk", "APPROVAL_WITHOUT_SIZING_PLAN".into(),
                        format!("symbol={sym} sl_bps={sl_bps:.0}"));
                    continue;
                };
                // Dry-sizing proof (Alfi): qty strictly above min-qty,
                // notional at/above min-notional and inside the tier
                // cap with >=5% margin, from the fresh spec, current
                // price and Nano risk budget.
                let cap = cap_prof.max_affordable_notional_usdt;
                let cap_margin_pct = if cap > Decimal::ZERO {
                    ((cap - sizing.notional_usdt) / cap * Decimal::new(100, 0))
                        .to_f64().unwrap_or(0.0)
                } else {
                    0.0
                };
                if sizing.quantity <= spec.min_qty
                    || sizing.notional_usdt < spec.min_notional
                    || sizing.notional_usdt > cap * Decimal::new(95, 2)
                {
                    deepest = ("dry_sizing", "DRY_SIZING_MARGIN_FAILED".into(),
                        format!("symbol={sym} qty={} min_qty={} notional={} min_notional={} cap={cap} cap_margin_pct={cap_margin_pct:.1}",
                            sizing.quantity, spec.min_qty, sizing.notional_usdt,
                            spec.min_notional));
                    continue;
                }
                // EV gate, same inputs as the tournament loop.
                let rt_cost_bps = total_cost_bps;
                let net_ev_r = compute_plan_net_ev_r(
                    &plan, sig.entry_price, sig.suggested_hard_sl, win_prob, rt_cost_bps,
                );
                let (session_weight, symbol_weight) = {
                    let learning = self.learning.read().unwrap();
                    (learning.session_weight(active_session), learning.symbol_weight(&sym))
                };
                let ranking_inputs = RankingInputs {
                    side,
                    p_win: win_prob,
                    rr: plan.expected_rr.to_f64().unwrap_or(0.0),
                    sl_dist_bps: sl_bps,
                    maker_fee_bps: maker_bps,
                    taker_fee_bps: taker_bps,
                    spread_bps: analysis.liquidity.spread_bps,
                    slippage_bps: analysis.liquidity.effective_slippage_bps(),
                    funding_rate_bps: analysis.derivatives.funding_rate_bps,
                    funding_intervals: 1.0,
                    stage: snap.map(|s| ranking_stage(s.class))
                        .unwrap_or(RankingStage::Unknown),
                    extension_atr: snap.map(|s| s.extension_atr).unwrap_or(0.0),
                    liquidity_quality: (1.0
                        - (analysis.liquidity.spread_bps / 50.0).clamp(0.0, 1.0))
                    .clamp(0.0, 1.0),
                    correlation_penalty: 0.0,
                    uncertainty: analysis.prediction.uncertainty_score,
                    data_stale: false,
                    session_weight,
                    symbol_weight,
                };
                let (ev_verdict, _) = ev_gate(&ranking_inputs, 0.0);
                if !ev_verdict.allows_execution() || net_ev_r <= 0.0 {
                    deepest = ("ev_gate", ev_verdict.reason_code().into(),
                        format!("symbol={sym} sl_bps={sl_bps:.0} net_ev_r={net_ev_r:.3}"));
                    continue;
                }
                let risk_budget = equity
                    * cap_prof.effective_max_risk_per_trade_pct
                    / Decimal::new(100, 0);
                let dry_sizing = serde_json::json!({
                    "source": shadow_fixture::FIXTURE_SOURCE,
                    "fixture_id": fixture_id,
                    "symbol": sym.as_str(),
                    "side": format!("{side:?}"),
                    "spec_updated_at": spec.updated_at.to_rfc3339(),
                    "spec_age_ms": (now - spec.updated_at).num_milliseconds(),
                    "specs_len": specs_len,
                    "entry_price": entry_price.to_string(),
                    "sl_bps": sl_bps,
                    "atr_pct": analysis.features.atr_pct,
                    "equity_usdt": equity.to_string(),
                    "capital_tier": format!("{:?}", cap_prof.tier),
                    "risk_budget_usdt": risk_budget.to_string(),
                    "effective_max_risk_per_trade_pct":
                        cap_prof.effective_max_risk_per_trade_pct.to_string(),
                    "qty": sizing.quantity.to_string(),
                    "min_qty": spec.min_qty.to_string(),
                    "qty_above_min_qty": sizing.quantity > spec.min_qty,
                    "notional_usdt": sizing.notional_usdt.to_string(),
                    "min_notional_usdt": spec.min_notional.to_string(),
                    "cap_notional_usdt": cap.to_string(),
                    "cap_margin_pct": cap_margin_pct,
                    "leverage": sizing.leverage.to_string(),
                    "risk_pct_of_equity": sizing.risk_pct_of_equity.to_string(),
                    "bumped_to_min_notional": sizing.bumped_to_min_notional,
                    "synthetic": synthetic_ctx.as_ref().map(|c| c.evidence())
                        .unwrap_or(serde_json::Value::Null),
                });
                let decision_features = serde_json::json!({
                    "source": shadow_fixture::FIXTURE_SOURCE,
                    "fixture_id": fixture_id,
                    "symbol": sym.as_str(),
                    "side": format!("{side:?}"),
                    "momentum_class": class_label,
                    "regime": format!("{:?}", analysis.regime.regime),
                    "uncertainty": analysis.prediction.uncertainty_score,
                    "max_uncertainty_for_entry": self.config.risk.max_uncertainty_for_entry,
                    "uncertainty_gate_passed_on_data":
                        analysis.prediction.uncertainty_score
                            <= self.config.risk.max_uncertainty_for_entry,
                    "directional_confidence_0_100":
                        analysis.prediction.directional_confidence_0_100,
                    "p_bullish": analysis.prediction.scenarios.bullish_continuation,
                    "p_sideways": analysis.prediction.scenarios.sideways_consolidation,
                    "p_bearish": analysis.prediction.scenarios.bearish_reversal,
                    "declared_confluence": shadow_fixture::FIXTURE_CONFLUENCE,
                    "fused_score_0_100": dec.fused_score_0_100,
                    "operational_mode": format!("{mode:?}"),
                    "spread_bps": analysis.liquidity.spread_bps,
                    "spread_widened": analysis.liquidity.spread_widened,
                    "total_cost_bps": total_cost_bps,
                    "fee_drag_pct_of_r": total_cost_bps / sl_bps * 100.0,
                    "estimated_rr": plan.expected_rr.to_string(),
                    "min_net_rr_ratio": self.config.risk.min_net_rr_ratio.to_string(),
                    "funding_rate_bps": analysis.derivatives.funding_rate_bps,
                    "win_prob": win_prob,
                    "net_ev_r": net_ev_r,
                    "decision_reason_code": dec.reason_code,
                    "synthetic": synthetic_ctx.as_ref().map(|c| c.evidence())
                        .unwrap_or(serde_json::Value::Null),
                });
                injected = Some((sig, dry_sizing, decision_features, synthetic_ctx.clone()));
                break;
            }
            match injected {
                Some((sig, dry_sizing, decision_features, synthetic_ctx)) => {
                    funnel.push(shadow_fixture::FixtureFunnelStage::pass(
                        "selection",
                        format!("class={class_label} symbol={sym} side={side:?} \
                                 dry_sizing and decision features recorded{}",
                                 if synthetic_enabled { " SYNTHETIC simulated equity/spec" } else { "" }),
                    ));
                    {
                        let mut st = self.shadow_fixture.write().unwrap();
                        st.status = shadow_fixture::FixtureStatus::Injected;
                        st.symbol = Some(sym.clone());
                        st.side = Some(side);
                        st.signal = Some(sig);
                        st.funnel = funnel;
                        st.dry_sizing = Some(dry_sizing);
                        st.decision_features = Some(decision_features);
                        st.synthetic = synthetic_ctx;
                    }
                    candidate_syms.retain(|s| s != &sym);
                    candidate_syms.insert(0, sym.clone());
                    info!(
                        cycle_id, symbol = %sym, side = ?side,
                        source = shadow_fixture::FIXTURE_SOURCE,
                        fixture_id = %fixture_id,
                        "Shadow fixture injected after discovery (one per run); \
                         tournament gates and shadow block apply unchanged"
                    );
                    return;
                }
                None => {
                    let (stage, reason, detail) = deepest;
                    record(&mut funnel, &mut histogram, class_label, stage, &reason, detail);
                }
            }
        }

        // No candidate honestly passed every gate this cycle. Record
        // the funnel split by momentum class and rejection reason;
        // the fixture stays pending and retries next cycle. This is
        // explicitly NOT a passed positive control.
        {
            let mut st = self.shadow_fixture.write().unwrap();
            st.last_selection_funnel = funnel.clone();
        }
        let histogram_json: serde_json::Map<String, serde_json::Value> = histogram
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::json!(v)))
            .collect();
        let evidence = serde_json::json!({
            "fixture_id": fixture_id,
            "selection_attempts": attempts,
            "cycle_id": cycle_id,
            "positive_control_passed": false,
            "note": "no discovered candidate passed every gate; stopping at \
                     uncertainty/sizing means the positive control has NOT passed",
            "equity_usdt": equity.to_string(),
            "capital_tier": format!("{:?}", cap_prof.tier),
            "cap_notional_usdt": cap_prof.max_affordable_notional_usdt.to_string(),
            "operational_mode": format!("{mode:?}"),
            "histogram_by_class_stage_reason": histogram_json,
            "synthetic_enabled": synthetic_enabled,
            "simulated_equity_usdt": if synthetic_enabled {
                serde_json::json!(equity.to_string())
            } else { serde_json::Value::Null },
            "real_equity_usdt": real_equity.to_string(),
            "dry_sizing_recorded": dry_sizing_best.is_some(),
            "dry_sizing_best_attempt": dry_sizing_best,
            "funnel": serde_json::to_value(&funnel).unwrap_or(serde_json::Value::Null),
        });
        let anchor = candidate_syms
            .first()
            .cloned()
            .unwrap_or_else(|| Symbol::new("BTCUSDT"));
        if self.persist_shadow_fixture_funnel(
            "FIXTURE_SELECTION_BLOCKED", &anchor, evidence, true,
        ) {
            warn!(
                cycle_id, source = shadow_fixture::FIXTURE_SOURCE,
                fixture_id = %fixture_id, selection_attempts = attempts,
                histogram = ?histogram,
                "Shadow fixture selection blocked: no candidate passed every gate \
                 (positive control NOT passed yet)"
            );
        }
    }

    /// Close out the injected fixture after the tournament: derive
    /// the outcome from its pipeline trace, persist the full funnel
    /// exactly once, and mark the one-per-run fixture consumed.
    /// `positive_control_passed` is true only when the fixture
    /// reached the shadow gate (`terminal_stage == "shadow"`).
    fn complete_shadow_fixture(&self, evaluations: &[CandidatePipelineTrace]) {
        let (fixture_id, sym, funnel, dry_sizing, decision_features, attempts, synthetic) = {
            let st = self.shadow_fixture.read().unwrap();
            if st.status != shadow_fixture::FixtureStatus::Injected {
                return;
            }
            (
                st.fixture_id.clone(),
                st.symbol.clone(),
                st.funnel.clone(),
                st.dry_sizing.clone(),
                st.decision_features.clone(),
                st.selection_attempts,
                st.synthetic.clone(),
            )
        };
        let Some(sym) = sym else { return };
        let trace = evaluations
            .iter()
            .find(|e| e.symbol == sym && e.source == shadow_fixture::FIXTURE_SOURCE);
        let (outcome, passed, terminal_stage, reason) = match trace {
            Some(t) if t.terminal_stage == "shadow" => (
                "shadow_blocked".to_string(),
                true,
                t.terminal_stage.clone(),
                t.execution_outcome.clone().unwrap_or_default(),
            ),
            Some(t) => (
                "rejected_downstream".to_string(),
                false,
                t.terminal_stage.clone(),
                t.decision_reason_code
                    .clone()
                    .or_else(|| t.risk_rejection_reason.clone())
                    .or_else(|| t.execution_outcome.clone())
                    .unwrap_or_default(),
            ),
            None => (
                "not_evaluated".to_string(),
                false,
                "none".to_string(),
                "fixture candidate produced no pipeline trace".to_string(),
            ),
        };
        let mut funnel = funnel;
        funnel.push(shadow_fixture::FixtureFunnelStage {
            stage: terminal_stage.clone(),
            passed,
            detail: format!("outcome={outcome} reason={reason}"),
        });
        {
            let mut st = self.shadow_fixture.write().unwrap();
            st.status = shadow_fixture::FixtureStatus::Completed;
            st.outcome = Some(outcome.clone());
            st.funnel = funnel.clone();
        }
        let evidence = serde_json::json!({
            "fixture_id": fixture_id,
            "symbol": sym.as_str(),
            "outcome": outcome,
            "positive_control_passed": passed,
            "terminal_stage": terminal_stage,
            "reason": reason,
            "selection_attempts": attempts,
            "dry_sizing": dry_sizing,
            "decision_features": decision_features,
            "synthetic": synthetic.as_ref().map(|c| c.evidence())
                .unwrap_or(serde_json::Value::Null),
            "funnel": serde_json::to_value(&funnel).unwrap_or(serde_json::Value::Null),
        });
        self.persist_shadow_fixture_funnel("FIXTURE_FUNNEL", &sym, evidence, false);
        info!(
            symbol = %sym, source = shadow_fixture::FIXTURE_SOURCE,
            fixture_id = %fixture_id, outcome = %outcome,
            positive_control_passed = passed,
            "Shadow fixture completed (one per run consumed)"
        );
    }

    /// Evaluates top ranked opportunities for new autonomous entry (P3 priority).
    pub async fn run_entry_scan_cycle(&self) -> Result<(), DomainError> {
        let cycle_started = Utc::now();
        let cycle_timer = Instant::now();
        let cycle_id = self.cycle_counter.fetch_add(1, Ordering::Relaxed) + 1;

        let res_snap = self.resource_guardian.write().unwrap().sample();
        if matches!(
            ResourceGuardian::evaluate_priority(res_snap.pressure, PriorityLevel::P3),
            ThrottleDecision::Pause
        ) {
            warn!("Resource Guardian paused P3 entry scan due to high VPS pressure");
            let eq = self.portfolio.read().unwrap().equity_usdt;
            let cap = resolve_capital_profile(eq, &self.config.risk);
            let mode = self.risk.read().unwrap().mode();
            let funnel = self.latest_funnel.read().unwrap().clone();
            let wl_cnt = self.pullback_watchlist.read().unwrap().len();
            self.record_pipeline_cycle(PipelineCycleTrace {
                cycle_id,
                started_at: cycle_started,
                duration_ms: cycle_timer.elapsed().as_millis() as u64,
                paused_by_resource_guardian: true,
                operational_mode: mode,
                capital_tier: cap.tier,
                equity_usdt: eq,
                funnel,
                evaluations: Vec::new(),
                pullback_watchlist_count: wl_cnt,
                entries_executed: 0,
                shadow_signals: 0,
                tournament: None,
            });
            self.push_live_event(
                "cycle",
                "warn",
                None,
                format!("Cycle #{cycle_id} paused by Resource Guardian"),
                format!(
                    "Pressure={:?} (CPU {:.1}%, RAM {:.1}%)",
                    res_snap.pressure, res_snap.cpu_usage_pct, res_snap.ram_usage_pct
                ),
            );
            return Ok(());
        }

        // Binance API Rate-Limit Shield (Zero-Ban Protection):
        // Automatically pause P3/P4 entry scanning if Binance returned HTTP 429 Retry-After OR 1m weight >= 78%,
        // preserving full P0 Hard SL & P1 Exit priority while cooling down cleanly!
        let rl_cooldown_ms = self.exchange.rate_limit_cooldown_ms();
        let rl_util = self.api_weight_utilization();
        if rl_cooldown_ms.is_some() || rl_util >= 0.78 {
            let used_w = self.exchange.rate_limit_used_weight();
            let max_w = self.config.exchange.max_weight_per_minute;
            let detail = if let Some(ms) = rl_cooldown_ms {
                format!(
                    "Binance Retry-After cooldown active ({}s left; weight {used_w}/{max_w}); P0/P1 protection uninterrupted",
                    ms.div_ceil(1000)
                )
            } else {
                format!(
                    "API weight utilization {:.0}% ({used_w}/{max_w} >= 78%); throttling P3/P4 scan to prevent HTTP 429/418",
                    rl_util * 100.0
                )
            };
            warn!("{detail}");
            let eq = self.portfolio.read().unwrap().equity_usdt;
            let cap = resolve_capital_profile(eq, &self.config.risk);
            let mode = self.risk.read().unwrap().mode();
            let funnel = self.latest_funnel.read().unwrap().clone();
            let wl_cnt = self.pullback_watchlist.read().unwrap().len();
            self.record_pipeline_cycle(PipelineCycleTrace {
                cycle_id,
                started_at: cycle_started,
                duration_ms: cycle_timer.elapsed().as_millis() as u64,
                paused_by_resource_guardian: true,
                operational_mode: mode,
                capital_tier: cap.tier,
                equity_usdt: eq,
                funnel,
                evaluations: Vec::new(),
                pullback_watchlist_count: wl_cnt,
                entries_executed: 0,
                shadow_signals: 0,
                tournament: None,
            });
            self.push_live_event(
                "cycle",
                "warn",
                None,
                format!("Cycle #{cycle_id} throttled by Binance Rate-Limit Shield"),
                detail,
            );
            return Ok(());
        }

        self.last_scan_cycle_ms
            .store(Utc::now().timestamp_millis(), Ordering::Relaxed);
        let _guard = self.scan_lock.lock().await;
        // Without real specs, tick/lot/min-notional would be guesses.
        if self.config.engine.mode != domain::ExecutionMode::Paper
            && self.specs.read().unwrap().is_empty()
        {
            warn!("Entry scan held: contract specs not loaded yet");
            return Ok(());
        }
        // Refresh daily/weekly rollover, CLI kill-switch override, and operational mode EVEN WHEN FLAT!
        let (active_mode, _) = self.refresh_operational_mode(cycle_started);
        let (cap_floor_hit, cap_floor_note) = self.check_insufficient_capital_floor();
        if cap_floor_hit {
            let eq = self.portfolio.read().unwrap().equity_usdt;
            let cap = resolve_capital_profile(eq, &self.config.risk);
            let funnel = self.latest_funnel.read().unwrap().clone();
            let wl_cnt = self.pullback_watchlist.read().unwrap().len();
            self.record_pipeline_cycle(PipelineCycleTrace {
                cycle_id,
                started_at: cycle_started,
                duration_ms: cycle_timer.elapsed().as_millis() as u64,
                paused_by_resource_guardian: false,
                operational_mode: OperationalMode::Observation,
                capital_tier: cap.tier,
                equity_usdt: eq,
                funnel,
                evaluations: Vec::new(),
                pullback_watchlist_count: wl_cnt,
                entries_executed: 0,
                shadow_signals: 0,
                tournament: None,
            });
            if let Some(note) = cap_floor_note {
                if cycle_id <= 2 || cycle_id.is_multiple_of(30) {
                    warn!("{note}");
                }
            }
            return Ok(());
        }
        let _ = active_mode;
        // Periodically pick up newly DSR-validated Challengers persisted by offline `research-worker`
        if cycle_id == 1 || cycle_id.is_multiple_of(60) {
            self.sync_evolution_from_db();
        }
        let active_session = TradingSession::from_utc(cycle_started);
        let ranked = self.scan_opportunities().await?;
        let marks = self.collect_mark_prices();

        // Prune expired deferred pullback setups and assemble evaluation list:
        // active PullbackWatchlist symbols first, followed by top ranked opportunities.
        let now_scan = Utc::now();
        let wl_syms: Vec<Symbol> = {
            let mut wl = self.pullback_watchlist.write().unwrap();
            wl.prune_expired(now_scan);
            wl.list().into_iter().map(|s| s.symbol).collect()
        };
        let wl_set: std::collections::HashSet<Symbol> = wl_syms.iter().cloned().collect();
        // Proactively refresh any PullbackWatchlist symbol ONLY if it genuinely needs bootstrap/recovery
        // (watchlist symbols are pinned on live WS so warm setups execute 0 REST refreshes!).
        for wsym in &wl_syms {
            if self.symbol_needs_rest_refresh(wsym, now_scan) {
                let _ = self.refresh_symbol_data(wsym).await;
            }
        }
        let mut candidate_syms = wl_syms;
        {
            // Ignition quota in the evaluated mix: guarantee >=2
            // ignition-lane symbols inside the 8 evaluated slots when
            // available (anti-starvation), ranked order otherwise.
            // Lane from the momentum cache filled during deep scan.
            let ranked_syms: Vec<Symbol> = ranked
                .into_iter()
                .map(|opp| opp.symbol)
                .filter(|sym| !candidate_syms.contains(sym))
                .collect();
            let lanes: Vec<(String, momentum::discovery::Lane)> = {
                let cache = self.momentum_cache.read().unwrap();
                ranked_syms
                    .iter()
                    .map(|sym| {
                        let lane = match cache.get(sym) {
                            Some(snap)
                                if snap.class == momentum::MomentumClass::Early
                                    || snap.velocity_atr >= 1.0 =>
                            {
                                momentum::discovery::Lane::Ignition
                            }
                            Some(snap)
                                if snap.class == momentum::MomentumClass::Established =>
                            {
                                momentum::discovery::Lane::Established
                            }
                            _ => momentum::discovery::Lane::Liquidity,
                        };
                        (sym.as_str().to_string(), lane)
                    })
                    .collect()
            };
            let mix = evaluated_mix_order(&lanes, 8, 2);
            info!(
                cycle_id,
                evaluated_mix = ?mix,
                ignition_in_mix = lanes
                    .iter()
                    .filter(|(sym, lane)| {
                        *lane == momentum::discovery::Lane::Ignition && mix.contains(sym)
                    })
                    .count(),
                "Evaluated mix with ignition quota (min 2 of 8)"
            );
            for sym_s in &mix {
                let sym = Symbol::new(sym_s.clone());
                if !candidate_syms.contains(&sym) {
                    candidate_syms.push(sym);
                }
            }
            // Preserve the rest as fallback beyond the evaluated cap.
            for sym in ranked_syms {
                if !candidate_syms.contains(&sym) {
                    candidate_syms.push(sym);
                }
            }
        }

        // Trend breakouts are evaluated first: their entry window is 15 minutes.
        let swept = self.sweep_trend_universe(Utc::now()).await;
        let mut trend_found = self.collect_trend_signals(Utc::now(), swept > 0);
        if !trend_found.is_empty() {
            // A signal can come from a pair outside the deep scan: stream it,
            // load its book and 5m bars, then judge it again at the live price.
            for (sym, _) in &trend_found {
                self.ensure_ws_subscribed(sym);
            }
            let now_sig = Utc::now();
            futures_util::future::join_all(
                trend_found
                    .iter()
                    .filter(|(sym, _)| self.symbol_needs_rest_refresh(sym, now_sig))
                    .map(|(sym, _)| self.refresh_symbol_data(sym)),
            )
            .await;
            trend_found = self.collect_trend_signals(Utc::now(), false);
        }
        for (sym, _) in trend_found.iter().rev() {
            candidate_syms.retain(|s| s != sym);
            candidate_syms.insert(0, sym.clone());
        }
        let trend_signals: HashMap<Symbol, momentum::trend::TrendSignal> =
            trend_found.into_iter().collect();

        // Shadow fixture positive control: after discovery, before
        // the scan filter. Injects at most one deterministic fixture
        // candidate per run at the front of the candidate list; the
        // tournament loop below applies every gate unchanged and the
        // shadow gate blocks execution. No-op unless enabled (config
        // interlock restricts it to shadow_mode + momentum on).
        self.maybe_inject_shadow_fixture(
            &mut candidate_syms, &marks, active_session, cycle_id);

        // Phase 1 (Full-Cycle Tournament Selection — Deep Quant v3):
        // Evaluate ALL up-to-8 healthy candidates FIRST instead of blindly executing #1,
        // score every approved setup by Fat-Tail Net EV + Fused Score + Alpha + Session/Symbol Edge + Funding,
        // and execute the #1 sharpest Sniper setup of the entire cycle!
        struct TournamentContender {
            eval_idx: usize,
            sym: Symbol,
            analysis: SymbolFullAnalysis,
            sig: strategy::StrategySignal,
            plan: domain::TpPlan,
            thesis: domain::TradeThesis,
            spec: ContractSpec,
            sizing: capital_management::SizingPlan,
            kelly_ctx: KellyVolContext,
            fused_score: f64,
            net_ev_r: f64,
            session_weight: f64,
            symbol_weight: f64,
            tournament_score: f64,
            is_fixture: bool,
            synthetic: Option<shadow_fixture::SyntheticFixtureContext>,
        }

        let mut evaluated_count = 0usize;
        let mut evaluations: Vec<CandidatePipelineTrace> = Vec::new();
        let mut contenders: Vec<TournamentContender> = Vec::new();
        let mut entries_executed = 0usize;
        let mut shadow_signals = 0usize;

        for sym in candidate_syms {
            // Every trend signal is judged; the cap only bounds the legacy mix.
            if evaluated_count >= 8 && !trend_signals.contains_key(&sym) {
                break;
            }
            let from_wl = wl_set.contains(&sym);
            let is_fixture = self.shadow_fixture.read().unwrap().is_injected_symbol(&sym);
            // Synthetic fixture: declared simulated equity/spec for
            // sizing stages only; every other gate stays real.
            let fixture_synthetic = if is_fixture {
                self.shadow_fixture.read().unwrap().synthetic.clone()
            } else {
                None
            };
            let mut trace = CandidatePipelineTrace {
                symbol: sym.clone(),
                source: if is_fixture {
                    shadow_fixture::FIXTURE_SOURCE.into()
                } else {
                    "organic".into()
                },
                from_pullback_watchlist: from_wl,
                terminal_stage: "freshness".into(),
                passed_freshness: false,
                freshness_note: None,
                last_price: None,
                regime: None,
                hmm_probs: None,
                preferred_side: None,
                p_bullish: 0.0,
                p_sideways: 0.0,
                p_bearish: 0.0,
                confidence: 0.0,
                uncertainty: 0.0,
                matched_strategy: None,
                strategy_rationale: None,
                timing_verdict: None,
                timing_reason: None,
                decision_action: None,
                decision_reason_code: None,
                decision_explanation: None,
                fused_score: None,
                estimated_rr: None,
                risk_approved: None,
                risk_rejection_reason: None,
                sizing_notional_usdt: None,
                sizing_leverage: None,
                sizing_risk_pct: None,
                sizing_partial_mode: None,
                routing_mode: None,
                execution_outcome: None,
                net_ev_r: None,
                tournament_score: None,
                aggression_imbalance: None,
                oi_delta_pct: None,
                alpha_vs_btc_pct: None,
                setup_grade: None,
                confluence_score: None,
                consensus_count: None,
            };

            // Scan-stage eligibility re-check: pullback-watchlist
            // symbols enter candidate_syms without passing the deep
            // scan filters, and equity/tier may have changed since a
            // symbol was watchlisted. TradFi/not-signed and
            // sizing-impossible symbols never reach evaluation.
            {
                let eq_now = fixture_synthetic.as_ref()
                    .map(|c| c.simulated_equity_usdt)
                    .unwrap_or_else(|| self.portfolio.read().unwrap().equity_usdt);
                let cap_now = resolve_capital_profile(eq_now, &self.config.risk);
                let specs_guard = self.specs.read().unwrap();
                let eff_spec = specs_guard.get(&sym).map(|sp| {
                    if fixture_synthetic.is_some() {
                        shadow_fixture::synthetic_spec(sp)
                    } else {
                        sp.clone()
                    }
                });
                if let Some(code) = scan_candidate_block_reason(
                    eff_spec.as_ref(),
                    self.config.engine.mode != domain::ExecutionMode::Paper
                        && specs_guard.len() >= 100,
                    self.config.exchange.allow_tradfi_perpetuals,
                    cap_now.max_affordable_notional_usdt,
                ) {
                    trace.terminal_stage = "scan_filter".into();
                    trace.decision_reason_code = Some(code.into());
                    trace.decision_explanation = Some(format!(
                        "scan-stage filter excluded candidate before tournament: {code}"
                    ));
                    info!(symbol = %sym, reason = code, from_pullback_watchlist = from_wl, "Scan-stage filter excluded tournament candidate");
                    evaluations.push(trace);
                    continue;
                }
            }

            if self.ws_cmd_tx.read().unwrap().is_some() && !self.is_ws_connected() {
                warn!(symbol = %sym, "Candidate held: live feed is not delivering on every route");
                trace.freshness_note = Some("live feed not delivering on every route".into());
                evaluations.push(trace);
                continue;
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
                trace.freshness_note = Some(e.to_string());
                evaluations.push(trace);
                continue;
            }
            trace.passed_freshness = true;
            trace.terminal_stage = "analysis".into();

            let Ok(analysis) = self.analyze_symbol(&sym) else {
                evaluations.push(trace);
                continue;
            };
            evaluated_count += 1;
            trace.last_price = Some(analysis.features.last_price);
            trace.regime = Some(analysis.regime.regime);
            trace.hmm_probs = Some(analysis.regime.hmm_probs.clone());
            trace.preferred_side = analysis.prediction.preferred_side;
            trace.p_bullish = analysis.prediction.scenarios.bullish_continuation;
            trace.p_sideways = analysis.prediction.scenarios.sideways_consolidation;
            trace.p_bearish = analysis.prediction.scenarios.bearish_reversal;
            trace.confidence = analysis.prediction.directional_confidence_0_100;
            trace.uncertainty = analysis.prediction.uncertainty_score;
            trace.aggression_imbalance = Some(analysis.order_flow.aggression_imbalance);
            trace.oi_delta_pct = Some(analysis.derivatives.oi_delta_pct);
            trace.alpha_vs_btc_pct = Some(analysis.alpha_vs_btc.residual_alpha_5m_pct);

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
            //    (skipped for the fixture candidate: its declared signal
            //    must not consume organic pullback/momentum state)
            let legacy_on = self.config.engine.legacy_entries_enabled;
            let triggered_pullback = if is_fixture || !legacy_on { None } else {
                self.pullback_watchlist.write().unwrap().try_trigger_for_symbol(
                &sym,
                &m5_candles,
                &analysis.features,
                &analysis.structure,
                &analysis.order_flow,
                &analysis.regime,
                Utc::now(),
                )
            };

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
            // Trend breakout found by `collect_trend_signals`. Executes only
            // when momentum_entries_enabled; otherwise it is logged and the
            // legacy suite runs.
            let momentum_signal = if is_fixture { None } else {
                trend_signals.get(&sym).and_then(|t| {
                    let sig = momentum_wiring::trend_strategy_signal(&sym, t, analysis.regime.regime);
                    info!(symbol = %sym, side = %sig.side, enabled = self.config.engine.momentum_entries_enabled,
                        rationale = %sig.rationale, "Trend breakout signal");
                    if self.config.engine.momentum_entries_enabled {
                        return Some(sig);
                    }
                    if self.config.engine.shadow_mode {
                        self.persist_shadow_decision(
                            &sym, sig.side, &sig.strategy_id, sig.entry_price,
                            sig.suggested_hard_sl, Decimal::ZERO, None,
                            serde_json::json!({
                                "shadow_mode": true, "family": "momentum",
                                "bar_close_ms": t.bar_close_ms,
                            }),
                        );
                    }
                    None
                })
            };
            let signal = if is_fixture {
                // Declared fixture signal; every downstream gate
                // (timing/decision/sizing/EV/shadow) runs unchanged.
                self.shadow_fixture.read().unwrap().signal.clone()
            } else {
                momentum_signal.or(triggered_pullback).or_else(|| {
                if !legacy_on {
                    return None;
                }
                let learning_guard = self.learning.read().unwrap();
                let evo_guard = self.evolution.read().unwrap();
                let strat_guard = self.strategies.read().unwrap();
                evaluate_strategy_suite_adaptive(
                    &strat_guard,
                    &ctx,
                    |sid| {
                        learning_guard.is_strategy_suspended(sid)
                            || evo_guard.is_strategy_inactive(sid)
                    },
                    |sid, reg| learning_guard.performance_weight(sid, reg),
                )
                })
            };
            // Never fight a clear 1h trend, whichever strategy proposes it.
            let signal = match (signal, momentum::trend::trend_direction(&self.h1_candles(&sym))) {
                (Some(sig), Some(dir)) if !is_fixture && sig.side != dir => {
                    info!(symbol = %sym, strategy = %sig.strategy_id, side = %sig.side, trend = %dir,
                        no_trade_reason = "COUNTER_TREND", "Signal against a clear 1h trend dropped");
                    None
                }
                (sig, _) => sig,
            };
            if let Some(ref sig) = signal {
                trace.matched_strategy = Some(sig.strategy_id.clone());
                trace.strategy_rationale = Some(sig.rationale.clone());
                trace.setup_grade = Some(sig.setup_grade);
                trace.confluence_score = Some(sig.confluence_score_0_100);
                trace.consensus_count = Some(sig.consensus_count);
                trace.terminal_stage = "timing".into();
            } else {
                trace.terminal_stage = "strategy".into();
            }

            let timing = signal.as_ref().map(|sig| {
                if strategy::is_trend_breakout_strategy(&sig.strategy_id) {
                    let adverse_shock = match sig.side {
                        domain::Side::Long => analysis.regime.flash_crash_detected,
                        domain::Side::Short => analysis.regime.extreme_pump_detected,
                    };
                    return momentum_wiring::trend_entry_timing(sig, adverse_shock, Utc::now());
                }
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
            if let Some(ref t) = timing {
                trace.timing_verdict = Some(format!("{:?}", t.verdict));
                trace.timing_reason = Some(t.reason.clone());
            }

            // Persist valid WaitForPullback setups into Stateful PullbackWatchlist instead of discarding!
            if let (Some(sig), Some(t)) = (signal.as_ref(), timing.as_ref()) {
                if t.verdict == EntryTimingVerdict::WaitForPullback && !is_fixture {
                    self.pullback_watchlist
                        .write()
                        .unwrap()
                        .enqueue_from_wait(sig, t, Utc::now());
                    self.ensure_ws_subscribed(&sym);
                }
            }

            // Per-Symbol Post-SL / Post-Exit Cooldown Check (prevents Nano chop/whipsaw bleed!)
            if let Some((rem_secs, cd_reason)) = self.symbol_cooldown_remaining(&sym, Utc::now()) {
                trace.terminal_stage = "decision".into();
                trace.decision_action = Some("Wait".into());
                trace.decision_reason_code = Some("SYMBOL_IN_COOLDOWN".into());
                trace.decision_explanation = Some(format!(
                    "{cd_reason} — {}s remaining before {sym} may re-enter",
                    rem_secs
                ));
                evaluations.push(trace);
                continue;
            }

            let spec = {
                let real = self
                    .specs
                    .read()
                    .unwrap()
                    .get(&sym)
                    .cloned()
                    .unwrap_or_else(|| ContractSpec::default_usdt_perp(sym.as_str()));
                if fixture_synthetic.is_some() {
                    shadow_fixture::synthetic_spec(&real)
                } else {
                    real
                }
            };

            // Pre-trade TP adaptation (consistent with actual Nano/Micro/Standard notional!)
            // Synthetic fixture: simulated equity (declared, tagged).
            let live_eq_now = fixture_synthetic.as_ref()
                .map(|c| c.simulated_equity_usdt)
                .unwrap_or_else(|| self.portfolio.read().unwrap().equity_usdt);
            let cap_prof = resolve_capital_profile(live_eq_now, &self.config.risk);
            let tp_plan = signal
                .as_ref()
                .map(|sig| self.tp_plan_for_signal(sig, &analysis, &spec, live_eq_now, &cap_prof));
            let est_rr = tp_plan
                .as_ref()
                .map(|p| p.expected_rr)
                .unwrap_or(Decimal::ZERO);
            if tp_plan.is_some() {
                trace.estimated_rr = Some(est_rr);
            }

            let sl_dist_bps = signal.as_ref().and_then(|sig| {
                if sig.entry_price > Decimal::ZERO {
                    (((sig.entry_price - sig.suggested_hard_sl).abs() / sig.entry_price)
                        * Decimal::new(10_000, 0))
                    .to_f64()
                } else {
                    None
                }
            });
            let secs_to_next_funding = self
                .market_data
                .read()
                .unwrap()
                .get(&sym)
                .and_then(|s| s.derivatives.latest())
                .map(|d| (d.next_funding_time - Utc::now()).num_seconds());

            // v12 setup cooldown gate: deterministic aborts (stale, min-notional,
            // internal sizing rejection) are not re-evaluated until backoff expires.
            if let Some(sig_ref) = signal.as_ref() {
                let fp = SetupFingerprint::from_setup(
                    &sym,
                    sig_ref.side,
                    &sig_ref.strategy_id,
                    analysis.regime.regime,
                    sig_ref.entry_price,
                    sig_ref.suggested_hard_sl,
                );
                if let Some((rem_secs, cd_reason)) =
                    self.setup_guard.write().unwrap().check_cooldown(&fp, Utc::now())
                {
                    trace.terminal_stage = "setup_cooldown".into();
                    trace.decision_reason_code = Some("SETUP_COOLDOWN".into());
                    trace.decision_explanation =
                        Some(format!("cooldown ({rem_secs}s left): {cd_reason}"));
                    evaluations.push(trace);
                    continue;
                }
            }

            let taker_bps = self.config.exchange.taker_fee_bps.to_f64().unwrap_or(5.0);
            // Entry leg at the fee its routing will really pay.
            let maker_bps = if signal.as_ref().is_some_and(|sig| {
                !decide_entry_order_routing(
                    &sig.strategy_id,
                    analysis.liquidity.spread_bps,
                    analysis.features.atr_pct,
                    analysis.regime.shock_detected,
                )
                .prefer_maker_limit
            }) {
                taker_bps
            } else {
                self.config.exchange.maker_fee_bps.to_f64().unwrap_or(2.0)
            };
            let mode = self.risk.read().unwrap().mode();
            let (mut dec, session_weight, symbol_weight) = {
                let learning = self.learning.read().unwrap();
                let d = evaluate_entry_decision_full(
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
                    maker_bps,
                    taker_bps,
                    sl_dist_bps,
                    secs_to_next_funding,
                );
                (d, learning.session_weight(active_session), learning.symbol_weight(&sym))
            };

            if is_fixture {
                if let Some(obj) = dec.attribution.as_object_mut() {
                    obj.insert("source".into(),
                        serde_json::json!(shadow_fixture::FIXTURE_SOURCE));
                    obj.insert("fixture_id".into(), serde_json::json!(
                        self.shadow_fixture.read().unwrap().fixture_id.clone()));
                    if let Some(ctx) = &fixture_synthetic {
                        obj.insert("synthetic".into(), ctx.evidence());
                        obj.insert("tag".into(),
                            serde_json::json!(shadow_fixture::SYNTHETIC_TAG));
                    }
                }
            }
            trace.decision_action = Some(format!("{:?}", dec.action));
            trace.decision_reason_code = Some(dec.reason_code.clone());
            trace.decision_explanation = Some(dec.explanation.clone());
            trace.fused_score = Some(dec.fused_score_0_100);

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
                trace.terminal_stage = if signal.is_none() {
                    "strategy".into()
                } else if timing
                    .as_ref()
                    .map(|t| t.verdict != EntryTimingVerdict::ExecuteNow)
                    .unwrap_or(false)
                {
                    "timing".into()
                } else {
                    "decision".into()
                };
                evaluations.push(trace);
                continue;
            }

            let Some(sig) = signal else {
                evaluations.push(trace);
                continue;
            };
            let Some(plan) = tp_plan else {
                evaluations.push(trace);
                continue;
            };
            let Some(thesis) = dec.thesis else {
                evaluations.push(trace);
                continue;
            };

            // Momentum stage for this candidate (tournament multiplier +
            // exhausted no-chase). Range/reversal setups may trade
            // counter to an exhausted move; trend setups may not chase it.
            let momentum_snap = self.momentum_snapshot(&sym);
            if let Some(snap) = momentum_snap {
                let aligned = snap.side == Some(sig.side);
                info!(
                    symbol = %sym, strategy = %sig.strategy_id,
                    momentum_stage = snap.class.as_str(), aligned,
                    no_trade_reason = if snap.class == momentum::MomentumClass::Exhausted && aligned {
                        momentum::NoTradeReason::ExhaustedNoChase.as_str()
                    } else {
                        "none"
                    },
                    "Momentum classification (tournament candidate)"
                );
                if snap.class == momentum::MomentumClass::Exhausted
                    && aligned
                    && !is_range_or_reversal_strategy(&sig.strategy_id)
                    && !strategy::is_trend_breakout_strategy(&sig.strategy_id)
                {
                    trace.terminal_stage = "momentum".into();
                    trace.decision_reason_code =
                        Some(ObsNoTradeReason::MomentumExhausted.code().into());
                    trace.decision_explanation = Some(format!(
                        "exhausted momentum aligned with {:?}; chase entry blocked ({})",
                        sig.side,
                        momentum::NoTradeReason::ExhaustedNoChase.as_str()
                    ));
                    evaluations.push(trace);
                    continue;
                }
            }

            // Kelly/vol context first so feasibility uses the exact
            // grade/volatility inputs sizing will use.
            let (win_prob, kelly_ctx) =
                self.kelly_ctx_for(&sig, &analysis, &plan, &cap_prof);
            // Sizing-feasibility pre-check per (symbol, side, setup)
            // before tournament, with cached rejections.
            {
                let friction_bps = maker_bps
                    + taker_bps
                    + analysis.liquidity.spread_bps
                    + analysis.liquidity.effective_slippage_bps();
                if let Err(code) = self.sizing_feasibility_gate(
                    &sym,
                    sig.side,
                    &sig.strategy_id,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    &spec,
                    live_eq_now,
                    &cap_prof,
                    friction_bps,
                    analysis.features.atr_pct,
                    sig.setup_grade.risk_scale(),
                    Some(kelly_ctx),
                ) {
                    trace.terminal_stage = "sizing_feasibility".into();
                    trace.decision_reason_code =
                        Some(ObsNoTradeReason::MinNotionalExceedsRisk.code().into());
                    trace.decision_explanation =
                        Some(format!("sizing feasibility rejected setup: {code}"));
                    info!(
                        symbol = %sym, strategy = %sig.strategy_id, reason = %code,
                        no_trade_reason = ObsNoTradeReason::MinNotionalExceedsRisk.code(),
                        "Sizing feasibility pre-check rejected tournament candidate"
                    );
                    self.persist_shadow_sizing_rejection(
                        &sym, sig.side, &sig.strategy_id, sig.entry_price, &code,
                        serde_json::json!({"stage": "sizing_feasibility", "min_notional": spec.min_notional.to_string(), "tier_cap_notional": cap_prof.max_affordable_notional_usdt.to_string(), "source": if is_fixture { shadow_fixture::FIXTURE_SOURCE } else { "organic" }, "synthetic": fixture_synthetic.as_ref().map(|c| c.evidence()).unwrap_or(serde_json::Value::Null)}),
                    );
                    evaluations.push(trace);
                    continue;
                }
            }

            let approval = {
                let risk = self.risk.read().unwrap();
                let book = match &fixture_synthetic {
                    Some(ctx) => self.synthetic_fixture_book(ctx.simulated_equity_usdt),
                    None => self.portfolio.read().unwrap().clone(),
                };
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

            trace.risk_approved = Some(approval.approved);
            if !approval.approved {
                // v12: sizing/min-notional rejections engage setup_guard backoff
                // instead of re-evaluating the identical setup every cycle.
                let rej_probe = approval.rejection_reason.clone().unwrap_or_default();
                if rej_probe.contains("min_notional")
                    || rej_probe.contains("contract spec")
                    || rej_probe.to_lowercase().contains("sizing")
                    || rej_probe.to_lowercase().contains("quantity")
                {
                    let fp = SetupFingerprint::from_setup(
                        &sym,
                        sig.side,
                        &sig.strategy_id,
                        analysis.regime.regime,
                        sig.entry_price,
                        sig.suggested_hard_sl,
                    );
                    self.setup_guard.write().unwrap().record_abort(
                        &fp,
                        "internal_sizing_reject",
                        &rej_probe,
                        false,
                        Utc::now(),
                    );
                    self.persist_shadow_sizing_rejection(
                        &sym, sig.side, &sig.strategy_id, sig.entry_price,
                        "internal_sizing_reject",
                        serde_json::json!({"stage": "risk_gateway", "rejection": rej_probe, "source": if is_fixture { shadow_fixture::FIXTURE_SOURCE } else { "organic" }}),
                    );
                }
                let rej = approval.rejection_reason.unwrap_or_default();
                trace.terminal_stage = "risk".into();
                trace.risk_rejection_reason = Some(rej.clone());
                if sig.confidence_0_100 >= 55.0 && !is_fixture {
                    let hyp_r = plan.expected_rr.to_f64().unwrap_or(1.5) * 0.35;
                    self.learning
                        .write()
                        .unwrap()
                        .record_missed_opportunity(sym.clone(), rej.clone(), hyp_r);
                }
                if let Err(e) = self.store.insert_decision_log(&DecisionLogRecord {
                    decision_id: Uuid::new_v4(),
                    symbol: sym.clone(),
                    action: "Wait".into(),
                    reason_code: "RISK_GATEWAY_REJECTED".into(),
                    explanation: rej,
                    evidence_json: serde_json::json!({ "mode": approval.mode, "source": if is_fixture { shadow_fixture::FIXTURE_SOURCE } else { "organic" } }),
                    created_at: Utc::now(),
                }) {
                    error!(symbol = %sym, error = %e, "Failed persisting risk rejection decision log");
                }
                evaluations.push(trace);
                continue;
            }

            let Some(sizing) = approval.sizing else {
                // v12: approved-but-unsized is a sizing rejection; cool the setup down.
                let fp = SetupFingerprint::from_setup(
                    &sym,
                    sig.side,
                    &sig.strategy_id,
                    analysis.regime.regime,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                );
                self.setup_guard.write().unwrap().record_abort(
                    &fp,
                    "SIZING_REJECTED",
                    "approval without sizing plan",
                    false,
                    Utc::now(),
                );
                self.persist_shadow_sizing_rejection(
                    &sym, sig.side, &sig.strategy_id, sig.entry_price,
                    "approval_without_sizing_plan",
                    serde_json::json!({"stage": "risk_gateway", "source": if is_fixture { shadow_fixture::FIXTURE_SOURCE } else { "organic" }}),
                );
                trace.terminal_stage = "risk".into();
                trace.risk_rejection_reason = Some("SIZING_REJECTED".into());
                evaluations.push(trace);
                continue;
            };
            trace.sizing_notional_usdt = Some(sizing.notional_usdt);
            trace.sizing_leverage = Some(sizing.leverage);
            trace.sizing_risk_pct = Some(sizing.risk_pct_of_equity);
            trace.sizing_partial_mode = Some(format!("{:?}", sizing.partial_exit_mode));

            // Compute True Fat-Tail Net Expected Value (EV_R) + composite Tournament Score
            let rt_cost_bps = maker_bps
                + taker_bps
                + analysis.liquidity.spread_bps
                + analysis.liquidity.effective_slippage_bps();
            let is_trend = strategy::is_trend_breakout_strategy(&sig.strategy_id);
            let net_ev_r = if is_trend {
                momentum_wiring::trend_net_ev_r(rt_cost_bps, sl_dist_bps.unwrap_or(0.0))
            } else {
                compute_plan_net_ev_r(
                    &plan,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    win_prob,
                    rt_cost_bps,
                )
            };
            // Negative-EV hard gate (decision::ranking): a candidate with
            // non-positive net EV after SL-normalized costs never enters
            // the tournament, however high its fused score. The plan EV
            // (fat-tail legs) must also be positive.
            let ranking_inputs = RankingInputs {
                side: sig.side,
                p_win: win_prob,
                rr: plan.expected_rr.to_f64().unwrap_or(0.0),
                sl_dist_bps: sl_dist_bps.unwrap_or(0.0),
                maker_fee_bps: maker_bps,
                taker_fee_bps: taker_bps,
                spread_bps: analysis.liquidity.spread_bps,
                slippage_bps: analysis.liquidity.effective_slippage_bps(),
                funding_rate_bps: analysis.derivatives.funding_rate_bps,
                funding_intervals: 1.0,
                stage: momentum_snap
                    .map(|snap| ranking_stage(snap.class))
                    .unwrap_or(RankingStage::Unknown),
                extension_atr: momentum_snap.map(|snap| snap.extension_atr).unwrap_or(0.0),
                liquidity_quality: (1.0
                    - (analysis.liquidity.spread_bps / 50.0).clamp(0.0, 1.0))
                .clamp(0.0, 1.0),
                correlation_penalty: 0.0,
                uncertainty: analysis.prediction.uncertainty_score,
                data_stale: false,
                session_weight,
                symbol_weight,
            };
            let (ev_verdict, ev_breakdown) = ev_gate(&ranking_inputs, 0.0);
            let ranking_net_ev = ev_breakdown.map(|b| b.net_ev_r);
            if (!is_trend && !ev_verdict.allows_execution()) || net_ev_r <= 0.0 {
                let reason_code = if ev_verdict.allows_execution() {
                    ObsNoTradeReason::NegativeEv.code()
                } else {
                    ev_verdict.reason_code()
                };
                info!(
                    symbol = %sym, strategy = %sig.strategy_id,
                    plan_net_ev_r = net_ev_r, ranking_net_ev_r = ?ranking_net_ev,
                    verdict = ?ev_verdict,
                    no_trade_reason = ObsNoTradeReason::NegativeEv.code(),
                    "Negative-EV gate rejected tournament candidate"
                );
                trace.terminal_stage = "ev_gate".into();
                trace.decision_reason_code = Some(reason_code.into());
                trace.decision_explanation = Some(format!(
                    "net EV gate: plan {net_ev_r:.3}R, ranking {:?}R, verdict {ev_verdict:?}",
                    ranking_net_ev
                ));
                trace.net_ev_r = Some(net_ev_r);
                evaluations.push(trace);
                continue;
            }
            let signed_alpha = match sig.side {
                domain::Side::Long => analysis.alpha_vs_btc.residual_alpha_5m_pct,
                domain::Side::Short => -analysis.alpha_vs_btc.residual_alpha_5m_pct,
            };
            let alpha_mult = (1.0 + (signed_alpha.clamp(-2.5, 2.5) * 0.05)).clamp(0.88, 1.14);
            let fav_funding = match sig.side {
                domain::Side::Long => (-analysis.derivatives.funding_rate_bps).max(0.0),
                domain::Side::Short => analysis.derivatives.funding_rate_bps.max(0.0),
            };
            let funding_mult = (1.0 + fav_funding.min(10.0) * 0.012).clamp(1.0, 1.12);
            let raw_t_score = (net_ev_r.max(0.0) * 42.0 + dec.fused_score_0_100 * 0.45).max(1.0);
            let grade_mult = sig.setup_grade.tournament_multiplier();
            let consensus_mult =
                1.0 + (sig.consensus_count.saturating_sub(1).min(2) as f64) * 0.04;
            let stage_mult = momentum_snap
                .map(|snap| {
                    stage_tournament_multiplier(snap.class, snap.side == Some(sig.side))
                })
                .unwrap_or(1.0);
            let tournament_score = raw_t_score
                * session_weight
                * symbol_weight
                * alpha_mult
                * funding_mult
                * grade_mult
                * consensus_mult
                * stage_mult;

            trace.net_ev_r = Some(net_ev_r);
            trace.tournament_score = Some(tournament_score);
            trace.terminal_stage = "tournament".into();
            let eval_idx = evaluations.len();
            evaluations.push(trace);

            contenders.push(TournamentContender {
                eval_idx,
                sym,
                analysis,
                sig,
                plan,
                thesis,
                spec,
                sizing,
                kelly_ctx,
                fused_score: dec.fused_score_0_100,
                net_ev_r,
                session_weight,
                symbol_weight,
                tournament_score,
                is_fixture,
                synthetic: fixture_synthetic.clone(),
            });
        }

        // Phase 2: Rank ALL approved setups in this cycle descending by Tournament Score (sharpest EV sniper #1!)
        // Trend breakouts outrank legacy setups and compete on signal strength
        // alone (ranker score, or 24h move in ATR under the fixed rule, as
        // backtested), never on symbol or session.
        contenders.sort_by(|a, b| {
            let strength = |c: &TournamentContender| {
                trend_signals
                    .get(&c.sym)
                    .filter(|_| strategy::is_trend_breakout_strategy(&c.sig.strategy_id))
                    .map_or(f64::NEG_INFINITY, |t| t.rank)
            };
            strength(b)
                .total_cmp(&strength(a))
                .then(b.tournament_score.total_cmp(&a.tournament_score))
        });

        let mut tournament_rows: Vec<TournamentContenderSummary> = contenders
            .iter()
            .enumerate()
            .map(|(i, c)| TournamentContenderSummary {
                rank: i + 1,
                symbol: c.sym.clone(),
                side: c.sig.side,
                strategy_id: c.sig.strategy_id.clone(),
                setup_grade: c.sig.setup_grade,
                confluence_score: c.sig.confluence_score_0_100,
                consensus_count: c.sig.consensus_count,
                net_ev_r: c.net_ev_r,
                fused_score: c.fused_score,
                estimated_rr: c.plan.expected_rr,
                alpha_vs_btc_pct: c.analysis.alpha_vs_btc.residual_alpha_5m_pct,
                aggression_imbalance: c.analysis.order_flow.aggression_imbalance,
                oi_delta_pct: c.analysis.derivatives.oi_delta_pct,
                funding_rate_bps: c.analysis.derivatives.funding_rate_bps,
                session_weight: c.session_weight,
                symbol_weight: c.symbol_weight,
                tournament_score: c.tournament_score,
                selected: false,
                outcome: "queued".into(),
            })
            .collect();

        // Phase 3: Execute contenders strictly in Tournament Rank order!
        let mut reconcile_after_failure = false;
        for (rank_idx, contender) in contenders.into_iter().enumerate() {
            let TournamentContender {
                eval_idx,
                sym,
                analysis,
                sig,
                mut plan,
                thesis,
                spec,
                mut sizing,
                kelly_ctx,
                fused_score,
                net_ev_r,
                tournament_score,
                is_fixture,
                synthetic: contender_synthetic,
                ..
            } = contender;

            // For rank >= 2, re-check RiskGateway against updated PortfolioBook (respects max 1 slot on Nano/Micro
            // and correlation/exposure limits on multi-slot tiers!).
            if rank_idx > 0 {
                let recheck = {
                    let risk = self.risk.read().unwrap();
                    let book = match &contender_synthetic {
                        Some(ctx) => self.synthetic_fixture_book(ctx.simulated_equity_usdt),
                        None => self.portfolio.read().unwrap().clone(),
                    };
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
                if !recheck.approved {
                    let rej = recheck
                        .rejection_reason
                        .unwrap_or_else(|| "Outranked by #1 Tournament winner".into());
                    evaluations[eval_idx].terminal_stage = "outranked".into();
                    evaluations[eval_idx].execution_outcome = Some(format!("outranked: {rej}"));
                    tournament_rows[rank_idx].outcome = "outranked".into();
                    continue;
                }
                if let Some(new_sz) = recheck.sizing {
                    sizing = new_sz;
                }
            }

            // Fail-closed: a fixture contender (real or SYNTHETIC)
            // can NEVER execute. Config validation already requires
            // shadow mode, but if shadow is somehow off at runtime
            // the fixture stops here instead of reaching any order
            // path (virtual or live).
            if is_fixture && !self.config.engine.shadow_mode {
                error!(symbol = %sym, "Fixture contender blocked: shadow_mode off (fail-closed, no order sent)");
                evaluations[eval_idx].terminal_stage = "fixture_live_blocked".into();
                evaluations[eval_idx].execution_outcome =
                    Some("fixture_live_blocked: shadow_mode off".into());
                tournament_rows[rank_idx].outcome = "fixture_live_blocked".into();
                continue;
            }

            // TRUE SHADOW MODE (config [engine] shadow_mode): block ALL
            // entry execution — legacy, pullback, momentum — at this
            // single choke point, before both virtual and live paths.
            // Scanning/classification/ranking/sizing already ran; the
            // would-be entry is persisted for soak analysis. Existing
            // positions and their protection are untouched.
            if let Some(reason) =
                shadow_entry_block_reason(self.config.engine.shadow_mode)
            {
                let note = format!(
                    "SHADOW MODE entry blocked [Rank #{}]: {} {} {} entry={} sl={} tp1={} qty={} notional={} lev={}x (no order sent)",
                    rank_idx + 1, sym, sig.side, sig.strategy_id,
                    sig.entry_price, sig.suggested_hard_sl, plan.tp1_price,
                    sizing.quantity, sizing.notional_usdt, sizing.leverage
                );
                info!(symbol = %sym, side = %sig.side, shadow_mode = true, "{note}");
                self.persist_shadow_decision(
                    &sym,
                    sig.side,
                    &sig.strategy_id,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    plan.tp1_price,
                    Some(&sizing),
                    serde_json::json!({
                        "shadow_mode": true,
                        "source": if is_fixture { shadow_fixture::FIXTURE_SOURCE } else { "organic" },
                        "fixture_id": if is_fixture {
                            serde_json::json!(self.shadow_fixture.read().unwrap().fixture_id.clone())
                        } else {
                            serde_json::Value::Null
                        },
                        "positive_control": is_fixture,
                        "synthetic": contender_synthetic.as_ref()
                            .map(|c| c.evidence()).unwrap_or(serde_json::Value::Null),
                        "tag": if contender_synthetic.is_some() {
                            serde_json::json!(shadow_fixture::SYNTHETIC_TAG)
                        } else { serde_json::Value::Null },
                        "dry_sizing": if is_fixture {
                            self.shadow_fixture.read().unwrap().dry_sizing.clone()
                                .unwrap_or(serde_json::Value::Null)
                        } else {
                            serde_json::Value::Null
                        },
                        "decision_features": if is_fixture {
                            self.shadow_fixture.read().unwrap().decision_features.clone()
                                .unwrap_or(serde_json::Value::Null)
                        } else {
                            serde_json::Value::Null
                        },
                        "family": if is_fixture { "fixture" } else if sig.strategy_id.starts_with("momentum_") { "momentum" } else { "legacy" },
                        "tournament_rank": rank_idx + 1,
                        "fused_score": fused_score,
                        "net_ev_r": net_ev_r,
                        "tournament_score": tournament_score,
                        "expected_rr": plan.expected_rr.to_string(),
                        "regime": format!("{:?}", analysis.regime.regime),
                    }),
                );
                // Fixture ShadowEnter is a positive control, never an
                // organic shadow signal statistic.
                if !is_fixture {
                    shadow_signals += 1;
                }
                evaluations[eval_idx].terminal_stage = "shadow".into();
                evaluations[eval_idx].execution_outcome =
                    Some(format!("shadow_mode_blocked: {reason}"));
                tournament_rows[rank_idx].selected = true;
                tournament_rows[rank_idx].outcome = "shadow_blocked".into();
                continue;
            }

            // From here the signal is used up: one attempt per breakout bar.
            if let Some(t) = trend_signals.get(&sym) {
                if strategy::is_trend_breakout_strategy(&sig.strategy_id) {
                    self.trend_taken.write().unwrap().insert(sym.clone(), t.bar_close_ms);
                }
            }

            // Shadow Virtual Portfolio: simulate realistic live-data entry & open a virtual Position
            if self.config.engine.mode == domain::ExecutionMode::Shadow {
                // Shadow parity: run the same setup_guard cooldown check
                // the live path runs immediately before entry, so shadow
                // results stay comparable to live.
                let shadow_fp = SetupFingerprint::from_setup(
                    &sym,
                    sig.side,
                    &sig.strategy_id,
                    analysis.regime.regime,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                );
                if let Some((rem_secs, cd_reason)) = self
                    .setup_guard
                    .write()
                    .unwrap()
                    .check_cooldown(&shadow_fp, Utc::now())
                {
                    evaluations[eval_idx].terminal_stage = "setup_cooldown".into();
                    evaluations[eval_idx].execution_outcome = Some(format!(
                        "shadow setup_cooldown ({rem_secs}s left): {cd_reason} [shadow_parity=setup_guard_checked]"
                    ));
                    tournament_rows[rank_idx].outcome = "setup_cooldown".into();
                    continue;
                }
                let routing = decide_entry_order_routing(
                    &sig.strategy_id,
                    analysis.liquidity.spread_bps,
                    analysis.features.atr_pct,
                    analysis.regime.shock_detected,
                );
                let fee_bps = if routing.prefer_maker_limit {
                    self.config.exchange.maker_fee_bps
                } else {
                    self.config.exchange.taker_fee_bps
                };
                let fill_px = if routing.prefer_maker_limit {
                    spec.round_price(sig.entry_price)
                } else {
                    self.virtual_taker_price(
                        sig.entry_price,
                        sig.side == domain::Side::Long,
                        Some(&analysis.liquidity),
                        &spec,
                    )
                };
                let rounded_hard_sl = spec.round_price(sig.suggested_hard_sl);
                let sim_entry_fee = ((sizing.quantity * fill_px) * fee_bps / Decimal::new(10_000, 0))
                    .round_dp(6);
                adapt_tp_plan_for_notional(
                    &mut plan,
                    fill_px,
                    rounded_hard_sl,
                    sizing.quantity * fill_px,
                    spec.min_notional,
                );
                let mut pos = PositionLifecycleFsm::open_position(
                    sym.clone(),
                    sig.side,
                    sig.strategy_id.clone(),
                    fill_px,
                    sizing.quantity,
                    sizing.leverage,
                    rounded_hard_sl,
                    plan.clone(),
                    thesis,
                    sim_entry_fee,
                );
                pos.tp1_exchange_status = Some("internal_only".into());
                pos.reentry_seq_6h = self.reentry_shadow.write().unwrap().record_entry(&sym, Utc::now());
                let _ = PositionLifecycleFsm::transition(&mut pos, domain::LifecycleStage::PreTp);
                if let Err(e) = self.store.upsert_position(&pos) {
                    error!(symbol = %sym, error = %e, "Failed persisting opened shadow position to SQLite");
                }
                self.portfolio.write().unwrap().register_open_position(pos.clone());
                self.ensure_ws_subscribed(&sym);
                self.persist_risk_state();

                let note = format!(
                    "SHADOW VIRTUAL OPEN [Rank #{}]: {} {} qty={} lev={}x entry={} sl={} tp1={} (tier={:?}, partial={:?}, RR={})",
                    rank_idx + 1,
                    sym,
                    sig.side,
                    sizing.quantity,
                    sizing.leverage,
                    fill_px,
                    rounded_hard_sl,
                    plan.tp1_price,
                    sizing.capital_tier,
                    sizing.partial_exit_mode,
                    plan.expected_rr
                );
                info!(symbol = %sym, side = %sig.side, "{note}");
                let _ = self.store.insert_decision_log(&DecisionLogRecord {
                    decision_id: Uuid::new_v4(),
                    symbol: sym.clone(),
                    action: "ShadowEnter".into(),
                    reason_code: "SHADOW_VIRTUAL_OPENED".into(),
                    explanation: note.clone(),
                    evidence_json: serde_json::json!({
                        "shadow_virtual": true,
                        "shadow_parity": "setup_guard_checked",
                        "comparable_to_live": true,
                        "tournament_rank": rank_idx + 1,
                        "position_id": pos.position_id,
                        "side": sig.side,
                        "strategy_id": sig.strategy_id,
                        "entry": fill_px,
                        "sl": rounded_hard_sl,
                        "tp1": plan.tp1_price,
                        "qty": sizing.quantity,
                        "notional": sizing.notional_usdt,
                        "leverage": sizing.leverage,
                        "tier": sizing.capital_tier,
                        "partial_mode": sizing.partial_exit_mode
                    }),
                    created_at: Utc::now(),
                });
                self.notifications.emit("SHADOW_SETUP", sym.clone(), Some(pos.position_id), note.clone());
                self.push_live_event(
                    "decision",
                    "info",
                    Some(sym.clone()),
                    format!("Shadow virtual #{} {} {}x ({})", rank_idx + 1, sig.side, sizing.leverage, sig.strategy_id),
                    note,
                );
                self.bus.publish(EngineEvent::PositionOpened(pos));
                shadow_signals += 1;
                evaluations[eval_idx].terminal_stage = "shadow".into();
                evaluations[eval_idx].routing_mode = Some(routing.reason.to_string());
                evaluations[eval_idx].execution_outcome = Some("shadow_virtual_opened".into());
                tournament_rows[rank_idx].selected = true;
                tournament_rows[rank_idx].outcome = "shadow_opened".into();
                continue;
            }

            // Smart Maker Post-Only (GTX) vs Taker Market routing (Best Bid for Long / Best Ask for Short!)
            let routing = decide_entry_order_routing(
                &sig.strategy_id,
                analysis.liquidity.spread_bps,
                analysis.features.atr_pct,
                analysis.regime.shock_detected,
            );
            let micro_note = if analysis.order_flow.microprice > 0.0 {
                format!("{} (microprice={:.6})", routing.reason, analysis.order_flow.microprice)
            } else {
                routing.reason.to_string()
            };
            evaluations[eval_idx].routing_mode = Some(micro_note);
            let (best_bid, best_ask) = self
                .market_data
                .read()
                .unwrap()
                .get(&sym)
                .and_then(|s| s.order_book.as_ref())
                .map(|b| {
                    let snap = b.to_snapshot(1);
                    (
                        snap.bids.first().map(|l| l.price),
                        snap.asks.first().map(|l| l.price),
                    )
                })
                .unwrap_or((None, None));
            let setup_fp = SetupFingerprint::from_setup(
                &sym,
                sig.side,
                &sig.strategy_id,
                analysis.regime.regime,
                sig.entry_price,
                sig.suggested_hard_sl,
            );
            if let Some((rem_secs, cd_reason)) = self
                .setup_guard
                .write()
                .unwrap()
                .check_cooldown(&setup_fp, Utc::now())
            {
                evaluations[eval_idx].terminal_stage = "setup_cooldown".into();
                evaluations[eval_idx].execution_outcome = Some(format!(
                    "cooldown ({rem_secs}s left): {cd_reason}"
                ));
                tournament_rows[rank_idx].outcome = "setup_cooldown".into();
                continue;
            }
            let max_exp_notional = {
                let eq_now = self.portfolio.read().unwrap().equity_usdt;
                let prof = resolve_capital_profile(eq_now, &self.config.risk);
                (eq_now, prof.max_affordable_notional_usdt)
            };
            // Live re-check for every route: the plan is void once price has
            // left the evaluated entry by over a quarter of the stop distance.
            let live_px = self
                .market_data
                .read()
                .unwrap()
                .get(&sym)
                .and_then(|s| s.latest_price());
            if let Some(px) = live_px {
                let sl_dist = (sig.entry_price - sig.suggested_hard_sl).abs();
                if (px - sig.entry_price).abs() * Decimal::from(4) > sl_dist {
                    let detail = format!("live {px} vs entry {} (SL distance {sl_dist})", sig.entry_price);
                    self.setup_guard.write().unwrap().record_abort(
                        &setup_fp, "STALE_SIGNAL_ABORT", &detail, true, Utc::now(),
                    );
                    evaluations[eval_idx].terminal_stage = "execution_guard".into();
                    evaluations[eval_idx].execution_outcome = Some(format!("STALE_SIGNAL_ABORT: {detail}"));
                    tournament_rows[rank_idx].outcome = "stale_signal_abort".into();
                    continue;
                }
            }
            let intent_bucket = Utc::now().timestamp() / 900;
            // Held until the position is registered (end of this iteration).
            let _entry_guard = self.entry_book_lock.lock().await;
            let key = format!("ent_{}_{}", setup_fp.compact_key(), intent_bucket);
            match self
                .execution
                .execute_entry_with_hard_sl_book_checked(
                    &sym,
                    sig.side,
                    sizing.quantity,
                    sizing.leverage,
                    sig.entry_price,
                    sig.suggested_hard_sl,
                    &spec,
                    &key,
                    routing.prefer_maker_limit,
                    best_bid,
                    best_ask,
                    self.config.engine.min_notional_price_buffer_bps,
                    Some(max_exp_notional),
                )
                .await
            {
                Ok(rep) if !rep.emergency_closed_due_to_sl_failure && rep.fill.filled_qty > Decimal::ZERO => {
                    self.setup_guard.write().unwrap().record_entry_sent(&sym);
                    self.entry_failures.write().unwrap().remove(&sym);
                    self.self_healing.write().unwrap().record_api_success();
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
                    pos.reentry_seq_6h = self.reentry_shadow.write().unwrap().record_entry(&sym, Utc::now());
                    let _ = PositionLifecycleFsm::transition(&mut pos, domain::LifecycleStage::PreTp);
                    // Task A1: Install & verify exchange-side `TP1_` reduce-only TAKE_PROFIT_MARKET
                    // immediately AFTER entry fill and Hard SL are confirmed resting!
                    match self
                        .execution
                        .install_or_replace_exchange_tp1(&mut pos, &spec, "init")
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) | Err(_) => {
                            self.notifications.emit(
                                "SYSTEM_ALERT",
                                sym.clone(),
                                Some(pos.position_id),
                                format!(
                                    "ALARM: TP1 GAGAL TERVERIFIKASI resting di exchange pada {sym} @ {} (tp_unprotected=true). Hard SL tetap aktif!",
                                    pos.tp_plan.tp1_price
                                ),
                            );
                        }
                    }
                    let _ = self
                        .execution
                        .install_or_replace_windfall_tp_ceiling(&mut pos, &spec, "init")
                        .await;
                    if let Err(e) = self.store.upsert_position(&pos) {
                        error!(symbol = %sym, error = %e, "Failed persisting opened live position to SQLite");
                    }
                    self.portfolio.write().unwrap().register_open_position(pos.clone());
                    self.ensure_ws_subscribed(&sym);
                    self.persist_risk_state();

                    let setup_msg = NotificationService::format_setup_report(
                        &pos,
                        &self.config.risk,
                        analysis.regime.regime,
                        analysis.prediction.directional_confidence_0_100,
                        &format!("{} [tournament_rank=#{}, routing={}]", sig.rationale, rank_idx + 1, routing.reason),
                    );
                    self.notifications
                        .emit("SETUP", sym.clone(), Some(pos.position_id), setup_msg);
                    self.push_live_event(
                        "position",
                        "success",
                        Some(sym.clone()),
                        format!("Opened #{} {} {}x ({})", rank_idx + 1, pos.side, pos.leverage, pos.strategy_id),
                        format!(
                            "Entry {} | Hard SL {} | TP1 {} | qty {}",
                            pos.entry_price, pos.hard_sl, pos.tp_plan.tp1_price, pos.quantity
                        ),
                    );
                    self.bus.publish(EngineEvent::PositionOpened(pos));
                    entries_executed += 1;
                    evaluations[eval_idx].terminal_stage = "entered".into();
                    evaluations[eval_idx].execution_outcome = Some("filled_with_hard_sl".into());
                    tournament_rows[rank_idx].selected = true;
                    tournament_rows[rank_idx].outcome = "entered".into();
                }
                Ok(rep) if rep.emergency_closed_due_to_sl_failure => {
                    error!(symbol = %sym, "Emergency close due to Hard SL failure; halting entries");
                    let systemic = self.record_sl_install_failure(&sym, Utc::now());
                    self.notifications.emit(
                        "SYSTEM_ALERT",
                        sym.clone(),
                        None,
                        format!("ALARM: Hard SL gagal dipasang di {sym}; posisi sudah ditutup. {}",
                            if systemic { "Kejadian kedua dalam 24 jam: kill switch aktif, perlu reset operator." }
                            else { "Entry dijeda 15 menit, simbol diblokir 24 jam." }),
                    );
                    reconcile_after_failure = true;
                    self.push_live_event(
                        "healing",
                        "danger",
                        Some(sym.clone()),
                        "Emergency close on Hard SL rejection",
                        "Halted entries via self-healing to prevent re-entry fee bleed",
                    );
                    evaluations[eval_idx].terminal_stage = "execution".into();
                    evaluations[eval_idx].execution_outcome = Some("emergency_sl_failed".into());
                    tournament_rows[rank_idx].outcome = "emergency_sl_failed".into();
                    break;
                }
                Ok(_) => {
                    self.record_entry_failure(&sym, Utc::now(), "zero fill");
                    evaluations[eval_idx].terminal_stage = "execution".into();
                    evaluations[eval_idx].execution_outcome = Some("zero_fill".into());
                    tournament_rows[rank_idx].outcome = "zero_fill".into();
                }
                Err(e) => {
                    let msg = e.to_string();
                    let now_err = Utc::now();
                    let is_stale_abort = matches!(e, DomainError::RiskViolation(_))
                        && (msg.contains("STALE_SIGNAL_ABORT") || msg.contains("Stale signal"));
                    let is_min_notional = msg.contains("MIN_NOTIONAL_PRE_SEND_REJECT")
                        || msg.contains("-4164")
                        || msg.contains("min_notional");

                    if is_stale_abort || is_min_notional {
                        // Task B1/B3/B4: Normal safety aborts are NOT `api_errors` and MUST NOT trip ExchangeApiFailure!
                        let reason_label = if is_stale_abort {
                            "STALE_SIGNAL_ABORT"
                        } else if msg.contains("-4164") {
                            "EXCHANGE_MINUS_4164_MIN_NOTIONAL"
                        } else {
                            "MIN_NOTIONAL_PRE_SEND_REJECT"
                        };
                        let act = self.setup_guard.write().unwrap().record_abort(
                            &setup_fp,
                            reason_label,
                            &msg,
                            is_stale_abort,
                            now_err,
                        );
                        if act.should_log_now {
                            if act.is_summary_log {
                                info!(
                                    symbol = %sym,
                                    reason = reason_label,
                                    abort_count = act.abort_count,
                                    cooldown_secs = act.cooldown_secs,
                                    invalidated = act.invalidated,
                                    last_detail = %msg,
                                    "Setup abort summary (throttled 1/min — NOT counted as api_error)"
                                );
                            } else {
                                info!(
                                    symbol = %sym,
                                    reason = reason_label,
                                    cooldown_secs = act.cooldown_secs,
                                    detail = %msg,
                                    "First setup abort -> engaging exponential cooldown backoff (NOT counted as api_error)"
                                );
                            }
                        }
                        evaluations[eval_idx].terminal_stage = "execution_guard".into();
                        evaluations[eval_idx].execution_outcome = Some(format!(
                            "{reason_label} (cd={}s, #{}): {msg}",
                            act.cooldown_secs, act.abort_count
                        ));
                        tournament_rows[rank_idx].outcome = reason_label.to_lowercase();
                        continue;
                    }

                    error!(symbol = %sym, error = %msg, "Entry execution failed");
                    if msg.contains("-2015") || msg.contains("-2019") {
                        let tag = if msg.contains("-2015") {
                            "INVALID_API_KEY_OR_IP (-2015)"
                        } else {
                            "INSUFFICIENT_MARGIN (-2019)"
                        };
                        self.notifications.emit(
                            "SYSTEM_ALERT",
                            sym.clone(),
                            None,
                            format!("CRITICAL EXCHANGE ERROR {tag} on {sym}: {msg}"),
                        );
                    }
                    self.record_entry_failure(&sym, now_err, "order error");
                    // Whatever failed, the exchange may hold a fill we did not
                    // register: verify now instead of at the next interval.
                    reconcile_after_failure = true;
                    if entry_error_is_systemic(&e) {
                        let mut healing = self.self_healing.write().unwrap();
                        let mut risk = self.risk.write().unwrap();
                        let mut md = self.market_data.write().unwrap();
                        healing.handle_trigger(
                            HealingTrigger::ExchangeApiFailure {
                                consecutive_errors: 1,
                                detail: msg.clone(),
                            },
                            &mut risk,
                            &mut md,
                            &self.store,
                            Some(&self.parquet),
                            &self.metrics,
                        );
                    }
                    self.push_live_event(
                        "healing",
                        "warn",
                        Some(sym.clone()),
                        "Entry execution error",
                        msg.clone(),
                    );
                    evaluations[eval_idx].terminal_stage = "execution".into();
                    evaluations[eval_idx].execution_outcome = Some(format!("error: {msg}"));
                    tournament_rows[rank_idx].outcome = "error".into();
                }
            }
        }

        if reconcile_after_failure {
            if let Err(e) = self.run_reconciliation().await {
                error!(error = %e, "ALARM: reconciliation after failed entry did not complete; periodic run will retry");
            }
        }

        let tournament_summary = if tournament_rows.is_empty() {
            Some(TournamentSummary {
                active_session: Some(active_session),
                contenders_count: 0,
                winner_symbol: None,
                winner_side: None,
                winner_strategy: None,
                winner_ev_r: None,
                runner_up_ev_r: None,
                rationale: format!(
                    "No setup cleared all gates in {} (evaluated {} candidates)",
                    active_session.label(),
                    evaluated_count
                ),
                contenders: Vec::new(),
            })
        } else {
            let w = &tournament_rows[0];
            let r2_ev = tournament_rows.get(1).map(|r| r.net_ev_r);
            let rationale = if let Some(r2) = tournament_rows.get(1) {
                format!(
                    "{} {} [{} · {:.0}/100] ({}) won #1 (EV {:+.2}R, Score {:.1}, α {:+.2}%, CVD {:+.2}) over {} [{}] ({:+.2}R)",
                    w.symbol,
                    w.side,
                    w.setup_grade.label(),
                    w.confluence_score,
                    w.strategy_id,
                    w.net_ev_r,
                    w.tournament_score,
                    w.alpha_vs_btc_pct,
                    w.aggression_imbalance,
                    r2.symbol,
                    r2.setup_grade.label(),
                    r2.net_ev_r
                )
            } else {
                format!(
                    "{} {} [{} · {:.0}/100] ({}) cleared all gates solo (EV {:+.2}R, Score {:.1}, α {:+.2}%, CVD {:+.2})",
                    w.symbol,
                    w.side,
                    w.setup_grade.label(),
                    w.confluence_score,
                    w.strategy_id,
                    w.net_ev_r,
                    w.tournament_score,
                    w.alpha_vs_btc_pct,
                    w.aggression_imbalance
                )
            };
            Some(TournamentSummary {
                active_session: Some(active_session),
                contenders_count: tournament_rows.len(),
                winner_symbol: Some(w.symbol.clone()),
                winner_side: Some(w.side),
                winner_strategy: Some(w.strategy_id.clone()),
                winner_ev_r: Some(w.net_ev_r),
                runner_up_ev_r: r2_ev,
                rationale,
                contenders: tournament_rows,
            })
        };

        // Close out the one-per-run shadow fixture (persist funnel,
        // positive_control_passed only if it reached the shadow gate).
        self.complete_shadow_fixture(&evaluations);

        let eq = self.portfolio.read().unwrap().equity_usdt;
        let cap = resolve_capital_profile(eq, &self.config.risk);
        let mode = self.risk.read().unwrap().mode();
        let mut funnel = self.latest_funnel.read().unwrap().clone();
        let eval_syms: Vec<Symbol> = evaluations.iter().map(|e| e.symbol.clone()).collect();
        if let Some(eval_oldest) = self.oldest_data_age_ms(&eval_syms, Utc::now()) {
            funnel.oldest_candidate_data_age_ms = Some(eval_oldest);
        }
        {
            let pool = self.ws_pool.read().unwrap();
            funnel.ws_subscribed_symbols_count = pool.subscribed_count();
            funnel.ws_grace_symbols_count = pool.grace_count();
        }
        funnel.ws_connected = self.is_ws_connected();
        funnel.rest_refreshes_last_min = self.rest_refreshes_last_min();
        *self.latest_funnel.write().unwrap() = funnel.clone();
        let wl_cnt = self.pullback_watchlist.read().unwrap().len();
        let duration_ms = cycle_timer.elapsed().as_millis() as u64;
        self.record_pipeline_cycle(PipelineCycleTrace {
            cycle_id,
            started_at: cycle_started,
            duration_ms,
            paused_by_resource_guardian: false,
            operational_mode: mode,
            capital_tier: cap.tier,
            equity_usdt: eq,
            funnel: funnel.clone(),
            evaluations,
            pullback_watchlist_count: wl_cnt,
            entries_executed,
            shadow_signals,
            tournament: tournament_summary,
        });
        if entries_executed > 0 || shadow_signals > 0 || cycle_id <= 3 || cycle_id.is_multiple_of(12) {
            self.push_live_event(
                "cycle",
                if entries_executed > 0 { "success" } else { "info" },
                None,
                format!("Scan cycle #{cycle_id} complete ({duration_ms}ms)"),
                format!(
                    "{} tickers -> {} cand -> {} deep -> {} ranked | eval={} entries={} shadow={}",
                    funnel.total_tickers_fetched,
                    funnel.candidates_selected,
                    funnel.deep_pool_count,
                    funnel.ranked_opportunities,
                    evaluated_count,
                    entries_executed,
                    shadow_signals
                ),
            );
        }
        Ok(())
    }

    fn record_pipeline_cycle(&self, trace: PipelineCycleTrace) {
        let summary = PipelineCycleSummary {
            cycle_id: trace.cycle_id,
            started_at: trace.started_at,
            duration_ms: trace.duration_ms,
            total_tickers: trace.funnel.total_tickers_fetched,
            candidates_selected: trace.funnel.candidates_selected,
            deep_pool_count: trace.funnel.deep_pool_count,
            ranked_count: trace.funnel.ranked_opportunities,
            evaluated_count: trace.evaluations.len(),
            entries_executed: trace.entries_executed,
            shadow_signals: trace.shadow_signals,
            paused_by_resource_guardian: trace.paused_by_resource_guardian,
            operational_mode: trace.operational_mode,
            breadth_regime: trace.funnel.breadth.breadth_regime,
        };
        *self.latest_cycle.write().unwrap() = Some(trace);
        let mut hist = self.recent_cycles.write().unwrap();
        if hist.len() >= 24 {
            hist.pop_front();
        }
        hist.push_back(summary);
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

    /// Liveness: guardian/scan heartbeats must be recent once the engine has
    /// been up long enough for both loops to have ticked. A hung loop is
    /// unhealthy, never silently "quiet market".
    fn heartbeats_fresh(&self) -> bool {
        let now_ms = Utc::now().timestamp_millis();
        if now_ms - self.started_at.timestamp_millis() < 60_000 {
            return true;
        }
        let guardian_age = now_ms - self.last_guardian_tick_ms.load(Ordering::Relaxed);
        let scan_age = now_ms - self.last_scan_cycle_ms.load(Ordering::Relaxed);
        guardian_age < 30_000 && scan_age < 120_000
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
            healthy: sqlite_ok
                && clock_healthy
                && !risk.is_kill_switch_active()
                && self.heartbeats_fresh(),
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

    /// Detects live external USDT deposits AND verified withdrawals on Binance Futures while flat
    /// so the Capital Tier adapts automatically ($5/$6 -> $20 -> $300 -> $1,000 -> $10,000+) with ZERO
    /// restart and withdrawals NEVER trigger false drawdown breaches or Kill Switch!
    pub async fn sync_live_deposit_if_flat(&self) -> Option<AdaptiveCapitalProfile> {
        let bal = self.exchange.fetch_account_balance().await.ok()?;
        let cur_eq = self.portfolio.read().unwrap().equity_usdt;
        let is_flat = self.portfolio.read().unwrap().open_positions.is_empty();
        if !is_flat || bal.total_wallet_balance <= Decimal::ZERO {
            return None;
        }
        let mut allow_withdrawal = false;
        if bal.total_wallet_balance < cur_eq - Decimal::new(5, 1) {
            let since_ms = Utc::now().timestamp_millis() - 3_600_000;
            if let Ok(net_transfer) = self.exchange.fetch_recent_transfers(since_ms).await {
                if net_transfer < -Decimal::new(5, 1) {
                    allow_withdrawal = true;
                }
            }
        }
        let mut book = self.portfolio.write().unwrap();
        if let Some(delta) = book.sync_external_balance_change(bal.total_wallet_balance, allow_withdrawal) {
            let profile = resolve_capital_profile(book.equity_usdt, &self.config.risk);
            let new_eq = book.equity_usdt;
            drop(book);
            self.persist_risk_state();
            info!(
                transfer_delta_usdt = %delta,
                new_equity = %new_eq,
                tier = ?profile.tier,
                summary = %profile.summary,
                "Detected live external balance transfer -> Capital Tier auto-adapted"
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

    /// Runs an on-demand realistic backtest prioritizing persisted Parquet Zstd history,
    /// then in-memory live ring buffer candles, and finally bounded synthetic fallback.
    pub fn run_ondemand_backtest_with_source(
        &self,
        symbol: &Symbol,
        days: u32,
    ) -> (BacktestReport, &'static str, usize) {
        let target_bars = (days.clamp(3, 90) as usize * 288).clamp(120, 2000);
        let parquet_candles = self
            .parquet
            .read_candles_for_symbol(symbol, Timeframe::M5, target_bars)
            .unwrap_or_default();
        let (candles, source) = if parquet_candles.len() >= 80 {
            (parquet_candles, "parquet_historical")
        } else {
            let mem = self
                .market_data
                .read()
                .unwrap()
                .get(symbol)
                .and_then(|s| s.candles_by_tf.get(&Timeframe::M5))
                .map(|b| b.as_vec())
                .unwrap_or_default();
            if mem.len() >= 80 {
                (mem, "live_ring_buffer")
            } else {
                let bars = (days.clamp(3, 90) as usize * 12).clamp(120, 900);
                (
                    generate_synthetic_candles(
                        symbol.as_str(),
                        Timeframe::M5,
                        bars,
                        50_000.0,
                        0.0004,
                        0.004,
                    ),
                    "synthetic_fallback",
                )
            }
        };
        let bars_loaded = candles.len();
        let cfg = BacktestConfig {
            symbol: symbol.clone(),
            initial_equity_usdt: self.config.engine.initial_equity_usdt,
            cost_model: ExecutionCostModel::default(),
            warmup_bars: 30,
        };
        (
            run_backtest(&candles, &cfg, &self.config.risk, None),
            source,
            bars_loaded,
        )
    }

    /// Runs an on-demand realistic backtest (used by OpenAPI `/api/v1/research/backtest` & CLI).
    pub fn run_ondemand_backtest(&self, symbol: &Symbol, days: u32) -> BacktestReport {
        self.run_ondemand_backtest_with_source(symbol, days).0
    }

    pub fn recent_counterfactuals(&self, limit: usize) -> Vec<StoredCounterfactual> {
        self.store
            .list_recent_counterfactuals(limit)
            .unwrap_or_default()
    }

    fn position_live_meta(&self, positions: &[Position], now: DateTime<Utc>) -> HashMap<String, PositionLiveMeta> {
        let marks_map = self.collect_mark_prices();
        let specs_map = self.specs.read().unwrap().clone();
        let mut position_live_meta: HashMap<String, PositionLiveMeta> = HashMap::new();
        {
            let md = self.market_data.read().unwrap();
            for pos in positions {
                let mark_px = marks_map
                    .get(&pos.symbol)
                    .copied()
                    .unwrap_or(pos.entry_price);
                let upnl = pos.unrealized_pnl(mark_px);
                let notional = pos.notional_remaining(mark_px);
                let lev = pos.leverage.max(Decimal::ONE);
                let margin_used = (notional / lev).round_dp(4);
                let roe_pct = if margin_used > Decimal::ZERO {
                    ((upnl / margin_used) * Decimal::new(100, 0)).round_dp(2)
                } else {
                    Decimal::ZERO
                };
                let mmr = specs_map
                    .get(&pos.symbol)
                    .map(|s| s.maintenance_margin_rate)
                    .unwrap_or(Decimal::new(5, 3));
                let liq_frac = ((Decimal::ONE / lev) - mmr).max(Decimal::new(1, 3));
                let est_liq = match pos.side {
                    domain::Side::Long => (pos.entry_price * (Decimal::ONE - liq_frac))
                        .max(Decimal::ZERO)
                        .round_dp(6),
                    domain::Side::Short => (pos.entry_price * (Decimal::ONE + liq_frac)).round_dp(6),
                };
                let liq_dist_pct = if mark_px > Decimal::ZERO {
                    (((mark_px - est_liq).abs() / mark_px) * Decimal::new(100, 0)).round_dp(2)
                } else {
                    Decimal::ZERO
                };
                let deriv_latest = md.get(&pos.symbol).and_then(|s| s.derivatives.latest());
                let funding_rate_dec = deriv_latest
                    .map(|d| d.funding_rate)
                    .unwrap_or(Decimal::ZERO);
                let funding_rate_bps = funding_rate_dec.to_f64().unwrap_or(0.0) * 10_000.0;
                let next_funding_time = deriv_latest.map(|d| d.next_funding_time);
                // Positive means cost paid by this position; negative means rebate received
                let signed_fund_rate = match pos.side {
                    domain::Side::Long => funding_rate_dec,
                    domain::Side::Short => -funding_rate_dec,
                };
                let est_next_funding = (notional * signed_fund_rate).round_dp(5);
                let hold_elapsed_secs = (now - pos.opened_at).num_seconds().max(0);
                position_live_meta.insert(
                    pos.symbol.as_str().to_string(),
                    PositionLiveMeta {
                        symbol: pos.symbol.clone(),
                        mark_price: mark_px,
                        unrealized_pnl_usdt: upnl.round_dp(4),
                        unrealized_roe_pct: roe_pct,
                        unrealized_r: pos.unrealized_r(mark_px).round_dp(2),
                        notional_usdt: notional.round_dp(2),
                        margin_used_usdt: margin_used,
                        estimated_liquidation_price: est_liq,
                        liquidation_distance_pct: liq_dist_pct,
                        funding_rate_bps,
                        next_funding_time,
                        estimated_next_funding_usdt: est_next_funding,
                        hold_elapsed_secs,
                        hold_max_secs: pos.thesis.max_hold_secs,
                    },
                );
            }
        }
        position_live_meta
    }

    fn active_cooldowns(&self, now: DateTime<Utc>) -> Vec<ActiveCooldownSummary> {
        self
            .symbol_cooldowns
            .read()
            .unwrap()
            .iter()
            .filter(|(_, (exp, _))| *exp > now)
            .map(|(sym, (exp, reason))| ActiveCooldownSummary {
                symbol: sym.clone(),
                expires_at: *exp,
                remaining_secs: (*exp - now).num_seconds().max(0),
                reason: reason.clone(),
            })
            .collect()
    }

    /// What the phone app shows. Cheap enough to be asked for every few seconds.
    pub fn pulse(&self) -> PulseView {
        let now = Utc::now();
        let health = self.system_health();
        let performance = self.performance_summary();
        let positions = self.active_positions();
        let mut live = self.position_live_meta(&positions, now);
        let mut positions: Vec<PulsePosition> = positions
            .into_iter()
            .filter_map(|p| {
                Some(PulsePosition {
                    live: live.remove(p.symbol.as_str())?,
                    position_id: p.position_id,
                    side: p.side,
                    strategy_id: p.strategy_id,
                    entry_price: p.entry_price,
                    quantity: p.remaining_quantity,
                    leverage: p.leverage,
                    hard_sl: p.hard_sl,
                    active_sl: p.active_sl,
                    stop_on_exchange: p.exchange_sl_order_id.is_some(),
                    mfe_r: p.mfe_r,
                    rationale: p.thesis.rationale,
                    opened_at: p.opened_at,
                })
            })
            .collect();
        positions.sort_by_key(|p| p.opened_at);
        PulseView {
            server_time_utc: now,
            uptime_secs: (now - self.started_at).num_seconds().max(0) as u64,
            execution_mode: self.config.engine.mode,
            testnet: self.config.exchange.testnet,
            operational_mode: health.operational_mode,
            healthy: health.healthy,
            kill_switch_active: health.kill_switch_active,
            clock_healthy: health.clock_healthy,
            storage_ok: health.sqlite_ok,
            ws_connected: self.is_ws_connected(),
            exchange_latency_ms: health.exchange_latency_ms,
            cpu_pct: health.resources.cpu_usage_pct,
            ram_pct: health.resources.ram_usage_pct,
            process_ram_mb: health.resources.process_ram_mb,
            portfolio: self.portfolio_snapshot(),
            risk_limits: self.config.risk.clone(),
            total_trades: performance.total_trades,
            wins: performance.wins,
            losses: performance.losses,
            total_net_pnl_usdt: performance.total_net_pnl_usdt,
            total_fees_usdt: performance.total_fees_usdt,
            avg_r_multiple: performance.avg_r_multiple,
            positions,
            cooldowns: self.active_cooldowns(now),
            feed: self.live_feed.read().unwrap().iter().rev().take(25).cloned().collect(),
            insufficient_capital_note: self.check_insufficient_capital_floor().1,
            ranking: self.trend_ranker.get().map(|r| {
                let lane = self.trend_lane.read().unwrap();
                r.view(now, |s| lane.contains(s))
            }),
        }
    }

    /// Finished trades, newest first.
    pub fn pulse_trades(&self, limit: usize) -> Vec<PulseTrade> {
        // Positions that are still open come first in that list.
        let open = self.portfolio.read().unwrap().open_positions.len();
        let stops = self.store.first_stops(limit + open).unwrap_or_default();
        self.store
            .list_recent_trades(limit)
            .unwrap_or_default()
            .into_iter()
            .map(|t| PulseTrade {
                first_stop: stops.get(&t.position_id.to_string()).copied(),
                trade_id: t.trade_id,
                symbol: t.symbol,
                side: t.side,
                entry_price: t.entry_price,
                exit_price: t.final_exit_price,
                leverage: t.leverage,
                exit_reason: t.exit_reason,
                net_pnl: t.net_pnl,
                fees: t.fees,
                funding: t.funding,
                r_multiple: t.r_multiple,
                mfe_r: t.mfe_r,
                duration_secs: t.duration_secs,
                opened_at: t.opened_at,
                closed_at: t.closed_at,
            })
            .collect()
    }

    pub fn ranker(&self) -> Option<&Arc<trend_ranker::TrendRanker>> {
        self.trend_ranker.get()
    }

    /// Builds a single complete, glass-box Observatory snapshot covering every stage
    /// from Broad 500 pair scanning to active guardian protection and post-trade learning.
    pub fn observatory_snapshot(&self) -> ObservatorySnapshot {
        let health = self.system_health();
        let portfolio = self.portfolio_snapshot();
        let performance = self.performance_summary();
        let learning = self.learning_summary();
        let strategy_candidates = self.strategy_candidates();
        let strategy_proposals = self.store.list_strategy_proposals(30).unwrap_or_default();
        let active_positions = self.active_positions();
        let pullback_watchlist = self.pullback_watchlist.read().unwrap().list();
        let latest_cycle = self.latest_cycle.read().unwrap().clone();
        let recent_cycles: Vec<PipelineCycleSummary> =
            self.recent_cycles.read().unwrap().iter().rev().cloned().collect();
        let recent_decisions = self
            .store
            .list_recent_decisions(None, 50)
            .unwrap_or_default();
        let recent_trades = self.store.list_recent_trades(40).unwrap_or_default();
        let recent_counterfactuals = self
            .store
            .list_recent_counterfactuals(40)
            .unwrap_or_default();
        let recent_orders = self.store.list_recent_orders(50).unwrap_or_default();
        let recent_notifications = self.recent_notifications(30);
        let recent_predictions = self.store.list_recent_predictions(25).unwrap_or_default();
        let research_runs = self.store.list_recent_research_runs(15).unwrap_or_default();
        let last_reconciliation = self.last_reconciliation.read().unwrap().clone();
        let now_snap = Utc::now();
        let position_live_meta = self.position_live_meta(&active_positions, now_snap);
        let active_cooldowns = self.active_cooldowns(now_snap);
        let (active_ws_streams, ws_grace_symbols_count) = {
            let pool = self.ws_pool.read().unwrap();
            (pool.subscribed_symbols(), pool.grace_count())
        };
        let ws_connected = self.is_ws_connected();
        let rest_refreshes_last_min = self.rest_refreshes_last_min();
        let oldest_candidate_data_age_ms = latest_cycle
            .as_ref()
            .and_then(|c| c.funnel.oldest_candidate_data_age_ms);
        let active_config = ActiveConfigSummary {
            execution_mode: self.config.engine.mode,
            testnet: self.config.exchange.testnet,
            scan_interval_ms: self.config.engine.scan_interval_ms,
            position_guardian_interval_ms: self.config.engine.position_guardian_interval_ms,
            reconciliation_interval_secs: self.config.engine.reconciliation_interval_secs,
            max_uncertainty_for_entry: self.config.risk.max_uncertainty_for_entry,
            min_net_rr_ratio: self.config.risk.min_net_rr_ratio,
            max_risk_per_trade_pct: self.config.risk.max_risk_per_trade_pct,
            max_leverage_hard_cap: self.config.risk.max_leverage_hard_cap,
            min_24h_quote_volume_usdt: self.config.scanner.min_24h_quote_volume_usdt,
            max_spread_bps: self.config.scanner.max_spread_bps,
            universe: self.config.exchange.universe.clone(),
            telegram_configured: self.notifications.telegram_configured(),
            webhook_configured: self.notifications.webhook_configured(),
        };
        let clock_drift_ms = self.market_data.read().unwrap().clock_drift_ms();
        let engine_uptime_secs = (now_snap - self.started_at).num_seconds().max(0) as u64;
        let (insufficient_capital_floor, insufficient_capital_note) =
            self.check_insufficient_capital_floor();
        let recent_healing: Vec<self_healing::HealingActionRecord> = self
            .self_healing
            .read()
            .unwrap()
            .recent_actions()
            .iter()
            .rev()
            .take(30)
            .cloned()
            .collect();
        let live_feed: Vec<LiveEventFeedItem> =
            self.live_feed.read().unwrap().iter().rev().take(80).cloned().collect();

        let open_syms: std::collections::HashSet<Symbol> =
            active_positions.iter().map(|p| p.symbol.clone()).collect();
        let wl_syms: std::collections::HashSet<Symbol> =
            pullback_watchlist.iter().map(|w| w.symbol.clone()).collect();

        // Only inspect symbols that actually hold live market data (candles/orderbook) or open/watchlist state.
        // Skipping ~450 spec-only shells keeps 1.2s SSE Observatory snapshots ultra-light on 2-core VPS!
        struct ActiveSymMeta {
            symbol: Symbol,
            last_price: Option<Decimal>,
            quarantined: bool,
            quarantine_reason: Option<String>,
            last_update_utc: chrono::DateTime<Utc>,
        }
        let mut active_syms: Vec<ActiveSymMeta> = Vec::new();
        {
            let md = self.market_data.read().unwrap();
            for sym in md.all_symbols() {
                if let Some(st) = md.get(&sym) {
                    let has_candles = st
                        .candles_by_tf
                        .get(&Timeframe::M5)
                        .map(|b| !b.is_empty())
                        .unwrap_or(false);
                    let has_live = has_candles
                        || st.order_book.is_some()
                        || open_syms.contains(&sym)
                        || wl_syms.contains(&sym);
                    if !has_live {
                        continue;
                    }
                    active_syms.push(ActiveSymMeta {
                        symbol: sym,
                        last_price: st.latest_price(),
                        quarantined: st.quarantined,
                        quarantine_reason: st.quarantine_reason.clone(),
                        last_update_utc: st.last_update_utc,
                    });
                }
            }
        }
        // Keep most recently updated + open/watchlist symbols bounded to at most 40 per SSE frame
        active_syms.sort_by(|a, b| {
            open_syms
                .contains(&b.symbol)
                .cmp(&open_syms.contains(&a.symbol))
                .then_with(|| wl_syms.contains(&b.symbol).cmp(&wl_syms.contains(&a.symbol)))
                .then_with(|| b.last_update_utc.cmp(&a.last_update_utc))
        });
        active_syms.truncate(40);

        let mut tracked_symbols = Vec::with_capacity(active_syms.len());
        for meta in active_syms {
            let sym = meta.symbol;
            let last_price = meta.last_price;
            let quarantined = meta.quarantined;
            let quarantine_reason = meta.quarantine_reason;
            let last_update_utc = meta.last_update_utc;
            let analysis = self.analyze_symbol(&sym).ok();
            tracked_symbols.push(SymbolStatusSummary {
                has_open_position: open_syms.contains(&sym),
                in_pullback_watchlist: wl_syms.contains(&sym),
                symbol: sym,
                last_price,
                regime: analysis.as_ref().map(|a| a.regime.regime),
                preferred_side: analysis.as_ref().and_then(|a| a.prediction.preferred_side),
                confidence: analysis
                    .as_ref()
                    .map(|a| a.prediction.directional_confidence_0_100)
                    .unwrap_or(0.0),
                uncertainty: analysis
                    .as_ref()
                    .map(|a| a.prediction.uncertainty_score)
                    .unwrap_or(1.0),
                spread_bps: analysis
                    .as_ref()
                    .map(|a| a.liquidity.spread_bps)
                    .unwrap_or(0.0),
                funding_rate_bps: analysis
                    .as_ref()
                    .map(|a| a.derivatives.funding_rate_bps)
                    .unwrap_or(0.0),
                short_squeeze_score: analysis
                    .as_ref()
                    .map(|a| a.derivatives.short_squeeze_score)
                    .unwrap_or(0.0),
                long_squeeze_score: analysis
                    .as_ref()
                    .map(|a| a.derivatives.long_squeeze_score)
                    .unwrap_or(0.0),
                aggression_imbalance: analysis
                    .as_ref()
                    .map(|a| a.order_flow.aggression_imbalance)
                    .unwrap_or(0.0),
                smart_money_proxy_score: analysis
                    .as_ref()
                    .map(|a| a.order_flow.smart_money_proxy_score)
                    .unwrap_or(0.0),
                oi_delta_pct: analysis
                    .as_ref()
                    .map(|a| a.derivatives.oi_delta_pct)
                    .unwrap_or(0.0),
                hawkes_liq_intensity: analysis
                    .as_ref()
                    .map(|a| {
                        a.derivatives
                            .hawkes_buy_liq_intensity
                            .max(a.derivatives.hawkes_sell_liq_intensity)
                    })
                    .unwrap_or(0.0),
                alpha_vs_btc_pct: analysis
                    .as_ref()
                    .map(|a| a.alpha_vs_btc.residual_alpha_5m_pct)
                    .unwrap_or(0.0),
                beta_to_btc: analysis
                    .as_ref()
                    .map(|a| a.alpha_vs_btc.beta_to_btc)
                    .unwrap_or(1.0),
                rsi_14: analysis
                    .as_ref()
                    .map(|a| a.structure.rsi_14)
                    .unwrap_or(50.0),
                quarantined,
                quarantine_reason,
                last_update_utc,
            });
        }
        tracked_symbols.sort_by(|a, b| {
            b.has_open_position
                .cmp(&a.has_open_position)
                .then_with(|| b.in_pullback_watchlist.cmp(&a.in_pullback_watchlist))
                .then_with(|| {
                    b.confidence
                        .partial_cmp(&a.confidence)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });

        ObservatorySnapshot {
            health,
            portfolio,
            risk_limits: self.config.risk.clone(),
            performance,
            learning,
            strategy_candidates,
            strategy_proposals,
            active_positions,
            position_live_meta,
            pullback_watchlist,
            latest_cycle,
            recent_cycles,
            recent_decisions,
            recent_trades,
            recent_counterfactuals,
            recent_orders,
            recent_notifications,
            recent_predictions,
            research_runs,
            last_reconciliation,
            recent_healing,
            live_feed,
            tracked_symbols,
            active_cooldowns,
            active_ws_streams,
            ws_connected,
            ws_grace_symbols_count,
            oldest_candidate_data_age_ms,
            rest_refreshes_last_min,
            active_session: TradingSession::from_utc(now_snap),
            active_config,
            rate_limit_used_weight: self.exchange.rate_limit_used_weight(),
            rate_limit_max_weight: self.config.exchange.max_weight_per_minute,
            clock_drift_ms,
            engine_uptime_secs,
            insufficient_capital_floor,
            insufficient_capital_note,
            ws_fast_path_wakeups: self.ws_fast_path_wakeups.load(Ordering::Relaxed),
            setup_guard: self.setup_guard.write().unwrap().telemetry(now_snap),
            reentry_shadow: self.reentry_shadow.read().unwrap().summary(),
            server_time_utc: Utc::now(),
        }
    }

    /// Returns live OHLCV candles, L2 order book, recent ticks/liquidations, full quant analysis,
    /// and any open position / pullback setup for deep per-symbol chart inspection.
    pub fn symbol_chart_payload(&self, symbol: &Symbol) -> Result<SymbolChartPayload, DomainError> {
        let analysis = self.analyze_symbol(symbol)?;
        let (
            candles_5m,
            candles_1h,
            order_book,
            recent_trades,
            recent_liquidations,
            quarantined,
            quarantine_reason,
            last_update_utc,
        ) = {
            let md = self.market_data.read().unwrap();
            let st = md
                .get(symbol)
                .ok_or_else(|| DomainError::StaleData(format!("No market state for {symbol}")))?;
            let mut c5 = st
                .candles_by_tf
                .get(&Timeframe::M5)
                .map(|b| b.as_vec())
                .unwrap_or_default();
            if c5.len() > 160 {
                c5.drain(0..c5.len() - 160);
            }
            let mut c1 = st
                .candles_by_tf
                .get(&Timeframe::H1)
                .map(|b| b.as_vec())
                .unwrap_or_default();
            if c1.len() > 48 {
                c1.drain(0..c1.len() - 48);
            }
            let ob = st.order_book.as_ref().map(|b| b.to_snapshot(15));
            let mut tr = st.trades.as_vec();
            if tr.len() > 40 {
                tr.drain(0..tr.len() - 40);
            }
            tr.reverse();
            let mut lq = st.liquidations.as_vec();
            if lq.len() > 20 {
                lq.drain(0..lq.len() - 20);
            }
            lq.reverse();
            (
                c5,
                c1,
                ob,
                tr,
                lq,
                st.quarantined,
                st.quarantine_reason.clone(),
                Some(st.last_update_utc),
            )
        };
        let active_position = self
            .portfolio
            .read()
            .unwrap()
            .open_positions
            .get(symbol)
            .cloned();
        let pending_pullback = self
            .pullback_watchlist
            .read()
            .unwrap()
            .list()
            .into_iter()
            .find(|w| &w.symbol == symbol);
        let contract_spec = self.specs.read().unwrap().get(symbol).cloned();

        Ok(SymbolChartPayload {
            symbol: symbol.clone(),
            candles_5m,
            candles_1h,
            order_book,
            recent_trades,
            recent_liquidations,
            analysis,
            active_position,
            pending_pullback,
            contract_spec,
            quarantined,
            quarantine_reason,
            last_update_utc,
        })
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
        let degraded = matches!(msg, BinanceWsMessage::DegradedJson(_));
        match msg {
            BinanceWsMessage::RawJson(val) | BinanceWsMessage::DegradedJson(val) => {
                if !degraded {
                    self.ws_connected.store(true, Ordering::Relaxed);
                }
                if let Some(ev) = parse_binance_ws_payload(&val) {
                    self.metrics
                        .market_events_processed
                        .fetch_add(1, Ordering::Relaxed);
                    match ev {
                        ParsedBinanceStreamEvent::Candle(c) => {
                            let sym = c.symbol.clone();
                            let closed = c.is_closed;
                            let tf = c.timeframe;
                            let res = self.market_data.write().unwrap().push_candle(c.clone());
                            if res.is_ok() && closed {
                                // Persist closed WS 5m candles to Parquet Zstd so WS universe history grows continuously!
                                if tf == Timeframe::M5 {
                                    let tag = c.close_time.format("%Y%m%d").to_string();
                                    if let Err(e) = self.parquet.write_candles(
                                        &sym,
                                        Timeframe::M5,
                                        &tag,
                                        std::slice::from_ref(&c),
                                    ) {
                                        warn!(symbol = %sym, error = %e, "Failed persisting closed WS 5m candle to Parquet");
                                    }
                                }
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
                let was_connected = self.ws_connected.swap(false, Ordering::Relaxed);
                let marked_stale = {
                    let mut healing = self.self_healing.write().unwrap();
                    let mut risk = self.risk.write().unwrap();
                    let mut md = self.market_data.write().unwrap();
                    // HARD SAFETY RULE: On WS disconnect, immediately mark ALL cached symbols stale
                    // so `validate_freshness` strictly blocks any new entry until live streams recover!
                    let cnt = md.mark_all_stale();
                    healing.handle_trigger(
                        HealingTrigger::WebSocketDisconnected {
                            symbol: None,
                            reason: reason.clone(),
                        },
                        &mut risk,
                        &mut md,
                        &self.store,
                        Some(&self.parquet),
                        &self.metrics,
                    );
                    cnt
                };
                warn!(
                    reason = %reason,
                    marked_stale,
                    "Binance WS disconnected -> marked all cached symbols stale; blocking new entries until reconnect"
                );
                if was_connected {
                    self.notifications.emit(
                        "SYSTEM_ALERT",
                        Symbol::new("PORTFOLIO"),
                        None,
                        format!(
                            "ALERT: Binance WS disconnected ({marked_stale} symbols marked stale). New entries blocked until reconnect. Reason: {reason}"
                        ),
                    );
                }
                self.push_live_event(
                    "stream",
                    "warn",
                    None,
                    format!("Binance WS disconnected ({marked_stale} symbols marked stale)"),
                    reason,
                );
            }
            BinanceWsMessage::Reconnected { attempt } => {
                self.ws_connected.store(true, Ordering::Relaxed);
                // Re-bootstrap ONLY open positions + BTCUSDT + up to 10 active WS symbols needing
                // candle/book recovery (remaining subscribed symbols self-heal within 500ms via depth20/markPrice!).
                let mut priority_syms: Vec<Symbol> = vec![Symbol::new("BTCUSDT")];
                for open_sym in self.portfolio.read().unwrap().open_positions.keys() {
                    if !priority_syms.contains(open_sym) {
                        priority_syms.push(open_sym.clone());
                    }
                }
                for sym_s in self.ws_subscribed_symbols() {
                    let sym = Symbol::new(sym_s);
                    if !priority_syms.contains(&sym) && priority_syms.len() < 12 {
                        priority_syms.push(sym);
                    }
                }
                info!(
                    attempt,
                    total_subscribed = self.ws_pool.read().unwrap().subscribed_count(),
                    bootstrapping = priority_syms.len(),
                    "Binance WS reconnected -> all active streams re-subscribed; refreshing priority snapshots"
                );
                self.push_live_event(
                    "stream",
                    "success",
                    None,
                    format!("Binance WS reconnected (attempt #{attempt})"),
                    format!("Re-bootstrapping {} priority symbols", priority_syms.len()),
                );
                for sym in priority_syms {
                    if self.api_weight_utilization() >= 0.65 {
                        break;
                    }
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

        // Loop 0: Live Binance Futures Dynamic Combined WebSocket Stream (active in BOTH Live & Shadow modes!)
        // Includes BOTH `kline_5m` AND `kline_1h` (so 1H MTF structure & chart NEVER freeze after boot!)
        // plus live `SUBSCRIBE`/`UNSUBSCRIBE` support for Top-500 scanner open positions & PullbackWatchlist!
        if matches!(
            self.config.engine.mode,
            domain::ExecutionMode::Live | domain::ExecutionMode::Shadow
        ) {
            let mut streams = Vec::new();
            let mut initial_syms: BTreeSet<String> = BTreeSet::new();
            // Always subscribe BTCUSDT as market compass/benchmark (Breadth, Shock, RS vs BTC)
            // so Dynamic WS & Fast-Path Guardian ALWAYS start even when `universe = []`!
            initial_syms.insert("BTCUSDT".to_string());
            for s in self.config.exchange.universe.iter().take(10) {
                initial_syms.insert(s.to_uppercase());
            }
            for open_sym in self.portfolio.read().unwrap().open_positions.keys() {
                initial_syms.insert(open_sym.as_str().to_string());
            }
            for wl in self.pullback_watchlist.read().unwrap().list() {
                initial_syms.insert(wl.symbol.as_str().to_string());
            }
            {
                let mut pool = self.ws_pool.write().unwrap();
                let now_boot = Utc::now();
                for s in &initial_syms {
                    pool.seed_subscribed(s, now_boot);
                }
            }
            for s in &initial_syms {
                streams.extend(streams_for_symbol(s));
            }
            if !streams.is_empty() {
                let (ws_tx, mut ws_rx) = tokio::sync::mpsc::channel(4096);
                let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel(256);
                *self.ws_cmd_tx.write().unwrap() = Some(cmd_tx);
                // Keep `ws_connected = false` honestly until the first live WS frame or Reconnected event arrives!
                self.ws_connected.store(false, Ordering::Relaxed);
                handles.push(BinanceFuturesAdapter::spawn_combined_stream_dynamic(
                    self.config.exchange.active_ws_url().to_string(),
                    streams,
                    ws_tx,
                    cmd_rx,
                ));
                let rt = Arc::clone(self);
                handles.push(tokio::spawn(async move {
                    while let Some(msg) = ws_rx.recv().await {
                        rt.ingest_ws_message(msg).await;
                    }
                }));
            }

            // Loop 0b: Binance Futures Private User Data Stream (`listenKey`) in Live mode for <100ms fill/SL/TP sync
            if self.config.engine.mode == domain::ExecutionMode::Live {
                let (ud_tx, mut ud_rx) = tokio::sync::mpsc::channel(256);
                handles.push(BinanceFuturesAdapter::spawn_user_data_stream(
                    self.config.exchange.active_ws_url().to_string(),
                    Arc::clone(&self.exchange),
                    ud_tx,
                ));
                let rt = Arc::clone(self);
                handles.push(tokio::spawn(async move {
                    while let Some(ev) = ud_rx.recv().await {
                        rt.handle_user_data_event(ev).await;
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

        // Loop 1b: history and hourly verdicts of the learned momentum ranker
        if let Some(ranker) = self.trend_ranker.get().cloned() {
            handles.push(tokio::spawn(async move {
                let mut last_left = usize::MAX;
                loop {
                    let wait = match ranker.step(Utc::now()).await {
                        Ok(trend_ranker::Progress::Done) => 2,
                        Ok(trend_ranker::Progress::Loading { pairs_left }) => {
                            if pairs_left > 0 && pairs_left != last_left {
                                info!(pairs_left, "Momentum ranker is loading market history");
                            }
                            last_left = pairs_left;
                            3
                        }
                        Err(e) => {
                            warn!(error = %e, "Momentum ranker step failed; retrying");
                            15
                        }
                    };
                    tokio::time::sleep(Duration::from_secs(wait)).await;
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
                    // (updates BOTH BinanceFuturesAdapter.clock_offset_ms AND MarketDataStore drift!)
                    if loop_ticks.is_multiple_of(10) {
                        if let Ok(server_ms) = rt.exchange.fetch_server_time_ms().await {
                            let drift = server_ms - Utc::now().timestamp_millis();
                            rt.market_data.write().unwrap().update_clock_drift_ms(drift);
                        }
                    }

                    // Keep daily/weekly rollover & operational mode fresh EVEN WHEN FLAT!
                    let now = Utc::now();
                    let _ = rt.refresh_operational_mode(now);

                    // Gentle OI refresh ONLY for open positions every ~180s when API weight < 45%
                    // (markPrice/funding/candles/book/trades/liquidations already stream free on WS!).
                    let now_ms = now.timestamp_millis();
                    if matches!(
                        rt.config.engine.mode,
                        domain::ExecutionMode::Live | domain::ExecutionMode::Shadow
                    ) && now_ms - rt.last_deriv_oi_refresh_ms.load(Ordering::Relaxed) >= 180_000
                        && rt.api_weight_utilization() < 0.45
                    {
                        rt.last_deriv_oi_refresh_ms.store(now_ms, Ordering::Relaxed);
                        let oi_syms: Vec<Symbol> = rt
                            .portfolio
                            .read()
                            .unwrap()
                            .open_positions
                            .keys()
                            .cloned()
                            .collect();
                        for sym in oi_syms {
                            if let Ok(deriv) = rt.exchange.fetch_derivatives_metrics(&sym).await {
                                rt.market_data.write().unwrap().push_derivatives(deriv);
                            }
                        }
                    }

                    // Auto-refresh Binance Futures `exchangeInfo` (tickSize, lotSize, minNotional, delistings) every 6 hours!
                    if now_ms - rt.last_contract_specs_refresh_ms.load(Ordering::Relaxed) >= CONTRACT_SPECS_REFRESH_MS {
                        match rt.refresh_contract_specs_from_exchange().await {
                            Ok(cnt) => info!(specs_refreshed = cnt, "exchangeInfo contract specs refresh complete"),
                            Err(e) => {
                                warn!(error = %e, "Contract specs refresh failed; retrying in 1 minute");
                                rt.schedule_contract_specs_retry(Utc::now());
                            }
                        }
                    }

                    // Daily routine SQLite & Parquet rolling retention (keeps 2-core / 60 GB VPS lean forever!)
                    if now_ms - rt.last_retention_prune_ms.load(Ordering::Relaxed) >= 24 * 3_600_000 {
                        rt.last_retention_prune_ms.store(now_ms, Ordering::Relaxed);
                        match rt.store.prune_old_audit_and_decisions(14) {
                            Ok(rows) => info!(pruned_rows = rows, "Daily SQLite retention pruning complete"),
                            Err(e) => warn!(error = %e, "Daily SQLite retention pruning failed"),
                        }
                        match rt.parquet.enforce_rolling_retention() {
                            Ok(files) => info!(pruned_files = files, "Daily Parquet rolling retention complete"),
                            Err(e) => warn!(error = %e, "Daily Parquet rolling retention failed"),
                        }
                    }

                    // Resolve due pre-outcome predictions for live Brier Score, Calibration & SQLite feed!
                    let marks = rt.collect_mark_prices();
                    let mut newly_resolved: Vec<(Uuid, bool, f64)> = Vec::new();
                    {
                        let mut acc = rt.accountability.write().unwrap();
                        for (sym, px) in &marks {
                            newly_resolved.extend(acc.resolve_due_detailed(sym, *px, now));
                        }
                    }
                    for (pred_id, hit, brier) in newly_resolved {
                        let outcome = if hit { "HIT" } else { "MISS" };
                        let _ = rt.store.resolve_prediction_in_db(pred_id, outcome, brier, None);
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
                    rt.persist_risk_state();
                }
            }));
        }

        handles
    }
}

#[cfg(test)]
mod runtime_wiring_tests {
    use super::*;

    fn dec(v: i64) -> Decimal {
        Decimal::new(v, 0)
    }

    #[test]
    fn shadow_gate_blocks_all_entry_families() {
        // Gate is strategy-agnostic: it sits before both virtual and
        // live execution, so legacy/pullback/momentum all block.
        assert_eq!(shadow_entry_block_reason(true), Some("SHADOW_MODE_ENTRY_BLOCKED"));
        assert_eq!(shadow_entry_block_reason(false), None);
    }

    #[test]
    fn scan_filter_blocks_tradfi_missing_spec_and_oversized_min_notional() {
        let cap = Decimal::new(808, 2); // Nano cap 8.08
        // SOXX-like: no spec while specs loaded -> not-signed/unknown.
        assert_eq!(scan_candidate_block_reason(None, true, false, cap), Some("CONTRACT_SPEC_MISSING"));
        // Specs not loaded yet (paper/bootstrap): do not block.
        assert_eq!(scan_candidate_block_reason(None, false, false, cap), None);
        let mut tradfi = ContractSpec::default_usdt_perp("SOXXUSDT");
        tradfi.requires_tradfi_agreement = true;
        assert_eq!(scan_candidate_block_reason(Some(&tradfi), true, false, cap), Some("TRADFI_AGREEMENT_REQUIRED"));
        assert_eq!(scan_candidate_block_reason(Some(&tradfi), true, true, cap), None);
        let mut big = ContractSpec::default_usdt_perp("BTCUSDT");
        big.min_notional = Decimal::new(100, 0);
        assert_eq!(scan_candidate_block_reason(Some(&big), true, false, cap), Some("MIN_NOTIONAL_EXCEEDS_TIER_CAP"));
        let ok = ContractSpec::default_usdt_perp("SUIUSDT");
        assert_eq!(scan_candidate_block_reason(Some(&ok), true, false, cap), None);
    }

    #[test]
    fn tradfi_gate_respects_config() {
        assert!(tradfi_scan_blocked(true, false));
        assert!(!tradfi_scan_blocked(true, true));
        assert!(!tradfi_scan_blocked(false, false));
        assert!(!tradfi_scan_blocked(false, true));
    }

    #[test]
    fn close_finalize_only_on_full_fill_or_flat_requery() {
        let lot = Decimal::new(1, 3);
        assert!(close_may_finalize(
            &evaluate_close(dec(10), dec(10), lot),
            None
        ));
        // Partial fill, exchange still open / unknown: never finalize.
        assert!(!close_may_finalize(
            &evaluate_close(dec(10), dec(4), lot),
            Some(false)
        ));
        assert!(!close_may_finalize(
            &evaluate_close(dec(10), dec(4), lot),
            None
        ));
        // Partial reported fill but flat re-query: finalize.
        assert!(close_may_finalize(
            &evaluate_close(dec(10), dec(4), lot),
            Some(true)
        ));
        // No fill never finalizes here, even if flat (reconciliation owns it).
        assert!(!close_may_finalize(
            &evaluate_close(dec(10), Decimal::ZERO, lot),
            Some(true)
        ));
        // Dust remainder within one lot counts as fully closed.
        assert!(close_may_finalize(
            &evaluate_close(dec(10), Decimal::new(9999, 3), lot),
            None
        ));
    }

    #[test]
    fn sl_reverts_on_replace_error_unless_new_sl_verified() {
        let old = Some("HSL_old".to_string());
        // Install failed: id unchanged -> revert to old price.
        assert_eq!(
            sl_price_after_replace_error(&old, &old, dec(90), dec(95)),
            dec(90)
        );
        // New SL verified, old-cancel failed: attempted price stands.
        assert_eq!(
            sl_price_after_replace_error(&old, &Some("HSL_new".into()), dec(90), dec(95)),
            dec(95)
        );
        // No id at all: revert.
        assert_eq!(
            sl_price_after_replace_error(&None, &None, dec(90), dec(95)),
            dec(90)
        );
    }

    #[test]
    fn bootstrap_merge_never_resets_anchors_to_balance() {
        let now = Utc::now();
        let mut anchors = domain::DrawdownAnchors::new(dec(1000), now);
        // Balance dropped to 700 (drawdown): peak/day/week stay at 1000.
        let (peak, day, week) = merge_bootstrap_anchors(&mut anchors, dec(700), now);
        assert_eq!(peak, dec(1000));
        assert_eq!(day, dec(1000));
        assert_eq!(week, dec(1000));
        // New high raises only the peak.
        let (peak, day, week) = merge_bootstrap_anchors(&mut anchors, dec(1200), now);
        assert_eq!(peak, dec(1200));
        assert_eq!(day, dec(1000));
        assert_eq!(week, dec(1000));
    }

    #[test]
    fn stage_multiplier_blocks_aligned_exhaustion_only() {
        use momentum::MomentumClass::*;
        assert!(stage_tournament_multiplier(Exhausted, true) < 0.5);
        assert_eq!(stage_tournament_multiplier(Exhausted, false), 1.0);
        assert!(stage_tournament_multiplier(Early, true) > 1.0);
        assert!(stage_tournament_multiplier(Established, true) > 1.0);
        assert!(stage_tournament_multiplier(None, true) < 1.0);
        assert_eq!(ranking_stage(Exhausted), RankingStage::Exhausted);
        assert_eq!(ranking_stage(None), RankingStage::Unknown);
    }

    #[test]
    fn evaluated_mix_guarantees_ignition_slots() {
        use momentum::discovery::Lane::*;
        let ranked: Vec<(String, momentum::discovery::Lane)> = vec![
            ("A".into(), Liquidity),
            ("B".into(), Liquidity),
            ("C".into(), Liquidity),
            ("D".into(), Liquidity),
            ("E".into(), Liquidity),
            ("F".into(), Liquidity),
            ("G".into(), Liquidity),
            ("H".into(), Liquidity),
            ("IGN1".into(), Ignition),
            ("IGN2".into(), Ignition),
        ];
        let mix = evaluated_mix_order(&ranked, 8, 2);
        assert_eq!(mix.len(), 8);
        assert!(mix.contains(&"IGN1".to_string()));
        assert!(mix.contains(&"IGN2".to_string()));
    }
}
