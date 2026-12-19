import React from 'react';
import type { Position, PositionLiveMeta } from '../types/observatory';
import { fmtPrice, toNum } from '../lib/format';
import { tr, type Lang } from '../lib/i18n';

interface Props {
  pos: Position;
  meta?: PositionLiveMeta;
  lang: Lang;
}

/**
 * Visual Price Ladder showing relative position of Hard SL -> Active SL/BE -> Entry -> Live Mark -> TP1 -> TP2.
 * Gives traders instant 1-second awareness of risk cushion and profit progress on both phone and desktop.
 */
export const PriceLadder: React.FC<Props> = ({ pos, meta, lang }) => {
  const entry = toNum(pos.entry_price);
  const hardSl = toNum(pos.hard_sl);
  const activeSl = toNum(pos.active_sl);
  const tp1 = toNum(pos.tp_plan.tp1_price);
  const tp2 = toNum(pos.tp_plan.tp2_price);
  const mark = meta ? toNum(meta.mark_price, entry) : entry;
  const isLong = pos.side === 'LONG';

  const hasTp2 = toNum(pos.tp_plan.tp2_close_pct) > 0 && tp2 > 0;
  const endTarget = hasTp2 ? tp2 : tp1;

  // Normalize onto a 0..100 scale where 0 = Hard SL and 100 = furthest TP target
  const spanRaw = isLong ? endTarget - hardSl : hardSl - endTarget;
  const span = Math.abs(spanRaw) > 1e-9 ? spanRaw : 1;
  const pctOf = (px: number) => {
    const raw = isLong ? (px - hardSl) / span : (hardSl - px) / span;
    return Math.max(0, Math.min(100, raw * 100));
  };

  const entryPct = pctOf(entry);
  const activeSlPct = pctOf(activeSl);
  const markPct = pctOf(mark);
  const tp1Pct = pctOf(tp1);
  const inProfit = isLong ? mark >= entry : mark <= entry;

  const distToSlPct = mark > 0 ? (Math.abs(mark - activeSl) / mark) * 100 : 0;
  const distToTp1Pct = mark > 0 ? (Math.abs(tp1 - mark) / mark) * 100 : 0;

  return (
    <div className="price-ladder">
      <div className="ladder-summary mono">
        <span className="ink-scarlet">
          {tr(lang, 'Jarak ke SL', 'Dist to SL')}: {distToSlPct.toFixed(2)}%
        </span>
        <span className={inProfit ? 'ink-emerald' : 'ink-scarlet'} style={{ fontWeight: 600 }}>
          {tr(lang, 'Harga', 'Mark')}: {fmtPrice(mark)}
        </span>
        <span className="ink-emerald">
          {tr(lang, 'Ke TP1', 'To TP1')}: {distToTp1Pct.toFixed(2)}%
        </span>
      </div>

      <div className="ladder-track" aria-label="Price progression from Stop Loss to Take Profit">
        {/* Loss Zone: Hard SL -> Entry */}
        <div
          className="ladder-zone-loss"
          style={{ left: '0%', width: `${entryPct}%` }}
        />
        {/* Profit Zone: Entry -> Target */}
        <div
          className="ladder-zone-profit"
          style={{ left: `${entryPct}%`, width: `${100 - entryPct}%` }}
        />
        {/* Active Progress Fill between Entry and Mark */}
        <div
          className={inProfit ? 'ladder-progress-win' : 'ladder-progress-loss'}
          style={{
            left: `${Math.min(entryPct, markPct)}%`,
            width: `${Math.abs(markPct - entryPct)}%`,
          }}
        />

        {/* Tick Markers */}
        <span
          className="ladder-tick sl"
          style={{ left: '0%' }}
          title={`Hard SL: ${fmtPrice(hardSl)}`}
        />
        {activeSl !== hardSl && (
          <span
            className="ladder-tick active-sl"
            style={{ left: `${activeSlPct}%` }}
            title={`Active SL: ${fmtPrice(activeSl)}`}
          />
        )}
        <span
          className="ladder-tick entry"
          style={{ left: `${entryPct}%` }}
          title={`Entry: ${fmtPrice(entry)}`}
        />
        <span
          className="ladder-tick tp"
          style={{ left: `${tp1Pct}%` }}
          title={`TP1: ${fmtPrice(tp1)}`}
        />
        {hasTp2 && (
          <span
            className="ladder-tick tp2"
            style={{ left: '100%' }}
            title={`TP2: ${fmtPrice(tp2)}`}
          />
        )}

        {/* Current Live Mark Pin */}
        <span
          className={`ladder-pin ${inProfit ? 'win' : 'loss'}`}
          style={{ left: `${markPct}%` }}
          title={`${tr(lang, 'Harga Sekarang', 'Mark Price')}: ${fmtPrice(mark)}`}
        />
      </div>

      <div className="ladder-legend mono">
        <span className="ink-scarlet">SL {fmtPrice(hardSl)}</span>
        {activeSl !== hardSl && (
          <span className="ink-amber">BE/Trail {fmtPrice(activeSl)}</span>
        )}
        <span className="ink-secondary">Entry {fmtPrice(entry)}</span>
        <span className="ink-emerald">TP1 {fmtPrice(tp1)}</span>
        {hasTp2 && <span className="ink-emerald">TP2 {fmtPrice(tp2)}</span>}
      </div>
    </div>
  );
};
