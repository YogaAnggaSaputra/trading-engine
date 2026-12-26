#!/usr/bin/env bash
# bot status | log | mulai | stop | tutup | cek | hp
set -euo pipefail
[[ $EUID -eq 0 ]] || exec sudo "$0" "$@"
cd /opt/trading-engine
cli() { ( set -a; . /etc/trading-engine/env; set +a
          exec runuser -u trader -- /opt/trading-engine/bin/trading-engine-cli -c /etc/trading-engine/production.toml "$@" ); }
case "${1:-status}" in
    status) systemctl is-active trading-engine || true; cli status
            journalctl -u trading-engine -n 4000 --no-pager -o cat | grep -E "Momentum ranked|Opened #|WARN|ERROR" | tail -8 || true ;;
    log)    journalctl -u trading-engine -f -o cat ;;
    mulai)  cli status | grep kill_switch; cli reset-kill-switch; systemctl enable --now trading-engine; echo "Bot menyala." ;;
    stop)   systemctl disable --now trading-engine
            echo "Bot berhenti. Posisi yang terbuka TIDAK ditutup: hanya dijaga stop di Binance, dan stop itu tidak digeser lagi. Tutup semua: bot tutup" ;;
    tutup)  systemctl disable --now trading-engine; cli emergency-close-all --confirm ;;
    cek)    cli check-account --max-usdt 20 ;;
    hp)     if ! command -v tailscale >/dev/null; then
                # Their website turns some downloads away (403); their GitHub has the same script.
                { curl -fsSL https://tailscale.com/install.sh ||
                  curl -fsSL https://raw.githubusercontent.com/tailscale/tailscale/main/scripts/installer.sh; } | sh
            fi
            # Prints a link: open it and sign in with the same account as on the phone.
            tailscale status >/dev/null 2>&1 || tailscale up --hostname=bot-vps
            # Only inside your own Tailscale network. Never `tailscale funnel`: that opens it to the internet.
            tailscale serve --bg --http=80 http://127.0.0.1:8080 >/dev/null
            name=$(tailscale status --json | sed -n 's/.*"DNSName": *"\([^"]*\)\.".*/\1/p' | head -1)
            [[ -n $name ]] || { echo "Tailscale belum tersambung. Ulangi: bot hp"; exit 1; }
            echo "Di aplikasi Bot Pantau, isi alamat: ${name%%.*}"
            echo "Kalau tidak ketemu, pakai nama lengkapnya: $name" ;;
    *)      sed -n 2p "$0"; exit 1 ;;
esac
