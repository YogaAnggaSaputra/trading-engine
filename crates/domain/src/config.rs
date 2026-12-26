use crate::types::ExecutionMode;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::path::Path;
use chrono::{DateTime, Datelike, Utc};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    pub engine: EngineSection,
    pub exchange: ExchangeSection,
    pub scanner: ScannerSection,
    pub risk: RiskHardLimits,
    pub storage: StorageSection,
    pub resources: ResourceBudgetSection,
    pub api: ApiSection,
    pub notification: NotificationSection,
    #[serde(default)]
    pub protection: ProtectionSection,
}

/// Bounded exchange-protection verification / emergency-close policy.
/// Defaults = 3 attempts, 250/500/1000ms backoff (Phase 1 design).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtectionSection {
    #[serde(default = "default_protection_attempts")]
    pub verify_max_attempts: u32,
    #[serde(default = "default_protection_backoff_ms")]
    pub verify_backoff_ms: Vec<u64>,
    #[serde(default = "default_protection_attempts")]
    pub emergency_close_max_attempts: u32,
}
impl Default for ProtectionSection {
    fn default() -> Self { Self { verify_max_attempts: default_protection_attempts(), verify_backoff_ms: default_protection_backoff_ms(), emergency_close_max_attempts: default_protection_attempts() } }
}
fn default_protection_attempts() -> u32 { 3 }
fn default_protection_backoff_ms() -> Vec<u64> { vec![250, 500, 1000] }
impl ProtectionSection {
    /// Backoff before retry `attempt` (1-based retry index), clamped to last.
    pub fn backoff_for_retry(&self, retry: u32) -> u64 {
        if self.verify_backoff_ms.is_empty() { return 250; }
        let idx = (retry.saturating_sub(1) as usize).min(self.verify_backoff_ms.len() - 1);
        self.verify_backoff_ms[idx]
    }
}

