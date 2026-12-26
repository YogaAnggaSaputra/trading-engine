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

## Smallest-order ceiling for tiny accounts (`min_order_risk_pct`)

Binance's smallest order ($5) can be the whole account, so it cannot be made
smaller when the risk budget shrinks. With `min_order_risk_pct` above 0, that
one order may lose up to this share of equity, whatever the streak, grade or
volatility factors say; a wider stop is skipped. Drawdown limits still halt
it, and any larger order stays under `max_risk_per_trade_pct`. Default 0 (off).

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
losing_streak_decay_secs = 21600  # 1 effective step per 6h, no trade, flat
losing_streak_decay_floor = 0
```

Rationale for the original 24h/step (now 6h: losing runs of 5+ are routine
for a trend system, so the pause must be hours; drawdown limits are the hard
stop): a loss cluster still bites for days (streak 3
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
crate): no step before one full period (23:59 with a 24h setting),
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

`legacy_entries_enabled=false` stops all entries from the 8 built-in 5m
strategies and leaves only the 1h trend lane (default `false` since
2026-12-25: they lose after costs).

`momentum_entries_enabled=true` is only valid with `shadow_mode=true`,
with `mode="live"` on a Binance demo host (virtual money, exact host
match in `is_demo_exchange`), or with `mode="shadow"` (virtual
positions on real data, no keys, no orders; see `config/shadow-50usd.toml` and
`scripts/soak_report.py`). Real money needs a second key,
`momentum_real_money_enabled=true`, together with `mode="live"`; the owner
approved this on 2026-12-25 for a $5 account that may be lost entirely, and
only `config/live-5usd.toml` sets it (install: `docs/VPS-LIVE-5USD.md`).
Config validation rejects every other combination. Under shadow, momentum setups flow through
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

## Error order, jeda entry, dan kill switch

| Kejadian | Reaksi | Perlu operator? |
|---|---|---|
| Order ditolak (qty, margin, konflik) | Simbol dijeda 5m, 15m, 45m, 135m, lalu 4 jam; rekonsiliasi langsung | Tidak |
| 3 error API/jaringan beruntun | Entry dijeda 5 menit (maks. 30), posisi tetap memegang SL di exchange | Tidak |
| Hard SL gagal dipasang, posisi sudah ditutup | Entry dijeda 15 menit, simbol diblokir 24 jam | Tidak |
| Hard SL gagal lagi dalam 24 jam | Kill switch: semua posisi ditutup | **Ya** |
| Penggantian trailing SL gagal | SL lama tetap aktif, dicoba lagi setelah 5 detik s/d 5 menit | Tidak |

Hitungan kegagalan ini disimpan di memori: restart engine mengulang hitungan
dari nol, tetapi jeda per simbol tetap tersimpan.

## Latihan order di Binance Demo Trading (uang virtual)
Menguji order dan proteksi lewat `ExecutionEngine` yang sama dengan daemon: stop terpasang dan
dibaca ulang dari exchange, geser stop, stop tidak bisa dilonggarkan, stop kena, tutup darurat,
stop ditolak, order ganda. Bukan uji untung-rugi.

1. Buat API key di demo.binance.com (izin Futures), simpan di `%USERPROFILE%\binance-demo.txt`:
   baris 1 API key, baris 2 secret key. Jangan pernah memakai key akun asli.
2. `cargo run -p integration-suite --example demo_drill` (alamat demo dikunci di kode).
   Tambahkan `-- --paper` untuk gladi bersih tanpa jaringan.
3. Bot mati saat memegang posisi: `cargo build -p daemon`, lalu
   `cargo run -p integration-suite --example demo_restart -- target/debug/trading-engine-daemon.exe <folder kosong>`
   (sekitar 6 menit). Kalau terputus di tengah, tambahkan `bersihkan` di akhir untuk menutup posisi demo.

## Pemilih momentum (`crates/momentum/src/ranker.rs`, `crates/runtime/src/trend_ranker.rs`)
Aktif sendiri kalau `momentum_entries_enabled = true` di mode shadow atau live (demo). Tiap jam, 3 detik sesudah bar tutup, bot mengambil
bar terbaru semua koin USDT, memberi nilai tiap penembusan 96 jam, dan hanya boleh masuk yang nilainya masuk 10% teratas dibanding 30 hari
terakhir, yang tertinggi dulu. Aturannya diuji di `docs/BACKTEST-RUN16-RANKER.md`.

- Baru menyala: memuat 1.488 bar per koin, sekitar 4 menit karena batas permintaan Binance. Selama itu tidak ada entry.
- Bursa demo: harga dibaca dari Binance asli lewat koneksi kedua tanpa key, karena volume demo tidak nyata.
- Riwayat funding disimpan di sebelah database (`*.funding.json`), supaya menyala ulang berkali-kali tidak menghabiskan jatah Binance
  (500 permintaan per 5 menit per alamat internet).
- **Jangan pakai VPN atau WARP untuk uang asli.** Alamat internetnya dipakai bersama orang lain, dan Binance menghitung jatah per alamat.
  Pada 2026-12-25 alamat WARP laptop ini diblokir sekitar 10 menit (HTTP 418) padahal bot hampir tidak mengirim apa-apa; penyebab pastinya tidak bisa dibuktikan. Selama diblokir, bot tidak bisa menggeser
  stop atau menutup posisi; hanya stop yang sudah terpasang di bursa yang menjaga. Pakai server dengan alamat sendiri.
- Data BTC harian atau bar tidak lengkap: jam itu tidak dinilai dan tidak ada entry. Koin yang funding-nya gagal dimuat dilewati.
- Log yang dicari: `Momentum ranked (* = selected)` sekali per jam, lengkap dengan nilai dan batasnya.
- Melatih ulang (tiap awal tahun): ekspor calon dengan `trend_stop <klines> cands <funding>`, lalu `ranker_export.py`, lalu bandingkan
  dengan `trend_stop replay`. Tes `scores_equal_the_training_code` gagal kalau model dan `ranker_golden.csv` tidak sepasang.

### Menjalankan di Binance demo
`cargo build -p daemon`, lalu `python scripts/run_demo.py <file trading-engine-daemon.exe> <file log>`. Memakai `config/demo-momentum.toml`
dan key di `%USERPROFILE%\binance-demo.txt`.

### Latihan masuk dan keluar di demo
`cargo run -p integration-suite --example demo_momentum -- <folder kosong> [menit]`. Jalur bot yang sama, tetapi batas nilai pemilih
diturunkan supaya hampir semua penembusan diambil; sesudah posisi dan stop diperiksa di bursa, bot harus menutupnya sendiri.
Matikan bot lain di akun demo itu dulu.
