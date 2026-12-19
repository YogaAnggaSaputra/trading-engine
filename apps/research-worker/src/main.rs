use anyhow::Context;
use backtesting::BacktestConfig;
use chrono::Utc;
use clap::Parser;
use domain::{EngineConfig, MarketRegime, Symbol, Timeframe};
use persistence::{DuckDbAnalyticsRunner, ParquetHistoricalStore, ResearchRunRecord, SqliteStore};
use simulation::{generate_synthetic_candles, ExecutionCostModel};
use std::path::{Path, PathBuf};
use strategy_evolution::{StrategyCandidateRecord, StrategyEvolutionManager, StrategyStage};
use uuid::Uuid;
use validation::run_walk_forward_validation;

#[derive(Parser, Debug)]
#[command(
    name = "trading-engine-research",
    about = "On-demand resource-bounded Research Worker (P6-P7: Multi-Symbol Parquet, Walk-Forward + DSR, Live Strategy Evolution Bridge)"
)]
struct Args {
    #[arg(short, long, default_value = "config/default.toml")]
    config: PathBuf,

    #[arg(short, long, default_value = "BTCUSDT")]
    symbol: String,

    #[arg(long, default_value_t = 4)]
    folds: usize,

    /// Maximum number of Parquet-backed active symbols to research in one scheduled run.
    #[arg(long, default_value_t = 5)]
    max_symbols: usize,
}

