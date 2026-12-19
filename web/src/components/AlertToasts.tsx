import React from 'react';
import { AlertTriangle, CheckCircle2, Info, X } from 'lucide-react';
import type { EngineRealtimeEvent } from '../types/observatory';
import { fmtTime } from '../lib/format';
import { tr, type Lang } from '../lib/i18n';

interface Props {
  toasts: EngineRealtimeEvent[];
  onDismiss: (id: string) => void;
  lang: Lang;
}

export const AlertToasts: React.FC<Props> = ({ toasts, onDismiss, lang }) => {
  if (toasts.length === 0) return null;

  const describe = (ev: EngineRealtimeEvent): { title: string; tone: 'emerald' | 'amber' | 'scarlet' | 'cobalt' } => {
    switch (ev.kind) {
      case 'position_opened':
        return {
          title: tr(lang, `Posisi baru dibuka: ${ev.symbol}`, `Position opened: ${ev.symbol}`),
          tone: 'emerald',
        };
      case 'trade_closed':
        return {
          title: tr(lang, `Transaksi ditutup: ${ev.symbol}`, `Trade closed: ${ev.symbol}`),
          tone: 'cobalt',
        };
      case 'mode_changed':
        return {
          title: tr(lang, 'Mode operasional engine berubah', 'Operational mode changed'),
          tone: 'amber',
        };
      case 'liquidation':
        return {
          title: tr(lang, `Likuidasi besar terdeteksi: ${ev.symbol}`, `Liquidation event: ${ev.symbol}`),
          tone: 'scarlet',
        };
      default:
        return { title: `${ev.kind}: ${ev.symbol}`, tone: 'cobalt' };
    }
  };

  return (
    <div className="toast-stack" role="region" aria-live="polite" aria-label="Live alerts">
      {toasts.map((t) => {
        const info = describe(t);
        return (
          <div key={t.id} className={`toast-item ${info.tone}`}>
            <span className="toast-icon">
              {info.tone === 'emerald' ? (
                <CheckCircle2 size={15} />
              ) : info.tone === 'scarlet' || info.tone === 'amber' ? (
                <AlertTriangle size={15} />
              ) : (
                <Info size={15} />
              )}
            </span>
            <div className="toast-body">
              <div className="toast-title">{info.title}</div>
              <div className="toast-time mono">{fmtTime(t.at)}</div>
            </div>
            <button
              type="button"
              className="toast-close"
              aria-label={tr(lang, 'Tutup notifikasi', 'Dismiss alert')}
              onClick={() => onDismiss(t.id)}
            >
              <X size={14} />
            </button>
          </div>
        );
      })}
    </div>
  );
};
