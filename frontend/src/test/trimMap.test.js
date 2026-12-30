import { expect, it } from 'vitest';
import { trimMapToMaxByUpdatedAt } from '../utils/trimMap.js';

// The code before spec 216: right result, but it scans the whole map again for every row it removes.
function referenceTrim(map, maxSize) {
  while (map.size > maxSize) {
    let oldestKey = null;
    let oldestStamp = Number.POSITIVE_INFINITY;
    for (const [key, item] of map.entries()) {
      const stamp = Number(item?.updatedAt ?? item?.completedAt ?? item?.startedAt ?? 0);
      if (stamp < oldestStamp) {
        oldestStamp = stamp;
        oldestKey = key;
      }
    }
    if (!oldestKey) break;
    map.delete(oldestKey);
  }
}

const countingRows = (count) => {
  const reads = { count: 0 };
  const map = new Map(Array.from({ length: count }, (_, i) => [`t${i}`, { get updatedAt() { reads.count += 1; return i + 1; } }]));
  return { map, reads };
};

it('keeps the same rows in the same order as the old code', () => {
  let seed = 216;
  const next = (max) => { seed = (seed * 48271) % 2147483647; return seed % max; };
  for (let round = 0; round < 300; round += 1) {
    const rows = Array.from({ length: next(301) }, (_, i) => {
      const stamp = [next(20), next(1e6), -next(50), Number.NaN, Infinity, -Infinity][next(12)] ?? next(20);
      return [`t${i}`, [{ updatedAt: stamp }, { completedAt: stamp }, { startedAt: stamp }, {}, null][next(5)]];
    });
    const cap = [next(301), Math.max(0, rows.length - 1)][next(2)];
    const expected = new Map(rows);
    const actual = new Map(rows);
    referenceTrim(expected, cap);
    trimMapToMaxByUpdatedAt(actual, cap);
    expect([...actual.keys()]).toEqual([...expected.keys()]);
  }
});

it('reads each row once, however many rows go', () => {
  const { map, reads } = countingRows(4000);
  trimMapToMaxByUpdatedAt(map, 2000);
  expect(map.size).toBe(2000);
  expect(map.has('t1999')).toBe(false);
  expect(map.has('t2000')).toBe(true);
  expect(reads.count).toBeLessThanOrEqual(4000);
});

it('one row too many: one pass, the oldest row goes; at the cap nothing is read', () => {
  const { map, reads } = countingRows(2501);
  trimMapToMaxByUpdatedAt(map, 2500);
  expect(map.size).toBe(2500);
  expect(map.has('t0')).toBe(false);
  expect(reads.count).toBeLessThanOrEqual(2501);
  reads.count = 0;
  trimMapToMaxByUpdatedAt(map, 2500);
  expect(reads.count).toBe(0);
});
