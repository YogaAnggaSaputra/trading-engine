# UI/UX & Full Responsive Redesign Plan — Trading Engine Live Observatory

- **Status:** `IMPLEMENTED & VERIFIED` (Obsidian Slate & Ceramic Signal palette, default ID + switch EN, default Beranda, 100% responsive HP/Tablet/Desktop, `npm run build` 0 TS errors -> `web/dist/`)
- **Target Workspace:** `C:\Users\yogaa\OneDrive\Documents\backuptrading\trading-engine\web\`
- **Ruang Lingkup:** Frontend (`web/`) + penambahan beberapa field telemetri **read-only** pada `ObservatorySnapshot` (rate-limit weight, clock drift ms, uptime, active WS streams, cooldown list, config summary read-only, recent predictions, research runs) + pembaruan `DESIGN.md` dan `trading-engine-vps.zip`.
- **Batasan Keamanan & Core:** UI tetap **100% Read-Only terhadap eksekusi order** dengan proteksi **Tailscale-only** penuh.

---

## 1. Tujuan Utama

1. **100% Responsive (HP, Tablet, Laptop, Monitor Lebar):**
   Tidak ada lagi metrik utama yang menghilang di layar kecil, grid terpotong, atau halaman meluber ke kanan (*horizontal overflow*).
2. **Benar-Benar User-Friendly (3-Second Clarity):**
   Begitu dashboard dibuka — baik dari HP lewat Tailscale maupun laptop — trader langsung bisa menjawab 4 pertanyaan penting dalam 3 detik:
   - *Apakah bot hidup, terhubung ke Binance, dan VPS aman?*
   - *Berapa Equity, PnL berjalan, Drawdown hari ini, dan Tier aktif?*
   - *Apakah ada posisi aktif, dan posisinya sedekat apa dengan SL/BE/TP?*
   - *Jika belum ada posisi, pair mana yang paling dekat dengan entry dan gerbang apa yang menahannya?*

---

## 2. Audit Masalah UI/UX & Responsive Saat Ini

### A. Masalah Responsive (Terutama di HP `<= 680px` / `360–430px`)

| # | Lokasi Kode | Masalah Saat Ini | Dampak di HP / Tablet |
|---|---|---|---|
| 1 | `web/src/styles/app.css:906-912` | `.topbar-metrics` dan `.sidebar-footer` memakai `display: none` di `< 860px` | **Equity, Tier, Daily DD, VPS CPU/RAM, Exchange, Latency, SQLite/Clock hilang total** di HP & tablet portrait |
| 2 | `web/src/styles/app.css:660-679` & `PositionsOrdersView.tsx:109` | `.fsm-strip` memaksa `repeat(11, minmax(0, 1fr))` | Di layar 375px tiap kotak cuma ~27px, label stage terpotong |
| 3 | `LearningRiskView.tsx:142,414`, `ResearchLabView.tsx:317,476,622,665`, `PositionsOrdersView.tsx:274`, `PipelineLiveView.tsx:683`, `MarketChartView.tsx:330,355,412,446` | Banyak inline style `gridTemplateColumns: 'repeat(3|4, 1fr)'` tanpa media query | Kolom tidak pernah collapse ke 1–2 kolom, angka menumpuk / terpotong |
| 4 | `LearningRiskView.tsx:209,324` | `.corr-grid` dan tabel `calibration_bins` tidak dibungkus `.table-wrap` (`overflow-x: auto`) | Matrix 10 aset langsung mendorong lebar seluruh halaman (horizontal overflow) |
| 5 | `app.css:362,794` & `PipelineLiveView.tsx:160` | `.tab-bar` (`inline-flex` tanpa scroll) & `.notice-banner` (tanpa `flex-wrap`) | 5 tab dan tombol banner bisa meluber ke luar layar di `< 480px` |
| 6 | `CandlestickChart.tsx:51-52` | Hanya `onMouseMove` (belum ada `onTouchStart`/`onTouchMove`), tinggi fixed `400px` | Tidak bisa menggeser crosshair dengan jari di HP; proporsi kurang nyaman di layar sempit |
| 7 | `ResearchLabView.tsx:44` | `EquityCanvas` membaca `clientWidth` sekali saat mount tanpa `ResizeObserver` | Canvas tidak ikut redraw saat layar HP diputar atau window di-resize |
| 8 | `PipelineTransitMap.tsx` & `app.css:494-499` | SVG minimal lebar `980px` tanpa mode mobile ringkas | Harus geser horizontal ~3× lebar layar HP untuk membaca Station `01 → 10` |
| 9 | `app.css:588,697`, `DecisionsTradesView.tsx:98` | `.route-step`, `.feed-item`, search input `170px`, tombol mini `22–24px` | Kolom terlalu sempit dan tombol sulit disentuh jari (`< 44px`) |

### B. Masalah UX / User-Friendliness

1. **Tidak ada halaman Beranda / Ringkasan Cepat:** User langsung masuk ke diagram teknis 10-stasiun (`Pipeline Live`) tanpa ringkasan bahasa manusia.
2. **Jargon teknis tanpa panduan:** Istilah seperti `PRE_ENT`, `POST_EX`, `Brier`, `ECE`, `DSR`, `PSR`, `Hawkes`, `OU Half-Life`, `Counterfactuals`, `WS Fast-Path Wakeups` tampil mentah tanpa penjelasan singkat atau indikator angka sehat vs waspada.
3. **Beban kognitif tinggi (semua detail tampil sekaligus):** Belum ada pemisahan antara **Mode Ringkas** (untuk pantauan cepat harian) dan **Mode Pro** (untuk audit quant mendalam & raw JSON).
4. **Data posisi & risiko masih berupa teks datar:** Belum ada visualisasi **Price Ladder (SL ↔ Entry ↔ Harga ↔ TP)** maupun **Progress Bar** untuk Daily/Weekly/Total Drawdown dan VPS CPU/RAM.
5. **Pencarian pair kurang cepat:** Di `Market & Quant`, strip 40 simbol harus di-scroll satu per satu tanpa kolom pencarian cepat.
6. **Navigasi HP tidak ramah jempol:** Navigasi berada di atas layar dan menyita ruang vertikal, belum menggunakan **Bottom Navigation Bar**.
7. **Informasi trading penting masih terpotong / belum tampil di UI:**
   - Belum ada **Live Equity Curve & Drawdown Chart** untuk saldo nyata (baru ada di simulasi backtest).
   - Kartu posisi aktif belum menampilkan **Live Mark Price, Unrealized PnL (`$` & `% ROE` & live `R`), Margin Terpakai, Estimasi Harga & Jarak Likuidasi (`%`), Countdown Funding + Estimasi `$` Funding, Bar Durasi Hold vs `max_hold_secs`, serta ID Order Proteksi Binance (`HSL_` & `WTP_`)**.
   - Belum ada **Performance Breakdown** (per Pair, `LONG` vs `SHORT`, per Alasan Exit, per Strategi), **Cost Waterfall** (Gross → Fee Maker/Taker → Funding → Slippage → Net), maupun tombol **Export CSV/JSON**.
   - Data yang sudah ada di backend (`MarketBreadthContext`, `funding_rate_bps`, `squeeze_score`, `AdaptiveRateLimiter` weight, `clock_drift_ms`, active config, SSE `engine_event` toast alerts, dan daftar prediksi terbaru) belum tampil lengkap di antarmuka.

---

## 3. Arah Desain & Prinsip Visual

- **Identitas Visual:** Tetap setia pada **Midnight Enamel** (`DESIGN.md` & `tokens.css`) dengan palet enamel gelap biru malam (`#0A111B`, `#0E1725`, `#121E30`, `#18273E`) dan 4 warna status operasional disiplin:
  - **Cobalt (`#4A94EC`)** — aktif, terpilih, info netral
  - **Emerald (`#2EBE7B`)** — profit, sehat, lolos gerbang, posisi aktif
  - **Amber (`#E6A33E`)** — `WAIT`, watchlist pullback, peringatan dini
  - **Scarlet (`#E8544E`)** — Hard SL, risiko tinggi, terblokir, kill-switch
