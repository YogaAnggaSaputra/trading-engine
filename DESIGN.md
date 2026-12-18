# Design System — Midnight Enamel Transit Observatory

This document specifies the visual system, typography, surface architecture, and interactive grammar used by the **Trading Engine Live Observatory** (`web/`).

## 1. Visual Purpose & Mode

- **Operational Posture:** Dense, code-led live observability for a 24/7 autonomous quantitative futures trading engine accessed privately over Tailscale.
- **Core Rule:** Prioritize live scan legibility, real-time state precision, and zero visual clutter. Every surface communicates real engine telemetry from Rust `EngineRuntime`, SQLite, and Parquet stores with no synthetic placeholders or decorative gradients.

## 2. Color & Surface Palette (`web/src/styles/tokens.css`)

### Midnight-Blue Enamel Surfaces
| Token | Hex / Value | Role |
| :--- | :--- | :--- |
| `--bg-canvas` | `#0A111B` | Deep enamel page canvas |
| `--bg-shell` | `#0E1725` | Top operational bar, persistent left nav rail, table headers |
| `--bg-panel` | `#121E30` | Primary workspace panes & data ledgers |
| `--bg-elevated` | `#18273E` | Interactive controls, badges, active tab pills |
| `--bg-inset` | `#0B1420` | Transit SVG stage, canvas OHLCV plot, form inputs, expanded evidence JSON |

### Hairline Seams (1px Porcelain Dividers)
- `--seam`: `rgba(224, 236, 250, 0.11)` — primary structural divider between persistent rail, panes, and bands
- `--seam-strong`: `rgba(224, 236, 250, 0.22)` — control borders & active outlines
- `--seam-subtle`: `rgba(224, 236, 250, 0.06)` — dense tabular row dividers & canvas gridlines

### Enamel Ink Hierarchy (WCAG AA+ on `#0A111B`–`#121E30`)
- `--ink-primary`: `#EFF4FA` — headings, primary telemetry values, active symbols
- `--ink-secondary`: `#B4C6DC` — secondary labels, rationales, explanatory notes
- `--ink-muted`: `#849BB6` — table column headers, timestamps, axis ticks

### Four Disciplined Transit-Line State Inks
Color is strictly reserved for operational state:
- **Cobalt (`#4A94EC`)** — active scan trunk, selected route/station, neutral quantitative markers, Kalman filter level, Tailscale identity
- **Emerald (`#2EBE7B`)** — executed entries, profitable PnL/R, bullish candles/bids, passed validation gates, read-only safety confirmation
- **Amber (`#E6A33E`)** — Pullback Watchlist interchange loop, `WAIT` / Anti-FOMO gates, overconfidence calibration warning, session VWAP, trailing active SL
- **Scarlet (`#E8544E`)** — filtered/rejected pairs, risk-blocked signals, Hard Stop Loss immutable floor, bearish candles/asks, kill-switch alerts

## 3. Typography (`web/src/main.tsx`, `web/src/styles/tokens.css`)

Self-hosted locally via `@fontsource` (zero external CDN requests over Tailscale):
- **Primary UI & Headings:** `Public Sans` (weights `400`, `500`, `600`, `700`) — crisp civic/wayfinding sans with clean small-size readability.
- **Data, Prices, Ratios, Timestamps, Station Codes:** `JetBrains Mono` (weights `400`, `500`, `600`) with `font-variant-numeric: tabular-nums` enforced across all `.mono` and `.num` numeric columns so live SSE updates never cause layout jitter.
- **Fixed Operational Type Scale:** `--text-xs: 0.75rem` (12px), `--text-sm: 0.8125rem` (13px), `--text-base: 0.875rem` (14px), `--text-md: 1rem` (16px), `--text-lg: 1.1875rem` (19px), `--text-xl: 1.375rem` (22px).

## 4. Layout & Structural Grammar (`web/src/styles/app.css`)

- **Shell:** CSS Grid with sticky `54px` top operational bar (`topbar`) and `238px` persistent left workspace rail (`sidebar`), collapsing cleanly below `1120px` (stacked split panes), `860px` (horizontal top workspace rail), and `680px` (wrapping compact mobile topbar + 2-column KPI strip).
- **No Nested Cards:** All sections are flush hairline-divided bands (`.section-band`) and split panes (`.split-2`, `.split-chart`) separated by `1px solid var(--seam)` with zero drop-shadow card stacking.
- **No Decorative Eyebrows:** Headings stand directly at the top of each band without uppercase category kickers.

## 5. Signature Data Visualizations

### 10-Station Autonomous Pipeline Transit Map (`web/src/components/PipelineTransitMap.tsx`)
- Crisp `45°/90°` SVG transit diagram spanning Stations `01 Universe` → `02 Hygiene` → `03 Breadth` → `04 Deep Quant` → `05 Ranking` → `06 Strategy` → `07 Timing` → `08 Decision` → `09 Risk & Size` → `10 Guardian`.
- `45°` branch exits show exact pair counts leaving at `Filtered Out`, `Quarantined / Size`, `WAIT / Gate`, and `Post-Trade Learning` (Closed Trades + Counterfactuals), plus an upper Amber interchange loop for the `Pullback Watchlist` returning from Station `07` to Station `06`.
- Clicking any station inspects its filter breakdown; clicking any evaluated symbol highlights its exact traversed track and terminal stop in Cobalt, Emerald, Amber, or Scarlet.

### High-DPI Canvas Candlestick & Overlay Chart (`web/src/components/CandlestickChart.tsx`)
- DPR-aware HTML5 `<canvas>` rendering OHLCV candlesticks + bottom Volume panel for `5m` and `1h` timeframes with interactive crosshair inspection.
- Toggleable overlays (`Kalman`, `VWAP`, `S/R`, `POC/VA`, `Liq Zones`, `SL/TP`) render horizontal reference lines beneath candles and non-overlapping opaque enamel label pills on top so adjacent levels never collide.

## 6. Motion, Accessibility & Browser Surface Polish

- **Motion:** Functional `150ms cubic-bezier(0.2, 0.8, 0.2, 1)` hover/tab transitions only; zero decorative idle animations or pulsing dots. Full `@media (prefers-reduced-motion: reduce)` override.
- **Focus & Selection:** Explicit `2px solid var(--line-cobalt)` `:focus-visible` ring, custom midnight enamel `::selection`, `caret-color`, and thin dark scrollbars.
- **Keyboard Navigation:** All station nodes, tabs, symbol selectors, and controls are keyboard focusable and actionable via Enter/Space.
