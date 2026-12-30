import React, { useState, useEffect, useMemo, useRef, useDeferredValue } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import AppIcon from '../AppIcon.jsx';
import { activityLogger } from '../../services/activityLogger.js';
import { desktopClient } from '../../client/desktopClient.js';
import { Button, IconButton } from '../ui/Button.jsx';
import { Input, Select } from '../ui/Input.jsx';
import { useDialogs } from '../../dialogs/DialogProvider.jsx';

const CATEGORIES = [
  { id: '', label: 'All kinds' },
  { id: 'file_system', label: 'File actions' },
  { id: 'editor_viewer', label: 'Editor and viewers' },
  { id: 'transfer', label: 'Transfers' },
  { id: 'connection', label: 'Connections' },
  { id: 'settings_workspace', label: 'Settings and UI' },
  { id: 'terminal', label: 'Terminal' },
  { id: 'system', label: 'System' },
];

const STATUS = { ok: 'Success', error: 'Error', warn: 'Warning', info: 'Info' };

export function HistoryToolbar({
  search, setSearch, kind, setKind, kinds = CATEGORIES, result, setResult, results = STATUS,
  count, total, exportTitle, onExport, onClear, clearTitle, children,
}) {
  return (
    <div className="fs-activity-drawer__toolbar">
      <div className="fs-history-search">
        <Input variant="dock-search" aria-label="Search" placeholder="Search actions, paths, details..."
          value={search} onChange={(e) => setSearch(e.target.value)} />
        {search && (
          <IconButton variant="icon" aria-label="Clear search" title="Clear search" onClick={() => setSearch('')}>
            <AppIcon name="close" size={12} />
          </IconButton>
        )}
      </div>
      <Select variant="select" aria-label="Kind" value={kind} onChange={(e) => setKind(e.target.value)}>
        {kinds.map(({ id, label }) => <option key={id} value={id}>{label}</option>)}
      </Select>
      <Select variant="select" aria-label="Result" title="Filter by status" value={result} onChange={(e) => setResult(e.target.value)}>
        <option value="">All results</option>
        {Object.entries(results).map(([id, label]) => <option key={id} value={id}>{label}</option>)}
      </Select>
      {children}
      <span className="fs-history-count">({count} of {total})</span>
      <Button variant="chrome" title={exportTitle} disabled={!onExport} onClick={onExport}>Export</Button>
      <Button variant="chrome" title={clearTitle} disabled={!onClear} onClick={onClear}>Clear</Button>
    </div>
  );
}

export function HistoryRow({ time, kind, action, path, details, status, result = STATUS[status], style }) {
  const date = new Date(Number(time));
  return (
    <div className="fs-history-row" style={style}>
      <time title={date.toLocaleString()}>{date.toLocaleTimeString()}</time>
      <span>{kind}</span>
      <span title={action}>{action?.replaceAll('_', ' ')}</span>
      <span className="fs-history-description">
        {path && <code title={path}>{path}</code>}
        {details && <span title={details}>{details}</span>}
      </span>
      <span className={`fs-result-${status}`}>{result || status}</span>
    </div>
  );
}

export function LocalHistoryToolbar({ name, rows, ...props }) {
  const [error, setError] = useState('');
  const save = () => {
    setError('');
    try {
      const blob = new Blob([JSON.stringify(rows, null, 2)], { type: 'application/json' });
      const link = document.createElement('a');
      link.href = URL.createObjectURL(blob);
      link.download = `firesend-${name}.json`;
      try {
        link.click();
      } finally {
        setTimeout(() => URL.revokeObjectURL(link.href), 1000);
      }
    } catch (err) {
      setError(`Could not export the ${name}. Try again. ${err.message}`);
    }
  };
  return (
    <>
      <HistoryToolbar {...props} count={rows.length} exportTitle="Export visible results as JSON" onExport={rows.length ? save : undefined} />
      {error && <div role="alert" className="fs-danger">{error}</div>}
    </>
  );
}

