import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  EngineRealtimeEvent,
  ObservatoryEnvelope,
  ObservatorySnapshot,
  TailscaleViewerInfo,
} from '../types/observatory';
import { withAuthQuery } from '../lib/format';
import { isNativeCapacitorApp, loadConnectionConfig, subscribeConnectionChange } from '../lib/connection';

export type StreamStatus =
  | 'connecting'
  | 'live'
  | 'stale'
  | 'paused'
  | 'reconnecting'
  | 'error';

/** UI may ONLY report `LIVE` when fresh server data/heartbeat arrived within the last 10 seconds. */
export const LIVE_FRESHNESS_THRESHOLD_MS = 10_000;

/**
 * Exponential backoff with jitter (1s -> 2s -> 4s -> 8s -> 16s -> 30s + up to 40% jitter)
 * preventing tight reconnect storms on transient Tailscale/proxy hiccups.
 */
export function computeReconnectDelayMs(attempt: number, rand01 = Math.random()): number {
  const expStep = Math.max(0, Math.min(attempt - 1, 5));
  const baseMs = Math.min(1000 * Math.pow(2, expStep), 30_000);
  const jitterWindow = Math.max(250, Math.floor(baseMs * 0.4));
  const jitterMs = Math.floor(Math.max(0, Math.min(rand01, 0.9999)) * jitterWindow);
  return baseMs + jitterMs;
}

export interface ObservatoryStreamState {
  snapshot: ObservatorySnapshot | null;
  viewer: TailscaleViewerInfo | null;
  status: StreamStatus;
  error: string | null;
  lastHeartbeatAt: number | null;
  dataAgeMs: number | null;
  tickCount: number;
  /** Consecutive failed reconnect attempts (0 when connected). */
  reconnectAttempt: number;
  /** Cumulative genuine disconnect failures since page load (NEVER incremented on normal ticks!). */
  reconnectCount: number;
  paused: boolean;
  toasts: EngineRealtimeEvent[];
  dismissToast: (id: string) => void;
  togglePause: () => void;
  refreshNow: () => Promise<void>;
}

type RawConnectionPhase = 'connecting' | 'open' | 'reconnecting' | 'error';

