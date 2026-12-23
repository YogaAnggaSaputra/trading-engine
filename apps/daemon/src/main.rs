use anyhow::Context;
use api::{build_router, ApiState};
use clap::Parser;
use domain::{EngineConfig, ExecutionMode};
use exchange_adapter::{BinanceFuturesAdapter, ExchangeAdapter, PaperExchangeAdapter};
use observability::init_logging;
use persistence::{ParquetHistoricalStore, SqliteStore};
use runtime::EngineRuntime;
use security::{ApiScope, AuthRegistry};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tracing::{info, warn};

#[derive(Parser, Debug)]
#[command(
    name = "trading-engine-daemon",
    about = "24/7 Headless Autonomous Predictive Quantitative Trading Engine (Binance Futures, Zero AI)"
)]
struct Args {
    #[arg(short, long, default_value = "config/default.toml")]
    config: PathBuf,

    #[arg(long, default_value_t = false)]
    json_logs: bool,

    #[arg(long, default_value_t = true)]
    require_hmac: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    // Missing config is a HARD ERROR: silently falling back to paper
    // defaults on an operator typo is config dishonesty (Phase 0).
    if !args.config.exists() {
        anyhow::bail!(
            "config file not found: {} (pass --config <path>; no silent paper fallback)",
            args.config.display()
        );
    }
    let cfg = EngineConfig::from_file(&args.config).context("loading EngineConfig")?;
    cfg.validate().context("validating EngineConfig")?;

    let _log_guard = init_logging(&cfg.storage.logs_dir, args.json_logs);

    // Strictly bound Rayon thread pool for 2-Core VPS safety (PRD Doc 02 Sec 2)
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(cfg.engine.rayon_threads)
        .build_global();

    let store = SqliteStore::open(&cfg.storage.sqlite_path).context("opening SQLite WAL")?;
    let parquet = ParquetHistoricalStore::new(&cfg.storage.parquet_dir, cfg.storage.retention_days)
        .context("initializing Parquet Zstd store")?;

