export type Side = 'LONG' | 'SHORT';
export type ExecutionMode = 'paper' | 'shadow' | 'live';
export type OperationalMode =
  | 'opportunity'
  | 'selective'
  | 'defensive'
  | 'capital_preservation'
  | 'emergency'
  | 'recovery'
  | 'observation';
export type MarketRegime = 'trending' | 'sideways' | 'volatile' | 'transition';
export type SetupGrade = 'grade_a' | 'grade_b';
export type TradingSession = 'asia' | 'london' | 'new_york' | 'low_liq';
export type BreadthRegime =
  | 'risk_on_broad'
  | 'selective_rotation'
  | 'btc_dominance'
  | 'risk_off_stress';
export type CapitalTier =
  | 'nano'
  | 'micro'
  | 'mini'
  | 'small'
  | 'standard'
  | 'institutional';
export type LifecycleStage =
  | 'pre_entry'
  | 'entry_timing'
  | 'execution'
  | 'post_entry'
  | 'pre_tp'
  | 'at_tp'
  | 'post_tp'
  | 'pre_sl'
  | 'exit'
  | 'post_exit'
  | 'post_trade';

export interface TailscaleViewerInfo {
  network: string;
  peer_ip: string;
  tailscale_user: string | null;
  tailscale_node: string | null;
  read_only_core: boolean;
}

export interface ObservatoryEnvelope<T> {
  viewer: TailscaleViewerInfo;
  data: T;
}

export interface HmmRegimeProbs {
  p_trending: number;
  p_sideways: number;
  p_high_vol_shock: number;
  state_entropy: number;
}

export interface ScenarioDistribution {
  bullish_continuation: number;
  sideways_consolidation: number;
  bearish_reversal: number;
}

export interface AdaptiveCapitalProfile {
  tier: CapitalTier;
  equity_usdt: string;
  effective_max_risk_per_trade_pct: string;
  effective_max_leverage: string;
  effective_max_open_positions: number;
  effective_max_portfolio_exposure_pct: string;
  effective_margin_reserve_pct: string;
  max_affordable_notional_usdt: string;
  default_partial_exit_mode: string;
  summary: string;
}

export interface ResourceSnapshot {
  cpu_usage_pct: number;
  total_ram_mb: number;
  used_ram_mb: number;
  process_ram_mb: number;
  ram_usage_pct: number;
  disk_free_gb: number;
  disk_used_gb: number;
  pressure: 'normal' | 'elevated' | 'critical';
  storage_critical: boolean;
  captured_at: string;
}

export interface MetricsSnapshot {
  market_events_processed: number;
  ws_reconnects: number;
  api_errors: number;
  stale_guard_aborts?: number;
  min_notional_rejects?: number;
  guardian_stale_mark_total?: number;
  mfe_drift_alarms_total?: number;
  tp1_verification_failures?: number;
  orders_submitted: number;
  orders_rejected: number;
  duplicate_orders_blocked: number;
  sl_rejections_recovered: number;
  stale_data_quarantines: number;
  reconciliations_run: number;
  mismatches_resolved: number;
  last_event_latency_us: number;
  max_event_latency_us: number;
  captured_at: string;
}

export interface SystemHealthReport {
  healthy: boolean;
  engine_name: string;
  execution_mode: ExecutionMode;
  operational_mode: OperationalMode;
  exchange_name: string;
  kill_switch_active: boolean;
  sqlite_ok: boolean;
  clock_healthy: boolean;
  exchange_latency_ms: number;
  resources: ResourceSnapshot;
  metrics: MetricsSnapshot;
  open_positions: number;
  capital_profile: AdaptiveCapitalProfile;
  ai_dependency: string;
  ai_token_cost: number;
}

