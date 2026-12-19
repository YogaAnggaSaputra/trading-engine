# Design System — Obsidian Slate & Ceramic Signal Observatory

This document specifies the visual system, typography, responsive architecture, and interactive grammar used by the **Trading Engine Live Observatory** (`web/`).

## 1. Visual Purpose, Language & Operational Mode

- **Operational Posture:** User-friendly, 100% responsive live observability for a 24/7 autonomous quantitative futures trading engine accessed privately over Tailscale on phone, tablet, laptop, or widescreen monitor.
- **Default Landing & Localization:** Opens directly on **Beranda (`OverviewView`)** with **Indonesian (`ID`)** as default language and 1-click toggle to **English (`EN`)**, plus **Ringkas (`Simple`)** vs **Pro** progressive disclosure persisted in `localStorage`.
- **Non-AI-Slop Discipline:** Zero pure-black neon glare, zero purple-cyan gradient cliché, zero decorative glowing cards, zero `backdrop-filter` glassmorphism blur, and zero pulsing idle status dots. All hierarchy comes from calibrated slate luminance steps, crisp `1px` porcelain hairline seams, and tabular typography.

## 2. Color & Surface Palette (`web/src/styles/tokens.css`)

### Obsidian Slate Surface Ladder
| Token | Hex / Value | Role |
| :--- | :--- | :--- |
| `--bg-canvas` | `#0B0E14` | Deep matte obsidian canvas |
| `--bg-shell` | `#10151E` | Sticky top operational rail, desktop left nav rail, mobile bottom nav, drawer shell, table headers |
| `--bg-panel` | `#141B26` | Primary workspace panes, KPI bands, & tabular ledgers |
| `--bg-elevated` | `#1B2432` | Interactive buttons, active tab segments, popovers, badges |
| `--bg-inset` | `#090C11` | Canvas charts (`CandlestickChart`, `LiveEquityCurve`, `EquityCanvas`), SVG transit stage, Price Ladder track, inputs |

### Hairline Seams (1px Porcelain Dividers)
- `--seam`: `rgba(214, 224, 238, 0.10)` — primary structural divider between persistent rails, panes, and bands
- `--seam-strong`: `rgba(214, 224, 238, 0.22)` — control outlines, active borders, drawer seams
- `--seam-subtle`: `rgba(214, 224, 238, 0.055)` — dense tabular row dividers & chart gridlines

### WCAG AA+ Ceramic Ink Hierarchy (verified on `#141B26`)
- `--ink-primary`: `#F2F5F9` (`~15.1:1`) — headings, primary telemetry figures, active symbols
- `--ink-secondary`: `#C1CDDC` (`~10.2:1`) — human-readable descriptions, rationales, explanatory labels
- `--ink-muted`: `#8E9FB5` (`~6.1:1`) — table column headers, timestamps, axis ticks

### Four Disciplined Ceramic Signal Accents (always paired with text/icon cues)
- **Cobalt (`#5BA4F5`)** — active scan spine, selected routes/tabs, Kalman filter level, Tailscale identity
- **Emerald (`#2EC486`)** — executed entries, profitable PnL/R, bullish candles/bids, passed validation gates, read-only confirmation
- **Amber (`#EAB34B`)** — Pullback Watchlist loop, `WAIT` / Anti-FOMO / fee-drag / pre-funding gates, overconfidence warning, active trailing/BE SL, Nano capital floor warning
- **Scarlet (`#F0645E`)** — filtered/rejected pairs, risk-blocked signals, Hard Stop Loss immutable floor, bearish candles/asks, kill-switch alerts

## 3. Typography (`web/src/main.tsx`, `web/src/styles/tokens.css`)

Self-hosted locally via `@fontsource` (zero external CDN requests over Tailscale):
- **Primary UI & Headings:** `Public Sans` (weights `400`, `500`, `600`, `700`).
- **Prices, Ratios, Timestamps, Station Codes:** `JetBrains Mono` (weights `400`, `500`, `600`) with `font-variant-numeric: tabular-nums` enforced across all `.mono` and `.num` fields so live SSE updates never jitter.
- **Fixed Operational Type Scale:** `--text-xs: 0.75rem`, `--text-sm: 0.8125rem`, `--text-base: 0.875rem`, `--text-md: 1rem`, `--text-lg: 1.1875rem`, `--text-xl: 1.375rem`.

## 4. Responsive Shell & Three-Breakpoint Architecture (`web/src/styles/app.css`)

