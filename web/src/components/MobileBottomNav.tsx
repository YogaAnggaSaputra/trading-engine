import React, { useState } from 'react';
import { AnimatePresence, motion } from 'framer-motion';
import {
  Activity,
  CandlestickChart as ChartIcon,
  FileText,
  FlaskConical,
  Home,
  LayoutGrid,
  ShieldCheck,
  SlidersHorizontal,
  Wifi,
  X,
} from 'lucide-react';
import { tr, type Lang } from '../lib/i18n';

export type WorkspaceTab =
  | 'overview'
  | 'pipeline'
  | 'market'
  | 'positions'
  | 'decisions'
  | 'learning'
  | 'research';

interface Props {
  activeTab: WorkspaceTab;
  onSelect: (t: WorkspaceTab) => void;
  openPositionsCount: number;
  decisionsCount: number;
  overconfidenceAlert: boolean;
  proposalsCount: number;
  lang: Lang;
  onOpenConnection?: () => void;
}

export const MobileBottomNav: React.FC<Props> = ({
  activeTab,
  onSelect,
  openPositionsCount,
  decisionsCount,
  overconfidenceAlert,
  proposalsCount,
  lang,
  onOpenConnection,
}) => {
  const [moreOpen, setMoreOpen] = useState(false);

  const isMoreActive =
    activeTab === 'decisions' || activeTab === 'learning' || activeTab === 'research';

  const pick = (t: WorkspaceTab) => {
    onSelect(t);
    setMoreOpen(false);
  };

  const primaryTabs: { id: WorkspaceTab | 'more'; icon: React.ReactNode; label: string; active: boolean; dot?: string }[] = [
    { id: 'overview', icon: <Home size={20} strokeWidth={2.2} />, label: tr(lang, 'Beranda', 'Home'), active: activeTab === 'overview' && !moreOpen },
    { id: 'market', icon: <ChartIcon size={20} strokeWidth={2.1} />, label: 'Chart', active: activeTab === 'market' && !moreOpen },
    {
      id: 'positions',
      icon: <ShieldCheck size={20} strokeWidth={2.1} />,
      label: tr(lang, 'Posisi', 'Pos'),
      active: activeTab === 'positions' && !moreOpen,
      dot: openPositionsCount > 0 ? String(openPositionsCount) : undefined,
    },
    { id: 'pipeline', icon: <Activity size={20} strokeWidth={2.1} />, label: tr(lang, 'Alur', 'Flow'), active: activeTab === 'pipeline' && !moreOpen },
    {
      id: 'more',
      icon: <LayoutGrid size={20} strokeWidth={2.1} />,
      label: tr(lang, 'Menu', 'More'),
      active: isMoreActive || moreOpen,
      dot: overconfidenceAlert ? '!' : undefined,
    },
  ];

  return (
    <>
      <AnimatePresence>
        {moreOpen && (
          <motion.div
            className="mobile-sheet-backdrop qo-aurora-backdrop"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            onClick={() => setMoreOpen(false)}
            role="presentation"
          >
            <motion.div
              className="mobile-sheet qo-sheet-panel"
              role="dialog"
              aria-label={tr(lang, 'Menu Lainnya', 'More Workspaces')}
              initial={{ y: '100%' }}
              animate={{ y: 0 }}
              exit={{ y: '100%' }}
              transition={{ type: 'spring', stiffness: 280, damping: 28 }}
              onClick={(e) => e.stopPropagation()}
            >
              <div className="qo-sheet-grab" />
              <div className="mobile-sheet-head">
                <strong>{tr(lang, 'Workspace Lainnya', 'More Workspaces')}</strong>
                <button
                  type="button"
                  className="qo-circle-btn dark"
                  onClick={() => setMoreOpen(false)}
                  aria-label={tr(lang, 'Tutup', 'Close')}
                >
                  <X size={16} />
                </button>
              </div>
              <div className="mobile-sheet-grid">
                <button
                  type="button"
                  className={`mobile-sheet-item ${activeTab === 'decisions' ? 'active' : ''}`}
                  onClick={() => pick('decisions')}
                >
                  <FileText size={18} />
                  <div>
                    <div className="sheet-item-title">{tr(lang, 'Keputusan & Riwayat', 'Decisions & Trades')}</div>
                    <div className="sheet-item-sub">{tr(lang, 'Log WAIT, performa, biaya & export CSV', 'WAIT log, breakdown, fees & CSV export')}</div>
                  </div>
                  <span className="nav-badge">{decisionsCount}</span>
                </button>
                <button
                  type="button"
                  className={`mobile-sheet-item ${activeTab === 'learning' ? 'active' : ''}`}
                  onClick={() => pick('learning')}
                >
                  <SlidersHorizontal size={18} />
                  <div>
                    <div className="sheet-item-title">{tr(lang, 'Risiko & Kalibrasi', 'Risk & Learning')}</div>
                    <div className="sheet-item-sub">{tr(lang, 'Drawdown, Tier, VPS, Config & Prediksi', 'Drawdown, Tier, VPS, Config & Predictions')}</div>
                  </div>
                  {overconfidenceAlert && <span className="nav-badge amber">!</span>}
                </button>
                <button
                  type="button"
                  className={`mobile-sheet-item ${activeTab === 'research' ? 'active' : ''}`}
                  onClick={() => pick('research')}
                >
                  <FlaskConical size={18} />
                  <div>
                    <div className="sheet-item-title">{tr(lang, 'Lab Riset & Backtest', 'Research Lab')}</div>
                    <div className="sheet-item-sub">{tr(lang, 'Backtest, Walk-Forward & Strategi', 'Backtest, Walk-Forward & Proposals')}</div>
                  </div>
                  <span className="nav-badge">{proposalsCount}</span>
                </button>
                {onOpenConnection && (
                  <button
                    type="button"
                    className="mobile-sheet-item"
                    onClick={() => {
                      setMoreOpen(false);
                      onOpenConnection();
                    }}
                  >
                    <Wifi size={18} />
                    <div>
                      <div className="sheet-item-title">{tr(lang, 'Koneksi Tailscale VPS', 'Tailscale VPS Connection')}</div>
                      <div className="sheet-item-sub">{tr(lang, 'Ubah IP/URL Tailscale & token akses', 'Edit Tailscale IP/URL & access token')}</div>
                    </div>
                  </button>
                )}
              </div>
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Signature Floating White Pill Dock (Reference Image 2 Right!) */}
      <nav className="qo-pill-dock-wrap" aria-label={tr(lang, 'Navigasi Utama HP', 'Mobile Primary Navigation')}>
        <div className="qo-pill-dock">
          {primaryTabs.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`qo-dock-btn ${item.active ? 'active' : ''}`}
              aria-label={item.label}
              onClick={() => {
                if (item.id === 'more') {
                  setMoreOpen((v) => !v);
                } else {
                  pick(item.id);
                }
              }}
            >
              {item.active && (
                <motion.span
                  layoutId="qo-dock-bubble"
                  className="qo-dock-active-bubble"
                  transition={{ type: 'spring', stiffness: 420, damping: 32 }}
                />
              )}
              <span className="qo-dock-icon">
                {item.icon}
                {item.dot && <i className="qo-dock-dot">{item.dot}</i>}
              </span>
            </button>
          ))}
        </div>
      </nav>
    </>
  );
};