- **Tipografi:** Tetap `Public Sans` (UI) + `JetBrains Mono` (`tabular-nums` untuk angka live agar tidak bergoyang saat SSE tick) self-hosted via `@fontsource` (0 request CDN eksternal).
- **Ergonomi Sentuh:** Semua tombol, chip filter, tab, dan menu navigasi di HP minimal tinggi/lebar `40–44px` dengan jarak aman antar-elemen.
- **Progressive Disclosure:** Tampilkan informasi paling penting terlebih dahulu; detail berat (JSON evidence, matriks kovarians, tabel kalibrasi, FSM 11-tahap penuh, priority matrix VPS) mudah diakses lewat toggle **Mode Pro** atau panel lipat (*collapsible*).

---

## 4. Arsitektur Layout Responsive (3 Breakpoint)

```text
DESKTOP (>= 1120px)                           TABLET (769px – 1119px)
┌──────────────────────────────────────────┐  ┌────────────────────────────────────┐
│ Brand · LIVE · Mode | Equity·Tier·DD·VPS │  │ Brand · LIVE | Equity · DD · VPS   │
│                     | ID/EN · Pro · Sync │  │              | ID/EN · Pro · ⓘ     │
├──────────┬───────────────────────────────┤  ├────────────────────────────────────┤
│ Sidebar  │ Main Workspace                │  │ Compact Horizontal Nav Rail        │
│ -Beranda │ (Grid 2 kolom / Split Chart)  │  ├────────────────────────────────────┤
│ -Alur    │                               │  │ Main Workspace (Stacked / 2-col)   │
│ -Chart   │                               │  │                                    │
│ -Posisi  │                               │  │                                    │
│ -Riwayat │                               │  │                                    │
│ -Risiko  │                               │  │                                    │
│ -Lab     │                               │  │                                    │
│ ──────── │                               │  │                                    │
│ Status   │                               │  │                                    │
└──────────┴───────────────────────────────┘  └────────────────────────────────────┘

HP (<= 768px)
┌──────────────────────────────┐
│ Sticky Compact Topbar        │  <- Logo · LIVE · $5.39 · DD 0.0% · [ⓘ Status]
├──────────────────────────────┤
│ Main Workspace (1 kolom)     │  <- Padding rapi, 0 horizontal overflow
│ - Status Banner 1 Kalimat    │
│ - Kartu KPI 2x2              │
│ - Posisi Aktif (Price Bar)   │
│ - Top Kandidat / Alasan WAIT │
│ - Scrollable/Card-based list │
├──────────────────────────────┤
│ Fixed Bottom Nav (Jempol)    │  <- [Beranda] [Alur] [Chart] [Posisi] [Lainnya ≡]
└──────────────────────────────┘
```

