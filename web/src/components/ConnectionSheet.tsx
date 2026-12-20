import React, { useEffect, useState } from 'react';
import { AnimatePresence, motion } from 'framer-motion';
import { CheckCircle2, KeyRound, Loader2, Shield, Wifi, WifiOff, X } from 'lucide-react';
import {
  loadConnectionConfig,
  saveConnectionConfig,
  testTailscaleConnection,
  type ConnectionTestResult,
} from '../lib/connection';

interface Props {
  open: boolean;
  onClose: () => void;
  peerIp?: string | null;
  status: string;
}

export const ConnectionSheet: React.FC<Props> = ({ open, onClose, peerIp, status }) => {
  const [baseUrl, setBaseUrl] = useState(() => loadConnectionConfig().baseUrl);
  const [token, setToken] = useState(() => loadConnectionConfig().token);
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<ConnectionTestResult | null>(null);

  // Sync saved values every time sheet opens so stale React state never overwrites storage
  useEffect(() => {
    if (open) {
      const cfg = loadConnectionConfig();
      setBaseUrl(cfg.baseUrl);
      setToken(cfg.token);
      setResult(null);
    }
  }, [open]);

  const handleTest = async () => {
    setTesting(true);
    setResult(null);
    const res = await testTailscaleConnection(baseUrl, token);
    setResult(res);
    setTesting(false);
  };

  // Test FIRST before saving & firing SSE reconnect (prevents 3x concurrent race!)
  const handleSave = async () => {
    setTesting(true);
    setResult(null);
    const res = await testTailscaleConnection(baseUrl, token);
    setResult(res);
    setTesting(false);
    if (res.ok) {
      saveConnectionConfig({ baseUrl, token });
      window.setTimeout(onClose, 380);
    }
  };

  const handleForceSave = () => {
    saveConnectionConfig({ baseUrl, token });
    onClose();
  };

  return (
    <AnimatePresence>
      {open && (
        <motion.div
          className="qo-sheet-backdrop"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16 }}
          onClick={onClose}
        >
          <motion.div
            className="qo-sheet-panel"
            role="dialog"
            aria-label="Tailscale VPS Connection"
            initial={{ y: '100%' }}
            animate={{ y: 0 }}
            exit={{ y: '100%' }}
            transition={{ type: 'spring', stiffness: 320, damping: 32 }}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="qo-sheet-grab" />
            <div className="qo-sheet-head">
              <div className="qo-sheet-title-row">
                <span className="qo-circle-icon purple">
                  <Shield size={18} />
                </span>
                <div>
                  <strong>Koneksi Tailscale</strong>
                  <small>Status: {status.toUpperCase()}{peerIp ? ` · ${peerIp}` : ''}</small>
                </div>
              </div>
              <button type="button" className="qo-circle-btn dark" onClick={onClose} aria-label="Tutup">
                <X size={18} />
              </button>
            </div>

            <div className="qo-field-card">
              <label htmlFor="ts-url">
                <Wifi size={14} /> URL / IP Tailscale VPS
              </label>
              <input
                id="ts-url"
                type="text"
                inputMode="url"
                placeholder="http://100.x.y.z:8080"
                value={baseUrl}
                onChange={(e) => setBaseUrl(e.target.value)}
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
              />
              <small>Contoh: http://100.88.12.34:8080 atau https://ubuntu-puyt.tailnet.ts.net</small>
            </div>

            <div className="qo-field-card">
              <label htmlFor="ts-tok">
                <KeyRound size={14} /> Access Token (opsional)
              </label>
              <input
                id="ts-tok"
                type="password"
                placeholder="OBSERVATORY_ACCESS_TOKEN"
                value={token}
                onChange={(e) => setToken(e.target.value)}
                autoCapitalize="none"
                autoCorrect="off"
              />
              <small>Tersimpan hanya di perangkat ini — API key Binance tetap di VPS.</small>
            </div>

            {result && (
              <div className={`qo-conn-result ${result.ok ? 'ok' : 'err'}`}>
                {result.ok ? <CheckCircle2 size={16} /> : <WifiOff size={16} />}
                <div style={{ minWidth: 0 }}>
                  <strong>{result.message}</strong>
                  <small>
                    {result.latencyMs > 0 ? `${result.latencyMs}ms` : ''}
                    {result.mode ? ` · ${result.mode}` : ''}
                    {result.tier ? ` · Tier ${result.tier}` : ''}
                    {result.peerIp ? ` · ${result.peerIp}` : ''}
                  </small>
                  {!result.ok && (
                    <button
                      type="button"
                      onClick={handleForceSave}
                      style={{
                        display: 'block',
                        marginTop: 6,
                        padding: 0,
                        border: 0,
                        background: 'transparent',
                        color: '#ffffff',
                        textDecoration: 'underline',
                        fontSize: 11.5,
                        cursor: 'pointer',
                      }}
                    >
                      Tetap simpan alamat ini
                    </button>
                  )}
                </div>
              </div>
            )}

            <div className="qo-sheet-actions">
              <button
                type="button"
                className="qo-pill-btn ghost"
                onClick={handleTest}
                disabled={testing}
              >
                {testing ? <Loader2 size={16} className="qo-spin" /> : 'Test Koneksi'}
              </button>
              <button
                type="button"
                className="qo-pill-btn white"
                onClick={handleSave}
                disabled={testing}
              >
                Simpan &amp; Hubungkan
              </button>
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
};
