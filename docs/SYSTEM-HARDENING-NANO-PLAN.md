# System Hardening & Nano-to-Institutional Maturity Plan

- **Status:** `IMPLEMENTED & VERIFIED` (Fase A–C + 16 integration tests baru lulus bersama 55 test existing = 71/71 PASS, 0 clippy warnings)
- **Target Workspace:** `C:\Users\yogaa\OneDrive\Documents\backuptrading\trading-engine\`
- **Pasangan Rencana UI/UX:** `docs/UI-UX-REDESIGN-PLAN.md`
- **Prinsip Utama:** 100% Pure Rust Quantitative Engine (Zero AI/ML/LLM, 0 token cost), tetap ringan pada VPS 2 vCPU / 4 GB RAM / 60 GB disk, dan seluruh penguatan **tidak pernah melanggar `RiskHardLimits` maupun keamanan Tailscale Read-Only Core**.

---

## Ringkasan Eksekutif

Audit menyeluruh terhadap seluruh crate inti menemukan **15 area penguatan berdampak tinggi** yang terbagi ke dalam 3 prioritas:
- **Prioritas 1 (Langsung Terasa di Nano $5–$15 USDT):** memperbaiki 4 jebakan sizing/R:R/slippage/fee-drag Nano, memperluas Smart Maker GTX + Limit TP1 untuk hemat ~60% fee Binance, Post-SL Cooldown anti-whipsaw, dan Nano Minimum Capital Floor Guard.
- **Prioritas 2 (Keamanan & Reliabilitas Live 24/7 Semua Tier):** menutup 3 bug deadlock (`rollover_periods`, `evaluate_operational_mode` saat flat, `record_api_success`), **memperbaiki 3 bug "data membeku" pada 10 pair WS (`1H candles`, `Open Interest & L/S Ratio`, `Parquet WS flush`)**, **memperbaiki re-sync `BinanceFuturesAdapter.clock_offset_ms` + auto-refresh `exchangeInfo` tiap 6 jam**, menambahkan **Dynamic WebSocket Subscribe Top-500** & **Binance Private User Data Stream (`listenKey`)**, serta menyempurnakan akurasi exchange-side close, realized funding fee, deteksi withdrawal, dan persistensi risk state di SQLite.
- **Prioritas 3 (Pemakaian Harian, Operator CLI & Validasi):** notifikasi native Telegram & Discord (+ Daily Recap), Shadow Virtual Portfolio (simulasi PnL & Win Rate nyata di data live), sinkronisasi output harian `research-worker` ke SQLite, **kelengkapan subcommand Operator CLI (`status`, `kill-switch`, `emergency-close-all`, `backup-db`)**, serta **kelengkapan Strategy Evolution & Auto-Rollback wiring + telemetri read-only untuk UI Observatory**.

---

## Prioritas 1 — Langsung Terasa di Akun Nano ($5–$15 USDT)

### 1.1 Perbaiki 4 Jebakan Sizing, R:R, Slippage & Fee-Drag Nano

#### A. Min-Notional Bump Mengikuti Batas Tier (Bukan Hardcode `1.0%`)
- **Akar Masalah:** Di `crates/capital-management/src/lib.rs:403-418`, bump ke `spec.min_notional` di-hardcode `bumped_risk_pct <= Decimal::ONE` (`1.0%`). Pada saldo **$5.39 USDT** dan `min_notional = $5.00` dengan SL `1.5%` (+ `0.20%` friction), risiko minimum adalah `~1.58%`. Saat Kelly/vol_mult/losing_streak sedikit mengecilkan raw notional di bawah `$5.00`, bump selalu ditolak padahal Tier Nano mengizinkan sampai `5.0%`.
- **Desain Perbaikan:**
  - Ganti batas bump dari `Decimal::ONE` menjadi `let max_bump_risk = profile.effective_max_risk_per_trade_pct.min(limits.max_risk_per_trade_pct);` (dengan proteksi tambahan: saat `losing_streak >= 2`, batas bump tetap dikompres `streak_mult` agar prinsip Anti-Revenge tetap terjaga).
  - Sinkronkan `hard_risk_cap` di `crates/capital-management/src/lib.rs:434-438` agar selalu `<= limits.max_risk_per_trade_pct`.

#### B. Pre-Trade TP Adaptation & Target Khusus `SingleStage100`
- **Akar Masalah:** Di `crates/runtime/src/lib.rs:1615-1628`, `build_predictive_tp_plan()` menghitung `expected_rr` pakai bobot 3-tahap (`40%@1.5R + 35%@2.6R + 25%@4.0R = ~2.51R`). Baru *setelah* fill (`crates/runtime/src/lib.rs:1850-1856`), `adapt_tp_plan_for_notional()` mengubah akun Nano (`notional < 2.1x min_notional`) menjadi `SingleStage100` (100% close di TP1 = `1.5R`, atau hingga `1.1R` jika tertarik S/R di `crates/exit-intelligence/src/lib.rs:58-64`). Akibatnya, gerbang `min_net_rr_ratio` dan Fractional Kelly memakai angka R:R yang tidak sesuai realita exit Nano.
- **Desain Perbaikan:**
  - Estimasi notional rencana (berdasarkan `cap_profile.max_affordable_notional_usdt` dan risk budget) lalu panggil `adapt_tp_plan_for_notional()` **SEBELUM** `evaluate_entry_decision()` dan **SEBELUM** `KellyVolContext`.
  - Untuk `SingleStage100` (posisi 1-tahap penuh): jangan paksa full close di `1.1R–1.5R` — tetapkan target TP1 utama di `~2.0R` (atau resistensi struktural terdekat dalam rentang `[1.7R, 2.4R]`), sementara **Break-Even + biaya aktif di `0.7R`** dan **Adaptive Trailing aktif di `1.25R`**. Dengan begitu akun Nano tetap mendapat asimetri R:R yang sehat sekaligus tetap melindungi profit lebih awal.
  - Tetap jalankan penyesuaian ulang pasca-fill pada notional fill aktual agar 100% kebal `-4164`.

#### C. Notional-Aware Slippage (Bukan Simulasi Order `$10.000` untuk Akun `$15`)
- **Akar Masalah:** `crates/liquidity/src/lib.rs:70-71` selalu memanggil `estimate_slippage_bps(book, side, 10_000.0)`, lalu nilai `estimated_slippage_bps_10k` dipakai di `crates/decision/src/lib.rs:118-120` (`HIDDEN_COST_TOO_HIGH > 35 bps`) dan `crates/opportunity/src/lib.rs:354`. Altcoin `$5-min` yang ideal untuk Nano (`$15–$20` order) sering terbuang hanya karena orderbook-nya tipis untuk order `$10.000`.
- **Desain Perbaikan:**
  - Tambahkan fungsi/field `estimated_slippage_bps_for_notional` di `LiquidityAnalysis` (dengan `target_notional = cap_profile.max_affordable_notional_usdt.clamp(50.0, 10_000.0)`), sambil mempertahankan `estimated_slippage_bps_10k` untuk transparansi likuiditas makro.
  - Gunakan slippage sesuai ukuran akun pada `evaluate_entry_decision()` dan `rank_opportunities_smart()`.

#### D. Fee-to-Risk Ratio Guard (Anti-Gerus Fee di SL Terlalu Sempit)
- **Akar Masalah:** Di `crates/runtime/src/lib.rs:650-671` dan `crates/decision/src/lib.rs:118-129`, tidak ada pengecekan rasio biaya round-trip terhadap jarak Stop Loss. Jika jarak SL cuma `0.40%` (`40 bps`), round-trip taker fee + spread (`~12–14 bps`) langsung memakan **30–35% dari 1R** di setiap transaksi.
- **Desain Perbaikan:**
  - Tambahkan gerbang `FEE_DRAG_TOO_HIGH`: tolak entry jika `total_roundtrip_cost_bps / sl_dist_bps > 0.18` (maksimal 18% dari 1R untuk biaya transaksi).
  - Pada akun Nano/Micro, prioritaskan pair yang berada di *sweet spot* SL (`0.9% – 3.0%`): cukup lebar agar tidak habis oleh fee, cukup ketat agar masih muat di `min_notional`.

---

### 1.2 Smart Maker GTX (Best Bid/Ask) & Reduce-Only Limit TP1 (Hemat ~60% Fee)
- **Akar Masalah:**
  - Di `crates/execution/src/lib.rs:33-51`, `decide_entry_order_routing()` hanya memakai Maker GTX (`2 bps`) untuk strategi `mean_reversion` & `pullback` dengan `spread_bps <= 4.0`. Strategi `trend_continuation` & `squeeze_reversal` selalu Taker Market (`5 bps`).
  - Di `crates/execution/src/lib.rs:149`, order GTX dipasang di `reference_price` (last price), bukan Best Bid (Long) / Best Ask (Short) — rawan langsung `EXPIRED` oleh aturan Post-Only Binance.
  - Di `crates/execution/src/lib.rs:431`, semua exit TP1/TP2 selalu Taker Market (`5 bps`).
- **Desain Perbaikan:**
  - Kirim `best_bid` & `best_ask` dari `OrderBookSnapshot` ke `execute_entry_with_hard_sl()`: saat `prefer_limit = true`, pasang harga GTX tepat di **Best Bid** (untuk Long) atau **Best Ask** (untuk Short), tunggu hingga `1500ms`, lalu fallback mulus ke Market IOC jika belum terisi.
  - Perluas `decide_entry_order_routing()` agar juga memakai Maker GTX pada `trend_continuation` & `squeeze_reversal` ketika `!shock_detected && spread_bps <= 6.0 && atr_pct <= 0.015`.
  - Tambahkan opsi **Exchange-Side Reduce-Only Limit TP1** (Maker `2 bps`) untuk posisi yang tidak sedang dalam kondisi shock/emergency — saat harga menyentuh TP1 tanpa fill limit dalam 1.5 detik atau jika kondisi berubah jadi urgent, Guardian otomatis membatalkan limit TP dan menutup via reduce-only Market IOC.
  - *Dampak nyata:* Menurunkan biaya round-trip dari `~10 bps` (Taker+Taker) menuju `~4–7 bps` (Maker+Maker / Maker+Taker).

---

### 1.3 Post-SL & Post-Exit Per-Symbol Cooldown (Anti-Whipsaw)
- **Akar Masalah:** Tidak ada jeda ulang per simbol setelah posisi ditutup. Di akun Nano (1 posisi maksimal), pair yang baru kena Hard SL di candle chop 5m dapat langsung masuk kembali 5 detik kemudian dan membakar fee + memicu losing streak beruntun.
- **Desain Perbaikan:**
  - Tambahkan `symbol_cooldowns: HashMap<Symbol, DateTime<Utc>>` di `EngineRuntime` (dan simpan/pulihkan dari tabel `trades` terakhir di SQLite saat startup).
  - Aturan cooldown default:
    - Setelah **Hard SL / Emergency / Portfolio Risk Exit**: cooldown **20 menit** (4 candle 5m) untuk simbol yang sama (atau **30 menit** di Tier Nano/Micro).
    - Setelah **TP / Trailing Profit Exit**: cooldown **5 menit** (1 candle 5m) agar tidak langsung mengejar harga puncak setelah take profit.
  - Tampilkan status cooldown simbol secara transparan di `CandidatePipelineTrace` (`SYMBOL_IN_COOLDOWN`) dan UI Observatory.

### 1.4 Nano Minimum Capital Floor Guard (`InsufficientCapital` / `Observation`)
- **Akar Masalah:** Jika saldo akun Nano (mis. `$5.39`) turun setelah 1–2 loss sehingga `max_affordable_notional_usdt < $5.00` (di bawah `min_notional` semua pair Binance Futures setelah memperhitungkan 35% margin reserve), engine tetap melakukan scan dan mencatat penolakan setiap 5 detik tanpa memberi tahu operator secara jelas.
- **Desain Perbaikan:**
  - Tambahkan deteksi di `EngineRuntime`: bila `open_positions.is_empty()` dan `cap_profile.max_affordable_notional_usdt < min_exchange_notional` (~`$5.00`), alihkan sementara ke posture `Observation` dengan status jelas (`INSUFFICIENT_CAPITAL_FLOOR`), kirim 1× notifikasi alert (Telegram/Discord + UI banner) berisi angka saldo aktual vs estimasi minimum top-up, dan otomatis aktif kembali segera setelah deposit masuk terdeteksi oleh `sync_live_deposit_if_flat()`.

---

## Prioritas 2 — Keamanan & Reliabilitas Live 24/7 (Semua Tier)

### 2.1 Tutup 3 Bug Deadlock Operasional 24/7
- **Bug A — Daily/Weekly Rollover Deadlock (`crates/portfolio/src/lib.rs:145-175`):**
  - `rollover_periods()` saat ini hanya dipanggil di dalam `register_open_position()` & `record_closed_trade()`. Jika batas `max_trades_per_day` atau `max_daily_drawdown_pct` tercapai, entry diblokir sehingga saat pergantian hari `00:00 UTC` rollover tidak pernah berjalan — akun terkunci permanen sampai restart manual.
  - **Fix:** Panggil `self.portfolio.write().unwrap().rollover_periods(Utc::now())` di awal setiap `run_entry_scan_cycle()` dan di Loop 3 (periodic reconciliation).
- **Bug B — Operational Mode Tidak Pernah Diperbarui Saat Flat (`crates/runtime/src/lib.rs:924-979`):**
  - `run_position_guardian_tick()` langsung `return Ok(())` jika `open_syms.is_empty()` sebelum sempat memanggil `risk.evaluate_operational_mode(...)`. Akibatnya mode `Defensive` / `CapitalPreservation` / `Recovery` tidak pernah pulih kembali ke `Opportunity` setelah rollover hari baru, dan BTC flash crash saat flat tidak mengubah mode ke `Emergency`.
  - **Fix:** Pindahkan/duplikasi pembaruan `evaluate_operational_mode()` ke awal `run_entry_scan_cycle()` dan Loop 3 sehingga selalu mutakhir baik saat flat maupun saat ada posisi.
- **Bug C — `consecutive_api_errors` Tidak Pernah Reset (`crates/self-healing/src/lib.rs:53-90`):**
  - `record_api_success()` belum dipanggil di mana pun. Tiga error acak yang terjadi terpisah berminggu-minggu akan menumpuk menjadi `3` dan memicu **Emergency Kill Switch** secara keliru.
  - **Fix:** Panggil `self.self_healing.write().unwrap().record_api_success()` pada setiap operasi exchange inti yang sukses (scan tickers, reconciliation, order fill).

---

### 2.2 Dynamic WebSocket Subscribe/Unsubscribe untuk Pair Scanner Top-500
- **Akar Masalah:** Di `crates/runtime/src/lib.rs:2736-2746`, WebSocket combined stream hanya subscribe 10 simbol statis di `config.exchange.universe`. Di akun Nano, BTC/ETH tidak terjangkau `min_notional`, sehingga posisi sering terbuka di pair scanner #11–#500 (`WIFUSDT`, `PEPEUSDT`, dll.) yang **tidak mendapat WS Fast-Path (<5ms)** dan hanya mengandalkan REST refresh 2–15 detik.
- **Desain Perbaikan:**
  - Ubah `BinanceFuturesAdapter::spawn_combined_stream` agar menerima command channel (`mpsc::Receiver<WsControlCmd>` berisi `Subscribe(Vec<String>)` / `Unsubscribe(Vec<String>)`) menggunakan fitur resmi Binance Futures WS live `SUBSCRIBE` / `UNSUBSCRIBE`.
  - Setiap kali posisi baru terbuka atau simbol masuk `PullbackWatchlist` di luar 10 universe awal, kirim `SUBSCRIBE` otomatis untuk `<sym>@markPrice@1s`, `<sym>@aggTrade`, `<sym>@kline_5m`, `<sym>@depth20@500ms`.
  - Ketika posisi sudah ditutup dan simbol tidak lagi di watchlist maupun 10 universe dasar, kirim `UNSUBSCRIBE` agar konsumsi RAM/CPU tetap ketat di VPS 2 Core / 4 GB.
  - Saat WS reconnect, otomatis re-subscribe 10 universe + seluruh posisi terbuka & watchlist aktif.

---

### 2.3 Akurasi Exchange-Side Close, Realized Funding, Withdrawal Sync & Risk State Persistence
1. **Exact Exchange-Side Close Reconciliation (`crates/reconciliation/src/lib.rs:107-135`):**
   - Saat reconciliation mendeteksi posisi lokal sudah flat di Binance, jangan menebak `exit_px = pos.active_sl` & `HardStopLoss` (sebab bisa jadi yang kena adalah **Windfall TP Ceiling +4.5R**!).
   - Tambahkan endpoint adapter `fetch_recent_symbol_fills(symbol, since_ms)` (`GET /fapi/v1/userTrades`) & cek status order `exchange_sl_order_id` vs `exchange_tp_ceiling_order_id` untuk mendapatkan **harga fill aktual, total komisi aktual, dan alasan exit aktual** (Hard SL vs Trailing SL vs Windfall TP Ceiling vs Manual Close).
2. **Realized Funding Fee Tracking & Pre-Funding Window Guard:**
   - Tambahkan `fetch_funding_income(symbol, since_ms)` (`GET /fapi/v1/income?incomeType=FUNDING_FEE`) saat close/reconcile agar `pos.funding_paid` dan `TradeRecord.funding` mencerminkan potongan/rebate funding Binance yang sesungguhnya.
   - Tambahkan **Pre-Funding Window Guard** di `crates/decision/src/lib.rs`: jika `next_funding_time - now <= 15 menit` dan `directional_funding_cost_bps >= 5.0` (posisi harus membayar funding mahal dalam beberapa menit), tahan entry (`PRE_FUNDING_COST_WAIT`) sampai setelah payout funding selesai.
3. **Deteksi Penarikan Dana (Withdrawal) & Persistensi Risk State di SQLite:**
   - Pada `sync_live_deposit_if_flat()`, bedakan perubahan saldo saat flat antara deposit (`+delta`), withdrawal (`-delta`), dan realized PnL terakhir (menggunakan `/fapi/v1/income?incomeType=TRANSFER` jika tersedia di mode Live). Jika terdeteksi transfer keluar, sesuaikan `equity_usdt`, `day_start_equity_usdt`, `week_start_equity_usdt`, dan `peak_equity_usdt` agar tidak memicu false Daily/Total Drawdown atau Kill Switch.
   - Tambahkan tabel SQLite ringan `risk_state_snapshot` (1 baris singleton) untuk menyimpan `day_start_equity_usdt`, `week_start_equity_usdt`, `peak_equity_usdt`, `last_day_ordinal`, `last_iso_week`, `trades_today`, `consecutive_losses`, dan ringkasan `accountability` agar engine tidak "amnesia drawdown / loss streak" setelah VPS reboot atau daemon restart.

---

### 2.4 Fix 3 Bug "Data Membeku" pada 10 Pair Utama WebSocket (`1H Candles`, `OI & L/S Ratio`, `Parquet WS Flush`)
- **Akar Masalah:**
  - Di `crates/runtime/src/lib.rs:2737-2746`, WebSocket hanya subscribe `kline_5m`, `aggTrade`, `depth20@500ms`, `markPrice@1s`, `forceOrder` (**tidak ada `kline_1h`**).
  - Karena WS terus meng-update `last_update_utc` setiap 500ms, cek `age_ms > half_stale_ms` (`crates/runtime/src/lib.rs:615-627`) selalu `false` sehingga `refresh_symbol_data()` tidak pernah dipanggil ulang untuk 10 pair utama!
  - Akibatnya, setelah engine berjalan berjam-jam/berhari-hari:
    1. **Candle `1H` beku di jam startup** → `mtf_aligned_long/short` (`TrendContinuationStrategy`) dan chart `1H` di UI membaca struktur 1H basi.
    2. **`open_interest`, `open_interest_delta_pct`, dan `long_short_ratio` beku di jam startup** (`crates/runtime/src/lib.rs:2656-2685`) → klasifikasi `FreshLongBuildup`, `ShortCovering`, dan `crowding_side` menjadi basi.
    3. **Parquet Zstd historis** untuk 10 pair WS tidak bertambah terus karena `parquet.write_candles` hanya dipanggil di `refresh_symbol_data()`, bukan saat candle WS 5m selesai (*closed*).
- **Desain Perbaikan:**
  - Tambahkan stream `<sym>@kline_1h` pada initial universe WS dan Dynamic WS subscribe.
  - Tambahkan periodic lightweight **Derivatives OI & L/S Ratio refresh** setiap ~90–120 detik di Loop 3 untuk 10 pair universe + seluruh posisi aktif (hanya weight kecil, menjaga `FreshLongBuildup`/`ShortCovering` tetap live 24/7).
  - Setiap `ParsedBinanceStreamEvent::Candle(c)` dengan `c.is_closed == true && c.timeframe == Timeframe::M5`, kumpulkan dalam buffer kecil dan flush ke `ParquetHistoricalStore` secara periodik (mis. tiap 5 menit / saat candle tutup) sehingga data historis Parquet selalu lengkap untuk backtest & `research-worker`.

---

### 2.5 Fix Re-Sync `BinanceFuturesAdapter.clock_offset_ms` & Auto-Refresh `exchangeInfo` Setiap 6 Jam
- **Bug Clock Offset (`crates/runtime/src/lib.rs:2817-2822` & `crates/exchange-adapter/src/binance.rs:95-135`):**
  - Loop 3 memanggil `fetch_server_time_ms()` dan hanya menyimpan hasilnya ke `market_data.clock_drift_ms`, **tidak pernah meng-update `BinanceFuturesAdapter.clock_offset_ms`** yang dipakai menandatangani signed request. Jika jam VPS bergeser setelah beberapa hari, order bisa ditolak `-1021 Timestamp outside recvWindow`.
  - **Fix:** Perbarui `self.clock_offset_ms` langsung di dalam `BinanceFuturesAdapter::fetch_server_time_ms()` agar setiap pengecekan periodik langsung menjaga presisi timestamp signing.
- **Auto-Refresh `exchangeInfo` (`crates/runtime/src/lib.rs:313-335`):**
  - `fetch_contract_specs()` saat ini hanya dijalankan sekali saat startup.
  - **Fix:** Jalankan ulang `fetch_contract_specs()` otomatis setiap **6 jam** di Loop 3 (weight = 1), panggil `md.update_contract_spec(...)` untuk menangkap perubahan `tickSize`, `lotSize`, `minNotional`, pair baru populer, dan status `SETTLING` / `PENDING_DELISTING`.

---

### 2.6 Binance Private User Data Stream (`listenKey`) — Deteksi Fill & SL/TP < 100ms
- **Akar Masalah:** Jika Hard SL, Windfall TP Ceiling, atau penutupan manual tereksekusi di server Binance, engine baru mengetahuinya **20–30 detik kemudian** saat polling reconciliation. Selama jeda itu Guardian masih mengira posisi terbuka dan bisa mengirim order redundant (`-2022 ReduceOnly Order is rejected`).
- **Desain Perbaikan:**
  - Di mode `Live`, buka koneksi **Binance Futures Private User Data Stream** (`POST /fapi/v1/listenKey` + keepalive `PUT /fapi/v1/listenKey` tiap 30 menit + auto-reconnect).
  - Tangkap event `ORDER_TRADE_UPDATE` (fill/cancel/expire SL/TP/Limit entry) dan `ACCOUNT_UPDATE` (perubahan posisi/saldo/funding) untuk langsung membangunkan reconciliation & memperbarui `PortfolioBook` + notifikasi dalam `< 100ms`.

---

## Prioritas 3 — Fitur Harian & Validasi Strategi

### 3.1 Notifikasi Native Telegram & Discord + Daily Recap
- **Akar Masalah:** `crates/notification/src/lib.rs:159-169` hanya mengirim `{"text": body}` (format Slack — gagal di Discord & Telegram).
- **Desain Perbaikan:**
  - Auto-deteksi webhook **Discord** (`discord.com/api/webhooks/...`) → kirim `{"content": body}`.
  - Dukungan native **Telegram Bot API** via environment variable opsional `TELEGRAM_BOT_TOKEN` & `TELEGRAM_CHAT_ID` (atau config) → `POST https://api.telegram.org/bot<TOKEN>/sendMessage` dengan formatting ringkas yang enak dibaca di HP.
  - Kirim alert penting: `SETUP`, `UPDATE` (BE/TP1/Windfall), `CLOSE` (Net PnL + R), `KILL_SWITCH` / `EMERGENCY`, dan **Daily Recap** otomatis tiap `00:00 UTC` (Equity, Tier, PnL hari ini, Win Rate, Drawdown, jumlah scan & alasan WAIT teratas).

