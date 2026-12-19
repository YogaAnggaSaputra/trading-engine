# Trading Engine Live Observatory (Tailscale Private Access)

Panduan singkat untuk memantau seluruh cara kerja autonomous trading engine secara **live** — mulai dari broad scanner 500 pair, hygiene filter, breadth & relative strength, deep quant (HMM 3-state, Bayesian, Student-t, Order Flow, Derivatives & Hawkes Cascade), strategy matching, anti-FOMO pullback watchlist, Bayesian decision, risk & Kelly sizing, 11-stage position guardian, sampai post-trade counterfactual & adaptive learning — secara privat melalui **Tailscale**.

## Arsitektur Keamanan (Zero Public Exposure)

1. **Single Process (Hemat RAM VPS 2-Core / 4 GB):** Frontend React/TypeScript dikompilasi menjadi static asset ringan (`web/dist`, ~75 KB gzipped + self-hosted fonts tanpa CDN eksternal) dan disajikan langsung oleh `trading-engine-daemon` (Axum).
2. **Tailscale Network Gate di Level Aplikasi:** Semua endpoint Observatory (`/`, `/assets/*`, `/ui/api/*`) hanya menerima koneksi dari:
   - Loopback (`127.0.0.1`, `::1`) — digunakan oleh `tailscale serve`
   - Tailscale IPv4 CGNAT (`100.64.0.0/10`)
   - Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`)
   - Setiap request dari IP publik (atau `X-Forwarded-For` publik) otomatis ditolak dengan `403 TAILSCALE_NETWORK_REQUIRED`.
3. **Blokir di Caddy Publik:** `deployment/caddy/Caddyfile` hanya mengekspos `/api/v1/*` (tetap wajib Bearer + HMAC-SHA256 + anti-replay nonce) dan mengembalikan `404` untuk `/` serta `/ui/*`.
4. **Read-Only Core:** Observatory **tidak memiliki** endpoint untuk kirim live order, ubah `RiskHardLimits`, reset kill-switch, baca secret Binance, atau withdrawal. Fitur interaktif dibatasi hanya pada **Research Lab** (Historical Backtest, Purged Walk-Forward Validation, dan pengajuan `PENDING_APPROVAL` strategy proposal).

---

## Cara Build & Deploy di VPS

### 1. Build Frontend Static Bundle (`web/dist`)

Di komputer lokal atau VPS build machine (Node.js 20+):

```bash
cd web
npm install
npm run build
```

Hasil build ada di `web/dist/`. Copy folder `web/dist/` ke VPS:

```bash
sudo mkdir -p /opt/trading-engine/web
sudo cp -r web/dist /opt/trading-engine/web/dist
sudo chown -R trader:trader /opt/trading-engine/web
```

*(Daemon otomatis mencari `web/dist` di konfigurasi `[api].web_dist_dir`, env `OBSERVATORY_WEB_DIR`, `./web/dist`, atau `/opt/trading-engine/web/dist`.)*

### 2. Pastikan Config `[api]` Aktif

Pada `/etc/trading-engine/production.toml` (atau `config/default.toml`):

```toml
[api]
bind_addr = "127.0.0.1:8080"
enable_openapi = true
enable_observatory_ui = true
web_dist_dir = "/opt/trading-engine/web/dist"
hmac_window_secs = 60
rate_limit_rpm = 120
```

### 3. Ekspos Secara Privat via Tailscale HTTPS (Direkomendasikan)

Di VPS (pastikan `tailscale` sudah login ke tailnet Anda):

```bash
chmod +x scripts/tailscale-serve.sh
sudo ./scripts/tailscale-serve.sh 8080
```

Atau langsung jalankan:

```bash
sudo tailscale serve --bg 8080
```

Tailscale akan memberikan URL HTTPS privat dengan sertifikat TLS otomatis, misalnya:

```text
https://<nama-vps>.<tailnet-anda>.ts.net/
```

Buka URL tersebut dari browser laptop atau HP Anda yang terhubung ke Tailscale.

> **Penting:** Jangan pernah gunakan `tailscale funnel` (Funnel membuka akses ke internet publik). Selalu gunakan `tailscale serve` saja.

### 4. (Opsional) Tambahan Token Akses di Dalam Tailnet

Jika tailnet Anda dipakai lebih dari satu orang, tambahkan token tambahan di `/etc/trading-engine/env`:

```bash
OBSERVATORY_ACCESS_TOKEN="ganti-dengan-64-hex-token-acak"
```

Restart daemon (`sudo systemctl restart trading-engine.service`), lalu buka Observatory dengan:

```text
https://<nama-vps>.<tailnet-anda>.ts.net/?token=<OBSERVATORY_ACCESS_TOKEN>
```

---

## Menjalankan Secara Lokal (Paper Mode)

```bash
# 1. Build UI sekali
cd web && npm install && npm run build && cd ..

# 2. Jalankan daemon (Paper Mode default di 127.0.0.1:8080)
cargo run -p daemon -- --config config/default.toml
```

Lalu buka `http://127.0.0.1:8080/` di browser.

---

## Ringkasan 6 Workspace Live Observatory

1. **Pipeline Live** — Diagram transit 10 stasiun (`01 Universe` → `10 Guardian`) + cabang `Filtered Out`, `Quarantined`, `Watchlist Pullback` (loop), `WAIT/Gate`, dan `Post-Trade Learning`. Klik stasiun atau baris pair untuk melacak rute eksak pair tersebut.
2. **Market & Quant** — Chart candlestick OHLCV + Volume interaktif (5m/1h) dengan overlay Kalman, VWAP, Support/Resistance, Volume Profile (POC/VAL/VAH), Liquidation Zones, dan garis SL/TP posisi aktif + dekomposisi penuh HMM, Bayesian, Student-t, Order Flow, Derivatives, Hawkes Cascade, dan L2 Order Book.
3. **Positions & Orders** — Strip 11-Stage Lifecycle FSM, Hard SL vs Active Trailing SL vs TP1–TP3, Thesis Health, Persisted Orders ledger, dan laporan Reconciliation + Self-Healing.
4. **Decisions & Trades** — Filter Decision Log (`WAIT`/`ENTER`/`SHADOW`) dengan inspeksi evidence JSON, Closed Trades, tabel Counterfactual Regret (SQLite), dan structured notifications (`SETUP`/`UPDATE`/`CLOSE`).
5. **Learning & Risk** — Portfolio Risk & Immutable Hard Limits, Adaptive Capital Tier, matriks korelasi Ledoit-Wolf Shrinkage, Prediction Accountability (Brier Score & 5-bin calibration), Statistical Adaptive Learning, dan VPS Resource Guardian (P0–P7).
6. **Research Lab** — Backtest historis (memprioritaskan Parquet Zstd + label eksplisit `data_source` & kurva equity), Purged Walk-Forward Validator (PSR/DSR/Bootstrap CI), Strategy Evolution Registry, dan form pengajuan proposal `PENDING_APPROVAL`.
