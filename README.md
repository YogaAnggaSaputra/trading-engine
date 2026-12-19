<div align="center">

<img src="https://capsule-render.vercel.app/api?type=venom&color=0:1a0f0a,100:431407&height=190&section=header&text=Trading%20Engine&fontSize=46&fontColor=fdba74&fontAlignY=40&desc=forged%20in%20rust%20%C2%B7%20deterministic%20%C2%B7%20unattended&descAlignY=62&descSize=16&descColor=fed7aa" width="100%"/>

A 100% code-driven Rust modular monolith — no AI/ML/LLM dependency, no token cost,
designed to run 24/7 headless on a small VPS (2 cores / 4 GB RAM).

[![Rust](https://img.shields.io/badge/Rust-431407?style=for-the-badge&logo=rust&logoColor=fdba74)](https://www.rust-lang.org/)
[![Binance Futures](https://img.shields.io/badge/Binance%20Futures-431407?style=for-the-badge&logo=binance&logoColor=fdba74)](https://www.binance.com/en/futures)
[![License: MIT](https://img.shields.io/badge/License-MIT-431407?style=for-the-badge&logoColor=fdba74)](LICENSE)

</div>

---

## Table of Contents

- [Overview](#overview)
- [Features](#features)
- [How It Works](#how-it-works)
- [Repository Layout](#repository-layout)
- [Quick Start](#quick-start)
- [Configuration](#configuration)
- [Observatory UI](#observatory-ui)
- [Deployment](#deployment)
- [Safety Design](#safety-design)
- [Documentation](#documentation)
- [Contributing](#contributing)
- [Disclaimer](#disclaimer)
- [License](#license)

## Overview

The engine continuously scans the Binance USDⓈ-M Futures universe, evaluates
candidates through a layered decision pipeline, and manages positions end-to-end:
entry, exchange-side stop-loss / take-profit, break-even and trailing protection,
reconciliation, and post-trade analysis. Every decision is deterministic,
auditable, and recorded — the system would rather wait than force a trade.

A built-in **Observatory UI** (React/TypeScript, served by the daemon itself)
visualises the whole pipeline live over a private Tailscale network, and an
**OpenAPI gateway** exposes health, portfolio, and diagnostics endpoints
protected by Bearer token + HMAC-SHA256.

## Features

- **Autonomous scanning** — 700+ USDT perpetual pairs filtered by hygiene,
  liquidity, and movement every scan cycle (5 seconds by default)
- **Layered decision gates** — uncertainty, regime-matched strategies,
  anti-FOMO timing, risk/reward, and a fused confidence score; most
  candidates are rejected, by design
- **Capital-aware sizing** — Kelly-influenced position sizing with tiers
  that adapt risk, leverage, and partial exits to account equity, down to
  single-digit USDT balances
- **Exchange-side protection** — hard SL/TP resting on Binance via the Algo
  Order API, break-even at +0.7R, adaptive trailing beyond +1.25R
- **Self-healing operations** — order-book quarantine and recovery,
  rate-limit-aware refresh, clock-drift correction, continuous
  reconciliation against the exchange
- **Full audit trail** — every prediction, decision, order, and trade is
  persisted to SQLite; counterfactual outcomes are tracked for review
- **Live Observatory UI** — private Tailscale-only dashboard showing the
  scanner funnel, quant analysis, and position guardian in real time
- **Research worker** — walk-forward validation and rule-based strategy
  evolution on a bounded schedule, with human approval for promotion
- **Paper mode** — the full pipeline runs against synthetic data with zero
  exchange exposure

## How It Works

```text
776 USDT pairs
   │  hygiene · liquidity (≥ 25M USDT / 24h) · movement filters
   ▼
Top 50 candidates
   │  deep scan: top 5 + configured universe, full quant analysis
   ▼
Size-eligibility filter
   │  ATR-based stop must size above the exchange minimum notional
   ▼
Decision gates
   │  uncertainty → strategy/regime match → timing → risk/reward → fused score
   ▼
Risk gateway & Kelly sizing ──► order execution (Algo Order API SL/TP)
   │
   ▼
Position guardian: break-even at 0.7R · adaptive trailing · reconciliation
```

### Decision pipeline highlights

- **Regime detection** — HMM 3-state, Hurst exponent, ADX, change-point metrics
- **Probabilistic prediction** — Bayesian scenario probabilities with a
  top-2 margin uncertainty score; entries require uncertainty ≤ 0.55
- **Strategies** — trend continuation, mean reversion, breakout volatility,
  squeeze reversal, each gated to its matching market regime
- **Capital tiers** — risk, leverage, exposure, and partial-exit behaviour
  adapt automatically to account equity (Nano → Institutional)
- **Min-notional floor** — small accounts can still trade: size is raised to
  the contract minimum only while true risk stays ≤ 1% of equity
- **Contract awareness** — live exchange specs (minimum notional, lot size,
  TradFi-perp agreement requirements) filter the scan universe in real time

## Repository Layout

| Path | Description |
| --- | --- |
| `apps/daemon` | `trading-engine-daemon` — 24/7 headless daemon, OpenAPI gateway, Observatory UI host |
| `apps/cli` | `trading-engine-cli` — config validation, OpenAPI export, backtest, walk-forward, credential generation |
| `apps/research-worker` | `trading-engine-research` — resource-bounded analytics worker (DuckDB/Parquet, walk-forward, strategy evolution) |
| `crates/` | 37 internal crates: `domain`, `runtime`, `exchange-adapter`, `market-data`, `prediction`, `regime`, `opportunity`, `decision`, `strategy`, `capital-management`, `risk`, `execution`, `reconciliation`, `profit-protection`, `persistence`, `api`, and more |
| `web/` | Observatory frontend (React + TypeScript + Vite); prebuilt bundle in `web/dist` |
| `config/` | `default.toml` and `production.toml.example` |
| `migrations/` | SQLite (WAL) operational schema |
| `deployment/` | Hardened systemd units, Caddyfile, VPS setup script |
| `docs/` | Binance Futures spec, OpenAPI connector guide, Tailscale Observatory guide, VPS tuning, runbook |
| `tests/` | Integration suite: 15 crisis simulations, property-based invariants, API security matrix |
| `benchmarks/` | Criterion micro-benchmarks for latency/CPU verification |

## Quick Start

### Prerequisites

- Rust (stable) via [rustup](https://rustup.rs/)
- Node.js 20+ (only to rebuild the Observatory frontend; a prebuilt bundle is included)

### Build

```bash
cargo build --release \
  --bin trading-engine-daemon \
  --bin trading-engine-cli \
  --bin trading-engine-research
```

### Validate configuration

```bash
cargo run --bin trading-engine-cli -- validate-config
```

### Run (paper mode)

```bash
cargo run --bin trading-engine-daemon -- --config config/default.toml
```

The daemon binds its API to `127.0.0.1:8080` by default. Paper mode uses
synthetic market data and never touches the exchange.

### Run the test suite

```bash
cargo test --workspace
```

## Configuration

Configuration lives in a single TOML file (see `config/default.toml`).
Key sections:

| Section | Purpose |
| --- | --- |
| `[engine]` | Mode (`paper` / `live`), scan interval, stale-data window |
| `[exchange]` | Universe symbols, testnet toggle |
| `[scanner]` | Broad/candidate/deep limits, minimum 24h volume, max spread |
| `[risk]` | Max risk per trade, daily drawdown limit, uncertainty threshold, min net RR |
| `[api]` | Bind address, OpenAPI toggle, Observatory UI, web bundle path |

Secrets are **never** stored in the config file. Binance API credentials and
API tokens are loaded from environment variables:

```bash
BINANCE_FUTURES_API_KEY=...
BINANCE_FUTURES_API_SECRET=...
MUSE_API_BEARER_TOKEN=...
MUSE_API_HMAC_SECRET=...
```

> ⚠️ **Live trading uses real money.** Use a dedicated API key with Futures
> permission only — no withdrawals, no transfers — and restrict it to your
> server's IP address. The account must be in One-Way position mode.

## Observatory UI

The daemon serves a live operations dashboard — scanner funnel, deep quant
analysis, strategy matching, decision gates, position guardian, and post-trade
review — restricted to loopback and Tailscale network addresses. Requests
from public IPs are rejected at the application layer.

```toml
[api]
bind_addr = "127.0.0.1:8080"
enable_openapi = true
enable_observatory_ui = true
web_dist_dir = "/opt/trading-engine/web/dist"
```

See [`docs/TAILSCALE-OBSERVATORY.md`](docs/TAILSCALE-OBSERVATORY.md) for the
full setup guide. The Observatory is read-only by design: it exposes no
endpoint that can place orders, change risk limits, reset the kill switch,
or read exchange secrets.

## Deployment

Production deployment targets a small Linux VPS under systemd:

- Dedicated `trader` system user, hardened unit (memory/CPU caps, sandboxing)
- Binaries in `/opt/trading-engine/bin`, config in `/etc/trading-engine`,
  state in `/var/lib/trading-engine` (SQLite WAL + Parquet candles)
- API bound to loopback only; remote access via Tailscale
- Daily research timer for walk-forward validation and strategy evolution

See [`deployment/`](deployment/) and [`docs/RUNBOOK.md`](docs/RUNBOOK.md).

## Safety Design

- **Exchange-side protection** — hard stop-loss and take-profit rest on
  Binance via the Algo Order API, so positions stay protected even if the
  VPS goes down
- **Break-even protection** — the stop moves to break-even (+ costs) once a
  position reaches +0.7R; adaptive trailing arms beyond +1.25R
- **Anti-loop guard** — an emergency close caused by a failed stop placement
  halts further entries instead of re-entering repeatedly
- **Reconciliation** — local state is continuously reconciled against the
  exchange (positions, ordinary + algo open orders); exchange-side closes
  are recorded as trades with PnL
- **Kill switch & circuit breakers** — portfolio drawdown/exposure limits
  block new entries automatically
- **Rate-limit discipline** — parallel candidate refresh with bounded REST
  weight, stale-data windows, and quarantine for desynchronised order books

## Documentation

- [`docs/BINANCE-FUTURES-SPEC.md`](docs/BINANCE-FUTURES-SPEC.md) — exchange integration spec
- [`docs/MUSE-OPENAPI-CONNECTOR.md`](docs/MUSE-OPENAPI-CONNECTOR.md) — OpenAPI connector guide
- [`docs/TAILSCALE-OBSERVATORY.md`](docs/TAILSCALE-OBSERVATORY.md) — private live dashboard
- [`docs/VPS-CAPACITY-TUNING.md`](docs/VPS-CAPACITY-TUNING.md) — sizing for small VPS instances
- [`docs/RUNBOOK.md`](docs/RUNBOOK.md) — operations runbook
- [`DESIGN.md`](DESIGN.md) · [`PRODUCT.md`](PRODUCT.md) — design and product notes

## Contributing

Issues and pull requests are welcome. Before opening a PR:

1. Run `cargo test --workspace` and make sure the full suite passes,
   including the crisis simulations and property-based invariants.
2. Keep changes focused — one behavioural change per PR, with the
   reasoning and any simulation/backtest evidence in the description.
3. Never commit credentials, `.env` files, or production configuration.
4. Risk-related changes (thresholds, sizing, leverage, kill-switch
   behaviour) need data to justify them, not just intuition.

## Disclaimer

This software is provided for educational and research purposes. It is not
financial advice. Automated trading carries substantial risk of loss,
including the possible loss of your entire capital. Always test in paper
mode first, start with funds you can afford to lose, and review the code
before running it against a live account. The authors accept no liability
for losses incurred through its use.

## License

Distributed under the [MIT License](LICENSE). Copyright © 2026 Yoga Angga Saputra.
