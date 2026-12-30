// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';

const key = 'firesend.speedPeaks.v1';

async function reload() {
  vi.resetModules();
  const { useStatsStore } = await import('../stores/statsStore.js');
  return useStatsStore.getState;
}

afterEach(() => {
  vi.restoreAllMocks();
  localStorage.clear();
});

it('keeps server records across reloads and overall peaks only for this run', async () => {
  const get = await reload();
  const { addSample } = get();
  const clock = vi.spyOn(Date, 'now').mockReturnValue(1000);
  const writes = vi.spyOn(Storage.prototype, 'setItem');
  addSample({ uploadSpeed: 50, downloadSpeed: 90, servers: { a: [50, 90] } });
  addSample({ uploadSpeed: 70, servers: { a: [70, 0] } });
  // Two servers at once: each has its own record, whichever is on screen.
  addSample({ uploadSpeed: 100, downloadSpeed: 20, servers: { a: [30, 0], b: [70, 20] } });
  expect(writes).toHaveBeenCalledTimes(1);
  clock.mockReturnValue(2000);
  addSample({ uploadSpeed: 100, servers: { b: [70, 0] } });
  expect(writes).toHaveBeenCalledTimes(2);
  addSample({ downloadSpeed: 30, servers: { b: [0, 30] } });
  addSample({});
  addSample({});
  expect(writes).toHaveBeenCalledTimes(3);
  const peaks = { a: { upload: 70, download: 90 }, b: { upload: 70, download: 30 } };
  expect(get()).toMatchObject({ peakUpload: 100, peakDownload: 90, peaks });
  expect(JSON.parse(localStorage.getItem(key))).toEqual(peaks);
  const next = await reload();
  expect(next()).toMatchObject({ peakUpload: 0, peakDownload: 0, peaks });
});

it('keeps working with corrupt data and unavailable writes', async () => {
  localStorage.setItem(key, '{');
  const get = await reload();
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('full'); });
  get().addSample({ downloadSpeed: 25, servers: { a: [0, 25] } });
  expect(get().peaks).toEqual({ a: { upload: 0, download: 25 } });
});

it('drops the oldest server when a new peak exceeds the 200-server limit', async () => {
  const get = await reload();
  for (let i = 0; i <= 200; i++) {
    get().addSample({ uploadSpeed: 1, servers: { ['server-' + i]: [1, 0] } });
  }
  get().addSample({});
  const saved = JSON.parse(localStorage.getItem(key));
  expect(Object.keys(saved)).toHaveLength(200);
  expect(saved['server-0']).toBeUndefined();
  expect(saved['server-200'].upload).toBe(1);
});