    let exchange: Arc<dyn ExchangeAdapter> = match cfg.engine.mode {
        ExecutionMode::Live => {
            let api_key = std::env::var("BINANCE_FUTURES_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty());
            let api_secret = std::env::var("BINANCE_FUTURES_API_SECRET")
                .ok()
                .filter(|s| !s.trim().is_empty());
            if api_key.is_none() || api_secret.is_none() {
                anyhow::bail!(
                    "CONFIG BLOCK: Live mode requires BINANCE_FUTURES_API_KEY and BINANCE_FUTURES_API_SECRET in environment (e.g. /etc/trading-engine/env)."
                );
            }
            let adapter = BinanceFuturesAdapter::new(&cfg.exchange, api_key, api_secret)?;
            match adapter.sync_clock_offset().await {
                Ok(offset) => info!(clock_offset_ms = offset, "Synchronized Binance Futures server clock offset"),
                Err(e) => warn!(error = %e, "Failed initial Binance clock offset sync; continuing with local clock"),
            }
            // Fail fast if Binance Futures account is accidentally left in Hedge Mode
            // (reduceOnly=true Hard SL & exits require One-Way Mode!).
            adapter
                .verify_one_way_mode()
                .await
                .context("verifying Binance Futures One-Way Position Mode")?;
            info!("Verified Binance Futures One-Way Position Mode (reduceOnly SL/TP compatible)");
            Arc::new(adapter)
        }
        ExecutionMode::Shadow => {
            // Shadow Mode: connects to REAL Binance Futures public REST + WebSocket market data
            // with ZERO API keys required and ZERO live orders placed!
            let adapter = BinanceFuturesAdapter::new(&cfg.exchange, None, None)?;
            match adapter.sync_clock_offset().await {
                Ok(offset) => info!(clock_offset_ms = offset, "Shadow mode synchronized Binance Futures server clock offset"),
                Err(e) => warn!(error = %e, "Shadow mode failed initial Binance clock offset sync; continuing with local clock"),
            }
            Arc::new(adapter)
        }
        ExecutionMode::Paper => {
            let paper_syms: Vec<String> = if cfg.exchange.universe.is_empty() {
                vec![
                    "BTCUSDT".into(),
                    "ETHUSDT".into(),
                    "SOLUSDT".into(),
                    "XRPUSDT".into(),
                    "DOGEUSDT".into(),
                ]
            } else {
                cfg.exchange.universe.clone()
            };
            Arc::new(PaperExchangeAdapter::new(
                cfg.engine.initial_equity_usdt,
                &paper_syms,
            ))
        }
    };

    if cfg.engine.shadow_mode {
        tracing::warn!("==============================================================");
        tracing::warn!("SHADOW MODE ACTIVE (engine.shadow_mode=true): ALL entry execution BLOCKED (legacy + pullback + momentum). Scanning/classification/ranking/sizing/logging continue; would-be entries persisted to decision_logs. Existing-position protection unaffected. NO entry orders will be sent.");
        tracing::warn!("==============================================================");
    }
    if cfg.engine.shadow_fixture_injection_enabled {
        tracing::warn!("SHADOW FIXTURE INJECTION ACTIVE (engine.shadow_fixture_injection_enabled=true): one deterministic fixture candidate per run through the same gates, tagged source=fixture, blocked at the shadow gate. Positive control only; excluded from organic statistics.");
    }
    if cfg.risk.kill_switch_enabled {
        tracing::error!("kill_switch_enabled=true in config: RiskGateway starts in Emergency, NO new entries will be approved");
    }
    if !cfg.api.enable_openapi {
        warn!("api.enable_openapi=false is NOT yet wired in crates/api: /openapi.json will still be served");
    }
    if !cfg.notification.store_in_db {
        warn!("notification.store_in_db=false is NOT yet wired in crates/notification: notifications may still be stored");
    }
    if cfg.exchange.allow_tradfi_perpetuals {
        warn!("allow_tradfi_perpetuals=true: TradFi perps included in specs; requires signed Binance TradFi agreement");
    }
    let rt = EngineRuntime::new(cfg.clone(), exchange, store, parquet)?;
    if let Err(e) = rt.bootstrap().await {
        // Live: never enter trading loops against unknown exchange state.
        if cfg.engine.mode == ExecutionMode::Live {
            anyhow::bail!("startup bootstrap/reconciliation failed in LIVE mode, refusing to trade: {e}");
        }
        warn!(error = %e, "Startup bootstrap finished with warnings; continuing in self-healing mode (paper/shadow only)");
    }

    // Configure least-privilege Muse OpenAPI token from environment.
    // SECURITY INVARIANT: Live mode strictly forbids hardcoded fallback dev credentials!
    let mut auth = AuthRegistry::default();
    let (muse_token, muse_hmac) = match (
        std::env::var("MUSE_API_BEARER_TOKEN").ok().filter(|s| !s.trim().is_empty()),
        std::env::var("MUSE_API_HMAC_SECRET").ok().filter(|s| !s.trim().is_empty()),
    ) {
        (Some(t), Some(s)) => {
            if cfg.engine.mode == ExecutionMode::Live
                && (t.contains("change-in-prod") || s.contains("change-in-prod"))
            {
                anyhow::bail!(
                    "SECURITY BLOCK: Live mode refuses placeholder MUSE_API credentials. Run `trading-engine-cli generate-muse-credentials`."
                );
            }
            (t, s)
        }
        _ if cfg.engine.mode == ExecutionMode::Live => {
            anyhow::bail!(
                "SECURITY BLOCK: MUSE_API_BEARER_TOKEN and MUSE_API_HMAC_SECRET MUST be set in Live mode. Run `trading-engine-cli generate-muse-credentials`."
            );
        }
        _ => {
            warn!("Using dev fallback MUSE_API credentials (allowed ONLY in Paper/Shadow mode)");
            (
                "dev-muse-readonly-token-change-in-prod".into(),
                "dev-muse-hmac-secret-change-in-prod".into(),
            )
        }
    };
    auth.register_token(
        "muse-connector-primary",
        &muse_token,
        muse_hmac,
        ApiScope::default_muse_scopes(),
    )?;

    let api_state = ApiState::new(
        Arc::clone(&rt),
        Arc::new(RwLock::new(auth)),
        args.require_hmac,
        cfg.api.hmac_window_secs,
        cfg.api.rate_limit_rpm,
    );

    let bg_handles = rt.spawn_background_loops();
    let app = build_router(api_state);
    let listener = tokio::net::TcpListener::bind(&cfg.api.bind_addr)
        .await
        .with_context(|| format!("binding API gateway on {}", cfg.api.bind_addr))?;

    info!(
        bind_addr = %cfg.api.bind_addr,
        openapi = format!("http://{}/openapi.json", cfg.api.bind_addr),
        observatory_ui = format!("http://{}/", cfg.api.bind_addr),
        mode = ?cfg.engine.mode,
        "Autonomous Quantitative Trading Engine online (Zero AI, 24/7 Headless + Tailscale Observatory)"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    for h in bg_handles {
        h.abort();
    }
    rt.persist_risk_state();
    if let Err(e) = rt.store.wal_checkpoint_truncate() {
        tracing::warn!(error = %e, "SQLite WAL checkpoint on shutdown returned error");
    }
    info!("Engine shut down cleanly after saving risk state and SQLite WAL checkpoints");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            info!("SIGINT (Ctrl+C) received; stopping background tasks cleanly");
        }
        _ = terminate => {
            info!("SIGTERM (systemd stop/restart) received; stopping background tasks cleanly");
        }
    }
}
