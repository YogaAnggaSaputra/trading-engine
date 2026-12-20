import React, { useMemo } from 'react';
import { motion } from 'framer-motion';
import {
  Activity,
  ArrowUpRight,
  CandlestickChart,
  ChevronRight,
  Flame,
  ShieldCheck,
  TrendingDown,
  TrendingUp,
  Wifi,
  Zap,
} from 'lucide-react';
import type { ObservatorySnapshot } from '../types/observatory';
import type { WorkspaceTab } from '../components/MobileBottomNav';
import { AnimatedNumber } from '../components/AnimatedNumber';
import {
  ActivityDotMatrix,
  CapitalFlowWaveCard,
  EarningProcessRing,
  InsightsDualLineChart,
  PairConfidenceBars,
} from '../components/MotionVisuals';
import { fmtPct, fmtPrice, fmtUsdt, toNum } from '../lib/format';
import { tr, type Lang } from '../lib/i18n';

interface Props {
  snapshot: ObservatorySnapshot;
  status: string;
  lang: Lang;
  onNavigate: (tab: WorkspaceTab) => void;
  onInspectSymbol: (sym: string) => void;
  onOpenConnection: () => void;
}

export const AuroraHomeView: React.FC<Props> = ({
  snapshot,
  status,
  lang,
  onNavigate,
  onInspectSymbol,
  onOpenConnection,
}) => {
  const { health, portfolio, performance, active_positions, tracked_symbols, recent_decisions, recent_trades } = snapshot;

  const equity = toNum(portfolio.equity_usdt);
  const netPnl = toNum(performance.total_net_pnl_usdt);
  const unrealized = toNum(portfolio.total_unrealized_pnl);
  const winRatePct = performance.win_rate * 100;
  const ddPct = toNum(portfolio.daily_drawdown_pct);
  const fees = toNum(performance.total_fees_usdt);
  const tier = health.capital_profile.tier.toUpperCase();
  const maxLev = health.capital_profile.effective_max_leverage;
  const wsActive = snapshot.active_ws_streams?.length ?? 0;

  // Build real Deep-Scan top 4 pair confidence pill bars
  const confidenceBars = useMemo(() => {
    const evals = snapshot.latest_cycle?.evaluations ?? [];
    if (evals.length > 0) {
      return [...evals]
        .sort((a, b) => {
          const scoreA = tracked_symbols.find((s) => s.symbol === a.symbol)?.confidence ?? (a.passed_freshness ? 52 : 22);
          const scoreB = tracked_symbols.find((s) => s.symbol === b.symbol)?.confidence ?? (b.passed_freshness ? 52 : 22);
          return scoreB - scoreA;
        })
        .slice(0, 4)
        .map((c) => {
          const symMeta = tracked_symbols.find((s) => s.symbol === c.symbol);
          const conf = symMeta ? symMeta.confidence : (c.passed_freshness ? 52 : 20);
          return {
            symbol: c.symbol,
            pct: Math.max(12, Math.min(100, conf)),
            badge: c.terminal_stage === 'entered' ? 'ENTRY' : symMeta?.preferred_side ?? 'WAIT',
            hot: conf >= 58 || c.terminal_stage === 'entered',
          };
        });
    }
    return [...tracked_symbols]
      .sort((a, b) => b.confidence - a.confidence)
      .slice(0, 4)
      .map((s) => ({
        symbol: s.symbol,
        pct: Math.max(16, Math.min(100, s.confidence || 24)),
        badge: s.quarantined ? 'HOLD' : s.preferred_side ?? 'SCAN',
        hot: !s.quarantined && s.confidence >= 56,
      }));
  }, [snapshot.latest_cycle, tracked_symbols]);

  // Build real 70-cell dot-matrix pulse from decisions + trades
  const activityDots = useMemo(() => {
    const dots: number[] = [];
    const trades = [...recent_trades].slice(0, 14);
    const decs = [...recent_decisions].slice(0, 70);
    for (let i = 0; i < 70; i++) {
      if (i < trades.length) {
        dots.push(toNum(trades[i].net_pnl) >= 0 ? 2 : 1);
      } else if (i < decs.length) {
        const d = decs[i];
        dots.push(d.action === 'ENTER' || d.action === 'OPEN' ? 2 : 1);
      } else {
        dots.push(0);
      }
    }
    return dots;
  }, [recent_decisions, recent_trades]);

  // Build real equity vs peak series from recent trades (fallback smoothly to live equity)
  const { eqSeries, peakSeries } = useMemo(() => {
    if (recent_trades.length >= 2) {
      const sorted = [...recent_trades].reverse();
      let running = equity - sorted.reduce((acc, t) => acc + toNum(t.net_pnl), 0);
      let peak = Math.max(running, toNum(portfolio.peak_equity_usdt, running));
      const eq: number[] = [running];
      const pk: number[] = [peak];
      for (const t of sorted) {
        running += toNum(t.net_pnl);
        peak = Math.max(peak, running);
        eq.push(running);
        pk.push(peak);
      }
      return { eqSeries: eq, peakSeries: pk };
    }
    const peak = Math.max(equity, toNum(portfolio.peak_equity_usdt, equity));
    const base = Math.max(0.01, equity * 0.99);
    return {
      eqSeries: [base, base + (equity - base) * 0.4, equity, equity + unrealized],
      peakSeries: [peak, peak, peak, Math.max(peak, equity + unrealized)],
    };
  }, [equity, portfolio.peak_equity_usdt, recent_trades, unrealized]);

  const donutSegments = [
    { code: 'EQ', label: tr(lang, 'Ekuitas', 'Equity'), value: Math.max(0.1, equity), color: '#7c6bff' },
    { code: 'WIN', label: tr(lang, 'Win Rate', 'Win Rate'), value: Math.max(0.1, winRatePct / 20), color: '#4cf08d' },
    { code: 'FEE', label: tr(lang, 'Biaya', 'Fees'), value: Math.max(0.08, fees * 10), color: '#ffcb47' },
    { code: 'DD', label: tr(lang, 'Drawdown', 'Drawdown'), value: Math.max(0.08, ddPct), color: '#ff6088' },
  ];

  const liveColor =
    status === 'live' ? '#4cf08d' : status === 'stale' || status === 'reconnecting' ? '#ffcb47' : '#ff6088';

  const staleAborts = health.metrics.stale_guard_aborts ?? 0;
  const tp1Fails = health.metrics.tp1_verification_failures ?? 0;

  return (
    <div className="qo-aurora-home">
      {/* ── Hero Balance Aurora Zone (Ref Image 2 Right + Ref Image 1 Center) */}
      <motion.section
        className="qo-hero-card"
        initial={{ opacity: 0, y: 12, scale: 0.985 }}
        animate={{ opacity: 1, y: 0, scale: 1 }}
        transition={{ duration: 0.5, ease: [0.22, 1, 0.36, 1] }}
      >
        <div className="qo-hero-aurora-blob" aria-hidden="true" />
        <div className="qo-hero-top">
          <div className="qo-hero-tier-pill">
            <span className="qo-live-dot" style={{ background: liveColor, boxShadow: `0 0 12px ${liveColor}` }} />
            <span>{tier} · {maxLev}x</span>
          </div>
          <span className="qo-hero-mode mono">
            {health.execution_mode.toUpperCase()}
          </span>
        </div>

        <div className="qo-hero-label">
          {tr(lang, 'Total Ekuitas Tersedia', 'Available Equity')}
        </div>
        <div className="qo-hero-balance mono">
          <AnimatedNumber value={equity} prefix="$" decimals={equity < 100 ? 2 : 2} />
        </div>
        <div className={`qo-hero-pnl mono ${unrealized + netPnl >= 0 ? 'pos' : 'neg'}`}>
          <AnimatedNumber value={unrealized} prefix="$" signed decimals={equity < 50 ? 4 : 2} />
          <span> {tr(lang, 'floating', 'unrealized')} · {active_positions.length} {tr(lang, 'posisi', 'pos')}</span>
        </div>

        {/* 4 Circular White Quick-Action Pills (Ref Image 2 Right) */}
        <div className="qo-quick-actions">
          <motion.button type="button" className="qo-qa-item" whileTap={{ scale: 0.9 }} onClick={() => onNavigate('positions')}>
            <span className="qo-qa-circle"><ShieldCheck size={20} /></span>
            <span>{tr(lang, 'Posisi', 'Positions')}</span>
          </motion.button>
          <motion.button type="button" className="qo-qa-item" whileTap={{ scale: 0.9 }} onClick={() => onNavigate('market')}>
            <span className="qo-qa-circle"><CandlestickChart size={20} /></span>
            <span>{tr(lang, 'Chart', 'Chart')}</span>
          </motion.button>
          <motion.button type="button" className="qo-qa-item" whileTap={{ scale: 0.9 }} onClick={() => onNavigate('pipeline')}>
            <span className="qo-qa-circle"><Activity size={20} /></span>
            <span>{tr(lang, 'Alur', 'Pipeline')}</span>
          </motion.button>
          <motion.button type="button" className="qo-qa-item" whileTap={{ scale: 0.9 }} onClick={onOpenConnection}>
            <span className="qo-qa-circle"><Wifi size={20} /></span>
            <span>Tailscale</span>
          </motion.button>
        </div>
      </motion.section>

      {/* ── Horizontal Swipe Capital Flow Cards (Ref Image 1 Middle) */}
      <section className="qo-section">
        <div className="qo-section-head">
          <h2>{tr(lang, 'Arus Modal', 'Capital Flow')}</h2>
          <button type="button" className="qo-icon-arrow" onClick={() => onNavigate('decisions')} aria-label="Detail">
            <ChevronRight size={18} />
          </button>
        </div>
        <div className="qo-flow-scroll">
          <CapitalFlowWaveCard
            label={tr(lang, 'NET PNL', 'NET PNL')}
            value={fmtUsdt(netPnl, true)}
            sub={`${performance.total_trades} trades`}
            positive={netPnl >= 0}
            tone={netPnl >= 0 ? 'emerald' : 'plum'}
            icon={netPnl >= 0 ? <TrendingUp size={15} /> : <TrendingDown size={15} />}
            delay={0.04}
          />
          <CapitalFlowWaveCard
            label={tr(lang, 'WIN RATE', 'WIN RATE')}
            value={`${winRatePct.toFixed(1)}%`}
            sub={`${performance.wins}W / ${performance.losses}L`}
            positive={winRatePct >= 45}
            tone="violet"
            icon={<Zap size={15} />}
            delay={0.08}
          />
          <CapitalFlowWaveCard
            label={tr(lang, 'DRAWDOWN', 'DRAWDOWN')}
            value={fmtPct(ddPct, 2)}
            sub={tr(lang, 'harian', 'daily')}
            positive={ddPct < 2}
            tone={ddPct >= 2 ? 'plum' : 'amber'}
            icon={<Flame size={15} />}
            delay={0.12}
          />
        </div>
      </section>

      {/* ── Live Active Positions Strip (if any) */}
      {active_positions.length > 0 && (
        <section className="qo-section">
          <div className="qo-section-head">
            <h2>{tr(lang, 'Posisi Aktif', 'Active Positions')}</h2>
            <span className={`qo-status-chip ${tp1Fails > 0 ? 'warn' : 'ok'}`}>
              {tp1Fails > 0 ? `TP1 WARN (${tp1Fails})` : tr(lang, 'SL + TP1 Dijaga', 'SL + TP1 Guarded')}
            </span>
          </div>
          <div className="qo-pos-stack">
            {active_positions.map((pos) => {
              const liveMeta = snapshot.position_live_meta?.[pos.symbol];
              const upnl = toNum(liveMeta?.unrealized_pnl_usdt ?? pos.realized_pnl);
              const tp1Status = pos.tp_unprotected
                ? 'UNPROTECTED!'
                : pos.tp1_exchange_status === 'resting'
                  ? 'TP1 RESTING'
                  : 'INTERNAL';
              return (
                <motion.button
                  key={pos.position_id}
                  type="button"
                  className="qo-pos-row"
                  whileTap={{ scale: 0.97 }}
                  onClick={() => onInspectSymbol(pos.symbol)}
                >
                  <div className={`qo-side-orb ${pos.side === 'LONG' ? 'long' : 'short'}`}>
                    {pos.side === 'LONG' ? 'L' : 'S'}
                  </div>
                  <div className="qo-pos-mid">
                    <strong>{pos.symbol} <small>{pos.leverage}x</small></strong>
                    <span className={pos.tp_unprotected ? 'neg' : ''}>
                      Entry {fmtPrice(pos.entry_price)} · {tp1Status}
                    </span>
                  </div>
                  <div className={`qo-pos-right mono ${upnl >= 0 ? 'pos' : 'neg'}`}>
                    <strong>{fmtUsdt(upnl, true)}</strong>
                    <small>SL {fmtPrice(pos.active_sl)}</small>
                  </div>
                </motion.button>
              );
            })}
          </div>
        </section>
      )}

      {/* ── Segmented Donut Breakdown (Ref Image 1 Middle) */}
      <EarningProcessRing
        centerValue={`${wsActive}`}
        centerLabel={tr(lang, 'WS Stream', 'WS Streams')}
        headlinePct={`${winRatePct.toFixed(0)}%`}
        segments={donutSegments}
      />

      {/* ── Insights Dual-Line Chart (Ref Image 2 Middle) */}
      <InsightsDualLineChart
        title={tr(lang, 'Kurva Pertumbuhan', 'Equity Insights')}
        primaryLabel={tr(lang, 'Ekuitas', 'Equity')}
        secondaryLabel={tr(lang, 'Puncak', 'Peak')}
        totalText={fmtUsdt(equity)}
        primarySeries={eqSeries}
        secondarySeries={peakSeries}
      />

      {/* ── Vertical Pill Confidence Bars (Ref Image 2 Left - Split sending style!) */}
      {confidenceBars.length > 0 && (
        <PairConfidenceBars
          title={tr(lang, 'Radar Deep-Scan', 'Deep-Scan Radar')}
          subtitle={tr(lang, 'Tap koin untuk buka candlestick chart', 'Tap a pair to open candlestick chart')}
          items={confidenceBars}
          onPickSymbol={onInspectSymbol}
        />
      )}

      {/* ── Dot-Matrix Activity Heatmap (Ref Image 2 Middle - Contributions style!) */}
      <ActivityDotMatrix
        title={tr(lang, 'Aktivitas Mesin', 'Engine Activity')}
        statText={`${recent_decisions.length} scans · ${staleAborts} guard`}
        values={activityDots}
      />

      {/* ── Tracked Markets List (Ref Image 2 Right bottom list!) */}
      <section className="qo-glass-card">
        <div className="qo-card-row">
          <span className="qo-card-title">{tr(lang, 'Market Terpantau', 'Tracked Pairs')}</span>
          <span className="qo-card-stat mono">{tracked_symbols.length} pair</span>
        </div>
        <div className="qo-market-list">
          {tracked_symbols.slice(0, 6).map((s) => (
            <motion.button
              key={s.symbol}
              type="button"
              className="qo-market-row"
              whileTap={{ scale: 0.98 }}
              onClick={() => onInspectSymbol(s.symbol)}
            >
              <span className="qo-coin-badge">{s.symbol.replace(/USDT$/, '').slice(0, 3)}</span>
              <div className="qo-market-mid">
                <strong>{s.symbol}</strong>
                <small>
                  {s.quarantined
                    ? 'Quarantined'
                    : `${s.regime ?? 'scan'} · ${Math.round(s.confidence)}% conf`}
                </small>
              </div>
              <div className="qo-market-right mono">
                <strong>{fmtPrice(s.last_price)}</strong>
                <ArrowUpRight size={14} />
              </div>
            </motion.button>
          ))}
        </div>
      </section>
    </div>
  );
};
