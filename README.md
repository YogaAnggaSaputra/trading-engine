# Fully Autonomous Predictive Quantitative Trading Engine (Binance Futures)

**100% Code-Driven Rust Modular Monolith · Zero AI/ML/LLM Dependency · 0 Token Cost · 24/7 Headless VPS (2 Core / 4 GB RAM / 60 GB Storage) · OpenAPI Connector for Muse from Meta**

## Workspace Layout
- `apps/daemon` (`trading-engine-daemon`) — 24/7 headless trading daemon + OpenAPI REST gateway
- `apps/cli` (`trading-engine-cli`) — Local operator CLI (config validation, OpenAPI export, backtest, walk-forward, strategy approval, credential generation)
- `apps/research-worker` (`trading-engine-research`) — On-demand resource-bounded P6–P7 worker (DuckDB/Parquet analytics, Walk-Forward, Rule-Based Strategy Evolution)
- `crates/` — All 37 internal modular monolith crates per PRD Architecture (`domain`, `runtime`, `event-bus`, `exchange-adapter`, `market-data`, `market-structure`, `order-flow`, `derivatives`, `liquidity`, `statistics`, `quantitative`, `prediction`, `regime`, `opportunity`, `decision`, `strategy`, `strategy-evolution`, `adaptive-learning`, `entry-intelligence`, `exit-intelligence`, `profit-protection`, `capital-management`, `portfolio`, `risk`, `execution`, `reconciliation`, `position`, `backtesting`, `simulation`, `counterfactual`, `validation`, `accountability`, `persistence`, `resource-guardian`, `self-healing`, `security`, `observability`, `notification`, `api`)
- `migrations/001_initial.sql` — SQLite WAL operational schema
- `config/` — `default.toml` & `production.toml.example`
- `tests/integration-suite` — All **15 Crisis Simulation Scenarios**, **Property-Based Invariants (`proptest`)**, and **Muse OpenAPI Security Matrix Tests**
- `benchmarks/engine-bench` — `criterion` micro-benchmarks for VPS latency/CPU verification
- `deployment/` — Hardened Systemd units, Caddyfile, and VPS setup script
- `scripts/` & `docs/` — Operational scripts, Binance Futures spec, Muse OpenAPI connector guide, VPS tuning, and runbook

## Quick Commands
```bash
# Validate configuration
cargo run --bin trading-engine-cli -- validate-config

# Export OpenAPI 3.1 JSON for Muse from Meta
cargo run --bin trading-engine-cli -- export-openapi --out docs/openapi.json

# Run all unit tests, proptest invariants, API security tests & all 15 Crisis Simulations
cargo test --workspace

# Run on-demand bounded research worker (Walk-Forward + Strategy Evolution + DuckDB/Parquet)
cargo run --bin trading-engine-research -- --symbol BTCUSDT --folds 4

# Start 24/7 Paper Mode daemon + OpenAPI Gateway on 127.0.0.1:8080
cargo run --bin trading-engine-daemon -- --config config/default.toml
```
