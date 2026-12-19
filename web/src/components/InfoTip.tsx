import React, { useEffect, useRef, useState } from 'react';
import { HelpCircle } from 'lucide-react';
import { METRIC_TIPS, type Lang } from '../lib/i18n';

interface Props {
  tipKey?: keyof typeof METRIC_TIPS;
  text?: string;
  lang: Lang;
}

export const InfoTip: React.FC<Props> = ({ tipKey, text, lang }) => {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLSpanElement | null>(null);

  const content =
    text ?? (tipKey && METRIC_TIPS[tipKey] ? METRIC_TIPS[tipKey][lang] : '');

  useEffect(() => {
    if (!open) return;
    const onDocClick = (e: MouseEvent | TouchEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onDocClick);
    document.addEventListener('touchstart', onDocClick, { passive: true });
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDocClick);
      document.removeEventListener('touchstart', onDocClick);
      document.removeEventListener('keydown', onKey);
    };
  }, [open]);

  if (!content) return null;

  return (
    <span className="infotip-wrap" ref={wrapRef}>
      <button
        type="button"
        className={`infotip-btn ${open ? 'open' : ''}`}
        aria-label={lang === 'id' ? 'Penjelasan metrik' : 'Metric explanation'}
        aria-expanded={open}
        onClick={(e) => {
          e.stopPropagation();
          setOpen((v) => !v);
        }}
      >
        <HelpCircle size={13} strokeWidth={1.8} />
      </button>
      {open && (
        <span className="infotip-popover" role="tooltip">
          {content}
        </span>
      )}
    </span>
  );
};
