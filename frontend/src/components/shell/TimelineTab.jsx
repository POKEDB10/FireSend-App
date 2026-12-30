import React, { useState, useEffect, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { HistoryRow, LocalHistoryToolbar } from './ActivityTab.jsx';
import { Button } from '../ui/Button.jsx';
import { formatSize } from '../../utils/displayFormat.js';

const KINDS = { up: 'Upload', down: 'Download', remote_copy: 'Remote copy', remote_relay: 'Relay', remote_url: 'URL upload' };
const RESULTS = { transfer_completed: 'Completed', transfer_skipped: 'Skipped', transfer_failed: 'Failed' };

/** What one entry says. The app stores a transfer's details as JSON in `subject`; anything else is shown as it is. */
function describe({ action, subject }) {
  let transfer = null;
  try { transfer = JSON.parse(subject); } catch { /* plain text */ }
  if (!RESULTS[action] || !transfer || typeof transfer !== 'object') return { kind: action, text: subject };
  const { direction, local_path: local, remote_path: remote, remote_source_path: source, name, size, error } = transfer;
  const [from, to] = direction === 'up' ? [local, remote] : direction?.startsWith('down') ? [remote, local] : [source, remote];
  return {
    kind: KINDS[direction] || (direction?.startsWith('down') ? 'Download' : 'Transfer'),
    result: RESULTS[action],
    text: [from, to].filter(Boolean).join(' to ') || name,
    details: [size > 0 && formatSize(size), error].filter(Boolean).join('  '),
  };
}

export default function TimelineTab({ creds }) {
  const [history, setHistory] = useState([]);
  const [loading, setLoading] = useState(false);
  const [filter, setFilter] = useState('');
  const [search, setSearch] = useState('');
  const [kind, setKind] = useState('');
  const offset = useRef(0);
  const profileId = creds?.profileId;
  const [hasMore, setHasMore] = useState(true);
  const [error, setError] = useState('');
  const requestRef = useRef(0);
  const limit = 30;

  const loadHistory = useCallback(async (isLoadMore = false) => {
    if (!profileId) return;
    const currentOffset = isLoadMore ? offset.current : 0;
    const request = ++requestRef.current; // an answer for an earlier filter or connection is dropped
    setLoading(true);
    try {
      const resp = await invoke('history_list', {
        input: {
          profileId,
          limit,
          offset: currentOffset,
          eventTypeFilter: filter || null
        }
      });
      if (request !== requestRef.current) return;
      setError(resp.ok ? '' : resp.error || 'unknown error');
      if (resp.ok) {
        const items = resp.data || [];
        // Transfers that ended since the first page moved the rest down, so the next page starts with rows already shown.
        setHistory(prev => isLoadMore ? [...prev, ...items.filter(({ id }) => !prev.some((row) => row.id === id))] : items);
        setHasMore(items.length === limit);
        offset.current = currentOffset + items.length;
      }
    } catch (e) {
      console.error('Failed to load history:', e);
      if (request === requestRef.current) setError(e?.message || String(e));
    } finally {
      if (request === requestRef.current) setLoading(false);
    }
  }, [profileId, filter]);

  useEffect(() => {
    setLoading(false);
    setError('');
    offset.current = 0;
    setHasMore(true);
    setHistory([]);
    loadHistory(false);
    const latest = requestRef;
    return () => { latest.current++; };
  }, [loadHistory]);

  const needle = search.trim().toLowerCase();
  const entries = history.map((item) => ({ ...item, ...describe(item) }));
  const rows = entries.filter((row) =>
    (!kind || row.kind === kind) && [row.text, row.details, row.kind, row.action].some((s) => s?.toLowerCase().includes(needle)));
  const kinds = [...new Set([...Object.values(KINDS), ...entries.map((item) => item.kind)])];

  return (
    <div className="fs-activity-tab">
      <LocalHistoryToolbar name="timeline" rows={rows} total={history.length}
        search={search} setSearch={setSearch} kind={kind} setKind={setKind}
        kinds={[{ id: '', label: 'All kinds' }, ...kinds.map((id) => ({ id, label: id }))]}
        result={filter} setResult={setFilter} results={RESULTS}
        clearTitle="Clear this view only. Refresh to reload saved history."
        onClear={!loading && history.length ? () => setHistory([]) : undefined}>
        <Button onClick={() => loadHistory(false)} variant="chrome" disabled={loading || !profileId}>Refresh</Button>
      </LocalHistoryToolbar>
      <div className="fs-history-list">
        {error && <div role="alert" className="fs-danger">Could not load the timeline. Try Refresh. {error}</div>}
        {!rows.length && !loading && !error && <div className="fs-empty-state">No operations recorded.</div>}
        {rows.map((row) => (
          <HistoryRow key={row.id} time={row.createdAt} kind="Transfer" action={row.kind} path={row.text}
            details={row.details} result={row.result}
            status={row.result === 'Failed' ? 'error' : row.result === 'Skipped' ? 'warn' : row.result ? 'ok' : ''} />
        ))}
        {loading && <span className="fs-dim">Loading...</span>}
        {!loading && hasMore && history.length > 0 && (
          <Button onClick={() => loadHistory(true)} variant="chrome">Load more</Button>
        )}
      </div>
    </div>
  );
}
