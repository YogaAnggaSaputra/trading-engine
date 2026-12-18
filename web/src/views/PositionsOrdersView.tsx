import React from 'react';
import { ShieldCheck, Wrench } from 'lucide-react';
import type { LifecycleStage, ObservatorySnapshot } from '../types/observatory';
import {
  fmtPrice,
  fmtSigned,
  fmtTime,
  fmtUsdt,
  humanizeCode,
  toNum,
} from '../lib/format';

const FSM_STAGES: Array<{ id: LifecycleStage; short: string }> = [
  { id: 'pre_entry', short: 'PRE_ENT' },
  { id: 'entry_timing', short: 'TIMING' },
  { id: 'execution', short: 'EXEC' },
  { id: 'post_entry', short: 'POST_ENT' },
  { id: 'pre_tp', short: 'PRE_TP' },
  { id: 'at_tp', short: 'AT_TP' },
  { id: 'post_tp', short: 'POST_TP' },
  { id: 'pre_sl', short: 'PRE_SL' },
  { id: 'exit', short: 'EXIT' },
  { id: 'post_exit', short: 'POST_EX' },
  { id: 'post_trade', short: 'LEARN' },
];

interface Props {
  snapshot: ObservatorySnapshot;
  onInspectMarket: (symbol: string) => void;
}

