export function toNum(v: string | number | null | undefined, fallback = 0): number {
  if (v === null || v === undefined) return fallback;
  const n = typeof v === 'number' ? v : Number(v);
  return Number.isFinite(n) ? n : fallback;
}

export function fmtPrice(v: string | number | null | undefined): string {
  const n = toNum(v, NaN);
  if (!Number.isFinite(n)) return '—';
  if (Math.abs(n) >= 1000) return n.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
  if (Math.abs(n) >= 1) return n.toLocaleString('en-US', { minimumFractionDigits: 3, maximumFractionDigits: 4 });
  return n.toLocaleString('en-US', { minimumFractionDigits: 5, maximumFractionDigits: 6 });
}

export function fmtUsdt(v: string | number | null | undefined, signed = false): string {
  const n = toNum(v, NaN);
  if (!Number.isFinite(n)) return '—';
  const sign = signed && n > 0 ? '+' : '';
  return `${sign}$${n.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

export function fmtCompactUsdt(v: string | number | null | undefined): string {
  const n = toNum(v, NaN);
  if (!Number.isFinite(n)) return '—';
  if (Math.abs(n) >= 1e9) return `$${(n / 1e9).toFixed(2)}B`;
  if (Math.abs(n) >= 1e6) return `$${(n / 1e6).toFixed(1)}M`;
  if (Math.abs(n) >= 1e3) return `$${(n / 1e3).toFixed(1)}k`;
  return `$${n.toFixed(0)}`;
}

export function fmtPct(v: string | number | null | undefined, digits = 2, signed = false): string {
  const n = toNum(v, NaN);
  if (!Number.isFinite(n)) return '—';
  const sign = signed && n > 0 ? '+' : '';
  return `${sign}${n.toFixed(digits)}%`;
}

export function fmtSigned(v: number | string | null | undefined, digits = 2, suffix = ''): string {
  const n = toNum(v, NaN);
  if (!Number.isFinite(n)) return '—';
  const sign = n > 0 ? '+' : '';
  return `${sign}${n.toFixed(digits)}${suffix}`;
}

export function fmtTime(iso: string | null | undefined): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '—';
  return d.toLocaleTimeString('en-GB', { hour12: false, hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

export function fmtAge(iso: string | null | undefined): string {
  if (!iso) return '—';
  const ms = Date.now() - new Date(iso).getTime();
  if (!Number.isFinite(ms)) return '—';
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s ago`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s ago`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m ago`;
}

export function fmtDuration(secs: number): string {
  if (!Number.isFinite(secs) || secs < 0) return '—';
  const s = Math.floor(secs);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m`;
}

export function humanizeCode(code: string | null | undefined): string {
  if (!code) return '—';
  if (code === 'ThreeStage40_35_25' || code === 'three_stage40_35_25') return '3-Stage 40/35/25';
  if (code === 'TwoStage50_50' || code === 'two_stage50_50') return '2-Stage 50/50';
  if (code === 'SingleStage100' || code === 'single_stage100' || code === 'SingleFullExit') return 'Single 100% Exit';
  return code
    .replace(/([a-z])([A-Z])/g, '$1 $2')
    .replace(/_/g, ' ')
    .toLowerCase()
    .replace(/\b\w/g, (c) => c.toUpperCase());
}

export function fmtProfitFactor(pf: number | null | undefined, status?: string): string {
  if (pf !== null && pf !== undefined && Number.isFinite(pf)) {
    return pf.toFixed(2);
  }
  if (!status || status.includes('ZERO')) return 'N/A';
  if (status.includes('INF')) return '∞';
  return humanizeCode(status);
}

export function getTokenParam(): string | null {
  try {
    const u = new URL(window.location.href);
    return u.searchParams.get('token');
  } catch {
    return null;
  }
}

export function withAuthQuery(path: string): string {
  const tok = getTokenParam();
  if (!tok) return path;
  const sep = path.includes('?') ? '&' : '?';
  return `${path}${sep}token=${encodeURIComponent(tok)}`;
}