- **Desktop (`> 1180px`):** `56px` sticky top operational rail (live Equity, Tier, Daily DD, VPS, Binance API Weight, ID/EN, Ringkas/Pro, Tailscale user, SSE status, Pause/Refresh, System Drawer) + `244px` persistent left workspace rail (7 workspaces) + split operational workbench.
- **Tablet / Compact (`<= 1180px`):** `.split-2`, `.split-2-equal`, `.split-chart` stack vertically cleanly; 4-column KPI strip collapses to `2×2`.
- **Phone (`<= 860px` & `<= 600px`):**
  - Left sidebar switches to a fixed thumb-zone **Mobile Bottom Navigation** (`Beranda`, `Alur`, `Chart`, `Posisi`, `Lainnya` bottom sheet).
  - Compact topbar ALWAYS retains **Equity + Daily DD + LIVE badge + `Sistem` Drawer button** (never hiding vital account state).
  - **System Health Slide-Over Drawer (`SystemHealthDrawer.tsx`)** surfaces full VPS CPU/RAM, Binance API Rate-Limit Weight, Active WS Streams, Clock Drift, Uptime, Tailscale Peer, ID/EN, Ringkas/Pro, Sound Alerts, Pause/Resume, and Refresh.
  - Zero horizontal page overflow: all grids use responsive `.grid-auto-2/.grid-auto-3/.grid-auto-4`/`.form-grid-2`, tables/matrices/11-stage FSM strips scroll cleanly inside `.table-wrap`/`.fsm-scroll-wrap`, and touch targets remain `>= 36–44px`.

## 5. Signature Components & Trader-First Visualizations

- **Beranda (`OverviewView.tsx`):** 3-second plain-language status summary, 4 KPI cells, BTC/Market Breadth Pulse strip, Active Positions with **Price Ladder**, **Live Equity Curve** (`LiveEquityCurve.tsx` with `ResizeObserver` + touch/hover crosshair), Top 5 Candidates with Uncertainty meters & translated WAIT reasons, and Pullback/Cooldown quick strip.
- **Visual Price Ladder (`PriceLadder.tsx`):** Single-glance bar plotting `Hard SL ↔ Active SL/BE ↔ Entry ↔ Live Mark ↔ TP1 ↔ TP2` with exact distance percentages to SL and TP1.
- **10-Station Pipeline Transit (`PipelineTransitMap.tsx` + Mobile Vertical Funnel):** Crisp `45°/90°` SVG transit diagram on desktop; vertical proportional funnel stepper on `< 900px` with optional *"Lihat Peta SVG"* toggle.
- **Touch-Ready High-DPI Candlestick Chart (`CandlestickChart.tsx`):** Supports mouse + finger touch crosshair (`onTouchStart`/`onTouchMove`/`onTouchEnd`), adaptive height (`300px` mobile / `410px` desktop), Clean vs All overlay presets, and non-overlapping label pills.
- **Performance Breakdown, Cost Waterfall & Export (`DecisionsTradesView.tsx`):** Clickable WAIT reason breakdown pills, `Gross → Fees → Funding → Slippage → Net` Cost Waterfall, LONG vs SHORT / Strategy / Exit Reason / Symbol breakdowns, and 1-click CSV/JSON export.
- **Read-Only System Transparency (`LearningRiskView.tsx`, `ResearchLabView.tsx`):** Visual `MeterBar` gauges for Daily/Weekly/Total DD, Exposure, VPS CPU/RAM/Disk, Binance API Weight; Read-Only Active Config Inspector; Active Cooldowns & Quarantined Pairs; Prediction Accountability Live Feed; Scheduled `research_runs` SQLite History; interactive `?` `InfoTip` popovers; and live SSE `AlertToasts` with optional WebAudio chime.

## 6. Motion, Accessibility & Security Boundary

- **Motion:** Crisp `90ms` press feedback and `150–220ms` state transitions only, with full `@media (prefers-reduced-motion: reduce)` override.
- **Accessibility:** Explicit `2px solid var(--line-cobalt)` `:focus-visible` outlines, keyboard Escape dismissal on drawers and `InfoTip` popovers, and semantic ARIA roles/progressbars.
- **Read-Only Core Security:** Zero trading mutation endpoints exist in `web/` or `/ui/api/*`; emergency actions remain restricted to local VPS Operator CLI (`trading-engine-cli`).