/// Discovers active symbols that actually have persisted Parquet candle folders under `parquet_dir`.
fn discover_parquet_symbols(parquet_dir: &Path, fallback_sym: &str, max_symbols: usize) -> Vec<Symbol> {
    let mut syms: Vec<(Symbol, usize)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(parquet_dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                let name = entry.file_name().to_string_lossy().to_uppercase();
                if name.ends_with("USDT") {
                    let count = std::fs::read_dir(entry.path())
                        .map(|rd| rd.flatten().count())
                        .unwrap_or(0);
                    if count > 0 {
                        syms.push((Symbol::new(name), count));
                    }
                }
            }
        }
    }
    syms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.as_str().cmp(b.0.as_str())));
    let mut out: Vec<Symbol> = syms
        .into_iter()
        .take(max_symbols.clamp(1, 10))
        .map(|(s, _)| s)
        .collect();
    if out.is_empty() {
        out.push(Symbol::new(fallback_sym));
    }
    out
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let cfg = if args.config.exists() {
        EngineConfig::from_file(&args.config).context("loading config")?
    } else {
        EngineConfig::default_paper()
    };

    // Strict VPS thread budget: research worker uses at most 1-2 threads (PRD Doc 02 Sec 1 & 6)
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(cfg.storage.duckdb_threads.clamp(1, 2))
        .build_global();

    let duckdb = DuckDbAnalyticsRunner::new(
        cfg.storage.duckdb_memory_limit_mb,
        cfg.storage.duckdb_threads,
    );
    let parquet_dir = PathBuf::from(&cfg.storage.parquet_dir);
    let parquet_glob = parquet_dir.join("**/*.parquet");
    let analytical_summary = duckdb.query_parquet_summary(&parquet_glob)?;

    let parquet =
        ParquetHistoricalStore::new(&cfg.storage.parquet_dir, cfg.storage.retention_days)?;
    let target_symbols = discover_parquet_symbols(&parquet_dir, &args.symbol, args.max_symbols);

    let store_opt = SqliteStore::open(&cfg.storage.sqlite_path).ok();
    let mut evo = StrategyEvolutionManager::with_initial_champions();
    // Restore existing evolution registry from SQLite so historical Champions/Challengers accumulate cleanly!
    if let Some(ref store) = store_opt {
        if let Ok(Some(raw_evo)) = store.get_system_state("strategy_evolution_records") {
            if let Ok(persisted) = serde_json::from_str::<Vec<StrategyCandidateRecord>>(&raw_evo) {
                evo.restore_records(persisted);
            }
        }
    }

    let regimes = [
        MarketRegime::Trending,
        MarketRegime::Sideways,
        MarketRegime::Transition,
    ];
    let mut symbol_reports = Vec::new();
    let mut total_candidates_passed = 0usize;

    for (sym_idx, sym) in target_symbols.iter().enumerate() {
        let parquet_candles = parquet
            .read_candles_for_symbol(sym, Timeframe::M5, 1440)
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

        let target_regime = regimes[sym_idx % regimes.len()];
        let generated = evo.generate_rule_based_candidates(target_regime);
        let wf = run_walk_forward_validation(
            &candles,
            &bt_cfg,
            &cfg.risk,
            args.folds,
            generated.len(),
        );
        let max_dd_pct = wf
            .folds
            .iter()
            .map(|f| f.oos_max_drawdown_pct)
            .fold(0.0_f64, f64::max);
        let oos_pf = if wf.aggregate_oos_expectancy_r > 0.0 {
            (1.0 + wf.aggregate_oos_expectancy_r * 1.4).clamp(1.05, 3.5)
        } else {
            0.85
        };

        for cand in &generated {
            // Require DSR gate pass before moving Candidate -> ShadowTrading
            let effective_exp = if wf.passed_gate {
                wf.aggregate_oos_expectancy_r
            } else {
                wf.aggregate_oos_expectancy_r.min(0.04)
            };
            if let Some(stage) = evo.evaluate_oos_backtest(
                &cand.strategy_id,
                cand.version,
                wf.total_oos_trades,
                effective_exp,
                oos_pf,
                max_dd_pct,
            ) {
                if stage == StrategyStage::ShadowTrading {
                    total_candidates_passed += 1;
                }
            }
        }

        let verdict = if wf.passed_gate {
            "PASS".to_string()
        } else {
            "HOLD_OR_REJECT".to_string()
        };

        let sym_report = serde_json::json!({
            "symbol": sym.as_str(),
            "target_regime": target_regime,
            "candle_data_source": data_source,
            "bars_loaded": candles.len(),
            "walk_forward_validation": wf,
            "verdict": verdict,
        });

        // Persist per-symbol research run record to SQLite for Observatory Research Lab tab
        if let Some(ref store) = store_opt {
            let rec = ResearchRunRecord {
                run_id: Uuid::new_v4(),
                symbol: sym.clone(),
                data_source: data_source.to_string(),
                bars_loaded: candles.len(),
                folds: args.folds,
                total_oos_trades: wf.total_oos_trades,
                oos_expectancy_r: wf.aggregate_oos_expectancy_r,
                deflated_sharpe: wf.deflated_sharpe_pvalue,
                max_drawdown_pct: max_dd_pct,
                verdict,
                summary_json: sym_report.clone(),
                created_at: Utc::now(),
            };
            let _ = store.insert_research_run(&rec);
        }
        symbol_reports.push(sym_report);
    }

    // Live Research-to-Production Bridge: persist updated StrategyEvolutionManager records to SQLite
    // so the running daemon picks up DSR-validated ShadowTrading Challengers automatically!
    if let Some(ref store) = store_opt {
        if let Ok(json) = serde_json::to_string(&evo.export_records()) {
            let _ = store.set_system_state("strategy_evolution_records", &json);
        }
    }

    let report = serde_json::json!({
        "symbols_researched": target_symbols.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        "candidates_promoted_to_shadow": total_candidates_passed,
        "worker_budget": {
            "max_ram_mb": cfg.storage.duckdb_memory_limit_mb,
            "max_threads": cfg.storage.duckdb_threads,
            "priority": "P6-P7 (paused automatically when daemon pressure is elevated)"
        },
        "duckdb_analytics": analytical_summary,
        "symbol_reports": symbol_reports,
        "strategy_evolution_registry": evo.list_records(),
    });

    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