export interface PortfolioRiskSnapshot {
  equity_usdt: string;
  available_margin_usdt: string;
  peak_equity_usdt: string;
  total_unrealized_pnl: string;
  total_notional_exposure_usdt: string;
  exposure_pct_of_equity: string;
  open_positions_count: number;
  daily_drawdown_pct: string;
  weekly_drawdown_pct: string;
  total_drawdown_pct: string;
  consecutive_losses: number;
  trades_today: number;
  long_exposure_usdt: string;
  short_exposure_usdt: string;
  portfolio_vol_bar_pct: number;
  captured_at: string;
}

export interface RiskHardLimits {
  max_risk_per_trade_pct: string;
  max_daily_drawdown_pct: string;
  max_weekly_drawdown_pct: string;
  max_total_drawdown_pct: string;
  max_leverage_hard_cap: string;
  min_leverage_policy: string;
  max_open_positions: number;
  max_portfolio_exposure_pct: string;
  mandatory_margin_reserve_pct: string;
  max_correlated_exposure_pct: string;
  correlation_threshold: number;
  max_trades_per_day: number;
  losing_streak_defensive_threshold: number;
  losing_streak_preservation_threshold: number;
  max_uncertainty_for_entry: number;
  min_net_rr_ratio: string;
  signal_half_life_secs: number;
  kill_switch_enabled: boolean;
}

export interface CalibrationBin {
  bucket_low: number;
  bucket_high: number;
  count: number;
  mean_predicted: number;
  empirical_rate: number;
  calibration_gap: number;
}

export interface ContextCalibrationSummary {
  regime: MarketRegime;
  side: Side;
  sample_count: number;
  directional_accuracy: number;
  brier_score: number;
  calibration_multiplier: number;
}

export interface AccountabilityReport {
  total_logged: number;
  total_resolved: number;
  directional_accuracy: number;
  brier_score: number;
  overconfidence_detected: boolean;
  calibration_multiplier: number;
  calibration_bins: CalibrationBin[];
  context_calibrations?: ContextCalibrationSummary[];
}

export interface PerformanceSummary {
  total_trades: number;
  wins: number;
  losses: number;
  win_rate: number;
  total_net_pnl_usdt: string;
  total_fees_usdt: string;
  total_funding_usdt: string;
  avg_r_multiple: number;
  profit_factor: number | null;
  profit_factor_status: string;
  accountability: AccountabilityReport;
}

export interface StrategyRegimeStats {
  strategy_id: string;
  regime: MarketRegime;
  total_trades: number;
  wins: number;
  win_rate: number;
  gross_profit_r: number;
  gross_loss_r: number;
  profit_factor: number;
  net_expectancy_r: number;
  avg_mfe_r: number;
  avg_mae_r: number;
  rolling_recent_expectancy_r: number;
  performance_weight: number;
  suspended_due_to_decay: boolean;
}

export interface SessionEdgeStat {
  session: TradingSession;
  label: string;
  total_trades: number;
  win_rate: number;
  net_expectancy_r: number;
  empirical_weight: number;
}

export interface SymbolEdgeStat {
  symbol: string;
  total_trades: number;
  win_rate: number;
  net_expectancy_r: number;
  empirical_weight: number;
}

export interface SelfTuningState {
  trailing_atr_delta: number;
  runner_promo_cont_delta: number;
  counterfactuals_analyzed: number;
  avg_regret_r: number;
  early_exit_rate: number;
  giveback_rate: number;
  last_adjustment_note: string;
}

export interface AdaptiveLearningSummary {
  total_trades_learned: number;
  strategy_stats: StrategyRegimeStats[];
  suspended_strategies: string[];
  missed_opportunities_count: number;
  avg_missed_r: number;
  key_lessons: string[];
  session_stats?: SessionEdgeStat[];
  symbol_stats?: SymbolEdgeStat[];
  self_tuning?: SelfTuningState;
}

