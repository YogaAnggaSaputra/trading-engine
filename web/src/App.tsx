import React, { useEffect, useState } from 'react';
import { AnimatePresence, MotionConfig, motion } from 'framer-motion';
import {
  Activity,
  CandlestickChart as ChartIcon,
  FileText,
  FlaskConical,
  LayoutDashboard,
  Lock,
  Pause,
  Play,
  RefreshCw,
  Server,
  ShieldCheck,
  SlidersHorizontal,
  Wifi,
} from 'lucide-react';
import { StatusBar, Style } from '@capacitor/status-bar';
import { useObservatoryStream } from './hooks/useObservatoryStream';
import { useUiPrefs } from './hooks/useUiPrefs';
import { OverviewView } from './views/OverviewView';
import { AuroraHomeView } from './views/AuroraHomeView';
import { PipelineLiveView } from './views/PipelineLiveView';
import { MarketChartView } from './views/MarketChartView';
import { PositionsOrdersView } from './views/PositionsOrdersView';
import { DecisionsTradesView } from './views/DecisionsTradesView';
import { LearningRiskView } from './views/LearningRiskView';
import { ResearchLabView } from './views/ResearchLabView';
import { MobileBottomNav, type WorkspaceTab } from './components/MobileBottomNav';
import { SystemHealthDrawer } from './components/SystemHealthDrawer';
import { AlertToasts } from './components/AlertToasts';
import { LaunchSplash } from './components/LaunchSplash';
import { ConnectionSheet } from './components/ConnectionSheet';
import { isNativeCapacitorApp, loadConnectionConfig } from './lib/connection';
import { fmtUsdt } from './lib/format';
import { tr, translateOperationalMode } from './lib/i18n';

