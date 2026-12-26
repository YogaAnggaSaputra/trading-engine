use anyhow::Context;
use backtesting::{run_backtest, BacktestConfig};
use clap::{Parser, Subcommand};
use domain::{EngineConfig, ExecutionMode, PriorityLevel, Symbol, Timeframe};
use exchange_adapter::{BinanceFuturesAdapter, ExchangeAdapter};
use persistence::{ParquetHistoricalStore, SqliteStore};
use simulation::{generate_synthetic_candles, ExecutionCostModel};
use std::path::PathBuf;
use uuid::Uuid;
use validation::run_walk_forward_validation;

#[derive(Parser, Debug)]
#[command(
    name = "trading-engine-cli",
    about = "Operator CLI for Autonomous Quantitative Trading Engine (local privileged controls)"
)]
struct Cli {
    #[arg(short, long, default_value = "config/default.toml")]
    config: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Validate TOML configuration against VPS and hard risk bounds
    ValidateConfig,
    /// Export complete OpenAPI 3.1 JSON specification for Muse from Meta connector setup
    ExportOpenapi {
        #[arg(short, long, default_value = "docs/openapi.json")]
        out: PathBuf,
    },
    /// Run deterministic cost-aware backtest (fee, funding, spread, slippage)
    Backtest {
        #[arg(short, long, default_value = "BTCUSDT")]
        symbol: String,
        #[arg(short, long, default_value_t = 360)]
        bars: usize,
    },
    /// Run Walk-Forward + Block Bootstrap out-of-sample validation
    WalkForward {
        #[arg(short, long, default_value = "BTCUSDT")]
        symbol: String,
        #[arg(short, long, default_value_t = 600)]
        bars: usize,
        #[arg(short, long, default_value_t = 4)]
        folds: usize,
    },
    /// Approve a pending strategy change proposal submitted via Muse/OpenAPI (local operator only!)
    ApproveStrategy {
        #[arg(long)]
        proposal_id: Uuid,
    },
    /// Generate a fresh bearer token & HMAC secret pair for Muse OpenAPI connector
    GenerateMuseCredentials,
    /// Show concise local engine status from SQLite WAL (equity, open positions, kill switch, recent trades)
    Status,
    /// Activate local operator Kill Switch (daemon halts all new entries immediately)
    TriggerKillSwitch {
        #[arg(long, default_value = "Local operator CLI kill switch")]
        reason: String,
    },
    /// Reset local operator Kill Switch to safe Recovery posture
    ResetKillSwitch,
    /// Check the Binance account before the bot starts on it (reads only, sends no order)
    CheckAccount {
        /// Refuse when the futures wallet holds more than this
        #[arg(long)]
        max_usdt: Option<rust_decimal::Decimal>,
    },
    /// Emergency panic button: cancel all open orders & close all open Binance Futures positions via reduceOnly
    EmergencyCloseAll {
        #[arg(long, default_value_t = false)]
        confirm: bool,
    },
    /// Create a consistent online WAL-safe backup of the SQLite database (`VACUUM INTO`)
    BackupDb {
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Backfill real historical Binance Futures klines into daily Zstd Parquet files (eliminates synthetic_fallback)
    BackfillKlines {
        /// Comma-separated symbols, e.g. `BTCUSDT,ETHUSDT,SOLUSDT`
        #[arg(short, long, default_value = "BTCUSDT")]
        symbols: String,
        /// Number of historical days to fetch (1..=90)
        #[arg(short, long, default_value_t = 30)]
        days: u32,
        /// Candle timeframe (`5m` or `1h`)
        #[arg(short, long, default_value = "5m")]
        timeframe: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if !cli.config.exists() {
        anyhow::bail!(
            "config file not found: {} (pass --config <path>; no silent paper fallback)",
            cli.config.display()
        );
    }
    let cfg = EngineConfig::from_file(&cli.config).context("loading config")?;

    match cli.command {
        Commands::ValidateConfig => {
            cfg.validate()?;
            println!(
                "OK: Configuration valid (mode={:?}, exchange={}, max_risk={}%, max_lev={}x, app_ram_budget={}MB)",
                cfg.engine.mode,
                cfg.exchange.name,
                cfg.risk.max_risk_per_trade_pct,
                cfg.risk.max_leverage_hard_cap,
                cfg.resources.app_ram_budget_mb
            );
        }
        Commands::ExportOpenapi { out } => {
            if let Some(parent) = out.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let spec = api::openapi_json_pretty();
            std::fs::write(&out, &spec)?;
            println!("Exported OpenAPI specification ({} bytes) to {}", spec.len(), out.display());
        }
        Commands::Backtest { symbol, bars } => {
            let sym = Symbol::new(symbol);
            let parquet =
                ParquetHistoricalStore::new(&cfg.storage.parquet_dir, cfg.storage.retention_days)?;
            let parquet_candles = parquet
                .read_candles_for_symbol(&sym, Timeframe::M5, bars)
                .unwrap_or_default();
            let (candles, data_source) = if parquet_candles.len() >= 80 {
                (parquet_candles, "parquet_historical")
            } else {
                (
                    generate_synthetic_candles(
                        sym.as_str(),
                        Timeframe::M5,
                        bars,
                        90_000.0,
                        0.0005,
                        0.0035,
                    ),
                    "synthetic_fallback",
                )
            };
            let bt_cfg = BacktestConfig {
                symbol: sym,
                initial_equity_usdt: cfg.engine.initial_equity_usdt,
                cost_model: ExecutionCostModel::default(),
                warmup_bars: 30,
            };
            let report = run_backtest(&candles, &bt_cfg, &cfg.risk, None);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "data_source": data_source,
                    "bars_loaded": candles.len(),
                    "report": report,
                }))?
            );
        }
        Commands::WalkForward { symbol, bars, folds } => {
            let sym = Symbol::new(symbol);
            let parquet =
                ParquetHistoricalStore::new(&cfg.storage.parquet_dir, cfg.storage.retention_days)?;
            let parquet_candles = parquet
                .read_candles_for_symbol(&sym, Timeframe::M5, bars)
                .unwrap_or_default();
            let (candles, data_source) = if parquet_candles.len() >= 180 {
                (parquet_candles, "parquet_historical")
            } else {
                (
                    generate_synthetic_candles(
                        sym.as_str(),
                        Timeframe::M5,
                        bars,
                        90_000.0,
                        0.0005,
                        0.0035,
                    ),
                    "synthetic_fallback",
                )
            };
            let bt_cfg = BacktestConfig {
                symbol: sym,
                initial_equity_usdt: cfg.engine.initial_equity_usdt,
                cost_model: ExecutionCostModel::default(),
                warmup_bars: 30,
            };
            let wf = run_walk_forward_validation(&candles, &bt_cfg, &cfg.risk, folds, 3);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "data_source": data_source,
                    "bars_loaded": candles.len(),
                    "walk_forward": wf,
                }))?
            );
        }
        Commands::ApproveStrategy { proposal_id } => {
            let store = SqliteStore::open(&cfg.storage.sqlite_path)?;
            if store.approve_strategy_proposal(proposal_id)? {
                println!("APPROVED strategy proposal {proposal_id}");
            } else {
                println!("Proposal {proposal_id} not found or already reviewed");
            }
        }
        Commands::GenerateMuseCredentials => {
            let token = format!("muse_tok_{}_{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let secret = format!("muse_hmac_{}_{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let hash = security::sha256_hex(token.as_bytes());
            println!("MUSE_API_BEARER_TOKEN={token}");
            println!("MUSE_API_HMAC_SECRET={secret}");
            println!("TOKEN_SHA256_HASH={hash}");
            println!("# Scopes allowed: read_market, run_analysis, run_backtest, paper_trading, read_performance, propose_strategy_change");
            println!("# Permanently blocked: live_order_execution, reset_kill_switch, ssh_access, read_exchange_secrets, withdrawal");
        }
        Commands::Status => {
            let store = SqliteStore::open(&cfg.storage.sqlite_path)?;
            let open_pos = store.load_open_positions()?;
            let recent_trades = store.list_recent_trades(20)?;
            let ks = store
                .get_system_state("kill_switch_override")?
                .unwrap_or_else(|| "none".into());
            let risk_state = store
                .get_system_state("portfolio_risk_state")?
                .unwrap_or_else(|| "{}".into());
            let op_mode = store
                .load_operational_mode()?
                .map(|m| format!("{m:?}"))
                .unwrap_or_else(|| "Unknown".into());
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "engine_name": cfg.engine.name,
                    "execution_mode": cfg.engine.mode,
                    "testnet": cfg.exchange.testnet,
                    "operational_mode": op_mode,
                    "kill_switch_override": ks,
                    "open_positions": open_pos.len(),
                    "open_symbols": open_pos.iter().map(|p| p.symbol.as_str()).collect::<Vec<_>>(),
                    "recent_closed_trades": recent_trades.len(),
                    "persisted_risk_state": serde_json::from_str::<serde_json::Value>(&risk_state).unwrap_or(serde_json::Value::Null),
                }))?
            );
        }
        Commands::TriggerKillSwitch { reason } => {
            let store = SqliteStore::open(&cfg.storage.sqlite_path)?;
            let payload = serde_json::json!({
                "active": true,
                "reason": reason,
                "updated_at": chrono::Utc::now().to_rfc3339(),
            });
            store.set_system_state("kill_switch_override", &payload.to_string())?;
            println!("KILL SWITCH ACTIVATED in SQLite state ({reason}). Daemon will halt all new entries on next tick.");
        }
        Commands::ResetKillSwitch => {
            let store = SqliteStore::open(&cfg.storage.sqlite_path)?;
            let payload = serde_json::json!({
                "active": false,
                "reason": "operator_reset_to_recovery",
                "updated_at": chrono::Utc::now().to_rfc3339(),
            });
            store.set_system_state("kill_switch_override", &payload.to_string())?;
            println!("KILL SWITCH RESET recorded in SQLite. Daemon will transition to Recovery posture on next tick.");
        }
        Commands::CheckAccount { max_usdt } => {
            let adapter = signed_adapter(&cfg).await?;
            adapter.verify_one_way_mode().await?;
            let wallet = adapter.fetch_account_balance().await?.total_wallet_balance;
            let positions = adapter.fetch_open_positions().await?;
            let orders = adapter.fetch_open_orders(None).await?;
            println!("Saldo futures: {wallet} USDT, posisi terbuka: {}, order terpasang: {}", positions.len(), orders.len());
            // The bot takes over whatever it finds on the account.
            if !positions.is_empty() || !orders.is_empty() {
                anyhow::bail!("akun harus kosong dulu: tutup posisi dan batalkan order yang ada, bot akan menganggapnya miliknya");
            }
            if let Some(max) = max_usdt.filter(|m| wallet > *m) {
                anyhow::bail!("saldo futures {wallet} USDT melebihi {max}: pindahkan sisanya ke Spot, bot memakai seluruh dompet futures");
            }
            println!("OK: akun siap dipakai bot");
        }
        Commands::EmergencyCloseAll { confirm } => {
            if !confirm {
                anyhow::bail!(
                    "Safety guard: pass `--confirm` explicitly to cancel all open orders and market-close all live positions."
                );
            }
            if cfg.engine.mode != ExecutionMode::Live {
                println!("Config mode is {:?} (not live); no live Binance positions touched.", cfg.engine.mode);
                return Ok(());
            }
            // Kill switch FIRST so a running daemon cannot re-enter while
            // we flatten. (Operator must still stop daemon: no inter-process
            // lock exists — documented gap.)
            let store = SqliteStore::open(&cfg.storage.sqlite_path)?;
            let payload = serde_json::json!({
                "active": true, "reason": "emergency_close_all_cli",
                "updated_at": chrono::Utc::now().to_rfc3339(),
            });
            store.set_system_state("kill_switch_override", &payload.to_string())
                .context("persisting kill_switch_override before emergency close")?;
            println!("Kill switch persisted. Stop the daemon if it is running.");

            let adapter = signed_adapter(&cfg).await?;
            adapter.verify_one_way_mode().await
                .context("verifying One-Way mode before emergency close")?;
            let positions = adapter.fetch_open_positions().await?;
            println!("Found {} open Binance Futures positions.", positions.len());
            let mut failures: Vec<String> = Vec::new();
            for pos in positions {
                if pos.quantity <= rust_decimal::Decimal::ZERO { continue; }
                let Some(side) = pos.side else {
                    failures.push(format!("{}: unknown side", pos.symbol));
                    continue;
                };
                let mut remaining = pos.quantity;
                let mut flat = false;
                for attempt in 0..cfg.protection.emergency_close_max_attempts.max(1) {
                    // Deterministic id (hash of intent+generation), reserved
                    // in SQLite before send like every other order.
                    let intent = format!("emergency_close_all|{}|{:?}|{}|_a{}",
                        pos.symbol, side, remaining.normalize(), attempt);
                    let cid = execution::deterministic_client_id("EMG", &intent, 0);
                    let req = domain::OrderRequest {
                        client_order_id: cid.clone(),
                        idempotency_key: intent,
                        position_id: None,
                        symbol: pos.symbol.clone(),
                        side: side.exit_order_side(),
                        order_type: domain::OrderType::Market,
                        quantity: remaining,
                        price: None,
                        stop_price: None,
                        reduce_only: true,
                        time_in_force: domain::TimeInForce::Ioc,
                        trigger_type: domain::TriggerType::MarkPrice,
                    };
                    if let Err(e) = store.reserve_order_idempotent(&req) {
                        eprintln!("WARN reserve {}: {e}", pos.symbol);
                    }
                    match adapter.place_order(&req, PriorityLevel::P0).await {
                        Ok(fill) => {
                            let _ = store.record_order_fill(&fill);
                            println!("close attempt {} {} filled={} status={:?}",
                                attempt, pos.symbol, fill.filled_qty, fill.status);
                        }
                        Err(e) => eprintln!("close attempt {attempt} {} error: {e}", pos.symbol),
                    }
                    // Verify flat from exchange truth, never from Ok(fill).
                    match adapter.fetch_open_positions().await {
                        Ok(now) => {
                            match now.iter().find(|p| p.symbol == pos.symbol
                                && p.quantity > rust_decimal::Decimal::ZERO) {
                                None => { flat = true; break; }
                                Some(p) => { remaining = p.quantity; }
                            }
                        }
                        Err(e) => eprintln!("flat check {} failed: {e}", pos.symbol),
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(
                        cfg.protection.backoff_for_retry(attempt + 1))).await;
                }
                if flat {
                    // Only now cancel leftover SL/TP/WTP, and verify gone.
                    match adapter.cancel_all_orders(&pos.symbol, PriorityLevel::P0).await {
                        Ok(()) => {
                            match adapter.fetch_open_orders(Some(&pos.symbol)).await {
                                Ok(orders) if orders.is_empty() => {
                                    println!("CLOSED+FLAT {} {:?} (orders verified gone)", pos.symbol, side);
                                }
                                Ok(orders) => failures.push(format!(
                                    "{}: flat but {} orders remain", pos.symbol, orders.len())),
                                Err(e) => failures.push(format!("{}: order verify failed: {e}", pos.symbol)),
                            }
                        }
                        Err(e) => failures.push(format!("{}: cancel_all failed: {e}", pos.symbol)),
                    }
                } else {
                    failures.push(format!("{}: NOT verified flat, remaining={remaining}", pos.symbol));
                }
            }
            // A position that closed by itself just before can leave its other orders behind.
            let leftover: std::collections::HashSet<Symbol> =
                adapter.fetch_open_orders(None).await?.into_iter().map(|o| o.symbol).collect();
            for sym in &leftover {
                if let Err(e) = adapter.cancel_all_orders(sym, PriorityLevel::P0).await {
                    failures.push(format!("{sym}: cancel_all failed: {e}"));
                }
            }
            if !leftover.is_empty() {
                let still = adapter.fetch_open_orders(None).await?.len();
                println!("Cancelled leftover orders on {} symbols, {still} remain.", leftover.len());
                if still > 0 {
                    failures.push(format!("{still} orders remain"));
                }
            }
            if failures.is_empty() {
                println!("Emergency close complete; all positions verified flat; kill switch engaged.");
            } else {
                anyhow::bail!("emergency close INCOMPLETE: {}", failures.join("; "));
            }
        }
        Commands::BackupDb { out } => {
            let store = SqliteStore::open(&cfg.storage.sqlite_path)?;
            store.backup_to_file(&out)?;
            let check_store = SqliteStore::open(&out)?;
            check_store.health_check()?;
            println!("Backed up & verified SQLite WAL database cleanly to {}", out.display());
        }
        Commands::BackfillKlines {
            symbols,
            days,
            timeframe,
        } => {
            let tf = match timeframe.to_lowercase().as_str() {
                "1h" | "h1" => Timeframe::H1,
                "5m" | "m5" => Timeframe::M5,
                other => anyhow::bail!("Unsupported timeframe '{other}'; use '5m' or '1h'"),
            };
            let days_clamped = days.clamp(1, 90);
            let target_bars = match tf {
                Timeframe::M5 => (days_clamped as usize) * 288,
                Timeframe::H1 => (days_clamped as usize) * 24,
                _ => (days_clamped as usize) * 288,
            };
            let parquet =
                ParquetHistoricalStore::new(&cfg.storage.parquet_dir, cfg.storage.retention_days)?;
            let adapter = BinanceFuturesAdapter::new(&cfg.exchange, None, None)?;
            let cutoff_ms = chrono::Utc::now().timestamp_millis() - (days_clamped as i64) * 86_400_000;

            for raw_sym in symbols.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                let sym = Symbol::new(raw_sym.to_uppercase());
                let mut end_ms: Option<i64> = None;
                let mut collected: Vec<domain::Candle> = Vec::with_capacity(target_bars);
                let mut pages = 0usize;
                while collected.len() < target_bars && pages < 40 {
                    let batch = adapter
                        .fetch_candles_before(&sym, tf, end_ms, 1000)
                        .await
                        .with_context(|| format!("fetching {sym} {timeframe} page {pages}"))?;
                    if batch.is_empty() {
                        break;
                    }
                    let oldest_open_ms = batch[0].open_time.timestamp_millis();
                    let closed_only: Vec<_> = batch.into_iter().filter(|c| c.is_closed).collect();
                    collected.extend(closed_only);
                    if oldest_open_ms <= cutoff_ms {
                        break;
                    }
                    end_ms = Some(oldest_open_ms.saturating_sub(1));
                    pages += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
                collected.sort_by_key(|c| c.open_time);
                collected.dedup_by_key(|c| c.open_time);

                let mut by_day: std::collections::BTreeMap<String, Vec<domain::Candle>> =
                    std::collections::BTreeMap::new();
                for c in collected {
                    let tag = c.close_time.format("%Y%m%d").to_string();
                    by_day.entry(tag).or_default().push(c);
                }
                let mut total_written = 0usize;
                let day_count = by_day.len();
                for (tag, day_candles) in by_day {
                    total_written += day_candles.len();
                    parquet.write_candles(&sym, tf, &tag, &day_candles)?;
                }
                println!(
                    "BACKFILLED {sym} {timeframe}: {total_written} closed candles across {day_count} UTC day partitions into {}",
                    cfg.storage.parquet_dir
                );
            }
        }
    }
    Ok(())
}

/// Connection with the API key from the environment, never from the config.
async fn signed_adapter(cfg: &EngineConfig) -> anyhow::Result<BinanceFuturesAdapter> {
    let var = |name: &str| {
        std::env::var(name).ok().filter(|s| !s.trim().is_empty()).with_context(|| format!("{name} is not set"))
    };
    let (key, secret) = (var("BINANCE_FUTURES_API_KEY")?, var("BINANCE_FUTURES_API_SECRET")?);
    let adapter = BinanceFuturesAdapter::new(&cfg.exchange, Some(key), Some(secret))?;
    let _ = adapter.sync_clock_offset().await;
    Ok(adapter)
}