### 3.2 Shadow Virtual Portfolio (Simulasi Live Data dengan PnL Nyata)
- **Akar Masalah:** Di `mode = "shadow"` (`crates/runtime/src/lib.rs:1762-1808`), sinyal hanya dicatat sebagai log `SHADOW_SIGNAL_SIMULATED` tanpa melacak apakah sinyal itu akhirnya kena TP atau SL.
- **Desain Perbaikan:**
  - Ketika `mode = "shadow"`, buka **posisi virtual** di `PortfolioBook` pada harga live orderbook Binance (termasuk simulasi spread/slippage & fee maker/taker), jalankan seluruh Position Guardian (Break-Even `0.7R`, Adaptive Trailing `1.25R`, Windfall Harvest, 13 Exit Mechanisms) pada harga live WebSocket, lalu catat hasil akhirnya ke `trades` (dengan tag `"shadow_virtual": true` di `attribution`) agar user bisa memantau **Win Rate, Profit Factor, dan kurva Equity nyata** di UI Observatory tanpa risiko uang asli.

### 3.3 Hubungkan `research-worker` ke SQLite & UI Observatory
- **Akar Masalah:** `apps/research-worker/src/main.rs` menjalankan walk-forward & strategy evolution harian, tetapi hasilnya hanya dicetak ke stdout dan tidak tersimpan ke SQLite.
- **Desain Perbaikan:**
  - Simpan ringkasan hasil `research-worker` ke tabel SQLite `research_runs` (timestamp, symbol, data_source, OOS expectancy, DSR, max DD, verdict) dan tampilkan riwayatnya secara otomatis di tab **Research Lab** UI Observatory.