export function useObservatoryStream(soundAlerts = false): ObservatoryStreamState {
  const [snapshot, setSnapshot] = useState<ObservatorySnapshot | null>(null);
  const [viewer, setViewer] = useState<TailscaleViewerInfo | null>(null);
  const [phase, setPhase] = useState<RawConnectionPhase>('connecting');
  const [error, setError] = useState<string | null>(null);
  const [lastHeartbeatAt, setLastHeartbeatAt] = useState<number | null>(null);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());
  const [tickCount, setTickCount] = useState(0);
  const [reconnectAttempt, setReconnectAttempt] = useState(0);
  const [reconnectCount, setReconnectCount] = useState(0);
  const [paused, setPaused] = useState(false);
  const [connRev, setConnRev] = useState(0);
  const [toasts, setToasts] = useState<EngineRealtimeEvent[]>([]);

  useEffect(() => {
    return subscribeConnectionChange(() => {
      setError(null);
      setReconnectAttempt(0);
      setConnRev((r) => r + 1);
    });
  }, []);

  const pausedRef = useRef(false);
  pausedRef.current = paused;
  const soundRef = useRef(soundAlerts);
  soundRef.current = soundAlerts;

  // Tick local clock every 1s so `LIVE -> STALE` transitions honestly the instant data age >= 10s
  useEffect(() => {
    const id = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(id);
  }, []);

  const dismissToast = useCallback((id: string) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const fetchOnce = useCallback(async () => {
    if (isNativeCapacitorApp() && !loadConnectionConfig().baseUrl) {
      setPhase('connecting');
      setError(null);
      return;
    }
    try {
      const res = await fetch(withAuthQuery('/ui/api/snapshot'), {
        headers: { Accept: 'application/json' },
        cache: 'no-store',
      });
      if (!res.ok) {
        const body = await res.json().catch(() => null);
        throw new Error(body?.error || `HTTP ${res.status}`);
      }
      const env: ObservatoryEnvelope<ObservatorySnapshot> = await res.json();
      const ts = Date.now();
      setViewer(env.viewer);
      setSnapshot(env.data);
      setLastHeartbeatAt(ts);
      setNowMs(ts);
      setTickCount((c) => c + 1);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to fetch daemon snapshot');
      setPhase((prev) => (prev === 'open' ? prev : 'error'));
    }
  }, []);

  useEffect(() => {
    void fetchOnce();
  }, [fetchOnce, connRev]);

  useEffect(() => {
    if (paused) {
      return;
    }
    if (isNativeCapacitorApp() && !loadConnectionConfig().baseUrl) {
      return;
    }

    let es: EventSource | null = null;
    let retryTimer: number | null = null;
    let closed = false;
    let consecutiveFailures = 0;

    const playTone = (urgent: boolean) => {
      if (!soundRef.current) return;
      try {
        const ctx = new AudioContext();
        const osc = ctx.createOscillator();
        const gain = ctx.createGain();
        osc.type = 'sine';
        osc.frequency.value = urgent ? 660 : 520;
        gain.gain.setValueAtTime(0.06, ctx.currentTime);
        gain.gain.exponentialRampToValueAtTime(0.0001, ctx.currentTime + 0.18);
        osc.connect(gain);
        gain.connect(ctx.destination);
        osc.start();
        osc.stop(ctx.currentTime + 0.19);
      } catch {
        // Browser autoplay policy may block audio before user gesture
      }
    };

    const markHealthyFrame = () => {
      const ts = Date.now();
      consecutiveFailures = 0;
      setReconnectAttempt(0);
      setLastHeartbeatAt(ts);
      setNowMs(ts);
      setError(null);
      setPhase('open');
    };

    const connect = () => {
      if (closed) return;
      if (retryTimer !== null) {
        window.clearTimeout(retryTimer);
        retryTimer = null;
      }
      setPhase(consecutiveFailures === 0 ? 'connecting' : 'reconnecting');

      const source = new EventSource(withAuthQuery('/ui/api/stream'));
      es = source;
      let erroredOnThisSource = false;

      source.addEventListener('snapshot', (ev) => {
        if (closed || pausedRef.current) return;
        try {
          const parsed: ObservatoryEnvelope<ObservatorySnapshot> = JSON.parse(
            (ev as MessageEvent).data,
          );
          markHealthyFrame();
          setViewer(parsed.viewer);
          setSnapshot(parsed.data);
          setTickCount((c) => c + 1);
        } catch {
          // ignore malformed chunk
        }
      });

      source.addEventListener('heartbeat', () => {
        if (closed || pausedRef.current) return;
        markHealthyFrame();
      });

      source.addEventListener('engine_event', (ev) => {
        if (closed || pausedRef.current) return;
        markHealthyFrame();
        try {
          const parsed = JSON.parse((ev as MessageEvent).data) as {
            kind?: string;
            symbol?: string;
            at?: string;
          };
          const kind = parsed.kind ?? '';
          if (
            kind === 'position_opened' ||
            kind === 'trade_closed' ||
            kind === 'mode_changed' ||
            kind === 'liquidation'
          ) {
            const id = `${Date.now()}_${Math.random().toString(36).slice(2, 7)}`;
            const item: EngineRealtimeEvent = {
              id,
              kind,
              symbol: parsed.symbol ?? 'ENGINE',
              at: parsed.at ?? new Date().toISOString(),
            };
            setToasts((prev) => [item, ...prev].slice(0, 4));
            playTone(kind === 'mode_changed' || kind === 'liquidation');
            window.setTimeout(() => {
              setToasts((prev) => prev.filter((t) => t.id !== id));
            }, 6500);
          }
        } catch {
          // ignore non-json event
        }
      });

      source.onerror = () => {
        if (closed || erroredOnThisSource) return;
        erroredOnThisSource = true;
        source.close();
        if (es === source) {
          es = null;
        }
        consecutiveFailures += 1;
        setReconnectAttempt(consecutiveFailures);
        setReconnectCount((c) => c + 1);
        setPhase('reconnecting');
        const delayMs = computeReconnectDelayMs(consecutiveFailures);
        retryTimer = window.setTimeout(connect, delayMs);
      };
    };

    const handleOnline = () => {
      if (closed || pausedRef.current) return;
      if (retryTimer !== null) {
        window.clearTimeout(retryTimer);
        retryTimer = null;
        connect();
      }
    };
    window.addEventListener('online', handleOnline);

    connect();

    return () => {
      closed = true;
      window.removeEventListener('online', handleOnline);
      if (retryTimer !== null) window.clearTimeout(retryTimer);
      es?.close();
    };
  }, [paused, connRev]);

  const togglePause = useCallback(() => {
    setPaused((p) => !p);
  }, []);

  const dataAgeMs = lastHeartbeatAt !== null ? Math.max(0, nowMs - lastHeartbeatAt) : null;

  // Honest connection status derivation:
  // - `live` ONLY IF SSE connection is open AND latest data/heartbeat is strictly < 10 seconds old!
  // - If silent >= 10 seconds while open, report `stale` rather than fake `LIVE`.
  let status: StreamStatus;
  if (paused) {
    status = 'paused';
  } else if (phase === 'reconnecting') {
    status = 'reconnecting';
  } else if (phase === 'error') {
    status = 'error';
  } else if (phase === 'open') {
    status =
      dataAgeMs !== null && dataAgeMs < LIVE_FRESHNESS_THRESHOLD_MS ? 'live' : 'stale';
  } else {
    status =
      dataAgeMs !== null && dataAgeMs >= LIVE_FRESHNESS_THRESHOLD_MS ? 'stale' : 'connecting';
  }

  return {
    snapshot,
    viewer,
    status,
    error,
    lastHeartbeatAt,
    dataAgeMs,
    tickCount,
    reconnectAttempt,
    reconnectCount,
    paused,
    toasts,
    dismissToast,
    togglePause,
    refreshNow: fetchOnce,
  };
}