### Detail Perilaku Topbar & Status Sistem di HP
- **Equity, Mode (`LIVE`/`SHADOW`/`PAPER`), dan Daily DD tidak pernah disembunyikan** di HP.
- Tombol status **`ⓘ` / Status Pill** di topbar HP membuka **System Health Drawer/Sheet** yang berisi semua metadata yang tadinya hilang bersama `.sidebar-footer`:
  - Exchange & Latency (`ms`), status `SQLite` & `Clock Sync`, VPS CPU / RAM / Disk dengan progress bar, identitas Tailscale peer, konfirmasi `Read-Only Core`, serta kontrol cepat **Pause/Resume stream**, **Refresh**, **Bahasa (`ID/EN`)**, dan **Mode (`Ringkas/Pro`)**.
- Menu **`Lainnya ≡`** pada Bottom Nav HP membuka sheet cepat ke **Keputusan & Riwayat**, **Risiko & Learning**, dan **Lab Strategi** (dengan badge notifikasi aktif tetap terlihat).

---

## 5. Rencana Redesign Per Halaman & Komponen

### 5.1 Halaman Baru: `OverviewView.tsx` (**Beranda / Ringkasan Cepat**)
Menjadi landing tab default (bisa langsung lompat ke halaman mana saja):
1. **Hero Status 1-Kalimat Bahasa Manusia:**
   - Dibentuk otomatis dari `snapshot` (contoh: *"Engine LIVE aktif memindai 142 pair · Saldo $5.39 (Tier Nano) · Belum ada posisi terbuka · 6 kandidat teratas ditahan gerbang Uncertainty (>50%)"*).
   - Jika `kill_switch_active` atau koneksi terputus, tampilkan alert jelas dengan panduan langkah penanganan.
