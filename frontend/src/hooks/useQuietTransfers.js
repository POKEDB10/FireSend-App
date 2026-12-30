import { useEffect, useMemo, useRef, useState } from 'react';

const NONE = new Set();
const SILENCE_MS = 5000;
// With every byte there the file is being checked, not waited for.
const moving = (item) => item.status === 'running' && !(item.size > 0 && item.done >= item.size);

/**
 * The same transfers; a running one whose bytes have stood still for a while has no speed and `quiet: true`, or its row
 * would go on showing the last speed until the connection is given up. With a low speed limit the steps are far apart:
 * three times the last pause between two of them is still normal.
 */
export function useQuietTransfers(transfers) {
  const moved = useRef(new Map());
  const [quiet, setQuiet] = useState(NONE);
  const running = transfers.some(moving);

  useEffect(() => {
    const now = Date.now();
    moved.current = new Map(transfers.filter(moving).map(({ id, done }) => {
      const last = moved.current.get(id);
      return [id, last?.done === done ? last : { done, at: now, pause: last ? now - last.at : 0 }];
    }));
  }, [transfers]);

  useEffect(() => {
    if (!running) return undefined;
    const timer = setInterval(() => {
      const now = Date.now();
      const ids = [...moved.current].filter(([, { at, pause }]) => now - at > Math.max(SILENCE_MS, 3 * pause)).map(([id]) => id);
      setQuiet((old) => (ids.length === old.size && ids.every((id) => old.has(id)) ? old : new Set(ids)));
    }, 1000);
    return () => clearInterval(timer);
  }, [running]);

  return useMemo(() => (quiet.size && running
    ? transfers.map((item) => (moving(item) && quiet.has(item.id) ? { ...item, speed: 0, etaSecs: null, quiet: true } : item))
    : transfers), [transfers, quiet, running]);
}