### 3.4 Lengkapi Operator CLI (`apps/cli/src/main.rs`)
- **Akar Masalah:** UI & `risk/src/lib.rs` menyebutkan bahwa reset Kill Switch memerlukan Operator CLI lokal, tetapi `apps/cli/src/main.rs` belum memiliki command untuk operasi darurat maupun status cepat.
- **Desain Perbaikan:** Tambahkan 5 subcommand lokal di `trading-engine-cli`:
  - `status` — ringkasan cepat mode operasional, equity, tier, posisi terbuka, kill switch, dan kesehatan SQLite.
  - `trigger-kill-switch --reason "..."` — mengaktifkan kill switch lewat `system_state` SQLite (dibaca daemon).
  - `reset-kill-switch` — mereset kill switch secara aman ke `OperationalMode::Recovery`.
  - `emergency-close-all --confirm` — panic button lokal dari SSH VPS untuk menutup seluruh posisi terbuka via reduce-only Market IOC & membatalkan seluruh order terbuka.
  - `backup-db --out <path>` — backup konsisten SQLite WAL (`VACUUM INTO`) sebelum upgrade VPS.

### 3.5 Lengkapi Strategy Evolution Wiring & Telemetri Read-Only Observatory
- **Strategy Evolution (`crates/strategy-evolution/src/lib.rs` & `crates/runtime/src/lib.rs`):**
  - Daftarkan `breakout_validated_v1` dan `squeeze_reversal_v1` ke `StrategyEvolutionManager::with_initial_champions()` agar ke-4 strategi aktif terlacak lengkap.
  - Hubungkan `evolution.check_auto_rollback(strategy_id, rolling_exp_r)` saat trade ditutup dan `learning.record_missed_opportunity(...)` saat sinyal bagus yang diblokir resolusinya menguntungkan.
