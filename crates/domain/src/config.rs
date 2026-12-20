use crate::types::ExecutionMode;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::path::Path;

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
    /// Allow Binance `TRADIFI_PERPETUAL` contracts (tokenized equities/ETFs such as SOXLUSDT).
    /// Defaults to `true` for backward compatibility; set `false` for pure 24/7 crypto futures.
    #[serde(default = "default_true")]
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
    pub max_uncertainty_for_entry: f64,
    pub min_net_rr_ratio: Decimal,
    pub signal_half_life_secs: i64,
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

fn default_true() -> bool {
    true
}

fn default_guardian_stale_mark_ms() -> i64 {
    10_000
}

fn default_setup_abort_backoff_secs() -> Vec<u64> {
    vec![30, 60, 120, 300]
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
        if self.risk.max_risk_per_trade_pct <= Decimal::ZERO
            || self.risk.max_risk_per_trade_pct > Decimal::new(5, 0)
        {
            return Err(crate::DomainError::Config(
                "max_risk_per_trade_pct must be in (0, 5]".into(),
            ));
        }
        if self.risk.max_leverage_hard_cap < self.risk.min_leverage_policy {
            return Err(crate::DomainError::Config(
                "max_leverage_hard_cap cannot be lower than min_leverage_policy".into(),
            ));
        }
        if self.resources.app_ram_budget_mb > self.resources.total_vps_ram_mb {
            return Err(crate::DomainError::Config(
                "app_ram_budget_mb exceeds total_vps_ram_mb".into(),
            ));
        }
        if self.engine.rayon_threads == 0 || self.engine.rayon_threads > 4 {
            return Err(crate::DomainError::Config(
                "rayon_threads must be between 1 and 4 for VPS safety".into(),
            ));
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
                allow_tradfi_perpetuals: true,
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
                max_uncertainty_for_entry: 0.45,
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
        }
    }
}
