import React, { useEffect, useRef, useState } from 'react';

interface AnimatedNumberProps {
  value: number;
  decimals?: number;
  prefix?: string;
  suffix?: string;
  signed?: boolean;
  durationMs?: number;
  className?: string;
}

export const AnimatedNumber: React.FC<AnimatedNumberProps> = ({
  value,
  decimals = 2,
  prefix = '',
  suffix = '',
  signed = false,
  durationMs = 680,
  className = '',
}) => {
  const safeVal = Number.isFinite(value) ? value : 0;
  const [display, setDisplay] = useState<number>(safeVal);
  const prevRef = useRef<number>(safeVal);
  const rafRef = useRef<number | null>(null);

  useEffect(() => {
    const startVal = prevRef.current;
    const endVal = safeVal;
    if (Math.abs(endVal - startVal) < Math.pow(10, -(decimals + 2))) {
      setDisplay(endVal);
      prevRef.current = endVal;
      return;
    }

    const startTime = performance.now();
    const tick = (now: number) => {
      const t = Math.min(1, (now - startTime) / durationMs);
      // Smooth quintic ease-out for premium fintech feel
      const eased = 1 - Math.pow(1 - t, 4);
      setDisplay(startVal + (endVal - startVal) * eased);
      if (t < 1) {
        rafRef.current = requestAnimationFrame(tick);
      } else {
        prevRef.current = endVal;
      }
    };
    rafRef.current = requestAnimationFrame(tick);
    return () => {
      if (rafRef.current !== null) cancelAnimationFrame(rafRef.current);
    };
  }, [safeVal, decimals, durationMs]);

  const sign = signed && display > 0 ? '+' : '';
  const formatted = display.toLocaleString('en-US', {
    minimumFractionDigits: decimals,
    maximumFractionDigits: decimals,
  });

  return (
    <span className={className}>
      {sign}
      {prefix}
      {formatted}
      {suffix}
    </span>
  );
};
