import React, { useEffect } from 'react';
import {
  Bell,
  BellOff,
  Lock,
  Pause,
  Play,
  RefreshCw,
  Server,
  Sliders,
  X,
} from 'lucide-react';
import type { ObservatorySnapshot, TailscaleViewerInfo } from '../types/observatory';
import type { StreamStatus } from '../hooks/useObservatoryStream';
import type { UiPrefs } from '../hooks/useUiPrefs';
import { MeterBar } from './MeterBar';
import { fmtUptime, tr, translateOperationalMode } from '../lib/i18n';
import { fmtUsdt } from '../lib/format';

interface Props {
  open: boolean;
  onClose: () => void;
  snapshot: ObservatorySnapshot | null;
  viewer: TailscaleViewerInfo | null;
  status: StreamStatus;
  dataAgeMs: number | null;
  tickCount: number;
  reconnectCount: number;
  paused: boolean;
  onTogglePause: () => void;
  onRefresh: () => Promise<void>;
  prefs: UiPrefs;
}

export const SystemHealthDrawer: React.FC<Props> = ({
  open,
  onClose,
  snapshot,
  viewer,
  status,
  dataAgeMs,
  tickCount,
  reconnectCount,
  paused,
  onTogglePause,
  onRefresh,
  prefs,
}) => {
  const { lang } = prefs;

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  if (!open) return null;

  const health = snapshot?.health;
  const portfolio = snapshot?.portfolio;
  const res = health?.resources;
  const usedW = snapshot?.rate_limit_used_weight ?? 0;
  const maxW = snapshot?.rate_limit_max_weight ?? 2400;
  const wsStreams = snapshot?.active_ws_streams ?? [];
  const cfg = snapshot?.active_config;

  return (
    <div className="drawer-backdrop" onClick={onClose} role="presentation">
      <aside
        className="drawer-panel"
        role="dialog"
        aria-modal="true"
        aria-label={tr(lang, 'Status Sistem & Pengaturan Tampilan', 'System Health & Display Controls')}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="drawer-header">
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <Server size={16} strokeWidth={1.7} />
            <strong>{tr(lang, 'Status Sistem & Tampilan', 'System Health & Controls')}</strong>
          </div>
          <button
            type="button"
            className="btn btn-icon"
            onClick={onClose}
            aria-label={tr(lang, 'Tutup panel', 'Close panel')}
          >
            <X size={16} />
          </button>
        </div>

        <div className="drawer-body">
          {/* Display Preferences */}
          <div className="drawer-section">
            <div className="drawer-sec-title">
              <Sliders size={13} />
              {tr(lang, 'Preferensi Antarmuka', 'Interface Preferences')}
            </div>

            <div className="drawer-control-row">
              <span>{tr(lang, 'Bahasa', 'Language')}</span>
              <div className="tab-bar">
                <button
                  type="button"
                  className={`tab-btn ${prefs.lang === 'id' ? 'active' : ''}`}
                  onClick={() => prefs.setLang('id')}
                >
                  ID
                </button>
                <button
                  type="button"
                  className={`tab-btn ${prefs.lang === 'en' ? 'active' : ''}`}
                  onClick={() => prefs.setLang('en')}
                >
                  EN
                </button>
              </div>
            </div>

            <div className="drawer-control-row">
              <span>{tr(lang, 'Mode Tampilan', 'Detail Level')}</span>
              <div className="tab-bar">
                <button
                  type="button"
                  className={`tab-btn ${prefs.density === 'simple' ? 'active' : ''}`}
                  onClick={() => prefs.setDensity('simple')}
                >
                  {tr(lang, 'Ringkas', 'Simple')}
                </button>
                <button
                  type="button"
                  className={`tab-btn ${prefs.density === 'pro' ? 'active' : ''}`}
                  onClick={() => prefs.setDensity('pro')}
                >
                  Pro
                </button>
              </div>
            </div>

            <div className="drawer-control-row">
              <span>{tr(lang, 'Suara Alert Live', 'Live Sound Alerts')}</span>
              <button
                type="button"
                className={`btn ${prefs.soundAlerts ? 'btn-primary' : ''}`}
                onClick={prefs.toggleSoundAlerts}
              >
                {prefs.soundAlerts ? <Bell size={13} /> : <BellOff size={13} />}
                {prefs.soundAlerts ? tr(lang, 'Aktif', 'On') : tr(lang, 'Mati', 'Off')}
              </button>
            </div>

            <div className="drawer-action-grid">
              <button type="button" className="btn" onClick={onTogglePause}>
                {paused ? <Play size={13} /> : <Pause size={13} />}
                {paused ? tr(lang, 'Lanjutkan Stream', 'Resume Stream') : tr(lang, 'Jeda Stream', 'Pause Stream')}
              </button>
              <button type="button" className="btn" onClick={() => void onRefresh()}>
                <RefreshCw size={13} />
                {tr(lang, 'Sinkron Sekarang', 'Refresh Now')}
              </button>
            </div>
          </div>

          {/* Account & Operational Status */}
          {health && portfolio && (
            <div className="drawer-section">
              <div className="drawer-sec-title">{tr(lang, 'Ringkasan Akun & Koneksi', 'Account & Connection')}</div>
              <div className="drawer-kv-list mono">
                <div>
                  <span>{tr(lang, 'Ekuitas / Tier', 'Equity / Tier')}</span>
                  <span>{fmtUsdt(portfolio.equity_usdt)} · {health.capital_profile.tier.toUpperCase()}</span>
                </div>
                <div>
                  <span>{tr(lang, 'Mode Eksekusi', 'Execution Mode')}</span>
                  <span>{health.execution_mode.toUpperCase()} {cfg?.testnet ? '(TESTNET)' : '(MAINNET)'}</span>
                </div>
                <div>
                  <span>{tr(lang, 'Mode Operasional', 'Operational Mode')}</span>
                  <span>{translateOperationalMode(health.operational_mode, lang)}</span>
                </div>
                <div>
                  <span>Exchange / Latency</span>
                  <span>{health.exchange_name} · {health.exchange_latency_ms} ms</span>
                </div>
                <div>
                  <span>SQLite / Clock Drift</span>
                  <span>
                    {health.sqlite_ok ? 'OK' : 'ERR'} / {snapshot?.clock_drift_ms ?? 0} ms
                  </span>
                </div>
                <div>
                  <span>{tr(lang, 'Uptime / SSE Stream', 'Uptime / Stream')}</span>
                  <span>
                    {fmtUptime(snapshot?.engine_uptime_secs, lang)} · {status.toUpperCase()}
                    {dataAgeMs !== null ? ` (${(dataAgeMs / 1000).toFixed(1)}s)` : ''} · {tickCount}f · {reconnectCount}r
                  </span>
                </div>
                <div>
                  <span>{tr(lang, 'Binance WS / REST/mnt', 'Binance WS / REST/min')}</span>
                  <span>
                    {snapshot?.ws_connected ? 'LIVE' : 'STANDBY'} ({wsStreams.length} sym
                    {(snapshot?.ws_grace_symbols_count ?? 0) > 0
                      ? `, ${snapshot?.ws_grace_symbols_count} grace`
                      : ''}
                    ) · REST {snapshot?.rest_refreshes_last_min ?? 0}/m
                  </span>
                </div>
                <div>
                  <span>{tr(lang, 'Umur Data Kandidat Tertua', 'Oldest Candidate Age')}</span>
                  <span>
                    {snapshot?.oldest_candidate_data_age_ms !== null &&
                    snapshot?.oldest_candidate_data_age_ms !== undefined
                      ? `${snapshot.oldest_candidate_data_age_ms} ms`
                      : '—'}
                  </span>
                </div>
                <div>
                  <span>{tr(lang, 'Notifikasi Luar', 'External Alerts')}</span>
                  <span>
                    TG: {cfg?.telegram_configured ? 'ON' : 'OFF'} · Webhook: {cfg?.webhook_configured ? 'ON' : 'OFF'}
                  </span>
                </div>
              </div>
            </div>
          )}

          {/* VPS & Rate-Limit Meters */}
          {res && (
            <div className="drawer-section">
              <div className="drawer-sec-title">{tr(lang, 'Kesehatan VPS & API Binance', 'VPS & Binance API Quota')}</div>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
                <MeterBar
                  label="VPS CPU"
                  value={res.cpu_usage_pct}
                  max={100}
                  rightText={`${res.cpu_usage_pct.toFixed(1)}%`}
                  compact
                />
                <MeterBar
                  label={`VPS RAM (${res.process_ram_mb} MB engine)`}
                  value={res.ram_usage_pct}
                  max={100}
                  rightText={`${res.used_ram_mb}/${res.total_ram_mb} MB`}
                  compact
                />
                <MeterBar
                  label={tr(lang, 'Kuota API Binance (1m)', 'Binance API Weight (1m)')}
                  value={usedW}
                  max={maxW}
                  rightText={`${usedW}/${maxW}`}
                  compact
                />
              </div>
            </div>
          )}

          {/* Subscribed WS Streams */}
          {wsStreams.length > 0 && (
            <div className="drawer-section">
              <div className="drawer-sec-title">
                {tr(lang, `Live WebSocket (${wsStreams.length} pair)`, `Live WebSocket (${wsStreams.length} pairs)`)}
              </div>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 5 }}>
                {wsStreams.map((sym) => (
                  <span key={sym} className="tag cobalt mono">
                    {sym}
                  </span>
                ))}
              </div>
            </div>
          )}

          {/* Security & Tailscale Identity */}
          <div className="drawer-section">
            <div className="drawer-sec-title">
              <Lock size={13} />
              {tr(lang, 'Keamanan Akses Privat', 'Private Access Security')}
            </div>
            <div className="drawer-kv-list mono">
              <div>
                <span>{tr(lang, 'Jaringan / Peer', 'Network / Peer')}</span>
                <span>{viewer ? `${viewer.network} (${viewer.peer_ip})` : '—'}</span>
              </div>
              {viewer?.tailscale_user && (
                <div>
                  <span>Tailscale User</span>
                  <span>{viewer.tailscale_user}</span>
                </div>
              )}
              <div>
                <span>{tr(lang, 'Kontrol Order', 'Order Controls')}</span>
                <span className="ink-emerald">{tr(lang, 'Read-Only Aman', 'Read-Only Safe')}</span>
              </div>
            </div>
          </div>
        </div>
      </aside>
    </div>
  );
};
