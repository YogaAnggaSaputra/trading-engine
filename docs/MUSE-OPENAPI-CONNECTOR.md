# Muse from Meta — OpenAPI Connector Integration Guide

## 1. Architecture
- **Connector Type:** HTTPS REST + **OpenAPI 3.1** (`GET /openapi.json` or exported `docs/openapi.json`).
- **Operational Independence:** Trading, Hard SL protection, Dynamic Exits, and Self-Healing run 100% inside the Rust daemon on the VPS. If Muse is offline or disconnected, trading continues unaffected (`AI Token Cost = 0`).

## 2. Generating Least-Privilege Credentials
Run locally on the VPS:
```bash
trading-engine-cli generate-muse-credentials
trading-engine-cli export-openapi --out docs/openapi.json
```
Set `MUSE_API_BEARER_TOKEN` and `MUSE_API_HMAC_SECRET` in `/etc/trading-engine/env` (`chmod 600`).

## 3. Authentication Headers
Every request from Muse / external clients includes:
- `Authorization: Bearer <MUSE_API_BEARER_TOKEN>`
- `X-Timestamp: <unix_seconds>` (replay-protected within `hmac_window_secs`)
- `X-Signature: HMAC-SHA256(secret, "{timestamp}\n{METHOD}\n{path}\n{sha256(body)}")`

## 4. Permission Matrix (Enforced at Both Caddy Edge & Axum Security Layer)
| Capability | Muse Allowed? | Endpoint |
| :--- | :--- | :--- |
| Market analysis & drivers | **Yes** | `GET /api/v1/market/{pair}/analysis`, `/drivers`, `/liquidation-zones` |
| Universe scan & squeeze/whale radar | **Yes** | `GET /api/v1/scanner/opportunities`, `/intelligence/squeeze`, `/whale-activity` |
| Portfolio risk, performance, diagnostics | **Yes** | `GET /api/v1/risk/portfolio`, `/performance/summary`, `/diagnostics/no-entry`, `/learning/summary`, `/system/health` |
| Historical backtest & bounded paper sim | **Yes** | `POST /api/v1/research/backtest`, `/api/v1/paper/simulate` |
| Propose strategy change | **Queued only** | `POST /api/v1/strategies/propose` (requires local CLI `approve-strategy`) |
| Live order execution / Reset kill switch / Read secrets / SSH / Withdrawal | **PERMANENTLY FORBIDDEN (403)** | Hard-denied at policy & routing layers |
