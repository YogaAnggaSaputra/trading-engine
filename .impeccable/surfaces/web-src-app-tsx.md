---
version: 1
slug: "web-src-app-tsx"
primary_target: "web/src/App.tsx"
related_targets: []
---

# Surface Brief — Live Observatory

- Scope: Full web observatory SPA (`web/src/App.tsx`) served directly by `trading-engine-daemon` over Tailscale.
- Visitor Mode: Operate (code-led).
- Audience & Job: Solo quant operator tracing the autonomous Binance USDT-M Futures engine end-to-end from 500-pair discovery through post-trade counterfactuals and safe research.
- Constraints: Tailscale/loopback-only UI routes, zero live order / kill-switch reset controls, zero fabricated data, lean static bundle for 2-core / 4 GB VPS.

## Direction contract

THESIS: A glass-box live operations observatory whose centerpiece is a disciplined 45°/90° Midnight Enamel Transit Diagram mapping every live scan cycle from Broad 500 discovery to Post-Trade accountability—refusing the generic black-and-neon-cyan crypto bento dashboard.

OWN-WORLD: Deep midnight-blue enamel surfaces (`#0B121C` canvas, `#111B29` primary panels, `#162336` elevated rows), crisp 1px porcelain hairline seams (`rgba(226, 236, 248, 0.11)`), porcelain-white ink (`#EDF2F8`), muted slate-blue metadata (`#8FA3BC`), and four disciplined transit-line inks strictly mapped to real states: Cobalt (`#4A90E2`) for selection & active transit flow, Emerald (`#2EB872`) for Long / Pass / Profit, Scarlet (`#E5534B`) for Short / Reject / Hard SL / Alert, and Amber (`#E6A23C`) for Wait-Pullback / Caution / Break-Even. Typography uses Plus-free humanist transit sans (`Public Sans` / `IBM Plex` avoided; use `Instrument` avoided; use `Overpass` or `Manrope` + `JetBrains Mono` strictly for tabular numbers/prices/codes, with `font-variant-numeric: tabular-nums`).

STORY: Within two seconds the operator sees engine mode, live equity & Adaptive Capital Tier, open P0 Hard SL protection, and where the latest scan cycle routed all 500 pairs; clicking any station or symbol lights its exact route, candlestick/indicator/SL-TP chart, quantitative factors, and rejection/entry rationale.

FIRST VIEWPORT: Top operational header rail (mode, execution badge, Tailscale SSE status, equity + tier, drawdown, VPS CPU/RAM/disk, pause/resume stream) over a persistent left workspace navigation rail (`Pipeline Live`, `Market & Chart`, `Positions & Orders`, `Decisions & Trades`, `Learning & Risk`, `Research Lab`). Above the fold in `Pipeline Live`: the interactive 10-station 45°/90° Live Pipeline Transit Diagram spanning full workspace width (with live pair counts, cycle latency, and clickable stations/branch exits), directly paired below with a hairline-divided split workbench: left ranked candidate & watchlist roster, right live selected-symbol route inspector & event ticker.

FORM: Challenger #1 (`wayfinding-cartography-signage-midnight-transit-diagram`) in Operate mode, strengthened with 1px hairline seams from Challenger #2, fixed-scale FSM stage alignment, and strict reduced-motion stability. seed:859e39e92504e250.

FINISH: unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance.
