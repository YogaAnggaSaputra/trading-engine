import React, { useEffect, useRef, useState } from 'react';
import { CalendarClock, FlaskConical, Play, Send, Shield } from 'lucide-react';
import type {
  BacktestReport,
  ObservatoryEnvelope,
  ObservatorySnapshot,
  StrategyProposalRecord,
  WalkForwardReport,
} from '../types/observatory';
import { InfoTip } from '../components/InfoTip';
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
import { tr, type Lang } from '../lib/i18n';

interface Props {
  snapshot: ObservatorySnapshot;
  onRefresh: () => Promise<void>;
  lang: Lang;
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

const EquityCanvas: React.FC<{ report: BacktestReport; lang: Lang }> = ({ report, lang }) => {
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [width, setWidth] = useState(520);

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const ro = new ResizeObserver((entries) => {
      for (const e of entries) {
        if (e.contentRect.width > 60) setWidth(Math.floor(e.contentRect.width));
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const height = 160;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = width * dpr;
    canvas.height = height * dpr;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    ctx.fillStyle = '#090c11';
    ctx.fillRect(0, 0, width, height);

    const initialEq = toNum(report.final_equity_usdt) - toNum(report.net_pnl_usdt);
    const points: number[] = [initialEq];
    let cur = initialEq;
    for (const t of report.trades) {
      cur += toNum(t.net_pnl);
      points.push(cur);
    }

    if (points.length < 2) {
      ctx.fillStyle = '#8e9fb5';
      ctx.font = '12px "Public Sans", sans-serif';
      ctx.fillText(
        tr(
          lang,
          'Tidak ada trade terpicu pada sampel ini — ekuitas tetap datar.',
          'No trades triggered on this sample window — equity remained flat.',
        ),
        16,
        84,
      );
      return;
    }

    const minV = Math.min(...points);
    const maxV = Math.max(...points);
    const span = Math.max(maxV - minV, 1);
    const pad = { top: 14, right: 16, bottom: 20, left: width < 420 ? 52 : 66 };
    const plotW = width - pad.left - pad.right;
    const plotH = height - pad.top - pad.bottom;

    const baseY = pad.top + ((maxV - initialEq) / span) * plotH;
    ctx.strokeStyle = 'rgba(214,224,238,0.14)';
    ctx.setLineDash([4, 4]);
    ctx.beginPath();
    ctx.moveTo(pad.left, baseY);
    ctx.lineTo(width - pad.right, baseY);
    ctx.stroke();
    ctx.setLineDash([]);

    const netPos = cur >= initialEq;
    ctx.strokeStyle = netPos ? '#2ec486' : '#f0645e';
    ctx.lineWidth = 2;
    ctx.beginPath();
    points.forEach((v, idx) => {
      const x = pad.left + (idx / (points.length - 1)) * plotW;
      const y = pad.top + ((maxV - v) / span) * plotH;
      if (idx === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    ctx.stroke();

    ctx.fillStyle = '#8e9fb5';
    ctx.font = '10px "JetBrains Mono", monospace';
    ctx.fillText(fmtUsdt(maxV), 8, pad.top + 8);
    ctx.fillText(fmtUsdt(minV), 8, height - pad.bottom);
  }, [report, width, lang]);

  return (
    <div ref={wrapRef} style={{ width: '100%' }}>
      <canvas ref={canvasRef} style={{ width: '100%', height: 160, display: 'block' }} />
    </div>
  );
};

function sourceTagTone(src: string): 'emerald' | 'cobalt' | 'amber' {
  if (src === 'parquet_historical') return 'emerald';
  if (src === 'live_ring_buffer') return 'cobalt';
  return 'amber';
}

export const ResearchLabView: React.FC<Props> = ({ snapshot, onRefresh, lang }) => {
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

  const researchRuns = snapshot.research_runs ?? [];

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
        tr(
          lang,
          `Proposal ${env.data.proposal_id.slice(0, 8)} masuk antrean (${env.data.status}).`,
          `Proposal ${env.data.proposal_id.slice(0, 8)} queued with status ${env.data.status}.`,
        ),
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
          <Shield size={15} strokeWidth={1.65} style={{ flexShrink: 0 }} />
          <span>
            <strong>{tr(lang, 'Sandbox Riset Terisolasi:', 'Isolated Research Sandbox:')}</strong>{' '}
            {tr(
              lang,
              'Backtest, validasi Walk-Forward (PSR/DSR), dan proposal PENDING_APPROVAL tidak pernah menyentuh order live, kill switch, maupun kunci API.',
              'Backtests, purged walk-forward runs, and PENDING_APPROVAL strategy proposals never touch live orders, kill-switch state, or exchange keys.',
            )}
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
              {tr(lang, 'Backtest Historis (Parquet)', 'Historical Backtest Runner')}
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
                Pair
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
                {tr(lang, 'Hari', 'Days')}
              </label>
              <input
                type="number"
                className="input mono"
                min={1}
                max={90}
                value={btDays}
                onChange={(e) => setBtDays(Number(e.target.value) || 14)}
                style={{ width: 84 }}
              />
            </div>
            <button type="submit" className="btn btn-primary" disabled={btLoading}>
              <Play size={13} />
              {btLoading
                ? tr(lang, 'Menjalankan…', 'Running…')
                : tr(lang, 'Jalankan Backtest', 'Run Backtest')}
            </button>
          </form>

          {btError && <div className="notice-banner scarlet">{btError}</div>}

          {btResult ? (
            <div>
              <EquityCanvas report={btResult.report} lang={lang} />
              <div
                className="grid-auto-4 mono"
                style={{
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
                  <div className="kv-label">Max DD</div>
                  <div className={btResult.report.too_good_red_flag ? 'ink-scarlet' : ''}>
                    {btResult.report.max_drawdown_pct}%
                    {btResult.report.too_good_red_flag ? ' · RED FLAG' : ''}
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
              <strong>{tr(lang, 'Backtesting Historis Parquet-First', 'Parquet-first historical backtesting')}</strong>
              {tr(
                lang,
                'Membaca candle 5m Zstd Parquet terlebih dahulu, lanjut live ring buffer, dan melabeli synthetic_fallback bila riwayat lokal belum terkumpul.',
                'Loads persisted Zstd Parquet 5m candles first, falls back to live ring buffer, and explicitly labels synthetic_fallback if local history has not yet accumulated.',
              )}
            </div>
          )}
        </section>

        {/* Purged Walk-Forward Validator */}
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              {tr(lang, 'Validasi Purged Walk-Forward (PSR / DSR)', 'Purged Walk-Forward Validator (PSR / DSR)')}
              <InfoTip tipKey="dsr" lang={lang} />
            </h2>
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
                Pair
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
                {tr(lang, 'Hari', 'Days')}
              </label>
              <input
                type="number"
                className="input mono"
                min={3}
                max={90}
                value={wfDays}
                onChange={(e) => setWfDays(Number(e.target.value) || 21)}
                style={{ width: 76 }}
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
                style={{ width: 68 }}
              />
            </div>
            <button type="submit" className="btn btn-primary" disabled={wfLoading}>
              <Play size={13} />
              {wfLoading
                ? tr(lang, 'Memvalidasi…', 'Validating…')
                : tr(lang, 'Uji Walk-Forward', 'Run Walk-Forward')}
            </button>
          </form>

          {wfError && <div className="notice-banner scarlet">{wfError}</div>}

          {wfResult ? (
            <div>
              <div
                className="grid-auto-4 mono"
                style={{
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
              <div
                style={{
                  padding: '10px 16px',
                  fontSize: '0.78rem',
                  color: 'var(--ink-secondary)',
                  borderBottom: '1px solid var(--seam-subtle)',
                }}
              >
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
              <strong>{tr(lang, 'Gerbang Anti-Overfitting Walk-Forward', 'Anti-overfitting Purged Walk-Forward Gate')}</strong>
              {tr(
                lang,
                'Mewajibkan jeda embargo ≥ 12 bar antar train/test dan menghitung PSR, DSR, serta interval kepercayaan Bootstrap 95%.',
                'Enforces ≥ 12 embargo bars between train/test folds and computes Probabilistic Sharpe (PSR), Deflated Sharpe (DSR), and 95% Bootstrap confidence intervals.',
              )}
            </div>
          )}
        </section>
      </div>

      {/* Scheduled Daily Research Worker History (SQLite) */}
      <section className="section-band">
        <div className="section-header">
          <h2 className="section-title">
            <CalendarClock size={15} strokeWidth={1.65} />
            {tr(lang, 'Riwayat Riset Harian Otomatis (research-worker)', 'Scheduled Daily Research Runs (SQLite)')}
          </h2>
          <span className="mono ink-muted" style={{ fontSize: '0.74rem' }}>
            {researchRuns.length} {tr(lang, 'laporan tersimpan', 'persisted runs')}
          </span>
        </div>
        {researchRuns.length === 0 ? (
          <div className="empty-state">
            <strong>{tr(lang, 'Belum ada hasil riset harian tersimpan', 'No scheduled research runs recorded yet')}</strong>
            {tr(
              lang,
              'Saat systemd timer research-worker berjalan (tiap 02:30 UTC), hasil walk-forward lintas simbol disimpan ke tabel SQLite research_runs dan tampil di sini.',
              'When the daily research-worker timer runs (02:30 UTC), walk-forward audit results are persisted to SQLite research_runs and displayed here.',
            )}
          </div>
        ) : (
          <div className="table-wrap" style={{ maxHeight: 240, overflowY: 'auto' }}>
            <table className="data-table">
              <thead>
                <tr>
                  <th>{tr(lang, 'Waktu', 'Time')}</th>
                  <th>Pair</th>
                  <th>{tr(lang, 'Sumber Data', 'Source')}</th>
                  <th className="text-right">Bars</th>
                  <th className="text-right">OOS N</th>
                  <th className="text-right">OOS Exp R</th>
                  <th className="text-right">DSR p</th>
                  <th className="text-right">Max DD</th>
                  <th>Verdict</th>
                </tr>
              </thead>
              <tbody>
                {researchRuns.map((r) => (
                  <tr key={r.run_id}>
                    <td className="mono ink-muted">{fmtTime(r.created_at)}</td>
                    <td className="mono" style={{ fontWeight: 600 }}>{r.symbol}</td>
                    <td>
                      <span className={`tag ${sourceTagTone(r.data_source)} mono`}>
                        {r.data_source}
                      </span>
                    </td>
                    <td className="mono text-right">{r.bars_loaded}</td>
                    <td className="mono text-right">{r.total_oos_trades}</td>
                    <td className={`mono text-right ${r.oos_expectancy_r >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                      {fmtSigned(r.oos_expectancy_r, 3, 'R')}
                    </td>
                    <td className="mono text-right">{r.deflated_sharpe.toFixed(3)}</td>
                    <td className="mono text-right">{r.max_drawdown_pct.toFixed(2)}%</td>
                    <td>
                      <span className={`tag mono ${r.verdict === 'PASS' ? 'emerald' : 'amber'}`}>
                        {r.verdict}
                      </span>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* Bottom Split: Strategy Evolution Registry + PENDING_APPROVAL Proposal Form */}
      <div className="split-2">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              {tr(lang, 'Registri Evolusi Strategi', 'Strategy Evolution Registry')}
            </h2>
            <span className="mono ink-muted" style={{ fontSize: '0.74rem' }}>
              {snapshot.strategy_candidates.length} {tr(lang, 'kandidat', 'candidates')}
            </span>
          </div>
          <div className="table-wrap pane-scroll" style={{ maxHeight: 340 }}>
            {snapshot.strategy_candidates.length === 0 ? (
              <div className="empty-state">
                {tr(lang, 'Belum ada strategi terdaftar.', 'No strategies registered in evolution store yet.')}
              </div>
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
                        {s.strategy_id} <span className="ink-muted">v{s.version}</span>{' '}
                        {s.is_seed_baseline ? (
                          <span
                            className="tag mono"
                            style={{ fontSize: '0.62rem', padding: '1px 5px', marginLeft: 4 }}
                            title={tr(lang, 'Champion bawaan awal (belum tervalidasi ulang pada Parquet live)', 'Initial built-in seed baseline (awaiting live Parquet OOS validation)')}
                          >
                            SEED
                          </span>
                        ) : s.oos_trades >= 30 ? (
                          <span
                            className="tag emerald mono"
                            style={{ fontSize: '0.62rem', padding: '1px 5px', marginLeft: 4 }}
                            title={tr(lang, 'Tervalidasi pada data historis Parquet out-of-sample', 'Validated on out-of-sample Parquet historical data')}
                          >
                            OOS
                          </span>
                        ) : null}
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
            <h2 className="section-title">
              {tr(lang, 'Ajukan Proposal Strategi (PENDING_APPROVAL)', 'Submit Strategy Proposal (PENDING_APPROVAL)')}
            </h2>
            <span className="mono ink-muted" style={{ fontSize: '0.74rem' }}>
              {snapshot.strategy_proposals.length} {tr(lang, 'antrean', 'queued')}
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
            <div className="form-grid-2">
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
                {tr(lang, 'Bukti & Alasan', 'Evidence & Rationale')}
              </label>
              <textarea
                className="textarea"
                rows={2}
                style={{ width: '100%', resize: 'vertical' }}
                placeholder={tr(
                  lang,
                  'Ringkas peningkatan OOS PSR/DSR dan alasan rezim…',
                  'Summarize OOS PSR/DSR improvement and regime motivation…',
                )}
                value={propRationale}
                onChange={(e) => setPropRationale(e.target.value)}
                required
              />
            </div>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
              <span style={{ fontSize: '0.74rem', color: 'var(--ink-muted)' }}>
                {tr(
                  lang,
                  'Proposal tidak pernah aktif otomatis; persetujuan operator tetap via CLI/config.',
                  'Proposals never auto-activate; operator approval is required via CLI/config.',
                )}
              </span>
              <button type="submit" className="btn btn-primary" disabled={propSubmitting}>
                <Send size={13} />
                {propSubmitting
                  ? tr(lang, 'Mengirim…', 'Submitting…')
                  : tr(lang, 'Antrekan Proposal', 'Queue Proposal')}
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
                    <th>{tr(lang, 'Waktu', 'Time')}</th>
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