export const PositionsOrdersView: React.FC<Props> = ({ snapshot, onInspectMarket }) => {
  const positions = snapshot.active_positions;
  const recon = snapshot.last_reconciliation;

  return (
    <div>
      {/* Active Positions & 11-Stage Lifecycle Guardian */}
      <section className="section-band">
        <div className="section-header">
          <h1 className="section-title">
            <ShieldCheck size={16} strokeWidth={1.65} />
            Active Positions &amp; 11-Stage Lifecycle Guardian
          </h1>
          <span className="mono ink-muted" style={{ fontSize: '0.78rem' }}>
            {positions.length} open · Unrealized{' '}
            <span className={toNum(snapshot.portfolio.total_unrealized_pnl) >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
              {fmtUsdt(snapshot.portfolio.total_unrealized_pnl, true)}
            </span>{' '}
            · Exposure {snapshot.portfolio.exposure_pct_of_equity}%
          </span>
        </div>

        {positions.length === 0 ? (
          <div className="empty-state">
            <strong>No open positions right now</strong>
            The engine enforces Hard Stop Loss invariance (monotonically tightening, never widening)
            and mandatory reduce-only exits on every position opened by Station 10.
          </div>
        ) : (
          <div>
            {positions.map((pos) => {
              const currentIdx = FSM_STAGES.findIndex((s) => s.id === pos.stage);
              const thesisTone =
                pos.thesis.current_health === 'intact'
                  ? 'emerald'
                  : pos.thesis.current_health === 'weakening'
                    ? 'amber'
                    : 'scarlet';
              return (
                <div
                  key={pos.position_id}
                  style={{ padding: '16px 18px', borderBottom: '1px solid var(--seam)' }}
                >
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: 12,
                      flexWrap: 'wrap',
                    }}
                  >
                    <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                      <span className="mono" style={{ fontSize: '1.05rem', fontWeight: 700 }}>
                        {pos.symbol}
                      </span>
                      <span className={`tag ${pos.side === 'LONG' ? 'emerald' : 'scarlet'}`}>
                        {pos.side} {pos.leverage}x
                      </span>
                      <span className="tag cobalt mono">{pos.strategy_id}</span>
                      <span className={`tag ${thesisTone}`}>
                        Thesis: {humanizeCode(pos.thesis.current_health)}
                      </span>
                      {pos.tp1_hit && <span className="tag emerald">TP1 Hit</span>}
                      {pos.tp2_hit && <span className="tag emerald">TP2 Hit</span>}
                      {pos.windfall_harvested && <span className="tag amber">Windfall</span>}
                    </div>
                    <button
                      type="button"
                      className="btn"
                      onClick={() => onInspectMarket(pos.symbol)}
                    >
                      Inspect Chart &amp; SL/TP Lines
                    </button>
                  </div>

                  {/* 11-Stage Lifecycle FSM Strip */}
                  <div className="fsm-strip" aria-label="11-stage position lifecycle">
                    {FSM_STAGES.map((st, idx) => (
                      <div
                        key={st.id}
                        className={`fsm-cell ${
                          idx === currentIdx ? 'current' : idx < currentIdx ? 'passed' : ''
                        }`}
                      >
                        {st.short}
                      </div>
                    ))}
                  </div>

                  <div
                    className="mono"
                    style={{
                      display: 'grid',
                      gridTemplateColumns: 'repeat(auto-fit, minmax(150px, 1fr))',
                      gap: 12,
                      fontSize: '0.78rem',
                      marginTop: 10,
                    }}
                  >
                    <div>
                      <div className="kv-label">Entry / Qty Rem</div>
                      <div>
                        {fmtPrice(pos.entry_price)} · {pos.remaining_quantity}/{pos.quantity}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Hard SL (Immutable Floor)</div>
                      <div className="ink-scarlet">{fmtPrice(pos.hard_sl)}</div>
                    </div>
                    <div>
                      <div className="kv-label">Active SL (Trailing/BE)</div>
                      <div className="ink-amber">{fmtPrice(pos.active_sl)}</div>
                    </div>
                    <div>
                      <div className="kv-label">TP1 / TP2 / TP3</div>
                      <div className="ink-emerald">
                        {fmtPrice(pos.tp_plan.tp1_price)} · {fmtPrice(pos.tp_plan.tp2_price)} ·{' '}
                        {fmtPrice(pos.tp_plan.tp3_price)}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">MFE / MAE (R)</div>
                      <div>
                        <span className="ink-emerald">{fmtSigned(pos.mfe_r, 2, 'R')}</span> /{' '}
                        <span className="ink-scarlet">{fmtSigned(pos.mae_r, 2, 'R')}</span>
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Realized / Fees</div>
                      <div>
                        {fmtUsdt(pos.realized_pnl, true)} / {fmtUsdt(pos.fees_paid)}
                      </div>
                    </div>
                  </div>

                  {pos.thesis.invalidation_reasons.length > 0 && (
                    <div className="ink-amber" style={{ fontSize: '0.76rem', marginTop: 8 }}>
                      Thesis Alerts: {pos.thesis.invalidation_reasons.join(' · ')}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>

      {/* Bottom Split: Persisted Orders Ledger + Reconciliation & Self-Healing */}
      <div className="split-2">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">Persisted Order Ledger</h2>
            <span className="mono ink-muted" style={{ fontSize: '0.75rem' }}>
              {snapshot.recent_orders.length} recent · All exits reduce-only
            </span>
          </div>
          <div className="table-wrap pane-scroll">
            {snapshot.recent_orders.length === 0 ? (
              <div className="empty-state">
                <strong>No orders recorded in SQLite yet</strong>
                Every entry, Hard SL, trailing stop replacement, and reduce-only partial/final exit
                is persisted with deterministic SHA-256 clientOrderId idempotency.
              </div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Time</th>
                    <th>Symbol</th>
                    <th>Type</th>
                    <th>Side</th>
                    <th className="text-right">Qty / Fill</th>
                    <th className="text-right">Price / Stop</th>
                    <th>Status</th>
                  </tr>
                </thead>
                <tbody>
                  {snapshot.recent_orders.map((o) => (
                    <tr key={o.client_order_id}>
                      <td className="mono ink-muted">{fmtTime(o.created_at)}</td>
                      <td className="mono" style={{ fontWeight: 600 }}>
                        {o.symbol}
                      </td>
                      <td className="mono" style={{ fontSize: '0.74rem' }}>
                        {o.order_type}
                        {o.reduce_only && (
                          <span className="tag cobalt" style={{ marginLeft: 5 }}>
                            RO
                          </span>
                        )}
                      </td>
                      <td className={o.side === 'BUY' ? 'ink-emerald' : 'ink-scarlet'}>{o.side}</td>
                      <td className="mono text-right">
                        {o.filled_quantity}/{o.quantity}
                      </td>
                      <td className="mono text-right">
                        {o.avg_fill_price
                          ? fmtPrice(o.avg_fill_price)
                          : o.stop_price
                            ? `SL ${fmtPrice(o.stop_price)}`
                            : fmtPrice(o.price)}
                      </td>
                      <td>
                        <span
                          className={`tag mono ${
                            o.status === 'FILLED'
                              ? 'emerald'
                              : o.status === 'REJECTED' || o.status === 'CANCELED'
                                ? 'scarlet'
                                : 'cobalt'
                          }`}
                        >
                          {o.status}
                        </span>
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
              <Wrench size={15} strokeWidth={1.65} />
              Reconciliation &amp; Self-Healing
            </h2>
            {recon && (
              <span className={`tag ${recon.reconciled ? 'emerald' : 'amber'}`}>
                {recon.reconciled ? 'Synchronized' : 'Mismatch Fixed'} · {fmtTime(recon.executed_at)}
              </span>
            )}
          </div>

          <div className="pane-body" style={{ borderBottom: '1px solid var(--seam)' }}>
            {recon ? (
              <>
                <div
                  className="mono"
                  style={{ display: 'grid', gridTemplateColumns: 'repeat(3, 1fr)', gap: 10, fontSize: '0.78rem' }}
                >
                  <div>
                    <div className="kv-label">Local / Exchange</div>
                    <div>
                      {recon.local_positions_loaded} / {recon.exchange_positions_found}
                    </div>
                  </div>
                  <div>
                    <div className="kv-label">SL Restored</div>
                    <div className={recon.missing_sl_restored > 0 ? 'ink-amber' : ''}>
                      {recon.missing_sl_restored}
                    </div>
                  </div>
                  <div>
                    <div className="kv-label">Exchange Closes</div>
                    <div>{recon.stale_local_positions_closed}</div>
                  </div>
                  <div>
                    <div className="kv-label">Qty Fixed</div>
                    <div>{recon.quantity_mismatches_fixed}</div>
                  </div>
                  <div>
                    <div className="kv-label">Orphans Adopted</div>
                    <div>{recon.orphan_exchange_positions_adopted}</div>
                  </div>
                  <div>
                    <div className="kv-label">Dup Orders Canceled</div>
                    <div>{recon.duplicate_orders_canceled}</div>
                  </div>
                </div>
                {recon.actions.length > 0 && (
                  <ul
                    style={{
                      margin: '10px 0 0',
                      paddingLeft: 18,
                      fontSize: '0.76rem',
                      color: '#b4c6dc',
                    }}
                  >
                    {recon.actions.map((act, i) => (
                      <li key={i}>{act}</li>
                    ))}
                  </ul>
                )}
              </>
            ) : (
              <div className="ink-muted" style={{ fontSize: '0.82rem' }}>
                Waiting for first exchange-vs-local reconciliation run.
              </div>
            )}
          </div>

          <div className="section-header">
            <h2 className="section-title" style={{ fontSize: '0.88rem' }}>
              Self-Healing Action Log
            </h2>
            <span className="mono ink-muted" style={{ fontSize: '0.72rem' }}>
              {snapshot.recent_healing.length} actions
            </span>
          </div>
          <div className="pane-scroll" style={{ maxHeight: 280 }}>
            {snapshot.recent_healing.length === 0 ? (
              <div className="empty-state">
                <strong>No self-healing interventions required</strong>
                Clock drift, WS stale reconnects, SL rejection fallbacks, and exchange outages are
                logged here when automatically remediated.
              </div>
            ) : (
              snapshot.recent_healing.map((h, i) => (
                <div key={i} className="feed-item">
                  <span className="mono ink-muted">{fmtTime(h.at)}</span>
                  <span className={`tag ${h.resolved ? 'emerald' : 'scarlet'}`}>
                    {humanizeCode(h.resulting_mode)}
                  </span>
                  <div>
                    <div className="feed-title">{h.trigger}</div>
                    <div className="feed-detail">{h.action_taken}</div>
                  </div>
                </div>
              ))
            )}
          </div>
        </section>
      </div>
    </div>
  );
};
