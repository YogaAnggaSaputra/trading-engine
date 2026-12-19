import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  EngineRealtimeEvent,
  ObservatoryEnvelope,
  ObservatorySnapshot,
  TailscaleViewerInfo,
} from '../types/observatory';
import { withAuthQuery } from '../lib/format';

export type StreamStatus = 'connecting' | 'live' | 'paused' | 'reconnecting' | 'error';

export interface ObservatoryStreamState {
  snapshot: ObservatorySnapshot | null;
  viewer: TailscaleViewerInfo | null;
  status: StreamStatus;
  error: string | null;
  lastHeartbeatAt: number | null;
  tickCount: number;
  paused: boolean;
  toasts: EngineRealtimeEvent[];
  dismissToast: (id: string) => void;
  togglePause: () => void;
  refreshNow: () => Promise<void>;
}

export function useObservatoryStream(soundAlerts = false): ObservatoryStreamState {
  const [snapshot, setSnapshot] = useState<ObservatorySnapshot | null>(null);
  const [viewer, setViewer] = useState<TailscaleViewerInfo | null>(null);
  const [status, setStatus] = useState<StreamStatus>('connecting');
  const [error, setError] = useState<string | null>(null);
  const [lastHeartbeatAt, setLastHeartbeatAt] = useState<number | null>(null);
  const [tickCount, setTickCount] = useState(0);
  const [paused, setPaused] = useState(false);
  const [toasts, setToasts] = useState<EngineRealtimeEvent[]>([]);

  const pausedRef = useRef(false);
  pausedRef.current = paused;
  const soundRef = useRef(soundAlerts);
  soundRef.current = soundAlerts;

  const dismissToast = useCallback((id: string) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const fetchOnce = useCallback(async () => {
    try {
      const res = await fetch(withAuthQuery('/ui/api/snapshot'), {
        headers: { Accept: 'application/json' },
      });
      if (!res.ok) {
        const body = await res.json().catch(() => null);
        throw new Error(body?.error || `HTTP ${res.status}`);
      }
      const env: ObservatoryEnvelope<ObservatorySnapshot> = await res.json();
      setViewer(env.viewer);
      setSnapshot(env.data);
      setLastHeartbeatAt(Date.now());
      setTickCount((c) => c + 1);
      setError(null);
      if (!pausedRef.current) {
        setStatus('live');
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to fetch daemon snapshot');
      setStatus('error');
    }
  }, []);

  useEffect(() => {
    fetchOnce();
  }, [fetchOnce]);

  useEffect(() => {
    if (paused) {
      setStatus('paused');
      return;
    }

    let es: EventSource | null = null;
    let retryTimer: number | null = null;
    let closed = false;
    let attempt = 0;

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

    const connect = () => {
      if (closed) return;
      setStatus(attempt === 0 ? 'connecting' : 'reconnecting');
      es = new EventSource(withAuthQuery('/ui/api/stream'));

      es.addEventListener('snapshot', (ev) => {
        if (pausedRef.current) return;
        try {
          const parsed: ObservatoryEnvelope<ObservatorySnapshot> = JSON.parse(
            (ev as MessageEvent).data,
          );
          attempt = 0;
          setViewer(parsed.viewer);
          setSnapshot(parsed.data);
          setLastHeartbeatAt(Date.now());
          setTickCount((c) => c + 1);
          setError(null);
          setStatus('live');
        } catch {
          // ignore malformed chunk
        }
      });

      es.addEventListener('engine_event', (ev) => {
        if (pausedRef.current) return;
        setLastHeartbeatAt(Date.now());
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

      es.onerror = () => {
        es?.close();
        if (closed) return;
        attempt += 1;
        setStatus('reconnecting');
        const delay = Math.min(1000 * Math.pow(1.6, attempt), 8000);
        retryTimer = window.setTimeout(connect, delay);
      };
    };

    connect();

    return () => {
      closed = true;
      if (retryTimer !== null) window.clearTimeout(retryTimer);
      es?.close();
    };
  }, [paused]);

  const togglePause = useCallback(() => {
    setPaused((p) => !p);
  }, []);

  return {
    snapshot,
    viewer,
    status,
    error,
    lastHeartbeatAt,
    tickCount,
    paused,
    toasts,
    dismissToast,
    togglePause,
    refreshNow: fetchOnce,
  };
}
