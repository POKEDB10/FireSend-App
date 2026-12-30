// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, render } from '@testing-library/react';
import { listen } from '@tauri-apps/api/event';
import App from '../App.jsx';
import { createAppClient } from '../client/appClient.js';
import { trimMapToMaxByUpdatedAt } from '../utils/trimMap.js';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../client/appClient.js', () => ({ createAppClient: vi.fn() }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('../utils/trimMap.js', async () => {
  const real = await vi.importActual('../utils/trimMap.js');
  return { trimMapToMaxByUpdatedAt: vi.fn(real.trimMapToMaxByUpdatedAt) };
});
let shown;
vi.mock('../components/shell/WorkbenchShell.jsx', () => ({ default: (props) => { shown = props; return null; } }));

afterEach(() => { cleanup(); vi.useRealTimers(); });

const done = (n) => ({ id: `f${n}`, name: `f${n}`, direction: 'down', status: 'completed', size: 1, done: 1, updatedAt: n });

it('a batch of finished files trims the lists once, and the newest 2,500 stay', async () => {
  vi.useFakeTimers();
  const transfer = { list: async () => [], listCompleted: async () => Array.from({ length: 2500 }, (_, n) => done(n + 1)) };
  createAppClient.mockReturnValue({ settings: { get: async () => ({}) }, presets: { list: async () => [] }, transfer });
  await act(async () => { render(<App />); });
  await act(() => vi.advanceTimersByTimeAsync(500));
  expect(shown.completedTransfers).toHaveLength(2500);

  trimMapToMaxByUpdatedAt.mockClear();
  const handler = listen.mock.calls.filter(([name]) => name === 'desktop:transfer-progress-batch').at(-1)[1];
  await act(async () => { handler({ payload: Array.from({ length: 60 }, (_, n) => done(2501 + n)) }); });
  expect(trimMapToMaxByUpdatedAt).toHaveBeenCalledTimes(2);
  await act(() => vi.advanceTimersByTimeAsync(500));
  const kept = shown.completedTransfers.map((item) => item.updatedAt);
  expect([kept.length, Math.min(...kept), Math.max(...kept)]).toEqual([2500, 61, 2560]);
});
