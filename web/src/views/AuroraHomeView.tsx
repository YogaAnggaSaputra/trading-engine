import React, { useMemo } from 'react';
import {
  Activity,
  CandlestickChart,
  Menu,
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
  CapitalFlowPair,
  ContributionDotGrid,
  EarningProcessRing,
  GoalProgressChart,
  SplitCapsuleBars,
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
  onOpenDrawer: () => void;
}

export const AuroraHomeView: React.FC<Props> = ({
  snapshot,
  status,
  lang,
  onNavigate,
  onInspectSymbol,
  onOpenConnection,
  onOpenDrawer,
}) => {
  const { health, portfolio, performance, active_positions, tracked_symbols, recent_decisions, recent_trades } = snapshot;

  const equity = toNum(portfolio.equity_usdt);
  const netPnl = toNum(performance.total_net_pnl_usdt);
  const winRatePct = performance.win_rate * 100;
  const ddPct = toNum(portfolio.daily_drawdown_pct);
  const fees = toNum(performance.total_fees_usdt);
  const tier = health.capital_profile.tier.toUpperCase();
  const wsActive = snapshot.active_ws_streams?.length ?? 0;

  // Build real Deep-Scan top 4 pair capsules
  const capsules = useMemo(() => {
    const sorted = [...tracked_symbols].sort((a, b) => b.confidence - a.confidence);
    return sorted.slice(0, 4).map((s) => ({
      symbol: s.symbol,
      pct: Math.max(8, Math.min(99, s.confidence || 20)),
      label: s.preferred_side === 'LONG' ? 'LNG' : s.preferred_side === 'SHORT' ? 'SHT' : 'SCN',
    }));
  }, [tracked_symbols]);

  // Build tight 65-dot activity matrix (0 empty, 1 striped violet WAIT/scan, 2 solid lime win/entry)
  const dots = useMemo(() => {
    const out: number[] = [];
    const trades = recent_trades.slice(0, 12);
    const decs = recent_decisions.slice(0, 65);
    for (let i = 0; i < 65; i++) {
      if (i < trades.length) {
        out.push(toNum(trades[i].net_pnl) >= 0 ? 2 : 1);
      } else if (i < decs.length) {
        out.push(decs[i].action === 'ENTER' || decs[i].action === 'OPEN' ? 2 : 1);
      } else {
        out.push(0);
      }
    }
    return out;
  }, [recent_decisions, recent_trades]);

  // Equity vs Peak curves from real trades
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
    const base = Math.max(0.01, equity * 0.992);
    return {
      eqSeries: [base, base + (equity - base) * 0.5, equity, equity],
      peakSeries: [peak, peak, peak, peak],
    };
  }, [equity, portfolio.peak_equity_usdt, recent_trades]);

  const liveLabel =
    status === 'live'
      ? 'LIVE'
      : status === 'stale'
        ? 'STALE'
        : status === 'reconnecting'
          ? 'SYNC'
          : 'OFFLINE';

  const statusTone = status === 'live' ? 'live' : status === 'stale' || status === 'reconnecting' ? 'warn' : 'err';

  const ringSegments = [
    { code: 'WIN', value: Math.max(0.2, winRatePct / 20), color: '#2EC27E', icon: 'W' },
    { code: 'EQ', value: Math.max(0.2, equity), color: '#4B5CE6', icon: '$' },
    { code: 'FEE', value: Math.max(0.12, fees * 10), color: '#E8B838', icon: 'F' },
    { code: 'DD', value: Math.max(0.12, ddPct), color: '#2FB3D6', icon: 'D' },
  ];

  return (
    <div className="ref-mobile-screen">
      {/* ── Top Royal-Violet Atmosphere Header (Ref Image 2 Right + Ref 1 Center) */}
      <header className="ref-hero">
        <div className="ref-topbar">
          <button type="button" className="ref-profile" onClick={onOpenConnection}>
            <span className="ref-avatar">QO</span>
            <span className="ref-profile-text">
              <strong>Quant Engine</strong>
              <small className={statusTone}>
                {liveLabel} · {tier} · {health.execution_mode.toUpperCase()}
              </small>
            </span>
          </button>
          <button type="button" className="ref-menu-circle" onClick={onOpenDrawer} aria-label="Menu">
            <Menu size={18} strokeWidth={2.2} />
          </button>
        </div>

        <div className="ref-balance-block">
          <span className="ref-balance-label">{tr(lang, 'Saldo tersedia', 'Available balance')}</span>
          <div className="ref-balance-num mono">
            <AnimatedNumber value={equity} prefix="$" decimals={2} />
          </div>
        </div>

        {/* 4 Clean Solid White Circle Actions (Ref Image 2 Right) */}
        <div className="ref-actions-row">
          <button type="button" className="ref-action" onClick={() => onNavigate('positions')}>
            <span className="ref-action-circle"><ShieldCheck size={18} strokeWidth={2} /></span>
            <span>{tr(lang, 'Posisi', 'Positions')}</span>
          </button>
          <button type="button" className="ref-action" onClick={() => onNavigate('market')}>
            <span className="ref-action-circle"><CandlestickChart size={18} strokeWidth={2} /></span>
            <span>Chart</span>
          </button>
          <button type="button" className="ref-action" onClick={() => onNavigate('pipeline')}>
            <span className="ref-action-circle"><Activity size={18} strokeWidth={2} /></span>
            <span>{tr(lang, 'Insights', 'Insights')}</span>
          </button>
          <button type="button" className="ref-action" onClick={onOpenConnection}>
            <span className="ref-action-circle"><Wifi size={18} strokeWidth={2} /></span>
            <span>Tailscale</span>
          </button>
        </div>
      </header>

      {/* ── Matte Dark Sheet Body (Ref Image 2 Right + Ref Image 1 Center) */}
      <div className="ref-sheet">
        <div className="ref-sheet-grab" />

        {/* Active Positions (only when open) */}
        {active_positions.length > 0 && (
          <section className="ref-list-block">
            <div className="ref-card-head">
              <h3>{tr(lang, 'Posisi Aktif', 'Active Positions')}</h3>
              <span className="ref-card-sub">{active_positions.length} open</span>
            </div>
            {active_positions.map((pos) => {
              const upnl = toNum(snapshot.position_live_meta?.[pos.symbol]?.unrealized_pnl_usdt ?? pos.realized_pnl);
              return (
                <button
                  key={pos.position_id}
                  type="button"
                  className="ref-asset-row"
                  onClick={() => onInspectSymbol(pos.symbol)}
                >
                  <span className={`ref-coin-circle ${pos.side === 'LONG' ? 'lng' : 'sht'}`}>
                    {pos.side === 'LONG' ? 'L' : 'S'}
                  </span>
                  <div className="ref-asset-mid">
                    <strong>{pos.symbol}</strong>
                    <small>
                      {pos.leverage}x · {pos.tp_unprotected ? 'TP1 UNPROTECTED' : pos.tp1_exchange_status === 'resting' ? 'TP1 RESTING' : 'INTERNAL'}
                    </small>
                  </div>
                  <div className="ref-asset-right mono">
                    <strong className={upnl >= 0 ? 'up' : 'dn'}>{fmtUsdt(upnl, true)}</strong>
                    <small>SL {fmtPrice(pos.active_sl)}</small>
                  </div>
                </button>
              );
            })}
          </section>
        )}

        {/* Capital Flow Side-by-Side Matte Pair (Ref Image 1 Center) */}
        <CapitalFlowPair
          tiles={[
            {
              eyebrow: tr(lang, 'NET PNL', 'NET PNL'),
              value: fmtUsdt(netPnl, true),
              delta: `${performance.total_trades} trades`,
              positive: netPnl >= 0,
              tone: 'indigo',
              badgeIcon: netPnl >= 0 ? <TrendingUp size={15} /> : <TrendingDown size={15} />,
            },
            {
              eyebrow: 'DRAWDOWN',
              value: fmtPct(ddPct, 2),
              delta: `${winRatePct.toFixed(0)}% win`,
              positive: ddPct < 2,
              tone: 'plum',
              badgeIcon: <Zap size={15} />,
            },
          ]}
        />

        {/* Clean Tracked Asset List (Ref Image 2 Right) */}
        <section className="ref-list-block">
          {tracked_symbols.slice(0, 5).map((s) => (
            <button
              key={s.symbol}
              type="button"
              className="ref-asset-row"
              onClick={() => onInspectSymbol(s.symbol)}
            >
              <span className="ref-coin-circle">{s.symbol.replace(/USDT$/, '').slice(0, 3)}</span>
              <div className="ref-asset-mid">
                <strong>{s.symbol.replace(/USDT$/, '')}</strong>
                <small>{s.symbol} · {s.regime ?? 'scan'}</small>
              </div>
              <div className="ref-asset-right mono">
                <strong>{fmtPrice(s.last_price)}</strong>
                <small>{Math.round(s.confidence)}%</small>
              </div>
            </button>
          ))}
        </section>

        {/* Segmented Earning Process Donut Ring (Ref Image 1 Center) */}
        <EarningProcessRing
          title={tr(lang, 'Proses Engine', 'Engine Process')}
          headlinePct={`${winRatePct.toFixed(0)}%`}
          centerValue={`${wsActive}`}
          centerSub="WS Live"
          segments={ringSegments}
        />

        {/* Goal Progress Dual-Line Chart (Ref Image 2 Center) */}
        <GoalProgressChart
          title={tr(lang, 'Perkembangan Saldo', 'Equity Progress')}
          totalLabel={fmtUsdt(equity)}
          primaryLabel={tr(lang, 'Ekuitas', 'Equity')}
          secondaryLabel={tr(lang, 'Puncak', 'Peak')}
          primarySeries={eqSeries}
          secondarySeries={peakSeries}
        />

        {/* Contributions Dot Matrix (Ref Image 2 Center) */}
        <ContributionDotGrid
          title={tr(lang, 'Aktivitas Scan', 'Contributions')}
          statText={`${recent_decisions.length} scans`}
          values={dots}
        />

        {/* Split Capsule Bars (Ref Image 2 Left) */}
        {capsules.length > 0 && (
          <SplitCapsuleBars
            title={tr(lang, 'Radar Sinyal', 'Signal Split')}
            items={capsules}
            onPick={onInspectSymbol}
          />
        )}
      </div>
    </div>
  );
};
