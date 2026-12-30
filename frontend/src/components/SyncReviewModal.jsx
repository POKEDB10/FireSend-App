import React, { useState, useEffect, useMemo, useRef, useCallback } from 'react';
import { createPortal } from 'react-dom';
import { useVirtualizer } from '@tanstack/react-virtual';
import { listen } from '@tauri-apps/api/event';
import AppIcon from './AppIcon.jsx';
import { desktopClient } from '../client/desktopClient.ts';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Tab } from './ui/Tabs.jsx';
import { handleTabListKeyDown } from '../utils/tabKeys.js';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';
import { platformWords, usePlatform } from '../hooks/usePlatform.js';
import { formatDateTime, formatSize } from '../utils/displayFormat.js';

function formatFullTime(mtime) {
  if (!mtime) return '';
  return new Date(mtime * 1000).toLocaleString();
}

const ACTIONS = {
  UploadNew: { label: 'Upload', category: 'uploads', isActionable: true },
  UploadNewer: { label: 'Upload newer', category: 'uploads', isActionable: true },
  DownloadNew: { label: 'Download', category: 'downloads', isActionable: true },
  DownloadNewer: { label: 'Download newer', category: 'downloads', isActionable: true },
  DeleteExtraneous: { label: 'Delete', category: 'deletes', isActionable: true },
  Conflict: { label: 'Conflict', category: 'conflicts', isActionable: false },
  Identical: { label: 'Same', category: 'identical', isActionable: false },
  Skipped: { label: 'Skipped', category: 'skipped', isActionable: false },
};

function getActionInfo(entry) {
  const kind = entry.actionKind || (typeof entry.action === 'object' ? entry.action.kind : entry.action);
  return ACTIONS[kind] ?? ACTIONS.Skipped;
}

export function humanizeConflictReason(reason) {
  if (!reason) return '';
  switch (reason) {
    case 'remote_newer_in_push_mode':
      return "The server's file is newer and stays";
    case 'local_newer_in_pull_mode':
      return "The file on this PC is newer and stays";
    case 'both_modified_twoway':
      return 'Changed on both sides';
    case 'type_mismatch':
      return 'A file on one side, a folder on the other';
    case 'same_mtime_different_size':
      return 'Same time, different size';
    default:
      return reason
        .split('_')
        .map((w, idx) => (idx === 0 ? w.charAt(0).toUpperCase() + w.slice(1) : w))
        .join(' ');
  }
}

export function humanizeSkipReason(reason) {
  if (!reason) return '';
  switch (reason) {
    case 'symlink_skipped':
      return 'Link';
    case 'unreadable':
      return 'Unreadable';
    case 'permission_denied':
      return 'No permission';
    case 'case_collision':
      return 'Another name differs only in upper and lower case';
    default:
      return reason
        .split('_')
        .map((w, idx) => (idx === 0 ? w.charAt(0).toUpperCase() + w.slice(1) : w))
        .join(' ');
  }
}

const DIFF_SIGN = { insert: '+', delete: '-' };

/** Only the lines in sight are made: two long files have thousands. */
function DiffLines({ lines, scrollRef, className = '', numbers, sign, testId }) {
  const rows = useVirtualizer({ count: lines.length, getScrollElement: () => scrollRef.current, estimateSize: () => 18, overscan: 20, initialOffset: () => scrollRef.current?.scrollTop ?? 0 });
  const shown = rows.getVirtualItems();
  return (
    <div data-testid={testId} style={{ height: rows.getTotalSize(), paddingTop: shown[0]?.start ?? 0, boxSizing: 'border-box' }}>
      {shown.map(({ index }) => {
        const line = lines[index];
        return (
          <div key={index} className={`fs-diff__line ${className} fs-diff__line--${line.op}`}>
            {numbers(line).map((number, column) => <span key={column}>{number ?? ''}</span>)}
            <span>{sign(line.op) ?? ' '}</span>
            <span>{line.content}</span>
          </div>
        );
      })}
    </div>
  );
}