export interface StrategyCandidateRecord {
  strategy_id: string;
  version: number;
  allowed_regimes: MarketRegime[];
  params: {
    sl_atr_multiplier: number;
    min_confidence: number;
    max_z_overextension: number;
    min_momentum: number;
    max_hold_secs: number;
  };
  stage: string;
  oos_trades: number;
  oos_expectancy_r: number;
  oos_profit_factor: number;
  oos_max_drawdown_pct: number;
  shadow_trades: number;
  shadow_expectancy_r: number;
  live_expectancy_r: number;
  is_seed_baseline?: boolean;
  rejection_reason: string | null;
  updated_at: string;
}

export interface StrategyProposalRecord {
  proposal_id: string;
  strategy_id: string;
  target_version: number;
  requested_by: string;
  rationale: string;
  status: string;
  created_at: string;
}

export interface TpPlan {
  tp1_price: string;
  tp1_close_pct: string;
  tp1_first_passage_prob: number;
  tp2_price: string;
  tp2_close_pct: string;
  tp2_first_passage_prob: number;
  tp3_price: string;
  tp3_close_pct: string;
  tp3_first_passage_prob: number;
  expected_rr: string;
}

export interface TradeThesis {
  thesis_id: string;
  strategy_id: string;
  regime_at_entry: MarketRegime;
  rationale: string;
  structural_invalidation_price: string;
  min_momentum_score: number;
  min_order_flow_alignment: number;
  max_hold_secs: number;
  created_at: string;
  current_health: 'intact' | 'weakening' | 'invalidated';
  invalidation_reasons: string[];
}

export interface Position {
  position_id: string;
  symbol: string;
  side: Side;
  stage: LifecycleStage;
  strategy_id: string;
  entry_price: string;
  quantity: string;
  remaining_quantity: string;
  leverage: string;
  hard_sl: string;
  active_sl: string;
  tp_plan: TpPlan;
  tp1_hit: boolean;
  tp2_hit: boolean;
  windfall_harvested: boolean;
  peak_unrealized_pnl: string;
  mfe_r: string;
  mae_r: string;
  realized_pnl: string;
  fees_paid: string;
  funding_paid: string;
  exchange_sl_order_id: string | null;
  exchange_tp1_order_id?: string | null;
  tp_unprotected?: boolean;
  tp1_exchange_status?: string | null;
  reentry_seq_6h?: number;
  exchange_tp_ceiling_order_id: string | null;
  thesis: TradeThesis;
  opened_at: string;
  updated_at: string;
  closed_at: string | null;
}

export interface PendingPullbackSetup {
  setup_id: string;
  symbol: string;
  side: Side;
  strategy_id: string;
  regime: MarketRegime;
  trigger_price: string;
  hard_sl: string;
  confidence_0_100: number;
  max_hold_secs: number;
  max_z_overextension: number;
  created_at: string;
  expires_at: string;
  rationale: string;
}

export interface MarketBreadthContext {
  btc_change_pct_24h: number;
  btc_range_pct_24h: number;
  btc_stress_active: boolean;
  liquid_universe_count: number;
  advancing_pct: number;
  outperforming_btc_pct: number;
  breadth_regime: BreadthRegime;
}

export interface BroadScanCandidate {
  symbol: string;
  last_price: string;
  price_change_pct_24h: number;
  quote_volume_24h: string;
  relative_strength_vs_btc: number;
  volume_to_range_efficiency: number;
  broad_activity_score: number;
}

export interface RankedOpportunity {
  symbol: string;
  side: Side;
  regime: MarketRegime;
  calibrated_win_prob: number;
  expected_net_return_r: number;
  estimated_cost_bps: number;
  correlation_penalty: number;
  liquidity_quality_0_100: number;
  relative_strength_vs_btc: number;
  beta_to_btc?: number;
  idiosyncratic_alpha_pct?: number;
  breadth_regime: BreadthRegime;
  cluster_deduplicated: boolean;
  opportunity_cost_score: number;
  rationale: string;
}