- **Telemetri Read-Only Tambahan untuk UI Observatory (`crates/runtime/src/observatory.rs`):**
  - Ekspos: `rate_limit_used_weight`, `rate_limit_max_weight`, `engine_uptime_secs`, `clock_drift_ms`, `active_ws_streams`, `active_cooldowns`, `active_config_summary` (read-only, zero secrets!), `recent_predictions` (20 terbaru + status resolusi), serta `research_runs` dari SQLite.

---

## Peta File yang Akan Disentuh Saat Eksekusi

| Area | File Utama |
|---|---|
| Sizing & Tier Nano | `crates/capital-management/src/lib.rs` |
| Slippage Notional & Liquidity | `crates/liquidity/src/lib.rs`, `crates/opportunity/src/lib.rs` |
| Decision, Fee-to-Risk & Pre-Funding | `crates/decision/src/lib.rs` |
| TP Adaptation & SingleStage100 | `crates/exit-intelligence/src/lib.rs` |
| Smart Maker GTX & Limit TP1 | `crates/execution/src/lib.rs` |
| Dynamic WS, User Data Stream (`listenKey`), Clock Offset & Binance `userTrades`/`income` | `crates/exchange-adapter/src/binance.rs`, `crates/exchange-adapter/src/traits.rs`, `crates/exchange-adapter/src/paper.rs`, `crates/exchange-adapter/src/rate_limit.rs` |
| Exchange-Side Close Reconciliation | `crates/reconciliation/src/lib.rs` |
| Rollover, Withdrawal & Risk State Persistence | `crates/portfolio/src/lib.rs`, `crates/persistence/src/sqlite.rs` |
| Runtime Loops, `kline_1h`/OI Refresh, Cooldown, Shadow Virtual Book & Observatory Telemetry | `crates/runtime/src/lib.rs`, `crates/runtime/src/observatory.rs` |
| Strategy Evolution Registry & Auto-Rollback | `crates/strategy-evolution/src/lib.rs` |
| Telegram / Discord + Daily Recap | `crates/notification/src/lib.rs` |
| Research Worker SQLite Persistence & Operator CLI | `apps/research-worker/src/main.rs`, `apps/cli/src/main.rs` |
| Regression & Nano Invariant Tests | `tests/integration-suite/tests/engine_suite.rs` |

