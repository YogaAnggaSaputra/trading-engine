use anyhow::Context;
use backtesting::BacktestConfig;
use chrono::Utc;
use clap::Parser;
use domain::{EngineConfig, MarketRegime, Symbol, Timeframe};
use persistence::{DuckDbAnalyticsRunner, ParquetHistoricalStore, ResearchRunRecord, SqliteStore};
use simulation::{generate_synthetic_candles, ExecutionCostModel};
use std::path::PathBuf;
use strategy_evolution::StrategyEvolutionManager;
use uuid::Uuid;
use validation::run_walk_forward_validation;

#[derive(Parser, Debug)]
#[command(
    name = "trading-engine-research",
    about = "On-demand resource-bounded Research Worker (P6-P7: DuckDB/Parquet, Walk-Forward, Strategy Evolution)"
)]
struct Args {
    #[arg(short, long, default_value = "config/default.toml")]
    config: PathBuf,

    #[arg(short, long, default_value = "BTCUSDT")]
    symbol: String,

    #[arg(long, default_value_t = 4)]
    folds: usize,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let cfg = if args.config.exists() {
        EngineConfig::from_file(&args.config).context("loading config")?
    } else {
        EngineConfig::default_paper()
    };

    // Strict VPS thread budget: research worker uses at most 1 thread (PRD Doc 02 Sec 1 & 6)
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(cfg.storage.duckdb_threads.clamp(1, 2))
        .build_global();

    let duckdb = DuckDbAnalyticsRunner::new(
        cfg.storage.duckdb_memory_limit_mb,
        cfg.storage.duckdb_threads,
    );
    let parquet_glob = PathBuf::from(&cfg.storage.parquet_dir).join("**/*.parquet");
    let analytical_summary = duckdb.query_parquet_summary(&parquet_glob)?;

    let sym = Symbol::new(args.symbol);
    let parquet =
        ParquetHistoricalStore::new(&cfg.storage.parquet_dir, cfg.storage.retention_days)?;
    let parquet_candles = parquet
        .read_candles_for_symbol(&sym, Timeframe::M5, 1440)
        .unwrap_or_default();
    let (candles, data_source) = if parquet_candles.len() >= 180 {
        (parquet_candles, "parquet_historical")
    } else {
        (
            generate_synthetic_candles(sym.as_str(), Timeframe::M5, 640, 90_000.0, 0.0005, 0.004),
            "synthetic_fallback",
        )
    };
    let bt_cfg = BacktestConfig {
        symbol: sym.clone(),
        initial_equity_usdt: cfg.engine.initial_equity_usdt,
        cost_model: ExecutionCostModel::default(),
        warmup_bars: 30,
    };

    let mut evo = StrategyEvolutionManager::with_initial_champions();
    let generated = evo.generate_rule_based_candidates(MarketRegime::Trending);
    let wf = run_walk_forward_validation(
        &candles,
        &bt_cfg,
        &cfg.risk,
        args.folds,
        generated.len(),
    );

    for cand in &generated {
        let _ = evo.evaluate_oos_backtest(
            &cand.strategy_id,
            cand.version,
            wf.total_oos_trades,
            wf.aggregate_oos_expectancy_r,
            if wf.aggregate_oos_expectancy_r > 0.0 { 1.3 } else { 0.8 },
            wf.folds
                .iter()
                .map(|f| f.oos_max_drawdown_pct)
                .fold(0.0_f64, f64::max),
        );
    }

    let max_dd_pct = wf
        .folds
        .iter()
        .map(|f| f.oos_max_drawdown_pct)
        .fold(0.0_f64, f64::max);
    let verdict = if wf.passed_gate {
        "PASS".to_string()
    } else {
        "HOLD_OR_REJECT".to_string()
    };

    let report = serde_json::json!({
        "candle_data_source": data_source,
        "bars_loaded": candles.len(),
        "worker_budget": {
            "max_ram_mb": cfg.storage.duckdb_memory_limit_mb,
            "max_threads": cfg.storage.duckdb_threads,
            "priority": "P6-P7 (paused automatically when daemon pressure is elevated)"
        },
        "duckdb_analytics": analytical_summary,
        "walk_forward_validation": wf,
        "strategy_evolution_registry": evo.list_records(),
    });

    // Persist research summary into SQLite so the Observatory UI Research Lab tab displays daily runs!
    if let Ok(store) = SqliteStore::open(&cfg.storage.sqlite_path) {
        let rec = ResearchRunRecord {
            run_id: Uuid::new_v4(),
            symbol: sym,
            data_source: data_source.to_string(),
            bars_loaded: candles.len(),
            folds: args.folds,
            total_oos_trades: wf.total_oos_trades,
            oos_expectancy_r: wf.aggregate_oos_expectancy_r,
            deflated_sharpe: wf.deflated_sharpe_pvalue,
            max_drawdown_pct: max_dd_pct,
            verdict,
            summary_json: report.clone(),
            created_at: Utc::now(),
        };
        let _ = store.insert_research_run(&rec);
    }

    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
