import { useCallback, useEffect, useRef, useState } from 'react';

/**
 * The search of one file pane. Only the newest search may show results; a new `scope` (folder, connection), an empty
 * search box and unmounting end the running one, also in the backend.
 *
 * @param {(path: string, query: string) => Promise<{ list: Array, truncated: boolean }>} options.search
 */
export default function usePaneSearch({ search, pathRef, scope, query, label, onLog }) {
  const [searchResults, setSearchResults] = useState(null);
  const [truncated, setTruncated] = useState(false);
  const [isSearching, setIsSearching] = useState(false);
  const runRef = useRef(0);
  const runningRef = useRef(false);

  const stopSearch = useCallback(() => {
    if (!runningRef.current) return;
    runRef.current += 1;
    runningRef.current = false;
    setIsSearching(false);
    // An empty query only ends the running search.
    search(pathRef.current, '').catch(() => {});
  }, [pathRef, search]);

  useEffect(() => stopSearch, [scope, stopSearch]);
  useEffect(() => {
    if (!query.trim()) stopSearch();
  }, [query, stopSearch]);

  const runSearch = useCallback(async () => {
    const wanted = query.trim();
    if (!wanted) {
      setSearchResults(null);
      return;
    }
    const run = ++runRef.current;
    runningRef.current = true;
    setIsSearching(true);
    try {
      const { list, truncated: incomplete } = await search(pathRef.current, wanted);
      if (run !== runRef.current) return;
      setSearchResults(list);
      setTruncated(incomplete);
      onLog(`${label} for "${wanted}" returned ${list.length} result(s)${incomplete ? ', incomplete: some folders were not searched' : ''}.`, incomplete ? 'warn' : 'info');
    } catch (error) {
      if (run === runRef.current) onLog(`${label} failed: ${String(error?.message || error)}`, 'error');
    } finally {
      if (run === runRef.current) {
        runningRef.current = false;
        setIsSearching(false);
      }
    }
  }, [label, onLog, pathRef, query, search]);

  const searchSummary = searchResults
    ? `Showing ${searchResults.length} search result(s)${truncated ? ', incomplete: some folders were not searched' : ''}`
    : '';

  return { searchResults, setSearchResults, searchSummary, isSearching, runSearch, stopSearch };
}