export interface PairwiseCorrEntry {
  symbol_a: string;
  symbol_b: string;
  stress_corr: number;
}

export interface ScannerFunnelSummary {
  total_tickers_fetched: number;
  excluded_stable_or_fiat: number;
  excluded_non_trading: number;
  excluded_unaffordable_notional: number;
  excluded_low_volume_or_invalid: number;
  excluded_dead_or_flat: number;
  excluded_blowoff: number;
  candidates_selected: number;
  deep_pool_count: number;
  skipped_quarantined: number;
  skipped_tradfi: number;
  skipped_size_infeasible: number;
  ranked_opportunities: number;
  cluster_deduplicated_count: number;
  breadth: MarketBreadthContext;
  top_candidates: BroadScanCandidate[];
  ranked: RankedOpportunity[];
  pairwise_top_correlations: PairwiseCorrEntry[];
  cov_shrinkage_intensity: number | null;
  cov_assets: string[];
  cov_matrix: number[][];
  ws_subscribed_symbols_count?: number;
  ws_grace_symbols_count?: number;
  ws_connected?: boolean;
  oldest_candidate_data_age_ms?: number | null;
  rest_refreshes_last_min?: number;
}

export interface CandidatePipelineTrace {
  symbol: string;
  from_pullback_watchlist: boolean;
  terminal_stage:
    | 'freshness'
    | 'analysis'
    | 'strategy'
    | 'timing'
    | 'decision'
    | 'risk'
    | 'shadow'
    | 'execution'
    | 'entered'
    | string;
  passed_freshness: boolean;
  freshness_note: string | null;
  last_price: number | null;
  regime: MarketRegime | null;
  hmm_probs: HmmRegimeProbs | null;
  preferred_side: Side | null;
  p_bullish: number;
  p_sideways: number;
  p_bearish: number;
  confidence: number;
  uncertainty: number;
  matched_strategy: string | null;
  strategy_rationale: string | null;
  timing_verdict: string | null;
  timing_reason: string | null;
  decision_action: string | null;
  decision_reason_code: string | null;
  decision_explanation: string | null;
  fused_score: number | null;
  estimated_rr: string | null;
  risk_approved: boolean | null;
  risk_rejection_reason: string | null;
  sizing_notional_usdt: string | null;
  sizing_leverage: string | null;
  sizing_risk_pct: string | null;
  sizing_partial_mode: string | null;
  routing_mode: string | null;
  execution_outcome: string | null;
  net_ev_r?: number | null;
  tournament_score?: number | null;
  aggression_imbalance?: number | null;
  oi_delta_pct?: number | null;
  alpha_vs_btc_pct?: number | null;
  setup_grade?: SetupGrade | null;
  confluence_score?: number | null;
  consensus_count?: number | null;
}

export interface TournamentContenderSummary {
  rank: number;
  symbol: string;
  side: Side;
  strategy_id: string;
  setup_grade?: SetupGrade;
  confluence_score?: number;
  consensus_count?: number;
  net_ev_r: number;
  fused_score: number;
  estimated_rr: string;
  alpha_vs_btc_pct: number;
  aggression_imbalance: number;
  oi_delta_pct: number;
  funding_rate_bps: number;
  session_weight: number;
  symbol_weight: number;
  tournament_score: number;
  selected: boolean;
  outcome: string;
}

export interface TournamentSummary {
  active_session: TradingSession | null;
  contenders_count: number;
  winner_symbol: string | null;
  winner_side: Side | null;
  winner_strategy: string | null;
  winner_ev_r: number | null;
  runner_up_ev_r: number | null;
  rationale: string;
  contenders: TournamentContenderSummary[];
}

export interface PipelineCycleTrace {
  cycle_id: number;
  started_at: string;
  duration_ms: number;
  paused_by_resource_guardian: boolean;
  operational_mode: OperationalMode;
  capital_tier: CapitalTier;
  equity_usdt: string;
  funnel: ScannerFunnelSummary;
  evaluations: CandidatePipelineTrace[];
  pullback_watchlist_count: number;
  entries_executed: number;
  shadow_signals: number;
  tournament?: TournamentSummary | null;
}

