import React, { useMemo, useState } from 'react';
import { Bell, FileText, GitCompare } from 'lucide-react';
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

interface Props {
  snapshot: ObservatorySnapshot;
  onInspectMarket: (symbol: string) => void;
}

export const DecisionsTradesView: React.FC<Props> = ({ snapshot, onInspectMarket }) => {
  const [actionFilter, setActionFilter] = useState<'ALL' | 'WAIT' | 'ENTER' | 'SHADOW'>('ALL');
  const [search, setSearch] = useState('');
  const [expandedDecisionId, setExpandedDecisionId] = useState<string | null>(null);
  const [rightTab, setRightTab] = useState<'trades' | 'counterfactuals' | 'notifications'>('trades');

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

  return (
    <div>
      {/* Performance Summary Strip */}
      <section className="kv-strip">
        <div className="kv-cell">
          <span className="kv-label">Closed Trades</span>
          <span className="kv-value">{perf.total_trades}</span>
          <span className="kv-sub">
            {perf.wins}W / {perf.losses}L · WR {(perf.win_rate * 100).toFixed(1)}%
          </span>
        </div>
        <div className="kv-cell">
          <span className="kv-label">Net PnL</span>
          <span className={`kv-value ${toNum(perf.total_net_pnl_usdt) >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
            {fmtUsdt(perf.total_net_pnl_usdt, true)}
          </span>
          <span className="kv-sub">
            Fees {fmtUsdt(perf.total_fees_usdt)} · Funding {fmtUsdt(perf.total_funding_usdt, true)}
          </span>
        </div>
        <div className="kv-cell">
          <span className="kv-label">Avg R-Multiple</span>
          <span className={`kv-value ${perf.avg_r_multiple >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
            {fmtSigned(perf.avg_r_multiple, 2, 'R')}
          </span>
          <span className="kv-sub" title={perf.profit_factor_status}>
            PF {fmtProfitFactor(perf.profit_factor, perf.profit_factor_status)}
          </span>
        </div>
        <div className="kv-cell">
          <span className="kv-label">Counterfactuals Persisted</span>
          <span className="kv-value">{snapshot.recent_counterfactuals.length}</span>
          <span className="kv-sub">SQLite post-trade regret ledger</span>
        </div>
      </section>

      <div className="split-2">
        {/* Left: Decision Engine Audit Log */}
        <section className="pane">
          <div className="section-header">
            <h1 className="section-title">
              <FileText size={15} strokeWidth={1.65} />
              Decision Audit Log
            </h1>
            <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
              <input
                type="search"
                className="input"
                placeholder="Filter symbol or reason…"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                style={{ width: 170, height: 28, fontSize: '0.76rem' }}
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
            </div>
          </div>

          <div className="table-wrap pane-scroll" style={{ maxHeight: 620 }}>
            {filteredDecisions.length === 0 ? (
              <div className="empty-state">
                <strong>No decision records match this filter</strong>
                Every WAIT, ENTER, and SHADOW_ENTER decision from Station 08 is logged with its
                exact reason code and structured evidence JSON.
              </div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Time</th>
                    <th>Symbol</th>
                    <th>Action</th>
                    <th>Reason Code</th>
                    <th>Explanation</th>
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
                              className="btn"
                              style={{ height: 22, padding: '0 6px', fontSize: '0.72rem' }}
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
                          <td className="mono" style={{ fontSize: '0.73rem', color: '#b4c6dc' }}>
                            {d.reason_code}
                          </td>
                          <td style={{ fontSize: '0.78rem', color: '#b4c6dc' }}>{d.explanation}</td>
                        </tr>
                        {expanded && (
                          <tr>
                            <td colSpan={5} style={{ background: '#0b1420', padding: '10px 14px' }}>
                              <pre
                                className="mono"
                                style={{
                                  margin: 0,
                                  fontSize: '0.72rem',
                                  color: '#b4c6dc',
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

        {/* Right: Closed Trades / Counterfactual Regret / Structured Notifications */}
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <GitCompare size={15} strokeWidth={1.65} />
              Post-Trade &amp; Counterfactuals
            </h2>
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
                className={`tab-btn ${rightTab === 'counterfactuals' ? 'active' : ''}`}
                onClick={() => setRightTab('counterfactuals')}
              >
                Counterfactuals ({snapshot.recent_counterfactuals.length})
              </button>
              <button
                type="button"
                className={`tab-btn ${rightTab === 'notifications' ? 'active' : ''}`}
                onClick={() => setRightTab('notifications')}
              >
                Reports ({snapshot.recent_notifications.length})
              </button>
            </div>
          </div>

          <div className="table-wrap pane-scroll" style={{ maxHeight: 620 }}>
            {rightTab === 'trades' && (
              snapshot.recent_trades.length === 0 ? (
                <div className="empty-state">
                  <strong>No closed trades yet</strong>
                  Closed trades from both Guardian exits and Exchange-side reconciliation are
                  recorded here with net PnL, fees, R-multiple, and MFE/MAE.
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Closed</th>
                      <th>Symbol</th>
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
                      return (
                        <tr key={t.trade_id}>
                          <td className="mono ink-muted">{fmtTime(t.closed_at)}</td>
                          <td className="mono" style={{ fontWeight: 600 }}>
                            {t.symbol}{' '}
                            <span className={t.side === 'LONG' ? 'ink-emerald' : 'ink-scarlet'}>
                              {t.side[0]}
                            </span>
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

            {rightTab === 'counterfactuals' && (
              snapshot.recent_counterfactuals.length === 0 ? (
                <div className="empty-state">
                  <strong>No counterfactual evaluations saved yet</strong>
                  On every position close, the counterfactual engine compares Actual Net R against
                  TP1-Full, TP2-Full, Trailing-Only, Hold-TP3, and No-Trade, persisting regret R to
                  SQLite.
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Time</th>
                      <th>Symbol</th>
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
                  <strong>No structured SETUP / UPDATE / CLOSE reports yet</strong>
                  Formatted operator notifications are persisted here and mirrored to Telegram when
                  configured.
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
                          color: '#b4c6dc',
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
