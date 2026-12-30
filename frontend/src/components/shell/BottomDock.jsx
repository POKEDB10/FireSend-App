import { isSftp } from '../../utils/serverType.js';
import { createPortal } from 'react-dom';
import { lazy, memo, Suspense, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { desktopClient } from '../../client/desktopClient.js';
import SpeedStatusBar from '../QuickHUDOverlay.jsx';
import ActivityTab, { HistoryRow, LocalHistoryToolbar } from './ActivityTab.jsx';
import AppIcon from '../AppIcon.jsx';
import { Button, IconButton } from '../ui/Button.jsx';
import { ModalOverlay, ModalPanel } from '../ui/Modal.jsx';
import { useModalFocus } from '../../hooks/useModalFocus.js';
import { useQuietTransfers } from '../../hooks/useQuietTransfers.js';
import { Input } from '../ui/Input.jsx';
import { Tab } from '../ui/Tabs.jsx';
import { handleTabListKeyDown } from '../../utils/tabKeys.js';
import { formatDateTime, formatRate, formatSize, timeLeft } from '../../utils/displayFormat.js';
import { getPref, setPrefs, usePrefs } from '../../services/prefs.js';
import { playDone } from '../../utils/doneSound.js';

const TerminalDrawer = lazy(() => import('./TerminalDrawer.jsx'));
const TimelineTab = lazy(() => import('./TimelineTab.jsx'));
const SyncingTab = lazy(() => import('./SyncingTab.jsx'));

const ACTIVITY_TABS = ['queue', 'failed', 'completed', 'activity', 'log', 'timeline', 'sync', 'terminal'];
// The preference that switches a tab off.
const TAB_PREFS = { activity: 'tabActivity', log: 'tabLog', timeline: 'tabTimeline', sync: 'tabSync', terminal: 'tabTerminal' };

function transferAmount(done, size) {
  const amount = formatSize(done ?? 0).replace(/\.0+ /, ' ');
  const total = formatSize(size).replace(/\.0+ /, ' ');
  const unit = total.slice(total.lastIndexOf(' '));
  return `${amount.endsWith(unit) ? amount.slice(0, -unit.length) : amount} of ${total}`;
}

function formatDuration(value) {
  const totalMs = Number(value ?? 0);
  if (!Number.isFinite(totalMs) || totalMs <= 0) return '-';
  if (totalMs < 9_950) return `${Math.max(0.1, totalMs / 1000).toFixed(1)}s`;
  const totalSeconds = Math.round(totalMs / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  if (minutes >= 60) return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
  return minutes > 0 ? `${minutes}m ${seconds}s` : `${seconds}s`;
}

function progressPercent(item) {
  const total = Number(item?.size ?? 0);
  if (!Number.isFinite(total) || total <= 0) return 0;
  return Math.max(0, Math.min(100, (Number(item?.done ?? 0) / total) * 100));
}

/** The row that stands for a whole folder; its files have rows of their own. */
function isFolderRow(item) {
  return String(item.batchKind || '').endsWith('_lazy');
}

function isLiveTransfer(item) {
  return item && ['queued', 'connecting', 'running', 'paused', 'retry_wait', 'finalizing'].includes(String(item.status || ''));
}

function isActiveDeleteJob(job) {
  return job && !['completed', 'completed_with_errors', 'failed', 'cancelled'].includes(String(job.status || ''));
}

function isFailedDeleteJob(job) {
  return job && ['completed_with_errors', 'failed'].includes(String(job.status || ''));
}

function transferStatusLabel(status) {
  switch (status) {
    case 'connecting': return 'Connecting';
    case 'running': return 'Running';
    case 'retry_wait': return 'Retrying';
    case 'finalizing': return 'Finalizing';
    case 'queued': return 'Waiting';
    case 'paused': return 'Paused';
    case 'permanently_failed': return 'Failed';
    case 'completed': return 'Completed';
    case 'skipped': return 'Skipped';
    case 'cancelled': return 'Cancelled';
    default: return status || 'Unknown';
  }
}

function deleteJobStatusLabel(status) {
  switch (status) {
    case 'queued': return 'Queued';
    case 'scanning': return 'Scanning';
    case 'discovering': return 'Discovering';
    case 'running': return 'Deleting';
    case 'deleting_files': return 'Deleting files';
    case 'deleting_dirs': return 'Deleting folders';
    case 'completed': return 'Completed';
    case 'completed_with_errors': return 'Completed with errors';
    case 'failed': return 'Failed';
    case 'cancelled': return 'Cancelled';
    default: return status || 'Unknown';
  }
}

function transferDirectionLabel(direction) {
  const value = String(direction || '');
  if (value === 'up') return 'Upload';
  if (value === 'remote_url') return 'URL Upload';
  if (value === 'remote_copy') return 'Remote copy';
  if (value === 'remote_relay') return 'Relay';
  return 'Download';
}

function deleteJobProgressPercent(job) {
  const total = Number(job?.totalItems ?? 0);
  if (!Number.isFinite(total) || total <= 0) return 0;
  const done = Number(job?.deletedFiles ?? 0) + Number(job?.deletedDirs ?? 0) + Number(job?.failedItems ?? 0);
  return Math.max(0, Math.min(100, (done / total) * 100));
}

function transferMatchesQuery(item, query) {
  const needle = String(query || '').trim().toLowerCase();
  if (!needle) return true;
  return [
    item.name,
    item.batchName,
    item.relativePath,
    item.remotePath,
    item.remoteSourcePath,
    item.localPath,
    item.error,
    item.transportMode,
    item.schedulerLane,
  ].filter(Boolean).join(' ').toLowerCase().includes(needle);
}

function deleteJobMatchesQuery(job, query) {
  const needle = String(query || '').trim().toLowerCase();
  if (!needle) return true;
  return [
    job.id,
    job.status,
    ...(Array.isArray(job.rootPaths) ? job.rootPaths : []),
    job.error,
    ...(Array.isArray(job.errors) ? job.errors.flatMap((item) => [item.path, item.error]) : []),
  ].filter(Boolean).join(' ').toLowerCase().includes(needle);
}

function sortByActivity(left, right) {
  return Number(right.updatedAt ?? right.completedAt ?? 0) - Number(left.updatedAt ?? left.completedAt ?? 0);
}

function resolveTransferPathParts(item) {
  const rel = item.relativePath ? String(item.relativePath).replace(/\\/g, '/').replace(/^\/+|\/+$/g, '') : '';
  const batch = item.batchName ? String(item.batchName).replace(/\\/g, '/').replace(/^\/+|\/+$/g, '') : '';
  let full = '';
  if (batch && rel) {
    full = rel.startsWith(`${batch}/`) ? rel : `${batch}/${rel}`;
  } else if (rel) {
    full = rel;
  } else if (batch) {
    full = `${batch}/${item.name || ''}`;
  } else {
    full = item.name || '';
  }
  return full.split('/').filter(Boolean);
}

/** Where a folder goes: the target of a file in it, `up` levels higher. A folder that is not read yet names itself. */
function folderTarget(item, up) {
  const target = String((item.direction === 'down' ? item.localPath : item.remotePath) || '');
  const parts = target.split(/(?=[\\/])/);
  return parts.slice(0, parts.length - up + (item.batchKind?.endsWith('_lazy') ? 1 : 0)).join('');
}

function buildTreeFromTransfers(transfers) {
  const root = {
    folders: new Map(),
    files: [],
  };

  for (const item of transfers) {
    const parts = resolveTransferPathParts(item);

    if (parts.length <= 1) {
      root.files.push(item);
    } else {
      let currentFolder = root;
      let currentPath = '';
      for (let i = 0; i < parts.length - 1; i++) {
        const seg = parts[i];
        currentPath = currentPath ? `${currentPath}/${seg}` : seg;
        // Two folders of the same name that were sent one by one are two rows: "Cancel" is for one of them.
        const key = `folder:${item.batchId || ''}:${currentPath}`;
        if (!currentFolder.folders.has(key)) {
          currentFolder.folders.set(key, {
            key,
            name: seg,
            path: currentPath,
            target: folderTarget(item, parts.length - i - 1),
            folders: new Map(),
            files: [],
          });
        }
        currentFolder = currentFolder.folders.get(key);
      }
      currentFolder.files.push(item);
    }
  }

  return root;
}

const NO_ROWS = [];
const NO_REST = { count: 0, bytes: 0, folders: new Map() };

function aggregateFolderStats(folderNode) {
  let totalFiles = folderNode.files.length;
  let doneFiles = 0;
  let totalSize = 0;
  let doneBytes = 0;
  let speed = 0;
  let direction = 'up';
  let hasRunning = false;
  let hasPaused = false;
  let hasFailed = false;
  const itemIds = [];
  const batches = new Map();

  for (const item of folderNode.files) {
    if (item.batchId) batches.set(item.batchId, item);
    totalSize += Number(item.size ?? 0);
    doneBytes += Number(item.done ?? 0);
    speed += Number(item.speed ?? 0);
    itemIds.push(item.id);
    if (item.direction) direction = item.direction;
    if (item.status === 'completed' || item.status === 'skipped') doneFiles += 1;
    if (['running', 'connecting', 'finalizing'].includes(item.status)) hasRunning = true;
    if (item.status === 'paused') hasPaused = true;
    if (item.status === 'permanently_failed') hasFailed = true;
  }

  for (const subFolder of folderNode.folders.values()) {
    const subStats = aggregateFolderStats(subFolder);
    totalFiles += subStats.totalFiles;
    doneFiles += subStats.doneFiles;
    totalSize += subStats.totalSize;
    doneBytes += subStats.doneBytes;
    speed += subStats.speed;
    itemIds.push(...subStats.itemIds);
    subStats.batches.forEach((item, id) => batches.set(id, item));
    if (subStats.hasRunning) hasRunning = true;
    if (subStats.hasPaused) hasPaused = true;
    if (subStats.hasFailed) hasFailed = true;
  }

  const status = hasRunning ? 'running' : hasPaused ? 'paused' : hasFailed ? 'failed' : doneFiles === totalFiles && totalFiles > 0 ? 'completed' : 'queued';
  return {
    totalFiles,
    doneFiles,
    totalSize,
    doneBytes,
    speed,
    direction,
    status,
    hasRunning,
    hasPaused,
    hasFailed,
    itemIds,
    batches,
  };
}

/** The row of a whole uploaded or downloaded folder counts all its files, also the finished ones and those not listed. */
function withBatchTotals(stats, batchTotals) {
  const totals = [...stats.batches.keys()].map((id) => batchTotals.get(id));
  if (!totals.length || totals.includes(undefined)) return stats;
  const sum = (key) => totals.reduce((value, batch) => value + Number(batch[key] ?? 0), 0);
  return {
    ...stats,
    allFiles: sum('files'),
    doneFiles: sum('doneFiles'),
    failedFiles: sum('failedFiles'),
    totalSize: sum('size'),
    doneBytes: Math.max(sum('doneBytes'), stats.doneBytes),
  };
}

/** The folder of this row in each of its batches: an action on it also reaches the files that are not listed. */
function folderRefs(folder) {
  return [...folder.batches].map(([batchId, item]) => {
    const root = String(item.batchName || '').replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
    if (folder.path === root || root.startsWith(`${folder.path}/`)) return { batchId, path: '' };
    return { batchId, path: folder.path.startsWith(`${root}/`) ? folder.path.slice(root.length + 1) : folder.path };
  });
}

function flattenVisibleQueueTree(root, expandedFolderKeys, batchTotals, depth = 0) {
  const rows = [];
  const named = new Map();
  for (const { name } of root.folders.values()) named.set(name, (named.get(name) ?? 0) + 1);

  for (const subFolder of root.folders.values()) {
    const listed = aggregateFolderStats(subFolder);
    const stats = depth === 0 ? withBatchTotals(listed, batchTotals) : listed;
    const isExpanded = expandedFolderKeys.has(subFolder.key);
    rows.push({
      key: subFolder.key,
      kind: 'folder',
      depth,
      isExpanded,
      folder: {
        ...subFolder,
        ...stats,
        hasTwin: named.get(subFolder.name) > 1,
      },
    });

    if (isExpanded) {
      const children = flattenVisibleQueueTree(subFolder, expandedFolderKeys, batchTotals, depth + 1);
      rows.push(...children);
    }
  }

  for (const file of root.files) {
    rows.push({
      key: `transfer:${file.id}`,
      kind: 'transfer',
      depth,
      item: file,
    });
  }

  return rows;
}

function buildQueueRows(transfers, deleteJobs, query, expandedFolderKeys, queueRest) {
  const deleteRows = deleteJobs
    .filter(isActiveDeleteJob)
    .filter((job) => deleteJobMatchesQuery(job, query))
    .map((job) => ({
      key: `delete:${job.id}`,
      kind: 'delete',
      depth: 0,
      updatedAt: Number(job.updatedAt ?? job.createdAt ?? 0),
      job,
    }));

  const liveTransfers = transfers
    .filter(isLiveTransfer)
    .filter((item) => transferMatchesQuery(item, query));

  const treeRoot = buildTreeFromTransfers(liveTransfers);
  // While filtering, a folder's row stands for the files that match.
  const treeRows = flattenVisibleQueueTree(treeRoot, expandedFolderKeys, query.trim() ? new Map() : queueRest.folders);
  const restRow = queueRest.count > 0 ? [{ key: 'rest', kind: 'rest', depth: 0, count: queueRest.count }] : [];

  return [...deleteRows, ...treeRows, ...restRow];
}

/** What a loaded snapshot left out, or '' when everything is back in the queue. */
function leftOutOfSnapshot(result) {
  const missing = Array.isArray(result?.missingSources) ? result.missingSources : [];
  const already = result?.alreadyQueued || 0;
  if (!missing.length && !already) return '';
  const parts = [`${result.restored || 0} restored.`];
  if (already) parts.push(`${already} already in the queue.`);
  if (missing.length) {
    const more = missing.length > 3 ? ` and ${missing.length - 3} more` : '';
    parts.push(`Not restored, the local file is gone: ${missing.slice(0, 3).join(', ')}${more}.`);
  }
  return parts.join(' ');
}

function SnapshotDialog({ creds, activeCount, onClose }) {
  const panelRef = useRef(null);
  useModalFocus(panelRef, { onEscape: onClose });
  const [snapshots, setSnapshots] = useState([]);
  const [snapshotName, setSnapshotName] = useState('');
  const [error, setError] = useState('');
  const [leftOut, setLeftOut] = useState('');

  const reload = useCallback(async () => {
    if (!creds?.profileId) return;
    setSnapshots(await desktopClient.snapshots.list(creds?.profileId));
  }, [creds?.profileId]);

  useEffect(() => {
    reload().catch((err) => setError(String(err?.message || err)));
  }, [reload]);

  const saveSnapshot = useCallback(async () => {
    if (!snapshotName.trim() || !creds?.profileId) return;
    await desktopClient.snapshots.save(creds?.profileId, snapshotName.trim());
    setSnapshotName('');
    await reload();
  }, [creds?.profileId, reload, snapshotName]);

  const restoreSnapshot = useCallback(async (id) => {
    const text = leftOutOfSnapshot(await desktopClient.snapshots.restore(id));
    setLeftOut(text);
    if (!text) onClose();
  }, [onClose]);

  const deleteSnapshot = useCallback(async (id) => {
    await desktopClient.snapshots.remove(id);
    setSnapshots((items) => items.filter((item) => item.id !== id));
  }, []);

  return createPortal(
    <ModalOverlay variant="overlay" onClick={onClose}>
    <ModalPanel variant="card" ref={panelRef} role="dialog" aria-modal="true" aria-label="Queue snapshots" onClick={(event) => event.stopPropagation()}>
      <div className="fs-modal-header">
        <h3 className="fs-modal-title">Queue snapshots</h3>
        <IconButton variant="icon" onClick={onClose} aria-label="Close snapshots" title="Close snapshots"><AppIcon name="close" size={14} /></IconButton>
      </div>
      <div className="fs-modal-body fs-dock-popover">
      <p className="fs-dim">Keeps the transfers that are waiting now, to load them again later.</p>
      <div className="fs-dock-popover__row">
        <Input
          type="text"
          value={snapshotName}
          onChange={(event) => setSnapshotName(event.target.value)}
          placeholder="Snapshot name"
          variant="dock-search"
        />
        <Button onClick={() => saveSnapshot().catch((err) => setError(String(err?.message || err)))} disabled={!activeCount || !snapshotName.trim()} variant="chrome" active>
          Save
        </Button>
      </div>
      {error && <div className="fs-dock-popover__error">{error}</div>}
      {leftOut && <div role="status">{leftOut}</div>}
      <div className="fs-dock-popover__list">
        {snapshots.length === 0 ? (
          <span className="fs-dim">No snapshots.</span>
        ) : snapshots.map((snapshot) => (
          <div key={snapshot.id} className="fs-dock-popover__item">
            <span title={snapshot.name}>{snapshot.name}</span>
            <button type="button" className="fs-chrome-btn" onClick={() => restoreSnapshot(snapshot.id).catch((err) => setError(String(err?.message || err)))}>
              Load
            </button>
            <button type="button" className="fs-chrome-btn" onClick={() => deleteSnapshot(snapshot.id).catch((err) => setError(String(err?.message || err)))}>
              Delete
            </button>
          </div>
        ))}
      </div>
      </div>
    </ModalPanel>
    </ModalOverlay>,
    document.body,
  );
}

function TransferActivityRow({ item, folder, depth = 0, isExpanded, onToggle, onAction, failed }) {
  const { status, direction, speed, name } = item;
  const percent = folder ? progressPercent({ done: item.doneBytes, size: item.totalSize }) : progressPercent(item);
  const running = status === 'running';
  const eta = folder && speed > 0 ? (item.totalSize - item.doneBytes) / speed : item.etaSecs;
  const title = folder ? `${item.path}${item.target ? `\nTo: ${item.target}` : ''}` : [
    item.localPath, item.remoteSourcePath, item.remotePath, item.relativePath,
    item.batchName && `Batch: ${item.batchName}`,
    item.streamCount > 1 && `Streams: ${item.streamCount}`,
    item.schedulerLane && `Lane: ${item.schedulerLane.replaceAll('_', ' ')}`,
    item.error,
  ].filter(Boolean).join('\n');
  const act = (action) => onAction?.(action, folder ? item : item.id);
  const expand = isExpanded ? 'Collapse folder' : 'Expand folder';
  return (
    <div className="fs-activity-card">
      <div className="fs-transfer-name" style={{ '--depth': depth }}>
        {folder && (
          <IconButton onClick={() => onToggle(item.key)} title={expand} aria-label={expand} aria-expanded={isExpanded}>
            <AppIcon name={isExpanded ? 'chevron-down' : 'chevron-right'} size={12} />
          </IconButton>
        )}
        <span title={title || name}>{name || item.relativePath || item.remotePath || item.localPath || `Transfer ${item.id}`}{item.hasTwin && ` to ${item.target}`}</span>
      </div>
      <span className="fs-transfer-direction">{transferDirectionLabel(direction)}</span>
      <progress aria-label="Progress" max="100" value={percent} />
      <span>{Math.round(percent)}%</span>
      <span title={folder ? transferAmount(item.doneBytes, item.totalSize) : undefined}>
        {folder ? (item.allFiles === undefined ? `${item.totalFiles.toLocaleString()} left`
          : `${item.doneFiles.toLocaleString()} of ${item.allFiles.toLocaleString()} files`)
          : transferAmount(item.done, item.size)}
      </span>
      <span className="fs-meta-status" title={item.quiet ? 'The server has not answered for a while. FireSend goes on by itself when it does, and tries again when it does not.' : item.error}>
        {item.quiet ? 'No answer' : item.failedFiles ? `${item.failedFiles.toLocaleString()} failed` : (running && speed > 0 && formatRate(speed)) || transferStatusLabel(status)}
      </span>
      <span className="fs-transfer-eta">{running && timeLeft(eta)}</span>
      <div className="fs-transfer-actions">
        {!failed && (
          <Button onClick={() => act(status === 'paused' ? 'resume' : 'pause')}
            title={status === 'paused' ? 'Resume transfer' : 'Pause transfer'}>
            {status === 'paused' ? 'Resume' : 'Pause'}
          </Button>
        )}
        {(failed || item.hasFailed) && <Button onClick={() => act('retry')} title="Retry transfer">Retry</Button>}
        {failed ? <Button onClick={() => act('remove')} title="Remove from list">Remove</Button>
          : <Button onClick={() => act('cancel')} title="Cancel transfer">Cancel</Button>}
      </div>
      {failed && <span className="fs-danger fs-meta-error" title={item.error}>{item.error || 'Transfer failed. Check the connection and retry.'}</span>}
    </div>
  );
}

function DeleteActivityRow({ job }) {
  const deleted = Number(job.deletedFiles ?? 0) + Number(job.deletedDirs ?? 0);
  const discovered = Number(job.discoveredFiles ?? 0) + Number(job.discoveredDirs ?? 0);
  const total = Number(job.totalItems ?? 0);
  const failed = Number(job.failedItems ?? 0);
  const percent = deleteJobProgressPercent(job);
  const roots = Array.isArray(job.rootPaths) ? job.rootPaths : [];
  const errors = Array.isArray(job.errors) ? job.errors : [];
  const primary = roots.length === 1 ? roots[0] : `${job.rootCount ?? roots.length} root item(s)`;
  const errorTitle = errors.map((item) => `${item.path}: ${item.error}`).join('\n');

  return (
    <div className="fs-activity-card">
      <div className="fs-transfer-name"><span title={roots.join('\n')}>{primary}</span></div>
      <span className="fs-transfer-direction">Delete</span>
      <progress aria-label="Delete progress" max="100" value={percent} />
      <span>{Math.round(percent)}%</span>
      <span title={`${discovered} discovered, ${deleted} deleted, ${failed} failed`}>
        {total > 0 ? `${deleted + failed} of ${total} items` : `${discovered} discovered`}
      </span>
      <span className="fs-delete-state" title={errorTitle}>{deleteJobStatusLabel(job.status)}</span>
      {isFailedDeleteJob(job) && (
        <span className="fs-danger fs-meta-error" title={errorTitle || job.error}>
          {job.error || (errors.length ? `${errors[0].path}: ${errors[0].error}` : 'Delete failed. Check permissions and try again.')}
          {failed > 1 && ` (${failed} failed)`}
        </span>
      )}
    </div>
  );
}

function folderOf(path) {
  return String(path || '').replace(/[\\/]+$/, '').replace(/[^\\/]+$/, '') || '/';
}

function CompletedHeader() {
  return (
    <div className="fs-done-row fs-done-row--header">
      <span /><span>Name</span><span>Direction</span><span>Saved in</span><span>Size</span><span>Took</span><span>Speed</span><span>Finished</span><span>Note</span>
    </div>
  );
}

function CompletedRow({ item, files, selected, onToggle }) {
  const name = item.relativePath || item.name || `Transfer ${item.id}`;
  const target = String(item.direction || '').startsWith('down') ? item.localPath : item.remotePath;
  const note = item.error || (item.status === 'skipped' ? transferStatusLabel(item.status) : '');
  const speed = item.status === 'completed' && item.durationMs > 0 ? formatRate(item.size * 1000 / item.durationMs) : '-';
  return (
    <div className="fs-done-row">
      <input type="checkbox" checked={selected} onChange={onToggle} aria-label={`Select ${item.name || item.id}`} />
      <span title={[item.localPath, item.remotePath].filter(Boolean).join('\n') || name}>
        {name}{files > 0 && <span className="fs-dim"> (folder, {files.toLocaleString()} {files === 1 ? 'file' : 'files'})</span>}
      </span>
      <span className="fs-dim">{transferDirectionLabel(item.direction)}</span>
      <span className="fs-dim" title={target}>{folderOf(target)}</span>
      <span>{formatSize(item.size)}</span>
      <span>{formatDuration(item.durationMs)}</span>
      <span>{speed}</span>
      <span className="fs-dim">{formatDateTime(item.completedAt)}</span>
      <span className="fs-dim" title={note}>{note}</span>
    </div>
  );
}

function LogTab({ entries, onClear }) {
  const [search, setSearch] = useState('');
  const [kind, setKind] = useState('');
  const [result, setResult] = useState('');
  const needle = search.trim().toLowerCase();
  const rows = entries.filter((entry) =>
    (!kind || logKind(entry) === kind) && (!result || entry.type === result) && entry.message.toLowerCase().includes(needle));
  const kinds = [...new Set(entries.map(logKind))];
  return (
    <div className="fs-activity-tab">
      <LocalHistoryToolbar name="log" rows={rows} total={entries.length}
        search={search} setSearch={setSearch} kind={kind} setKind={setKind}
        kinds={[{ id: '', label: 'All kinds' }, ...kinds.map((id) => ({ id, label: id }))]}
        result={result} setResult={setResult} clearTitle="Clear all log entries"
        onClear={entries.length && !needle && !kind && !result ? () => onClear?.() : undefined} />
      <VirtualList rows={rows} estimateSize={24} emptyLabel="No matching log entries."
        renderRow={(entry) => (
          <HistoryRow time={entry.when} kind={logKind(entry)} action={entry.action}
            path={entry.path} details={entry.message} status={entry.type} />
        )} />
    </div>
  );
}

function logKind(entry) {
  return entry.category || (/^(Completed|Folder read|Skipped|Failed|Upload|Download|Transfer|Queued)\b/i.test(entry.message) ? 'Transfer' : 'System');
}

const VIRTUAL_OVERSCAN = 12;

// Fixed-height windowing: every dock row has the height its tab passes in, so no row measuring is needed.
function VirtualList({ rows, estimateSize, renderRow, emptyLabel, className = '' }) {
  const parentRef = useRef(null);
  const [range, setRange] = useState({ start: 0, end: 0 });
  const hasRows = rows.length > 0;

  useLayoutEffect(() => {
    const element = parentRef.current;
    if (!element) return undefined;
    const update = () => {
      const start = Math.floor(element.scrollTop / estimateSize);
      const end = Math.ceil((element.scrollTop + element.clientHeight) / estimateSize);
      // Same rows in view: keep the old state so React skips the render.
      setRange((prev) => (prev.start === start && prev.end === end ? prev : { start, end }));
    };
    update();
    element.addEventListener('scroll', update, { passive: true });
    const observer = typeof ResizeObserver === 'function' ? new ResizeObserver(update) : null;
    observer?.observe(element);
    return () => {
      element.removeEventListener('scroll', update);
      observer?.disconnect();
    };
  }, [hasRows, estimateSize]);

  if (!hasRows) {
    return <div className="fs-empty-state">{emptyLabel}</div>;
  }

  // A list that got shorter can leave the offset past its end until the browser clamps it; keep the last rows in view.
  const shift = Math.max(0, range.end - rows.length);
  const first = Math.max(0, range.start - shift - VIRTUAL_OVERSCAN);
  const last = Math.min(rows.length, range.end - shift + VIRTUAL_OVERSCAN);

  return (
    <div ref={parentRef} className={`fs-virtual-list ${className}`}>
      <div className="fs-virtual-list__spacer" style={{ height: `${rows.length * estimateSize}px` }}>
        {rows.slice(first, last).map((row, offset) => {
          const index = first + offset;
          return (
            <div
              key={row.key || row.id || index}
              className="fs-virtual-list__item"
              style={{ transform: `translateY(${index * estimateSize}px)` }}
            >
              {renderRow(row)}
            </div>
          );
        })}
      </div>
    </div>
  );
}

const ERROR_SHOWN_MS = 10_000;

function BottomDock({
  creds,
  remotePath = '/',
  localPath = '',
  transfers,
  queueRest = NO_REST,
  deleteJobs = [],
  isRefreshing = false,
  completedTransfers,
  logEntries,
  activeDockTab,
  dockRequest = 0,
  onSetActiveDockTab,
  onTransferAction,
  onBulkTransferAction,
  onClearSelectedCompleted,
  onClearAllCompleted,
  onClearLogs,
}) {
  const deferredTransfers = useQuietTransfers(useDeferredValue(transfers || NO_ROWS));
  const deferredCompletedTransfers = useDeferredValue(completedTransfers || []);
  const deferredDeleteJobs = useDeferredValue(deleteJobs || []);
  const deferredLogEntries = useDeferredValue(logEntries || []);

  const [drawerOpen, setDrawerOpen] = useState(true);
  // A tab requested from outside (e.g. the command palette) opens a collapsed dock; adjust state while rendering.
  // `dockRequest` grows with each, so asking for the tab that is chosen already opens the dock, too.
  const request = `${activeDockTab} ${dockRequest}`;
  const [seenRequest, setSeenRequest] = useState(request);
  if (request !== seenRequest) {
    setSeenRequest(request);
    setDrawerOpen(true);
  }
  const [queueSearch, setQueueSearch] = useState('');
  const [failedSearch, setFailedSearch] = useState('');
  const [completedSearch, setCompletedSearch] = useState('');
  const [selectedCompletedIds, setSelectedCompletedIds] = useState(() => new Set());
  const [expandedFolderKeys, setExpandedFolderKeys] = useState(() => new Set());
  const [snapshotOpen, setSnapshotOpen] = useState(false);

  const toggleFolder = useCallback((key) => {
    setExpandedFolderKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }, []);

  // A filtered row stands for the files that match, so an action on it takes only those.
  const handleFolderBulkAction = useCallback((action, folder) => {
    onBulkTransferAction?.(action, folder.itemIds, queueSearch.trim() ? [] : folderRefs(folder));
  }, [onBulkTransferAction, queueSearch]);

  const activeTransferCount = useMemo(() => deferredTransfers.filter(isLiveTransfer).length + queueRest.count, [deferredTransfers, queueRest]);
  const pausedTransferCount = useMemo(() => deferredTransfers.filter((item) => item.status === 'paused').length, [deferredTransfers]);
  const wasActive = useRef(0);
  useEffect(() => {
    if (wasActive.current && !activeTransferCount && !pausedTransferCount && getPref('soundWhenDone')) playDone();
    wasActive.current = activeTransferCount;
  }, [activeTransferCount, pausedTransferCount]);
  const failedTransfers = useMemo(() => deferredTransfers.filter((item) => item.status === 'permanently_failed'), [deferredTransfers]);
  const failedDeleteJobs = useMemo(() => deferredDeleteJobs.filter(isFailedDeleteJob), [deferredDeleteJobs]);
  const failedCount = failedTransfers.length + failedDeleteJobs.length;
  const activeDeleteJobs = useMemo(() => deferredDeleteJobs.filter(isActiveDeleteJob), [deferredDeleteJobs]);
  const activeDeleteJobCount = activeDeleteJobs.length;

  const prefs = usePrefs();
  const tabs = ACTIVITY_TABS.filter((tab) => prefs[TAB_PREFS[tab]] !== false && (tab !== 'terminal' || isSftp(creds?.protocol)));
  const activeTab = tabs.includes(activeDockTab) ? activeDockTab : 'queue';
  // The lists change several times a second: only the rows of the tab that is seen are worked out.
  const seenTab = drawerOpen ? activeTab : '';
  const queueRows = useMemo(
    () => (seenTab === 'queue' ? buildQueueRows(deferredTransfers, deferredDeleteJobs, queueSearch, expandedFolderKeys, queueRest) : NO_ROWS),
    [seenTab, deferredDeleteJobs, deferredTransfers, queueSearch, expandedFolderKeys, queueRest],
  );
  const failedRows = useMemo(
    () => {
      const transferRows = failedTransfers
        .filter((item) => transferMatchesQuery(item, failedSearch))
        .map((item) => ({
          key: `failed:${item.id}`,
          kind: 'transfer',
          updatedAt: Number(item.updatedAt ?? item.completedAt ?? 0),
          item,
        }));
      const deleteRows = failedDeleteJobs
        .filter((job) => deleteJobMatchesQuery(job, failedSearch))
        .map((job) => ({
          key: `failed-delete:${job.id}`,
          kind: 'delete',
          updatedAt: Number(job.updatedAt ?? job.completedAt ?? 0),
          job,
        }));
      return [...transferRows, ...deleteRows].sort(sortByActivity);
    },
    [failedDeleteJobs, failedSearch, failedTransfers],
  );
  const completedRows = useMemo(
    () => (seenTab === 'completed' ? deferredCompletedTransfers : NO_ROWS)
      .filter((item) => transferMatchesQuery(item, completedSearch))
      // A folder ends with its last file; its row comes first.
      .sort((left, right) => Number(right.completedAt ?? right.updatedAt ?? 0) - Number(left.completedAt ?? left.updatedAt ?? 0)
        || isFolderRow(right) - isFolderRow(left)),
    [seenTab, completedSearch, deferredCompletedTransfers],
  );
  const filesOfFolder = useMemo(() => {
    const counts = new Map();
    for (const { batchId } of deferredCompletedTransfers.filter((item) => !isFolderRow(item) && item.batchId)) {
      counts.set(batchId, (counts.get(batchId) ?? 0) + 1);
    }
    return counts;
  }, [deferredCompletedTransfers]);
  const speedStats = useMemo(() => {
    let upload = 0;
    let download = 0;
    let queuedBytes = queueRest.bytes;
    let waiting = queueRest.count;
    let runningFile = null;
    let totalDone = 0;
    let totalSize = 0;
    for (const folder of queueRest.folders.values()) {
      totalDone += folder.doneBytes;
      totalSize += folder.size;
    }
    for (const item of deferredTransfers) {
      if (!isLiveTransfer(item)) continue;
      if (['queued', 'paused', 'retry_wait'].includes(item.status)) waiting += 1;
      if (item.status === 'running') runningFile ??= item;
      const speed = item.status === 'running' ? Number(item.speed ?? 0) : 0;
      const remaining = Math.max(0, Number(item.size ?? 0) - Number(item.done ?? 0));
      queuedBytes += remaining;
      if (!queueRest.folders.has(item.batchId)) {
        totalDone += Number(item.done ?? 0);
        totalSize += Number(item.size ?? 0);
      }
      if (item.direction === 'up' || item.direction === 'remote_url') upload += speed;
      else download += speed;
    }
    const totalSpeed = upload + download;
    const etaSecs = totalSpeed > 0 && queuedBytes > 0 ? queuedBytes / totalSpeed : 0;
    const overallPercent = totalSize > 0 ? Math.min(100, Math.max(0, (totalDone / totalSize) * 100)) : 0;
    const done = formatSize(totalDone).replace(/\.0+ /, ' ');
    const size = formatSize(totalSize).replace(/\.0+ /, ' ');
    const unit = size.slice(size.indexOf(' '));
    const amount = done.endsWith(unit) ? done.slice(0, -unit.length) : done;
    return {
      upload, download, waiting, runningFile, etaSecs,
      percent: totalSize > 0 ? Math.round(overallPercent) : null,
      bytes: `${amount} of ${size}`,
    };
  }, [deferredTransfers, queueRest]);

  const currentOperation = useMemo(() => {
    const deleting = activeDeleteJobs.find((job) => ['running', 'deleting_files', 'deleting_dirs', 'discovering', 'scanning'].includes(String(job.status || '')));
    if (deleting) return `Deleting ${Array.isArray(deleting.rootPaths) && deleting.rootPaths.length ? deleting.rootPaths[0] : 'items'}`;
    const active = speedStats.runningFile || deferredTransfers.find((item) => ['connecting', 'retry_wait', 'finalizing'].includes(item.status));
    if (active) {
      const action = {
        connecting: 'Connecting for', retry_wait: 'Waiting to retry', finalizing: 'Finishing',
      }[active.status] || {
        up: 'Uploading', remote_url: 'Uploading', remote_copy: 'Copying', remote_relay: 'Relaying',
      }[active.direction] || 'Downloading';
      return `${action} ${active.relativePath || active.name || active.remotePath || active.localPath || active.id}`;
    }
    if (isRefreshing) return 'Refreshing transfer activity';
    return 'Idle';
  }, [activeDeleteJobs, deferredTransfers, isRefreshing, speedStats.runningFile]);

  // Errors go to the Log tab only; the newest one also shows here, or nobody on another tab learns of it.
  const lastError = useMemo(() => (logEntries || []).findLast((entry) => entry.type === 'error'), [logEntries]);
  const [seenErrorId, setSeenErrorId] = useState(lastError?.id);
  useEffect(() => {
    if (!lastError) return undefined;
    const timer = setTimeout(() => setSeenErrorId(lastError.id), ERROR_SHOWN_MS);
    return () => clearTimeout(timer);
  }, [lastError]);
  const newError = lastError && lastError.id !== seenErrorId ? lastError : null;

  const connectionLabel = creds?.host
    ? `${creds.username || 'user'}@${creds.host}${creds.port ? `:${creds.port}` : ''}`
    : 'Not connected';
  // Once opened, the shells of this server go on running behind the other tabs and in a closed dock.
  const session = creds?.sessionId ?? 'none';
  const terminalShown = drawerOpen && activeTab === 'terminal';
  const [terminalOf, setTerminalOf] = useState(null);
  if (terminalShown && terminalOf !== session) setTerminalOf(session);

  const handleTabClick = useCallback((tab) => {
    onSetActiveDockTab?.(tab);
    setDrawerOpen(true);
  }, [onSetActiveDockTab]);

  const toggleCompletedSelection = useCallback((id) => {
    setSelectedCompletedIds((previous) => {
      const next = new Set(previous);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  const handleClearSelected = useCallback(() => {
    onClearSelectedCompleted?.([...selectedCompletedIds]);
    setSelectedCompletedIds(new Set());
  }, [onClearSelectedCompleted, selectedCompletedIds]);

  return (
    <div className={`fs-bottom-dock fs-bottom-dock--activity${drawerOpen ? '' : ' fs-bottom-dock--closed'}`} data-tour="bottom-dock">
      <SpeedStatusBar
        stats={speedStats}
        connection={connectionLabel}
        operation={currentOperation}
        error={newError?.message}
        active={activeTransferCount - speedStats.waiting + activeDeleteJobCount}
        failed={failedCount}
        expanded={drawerOpen}
        onToggle={() => {
          if (!newError) { setDrawerOpen((open) => !open); return; }
          setSeenErrorId(newError.id);
          if (!prefs.tabLog) setPrefs({ tabLog: true });
          handleTabClick('log');
        }}
      />

      {drawerOpen && (
        <>
          <div className="fs-activity-drawer__tabs" role="tablist" aria-label="Dock" onKeyDown={handleTabListKeyDown}>
            {tabs.map((tab) => (
              <Tab
                key={tab}
                role="tab" aria-selected={activeTab === tab} tabIndex={activeTab === tab ? 0 : -1}
                variant="dock" active={activeTab === tab}
                onClick={() => handleTabClick(tab)}
              >
                {tab === 'queue' && <>Queue{activeTransferCount + activeDeleteJobCount > 0 && ` ${activeTransferCount + activeDeleteJobCount}`}</>}
                {tab === 'failed' && <>Failed{failedCount > 0 && <span className="fs-danger"> {failedCount}</span>}</>}
                {tab === 'completed' && <>Completed{deferredCompletedTransfers.length > 0 && ` ${deferredCompletedTransfers.length}`}</>}
                {tab === 'activity' && 'Activity'}
                {tab === 'log' && 'Log'}
                {tab === 'timeline' && 'Timeline'}
                {tab === 'sync' && 'Sync'}
                {tab === 'terminal' && 'Terminal'}
              </Tab>
            ))}
          </div>

          <div className="fs-activity-drawer__toolbar">
            {isRefreshing && ['queue', 'failed', 'completed'].includes(activeTab) && <span className="fs-dim">Refreshing transfers...</span>}
            {activeTab === 'queue' && (
              <>
                <Input value={queueSearch} onChange={(event) => setQueueSearch(event.target.value)} placeholder="Filter active transfers..." variant="dock-search" />
                {pausedTransferCount > 0 && (
                  <Button onClick={() => onBulkTransferAction?.('resumeAll')} variant="chrome" active>Resume all ({pausedTransferCount})</Button>
                )}
                <Button onClick={() => onBulkTransferAction?.('pauseAll')} disabled={!activeTransferCount} variant="chrome">Pause all</Button>
                <Button onClick={() => onBulkTransferAction?.('cancelAll')} disabled={!activeTransferCount && !pausedTransferCount} variant="chrome">Cancel all</Button>
                <Button onClick={() => onBulkTransferAction?.('clearAll')} disabled={!deferredTransfers.some((item) => item.status !== 'permanently_failed')} variant="chrome" title="Take all transfers off the list">Clear queue</Button>
                <Button onClick={() => setSnapshotOpen((open) => !open)} variant="chrome" active={snapshotOpen}>Snapshots</Button>
                {snapshotOpen && <SnapshotDialog creds={creds} activeCount={activeTransferCount} onClose={() => setSnapshotOpen(false)} />}
              </>
            )}
            {activeTab === 'failed' && (
              <>
                <Input value={failedSearch} onChange={(event) => setFailedSearch(event.target.value)} placeholder="Filter failed transfers..." variant="dock-search" />
                <Button onClick={() => onBulkTransferAction?.('retryAllFailed')} disabled={!failedTransfers.length} variant="chrome" active>Retry all failed</Button>
                <Button onClick={() => onBulkTransferAction?.('removeAllFailed')} disabled={!failedTransfers.length} variant="chrome">Remove all failed</Button>
              </>
            )}
            {activeTab === 'completed' && (
              <>
                <Input value={completedSearch} onChange={(event) => setCompletedSearch(event.target.value)} placeholder="Search completed transfers..." variant="dock-search" />
                <Button onClick={handleClearSelected} disabled={!selectedCompletedIds.size} variant="chrome">Clear selected</Button>
                <Button onClick={onClearAllCompleted} disabled={!deferredCompletedTransfers.length} variant="chrome">Clear all</Button>
              </>
            )}
          </div>

          <div className="fs-activity-drawer__content" hidden={terminalShown}>
            {activeTab === 'queue' && (
              <VirtualList
                rows={queueRows}
                estimateSize={30}
                emptyLabel="No active transfers or delete jobs."
                renderRow={(row) => {
                  if (row.kind === 'delete') {
                    return <DeleteActivityRow job={row.job} />;
                  }
                  if (row.kind === 'rest') {
                    return (
                      <div className="fs-dim fs-queue-rest">
                        {row.count.toLocaleString()} more waiting. They are listed when their turn comes; the filter looks only at listed files.
                      </div>
                    );
                  }
                  return (
                    <TransferActivityRow item={row.folder || row.item} depth={row.depth}
                      folder={row.kind === 'folder'} isExpanded={row.isExpanded} onToggle={toggleFolder}
                      onAction={row.folder ? handleFolderBulkAction : onTransferAction} />
                  );
                }}
              />
            )}
            {activeTab === 'failed' && (
              <VirtualList
                rows={failedRows}
                estimateSize={52}
                emptyLabel="No failed transfers or delete jobs."
                renderRow={(row) => (
                  row.kind === 'delete'
                    ? <DeleteActivityRow job={row.job} />
                    : <TransferActivityRow item={row.item} onAction={onTransferAction} failed />
                )}
              />
            )}
            {activeTab === 'completed' && (
              <div className="fs-activity-tab">
                {completedRows.length > 0 && <CompletedHeader />}
                <VirtualList
                  rows={completedRows.map((item) => ({ key: `completed:${item.id}`, item }))}
                  estimateSize={28}
                  emptyLabel={completedSearch.trim() ? 'No finished transfer matches this search.' : 'No completed transfers yet.'}
                  renderRow={(row) => (
                    <CompletedRow
                      item={row.item}
                      files={isFolderRow(row.item) ? row.item.folderFiles ?? filesOfFolder.get(row.item.batchId) ?? 0 : 0}
                      selected={selectedCompletedIds.has(row.item.id)}
                      onToggle={() => toggleCompletedSelection(row.item.id)}
                    />
                  )}
                />
              </div>
            )}
            {activeTab === 'activity' && (
              <Suspense fallback={<div className="fs-empty-state">Loading activity log...</div>}>
                <ActivityTab creds={creds} />
              </Suspense>
            )}
            {activeTab === 'log' && (
              <LogTab entries={deferredLogEntries} onClear={onClearLogs} />
            )}
            {activeTab === 'timeline' && (
              <Suspense fallback={<div className="fs-empty-state">Loading timeline...</div>}>
                <TimelineTab creds={creds} />
              </Suspense>
            )}
            {activeTab === 'sync' && (
              <Suspense fallback={<div className="fs-empty-state">Loading sync...</div>}>
                <SyncingTab key={creds?.profileId} creds={creds} localPath={localPath} currentPath={remotePath} />
              </Suspense>
            )}
          </div>
        </>
      )}
      {terminalOf === session && tabs.includes('terminal') && (
        <div className="fs-activity-drawer__content" hidden={!terminalShown}>
          <Suspense fallback={<div className="fs-empty-state">Loading terminal...</div>}>
            <TerminalDrawer key={session} creds={creds} visible />
          </Suspense>
        </div>
      )}
    </div>
  );
}

export default memo(BottomDock);