2. **Strip 4 Kartu Inti (2×2 di HP, 4×1 di Desktop):**
   - **Saldo & PnL Berjalan** (`equity_usdt`, `total_unrealized_pnl`)
   - **Tier Modal & Slot Posisi** (`Nano/Micro/...`, `open / max_open_positions`, mode partial exit)
   - **Batas Drawdown Hari Ini** (`daily_drawdown_pct` vs `max_daily_drawdown_pct` + **MeterBar**)
   - **Kesehatan Engine & VPS** (`exchange_latency_ms`, `cpu_usage_pct`, `process_ram_mb`, status WS/SQLite/Clock)
3. **Blok Posisi Aktif (Langsung di Beranda):**
   - Jika ada posisi terbuka: kartu ringkas berisi simbol, `LONG/SHORT` + leverage, PnL USDT & R-multiple, status tesis, **Visual Price Ladder (`Hard SL` → `Entry` → `Mark` → `TP1` → `TP2`)**, dan tombol *"Buka Chart"* / *"Detail Posisi"*.
   - Jika 0 posisi: kotak status tenang (*"Belum ada posisi aktif — engine menunggu setup yang lolos seluruh gerbang risiko"*) + tautan ke kandidat terdekat.
4. **Top Kandidat Terdekat & Ringkasan Alasan `WAIT`:**
   - Menampilkan 3–5 simbol teratas dari siklus terakhir lengkap dengan skor confidence, uncertainty vs batas (mis. `53% / 50%`), RR, dan tag alasan kenapa belum entry (bahasa manusia).
   - Di sebelahnya: ringkasan singkat aktivitas terbaru (transaksi terakhir / status watchlist pullback).
5. **Grafik Kurva Equity & Drawdown Nyata (`LiveEquityCurve.tsx`) + Market Pulse Strip:**
   - Kurva pertumbuhan saldo nyata (`trades` historis + equity live berjalan) dengan area drawdown dan switcher rentang (`Hari Ini`, `7 Hari`, `Semua`).
   - **Market Pulse Strip:** BTC 24h & status stress, `% Pair Naik`, `% Mengungguli BTC`, serta rezim rotasi pasar (`Risk-On`, `Selective`, `BTC Dominance`, `Risk-Off`).
6. **In-App Live Alert Toasts (`AlertToasts.tsx`):**
   - Langsung memanfaatkan SSE `engine_event` (`position_opened`, `trade_closed`, `mode_changed`, `liquidation`) dari `crates/api/src/observatory.rs` untuk memunculkan toast notifikasi real-time di pojok layar + toggle opsional **Notifikasi Browser / Suara**.

