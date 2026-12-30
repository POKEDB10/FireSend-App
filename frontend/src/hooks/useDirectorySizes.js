import { useCallback, useEffect, useRef, useState } from 'react';

// Each size is a walk or a `du` on the server: few at a time, and only for rows that stay on screen.
const DIR_SIZE_CONCURRENCY = 2;
const SCROLL_REST_MS = 150;
const DEFAULT_CACHE_TTL_MS = 60_000; // 60s cache TTL

/**
 * Custom hook for resilient, non-blocking, path-scoped directory size calculations.
 *
 * @param {Object} options
 * @param {Array} options.entries - The rows rendered now; only they are asked for (memoize it).
 * @param {string} options.currentDirectoryKey - Active folder path (scoping boundary for cancellation).
 * @param {Function} options.fetchDirSize - Async function returning { size: number, truncated?: boolean }.
 * @param {Function} options.getPath - Resolver for entry path.
 * @param {Function} options.isDir - Resolver to determine if entry is a directory.
 * @param {boolean} options.enabled - Whether calculation is active (e.g. isConnected).
 * @param {any} options.mutationKey - Invalidation token changed on mutating operations (delete/upload/etc).
 * @param {number} [options.cacheTtlMs] - Optional TTL for cached directory sizes.
 */
export function useDirectorySizes({
  entries = [],
  currentDirectoryKey = '/',
  fetchDirSize,
  getPath,
  isDir,
  enabled = true,
  mutationKey = null,
  cacheTtlMs = DEFAULT_CACHE_TTL_MS,
}) {
  const [directorySizes, setDirectorySizes] = useState({});
  const [directorySizesTruncated, setDirectorySizesTruncated] = useState(() => new Set());

  // Global cache across navigations: Map<path, { size: number, truncated: boolean, timestamp: number }>
  const cacheRef = useRef(new Map());
  // Requests under way (path -> epoch) survive scrolling; `wanted` is replaced by each new set of rows.
  const runningRef = useRef(new Map());
  const wantedRef = useRef([]);
  const askedFolderRef = useRef(null);
  // Raised by a wipe: an answer that was asked for before it is not kept.
  const epochRef = useRef(0);

  // Invalidation token tracking
  const prevMutationKeyRef = useRef(mutationKey);

  // Invalidate single path or all
  const invalidateDirSize = useCallback((targetPath) => {
    if (!targetPath) return;
    cacheRef.current.delete(targetPath);
    setDirectorySizes((current) => {
      if (!Object.prototype.hasOwnProperty.call(current, targetPath)) return current;
      const next = { ...current };
      delete next[targetPath];
      return next;
    });
    setDirectorySizesTruncated((current) => {
      if (!current.has(targetPath)) return current;
      const next = new Set(current);
      next.delete(targetPath);
      return next;
    });
  }, []);

  const invalidateAllDirSizes = useCallback(() => {
    epochRef.current += 1;
    cacheRef.current.clear();
    setDirectorySizes({});
    setDirectorySizesTruncated(new Set());
  }, []);

  // Handle external mutation key changes (e.g. file upload/delete/rename)
  useEffect(() => {
    if (prevMutationKeyRef.current !== mutationKey) {
      prevMutationKeyRef.current = mutationKey;
      epochRef.current += 1;
      cacheRef.current.clear();
      setDirectorySizes({});
      setDirectorySizesTruncated(new Set());
    }
  }, [mutationKey]);

  useEffect(() => {
    if (!enabled || !fetchDirSize) {
      return undefined;
    }

    const known = (path) => {
      const cached = cacheRef.current.get(path);
      return cached && Date.now() - cached.timestamp < cacheTtlMs ? cached : null;
    };
    const keep = (path, epoch, size, truncated) => {
      if (runningRef.current.get(path) === epoch) runningRef.current.delete(path);
      if (epoch === epochRef.current) {
        cacheRef.current.set(path, { size, truncated, timestamp: Date.now() });
        setDirectorySizes((current) => ({ ...current, [path]: size }));
        setDirectorySizesTruncated((current) => {
          if (current.has(path) === truncated) return current;
          const next = new Set(current);
          if (truncated) next.add(path); else next.delete(path);
          return next;
        });
      }
      runWaiting();
    };
    const runWaiting = () => {
      const running = runningRef.current;
      while (running.size < DIR_SIZE_CONCURRENCY) {
        const epoch = epochRef.current;
        const path = wantedRef.current.find((candidate) => !known(candidate) && running.get(candidate) !== epoch);
        if (!path) return;
        running.set(path, epoch);
        fetchDirSize(path).then(
          (payload) => keep(path, epoch, Number(payload?.size ?? 0), Boolean(payload?.truncated)),
          // A failed lookup (e.g. permission denied on a subfolder) leaves the size unknown (undefined), not 0.
          () => keep(path, epoch, undefined, false),
        );
      }
    };

    const dirPaths = entries
      .filter((entry) => (isDir ? isDir(entry) : entry.type === 'dir' || entry.entryType === 'dir'))
      .map((entry) => (getPath ? getPath(entry) : entry.path || entry.remotePath))
      .filter(Boolean);

    // Known sizes at once, null ("...") for the others.
    if (dirPaths.length) {
      setDirectorySizes((current) => {
        const next = { ...current };
        for (const path of dirPaths) next[path] = known(path) ? known(path).size : null;
        return next;
      });
    }

    const sameFolder = askedFolderRef.current === currentDirectoryKey;
    askedFolderRef.current = currentDirectoryKey;
    const timer = setTimeout(() => {
      wantedRef.current = dirPaths;
      runWaiting();
    }, sameFolder ? SCROLL_REST_MS : 0);

    return () => {
      clearTimeout(timer);
      wantedRef.current = [];
    };
  }, [cacheTtlMs, currentDirectoryKey, enabled, entries, fetchDirSize, getPath, isDir, mutationKey]);

  return {
    directorySizes,
    directorySizesTruncated,
    invalidateDirSize,
    invalidateAllDirSizes,
  };
}

export default useDirectorySizes;
