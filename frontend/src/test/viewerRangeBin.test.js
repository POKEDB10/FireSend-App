// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { AppClientError, createDesktopClient } from '../client/desktopClient.js';
import { readBytes } from '../viewers/UniversalViewer.jsx';
import { mockInvoke } from './setup.js';

const MiB = 1024 * 1024;

it('decodes the little-endian file size and exposes the binary payload without copying', async () => {
  const buffer = new ArrayBuffer(18);
  new DataView(buffer).setBigUint64(0, 300000n, true);
  const body = new Uint8Array(buffer, 8).fill(42);
  mockInvoke.mockResolvedValueOnce(buffer);

  const range = await createDesktopClient().viewer.readRangeBin({ path: '/report.pdf', length: 10 });

  expect(mockInvoke).toHaveBeenCalledWith('viewer_read_range_bin', {
    input: { source: 'remote', path: '/report.pdf', offset: 0, length: 10 },
  });
  expect(range).toEqual({ totalSize: 300000, bytes: body });
  expect(range.bytes.buffer).toBe(buffer);
});

it('preserves the text of a rejected binary IPC call', async () => {
  mockInvoke.mockRejectedValueOnce('No active connection');
  const request = createDesktopClient().viewer.readRangeBin({ path: '/report.pdf', length: 10 });
  await expect(request).rejects.toBeInstanceOf(AppClientError);
  await expect(request).rejects.toThrow('No active connection');
});

it('fills a 40 MiB buffer in three binary reads', async () => {
  const size = 40 * MiB;
  const readRangeBin = vi.fn(async ({ offset, length }) => ({
    totalSize: size,
    bytes: new Uint8Array(length).fill(offset / MiB + 1),
  }));
  const bytes = await readBytes({ viewer: { readRangeBin } }, 'local', '/report.pdf', size);

  expect(readRangeBin.mock.calls.map(([{ offset, length }]) => [offset, length])).toEqual([
    [0, 16 * MiB], [16 * MiB, 16 * MiB], [32 * MiB, 8 * MiB],
  ]);
  expect(bytes.length).toBe(size);
  expect(bytes.every((value, index) => value === Math.floor(index / (16 * MiB)) * 16 + 1)).toBe(true);
});

it('honors the limit and stops at an empty binary chunk', async () => {
  const readRangeBin = vi.fn()
    .mockResolvedValueOnce({ totalSize: 20, bytes: Uint8Array.of(7, 8) })
    .mockResolvedValueOnce({ totalSize: 20, bytes: new Uint8Array() });
  const bytes = await readBytes({ viewer: { readRangeBin } }, 'local', '/notes.txt', 20, 4);

  expect(readRangeBin.mock.calls.map(([{ offset, length }]) => [offset, length])).toEqual([[0, 4], [2, 2]]);
  expect(bytes).toEqual(Uint8Array.of(7, 8));
});

it('uses the original range reader for older clients', async () => {
  const readRange = vi.fn(async () => ({ bytes: [7, 8], eof: true }));
  const bytes = await readBytes({ viewer: { readRange } }, 'remote', '/notes.txt', 5, 2);

  expect(readRange).toHaveBeenCalledExactlyOnceWith({ source: 'remote', path: '/notes.txt', offset: 0, length: 2, profileId: null });
  expect(bytes).toEqual(Uint8Array.of(7, 8));
});

it('stops reading as soon as the load is stale', async () => {
  const size = 40 * MiB;
  let stale = false;
  const readRangeBin = vi.fn(async ({ length }) => {
    stale = true;
    return { totalSize: size, bytes: new Uint8Array(length) };
  });
  const bytes = await readBytes({ viewer: { readRangeBin } }, 'local', '/big.bin', size, null, () => stale);

  expect(readRangeBin).toHaveBeenCalledTimes(1);
  expect(bytes.length).toBe(16 * MiB);
});