export interface PipelineCycleSummary {
  cycle_id: number;
  started_at: string;
  duration_ms: number;
  total_tickers: number;
  candidates_selected: number;
  deep_pool_count: number;
  ranked_count: number;
  evaluated_count: number;
  entries_executed: number;
  shadow_signals: number;
  paused_by_resource_guardian: boolean;
  operational_mode: OperationalMode;
  breadth_regime: BreadthRegime;
}

export interface DecisionLogRecord {
  decision_id: string;
  symbol: string;
  action: string;
  reason_code: string;
  explanation: string;
  evidence_json: Record<string, unknown>;
  created_at: string;
}

export interface TradeRecord {
  trade_id: string;
  position_id: string;
  symbol: string;
  side: Side;
  strategy_id: string;
  regime: MarketRegime;
  entry_price: string;
  final_exit_price: string;
  quantity: string;
  leverage: string;
  tp_source: string;
  exit_reason: string;
  gross_pnl: string;
  fees: string;
  funding: string;
  slippage_cost: string;
  net_pnl: string;
  net_pnl_pct: string;
  r_multiple: string;
  mfe_r: string;
  mae_r: string;
  duration_secs: number;
  partial_summary: string;
  attribution: Record<string, unknown>;
  opened_at: string;
  closed_at: string;
}

export interface StoredCounterfactual {
  cf_id: string;
  trade_id: string;
  symbol: string;
  actual_net_r: number;
  tp1_full_r: number;
  tp2_full_r: number;
  trailing_only_r: number;
  hold_tp3_r: number;
  no_trade_r: number;
  best_alternative: string;
  regret_r: number;
  created_at: string;
}

export interface StoredOrder {
  client_order_id: string;
  idempotency_key: string;
  exchange_order_id: string | null;
  position_id: string | null;
  symbol: string;
  side: string;
  order_type: string;
  reduce_only: boolean;
  price: string | null;
  stop_price: string | null;
  quantity: string;
  filled_quantity: string;
  avg_fill_price: string | null;
  fee: string;
  status: string;
  created_at: string;
  updated_at: string;
}

export interface StoredNotification {
  notification_id: string;
  kind: string;
  symbol: string;
  position_id: string | null;
  body: string;
  created_at: string;
}

export interface ReconciliationReport {
  reconciled: boolean;
  local_positions_loaded: number;
  exchange_positions_found: number;
  quantity_mismatches_fixed: number;
  orphan_exchange_positions_adopted: number;
  stale_local_positions_closed: number;
  missing_sl_restored: number;
  duplicate_orders_canceled: number;
  actions: string[];
  closed_trades: TradeRecord[];
  executed_at: string;
}

export interface HealingActionRecord {
  trigger: string;
  action_taken: string;
  resulting_mode: OperationalMode;
  resolved: boolean;
  at: string;
}

export interface LiveEventFeedItem {
  seq: number;
  timestamp: string;
  category: string;
  severity: 'info' | 'success' | 'warn' | 'danger' | string;
  symbol: string | null;
  title: string;
  detail: string;
}

export interface SymbolStatusSummary {
  symbol: string;
  last_price: string | null;
  regime: MarketRegime | null;
  preferred_side: Side | null;
  confidence: number;
  uncertainty: number;
  spread_bps: number;
  funding_rate_bps: number;
  short_squeeze_score: number;
  long_squeeze_score: number;
  aggression_imbalance?: number;
  smart_money_proxy_score?: number;
  oi_delta_pct?: number;
  hawkes_liq_intensity?: number;
  alpha_vs_btc_pct?: number;
  beta_to_btc?: number;
  rsi_14?: number;
  quarantined: boolean;
  quarantine_reason: string | null;
  has_open_position: boolean;
  in_pullback_watchlist: boolean;
  last_update_utc: string;
}