function SyncDiffViewerPanel({
  target,
  diffData,
  loading,
  error,
  viewMode,
  onViewModeChange,
  onClose,
}) {
  const scrollRef = useRef(null);
  const sides = useMemo(() => ({
    delete: diffData?.lines?.filter((line) => line.op !== 'insert') ?? [],
    insert: diffData?.lines?.filter((line) => line.op !== 'delete') ?? [],
  }), [diffData]);

  const side = (op) => (
    <div>
      <div className="fs-diff__side">{op === 'delete' ? 'This PC' : 'Server'}</div>
      <DiffLines lines={sides[op]} scrollRef={scrollRef} numbers={(line) => [op === 'delete' ? line.oldLineno : line.newLineno]} sign={(own) => (own === op ? DIFF_SIGN[op] : ' ')} />
    </div>
  );

  return (
    <div data-testid="sync-diff-viewer-panel" className="fs-diff">
      <div className="fs-diff__bar">
        <strong className="fs-path-truncate">{target.relativePath}</strong>
        {diffData && (
          <span className="fs-dim">
            +{diffData.totalInsertions} only on the server, -{diffData.totalDeletions} only on this PC{diffData.truncated && ', only the first part is shown'}
          </span>
        )}
        <span className="fs-spacer" />
        <Button data-testid="diff-mode-unified-btn" variant="chrome" active={viewMode === 'UNIFIED'} aria-pressed={viewMode === 'UNIFIED'} onClick={() => onViewModeChange('UNIFIED')}>
          One column
        </Button>
        <Button data-testid="diff-mode-side-by-side-btn" variant="chrome" active={viewMode === 'SIDE_BY_SIDE'} aria-pressed={viewMode === 'SIDE_BY_SIDE'} onClick={() => onViewModeChange('SIDE_BY_SIDE')}>
          Side by side
        </Button>
        <IconButton data-testid="diff-close-btn" variant="icon" onClick={onClose} aria-label="Close comparison" title="Close comparison">
          <AppIcon name="close" size={12} />
        </IconButton>
      </div>
      <div className="fs-diff__text" ref={scrollRef}>
        {loading && <p>Comparing the two files...</p>}
        {error && <p role="alert">{error}</p>}
        {!loading && !error && diffData && (diffData.isBinary ? (
          <p>This is not a text file, so its content cannot be compared here.</p>
        ) : viewMode === 'UNIFIED' ? (
          <DiffLines testId="unified-diff-view" lines={diffData.lines} scrollRef={scrollRef} className="fs-diff__line--both"
            numbers={(line) => [line.oldLineno, line.newLineno]} sign={(op) => DIFF_SIGN[op]} />
        ) : (
          <div data-testid="side-by-side-diff-view" className="fs-diff__sides">
            {side('delete')}
            {side('insert')}
          </div>
        ))}
      </div>
    </div>
  );
}

const MODES = [
  { id: 'localToRemote', label: 'Upload changes', word: 'to' },
  { id: 'remoteToLocal', label: 'Download changes', word: 'from' },
  { id: 'twoWay', label: 'Both ways', word: 'and' },
];
const plural = (count, word) => `${count} ${word}${count === 1 ? '' : 's'}`;

function FileCell({ size, mtime }) {
  if (size == null) return <div>-</div>;
  return (
    <div title={mtime ? `${formatSize(size)}, ${formatFullTime(mtime)}` : ''}>
      {formatSize(size)}<span className="fs-dim">{mtime ? formatDateTime(mtime) : ''}</span>
    </div>
  );
}