### 5.2 `PipelineLiveView.tsx` & `PipelineTransitMap.tsx` (**Alur Scan**)
- **Desktop (`>= 900px`):** Tetap menampilkan **10-Station SVG Transit Map** yang ikonik dengan legenda warna yang lebih mudah dipahami.
- **HP (`< 900px`):** Secara default menampilkan **Vertical Funnel Stepper (01 → 10)**:
  - Tiap stasiun berupa baris/kartu ramping dengan nomor stasiun, nama ramah pengguna, jumlah pair yang lolos, progress bar proporsi dari total universe, dan badge status.
  - Tap salah satu stasiun langsung membuka detail filter/kandidat di bawahnya.
  - Tersedia tombol toggle *"Lihat Peta SVG"* bagi user yang tetap ingin menggeser diagram transit penuh secara horizontal.
- **Stage Ledger:**
  - `.tab-bar` 5 tab dibuat scrollable horizontal halus (*snap*) dengan indikator aktif jelas.
  - Hygiene breakdown (`repeat(3, 1fr)` di line 683) diubah menjadi grid responsive (`1` kolom di HP sangat sempit, `3` kolom di tablet/desktop).
  - Baris tabel di HP menggunakan layout ringkas / scroll aman tanpa memotong nama simbol dan tombol *"Chart"*.

### 5.3 `MarketChartView.tsx` & `CandlestickChart.tsx` (**Pasar & Chart**)
- **Quick Symbol Picker:**
  - Tambah **kotak pencarian simbol** (`Cari pair, mis. SOL, BTC…`) di atas/samping daftar pair.
  - Pair yang memiliki **posisi aktif** atau berada di **Pullback Watchlist** otomatis dipin paling depan dengan badge jelas.
- **Touch-Friendly Candlestick Chart:**
  - Tambahkan handler `onTouchStart`, `onTouchMove`, `onTouchEnd` untuk menggeser crosshair dengan jari di HP (dengan proteksi agar scroll vertikal halaman tetap nyaman).
  - Tinggi canvas adaptif (`280–320px` di HP, `420px` di desktop) dan padding label dinamis agar pill harga tidak bertabrakan di layar sempit (`< 420px`).
  - Tambah tombol **Preset Overlay** cepat:
    - `Ringkas`: hanya `SL/TP` + `VWAP`
    - `Lengkap`: semua (`Kalman`, `VWAP`, `S/R`, `POC/VA`, `Liq Zones`, `SL/TP`)
    - Tetap bisa toggle satu per satu.
- **Panel Quant & Order Book:**
  - Semua grid inline `2–3` kolom diganti class responsive (`grid-auto-2`, `grid-auto-3`).
  - Di **Mode Ringkas**, tampilkan ringkasan arah tren, kekuatan sinyal, uncertainty bar, dan level S/R & SL/TP utama; fitur quant lanjutan (`Hawkes`, `OU Half-Life`, `GARCH`, `Student-t`, `HMM`) tampil di **Mode Pro** atau panel lipat dengan tooltip `?`.
  - `.book-grid` otomatis stack 1 kolom di layar sangat kecil (`< 420px`) agar angka harga & volume tidak terpotong.
- **Funding & Squeeze Radar:**
  - Tabel/kartu ringkas di bawah atau tab samping yang menyorot pair dengan **Funding Rate ekstrem** (positif/negatif + countdown payout) dan **Short/Long Squeeze Score tinggi (`>= 50`)** dari seluruh `tracked_symbols`.

### 5.4 `PositionsOrdersView.tsx` (**Posisi & Order**)
- **Komponen Baru `PriceLadder.tsx`:**
  - Visualisasi bar harga horizontal interaktif untuk tiap posisi aktif: menandai posisi relatif `Hard SL`, `Active SL / BE`, `Entry`, `Mark Price` (penanda bergerak), `TP1`, dan `TP2`.
  - Langsung menampilkan jarak persentase ke SL dan ke TP1 agar trader paham ruang napas posisi dalam sekejap.
