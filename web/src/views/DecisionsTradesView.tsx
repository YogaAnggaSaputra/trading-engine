import React, { useMemo, useState } from 'react';
import { BarChart3, Bell, Download, FileText, GitCompare } from 'lucide-react';
import type { ObservatorySnapshot } from '../types/observatory';
import {
  fmtDuration,
  fmtPrice,
  fmtProfitFactor,
  fmtSigned,
  fmtTime,
  fmtUsdt,
  humanizeCode,
  toNum,
} from '../lib/format';
import { tr, translateReasonCode, type Lang } from '../lib/i18n';
import { downloadCsv, downloadJson } from '../lib/exportCsv';

interface Props {
  snapshot: ObservatorySnapshot;
  onInspectMarket: (symbol: string) => void;
  lang: Lang;
}

interface BreakdownBucket {
  key: string;
  trades: number;
  wins: number;
  netPnl: number;
  avgR: number;
}

export const DecisionsTradesView: React.FC<Props> = ({ snapshot, onInspectMarket, lang }) => {
  const [actionFilter, setActionFilter] = useState<'ALL' | 'WAIT' | 'ENTER' | 'SHADOW'>('ALL');
  const [search, setSearch] = useState('');
  const [expandedDecisionId, setExpandedDecisionId] = useState<string | null>(null);
  const [rightTab, setRightTab] = useState<'trades' | 'breakdown' | 'counterfactuals' | 'notifications'>('trades');

  const waitBreakdown = useMemo(() => {
    const map = new Map<string, number>();
    let totalWait = 0;
    for (const d of snapshot.recent_decisions) {
      if (d.action.toUpperCase() === 'WAIT') {
        totalWait += 1;
        map.set(d.reason_code, (map.get(d.reason_code) ?? 0) + 1);
      }
    }
    return {
      totalWait,
      items: Array.from(map.entries())
        .sort((a, b) => b[1] - a[1])
        .slice(0, 6),
    };
  }, [snapshot.recent_decisions]);

  const filteredDecisions = useMemo(() => {
    const q = search.trim().toLowerCase();
    return snapshot.recent_decisions.filter((d) => {
      const act = d.action.toUpperCase();
      if (actionFilter === 'WAIT' && act !== 'WAIT') return false;
      if (actionFilter === 'ENTER' && !act.includes('ENTER')) return false;
      if (actionFilter === 'SHADOW' && !act.includes('SHADOW')) return false;
      if (
        q &&
        !d.symbol.toLowerCase().includes(q) &&
        !d.reason_code.toLowerCase().includes(q) &&
        !d.explanation.toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [snapshot.recent_decisions, actionFilter, search]);

  const perf = snapshot.performance;

  const { costWaterfall, bySymbol, bySide, byExit, byStrategy } = useMemo(() => {
    const trades = snapshot.recent_trades;
    let gross = 0;
    let fees = 0;
    let funding = 0;
    let slippage = 0;
    let net = 0;

    const aggregate = (extractor: (t: (typeof trades)[number]) => string): BreakdownBucket[] => {
      const acc = new Map<string, { trades: number; wins: number; netPnl: number; sumR: number }>();
      for (const t of trades) {
        const k = extractor(t);
        const cur = acc.get(k) ?? { trades: 0, wins: 0, netPnl: 0, sumR: 0 };
        const p = toNum(t.net_pnl);
        cur.trades += 1;
        if (p > 0) cur.wins += 1;
        cur.netPnl += p;
        cur.sumR += toNum(t.r_multiple);
        acc.set(k, cur);
      }
      return Array.from(acc.entries())
        .map(([key, v]) => ({
          key,
          trades: v.trades,
          wins: v.wins,
          netPnl: v.netPnl,
          avgR: v.trades > 0 ? v.sumR / v.trades : 0,
        }))
        .sort((a, b) => b.netPnl - a.netPnl);
    };

    for (const t of trades) {
      gross += toNum(t.gross_pnl);
      fees += toNum(t.fees);
      funding += toNum(t.funding);
      slippage += toNum(t.slippage_cost);
      net += toNum(t.net_pnl);
    }

    return {
      costWaterfall: { gross, fees, funding, slippage, net },
      bySymbol: aggregate((t) => t.symbol).slice(0, 10),
      bySide: aggregate((t) => t.side),
      byExit: aggregate((t) => humanizeCode(t.exit_reason)),
      byStrategy: aggregate((t) => t.strategy_id),
    };
  }, [snapshot.recent_trades]);

  const exportDecisionsCsv = () => {
    downloadCsv(
      `decisions-${new Date().toISOString().slice(0, 10)}.csv`,
      ['time', 'symbol', 'action', 'reason_code', 'explanation'],
      filteredDecisions.map((d) => [d.created_at, d.symbol, d.action, d.reason_code, d.explanation]),
    );
  };

  const exportTradesCsv = () => {
    downloadCsv(
      `trades-${new Date().toISOString().slice(0, 10)}.csv`,
      [
        'closed_at',
        'symbol',
        'side',
        'strategy',
        'exit_reason',
        'entry_price',
        'exit_price',
        'gross_pnl',
        'fees',
        'funding',
        'slippage',
        'net_pnl',
        'r_multiple',
        'mfe_r',
        'mae_r',
        'duration_secs',
      ],
      snapshot.recent_trades.map((t) => [
        t.closed_at,
        t.symbol,
        t.side,
        t.strategy_id,
        t.exit_reason,
        t.entry_price,
        t.final_exit_price,
        t.gross_pnl,
        t.fees,
        t.funding,
        t.slippage_cost,
        t.net_pnl,
        t.r_multiple,
        t.mfe_r,
        t.mae_r,
        t.duration_secs,
      ]),
    );
  };

  const exportTradesJson = () => {
    downloadJson(`trades-report-${new Date().toISOString().slice(0, 10)}.json`, {
      exported_at: new Date().toISOString(),
      performance: perf,
      cost_waterfall: costWaterfall,
      trades: snapshot.recent_trades,
    });
  };

  const renderBucketTable = (title: string, rows: BreakdownBucket[]) => (
    <div style={{ marginBottom: 14 }}>
      <div className="kv-label" style={{ padding: '0 0 6px' }}>
        {title}
      </div>
      <div className="table-wrap">
        <table className="data-table">
          <thead>
            <tr>
              <th>{tr(lang, 'Kategori', 'Category')}</th>
              <th className="text-right">N</th>
              <th className="text-right">WR</th>
              <th className="text-right">Avg R</th>
              <th className="text-right">Net PnL</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.key}>
                <td className="mono" style={{ fontSize: '0.75rem', fontWeight: 600 }}>
                  {r.key}
                </td>
                <td className="mono text-right">{r.trades}</td>
                <td className="mono text-right">
                  {r.trades > 0 ? ((r.wins / r.trades) * 100).toFixed(0) : '0'}%
                </td>
                <td className={`mono text-right ${r.avgR >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                  {fmtSigned(r.avgR, 2, 'R')}
                </td>
                <td className={`mono text-right ${r.netPnl >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                  {fmtUsdt(r.netPnl, true)}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );

  return (
    <div>
      {/* Performance Summary Strip */}
      <section className="kv-strip">
        <div className="kv-cell">
          <span className="kv-label">{tr(lang, 'Trade Selesai', 'Closed Trades')}</span>
          <span className="kv-value">{perf.total_trades}</span>
          <span className="kv-sub">
            {perf.wins}W / {perf.losses}L · WR {(perf.win_rate * 100).toFixed(1)}%
          </span>
        </div>
        <div className="kv-cell">
          <span className="kv-label">{tr(lang, 'PnL Bersih', 'Net PnL')}</span>
          <span className={`kv-value ${toNum(perf.total_net_pnl_usdt) >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
            {fmtUsdt(perf.total_net_pnl_usdt, true)}
          </span>
          <span className="kv-sub">
            Fee {fmtUsdt(perf.total_fees_usdt)} · Funding {fmtUsdt(perf.total_funding_usdt, true)}
          </span>
        </div>
        <div className="kv-cell">
          <span className="kv-label">{tr(lang, 'Rata-rata R', 'Avg R-Multiple')}</span>
          <span className={`kv-value ${perf.avg_r_multiple >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
            {fmtSigned(perf.avg_r_multiple, 2, 'R')}
          </span>
          <span className="kv-sub" title={perf.profit_factor_status}>
            PF {fmtProfitFactor(perf.profit_factor, perf.profit_factor_status)}
          </span>
        </div>
        <div className="kv-cell">
          <span className="kv-label">{tr(lang, 'Counterfactual Tersimpan', 'Counterfactuals Persisted')}</span>
          <span className="kv-value">{snapshot.recent_counterfactuals.length}</span>
          <span className="kv-sub">{tr(lang, 'Evaluasi alternatif exit SQLite', 'SQLite post-trade regret ledger')}</span>
        </div>
      </section>

      {/* WAIT Reason Breakdown Strip (Clickable quick filters) */}
      {waitBreakdown.items.length > 0 && (
        <section className="section-band">
          <div className="wait-summary-strip" style={{ padding: '10px 18px' }}>
            <span className="kv-label" style={{ marginRight: 4 }}>
              {tr(lang, 'Ringkasan Penyebab WAIT:', 'WAIT Breakdown:')}
            </span>
            {waitBreakdown.items.map(([code, count]) => {
              const pct =
                waitBreakdown.totalWait > 0
                  ? Math.round((count / waitBreakdown.totalWait) * 100)
                  : 0;
              const active = search.toUpperCase() === code;
              return (
                <button
                  key={code}
                  type="button"
                  className={`tag ${active ? 'cobalt' : 'amber'}`}
                  style={{ cursor: 'pointer' }}
                  onClick={() => {
                    setActionFilter('WAIT');
                    setSearch(active ? '' : code);
                  }}
                  title={code}
                >
                  {translateReasonCode(code, lang)} · {count} ({pct}%)
                </button>
              );
            })}
            {search && (
              <button type="button" className="btn btn-sm" onClick={() => setSearch('')}>
                {tr(lang, 'Reset Filter', 'Clear')}
              </button>
            )}
          </div>
        </section>
      )}

      <div className="split-2">
        {/* Left: Decision Engine Audit Log */}
        <section className="pane">
          <div className="section-header">
            <h1 className="section-title">
              <FileText size={15} strokeWidth={1.65} />
              {tr(lang, 'Log Audit Keputusan', 'Decision Audit Log')}
            </h1>
            <div className="toolbar-wrap">
              <input
                type="search"
                className="input toolbar-search"
                placeholder={tr(lang, 'Cari pair / alasan…', 'Filter symbol or reason…')}
                value={search}
                onChange={(e) => setSearch(e.target.value)}
              />
              <div className="tab-bar">
                {(['ALL', 'WAIT', 'ENTER', 'SHADOW'] as const).map((a) => (
                  <button
                    key={a}
                    type="button"
                    className={`tab-btn ${actionFilter === a ? 'active' : ''}`}
                    onClick={() => setActionFilter(a)}
                  >
                    {a}
                  </button>
                ))}
              </div>
              <button
                type="button"
                className="btn btn-sm"
                onClick={exportDecisionsCsv}
                disabled={filteredDecisions.length === 0}
                title={tr(lang, 'Unduh CSV Keputusan', 'Download Decisions CSV')}
              >
                <Download size={12} />
                CSV
              </button>
            </div>
          </div>

          <div className="table-wrap pane-scroll" style={{ maxHeight: 640 }}>
            {filteredDecisions.length === 0 ? (
              <div className="empty-state">
                <strong>{tr(lang, 'Tidak ada catatan keputusan sesuai filter', 'No decision records match this filter')}</strong>
                {tr(
                  lang,
                  'Setiap keputusan WAIT, ENTER, dan SHADOW dari Stasiun 08 tercatat dengan kode alasan dan bukti JSON.',
                  'Every WAIT, ENTER, and SHADOW_ENTER decision from Station 08 is logged with its exact reason code and structured evidence JSON.',
                )}
              </div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>{tr(lang, 'Waktu', 'Time')}</th>
                    <th>Pair</th>
                    <th>{tr(lang, 'Aksi', 'Action')}</th>
                    <th>{tr(lang, 'Alasan', 'Reason')}</th>
                    <th>{tr(lang, 'Penjelasan', 'Explanation')}</th>
                  </tr>
                </thead>
                <tbody>
                  {filteredDecisions.map((d) => {
                    const expanded = expandedDecisionId === d.decision_id;
                    const actUpper = d.action.toUpperCase();
                    const tone =
                      actUpper === 'WAIT'
                        ? 'amber'
                        : actUpper.includes('SHADOW')
                          ? 'cobalt'
                          : 'emerald';
                    return (
                      <React.Fragment key={d.decision_id}>
                        <tr
                          className={`clickable ${expanded ? 'selected' : ''}`}
                          onClick={() => setExpandedDecisionId(expanded ? null : d.decision_id)}
                        >
                          <td className="mono ink-muted">{fmtTime(d.created_at)}</td>
                          <td className="mono" style={{ fontWeight: 600 }}>
                            <button
                              type="button"
                              className="btn btn-sm"
                              onClick={(e) => {
                                e.stopPropagation();
                                onInspectMarket(d.symbol);
                              }}
                            >
                              {d.symbol}
                            </button>
                          </td>
                          <td>
                            <span className={`tag ${tone} mono`}>{d.action}</span>
                          </td>
                          <td style={{ fontSize: '0.75rem', color: 'var(--ink-secondary)' }}>
                            <div>{translateReasonCode(d.reason_code, lang)}</div>
                            <div className="mono ink-muted" style={{ fontSize: '0.68rem' }}>
                              {d.reason_code}
                            </div>
                          </td>
                          <td style={{ fontSize: '0.77rem', color: 'var(--ink-secondary)' }}>
                            {d.explanation}
                          </td>
                        </tr>
                        {expanded && (
                          <tr>
                            <td colSpan={5} style={{ background: 'var(--bg-inset)', padding: '10px 14px' }}>
                              <pre
                                className="mono"
                                style={{
                                  margin: 0,
                                  fontSize: '0.72rem',
                                  color: 'var(--ink-secondary)',
                                  whiteSpace: 'pre-wrap',
                                  wordBreak: 'break-word',
                                }}
                              >
                                {JSON.stringify(d.evidence_json, null, 2)}
                              </pre>
                            </td>
                          </tr>
                        )}
                      </React.Fragment>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>
        </section>

        {/* Right: Closed Trades / Breakdown & Cost Waterfall / Counterfactuals / Reports */}
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <GitCompare size={15} strokeWidth={1.65} />
              {tr(lang, 'Riwayat Trade & Analitik', 'Trades, Breakdown & Reports')}
            </h2>
            <div className="toolbar-wrap">
              <div className="tab-bar">
                <button
                  type="button"
                  className={`tab-btn ${rightTab === 'trades' ? 'active' : ''}`}
                  onClick={() => setRightTab('trades')}
                >
                  Trades ({snapshot.recent_trades.length})
                </button>
                <button
                  type="button"
                  className={`tab-btn ${rightTab === 'breakdown' ? 'active' : ''}`}
                  onClick={() => setRightTab('breakdown')}
                >
                  <BarChart3 size={12} style={{ marginRight: 3, verticalAlign: '-1px' }} />
                  {tr(lang, 'Analitik', 'Analytics')}
                </button>
                <button
                  type="button"
                  className={`tab-btn ${rightTab === 'counterfactuals' ? 'active' : ''}`}
                  onClick={() => setRightTab('counterfactuals')}
                >
                  CF ({snapshot.recent_counterfactuals.length})
                </button>
                <button
                  type="button"
                  className={`tab-btn ${rightTab === 'notifications' ? 'active' : ''}`}
                  onClick={() => setRightTab('notifications')}
                >
                  {tr(lang, 'Laporan', 'Reports')} ({snapshot.recent_notifications.length})
                </button>
              </div>
              <button
                type="button"
                className="btn btn-sm"
                onClick={exportTradesCsv}
                disabled={snapshot.recent_trades.length === 0}
                title={tr(lang, 'Unduh Trade CSV', 'Export Trades CSV')}
              >
                <Download size={12} />
                CSV
              </button>
              <button
                type="button"
                className="btn btn-sm"
                onClick={exportTradesJson}
                disabled={snapshot.recent_trades.length === 0}
                title={tr(lang, 'Unduh Laporan JSON', 'Export Report JSON')}
              >
                JSON
              </button>
            </div>
          </div>

          <div className="table-wrap pane-scroll" style={{ maxHeight: 640 }}>
            {rightTab === 'trades' && (
              snapshot.recent_trades.length === 0 ? (
                <div className="empty-state">
                  <strong>{tr(lang, 'Belum ada trade selesai', 'No closed trades yet')}</strong>
                  {tr(
                    lang,
                    'Trade yang ditutup oleh Position Guardian, Exchange Hard SL/TP, atau Shadow Virtual Portfolio akan tercatat lengkap di sini.',
                    'Closed trades from Guardian exits, Exchange-side reconciliation, or Shadow Virtual Portfolio are recorded here with net PnL, fees, R-multiple, and MFE/MAE.',
                  )}
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{tr(lang, 'Tutup', 'Closed')}</th>
                      <th>Pair</th>
                      <th>Exit</th>
                      <th className="text-right">Entry → Exit</th>
                      <th className="text-right">Net PnL</th>
                      <th className="text-right">R / MFE</th>
                      <th className="text-right">Hold</th>
                    </tr>
                  </thead>
                  <tbody>
                    {snapshot.recent_trades.map((t) => {
                      const pnl = toNum(t.net_pnl);
                      const isShadow = Boolean(t.attribution && t.attribution['shadow_virtual']);
                      return (
                        <tr key={t.trade_id}>
                          <td className="mono ink-muted">{fmtTime(t.closed_at)}</td>
                          <td className="mono" style={{ fontWeight: 600 }}>
                            {t.symbol}{' '}
                            <span className={t.side === 'LONG' ? 'ink-emerald' : 'ink-scarlet'}>
                              {t.side[0]}
                            </span>
                            {isShadow && (
                              <span className="tag cobalt" style={{ marginLeft: 5, fontSize: '0.64rem' }}>
                                SHADOW
                              </span>
                            )}
                          </td>
                          <td style={{ fontSize: '0.74rem' }}>{humanizeCode(t.exit_reason)}</td>
                          <td className="mono text-right" style={{ fontSize: '0.74rem' }}>
                            {fmtPrice(t.entry_price)} → {fmtPrice(t.final_exit_price)}
                          </td>
                          <td className={`mono text-right ${pnl >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                            {fmtUsdt(t.net_pnl, true)}
                          </td>
                          <td className="mono text-right">
                            <span className={toNum(t.r_multiple) >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
                              {fmtSigned(t.r_multiple, 2, 'R')}
                            </span>{' '}
                            <span className="ink-muted">/{fmtSigned(t.mfe_r, 1)}</span>
                          </td>
                          <td className="mono text-right ink-muted">
                            {fmtDuration(t.duration_secs)}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              )
            )}

            {rightTab === 'breakdown' && (
              snapshot.recent_trades.length === 0 ? (
                <div className="empty-state">
                  <strong>{tr(lang, 'Analitik belum tersedia', 'Breakdown awaiting closed trades')}</strong>
                  {tr(
                    lang,
                    'Setelah minimal 1 trade selesai, panel ini menampilkan Cost Waterfall (Gross → Fee → Funding → Slippage → Net) dan performa per Pair, LONG vs SHORT, Exit, & Strategi.',
                    'Once at least 1 trade closes, this view shows the Cost Waterfall (Gross → Fees → Funding → Slippage → Net) and performance splits by Pair, Side, Exit Reason, and Strategy.',
                  )}
                </div>
              ) : (
                <div className="pane-body">
                  {/* Cost Waterfall */}
                  <div className="kv-label" style={{ marginBottom: 8 }}>
                    {tr(lang, 'Cost Waterfall (Biaya Trading Nyata)', 'Realized Cost Waterfall')}
                  </div>
                  <div className="waterfall-grid mono" style={{ marginBottom: 18 }}>
                    <div className="wf-cell">
                      <span className="kv-label">Gross PnL</span>
                      <span className={costWaterfall.gross >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
                        {fmtUsdt(costWaterfall.gross, true)}
                      </span>
                    </div>
                    <div className="wf-cell">
                      <span className="kv-label">− Fees</span>
                      <span className="ink-amber">{fmtUsdt(-Math.abs(costWaterfall.fees), true)}</span>
                    </div>
                    <div className="wf-cell">
                      <span className="kv-label">± Funding</span>
                      <span className={costWaterfall.funding >= 0 ? 'ink-emerald' : 'ink-amber'}>
                        {fmtUsdt(costWaterfall.funding, true)}
                      </span>
                    </div>
                    <div className="wf-cell">
                      <span className="kv-label">− Slippage</span>
                      <span className="ink-amber">
                        {fmtUsdt(-Math.abs(costWaterfall.slippage), true)}
                      </span>
                    </div>
                    <div className="wf-cell highlight">
                      <span className="kv-label">= Net PnL</span>
                      <span
                        className={costWaterfall.net >= 0 ? 'ink-emerald' : 'ink-scarlet'}
                        style={{ fontWeight: 700 }}
                      >
                        {fmtUsdt(costWaterfall.net, true)}
                      </span>
                    </div>
                  </div>

                  {renderBucketTable(tr(lang, 'Performa LONG vs SHORT', 'LONG vs SHORT Split'), bySide)}
                  {renderBucketTable(tr(lang, 'Performa per Strategi', 'By Strategy'), byStrategy)}
                  {renderBucketTable(tr(lang, 'Performa per Alasan Exit', 'By Exit Reason'), byExit)}
                  {renderBucketTable(tr(lang, 'Top Pair (Net PnL)', 'Top Symbols (Net PnL)'), bySymbol)}
                </div>
              )
            )}

            {rightTab === 'counterfactuals' && (
              snapshot.recent_counterfactuals.length === 0 ? (
                <div className="empty-state">
                  <strong>{tr(lang, 'Belum ada evaluasi counterfactual', 'No counterfactual evaluations saved yet')}</strong>
                  {tr(
                    lang,
                    'Setiap kali posisi ditutup, engine membandingkan hasil Net R aktual melawan alternatif TP1-Full, TP2-Full, Trailing-Only, Hold-TP3, dan No-Trade.',
                    'On every position close, the counterfactual engine compares Actual Net R against TP1-Full, TP2-Full, Trailing-Only, Hold-TP3, and No-Trade.',
                  )}
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{tr(lang, 'Waktu', 'Time')}</th>
                      <th>Pair</th>
                      <th className="text-right">Actual R</th>
                      <th className="text-right">TP1 / TP2</th>
                      <th className="text-right">Trail / TP3</th>
                      <th>Best Alt</th>
                      <th className="text-right">Regret R</th>
                    </tr>
                  </thead>
                  <tbody>
                    {snapshot.recent_counterfactuals.map((cf) => (
                      <tr key={cf.cf_id}>
                        <td className="mono ink-muted">{fmtTime(cf.created_at)}</td>
                        <td className="mono" style={{ fontWeight: 600 }}>
                          {cf.symbol}
                        </td>
                        <td className={`mono text-right ${cf.actual_net_r >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                          {fmtSigned(cf.actual_net_r, 2, 'R')}
                        </td>
                        <td className="mono text-right">
                          {cf.tp1_full_r.toFixed(2)} / {cf.tp2_full_r.toFixed(2)}
                        </td>
                        <td className="mono text-right">
                          {cf.trailing_only_r.toFixed(2)} / {cf.hold_tp3_r.toFixed(2)}
                        </td>
                        <td>
                          <span className="tag cobalt mono">{cf.best_alternative}</span>
                        </td>
                        <td className={`mono text-right ${cf.regret_r > 0.3 ? 'ink-amber' : 'ink-emerald'}`}>
                          {fmtSigned(cf.regret_r, 2, 'R')}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )
            )}

            {rightTab === 'notifications' && (
              snapshot.recent_notifications.length === 0 ? (
                <div className="empty-state">
                  <strong>{tr(lang, 'Belum ada laporan SETUP / UPDATE / CLOSE', 'No structured SETUP / UPDATE / CLOSE reports yet')}</strong>
                  {tr(
                    lang,
                    'Laporan terstruktur otomatis dicatat di sini dan dikirim ke Telegram / Discord saat aktif.',
                    'Formatted operator notifications are persisted here and mirrored to Telegram / Discord when configured.',
                  )}
                </div>
              ) : (
                <div>
                  {snapshot.recent_notifications.map((n) => (
                    <div
                      key={n.notification_id}
                      style={{
                        padding: '12px 16px',
                        borderBottom: '1px solid var(--seam-subtle)',
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 6 }}>
                        <Bell size={13} strokeWidth={1.65} />
                        <span
                          className={`tag mono ${
                            n.kind === 'SETUP'
                              ? 'cobalt'
                              : n.kind === 'CLOSE'
                                ? 'emerald'
                                : 'amber'
                          }`}
                        >
                          {n.kind}
                        </span>
                        <span className="mono" style={{ fontWeight: 600 }}>
                          {n.symbol}
                        </span>
                        <span className="mono ink-muted" style={{ marginLeft: 'auto', fontSize: '0.72rem' }}>
                          {fmtTime(n.created_at)}
                        </span>
                      </div>
                      <pre
                        className="mono"
                        style={{
                          margin: 0,
                          fontSize: '0.73rem',
                          color: 'var(--ink-secondary)',
                          whiteSpace: 'pre-wrap',
                          lineHeight: 1.45,
                        }}
                      >
                        {n.body}
                      </pre>
                    </div>
                  ))}
                </div>
              )
            )}
          </div>
        </section>
      </div>
    </div>
  );
};
