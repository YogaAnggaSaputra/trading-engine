const BASE_URL_KEY = 'qo.tailscale_base_url';
const TOKEN_KEY = 'qo.tailscale_token';
const CHANGE_EVENT = 'qo:connection-change';

export interface TailscaleConnectionConfig {
  baseUrl: string;
  token: string;
}

export function isNativeCapacitorApp(): boolean {
  try {
    const cap = (window as unknown as { Capacitor?: { isNativePlatform?: () => boolean } }).Capacitor;
    return Boolean(cap?.isNativePlatform?.());
  } catch {
    return false;
  }
}

export function normalizeBaseUrl(raw: string): string {
  let clean = raw.trim().replace(/\/+$/, '');
  if (!clean) return '';
  if (!/^https?:\/\//i.test(clean)) {
    clean = `http://${clean}`;
  }
  return clean;
}

export function loadConnectionConfig(): TailscaleConnectionConfig {
  try {
    const storedUrl = localStorage.getItem(BASE_URL_KEY) ?? '';
    const storedTok = localStorage.getItem(TOKEN_KEY) ?? '';
    const urlTok = new URL(window.location.href).searchParams.get('token') ?? '';
    return {
      baseUrl: normalizeBaseUrl(storedUrl),
      token: storedTok || urlTok,
    };
  } catch {
    return { baseUrl: '', token: '' };
  }
}

export function saveConnectionConfig(cfg: TailscaleConnectionConfig): TailscaleConnectionConfig {
  const normalized: TailscaleConnectionConfig = {
    baseUrl: normalizeBaseUrl(cfg.baseUrl),
    token: cfg.token.trim(),
  };
  try {
    if (normalized.baseUrl) {
      localStorage.setItem(BASE_URL_KEY, normalized.baseUrl);
    } else {
      localStorage.removeItem(BASE_URL_KEY);
    }
    if (normalized.token) {
      localStorage.setItem(TOKEN_KEY, normalized.token);
    } else {
      localStorage.removeItem(TOKEN_KEY);
    }
    window.dispatchEvent(new CustomEvent(CHANGE_EVENT, { detail: normalized }));
  } catch {
    // ignore storage quota errors
  }
  return normalized;
}

export function subscribeConnectionChange(cb: (cfg: TailscaleConnectionConfig) => void): () => void {
  const handler = (ev: Event) => {
    const detail = (ev as CustomEvent<TailscaleConnectionConfig>).detail;
    cb(detail ?? loadConnectionConfig());
  };
  window.addEventListener(CHANGE_EVENT, handler);
  return () => window.removeEventListener(CHANGE_EVENT, handler);
}

export function buildApiUrl(path: string, override?: TailscaleConnectionConfig): string {
  const cfg = override ?? loadConnectionConfig();
  const base = cfg.baseUrl;
  const full = path.startsWith('http://') || path.startsWith('https://')
    ? path
    : `${base}${path.startsWith('/') ? path : `/${path}`}`;
  if (!cfg.token) return full;
  const sep = full.includes('?') ? '&' : '?';
  return `${full}${sep}token=${encodeURIComponent(cfg.token)}`;
}

export interface ConnectionTestResult {
  ok: boolean;
  latencyMs: number;
  message: string;
  tier?: string;
  mode?: string;
  peerIp?: string;
}

export async function testTailscaleConnection(
  baseUrl: string,
  token: string,
): Promise<ConnectionTestResult> {
  const normalized = normalizeBaseUrl(baseUrl);
  if (!normalized && isNativeCapacitorApp()) {
    return {
      ok: false,
      latencyMs: 0,
      message: 'Masukkan IP/URL Tailscale VPS dulu (contoh: http://100.x.y.z:8080)',
    };
  }
  if (normalized) {
    try {
      const parsed = new URL(normalized);
      if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
        return { ok: false, latencyMs: 0, message: 'URL harus diawali http:// atau https://' };
      }
    } catch {
      return { ok: false, latencyMs: 0, message: `Format URL tidak valid: ${normalized}` };
    }
  }
  const t0 = performance.now();
  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), 8000);
  const target = buildApiUrl('/ui/api/snapshot', { baseUrl: normalized, token: token.trim() });
  try {
    const res = await fetch(target, {
      method: 'GET',
      headers: { Accept: 'application/json' },
      cache: 'no-store',
      signal: controller.signal,
    });
    const latencyMs = Math.max(1, Math.round(performance.now() - t0));
    if (!res.ok) {
      const errBody = await res.json().catch(() => null);
      const rawErr =
        typeof errBody?.error === 'string'
          ? errBody.error
          : typeof errBody?.message === 'string'
            ? errBody.message
            : `HTTP ${res.status} — cek token / update daemon VPS`;
      return {
        ok: false,
        latencyMs,
        message: rawErr,
      };
    }
    const env = await res.json();
    return {
      ok: true,
      latencyMs,
      message: 'Terhubung aman via Tailscale',
      tier: env?.data?.health?.capital_profile?.tier?.toUpperCase(),
      mode: env?.data?.health?.execution_mode?.toUpperCase(),
      peerIp: env?.viewer?.peer_ip,
    };
  } catch (err) {
    const latencyMs = Math.max(1, Math.round(performance.now() - t0));
    const detail = err instanceof Error ? err.message : String(err);
    const msg =
      err instanceof Error && err.name === 'AbortError'
        ? `Timeout (8s) ke ${normalized || 'VPS'} — pastikan Tailscale aktif di HP & VPS`
        : `Gagal fetch ke ${normalized || 'VPS'} (${detail}). Pastikan Tailscale aktif, port benar, dan VPS sudah pakai build terbaru (CORS aktif).`;
    return { ok: false, latencyMs, message: msg };
  } finally {
    window.clearTimeout(timer);
  }
}