export const App: React.FC = () => {
  const prefs = useUiPrefs();
  const { lang, density } = prefs;

  const {
    snapshot,
    viewer,
    status,
    error,
    dataAgeMs,
    tickCount,
    reconnectAttempt,
    reconnectCount,
    paused,
    toasts,
    dismissToast,
    togglePause,
    refreshNow,
  } = useObservatoryStream(prefs.soundAlerts);

  const [tab, setTab] = useState<WorkspaceTab>('overview');
  const [selectedMarketSymbol, setSelectedMarketSymbol] = useState<string>('BTCUSDT');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [connOpen, setConnOpen] = useState(false);
  const [showSplash, setShowSplash] = useState<boolean>(() => isNativeCapacitorApp() || window.innerWidth <= 900);

  useEffect(() => {
    if (isNativeCapacitorApp()) {
      void StatusBar.setStyle({ style: Style.Dark }).catch(() => {});
      void StatusBar.setBackgroundColor({ color: '#080713' }).catch(() => {});
      if (!loadConnectionConfig().baseUrl) {
        const t = window.setTimeout(() => setConnOpen(true), 1550);
        return () => window.clearTimeout(t);
      }
    }
  }, []);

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
      : status === 'paused' || status === 'reconnecting' || status === 'stale'
        ? 'amber'
        : status === 'error'
          ? 'scarlet'
          : 'cobalt';

  const ageSecs = dataAgeMs !== null ? (dataAgeMs / 1000).toFixed(1) : null;
  const streamBadgeLabel =
    status === 'live'
      ? 'LIVE'
      : status === 'stale'
        ? `STALE ${dataAgeMs !== null ? `${Math.floor(dataAgeMs / 1000)}s` : ''}`.trim()
        : status === 'reconnecting'
          ? `RECONNECTING ${reconnectAttempt > 0 ? `#${reconnectAttempt}` : ''}`.trim()
          : status === 'paused'
            ? 'PAUSED'
            : status === 'error'
              ? 'OFFLINE'
              : 'CONNECTING';
  const streamBadgeTitle =
    ageSecs !== null
      ? `SSE ${status.toUpperCase()} · data age ${ageSecs}s · ${tickCount} frames · ${reconnectCount} reconnects`
      : `SSE ${status.toUpperCase()} · ${reconnectCount} reconnects`;

  const usedW = snapshot?.rate_limit_used_weight ?? 0;
  const maxW = snapshot?.rate_limit_max_weight ?? 2400;

  return (
    <MotionConfig reducedMotion="user">
      {/* GPU-composited drifting aurora background */}
      <div className="qo-ambient-canvas" aria-hidden="true">
        <span className="qo-aurora-orb one" />
        <span className="qo-aurora-orb two" />
        <span className="qo-aurora-orb three" />
      </div>

      <AnimatePresence>
        {showSplash && <LaunchSplash onDone={() => setShowSplash(false)} />}
      </AnimatePresence>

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
            <rect
              x="1.5"
              y="1.5"
              width="21"
              height="21"
              rx="4"
              fill="#141b26"
              stroke="rgba(214,224,238,0.22)"
            />
            <path
              d="M5 12H10L13 8H19"
              stroke="#5ba4f5"
              strokeWidth="2.1"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
            <path
              d="M10 12L13 16H19"
              stroke="#2ec486"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
            <circle cx="5" cy="12" r="2" fill="#f2f5f9" />
            <circle cx="19" cy="8" r="2" fill="#5ba4f5" />
            <circle cx="19" cy="16" r="2" fill="#2ec486" />
          </svg>
          <span className="brand-title">Trading Observatory</span>
          {health && (
            <>
              <span className={`tag ${execTone} mono`}>
                {health.execution_mode.toUpperCase()}
              </span>
              <span className={`tag ${modeTone} desktop-only-inline`}>
                {translateOperationalMode(health.operational_mode, lang)}
              </span>
            </>
          )}
        </div>

        {/* Desktop Telemetry Strip */}
        {health && portfolio && (
          <div className="topbar-metrics" aria-label="Key live telemetry">
            <div className="top-kv">
              <span className="top-kv-label">{tr(lang, 'Saldo', 'Equity')}</span>
              <span className="top-kv-value">{fmtUsdt(portfolio.equity_usdt)}</span>
            </div>
            <div className="top-kv">
              <span className="top-kv-label">Tier</span>
              <span className="top-kv-value">{health.capital_profile.tier.toUpperCase()}</span>
            </div>
            <div className="top-kv">
              <span className="top-kv-label">DD</span>
              <span className="top-kv-value">{portfolio.daily_drawdown_pct}%</span>
            </div>
            <div className="top-kv">
              <span className="top-kv-label">VPS</span>
              <span className="top-kv-value">
                {health.resources.cpu_usage_pct.toFixed(0)}% · {health.resources.process_ram_mb}MB
              </span>
            </div>
            <div className="top-kv">
              <span className="top-kv-label">API</span>
              <span className="top-kv-value">
                {usedW}/{maxW}
              </span>
            </div>
          </div>
        )}

        {/* Mobile/Tablet Compact Persistent KPI (always visible on small viewports) */}
        {portfolio && (
          <div className="topbar-mobile-kpi mono" aria-label="Compact mobile telemetry">
            <strong>{fmtUsdt(portfolio.equity_usdt)}</strong>
            <span className="ink-muted">DD {portfolio.daily_drawdown_pct}%</span>
          </div>
        )}

        <div className="topbar-actions">
          {/* Desktop Language & Detail Quick Toggle */}
          <div className="tab-bar desktop-only-flex" aria-label={tr(lang, 'Bahasa', 'Language')}>
            <button
              type="button"
              className={`tab-btn ${lang === 'id' ? 'active' : ''}`}
              onClick={() => prefs.setLang('id')}
            >
              ID
            </button>
            <button
              type="button"
              className={`tab-btn ${lang === 'en' ? 'active' : ''}`}
              onClick={() => prefs.setLang('en')}
            >
              EN
            </button>
          </div>

          <div className="tab-bar desktop-only-flex" aria-label={tr(lang, 'Mode tampilan', 'Detail mode')}>
            <button
              type="button"
              className={`tab-btn ${density === 'simple' ? 'active' : ''}`}
              onClick={() => prefs.setDensity('simple')}
            >
              {tr(lang, 'Ringkas', 'Simple')}
            </button>
            <button
              type="button"
              className={`tab-btn ${density === 'pro' ? 'active' : ''}`}
              onClick={() => prefs.setDensity('pro')}
            >
              Pro
            </button>
          </div>

          {viewer && (
            <span className="tag cobalt mono desktop-only-inline" title={`Peer: ${viewer.peer_ip}`}>
              <Lock size={11} strokeWidth={1.8} />
              {viewer.tailscale_user ?? viewer.network}
            </span>
          )}

          <span className={`tag ${streamTone} mono`} title={streamBadgeTitle}>
            {streamBadgeLabel}
          </span>

          <button
            type="button"
            className="btn desktop-only-flex"
            onClick={togglePause}
            aria-label={paused ? tr(lang, 'Lanjutkan stream', 'Resume live stream') : tr(lang, 'Jeda stream', 'Pause live stream')}
          >
            {paused ? <Play size={13} /> : <Pause size={13} />}
          </button>

          <button
            type="button"
            className="btn desktop-only-flex"
            onClick={() => void refreshNow()}
            aria-label={tr(lang, 'Sinkronkan sekarang', 'Force snapshot refresh')}
          >
            <RefreshCw size={13} />
          </button>

          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setDrawerOpen(true)}
            aria-label={tr(lang, 'Buka status sistem & pengaturan', 'Open system health and controls')}
          >
            <Server size={14} />
            <span className="desktop-only-inline">{tr(lang, 'Sistem', 'System')}</span>
          </button>
        </div>
      </header>

      {/* Persistent Left Navigation Rail (Desktop > 860px) */}
      <nav className="sidebar" aria-label="Observatory Workspaces">
        <div className="nav-list">
          <button
            type="button"
            className={`nav-item ${tab === 'overview' ? 'active' : ''}`}
            onClick={() => setTab('overview')}
          >
            <span className="nav-item-left">
              <LayoutDashboard size={15} strokeWidth={1.7} />
              {tr(lang, 'Beranda', 'Overview')}
            </span>
            {(snapshot?.active_positions.length ?? 0) > 0 && (
              <span className="nav-badge emerald">{snapshot?.active_positions.length}</span>
            )}
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'pipeline' ? 'active' : ''}`}
            onClick={() => setTab('pipeline')}
          >
            <span className="nav-item-left">
              <Activity size={15} strokeWidth={1.7} />
              {tr(lang, 'Alur Scan', 'Pipeline Live')}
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
              <ChartIcon size={15} strokeWidth={1.7} />
              {tr(lang, 'Chart & Pasar', 'Market & Quant')}
            </span>
            <span className="nav-badge">{snapshot?.tracked_symbols.length ?? 0}</span>
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'positions' ? 'active' : ''}`}
            onClick={() => setTab('positions')}
          >
            <span className="nav-item-left">
              <ShieldCheck size={15} strokeWidth={1.7} />
              {tr(lang, 'Posisi & Order', 'Positions & Orders')}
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
              <FileText size={15} strokeWidth={1.7} />
              {tr(lang, 'Keputusan & Trade', 'Decisions & Trades')}
            </span>
            <span className="nav-badge">{snapshot?.recent_decisions.length ?? 0}</span>
          </button>

          <button
            type="button"
            className={`nav-item ${tab === 'learning' ? 'active' : ''}`}
            onClick={() => setTab('learning')}
          >
            <span className="nav-item-left">
              <SlidersHorizontal size={15} strokeWidth={1.7} />
              {tr(lang, 'Risiko & Kalibrasi', 'Learning & Risk')}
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
              <FlaskConical size={15} strokeWidth={1.7} />
              {tr(lang, 'Lab Riset', 'Research Lab')}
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
              {health
                ? `${health.sqlite_ok ? 'OK' : 'ERR'} / ${snapshot?.clock_drift_ms ?? 0}ms`
                : '—'}
            </span>
          </div>
          <div className="sidebar-meta-row">
            <span>{tr(lang, 'Eksekusi Core', 'Core Execution')}</span>
            <span className="mono ink-emerald">Read-Only</span>
          </div>
        </div>
      </nav>

      {/* Active Workspace Main Stage */}
      <main className="main-workspace">
        {health?.kill_switch_active && (
          <div className="notice-banner scarlet" role="alert">
            <strong>
              {tr(
                lang,
                'KILL SWITCH AKTIF — Entry baru dihentikan otomatis oleh Batas Risiko Mutlak.',
                'KILL SWITCH ACTIVE — New entries are halted by Risk Hard Limits.',
              )}
            </strong>
            <span className="mono">
              {tr(lang, 'Reset hanya via Operator CLI lokal VPS.', 'Reset requires local operator CLI.')}
            </span>
          </div>
        )}

        {snapshot?.insufficient_capital_floor && snapshot.insufficient_capital_note && (
          <div className="notice-banner amber" role="status">
            <strong>{tr(lang, 'Batas Modal Minimal Nano:', 'Nano Capital Floor Active:')}</strong>
            <span>{snapshot.insufficient_capital_note}</span>
          </div>
        )}

        {error && (
          <div className="notice-banner amber" role="status">
            <span>
              {tr(lang, 'Status koneksi:', 'Connection status:')} {error}
            </span>
            <button type="button" className="btn" onClick={() => void refreshNow()}>
              {tr(lang, 'Coba Lagi', 'Retry Now')}
            </button>
          </div>
        )}

        {!snapshot ? (
          <motion.div
            className="qo-glass-card"
            initial={{ opacity: 0, y: 18 }}
            animate={{ opacity: 1, y: 0 }}
            style={{ margin: '18px 4px', textAlign: 'center', padding: '32px 22px' }}
          >
            <span className="qo-circle-icon purple" style={{ margin: '0 auto 14px' }}>
              <Wifi size={22} />
            </span>
            <h1 style={{ fontSize: 19, margin: '0 0 8px', color: '#fff' }}>
              {tr(lang, 'Hubungkan ke VPS via Tailscale', 'Connect to VPS via Tailscale')}
            </h1>
            <p style={{ fontSize: 12.5, color: 'rgba(235,234,248,0.68)', margin: '0 0 20px' }}>
              {tr(
                lang,
                'Pastikan Tailscale aktif di HP dan VPS, lalu masukkan alamat IP Tailscale engine kamu.',
                'Ensure Tailscale is active on phone and VPS, then enter your engine Tailscale IP.',
              )}
            </p>
            <div style={{ display: 'flex', justifyContent: 'center', gap: 10 }}>
              <motion.button
                type="button"
                className="qo-pill-btn white"
                style={{ padding: '0 22px' }}
                whileTap={{ scale: 0.95 }}
                onClick={() => setConnOpen(true)}
              >
                <Wifi size={16} />
                {tr(lang, 'Atur Tailscale', 'Setup Tailscale')}
              </motion.button>
              <motion.button
                type="button"
                className="qo-pill-btn ghost"
                style={{ padding: '0 18px' }}
                whileTap={{ scale: 0.95 }}
                onClick={() => void refreshNow()}
              >
                {tr(lang, 'Coba Lagi', 'Retry')}
              </motion.button>
            </div>
          </motion.div>
        ) : (
          <AnimatePresence mode="wait">
            <motion.div
              key={tab}
              initial={{ opacity: 0, y: 12 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -8 }}
              transition={{ duration: 0.24, ease: [0.22, 1, 0.36, 1] }}
            >
              {tab === 'overview' && (
                <>
                  <AuroraHomeView
                    snapshot={snapshot}
                    status={status}
                    lang={lang}
                    onNavigate={setTab}
                    onInspectSymbol={handleInspectMarket}
                    onOpenConnection={() => setConnOpen(true)}
                  />
                  <div className="qo-desktop-overview">
                    <OverviewView
                      snapshot={snapshot}
                      lang={lang}
                      onNavigate={setTab}
                      onInspectMarket={handleInspectMarket}
                    />
                  </div>
                </>
              )}
              {tab === 'pipeline' && (
                <PipelineLiveView
                  snapshot={snapshot}
                  onInspectMarket={handleInspectMarket}
                  lang={lang}
                />
              )}
              {tab === 'market' && (
                <MarketChartView
                  snapshot={snapshot}
                  selectedSymbol={selectedMarketSymbol}
                  onSelectSymbol={setSelectedMarketSymbol}
                  lang={lang}
                  density={density}
                />
              )}
              {tab === 'positions' && (
                <PositionsOrdersView
                  snapshot={snapshot}
                  onInspectMarket={handleInspectMarket}
                  lang={lang}
                />
              )}
              {tab === 'decisions' && (
                <DecisionsTradesView
                  snapshot={snapshot}
                  onInspectMarket={handleInspectMarket}
                  lang={lang}
                />
              )}
              {tab === 'learning' && (
                <LearningRiskView snapshot={snapshot} lang={lang} density={density} />
              )}
              {tab === 'research' && (
                <ResearchLabView snapshot={snapshot} onRefresh={refreshNow} lang={lang} />
              )}
            </motion.div>
          </AnimatePresence>
        )}
      </main>

      {/* Signature Floating White Pill Bottom Dock */}
      <MobileBottomNav
        activeTab={tab}
        onSelect={setTab}
        openPositionsCount={snapshot?.active_positions.length ?? 0}
        decisionsCount={snapshot?.recent_decisions.length ?? 0}
        overconfidenceAlert={Boolean(snapshot?.performance.accountability.overconfidence_detected)}
        proposalsCount={snapshot?.strategy_proposals.length ?? 0}
        lang={lang}
        onOpenConnection={() => setConnOpen(true)}
      />

      {/* Tailscale VPS Connection Sheet */}
      <ConnectionSheet
        open={connOpen}
        onClose={() => setConnOpen(false)}
        peerIp={viewer?.peer_ip}
        status={status}
      />

      {/* Slide-Over System Health & Display Controls Drawer */}
      <SystemHealthDrawer
        open={drawerOpen}
        onClose={() => setDrawerOpen(false)}
        snapshot={snapshot}
        viewer={viewer}
        status={status}
        dataAgeMs={dataAgeMs}
        tickCount={tickCount}
        reconnectCount={reconnectCount}
        paused={paused}
        onTogglePause={togglePause}
        onRefresh={refreshNow}
        prefs={prefs}
      />

      {/* Real-Time SSE Event Toast Stack */}
      <AlertToasts toasts={toasts} onDismiss={dismissToast} lang={lang} />
    </div>
    </MotionConfig>
  );
};

export default App;