- **Telemetri Lengkap Per Posisi Aktif:**
  - **Live Mark Price**, **Unrealized PnL (`$` & `% ROE` & live `R`)**, **Notional (`$`)**, dan **Margin Terpakai (`$`)** langsung di header kartu posisi.
  - **Estimasi Harga Likuidasi & Jarak Aman Likuidasi (`%`)** dibandingkan jarak Hard SL (mis. *"Hard SL -1.8% · Est. Liq -18.5% — Aman"*).
  - **Countdown Funding Berikutnya (`next_funding_time`) + Estimasi Biaya/Rebate Funding (`$`)** berdasarkan arah posisi.
  - **Progress Bar Durasi Hold vs `max_hold_secs`** (*Time-Based Exit* countdown, mis. `42m / 240m`).
  - **Status Proteksi Exchange:** menampilkan ID & harga trigger order `Hard SL (HSL_...)` dan `Windfall TP Ceiling (WTP_...)` yang terpasang di server Binance.
- **11-Stage Lifecycle FSM Strip:**
  - Diubah menjadi horizontal scroll strip (`overflow-x: auto`, `min-width` per item cukup agar teks terbaca utuh) + auto-highlight tahap saat ini beserta **penjelasan 1 baris bahasa manusia** (mis. *"Post-Entry: Posisi aktif, memantau target Break-Even 0.7R & TP1"*).
- **Reconciliation & Orders:**
  - Grid `repeat(3, 1fr)` (line 274) diubah jadi class responsive.
  - Di HP, tabel Active Orders & Reconciliation berubah lebih ringkas dan seluruh tombol memiliki ukuran sentuh nyaman.

### 5.5 `DecisionsTradesView.tsx` (**Keputusan & Riwayat Trade**)
- **Analitik Performa Mendalam & Cost Waterfall:**
  - **Breakdown Performa:** tab/kartu ringkas per **Simbol (Pair)**, per **Sisi (`LONG` vs `SHORT`)**, per **Alasan Exit** (`TP1/TP2`, `Trailing`, `Windfall`, `Hard SL`, `Thesis Invalidated`, `Time-Based`), dan per **Strategi**.
  - **Cost Breakdown (Waterfall):** Gross Profit → Fee (Maker vs Taker) → Funding → Slippage → **Net Profit** (+ persentase biaya terhadap gross profit, sangat berguna di akun Nano).
  - **Tombol Export CSV / JSON (1-Klik):** download langsung `trades.csv` dan `decisions.csv` di browser tanpa beban VPS.
- **Ringkasan Alasan `WAIT`:**
  - Bar ringkas di bagian atas Decision Log menampilkan 3 penyebab `WAIT` paling dominan (mis. `Uncertainty > 50% (78%) · RR < 1.5 (15%) · Anti-FOMO (7%)`) sehingga user langsung paham kenapa bot belum entry tanpa membaca ratusan baris log.
- **Filter & Pencarian Ramah HP:**
  - Input pencarian memakai `width: 100%; max-width: 240px` (tidak lagi fixed `170px`).
  - Tab filter (`Semua`, `Masuk`, `Tunggu`, `Shadow`) wrap/scroll mulus.
- **Responsive Table → Card List di HP:**
  - Di desktop: tetap tabel padat berkolom rapi.
  - Di HP (`<= 680px`): tiap keputusan & trade tampil sebagai **kartu vertikal ringkas** (Simbol + Badge Aksi + Waktu di baris atas, penjelasan bahasa manusia di tengah, tombol *"Chart"* & *"Detail JSON"* di bawah).

### 5.6 `LearningRiskView.tsx` & `ResearchLabView.tsx` (**Risiko, Learning & Lab**)
- **Visual Progress Meters (`MeterBar.tsx`):**
  - Daily DD, Weekly DD, Total DD, Portfolio Exposure, **Binance API Rate-Limit Weight (`used_weight / 2400` + P0 reserve)**, serta VPS CPU / RAM / Disk menampilkan progress bar berwarna dinamis (Hijau `< 60%` batas, Kuning `60–85%`, Merah `> 85%`).
