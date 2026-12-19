use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;
use utoipa::ToSchema;

/// Initializes structured logging with daily log rotation (keeps storage under budget).
pub fn init_logging(log_dir: impl AsRef<Path>, json_format: bool) -> Option<WorkerGuard> {
    let _ = std::fs::create_dir_all(log_dir.as_ref());
    let file_appender = tracing_appender::rolling::daily(log_dir.as_ref(), "trading-engine.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,reqwest=warn,hyper=warn,tungstenite=warn"));

    let res = if json_format {
        tracing_subscriber::registry()
            .with(env_filter)
            .with(tracing_subscriber::fmt::layer().json().with_writer(non_blocking))
            .with(tracing_subscriber::fmt::layer().compact())
            .try_init()
    } else {
        tracing_subscriber::registry()
            .with(env_filter)
            .with(tracing_subscriber::fmt::layer().compact().with_writer(non_blocking))
            .with(tracing_subscriber::fmt::layer().compact())
            .try_init()
    };

    if res.is_ok() {
        Some(guard)
    } else {
        None
    }
}

#[derive(Debug, Default)]
pub struct InternalMetrics {
    pub market_events_processed: AtomicU64,
    pub ws_reconnects: AtomicU64,
    pub api_errors: AtomicU64,
    pub orders_submitted: AtomicU64,
    pub orders_rejected: AtomicU64,
    pub duplicate_orders_blocked: AtomicU64,
    pub sl_rejections_recovered: AtomicU64,
    pub stale_data_quarantines: AtomicU64,
    pub reconciliations_run: AtomicU64,
    pub mismatches_resolved: AtomicU64,
    pub last_event_latency_us: AtomicU64,
    pub max_event_latency_us: AtomicU64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MetricsSnapshot {
    pub market_events_processed: u64,
    pub ws_reconnects: u64,
    pub api_errors: u64,
    pub orders_submitted: u64,
    pub orders_rejected: u64,
    pub duplicate_orders_blocked: u64,
    pub sl_rejections_recovered: u64,
    pub stale_data_quarantines: u64,
    pub reconciliations_run: u64,
    pub mismatches_resolved: u64,
    pub last_event_latency_us: u64,
    pub max_event_latency_us: u64,
    pub captured_at: DateTime<Utc>,
}

impl InternalMetrics {
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn record_latency_us(&self, us: u64) {
        self.last_event_latency_us.store(us, Ordering::Relaxed);
        let mut cur = self.max_event_latency_us.load(Ordering::Relaxed);
        while us > cur {
            match self.max_event_latency_us.compare_exchange(
                cur,
                us,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            market_events_processed: self.market_events_processed.load(Ordering::Relaxed),
            ws_reconnects: self.ws_reconnects.load(Ordering::Relaxed),
            api_errors: self.api_errors.load(Ordering::Relaxed),
            orders_submitted: self.orders_submitted.load(Ordering::Relaxed),
            orders_rejected: self.orders_rejected.load(Ordering::Relaxed),
            duplicate_orders_blocked: self.duplicate_orders_blocked.load(Ordering::Relaxed),
            sl_rejections_recovered: self.sl_rejections_recovered.load(Ordering::Relaxed),
            stale_data_quarantines: self.stale_data_quarantines.load(Ordering::Relaxed),
            reconciliations_run: self.reconciliations_run.load(Ordering::Relaxed),
            mismatches_resolved: self.mismatches_resolved.load(Ordering::Relaxed),
            last_event_latency_us: self.last_event_latency_us.load(Ordering::Relaxed),
            max_event_latency_us: self.max_event_latency_us.load(Ordering::Relaxed),
            captured_at: Utc::now(),
        }
    }
}
