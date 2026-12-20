import React, { useMemo } from 'react';
import { motion } from 'framer-motion';

/* ── 1. Capital Flow Wave Card (Inspired by Ref Image 1 Middle) ────────── */
interface CapitalFlowCardProps {
  label: string;
  value: string;
  sub: string;
  positive?: boolean;
  tone: 'violet' | 'plum' | 'emerald' | 'amber';
  icon: React.ReactNode;
  delay?: number;
}

export const CapitalFlowWaveCard: React.FC<CapitalFlowCardProps> = ({
  label,
  value,
  sub,
  positive = true,
  tone,
  icon,
  delay = 0,
}) => {
  const stroke =
    tone === 'emerald'
      ? '#4cf08d'
      : tone === 'plum'
        ? '#f06ba8'
        : tone === 'amber'
          ? '#ffcb47'
          : '#928aff';

  return (
    <motion.div
      className={`qo-flow-card tone-${tone}`}
      initial={{ opacity: 0, y: 18, scale: 0.96 }}
      animate={{ opacity: 1, y: 0, scale: 1 }}
      whileTap={{ scale: 0.97 }}
      transition={{ duration: 0.45, delay, ease: [0.22, 1, 0.36, 1] }}
    >
      <div className="qo-flow-card-head">
        <span className="qo-flow-label">{label}</span>
        <span className="qo-flow-icon">{icon}</span>
      </div>
      <div className="qo-flow-value mono">{value}</div>
      <div className={`qo-flow-sub ${positive ? 'pos' : 'neg'}`}>{sub}</div>
      <svg className="qo-flow-wave" viewBox="0 0 180 62" preserveAspectRatio="none" aria-hidden="true">
        <motion.path
          d="M0 44 C30 22, 58 58, 92 34 C124 12, 150 40, 180 18 L180 62 L0 62 Z"
          fill={`${stroke}22`}
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          transition={{ duration: 0.7, delay: delay + 0.12 }}
        />
        <motion.path
          d="M0 44 C30 22, 58 58, 92 34 C124 12, 150 40, 180 18"
          fill="none"
          stroke={stroke}
          strokeWidth="2.5"
          strokeLinecap="round"
          initial={{ pathLength: 0 }}
          animate={{ pathLength: 1 }}
          transition={{ duration: 0.95, delay: delay + 0.08, ease: [0.22, 1, 0.36, 1] }}
        />
      </svg>
    </motion.div>
  );
};

/* ── 2. Segmented Earning Process Donut Ring (Ref Image 1 Middle) ──────── */
export interface DonutSegment {
  label: string;
  code: string;
  value: number;
  color: string;
}

interface EarningProcessRingProps {
  centerValue: string;
  centerLabel: string;
  headlinePct: string;
  segments: DonutSegment[];
}

export const EarningProcessRing: React.FC<EarningProcessRingProps> = ({
  centerValue,
  centerLabel,
  headlinePct,
  segments,
}) => {
  const radius = 58;
  const circ = 2 * Math.PI * radius;
  const total = Math.max(
    1,
    segments.reduce((sum, s) => sum + Math.max(0.05, s.value), 0),
  );

  let accLen = 0;
  const arcs = segments.map((s) => {
    const share = Math.max(0.05, s.value) / total;
    const len = Math.max(12, share * circ - 10);
    const offset = -accLen;
    accLen += share * circ;
    return { ...s, len, offset };
  });

  return (
    <motion.div
      className="qo-glass-card qo-ring-card"
      initial={{ opacity: 0, y: 20 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.5, delay: 0.14, ease: [0.22, 1, 0.36, 1] }}
    >
      <div className="qo-card-row">
        <span className="qo-card-title">Engine Breakdown</span>
        <span className="qo-ring-pct mono">{headlinePct}</span>
      </div>

      <div className="qo-ring-layout">
        <div className="qo-ring-wrap">
          <svg viewBox="0 0 156 156" className="qo-ring-svg">
            <circle
              cx="78"
              cy="78"
              r={radius}
              fill="none"
              stroke="rgba(255,255,255,0.06)"
              strokeWidth="16"
            />
            <motion.g
              style={{ transformOrigin: '78px 78px' }}
              initial={{ rotate: -135 }}
              animate={{ rotate: -90 }}
              transition={{ duration: 0.9, ease: [0.22, 1, 0.36, 1] }}
            >
              {arcs.map((a, idx) => (
                <motion.circle
                  key={a.code}
                  cx="78"
                  cy="78"
                  r={radius}
                  fill="none"
                  stroke={a.color}
                  strokeWidth="15"
                  strokeLinecap="round"
                  strokeDasharray={`${a.len} ${circ}`}
                  initial={{ strokeDashoffset: a.offset + a.len }}
                  animate={{ strokeDashoffset: a.offset }}
                  transition={{
                    duration: 0.85,
                    delay: 0.18 + idx * 0.09,
                    ease: [0.22, 1, 0.36, 1],
                  }}
                />
              ))}
            </motion.g>
          </svg>
          <div className="qo-ring-center">
            <strong className="mono">{centerValue}</strong>
            <span>{centerLabel}</span>
          </div>
        </div>

        <div className="qo-ring-legend">
          {segments.map((s, idx) => (
            <motion.div
              key={s.code}
              className="qo-legend-pill"
              initial={{ opacity: 0, x: 16 }}
              animate={{ opacity: 1, x: 0 }}
              transition={{ duration: 0.38, delay: 0.2 + idx * 0.06 }}
            >
              <span className="qo-legend-orb" style={{ background: s.color }} />
              <div className="qo-legend-meta">
                <span className="qo-legend-code">{s.code}</span>
                <span className="qo-legend-label">{s.label}</span>
              </div>
            </motion.div>
          ))}
        </div>
      </div>
    </motion.div>
  );
};