export interface ActiveCooldownSummary {
  symbol: string;
  expires_at: string;
  remaining_secs: number;
  reason: string;
}

export interface PositionLiveMeta {
  symbol: string;
  mark_price: string;
  unrealized_pnl_usdt: string;
  unrealized_roe_pct: string;
  unrealized_r: string;
  notional_usdt: string;
  margin_used_usdt: string;
  estimated_liquidation_price: string;
  liquidation_distance_pct: string;
  funding_rate_bps: number;
  next_funding_time: string | null;
  estimated_next_funding_usdt: string;
  hold_elapsed_secs: number;
  hold_max_secs: number;
}

export interface ActiveConfigSummary {
  execution_mode: ExecutionMode;
  testnet: boolean;
  scan_interval_ms: number;
  position_guardian_interval_ms: number;
  reconciliation_interval_secs: number;
  max_uncertainty_for_entry: number;
  min_net_rr_ratio: string;
  max_risk_per_trade_pct: string;
  max_leverage_hard_cap: string;
  min_24h_quote_volume_usdt: string;
  max_spread_bps: string;
  universe: string[];
  telegram_configured: boolean;
  webhook_configured: boolean;
}

export interface StoredPrediction {
  prediction_id: string;
  symbol: string;
  strategy_id: string | null;
  regime: MarketRegime;
  predicted_direction: string;
  p_bullish: number;
  p_sideways: number;
  p_bearish: number;
  confidence: number;
  uncertainty: number;
  horizon_secs: number;
  entry_ref_price: string;
  created_at: string;
  resolved_at: string | null;
  actual_outcome: string | null;
  brier_score: number | null;
  realized_r: number | null;
}

export interface ResearchRunRecord {
  run_id: string;
  symbol: string;
  data_source: string;
  bars_loaded: number;
  folds: number;
  total_oos_trades: number;
  oos_expectancy_r: number;
  deflated_sharpe: number;
  max_drawdown_pct: number;
  verdict: string;
  summary_json: unknown;
  created_at: string;
}

export interface EngineRealtimeEvent {
  id: string;
  kind: string;
  symbol: string;
  at: string;
}

export interface ObservatorySnapshot {
  health: SystemHealthReport;
  portfolio: PortfolioRiskSnapshot;
  risk_limits: RiskHardLimits;
  performance: PerformanceSummary;
  learning: AdaptiveLearningSummary;
  strategy_candidates: StrategyCandidateRecord[];
  strategy_proposals: StrategyProposalRecord[];
  active_positions: Position[];
  position_live_meta?: Record<string, PositionLiveMeta>;
  pullback_watchlist: PendingPullbackSetup[];
  latest_cycle: PipelineCycleTrace | null;
  recent_cycles: PipelineCycleSummary[];
  recent_decisions: DecisionLogRecord[];
  recent_trades: TradeRecord[];
  recent_counterfactuals: StoredCounterfactual[];
  recent_orders: StoredOrder[];
  recent_notifications: StoredNotification[];
  recent_predictions?: StoredPrediction[];
  research_runs?: ResearchRunRecord[];
  last_reconciliation: ReconciliationReport | null;
  recent_healing: HealingActionRecord[];
  live_feed: LiveEventFeedItem[];
  tracked_symbols: SymbolStatusSummary[];
  active_cooldowns?: ActiveCooldownSummary[];
  active_ws_streams?: string[];
  ws_connected?: boolean;
  ws_grace_symbols_count?: number;
  oldest_candidate_data_age_ms?: number | null;
  rest_refreshes_last_min?: number;
  active_session?: TradingSession;
  active_config?: ActiveConfigSummary;
  rate_limit_used_weight?: number;
  rate_limit_max_weight?: number;
  clock_drift_ms?: number;
  engine_uptime_secs?: number;
  insufficient_capital_floor?: boolean;
  insufficient_capital_note?: string | null;
  ws_fast_path_wakeups: number;
  server_time_utc: string;
}

