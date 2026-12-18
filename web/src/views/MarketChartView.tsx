import React, { useEffect, useState } from 'react';
import { Activity, BookOpen, RefreshCw } from 'lucide-react';
import { CandlestickChart } from '../components/CandlestickChart';
import type {
  ObservatoryEnvelope,
  ObservatorySnapshot,
  SymbolChartPayload,
} from '../types/observatory';
import {
  fmtCompactUsdt,
  fmtPct,
  fmtPrice,
  fmtSigned,
  fmtTime,
  humanizeCode,
  toNum,
  withAuthQuery,
} from '../lib/format';

interface Props {
  snapshot: ObservatorySnapshot;
  selectedSymbol: string;
  onSelectSymbol: (symbol: string) => void;
}

export const MarketChartView: React.FC<Props> = ({
  snapshot,
  selectedSymbol,
  onSelectSymbol,
}) => {
  const [payload, setPayload] = useState<SymbolChartPayload | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const symbols = snapshot.tracked_symbols;

  useEffect(() => {
    if (!selectedSymbol && symbols.length > 0) {
      onSelectSymbol(symbols[0].symbol);
    }
  }, [selectedSymbol, symbols, onSelectSymbol]);

  const fetchChart = async (sym: string, showSpinner: boolean) => {
    if (!sym) return;
    if (showSpinner) setLoading(true);
    try {
      const res = await fetch(withAuthQuery(`/ui/api/market/${encodeURIComponent(sym)}/chart`));
      if (!res.ok) {
        const body = await res.json().catch(() => null);
        throw new Error(body?.error || `HTTP ${res.status}`);
      }
      const env: ObservatoryEnvelope<SymbolChartPayload> = await res.json();
      setPayload(env.data);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to load symbol chart');
    } finally {
      if (showSpinner) setLoading(false);
    }
  };

  useEffect(() => {
    if (!selectedSymbol) return;
    fetchChart(selectedSymbol, true);
    const id = window.setInterval(() => fetchChart(selectedSymbol, false), 2500);
    return () => window.clearInterval(id);
  }, [selectedSymbol]);

  const a = payload?.analysis;
  const bids = payload?.order_book?.bids.slice(0, 10) ?? [];
  const asks = payload?.order_book?.asks.slice(0, 10) ?? [];
  const maxBookQty = Math.max(
    1,
    ...bids.map((b) => toNum(b.quantity)),
    ...asks.map((b) => toNum(b.quantity)),
  );

  return (
    <div>
      {/* Symbol Selector Rail */}
      <div className="symbol-strip" role="tablist" aria-label="Tracked Symbols">
        {symbols.map((s) => (
          <button
            key={s.symbol}
            type="button"
            className={`symbol-chip ${s.symbol === selectedSymbol ? 'active' : ''}`}
            onClick={() => onSelectSymbol(s.symbol)}
          >
            <span style={{ fontWeight: 600 }}>{s.symbol}</span>
            <span>{fmtPrice(s.last_price)}</span>
            {s.has_open_position && <span className="tag emerald">POS</span>}
            {s.quarantined && <span className="tag scarlet">Q</span>}
          </button>
        ))}
        <button
          type="button"
          className="btn"
          style={{ marginLeft: 'auto' }}
          onClick={() => fetchChart(selectedSymbol, true)}
          disabled={loading}
        >
          <RefreshCw size={13} />
          Sync
        </button>
      </div>

      {error && (
        <div className="notice-banner scarlet">
          <span>Unable to load chart for {selectedSymbol}: {error}</span>
          <button type="button" className="btn" onClick={() => fetchChart(selectedSymbol, true)}>
            Retry
          </button>
        </div>
      )}

      {!payload ? (
        <div className="pane-body">
          <div className="skeleton-line" style={{ width: '40%', marginBottom: 12 }} />
          <div className="skeleton-line" style={{ width: '100%', height: 320 }} />
        </div>
      ) : (
        <>
          <div className="split-chart section-band">
            {/* Left: Interactive Canvas OHLCV Chart + Order Book */}
            <div className="pane">
              <CandlestickChart payload={payload} />

              {/* Bottom L2 Order Book + Recent Ticks & Liquidations */}
              <div className="split-2-equal" style={{ borderTop: '1px solid var(--seam)' }}>
                <div className="pane">
                  <div className="section-header" style={{ padding: '8px 14px' }}>
                    <h2 className="section-title" style={{ fontSize: '0.85rem' }}>
                      <BookOpen size={14} strokeWidth={1.65} />
                      L2 Order Book Depth
                    </h2>
                    <span className="mono ink-muted" style={{ fontSize: '0.72rem' }}>
                      Spread {a?.liquidity.spread_bps.toFixed(2)} bps · Imb{' '}
                      {fmtSigned((a?.liquidity.depth_imbalance ?? 0) * 100, 1, '%')}
                    </span>
                  </div>
                  {bids.length === 0 && asks.length === 0 ? (
                    <div className="empty-state">No live order book snapshot cached yet.</div>
                  ) : (
                    <div className="book-grid">
                      <div className="book-col">
                        {bids.map((b, i) => {
                          const w = Math.min(100, (toNum(b.quantity) / maxBookQty) * 100);
                          return (
                            <div key={i} className="book-row">
                              <div
                                className="book-depth-bar"
                                style={{ right: 0, width: `${w}%`, background: 'rgba(46,190,123,0.16)' }}
                              />
                              <span className="ink-emerald" style={{ position: 'relative' }}>
                                {fmtPrice(b.price)}
                              </span>
                              <span style={{ position: 'relative' }}>{toNum(b.quantity).toFixed(3)}</span>
                            </div>
                          );
                        })}
                      </div>
                      <div className="book-col">
                        {asks.map((b, i) => {
                          const w = Math.min(100, (toNum(b.quantity) / maxBookQty) * 100);
                          return (
                            <div key={i} className="book-row">
                              <div
                                className="book-depth-bar"
                                style={{ left: 0, width: `${w}%`, background: 'rgba(232,84,78,0.16)' }}
                              />
                              <span className="ink-scarlet" style={{ position: 'relative' }}>
                                {fmtPrice(b.price)}
                              </span>
                              <span style={{ position: 'relative' }}>{toNum(b.quantity).toFixed(3)}</span>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  )}
                </div>

                <div className="pane">
                  <div className="section-header" style={{ padding: '8px 14px' }}>
                    <h2 className="section-title" style={{ fontSize: '0.85rem' }}>
                      Recent Ticks &amp; Force Liquidations
                    </h2>
                    <span className="mono ink-muted" style={{ fontSize: '0.72rem' }}>
                      {payload.recent_trades.length} ticks · {payload.recent_liquidations.length} liq
                    </span>
                  </div>
                  <div className="table-wrap" style={{ maxHeight: 245, overflowY: 'auto' }}>
                    {payload.recent_trades.length === 0 ? (
                      <div className="empty-state">Waiting for aggregated trade stream…</div>
                    ) : (
                      <table className="data-table">
                        <thead>
                          <tr>
                            <th>Time</th>
                            <th>Side</th>
                            <th className="text-right">Price</th>
                            <th className="text-right">Qty</th>
                          </tr>
                        </thead>
                        <tbody>
                          {payload.recent_trades.slice(-14).reverse().map((t, idx) => (
                            <tr key={`${t.trade_id}-${idx}`}>
                              <td className="mono ink-muted">{fmtTime(t.timestamp)}</td>
                              <td>
                                <span className={t.buyer_is_maker ? 'ink-scarlet' : 'ink-emerald'}>
                                  {t.buyer_is_maker ? 'SELL' : 'BUY'}
                                </span>
                              </td>
                              <td className="mono text-right">{fmtPrice(t.price)}</td>
                              <td className="mono text-right">{toNum(t.quantity).toFixed(3)}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    )}
                  </div>
                </div>
              </div>
            </div>

            {/* Right: Full Quantitative Engine Decomposition */}
            <aside className="pane">
              <div className="section-header">
                <h2 className="section-title">
                  <Activity size={15} strokeWidth={1.65} />
                  Quantitative Decomposition
                </h2>
                {a && (
                  <span className={`tag ${a.prediction.preferred_side === 'LONG' ? 'emerald' : a.prediction.preferred_side === 'SHORT' ? 'scarlet' : 'cobalt'}`}>
                    {a.prediction.preferred_side ?? 'NEUTRAL'} · {humanizeCode(a.regime.regime)}
                  </span>
                )}
              </div>

              {a && (
                <div className="pane-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
                  {/* 1. Bayesian Scenario Distribution */}
                  <div>
                    <div style={{ display: 'flex', justifyContent: 'space-between', marginBottom: 6 }}>
                      <span className="kv-label">Bayesian Scenario Posterior</span>
                      <span className="mono" style={{ fontSize: '0.74rem' }}>
                        Conf {a.prediction.directional_confidence_0_100.toFixed(1)} · Unc{' '}
                        {(a.prediction.uncertainty_score * 100).toFixed(1)}%
                      </span>
                    </div>
                    <div className="bar-track">
                      <div
                        className="bar-seg"
                        style={{
                          width: `${a.prediction.scenarios.bullish_continuation * 100}%`,
                          background: '#2ebe7b',
                        }}
                      />
                      <div
                        className="bar-seg"
                        style={{
                          width: `${a.prediction.scenarios.sideways_consolidation * 100}%`,
                          background: '#4a94ec',
                        }}
                      />
                      <div
                        className="bar-seg"
                        style={{
                          width: `${a.prediction.scenarios.bearish_reversal * 100}%`,
                          background: '#e8544e',
                        }}
                      />
                    </div>
                    <div
                      className="mono"
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        fontSize: '0.72rem',
                        marginTop: 5,
                      }}
                    >
                      <span className="ink-emerald">
                        Bull {(a.prediction.scenarios.bullish_continuation * 100).toFixed(1)}%
                      </span>
                      <span className="ink-cobalt">
                        Side {(a.prediction.scenarios.sideways_consolidation * 100).toFixed(1)}%
                      </span>
                      <span className="ink-scarlet">
                        Bear {(a.prediction.scenarios.bearish_reversal * 100).toFixed(1)}%
                      </span>
                    </div>
                  </div>

                  {/* 2. 3-State HMM Filter */}
                  <div style={{ borderTop: '1px solid var(--seam-subtle)', paddingTop: 12 }}>
                    <div style={{ display: 'flex', justifyContent: 'space-between', marginBottom: 6 }}>
                      <span className="kv-label">3-State HMM Regime Filter</span>
                      <span className="mono ink-muted" style={{ fontSize: '0.72rem' }}>
                        Entropy {a.regime.hmm_probs.state_entropy.toFixed(2)} · Calib ×
                        {a.prediction.calibration_multiplier.toFixed(2)}
                      </span>
                    </div>
                    <div className="bar-track">
                      <div
                        className="bar-seg"
                        style={{ width: `${a.regime.hmm_probs.p_trending * 100}%`, background: '#4a94ec' }}
                      />
                      <div
                        className="bar-seg"
                        style={{ width: `${a.regime.hmm_probs.p_sideways * 100}%`, background: '#849bb6' }}
                      />
                      <div
                        className="bar-seg"
                        style={{ width: `${a.regime.hmm_probs.p_high_vol_shock * 100}%`, background: '#e6a33e' }}
                      />
                    </div>
                    <div className="mono ink-muted" style={{ display: 'flex', justifyContent: 'space-between', fontSize: '0.72rem', marginTop: 4 }}>
                      <span>Trend {(a.regime.hmm_probs.p_trending * 100).toFixed(0)}%</span>
                      <span>Sideways {(a.regime.hmm_probs.p_sideways * 100).toFixed(0)}%</span>
                      <span>Shock {(a.regime.hmm_probs.p_high_vol_shock * 100).toFixed(0)}%</span>
                    </div>
                  </div>

                  {/* 3. Student-t Monte Carlo Quantiles */}
                  <div style={{ borderTop: '1px solid var(--seam-subtle)', paddingTop: 12 }}>
                    <div className="kv-label" style={{ marginBottom: 6 }}>
                      Student-t Price Quantiles (ν = {a.features.student_t_df.toFixed(1)})
                    </div>
                    <div style={{ display: 'grid', gridTemplateColumns: 'repeat(3, 1fr)', gap: 8 }}>
                      <div>
                        <div className="kv-sub">q10 Downside</div>
                        <div className="mono ink-scarlet">{fmtPrice(a.prediction.price_q10)}</div>
                      </div>
                      <div>
                        <div className="kv-sub">q50 Median</div>
                        <div className="mono">{fmtPrice(a.prediction.price_q50)}</div>
                      </div>
                      <div>
                        <div className="kv-sub">q90 Upside</div>
                        <div className="mono ink-emerald">{fmtPrice(a.prediction.price_q90)}</div>
                      </div>
                    </div>
                  </div>

                  {/* 4. Shared Quantitative Features Grid */}
                  <div style={{ borderTop: '1px solid var(--seam-subtle)', paddingTop: 12 }}>
                    <div className="kv-label" style={{ marginBottom: 8 }}>
                      Shared Quantitative Features
                    </div>
                    <div
                      className="mono"
                      style={{
                        display: 'grid',
                        gridTemplateColumns: '1fr 1fr',
                        gap: '6px 14px',
                        fontSize: '0.76rem',
                      }}
                    >
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Kalman Z</span>
                        <span>{fmtSigned(a.features.z_score_from_kalman, 2, 'σ')}</span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Hurst H</span>
                        <span>{a.features.hurst_exponent.toFixed(3)}</span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">ADX / RVOL</span>
                        <span>
                          {a.features.adx.toFixed(1)} / {a.features.relative_volume_rvol.toFixed(2)}×
                        </span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">ATR % / Pct</span>
                        <span>
                          {(a.features.atr_pct * 100).toFixed(2)}% / {(a.features.atr_percentile * 100).toFixed(0)}p
                        </span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">GARCH / YZ</span>
                        <span>
                          {(a.features.garch_volatility * 100).toFixed(2)}% / {(a.features.yang_zhang_volatility * 100).toFixed(2)}%
                        </span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">OU Half-Life</span>
                        <span>
                          {a.features.ou_half_life_bars ? `${a.features.ou_half_life_bars.toFixed(1)} bars` : 'None'}
                        </span>
                      </div>
                    </div>
                  </div>

                  {/* 5. Structure & Order Flow */}
                  <div style={{ borderTop: '1px solid var(--seam-subtle)', paddingTop: 12 }}>
                    <div className="kv-label" style={{ marginBottom: 6 }}>
                      Market Structure &amp; Order Flow
                    </div>
                    <div style={{ display: 'flex', gap: 5, flexWrap: 'wrap', marginBottom: 8 }}>
                      <span className="tag cobalt">{humanizeCode(a.structure.bias)}</span>
                      {a.structure.bos_bullish && <span className="tag emerald">BOS Bull</span>}
                      {a.structure.bos_bearish && <span className="tag scarlet">BOS Bear</span>}
                      {a.structure.choch_bullish && <span className="tag emerald">CHoCH Bull</span>}
                      {a.structure.choch_bearish && <span className="tag scarlet">CHoCH Bear</span>}
                      {a.structure.bull_trap_detected && <span className="tag amber">Bull Trap</span>}
                      {a.structure.bear_trap_detected && <span className="tag amber">Bear Trap</span>}
                      {a.order_flow.absorption_detected && <span className="tag cobalt">Absorption</span>}
                    </div>
                    <div
                      className="mono"
                      style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: '5px 14px', fontSize: '0.75rem' }}
                    >
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">CVD</span>
                        <span>{fmtSigned(a.order_flow.cvd, 1)}</span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">OFI / Agg</span>
                        <span>
                          {fmtSigned(a.order_flow.ofi, 2)} / {fmtSigned(a.order_flow.aggression_imbalance, 2)}
                        </span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Microprice</span>
                        <span>{fmtPrice(a.order_flow.microprice)}</span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Slip $10k</span>
                        <span>{a.liquidity.estimated_slippage_bps_10k.toFixed(1)} bps</span>
                      </div>
                    </div>
                  </div>

                  {/* 6. Contextual Derivatives & Hawkes Cascade */}
                  <div style={{ borderTop: '1px solid var(--seam-subtle)', paddingTop: 12 }}>
                    <div style={{ display: 'flex', justifyContent: 'space-between', marginBottom: 6 }}>
                      <span className="kv-label">Contextual Derivatives</span>
                      <span className="tag cobalt">{humanizeCode(a.derivatives.driver)}</span>
                    </div>
                    <div style={{ fontSize: '0.76rem', color: '#b4c6dc', marginBottom: 8 }}>
                      {a.derivatives.explanation}
                    </div>
                    <div
                      className="mono"
                      style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: '5px 14px', fontSize: '0.75rem' }}
                    >
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">OI Delta</span>
                        <span>{fmtPct(a.derivatives.oi_delta_pct, 2, true)}</span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Funding</span>
                        <span>{fmtSigned(a.derivatives.funding_rate_bps, 2, ' bps')}</span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Squeeze S/L</span>
                        <span>
                          {a.derivatives.short_squeeze_score.toFixed(0)} / {a.derivatives.long_squeeze_score.toFixed(0)}
                        </span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Hawkes B/S</span>
                        <span>
                          {a.derivatives.hawkes_buy_liq_intensity.toFixed(2)} / {a.derivatives.hawkes_sell_liq_intensity.toFixed(2)}
                        </span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Liq Vol B/S</span>
                        <span>
                          {fmtCompactUsdt(a.derivatives.recent_liq_buy_usdt)} / {fmtCompactUsdt(a.derivatives.recent_liq_sell_usdt)}
                        </span>
                      </div>
                      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                        <span className="ink-muted">Basis</span>
                        <span>{fmtSigned(a.derivatives.basis_bps, 1, ' bps')}</span>
                      </div>
                    </div>
                  </div>
                </div>
              )}
            </aside>
          </div>
        </>
      )}
    </div>
  );
};
