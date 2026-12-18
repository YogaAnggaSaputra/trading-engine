import React, { useEffect, useRef, useState } from 'react';
import { FlaskConical, Play, Send, Shield } from 'lucide-react';
import type {
  BacktestReport,
  ObservatoryEnvelope,
  ObservatorySnapshot,
  StrategyProposalRecord,
  WalkForwardReport,
} from '../types/observatory';
import {
  fmtPrice,
  fmtProfitFactor,
  fmtSigned,
  fmtTime,
  fmtUsdt,
  humanizeCode,
  toNum,
  withAuthQuery,
} from '../lib/format';

interface Props {
  snapshot: ObservatorySnapshot;
  onRefresh: () => Promise<void>;
}

interface BacktestResponse {
  data_source: string;
  bars_loaded: number;
  report: BacktestReport;
}

interface WalkForwardResponse {
  data_source: string;
  bars_loaded: number;
  walk_forward: WalkForwardReport;
}

const EquityCanvas: React.FC<{ report: BacktestReport }> = ({ report }) => {
  const ref = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    const width = canvas.clientWidth || 600;
    const height = 160;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = width * dpr;
    canvas.height = height * dpr;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    ctx.fillStyle = '#0b1420';
    ctx.fillRect(0, 0, width, height);

    const initialEq = toNum(report.final_equity_usdt) - toNum(report.net_pnl_usdt);
    const points: number[] = [initialEq];
    let cur = initialEq;
    for (const t of report.trades) {
      cur += toNum(t.net_pnl);
      points.push(cur);
    }

    if (points.length < 2) {
      ctx.fillStyle = '#849bb6';
      ctx.font = '12px "Public Sans", sans-serif';
      ctx.fillText('No trades triggered on this sample window — equity remained flat.', 16, 84);
      return;
    }

    const minV = Math.min(...points);
    const maxV = Math.max(...points);
    const span = Math.max(maxV - minV, 1);
    const pad = { top: 14, right: 16, bottom: 20, left: 66 };
    const plotW = width - pad.left - pad.right;
    const plotH = height - pad.top - pad.bottom;

    // Baseline
    const baseY = pad.top + ((maxV - initialEq) / span) * plotH;
    ctx.strokeStyle = 'rgba(224,236,250,0.14)';
    ctx.setLineDash([4, 4]);
    ctx.beginPath();
    ctx.moveTo(pad.left, baseY);
    ctx.lineTo(width - pad.right, baseY);
    ctx.stroke();
    ctx.setLineDash([]);

    // Curve
    const netPos = cur >= initialEq;
    ctx.strokeStyle = netPos ? '#2ebe7b' : '#e8544e';
    ctx.lineWidth = 2;
    ctx.beginPath();
    points.forEach((v, idx) => {
      const x = pad.left + (idx / (points.length - 1)) * plotW;
      const y = pad.top + ((maxV - v) / span) * plotH;
      if (idx === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    ctx.stroke();

    ctx.fillStyle = '#849bb6';
    ctx.font = '10px "JetBrains Mono", monospace';
    ctx.fillText(fmtUsdt(maxV), 8, pad.top + 8);
    ctx.fillText(fmtUsdt(minV), 8, height - pad.bottom);
  }, [report]);

  return <canvas ref={ref} style={{ width: '100%', height: 160, display: 'block' }} />;
};

function sourceTagTone(src: string): 'emerald' | 'cobalt' | 'amber' {
  if (src === 'parquet_historical') return 'emerald';
  if (src === 'live_ring_buffer') return 'cobalt';
  return 'amber';
}

export const ResearchLabView: React.FC<Props> = ({ snapshot, onRefresh }) => {
  const defaultSym = snapshot.tracked_symbols[0]?.symbol ?? 'BTCUSDT';
  const [btSymbol, setBtSymbol] = useState(defaultSym);
  const [btDays, setBtDays] = useState(14);
  const [btLoading, setBtLoading] = useState(false);
  const [btResult, setBtResult] = useState<BacktestResponse | null>(null);
  const [btError, setBtError] = useState<string | null>(null);

  const [wfSymbol, setWfSymbol] = useState(defaultSym);
  const [wfDays, setWfDays] = useState(21);
  const [wfFolds, setWfFolds] = useState(4);
  const [wfLoading, setWfLoading] = useState(false);
  const [wfResult, setWfResult] = useState<WalkForwardResponse | null>(null);
  const [wfError, setWfError] = useState<string | null>(null);

  const [propStrategy, setPropStrategy] = useState('trend_continuation_v1');
  const [propVersion, setPropVersion] = useState(2);
  const [propRationale, setPropRationale] = useState('');
  const [propSubmitting, setPropSubmitting] = useState(false);
  const [propFeedback, setPropFeedback] = useState<string | null>(null);

  const runBacktest = async (e: React.FormEvent) => {
    e.preventDefault();
    setBtLoading(true);
    setBtError(null);
    try {
      const res = await fetch(withAuthQuery('/ui/api/research/backtest'), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ symbol: btSymbol.trim().toUpperCase(), days: btDays }),
      });
      if (!res.ok) {
        const err = await res.json().catch(() => null);
        throw new Error(err?.error || `HTTP ${res.status}`);
      }
      const env: ObservatoryEnvelope<BacktestResponse> = await res.json();
      setBtResult(env.data);
    } catch (err) {
      setBtError(err instanceof Error ? err.message : 'Backtest failed');
    } finally {
      setBtLoading(false);
    }
  };

  const runWalkForward = async (e: React.FormEvent) => {
    e.preventDefault();
    setWfLoading(true);
    setWfError(null);
    try {
      const res = await fetch(withAuthQuery('/ui/api/research/walk-forward'), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          symbol: wfSymbol.trim().toUpperCase(),
          days: wfDays,
          folds: wfFolds,
        }),
      });
      if (!res.ok) {
        const err = await res.json().catch(() => null);
        throw new Error(err?.error || `HTTP ${res.status}`);
      }
      const env: ObservatoryEnvelope<WalkForwardResponse> = await res.json();
      setWfResult(env.data);
    } catch (err) {
      setWfError(err instanceof Error ? err.message : 'Walk-forward failed');
    } finally {
      setWfLoading(false);
    }
  };

  const submitProposal = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!propRationale.trim()) return;
    setPropSubmitting(true);
    setPropFeedback(null);
    try {
      const res = await fetch(withAuthQuery('/ui/api/strategies/propose'), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          strategy_id: propStrategy.trim(),
          target_version: propVersion,
          rationale: propRationale.trim(),
        }),
      });
      if (!res.ok) {
        const err = await res.json().catch(() => null);
        throw new Error(err?.error || `HTTP ${res.status}`);
      }
      const env: ObservatoryEnvelope<StrategyProposalRecord> = await res.json();
      setPropFeedback(
        `Proposal ${env.data.proposal_id.slice(0, 8)} queued with status ${env.data.status}.`,
      );
      setPropRationale('');
      await onRefresh();
    } catch (err) {
      setPropFeedback(err instanceof Error ? err.message : 'Submission failed');
    } finally {
      setPropSubmitting(false);
    }
  };

  const symbolOptions = Array.from(
    new Set([
      ...snapshot.tracked_symbols.map((s) => s.symbol),
      'BTCUSDT',
      'ETHUSDT',
      'SOLUSDT',
    ]),
  );

  return (
    <div>
      {/* Explicit Safety Boundary Notice */}
      <div className="notice-banner cobalt">
        <div style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
          <Shield size={15} strokeWidth={1.65} />
          <span>
            <strong>Isolated Research Sandbox:</strong> Backtests, purged walk-forward runs, and
            PENDING_APPROVAL strategy proposals never touch live orders, kill-switch state, or
            exchange keys.
          </span>
        </div>
        <span className="tag cobalt mono">READ-ONLY CORE</span>
      </div>

      {/* Top Split: Historical Backtest + Purged Walk-Forward */}
      <div className="split-2 section-band">
        {/* Backtest Runner */}
        <section className="pane">
          <div className="section-header">
            <h1 className="section-title">
              <FlaskConical size={15} strokeWidth={1.65} />
              Historical Backtest Runner
            </h1>
            {btResult && (
              <span className={`tag ${sourceTagTone(btResult.data_source)} mono`}>
                {btResult.data_source} · {btResult.bars_loaded} bars
              </span>
            )}
          </div>

          <form
            onSubmit={runBacktest}
            className="pane-body"
            style={{
              display: 'flex',
              gap: 8,
              flexWrap: 'wrap',
              alignItems: 'flex-end',
              borderBottom: '1px solid var(--seam-subtle)',
            }}
          >
            <div>
              <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                Symbol
              </label>
              <select
                className="select mono"
                value={btSymbol}
                onChange={(e) => setBtSymbol(e.target.value)}
              >
                {symbolOptions.map((s) => (
                  <option key={s} value={s}>
                    {s}
                  </option>
                ))}
              </select>
            </div>
            <div>
              <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                Window (Days)
              </label>
              <input
                type="number"
                className="input mono"
                min={1}
                max={90}
                value={btDays}
                onChange={(e) => setBtDays(Number(e.target.value) || 14)}
                style={{ width: 90 }}
              />
            </div>
            <button type="submit" className="btn btn-primary" disabled={btLoading}>
              <Play size={13} />
              {btLoading ? 'Running…' : 'Run Backtest'}
            </button>
          </form>

          {btError && (
            <div className="notice-banner scarlet">{btError}</div>
          )}

          {btResult ? (
            <div>
              <EquityCanvas report={btResult.report} />
              <div
                className="mono"
                style={{
                  display: 'grid',
                  gridTemplateColumns: 'repeat(4, 1fr)',
                  gap: 10,
                  padding: '12px 16px',
                  fontSize: '0.78rem',
                  borderTop: '1px solid var(--seam-subtle)',
                  borderBottom: '1px solid var(--seam-subtle)',
                }}
              >
                <div>
                  <div className="kv-label">Net PnL</div>
                  <div className={toNum(btResult.report.net_pnl_usdt) >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
                    {fmtUsdt(btResult.report.net_pnl_usdt, true)}
                  </div>
                </div>
                <div>
                  <div className="kv-label">Trades / WR</div>
                  <div>
                    {btResult.report.total_trades} ({(btResult.report.win_rate * 100).toFixed(1)}%)
                  </div>
                </div>
                <div>
                  <div className="kv-label">Exp R / PF</div>
                  <div title={btResult.report.profit_factor_status}>
                    {fmtSigned(btResult.report.net_expectancy_r, 2, 'R')} /{' '}
                    {fmtProfitFactor(
                      btResult.report.profit_factor,
                      btResult.report.profit_factor_status,
                    )}
                  </div>
                </div>
                <div>
                  <div className="kv-label">Max DD / Red Flag</div>
                  <div className={btResult.report.too_good_red_flag ? 'ink-scarlet' : ''}>
                    {btResult.report.max_drawdown_pct}%{' '}
                    {btResult.report.too_good_red_flag ? '· RED FLAG' : ''}
                  </div>
                </div>
              </div>
              {btResult.report.trades.length > 0 && (
                <div className="table-wrap" style={{ maxHeight: 210, overflowY: 'auto' }}>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Side</th>
                        <th>Entry → Exit</th>
                        <th>Exit Reason</th>
                        <th className="text-right">Net PnL</th>
                        <th className="text-right">R</th>
                      </tr>
                    </thead>
                    <tbody>
                      {btResult.report.trades.slice(-15).reverse().map((t) => (
                        <tr key={t.trade_id}>
                          <td className={t.side === 'LONG' ? 'ink-emerald' : 'ink-scarlet'}>{t.side}</td>
                          <td className="mono" style={{ fontSize: '0.74rem' }}>
                            {fmtPrice(t.entry_price)} → {fmtPrice(t.final_exit_price)}
                          </td>
                          <td style={{ fontSize: '0.74rem' }}>{humanizeCode(t.exit_reason)}</td>
                          <td className={`mono text-right ${toNum(t.net_pnl) >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                            {fmtUsdt(t.net_pnl, true)}
                          </td>
                          <td className="mono text-right">{fmtSigned(t.r_multiple, 2, 'R')}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>
          ) : (
            <div className="empty-state">
              <strong>Parquet-first historical backtesting</strong>
              Loads persisted Zstd Parquet 5m candles first, falls back to live ring buffer, and
              explicitly labels `synthetic_fallback` if local history has not yet accumulated.
            </div>
          )}
        </section>

        {/* Purged Walk-Forward Validator */}
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">Purged Walk-Forward Validator (PSR / DSR)</h2>
            {wfResult && (
              <span className={`tag ${wfResult.walk_forward.passed_gate ? 'emerald' : 'amber'} mono`}>
                {wfResult.walk_forward.passed_gate ? 'GATE PASSED' : 'GATE REJECTED'} ·{' '}
                {wfResult.data_source}
              </span>
            )}
          </div>

          <form
            onSubmit={runWalkForward}
            className="pane-body"
            style={{
              display: 'flex',
              gap: 8,
              flexWrap: 'wrap',
              alignItems: 'flex-end',
              borderBottom: '1px solid var(--seam-subtle)',
            }}
          >
            <div>
              <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                Symbol
              </label>
              <select
                className="select mono"
                value={wfSymbol}
                onChange={(e) => setWfSymbol(e.target.value)}
              >
                {symbolOptions.map((s) => (
                  <option key={s} value={s}>
                    {s}
                  </option>
                ))}
              </select>
            </div>
            <div>
              <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                Days
              </label>
              <input
                type="number"
                className="input mono"
                min={3}
                max={90}
                value={wfDays}
                onChange={(e) => setWfDays(Number(e.target.value) || 21)}
                style={{ width: 80 }}
              />
            </div>
            <div>
              <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                Folds
              </label>
              <input
                type="number"
                className="input mono"
                min={2}
                max={6}
                value={wfFolds}
                onChange={(e) => setWfFolds(Number(e.target.value) || 4)}
                style={{ width: 70 }}
              />
            </div>
            <button type="submit" className="btn btn-primary" disabled={wfLoading}>
              <Play size={13} />
              {wfLoading ? 'Validating…' : 'Run Walk-Forward'}
            </button>
          </form>

          {wfError && <div className="notice-banner scarlet">{wfError}</div>}

          {wfResult ? (
            <div>
              <div
                className="mono"
                style={{
                  display: 'grid',
                  gridTemplateColumns: 'repeat(4, 1fr)',
                  gap: 10,
                  padding: '12px 16px',
                  fontSize: '0.78rem',
                  borderBottom: '1px solid var(--seam-subtle)',
                }}
              >
                <div>
                  <div className="kv-label">OOS Trades</div>
                  <div>{wfResult.walk_forward.total_oos_trades}</div>
                </div>
                <div>
                  <div className="kv-label">Agg OOS Exp R</div>
                  <div>{fmtSigned(wfResult.walk_forward.aggregate_oos_expectancy_r, 3, 'R')}</div>
                </div>
                <div>
                  <div className="kv-label">PSR / DSR p-val</div>
                  <div>
                    {wfResult.walk_forward.probabilistic_sharpe_pvalue.toFixed(3)} /{' '}
                    {wfResult.walk_forward.deflated_sharpe_pvalue.toFixed(3)}
                  </div>
                </div>
                <div>
                  <div className="kv-label">95% Bootstrap CI</div>
                  <div>
                    [{wfResult.walk_forward.bootstrap.ci_low_95.toFixed(2)},{' '}
                    {wfResult.walk_forward.bootstrap.ci_high_95.toFixed(2)}]
                  </div>
                </div>
              </div>
              <div style={{ padding: '10px 16px', fontSize: '0.78rem', color: '#b4c6dc', borderBottom: '1px solid var(--seam-subtle)' }}>
                {wfResult.walk_forward.summary} (Embargo ≥ {wfResult.walk_forward.embargo_bars_per_fold} bars/fold)
              </div>
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Fold</th>
                      <th className="text-right">Train / Emb / Test</th>
                      <th className="text-right">OOS Trades</th>
                      <th className="text-right">OOS Exp R</th>
                      <th className="text-right">OOS Max DD</th>
                    </tr>
                  </thead>
                  <tbody>
                    {wfResult.walk_forward.folds.map((f) => (
                      <tr key={f.fold_index}>
                        <td className="mono">#{f.fold_index + 1}</td>
                        <td className="mono text-right">
                          {f.train_bars} / {f.embargo_bars} / {f.test_bars}
                        </td>
                        <td className="mono text-right">{f.oos_trades}</td>
                        <td className="mono text-right">{fmtSigned(f.oos_net_expectancy_r, 3, 'R')}</td>
                        <td className="mono text-right">{f.oos_max_drawdown_pct.toFixed(2)}%</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          ) : (
            <div className="empty-state">
              <strong>Anti-overfitting Purged Walk-Forward Gate</strong>
              Enforces ≥ 12 embargo bars between train/test folds and computes Probabilistic Sharpe
              (PSR), Deflated Sharpe (DSR), and 95% Bootstrap confidence intervals.
            </div>
          )}
        </section>
      </div>

      {/* Bottom Split: Strategy Evolution Registry + PENDING_APPROVAL Proposal Form */}
      <div className="split-2">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">Strategy Evolution Registry</h2>
            <span className="mono ink-muted" style={{ fontSize: '0.74rem' }}>
              {snapshot.strategy_candidates.length} candidates
            </span>
          </div>
          <div className="table-wrap pane-scroll" style={{ maxHeight: 340 }}>
            {snapshot.strategy_candidates.length === 0 ? (
              <div className="empty-state">No strategies registered in evolution store yet.</div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Strategy</th>
                    <th>Stage</th>
                    <th>Regimes</th>
                    <th className="text-right">OOS Exp / PF</th>
                    <th className="text-right">Shadow / Live R</th>
                  </tr>
                </thead>
                <tbody>
                  {snapshot.strategy_candidates.map((s) => (
                    <tr key={`${s.strategy_id}-v${s.version}`}>
                      <td className="mono" style={{ fontWeight: 600 }}>
                        {s.strategy_id} <span className="ink-muted">v{s.version}</span>
                      </td>
                      <td>
                        <span
                          className={`tag mono ${
                            s.stage.toLowerCase().includes('live')
                              ? 'emerald'
                              : s.stage.toLowerCase().includes('reject')
                                ? 'scarlet'
                                : 'cobalt'
                          }`}
                        >
                          {s.stage}
                        </span>
                      </td>
                      <td style={{ fontSize: '0.74rem' }}>
                        {s.allowed_regimes.map((r) => humanizeCode(r)).join(', ')}
                      </td>
                      <td className="mono text-right">
                        {fmtSigned(s.oos_expectancy_r, 2, 'R')} / {s.oos_profit_factor.toFixed(2)}
                      </td>
                      <td className="mono text-right">
                        {fmtSigned(s.shadow_expectancy_r, 2)} / {fmtSigned(s.live_expectancy_r, 2)}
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
            <h2 className="section-title">Submit Strategy Proposal (PENDING_APPROVAL)</h2>
            <span className="mono ink-muted" style={{ fontSize: '0.74rem' }}>
              {snapshot.strategy_proposals.length} queued
            </span>
          </div>
          <form
            onSubmit={submitProposal}
            className="pane-body"
            style={{
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
              borderBottom: '1px solid var(--seam-subtle)',
            }}
          >
            <div style={{ display: 'grid', gridTemplateColumns: '1fr 110px', gap: 10 }}>
              <div>
                <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                  Strategy ID
                </label>
                <input
                  type="text"
                  className="input mono"
                  style={{ width: '100%' }}
                  value={propStrategy}
                  onChange={(e) => setPropStrategy(e.target.value)}
                  required
                />
              </div>
              <div>
                <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                  Target Ver
                </label>
                <input
                  type="number"
                  className="input mono"
                  style={{ width: '100%' }}
                  min={1}
                  value={propVersion}
                  onChange={(e) => setPropVersion(Number(e.target.value) || 1)}
                  required
                />
              </div>
            </div>
            <div>
              <label className="kv-label" style={{ display: 'block', marginBottom: 4 }}>
                Evidence &amp; Rationale
              </label>
              <textarea
                className="textarea"
                rows={2}
                style={{ width: '100%', resize: 'vertical' }}
                placeholder="Summarize OOS PSR/DSR improvement and regime motivation…"
                value={propRationale}
                onChange={(e) => setPropRationale(e.target.value)}
                required
              />
            </div>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
              <span style={{ fontSize: '0.74rem', color: '#849bb6' }}>
                Proposals never auto-activate; operator approval is required via CLI/config.
              </span>
              <button type="submit" className="btn btn-primary" disabled={propSubmitting}>
                <Send size={13} />
                {propSubmitting ? 'Submitting…' : 'Queue Proposal'}
              </button>
            </div>
            {propFeedback && (
              <div className="ink-cobalt" style={{ fontSize: '0.78rem' }}>
                {propFeedback}
              </div>
            )}
          </form>

          <div className="table-wrap" style={{ maxHeight: 190, overflowY: 'auto' }}>
            {snapshot.strategy_proposals.length > 0 && (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Time</th>
                    <th>Strategy</th>
                    <th>Requested By</th>
                    <th>Status</th>
                  </tr>
                </thead>
                <tbody>
                  {snapshot.strategy_proposals.map((p) => (
                    <tr key={p.proposal_id}>
                      <td className="mono ink-muted">{fmtTime(p.created_at)}</td>
                      <td className="mono">
                        {p.strategy_id} v{p.target_version}
                      </td>
                      <td style={{ fontSize: '0.75rem' }}>{p.requested_by}</td>
                      <td>
                        <span className="tag amber mono">{p.status}</span>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>
      </div>
    </div>
  );
};
