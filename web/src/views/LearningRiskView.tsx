import React from 'react';
import { Brain, Clock, Cpu, Grid, Settings, ShieldAlert } from 'lucide-react';
import type { ObservatorySnapshot } from '../types/observatory';
import type { DensityMode } from '../hooks/useUiPrefs';
import { InfoTip } from '../components/InfoTip';
import { MeterBar } from '../components/MeterBar';
import { fmtPct, fmtSigned, fmtTime, fmtUsdt, humanizeCode, toNum } from '../lib/format';
import { fmtUptime, tr, type Lang } from '../lib/i18n';

interface Props {
  snapshot: ObservatorySnapshot;
  lang: Lang;
  density: DensityMode;
}

const PRIORITY_MATRIX = [
  { p: 'P0', name: 'Hard SL & Exchange Protection', normal: 'Run', elevated: 'Run', critical: 'Run (Immutable)' },
  { p: 'P1', name: 'Position Exit & Risk Guardian', normal: 'Run', elevated: 'Run', critical: 'Run' },
  { p: 'P2', name: 'Market Data & WS Ingestion', normal: 'Run', elevated: 'Run', critical: 'Run' },
  { p: 'P3', name: 'Core Quant, Regime & Prediction', normal: 'Run', elevated: 'Run', critical: 'Throttle 2×' },
  { p: 'P4', name: 'Entry Scanning & Opportunity Rank', normal: 'Run', elevated: 'Throttle 2×', critical: 'Pause' },
  { p: 'P5', name: 'Post-Trade Learning & Calibration', normal: 'Run', elevated: 'Throttle 2×', critical: 'Pause' },
  { p: 'P6', name: 'External API / Observatory Streams', normal: 'Run', elevated: 'Run', critical: 'Throttle' },
  { p: 'P7', name: 'Background Research & Backtests', normal: 'Run', elevated: 'Pause', critical: 'Pause' },
];

