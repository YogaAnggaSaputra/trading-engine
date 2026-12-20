import React, { useMemo } from 'react';
import { motion } from 'framer-motion';
import { ArrowDownRight, ArrowUpRight } from 'lucide-react';

/* ── 1. Capital Flow Matte Pair (Ref Image 1 Center) ───────────────────── */
export interface FlowTileData {
  eyebrow: string;
  value: string;
  delta: string;
  positive: boolean;
  tone: 'indigo' | 'plum';
  badgeIcon: React.ReactNode;
}

export const CapitalFlowPair: React.FC<{ tiles: [FlowTileData, FlowTileData] }> = ({ tiles }) => (
  <div className="ref-flow-grid">
    {tiles.map((t) => (
      <div key={t.eyebrow} className={`ref-flow-tile tone-${t.tone}`}>
        <div className="ref-flow-top">
          <span className="ref-flow-eyebrow">{t.eyebrow}</span>
          <span className="ref-flow-mark" aria-hidden="true">{t.badgeIcon}</span>
        </div>
        <div className="ref-flow-big mono">{t.value}</div>
        <div className={`ref-flow-delta ${t.positive ? 'up' : 'dn'}`}>
          <span>{t.delta}</span>
          {t.positive ? <ArrowUpRight size={13} /> : <ArrowDownRight size={13} />}
        </div>
        {/* Subtle matte silhouette curve, zero neon glow */}
        <svg className="ref-flow-curve" viewBox="0 0 160 44" preserveAspectRatio="none" aria-hidden="true">
          <path d="M0 34 C46 8, 96 42, 160 12 L160 44 L0 44 Z" fill="rgba(255,255,255,0.04)" />
        </svg>
      </div>
    ))}
  </div>
);

/* ── 2. Segmented Thick Donut + Right Badge Stack (Ref Image 1 Center) ─── */
export interface DonutSegment {
  code: string;
  value: number;
  color: string;
  icon: string;
}

