# Operations Runbook

## 1. Pre-Live Rollout Checklist
1. Validate TOML config: `trading-engine-cli validate-config --config config/production.toml`
2. Run full test + invariant + 15 Crisis Simulation suite: `cargo test --workspace`
3. Run VPS capacity benchmark: `./scripts/benchmark-vps.sh`
4. Run 24/7 in `mode = "paper"` until net expectancy (after fee, funding, slippage) and Brier calibration score are verified.
5. Only flip to `mode = "live"` with bounded initial capital after every gate passes.

## 2. Reviewing & Approving a Muse Strategy Proposal
```bash
trading-engine-cli approve-strategy --config /etc/trading-engine/production.toml --proposal-id <UUID>
```

## 3. Handling Emergency Mode / Kill Switch
- External APIs (including Muse) **cannot** reset the Kill Switch.
- Inspect root cause via logs (`/var/log/trading-engine/`) and Binance Futures positions.
- Verify exchange positions are flat or protected by exchange-side `STOP_MARKET` orders before restarting cleanly into `Recovery -> Observation -> Paper/Live`.

## True shadow soak (shadow_mode)

`momentum_entries_enabled=false` only gates momentum; legacy entries
remain live. For a safe live-data soak set in `[engine]`:

```toml
shadow_mode = true
```

All entry execution (legacy, pullback, momentum) is then blocked at
the tournament choke point; scanning/classification/ranking/sizing and
decision/no-trade logging continue. Would-be entries persist to
`decision_logs` as `action='ShadowEnter'`,
`reason_code='SHADOW_MODE_ENTRY_BLOCKED'` (deduped per
symbol/side/strategy per 900s). Existing-position protection is
unaffected. Startup logs a SHADOW MODE banner. Turning it off and
starting live still requires explicit operator approval.

### Momentum under shadow (hard interlock)

`momentum_entries_enabled=true` is only valid together with
`shadow_mode=true`. Config validation rejects momentum-on +
shadow-off: live momentum still requires Yoga's explicit approval
and a deliberate change removing the interlock in
`crates/domain/src/config.rs`. A config edit alone can never enable
live momentum entries. Under shadow, momentum setups flow through
the full pipeline and persist as ShadowEnter; sizing rejections
persist separately as `action='ShadowSizingRejected'`,
`reason_code='SHADOW_SIZING_REJECTED'`.

Scan-stage eligibility: symbols with no contract spec while specs
are loaded (not-signed/unknown contracts such as TradFi perps
without a signed agreement), TradFi-agreement contracts while
`allow_tradfi_perpetuals=false`, non-trading contracts, and symbols
whose `min_notional` exceeds the account tier's max affordable
notional are filtered before deep analysis and again before
tournament evaluation (watchlist symbols included).
