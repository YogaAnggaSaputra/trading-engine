import React, { useEffect, useMemo, useRef, useState } from 'react';
import type { TradeRecord } from '../types/observatory';
import { fmtTime, fmtUsdt, toNum } from '../lib/format';
import { tr, type Lang } from '../lib/i18n';

interface Props {
  trades: TradeRecord[];
  currentEquity: number;
  lang: Lang;
}

interface EquityPoint {
  label: string;
  equity: number;
  ddPct: number;
  symbol?: string;
  delta?: number;
}

export const LiveEquityCurve: React.FC<Props> = ({ trades, currentEquity, lang }) => {
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [width, setWidth] = useState(560);
  const [limit, setLimit] = useState<'all' | '20' | '10'>('all');
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const ro = new ResizeObserver((entries) => {
      for (const e of entries) {
        if (e.contentRect.width > 120) {
          setWidth(Math.floor(e.contentRect.width));
        }
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const points: EquityPoint[] = useMemo(() => {
    const chrono = [...trades].reverse();
    const sliced =
      limit === '10' ? chrono.slice(-10) : limit === '20' ? chrono.slice(-20) : chrono;
    const totalPnl = sliced.reduce((acc, t) => acc + toNum(t.net_pnl), 0);
    const startEq = Math.max(0.01, currentEquity - totalPnl);
    const pts: EquityPoint[] = [{ label: tr(lang, 'Awal', 'Start'), equity: startEq, ddPct: 0 }];
    let cur = startEq;
    let peak = startEq;
    for (const t of sliced) {
      const delta = toNum(t.net_pnl);
      cur = Math.max(0, cur + delta);
      if (cur > peak) peak = cur;
      const ddPct = peak > 0 ? ((peak - cur) / peak) * 100 : 0;
      pts.push({
        label: fmtTime(t.closed_at),
        equity: cur,
        ddPct,
        symbol: t.symbol,
        delta,
      });
    }
    return pts;
  }, [trades, currentEquity, limit, lang]);

  const height = width < 480 ? 155 : 185;
  const pad = { top: 16, right: 14, bottom: 24, left: width < 440 ? 52 : 64 };

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = width * dpr;
    canvas.height = height * dpr;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    ctx.fillStyle = '#090c11';
    ctx.fillRect(0, 0, width, height);

    if (points.length < 2) {
      ctx.fillStyle = '#8e9fb5';
      ctx.font = '12px "Public Sans", sans-serif';
      ctx.fillText(
        tr(
          lang,
          'Belum ada transaksi selesai — kurva saldo akan terbentuk otomatis setelah trade pertama ditutup.',
          'No closed trades yet — live equity curve plots automatically after the first closed trade.',
        ),
        14,
        height / 2,
      );
      return;
    }

    const eqVals = points.map((p) => p.equity);
    const minV = Math.min(...eqVals);
    const maxV = Math.max(...eqVals);
    const padSpan = Math.max((maxV - minV) * 0.12, maxV * 0.005, 0.05);
    const yLo = Math.max(0, minV - padSpan);
    const yHi = maxV + padSpan;
    const span = Math.max(yHi - yLo, 1e-6);

    const plotW = Math.max(10, width - pad.left - pad.right);
    const plotH = Math.max(10, height - pad.top - pad.bottom);

    const xOf = (i: number) => pad.left + (i / (points.length - 1)) * plotW;
    const yOf = (v: number) => pad.top + ((yHi - v) / span) * plotH;

    // Subtle horizontal gridlines
    ctx.strokeStyle = 'rgba(214,224,238,0.06)';
    ctx.lineWidth = 1;
    for (let g = 0; g <= 3; g++) {
      const y = pad.top + (g / 3) * plotH;
      ctx.beginPath();
      ctx.moveTo(pad.left, y);
      ctx.lineTo(width - pad.right, y);
      ctx.stroke();
      const val = yHi - (g / 3) * span;
      ctx.fillStyle = '#8e9fb5';
      ctx.font = '10px "JetBrains Mono", monospace';
      ctx.fillText(fmtUsdt(val), 6, y + 3);
    }

    // Start baseline dashed
    const baseY = yOf(points[0].equity);
    ctx.strokeStyle = 'rgba(214,224,238,0.18)';
    ctx.setLineDash([4, 4]);
    ctx.beginPath();
    ctx.moveTo(pad.left, baseY);
    ctx.lineTo(width - pad.right, baseY);
    ctx.stroke();
    ctx.setLineDash([]);

    const lastEq = points[points.length - 1].equity;
    const isUp = lastEq >= points[0].equity;
    const strokeCol = isUp ? '#2ec486' : '#f0645e';
    const fillCol = isUp ? 'rgba(46,196,134,0.12)' : 'rgba(240,100,94,0.12)';

    // Area fill under curve
    ctx.beginPath();
    points.forEach((p, i) => {
      const x = xOf(i);
      const y = yOf(p.equity);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    ctx.lineTo(xOf(points.length - 1), pad.top + plotH);
    ctx.lineTo(xOf(0), pad.top + plotH);
    ctx.closePath();
    ctx.fillStyle = fillCol;
    ctx.fill();

    // Curve stroke
    ctx.beginPath();
    points.forEach((p, i) => {
      const x = xOf(i);
      const y = yOf(p.equity);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    });
    ctx.strokeStyle = strokeCol;
    ctx.lineWidth = 2;
    ctx.stroke();

    // Hover crosshair
    if (hoverIdx !== null && points[hoverIdx]) {
      const hx = xOf(hoverIdx);
      const hy = yOf(points[hoverIdx].equity);
      ctx.strokeStyle = 'rgba(91,164,245,0.45)';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(hx, pad.top);
      ctx.lineTo(hx, pad.top + plotH);
      ctx.stroke();

      ctx.fillStyle = '#f2f5f9';
      ctx.beginPath();
      ctx.arc(hx, hy, 4, 0, Math.PI * 2);
      ctx.fill();
      ctx.strokeStyle = strokeCol;
      ctx.lineWidth = 2;
      ctx.stroke();
    }
  }, [points, width, height, hoverIdx, lang, pad.bottom, pad.left, pad.right, pad.top]);

  const updatePointer = (clientX: number) => {
    const canvas = canvasRef.current;
    if (!canvas || points.length < 2) return;
    const rect = canvas.getBoundingClientRect();
    const plotW = Math.max(10, width - pad.left - pad.right);
    const relX = clientX - rect.left - pad.left;
    const idx = Math.round((relX / plotW) * (points.length - 1));
    setHoverIdx(Math.max(0, Math.min(points.length - 1, idx)));
  };

  const activePt = hoverIdx !== null ? points[hoverIdx] : points[points.length - 1];

  return (
    <div ref={wrapRef}>
      <div className="equity-curve-toolbar">
        <div className="mono" style={{ fontSize: '0.76rem', display: 'flex', gap: 10, flexWrap: 'wrap' }}>
          <span className="ink-primary" style={{ fontWeight: 600 }}>
            {activePt ? fmtUsdt(activePt.equity) : fmtUsdt(currentEquity)}
          </span>
          {activePt?.symbol && (
            <span className={(activePt.delta ?? 0) >= 0 ? 'ink-emerald' : 'ink-scarlet'}>
              {activePt.symbol} {fmtUsdt(activePt.delta ?? 0, true)}
            </span>
          )}
          {activePt && activePt.ddPct > 0 && (
            <span className="ink-amber">DD -{activePt.ddPct.toFixed(2)}%</span>
          )}
        </div>
        <div className="tab-bar">
          {(['10', '20', 'all'] as const).map((k) => (
            <button
              key={k}
              type="button"
              className={`tab-btn ${limit === k ? 'active' : ''}`}
              onClick={() => setLimit(k)}
            >
              {k === 'all' ? tr(lang, 'Semua', 'All') : `${k}T`}
            </button>
          ))}
        </div>
      </div>
      <canvas
        ref={canvasRef}
        style={{ width: '100%', height, display: 'block', touchAction: 'pan-y' }}
        onMouseMove={(e) => updatePointer(e.clientX)}
        onMouseLeave={() => setHoverIdx(null)}
        onTouchStart={(e) => {
          if (e.touches[0]) updatePointer(e.touches[0].clientX);
        }}
        onTouchMove={(e) => {
          if (e.touches[0]) updatePointer(e.touches[0].clientX);
        }}
        onTouchEnd={() => setHoverIdx(null)}
      />
    </div>
  );
};
