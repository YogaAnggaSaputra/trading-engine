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

## Unified effective risk cap + losing-streak decay (anti-lockout)

Feasibility and actual sizing read ONE cap from
`capital_management::effective_risk_cap`: tier/hard cap multiplied by
streak, setup-grade, drawdown, volatility and portfolio-heat factors,
every factor <= 1 (downward only, never above the tier cap). Example:
tier cap 0.75%, streak 3 (x0.45), grade A (x1.0) => cap 0.3375% in
both gates; feasibility can no longer pass a candidate at 0.75% that
sizing then deterministically kills at 0.3375%. Drawdown at/over the
daily/weekly/total hard limit sets the cap to 0 (hard halt).

Losing streak decays with time so streak + infeasible sizing cannot
lock the engine forever:

```toml
[risk]
losing_streak_decay_secs = 86400  # 1 effective step per 24h, no trade, flat
losing_streak_decay_floor = 0
```

Rationale for 24h/step: a loss cluster still bites for days (streak 3
needs 72h of no trading to fully decay), it aligns with the daily
drawdown rollover, and it is slow enough that waiting is never a
strategy to regain full size quickly. Decay only counts while flat;
opening/closing a trade restarts the clock. Materialized decay is
logged (`Losing streak decayed after no-trade period`) and persisted in
`portfolio_risk_state` with audit fields (`streak_decay_total_steps`,
`last_streak_before_decay`, anchors); trade history is never erased.
Decay never raises risk above the tier cap and never relaxes the
daily-loss / max-drawdown hard halts, which are evaluated from
drawdown anchors independently.

Cap factor table (tier/hard cap 0.75%, drawdown/volatility/heat
factors 1.0; grade A scale 1.0, grade B scale 0.65; pinned by the
`cap_factor_table_per_streak_and_grade` test):

| losing streak | streak factor | cap grade A | cap grade B |
|---|---|---|---|
| 0 | 1.00 | 0.7500% | 0.487500% |
| 1 | 0.85 | 0.6375% | 0.414375% |
| 2 | 0.65 | 0.4875% | 0.316875% |
| 3 | 0.45 | 0.3375% | 0.219375% |
| >= 4 | 0.25 | 0.1875% | 0.121875% |

Decay edge semantics (pinned by `streak_decay_tests` in the portfolio
crate): no step before one full period (23:59 at the default 24h),
exactly one step at 24:00; restart neither repeats nor loses a step
(raw streak + anchor persist, effective streak recomputes); a
backwards clock never accelerates decay and never moves the anchor;
an open position stops the clock (holding time is not idle) and
opening/closing/adopting a position restarts it, with decay earned
while flat before the open materialized first; a new loss resets the
timer from its own close. Long-downtime catch-up is bounded by the
full periods elapsed and by `losing_streak_decay_floor`, and is
audited (`streak_decay_total_steps`, `last_streak_before_decay`,
`last_streak_decay_at`). State files from before decay existed have
no anchor: restore anchors at restore/deploy time, so migration
never drops the streak retroactively.

Sensitivity (bumped 5.0 USDT, SL floor 0.15% + 20 bps friction =
0.35% unit risk, bumped risk 0.0175 USDT, tier cap 0.75%, grade A,
no drawdown/volatility/heat reduction): minimum equity for the bump
to fit the cap is 5.1852 USDT at streak 3 (cap 0.3375%), 3.5897 at
streak 2 (0.4875%), 2.7451 at streak 1 (0.6375%), 2.3333 at streak 0
(0.75%). Lot-size rounding above exactly 5.0 USDT raises these
proportionally.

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

### Shadow fixture positive control (shadow_fixture_injection_enabled)

A shadow soak can end with zero `ShadowEnter` rows simply because no
organic candidate passed sizing, leaving the shadow gate itself
unproven. The fixture is the positive control for that gate. Enable
only inside a shadow soak:

```toml
shadow_mode = true
momentum_entries_enabled = true
shadow_fixture_injection_enabled = true
```

Config validation rejects the fixture flag in every other
combination (fail-closed at startup). Exactly one deterministic
fixture candidate per run (id derived from the run seed) is injected
after discovery and must pass the same scan filter, freshness,
timing, decision (including the uncertainty gate on real data),
sizing-feasibility, risk-gateway and EV gates as an organic
candidate. Symbol selection is proven before injection with a
dry-sizing calculation (fresh non-TradFi `CONTRACT_TRADING` spec,
current price, Nano risk budget, qty above min-qty, notional inside
the tier cap with at least 5% margin) and explicit decision
features, both recorded in the fixture evidence. It then stops at
the shadow gate: `ShadowEnter` / `SHADOW_MODE_ENTRY_BLOCKED` with
`source=fixture`, `positive_control=true`, zero order reservations,
zero orders, zero margin/leverage mutations. Fixture records are
excluded from organic shadow-signal statistics.

If no discovered candidate honestly passes every gate (for example
all stop at uncertainty or Nano sizing), nothing is injected:
`action='ShadowFixture'`, `reason_code='FIXTURE_SELECTION_BLOCKED'`
records the funnel histogram split by momentum class
(early/established/exhausted/unclassified), stage and reason, with
`positive_control_passed=false`, and selection retries next cycle.
Stopping at uncertainty means the positive control has NOT passed.
The injected run closes with `reason_code='FIXTURE_FUNNEL'` carrying
the full per-stage funnel, dry-sizing proof and decision features;
`positive_control_passed=true` only when the fixture reached the
shadow gate.