/* ── 3. Vertical Rounded Pill Allocation Bars (Ref Image 2 Left) ───────── */
export interface ConfidenceBarItem {
  symbol: string;
  pct: number; // 0..100
  badge: string;
  hot?: boolean;
}

interface PairConfidenceBarsProps {
  title: string;
  subtitle: string;
  items: ConfidenceBarItem[];
  onPickSymbol: (sym: string) => void;
}

export const PairConfidenceBars: React.FC<PairConfidenceBarsProps> = ({
  title,
  subtitle,
  items,
  onPickSymbol,
}) => {
  return (
    <motion.div
      className="qo-glass-card"
      initial={{ opacity: 0, y: 20 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.5, delay: 0.2, ease: [0.22, 1, 0.36, 1] }}
    >
      <div className="qo-card-row">
        <div>
          <span className="qo-card-title">{title}</span>
          <div className="qo-card-sub">{subtitle}</div>
        </div>
      </div>

      <div className="qo-vbars-row">
        {items.slice(0, 4).map((it, idx) => {
          const clamped = Math.max(12, Math.min(100, it.pct));
          return (
            <motion.button
              key={it.symbol}
              type="button"
              className="qo-vbar-slot"
              onClick={() => onPickSymbol(it.symbol)}
              whileTap={{ scale: 0.94 }}
              initial={{ opacity: 0, y: 14 }}
              animate={{ opacity: 1, y: 0 }}
              transition={{ duration: 0.4, delay: 0.22 + idx * 0.07 }}
            >
              <div className="qo-vbar-track">
                <motion.div
                  className={`qo-vbar-fill ${it.hot ? 'hot' : ''}`}
                  initial={{ height: '10%' }}
                  animate={{ height: `${clamped}%` }}
                  transition={{
                    type: 'spring',
                    stiffness: 120,
                    damping: 18,
                    delay: 0.24 + idx * 0.08,
                  }}
                >
                  <span className="qo-vbar-cap">{it.symbol.replace(/USDT$/, '').slice(0, 4)}</span>
                </motion.div>
                <div className="qo-vbar-bottom">
                  <span className="mono">{Math.round(it.pct)}%</span>
                  <small>{it.badge}</small>
                </div>
              </div>
            </motion.button>
          );
        })}
      </div>
    </motion.div>
  );
};

/* ── 4. Dot-Matrix Activity Heatmap (Ref Image 2 Middle) ───────────────── */
interface ActivityDotMatrixProps {
  title: string;
  statText: string;
  values: number[]; // 0 = dim, 1 = violet (WAIT/scan), 2 = green (positive/entered/live)
}

export const ActivityDotMatrix: React.FC<ActivityDotMatrixProps> = ({
  title,
  statText,
  values,
}) => {
  const cols = 14;
  const rows = 5;
  const cells = useMemo(() => {
    const total = cols * rows;
    const out: number[] = [];
    for (let i = 0; i < total; i++) {
      out.push(values[i] ?? 0);
    }
    return out;
  }, [values]);

  return (
    <motion.div
      className="qo-glass-card"
      initial={{ opacity: 0, y: 20 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.5, delay: 0.24, ease: [0.22, 1, 0.36, 1] }}
    >
      <div className="qo-card-row">
        <span className="qo-card-title">{title}</span>
        <span className="qo-card-stat mono">{statText}</span>
      </div>
      <div className="qo-dot-grid" role="img" aria-label={title}>
        {cells.map((v, i) => (
          <motion.span
            key={i}
            className={`qo-dot-cell lvl-${v}`}
            initial={{ scale: 0, opacity: 0 }}
            animate={{ scale: 1, opacity: 1 }}
            transition={{
              delay: 0.08 + (i % cols) * 0.025 + Math.floor(i / cols) * 0.02,
              type: 'spring',
              stiffness: 280,
              damping: 20,
            }}
          />
        ))}
      </div>
      <div className="qo-dot-legend">
        <span><i className="lvl-0" /> Quiet</span>
        <span><i className="lvl-1" /> Scan / Wait</span>
        <span><i className="lvl-2" /> Active / Win</span>
      </div>
    </motion.div>
  );
};

