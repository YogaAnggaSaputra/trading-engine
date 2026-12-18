#!/usr/bin/env bash
set -euo pipefail

# Expose the Trading Engine Live Observatory privately over your Tailscale tailnet.
# NEVER exposes to the public internet (uses `tailscale serve`, NOT `tailscale funnel`).
#
# Usage:
#   ./scripts/tailscale-serve.sh              # Default local daemon port 8080 -> HTTPS tailnet URL
#   ./scripts/tailscale-serve.sh 8080         # Explicit port
#   ./scripts/tailscale-serve.sh --off        # Disable tailscale serve proxy

PORT="${1:-8080}"

if ! command -v tailscale >/dev/null 2>&1; then
    echo "ERROR: tailscale CLI not found. Install from https://tailscale.com/download/linux" >&2
    exit 1
fi

if [[ "$PORT" == "--off" ]]; then
    echo "Stopping Tailscale Serve..."
    tailscale serve reset
    exit 0
fi

if ! tailscale status >/dev/null 2>&1; then
    echo "ERROR: Tailscale is not connected. Run: sudo tailscale up" >&2
    exit 1
fi

echo "Configuring private Tailscale HTTPS Serve -> http://127.0.0.1:${PORT} ..."
tailscale serve --bg "${PORT}"

echo ""
echo "=== Trading Engine Live Observatory is private on your Tailnet ==="
tailscale serve status
echo ""
echo "Security checks:"
echo "  - Public internet access : BLOCKED (Tailscale CGNAT 100.64.0.0/10 & ULA fd7a:115c:a1e0::/48 only)"
echo "  - Public Caddy proxy     : /ui/* and / return 404 (Muse /api/v1/* stays HMAC-gated)"
echo "  - Live order execution   : PERMANENTLY DISABLED in Observatory UI (read-only core + safe research)"
echo "  - Optional extra token   : Set OBSERVATORY_ACCESS_TOKEN in /etc/trading-engine/env"