export const EarningProcessRing: React.FC<{
  title: string;
  headlinePct: string;
  centerValue: string;
  centerSub: string;
  segments: DonutSegment[];
}> = ({ title, headlinePct, centerValue, centerSub, segments }) => {
  const r = 52;
  const circ = 2 * Math.PI * r;
  const total = Math.max(
    1,
    segments.reduce((s, x) => s + Math.max(0.08, x.value), 0),
  );
  let cursor = 0;
  const arcs = segments.map((seg) => {
    const portion = Math.max(0.08, seg.value) / total;
    const dash = Math.max(10, portion * circ - 8);
    const offset = -cursor;
    cursor += portion * circ;
    return { ...seg, dash, offset };
  });

  return (
    <section className="ref-card">
      <div className="ref-card-head">
        <h3>{title}</h3>
        <span className="ref-card-pct mono">{headlinePct}</span>
      </div>
      <div className="ref-ring-row">
        <div className="ref-ring-box">
          <svg viewBox="0 0 136 136" className="ref-ring-svg">
            <circle cx="68" cy="68" r={r} fill="none" stroke="rgba(255,255,255,0.06)" strokeWidth="18" />
            <g transform="rotate(-90 68 68)">
              {arcs.map((a) => (
                <motion.circle
                  key={a.code}
                  cx="68"
                  cy="68"
                  r={r}
                  fill="none"
                  stroke={a.color}
                  strokeWidth="18"
                  strokeLinecap="round"
                  strokeDasharray={`${a.dash} ${circ}`}
                  initial={{ strokeDashoffset: a.offset + a.dash }}
                  animate={{ strokeDashoffset: a.offset }}
                  transition={{ duration: 0.55, ease: [0.22, 1, 0.36, 1] }}
                />
              ))}
            </g>
          </svg>
          <div className="ref-ring-mid">
            <strong className="mono">{centerValue}</strong>
            <span>{centerSub}</span>
          </div>
        </div>
        <div className="ref-badge-col">
          {segments.map((s) => (
            <div key={s.code} className="ref-badge-item">
              <span className="ref-badge-dot" style={{ background: s.color }}>
                {s.icon}
              </span>
              <span className="ref-badge-code">{s.code}</span>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
};

/* ── 3. Clean Dual-Line Insights Chart (Ref Image 2 Center) ────────────── */
export const GoalProgressChart: React.FC<{
  title: string;
  totalLabel: string;
  primaryLabel: string;
  secondaryLabel: string;
  primarySeries: number[];
  secondarySeries: number[];
}> = ({ title, totalLabel, primaryLabel, secondaryLabel, primarySeries, secondarySeries }) => {
  const w = 300;
  const h = 112;
  const padL = 6;
  const padR = 8;
  const padY = 12;

  const all = [...primarySeries, ...secondarySeries].filter(Number.isFinite);
  const minV = all.length ? Math.min(...all) : 0;
  const maxV = all.length ? Math.max(...all) : 1;
  const span = Math.max(1e-6, maxV - minV);

  const mapPts = (arr: number[]) => {
    const safe = arr.length >= 2 ? arr : [minV, maxV];
    return safe.map((v, i) => ({
      x: padL + (i / (safe.length - 1)) * (w - padL - padR),
      y: h - padY - ((v - minV) / span) * (h - padY * 2),
    }));
  };

  const p1 = mapPts(primarySeries);
  const p2 = mapPts(secondarySeries);
  const d1 = p1.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
  const d2 = p2.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');

  return (
    <section className="ref-card">
      <div className="ref-card-head">
        <h3>{title}</h3>
        <span className="ref-card-sub mono">{totalLabel}</span>
      </div>
      <div className="ref-line-legend">
        <span><i className="lime" /> {primaryLabel}</span>
        <span><i className="white" /> {secondaryLabel}</span>
      </div>
      <svg viewBox={`0 0 ${w} ${h}`} className="ref-dual-svg">
        {[0.2, 0.5, 0.8].map((r) => (
          <line
            key={r}
            x1={padL}
            x2={w - padR}
            y1={h * r}
            y2={h * r}
            stroke="rgba(255,255,255,0.06)"
            strokeWidth="1"
          />
        ))}
        <motion.path
          d={d2}
          fill="none"
          stroke="#FFFFFF"
          strokeWidth="2"
          strokeLinejoin="round"
          strokeLinecap="round"
          initial={{ pathLength: 0 }}
          animate={{ pathLength: 1 }}
          transition={{ duration: 0.55, ease: [0.22, 1, 0.36, 1] }}
        />
        <motion.path
          d={d1}
          fill="none"
          stroke="#6ADF4A"
          strokeWidth="2"
          strokeLinejoin="round"
          strokeLinecap="round"
          initial={{ pathLength: 0 }}
          animate={{ pathLength: 1 }}
          transition={{ duration: 0.65, ease: [0.22, 1, 0.36, 1] }}
        />
        {p2.slice(-5).map((pt, i) => (
          <circle key={`w-${i}`} cx={pt.x} cy={pt.y} r="2.6" fill="#FFFFFF" />
        ))}
        {p1.slice(-5).map((pt, i) => (
          <circle key={`g-${i}`} cx={pt.x} cy={pt.y} r="2.6" fill="#6ADF4A" />
        ))}
      </svg>
    </section>
  );
};

/* ── 4. Crisp Dot-Matrix Activity Grid (Ref Image 2 Center) ────────────── */
/* Pure CSS (zero Framer Motion per-cell overhead, zero neon glow!) */
export const ContributionDotGrid: React.FC<{
  title: string;
  statText: string;
  values: number[]; // 0 = empty, 1 = striped violet, 2 = solid lime
}> = ({ title, statText, values }) => {
  const cells = useMemo(() => {
    const out: number[] = [];
    for (let i = 0; i < 65; i++) {
      out.push(values[i] ?? 0);
    }
    return out;
  }, [values]);

  return (
    <section className="ref-card">
      <div className="ref-card-head">
        <h3>{title}</h3>
        <span className="ref-card-sub mono">{statText}</span>
      </div>
      <div className="ref-dot-matrix" role="img" aria-label={title}>
        {cells.map((v, i) => (
          <span key={i} className={`ref-dot d-${v}`} />
        ))}
      </div>
    </section>
  );
};

/* ── 5. Split Allocation Vertical Pill Capsules (Ref Image 2 Left) ─────── */
export interface SplitCapsuleItem {
  symbol: string;
  pct: number; // 0..100
  label: string;
}

export const SplitCapsuleBars: React.FC<{
  title: string;
  items: SplitCapsuleItem[];
  onPick: (symbol: string) => void;
}> = ({ title, items, onPick }) => (
  <section className="ref-card">
    <div className="ref-card-head">
      <h3>{title}</h3>
      <span className="ref-card-sub">Top 4</span>
    </div>
    <div className="ref-capsules">
      {items.slice(0, 4).map((it, idx) => {
        const ticker = it.symbol.replace(/USDT$/, '').slice(0, 4);
        const hPct = Math.max(24, Math.min(76, Math.round(it.pct * 0.72 + 16)));
        return (
          <button
            key={it.symbol}
            type="button"
            className="ref-cap-col"
            onClick={() => onPick(it.symbol)}
          >
            <div className="ref-cap-track">
              <div className={`ref-cap-fill ${idx === 0 ? 'primary' : ''}`} style={{ height: `${hPct}%` }}>
                <span className="ref-cap-avatar">{ticker}</span>
                <span className="ref-cap-pct mono">{Math.round(it.pct)}%</span>
              </div>
              <span className={`ref-cap-foot ${idx === 0 ? 'dark' : ''}`}>{it.label}</span>
            </div>
          </button>
        );
      })}
    </div>
  </section>
);