- **Transparansi Operasional & Konfigurasi Aktif (Read-Only):**
  - **Panel Konfigurasi Aktif (Read-Only):** tampilkan parameter live (`mode`, `testnet`, `max_uncertainty_for_entry`, `min_net_rr_ratio`, `scan_interval_ms`, `universe`, status notifikasi Telegram/Discord) + **Engine Uptime**, **Clock Drift (`ms` aktual)**, dan **Daftar Stream WS Aktif** (termasuk pair dinamis hasil scanner).
  - **Panel Cooldown & Quarantine:** menampilkan pair yang sedang dalam cooldown pasca-SL (sisa menit) dan pair yang sedang di-quarantine beserta alasannya.
  - **Prediction Accountability Live Feed:** selain Brier Score & tabel 5 bin, tampilkan daftar 20 prediksi terbaru beserta hasil resolusi (`BENAR` / `SALAH` / `MENUNGGU`).
- **Riwayat Research Worker Harian:**
  - Tab `Research Lab` menampilkan daftar otomatis `research_runs` dari SQLite (hasil harian `trading-engine-research` — OOS expectancy, DSR, Max DD, verdict).
- **Anti-Overflow Penuh:**
  - Correlation Matrix (`.corr-grid`) dan tabel `calibration_bins` dibungkus `.table-wrap` dengan `overflow-x: auto` + sticky header/kolom pertama agar tetap mudah dibaca saat di-scroll.
  - Grid inline `repeat(4, 1fr)` & `repeat(3, 1fr)` di VPS Resource Guardian, Adaptive Capital Tier, Backtest Stats, dan Walk-Forward Stats seluruhnya diganti class grid responsive.
  - Form Strategy Proposal di `ResearchLabView.tsx:622,665` dibuat otomatis stack 1 kolom di HP dengan tombol full-width.
- **Auto-Resize `EquityCanvas`:**
  - Menambahkan `ResizeObserver` pada `EquityCanvas` (`ResearchLabView.tsx:38-108`) agar kurva ekuitas selalu tajam saat resize window atau rotasi layar HP.
- **Progressive Disclosure:**
  - `8-Tier VPS Priority Matrix`, `Calibration Bins`, dan `Ledoit-Wolf Correlation Matrix` diberi penjelasan singkat 1 kalimat + bisa dilipat di Mode Ringkas.

---

## 6. Komponen Shared & Utility Baru

| File Baru / Diubah | Fungsi |
|---|---|
| `web/src/lib/i18n.ts` | Kamus terjemahan **ID / EN**, pemetaan kode mesin → kalimat manusiawi (reason codes, lifecycle stages, operational modes), serta teks tooltip `?` untuk metrik quant |
| `web/src/hooks/useUiPrefs.ts` | State preferensi UI persisten di `localStorage`: `lang` (`'id' \| 'en'`), `densityMode` (`'simple' \| 'pro'`), dan opsional `theme` |
| `web/src/components/InfoTip.tsx` | Ikon `?` ringkas yang menampilkan penjelasan metrik via popover ramah tap di HP & hover/focus di desktop |
| `web/src/components/MeterBar.tsx` | Progress bar warna dinamis (Emerald/Amber/Scarlet) untuk Drawdown, Exposure, Uncertainty vs threshold, dan VPS CPU/RAM |
| `web/src/components/PriceLadder.tsx` | Bar visual posisi harga `Hard SL ↔ Entry ↔ Mark ↔ TP1 ↔ TP2` + penanda estimasi likuidasi untuk posisi aktif |
| `web/src/components/LiveEquityCurve.tsx` | Grafik kurva Equity & Drawdown akun nyata (`ResizeObserver` + touch crosshair) |
| `web/src/components/AlertToasts.tsx` | Toast alert real-time dari SSE `engine_event` + toggle notifikasi browser/suara opsional |
| `web/src/lib/exportCsv.ts` | Utility client-side export `trades.csv`, `decisions.csv`, dan JSON jurnal |
| `web/src/components/SystemHealthDrawer.tsx` | Sheet/modal info sistem (Exchange, Latency, Rate-Limit Weight, Uptime, Clock Drift ms, SQLite, VPS, WS Streams, Tailscale, Read-Only, Pause/Sync, ID/EN, Mode Ringkas/Pro) |
| `web/src/components/MobileBottomNav.tsx` | Navigasi bawah ramah jempol khusus layar `<= 768px` (dengan safe-area inset & menu "Lainnya") |
| `web/src/views/OverviewView.tsx` | Halaman Beranda (Ringkasan Cepat 3-detik + Live Equity Curve + Market Pulse) |
| `crates/runtime/src/observatory.rs` & `web/src/types/observatory.ts` | Penambahan field telemetri **read-only** (`rate_limit_used_weight`, `rate_limit_max_weight`, `engine_uptime_secs`, `clock_drift_ms`, `active_ws_streams`, `active_cooldowns`, `active_config_summary`, `recent_predictions`, `research_runs`) |
| `web/src/styles/app.css` & `tokens.css` | Utility grid responsive (`.grid-auto-2`, `.grid-auto-3`, `.grid-auto-4`, `.form-grid-2`), mobile card-table rules, bottom nav, drawer, scrollable FSM & tab-bar, touch targets `>= 44px` |
| `web/src/App.tsx` | Integrasi tab `overview`, sticky compact mobile topbar, `MobileBottomNav`, `SystemHealthDrawer`, serta context preferensi `lang` & `densityMode` |
| `web/src/views/*.tsx` & `web/src/components/CandlestickChart.tsx`, `PipelineTransitMap.tsx` | Penerapan semua perbaikan responsive, progressive disclosure, touch crosshair, quick search, dan label ramah pengguna |

