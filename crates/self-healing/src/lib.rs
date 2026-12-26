use chrono::{DateTime, Utc};
use domain::{OperationalMode, Symbol};
use market_data::MarketDataStore;
use observability::InternalMetrics;
use persistence::{ParquetHistoricalStore, SqliteStore};
use resource_guardian::ResourceSnapshot;
use risk::RiskGateway;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use tracing::{error, info, warn};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub enum HealingTrigger {
    WebSocketDisconnected { symbol: Option<Symbol>, reason: String },
    ExchangeApiFailure { consecutive_errors: u32, detail: String },
    CorruptOrDesyncData { symbol: Symbol, detail: String },
    DatabaseLockOrError { detail: String },
    StopLossRejection { symbol: Symbol, detail: String },
    StorageFull { free_gb: f64 },
    StrategyDegraded { strategy_id: String, live_expectancy_r: f64 },
    MuseUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealingActionRecord {
    pub trigger: String,
    pub action_taken: String,
    pub resulting_mode: OperationalMode,
    /// True only when the healing action was actually performed AND its
    /// effect verified. Scheduling/intending an action is not resolved.
    pub resolved: bool,
    pub at: DateTime<Utc>,
    /// Whether this coordinator itself performed a concrete action
    /// (quarantine, prune, halt) vs merely recording/escalating.
    #[serde(default)]
    pub action_performed: bool,
    /// Enforced backoff in ms when applicable (deadline held by the
    /// coordinator; callers must check `may_attempt_api_at`).
    #[serde(default)]
    pub backoff_ms: Option<u64>,
}

/// Self-Healing Matrix Coordinator (PRD Doc 05 Sec 5).
/// Automatically handles disconnects, API outages, corrupt feeds, DB recovery,
/// storage pressure, SL rejection escalation, and Muse unavailability.
#[derive(Debug, Default)]
pub struct SelfHealingCoordinator {
    history: Vec<HealingActionRecord>,
    consecutive_api_errors: u32,
    /// Enforced API backoff deadline (Phase 5/6): computed backoff is
    /// held here, not just logged. Non-P0 callers must not attempt
    /// before this instant; P0 protection paths are exempt by policy
    /// at the call site, never by ignoring this state silently.
    api_backoff_until: Option<DateTime<Utc>>,
}

impl SelfHealingCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn compute_backoff_ms(attempt: u32) -> u64 {
        let base = (250u64 << attempt.min(7)).min(30_000);
        base + ((attempt as u64 * 137) % 250)
    }

    pub fn record_api_success(&mut self) {
        self.consecutive_api_errors = 0;
        self.api_backoff_until = None;
    }

    /// Record an API failure at `now`, enforce the computed backoff
    /// deadline, and return the backoff in ms.
    pub fn record_api_failure_at(&mut self, now: DateTime<Utc>) -> u64 {
        self.consecutive_api_errors += 1;
        let backoff = Self::compute_backoff_ms(self.consecutive_api_errors);
        self.api_backoff_until = Some(now + chrono::Duration::milliseconds(backoff as i64));
        backoff
    }

    pub fn backoff_remaining_ms_at(&self, now: DateTime<Utc>) -> u64 {
        match self.api_backoff_until {
            Some(until) if until > now => (until - now).num_milliseconds().max(0) as u64,
            _ => 0,
        }
    }

    pub fn may_attempt_api_at(&self, now: DateTime<Utc>) -> bool {
        self.backoff_remaining_ms_at(now) == 0
    }

    pub fn api_backoff_until(&self) -> Option<DateTime<Utc>> {
        self.api_backoff_until
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_trigger(
        &mut self,
        trigger: HealingTrigger,
        risk: &mut RiskGateway,
        market_data: &mut MarketDataStore,
        store: &SqliteStore,
        parquet: Option<&ParquetHistoricalStore>,
        metrics: &InternalMetrics,
    ) -> HealingActionRecord {
        let now = Utc::now();
        let rec = match trigger {
            HealingTrigger::WebSocketDisconnected { symbol, reason } => {
                metrics.ws_reconnects.fetch_add(1, Ordering::Relaxed);
                let quarantined = symbol.is_some();
                if let Some(ref sym) = symbol {
                    market_data.quarantine(sym, format!("WS disconnected: {reason}"));
                }
                warn!(reason = %reason, "Self-healing: WS disconnect -> reconnect + orderbook resync scheduled");
                HealingActionRecord {
                    trigger: "websocket_disconnected".into(),
                    action_taken: format!("Quarantined symbol if known; reconnect & snapshot rebuild still required ({reason})"),
                    resulting_mode: risk.mode(),
                    // Reconnect has not happened here: not resolved.
                    resolved: false,
                    at: now,
                    action_performed: quarantined,
                    backoff_ms: None,
                }
            }
            HealingTrigger::ExchangeApiFailure { consecutive_errors, detail } => {
                self.consecutive_api_errors = consecutive_errors.max(self.consecutive_api_errors + 1);
                metrics.api_errors.fetch_add(1, Ordering::Relaxed);
                let backoff = Self::compute_backoff_ms(self.consecutive_api_errors);
                // Enforce, don't just compute: hold the deadline.
                self.api_backoff_until =
                    Some(now + chrono::Duration::milliseconds(backoff as i64));
                if self.consecutive_api_errors >= 3 {
                    // Self-clearing entry pause, NOT the kill switch: a latched
                    // Emergency market-closes every healthy position into an
                    // outage and then stays silent until an operator resets it.
                    // 5 min, doubling per further failure, capped at 30 min.
                    let pause_secs = (300i64 << (self.consecutive_api_errors - 3).min(3)).min(1_800);
                    risk.trigger_transient_halt(
                        format!("Exchange API outage ({} consecutive failures): {detail}", self.consecutive_api_errors),
                        now + chrono::Duration::seconds(pause_secs),
                    );
                }
                warn!(consecutive = self.consecutive_api_errors, backoff_ms = backoff, "Self-healing: Exchange API error");
                HealingActionRecord {
                    trigger: "exchange_api_failure".into(),
                    action_taken: format!(
                        "Enforced {backoff}ms API backoff deadline{}",
                        if self.consecutive_api_errors >= 3 {
                            "; paused new entries (auto-resume); open positions keep their exchange-side SL"
                        } else {
                            "; entries not halted below 3 consecutive failures"
                        }
                    ),
                    resulting_mode: risk.mode(),
                    // Resolved only on a later recorded API success.
                    resolved: false,
                    at: now,
                    action_performed: true,
                    backoff_ms: Some(backoff),
                }
            }
            HealingTrigger::CorruptOrDesyncData { symbol, detail } => {
                metrics.stale_data_quarantines.fetch_add(1, Ordering::Relaxed);
                market_data.quarantine(&symbol, &detail);
                warn!(symbol = %symbol, detail = %detail, "Self-healing: Quarantined corrupt/desynced market feed");
                HealingActionRecord {
                    trigger: "corrupt_or_desync_data".into(),
                    action_taken: format!("Quarantined {symbol}; clean snapshot rebuild still required"),
                    resulting_mode: risk.mode(),
                    resolved: false,
                    at: now,
                    action_performed: true,
                    backoff_ms: None,
                }
            }
            HealingTrigger::DatabaseLockOrError { detail } => {
                let db_ok = store.health_check().is_ok();
                if !db_ok {
                    risk.trigger_emergency(format!("SQLite WAL health check failed: {detail}"));
                }
                HealingActionRecord {
                    trigger: "database_error".into(),
                    action_taken: if db_ok {
                        "Verified SQLite WAL integrity & recovered connection".into()
                    } else {
                        "Halted entries via Emergency Mode due to persistent DB failure".into()
                    },
                    resulting_mode: risk.mode(),
                    resolved: db_ok,
                    at: now,
                    action_performed: true,
                    backoff_ms: None,
                }
            }
            HealingTrigger::StopLossRejection { symbol, detail } => {
                // Protection failure: halt new entries until protection is
                // verified. This coordinator does NOT place orders, so it
                // must not claim SL recovery was executed.
                risk.trigger_emergency(format!(
                    "Hard SL rejection for {symbol}: {detail}; entries halted until protection verified"
                ));
                error!(symbol = %symbol, detail = %detail, "Self-healing: Hard SL rejection; entries halted, recovery NOT performed here");
                HealingActionRecord {
                    trigger: "stop_loss_rejection".into(),
                    action_taken: format!("Halted new entries for {symbol}; P0 SL recovery (retry or reduce-only close) still required from execution layer"),
                    resulting_mode: risk.mode(),
                    resolved: false,
                    at: now,
                    action_performed: true,
                    backoff_ms: None,
                }
            }
            HealingTrigger::StorageFull { free_gb } => {
                let mut pruned_files = 0usize;
                if let Some(pq) = parquet {
                    pruned_files = pq.enforce_rolling_retention().unwrap_or(0);
                }
                let pruned_rows = store.prune_old_audit_and_decisions(7).unwrap_or(0);
                warn!(free_gb, pruned_files, pruned_rows, "Self-healing: Storage pressure cleanup executed");
                HealingActionRecord {
                    trigger: "storage_full".into(),
                    action_taken: format!(
                        "Pruned {pruned_files} Parquet files & {pruned_rows} SQLite log rows; free-space recheck still required"
                    ),
                    resulting_mode: risk.mode(),
                    // Prune performed, but resolution needs a recheck.
                    resolved: false,
                    at: now,
                    action_performed: true,
                    backoff_ms: None,
                }
            }
            HealingTrigger::StrategyDegraded { strategy_id, live_expectancy_r } => {
                HealingActionRecord {
                    trigger: "strategy_degraded".into(),
                    action_taken: format!(
                        "Recorded degraded strategy '{strategy_id}' (live E[R]={live_expectancy_r:+.2}); suspension/rollback must be performed by adaptive-learning/runtime"
                    ),
                    resulting_mode: risk.mode(),
                    resolved: false,
                    at: now,
                    action_performed: false,
                    backoff_ms: None,
                }
            }
            HealingTrigger::MuseUnavailable => {
                // PRD Doc 05 Sec 5 & Doc 06 Sec 1: Trading stays 100% independent!
                info!("Self-healing: External Muse interface unavailable -> trading & P0 protection continue unaffected");
                HealingActionRecord {
                    trigger: "muse_unavailable".into(),
                    action_taken: "No-op on trading core: 100% AI-independent operation continues normally".into(),
                    resulting_mode: risk.mode(),
                    // Genuinely nothing to do: resolved, nothing performed.
                    resolved: true,
                    at: now,
                    action_performed: false,
                    backoff_ms: None,
                }
            }
        };

        self.history.push(rec.clone());
        if self.history.len() > 256 {
            self.history.drain(0..64);
        }
        rec
    }

    pub fn evaluate_resource_health(
        &mut self,
        res: &ResourceSnapshot,
        risk: &mut RiskGateway,
        market_data: &mut MarketDataStore,
        store: &SqliteStore,
        parquet: Option<&ParquetHistoricalStore>,
        metrics: &InternalMetrics,
    ) -> Option<HealingActionRecord> {
        if res.storage_critical {
            return Some(self.handle_trigger(
                HealingTrigger::StorageFull {
                    free_gb: res.disk_free_gb,
                },
                risk,
                market_data,
                store,
                parquet,
                metrics,
            ));
        }
        None
    }

    pub fn recent_actions(&self) -> &[HealingActionRecord] {
        &self.history
    }
}

#[cfg(test)]
mod honesty_tests {
    use super::*;
    use chrono::TimeZone;
    use domain::RiskHardLimits;
    use rust_decimal::Decimal;

    fn limits() -> RiskHardLimits {
        RiskHardLimits {
            min_order_risk_pct: Decimal::ZERO,
            max_risk_per_trade_pct: Decimal::new(75, 2),
            max_daily_drawdown_pct: Decimal::new(3, 0),
            max_weekly_drawdown_pct: Decimal::new(7, 0),
            max_total_drawdown_pct: Decimal::new(15, 0),
            max_leverage_hard_cap: Decimal::new(10, 0),
            min_leverage_policy: Decimal::ONE,
            max_open_positions: 4,
            max_portfolio_exposure_pct: Decimal::new(300, 0),
            mandatory_margin_reserve_pct: Decimal::new(30, 0),
            max_correlated_exposure_pct: Decimal::new(150, 0),
            correlation_threshold: 0.8,
            max_trades_per_day: 10,
            losing_streak_defensive_threshold: 3,
            losing_streak_preservation_threshold: 5,
            losing_streak_decay_secs: 86_400,
            losing_streak_decay_floor: 0,
            max_uncertainty_for_entry: 0.55,
            min_net_rr_ratio: Decimal::new(12, 1),
            signal_half_life_secs: 900,
            kill_switch_enabled: false,
        }
    }

    #[test]
    fn backoff_deadline_is_enforced_and_cleared_on_success() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 23, 0, 0, 0).unwrap();
        let mut sh = SelfHealingCoordinator::new();
        assert!(sh.may_attempt_api_at(t0));
        let backoff = sh.record_api_failure_at(t0);
        assert!(backoff > 0);
        assert!(!sh.may_attempt_api_at(t0));
        assert!(sh.backoff_remaining_ms_at(t0) > 0);
        assert!(sh.may_attempt_api_at(t0 + chrono::Duration::milliseconds(backoff as i64 + 1)));
        sh.record_api_failure_at(t0);
        sh.record_api_success();
        assert!(sh.may_attempt_api_at(t0));
        assert_eq!(sh.backoff_remaining_ms_at(t0), 0);
    }

    #[test]
    fn unperformed_actions_are_never_resolved() {
        let store = SqliteStore::open_in_memory().unwrap();
        let mut risk = RiskGateway::new(limits());
        let mut md = MarketDataStore::new(50, 50, 50, 10_000, 2000);
        let metrics = InternalMetrics::default();
        let mut sh = SelfHealingCoordinator::new();

        let rec = sh.handle_trigger(
            HealingTrigger::StrategyDegraded { strategy_id: "breakout".into(), live_expectancy_r: -0.4 },
            &mut risk, &mut md, &store, None, &metrics,
        );
        assert!(!rec.resolved && !rec.action_performed);

        let rec = sh.handle_trigger(
            HealingTrigger::StopLossRejection { symbol: Symbol::new("SOLUSDT"), detail: "-2021".into() },
            &mut risk, &mut md, &store, None, &metrics,
        );
        assert!(!rec.resolved);
        assert!(rec.action_performed); // entries halted
        assert!(!risk.mode().allows_new_entries());

        let rec = sh.handle_trigger(
            HealingTrigger::ExchangeApiFailure { consecutive_errors: 1, detail: "502".into() },
            &mut risk, &mut md, &store, None, &metrics,
        );
        assert!(!rec.resolved);
        assert!(rec.backoff_ms.unwrap() > 0);
        assert!(sh.api_backoff_until().is_some());
    }

    #[test]
    fn api_outage_pauses_entries_without_latching_kill_switch() {
        let tmp = std::env::temp_dir().join(format!("sh_pause_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let store = SqliteStore::open(tmp.join("e.db")).unwrap();
        let mut risk = RiskGateway::new(limits());
        let mut md = MarketDataStore::new(50, 50, 50, 10_000, 2000);
        let metrics = InternalMetrics::default();
        let mut sh = SelfHealingCoordinator::new();
        for _ in 0..3 {
            sh.handle_trigger(
                HealingTrigger::ExchangeApiFailure { consecutive_errors: 1, detail: "503".into() },
                &mut risk, &mut md, &store, None, &metrics,
            );
        }
        assert!(!risk.mode().allows_new_entries());
        assert!(!risk.is_kill_switch_active(), "outage must not flatten positions or need an operator");
        let (until, _) = risk.transient_halt().unwrap();
        assert!(*until > Utc::now() && *until <= Utc::now() + chrono::Duration::seconds(301));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
