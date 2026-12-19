# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack

React + Vite + TypeScript compiled into static assets (`web/dist`) and served directly by the Rust `trading-engine-daemon` Axum server over Tailscale (single-process deployment preserving the 2-core / 4 GB RAM VPS budget).

## Users

Solo quantitative trader and system operator monitoring a 24/7 headless Binance USDT-M Perpetual Futures trading engine over a private Tailscale tailnet (primarily desktop monitor, also responsive on laptop/tablet).

## Product Purpose

Give the operator complete, honest, real-time visibility into the entire autonomous trading pipeline from start to finish:
1. Broad market discovery (500 USDT-M pairs → hygiene/affordability filtering → Market Breadth & BTC Stress Gate → 50 candidates → 10+ deep-scanned symbols → correlation/tail-dependence deduplication).
2. Per-symbol quantitative intelligence (Kalman 2D, GARCH/Yang-Zhang/EWMA volatility, 3-state HMM regime, Hurst/ADX/CUSUM/Page-Hinkley, closed-candle BOS/CHoCH/traps, CVD/OFI/microprice, OI/funding/Hawkes liquidation cascades, Volume Profile & slippage, Bayesian 3-scenario prediction & Student-t quantiles).
3. Strategy matching, Anti-FOMO & stateful PullbackWatchlist, Decision Gate (`Enter` vs `Wait` reason codes), and Risk/Capital-Tier/Quarter-Kelly/Ledoit-Wolf covariance sizing.
4. Execution & protection (Maker GTX / Taker IOC routing, P0 exchange-side Hard SL & P1 Windfall TP Ceiling, 11-stage Position Lifecycle FSM, WS fast-path Position Guardian, 0.7R break-even & adaptive trailing, 13 exit mechanisms).
5. Post-trade closure & evolution (reconciled trades, counterfactual alternative exit regret, Brier calibration accountability, statistical adaptive learning weights/decay, plus safe on-demand backtest/paper simulation and strategy change proposals).

## Positioning

A live glass-box observatory for a 100% code-driven Rust quantitative futures engine (`Zero AI`, `0 token cost`) that exposes the exact mathematical pipeline from pair discovery to post-trade accountability inside one lightweight VPS binary over Tailscale.

## Operating Context

- Runs alongside the 24/7 headless Rust daemon on a 2 Core / 4 GB RAM / 60 GB storage VPS (or locally in Paper/Shadow/Testnet mode).
- Accessed privately via Tailscale (`tailscale serve` or explicit Tailscale IP binding) with zero public internet exposure required for the observatory UI.
- Must remain lightweight on CPU, RAM, and network bandwidth while streaming real-time updates (SSE) and refreshing charts smoothly.

## Capabilities and Constraints

- **Live Streaming & Inspection:** Real-time Server-Sent Events (SSE) + structured REST endpoints for full pipeline trace, scanner funnel, per-symbol charts & quantitative breakdown, active positions & FSM stage, order/reconciliation ledger, decision logs (`Enter`/`Wait`), trade history with counterfactual regret, prediction accountability, adaptive learning, and VPS resource/self-healing telemetry.
- **Safe Interactive Research:** Trigger cost-aware historical backtests / bounded paper simulations (loading real Parquet candles when available) and submit `PENDING_APPROVAL` strategy proposals (still requiring local CLI `approve-strategy`).
- **Hard Security Boundaries (Never Violated):** Permanently no live manual order placement, no kill-switch reset, no exchange API secret exposure, no SSH, and no withdrawals from the web UI.
- **No Fabricated Data:** Every metric, candle, pipeline stage, and event must reflect real engine state; empty states must honestly explain why there are no open positions, trades, or triggers yet.

## Evidence on Hand

- Live Rust `EngineRuntime` state (market data ring buffers, scanner breadth & funnel trace, pullback watchlist, active positions, portfolio book, risk gateway, adaptive capital tier, self-healing history, resource guardian).
- Persisted SQLite WAL tables (`positions`, `orders`, `trades`, `predictions`, `decision_logs`, `counterfactuals`, `strategy_proposals`, `notifications`, `api_audit_logs`).
- Persisted Apache Parquet (Zstd) historical 5m candles under `storage.parquet_dir`.

## Product Principles

1. **Glass-box causality:** Show every stage of the pipeline from 500-pair scan to post-trade counterfactual so the operator always understands both why a trade fired and why a candidate was rejected.
2. **Operational truth first:** Never simulate activity, fabricate PnL, or hide degraded/stale/quarantined states behind cosmetic polish.
3. **Speed of diagnosis:** Critical state (mode, kill switch, equity, active P0 Hard SL protection, open PnL, latest cycle verdict) must be legible within seconds.
4. **Safety boundaries are structural:** Research actions are clearly separated from live telemetry, and forbidden operations do not exist as controls.
5. **VPS resource discipline:** Static compiled bundle served directly by Axum; bounded streams and lean rendering with zero bloated runtime dependencies.
