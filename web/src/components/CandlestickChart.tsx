import React, { useEffect, useMemo, useRef, useState } from 'react';
import type { Candle, SymbolChartPayload } from '../types/observatory';
import { fmtPrice, fmtTime, toNum } from '../lib/format';
import { tr, type Lang } from '../lib/i18n';

interface Props {
  payload: SymbolChartPayload;
  lang?: Lang;
}

interface OverlayToggles {
  kalman: boolean;
  vwap: boolean;
  levels: boolean;
  volumeProfile: boolean;
  liquidations: boolean;
  position: boolean;
}

export const CandlestickChart: React.FC<Props> = ({ payload, lang = 'id' }) => {
  const [tf, setTf] = useState<'5m' | '1h'>('5m');
  const [overlays, setOverlays] = useState<OverlayToggles>({
    kalman: false,
    vwap: true,
    levels: true,
    volumeProfile: false,
    liquidations: false,
    position: true,
  });
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const [width, setWidth] = useState(860);

  const candles: Candle[] = useMemo(() => {
    const src = tf === '5m' ? payload.candles_5m : payload.candles_1h;
    return src.slice(width < 520 ? -65 : -120);
  }, [payload.candles_5m, payload.candles_1h, tf, width]);

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const ro = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (rect && rect.width > 160) {
        setWidth(Math.floor(rect.width));
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const isMobile = width < 560;
  const height = isMobile ? 300 : 410;
  const pad = { top: 16, right: isMobile ? 60 : 78, bottom: 24, left: 8 };
  const volHeight = isMobile ? 48 : 64;
  const priceHeight = height - pad.top - pad.bottom - volHeight - 10;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = width * dpr;
    canvas.height = height * dpr;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    // Obsidian Slate inset canvas background
    ctx.fillStyle = '#090c11';
    ctx.fillRect(0, 0, width, height);

    if (candles.length === 0) {
      ctx.fillStyle = '#8e9fb5';
      ctx.font = '13px "Public Sans", sans-serif';
      ctx.fillText(
        tr(lang, 'Menunggu data candle untuk timeframe ini…', 'Waiting for OHLCV bars for this timeframe…'),
        16,
        48,
      );
      return;
    }

    const plotW = width - pad.left - pad.right;
    const step = plotW / Math.max(candles.length, 1);
    const barW = Math.max(2, Math.min(11, step * 0.68));

    // Compute visible price min/max including position levels if toggled
    let minP = Infinity;
    let maxP = -Infinity;
    let maxVol = 0;

    for (const c of candles) {
      const lo = toNum(c.low);
      const hi = toNum(c.high);
      const v = toNum(c.volume);
      if (lo > 0 && lo < minP) minP = lo;
      if (hi > maxP) maxP = hi;
      if (v > maxVol) maxVol = v;
    }

    const extraPrices: number[] = [];
    if (overlays.position && payload.active_position) {
      extraPrices.push(
        toNum(payload.active_position.entry_price),
        toNum(payload.active_position.hard_sl),
        toNum(payload.active_position.active_sl),
        toNum(payload.active_position.tp_plan.tp1_price),
      );
    }
    for (const p of extraPrices) {
      if (p > 0 && Number.isFinite(p)) {
        if (p < minP) minP = p;
        if (p > maxP) maxP = p;
      }
    }

    if (!Number.isFinite(minP) || !Number.isFinite(maxP) || maxP <= minP) {
      minP = 0;
      maxP = 1;
    }
    const range = maxP - minP;
    minP -= range * 0.06;
    maxP += range * 0.06;

    const yForPrice = (p: number) =>
      pad.top + ((maxP - p) / (maxP - minP)) * priceHeight;

    // Horizontal gridlines & right-side price axis
    ctx.strokeStyle = 'rgba(224,236,250,0.06)';
    ctx.lineWidth = 1;
    ctx.fillStyle = '#849bb6';
    ctx.font = '10.5px "JetBrains Mono", monospace';
    const gridSteps = 5;
    for (let i = 0; i <= gridSteps; i++) {
      const frac = i / gridSteps;
      const y = Math.round(pad.top + frac * priceHeight) + 0.5;
      const priceVal = maxP - frac * (maxP - minP);
      ctx.beginPath();
      ctx.moveTo(pad.left, y);
      ctx.lineTo(width - pad.right, y);
      ctx.stroke();
      ctx.fillText(fmtPrice(priceVal), width - pad.right + 6, y + 3.5);
    }

    // Volume Panel Divider
    const volTop = pad.top + priceHeight + 10;
    ctx.strokeStyle = 'rgba(224,236,250,0.11)';
    ctx.beginPath();
    ctx.moveTo(pad.left, volTop - 4.5);
    ctx.lineTo(width - pad.right, volTop - 4.5);
    ctx.stroke();

    // Helper for horizontal reference lines (lines drawn under candles; pills queued for crisp top pass)
    const labelPills: Array<{ y: number; color: string; label: string; labelLeft: boolean }> = [];
    const drawHLine = (
      price: number,
      color: string,
      label: string,
      dashed = false,
      labelLeft = false,
    ) => {
      if (!Number.isFinite(price) || price < minP || price > maxP) return;
      const y = Math.round(yForPrice(price)) + 0.5;
      ctx.save();
      ctx.strokeStyle = color;
      ctx.lineWidth = 1.25;
      if (dashed) ctx.setLineDash([4, 4]);
      ctx.beginPath();
      ctx.moveTo(pad.left, y);
      ctx.lineTo(width - pad.right, y);
      ctx.stroke();
      ctx.restore();
      labelPills.push({ y, color, label, labelLeft });
    };

    // Volume Profile VAH / POC / VAL band
    if (overlays.volumeProfile) {
      const vp = payload.analysis.liquidity.volume_profile;
      const vah = toNum(vp.vah);
      const val = toNum(vp.val);
      const poc = toNum(vp.poc);
      if (vah > val && vah <= maxP && val >= minP) {
        const yTop = yForPrice(vah);
        const yBot = yForPrice(val);
        ctx.fillStyle = 'rgba(74, 148, 236, 0.06)';
        ctx.fillRect(pad.left, yTop, plotW, Math.max(1, yBot - yTop));
      }
      drawHLine(poc, 'rgba(74,148,236,0.75)', `POC ${fmtPrice(poc)}`, true, true);
    }

    // Nearest Support / Resistance
    if (overlays.levels) {
      const sup = toNum(payload.analysis.structure.nearest_support);
      const res = toNum(payload.analysis.structure.nearest_resistance);
      drawHLine(sup, 'rgba(46,190,123,0.65)', `SUP ${fmtPrice(sup)}`, true, false);
      drawHLine(res, 'rgba(232,84,78,0.65)', `RES ${fmtPrice(res)}`, true, false);
    }

    // Kalman & Session VWAP
    if (overlays.kalman) {
      drawHLine(
        payload.analysis.features.kalman_level,
        '#4a94ec',
        `KALMAN ${fmtPrice(payload.analysis.features.kalman_level)}`,
        false,
        true,
      );
    }
    if (overlays.vwap) {
      drawHLine(
        payload.analysis.features.session_vwap,
        '#e6a33e',
        `VWAP ${fmtPrice(payload.analysis.features.session_vwap)}`,
        true,
        true,
      );
    }

    // Estimated Liquidation Zones
    if (overlays.liquidations) {
      for (const lz of payload.analysis.liquidity.estimated_liquidation_zones.slice(0, 6)) {
        const px = toNum(lz.price_level);
        drawHLine(
          px,
          'rgba(230,163,62,0.52)',
          `LIQ ${lz.leverage_tier} ${fmtPrice(px)}`,
          true,
          false,
        );
      }
    }

    // Candles + Volume Bars
    candles.forEach((c, i) => {
      const o = toNum(c.open);
      const h = toNum(c.high);
      const l = toNum(c.low);
      const cl = toNum(c.close);
      const v = toNum(c.volume);
      const bullish = cl >= o;
      const color = bullish ? '#2ebe7b' : '#e8544e';
      const cx = pad.left + i * step + step * 0.5;

      // Wick
      ctx.strokeStyle = color;
      ctx.lineWidth = 1.2;
      ctx.beginPath();
      ctx.moveTo(cx, yForPrice(h));
      ctx.lineTo(cx, yForPrice(l));
      ctx.stroke();

      // Body
      const yO = yForPrice(o);
      const yC = yForPrice(cl);
      const bodyTop = Math.min(yO, yC);
      const bodyH = Math.max(1.5, Math.abs(yC - yO));
      ctx.fillStyle = color;
      ctx.fillRect(cx - barW / 2, bodyTop, barW, bodyH);

      // Volume Bar
      const vh = maxVol > 0 ? (v / maxVol) * (volHeight - 6) : 0;
      ctx.fillStyle = bullish ? 'rgba(46,190,123,0.34)' : 'rgba(232,84,78,0.34)';
      ctx.fillRect(cx - barW / 2, volTop + volHeight - vh, barW, vh);
    });

    // Active Position Lines (Entry, Hard SL, Active SL, TP1/TP2/TP3)
    if (overlays.position && payload.active_position) {
      const pos = payload.active_position;
      drawHLine(toNum(pos.entry_price), '#eff4fa', `ENTRY ${fmtPrice(pos.entry_price)}`, false, false);
      drawHLine(toNum(pos.hard_sl), '#e8544e', `HARD SL ${fmtPrice(pos.hard_sl)}`, false, false);
      if (pos.active_sl !== pos.hard_sl) {
        drawHLine(toNum(pos.active_sl), '#e6a33e', `ACTIVE SL ${fmtPrice(pos.active_sl)}`, true, false);
      }
      drawHLine(toNum(pos.tp_plan.tp1_price), '#2ebe7b', `TP1 ${fmtPrice(pos.tp_plan.tp1_price)}`, true, false);
      drawHLine(toNum(pos.tp_plan.tp2_price), '#2ebe7b', `TP2 ${fmtPrice(pos.tp_plan.tp2_price)}`, true, false);
    }

    // Render non-overlapping opaque enamel label pills on top of candles
    for (const side of [true, false]) {
      const group = labelPills
        .filter((p) => p.labelLeft === side)
        .sort((a, b) => a.y - b.y);
      let lastBottom = pad.top - 10;
      for (const pill of group) {
        const drawY = Math.max(pill.y, lastBottom + 9);
        lastBottom = drawY + 8;
        ctx.save();
        ctx.font = '10px "JetBrains Mono", monospace';
        const tw = ctx.measureText(pill.label).width;
        const lx = side ? pad.left + 6 : width - pad.right - tw - 12;
        ctx.fillStyle = '#0e1725';
        ctx.fillRect(lx - 4, drawY - 10, tw + 8, 15);
        ctx.strokeStyle = pill.color;
        ctx.lineWidth = 0.85;
        ctx.strokeRect(lx - 4, drawY - 10, tw + 8, 15);
        ctx.fillStyle = pill.color;
        ctx.fillText(pill.label, lx, drawY + 1);
        ctx.restore();
      }
    }

    // Time Axis Ticks
    ctx.fillStyle = '#849bb6';
    ctx.font = '10px "JetBrains Mono", monospace';
    const labelEvery = Math.max(1, Math.floor(candles.length / 6));
    candles.forEach((c, i) => {
      if (i % labelEvery === 0 || i === candles.length - 1) {
        const cx = pad.left + i * step + step * 0.5;
        const label = fmtTime(c.open_time).slice(0, 5);
        ctx.fillText(label, Math.max(pad.left, cx - 16), height - 8);
      }
    });

    // Interactive Crosshair
    if (hoverIdx !== null && hoverIdx >= 0 && hoverIdx < candles.length) {
      const c = candles[hoverIdx];
      const cx = Math.round(pad.left + hoverIdx * step + step * 0.5) + 0.5;
      const cy = Math.round(yForPrice(toNum(c.close))) + 0.5;
      ctx.strokeStyle = 'rgba(224,236,250,0.28)';
      ctx.lineWidth = 1;
      ctx.setLineDash([3, 3]);
      ctx.beginPath();
      ctx.moveTo(cx, pad.top);
      ctx.lineTo(cx, height - pad.bottom);
      ctx.moveTo(pad.left, cy);
      ctx.lineTo(width - pad.right, cy);
      ctx.stroke();
      ctx.setLineDash([]);
    }
  }, [candles, hoverIdx, overlays, payload, priceHeight, width]);

  const activeCandle =
    hoverIdx !== null && candles[hoverIdx]
      ? candles[hoverIdx]
      : candles[candles.length - 1] ?? null;

  const toggle = (key: keyof OverlayToggles) =>
    setOverlays((prev) => ({ ...prev, [key]: !prev[key] }));

  const applyPreset = (preset: 'clean' | 'full') => {
    if (preset === 'clean') {
      setOverlays({
        kalman: false,
        vwap: true,
        levels: true,
        volumeProfile: false,
        liquidations: false,
        position: true,
      });
    } else {
      setOverlays({
        kalman: true,
        vwap: true,
        levels: true,
        volumeProfile: true,
        liquidations: true,
        position: true,
      });
    }
  };

  const updatePointerX = (clientX: number, el: HTMLCanvasElement) => {
    if (candles.length === 0) return;
    const rect = el.getBoundingClientRect();
    const x = clientX - rect.left - pad.left;
    const plotW = width - pad.left - pad.right;
    const idx = Math.floor((x / Math.max(plotW, 1)) * candles.length);
    if (idx >= 0 && idx < candles.length) setHoverIdx(idx);
    else setHoverIdx(null);
  };

  return (
    <div>
      <div className="section-header" style={{ padding: '10px 14px' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
          <span className="mono" style={{ fontWeight: 600, fontSize: '0.95rem' }}>
            {payload.symbol}
          </span>
          <div className="tab-bar" role="tablist" aria-label="Chart Timeframe">
            <button
              type="button"
              className={`tab-btn ${tf === '5m' ? 'active' : ''}`}
              onClick={() => setTf('5m')}
            >
              5m ({payload.candles_5m.length})
            </button>
            <button
              type="button"
              className={`tab-btn ${tf === '1h' ? 'active' : ''}`}
              onClick={() => setTf('1h')}
            >
              1h ({payload.candles_1h.length})
            </button>
          </div>
          {activeCandle && (
            <div className="mono" style={{ fontSize: '0.73rem', color: 'var(--ink-secondary)', display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              <span>{fmtTime(activeCandle.open_time)}</span>
              <span>O {fmtPrice(activeCandle.open)}</span>
              <span>H {fmtPrice(activeCandle.high)}</span>
              <span>L {fmtPrice(activeCandle.low)}</span>
              <span className={toNum(activeCandle.close) >= toNum(activeCandle.open) ? 'ink-emerald' : 'ink-scarlet'}>
                C {fmtPrice(activeCandle.close)}
              </span>
              <span>V {toNum(activeCandle.volume).toFixed(1)}</span>
            </div>
          )}
        </div>

        <div className="chart-overlay-bar">
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => applyPreset('clean')}
            title={tr(lang, 'Tampilkan hanya VWAP, S/R, dan SL/TP', 'Show VWAP, S/R and SL/TP only')}
          >
            {tr(lang, 'Ringkas', 'Clean')}
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => applyPreset('full')}
            title={tr(lang, 'Tampilkan semua indikator overlay', 'Show all overlay indicators')}
          >
            {tr(lang, 'Semua', 'All')}
          </button>
          {(
            [
              ['kalman', 'Kalman'],
              ['vwap', 'VWAP'],
              ['levels', 'S/R'],
              ['volumeProfile', 'POC/VA'],
              ['liquidations', 'Liq'],
              ['position', 'SL/TP'],
            ] as const
          ).map(([key, label]) => (
            <button
              key={key}
              type="button"
              className={`btn btn-sm ${overlays[key] ? 'btn-primary' : ''}`}
              onClick={() => toggle(key)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      <div ref={wrapRef} style={{ width: '100%', background: '#090c11' }}>
        <canvas
          ref={canvasRef}
          style={{ display: 'block', width: '100%', height: `${height}px`, cursor: 'crosshair', touchAction: 'pan-y' }}
          onMouseMove={(e) => updatePointerX(e.clientX, e.currentTarget)}
          onMouseLeave={() => setHoverIdx(null)}
          onTouchStart={(e) => {
            if (e.touches[0]) updatePointerX(e.touches[0].clientX, e.currentTarget);
          }}
          onTouchMove={(e) => {
            if (e.touches[0]) updatePointerX(e.touches[0].clientX, e.currentTarget);
          }}
          onTouchEnd={() => setHoverIdx(null)}
        />
      </div>
    </div>
  );
};
