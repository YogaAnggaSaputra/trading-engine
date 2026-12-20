import React from 'react';
import { ShieldCheck, Wrench } from 'lucide-react';
import type { LifecycleStage, ObservatorySnapshot } from '../types/observatory';
import { InfoTip } from '../components/InfoTip';
import { MeterBar } from '../components/MeterBar';
import { PriceLadder } from '../components/PriceLadder';
import {
  fmtDuration,
  fmtPrice,
  fmtSigned,
  fmtTime,
  fmtUsdt,
  humanizeCode,
  toNum,
} from '../lib/format';
import {
  fmtCountdown,
  tr,
  translateLifecycleStage,
  type Lang,
} from '../lib/i18n';

const FSM_STAGES: LifecycleStage[] = [
  'pre_entry',
  'entry_timing',
  'execution',
  'post_entry',
  'pre_tp',
  'at_tp',
  'post_tp',
  'pre_sl',
  'exit',
  'post_exit',
  'post_trade',
];

interface Props {
  snapshot: ObservatorySnapshot;
  onInspectMarket: (symbol: string) => void;
  lang: Lang;
}

export const PositionsOrdersView: React.FC<Props> = ({ snapshot, onInspectMarket, lang }) => {
  const positions = snapshot.active_positions;
  const liveMeta = snapshot.position_live_meta ?? {};
  const recon = snapshot.last_reconciliation;

  return (
    <div>
      {/* Active Positions & 11-Stage Lifecycle Guardian */}
      <section className="section-band">
        <div className="section-header">
          <h1 className="section-title">
            <ShieldCheck size={16} strokeWidth={1.65} />
            {tr(lang, 'Posisi Aktif & Lifecycle Guardian', 'Active Positions & Lifecycle Guardian')}
          </h1>
          <span className="mono ink-muted" style={{ fontSize: '0.78rem' }}>
            {positions.length} {tr(lang, 'terbuka', 'open')} · uPnL{' '}
            <span className={toNum(snapshot.portfolio.total_unrealized_pnl) >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
              {fmtUsdt(snapshot.portfolio.total_unrealized_pnl, true)}
            </span>{' '}
            · {tr(lang, 'Eksposur', 'Exposure')} {snapshot.portfolio.exposure_pct_of_equity}%
          </span>
        </div>

        {positions.length === 0 ? (
          <div className="empty-state">
            <strong>{tr(lang, 'Tidak ada posisi aktif sekarang', 'No open positions right now')}</strong>
            {tr(
              lang,
              'Setiap posisi yang dibuka otomatis dilengkapi Hard Stop Loss di server Binance (hanya boleh makin ketat, tidak pernah dilebarkan) dan exit reduce-only wajib.',
              'The engine enforces Hard Stop Loss invariance (monotonically tightening, never widening) and mandatory reduce-only exits on every position.',
            )}
          </div>
        ) : (
          <div>
            {positions.map((pos) => {
              const currentIdx = FSM_STAGES.findIndex((s) => s === pos.stage);
              const meta = liveMeta[pos.symbol];
              const stageInfo = translateLifecycleStage(pos.stage, lang);
              const thesisTone =
                pos.thesis.current_health === 'intact'
                  ? 'emerald'
                  : pos.thesis.current_health === 'weakening'
                    ? 'amber'
                    : 'scarlet';
              const upnl = meta ? toNum(meta.unrealized_pnl_usdt) : 0;
              const roe = meta ? toNum(meta.unrealized_roe_pct) : 0;
              const ur = meta ? toNum(meta.unrealized_r) : 0;
              return (
                <div
                  key={pos.position_id}
                  style={{ padding: '16px 18px', borderBottom: '1px solid var(--seam)' }}
                >
                  <div className="pos-head-row">
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                      <span className="mono" style={{ fontSize: '1.06rem', fontWeight: 700 }}>
                        {pos.symbol}
                      </span>
                      <span className={`tag ${pos.side === 'LONG' ? 'emerald' : 'scarlet'}`}>
                        {pos.side} {pos.leverage}x
                      </span>
                      <span className="tag cobalt mono">{pos.strategy_id}</span>
                      <span className={`tag ${thesisTone}`}>
                        {tr(lang, 'Tesis', 'Thesis')}: {humanizeCode(pos.thesis.current_health)}
                      </span>
                      {pos.tp1_hit && <span className="tag emerald">TP1 Hit</span>}
                      {pos.tp2_hit && <span className="tag emerald">TP2 Hit</span>}
                      {pos.windfall_harvested && <span className="tag amber">Windfall</span>}
                    </div>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                      {meta && (
                        <span
                          className={`mono ${upnl >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}
                          style={{ fontWeight: 700, fontSize: '0.96rem' }}
                        >
                          {fmtUsdt(upnl, true)} ({fmtSigned(roe, 1, '%')} · {fmtSigned(ur, 2, 'R')})
                        </span>
                      )}
                      <button
                        type="button"
                        className="btn"
                        onClick={() => onInspectMarket(pos.symbol)}
                      >
                        {tr(lang, 'Buka Chart & SL/TP', 'Inspect Chart & SL/TP')}
                      </button>
                    </div>
                  </div>

                  {/* Visual Price Ladder (Hard SL <-> Active SL/BE <-> Entry <-> Live Mark <-> TP1/TP2) */}
                  <PriceLadder pos={pos} meta={meta} lang={lang} />

                  {/* Scrollable Human-Readable 11-Stage Lifecycle FSM Strip */}
                  <div className="fsm-scroll-wrap">
                    <div className="fsm-strip" aria-label="11-stage position lifecycle">
                      {FSM_STAGES.map((st, idx) => {
                        const info = translateLifecycleStage(st, lang);
                        return (
                          <div
                            key={st}
                            className={`fsm-cell ${
                              idx === currentIdx ? 'current' : idx < currentIdx ? 'passed' : ''
                            }`}
                            title={info.desc}
                          >
                            {info.short}
                          </div>
                        );
                      })}
                    </div>
                  </div>
                  <div style={{ fontSize: '0.76rem', color: 'var(--ink-secondary)', marginBottom: 10 }}>
                    <strong>{tr(lang, 'Tahap Sekarang', 'Current Stage')}:</strong> {stageInfo.short} — {stageInfo.desc}
                  </div>

                  {/* Complete Per-Position Live Telemetry Grid */}
                  <div className="grid-auto-4 mono" style={{ fontSize: '0.78rem', marginTop: 10 }}>
                    <div>
                      <div className="kv-label">{tr(lang, 'Entry / Sisa Qty', 'Entry / Qty Rem')}</div>
                      <div>
                        {fmtPrice(pos.entry_price)} · {pos.remaining_quantity}/{pos.quantity}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">
                        {tr(lang, 'Hard SL (Mutlak)', 'Hard SL (Immutable)')}
                        <InfoTip tipKey="hard_sl" lang={lang} />
                      </div>
                      <div className="ink-scarlet">{fmtPrice(pos.hard_sl)}</div>
                    </div>
                    <div>
                      <div className="kv-label">{tr(lang, 'SL Aktif (BE/Trail)', 'Active SL (BE/Trail)')}</div>
                      <div className="ink-amber">{fmtPrice(pos.active_sl)}</div>
                    </div>
                    <div>
                      <div className="kv-label">TP1 / TP2 / TP3</div>
                      <div className="ink-emerald">
                        {fmtPrice(pos.tp_plan.tp1_price)} · {fmtPrice(pos.tp_plan.tp2_price)} ·{' '}
                        {fmtPrice(pos.tp_plan.tp3_price)}
                      </div>
                    </div>
                    {meta && (
                      <>
                        <div>
                          <div className="kv-label">{tr(lang, 'Notional / Margin', 'Notional / Margin')}</div>
                          <div>
                            {fmtUsdt(meta.notional_usdt)} / {fmtUsdt(meta.margin_used_usdt)}
                          </div>
                        </div>
                        <div>
                          <div className="kv-label">
                            {tr(lang, 'Est. Likuidasi', 'Est. Liquidation')}
                            <InfoTip tipKey="liquidation" lang={lang} />
                          </div>
                          <div className="ink-amber">
                            {fmtPrice(meta.estimated_liquidation_price)} ({meta.liquidation_distance_pct}%)
                          </div>
                        </div>
                        <div>
                          <div className="kv-label">
                            {tr(lang, 'Funding Berikutnya', 'Next Funding')}
                            <InfoTip tipKey="funding" lang={lang} />
                          </div>
                          <div>
                            {fmtCountdown(meta.next_funding_time, lang)} · Est {fmtUsdt(meta.estimated_next_funding_usdt, true)}
                          </div>
                        </div>
                        <div>
                          <div className="kv-label">{tr(lang, 'Proteksi Exchange', 'Exchange Orders')}</div>
                          <div style={{ fontSize: '0.72rem' }}>
                            SL: <span className={pos.exchange_sl_order_id ? 'ink-emerald' : 'ink-scarlet'}>{pos.exchange_sl_order_id ? 'AKTIF' : 'NONE'}</span>
                            {' · '}
                            TP1:{' '}
                            <span
                              className={
                                pos.tp_unprotected
                                  ? 'ink-scarlet'
                                  : pos.exchange_tp1_order_id
                                    ? 'ink-emerald'
                                    : 'ink-amber'
                              }
                            >
                              {pos.tp_unprotected
                                ? 'UNPROTECTED!'
                                : pos.exchange_tp1_order_id
                                  ? 'RESTING'
                                  : pos.tp1_exchange_status === 'internal_only'
                                    ? 'INTERNAL'
                                    : '—'}
                            </span>
                            {' · '}
                            WTP: <span className={pos.exchange_tp_ceiling_order_id ? 'ink-cobalt' : 'ink-muted'}>{pos.exchange_tp_ceiling_order_id ? 'AKTIF' : '—'}</span>
                          </div>
                        </div>
                      </>
                    )}
                    <div>
                      <div className="kv-label">MFE / MAE (R)</div>
                      <div>
                        <span className="ink-emerald">{fmtSigned(pos.mfe_r, 2, 'R')}</span> /{' '}
                        <span className="ink-scarlet">{fmtSigned(pos.mae_r, 2, 'R')}</span>
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">{tr(lang, 'Realized / Fee / Funding', 'Realized / Fees / Fund')}</div>
                      <div>
                        {fmtUsdt(pos.realized_pnl, true)} / {fmtUsdt(pos.fees_paid)} / {fmtUsdt(pos.funding_paid)}
                      </div>
                    </div>
                  </div>

                  {/* Hold Time vs max_hold_secs progress meter */}
                  {meta && meta.hold_max_secs > 0 && (
                    <div style={{ marginTop: 10, maxWidth: 420 }}>
                      <MeterBar
                        label={tr(lang, 'Durasi Hold (Batas Time-Based Exit)', 'Hold Duration (Time-Based Exit Cap)')}
                        value={meta.hold_elapsed_secs}
                        max={meta.hold_max_secs}
                        rightText={`${fmtDuration(meta.hold_elapsed_secs)} / ${fmtDuration(meta.hold_max_secs)}`}
                        compact
                      />
                    </div>
                  )}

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
                <div className="grid-auto-3 mono" style={{ fontSize: '0.78rem' }}>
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