export default function ActivityTab({ creds }) {
  const [logs, setLogs] = useState(() => activityLogger.getSnapshot());
  const [activeCategory, setActiveCategory] = useState('');
  const [search, setSearch] = useState('');
  const [statusFilter, setStatusFilter] = useState('');
  const [isExporting, setIsExporting] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [actionError, setActionError] = useState('');
  const deferredSearch = useDeferredValue(search);
  const dialogs = useDialogs();

  // Subscribe to live log stream
  useEffect(() => {
    const unsub = activityLogger.subscribe((updatedLogs) => {
      setLogs(updatedLogs);
    });
    // Hydrate from DB on mount if needed
    activityLogger.hydrateFromDatabase(creds?.profileId);
    return unsub;
  }, [creds]);

  const filteredLogs = useMemo(() => {
    const q = deferredSearch.trim().toLowerCase();
    return logs.filter((log) => {
      if (activeCategory && log.category !== activeCategory) return false;
      if (statusFilter && log.status !== statusFilter) return false;
      if (!q) return true;
      return (
        log.subject?.toLowerCase().includes(q) ||
        log.action?.toLowerCase().includes(q) ||
        log.details?.toLowerCase().includes(q) ||
        log.category?.toLowerCase().includes(q)
      );
    });
  }, [logs, activeCategory, statusFilter, deferredSearch]);

  const parentRef = useRef(null);
  const rowVirtualizer = useVirtualizer({
    count: filteredLogs.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => 24,
    overscan: 10,
  });

  // Same scope as activity_log_clear: this connection (every connection when none is open) and the chosen category.
  const profileId = creds?.profileId || null;
  const inClearScope = (log) => (!profileId || log.profileId === profileId) && (!activeCategory || log.category === activeCategory);
  // Search and status do not limit what is deleted, so Clear waits until they are cleared.
  const filtersOn = Boolean(search.trim() || statusFilter);
  const canClear = !clearing && !filtersOn && logs.some(inClearScope);

  const handleClear = async () => {
    const what = activeCategory ? `the saved ${CATEGORIES.find((cat) => cat.id === activeCategory).label} activity` : 'all saved activity';
    const confirmed = await dialogs.confirm({
      title: 'Clear activity log',
      message: `Deletes ${what} ${profileId ? 'for this connection' : 'for every connection'}. This cannot be undone.`,
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      tone: 'danger',
    });
    if (!confirmed) return;
    setClearing(true);
    setActionError('');
    // Drop from the view only what the backend deleted: entries logged while the delete is in flight stay.
    const cleared = new Set(activityLogger.getSnapshot().filter(inClearScope).map((log) => log.id));
    try {
      await desktopClient.activityLog.clear({ profileId, category: activeCategory || null });
      activityLogger.remove((log) => cleared.has(log.id));
    } catch (err) {
      setActionError(`Could not clear the activity log: ${err?.message || err}`);
    } finally {
      setClearing(false);
    }
  };

  const handleExport = async () => {
    setIsExporting(true);
    setActionError('');
    try {
      await desktopClient.activityLog.export(creds?.profileId);
    } catch (e) {
      setActionError(`Could not export the activity log: ${e?.message || e}`);
    } finally {
      setIsExporting(false);
    }
  };

  return (
    <div className="fs-activity-tab">
      <HistoryToolbar search={search} setSearch={setSearch} kind={activeCategory} setKind={setActiveCategory}
        result={statusFilter} setResult={setStatusFilter} count={filteredLogs.length} total={logs.length}
        onExport={!isExporting && logs.length ? handleExport : undefined} exportTitle="Export all activity logs as JSON"
        onClear={canClear ? handleClear : undefined}
        clearTitle={filtersOn ? 'Clear the search and status filter first: Clear deletes by category' : 'Delete the saved activity in this category'} />
      {actionError && <div role="alert" className="fs-danger">{actionError}</div>}
      <div ref={parentRef} className="fs-virtual-list">
        {!filteredLogs.length && <div className="fs-empty-state">No activity logs match the selected filter.</div>}
        <div className="fs-virtual-list__spacer" style={{ height: rowVirtualizer.getTotalSize() }}>
          {rowVirtualizer.getVirtualItems().map(({ index, key, start }) => {
            const item = filteredLogs[index];
            return (
              <HistoryRow key={item.id || key} time={item.createdAt} action={item.action}
                kind={CATEGORIES.find((cat) => cat.id === item.category)?.label || 'System'}
                path={item.subject} details={item.details} status={item.status}
                style={{ transform: `translateY(${start}px)` }} />
            );
          })}
        </div>
      </div>
    </div>
  );
}