/* ── 5. Glowing Dual-Line Insights Chart (Ref Image 2 Middle) ──────────── */
interface InsightsDualLineProps {
  title: string;
  primaryLabel: string;
  secondaryLabel: string;
  totalText: string;
  primarySeries: number[];
  secondarySeries: number[];
}

export const InsightsDualLineChart: React.FC<InsightsDualLineProps> = ({
  title,
  primaryLabel,
  secondaryLabel,
  totalText,
  primarySeries,
  secondarySeries,
}) => {
  const w = 310;
  const h = 108;
  const padX = 12;
  const padY = 14;

  const toPath = (arr: number[], minV: number, maxV: number) => {
    const safe = arr.length >= 2 ? arr : [0, 0];
    const span = Math.max(1e-6, maxV - minV);
    return safe
      .map((val, i) => {
        const x = padX + (i / (safe.length - 1)) * (w - padX * 2);
        const y = h - padY - ((val - minV) / span) * (h - padY * 2);
        return `${i === 0 ? 'M' : 'L'}${x.toFixed(1)},${y.toFixed(1)}`;
      })
      .join(' ');
  };

  const all = [...primarySeries, ...secondarySeries].filter((v) => Number.isFinite(v));
  const minV = all.length ? Math.min(...all) : 0;
  const maxV = all.length ? Math.max(...all) : 1;
  const p1 = toPath(primarySeries, minV, maxV);
  const p2 = toPath(secondarySeries, minV, maxV);

  const lastPt = (arr: number[]) => {
    const safe = arr.length >= 2 ? arr : [0, 0];
    const span = Math.max(1e-6, maxV - minV);
    const val = safe[safe.length - 1];
    return {
      x: w - padX,
      y: h - padY - ((val - minV) / span) * (h - padY * 2),
    };
  };
  const end1 = lastPt(primarySeries);
  const end2 = lastPt(secondarySeries);

  return (
    <motion.div
      className="qo-glass-card"
      initial={{ opacity: 0, y: 20 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.5, delay: 0.16, ease: [0.22, 1, 0.36, 1] }}
    >
      <div className="qo-card-row">
        <div>
          <span className="qo-card-title">{title}</span>
          <div className="qo-line-legend">
            <span><i className="green" /> {primaryLabel}</span>
            <span><i className="white" /> {secondaryLabel}</span>
          </div>
        </div>
        <span className="qo-card-stat mono">{totalText}</span>
      </div>

      <svg viewBox={`0 0 ${w} ${h}`} className="qo-dual-svg">
        {[0.2, 0.5, 0.8].map((r) => (
          <line
            key={r}
            x1={padX}
            x2={w - padX}
            y1={h * r}
            y2={h * r}
            stroke="rgba(255,255,255,0.06)"
            strokeDasharray="3 5"
          />
        ))}
        <motion.path
          d={p2}
          fill="none"
          stroke="rgba(255,255,255,0.82)"
          strokeWidth="2.2"
          strokeLinecap="round"
          strokeLinejoin="round"
          initial={{ pathLength: 0 }}
          animate={{ pathLength: 1 }}
          transition={{ duration: 1.05, ease: [0.22, 1, 0.36, 1] }}
        />
        <motion.path
          d={p1}
          fill="none"
          stroke="#4cf08d"
          strokeWidth="2.6"
          strokeLinecap="round"
          strokeLinejoin="round"
          initial={{ pathLength: 0 }}
          animate={{ pathLength: 1 }}
          transition={{ duration: 1.15, delay: 0.1, ease: [0.22, 1, 0.36, 1] }}
        />
        <motion.circle
          cx={end2.x}
          cy={end2.y}
          r="4"
          fill="#ffffff"
          animate={{ r: [3.5, 5.5, 3.5] }}
          transition={{ duration: 2.2, repeat: Infinity, ease: 'easeInOut' }}
        />
        <motion.circle
          cx={end1.x}
          cy={end1.y}
          r="4.5"
          fill="#4cf08d"
          animate={{ r: [4, 7, 4], opacity: [1, 0.72, 1] }}
          transition={{ duration: 1.8, repeat: Infinity, ease: 'easeInOut' }}
        />
      </svg>
    </motion.div>
  );
};