export interface Candle {
  symbol: string;
  timeframe: string;
  open_time: string;
  close_time: string;
  open: string;
  high: string;
  low: string;
  close: string;
  volume: string;
  quote_volume: string;
  trades: number;
  is_closed: boolean;
}

export interface OrderBookLevel {
  price: string;
  quantity: string;
}

export interface OrderBookSnapshot {
  symbol: string;
  last_update_id: number;
  bids: OrderBookLevel[];
  asks: OrderBookLevel[];
  timestamp: string;
}

export interface TickTrade {
  symbol: string;
  trade_id: number;
  price: string;
  quantity: string;
  buyer_is_maker: boolean;
  timestamp: string;
}

export interface LiquidationEvent {
  symbol: string;
  side: string;
  price: string;
  quantity: string;
  notional_usdt: string;
  timestamp: string;
}

export interface SymbolFullAnalysis {
  symbol: string;
  features: {
    last_price: number;
    kalman_level: number;
    kalman_velocity: number;
    regression_slope: number;
    regression_r2: number;
    ewma_volatility: number;
    atr: number;
    atr_pct: number;
    atr_percentile: number;
    bb_width_percentile: number;
    parkinson_volatility: number;
    hurst_exponent: number;
    adx: number;
    shannon_entropy: number;
    cusum_score: number;
    page_hinkley_triggered: boolean;
    return_q10: number;
    return_q50: number;
    return_q90: number;
    z_score_from_kalman: number;
    session_vwap: number;
    vwap_distance_atr: number;
    relative_volume_rvol: number;
    ou_half_life_bars: number | null;
    garch_volatility: number;
    yang_zhang_volatility: number;
    student_t_df: number;
    hmm_probs: HmmRegimeProbs;
  };
  structure: {
    bias: string;
    nearest_support: string;
    nearest_resistance: string;
    bos_bullish: boolean;
    bos_bearish: boolean;
    choch_bullish: boolean;
    choch_bearish: boolean;
    bull_trap_detected: boolean;
    bear_trap_detected: boolean;
    breakout_validated: boolean;
    momentum_score: number;
    momentum_exhaustion: number;
    mtf_aligned_long: boolean;
    mtf_aligned_short: boolean;
    mtf_15m_bias?: string;
    htf_1h_bias?: string;
    ssl_sweep_reclaim?: boolean;
    bsl_sweep_reclaim?: boolean;
    price_in_bullish_fvg?: boolean;
    price_in_bearish_fvg?: boolean;
    rsi_14?: number;
    bullish_regular_divergence?: boolean;
    bearish_regular_divergence?: boolean;
    bullish_hidden_divergence?: boolean;
    bearish_hidden_divergence?: boolean;
  };
  order_flow: {
    cvd: number;
    buy_volume: number;
    sell_volume: number;
    aggression_imbalance: number;
    ofi: number;
    microprice: number;
    absorption_detected: boolean;
    smart_money_proxy_score: number;
    whale_trade_count: number;
    anomaly_hypothesis_flag: boolean;
    anomaly_note: string | null;
  };
  derivatives: {
    driver: string;
    explanation: string;
    oi_delta_pct: number;
    funding_rate_bps: number;
    annualized_funding_pct: number;
    extreme_funding_flag: boolean;
    crowding_side: Side | null;
    short_squeeze_score: number;
    long_squeeze_score: number;
    basis_bps: number;
    recent_liq_buy_usdt: number;
    recent_liq_sell_usdt: number;
    hawkes_buy_liq_intensity: number;
    hawkes_sell_liq_intensity: number;
    liquidation_cascade_active: boolean;
    basis_ou_half_life: number | null;
    funding_ou_half_life: number | null;
  };
  liquidity: {
    spread_bps: number;
    spread_widened: boolean;
    bid_depth_usdt_top10: number;
    ask_depth_usdt_top10: number;
    depth_imbalance: number;
    estimated_slippage_bps_10k: number;
    estimated_buy_slippage_bps_10k: number;
    estimated_sell_slippage_bps_10k: number;
    target_notional_usdt?: number;
    estimated_slippage_bps_target?: number;
    volume_profile: { poc: string; val: string; vah: string };
    estimated_liquidation_zones: Array<{
      price_level: string;
      side_liquidated: string;
      leverage_tier: string;
      relative_intensity: number;
      is_estimate: boolean;
    }>;
    liquidity_sweep_detected: boolean;
    liquidity_trap_warning: boolean;
  };
  regime: {
    regime: MarketRegime;
    confidence: number;
    shock_detected: boolean;
    flash_crash_detected: boolean;
    extreme_pump_detected: boolean;
    shock_magnitude_sigma: number;
    hmm_probs: HmmRegimeProbs;
    rationale: string;
  };
  prediction: {
    prediction_id: string;
    symbol: string;
    regime: MarketRegime;
    scenarios: ScenarioDistribution;
    preferred_side: Side | null;
    directional_confidence_0_100: number;
    continuation_score_0_100: number;
    reversal_score_0_100: number;
    uncertainty_score: number;
    price_q10: string;
    price_q50: string;
    price_q90: string;
    estimated_horizon_secs: number;
    valid_until_utc: string;
    calibration_multiplier: number;
    evidence_notes: string[];
  };
  alpha_vs_btc?: {
    beta_to_btc: number;
    residual_alpha_5m_pct: number;
    residual_alpha_1h_pct: number;
    btc_momentum_15m_pct: number;
    sample_bars: number;
  };
}

