import React, { useEffect } from 'react';
import { motion } from 'framer-motion';

interface Props {
  onDone: () => void;
}

export const LaunchSplash: React.FC<Props> = ({ onDone }) => {
  useEffect(() => {
    const t = window.setTimeout(onDone, 1450);
    return () => window.clearTimeout(t);
  }, [onDone]);

  return (
    <motion.div
      className="qo-splash"
      initial={{ opacity: 1 }}
      exit={{ opacity: 0, scale: 1.04, filter: 'blur(8px)' }}
      transition={{ duration: 0.45, ease: [0.22, 1, 0.36, 1] }}
    >
      <div className="qo-splash-aurora" aria-hidden="true" />
      <div className="qo-splash-center">
        <div className="qo-orbit-stage" aria-hidden="true">
          <motion.svg
            viewBox="0 0 180 180"
            className="qo-orbit-svg"
            animate={{ rotate: 360 }}
            transition={{ duration: 12, ease: 'linear', repeat: Infinity }}
          >
            <defs>
              <linearGradient id="qoOrbitGrad" x1="0%" y1="0%" x2="100%" y2="100%">
                <stop offset="0%" stopColor="#8b7dff" />
                <stop offset="50%" stopColor="#3ee57f" />
                <stop offset="100%" stopColor="#ffbe3d" />
              </linearGradient>
            </defs>
            <circle
              cx="90"
              cy="90"
              r="76"
              fill="none"
              stroke="rgba(255,255,255,0.08)"
              strokeWidth="1.5"
              strokeDasharray="6 10"
            />
            <circle
              cx="90"
              cy="90"
              r="62"
              fill="none"
              stroke="url(#qoOrbitGrad)"
              strokeWidth="4"
              strokeLinecap="round"
              strokeDasharray="130 260"
            />
            <circle cx="152" cy="90" r="5" fill="#3ee57f" />
          </motion.svg>
          <motion.div
            className="qo-splash-orb"
            initial={{ scale: 0.65, opacity: 0 }}
            animate={{ scale: [0.85, 1.04, 1], opacity: 1 }}
            transition={{ duration: 0.75, ease: [0.16, 1, 0.3, 1] }}
          >
            <svg viewBox="0 0 40 40" width="38" height="38" fill="none">
              <path
                d="M7 22H15L20 12L25 28L29 19H33"
                stroke="#ffffff"
                strokeWidth="3.2"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
              <circle cx="33" cy="19" r="3" fill="#3ee57f" />
            </svg>
          </motion.div>
        </div>

        <motion.div
          className="qo-splash-brand"
          initial={{ opacity: 0, y: 16 }}
          animate={{ opacity: 1, y: 0 }}
          transition={{ delay: 0.2, duration: 0.55, ease: [0.22, 1, 0.36, 1] }}
        >
          <span>Quant Observatory</span>
          <small>Private Tailscale Futures Telemetry</small>
        </motion.div>

        <motion.div
          className="qo-splash-loader"
          initial={{ scaleX: 0 }}
          animate={{ scaleX: 1 }}
          transition={{ duration: 1.15, ease: [0.22, 1, 0.36, 1] }}
        />
      </div>
    </motion.div>
  );
};
