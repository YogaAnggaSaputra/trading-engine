import React from 'react';
import { Brain, Cpu, Grid, ShieldAlert } from 'lucide-react';
import type { ObservatorySnapshot } from '../types/observatory';
import { fmtPct, fmtSigned, fmtUsdt, humanizeCode } from '../lib/format';

interface Props {
  snapshot: ObservatorySnapshot;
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

export const LearningRiskView: React.FC<Props> = ({ snapshot }) => {
  const { portfolio, risk_limits, health, performance, learning } = snapshot;
  const acc = performance.accountability;
  const funnel = snapshot.latest_cycle?.funnel;
  const covAssets = funnel?.cov_assets ?? [];
  const covMatrix = funnel?.cov_matrix ?? [];
  const res = health.resources;

  return (
    <div>
      {/* Section 1: Risk Hard Limits + Adaptive Capital Tier */}
      <div className="split-2 section-band">
        <section className="pane">
          <div className="section-header">
            <h1 className="section-title">
              <ShieldAlert size={15} strokeWidth={1.65} />
              Portfolio Risk &amp; Immutable Hard Limits
            </h1>
            <span className={`tag ${health.kill_switch_active ? 'scarlet' : 'emerald'}`}>
              {health.kill_switch_active ? 'KILL SWITCH ACTIVE' : 'Limits Enforced'}
            </span>
          </div>
          <div className="pane-body">
            <div
              className="mono"
              style={{
                display: 'grid',
                gridTemplateColumns: 'repeat(auto-fit, minmax(165px, 1fr))',
                gap: 12,
                fontSize: '0.78rem',
              }}
            >
              <div>
                <div className="kv-label">Equity / Peak</div>
                <div>
                  {fmtUsdt(portfolio.equity_usdt)} / {fmtUsdt(portfolio.peak_equity_usdt)}
                </div>
              </div>
              <div>
                <div className="kv-label">Daily DD / Cap</div>
                <div>
                  {portfolio.daily_drawdown_pct}% /{' '}
                  <span className="ink-scarlet">{risk_limits.max_daily_drawdown_pct}%</span>
                </div>
              </div>
              <div>
                <div className="kv-label">Weekly DD / Cap</div>
                <div>
                  {portfolio.weekly_drawdown_pct}% /{' '}
                  <span className="ink-scarlet">{risk_limits.max_weekly_drawdown_pct}%</span>
                </div>
              </div>
              <div>
                <div className="kv-label">Total DD / Cap</div>
                <div>
                  {portfolio.total_drawdown_pct}% /{' '}
                  <span className="ink-scarlet">{risk_limits.max_total_drawdown_pct}%</span>
                </div>
              </div>
              <div>
                <div className="kv-label">Exposure / Cap</div>
                <div>
                  {portfolio.exposure_pct_of_equity}% / {risk_limits.max_portfolio_exposure_pct}%
                </div>
              </div>
              <div>
                <div className="kv-label">Long / Short Exposure</div>
                <div>
                  {fmtUsdt(portfolio.long_exposure_usdt)} / {fmtUsdt(portfolio.short_exposure_usdt)}
                </div>
              </div>
              <div>
                <div className="kv-label">Max Risk / Trade</div>
                <div>{risk_limits.max_risk_per_trade_pct}% (Immutable)</div>
              </div>
              <div>
                <div className="kv-label">Leverage Policy</div>
                <div>
                  {risk_limits.min_leverage_policy}x – {risk_limits.max_leverage_hard_cap}x
                </div>
              </div>
              <div>
                <div className="kv-label">Trades Today / Streak</div>
                <div>
                  {portfolio.trades_today}/{risk_limits.max_trades_per_day} · Loss streak{' '}
                  {portfolio.consecutive_losses}
                </div>
              </div>
              <div>
                <div className="kv-label">Max Uncertainty / Min RR</div>
                <div>
                  {(risk_limits.max_uncertainty_for_entry * 100).toFixed(0)}% / {risk_limits.min_net_rr_ratio}R
                </div>
              </div>
              <div>
                <div className="kv-label">Portfolio Vol / Bar</div>
                <div>{(portfolio.portfolio_vol_bar_pct * 100).toFixed(3)}%</div>
              </div>
              <div>
                <div className="kv-label">Margin Reserve Floor</div>
                <div>{risk_limits.mandatory_margin_reserve_pct}%</div>
              </div>
            </div>
          </div>
        </section>

        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">Adaptive Capital Tier Profile</h2>
            <span className="tag cobalt mono">
              {health.capital_profile.tier.toUpperCase()} TIER
            </span>
          </div>
          <div className="pane-body">
            <div style={{ fontSize: '0.82rem', color: '#b4c6dc', marginBottom: 12 }}>
              {health.capital_profile.summary}
            </div>
            <div
              className="mono"
              style={{
                display: 'grid',
                gridTemplateColumns: 'repeat(3, 1fr)',
                gap: 12,
                fontSize: '0.78rem',
              }}
            >
              <div>
                <div className="kv-label">Effective Risk/Trade</div>
                <div>{health.capital_profile.effective_max_risk_per_trade_pct}%</div>
              </div>
              <div>
                <div className="kv-label">Effective Max Lev</div>
                <div>{health.capital_profile.effective_max_leverage}x</div>
              </div>
              <div>
                <div className="kv-label">Max Open Positions</div>
                <div>{health.capital_profile.effective_max_open_positions}</div>
              </div>
              <div>
                <div className="kv-label">Max Affordable Notional</div>
                <div>{fmtUsdt(health.capital_profile.max_affordable_notional_usdt)}</div>
              </div>
              <div>
                <div className="kv-label">Partial Exit Mode</div>
                <div>{humanizeCode(health.capital_profile.default_partial_exit_mode)}</div>
              </div>
              <div>
                <div className="kv-label">AI Dependency / Cost</div>
                <div className="ink-emerald" title={health.ai_dependency}>
                  Zero AI (${health.ai_token_cost})
                </div>
              </div>
            </div>
          </div>
        </section>
      </div>

      {/* Section 2: Prediction Accountability + Adaptive Learning */}
      <div className="split-2 section-band">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <Brain size={15} strokeWidth={1.65} />
              Prediction Accountability &amp; Brier Calibration
            </h2>
            <span className={`tag ${acc.overconfidence_detected ? 'amber' : 'emerald'} mono`}>
              Brier {acc.brier_score.toFixed(3)} · Calib ×{acc.calibration_multiplier.toFixed(2)}
            </span>
          </div>
          <div className="pane-body">
            <div
              className="mono"
              style={{ display: 'flex', gap: 18, flexWrap: 'wrap', fontSize: '0.78rem', marginBottom: 14 }}
            >
              <span>Logged: {acc.total_logged}</span>
              <span>Resolved: {acc.total_resolved}</span>
              <span>Directional Acc: {fmtPct(acc.directional_accuracy * 100, 1)}</span>
              <span className={acc.overconfidence_detected ? 'ink-amber' : 'ink-emerald'}>
                {acc.overconfidence_detected ? 'Overconfidence Damping Active' : 'Calibrated'}
              </span>
            </div>

            {acc.calibration_bins.length === 0 ? (
              <div className="ink-muted" style={{ fontSize: '0.8rem' }}>
                No resolved predictions yet. Reliability bins populate automatically as horizon
                windows resolve against realized returns.
              </div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Confidence Bin</th>
                    <th className="text-right">Samples</th>
                    <th className="text-right">Predicted</th>
                    <th className="text-right">Empirical</th>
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
            )}
          </div>
        </section>

        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">Statistical Adaptive Learning</h2>
            <span className="mono ink-muted" style={{ fontSize: '0.75rem' }}>
              {learning.total_trades_learned} trades learned · {learning.suspended_strategies.length}{' '}
              suspended
            </span>
          </div>
          <div className="table-wrap pane-scroll" style={{ maxHeight: 310 }}>
            {learning.strategy_stats.length === 0 ? (
              <div className="empty-state">
                <strong>No strategy×regime statistics learned yet</strong>
                As trades close (via Guardian or Reconciliation), Wilson confidence bounds and
                rolling expectancy automatically adjust strategy weights or suspend decaying pairs.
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
                Extracted Statistical Lessons
              </div>
              <ul style={{ margin: 0, paddingLeft: 18, fontSize: '0.77rem', color: '#b4c6dc' }}>
                {learning.key_lessons.map((l, i) => (
                  <li key={i}>{l}</li>
                ))}
              </ul>
            </div>
          )}
        </section>
      </div>

      {/* Section 3: Ledoit-Wolf Shrinkage Covariance Matrix + VPS Resource Guardian */}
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
                : 'Awaiting multi-asset window'}
            </span>
          </div>
          <div className="pane-body">
            {covAssets.length >= 2 && covMatrix.length === covAssets.length ? (
              <div
                className="corr-grid"
                style={{
                  gridTemplateColumns: `74px repeat(${covAssets.length}, minmax(44px, 1fr))`,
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
                          ? 'rgba(74, 148, 236, 0.28)'
                          : corr >= 0.7
                            ? 'rgba(232, 84, 78, 0.34)'
                            : corr >= 0.35
                              ? 'rgba(230, 163, 62, 0.24)'
                              : corr <= -0.35
                                ? 'rgba(46, 190, 123, 0.26)'
                                : 'rgba(224, 236, 250, 0.05)';
                      return (
                        <div key={j} className="corr-cell" style={{ background: bg }}>
                          {corr.toFixed(2)}
                        </div>
                      );
                    })}
                  </React.Fragment>
                ))}
              </div>
            ) : (
              <div className="ink-muted" style={{ fontSize: '0.82rem' }}>
                Shrinkage covariance matrix renders once ≥ 2 deep-pool symbols accumulate overlapping
                5m return windows.
              </div>
            )}

            {funnel && funnel.pairwise_top_correlations.length > 0 && (
              <div style={{ marginTop: 14 }}>
                <div className="kv-label" style={{ marginBottom: 6 }}>
                  Highest Pairwise Stress Correlations (Tail-Dependence Adjusted)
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
            <h2 className="section-title">
              <Cpu size={15} strokeWidth={1.65} />
              VPS Resource Guardian &amp; P0–P7 Matrix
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
          <div className="pane-body" style={{ borderBottom: '1px solid var(--seam-subtle)' }}>
            <div
              className="mono"
              style={{ display: 'grid', gridTemplateColumns: 'repeat(4, 1fr)', gap: 10, fontSize: '0.78rem' }}
            >
              <div>
                <div className="kv-label">CPU Usage</div>
                <div>{res.cpu_usage_pct.toFixed(1)}%</div>
              </div>
              <div>
                <div className="kv-label">RAM Used / Proc</div>
                <div>
                  {res.ram_usage_pct.toFixed(1)}% ({res.process_ram_mb} MB)
                </div>
              </div>
              <div>
                <div className="kv-label">Disk Free</div>
                <div>{res.disk_free_gb.toFixed(1)} GB</div>
              </div>
              <div>
                <div className="kv-label">Event Latency</div>
                <div>{health.metrics.last_event_latency_us} µs</div>
              </div>
            </div>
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
    </div>
  );
};