/// Persisted drawdown anchors. Restart / balance sync must MERGE into
/// these, never reset them to current balance (that masks drawdown).
/// Persistence: JSON under system_state key `drawdown_anchors_v1`
/// (runtime wiring: load before bootstrap balance sync, save after merge
/// and on persist_risk_state; external transfers adjust anchors).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DrawdownAnchors {
    pub peak_equity_usdt: Decimal,
    pub day_start_equity_usdt: Decimal,
    pub week_start_equity_usdt: Decimal,
    pub day_key: String,
    pub week_key: String,
    pub updated_at: DateTime<Utc>,
}
pub const DRAWDOWN_ANCHORS_STATE_KEY: &str = "drawdown_anchors_v1";
impl DrawdownAnchors {
    pub fn new(balance: Decimal, now: DateTime<Utc>) -> Self {
        Self { peak_equity_usdt: balance, day_start_equity_usdt: balance, week_start_equity_usdt: balance,
            day_key: Self::day_key(now), week_key: Self::week_key(now), updated_at: now }
    }
    pub fn day_key(now: DateTime<Utc>) -> String { now.format("%Y-%m-%d").to_string() }
    pub fn week_key(now: DateTime<Utc>) -> String { format!("{}-W{:02}", now.iso_week().year(), now.iso_week().week()) }
    pub fn to_json(&self) -> Result<String, crate::DomainError> {
        serde_json::to_string(self).map_err(|e| crate::DomainError::Config(format!("drawdown anchors serialize: {e}")))
    }
    pub fn from_json(raw: &str) -> Result<Self, crate::DomainError> {
        serde_json::from_str(raw).map_err(|e| crate::DomainError::Config(format!("drawdown anchors parse: {e}")))
    }
    /// Merge a balance observation. `external_transfer` = net deposits(+)
    /// / withdrawals(-) since anchors were set; anchors shift by it so a
    /// deposit cannot mask drawdown nor a withdrawal fake one. Day/week
    /// anchors roll ONLY on calendar key change. Peak never decreases
    /// (except transfer adjustment). Returns true if anchors changed.
    pub fn merge_balance(&mut self, balance: Decimal, external_transfer: Decimal, now: DateTime<Utc>) -> bool {
        let before = self.clone();
        if external_transfer != Decimal::ZERO {
            self.peak_equity_usdt = (self.peak_equity_usdt + external_transfer).max(Decimal::ZERO);
            self.day_start_equity_usdt = (self.day_start_equity_usdt + external_transfer).max(Decimal::ZERO);
            self.week_start_equity_usdt = (self.week_start_equity_usdt + external_transfer).max(Decimal::ZERO);
        }
        if self.peak_equity_usdt <= Decimal::ZERO { self.peak_equity_usdt = balance; }
        if self.day_key != Self::day_key(now) || self.day_start_equity_usdt <= Decimal::ZERO {
            self.day_key = Self::day_key(now); self.day_start_equity_usdt = balance;
        }
        if self.week_key != Self::week_key(now) || self.week_start_equity_usdt <= Decimal::ZERO {
            self.week_key = Self::week_key(now); self.week_start_equity_usdt = balance;
        }
        if balance > self.peak_equity_usdt { self.peak_equity_usdt = balance; }
        self.updated_at = now;
        *self != before
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSection {
    pub name: String,
    pub mode: ExecutionMode,
    pub initial_equity_usdt: Decimal,
    pub scan_interval_ms: u64,
    pub position_guardian_interval_ms: u64,
    pub reconciliation_interval_secs: u64,
    pub stale_data_max_age_ms: i64,
    pub max_clock_drift_ms: i64,
    pub max_network_latency_ms: u64,
    pub rayon_threads: usize,
    /// Max age (ms) allowed for an open position's derivatives mark price before Position Guardian
    /// logs WARN, increments `guardian_stale_mark_total`, and forces REST derivatives refresh (Task A3).
    #[serde(default = "default_guardian_stale_mark_ms")]
    pub guardian_stale_mark_max_age_ms: i64,
    /// Exponential backoff ladder (seconds) for repeated stale-signal / `-4164` entry aborts (Task B1).
    /// Conservative default: 30s -> 60s -> 120s -> 300s (5m max).
    #[serde(default = "default_setup_abort_backoff_secs")]
    pub setup_abort_backoff_secs: Vec<u64>,
    /// Explicit maximum lifetime (seconds) for a recurring setup fingerprint before forced re-evaluation (Task B2).
    #[serde(default = "default_setup_max_ttl_secs")]
    pub setup_max_ttl_secs: i64,
    /// Consecutive ticks beyond stale-signal deviation required to invalidate a setup fingerprint (Task B2).
    #[serde(default = "default_setup_sustained_invalid_ticks")]
    pub setup_sustained_invalid_ticks: u32,
    /// Small live-price drift buffer (bps) added above contract `min_notional` before sending order (Task B4).
    #[serde(default = "default_min_notional_buffer_bps")]
    pub min_notional_price_buffer_bps: Decimal,
    /// Safety gate for Adaptive Momentum entries. Default FALSE: backtest
    /// Run3 found no gross edge, so momentum is evaluated and logged as
    /// shadow only (no execution, legacy suite unaffected) until fresh
    /// out-of-sample/paper evidence justifies enabling. Absent key = false.
    /// HARD INTERLOCK: `momentum_entries_enabled=true` is only valid with
    /// `shadow_mode=true` (all execution blocked), `mode=shadow` (virtual
    /// positions on real market data, no API keys, no orders; approved by
    /// the operator 2026-12-24), or `mode=live` against a known Binance demo
    /// host (virtual money; approved 2026-12-25, see `is_demo_exchange`).
    /// Real money additionally needs `momentum_real_money_enabled=true`;
    /// validate() rejects every other combination.
    #[serde(default)]
    pub momentum_entries_enabled: bool,
    /// Lets momentum trade real money: required, on top of
    /// `momentum_entries_enabled`, for `mode=live` on the real exchange.
    /// Approved by the operator on 2026-12-25 for a $5 account they can
    /// afford to lose entirely. Default FALSE.
    #[serde(default)]
    pub momentum_real_money_enabled: bool,
    /// Entries from the 8 built-in 5m strategies and their pullback
    /// watchlist. Default FALSE since 2026-12-25: after costs all six with
    /// enough signals lose (docs/BACKTEST-RUN5). Only the 1h trend lane remains;
    /// open positions keep their full protection either way.
    #[serde(default = "default_legacy_entries_enabled")]
    pub legacy_entries_enabled: bool,
    /// TRUE shadow mode. Default FALSE. When true, ALL entry execution
    /// (legacy suite, pullback watchlist, and momentum) is blocked at the
    /// tournament execution choke point while scanning, classification,
    /// ranking, sizing, and decision/no-trade logging continue, and
    /// would-be entries are persisted to decision_logs as ShadowEnter /
    /// SHADOW_MODE_ENTRY_BLOCKED. Existing-position protection
    /// (guardian/reconciliation/exits) is unaffected. This is the safe
    /// way to soak on live data: unlike momentum_entries_enabled=false
    /// (which only gates momentum and leaves legacy live), shadow_mode
    /// guarantees zero entry orders. Absent key = false.
    #[serde(default)]
    pub shadow_mode: bool,
    /// Shadow fixture injection (positive control). Default FALSE.
    /// When true, exactly one deterministic fixture candidate per run
    /// is injected after discovery and must pass the SAME scan filter,
    /// decision, sizing, EV and shadow gates as an organic candidate,
    /// proving a sizing-passing candidate stops at the shadow gate
    /// with zero orders/reservations/margin/leverage mutations. Every
    /// fixture log is tagged `source=fixture` and excluded from
    /// organic statistics. HARD INTERLOCK: only valid together with
    /// `shadow_mode=true` AND `momentum_entries_enabled=true`;
    /// validate() rejects every other combination fail-closed, so a
    /// config edit alone can never inject a fixture into live trading.
    /// Absent key = false.
    #[serde(default)]
    pub shadow_fixture_injection_enabled: bool,
    /// Synthetic-spec/equity shadow fixture. Default FALSE. When true
    /// (only valid with shadow+momentum+fixture all true), the ONE
    /// fixture candidate is sized dry against a DECLARED simulated
    /// equity/min-notional (tagged SYNTHETIC in every record) because
    /// the real SL window can be mathematically empty at Nano equity
    /// + streak-reduced cap. Decision/uncertainty/EV/tournament/
    /// shadow gates stay real; real config/risk/equity are never
    /// mutated and no order can result (shadow gate + runtime
    /// fail-closed guard). Absent key = false.
    #[serde(default)]
    pub shadow_fixture_synthetic_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeSection {
    pub name: String,
    pub rest_base_url: String,
    pub ws_base_url: String,
    pub testnet: bool,
    pub testnet_rest_base_url: String,
    pub testnet_ws_base_url: String,
    pub recv_window_ms: u64,
    pub max_weight_per_minute: u32,
    pub reserved_p0_weight: u32,
    pub maker_fee_bps: Decimal,
    pub taker_fee_bps: Decimal,
    pub default_margin_type: String,
    pub use_exchange_side_hard_sl: bool,
    pub default_trigger_type: String,
    #[serde(default)]
    pub universe: Vec<String>,
    /// Allow Binance `TRADIFI_PERPETUAL` contracts (tokenized equities/ETFs).
    /// Default `false` (pure crypto; matches historical runtime exclusion).
    /// `true` only includes them in contract specs AND requires the runtime
    /// scan gate to honour this flag plus a signed TradFi agreement on the
    /// Binance account, otherwise orders will be rejected by the exchange.
    #[serde(default)]
    pub allow_tradfi_perpetuals: bool,
}

impl ExchangeSection {
    pub fn active_rest_url(&self) -> &str {
        if self.testnet {
            &self.testnet_rest_base_url
        } else {
            &self.rest_base_url
        }
    }

    /// True only when orders can reach nothing but a Binance demo exchange:
    /// both active addresses must be known demo hosts, so `testnet = true`
    /// with a real address typed into the testnet fields does not count.
    pub fn is_demo_exchange(&self) -> bool {
        const DEMO: [(&str, &str); 2] = [
            ("https://demo-fapi.binance.com", "wss://demo-fstream.binance.com"),
            ("https://testnet.binancefuture.com", "wss://stream.binancefuture.com"),
        ];
        let active = (
            self.active_rest_url().trim_end_matches('/'),
            self.active_ws_url().trim_end_matches('/'),
        );
        self.testnet && DEMO.contains(&active)
    }

    pub fn active_ws_url(&self) -> &str {
        if self.testnet {
            &self.testnet_ws_base_url
        } else {
            &self.ws_base_url
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScannerSection {
    pub broad_limit: usize,
    pub candidate_limit: usize,
    pub deep_limit: usize,
    pub min_24h_quote_volume_usdt: Decimal,
    pub max_spread_bps: Decimal,
    pub ring_buffer_candles: usize,
    pub ring_buffer_trades: usize,
    pub ring_buffer_snapshots: usize,
}

/// Hard risk limits: strictly immutable once loaded (autonomy boundary per PRD Doc 01 & 05).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskHardLimits {
    pub max_risk_per_trade_pct: Decimal,
    /// Largest loss, in % of equity, that the exchange's smallest order may
    /// carry when the normal size falls below it. A small account cannot
    /// shrink an order any further, so the factors that reduce size (losing
    /// streak, volatility, setup grade) would only lock it out for good. The
    /// drawdown limits still stop it. 0 = off: such trades are skipped.
    #[serde(default)]
    pub min_order_risk_pct: Decimal,
    pub max_daily_drawdown_pct: Decimal,
    pub max_weekly_drawdown_pct: Decimal,
    pub max_total_drawdown_pct: Decimal,
    pub max_leverage_hard_cap: Decimal,
    pub min_leverage_policy: Decimal,
    pub max_open_positions: usize,
    pub max_portfolio_exposure_pct: Decimal,
    pub mandatory_margin_reserve_pct: Decimal,
    pub max_correlated_exposure_pct: Decimal,
    pub correlation_threshold: f64,
    pub max_trades_per_day: u32,
    pub losing_streak_defensive_threshold: u32,
    pub losing_streak_preservation_threshold: u32,
    /// Anti-lockout streak decay: one effective consecutive-loss step
    /// decays per this many seconds with no trade while flat. Default
    /// 21_600 (6 h/step): a trend system wins ~37% of trades, so five
    /// losses in a row are routine. The preservation pause must be hours,
    /// not days; drawdown limits remain the hard stop.
    #[serde(default = "default_losing_streak_decay_secs")]
    pub losing_streak_decay_secs: i64,
    /// Floor for time-decayed effective streak. Default 0 (full decay
    /// after enough no-trade periods); history/audit fields are kept.
    #[serde(default)]
    pub losing_streak_decay_floor: u32,
    pub max_uncertainty_for_entry: f64,
    pub min_net_rr_ratio: Decimal,
    pub signal_half_life_secs: i64,
    /// Startup kill switch: true = RiskGateway starts in Emergency and no
    /// new entries are approved (daemon also logs it loudly). Runtime DB
    /// override (`kill_switch_override`) is separate and can re-activate it.
    pub kill_switch_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageSection {
    pub sqlite_path: String,
    pub parquet_dir: String,
    pub logs_dir: String,
    pub retention_days: u64,
    pub max_storage_gb: f64,
    pub min_free_storage_gb: f64,
    pub duckdb_memory_limit_mb: u64,
    pub duckdb_threads: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceBudgetSection {
    pub total_vps_ram_mb: u64,
    pub app_ram_budget_mb: u64,
    pub worker_ram_budget_mb: u64,
    pub cpu_throttle_threshold_pct: f64,
    pub cpu_critical_threshold_pct: f64,
    pub ram_throttle_threshold_pct: f64,
    pub ram_critical_threshold_pct: f64,
}

fn default_losing_streak_decay_secs() -> i64 {
    21_600
}

fn default_true() -> bool {
    true
}

fn default_guardian_stale_mark_ms() -> i64 {
    10_000
}

fn default_setup_abort_backoff_secs() -> Vec<u64> {
    vec![30, 60, 120, 300]
}

fn default_legacy_entries_enabled() -> bool {
    false
}

fn default_setup_max_ttl_secs() -> i64 {
    900
}

fn default_setup_sustained_invalid_ticks() -> u32 {
    3
}

fn default_min_notional_buffer_bps() -> Decimal {
    Decimal::new(15, 0) // 15 bps = 0.15% price-drift cushion above Binance min_notional
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiSection {
    pub bind_addr: String,
    pub enable_openapi: bool,
    pub hmac_window_secs: i64,
    pub rate_limit_rpm: u32,
    #[serde(default = "default_true")]
    pub enable_observatory_ui: bool,
    #[serde(default)]
    pub web_dist_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationSection {
    pub enabled: bool,
    pub webhook_url: String,
    pub store_in_db: bool,
    #[serde(default)]
    pub telegram_bot_token: String,
    #[serde(default)]
    pub telegram_chat_id: String,
}

impl EngineConfig {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, crate::DomainError> {
        let content = std::fs::read_to_string(path.as_ref())
            .map_err(|e| crate::DomainError::Config(format!("Failed reading config: {e}")))?;
        let cfg: Self = toml::from_str(&content)
            .map_err(|e| crate::DomainError::Config(format!("Invalid TOML config: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), crate::DomainError> {
        fn err(msg: impl Into<String>) -> crate::DomainError {
            crate::DomainError::Config(msg.into())
        }
        let e = &self.engine;
        let x = &self.exchange;
        let sc = &self.scanner;
        let r = &self.risk;
        // Engine intervals / timing: all strictly positive.
        if e.initial_equity_usdt <= Decimal::ZERO { return Err(err("initial_equity_usdt must be > 0")); }
        if e.scan_interval_ms == 0 || e.position_guardian_interval_ms == 0 || e.reconciliation_interval_secs == 0 {
            return Err(err("scan/guardian/reconciliation intervals must be > 0"));
        }
        if e.stale_data_max_age_ms <= 0 || e.guardian_stale_mark_max_age_ms <= 0 {
            return Err(err("stale_data_max_age_ms and guardian_stale_mark_max_age_ms must be > 0"));
        }
        if e.max_clock_drift_ms < 0 || e.max_network_latency_ms == 0 {
            return Err(err("max_clock_drift_ms must be >= 0 and max_network_latency_ms > 0"));
        }
        if e.rayon_threads == 0 || e.rayon_threads > 4 {
            return Err(err("rayon_threads must be between 1 and 4 for VPS safety"));
        }
        if e.setup_abort_backoff_secs.is_empty()
            || e.setup_abort_backoff_secs.iter().any(|&v| v == 0)
            || e.setup_abort_backoff_secs.windows(2).any(|w| w[1] < w[0]) {
            return Err(err("setup_abort_backoff_secs must be non-empty, > 0 and non-decreasing"));
        }
        if e.setup_max_ttl_secs <= 0 || e.setup_sustained_invalid_ticks == 0 {
            return Err(err("setup_max_ttl_secs and setup_sustained_invalid_ticks must be > 0"));
        }
        if e.min_notional_price_buffer_bps < Decimal::ZERO
            || e.min_notional_price_buffer_bps > Decimal::new(1000, 0) {
            return Err(err("min_notional_price_buffer_bps must be in [0, 1000]"));
        }
        // Exchange / mode consistency.
        if x.rest_base_url.trim().is_empty() || x.ws_base_url.trim().is_empty()
            || x.testnet_rest_base_url.trim().is_empty() || x.testnet_ws_base_url.trim().is_empty() {
            return Err(err("exchange REST/WS URLs (prod and testnet) must be non-empty"));
        }
        if x.recv_window_ms == 0 || x.recv_window_ms > 60_000 {
            return Err(err("recv_window_ms must be in (0, 60000]"));
        }
        if x.max_weight_per_minute == 0 || x.reserved_p0_weight >= x.max_weight_per_minute {
            return Err(err("reserved_p0_weight must be < max_weight_per_minute (> 0)"));
        }
        if x.maker_fee_bps < Decimal::ZERO || x.taker_fee_bps < Decimal::ZERO {
            return Err(err("maker/taker fee bps must be >= 0"));
        }
        if !matches!(x.default_margin_type.to_uppercase().as_str(), "ISOLATED" | "CROSSED") {
            return Err(err("default_margin_type must be ISOLATED or CROSSED"));
        }
        if !matches!(x.default_trigger_type.to_uppercase().as_str(), "MARK_PRICE" | "CONTRACT_PRICE") {
            return Err(err("default_trigger_type must be MARK_PRICE or CONTRACT_PRICE"));
        }
        {
            let mut seen = std::collections::HashSet::new();
            for sym in &x.universe {
                if sym.trim().is_empty() || sym != &sym.to_uppercase() || !sym.ends_with("USDT") {
                    return Err(err(format!("universe symbol '{sym}' must be uppercase *USDT")));
                }
                if !seen.insert(sym.clone()) {
                    return Err(err(format!("universe symbol '{sym}' is duplicated")));
                }
            }
        }
        match e.mode {
            // Paper must never point at production endpoints.
            ExecutionMode::Paper if !x.testnet => {
                return Err(err("mode=paper requires exchange.testnet=true (flip mode and testnet together for live)"));
            }
            // Live on testnet is allowed (validation); live without
            // exchange-side Hard SL is forbidden outright.
            ExecutionMode::Live if !x.use_exchange_side_hard_sl => {
                return Err(err("mode=live with use_exchange_side_hard_sl=false is forbidden: internal-only SL is not protection"));
            }
            ExecutionMode::Live if x.default_margin_type.to_uppercase() != "ISOLATED" => {
                return Err(err("mode=live requires ISOLATED margin (isolated-only live validation)"));
            }
            ExecutionMode::Live if r.max_leverage_hard_cap > Decimal::new(10, 0) => {
                return Err(err("mode=live max_leverage_hard_cap must be <= 10 (tier caps 5/5/5/6/8/10)"));
            }
            _ => {}
        }
        // Momentum/shadow hard interlock: momentum entries may only be
        // enabled where no real money can be traded, unless the config says
        // in a second, separate key that real money is meant.
        let demo_orders = e.mode == ExecutionMode::Live && x.is_demo_exchange();
        if e.momentum_entries_enabled && !e.shadow_mode && e.mode != ExecutionMode::Shadow && !demo_orders
            && !(e.mode == ExecutionMode::Live && e.momentum_real_money_enabled)
        {
            return Err(err("momentum_entries_enabled=true requires shadow_mode=true, mode=shadow, or mode=live on a Binance demo host; real money also requires momentum_real_money_enabled=true"));
        }
        // Shadow fixture injection hard interlock: the positive-control
        // fixture may only run inside a true shadow soak with momentum
        // enabled. Every other combination is a startup config error
        // (fail-closed), never a warning.
        if e.shadow_fixture_injection_enabled && !(e.shadow_mode && e.momentum_entries_enabled) {
            return Err(err("shadow_fixture_injection_enabled=true requires shadow_mode=true AND momentum_entries_enabled=true (hard interlock: fixture injection is shadow-soak only)"));
        }
        // Synthetic fixture is a stricter subset: simulated spec/equity
        // sizing may only exist inside the shadow fixture interlock.
        if e.shadow_fixture_synthetic_enabled
            && !(e.shadow_mode && e.momentum_entries_enabled && e.shadow_fixture_injection_enabled)
        {
            return Err(err("shadow_fixture_synthetic_enabled=true requires shadow_mode=true AND momentum_entries_enabled=true AND shadow_fixture_injection_enabled=true (hard interlock: synthetic fixture is shadow-soak only, never live)"));
        }
        // Scanner funnel ordering.
        if sc.deep_limit == 0 || sc.deep_limit > sc.candidate_limit || sc.candidate_limit > sc.broad_limit {
            return Err(err("scanner funnel must satisfy 0 < deep_limit <= candidate_limit <= broad_limit"));
        }
        if sc.min_24h_quote_volume_usdt < Decimal::ZERO || sc.max_spread_bps <= Decimal::ZERO {
            return Err(err("min_24h_quote_volume_usdt must be >= 0 and max_spread_bps > 0"));
        }
        if sc.ring_buffer_candles == 0 || sc.ring_buffer_trades == 0 || sc.ring_buffer_snapshots == 0 {
            return Err(err("scanner ring buffers must be > 0"));
        }
        // Risk hard limits.
        if r.max_risk_per_trade_pct <= Decimal::ZERO || r.max_risk_per_trade_pct > Decimal::new(5, 0) {
            return Err(err("max_risk_per_trade_pct must be in (0, 5]"));
        }
        if r.min_order_risk_pct < Decimal::ZERO || r.min_order_risk_pct > Decimal::new(15, 0) {
            return Err(err("min_order_risk_pct must be in [0, 15]"));
        }
        if r.max_daily_drawdown_pct <= Decimal::ZERO
            || r.max_daily_drawdown_pct > r.max_weekly_drawdown_pct
            || r.max_weekly_drawdown_pct > r.max_total_drawdown_pct
            || r.max_total_drawdown_pct > Decimal::new(100, 0) {
            return Err(err("drawdown limits must satisfy 0 < day <= week <= total <= 100"));
        }
        if r.min_leverage_policy < Decimal::ONE || r.max_leverage_hard_cap < r.min_leverage_policy {
            return Err(err("leverage must satisfy 1 <= min_leverage_policy <= max_leverage_hard_cap"));
        }
        if r.max_open_positions == 0 || r.max_trades_per_day == 0 {
            return Err(err("max_open_positions and max_trades_per_day must be > 0"));
        }
        if r.max_portfolio_exposure_pct <= Decimal::ZERO
            || r.mandatory_margin_reserve_pct < Decimal::ZERO
            || r.mandatory_margin_reserve_pct >= Decimal::new(100, 0)
            || r.max_correlated_exposure_pct < Decimal::ZERO {
            return Err(err("exposure must be > 0, margin reserve in [0,100), correlated exposure >= 0"));
        }
        if !(0.0..=1.0).contains(&r.correlation_threshold) {
            return Err(err("correlation_threshold must be in [0, 1]"));
        }
        if r.losing_streak_defensive_threshold == 0
            || r.losing_streak_defensive_threshold >= r.losing_streak_preservation_threshold {
            return Err(err("losing streak thresholds must satisfy 0 < defensive < preservation"));
        }
        if r.losing_streak_decay_secs < 3_600 || r.losing_streak_decay_secs > 30 * 86_400 {
            return Err(err("losing_streak_decay_secs must be in [3600, 2592000] (1h..30d per step)"));
        }
        if r.losing_streak_decay_floor >= r.losing_streak_preservation_threshold {
            return Err(err("losing_streak_decay_floor must be < losing_streak_preservation_threshold"));
        }
        if !(0.0..=1.0).contains(&r.max_uncertainty_for_entry) {
            return Err(err("max_uncertainty_for_entry must be in [0, 1]"));
        }
        if r.min_net_rr_ratio <= Decimal::ZERO {
            return Err(err("min_net_rr_ratio must be > 0"));
        }
        if r.signal_half_life_secs <= 0 {
            return Err(err("signal_half_life_secs must be > 0"));
        }
        // Storage / resources / api.
        if self.storage.retention_days == 0 || self.storage.max_storage_gb <= 0.0
            || self.storage.min_free_storage_gb < 0.0
            || self.storage.min_free_storage_gb >= self.storage.max_storage_gb
            || self.storage.duckdb_memory_limit_mb == 0 || self.storage.duckdb_threads == 0 {
            return Err(err("storage limits invalid (retention/max>min_free>=0, duckdb > 0)"));
        }
        if self.resources.app_ram_budget_mb > self.resources.total_vps_ram_mb
            || self.resources.worker_ram_budget_mb > self.resources.total_vps_ram_mb
            || self.resources.total_vps_ram_mb == 0 {
            return Err(err("RAM budgets must be <= total_vps_ram_mb (> 0)"));
        }
        for (name, v) in [
            ("cpu_throttle_threshold_pct", self.resources.cpu_throttle_threshold_pct),
            ("cpu_critical_threshold_pct", self.resources.cpu_critical_threshold_pct),
            ("ram_throttle_threshold_pct", self.resources.ram_throttle_threshold_pct),
            ("ram_critical_threshold_pct", self.resources.ram_critical_threshold_pct),
        ] {
            if !(0.0..=100.0).contains(&v) || v == 0.0 {
                return Err(err(format!("{name} must be in (0, 100]")));
            }
        }
        if self.resources.cpu_throttle_threshold_pct >= self.resources.cpu_critical_threshold_pct
            || self.resources.ram_throttle_threshold_pct >= self.resources.ram_critical_threshold_pct {
            return Err(err("resource throttle thresholds must be < critical thresholds"));
        }
        if self.api.hmac_window_secs <= 0 || self.api.rate_limit_rpm == 0 {
            return Err(err("api hmac_window_secs and rate_limit_rpm must be > 0"));
        }
        if self.api.bind_addr.parse::<std::net::SocketAddr>().is_err() {
            return Err(err("api.bind_addr must be a valid IP:port socket address"));
        }
        // Protection policy bounds.
        let pr = &self.protection;
        if pr.verify_max_attempts == 0 || pr.verify_max_attempts > 5
            || pr.emergency_close_max_attempts == 0 || pr.emergency_close_max_attempts > 5 {
            return Err(err("protection attempt counts must be in [1, 5]"));
        }
        if pr.verify_backoff_ms.is_empty()
            || pr.verify_backoff_ms.iter().any(|&v| v == 0 || v > 5_000)
            || pr.verify_backoff_ms.windows(2).any(|w| w[1] < w[0]) {
            return Err(err("protection.verify_backoff_ms must be non-empty, each in (0,5000], non-decreasing"));
        }
        Ok(())
    }

    pub fn default_paper() -> Self {
        Self {
            engine: EngineSection {
                name: "autonomous-quant-futures-engine".into(),
                mode: ExecutionMode::Paper,
                initial_equity_usdt: Decimal::new(10_000, 0),
                scan_interval_ms: 5000,
                position_guardian_interval_ms: 500,
                reconciliation_interval_secs: 30,
                stale_data_max_age_ms: 10_000,
                max_clock_drift_ms: 1000,
                max_network_latency_ms: 1500,
                rayon_threads: 1,
                guardian_stale_mark_max_age_ms: default_guardian_stale_mark_ms(),
                setup_abort_backoff_secs: default_setup_abort_backoff_secs(),
                setup_max_ttl_secs: default_setup_max_ttl_secs(),
                setup_sustained_invalid_ticks: default_setup_sustained_invalid_ticks(),
                min_notional_price_buffer_bps: default_min_notional_buffer_bps(),
                momentum_entries_enabled: false,
                momentum_real_money_enabled: false,
                legacy_entries_enabled: true,
                shadow_mode: false,
                shadow_fixture_injection_enabled: false,
                shadow_fixture_synthetic_enabled: false,
            },
            exchange: ExchangeSection {
                name: "binance_futures".into(),
                rest_base_url: "https://fapi.binance.com".into(),
                ws_base_url: "wss://fstream.binance.com".into(),
                testnet: true,
                testnet_rest_base_url: "https://testnet.binancefuture.com".into(),
                testnet_ws_base_url: "wss://stream.binancefuture.com".into(),
                recv_window_ms: 5000,
                max_weight_per_minute: 2400,
                reserved_p0_weight: 400,
                maker_fee_bps: Decimal::new(20, 1),
                taker_fee_bps: Decimal::new(50, 1),
                default_margin_type: "ISOLATED".into(),
                use_exchange_side_hard_sl: true,
                default_trigger_type: "MARK_PRICE".into(),
                universe: vec![
                    "BTCUSDT".into(),
                    "ETHUSDT".into(),
                    "SOLUSDT".into(),
                    "BNBUSDT".into(),
                    "XRPUSDT".into(),
                ],
                allow_tradfi_perpetuals: false,
            },
            scanner: ScannerSection {
                broad_limit: 500,
                candidate_limit: 50,
                deep_limit: 10,
                min_24h_quote_volume_usdt: Decimal::new(25_000_000, 0),
                max_spread_bps: Decimal::new(120, 1),
                ring_buffer_candles: 512,
                ring_buffer_trades: 2048,
                ring_buffer_snapshots: 256,
            },
            risk: RiskHardLimits {
                min_order_risk_pct: Decimal::ZERO,
                max_risk_per_trade_pct: Decimal::new(75, 2),
                max_daily_drawdown_pct: Decimal::new(30, 1),
                max_weekly_drawdown_pct: Decimal::new(70, 1),
                max_total_drawdown_pct: Decimal::new(150, 1),
                max_leverage_hard_cap: Decimal::new(10, 0),
                min_leverage_policy: Decimal::ONE,
                max_open_positions: 4,
                max_portfolio_exposure_pct: Decimal::new(150, 0),
                mandatory_margin_reserve_pct: Decimal::new(30, 0),
                max_correlated_exposure_pct: Decimal::new(60, 0),
                correlation_threshold: 0.75,
                max_trades_per_day: 12,
                losing_streak_defensive_threshold: 3,
                losing_streak_preservation_threshold: 5,
                losing_streak_decay_secs: default_losing_streak_decay_secs(),
                losing_streak_decay_floor: 0,
                max_uncertainty_for_entry: 0.55,
                min_net_rr_ratio: Decimal::new(15, 1),
                signal_half_life_secs: 900,
                kill_switch_enabled: false,
            },
            storage: StorageSection {
                sqlite_path: "data/engine.db".into(),
                parquet_dir: "data/parquet".into(),
                logs_dir: "logs".into(),
                retention_days: 90,
                max_storage_gb: 45.0,
                min_free_storage_gb: 15.0,
                duckdb_memory_limit_mb: 512,
                duckdb_threads: 1,
            },
            resources: ResourceBudgetSection {
                total_vps_ram_mb: 4096,
                app_ram_budget_mb: 1024,
                worker_ram_budget_mb: 512,
                cpu_throttle_threshold_pct: 75.0,
                cpu_critical_threshold_pct: 90.0,
                ram_throttle_threshold_pct: 80.0,
                ram_critical_threshold_pct: 92.0,
            },
            api: ApiSection {
                bind_addr: "127.0.0.1:8080".into(),
                enable_openapi: true,
                hmac_window_secs: 60,
                rate_limit_rpm: 120,
                enable_observatory_ui: true,
                web_dist_dir: None,
            },
            notification: NotificationSection {
                enabled: true,
                webhook_url: String::new(),
                store_in_db: true,
                telegram_bot_token: String::new(),
                telegram_chat_id: String::new(),
            },
            protection: ProtectionSection::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ok_cfg() -> EngineConfig { EngineConfig::default_paper() }
    #[test] fn default_paper_validates() { ok_cfg().validate().unwrap(); }
    #[test] fn funnel_ordering_enforced() { let mut c=ok_cfg(); c.scanner.deep_limit=99; assert!(c.validate().is_err()); }
    #[test] fn drawdown_ordering_enforced() { let mut c=ok_cfg(); c.risk.max_daily_drawdown_pct=Decimal::new(50,0); assert!(c.validate().is_err()); }
    #[test] fn uncertainty_and_rr_ranges() { let mut c=ok_cfg(); c.risk.max_uncertainty_for_entry=1.5; assert!(c.validate().is_err()); let mut c=ok_cfg(); c.risk.min_net_rr_ratio=Decimal::ZERO; assert!(c.validate().is_err()); }
    #[test] fn intervals_positive() { let mut c=ok_cfg(); c.engine.scan_interval_ms=0; assert!(c.validate().is_err()); }
    #[test] fn live_without_exchange_sl_forbidden() { let mut c=ok_cfg(); c.engine.mode=ExecutionMode::Live; c.exchange.testnet=false; c.exchange.use_exchange_side_hard_sl=false; assert!(c.validate().is_err()); }
    #[test] fn paper_on_prod_forbidden_live_testnet_allowed() { let mut c=ok_cfg(); c.exchange.testnet=false; assert!(c.validate().is_err()); let mut c=ok_cfg(); c.engine.mode=ExecutionMode::Live; assert!(c.validate().is_ok()); }
    #[test] fn momentum_on_requires_shadow_mode_interlock() {
        let mut cfg = ok_cfg();
        cfg.engine.momentum_entries_enabled = true;
        cfg.engine.shadow_mode = false;
        assert!(cfg.validate().is_err(), "momentum on + shadow off must be rejected");
        cfg.engine.mode = ExecutionMode::Live;
        assert!(cfg.validate().is_ok(), "live orders on a demo exchange use virtual money");
        for (rest, ws) in [
            ("https://demo-fapi.binance.com/", "wss://demo-fstream.binance.com"),
            ("https://testnet.binancefuture.com", "wss://stream.binancefuture.com"),
        ] {
            cfg.exchange.testnet_rest_base_url = rest.into();
            cfg.exchange.testnet_ws_base_url = ws.into();
            assert!(cfg.validate().is_ok(), "{rest}");
        }
        for (rest, ws) in [
            ("https://fapi.binance.com", "wss://demo-fstream.binance.com"),
            ("https://demo-fapi.binance.com", "wss://fstream.binance.com"),
            ("https://demo-fapi.binance.com.evil.example", "wss://demo-fstream.binance.com"),
            ("http://demo-fapi.binance.com", "wss://demo-fstream.binance.com"),
        ] {
            cfg.exchange.testnet_rest_base_url = rest.into();
            cfg.exchange.testnet_ws_base_url = ws.into();
            assert!(cfg.validate().is_err(), "not a demo exchange: {rest} {ws}");
        }
        cfg.exchange = ok_cfg().exchange;
        cfg.exchange.testnet = false;
        assert!(cfg.validate().is_err(), "real money needs its own switch");
        cfg.engine.momentum_real_money_enabled = true;
        assert!(cfg.validate().is_ok(), "real money, switched on deliberately");
        cfg.engine.mode = ExecutionMode::Paper;
        assert!(cfg.validate().is_err(), "the switch does nothing outside live mode");
        cfg.engine.mode = ExecutionMode::Live;
        cfg.engine.momentum_real_money_enabled = false;
        cfg.exchange.testnet = true;
        cfg.engine.mode = ExecutionMode::Shadow;
        assert!(cfg.validate().is_ok(), "virtual positions send no orders");
        cfg.engine.mode = ExecutionMode::Paper;
        cfg.engine.shadow_mode = true;
        assert!(cfg.validate().is_ok(), "momentum on under shadow must validate");
        cfg.engine.momentum_entries_enabled = false;
        cfg.engine.shadow_mode = false;
        assert!(cfg.validate().is_ok());
    }
    #[test] fn tradfi_default_off() { assert!(!ok_cfg().exchange.allow_tradfi_perpetuals); }
    #[test] fn momentum_entries_default_off() { assert!(!ok_cfg().engine.momentum_entries_enabled); }
    #[test] fn shadow_fixture_requires_shadow_and_momentum_interlock() {
        // Every combination except (shadow=true, momentum=true) is rejected.
        for (shadow, momentum, ok) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, true, true),
        ] {
            let mut cfg = ok_cfg();
            cfg.engine.shadow_fixture_injection_enabled = true;
            cfg.engine.shadow_mode = shadow;
            cfg.engine.momentum_entries_enabled = momentum;
            assert_eq!(cfg.validate().is_ok(), ok,
                "fixture with shadow={shadow} momentum={momentum}");
        }
        // Fixture off: shadow/momentum combinations keep prior behaviour.
        let mut cfg = ok_cfg();
        cfg.engine.shadow_fixture_injection_enabled = false;
        cfg.engine.shadow_mode = false;
        cfg.engine.momentum_entries_enabled = false;
        assert!(cfg.validate().is_ok());
    }
    #[test] fn shadow_fixture_default_off_and_absent_key_is_false() {
        assert!(!ok_cfg().engine.shadow_fixture_injection_enabled);
        let toml_src = include_str!("../../../config/default.toml");
        let cfg: EngineConfig = toml::from_str(toml_src).unwrap();
        assert!(!cfg.engine.shadow_fixture_injection_enabled);
        let stripped = toml_src.replace("shadow_fixture_injection_enabled = false\n", "");
        let cfg2: EngineConfig = toml::from_str(&stripped).unwrap();
        assert!(!cfg2.engine.shadow_fixture_injection_enabled);
    }
    #[test] fn shadow_fixture_synthetic_requires_full_interlock_fail_closed() {
        // Synthetic on: only (shadow, momentum, fixture) all true validates;
        // every live-reachable combination is a startup error.
        for bits in 0..8u8 {
            let (shadow, momentum, fixture) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
            let mut cfg = ok_cfg();
            cfg.engine.shadow_fixture_synthetic_enabled = true;
            cfg.engine.shadow_mode = shadow;
            cfg.engine.momentum_entries_enabled = momentum;
            cfg.engine.shadow_fixture_injection_enabled = fixture;
            assert_eq!(cfg.validate().is_ok(), shadow && momentum && fixture,
                "synthetic shadow={shadow} momentum={momentum} fixture={fixture}");
        }
        assert!(!ok_cfg().engine.shadow_fixture_synthetic_enabled);
        let toml_src = include_str!("../../../config/default.toml");
        let cfg: EngineConfig = toml::from_str(toml_src).unwrap();
        assert!(!cfg.engine.shadow_fixture_synthetic_enabled);
        let stripped = toml_src.replace("shadow_fixture_synthetic_enabled = false\n", "");
        let cfg2: EngineConfig = toml::from_str(&stripped).unwrap();
        assert!(!cfg2.engine.shadow_fixture_synthetic_enabled);
    }
    #[test] fn shadow_mode_default_off_and_absent_key_is_false() {
        assert!(!ok_cfg().engine.shadow_mode);
        // Absent key in TOML must parse as false (serde default).
        let toml_src = include_str!("../../../config/default.toml");
        let cfg: EngineConfig = toml::from_str(toml_src).unwrap();
        assert!(!cfg.engine.shadow_mode);
        let toml_src = &toml_src.replace("\r\n", "\n"); // Windows checkouts use CRLF
        let stripped = toml_src.replace("shadow_mode = false\n", "");
        assert_ne!(&stripped, toml_src);
        let cfg2: EngineConfig = toml::from_str(&stripped).unwrap();
        assert!(!cfg2.engine.shadow_mode);
    }
    #[test] fn anchors_not_reset_by_balance_drop() {
        let now = Utc::now();
        let mut a = DrawdownAnchors::new(Decimal::new(1000,0), now);
        a.merge_balance(Decimal::new(800,0), Decimal::ZERO, now);
        assert_eq!(a.peak_equity_usdt, Decimal::new(1000,0));
        assert_eq!(a.day_start_equity_usdt, Decimal::new(1000,0));
        // deposit shifts anchors, does not mask drawdown
        a.merge_balance(Decimal::new(1300,0), Decimal::new(500,0), now);
        assert_eq!(a.peak_equity_usdt, Decimal::new(1500,0));
        assert_eq!(DrawdownAnchors::from_json(&a.to_json().unwrap()).unwrap(), a);
    }
}