---

## Urutan Eksekusi yang Disarankan (Jika Disetujui)

1. **Fase A — Nano Core, Anti-Deadlock & Anti-Data-Beku (Prioritas 1.1, 1.3, 1.4, 2.1, 2.4, 2.5):**
   Fix min-notional bump tier-aware, pre-trade TP adaptation + `SingleStage100` target, notional-aware slippage, fee-to-risk guard, per-symbol post-SL cooldown, Nano minimum capital floor guard, rollover deadlock, flat-mode evaluation, `record_api_success`, `kline_1h` + periodic OI/L-S refresh + Parquet WS flush, `clock_offset_ms` live re-sync, dan auto-refresh `exchangeInfo` tiap 6 jam.
2. **Fase B — Fee Efficiency, Dynamic WS, Private Stream & Exchange Accuracy (Prioritas 1.2, 2.2, 2.3, 2.6):**
   GTX Best Bid/Ask + Limit TP1, Dynamic WS `SUBSCRIBE`/`UNSUBSCRIBE`, Binance Private User Data Stream (`listenKey`), exact `userTrades` reconciliation, realized funding fee + pre-funding guard, withdrawal sync, dan SQLite risk-state persistence.
3. **Fase C — Daily Ops, Operator CLI, Evolution & Observatory Telemetry (Prioritas 3.1–3.5):**
   Native Telegram & Discord + Daily Recap, Shadow Virtual Portfolio, `research-worker` SQLite persistence, Operator CLI (`status`, `kill-switch`, `emergency-close-all`, `backup-db`), Strategy Evolution full 4-strategy wiring, dan field telemetri read-only baru untuk UI.
