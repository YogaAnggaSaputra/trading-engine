import React, { useState } from 'react';
import {
  Activity,
  CandlestickChart as ChartIcon,
  FileText,
  FlaskConical,
  LayoutDashboard,
  Menu,
  ShieldCheck,
  SlidersHorizontal,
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
}

export const MobileBottomNav: React.FC<Props> = ({
  activeTab,
  onSelect,
  openPositionsCount,
  decisionsCount,
  overconfidenceAlert,
  proposalsCount,
  lang,
}) => {
  const [moreOpen, setMoreOpen] = useState(false);

  const isMoreActive =
    activeTab === 'decisions' || activeTab === 'learning' || activeTab === 'research';

  const pick = (t: WorkspaceTab) => {
    onSelect(t);
    setMoreOpen(false);
  };

  return (
    <>
      {moreOpen && (
        <div className="mobile-sheet-backdrop" onClick={() => setMoreOpen(false)} role="presentation">
          <div
            className="mobile-sheet"
            role="dialog"
            aria-label={tr(lang, 'Menu Lainnya', 'More Workspaces')}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="mobile-sheet-head">
              <strong>{tr(lang, 'Menu Lainnya', 'More Workspaces')}</strong>
              <button
                type="button"
                className="btn btn-icon"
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
            </div>
          </div>
        </div>
      )}

      <nav className="mobile-bottom-nav" aria-label={tr(lang, 'Navigasi Utama HP', 'Mobile Primary Navigation')}>
        <button
          type="button"
          className={`mbn-item ${activeTab === 'overview' ? 'active' : ''}`}
          onClick={() => pick('overview')}
        >
          <LayoutDashboard size={18} strokeWidth={1.8} />
          <span>{tr(lang, 'Beranda', 'Home')}</span>
        </button>
        <button
          type="button"
          className={`mbn-item ${activeTab === 'pipeline' ? 'active' : ''}`}
          onClick={() => pick('pipeline')}
        >
          <Activity size={18} strokeWidth={1.8} />
          <span>{tr(lang, 'Alur', 'Pipeline')}</span>
        </button>
        <button
          type="button"
          className={`mbn-item ${activeTab === 'market' ? 'active' : ''}`}
          onClick={() => pick('market')}
        >
          <ChartIcon size={18} strokeWidth={1.8} />
          <span>{tr(lang, 'Chart', 'Chart')}</span>
        </button>
        <button
          type="button"
          className={`mbn-item ${activeTab === 'positions' ? 'active' : ''}`}
          onClick={() => pick('positions')}
        >
          <span className="mbn-icon-wrap">
            <ShieldCheck size={18} strokeWidth={1.8} />
            {openPositionsCount > 0 && <span className="mbn-dot emerald">{openPositionsCount}</span>}
          </span>
          <span>{tr(lang, 'Posisi', 'Positions')}</span>
        </button>
        <button
          type="button"
          className={`mbn-item ${isMoreActive || moreOpen ? 'active' : ''}`}
          onClick={() => setMoreOpen((v) => !v)}
        >
          <span className="mbn-icon-wrap">
            <Menu size={18} strokeWidth={1.8} />
            {overconfidenceAlert && <span className="mbn-dot amber">!</span>}
          </span>
          <span>{tr(lang, 'Lainnya', 'More')}</span>
        </button>
      </nav>
    </>
  );
};
