import React, { useState } from 'react';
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
  const initial = loadConnectionConfig();
  const [baseUrl, setBaseUrl] = useState(initial.baseUrl);
  const [token, setToken] = useState(initial.token);
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<ConnectionTestResult | null>(null);

  const handleTest = async () => {
    setTesting(true);
    setResult(null);
    const res = await testTailscaleConnection(baseUrl, token);
    setResult(res);
    setTesting(false);
  };

  const handleSave = async () => {
    saveConnectionConfig({ baseUrl, token });
    setTesting(true);
    const res = await testTailscaleConnection(baseUrl, token);
    setResult(res);
    setTesting(false);
    if (res.ok) {
      window.setTimeout(onClose, 550);
    }
  };

  return (
    <AnimatePresence>
      {open && (
        <motion.div
          className="qo-sheet-backdrop"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          onClick={onClose}
        >
          <motion.div
            className="qo-sheet-panel"
            role="dialog"
            aria-label="Tailscale VPS Connection"
            initial={{ y: '100%', opacity: 0.85 }}
            animate={{ y: 0, opacity: 1 }}
            exit={{ y: '100%', opacity: 0.85 }}
            transition={{ type: 'spring', stiffness: 260, damping: 28 }}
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
                type="url"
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
              <motion.div
                className={`qo-conn-result ${result.ok ? 'ok' : 'err'}`}
                initial={{ opacity: 0, y: 8 }}
                animate={{ opacity: 1, y: 0 }}
              >
                {result.ok ? <CheckCircle2 size={16} /> : <WifiOff size={16} />}
                <div>
                  <strong>{result.message}</strong>
                  <small>
                    {result.latencyMs > 0 ? `${result.latencyMs}ms` : ''}
                    {result.mode ? ` · ${result.mode}` : ''}
                    {result.tier ? ` · Tier ${result.tier}` : ''}
                    {result.peerIp ? ` · ${result.peerIp}` : ''}
                  </small>
                </div>
              </motion.div>
            )}

            <div className="qo-sheet-actions">
              <motion.button
                type="button"
                className="qo-pill-btn ghost"
                whileTap={{ scale: 0.96 }}
                onClick={handleTest}
                disabled={testing}
              >
                {testing ? <Loader2 size={16} className="qo-spin" /> : 'Test Koneksi'}
              </motion.button>
              <motion.button
                type="button"
                className="qo-pill-btn white"
                whileTap={{ scale: 0.96 }}
                onClick={handleSave}
                disabled={testing}
              >
                Simpan &amp; Hubungkan
              </motion.button>
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
};
