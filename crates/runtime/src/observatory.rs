use adaptive_learning::{AdaptiveLearningSummary, TradingSession};
use capital_management::CapitalTier;
use chrono::{DateTime, Utc};
use domain::{
    Candle, ContractSpec, LiquidationEvent, MarketRegime, OperationalMode, OrderBookSnapshot,
    Position, RiskHardLimits, Side, Symbol, TickTrade, TradeRecord,
};
use entry_intelligence::PendingPullbackSetup;
use opportunity::{BreadthRegime, BroadScanCandidate, MarketBreadthContext, RankedOpportunity};
use persistence::{
    DecisionLogRecord, ResearchRunRecord, StoredCounterfactual, StoredNotification, StoredOrder,
    StoredPrediction, StrategyProposalRecord,
};
use std::collections::HashMap;
use portfolio::PortfolioRiskSnapshot;
use quantitative::HmmRegimeProbs;
use reconciliation::ReconciliationReport;
use rust_decimal::Decimal;
use self_healing::HealingActionRecord;
use serde::{Deserialize, Serialize};
use strategy::SetupGrade;
use strategy_evolution::StrategyCandidateRecord;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{PerformanceSummary, SymbolFullAnalysis, SystemHealthReport};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PairwiseCorrEntry {
    pub symbol_a: Symbol,
    pub symbol_b: Symbol,
    pub stress_corr: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ScannerFunnelSummary {
    pub total_tickers_fetched: usize,
    pub excluded_stable_or_fiat: usize,
    pub excluded_non_trading: usize,
    pub excluded_unaffordable_notional: usize,
    pub excluded_low_volume_or_invalid: usize,
    pub excluded_dead_or_flat: usize,
    pub excluded_blowoff: usize,
    pub candidates_selected: usize,
    pub deep_pool_count: usize,
    pub skipped_quarantined: usize,
    pub skipped_tradfi: usize,
    pub skipped_size_infeasible: usize,
    pub ranked_opportunities: usize,
    pub cluster_deduplicated_count: usize,
    pub breadth: MarketBreadthContext,
    pub top_candidates: Vec<BroadScanCandidate>,
    pub ranked: Vec<RankedOpportunity>,
    pub pairwise_top_correlations: Vec<PairwiseCorrEntry>,
    pub cov_shrinkage_intensity: Option<f64>,
    pub cov_assets: Vec<String>,
    pub cov_matrix: Vec<Vec<f64>>,
    /// Number of symbols currently subscribed on the live Binance Futures combined WebSocket.
    #[serde(default)]
    pub ws_subscribed_symbols_count: usize,
    /// Number of departed deep-scan symbols retained in the 5-minute unsubscribe grace period.
    #[serde(default)]
    pub ws_grace_symbols_count: usize,
    /// Whether the live market-data WebSocket connection is currently healthy and connected.
    #[serde(default)]
    pub ws_connected: bool,
    /// Oldest candidate data age (ms) observed across the deep-scan pool at evaluation time.
    #[serde(default)]
    pub oldest_candidate_data_age_ms: Option<i64>,
    /// Number of REST symbol data refreshes executed in the rolling last 60 seconds.
    #[serde(default)]
    pub rest_refreshes_last_min: usize,
}

fn default_trace_source() -> String {
    "organic".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CandidatePipelineTrace {
    pub symbol: Symbol,
    /// `organic` for real candidates, `fixture` for the shadow
    /// fixture positive-control candidate (excluded from organic
    /// statistics).
    #[serde(default = "default_trace_source")]
    pub source: String,
    pub from_pullback_watchlist: bool,
    /// Exact stage where this symbol terminated or succeeded:
    /// `freshness` | `analysis` | `strategy` | `timing` | `decision` | `risk` | `shadow` | `execution` | `entered`
    pub terminal_stage: String,
    pub passed_freshness: bool,
    pub freshness_note: Option<String>,
    pub last_price: Option<f64>,
    pub regime: Option<MarketRegime>,
    pub hmm_probs: Option<HmmRegimeProbs>,
    pub preferred_side: Option<Side>,
    pub p_bullish: f64,
    pub p_sideways: f64,
    pub p_bearish: f64,
    pub confidence: f64,
    pub uncertainty: f64,
    pub matched_strategy: Option<String>,
    pub strategy_rationale: Option<String>,
    pub timing_verdict: Option<String>,
    pub timing_reason: Option<String>,
    pub decision_action: Option<String>,
    pub decision_reason_code: Option<String>,
    pub decision_explanation: Option<String>,
    pub fused_score: Option<f64>,
    pub estimated_rr: Option<Decimal>,
    pub risk_approved: Option<bool>,
    pub risk_rejection_reason: Option<String>,
    pub sizing_notional_usdt: Option<Decimal>,
    pub sizing_leverage: Option<Decimal>,
    pub sizing_risk_pct: Option<Decimal>,
    pub sizing_partial_mode: Option<String>,
    pub routing_mode: Option<String>,
    pub execution_outcome: Option<String>,
    /// True Fat-Tail Net Expected Value (`EV_R`) computed from Bayesian + Student-t First-Passage probabilities.
    #[serde(default)]
    pub net_ev_r: Option<f64>,
    /// Full-cycle Tournament Selection score (highest wins execution slot first).
    #[serde(default)]
    pub tournament_score: Option<f64>,
    /// Live Order Flow aggression imbalance `[-1, +1]` (awake via rotating Top-10 WS + aggTrades seed).
    #[serde(default)]
    pub aggression_imbalance: Option<f64>,
    /// Live 5m Open Interest delta (%) & residual alpha vs BTC (%).
    #[serde(default)]
    pub oi_delta_pct: Option<f64>,
    #[serde(default)]
    pub alpha_vs_btc_pct: Option<f64>,
    /// Setup quality grade (`grade_a` = 100% size, `grade_b` = 65% probe).
    #[serde(default)]
    pub setup_grade: Option<SetupGrade>,
    /// Objective multi-factor confluence score `[0, 100]`.
    #[serde(default)]
    pub confluence_score: Option<f64>,
    /// Number of distinct strategies agreeing on this side (`>= 2` = Multi-Strategy Consensus).
    #[serde(default)]
    pub consensus_count: Option<u8>,
}

/// One approved setup competing inside Full-Cycle Tournament Selection (Deep Quant v3/v4).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TournamentContenderSummary {
    pub rank: usize,
    pub symbol: Symbol,
    pub side: Side,
    pub strategy_id: String,
    #[serde(default)]
    pub setup_grade: SetupGrade,
    #[serde(default)]
    pub confluence_score: f64,
    #[serde(default = "default_contender_consensus")]
    pub consensus_count: u8,
    pub net_ev_r: f64,
    pub fused_score: f64,
    pub estimated_rr: Decimal,
    pub alpha_vs_btc_pct: f64,
    pub aggression_imbalance: f64,
    pub oi_delta_pct: f64,
    pub funding_rate_bps: f64,
    pub session_weight: f64,
    pub symbol_weight: f64,
    pub tournament_score: f64,
    pub selected: bool,
    pub outcome: String,
}

fn default_contender_consensus() -> u8 {
    1
}

/// Summary of Full-Cycle Tournament Selection explaining WHY the #1 setup beat runner-ups.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct TournamentSummary {
    pub active_session: Option<TradingSession>,
    pub contenders_count: usize,
    pub winner_symbol: Option<Symbol>,
    pub winner_side: Option<Side>,
    pub winner_strategy: Option<String>,
    pub winner_ev_r: Option<f64>,
    pub runner_up_ev_r: Option<f64>,
    pub rationale: String,
    pub contenders: Vec<TournamentContenderSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PipelineCycleTrace {
    pub cycle_id: u64,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub paused_by_resource_guardian: bool,
    pub operational_mode: OperationalMode,
    pub capital_tier: CapitalTier,
    pub equity_usdt: Decimal,
    pub funnel: ScannerFunnelSummary,
    pub evaluations: Vec<CandidatePipelineTrace>,
    pub pullback_watchlist_count: usize,
    pub entries_executed: usize,
    pub shadow_signals: usize,
    /// Full-cycle Tournament Selection breakdown (Deep Quant v3).
    #[serde(default)]
    pub tournament: Option<TournamentSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PipelineCycleSummary {
    pub cycle_id: u64,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub total_tickers: usize,
    pub candidates_selected: usize,
    pub deep_pool_count: usize,
    pub ranked_count: usize,
    pub evaluated_count: usize,
    pub entries_executed: usize,
    pub shadow_signals: usize,
    pub paused_by_resource_guardian: bool,
    pub operational_mode: OperationalMode,
    pub breadth_regime: BreadthRegime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LiveEventFeedItem {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub category: String,
    pub severity: String,
    pub symbol: Option<Symbol>,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SymbolStatusSummary {
    pub symbol: Symbol,
    pub last_price: Option<Decimal>,
    pub regime: Option<MarketRegime>,
    pub preferred_side: Option<Side>,
    pub confidence: f64,
    pub uncertainty: f64,
    pub spread_bps: f64,
    pub funding_rate_bps: f64,
    pub short_squeeze_score: f64,
    pub long_squeeze_score: f64,
    #[serde(default)]
    pub aggression_imbalance: f64,
    #[serde(default)]
    pub smart_money_proxy_score: f64,
    #[serde(default)]
    pub oi_delta_pct: f64,
    #[serde(default)]
    pub hawkes_liq_intensity: f64,
    #[serde(default)]
    pub alpha_vs_btc_pct: f64,
    #[serde(default = "default_beta_one")]
    pub beta_to_btc: f64,
    #[serde(default)]
    pub rsi_14: f64,
    pub quarantined: bool,
    pub quarantine_reason: Option<String>,
    pub has_open_position: bool,
    pub in_pullback_watchlist: bool,
    pub last_update_utc: DateTime<Utc>,
}

fn default_beta_one() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolChartPayload {
    pub symbol: Symbol,
    pub candles_5m: Vec<Candle>,
    pub candles_1h: Vec<Candle>,
    pub order_book: Option<OrderBookSnapshot>,
    pub recent_trades: Vec<TickTrade>,
    pub recent_liquidations: Vec<LiquidationEvent>,
    pub analysis: SymbolFullAnalysis,
    pub active_position: Option<Position>,
    pub pending_pullback: Option<PendingPullbackSetup>,
    pub contract_spec: Option<ContractSpec>,
    pub quarantined: bool,
    pub quarantine_reason: Option<String>,
    pub last_update_utc: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActiveCooldownSummary {
    pub symbol: Symbol,
    pub expires_at: DateTime<Utc>,
    pub remaining_secs: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PositionLiveMeta {
    pub symbol: Symbol,
    pub mark_price: Decimal,
    pub unrealized_pnl_usdt: Decimal,
    pub unrealized_roe_pct: Decimal,
    pub unrealized_r: Decimal,
    pub notional_usdt: Decimal,
    pub margin_used_usdt: Decimal,
    pub estimated_liquidation_price: Decimal,
    pub liquidation_distance_pct: Decimal,
    pub funding_rate_bps: f64,
    pub next_funding_time: Option<DateTime<Utc>>,
    pub estimated_next_funding_usdt: Decimal,
    pub hold_elapsed_secs: i64,
    pub hold_max_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActiveConfigSummary {
    pub execution_mode: domain::ExecutionMode,
    pub testnet: bool,
    pub scan_interval_ms: u64,
    pub position_guardian_interval_ms: u64,
    pub reconciliation_interval_secs: u64,
    pub max_uncertainty_for_entry: f64,
    pub min_net_rr_ratio: Decimal,
    pub max_risk_per_trade_pct: Decimal,
    pub max_leverage_hard_cap: Decimal,
    pub min_24h_quote_volume_usdt: Decimal,
    pub max_spread_bps: Decimal,
    pub universe: Vec<String>,
    pub telegram_configured: bool,
    pub webhook_configured: bool,
}

/// The small part of the snapshot that the phone app polls every few seconds.
#[derive(Debug, Clone, Serialize)]
pub struct PulseView {
    pub server_time_utc: DateTime<Utc>,
    pub uptime_secs: u64,
    pub execution_mode: domain::ExecutionMode,
    pub testnet: bool,
    pub operational_mode: domain::OperationalMode,
    pub healthy: bool,
    pub kill_switch_active: bool,
    pub clock_healthy: bool,
    pub storage_ok: bool,
    pub ws_connected: bool,
    pub exchange_latency_ms: u64,
    pub cpu_pct: f64,
    pub ram_pct: f64,
    pub process_ram_mb: u64,
    pub portfolio: PortfolioRiskSnapshot,
    pub risk_limits: RiskHardLimits,
    pub total_trades: usize,
    pub wins: usize,
    pub losses: usize,
    pub total_net_pnl_usdt: Decimal,
    pub total_fees_usdt: Decimal,
    pub avg_r_multiple: f64,
    pub positions: Vec<PulsePosition>,
    pub cooldowns: Vec<ActiveCooldownSummary>,
    pub feed: Vec<LiveEventFeedItem>,
    pub insufficient_capital_note: Option<String>,
    /// Absent when the bot runs without the learned ranker.
    pub ranking: Option<crate::trend_ranker::RankingView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PulsePosition {
    #[serde(flatten)]
    pub live: PositionLiveMeta,
    pub position_id: Uuid,
    pub side: Side,
    pub strategy_id: String,
    pub entry_price: Decimal,
    pub quantity: Decimal,
    pub leverage: Decimal,
    pub hard_sl: Decimal,
    pub active_sl: Decimal,
    /// A stop order is resting on the exchange itself.
    pub stop_on_exchange: bool,
    pub mfe_r: Decimal,
    pub rationale: String,
    pub opened_at: DateTime<Utc>,
}

/// One finished trade without its research details.
#[derive(Debug, Clone, Serialize)]
pub struct PulseTrade {
    pub trade_id: Uuid,
    pub symbol: Symbol,
    pub side: Side,
    pub entry_price: Decimal,
    pub first_stop: Option<Decimal>,
    pub exit_price: Decimal,
    pub leverage: Decimal,
    pub exit_reason: domain::ExitMechanism,
    pub net_pnl: Decimal,
    pub fees: Decimal,
    pub funding: Decimal,
    pub r_multiple: Decimal,
    pub mfe_r: Decimal,
    pub duration_secs: i64,
    pub opened_at: DateTime<Utc>,
    pub closed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ObservatorySnapshot {
    pub health: SystemHealthReport,
    pub portfolio: PortfolioRiskSnapshot,
    pub risk_limits: RiskHardLimits,
    pub performance: PerformanceSummary,
    pub learning: AdaptiveLearningSummary,
    pub strategy_candidates: Vec<StrategyCandidateRecord>,
    pub strategy_proposals: Vec<StrategyProposalRecord>,
    pub active_positions: Vec<Position>,
    pub position_live_meta: HashMap<String, PositionLiveMeta>,
    pub pullback_watchlist: Vec<PendingPullbackSetup>,
    pub latest_cycle: Option<PipelineCycleTrace>,
    pub recent_cycles: Vec<PipelineCycleSummary>,
    pub recent_decisions: Vec<DecisionLogRecord>,
    pub recent_trades: Vec<TradeRecord>,
    pub recent_counterfactuals: Vec<StoredCounterfactual>,
    pub recent_orders: Vec<StoredOrder>,
    pub recent_notifications: Vec<StoredNotification>,
    pub recent_predictions: Vec<StoredPrediction>,
    pub research_runs: Vec<ResearchRunRecord>,
    pub last_reconciliation: Option<ReconciliationReport>,
    pub recent_healing: Vec<HealingActionRecord>,
    pub live_feed: Vec<LiveEventFeedItem>,
    pub tracked_symbols: Vec<SymbolStatusSummary>,
    pub active_cooldowns: Vec<ActiveCooldownSummary>,
    pub active_ws_streams: Vec<String>,
    /// Whether the Binance Futures public market WebSocket stream is connected.
    #[serde(default)]
    pub ws_connected: bool,
    /// Count of symbols held in the 5-minute WS unsubscribe grace period.
    #[serde(default)]
    pub ws_grace_symbols_count: usize,
    /// Oldest candidate data age (ms) across active deep-scan candidates.
    #[serde(default)]
    pub oldest_candidate_data_age_ms: Option<i64>,
    /// Number of REST symbol refreshes performed in the rolling last 60 seconds.
    #[serde(default)]
    pub rest_refreshes_last_min: usize,
    /// Current UTC trading session (`Asia` / `London` / `NewYork` / `LowLiq`).
    pub active_session: TradingSession,
    pub active_config: ActiveConfigSummary,
    pub rate_limit_used_weight: u32,
    pub rate_limit_max_weight: u32,
    pub clock_drift_ms: i64,
    pub engine_uptime_secs: u64,
    pub insufficient_capital_floor: bool,
    pub insufficient_capital_note: Option<String>,
    pub ws_fast_path_wakeups: u64,
    /// Task B3 honest telemetry: stale/min-notional aborts per symbol (1h), active cooldowns, oldest setup age.
    #[serde(default)]
    pub setup_guard: crate::setup_guard::SetupGuardTelemetry,
    /// Task B5 shadow-only telemetry: re-entry sequence (6h window) & realized outcomes. Never blocks!
    #[serde(default)]
    pub reentry_shadow: crate::setup_guard::ReentryShadowSummary,
    pub server_time_utc: DateTime<Utc>,
}
