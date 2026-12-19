import React, { useMemo } from 'react';
import {
  Activity,
  ArrowRight,
  CandlestickChart as ChartIcon,
  Clock,
  Cpu,
  Radio,
  ShieldCheck,
  TrendingUp,
  Trophy,
} from 'lucide-react';
import type { ObservatorySnapshot } from '../types/observatory';
import type { WorkspaceTab } from '../components/MobileBottomNav';
import { InfoTip } from '../components/InfoTip';
import { LiveEquityCurve } from '../components/LiveEquityCurve';
import { MeterBar } from '../components/MeterBar';
import { PriceLadder } from '../components/PriceLadder';
import {
  fmtDuration,
  fmtPct,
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
  translateBreadthRegime,
  translateOperationalMode,
  translateReasonCode,
  type Lang,
} from '../lib/i18n';

interface Props {
  snapshot: ObservatorySnapshot;
  lang: Lang;
  onNavigate: (tab: WorkspaceTab) => void;
  onInspectMarket: (symbol: string) => void;
}

export const OverviewView: React.FC<Props> = ({
  snapshot,
  lang,
  onNavigate,
  onInspectMarket,
}) => {
  const { health, portfolio, risk_limits, performance, learning } = snapshot;
  const cycle = snapshot.latest_cycle;
  const evals = cycle?.evaluations ?? [];
  const positions = snapshot.active_positions;
  const liveMeta = snapshot.position_live_meta ?? {};
  const cooldowns = snapshot.active_cooldowns ?? [];
  const breadth = cycle?.funnel.breadth;
  const tournament = cycle?.tournament ?? null;
  const selfTuning = learning.self_tuning ?? null;
  const activeSession = snapshot.active_session ?? tournament?.active_session ?? null;
  const sessionLabel =
    activeSession === 'asia'
      ? 'Asia (00–07 UTC)'
      : activeSession === 'london'
        ? 'London (07–13 UTC)'
        : activeSession === 'new_york'
          ? 'NY / Overlap (13–20 UTC)'
          : activeSession === 'low_liq'
            ? 'Late / Low-Liq (20–00 UTC)'
            : '—';
  const radarSymbols = useMemo(() => {
    return [...snapshot.tracked_symbols]
      .filter((s) => !s.quarantined)
      .sort(
        (a, b) =>
          Math.abs(b.aggression_imbalance ?? 0) +
          Math.abs(b.alpha_vs_btc_pct ?? 0) * 0.2 -
          (Math.abs(a.aggression_imbalance ?? 0) + Math.abs(a.alpha_vs_btc_pct ?? 0) * 0.2),
      )
      .slice(0, 8);
  }, [snapshot.tracked_symbols]);

  // Summarize top WAIT reason from recent decisions in human language
  const topWaitSummary = useMemo(() => {
    const counts = new Map<string, number>();
    let totalWait = 0;
    for (const d of snapshot.recent_decisions) {
      if (d.action.toUpperCase() === 'WAIT') {
        totalWait += 1;
        counts.set(d.reason_code, (counts.get(d.reason_code) ?? 0) + 1);
      }
    }
    const sorted = Array.from(counts.entries()).sort((a, b) => b[1] - a[1]);
    return { totalWait, top: sorted.slice(0, 3) };
  }, [snapshot.recent_decisions]);

  // Human-readable 1-sentence status headline
  const statusHeadline = useMemo(() => {
    if (health.kill_switch_active) {
      return tr(
        lang,
        'Kill Switch aktif — semua entry baru dihentikan sementara. Reset hanya bisa dilakukan melalui Operator CLI lokal di VPS.',
        'Kill Switch active — new entries are halted. Reset requires local Operator CLI on the VPS.',
      );
    }
    if (snapshot.insufficient_capital_floor && snapshot.insufficient_capital_note) {
      return snapshot.insufficient_capital_note;
    }
    const scanned = cycle?.funnel.total_tickers_fetched ?? 0;
    const modeLabel = translateOperationalMode(health.operational_mode, lang);
    if (positions.length > 0) {
      const syms = positions.map((p) => `${p.symbol} (${p.side})`).join(', ');
      return tr(
        lang,
        `Engine ${health.execution_mode.toUpperCase()} aktif (${modeLabel}) · Memantau ${positions.length} posisi terbuka: ${syms} dengan Hard SL aktif di exchange.`,
        `${health.execution_mode.toUpperCase()} engine active (${modeLabel}) · Guarding ${positions.length} open position(s): ${syms} with exchange-side Hard SL.`,
      );
    }
    const topBlocker = topWaitSummary.top[0];
    const blockerText = topBlocker
      ? translateReasonCode(topBlocker[0], lang)
      : tr(lang, 'menunggu setup berkualitas', 'waiting for qualified setups');
    return tr(
      lang,
      `Engine ${health.execution_mode.toUpperCase()} aktif memindai ${scanned} pair · Belum ada posisi terbuka · Penyebab WAIT terbanyak: ${blockerText}.`,
      `${health.execution_mode.toUpperCase()} engine scanning ${scanned} pairs · Flat right now · Primary WAIT gate: ${blockerText}.`,
    );
  }, [
    cycle?.funnel.total_tickers_fetched,
    health.execution_mode,
    health.kill_switch_active,
    health.operational_mode,
    lang,
    positions,
    snapshot.insufficient_capital_floor,
    snapshot.insufficient_capital_note,
    topWaitSummary.top,
  ]);

  const topCandidates = useMemo(() => {
    return [...evals]
      .sort((a, b) => b.confidence - a.confidence)
      .slice(0, 5);
  }, [evals]);

  const ddVal = toNum(portfolio.daily_drawdown_pct);
  const ddCap = Math.max(0.1, toNum(risk_limits.max_daily_drawdown_pct));
  const upnlNum = toNum(portfolio.total_unrealized_pnl);
  const netPnlNum = toNum(performance.total_net_pnl_usdt);
  const usedWeight = snapshot.rate_limit_used_weight ?? 0;
  const maxWeight = snapshot.rate_limit_max_weight ?? 2400;

  return (
    <div>
      {/* 1. Human-Readable 3-Second Status Hero Band */}
      <section className="section-band hero-band">
        <div className="hero-top">
          <div className="hero-headline-col">
            <h1 className="hero-title">{tr(lang, 'Ringkasan Trading', 'Trading Overview')}</h1>
            <p className="hero-status-line">{statusHeadline}</p>
          </div>
          <div className="hero-quick-actions">
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => onNavigate('pipeline')}
            >
              <Activity size={14} />
              {tr(lang, 'Lihat Alur Scan', 'Inspect Pipeline')}
            </button>
            <button
              type="button"
              className="btn"
              onClick={() => onNavigate('market')}
            >
              <ChartIcon size={14} />
              {tr(lang, 'Buka Chart', 'Open Chart')}
            </button>
          </div>
        </div>

        {/* 4 Core KPI Cells (2x2 on mobile, 4x1 on desktop) */}
        <div className="kpi-grid-4">
          <div className="kpi-block">
            <div className="kpi-label">
              {tr(lang, 'Saldo & PnL Berjalan', 'Equity & Unrealized PnL')}
            </div>
            <div className="kpi-value mono">{fmtUsdt(portfolio.equity_usdt)}</div>
            <div className="kpi-sub mono">
              <span className={upnlNum >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
                uPnL {fmtUsdt(portfolio.total_unrealized_pnl, true)}
              </span>
              {' · '}
              <span className={netPnlNum >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
                {tr(lang, 'Net', 'Net')} {fmtUsdt(performance.total_net_pnl_usdt, true)}
              </span>
            </div>
          </div>

          <div className="kpi-block">
            <div className="kpi-label">
              {tr(lang, 'Tier Modal & Slot Posisi', 'Capital Tier & Slots')}
              <InfoTip tipKey="tier" lang={lang} />
            </div>
            <div className="kpi-value mono">
              {health.capital_profile.tier.toUpperCase()}{' '}
              <span className="ink-muted" style={{ fontSize: '0.88rem', fontWeight: 500 }}>
                ({positions.length}/{health.capital_profile.effective_max_open_positions})
              </span>
            </div>
            <div className="kpi-sub mono">
              {health.capital_profile.effective_max_leverage}x · {humanizeCode(health.capital_profile.default_partial_exit_mode)}
            </div>
          </div>

          <div className="kpi-block">
            <div className="kpi-label">
              {tr(lang, 'Drawdown Hari Ini', 'Daily Drawdown')}
            </div>
            <div className="kpi-value mono">
              {portfolio.daily_drawdown_pct}%{' '}
              <span className="ink-muted" style={{ fontSize: '0.82rem', fontWeight: 400 }}>
                / {risk_limits.max_daily_drawdown_pct}%
              </span>
            </div>
            <div style={{ marginTop: 6 }}>
              <MeterBar value={ddVal} max={ddCap} compact />
            </div>
          </div>

          <div className="kpi-block">
            <div className="kpi-label">
              {tr(lang, 'Kesehatan Engine & VPS', 'Engine & VPS Health')}
            </div>
            <div className="kpi-value mono">
              <span className={health.healthy ? 'ink-emerald' : 'ink-scarlet'}>
                {health.healthy ? tr(lang, 'SEHAT', 'HEALTHY') : tr(lang, 'PERHATIAN', 'ALERT')}
              </span>
            </div>
            <div className="kpi-sub mono">
              {health.exchange_latency_ms}ms · CPU {health.resources.cpu_usage_pct.toFixed(0)}% · API {usedWeight}/{maxWeight}
            </div>
          </div>
        </div>

        {/* Market Pulse Strip (BTC Regime + Breadth) */}
        {breadth && (
          <div className="pulse-strip">
            <div className="pulse-item">
              <span className="pulse-key">BTC 24h</span>
              <span
                className={`mono ${breadth.btc_change_pct_24h >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}
                style={{ fontWeight: 600 }}
              >
                {fmtSigned(breadth.btc_change_pct_24h, 2, '%')}
              </span>
              {breadth.btc_stress_active && (
                <span className="tag scarlet">{tr(lang, 'BTC Stress', 'BTC Stress')}</span>
              )}
            </div>
            <div className="pulse-item">
              <span className="pulse-key">{tr(lang, 'Kondisi Pasar', 'Breadth')}</span>
              <span className="tag cobalt">{translateBreadthRegime(breadth.breadth_regime, lang)}</span>
            </div>
            <div className="pulse-item mono">
              <span className="pulse-key">{tr(lang, 'Pair Naik', 'Advancing')}</span>
              <span>{breadth.advancing_pct.toFixed(0)}%</span>
            </div>
            <div className="pulse-item mono">
              <span className="pulse-key">{tr(lang, 'Ungguli BTC', '> BTC')}</span>
              <span>{breadth.outperforming_btc_pct.toFixed(0)}%</span>
            </div>
            <div className="pulse-item mono">
              <span className="pulse-key">{tr(lang, 'Win Rate', 'Win Rate')}</span>
              <span>
                {performance.total_trades > 0
                  ? `${(performance.win_rate * 100).toFixed(1)}% (${performance.wins}W/${performance.losses}L)`
                  : tr(lang, 'Belum ada trade', 'No trades yet')}
              </span>
            </div>
            <div className="pulse-item mono">
              <span className="pulse-key">{tr(lang, 'Sesi UTC', 'Session')}</span>
              <span className="tag cobalt">{sessionLabel}</span>
            </div>
            <div className="pulse-item mono">
              <span className="pulse-key">WS Live Pool</span>
              <span className="ink-emerald">{snapshot.active_ws_streams?.length ?? 0} pair</span>
            </div>
            {selfTuning && (
              <div className="pulse-item mono">
                <span className="pulse-key">Auto-Tuner</span>
                <span className={selfTuning.trailing_atr_delta === 0 ? 'ink-secondary' : 'ink-cobalt'}>
                  Trail {fmtSigned(selfTuning.trailing_atr_delta, 2, '× ATR')} ({selfTuning.counterfactuals_analyzed} CF)
                </span>
              </div>
            )}
          </div>
        )}
      </section>

      {/* 1b. Quant Brain v3: Tournament Winner Banner + Live Microstructure & Alpha Radar */}
      <div className="split-2 section-band">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <Trophy size={15} strokeWidth={1.7} />
              {tr(lang, 'Seleksi Turnamen Sniper (Full-Cycle EV)', 'Full-Cycle EV Tournament')}
            </h2>
            <span className="tag cobalt mono">
              {tournament ? `${tournament.contenders_count} ${tr(lang, 'kontestan', 'contenders')}` : 'v3 Quant'}
            </span>
          </div>
          <div className="pane-body">
            {tournament && tournament.contenders.length > 0 ? (
              <div>
                <div style={{ fontSize: '0.82rem', marginBottom: 10, color: 'var(--ink-primary)' }}>
                  {tournament.rationale}
                </div>
                <div className="table-wrap">
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>#</th>
                        <th>Pair</th>
                        <th>{tr(lang, 'Strategi', 'Strategy')}</th>
                        <th className="text-right">Net EV</th>
                        <th className="text-right">α vs BTC</th>
                        <th className="text-right">CVD Flow</th>
                        <th>Status</th>
                      </tr>
                    </thead>
                    <tbody>
                      {tournament.contenders.slice(0, 4).map((c) => (
                        <tr key={`${c.rank}-${c.symbol}`}>
                          <td className="mono" style={{ fontWeight: 700 }}>#{c.rank}</td>
                          <td className="mono">
                            <button
                              type="button"
                              className="btn btn-sm"
                              style={{ padding: '2px 6px' }}
                              onClick={() => onInspectMarket(c.symbol)}
                            >
                              {c.symbol}
                            </button>{' '}
                            <span className={`tag ${c.side === 'LONG' ? 'emerald' : 'scarlet'}`}>{c.side}</span>
                          </td>
                          <td className="mono" style={{ fontSize: '0.73rem' }}>
                            <div>{c.strategy_id}</div>
                            <div style={{ display: 'flex', gap: 4, marginTop: 2, flexWrap: 'wrap' }}>
                              {c.setup_grade && (
                                <span className={`tag ${c.setup_grade === 'grade_a' ? 'emerald' : 'amber'}`}>
                                  {c.setup_grade === 'grade_a' ? 'GRADE A' : 'GRADE B 0.65×'}
                                </span>
                              )}
                              {c.confluence_score !== undefined && c.confluence_score > 0 && (
                                <span className="tag cobalt">{c.confluence_score.toFixed(0)}/100</span>
                              )}
                              {(c.consensus_count ?? 1) >= 2 && (
                                <span className="tag emerald">{c.consensus_count}× Consensus</span>
                              )}
                            </div>
                          </td>
                          <td className={`mono text-right ${c.net_ev_r >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                            {fmtSigned(c.net_ev_r, 2, 'R')}
                          </td>
                          <td className={`mono text-right ${c.alpha_vs_btc_pct >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                            {fmtSigned(c.alpha_vs_btc_pct, 2, '%')}
                          </td>
                          <td className={`mono text-right ${c.aggression_imbalance >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                            {fmtSigned(c.aggression_imbalance, 2, '')}
                          </td>
                          <td>
                            <span className={`tag ${c.selected ? 'emerald' : 'amber'}`}>
                              {c.selected ? tr(lang, 'Terpilih', 'Selected') : humanizeCode(c.outcome)}
                            </span>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            ) : (
              <div style={{ fontSize: '0.81rem', color: 'var(--ink-secondary)' }}>
                <div style={{ marginBottom: 6 }}>
                  {tournament?.rationale ??
                    tr(
                      lang,
                      'Engine mengevaluasi seluruh kandidat terlebih dahulu lalu memilih 1 setup dengan Expected Value (EV) & Alpha tertinggi — bukan sekadar pair pertama yang lewat.',
                      'The engine evaluates all candidates first and selects the single highest Net-EV & Alpha setup rather than taking the first passing symbol.',
                    )}
                </div>
                {selfTuning && (
                  <div className="mono ink-muted" style={{ fontSize: '0.74rem', display: 'flex', alignItems: 'center', gap: 6 }}>
                    <Cpu size={13} />
                    <span>{selfTuning.last_adjustment_note}</span>
                  </div>
                )}
              </div>
            )}
          </div>
        </section>

        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <Radio size={15} strokeWidth={1.7} />
              {tr(lang, 'Radar Mikrostruktur, OI & Alpha vs BTC', 'Live Microstructure, OI & Alpha Radar')}
            </h2>
            <span className="tag emerald mono">
              WS Top-{snapshot.active_ws_streams?.length ?? 0}
            </span>
          </div>
          <div className="table-wrap" style={{ maxHeight: 240, overflowY: 'auto' }}>
            {radarSymbols.length === 0 ? (
              <div className="empty-state">
                <strong>{tr(lang, 'Menunggu stream mikrostruktur', 'Awaiting live microstructure stream')}</strong>
                {tr(
                  lang,
                  'CVD, Whale Flow, OI Δ 5m, Hawkes Liquidation & Alpha vs BTC tampil otomatis setelah siklus scan pertama.',
                  'Live CVD, Whale Flow, 5m OI Delta, Hawkes Liquidation intensity, and Alpha vs BTC populate after the first scan cycle.',
                )}
              </div>
            ) : (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Pair</th>
                    <th className="text-right">CVD Flow</th>
                    <th className="text-right">OI Δ 5m</th>
                    <th className="text-right">α vs BTC</th>
                    <th className="text-right">β</th>
                    <th className="text-right">Hawkes</th>
                    <th className="text-right">RSI</th>
                  </tr>
                </thead>
                <tbody>
                  {radarSymbols.map((s) => {
                    const cvd = s.aggression_imbalance ?? 0;
                    const oi = s.oi_delta_pct ?? 0;
                    const alpha = s.alpha_vs_btc_pct ?? 0;
                    const beta = s.beta_to_btc ?? 1;
                    const hawkes = s.hawkes_liq_intensity ?? 0;
                    const rsi = s.rsi_14 ?? 50;
                    return (
                      <tr
                        key={s.symbol}
                        style={{ cursor: 'pointer' }}
                        onClick={() => onInspectMarket(s.symbol)}
                      >
                        <td className="mono" style={{ fontWeight: 600 }}>
                          {s.symbol.replace('USDT', '')}
                        </td>
                        <td className={`mono text-right ${cvd > 0.1 ? 'ink-emerald' : cvd < -0.1 ? 'ink-scarlet' : 'ink-muted'}`}>
                          {fmtSigned(cvd, 2, '')}
                        </td>
                        <td className={`mono text-right ${oi > 0.5 ? 'ink-emerald' : oi < -0.5 ? 'ink-scarlet' : 'ink-muted'}`}>
                          {fmtSigned(oi, 2, '%')}
                        </td>
                        <td className={`mono text-right ${alpha >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}>
                          {fmtSigned(alpha, 2, '%')}
                        </td>
                        <td className="mono text-right ink-secondary">{beta.toFixed(2)}</td>
                        <td className={`mono text-right ${hawkes >= 2.0 ? 'ink-amber' : 'ink-muted'}`}>
                          {hawkes.toFixed(2)}
                        </td>
                        <td className={`mono text-right ${rsi <= 32 ? 'ink-emerald' : rsi >= 68 ? 'ink-scarlet' : 'ink-secondary'}`}>
                          {rsi.toFixed(0)}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>
        </section>
      </div>

      {/* 2. Active Positions Direct Snapshot */}
      <section className="section-band">
        <div className="section-header">
          <h2 className="section-title">
            <ShieldCheck size={16} strokeWidth={1.7} />
            {tr(lang, 'Posisi Aktif Sekarang', 'Active Positions Now')}
          </h2>
          <button type="button" className="btn" onClick={() => onNavigate('positions')}>
            {tr(lang, 'Detail Guardian', 'Guardian Details')}
            <ArrowRight size={13} />
          </button>
        </div>

        {positions.length === 0 ? (
          <div className="empty-state">
            <strong>{tr(lang, 'Tidak ada posisi terbuka saat ini', 'No open positions right now')}</strong>
            {tr(
              lang,
              'Bot sedang memantau pasar secara disiplin dan hanya masuk bila seluruh gerbang (Uncertainty, R:R, Fee-Drag, dan Hard Risk) terpenuhi.',
              'The engine is scanning passively and will only enter once Uncertainty, R:R, Fee-Drag, and Hard Risk gates all pass.',
            )}
          </div>
        ) : (
          <div className="overview-pos-list">
            {positions.map((pos) => {
              const meta = liveMeta[pos.symbol];
              const upnl = meta ? toNum(meta.unrealized_pnl_usdt) : 0;
              const roe = meta ? toNum(meta.unrealized_roe_pct) : 0;
              const ur = meta ? toNum(meta.unrealized_r) : 0;
              return (
                <div key={pos.position_id} className="overview-pos-card">
                  <div className="pos-head-row">
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                      <span className="mono" style={{ fontSize: '1.05rem', fontWeight: 700 }}>
                        {pos.symbol}
                      </span>
                      <span className={`tag ${pos.side === 'LONG' ? 'emerald' : 'scarlet'}`}>
                        {pos.side} {pos.leverage}x
                      </span>
                      <span className="tag cobalt mono">{pos.strategy_id}</span>
                      {pos.tp1_hit && <span className="tag emerald">TP1</span>}
                      {pos.windfall_harvested && <span className="tag amber">Windfall</span>}
                    </div>
                    <div className="mono" style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                      <span
                        className={upnl >= 0 ? 'ink-emerald' : 'ink-scarlet'}
                        style={{ fontWeight: 700, fontSize: '0.96rem' }}
                      >
                        {fmtUsdt(upnl, true)} ({fmtSigned(roe, 1, '%')} · {fmtSigned(ur, 2, 'R')})
                      </span>
                      <button
                        type="button"
                        className="btn"
                        onClick={() => onInspectMarket(pos.symbol)}
                      >
                        {tr(lang, 'Chart', 'Chart')}
                      </button>
                    </div>
                  </div>

                  <PriceLadder pos={pos} meta={meta} lang={lang} />

                  {meta && (
                    <div className="grid-auto-4 mono" style={{ fontSize: '0.75rem', marginTop: 10 }}>
                      <div>
                        <span className="kv-label">{tr(lang, 'Notional / Margin', 'Notional / Margin')}</span>
                        <div>{fmtUsdt(meta.notional_usdt)} / {fmtUsdt(meta.margin_used_usdt)}</div>
                      </div>
                      <div>
                        <span className="kv-label">
                          {tr(lang, 'Est. Likuidasi', 'Est. Liq')}
                          <InfoTip tipKey="liquidation" lang={lang} />
                        </span>
                        <div className="ink-amber">
                          {fmtPrice(meta.estimated_liquidation_price)} ({meta.liquidation_distance_pct}%)
                        </div>
                      </div>
                      <div>
                        <span className="kv-label">
                          {tr(lang, 'Funding Berikutnya', 'Next Funding')}
                          <InfoTip tipKey="funding" lang={lang} />
                        </span>
                        <div>
                          {fmtCountdown(meta.next_funding_time, lang)} ({fmtSigned(meta.funding_rate_bps, 2, ' bps')})
                        </div>
                      </div>
                      <div>
                        <span className="kv-label">{tr(lang, 'Durasi Hold', 'Hold Time')}</span>
                        <div>
                          {fmtDuration(meta.hold_elapsed_secs)} / {fmtDuration(meta.hold_max_secs)}
                        </div>
                      </div>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>

      {/* 3. Live Equity Curve + Top Candidates & WAIT Summary */}
      <div className="split-2 section-band">
        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              <TrendingUp size={15} strokeWidth={1.7} />
              {tr(lang, 'Kurva Saldo & Drawdown Nyata', 'Live Account Equity Curve')}
            </h2>
            <span className="mono ink-muted" style={{ fontSize: '0.74rem' }}>
              {performance.total_trades} {tr(lang, 'trade tercatat', 'closed trades')}
            </span>
          </div>
          <div className="pane-body">
            <LiveEquityCurve
              trades={snapshot.recent_trades}
              currentEquity={toNum(portfolio.equity_usdt)}
              lang={lang}
            />
          </div>
        </section>

        <section className="pane">
          <div className="section-header">
            <h2 className="section-title">
              {tr(lang, 'Kandidat Terdekat & Alasan WAIT', 'Top Candidates & WAIT Summary')}
            </h2>
            {cycle && (
              <span className="mono ink-muted" style={{ fontSize: '0.73rem' }}>
                #{cycle.cycle_id} · {fmtTime(cycle.started_at)}
              </span>
            )}
          </div>

          {/* Top WAIT reasons summary pills */}
          {topWaitSummary.top.length > 0 && (
            <div className="wait-summary-strip">
              {topWaitSummary.top.map(([code, count]) => {
                const pct =
                  topWaitSummary.totalWait > 0
                    ? Math.round((count / topWaitSummary.totalWait) * 100)
                    : 0;
                return (
                  <span key={code} className="tag amber">
                    {translateReasonCode(code, lang)} ({pct}%)
                  </span>
                );
              })}
            </div>
          )}

          {topCandidates.length === 0 ? (
            <div className="empty-state">
              <strong>{tr(lang, 'Menunggu hasil evaluasi siklus scan', 'Waiting for scan evaluations')}</strong>
              {tr(
                lang,
                'Daftar pair terkuat akan tampil di sini setiap 5 detik setelah siklus pemindaian berjalan.',
                'Top evaluated pairs appear here every 5 seconds once scanning completes.',
              )}
            </div>
          ) : (
            <div className="candidate-card-list">
              {topCandidates.map((ev) => {
                const uncertPct = ev.uncertainty * 100;
                const uncertCapPct = risk_limits.max_uncertainty_for_entry * 100;
                const uncertOk = ev.uncertainty <= risk_limits.max_uncertainty_for_entry;
                const reasonHuman = ev.decision_reason_code
                  ? translateReasonCode(ev.decision_reason_code, lang)
                  : ev.timing_reason ?? ev.freshness_note ?? '—';
                return (
                  <div key={ev.symbol} className="candidate-row-card">
                    <div className="cand-top">
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                        <strong className="mono">{ev.symbol}</strong>
                        {ev.preferred_side && (
                          <span className={`tag ${ev.preferred_side === 'LONG' ? 'emerald' : 'scarlet'}`}>
                            {ev.preferred_side}
                          </span>
                        )}
                        {ev.setup_grade && (
                          <span className={`tag ${ev.setup_grade === 'grade_a' ? 'emerald' : 'amber'}`}>
                            {ev.setup_grade === 'grade_a' ? 'GRADE A' : 'GRADE B 0.65×'}
                          </span>
                        )}
                        {ev.confluence_score !== null && ev.confluence_score !== undefined && (
                          <span className="mono ink-cobalt" style={{ fontSize: '0.74rem' }}>
                            Conf {ev.confluence_score.toFixed(0)}/100
                          </span>
                        )}
                        {(ev.consensus_count ?? 1) >= 2 && (
                          <span className="tag emerald">{ev.consensus_count}× Consensus</span>
                        )}
                        <span className="mono ink-secondary" style={{ fontSize: '0.76rem' }}>
                          {tr(lang, 'Keyakinan', 'Conf')} {ev.confidence.toFixed(0)}%
                        </span>
                        {ev.estimated_rr && (
                          <span className="mono ink-cobalt" style={{ fontSize: '0.76rem' }}>
                            R:R {ev.estimated_rr}
                          </span>
                        )}
                        {ev.net_ev_r !== null && ev.net_ev_r !== undefined && (
                          <span
                            className={`mono ${ev.net_ev_r >= 0 ? 'ink-emerald' : 'ink-scarlet'}`}
                            style={{ fontSize: '0.74rem' }}
                          >
                            EV {fmtSigned(ev.net_ev_r, 2, 'R')}
                          </span>
                        )}
                        {ev.aggression_imbalance !== null && ev.aggression_imbalance !== undefined && (
                          <span className="mono ink-muted" style={{ fontSize: '0.73rem' }}>
                            CVD {fmtSigned(ev.aggression_imbalance, 2, '')}
                          </span>
                        )}
                        {ev.alpha_vs_btc_pct !== null && ev.alpha_vs_btc_pct !== undefined && (
                          <span className="mono ink-muted" style={{ fontSize: '0.73rem' }}>
                            α {fmtSigned(ev.alpha_vs_btc_pct, 2, '%')}
                          </span>
                        )}
                      </div>
                      <button
                        type="button"
                        className="btn btn-sm"
                        onClick={() => onInspectMarket(ev.symbol)}
                      >
                        Chart
                      </button>
                    </div>

                    <div className="cand-meter-row">
                      <MeterBar
                        label={`Uncertainty (${uncertPct.toFixed(0)}% / ${uncertCapPct.toFixed(0)}%)`}
                        value={uncertPct}
                        max={100}
                        tone={uncertOk ? 'emerald' : 'amber'}
                        compact
                      />
                    </div>
                    <div className="cand-reason">{reasonHuman}</div>
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </div>

      {/* 4. Cooldowns & Pullback Watchlist Quick Strip (only shown when active) */}
      {(cooldowns.length > 0 || snapshot.pullback_watchlist.length > 0) && (
        <section className="section-band">
          <div className="section-header">
            <h2 className="section-title">
              <Clock size={15} strokeWidth={1.7} />
              {tr(lang, 'Watchlist Pullback & Cooldown Pair', 'Pullback Watchlist & Cooldowns')}
              <InfoTip tipKey="pullback" lang={lang} />
            </h2>
          </div>
          <div className="pane-body" style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            {snapshot.pullback_watchlist.map((w) => (
              <button
                key={w.setup_id}
                type="button"
                className="symbol-chip"
                onClick={() => onInspectMarket(w.symbol)}
              >
                <strong>{w.symbol}</strong>
                <span className={`tag ${w.side === 'LONG' ? 'emerald' : 'scarlet'}`}>{w.side}</span>
                <span>@ {fmtPrice(w.trigger_price)}</span>
                <span className="ink-muted">({fmtCountdown(w.expires_at, lang)})</span>
              </button>
            ))}
            {cooldowns.map((c) => (
              <span key={c.symbol} className="tag amber mono" title={c.reason}>
                {c.symbol} · {tr(lang, 'Cooldown', 'Cooldown')} {Math.ceil(c.remaining_secs / 60)}m
              </span>
            ))}
          </div>
        </section>
      )}

      {/* Keep unused import warning clean */}
      {false && fmtPct(0)}
    </div>
  );
};