export default function SyncReviewModal({
  isOpen,
  onClose,
  profileId,
  server,
  localPath,
  remotePath,
  initialMode = 'localToRemote',
  onApplied,
}) {
  const { trash } = platformWords(usePlatform());
  const [mode, setMode] = useState(initialMode);
  const [phase, setPhase] = useState('idle'); // 'idle' | 'scanning' | 'ready' | 'applying' | 'applied' | 'error'
  const [progressMsg, setProgressMsg] = useState('');
  const [errorMsg, setErrorMsg] = useState(null);
  const [planId, setPlanId] = useState(null);
  const [entries, setEntries] = useState([]);
  const [totals, setTotals] = useState(null);
  const [activeFilter, setActiveFilter] = useState('all');
  const [search, setSearch] = useState('');
  const [selectedIds, setSelectedIds] = useState(new Set());
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
  const [applyResults, setApplyResults] = useState(null);

  // Diff preview state
  const [diffTarget, setDiffTarget] = useState(null);
  const [diffData, setDiffData] = useState(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffError, setDiffError] = useState(null);
  const [diffViewMode, setDiffViewMode] = useState('UNIFIED');

  const diffRequest = useRef(0);
  const tableContainerRef = useRef(null);

  const activeScan = useRef(null);
  const stopScan = useCallback(() => {
    const scan = activeScan.current;
    activeScan.current = null;
    scan?.unlisten?.();
    if (scan?.planId && !scan.done) {
      desktopClient.syncPlan.cancel(scan.planId).catch(e => console.error('Failed to cancel sync plan:', e));
    }
  }, []);

  const startScan = useCallback(async (selectedMode) => {
    stopScan();
    setPlanId(null);
    const effectiveProfileId = profileId || 'default';
    if (!localPath || !remotePath) {
      setPhase('error');
      setErrorMsg('Choose a local folder and a server folder first.');
      return;
    }

    setPhase('scanning');
    setProgressMsg('Starting...');
    setErrorMsg(null);
    setEntries([]);
    setSelectedIds(new Set());
    setDiffTarget(null);
    setDiffData(null);
    // Everything is chosen again: an old filter would hide files that are about to be sent.
    setSearch('');
    setActiveFilter('all');

    const scan = {};
    activeScan.current = scan;
    const early = new Map();
    let finish;
    const terminal = new Promise(resolve => { finish = resolve; });
    const onProgress = (payload) => {
      if (activeScan.current !== scan || !payload?.planId || scan.done) return;
      if (!scan.planId) {
        // A small folder can finish before start returns its ID.
        early.set(payload.planId, payload);
        return;
      }
      if (payload.planId !== scan.planId) return;
      if (payload.phase === 'local_scan') {
        setProgressMsg(`Reading this PC: ${payload.scannedLocal} files`);
      } else if (payload.phase === 'remote_scan') {
        setProgressMsg(`Reading the server: ${payload.scannedRemote} files`);
      } else if (payload.phase === 'planning') {
        setProgressMsg('Comparing...');
      } else if (['complete', 'cancelled', 'error'].includes(payload.phase)) {
        scan.done = true;
        finish(payload);
      }
    };

    try {
      scan.unlisten = await listen('sync:plan_progress', ({ payload }) => onProgress(payload));
      if (activeScan.current !== scan) {
        scan.unlisten();
        return;
      }
      const res = await desktopClient.syncPlan.start({
        profileId: effectiveProfileId,
        localPath,
        remotePath,
        mode: selectedMode,
        deleteExtraneous: true,
      });

      if (activeScan.current !== scan) {
        if (res?.planId) {
          desktopClient.syncPlan.cancel(res.planId).catch(e => console.error('Failed to cancel sync plan:', e));
        }
        return;
      }
      if (!res || !res.planId) {
        throw new Error('Failed to start sync scan.');
      }

      scan.planId = res.planId;
      setPlanId(res.planId);
      onProgress(early.get(res.planId));
      early.clear();
      const result = await terminal;
      if (activeScan.current !== scan) return;
      if (result.phase === 'error') throw new Error(result.message || 'Scan failed');
      if (result.phase === 'cancelled') {
        setPhase('idle');
        setProgressMsg('Scan cancelled');
        return;
      }

      const allEntries = [];
      let pageRes;
      do {
        pageRes = await desktopClient.syncPlan.page({
          planId: res.planId,
          offset: allEntries.length,
          limit: 50000,
        });
        if (activeScan.current !== scan) return;
        if (!pageRes.entries?.length) break;
        for (const entry of pageRes.entries) allEntries.push(entry);
      } while (allEntries.length < pageRes.totalFiltered);

      setEntries(allEntries);
      setTotals(pageRes.totals || null);

      // Initial selection: actionable items selected, but DeleteExtraneous and non-actionable UNCHECKED by default
      const defaultSelected = new Set();
      allEntries.forEach((e) => {
        const info = getActionInfo(e);
        if (info.isActionable && info.category !== 'deletes') {
          defaultSelected.add(e.id);
        }
      });
      setSelectedIds(defaultSelected);
      setPhase('ready');
    } catch (err) {
      if (activeScan.current !== scan) return;
      setPhase('error');
      setErrorMsg(err?.message || String(err));
    }
  }, [profileId, localPath, remotePath, stopScan]);

  // Reset when modal opens
  useEffect(() => {
    if (isOpen) {
      setMode(initialMode);
      setPhase('idle');
      setErrorMsg(null);
      setPlanId(null);
      setEntries([]);
      setTotals(null);
      setSelectedIds(new Set());
      setDeleteConfirmOpen(false);
      setApplyResults(null);
      startScan(initialMode);
    }
    return stopScan;
  }, [isOpen, initialMode, startScan, stopScan]);

  const handleModeChange = (newMode) => {
    if (phase === 'scanning' || phase === 'applying') return;
    setMode(newMode);
    startScan(newMode);
  };

  const handleCancelScan = () => {
    stopScan();
    setPhase('idle');
  };

  // Filter entries
  const filteredEntries = useMemo(() => {
    let list = entries;
    if (activeFilter !== 'all') {
      list = list.filter((e) => {
        const info = getActionInfo(e);
        return info.category === activeFilter;
      });
    }
    if (search.trim()) {
      const q = search.trim().toLowerCase();
      list = list.filter((e) => e.relativePath.toLowerCase().includes(q));
    }
    return list;
  }, [entries, activeFilter, search]);

  const rowVirtualizer = useVirtualizer({
    count: filteredEntries.length,
    getScrollElement: () => tableContainerRef.current,
    estimateSize: () => 28,
    overscan: 25,
  });

  // Selection helpers: Select All strictly excludes DeleteExtraneous, Conflict, Identical
  const handleToggleEntry = useCallback((id) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  }, []);

  const handleSelectAllVisible = useCallback(() => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      filteredEntries.forEach((e) => {
        const info = getActionInfo(e);
        // Exclude deletes, conflicts, identical from Select All
        if (info.isActionable && info.category !== 'deletes') {
          next.add(e.id);
        }
      });
      return next;
    });
  }, [filteredEntries]);

  const handleDeselectAllVisible = useCallback(() => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      filteredEntries.forEach((e) => {
        next.delete(e.id);
      });
      return next;
    });
  }, [filteredEntries]);

  const handleOpenDiff = useCallback(
    async (item) => {
      if (!item) return;
      const request = ++diffRequest.current; // a slow answer must not show under the next file's name
      if (diffTarget?.id === item.id) {
        setDiffTarget(null);
        setDiffData(null);
        return;
      }
      setDiffTarget(item);
      setDiffLoading(true);
      setDiffError(null);
      setDiffData(null);

      // The backend opens the two paths it gets as files: send the full file paths, and never one that leaves either folder.
      const rel = String(item.relativePath || '');
      if (!rel || /^[\\/]/.test(rel) || rel.includes(':') || rel.split(/[\\/]/).includes('..')) {
        setDiffError('This path cannot be previewed.');
        setDiffLoading(false);
        return;
      }

      try {
        const res = await desktopClient.syncPlan.previewDiff({
          profileId: profileId || 'default',
          localPath: `${String(localPath).replace(/[\\/]+$/, '')}/${rel}`,
          remotePath: `${String(remotePath).replace(/\/+$/, '')}/${rel}`,
          relativePath: rel,
        });
        if (request === diffRequest.current) setDiffData(res);
      } catch (err) {
        if (request === diffRequest.current) setDiffError(err?.message || String(err));
      } finally {
        if (request === diffRequest.current) setDiffLoading(false);
      }
    },
    [diffTarget, profileId, localPath, remotePath]
  );

  // Selected totals
  const selectedStats = useMemo(() => {
    let count = 0;
    let bytes = 0;
    let uploadCount = 0;
    let downloadCount = 0;
    let deleteCount = 0;
    const deletePaths = [];

    entries.forEach((e) => {
      if (selectedIds.has(e.id)) {
        count++;
        const info = getActionInfo(e);
        if (info.category === 'uploads') {
          uploadCount++;
          bytes += e.localSize || 0;
        } else if (info.category === 'downloads') {
          downloadCount++;
          bytes += e.remoteSize || 0;
        } else if (info.category === 'deletes') {
          deleteCount++;
          deletePaths.push(e.relativePath);
          bytes += e.remoteSize || e.localSize || 0;
        }
      }
    });

    return {
      count,
      bytes,
      uploadCount,
      downloadCount,
      deleteCount,
      deletePaths,
    };
  }, [entries, selectedIds]);

  const handleApplyClick = () => {
    if (selectedStats.count === 0) return;
    if (selectedStats.deleteCount > 0) {
      setDeleteConfirmOpen(true);
    } else {
      executeApply(false);
    }
  };

  const executeApply = async (confirmedDeletes = false) => {
    if (!planId) return;
    setDeleteConfirmOpen(false);
    setPhase('applying');
    setErrorMsg(null);

    try {
      const res = await desktopClient.syncPlan.apply({
        planId,
        selectedEntryIds: Array.from(selectedIds),
        options: {
          deleteExtraneous: true,
          confirmDeletes: confirmedDeletes,
        },
      });

      setApplyResults(res);
      setPhase('applied');
      if (typeof onApplied === 'function') {
        onApplied(res);
      }
    } catch (err) {
      setPhase('error');
      setErrorMsg(err?.message || String(err));
    }
  };

  const panelRef = useRef(null);
  const deleteConfirmRef = useRef(null);
  useModalFocus(panelRef, { open: isOpen, onEscape: () => { if (phase !== 'applying') onClose(); } });
  useModalFocus(deleteConfirmRef, { open: deleteConfirmOpen, onEscape: () => setDeleteConfirmOpen(false) });

  if (!isOpen) return null;

  const results = phase === 'applied' ? applyResults?.results ?? [] : [];
  const failures = results.filter((result) => result.status === 'error');
  const hasFailures = failures.length > 0;

  const moves = mode === 'remoteToLocal';
  const busy = phase === 'scanning' || phase === 'applying';

  return createPortal(
    <ModalOverlay
      variant="overlay"
      className="fs-sync-review-modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label="Review sync"
      data-testid="sync-review-modal"
      style={{ zIndex: 9999 }}
    >
      <ModalPanel variant="card" ref={panelRef} className="fs-sync-review">
        <div className="fs-modal-header">
          <h3>Review sync</h3>
          <IconButton data-testid="close-btn" variant="icon" onClick={onClose} disabled={phase === 'applying'} aria-label="Close" title="Close (Esc)">
            <AppIcon name="close" size={14} />
          </IconButton>
        </div>

        <div className="fs-sync-review__bar">
          <span data-testid="sync-review-paths" className="fs-path-truncate" title={`${localPath}\n${server ? `${server}: ` : ''}${remotePath}`}>
            <code>{localPath}</code> <span className="fs-dim">{MODES.find((m) => m.id === mode)?.word}</span> <code>{remotePath}</code>
            {server && <span className="fs-dim"> on {server}</span>}
          </span>
          <span className="fs-spacer" />
          {MODES.map((m) => (
            <Button key={m.id} data-testid={`mode-btn-${m.id}`} variant="chrome" active={mode === m.id} aria-pressed={mode === m.id} disabled={busy} onClick={() => handleModeChange(m.id)}>
              {m.label}
            </Button>
          ))}
        </div>

        {(phase === 'scanning' || phase === 'idle') && (
          <div data-testid={phase === 'scanning' ? 'sync-scanning-view' : 'sync-idle-view'} className="fs-sync-review__state" role="status">
            <div>{phase === 'scanning' ? progressMsg || 'Reading files...' : 'Nothing was compared yet.'}</div>
            {phase === 'scanning'
              ? <Button data-testid="cancel-scan-btn" variant="chrome" onClick={handleCancelScan}>Stop</Button>
              : <Button variant="chrome" active onClick={() => startScan(mode)}>Compare again</Button>}
          </div>
        )}

        {phase === 'error' && (
          <div data-testid="sync-error-view" className="fs-sync-review__state">
            <strong>The sync stopped</strong>
            <div role="alert">{errorMsg}</div>
            <Button data-testid="retry-scan-btn" variant="chrome" active onClick={() => startScan(mode)}>Compare again</Button>
          </div>
        )}

        {phase === 'applied' && applyResults && (
          <div data-testid="sync-applied-view" className="fs-sync-review__state">
            <strong className={hasFailures ? 'fs-result-warn' : undefined}>
              {applyResults.queuedTransfers > 0 ? 'Sync started' : 'Sync finished'}{hasFailures ? ' with errors' : applyResults.queuedTransfers > 0 ? '' : ', no errors'}
            </strong>
            <div>
              {plural(applyResults.queuedTransfers, 'transfer')} added to the queue, {plural(applyResults.deletedEntries, 'file')} deleted
              {applyResults.staleEntries > 0 && (
                <span data-testid="stale-warning-note">, {plural(applyResults.staleEntries, 'file')} left out because {applyResults.staleEntries === 1 ? 'it' : 'they'} changed in the meantime</span>
              )}
              {applyResults.skippedEntries > 0 && `, ${applyResults.skippedEntries} skipped`}
            </div>
            {hasFailures && (
              <>
                <strong>{failures.length} of {results.length} actions failed</strong>
                <ul>
                  {failures.slice(0, 200).map(({ entryId, relativePath, message }) => (
                    <li key={entryId}><strong>{relativePath}</strong> {message}</li>
                  ))}
                  {failures.length > 200 && <li>and {failures.length - 200} more</li>}
                </ul>
              </>
            )}
            <div className="fs-modal-line">
              <Button variant="chrome" onClick={() => startScan(mode)}>Compare again</Button>
              <Button variant="chrome" active onClick={onClose}>Done</Button>
            </div>
          </div>
        )}

        {(phase === 'ready' || phase === 'applying') && (
          <>
            <div className="fs-sync-review__bar">
              <div role="tablist" aria-label="Show" className="fs-modal-tabs" onKeyDown={handleTabListKeyDown}>
                {[
                  { id: 'all', label: 'All', count: totals?.totalFiles ?? entries.length, bytes: totals?.totalBytes ?? 0 },
                  { id: 'uploads', label: 'Uploads', count: (totals?.uploadNewCount ?? 0) + (totals?.uploadNewerCount ?? 0), bytes: (totals?.uploadNewBytes ?? 0) + (totals?.uploadNewerBytes ?? 0) },
                  { id: 'downloads', label: 'Downloads', count: (totals?.downloadNewCount ?? 0) + (totals?.downloadNewerCount ?? 0), bytes: (totals?.downloadNewBytes ?? 0) + (totals?.downloadNewerBytes ?? 0) },
                  { id: 'deletes', label: 'Deletes', count: totals?.deleteExtraneousCount ?? 0, bytes: totals?.deleteExtraneousBytes ?? 0 },
                  { id: 'conflicts', label: 'Conflicts', count: totals?.conflictCount ?? 0, bytes: totals?.conflictBytes ?? 0 },
                  { id: 'identical', label: 'Same', count: totals?.identicalCount ?? 0, bytes: totals?.identicalBytes ?? 0 },
                  { id: 'skipped', label: 'Skipped', count: totals?.skippedCount ?? 0, bytes: totals?.skippedBytes ?? 0 },
                ].map((tab) => (
                  <Tab
                    key={tab.id}
                    variant="dock"
                    role="tab" active={activeFilter === tab.id} aria-selected={activeFilter === tab.id} tabIndex={activeFilter === tab.id ? 0 : -1}
                    data-testid={`filter-tab-${tab.id}`}
                    title={formatSize(tab.bytes)}
                    onClick={() => setActiveFilter(tab.id)}
                  >
                    {tab.label} {tab.count}
                  </Tab>
                ))}
              </div>
              <span className="fs-spacer" />
              <Input type="text" variant="dock-search" data-testid="search-input" aria-label="Filter by path" placeholder="Filter by path" value={search} onChange={(e) => setSearch(e.target.value)} />
              <Button data-testid="select-all-btn" variant="chrome" onClick={handleSelectAllVisible} title="Select all uploads and downloads shown">Select all</Button>
              <Button data-testid="deselect-all-btn" variant="chrome" onClick={handleDeselectAllVisible} title="Clear the selection of the files shown">Select none</Button>
            </div>

            <div data-testid="sync-table-header" className="fs-sync-row fs-sync-row--head">
              <div />
              <div>Action</div>
              <div>Path</div>
              <div>This PC</div>
              <div>Server</div>
            </div>
            <div ref={tableContainerRef} data-testid="sync-table-body" className="fs-sync-review__list">
              {filteredEntries.length === 0 ? (
                <div data-testid="sync-empty-state" className="fs-sync-review__state">
                  {entries.length === 0 ? 'Both folders are the same.' : 'No file matches this filter.'}
                </div>
              ) : (
                <div style={{ height: rowVirtualizer.getTotalSize(), position: 'relative' }}>
                  {rowVirtualizer.getVirtualItems().map((virtualRow) => {
                    const item = filteredEntries[virtualRow.index];
                    const info = getActionInfo(item);
                    const isSelected = selectedIds.has(item.id);
                    const reason = item.conflictReason ? humanizeConflictReason(item.conflictReason) : humanizeSkipReason(item.skipReason);
                    return (
                      <div
                        key={item.id || virtualRow.key}
                        data-testid={`sync-row-${virtualRow.index}`}
                        className={`fs-sync-row${isSelected || diffTarget?.id === item.id ? ' is-selected' : ''}`}
                        onClick={() => handleOpenDiff(item)}
                        style={{ transform: `translateY(${virtualRow.start}px)` }}
                      >
                        <div onClick={(e) => e.stopPropagation()}>
                          {(info.category === 'identical' || info.category === 'skipped' || item.action === 'skip') ? (
                            <span data-testid="no-checkbox" />
                          ) : (
                            <input
                              type="checkbox"
                              aria-label={item.relativePath}
                              data-testid={`row-checkbox-${item.id}`}
                              checked={isSelected}
                              disabled={!info.isActionable}
                              onChange={() => handleToggleEntry(item.id)}
                              title={info.isActionable ? '' : 'Conflicts are left alone'}
                            />
                          )}
                        </div>
                        <div className={`fs-sync-action--${info.category}`}>{info.label}</div>
                        <div title={reason ? `${item.relativePath}\n${reason}` : item.relativePath}>
                          {item.relativePath}
                          {reason && <span data-testid={item.conflictReason ? 'conflict-reason' : 'skip-reason'} className="fs-dim">{reason}</span>}
                        </div>
                        <FileCell size={item.localSize} mtime={item.localMtime} />
                        <FileCell size={item.remoteSize} mtime={item.remoteMtime} />
                      </div>
                    );
                  })}
                </div>
              )}
            </div>

            {diffTarget && (
              <SyncDiffViewerPanel
                target={diffTarget}
                diffData={diffData}
                loading={diffLoading}
                error={diffError}
                viewMode={diffViewMode}
                onViewModeChange={setDiffViewMode}
                onClose={() => {
                  setDiffTarget(null);
                  setDiffData(null);
                }}
              />
            )}

            <div className="fs-modal-footer">
              <div data-testid="selected-stats-summary" className="fs-sync-review__sum">
                {plural(selectedStats.count, 'file')} selected, {formatSize(selectedStats.bytes)}
                {selectedStats.uploadCount > 0 && `, ${plural(selectedStats.uploadCount, 'upload')}`}
                {selectedStats.downloadCount > 0 && `, ${plural(selectedStats.downloadCount, 'download')}`}
                {selectedStats.deleteCount > 0 && <span className="fs-result-error">, {plural(selectedStats.deleteCount, 'deletion')}</span>}
              </div>
              <Button data-testid="cancel-btn" variant="chrome" onClick={onClose} disabled={phase === 'applying'}>Cancel</Button>
              <Button data-testid="apply-btn" variant="chrome" active onClick={handleApplyClick} disabled={selectedStats.count === 0 || phase === 'applying'}>
                {phase === 'applying' ? 'Starting...' : `Sync ${plural(selectedStats.count, 'file')}`}
              </Button>
            </div>
          </>
        )}
      </ModalPanel>

      {/* Deleting always asks once more. */}
      {deleteConfirmOpen && (
        <ModalOverlay
          variant="overlay"
          role="dialog"
          aria-modal="true"
          aria-labelledby="sync-delete-title"
          data-testid="delete-confirm-modal"
          style={{ zIndex: 10000 }}
        >
          <ModalPanel variant="card" ref={deleteConfirmRef} style={{ width: 480 }}>
            <div className="fs-modal-header">
              <h3 id="sync-delete-title">
                {moves ? `Move ${plural(selectedStats.deleteCount, 'file')} to the ${trash}?` : `Delete ${plural(selectedStats.deleteCount, 'file')} for good?`}
              </h3>
            </div>
            <div className="fs-modal-body">
              <div>
                {moves ? 'These files are on this PC but not on the server.' : 'These files are not on the other side. Deleting them cannot be undone.'}
              </div>
              <div data-testid="delete-confirm-path-list" className="fs-sync-review__paths">
                {selectedStats.deletePaths.slice(0, 10).map((path, idx) => (
                  <div key={idx} className="fs-path-truncate" title={path}>{path}</div>
                ))}
                {selectedStats.deletePaths.length > 10 && (
                  <div data-testid="delete-overflow-notice" className="fs-dim">and {selectedStats.deletePaths.length - 10} more</div>
                )}
              </div>
            </div>
            <div className="fs-modal-footer">
              <Button data-testid="delete-confirm-cancel-btn" variant="chrome" onClick={() => setDeleteConfirmOpen(false)}>Cancel</Button>
              <Button data-testid="delete-confirm-proceed-btn" variant="chrome" className="fs-chrome-btn--danger" onClick={() => executeApply(true)}>
                {moves ? 'Move and sync' : 'Delete and sync'}
              </Button>
            </div>
          </ModalPanel>
        </ModalOverlay>
      )}
    </ModalOverlay>,
    document.body
  );
}
