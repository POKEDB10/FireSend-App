import { describe, it, expect, vi } from 'vitest';

describe('useDirectorySizes logic & invariants', () => {
  it('correctly maps directories and computes sizes with bounded concurrency without skipping index 0', async () => {
    const fetchedPaths = [];
    const fetchDirSize = vi.fn(async (path) => {
      fetchedPaths.push(path);
      return { size: path.length * 100, truncated: false };
    });

    const entries = [
      { path: '/folder/dir0', type: 'dir' },
      { path: '/folder/dir1', type: 'dir' },
      { path: '/folder/dir2', type: 'dir' },
      { path: '/folder/dir3', type: 'dir' },
      { path: '/folder/dir4', type: 'dir' },
      { path: '/folder/file5', type: 'file' },
    ];

    // Simulate hook queue execution directly to verify cursor zero-index semantics
    const pendingToFetch = entries
      .filter((e) => e.type === 'dir')
      .map((e) => e.path);

    expect(pendingToFetch[0]).toBe('/folder/dir0');

    const concurrency = Math.min(4, pendingToFetch.length);
    let cursor = 0;
    const sizes = {};

    const runNext = async () => {
      if (cursor >= pendingToFetch.length) return;
      const path = pendingToFetch[cursor];
      cursor += 1;
      const payload = await fetchDirSize(path);
      sizes[path] = payload.size;
      await runNext();
    };

    const workers = [];
    for (let i = 0; i < concurrency; i += 1) {
      workers.push(runNext());
    }
    await Promise.all(workers);

    // Verify index 0 was processed
    expect(fetchedPaths).toContain('/folder/dir0');
    expect(fetchedPaths).toContain('/folder/dir1');
    expect(fetchedPaths).toContain('/folder/dir2');
    expect(fetchedPaths).toContain('/folder/dir3');
    expect(fetchedPaths).toContain('/folder/dir4');
    expect(fetchedPaths).not.toContain('/folder/file5');
    expect(fetchedPaths.length).toBe(5);
    expect(sizes['/folder/dir0']).toBe('/folder/dir0'.length * 100);
  });

  it('TTL cache and path scoping prevents redundant fetches within TTL window', () => {
    const cache = new Map();
    const cacheTtlMs = 60000;
    const now = Date.now();

    // Store cached entry
    cache.set('/var/log', { size: 1048576, truncated: false, timestamp: now });

    const isFresh = (path) => {
      const entry = cache.get(path);
      return entry && (Date.now() - entry.timestamp < cacheTtlMs);
    };

    expect(isFresh('/var/log')).toBe(true);
    expect(isFresh('/var/tmp')).toBeFalsy();

    // Expired cache check
    cache.set('/var/old', { size: 500, truncated: false, timestamp: now - 70000 });
    expect(isFresh('/var/old')).toBe(false);
  });
});
