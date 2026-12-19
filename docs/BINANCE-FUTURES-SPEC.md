# Binance USDT-M Futures Integration Specification

## 1. Locked Exchange Target
- **Exchange:** Binance USDT-M Perpetual Futures (`fapi.binance.com` / `fstream.binance.com`)
- **Testnet:** `testnet.binancefuture.com` / `stream.binancefuture.com`
- **Margin Mode:** `ISOLATED` by default (prevents single-position cascading liquidation)
- **Trigger Price Type:** `MARK_PRICE` for all `STOP_MARKET` / `TAKE_PROFIT_MARKET` orders (Edge Case #9)

## 2. Weight & Rate-Limit Protection
- Binance Futures 1-minute weight limit: `2400` (`X-MBX-USED-WEIGHT-1M`).
- **Reserved P0 Quota:** `400–600` weight strictly reserved for P0 Hard SL, emergency reduce-only exits, and reconciliation so broad market scanning (`P4`) can never starve position protection.

## 3. Exchange-Side P0 Hard Stop Loss & Edge-Case Controls
1. Every entry fill is immediately followed by an exchange-side `STOP_MARKET` order with `reduceOnly=true`, `workingType=MARK_PRICE`, and exact rounded `filled_qty` (handles partial fills).
2. If Binance rejects the Stop Loss (e.g., `-2021 Order would immediately trigger`), the engine retries once with a non-widening tick shift; if still rejected, it executes an immediate P0 `MARKET` `reduceOnly=true` emergency close so zero unprotected exposure persists.
3. All orders carry a deterministic `newClientOrderId` reserved in SQLite WAL before transmission (`Anti-Duplicate Order`).
4. Clock offset is synchronized against `/fapi/v1/time` on startup and guarded against drift > `max_clock_drift_ms`.
5. Local L2 order books enforce strict Binance Futures `pu == last_update_id` continuity; any gap quarantines the symbol and triggers a clean `/fapi/v1/depth` snapshot rebuild.
