# Backtest run 3 — pre-registered gross-edge search: negative, stop

Full detail, scripts and outputs live in the overhaul validation
workspace (`validation/BACKTEST.md` Run 3 section,
`PREREGISTRATION_run3.md`, `backtest_research_run3.py`,
`results_run3.json`, `tables_run3.md`). This file records the verdict
in-repo so the branch carries it. Engine NOT started, no orders.

Setup: 52 USDT perps, 5m, 2026-07-01..12-21, fees 5 bps/side,
slippage 2 bps, actual funding Jul-Nov, TP 2R. Variants and pass rule
(gross expectancy > 0 full period AND >= 3/4 walk-forward folds
gross > 0 with >= 30 trades) were pre-registered before running.

Results (gross = pre-fee/funding expectancy R/trade):

| variant | trades | gross R | net R | PF | folds gross>0 |
|---|---:|---:|---:|---:|---:|
| memory_off (run-2 control) | 1966 | -0.108 | -0.416 | 0.590 | 1/4 |
| base_memory (impulse-peak class memory) | 4293 | -0.148 | -0.453 | 0.494 | 0/4 |
| funding_extreme | 4280 | -0.148 | -0.454 | 0.493 | 0/4 |
| btc_align | 2822 | -0.174 | -0.475 | 0.492 | 0/4 |
| rs_decile | 2213 | -0.183 | -0.436 | 0.541 | 0/4 |
| er70 | 3276 | -0.176 | -0.474 | 0.497 | 0/4 |
| liquidity_half | 2559 | -0.184 | -0.485 | 0.481 | 0/4 |
| all_filters | 571 | -0.239 | -0.477 | 0.527 | 0/4 |
| cls_1m | 578 | -0.146 | -0.417 | 0.609 | 0/4 |
| cls_1m_memory | 1692 | -0.205 | -0.477 | 0.538 | 0/4 |

Class memory revives pullback (40 trades, gross -0.353R) and micro
(12 trades, gross -0.178R) but mainly multiplies stale-class breakout
trades and worsens gross expectancy; do not promote it as implemented.
1m classifier data was feasible (52/52 symbols, full sampled coverage)
and still gross-negative in every fold; pullback/micro remain ~dead.

Verdict: no honest gross edge in any pre-registered variant. Stop
threshold/filter hunting on this window (overfitting by construction).
Momentum entries stay GradeB/paper-shadow at most; no live proposal.
A future edge claim needs a new information source pre-registered and
tested on fresh out-of-sample data, or paper-shadow evidence.
Workspace tests at this commit: 243 passed, 0 failed.
