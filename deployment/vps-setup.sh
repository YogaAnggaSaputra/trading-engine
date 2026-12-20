#!/usr/bin/env bash
set -euo pipefail

# VPS Provisioning Script for Debian Stable / Ubuntu LTS (2 Core CPU, 4 GB RAM, 60 GB Storage)
echo "=== Provisioning Autonomous Quantitative Trading Engine (Binance Futures) ==="

sudo apt-get update
sudo apt-get install -y ca-certificates curl chrony caddy sqlite3 ufw

# Enable NTP clock synchronization (prevents Binance API clock drift rejections)
sudo systemctl enable --now chrony

# Dedicated least-privilege system user
if ! id -u trader >/dev/null 2>&1; then
    sudo useradd --system --home /opt/trading-engine --shell /usr/sbin/nologin trader
fi

sudo mkdir -p /opt/trading-engine/bin /opt/trading-engine/web /opt/trading-engine/scripts /etc/trading-engine /var/lib/trading-engine/parquet /var/log/trading-engine /var/backups/trading-engine
sudo chown -R trader:trader /opt/trading-engine /var/lib/trading-engine /var/log/trading-engine /var/backups/trading-engine
sudo chown root:trader /etc/trading-engine
sudo chmod 750 /etc/trading-engine

# Firewall: SSH + HTTPS only (port 8080 stays loopback-only behind Caddy & Tailscale Serve!)
sudo ufw default deny incoming
sudo ufw default allow outgoing
sudo ufw allow 22/tcp
sudo ufw allow 80/tcp
sudo ufw allow 443/tcp
sudo ufw --force enable

echo "=== Next steps ==="
echo "1. Copy release binaries to /opt/trading-engine/bin/, scripts/ to /opt/trading-engine/scripts/, and compiled web/dist to /opt/trading-engine/web/dist"
echo "2. Copy config/adaptive-auto.toml.example (or config/production.toml.example) -> /etc/trading-engine/production.toml"
echo "   Optional pure-crypto filter: set allow_tradfi_perpetuals = false under [exchange] to exclude equity/ETF perps (e.g. SOXLUSDT)."
echo "   Ensure sqlite_path/parquet_dir/logs_dir point to /var/lib/trading-engine & /var/log/trading-engine, then: sudo chown root:trader /etc/trading-engine/production.toml && sudo chmod 640 /etc/trading-engine/production.toml"
echo "3. Create /etc/trading-engine/env with chmod 600 (root:root): MUSE_API_BEARER_TOKEN, MUSE_API_HMAC_SECRET, BINANCE_FUTURES_API_KEY, BINANCE_FUTURES_API_SECRET (optional: OBSERVATORY_ACCESS_TOKEN, TELEGRAM_BOT_TOKEN, TELEGRAM_CHAT_ID)"
echo "4. Copy deployment/systemd/* -> /etc/systemd/system/ && sudo systemctl daemon-reload && sudo systemctl enable --now trading-engine-backup.timer trading-engine-research.timer"
echo "5. Copy deployment/caddy/Caddyfile -> /etc/caddy/Caddyfile && sudo systemctl reload caddy"
echo "6. Private Live Observatory via Tailscale: sudo ./scripts/tailscale-serve.sh 8080 (never use tailscale funnel)"
echo "7. Backfill real historical klines (eliminates synthetic_fallback in research-worker):"
echo "   sudo -u trader /opt/trading-engine/bin/trading-engine-cli -c /etc/trading-engine/production.toml backfill-klines --symbols BTCUSDT,ETHUSDT,SOLUSDT,DOGEUSDT,XRPUSDT --days 30 --timeframe 5m"
echo "8. Verify Testnet/Paper Mode first, verify Binance Futures is in ONE-WAY MODE (non-Hedge) & Single-Asset Mode, then: sudo systemctl enable --now trading-engine.service"
