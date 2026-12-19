import React, { useMemo, useState } from 'react';
import { ArrowRight, Filter, Layers, Radio, Trophy } from 'lucide-react';
import {
  PIPELINE_STATIONS,
  PipelineTransitMap,
  type StationId,
} from '../components/PipelineTransitMap';
import type {
  CandidatePipelineTrace,
  ObservatorySnapshot,
} from '../types/observatory';
import {
  fmtCompactUsdt,
  fmtPct,
  fmtPrice,
  fmtSigned,
  fmtTime,
  humanizeCode,
} from '../lib/format';
import { tr, translateReasonCode, type Lang } from '../lib/i18n';

interface Props {
  snapshot: ObservatorySnapshot;
  onInspectMarket: (symbol: string) => void;
  lang: Lang;
}

type LeftTab = 'evaluations' | 'ranked' | 'broad' | 'watchlist' | 'cycles';

function stageTone(stage: string): 'emerald' | 'amber' | 'scarlet' | 'cobalt' {
  if (stage === 'entered' || stage === 'shadow') return 'emerald';
  if (stage === 'timing' || stage === 'decision') return 'amber';
  if (stage === 'risk' || stage === 'freshness' || stage === 'execution') return 'scarlet';
  return 'cobalt';
}

export const PipelineLiveView: React.FC<Props> = ({ snapshot, onInspectMarket, lang }) => {
  const [selectedStation, setSelectedStation] = useState<StationId>('s01_broad');
  const [leftTab, setLeftTab] = useState<LeftTab>('evaluations');
  const [selectedSymbol, setSelectedSymbol] = useState<string | null>(null);
  const [showSvgOnMobile, setShowSvgOnMobile] = useState(false);

  const cycle = snapshot.latest_cycle;
  const funnel = cycle?.funnel ?? null;
  const evals = cycle?.evaluations ?? [];

  const mobileFunnelSteps = useMemo(() => {
    const total = Math.max(funnel?.total_tickers_fetched ?? 0, 1);
    const entered = (cycle?.entries_executed ?? 0) + (cycle?.shadow_signals ?? 0);
    return [
      { id: 's01_broad' as StationId, code: '01', name: tr(lang, 'Universe Futures', 'Futures Universe'), count: funnel?.total_tickers_fetched ?? 0, pct: 100, tone: 'cobalt' },
      { id: 's02_hygiene' as StationId, code: '02', name: tr(lang, 'Filter Kebersihan & Tier', 'Hygiene & Tier Filter'), count: funnel?.candidates_selected ?? 0, pct: ((funnel?.candidates_selected ?? 0) / total) * 100, tone: 'cobalt' },
      { id: 's04_quant' as StationId, code: '04', name: tr(lang, 'Analisa Quant Mendalam', 'Deep Quant Pool'), count: funnel?.deep_pool_count ?? 0, pct: ((funnel?.deep_pool_count ?? 0) / total) * 100, tone: 'cobalt' },
      { id: 's05_rank' as StationId, code: '05', name: tr(lang, 'Peringkat Peluang', 'Opportunity Ranking'), count: funnel?.ranked_opportunities ?? 0, pct: ((funnel?.ranked_opportunities ?? 0) / total) * 100, tone: 'cobalt' },
      { id: 's07_timing' as StationId, code: '07', name: tr(lang, 'Evaluasi Timing & Watchlist', 'Evaluated & Watchlist'), count: evals.length, pct: (evals.length / total) * 100, tone: 'amber' },
      { id: 's08_decision' as StationId, code: '08', name: tr(lang, 'Sinyal Lolos Entry', 'Signals Passed'), count: entered, pct: (entered / total) * 100, tone: entered > 0 ? 'emerald' : 'amber' },
      { id: 's10_exec' as StationId, code: '10', name: tr(lang, 'Posisi Aktif Guardian', 'Active Guardian Positions'), count: snapshot.active_positions.length, pct: snapshot.active_positions.length > 0 ? 100 : 0, tone: 'emerald' },
    ];
  }, [cycle?.entries_executed, cycle?.shadow_signals, evals.length, funnel, lang, snapshot.active_positions.length]);

  const selectedCandidate: CandidatePipelineTrace | null = useMemo(() => {
    if (!selectedSymbol) return null;
    return evals.find((e) => e.symbol === selectedSymbol) ?? null;
  }, [evals, selectedSymbol]);

  const stationMeta =
    PIPELINE_STATIONS.find((s) => s.id === selectedStation) ?? PIPELINE_STATIONS[0];

  const handleStationClick = (id: StationId) => {
    setSelectedStation(id);
    setSelectedSymbol(null);
    if (id === 's01_broad' || id === 's02_hygiene' || id === 's03_breadth') {
      setLeftTab('broad');
    } else if (id === 's04_quant' || id === 's05_rank') {
      setLeftTab('ranked');
    } else {
      setLeftTab('evaluations');
    }
  };

  return (
    <div>
      {/* Section 1: Signature 10-Station Live Pipeline Transit Map */}
      <section className="section-band">
        <div className="section-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
            <h1 className="section-title">
              {tr(lang, 'Alur Pemindaian Otonom (10 Stasiun)', 'Autonomous Pipeline Transit')}
            </h1>
            {cycle ? (
              <span className="tag cobalt mono">
                {tr(lang, 'Siklus', 'Cycle')} #{cycle.cycle_id} · {cycle.duration_ms}ms · {fmtTime(cycle.started_at)}
              </span>
            ) : (
              <span className="tag amber">{tr(lang, 'Menunggu siklus scan pertama', 'Waiting for first scan cycle')}</span>
            )}
            {cycle?.paused_by_resource_guardian && (
              <span className="tag scarlet">{tr(lang, 'Dijeda Resource Guardian', 'Paused by Resource Guardian')}</span>
            )}
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <button
              type="button"
              className="btn btn-sm mobile-only-btn"
              onClick={() => setShowSvgOnMobile((v) => !v)}
            >
              {showSvgOnMobile
                ? tr(lang, 'Tampilan Ringkas HP', 'Compact Mobile Funnel')
                : tr(lang, 'Lihat Peta SVG', 'Show Full SVG Map')}
            </button>
            <span className="tag mono">
              WS Fast-Path: {snapshot.ws_fast_path_wakeups}
            </span>
            <span className="tag mono">
              {tr(lang, 'Pair Terpantau', 'Tracked')}: {snapshot.tracked_symbols.length}
            </span>
          </div>
        </div>

        {/* Mobile-First Vertical Funnel Stepper (< 900px unless user toggles full SVG) */}
        <div className={`mobile-funnel-wrap ${showSvgOnMobile ? 'hidden-mobile' : ''}`}>
          {mobileFunnelSteps.map((step) => (
            <button
              key={step.id}
              type="button"
              className={`mobile-funnel-row ${selectedStation === step.id ? 'active' : ''}`}
              onClick={() => handleStationClick(step.id)}
            >
              <span className="mf-code mono">{step.code}</span>
              <div className="mf-mid">
                <div className="mf-name">{step.name}</div>
                <div className="mf-bar-track">
                  <div
                    className={`mf-bar-fill ${step.tone}`}
                    style={{ width: `${Math.max(step.pct, step.count > 0 ? 4 : 0)}%` }}
                  />
                </div>
              </div>
              <span className="mf-count mono">{step.count}</span>
            </button>
          ))}
        </div>

        <div className={`transit-desktop-wrap ${showSvgOnMobile ? 'force-show-mobile' : ''}`}>
          <PipelineTransitMap
            snapshot={snapshot}
            selectedStation={selectedStation}
            onSelectStation={handleStationClick}
            selectedCandidate={selectedCandidate}
            onClearCandidate={() => setSelectedSymbol(null)}
          />
        </div>

        {/* Compact Funnel Telemetry Strip */}
        <div className="kv-strip">
          <div className="kv-cell">
            <span className="kv-label">01 Universe Scanned</span>
            <span className="kv-value">{funnel?.total_tickers_fetched ?? 0}</span>
            <span className="kv-sub">
              {funnel
                ? `${funnel.excluded_stable_or_fiat} stable · ${funnel.excluded_unaffordable_notional} unaffordable · ${funnel.excluded_blowoff} blowoff`
                : 'Binance 24h futures tickers'}
            </span>
          </div>
          <div className="kv-cell">
            <span className="kv-label">02–03 Broad &amp; Breadth</span>
            <span className="kv-value">{funnel?.candidates_selected ?? 0}</span>
            <span className="kv-sub">
              {funnel
                ? `${funnel.breadth.advancing_pct.toFixed(0)}% adv · ${funnel.breadth.outperforming_btc_pct.toFixed(0)}% > BTC`
                : 'Relative strength vs BTC'}
            </span>
          </div>
          <div className="kv-cell">
            <span className="kv-label">04–05 Deep Quant → Ranked</span>
            <span className="kv-value">
              {funnel?.deep_pool_count ?? 0} → {funnel?.ranked_opportunities ?? 0}
            </span>
            <span className="kv-sub">
              {funnel
                ? `${funnel.cluster_deduplicated_count} cluster dedup · ${funnel.skipped_quarantined} quarantined`
                : 'Ledoit-Wolf & stress corr'}
            </span>
          </div>
          <div className="kv-cell">
            <span className="kv-label">06–08 Evaluated → Signals</span>
            <span className="kv-value">
              {evals.length} → {(cycle?.entries_executed ?? 0) + (cycle?.shadow_signals ?? 0)}
            </span>
            <span className="kv-sub">
              {snapshot.pullback_watchlist.length} in pullback watchlist
            </span>
          </div>
          <div className="kv-cell">
            <span className="kv-label">09–10 Open Positions</span>
            <span className="kv-value ink-emerald">{snapshot.active_positions.length}</span>
            <span className="kv-sub">
              Max {snapshot.health.capital_profile.effective_max_open_positions} for{' '}
              {humanizeCode(snapshot.health.capital_profile.tier)} tier
            </span>
          </div>
          <div className="kv-cell">
            <span className="kv-label">WS Pool &amp; Freshness</span>
            <span className="kv-value">
              <span className={funnel?.ws_connected ?? snapshot.ws_connected ? 'ink-emerald' : 'ink-amber'}>
                {funnel?.ws_subscribed_symbols_count ?? snapshot.active_ws_streams?.length ?? 0}
              </span>
              <span className="ink-muted" style={{ fontSize: '0.78rem', fontWeight: 400 }}>
                /100 sym
              </span>
            </span>
            <span className="kv-sub mono">
              {(() => {
                const age = funnel?.oldest_candidate_data_age_ms ?? snapshot.oldest_candidate_data_age_ms;
                const ageStr = age !== null && age !== undefined ? `${age}ms` : '—';
                const restMin = funnel?.rest_refreshes_last_min ?? snapshot.rest_refreshes_last_min ?? 0;
                const grace = funnel?.ws_grace_symbols_count ?? snapshot.ws_grace_symbols_count ?? 0;
                return `oldest ${ageStr} · REST ${restMin}/min${grace > 0 ? ` · ${grace} grace` : ''}`;
              })()}
            </span>
          </div>
        </div>

        {/* Full-Cycle EV Tournament Banner (Deep Quant v3) */}
        {cycle?.tournament && (
          <div
            style={{
              marginTop: 12,
              padding: '10px 14px',
              borderRadius: 'var(--radius-md)',
              border: '1px solid var(--seam-subtle)',
              background: 'var(--surface-2)',
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: 12,
              flexWrap: 'wrap',
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: '0.8rem' }}>
              <Trophy size={15} className="ink-cobalt" />
              <strong>{tr(lang, 'Turnamen EV Siklus:', 'Cycle EV Tournament:')}</strong>
              <span>{cycle.tournament.rationale}</span>
            </div>
            <div className="mono" style={{ display: 'flex', gap: 8, flexWrap: 'wrap', fontSize: '0.74rem' }}>
              <span className="tag cobalt">
                {cycle.tournament.contenders_count} {tr(lang, 'Lolos Filter', 'Contenders')}
              </span>
              {cycle.tournament.winner_symbol && (
                <span className="tag emerald">
                  #1 {cycle.tournament.winner_symbol}{' '}
                  {cycle.tournament.winner_ev_r !== null
                    ? `(${fmtSigned(cycle.tournament.winner_ev_r, 2, 'R')})`
                    : ''}
                </span>
              )}
            </div>
          </div>
        )}
      </section>

      {/* Section 2: Split Live Workbench */}
      <div className="split-2">
        {/* Left Pane: Candidate / Scanner / Watchlist / Cycle Ledger */}
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <Filter size={15} strokeWidth={1.65} />
              Stage Ledger
            </h2>
            <div className="tab-bar" role="tablist">
              <button
                type="button"
                className={`tab-btn ${leftTab === 'evaluations' ? 'active' : ''}`}
                onClick={() => setLeftTab('evaluations')}
              >
                Evaluated ({evals.length})
              </button>
              <button
                type="button"
                className={`tab-btn ${leftTab === 'ranked' ? 'active' : ''}`}
                onClick={() => setLeftTab('ranked')}
              >
                Ranked ({funnel?.ranked.length ?? 0})
              </button>
              <button
                type="button"
                className={`tab-btn ${leftTab === 'broad' ? 'active' : ''}`}
                onClick={() => setLeftTab('broad')}
              >
                Broad ({funnel?.top_candidates.length ?? 0})
              </button>
              <button
                type="button"
                className={`tab-btn ${leftTab === 'watchlist' ? 'active' : ''}`}
                onClick={() => setLeftTab('watchlist')}
              >
                Watchlist ({snapshot.pullback_watchlist.length})
              </button>
              <button
                type="button"
                className={`tab-btn ${leftTab === 'cycles' ? 'active' : ''}`}
                onClick={() => setLeftTab('cycles')}
              >
                Cycles ({snapshot.recent_cycles.length})
              </button>
            </div>
          </div>

          <div className="table-wrap pane-scroll">
            {leftTab === 'evaluations' && (
              evals.length === 0 ? (
                <div className="empty-state">
                  <strong>No candidates reached Station 06 in this cycle</strong>
                  When pairs pass broad hygiene, breadth, and deep quant ranking, each symbol&apos;s
                  strategy, timing, Bayesian decision, risk sizing, and execution steps appear here.
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Symbol</th>
                      <th>Regime</th>
                      <th>Side</th>
                      <th className="text-right">Conf / Unc</th>
                      <th>Strategy / Timing</th>
                      <th>Terminal Stage</th>
                      <th className="text-right">Chart</th>
                    </tr>
                  </thead>
                  <tbody>
                    {evals.map((ev) => (
                      <tr
                        key={`${ev.symbol}-${ev.from_pullback_watchlist}`}
                        className={`clickable ${selectedSymbol === ev.symbol ? 'selected' : ''}`}
                        onClick={() => setSelectedSymbol(ev.symbol)}
                      >
                        <td className="mono" style={{ fontWeight: 600 }}>
                          {ev.symbol}
                          {ev.from_pullback_watchlist && (
                            <span className="tag amber" style={{ marginLeft: 6 }}>
                              PB
                            </span>
                          )}
                        </td>
                        <td>{ev.regime ? humanizeCode(ev.regime) : '—'}</td>
                        <td>
                          {ev.preferred_side ? (
                            <span className={`tag ${ev.preferred_side === 'LONG' ? 'emerald' : 'scarlet'}`}>
                              {ev.preferred_side}
                            </span>
                          ) : (
                            <span className="ink-muted">Neutral</span>
                          )}
                        </td>
                        <td className="mono text-right">
                          {ev.confidence.toFixed(0)} / {(ev.uncertainty * 100).toFixed(0)}%
                        </td>
                        <td style={{ fontSize: '0.76rem', color: '#b4c6dc' }}>
                          <div>
                            {ev.matched_strategy ?? 'No match'}
                            {ev.timing_verdict ? ` · ${humanizeCode(ev.timing_verdict)}` : ''}
                          </div>
                          {(ev.setup_grade || (ev.consensus_count ?? 1) >= 2) && (
                            <div style={{ display: 'flex', gap: 4, marginTop: 3, flexWrap: 'wrap' }}>
                              {ev.setup_grade && (
                                <span className={`tag ${ev.setup_grade === 'grade_a' ? 'emerald' : 'amber'}`}>
                                  {ev.setup_grade === 'grade_a' ? 'GRADE A' : 'GRADE B 0.65×'}
                                  {ev.confluence_score !== null && ev.confluence_score !== undefined
                                    ? ` · ${ev.confluence_score.toFixed(0)}`
                                    : ''}
                                </span>
                              )}
                              {(ev.consensus_count ?? 1) >= 2 && (
                                <span className="tag cobalt">{ev.consensus_count}× Consensus</span>
                              )}
                            </div>
                          )}
                        </td>
                        <td>
                          <span className={`tag ${stageTone(ev.terminal_stage)} mono`}>
                            {ev.terminal_stage.toUpperCase()}
                          </span>
                        </td>
                        <td className="text-right">
                          <button
                            type="button"
                            className="btn"
                            style={{ height: 24, padding: '0 7px' }}
                            onClick={(e) => {
                              e.stopPropagation();
                              onInspectMarket(ev.symbol);
                            }}
                          >
                            Chart
                            <ArrowRight size={12} />
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )
            )}

            {leftTab === 'ranked' && (
              !funnel || funnel.ranked.length === 0 ? (
                <div className="empty-state">
                  <strong>No ranked opportunities in latest cycle</strong>
                  Deep quant ranks pairs by net expected return, calibrated win probability,
                  liquidity quality, relative strength vs BTC, and cluster correlation penalty.
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Symbol</th>
                      <th>Side</th>
                      <th>Regime</th>
                      <th className="text-right">Win P</th>
                      <th className="text-right">E[R]</th>
                      <th className="text-right">Cost bps</th>
                      <th className="text-right">RS vs BTC</th>
                      <th className="text-right">Score</th>
                    </tr>
                  </thead>
                  <tbody>
                    {funnel.ranked.map((r) => (
                      <tr
                        key={r.symbol}
                        className="clickable"
                        onClick={() => onInspectMarket(r.symbol)}
                      >
                        <td className="mono" style={{ fontWeight: 600 }}>
                          {r.symbol}
                          {r.cluster_deduplicated && (
                            <span className="tag amber" style={{ marginLeft: 6 }}>
                              DEDUP
                            </span>
                          )}
                        </td>
                        <td>
                          <span className={`tag ${r.side === 'LONG' ? 'emerald' : 'scarlet'}`}>
                            {r.side}
                          </span>
                        </td>
                        <td>{humanizeCode(r.regime)}</td>
                        <td className="mono text-right">{(r.calibrated_win_prob * 100).toFixed(1)}%</td>
                        <td className="mono text-right">{fmtSigned(r.expected_net_return_r, 2, 'R')}</td>
                        <td className="mono text-right">{r.estimated_cost_bps.toFixed(1)}</td>
                        <td className={`mono text-right ${r.relative_strength_vs_btc >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                          {fmtSigned(r.relative_strength_vs_btc, 2, '%')}
                        </td>
                        <td className="mono text-right" style={{ fontWeight: 600 }}>
                          {r.opportunity_cost_score.toFixed(2)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )
            )}

            {leftTab === 'broad' && (
              !funnel || funnel.top_candidates.length === 0 ? (
                <div className="empty-state">
                  <strong>Broad scanner pool empty</strong>
                  Station 01–03 pulls 24h futures tickers, strips stables/fiat/unaffordable/dead/blowoff
                  contracts, and scores top movers by volume-to-range efficiency and RS vs BTC.
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Symbol</th>
                      <th className="text-right">Last Price</th>
                      <th className="text-right">24h Chg</th>
                      <th className="text-right">24h Quote Vol</th>
                      <th className="text-right">RS vs BTC</th>
                      <th className="text-right">Activity Score</th>
                    </tr>
                  </thead>
                  <tbody>
                    {funnel.top_candidates.map((c) => (
                      <tr
                        key={c.symbol}
                        className="clickable"
                        onClick={() => onInspectMarket(c.symbol)}
                      >
                        <td className="mono" style={{ fontWeight: 600 }}>
                          {c.symbol}
                        </td>
                        <td className="mono text-right">{fmtPrice(c.last_price)}</td>
                        <td className={`mono text-right ${c.price_change_pct_24h >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                          {fmtPct(c.price_change_pct_24h, 2, true)}
                        </td>
                        <td className="mono text-right">{fmtCompactUsdt(c.quote_volume_24h)}</td>
                        <td className={`mono text-right ${c.relative_strength_vs_btc >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                          {fmtSigned(c.relative_strength_vs_btc, 2, '%')}
                        </td>
                        <td className="mono text-right">{c.broad_activity_score.toFixed(2)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )
            )}

            {leftTab === 'watchlist' && (
              snapshot.pullback_watchlist.length === 0 ? (
                <div className="empty-state">
                  <strong>Pullback Watchlist is clear</strong>
                  When Station 07 (Anti-FOMO Entry Timing) flags an overextended impulse, it parks
                  the pair in this Amber interchange loop until price retraces to the trigger level.
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Symbol</th>
                      <th>Side</th>
                      <th>Strategy</th>
                      <th className="text-right">Trigger</th>
                      <th className="text-right">Hard SL</th>
                      <th className="text-right">Expires</th>
                    </tr>
                  </thead>
                  <tbody>
                    {snapshot.pullback_watchlist.map((w) => (
                      <tr
                        key={w.setup_id}
                        className="clickable"
                        onClick={() => onInspectMarket(w.symbol)}
                      >
                        <td className="mono" style={{ fontWeight: 600 }}>
                          {w.symbol}
                        </td>
                        <td>
                          <span className={`tag ${w.side === 'LONG' ? 'emerald' : 'scarlet'}`}>
                            {w.side}
                          </span>
                        </td>
                        <td>{w.strategy_id}</td>
                        <td className="mono text-right ink-amber">{fmtPrice(w.trigger_price)}</td>
                        <td className="mono text-right ink-scarlet">{fmtPrice(w.hard_sl)}</td>
                        <td className="mono text-right">{fmtTime(w.expires_at)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )
            )}

            {leftTab === 'cycles' && (
              snapshot.recent_cycles.length === 0 ? (
                <div className="empty-state">
                  <strong>No completed cycle history yet</strong>
                  Completed scan cycles are recorded here in reverse chronological order.
                </div>
              ) : (
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Cycle</th>
                      <th>Time</th>
                      <th className="text-right">Funnel</th>
                      <th className="text-right">Entries</th>
                      <th>Breadth</th>
                      <th className="text-right">Duration</th>
                    </tr>
                  </thead>
                  <tbody>
                    {snapshot.recent_cycles.map((c) => (
                      <tr key={c.cycle_id}>
                        <td className="mono">#{c.cycle_id}</td>
                        <td className="mono">{fmtTime(c.started_at)}</td>
                        <td className="mono text-right">
                          {c.total_tickers} → {c.candidates_selected} → {c.ranked_count}
                        </td>
                        <td className="mono text-right">
                          {c.entries_executed} / {c.shadow_signals}s
                        </td>
                        <td>{humanizeCode(c.breadth_regime)}</td>
                        <td className="mono text-right">{c.duration_ms}ms</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )
            )}
          </div>
        </section>

        {/* Right Pane: Selected Symbol Route Inspector OR Selected Station Detail + Live Event Feed */}
        <section className="pane">
          {selectedCandidate ? (
            <>
              <div className="section-header">
                <h2 className="section-title">
                  <Layers size={15} strokeWidth={1.65} />
                  Route Trace: <span className="mono">{selectedCandidate.symbol}</span>
                </h2>
                <div style={{ display: 'flex', gap: 6 }}>
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => onInspectMarket(selectedCandidate.symbol)}
                  >
                    Open Deep Chart
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => setSelectedSymbol(null)}
                  >
                    Station View
                  </button>
                </div>
              </div>

              <div className="route-steps">
                <div className="route-step">
                  <div className="step-node">
                    <span className={`step-dot ${selectedCandidate.passed_freshness ? 'pass' : 'stop'}`} />
                  </div>
                  <div className="step-name">04 Freshness</div>
                  <div className="step-detail">
                    {selectedCandidate.passed_freshness
                      ? `Fresh feed · Price ${fmtPrice(selectedCandidate.last_price)}`
                      : selectedCandidate.freshness_note ?? 'Stale or quarantined feed'}
                  </div>
                </div>

                <div className="route-step">
                  <div className="step-node">
                    <span className={`step-dot ${selectedCandidate.regime ? 'pass' : 'stop'}`} />
                  </div>
                  <div className="step-name">04–05 Quant</div>
                  <div className="step-detail">
                    <div>
                      Regime <strong>{selectedCandidate.regime ? humanizeCode(selectedCandidate.regime) : '—'}</strong> ·
                      Side <strong>{selectedCandidate.preferred_side ?? 'Neutral'}</strong> ·
                      Conf <span className="mono">{selectedCandidate.confidence.toFixed(1)}</span> ·
                      Unc <span className="mono">{(selectedCandidate.uncertainty * 100).toFixed(1)}%</span>
                    </div>
                    <div className="mono ink-muted" style={{ fontSize: '0.72rem', marginTop: 3 }}>
                      P(Bull) {(selectedCandidate.p_bullish * 100).toFixed(0)}% · P(Side) {(selectedCandidate.p_sideways * 100).toFixed(0)}% · P(Bear) {(selectedCandidate.p_bearish * 100).toFixed(0)}%
                    </div>
                  </div>
                </div>

                <div className="route-step">
                  <div className="step-node">
                    <span className={`step-dot ${selectedCandidate.matched_strategy ? 'pass' : 'warn'}`} />
                  </div>
                  <div className="step-name">06 Strategy</div>
                  <div className="step-detail">
                    {selectedCandidate.matched_strategy ? (
                      <>
                        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                          <span className="mono">{selectedCandidate.matched_strategy}</span>
                          {selectedCandidate.setup_grade && (
                            <span
                              className={`tag ${selectedCandidate.setup_grade === 'grade_a' ? 'emerald' : 'amber'}`}
                            >
                              {selectedCandidate.setup_grade === 'grade_a' ? 'GRADE A (1.0×)' : 'GRADE B (0.65×)'}
                            </span>
                          )}
                          {selectedCandidate.confluence_score !== null &&
                            selectedCandidate.confluence_score !== undefined && (
                              <span className="tag cobalt mono">
                                Confluence {selectedCandidate.confluence_score.toFixed(0)}/100
                              </span>
                            )}
                          {(selectedCandidate.consensus_count ?? 1) >= 2 && (
                            <span className="tag emerald mono">
                              {selectedCandidate.consensus_count}× Multi-Strategy Consensus
                            </span>
                          )}
                        </div>
                        {selectedCandidate.strategy_rationale && (
                          <div className="ink-muted" style={{ fontSize: '0.75rem', marginTop: 2 }}>
                            {selectedCandidate.strategy_rationale}
                          </div>
                        )}
                      </>
                    ) : (
                      <span className="ink-muted">No strategy rules matched in current regime</span>
                    )}
                  </div>
                </div>

                <div className="route-step">
                  <div className="step-node">
                    <span
                      className={`step-dot ${
                        !selectedCandidate.timing_verdict
                          ? ''
                          : selectedCandidate.timing_verdict.toLowerCase().includes('execute')
                            ? 'pass'
                            : 'warn'
                      }`}
                    />
                  </div>
                  <div className="step-name">07 Timing</div>
                  <div className="step-detail">
                    {selectedCandidate.timing_verdict ? (
                      <>
                        <strong>{humanizeCode(selectedCandidate.timing_verdict)}</strong>
                        {selectedCandidate.timing_reason && (
                          <div className="ink-muted" style={{ fontSize: '0.75rem', marginTop: 2 }}>
                            {selectedCandidate.timing_reason}
                          </div>
                        )}
                      </>
                    ) : (
                      <span className="ink-muted">Not reached</span>
                    )}
                  </div>
                </div>

                <div className="route-step">
                  <div className="step-node">
                    <span
                      className={`step-dot ${
                        !selectedCandidate.decision_action
                          ? ''
                          : selectedCandidate.decision_action.toLowerCase() === 'wait'
                            ? 'warn'
                            : 'pass'
                      }`}
                    />
                  </div>
                  <div className="step-name">08 Decision</div>
                  <div className="step-detail">
                    {selectedCandidate.decision_action ? (
                      <>
                        <span className="mono" style={{ fontWeight: 600 }}>
                          {selectedCandidate.decision_action}
                        </span>{' '}
                        <span className="tag mono">{selectedCandidate.decision_reason_code}</span>
                        {selectedCandidate.fused_score !== null && (
                          <span className="mono ink-muted" style={{ marginLeft: 8, fontSize: '0.75rem' }}>
                            Score {selectedCandidate.fused_score.toFixed(1)} · RR {selectedCandidate.estimated_rr ?? '—'}
                          </span>
                        )}
                        {selectedCandidate.decision_explanation && (
                          <div className="ink-muted" style={{ fontSize: '0.75rem', marginTop: 3 }}>
                            {selectedCandidate.decision_explanation}
                          </div>
                        )}
                      </>
                    ) : (
                      <span className="ink-muted">Not reached</span>
                    )}
                  </div>
                </div>

                <div className="route-step">
                  <div className="step-node">
                    <span
                      className={`step-dot ${
                        selectedCandidate.risk_approved === true
                          ? 'pass'
                          : selectedCandidate.risk_approved === false
                            ? 'stop'
                            : ''
                      }`}
                    />
                  </div>
                  <div className="step-name">09 Risk &amp; Size</div>
                  <div className="step-detail">
                    {selectedCandidate.risk_approved === true ? (
                      <span className="mono">
                        Approved · Notional ${selectedCandidate.sizing_notional_usdt ?? '—'} ·{' '}
                        {selectedCandidate.sizing_leverage ?? '—'}x · Risk{' '}
                        {selectedCandidate.sizing_risk_pct ?? '—'}% ·{' '}
                        {selectedCandidate.sizing_partial_mode ?? 'Standard'}
                      </span>
                    ) : selectedCandidate.risk_approved === false ? (
                      <span className="ink-scarlet">
                        Blocked: {selectedCandidate.risk_rejection_reason ?? 'Risk policy limit'}
                      </span>
                    ) : (
                      <span className="ink-muted">Not reached</span>
                    )}
                  </div>
                </div>

                <div className="route-step">
                  <div className="step-node">
                    <span
                      className={`step-dot ${
                        selectedCandidate.terminal_stage === 'entered' ||
                        selectedCandidate.terminal_stage === 'shadow'
                          ? 'pass'
                          : selectedCandidate.execution_outcome
                            ? 'stop'
                            : ''
                      }`}
                    />
                  </div>
                  <div className="step-name">10 Execution</div>
                  <div className="step-detail">
                    {selectedCandidate.execution_outcome ? (
                      <>
                        <span>{selectedCandidate.execution_outcome}</span>
                        {selectedCandidate.routing_mode && (
                          <span className="tag cobalt mono" style={{ marginLeft: 8 }}>
                            {selectedCandidate.routing_mode}
                          </span>
                        )}
                      </>
                    ) : (
                      <span className="ink-muted">No order routed</span>
                    )}
                  </div>
                </div>
              </div>
            </>
          ) : (
            <>
              <div className="section-header">
                <h2 className="section-title">
                  Station {stationMeta.code} — {stationMeta.label}
                </h2>
                <span className="section-subtitle">{stationMeta.sublabel}</span>
              </div>
              <div className="pane-body" style={{ borderBottom: '1px solid var(--seam)' }}>
                {selectedStation === 's01_broad' || selectedStation === 's02_hygiene' ? (
                  <div className="grid-auto-3">
                    <div>
                      <div className="kv-label">Stable / Fiat Excluded</div>
                      <div className="mono" style={{ fontSize: '1rem', fontWeight: 600 }}>
                        {funnel?.excluded_stable_or_fiat ?? 0}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Non-Trading Excluded</div>
                      <div className="mono" style={{ fontSize: '1rem', fontWeight: 600 }}>
                        {funnel?.excluded_non_trading ?? 0}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Unaffordable Tier</div>
                      <div className="mono" style={{ fontSize: '1rem', fontWeight: 600 }}>
                        {funnel?.excluded_unaffordable_notional ?? 0}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Low Vol / Invalid</div>
                      <div className="mono" style={{ fontSize: '1rem', fontWeight: 600 }}>
                        {funnel?.excluded_low_volume_or_invalid ?? 0}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Dead / Flat Range</div>
                      <div className="mono" style={{ fontSize: '1rem', fontWeight: 600 }}>
                        {funnel?.excluded_dead_or_flat ?? 0}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Blowoff Exhausted</div>
                      <div className="mono" style={{ fontSize: '1rem', fontWeight: 600 }}>
                        {funnel?.excluded_blowoff ?? 0}
                      </div>
                    </div>
                  </div>
                ) : selectedStation === 's03_breadth' ? (
                  <div className="grid-auto-2">
                    <div>
                      <div className="kv-label">Breadth Regime</div>
                      <div style={{ fontWeight: 600 }}>
                        {funnel ? humanizeCode(funnel.breadth.breadth_regime) : '—'}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">BTC 24h Change / Range</div>
                      <div className="mono">
                        {funnel
                          ? `${fmtPct(funnel.breadth.btc_change_pct_24h, 2, true)} / ${funnel.breadth.btc_range_pct_24h.toFixed(2)}%`
                          : '—'}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Advancing Universe</div>
                      <div className="mono">
                        {funnel ? `${funnel.breadth.advancing_pct.toFixed(1)}%` : '—'}
                      </div>
                    </div>
                    <div>
                      <div className="kv-label">Outperforming BTC</div>
                      <div className="mono">
                        {funnel ? `${funnel.breadth.outperforming_btc_pct.toFixed(1)}%` : '—'}
                      </div>
                    </div>
                  </div>
                ) : (
                  <div style={{ fontSize: '0.82rem', color: '#b4c6dc', lineHeight: 1.55 }}>
                    Click any symbol row in the <strong>Evaluated</strong> ledger on the left to
                    highlight its exact traversed track across Stations 01–10 and inspect every
                    quantitative, timing, Bayesian decision, risk, and execution gate.
                  </div>
                )}
              </div>
            </>
          )}

          {/* Live Engine Telemetry Feed */}
          <div className="section-header">
            <h2 className="section-title">
              <Radio size={15} strokeWidth={1.65} />
              Live Engine Event Feed
            </h2>
            <span className="section-subtitle mono">{snapshot.live_feed.length} events</span>
          </div>

          <div className="pane-scroll" style={{ maxHeight: 330 }}>
            {snapshot.live_feed.length === 0 ? (
              <div className="empty-state">
                <strong>No live events recorded yet</strong>
                Scan cycles, entries, protection stops, reconciliations, and self-healing actions
                stream here in real time.
              </div>
            ) : (
              snapshot.live_feed.map((ev) => (
                <div key={ev.seq} className="feed-item">
                  <span className="mono ink-muted">{fmtTime(ev.timestamp)}</span>
                  <span
                    className={`tag mono ${
                      ev.severity === 'success'
                        ? 'emerald'
                        : ev.severity === 'warn'
                          ? 'amber'
                          : ev.severity === 'danger'
                            ? 'scarlet'
                            : 'cobalt'
                    }`}
                  >
                    {ev.symbol ?? ev.category}
                  </span>
                  <div>
                    <div className="feed-title">{ev.title}</div>
                    {ev.detail && <div className="feed-detail">{ev.detail}</div>}
                    {false && translateReasonCode('', lang)}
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