export interface SymbolChartPayload {
  symbol: string;
  candles_5m: Candle[];
  candles_1h: Candle[];
  order_book: OrderBookSnapshot | null;
  recent_trades: TickTrade[];
  recent_liquidations: LiquidationEvent[];
  analysis: SymbolFullAnalysis;
  active_position: Position | null;
  pending_pullback: PendingPullbackSetup | null;
  contract_spec: {
    symbol: string;
    tick_size: string;
    lot_size: string;
    min_notional: string;
    max_leverage: string;
    maintenance_margin_rate: string;
    status: string;
  } | null;
  quarantined: boolean;
  quarantine_reason: string | null;
  last_update_utc: string | null;
}

export interface BacktestReport {
  symbol: string;
  bars_processed: number;
  total_trades: number;
  wins: number;
  losses: number;
  win_rate: number;
  gross_pnl_usdt: string;
  total_fees_usdt: string;
  total_funding_usdt: string;
  total_slippage_usdt: string;
  net_pnl_usdt: string;
  final_equity_usdt: string;
  max_drawdown_pct: string;
  profit_factor: number | null;
  profit_factor_status: string;
  net_expectancy_r: number;
  too_good_red_flag: boolean;
  trades: TradeRecord[];
}

export interface WalkForwardReport {
  folds: Array<{
    fold_index: number;
    train_bars: number;
    embargo_bars: number;
    test_bars: number;
    oos_trades: number;
    oos_net_expectancy_r: number;
    oos_profit_factor: number | null;
    oos_max_drawdown_pct: number;
  }>;
  total_oos_trades: number;
  aggregate_oos_expectancy_r: number;
  observed_sharpe_per_trade: number;
  probabilistic_sharpe_pvalue: number;
  deflated_sharpe_pvalue: number;
  bootstrap: {
    mean_estimate: number;
    ci_low_95: number;
    ci_high_95: number;
    prob_positive: number;
    samples: number;
  };
  embargo_bars_per_fold: number;
  too_good_red_flag: boolean;
  passed_gate: boolean;
  summary: string;
}