4. **Fase D — UI/UX & Full Responsive Redesign (`docs/UI-UX-REDESIGN-PLAN.md`):**
   Implementasi seluruh UI/UX & responsive upgrade termasuk Live Equity Curve, Per-Position Liquidation/Funding/Hold/Protection details, Performance Breakdown & Cost Waterfall, Export CSV/JSON, Market Pulse & Funding/Squeeze Radar, Rate-Limit Meter, Active Config Read-Only, dan In-App Alert Toasts.
5. **Fase E — Verifikasi Total & Pengemasan VPS:**
   - Tambahkan **18+ test baru** di `integration-suite` (Nano $5.39 sizing & bump, `SingleStage100` R:R consistency, notional slippage, fee-to-risk guard, Nano min-capital floor, midnight rollover deadlock, flat-mode recovery, API success reset, post-SL cooldown, `kline_1h` & OI refresh, `clock_offset_ms` sync, exchange-side Windfall TP vs SL reconciliation, withdrawal sync, risk-state SQLite restart recovery, Telegram/Discord format, Shadow virtual trade lifecycle, Strategy Evolution 4-strategy rollback, Observatory read-only telemetry).
   - Verifikasi `cargo clippy --workspace --all-targets -- -D warnings` (0 warnings), `cargo test -p integration-suite` (100% PASS), `npm run build` di `web/`, dan build ulang `C:\Users\yogaa\OneDrive\Documents\backuptrading\trading-engine-vps.zip`.
