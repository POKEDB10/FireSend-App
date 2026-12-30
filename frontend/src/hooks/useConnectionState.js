import { listen } from '@tauri-apps/api/event';
import { getPref } from '../services/prefs.js';
import { useEffect, useRef, useState } from 'react';

const POLL_INTERVAL_MS = 15_000;
// Only the network failed: trying again needs no answer from the user. A refused password or a changed key does.
const NETWORK_REASONS = ['Connection lost', 'Server unreachable'];

function reconnectHostKeyCode(error, message) {
  if (error?.code === 'HOST_KEY_MISMATCH' || error?.code === 'HOST_KEY_UNKNOWN') return error.code;
  if (message.startsWith('HOST_KEY_MISMATCH:')) return 'HOST_KEY_MISMATCH';
  if (message.trimStart().startsWith('{')) {
    try {
      return JSON.parse(message)?.code;
    } catch {
      // Use the short error text below if this is not a JSON error.
    }
  }
}

export function useConnectionState(sessionId, connection, onLog) {
  const [status, setStatus] = useState(null);
  const [pendingSessionId, setPendingSessionId] = useState(null);
  const currentSession = useRef(null);
  const reconnectRef = useRef(null);

  useEffect(() => {
    if (!sessionId) return;
    let unlisten;
    let polling = false;
    const session = { id: sessionId, event: null, revision: 0, pending: false };
    currentSession.current = session;
    setStatus(null);
    setPendingSessionId(null);

    listen('connection:state', ({ payload }) => {
      if (currentSession.current !== session || payload?.sessionId !== sessionId) return;
      session.event = payload;
      session.revision += 1;
      setStatus(payload);
    }).then((dispose) => {
      if (currentSession.current === session) unlisten = dispose;
      else dispose();
    }).catch(() => {});

    const timer = setInterval(async () => {
      if (document.visibilityState !== 'visible' || polling || session.pending || !connection?.alive) return;
      // Discard a poll result if a newer event or reconnect superseded it.
      const revision = session.revision;
      polling = true;
      try {
        const payload = await connection.alive();
        if (currentSession.current === session && session.revision === revision && payload?.sessionId === sessionId) {
          setStatus(payload);
          // Lists and transfers have connections of their own and work again by themselves.
          if (getPref('autoReconnect') && payload.state === 'disconnected' && NETWORK_REASONS.includes(payload.reason)) reconnectRef.current?.({ quiet: true });
        }
      } catch {
        if (currentSession.current === session && session.revision === revision) {
          setStatus({ sessionId, state: 'disconnected' });
        }
      } finally {
        polling = false;
      }
    }, POLL_INTERVAL_MS);

    return () => {
      currentSession.current = null;
      clearInterval(timer);
      unlisten?.();
    };
  }, [connection, sessionId]);

  const currentStatus = status?.sessionId === sessionId ? status : null;
  const reconnecting = (pendingSessionId !== null && pendingSessionId === sessionId)
    || currentStatus?.state === 'reconnecting';

  async function reconnect({ quiet = false } = {}) {
    const session = currentSession.current;
    if (!session || session.id !== sessionId || session.pending || reconnecting || !connection?.reconnect) return;
    const previousEvent = session.event;
    session.revision += 1;
    session.pending = true;
    setPendingSessionId(sessionId);
    try {
      const payload = await connection.reconnect();
      if (currentSession.current === session && payload?.sessionId === sessionId) setStatus(payload);
    } catch (error) {
      if (currentSession.current !== session) return;
      const message = String(error?.message || error || 'Connection failed');
      const event = session.event;
      const hostKeyCode = reconnectHostKeyCode(error, message);
      if (hostKeyCode === 'HOST_KEY_UNKNOWN') {
        setStatus({ sessionId, state: 'needsTrust' });
      } else {
        const eventReason = event !== previousEvent && event?.state === 'disconnected' && event.reason;
        const shortMessage = message.trim().split(/\r?\n/, 1)[0].slice(0, 160);
        const reason = hostKeyCode === 'HOST_KEY_MISMATCH' ? 'Server key changed' : eventReason || shortMessage || 'Connection failed';
        setStatus({ sessionId, state: 'disconnected', reason });
      }
      // An unknown key is a question ("Check server key"), not a failure.
      if (!quiet && hostKeyCode !== 'HOST_KEY_UNKNOWN') onLog?.(message, 'error');
    } finally {
      session.pending = false;
      if (currentSession.current === session) setPendingSessionId(null);
    }
  }

  useEffect(() => { reconnectRef.current = reconnect; });

  return {
    state: reconnecting ? 'reconnecting' : currentStatus?.state ?? (sessionId ? 'connected' : 'disconnected'),
    reason: currentStatus?.reason,
    reconnecting,
    reconnect: () => reconnect(),
  };
}
