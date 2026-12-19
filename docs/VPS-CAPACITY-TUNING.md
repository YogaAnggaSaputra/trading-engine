# VPS Capacity Tuning (2 Core CPU, 4 GB RAM, 60 GB Storage)

## 1. Memory Budget (4,096 MB Total)
- **Linux OS:** ~768 MB
- **Main Rust Daemon (`trading-engine-daemon`):** Hard Systemd cap `MemoryMax=1024M` (target normal 150–450 MB).
  - All in-memory history uses fixed-capacity `RingBuffer<T>` (default 512 candles / 2048 trades / 256 snapshots per tracked symbol) preventing memory leaks.
  - Local order books retain only top 100 levels per side.
- **On-Demand Research Worker (`trading-engine-research`):** Hard cap `MemoryMax=512M`, `CPUQuota=55%`, `Nice=15`, DuckDB bounded to `SET threads=1; SET memory_limit='512MB';`.
- **Caddy + Networking:** ~128–256 MB.
- **Headroom:** > 1,500 MB free safety margin.

## 2. Storage Budget (60 GB Total)
- SQLite WAL operational DB: capped via periodic log/decision pruning & `PRAGMA wal_checkpoint(TRUNCATE)`.
- Historical candles: Apache Parquet with Zstandard (level 3) compression + automatic `retention_days` rolling eviction.
- Logs: daily rolling appender via `tracing-appender`.
- Free space reserve: **15 GB minimum** monitored by `ResourceGuardian`.

## 3. Priority Throttling (P0–P7)
- **P0 (Hard SL & Exchange Protection):** ALWAYS runs, never throttled or paused.
- **P1–P2 (Active Positions & Exit Intelligence):** Always prioritized.
- **P3–P4 (New Entry & Broad Scans):** Throttled at elevated pressure, paused at critical pressure.
- **P5–P7 (Stats, Backtesting, Evolution):** Immediately paused when CPU/RAM/Disk pressure elevates.
