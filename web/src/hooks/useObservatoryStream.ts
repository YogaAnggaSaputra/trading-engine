import { useCallback, useEffect, useRef, useState } from 'react';
import type {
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
  togglePause: () => void;
  refreshNow: () => Promise<void>;
}

export function useObservatoryStream(): ObservatoryStreamState {
  const [snapshot, setSnapshot] = useState<ObservatorySnapshot | null>(null);
  const [viewer, setViewer] = useState<TailscaleViewerInfo | null>(null);
  const [status, setStatus] = useState<StreamStatus>('connecting');
  const [error, setError] = useState<string | null>(null);
  const [lastHeartbeatAt, setLastHeartbeatAt] = useState<number | null>(null);
  const [tickCount, setTickCount] = useState(0);
  const [paused, setPaused] = useState(false);

  const pausedRef = useRef(false);
  pausedRef.current = paused;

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

      es.addEventListener('engine_event', () => {
        if (!pausedRef.current) {
          setLastHeartbeatAt(Date.now());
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
    togglePause,
    refreshNow: fetchOnce,
  };
}