export const LearningRiskView: React.FC<Props> = ({ snapshot, lang, density }) => {
  const { portfolio, risk_limits, health, performance, learning } = snapshot;
  const acc = performance.accountability;
  const funnel = snapshot.latest_cycle?.funnel;
  const covAssets = funnel?.cov_assets ?? [];
  const covMatrix = funnel?.cov_matrix ?? [];
  const res = health.resources;
  const cfg = snapshot.active_config;
  const cooldowns = snapshot.active_cooldowns ?? [];
  const quarantined = snapshot.tracked_symbols.filter((s) => s.quarantined);
  const predictions = snapshot.recent_predictions ?? [];
  const usedW = snapshot.rate_limit_used_weight ?? 0;
  const maxW = snapshot.rate_limit_max_weight ?? 2400;

  return (
    <div>
      {/* Section 1: Risk Hard Limits (with Visual Meters) + Adaptive Capital Tier */}
      <div className="split-2 section-band">
        <section className="pane">
          <div className="section-header">
            <h1 className="section-title">
              <ShieldAlert size={15} strokeWidth={1.65} />
              {tr(lang, 'Risiko Portofolio & Batas Keras Mutlak', 'Portfolio Risk & Immutable Hard Limits')}
            </h1>
            <span className={`tag ${health.kill_switch_active ? 'scarlet' : 'emerald'}`}>
              {health.kill_switch_active
                ? 'KILL SWITCH ACTIVE'
                : tr(lang, 'Batas Aktif & Terkunci', 'Limits Enforced')}
            </span>
          </div>
          <div className="pane-body">
            {/* Visual Drawdown & Exposure Meter Bars */}
            <div className="grid-auto-2" style={{ gap: 12, marginBottom: 16 }}>
              <MeterBar
                label={tr(lang, 'Drawdown Harian', 'Daily Drawdown')}
                value={toNum(portfolio.daily_drawdown_pct)}
                max={Math.max(0.1, toNum(risk_limits.max_daily_drawdown_pct))}
                rightText={`${portfolio.daily_drawdown_pct}% / ${risk_limits.max_daily_drawdown_pct}%`}
              />
              <MeterBar
                label={tr(lang, 'Drawdown Mingguan', 'Weekly Drawdown')}
                value={toNum(portfolio.weekly_drawdown_pct)}
                max={Math.max(0.1, toNum(risk_limits.max_weekly_drawdown_pct))}
                rightText={`${portfolio.weekly_drawdown_pct}% / ${risk_limits.max_weekly_drawdown_pct}%`}
              />
              <MeterBar
                label={tr(lang, 'Drawdown Total (Peak)', 'Total Drawdown (Peak)')}
                value={toNum(portfolio.total_drawdown_pct)}
                max={Math.max(0.1, toNum(risk_limits.max_total_drawdown_pct))}
                rightText={`${portfolio.total_drawdown_pct}% / ${risk_limits.max_total_drawdown_pct}%`}
              />
              <MeterBar
                label={tr(lang, 'Eksposur Portofolio', 'Portfolio Exposure')}
                value={toNum(portfolio.exposure_pct_of_equity)}
                max={Math.max(1, toNum(risk_limits.max_portfolio_exposure_pct))}
                rightText={`${portfolio.exposure_pct_of_equity}% / ${risk_limits.max_portfolio_exposure_pct}%`}
              />
            </div>

            <div className="grid-auto-3 mono" style={{ fontSize: '0.78rem' }}>
              <div>
                <div className="kv-label">{tr(lang, 'Saldo / Puncak', 'Equity / Peak')}</div>
                <div>
                  {fmtUsdt(portfolio.equity_usdt)} / {fmtUsdt(portfolio.peak_equity_usdt)}
                </div>
              </div>
              <div>
                <div className="kv-label">Long / Short</div>
                <div>
                  {fmtUsdt(portfolio.long_exposure_usdt)} / {fmtUsdt(portfolio.short_exposure_usdt)}
                </div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Maks Risiko / Trade', 'Max Risk / Trade')}</div>
                <div>{risk_limits.max_risk_per_trade_pct}% (Immutable)</div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Kebijakan Leverage', 'Leverage Policy')}</div>
                <div>
                  {risk_limits.min_leverage_policy}x – {risk_limits.max_leverage_hard_cap}x
                </div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Trade Hari Ini / Streak', 'Trades Today / Streak')}</div>
                <div>
                  {portfolio.trades_today}/{risk_limits.max_trades_per_day} · Loss {portfolio.consecutive_losses}
                </div>
              </div>
              <div>
                <div className="kv-label">
                  Max Uncertainty / Min RR
                  <InfoTip tipKey="uncertainty" lang={lang} />
                </div>
                <div>
                  {(risk_limits.max_uncertainty_for_entry * 100).toFixed(0)}% / {risk_limits.min_net_rr_ratio}R
                </div>
              </div>
              <div>
                <div className="kv-label">Vol Portofolio / Bar</div>
                <div>{(portfolio.portfolio_vol_bar_pct * 100).toFixed(3)}%</div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Cadangan Margin', 'Margin Reserve Floor')}</div>
                <div>{risk_limits.mandatory_margin_reserve_pct}%</div>
              </div>
            </div>
          </div>
        </section>

        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              {tr(lang, 'Profil Tier Modal Otomatis', 'Adaptive Capital Tier Profile')}
              <InfoTip tipKey="tier" lang={lang} />
            </h2>
            <span className="tag cobalt mono">
              {health.capital_profile.tier.toUpperCase()} TIER
            </span>
          </div>
          <div className="pane-body">
            <div style={{ fontSize: '0.82rem', color: 'var(--ink-secondary)', marginBottom: 12 }}>
              {health.capital_profile.summary}
            </div>
            <div className="grid-auto-3 mono" style={{ fontSize: '0.78rem', marginBottom: 14 }}>
              <div>
                <div className="kv-label">{tr(lang, 'Risiko Efektif/Trade', 'Effective Risk/Trade')}</div>
                <div>{health.capital_profile.effective_max_risk_per_trade_pct}%</div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Maks Leverage Tier', 'Effective Max Lev')}</div>
                <div>{health.capital_profile.effective_max_leverage}x</div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Maks Posisi Aktif', 'Max Open Positions')}</div>
                <div>{health.capital_profile.effective_max_open_positions}</div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Maks Notional', 'Max Affordable Notional')}</div>
                <div>{fmtUsdt(health.capital_profile.max_affordable_notional_usdt)}</div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Mode Partial TP', 'Partial Exit Mode')}</div>
                <div>{humanizeCode(health.capital_profile.default_partial_exit_mode)}</div>
              </div>
              <div>
                <div className="kv-label">{tr(lang, 'Ketergantungan AI', 'AI Dependency / Cost')}</div>
                <div className="ink-emerald" title={health.ai_dependency}>
                  Zero AI (${health.ai_token_cost})
                </div>
              </div>
            </div>

            {/* Active Cooldowns & Quarantined Pairs */}
            <div style={{ borderTop: '1px solid var(--seam-subtle)', paddingTop: 12 }}>
              <div className="kv-label" style={{ display: 'flex', alignItems: 'center', gap: 6, marginBottom: 8 }}>
                <Clock size={12} />
                {tr(lang, 'Cooldown Anti-Whipsaw & Karantina Pair', 'Active Cooldowns & Quarantined Pairs')}
              </div>
              {cooldowns.length === 0 && quarantined.length === 0 ? (
                <div className="ink-muted" style={{ fontSize: '0.77rem' }}>
                  {tr(lang, 'Tidak ada pair dalam masa cooldown atau karantina.', 'No symbols currently in cooldown or quarantine.')}
                </div>
              ) : (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                  {cooldowns.map((c) => (
                    <span key={c.symbol} className="tag amber mono" title={c.reason}>
                      {c.symbol} · {Math.ceil(c.remaining_secs / 60)}m ({c.reason})
                    </span>
                  ))}
                  {quarantined.map((q) => (
                    <span key={q.symbol} className="tag scarlet mono" title={q.quarantine_reason ?? ''}>
                      {q.symbol} · {tr(lang, 'Karantina', 'Quarantined')}
                    </span>
                  ))}
                </div>
              )}
            </div>
          </div>
        </section>
      </div>

      {/* Section 2: Active Config Read-Only Inspector + VPS & Binance Rate-Limit Guardian */}
      <div className="split-2 section-band">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <Settings size={15} strokeWidth={1.65} />
              {tr(lang, 'Konfigurasi Aktif Engine (Read-Only)', 'Active Engine Config (Read-Only)')}
            </h2>
            <span className="tag cobalt mono">
              {cfg ? `${cfg.execution_mode.toUpperCase()} · ${cfg.testnet ? 'TESTNET' : 'MAINNET'}` : 'LIVE'}
            </span>
          </div>
          <div className="pane-body">
            {cfg ? (
              <div className="grid-auto-3 mono" style={{ fontSize: '0.77rem' }}>
                <div>
                  <div className="kv-label">{tr(lang, 'Interval Scan', 'Scan Interval')}</div>
                  <div>{cfg.scan_interval_ms} ms</div>
                </div>
                <div>
                  <div className="kv-label">{tr(lang, 'Interval Guardian', 'Guardian Loop')}</div>
                  <div>{cfg.position_guardian_interval_ms} ms</div>
                </div>
                <div>
                  <div className="kv-label">{tr(lang, 'Rekonsiliasi', 'Reconcile')}</div>
                  <div>{cfg.reconciliation_interval_secs}s</div>
                </div>
                <div>
                  <div className="kv-label">Max Uncertainty</div>
                  <div>{(cfg.max_uncertainty_for_entry * 100).toFixed(0)}%</div>
                </div>
                <div>
                  <div className="kv-label">Min Net R:R</div>
                  <div>{cfg.min_net_rr_ratio}R</div>
                </div>
                <div>
                  <div className="kv-label">Min Vol 24h</div>
                  <div>{fmtUsdt(cfg.min_24h_quote_volume_usdt)}</div>
                </div>
                <div>
                  <div className="kv-label">Max Spread</div>
                  <div>{cfg.max_spread_bps} bps</div>
                </div>
                <div>
                  <div className="kv-label">Telegram / Webhook</div>
                  <div>
                    <span className={cfg.telegram_configured ? 'ink-emerald' : 'ink-muted'}>
                      TG:{cfg.telegram_configured ? 'ON' : 'OFF'}
                    </span>{' '}
                    /{' '}
                    <span className={cfg.webhook_configured ? 'ink-emerald' : 'ink-muted'}>
                      WH:{cfg.webhook_configured ? 'ON' : 'OFF'}
                    </span>
                  </div>
                </div>
                <div>
                  <div className="kv-label">{tr(lang, 'Uptime / Drift Jam', 'Uptime / Clock Drift')}</div>
                  <div>
                    {fmtUptime(snapshot.engine_uptime_secs, lang)} · {snapshot.clock_drift_ms ?? 0}ms
                  </div>
                </div>
                <div>
                  <div className="kv-label">{tr(lang, 'Mode Pemilihan Pair', 'Pair Discovery Mode')}</div>
                  <div>
                    {cfg.universe.length === 0 ? (
                      <span className="ink-emerald">
                        {tr(lang, '100% Pasar Dinamis (Auto)', '100% Pure Market-Driven')}
                      </span>
                    ) : (
                      <span>
                        {tr(lang, `Auto + ${cfg.universe.length} Seed`, `Auto + ${cfg.universe.length} Seed`)}
                      </span>
                    )}
                  </div>
                </div>
              </div>
            ) : (
              <div className="ink-muted" style={{ fontSize: '0.8rem' }}>
                {tr(lang, 'Menunggu metadata konfigurasi aktif…', 'Awaiting active configuration metadata…')}
              </div>
            )}
          </div>
        </section>

        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <Cpu size={15} strokeWidth={1.65} />
              {tr(lang, 'Kesehatan VPS & Kuota API Binance', 'VPS Health & Binance Rate-Limit')}
              <InfoTip tipKey="rate_limit" lang={lang} />
            </h2>
            <span
              className={`tag mono ${
                res.pressure === 'normal'
                  ? 'emerald'
                  : res.pressure === 'elevated'
                    ? 'amber'
                    : 'scarlet'
              }`}
            >
              {res.pressure.toUpperCase()}
            </span>
          </div>
          <div className="pane-body">
            <div className="grid-auto-2" style={{ gap: 12 }}>
              <MeterBar
                label="VPS CPU"
                value={res.cpu_usage_pct}
                max={100}
                rightText={`${res.cpu_usage_pct.toFixed(1)}%`}
              />
              <MeterBar
                label={`VPS RAM (${res.process_ram_mb} MB engine)`}
                value={res.ram_usage_pct}
                max={100}
                rightText={`${res.used_ram_mb}/${res.total_ram_mb} MB`}
              />
              <MeterBar
                label={tr(lang, 'Kuota API Binance (1m)', 'Binance API Weight (1m)')}
                value={usedW}
                max={maxW}
                rightText={`${usedW}/${maxW}`}
              />
              <MeterBar
                label={tr(lang, 'Disk Bebas', 'Free Disk Space')}
                value={Math.max(0, 60 - res.disk_free_gb)}
                max={60}
                rightText={`${res.disk_free_gb.toFixed(1)} GB free`}
              />
            </div>
            <div className="mono ink-muted" style={{ marginTop: 10, fontSize: '0.73rem' }}>
              Latency Event: {health.metrics.last_event_latency_us} µs · Active WS Streams:{' '}
              {snapshot.active_ws_streams?.length ?? 0}
            </div>
          </div>
        </section>
      </div>

      {/* Section 3: Prediction Accountability + Adaptive Learning */}
      <div className="split-2 section-band">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <Brain size={15} strokeWidth={1.65} />
              {tr(lang, 'Akuntabilitas Prediksi & Kalibrasi Brier', 'Prediction Accountability & Brier')}
              <InfoTip tipKey="brier" lang={lang} />
            </h2>
            <span className={`tag ${acc.overconfidence_detected ? 'amber' : 'emerald'} mono`}>
              Brier {acc.brier_score.toFixed(3)} · ×{acc.calibration_multiplier.toFixed(2)}
            </span>
          </div>
          <div className="pane-body">
            <div
              className="mono"
              style={{ display: 'flex', gap: 16, flexWrap: 'wrap', fontSize: '0.77rem', marginBottom: 12 }}
            >
              <span>Logged: {acc.total_logged}</span>
              <span>Resolved: {acc.total_resolved}</span>
              <span>Dir Acc: {fmtPct(acc.directional_accuracy * 100, 1)}</span>
              <span className={acc.overconfidence_detected ? 'ink-amber' : 'ink-emerald'}>
                {acc.overconfidence_detected
                  ? tr(lang, 'Redaman Overconfidence Aktif', 'Overconfidence Damping Active')
                  : tr(lang, 'Terkalibrasi', 'Calibrated')}
              </span>
            </div>

            {acc.calibration_bins.length > 0 && (
              <div className="table-wrap" style={{ marginBottom: 14 }}>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Bin</th>
                      <th className="text-right">N</th>
                      <th className="text-right">Pred</th>
                      <th className="text-right">Emp</th>
                      <th className="text-right">Gap</th>
                    </tr>
                  </thead>
                  <tbody>
                    {acc.calibration_bins.map((b, i) => (
                      <tr key={i}>
                        <td className="mono">
                          {(b.bucket_low * 100).toFixed(0)}–{(b.bucket_high * 100).toFixed(0)}%
                        </td>
                        <td className="mono text-right">{b.count}</td>
                        <td className="mono text-right">{(b.mean_predicted * 100).toFixed(1)}%</td>
                        <td className="mono text-right">{(b.empirical_rate * 100).toFixed(1)}%</td>
                        <td
                          className={`mono text-right ${
                            Math.abs(b.calibration_gap) > 0.12 ? 'ink-amber' : 'ink-emerald'
                          }`}
                        >
                          {fmtSigned(b.calibration_gap * 100, 1, '%')}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}

            {acc.context_calibrations && acc.context_calibrations.length > 0 && (
              <div style={{ marginBottom: 14 }}>
                <div className="kv-label" style={{ marginBottom: 6 }}>
                  {tr(lang, 'Kalibrasi Mandiri per Rezim × Arah (v3)', 'Regime × Side Independent Calibration (v3)')}
                </div>
                <div className="table-wrap">
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Rezim × Arah</th>
                        <th className="text-right">N</th>
                        <th className="text-right">Acc</th>
                        <th className="text-right">Brier</th>
                        <th className="text-right">Mult</th>
                      </tr>
                    </thead>
                    <tbody>
                      {acc.context_calibrations.slice(0, 8).map((c, idx) => (
                        <tr key={idx}>
                          <td className="mono" style={{ fontSize: '0.74rem' }}>
                            {humanizeCode(c.regime)} · {c.side}
                          </td>
                          <td className="mono text-right">{c.sample_count}</td>
                          <td className="mono text-right">{(c.directional_accuracy * 100).toFixed(1)}%</td>
                          <td className="mono text-right">{c.brier_score.toFixed(3)}</td>
                          <td className="mono text-right ink-cobalt">×{c.calibration_multiplier.toFixed(2)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            )}

            {/* Live Prediction Feed */}
            <div className="kv-label" style={{ marginBottom: 6 }}>
              {tr(lang, 'Riwayat Prediksi Terbaru (SQLite)', 'Recent Prediction Ledger (SQLite)')}
            </div>
            {predictions.length === 0 ? (
              <div className="ink-muted" style={{ fontSize: '0.78rem' }}>
                {tr(
                  lang,
                  'Prediksi terbaru & hasil resolusinya akan muncul di sini otomatis.',
                  'Recent predictions and their realized outcomes appear here automatically.',
                )}
              </div>
            ) : (
              <div className="table-wrap" style={{ maxHeight: 240, overflowY: 'auto' }}>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{tr(lang, 'Waktu', 'Time')}</th>
                      <th>Pair</th>
                      <th>{tr(lang, 'Arah', 'Dir')}</th>
                      <th className="text-right">Conf</th>
                      <th className="text-right">Uncert</th>
                      <th>{tr(lang, 'Hasil', 'Outcome')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {predictions.slice(0, 20).map((p) => (
                      <tr key={p.prediction_id}>
                        <td className="mono ink-muted">{fmtTime(p.created_at)}</td>
                        <td className="mono" style={{ fontWeight: 600 }}>{p.symbol}</td>
                        <td className="mono">{p.predicted_direction}</td>
                        <td className="mono text-right">{p.confidence.toFixed(0)}%</td>
                        <td className="mono text-right">{(p.uncertainty * 100).toFixed(0)}%</td>
                        <td>
                          {p.actual_outcome ? (
                            <span
                              className={`tag mono ${
                                p.actual_outcome === 'HIT' ? 'emerald' : 'scarlet'
                              }`}
                            >
                              {p.actual_outcome}
                              {p.brier_score !== null ? ` (${p.brier_score.toFixed(2)})` : ''}
                            </span>
                          ) : (
                            <span className="tag mono">PENDING</span>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        </section>

        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              {tr(lang, 'Pembelajaran Adaptif Statistik', 'Statistical Adaptive Learning')}
            </h2>
            <span className="mono ink-muted" style={{ fontSize: '0.75rem' }}>
              {learning.total_trades_learned} {tr(lang, 'dipelajari', 'learned')} ·{' '}
              {learning.suspended_strategies.length} {tr(lang, 'dijeda', 'suspended')}
            </span>
          </div>
          <div className="table-wrap pane-scroll" style={{ maxHeight: 340 }}>
            {learning.strategy_stats.length === 0 ? (
              <div className="empty-state">
                <strong>{tr(lang, 'Belum ada statistik strategi × rezim', 'No strategy×regime statistics learned yet')}</strong>
                {tr(
                  lang,
                  'Saat trade selesai, batas kepercayaan Wilson & rolling expectancy otomatis mengatur bobot strategi atau menangguhkan yang melemah.',
                  'As trades close, Wilson confidence bounds and rolling expectancy automatically adjust strategy weights or suspend decaying pairs.',
                )}
              </div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Strategy × Regime</th>
                    <th className="text-right">Trades</th>
                    <th className="text-right">Win %</th>
                    <th className="text-right">Exp R</th>
                    <th className="text-right">Weight</th>
                    <th>Status</th>
                  </tr>
                </thead>
                <tbody>
                  {learning.strategy_stats.map((s) => (
                    <tr key={`${s.strategy_id}-${s.regime}`}>
                      <td className="mono" style={{ fontSize: '0.75rem' }}>
                        {s.strategy_id} · {humanizeCode(s.regime)}
                      </td>
                      <td className="mono text-right">{s.total_trades}</td>
                      <td className="mono text-right">{(s.win_rate * 100).toFixed(0)}%</td>
                      <td className={`mono text-right ${s.net_expectancy_r >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                        {fmtSigned(s.net_expectancy_r, 2, 'R')}
                      </td>
                      <td className="mono text-right">{s.performance_weight.toFixed(2)}×</td>
                      <td>
                        <span className={`tag ${s.suspended_due_to_decay ? 'scarlet' : 'emerald'}`}>
                          {s.suspended_due_to_decay ? 'Suspended' : 'Active'}
                        </span>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
          {learning.key_lessons.length > 0 && (
            <div className="pane-body" style={{ borderTop: '1px solid var(--seam-subtle)' }}>
              <div className="kv-label" style={{ marginBottom: 4 }}>
                {tr(lang, 'Pelajaran Statistik Otomatis', 'Extracted Statistical Lessons')}
              </div>
              <ul style={{ margin: 0, paddingLeft: 18, fontSize: '0.77rem', color: 'var(--ink-secondary)' }}>
                {learning.key_lessons.map((l, i) => (
                  <li key={i}>{l}</li>
                ))}
              </ul>
            </div>
          )}

          {/* Closed-Loop Counterfactual Auto-Tuner + UTC Session Edge Matrix (Deep Quant v3) */}
          {learning.self_tuning && (
            <div className="pane-body" style={{ borderTop: '1px solid var(--seam-subtle)' }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 8, flexWrap: 'wrap', gap: 6 }}>
                <span className="kv-label">
                  {tr(lang, 'Closed-Loop Counterfactual Auto-Tuner', 'Closed-Loop Counterfactual Auto-Tuner')}
                </span>
                <span className="tag cobalt mono">
                  Trail {fmtSigned(learning.self_tuning.trailing_atr_delta, 2, '× ATR')} · Promo{' '}
                  {fmtSigned(learning.self_tuning.runner_promo_cont_delta, 1, ' cont')}
                </span>
              </div>
              <div style={{ fontSize: '0.78rem', color: 'var(--ink-secondary)', marginBottom: 10 }}>
                {learning.self_tuning.last_adjustment_note}
              </div>
              <div className="grid-auto-3 mono" style={{ fontSize: '0.74rem', marginBottom: 12 }}>
                <div>
                  <div className="kv-label">Replays / Avg Regret</div>
                  <div>
                    {learning.self_tuning.counterfactuals_analyzed} · {learning.self_tuning.avg_regret_r.toFixed(2)}R
                  </div>
                </div>
                <div>
                  <div className="kv-label">{tr(lang, 'Rasio Exit Kepagian', 'Early-Exit Rate')}</div>
                  <div className={learning.self_tuning.early_exit_rate > 0.35 ? 'ink-amber' : 'ink-secondary'}>
                    {(learning.self_tuning.early_exit_rate * 100).toFixed(0)}%
                  </div>
                </div>
                <div>
                  <div className="kv-label">{tr(lang, 'Rasio Profit Giveback', 'Profit Giveback Rate')}</div>
                  <div className={learning.self_tuning.giveback_rate > 0.35 ? 'ink-scarlet' : 'ink-emerald'}>
                    {(learning.self_tuning.giveback_rate * 100).toFixed(0)}%
                  </div>
                </div>
              </div>

              {learning.session_stats && learning.session_stats.length > 0 && (
                <div className="table-wrap">
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>{tr(lang, 'Sesi UTC (Kill-Zones)', 'UTC Session Edge')}</th>
                        <th className="text-right">Trades</th>
                        <th className="text-right">Win %</th>
                        <th className="text-right">Exp R</th>
                        <th className="text-right">Weight</th>
                      </tr>
                    </thead>
                    <tbody>
                      {learning.session_stats.map((s) => (
                        <tr key={s.session}>
                          <td className="mono" style={{ fontSize: '0.74rem' }}>
                            {s.label}
                            {snapshot.active_session === s.session && (
                              <span className="tag emerald" style={{ marginLeft: 6 }}>NOW</span>
                            )}
                          </td>
                          <td className="mono text-right">{s.total_trades}</td>
                          <td className="mono text-right">{(s.win_rate * 100).toFixed(0)}%</td>
                          <td className={`mono text-right ${s.net_expectancy_r >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                            {fmtSigned(s.net_expectancy_r, 2, 'R')}
                          </td>
                          <td className="mono text-right ink-cobalt">{s.empirical_weight.toFixed(2)}×</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>
          )}
        </section>
      </div>

      {/* Section 4: Pro Quant Diagnostics (Ledoit-Wolf Matrix + P0–P7 Priority Matrix) */}
      <details className="pro-details" open={density === 'pro'}>
        <summary className="pro-details-summary">
          <Grid size={14} />
          {tr(
            lang,
            'Diagnostik Lanjutan: Matriks Kovarians Ledoit-Wolf & Matriks Prioritas VPS P0–P7',
            'Pro Diagnostics: Ledoit-Wolf Shrinkage Covariance & VPS P0–P7 Matrix',
          )}
        </summary>
        <div className="split-2">
          <section className="pane">
            <div className="section-header">
              <h2 className="section-title">
                <Grid size={15} strokeWidth={1.65} />
                Ledoit-Wolf Covariance &amp; Stress Correlation
              </h2>
              <span className="mono ink-muted" style={{ fontSize: '0.74rem' }}>
                {funnel?.cov_shrinkage_intensity !== null && funnel?.cov_shrinkage_intensity !== undefined
                  ? `Shrinkage δ = ${funnel.cov_shrinkage_intensity.toFixed(3)}`
                  : tr(lang, 'Menunggu jendela multi-aset', 'Awaiting multi-asset window')}
              </span>
            </div>
            <div className="pane-body">
              {covAssets.length >= 2 && covMatrix.length === covAssets.length ? (
                <div className="table-wrap">
                  <div
                    className="corr-grid"
                    style={{
                      gridTemplateColumns: `74px repeat(${covAssets.length}, minmax(44px, 1fr))`,
                      minWidth: 74 + covAssets.length * 46,
                    }}
                  >
                    <div />
                    {covAssets.map((a) => (
                      <div key={a} className="ink-muted" style={{ textAlign: 'center', fontSize: '0.68rem' }}>
                        {a.replace('USDT', '')}
                      </div>
                    ))}
                    {covAssets.map((rowSym, i) => (
                      <React.Fragment key={rowSym}>
                        <div className="ink-muted" style={{ display: 'flex', alignItems: 'center', fontSize: '0.68rem' }}>
                          {rowSym.replace('USDT', '')}
                        </div>
                        {covAssets.map((_, j) => {
                          const val = covMatrix[i]?.[j] ?? 0;
                          const diagI = Math.sqrt(Math.max(covMatrix[i]?.[i] ?? 1e-12, 1e-12));
                          const diagJ = Math.sqrt(Math.max(covMatrix[j]?.[j] ?? 1e-12, 1e-12));
                          const corr = Math.max(-1, Math.min(1, val / (diagI * diagJ)));
                          const bg =
                            i === j
                              ? 'rgba(91, 164, 245, 0.28)'
                              : corr >= 0.7
                                ? 'rgba(240, 100, 94, 0.34)'
                                : corr >= 0.35
                                  ? 'rgba(234, 179, 75, 0.24)'
                                  : corr <= -0.35
                                    ? 'rgba(46, 196, 134, 0.26)'
                                    : 'rgba(214, 224, 238, 0.05)';
                          return (
                            <div key={j} className="corr-cell" style={{ background: bg }}>
                              {corr.toFixed(2)}
                            </div>
                          );
                        })}
                      </React.Fragment>
                    ))}
                  </div>
                </div>
              ) : (
                <div className="ink-muted" style={{ fontSize: '0.82rem' }}>
                  {tr(
                    lang,
                    'Matriks kovarians akan tampil setelah ≥ 2 pair memiliki riwayat candle 5m tumpang-tindih.',
                    'Shrinkage covariance matrix renders once ≥ 2 deep-pool symbols accumulate overlapping 5m return windows.',
                  )}
                </div>
              )}

              {funnel && funnel.pairwise_top_correlations.length > 0 && (
                <div style={{ marginTop: 14 }}>
                  <div className="kv-label" style={{ marginBottom: 6 }}>
                    {tr(lang, 'Korelasi Stress Tertinggi (Tail-Dependence)', 'Highest Pairwise Stress Correlations')}
                  </div>
                  <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                    {funnel.pairwise_top_correlations.slice(0, 8).map((p, i) => (
                      <span
                        key={i}
                        className={`tag mono ${p.stress_corr >= risk_limits.correlation_threshold ? 'scarlet' : 'cobalt'}`}
                      >
                        {p.symbol_a.replace('USDT', '')}/{p.symbol_b.replace('USDT', '')}{' '}
                        {p.stress_corr.toFixed(2)}
                      </span>
                    ))}
                  </div>
                </div>
              )}
            </div>
          </section>

          <section className="pane">
            <div className="section-header">
              <h2 className="section-title">VPS Resource Priority Matrix (P0–P7)</h2>
            </div>
            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Priority</th>
                    <th>Subsystem</th>
                    <th>Normal</th>
                    <th>Elevated</th>
                    <th>Critical</th>
                  </tr>
                </thead>
                <tbody>
                  {PRIORITY_MATRIX.map((row) => (
                    <tr key={row.p}>
                      <td className="mono" style={{ fontWeight: 600 }}>
                        {row.p}
                      </td>
                      <td>{row.name}</td>
                      <td className="ink-emerald">{row.normal}</td>
                      <td className={row.elevated === 'Pause' ? 'ink-amber' : ''}>{row.elevated}</td>
                      <td
                        className={
                          row.p === 'P0'
                            ? 'ink-emerald'
                            : row.critical === 'Pause'
                              ? 'ink-scarlet'
                              : 'ink-amber'
                        }
                      >
                        {row.critical}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>
        </div>
      </details>
    </div>
  );
};