---

## 7. Keputusan Preferensi Sebelum Eksekusi

Mohon konfirmasi 3 pilihan berikut sebelum implementasi dimulai:

1. **Bahasa Default UI:**
   - [ ] **Opsi A (Disarankan):** Default **Bahasa Indonesia** dengan tombol cepat switch ke **English (`ID / EN`)**.
   - [ ] **Opsi B:** Default **English** (istilah disederhanakan + tooltip) dengan switch ke **Indonesia**.
2. **Halaman Awal (Landing Tab):**
   - [ ] **Opsi A (Disarankan):** **Beranda (Ringkasan Cepat)** sebagai halaman pertama, lalu pindah ke Pipeline / Chart / Posisi sesuai kebutuhan.
   - [ ] **Opsi B:** Tetap langsung ke **Alur Scan (Pipeline Live)**, dengan ringkasan cepat diletakkan di bagian atasnya.
3. **Pilihan Tema Warna:**
   - [ ] **Opsi A (Disarankan):** Fokus penuh di **Midnight Enamel (Dark)** saja agar tetap tajam, cepat, dan minim kompleksitas CSS.
   - [ ] **Opsi B:** Tambah toggle **Dark (Midnight Enamel) / Light Mode**.

---

## 8. Rencana Verifikasi Setelah Disetujui & Dieksekusi

1. `npm run build` di `web/` → **0 error TypeScript**, bundle terkompilasi ke `web/dist/`.
2. Pemeriksaan layout & overflow di 3 ukuran viewport:
   - **HP:** `375×812` & `414×896` (cek 0 horizontal page overflow, bottom nav, status drawer, vertical funnel, card list, touch crosshair).
   - **Tablet:** `768×1024` & `1024×768`.
   - **Desktop:** `1440×900`.
3. `cargo clippy --workspace --all-targets -- -D warnings` → **0 warnings, 0 errors**.
4. `cargo test -p integration-suite` → **seluruh test lulus**.
5. Pembaruan `DESIGN.md` sesuai sistem UI/UX baru.
6. Pengemasan ulang `C:\Users\yogaa\OneDrive\Documents\backuptrading\trading-engine-vps.zip` (bersih, POSIX `/`, Unix LF, mencakup `web/dist/` terbaru).
