import React, { useState } from 'react';
import {
  Activity,
  CandlestickChart as ChartIcon,
  FileText,
  FlaskConical,
  Lock,
  Pause,
  Play,
  RefreshCw,
  ShieldCheck,
  SlidersHorizontal,
} from 'lucide-react';
import { useObservatoryStream } from './hooks/useObservatoryStream';
import { PipelineLiveView } from './views/PipelineLiveView';
import { MarketChartView } from './views/MarketChartView';
import { PositionsOrdersView } from './views/PositionsOrdersView';
import { DecisionsTradesView } from './views/DecisionsTradesView';
import { LearningRiskView } from './views/LearningRiskView';
import { ResearchLabView } from './views/ResearchLabView';
import { fmtUsdt, humanizeCode } from './lib/format';

type WorkspaceTab =
  | 'pipeline'
  | 'market'
  | 'positions'
  | 'decisions'
  | 'learning'
  | 'research';

export const App: React.FC = () => {
  const {
    snapshot,
    viewer,
    status,
    error,
    tickCount,
    paused,
    togglePause,
    refreshNow,
  } = useObservatoryStream();

  const [tab, setTab] = useState<WorkspaceTab>('pipeline');
  const [selectedMarketSymbol, setSelectedMarketSymbol] = useState<string>('BTCUSDT');

  const handleInspectMarket = (sym: string) => {
    setSelectedMarketSymbol(sym);
    setTab('market');
  };

  const health = snapshot?.health;
  const portfolio = snapshot?.portfolio;

  const modeTone =
    health?.operational_mode === 'emergency'
      ? 'scarlet'
      : health?.operational_mode === 'defensive' ||
          health?.operational_mode === 'capital_preservation'
        ? 'amber'
        : 'emerald';

  const execTone =
    health?.execution_mode === 'live'
      ? 'scarlet'
      : health?.execution_mode === 'shadow'
        ? 'amber'
        : 'cobalt';

  const streamTone =
    status === 'live'
      ? 'emerald'
      : status === 'paused' || status === 'reconnecting'
        ? 'amber'
        : status === 'error'
          ? 'scarlet'
          : 'cobalt';

  return (
    <div className="app-shell">
      {/* Persistent Top Operational Rail */}
      <header className="topbar">
        <div className="topbar-brand">
          <svg
            className="brand-mark"
            viewBox="0 0 24 24"
            fill="none"
            aria-hidden="true"
          >
            <rect x="1.5" y="1.5" width="21" height="21" rx="4" fill="#121e30" stroke="rgba(224,236,250,0.22)" />
            <path d="M5 12H10L13 8H19" stroke="#4a94ec" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round" />
            <path d="M10 12L13 16H19" stroke="#2ebe7b" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" />
            <circle cx="5" cy="12" r="2" fill="#eff4fa" />
            <circle cx="19" cy="8" r="2" fill="#4a94ec" />
            <circle cx="19" cy="16" r="2" fill="#2ebe7b" />
          </svg>
          <span className="brand-title">Trading Engine Observatory</span>
          {health && (
            <>
              <span className={`tag ${execTone} mono`}>
                {health.execution_mode.toUpperCase()}
              </span>
              <span className={`tag ${modeTone}`}>
                {humanizeCode(health.operational_mode)}
              </span>
            </>
          )}
        </div>

        {health && portfolio && (
          <div className="topbar-metrics" aria-label="Key live telemetry">
            <div className="top-kv">
              <span className="top-kv-label">Equity</span>
              <span className="top-kv-value">{fmtUsdt(portfolio.equity_usdt)}</span>
            </div>
            <div className="top-kv">
              <span className="top-kv-label">Tier</span>
              <span className="top-kv-value">{health.capital_profile.tier.toUpperCase()}</span>
            </div>
            <div className="top-kv">
              <span className="top-kv-label">Daily DD</span>
              <span className="top-kv-value">{portfolio.daily_drawdown_pct}%</span>
            </div>
            <div className="top-kv">
              <span className="top-kv-label">VPS</span>
              <span className="top-kv-value">
                {health.resources.cpu_usage_pct.toFixed(0)}% CPU · {health.resources.process_ram_mb} MB
              </span>
            </div>
          </div>
        )}

        <div className="topbar-actions">
          {viewer && (
            <span className="tag cobalt mono" title={`Peer: ${viewer.peer_ip}`}>
              <Lock size={11} strokeWidth={1.8} />
              {viewer.tailscale_user ?? viewer.network}
            </span>
          )}
          <span className={`tag ${streamTone} mono`}>
            {status.toUpperCase()} {tickCount > 0 ? `#${tickCount}` : ''}
          </span>
          <button
            type="button"
            className="btn"
            onClick={togglePause}
            aria-label={paused ? 'Resume live stream' : 'Pause live stream'}
          >
            {paused ? <Play size={13} /> : <Pause size={13} />}
            {paused ? 'Resume' : 'Pause'}
          </button>
          <button
            type="button"
            className="btn"
            onClick={() => void refreshNow()}
            aria-label="Force snapshot refresh"
          >
            <RefreshCw size={13} />
          </button>
        </div>
      </header>

      {/* Persistent Left Navigation Rail */}
      <nav className="sidebar" aria-label="Observatory Workspaces">
        <div className="nav-list">
          <button
            type="button"
            className={`nav-item ${tab === 'pipeline' ? 'active' : ''}`}
            onClick={() => setTab('pipeline')}
          >
            <span className="nav-item-left">
              <Activity size={15} strokeWidth={1.65} />
              Pipeline Live
            </span>
            <span className="nav-badge">
              {snapshot?.latest_cycle?.funnel.total_tickers_fetched ?? 0}
            </span>
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'market' ? 'active' : ''}`}
            onClick={() => setTab('market')}
          >
            <span className="nav-item-left">
              <ChartIcon size={15} strokeWidth={1.65} />
              Market &amp; Quant
            </span>
            <span className="nav-badge">{snapshot?.tracked_symbols.length ?? 0}</span>
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'positions' ? 'active' : ''}`}
            onClick={() => setTab('positions')}
          >
            <span className="nav-item-left">
              <ShieldCheck size={15} strokeWidth={1.65} />
              Positions &amp; Orders
            </span>
            <span
              className={`nav-badge ${
                (snapshot?.active_positions.length ?? 0) > 0 ? 'emerald' : ''
              }`}
            >
              {snapshot?.active_positions.length ?? 0}
            </span>
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'decisions' ? 'active' : ''}`}
            onClick={() => setTab('decisions')}
          >
            <span className="nav-item-left">
              <FileText size={15} strokeWidth={1.65} />
              Decisions &amp; Trades
            </span>
            <span className="nav-badge">{snapshot?.recent_decisions.length ?? 0}</span>
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'learning' ? 'active' : ''}`}
            onClick={() => setTab('learning')}
          >
            <span className="nav-item-left">
              <SlidersHorizontal size={15} strokeWidth={1.65} />
              Learning &amp; Risk
            </span>
            <span
              className={`nav-badge ${
                snapshot?.performance.accountability.overconfidence_detected ? 'amber' : ''
              }`}
            >
              {snapshot?.learning.total_trades_learned ?? 0}
            </span>
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'research' ? 'active' : ''}`}
            onClick={() => setTab('research')}
          >
            <span className="nav-item-left">
              <FlaskConical size={15} strokeWidth={1.65} />
              Research Lab
            </span>
            <span className="nav-badge">{snapshot?.strategy_proposals.length ?? 0}</span>
          </button>
        </div>

        <div className="sidebar-footer">
          <div className="sidebar-meta-row">
            <span>Exchange</span>
            <span className="mono" title={health?.exchange_name ?? undefined}>
              {health?.exchange_name ?? '—'}
            </span>
          </div>
          <div className="sidebar-meta-row">
            <span>Latency</span>
            <span className="mono">{health ? `${health.exchange_latency_ms} ms` : '—'}</span>
          </div>
          <div className="sidebar-meta-row">
            <span>SQLite / Clock</span>
            <span className="mono">
              {health ? `${health.sqlite_ok ? 'OK' : 'ERR'} / ${health.clock_healthy ? 'OK' : 'DRIFT'}` : '—'}
            </span>
          </div>
          <div className="sidebar-meta-row">
            <span>Core Execution</span>
            <span className="mono ink-emerald">Read-Only</span>
          </div>
        </div>
      </nav>

      {/* Active Workspace Main Stage */}
      <main className="main-workspace">
        {health?.kill_switch_active && (
          <div className="notice-banner scarlet" role="alert">
            <strong>KILL SWITCH ACTIVE — New entries are halted by Risk Hard Limits.</strong>
            <span className="mono">Reset requires local operator CLI / config action.</span>
          </div>
        )}

        {error && (
          <div className="notice-banner amber" role="status">
            <span>Connection status: {error}</span>
            <button type="button" className="btn" onClick={() => void refreshNow()}>
              Retry Now
            </button>
          </div>
        )}

        {!snapshot ? (
          <div className="pane-body" style={{ padding: 28 }}>
            <h1 className="section-title" style={{ marginBottom: 14 }}>
              Connecting to Trading Engine Daemon…
            </h1>
            <div className="skeleton-line" style={{ width: '55%', marginBottom: 12 }} />
            <div className="skeleton-line" style={{ width: '100%', height: 180, marginBottom: 14 }} />
            <div className="skeleton-line" style={{ width: '80%' }} />
          </div>
        ) : (
          <>
            {tab === 'pipeline' && (
              <PipelineLiveView
                snapshot={snapshot}
                onInspectMarket={handleInspectMarket}
              />
            )}
            {tab === 'market' && (
              <MarketChartView
                snapshot={snapshot}
                selectedSymbol={selectedMarketSymbol}
                onSelectSymbol={setSelectedMarketSymbol}
              />
            )}
            {tab === 'positions' && (
              <PositionsOrdersView
                snapshot={snapshot}
                onInspectMarket={handleInspectMarket}
              />
            )}
            {tab === 'decisions' && (
              <DecisionsTradesView
                snapshot={snapshot}
                onInspectMarket={handleInspectMarket}
              />
            )}
            {tab === 'learning' && <LearningRiskView snapshot={snapshot} />}
            {tab === 'research' && (
              <ResearchLabView snapshot={snapshot} onRefresh={refreshNow} />
            )}
          </>
        )}
      </main>
    </div>
  );
};

export default App;
