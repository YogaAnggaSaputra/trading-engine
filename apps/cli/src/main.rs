use anyhow::Context;
use backtesting::{run_backtest, BacktestConfig};
use clap::{Parser, Subcommand};
use domain::{EngineConfig, Symbol, Timeframe};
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
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let cfg = if cli.config.exists() {
        EngineConfig::from_file(&cli.config).context("loading config")?
    } else {
        EngineConfig::default_paper()
    };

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
    }
    Ok(())
}
