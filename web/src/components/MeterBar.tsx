import React from 'react';

interface Props {
  value: number;
  max: number;
  tone?: 'auto' | 'emerald' | 'amber' | 'scarlet' | 'cobalt';
  label?: string;
  rightText?: string;
  compact?: boolean;
}

export const MeterBar: React.FC<Props> = ({
  value,
  max,
  tone = 'auto',
  label,
  rightText,
  compact = false,
}) => {
  const safeMax = max > 0 ? max : 100;
  const ratio = Math.max(0, Math.min(1, value / safeMax));
  const pct = ratio * 100;

  const resolvedTone =
    tone === 'auto'
      ? ratio >= 0.85
        ? 'scarlet'
        : ratio >= 0.6
          ? 'amber'
          : 'emerald'
      : tone;

  const fillColor =
    resolvedTone === 'scarlet'
      ? 'var(--line-scarlet)'
      : resolvedTone === 'amber'
        ? 'var(--line-amber)'
        : resolvedTone === 'cobalt'
          ? 'var(--line-cobalt)'
          : 'var(--line-emerald)';

  return (
    <div className={`meter-wrap ${compact ? 'compact' : ''}`}>
      {(label || rightText) && (
        <div className="meter-head">
          <span className="meter-label">{label}</span>
          {rightText && <span className="meter-val mono">{rightText}</span>}
        </div>
      )}
      <div
        className="meter-track"
        role="progressbar"
        aria-valuenow={Number(value.toFixed(2))}
        aria-valuemin={0}
        aria-valuemax={Number(safeMax.toFixed(2))}
      >
        <div
          className="meter-fill"
          style={{ width: `${Math.max(pct, value > 0 ? 2 : 0)}%`, background: fillColor }}
        />
      </div>
    </div>
  );
};
