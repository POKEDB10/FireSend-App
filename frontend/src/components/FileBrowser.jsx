import { isSftp, serverType } from '../utils/serverType.js';
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useVirtualizer } from '@tanstack/react-virtual';
import { listen } from '@tauri-apps/api/event';
import { createAppClient } from '../client/appClient.js';
import { focusFirstMenuItem, handleMenuKeyDown } from '../utils/menuKeys.js';
import { useDialogs } from '../dialogs/DialogProvider.jsx';
import { outOfSight } from '../services/outOfSight.js';
import { askBeforeReplacing, leftOutText } from '../utils/archiveReplace.js';
import { useConnectionStore } from '../stores/connectionStore.js';
import { droppedFilePaths } from '../services/droppedFiles.js';
import { useDeleteKey } from '../hooks/useDeleteKey.js';
import { announceGlobalContextMenu, clampFloatingPanelPosition, clampPanelToViewport, dateColumn, GLOBAL_CONTEXT_MENU_EVENT, typeColumn } from '../utils/uiGeometry.js';
import { formatMode } from '../utils/fileMode.js';
import { formatDateTime, formatSize, itemCount, nothingShown } from '../utils/displayFormat.js';
import { listenPerformancePrefs } from '../services/performancePrefs.js';
import AppIcon from './AppIcon.jsx';
import FileTypeIcon from './FileTypeIcon.jsx';
import { setPrefs, usePrefs } from '../services/prefs.js';
import IntegrityRecheckModal from './IntegrityRecheckModal.jsx';
import RemoteUrlUploadModal from './RemoteUrlUploadModal.jsx';
import BookmarksBar from './BookmarksBar.jsx';
import BatchRenameModal from './BatchRenameModal.jsx';
import PermissionsModal from './PermissionsModal.jsx';
import { dragDropStore } from '../stores/dragDropStore.js';
import useDirectorySizes from '../hooks/useDirectorySizes.js';
import usePaneSearch from '../hooks/usePaneSearch.js';
import { Button, IconButton, SortButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Checkbox } from './ui/Checkbox.jsx';

function formatAppError(error) {
  return String(error?.message || error || 'Unknown error');
}

function getEntryType(entry) {
  const value = String(entry?.type || '').toLowerCase();
  return value === 'd' || value === 'dir' || value === 'directory' ? 'dir' : 'file';
}

function joinRemotePath(base, name) {
  const safeBase = String(base || '/');
  return safeBase === '/' ? `/${name}` : `${safeBase.replace(/\/+$/, '')}/${name}`;
}

function parentPath(path) {
  const parts = String(path || '/').split('/').filter(Boolean);
  if (parts.length === 0) return '/';
  parts.pop();
  return parts.length === 0 ? '/' : `/${parts.join('/')}`;
}

function normalizeRemotePath(path) {
  const raw = String(path || '');
  if (!raw) return '/';
  const normalized = raw.startsWith('/') ? raw : `/${raw}`;
  return normalized.replace(/\/{2,}/g, '/');
}

function remoteParentPath(path) {
  const normalized = normalizeRemotePath(path).replace(/\/+$/, '') || '/';
  if (normalized === '/') return '/';
  const parts = normalized.split('/').filter(Boolean);
  parts.pop();
  return parts.length ? `/${parts.join('/')}` : '/';
}

function remoteNameFromPath(path) {
  const normalized = normalizeRemotePath(path).replace(/\/+$/, '');
  if (!normalized || normalized === '/') return '';
  const parts = normalized.split('/').filter(Boolean);
  return parts[parts.length - 1] || '';
}

function resolveEntryRemotePath(entry, fallbackBasePath = '/') {
  const directPath = String(entry?.remotePath || entry?.path || '');
  if (directPath) return normalizeRemotePath(directPath);
  const entryName = String(entry?.name || '');
  if (!entryName) return normalizeRemotePath(fallbackBasePath);
  return normalizeRemotePath(joinRemotePath(fallbackBasePath, entryName));
}

function fileExtension(name) {
  const value = String(name || '');
  const index = value.lastIndexOf('.');
  if (index === -1 || index === value.length - 1) return '';
  return value.slice(index + 1).toLowerCase();
}

function isLiveTransfer(item) {
  return item && ['queued', 'connecting', 'running', 'paused', 'retry_wait', 'finalizing'].includes(String(item.status || ''));
}

function isQueuedUploadStatus(status) {
  return ['queued', 'paused', 'retry_wait'].includes(String(status || ''));
}

function isRunningUploadStatus(status) {
  return ['running', 'connecting', 'finalizing'].includes(String(status || ''));
}

function normalizeLocalPathKey(path) {
  return String(path || '').replace(/\\/g, '/').toLowerCase();
}

function normalizeLocalDirectoryKey(path) {
  const normalized = normalizeLocalPathKey(path);
  const trimmed = normalized.replace(/\/+$/, '');
  if (!trimmed) return '/';
  if (/^[a-z]:$/.test(trimmed)) return `${trimmed}/`;
  return trimmed;
}

function localParentDirectoryKey(path) {
  const normalized = normalizeLocalPathKey(path);
  const trimmed = normalized.replace(/\/+$/, '');
  if (!trimmed) return '/';
  if (/^[a-z]:$/.test(trimmed)) return `${trimmed}/`;
  const index = trimmed.lastIndexOf('/');
  if (index < 0) return trimmed;
  const parent = trimmed.slice(0, index) || '/';
  return /^[a-z]:$/.test(parent) ? `${parent}/` : parent;
}

function sameRemotePath(left, right) {
  return normalizeRemotePath(left) === normalizeRemotePath(right);
}

function entriesEqual(a, b) {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const ea = a[i];
    const eb = b[i];
    if (
      ea?.name !== eb?.name ||
      ea?.path !== eb?.path ||
      ea?.isHidden !== eb?.isHidden ||
      ea?.nonUtf8Name !== eb?.nonUtf8Name ||
      ea?.size !== eb?.size ||
      ea?.mtime !== eb?.mtime ||
      ea?.type !== eb?.type ||
      ea?.entry_type !== eb?.entry_type ||
      ea?.permissions !== eb?.permissions
    ) {
      return false;
    }
  }
  return true;
}

function fileNameFromLocalPath(path) {
  const normalized = String(path || '').replace(/\\/g, '/');
  const parts = normalized.split('/').filter(Boolean);
  return parts[parts.length - 1] || '';
}

function stripWindowsVerbatimPrefix(path) {
  const raw = String(path || '').replace(/^"(.*)"$/, '$1');
  if (!raw) return '';
  if (raw.startsWith('\\\\?\\UNC\\')) return `\\\\${raw.slice('\\\\?\\UNC\\'.length)}`;
  if (raw.startsWith('\\\\?\\')) return raw.slice('\\\\?\\'.length);
  if (raw.startsWith('\\?\\UNC\\')) return `\\\\${raw.slice('\\?\\UNC\\'.length)}`;
  if (raw.startsWith('\\?\\')) return raw.slice('\\?\\'.length);
  return raw;
}

function localPathFromUri(rawUri) {
  const uri = String(rawUri || '').trim();
  if (!uri) return '';
  try {
    const parsed = new URL(uri);
    if (parsed.protocol !== 'file:') return '';
    const decodedPath = decodeURIComponent(parsed.pathname || '');
    if (parsed.host && parsed.host !== 'localhost') {
      return stripWindowsVerbatimPrefix(`\\\\${parsed.host}${decodedPath.replace(/\//g, '\\')}`);
    }
    if (/^\/[A-Za-z]:\//.test(decodedPath)) {
      return stripWindowsVerbatimPrefix(decodedPath.slice(1).replace(/\//g, '\\'));
    }
    return stripWindowsVerbatimPrefix(decodedPath || '');
  } catch {
    if (uri.startsWith('file:///')) {
      const decoded = decodeURIComponent(uri.slice('file:///'.length));
      if (/^[A-Za-z]:/.test(decoded)) {
        return stripWindowsVerbatimPrefix(decoded.replace(/\//g, '\\'));
      }
      return stripWindowsVerbatimPrefix(`/${decoded}`.replace(/\/{2,}/g, '/'));
    }
    return '';
  }
}

const ARCHIVE_EXTENSIONS = new Set([
  'zip', 'tar', 'tgz', 'tbz2', 'txz', 'tzst', 'gz', 'bz2', 'xz', 'rar', '7z', 'jar', 'wim',
]);
const REMOTE_DRAG_PREFIX = 'firesend-remote:';
// The list is read again while an upload still runs; the folder sizes are asked once it has been quiet this long.
const SIZES_AFTER_MS = 3000;

function archiveKindFromName(name) {
  const normalized = String(name || '').toLowerCase();
  if (normalized.endsWith('.tar.gz') || normalized.endsWith('.tgz')) return 'tar.gz';
  if (normalized.endsWith('.tar.bz2') || normalized.endsWith('.tbz2')) return 'tar.bz2';
  if (normalized.endsWith('.tar.xz') || normalized.endsWith('.txz')) return 'tar.xz';
  if (normalized.endsWith('.tar.zst') || normalized.endsWith('.tzst')) return 'tar.zst';
  if (normalized.endsWith('.tar')) return 'tar';
  if (normalized.endsWith('.zip')) return 'zip';
  if (normalized.endsWith('.jar')) return 'jar';
  if (normalized.endsWith('.rar')) return 'rar';
  if (normalized.endsWith('.7z')) return '7z';
  if (normalized.endsWith('.wim')) return 'wim';
  if (normalized.endsWith('.gz')) return 'gz';
  if (normalized.endsWith('.bz2')) return 'bz2';
  if (normalized.endsWith('.xz')) return 'xz';
  const ext = fileExtension(normalized);
  return ARCHIVE_EXTENSIONS.has(ext) ? ext : '';
}

function isArchiveEntry(entry) {
  return getEntryType(entry) === 'file' && Boolean(archiveKindFromName(entry?.name));
}

function sanitizeArchiveInnerPath(value) {
  const raw = String(value || '').replace(/\\/g, '/');
  if (!raw) return '';
  const withoutDotPrefix = raw.replace(/^\.\/+/, '');
  const withoutTrailingSlash = withoutDotPrefix.replace(/\/+$/, '');
  if (!withoutTrailingSlash) return '';
  const segments = withoutTrailingSlash.split('/').filter(Boolean);
  if (!segments.length || segments.some((segment) => segment === '.' || segment === '..')) return '';
  return segments.join('/');
}

function buildArchiveIndexFromEntries(entries = []) {
  const dirs = new Set(['']);
  const files = new Set();
  for (const entry of entries) {
    const normalized = sanitizeArchiveInnerPath(entry?.path);
    if (!normalized) continue;
    const parts = normalized.split('/');
    let cursor = '';
    for (let index = 0; index < Math.max(parts.length - 1, 0); index += 1) {
      cursor = cursor ? `${cursor}/${parts[index]}` : parts[index];
      dirs.add(cursor);
    }
    if ((entry?.entryType || entry?.entry_type) === 'dir') dirs.add(normalized);
    else files.add(normalized);
  }
  return {
    dirs: Array.from(dirs),
    files: Array.from(files),
  };
}

function listArchiveFolderEntries(indexPayload, folderPath = '') {
  const normalizedFolder = sanitizeArchiveInnerPath(folderPath);
  const parent = normalizedFolder || '';
  const directories = [];
  const files = [];
  const allDirs = Array.isArray(indexPayload?.dirs) ? indexPayload.dirs : [];
  const allFiles = Array.isArray(indexPayload?.files) ? indexPayload.files : [];

  for (const dirPath of allDirs) {
    if (!dirPath) continue;
    const separatorIndex = dirPath.lastIndexOf('/');
    const dirParent = separatorIndex === -1 ? '' : dirPath.slice(0, separatorIndex);
    if (dirParent !== parent) continue;
    directories.push({
      path: dirPath,
      name: separatorIndex === -1 ? dirPath : dirPath.slice(separatorIndex + 1),
      entryType: 'dir',
    });
  }

  for (const filePath of allFiles) {
    const separatorIndex = filePath.lastIndexOf('/');
    const fileParent = separatorIndex === -1 ? '' : filePath.slice(0, separatorIndex);
    if (fileParent !== parent) continue;
    files.push({
      path: filePath,
      name: separatorIndex === -1 ? filePath : filePath.slice(separatorIndex + 1),
      entryType: 'file',
    });
  }

  const sorter = (left, right) => left.name.localeCompare(right.name, undefined, { numeric: true, sensitivity: 'base' });
  directories.sort(sorter);
  files.sort(sorter);
  return [...directories, ...files];
}

function uploadOperationKey(localPath, remotePath) {
  return `upload:${normalizeLocalPathKey(localPath)}:${normalizeRemotePath(remotePath)}`;
}

function downloadOperationKey(remotePath, localDir) {
  return `download:${normalizeRemotePath(remotePath)}:${normalizeLocalPathKey(localDir)}`;
}

function parseDroppedLocalPaths(dataTransfer) {
  if (!dataTransfer) return [];
  const collected = [];

  const encoded = dataTransfer.getData('application/x-firesend-local-paths');
  if (encoded) {
    try {
      const parsed = JSON.parse(encoded);
      if (Array.isArray(parsed)) {
        parsed
          .map((value) => stripWindowsVerbatimPrefix(value))
          .filter(Boolean)
          .forEach((path) => collected.push(path));
      }
    } catch {
      // Ignore malformed custom drag payload.
    }
  }

  const uriList = dataTransfer.getData('text/uri-list');
  if (uriList) {
    uriList
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line && !line.startsWith('#'))
      .forEach((line) => {
        const normalized = localPathFromUri(line);
        if (normalized) collected.push(normalized);
      });
  }

  const plainText = dataTransfer.getData('text/plain');
  if (plainText) {
    plainText
      .split(/\r?\n/)
      .map((value) => value.trim())
      .filter((value) => !value.startsWith(REMOTE_DRAG_PREFIX))
      .map((value) => stripWindowsVerbatimPrefix(value))
      .map((value) => value.replace(/^file:\/*/i, ''))
      .filter(Boolean)
      .filter((value) => /^[A-Za-z]:[\\/]/.test(value) || value.startsWith('\\\\') || value.startsWith('/'))
      .forEach((path) => collected.push(path));
  }

  const deduped = [];
  const seen = new Set();
  for (const candidate of collected) {
    const normalized = stripWindowsVerbatimPrefix(candidate);
    if (!normalized) continue;
    const key = normalizeLocalPathKey(normalized);
    if (seen.has(key)) continue;
    seen.add(key);
    deduped.push(normalized);
  }
  return deduped;
}

function resolveDownloadDuplicate(transfers, profileId, remotePath, localDir) {
  const activeProfileId = profileId == null ? '' : String(profileId);
  const remoteKey = normalizeRemotePath(remotePath);
  const localDirKey = normalizeLocalDirectoryKey(localDir);
  return (transfers || []).find((item) => (
    isLiveTransfer(item)
    && String(item.direction || '').startsWith('down')
    && String(item.profileId ?? '') === activeProfileId
    && normalizeRemotePath(item.remotePath) === remoteKey
    && localParentDirectoryKey(item.localPath) === localDirKey
  )) || null;
}

function resolveUploadDuplicate(transfers, profileId, localPath, remotePath) {
  const activeProfileId = profileId == null ? '' : String(profileId);
  const localKey = normalizeLocalPathKey(localPath);
  return (transfers || []).find((item) => (
    isLiveTransfer(item)
    && item.direction === 'up'
    && String(item.profileId ?? '') === activeProfileId
    && normalizeLocalPathKey(item.localPath) === localKey
    && sameRemotePath(item.remotePath, remotePath)
  )) || null;
}

function entrySelectionKey(entry, fallbackBasePath = '/') {
  const remotePath = resolveEntryRemotePath(entry, fallbackBasePath);
  return `${remotePath}::${String(entry?.name || '')}`;
}

const nameCollator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
const typeCollator = new Intl.Collator(undefined, { sensitivity: 'base' });

function sortedEntries(entries = [], sortKey = 'name', sortDirection = 'asc') {
  const factor = sortDirection === 'desc' ? -1 : 1;
  return [...entries].sort((left, right) => {
    const leftType = getEntryType(left);
    const rightType = getEntryType(right);
    if (leftType !== rightType) return leftType === 'dir' ? -1 : 1;
    let comparison = 0;
    if (sortKey === 'size') {
      comparison = Number(left.size ?? 0) - Number(right.size ?? 0);
    } else if (sortKey === 'mtime') {
      comparison = Number(left.mtime ?? 0) - Number(right.mtime ?? 0);
    } else if (sortKey === 'type') {
      comparison = typeCollator.compare(leftType, rightType);
    } else {
      comparison = nameCollator.compare(String(left.name || ''), String(right.name || ''));
    }
    if (comparison === 0) {
      comparison = nameCollator.compare(String(left.name || ''), String(right.name || ''));
    }
    return comparison * factor;
  });
}

const VIRTUALIZE_THRESHOLD = 120;
const REMOTE_COLUMN_STORAGE_KEY = 'firesend.remote.columns.v1';
const REMOTE_COLUMN_DEFAULTS = {
  size: 80,
  type: 56,
  modified: 140,
  permissions: 90,
};
const REMOTE_COLUMN_BOUNDS = {
  size: [60, 220],
  type: [40, 260],
  modified: [110, 320],
  permissions: [70, 220],
};

function clampColumnWidth(column, width) {
  const [min, max] = REMOTE_COLUMN_BOUNDS[column] || [60, 320];
  const value = Number(width);
  if (!Number.isFinite(value)) return REMOTE_COLUMN_DEFAULTS[column];
  return Math.max(min, Math.min(max, Math.round(value)));
}

function loadRemoteColumnWidths() {
  if (typeof window === 'undefined') return { ...REMOTE_COLUMN_DEFAULTS };
  try {
    const parsed = JSON.parse(window.localStorage.getItem(REMOTE_COLUMN_STORAGE_KEY) || '{}');
    return {
      size: clampColumnWidth('size', parsed.size ?? REMOTE_COLUMN_DEFAULTS.size),
      type: clampColumnWidth('type', parsed.type ?? REMOTE_COLUMN_DEFAULTS.type),
      modified: clampColumnWidth('modified', parsed.modified ?? REMOTE_COLUMN_DEFAULTS.modified),
      permissions: clampColumnWidth('permissions', parsed.permissions ?? REMOTE_COLUMN_DEFAULTS.permissions),
    };
  } catch {
    return { ...REMOTE_COLUMN_DEFAULTS };
  }
}
// PERF: FileRow is defined at module scope and wrapped with React.memo.
// With useVirtualizer, React only mounts rows currently in the viewport.
// memo ensures that when selectedNames changes for ONE row, only that row's
// component re-renders — not every visible row in the list.
const FileRow = memo(function FileRow({
  entry,
  sftp,
  selected,
  tableColumns,
  directorySizes,
  directorySizesTruncated,
  filesizeDisplayFormat,
  datetimeDisplayFormat,
  draggingEntryKey,
  dropTargetPath,
  currentPath,
  onSelect,
  onDoubleClick,
  onDragStart,
  onDragEnd,
  onContextMenu,
}) {
  const type = getEntryType(entry);
  const entryKey = entrySelectionKey(entry, currentPath);
  const entryPath = resolveEntryRemotePath(entry, currentPath);
  const isDragging = draggingEntryKey === entryKey;
  const isDropTarget = Boolean(dropTargetPath && dropTargetPath === entryPath && (type === 'dir' || type === 'd'));
  return (
    <div
      className={`grid-row fs-file-row${selected ? ' fs-file-row--selected selected' : ''}${isDragging ? ' fs-file-row--dragging' : ''}${isDropTarget ? ' fs-file-row--drop-target' : ''}`}
      data-remote-drop-target="true"
      data-entry-type={type}
      data-entry-path={entryPath}
      onClick={(event) => {
        if (event?.target?.closest?.('input[type="checkbox"]')) return;
        onSelect(entryKey, event.ctrlKey || event.metaKey, undefined, event.shiftKey);
      }}
      onDoubleClick={(event) => onDoubleClick(entry, event)}
      draggable
      onDragStart={(event) => onDragStart(event, entry)}
      onDragEnd={onDragEnd}
      onContextMenu={(event) => {
        event.preventDefault();
        event.stopPropagation();
        onContextMenu(event.clientX, event.clientY, entry, entryKey);
      }}
      style={{ gridTemplateColumns: tableColumns }}
    >
      <label>
        <input
          type="checkbox"
          aria-label={`Select ${entry.name}`}
          checked={selected}
          onChange={(event) => onSelect(entryKey, false, event.target.checked, event.nativeEvent?.shiftKey)}
        />
      </label>
      <span className="fs-file-name">
        <FileTypeIcon entryType={type} name={entry.name} size={18} />
        <span className="fs-path-truncate" title={entry.name}>{entry.name}</span>
      </span>
      <span className="fs-file-cell fs-file-size">
        {type === 'dir'
          ? (directorySizes?.[entryPath] === null ? '...' : directorySizes?.[entryPath] === undefined ? ''
            : formatSize(directorySizes[entryPath], filesizeDisplayFormat, { truncated: directorySizesTruncated?.has(entryPath) }))
          : formatSize(entry.size, filesizeDisplayFormat)}
      </span>
      <span className="fs-file-cell">{type}</span>
      <span className="fs-file-cell">{formatDateTime(entry.mtime, datetimeDisplayFormat)}</span>
      {sftp && <span className="fs-file-cell" title={entry.permissionsOctal || undefined}>{formatMode(entry.permissions) || '-'}</span>}
    </div>
  );
});


function FileBrowser({
  sessionId,
  isConnected,
  initialPath = '/',
  externalPath = null,
  refreshToken = 0,
  runningListRef = null,
  onListed = null,
  relayProfileId = null,
  relayHostLabel = null,
  profileId = null,
  protocol,
  onOpenFile,
  onNavigate,
  onLog,
  onQueueUpload = null,
  onTransfersChanged,
  onTransferItemsCreated = null,
  transfers = [],
  downloadTargetPath = '',
  extraActions = null,
  onSelectionStatsChange,
}) {
  const unmountedRef = useRef(false);
  const appDialogs = useDialogs();
  // The app's dialogs stay open when another server takes this list's place: an answer given then must not act there.
  const dialogs = useMemo(() => {
    const here = (kind, none) => async (options) => {
      const answer = await appDialogs[kind](options);
      return unmountedRef.current ? none : answer;
    };
    return { ...appDialogs, prompt: here('prompt', null), confirm: here('confirm', false) };
  }, [appDialogs]);
  const clientRef = useRef(null);
  if (!clientRef.current) clientRef.current = createAppClient();
  const client = clientRef.current;
  const [{ filesizeDisplayFormat, datetimeDisplayFormat }, setDisplayFormats] = useState({});
  useEffect(() => {
    let active = true;
    const loadFormats = () => {
      client.settings?.get().then(({ filesizeDisplayFormat, datetimeDisplayFormat }) => {
        if (active) setDisplayFormats({ filesizeDisplayFormat, datetimeDisplayFormat });
      }).catch(() => {});
    };
    loadFormats();
    // Settings autosave publishes this notification after saving desktop settings.
    const unsubscribe = listenPerformancePrefs(loadFormats);
    return () => {
      active = false;
      unsubscribe();
    };
  }, [client.settings]);

  const [currentPath, setCurrentPath] = useState(initialPath);
  const [entries, setEntries] = useState([]);
  const [loadingEntries, setLoadingEntries] = useState(false);
  const [backgroundRefreshing, setBackgroundRefreshing] = useState(false);
  const [sizesRefresh, setSizesRefresh] = useState(0);
  const [listError, setListError] = useState('');
  const [selectedNames, setSelectedNames] = useState(new Set());
  const [filterText, setFilterText] = useState('');
  const [debouncedFilter, setDebouncedFilter] = useState('');
  const [searchQuery, setSearchQuery] = useState('');
  const { showHidden, searchRow, pinnedRow, folderSizes, doubleClick, askBeforeDelete } = usePrefs();
  const [sortKey, setSortKey] = useState('name');
  const [sortDirection, setSortDirection] = useState('asc');
  const [history, setHistory] = useState([]);
  const [forwardStack, setForwardStack] = useState([]);
  const [dragOver, setDragOver] = useState(false);
  const [pathInput, setPathInput] = useState(initialPath);
  const [addressBarFocused, setAddressBarFocused] = useState(false);
  const [columnWidths, setColumnWidths] = useState(() => loadRemoteColumnWidths());
  const [inlineStatus, setInlineStatus] = useState(null);
  const [contextMenu, setContextMenu] = useState(null);
  const [draggingEntryKey, setDraggingEntryKey] = useState('');
  const [dropActive, setDropActive] = useState(false);
  const [dropTargetPath, setDropTargetPath] = useState('');
  const [archiveBrowser, setArchiveBrowser] = useState(null);
  const [recheckModalState, setRecheckModalState] = useState({
    open: false,
    localPath: '',
    remotePath: '',
  });
  const [showRemoteUrlModal, setShowRemoteUrlModal] = useState(false);
  const [batchRenameState, setBatchRenameState] = useState({ open: false, files: [] });
  const [permissionsModalState, setPermissionsModalState] = useState({
    open: false,
    remotePath: '',
    entryName: '',
    isDir: false,
    permissions: null,
  });
  const rootRef = useRef(null);

  const currentPathRef = useRef(initialPath);
  const filterTimerRef = useRef(null);
  const inlineStatusTimerRef = useRef(0);
  const operationInFlightRef = useRef(new Set());
  const fileListViewportRef = useRef(null);
  const resizeStateRef = useRef(null);
  const addressInputRef = useRef(null);
  const contextMenuOwnerRef = useRef(`remote-${Math.random().toString(36).slice(2)}`);
  const lastSelectedEntryKeyRef = useRef(null);
  const directoryCacheRef = useRef(new Map());
  const loadRequestIdRef = useRef(0);
  const listingRef = useRef(false);
  const undoRef = useRef(null);
  const nextPollRef = useRef(0);
  const seenTokenRef = useRef(refreshToken);
  // Callbacks that must stay the same read what is shown from here. Two that are made anew at different times keep each
  // other's old versions alive in a chain, each with a whole listing.
  const shownRef = useRef({ transfers, visibleEntries: [], selectedEntries: [], selectedNames: new Set(), searchResults: null, history: [], forwardStack: [] });
  useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
      // A listing that still runs belongs to the server that was left.
      loadRequestIdRef.current += 1;
    };
  }, []);
  const dragEnterCountRef = useRef(0);

  const sftp = isSftp(protocol);
  const activeProfileId = useConnectionStore((state) => state.activeProfile?.id ?? null);

  const tableColumns = useMemo(
    () => `18px minmax(110px,1fr) minmax(64px,${columnWidths.size}px) ${typeColumn(columnWidths.type)} ${dateColumn(columnWidths.modified)}${sftp ? ` ${typeColumn(columnWidths.permissions, 440)}` : ''}`,
    [sftp, columnWidths.modified, columnWidths.permissions, columnWidths.size, columnWidths.type],
  );

  // Debounce the filter input — avoids re-sorting on every keystroke
  const handleFilterChange = useCallback((event) => {
    const value = event.target.value;
    setFilterText(value);
    if (filterTimerRef.current) clearTimeout(filterTimerRef.current);
    filterTimerRef.current = setTimeout(() => {
      setDebouncedFilter(value);
    }, 150);
  }, []);

  useEffect(() => {
    return () => {
      if (filterTimerRef.current) clearTimeout(filterTimerRef.current);
      if (inlineStatusTimerRef.current) clearTimeout(inlineStatusTimerRef.current);
    };
  }, []);

  // What is still being read of an archive that was left must not come up over what is shown then.
  const archiveRunRef = useRef(0);
  const closeArchiveBrowser = useCallback(() => {
    archiveRunRef.current += 1;
    setArchiveBrowser(null);
  }, []);

  useEffect(() => {
    if (!isConnected) closeArchiveBrowser();
  }, [closeArchiveBrowser, isConnected]);

  useEffect(() => {
    if (typeof window === 'undefined') return;
    window.localStorage.setItem(REMOTE_COLUMN_STORAGE_KEY, JSON.stringify(columnWidths));
  }, [columnWidths]);

  const appendLog = useCallback((message, type = 'info') => {
    onLog?.(message, type);
  }, [onLog]);

  const { searchResults, setSearchResults, searchSummary, isSearching, runSearch, stopSearch } = usePaneSearch({
    search: client.remote.search,
    pathRef: currentPathRef,
    scope: `${sessionId}:${isConnected}:${currentPath}`,
    query: searchQuery,
    label: 'Search',
    onLog: appendLog,
  });

  // Without its row nobody would see why files are missing.
  useEffect(() => {
    if (searchRow) return;
    clearTimeout(filterTimerRef.current);
    setFilterText('');
    setDebouncedFilter('');
    setSearchQuery('');
    setSearchResults(null);
    if (undoRef.current) undoRef.current.search = null;
  }, [searchRow, setSearchResults]);

  const pushInlineStatus = useCallback((message, tone = 'info') => {
    if (inlineStatusTimerRef.current) {
      clearTimeout(inlineStatusTimerRef.current);
      inlineStatusTimerRef.current = 0;
    }
    setInlineStatus({ message, tone });
    inlineStatusTimerRef.current = setTimeout(() => {
      setInlineStatus((current) => (current?.message === message ? null : current));
      inlineStatusTimerRef.current = 0;
    }, 2200);
  }, []);

  const openContextMenuAt = useCallback((x, y, entry = null) => {
    announceGlobalContextMenu(contextMenuOwnerRef.current);
    const position = clampFloatingPanelPosition(x, y, { width: 230, height: 390 });
    setContextMenu({ x: position.x, y: position.y, entry });
  }, []);

  const withOperationGuard = useCallback(async (operationType, operationPath, inProgressMessage, execute) => {
    const key = `${operationType}:${normalizeRemotePath(operationPath)}`;
    if (operationInFlightRef.current.has(key)) {
      pushInlineStatus(inProgressMessage, 'warn');
      appendLog(inProgressMessage, 'warn');
      return false;
    }
    operationInFlightRef.current.add(key);
    try {
      await execute();
      return true;
    } finally {
      operationInFlightRef.current.delete(key);
    }
  }, [appendLog, pushInlineStatus]);

  const notifyNavigate = useCallback((path) => {
    onNavigate?.(path);
  }, [onNavigate]);

  const resolveHoveredRemoteDropTarget = useCallback((target, clientX = null, clientY = null) => {
    let hovered = target?.closest?.('[data-remote-drop-target="true"]');
    if (!hovered && typeof document !== 'undefined' && Number.isFinite(clientX) && Number.isFinite(clientY)) {
      const el = document.elementFromPoint(clientX, clientY);
      hovered = el?.closest?.('[data-remote-drop-target="true"]');
    }
    if (!hovered) return currentPathRef.current || '/';
    const entryType = String(hovered.getAttribute('data-entry-type') || '').toLowerCase();
    const entryPath = normalizeRemotePath(hovered.getAttribute('data-entry-path') || currentPathRef.current || '/');
    return (entryType === 'dir' || entryType === 'd') ? entryPath : currentPathRef.current || '/';
  }, []);

  const rememberDirectory = useCallback((path, payload) => {
    const key = normalizeRemotePath(path);
    const cache = directoryCacheRef.current;
    cache.set(key, payload);
    if (cache.size > 64) {
      const oldestKey = cache.keys().next().value;
      if (oldestKey) cache.delete(oldestKey);
    }
  }, []);

  const loadEntries = useCallback(async (path, { pushHistory = true, clearSearch = false, silent = false, onMoved } = {}) => {
    // Work that ends after another server took this list's place must not move that one.
    if (!isConnected || !sessionId || unmountedRef.current) return null;
    const previousPath = currentPathRef.current;
    const requestedPath = normalizeRemotePath(path || currentPathRef.current || '/');
    if (requestedPath !== previousPath) closeArchiveBrowser();
    const requestId = loadRequestIdRef.current + 1;
    loadRequestIdRef.current = requestId;
    listingRef.current = true;
    const startedAt = Date.now();
    const cached = directoryCacheRef.current.get(requestedPath);
    // The way back and forward changes with what is shown, not with the answer: the next click may come before that.
    // When the folder cannot be read, all of it is as before, also when a refresh of it took over the question.
    const undo = (requestedPath === previousPath && undoRef.current) || {
      path: previousPath, listing: directoryCacheRef.current.get(previousPath), back: shownRef.current.history, forward: shownRef.current.forwardStack,
      search: shownRef.current.searchResults, selected: shownRef.current.selectedNames,
    };
    undoRef.current = undo;
    let moved = false;
    const move = () => {
      if (moved) return;
      moved = true;
      undo.moved = true;
      if (pushHistory) {
        setHistory((prev) => [...prev, previousPath]);
        setForwardStack([]);
      }
      onMoved?.();
    };
    let clear = clearSearch;
    const clearOnce = () => {
      if (clear) setSearchResults(null);
      clear = false;
    };
    if (cached) {
      const cachedPath = cached.realPath || requestedPath;
      setEntries((prev) => (entriesEqual(prev, cached.list) ? prev : (cached.list || [])));
      setCurrentPath(cachedPath);
      currentPathRef.current = cachedPath;
      if (requestedPath !== previousPath) {
        setSelectedNames(new Set());
      }
      clearOnce();
      if (cachedPath !== previousPath) move();
      notifyNavigate(cachedPath);
    } else if (requestedPath !== previousPath && String(path).startsWith('/')) {
      // Where `~` is, only the answer says: until then the list stays in its folder.
      setEntries([]);
      setCurrentPath(requestedPath);
      currentPathRef.current = requestedPath;
      setSelectedNames(new Set());
      clearOnce();
      move();
      // An upload that is started before the answer goes into the folder that is shown.
      notifyNavigate(requestedPath);
    }
    // Only show the skeleton / spinner loader for visible user-initiated navigations.
    if (!silent) {
      setLoadingEntries(!cached);
      if (cached) {
        setBackgroundRefreshing(true);
      }
    }
    try {
      const asked = client.remote.list(path);
      if (runningListRef) runningListRef.current = { path: requestedPath, asked };
      const payload = await asked;
      if (requestId !== loadRequestIdRef.current) return null;
      const nextPath = payload.realPath || path || '/';
      const nextEntries = payload.list || [];
      rememberDirectory(nextPath, payload);
      onListed?.(nextPath, nextEntries);
      setListError('');
      setEntries((prev) => (entriesEqual(prev, nextEntries) ? prev : nextEntries));
      // What was selected since the folder is on screen stays, also when it came from the cache first.
      const isNavigation = nextPath !== currentPathRef.current;
      setCurrentPath(nextPath);
      currentPathRef.current = nextPath;
      if (isNavigation) {
        setSelectedNames(new Set());
        closeArchiveBrowser();
      } else {
        setSelectedNames((prev) => {
          // Search results come from the folders below, too.
          if (!prev.size || (shownRef.current.searchResults && !clear)) return prev;
          const listed = new Set(nextEntries.map((entry) => entrySelectionKey(entry, nextPath)));
          const updated = new Set([...prev].filter((key) => listed.has(key)));
          return updated.size === prev.size ? prev : updated;
        });
      }
      clearOnce();
      if (nextPath !== previousPath) move();
      notifyNavigate(nextPath);
      return true;
    } catch (error) {
      if (requestId !== loadRequestIdRef.current) return null;
      if (!silent || undo.moved) {
        appendLog(`Failed to list ${requestedPath}: ${formatAppError(error)}`, 'error');
        if (undo.listing && requestedPath !== undo.path) {
          // Back to the folder that can be read: an upload must not go to one place from here and to another from there.
          setEntries(undo.listing.list || []);
          setCurrentPath(undo.path);
          currentPathRef.current = undo.path;
          directoryCacheRef.current.delete(requestedPath);
          if (undo.moved) {
            setSelectedNames(undo.selected);
            setSearchResults((newer) => newer ?? undo.search);
            setHistory(undo.back);
            setForwardStack(undo.forward);
          }
          notifyNavigate(undo.path);
          pushInlineStatus(`Could not open ${requestedPath}: ${formatAppError(error)}`, 'error', 8000);
        } else {
          pushInlineStatus('Failed to read folder', 'error');
          setListError(formatAppError(error));
        }
      }
      return false;
    } finally {
      if (requestId === loadRequestIdRef.current) {
        listingRef.current = false;
        undoRef.current = null;
        if (runningListRef) runningListRef.current = null;
        // Reading takes a tenth of the time at most: a folder that takes 2 s is read every 20 s.
        nextPollRef.current = Date.now() + (Date.now() - startedAt) * 10;
        setLoadingEntries(false);
        setBackgroundRefreshing(false);
      }
    }
  }, [appendLog, client.remote, closeArchiveBrowser, isConnected, notifyNavigate, onListed, pushInlineStatus, rememberDirectory, runningListRef, sessionId, setSearchResults]);

  const queueDownloads = useCallback(async (targets, basePath = currentPathRef.current) => {
    if (!targets.length) return;
    try {
      const remotePaths = targets.map((entry) => resolveEntryRemotePath(entry, basePath));
      const fallbackFolder = String(downloadTargetPath || '');
      const folder = fallbackFolder || await client.native.pickDownloadFolder();
      if (!folder) return;

      const duplicateRemotePaths = [];
      const enqueueRemotePaths = [];
      for (const remotePathValue of remotePaths) {
        const duplicate = resolveDownloadDuplicate(shownRef.current.transfers, profileId, remotePathValue, folder);
        if (duplicate) duplicateRemotePaths.push(remotePathValue);
        else enqueueRemotePaths.push(remotePathValue);
      }

      if (duplicateRemotePaths.length) {
        pushInlineStatus('Already downloading', 'warn');
        appendLog(`Already downloading: ${duplicateRemotePaths.length} item(s).`, 'warn');
      }

      if (!enqueueRemotePaths.length) return;

      let inFlightDuplicateCount = 0;
      const reservedDownloadKeys = [];
      const readyRemotePaths = [];
      for (const remotePathValue of enqueueRemotePaths) {
        const opKey = downloadOperationKey(remotePathValue, folder);
        if (operationInFlightRef.current.has(opKey)) {
          inFlightDuplicateCount += 1;
          continue;
        }
        operationInFlightRef.current.add(opKey);
        reservedDownloadKeys.push(opKey);
        readyRemotePaths.push(remotePathValue);
      }

      if (inFlightDuplicateCount > 0) {
        pushInlineStatus('Download in progress', 'warn');
        appendLog(`Download in progress: ${inFlightDuplicateCount} item(s).`, 'warn');
      }
      if (!readyRemotePaths.length) return;

      try {
        const hasDirectories = targets.some((e) => getEntryType(e) === 'dir');
        const created = await client.transfer.enqueueDownloadBatch(readyRemotePaths, folder, { filesOnly: !hasDirectories, profileId });
        if (!created.length) {
          appendLog('Nothing needed to transfer. Empty folders were created locally if any were selected.', 'warn');
          return;
        }
        onTransferItemsCreated?.(created);
        appendLog(`Queued ${created.length} download(s) to ${folder}.`, 'ok');
        Promise.resolve(onTransfersChanged?.()).catch(() => {});
      } finally {
        reservedDownloadKeys.forEach((key) => operationInFlightRef.current.delete(key));
      }
    } catch (error) {
      appendLog(`Download queue failed: ${formatAppError(error)}`, 'error');
    }
  }, [appendLog, client, downloadTargetPath, onTransferItemsCreated, onTransfersChanged, profileId, pushInlineStatus]);

  const queueRemoteCopySameServer = useCallback(async (targets) => {
    if (!targets.length) return;
    try {
      const dest = await dialogs.prompt({
        title: 'Copy on this server',
        message: 'Copies the selected items into this folder on the same server (full path).',
        inputLabel: 'Destination folder',
        initialValue: currentPathRef.current || '/',
        placeholder: '/var/www/backup',
        confirmLabel: 'Queue copy',
        cancelLabel: 'Cancel',
        requireValue: true,
      });
      if (!dest) return;
      const remotePaths = targets.map((entry) => resolveEntryRemotePath(entry, currentPathRef.current));
      const created = await client.transfer.enqueueRemoteCopy(remotePaths, dest.trim());
      if (!created.length) {
        appendLog('Nothing new was queued (duplicates may have been skipped).', 'warn');
        return;
      }
      onTransferItemsCreated?.(created);
      appendLog(`Queued ${created.length} on-server copy job(s).`, 'ok');
      Promise.resolve(onTransfersChanged?.()).catch(() => {});
    } catch (error) {
      appendLog(`On-server copy failed: ${formatAppError(error)}`, 'error');
    }
  }, [appendLog, client, dialogs, onTransferItemsCreated, onTransfersChanged]);

  const queueRemoteRelay = useCallback(async (targets) => {
    if (!targets.length) return;
    if (!relayProfileId) {
      appendLog('Connect a relay target in the sidebar first.', 'warn');
      return;
    }
    try {
      const dest = await dialogs.prompt({
        title: 'Copy to relay server',
        message: relayHostLabel
          ? `Copy selected items to folder on relay ${relayHostLabel} (absolute path on that server).`
          : 'Copies the selected items into this folder on the other server (full path).',
        inputLabel: 'Destination folder on relay',
        initialValue: '/',
        placeholder: '/home/user/incoming',
        confirmLabel: 'Queue relay',
        cancelLabel: 'Cancel',
        requireValue: true,
      });
      if (!dest) return;
      const remotePaths = targets.map((entry) => resolveEntryRemotePath(entry, currentPathRef.current));
      const created = await client.transfer.enqueueRemoteRelay(remotePaths, dest.trim(), relayProfileId);
      if (!created.length) {
        appendLog('Nothing new was queued (duplicates may have been skipped).', 'warn');
        return;
      }
      onTransferItemsCreated?.(created);
      appendLog(`Queued ${created.length} cross-server relay job(s).`, 'ok');
      Promise.resolve(onTransfersChanged?.()).catch(() => {});
    } catch (error) {
      appendLog(`Relay copy failed: ${formatAppError(error)}`, 'error');
    }
  }, [appendLog, client, dialogs, onTransferItemsCreated, onTransfersChanged, relayHostLabel, relayProfileId]);

  const queueDownloadZip = useCallback(async (targets) => {
    if (!targets.length) return;
    try {
      // Same destination as a plain download: the local pane's folder; the OS picker only when there is none.
      const folder = String(downloadTargetPath || '') || await client.native.pickDownloadFolder();
      if (!folder) return;

      const rawDirName = currentPathRef.current === '/'
        ? ''
        : (currentPathRef.current.split('/').filter(Boolean).pop() || '');
      // Sanitize: strip non-word chars, collapse runs, fallback to generic name
      const sanitized = rawDirName.replace(/[^\w.-]/g, '-').replace(/-{2,}/g, '-').replace(/^-|-$/g, '');
      const defaultBaseName = sanitized || 'firesend-download';
      const archiveName = await dialogs.prompt({
        title: 'Download as ZIP',
        message: `Save the selected remote items into one compressed ZIP archive in ${folder}.`,
        inputLabel: 'Archive name',
        initialValue: `${defaultBaseName}.zip`,
        placeholder: 'download.zip',
        confirmLabel: 'Download ZIP',
        cancelLabel: 'Cancel',
        requireValue: true,
      });
      if (!archiveName) return;

      // Ensure .zip extension and clean whitespace
      const cleanName = archiveName.trim().replace(/\.zip$/i, '') + '.zip';
      const remotePaths = targets.map((entry) => resolveEntryRemotePath(entry, currentPathRef.current));
      const created = await client.transfer.enqueueDownloadZip(remotePaths, folder, cleanName);
      if (!created) {
        appendLog('Nothing new was queued for ZIP download.', 'warn');
        return;
      }
      onTransferItemsCreated?.(created);
      appendLog(`Queued ZIP download for ${targets.length} item(s).`, 'ok');
      Promise.resolve(onTransfersChanged?.()).catch(() => {});
    } catch (error) {
      appendLog(`ZIP download failed: ${formatAppError(error)}`, 'error');
    }
  }, [appendLog, client, dialogs, downloadTargetPath, onTransferItemsCreated, onTransfersChanged]);

  // Null: the user kept the files that are already there.
  const runArchiveCall = useCallback(async (run) => {
    const done = await askBeforeReplacing(dialogs, run);
    if (!done) appendLog('Nothing was changed.', 'info');
    else if (done.skipped?.length) appendLog(leftOutText(done.skipped), 'warn');
    return done;
  }, [appendLog, dialogs]);

  const downloadAsArchive = useCallback(async (targets) => {
    if (!targets.length) return;
    try {
      const folder = String(downloadTargetPath || '') || await client.native.pickDownloadFolder();
      if (!folder) return;

      const currentDir = normalizeRemotePath(currentPathRef.current || '/');
      const defaultBaseName = (currentDir === '/' ? 'firesend-download' : (currentDir.split('/').filter(Boolean).pop() || 'firesend-download'))
        .replace(/[^\w.-]/g, '-')
        .replace(/-{2,}/g, '-')
        .replace(/^-|-$/g, '');
      const archiveInput = await dialogs.prompt({
        title: 'Download as archive',
        message: 'Packs the selected items into one archive in this server folder and downloads it. The archive stays on the server until you delete it. Name it .zip, .7z, .tar, .tar.gz, .tar.bz2, .tar.xz or .tar.zst.',
        inputLabel: 'Archive name',
        initialValue: `${defaultBaseName || 'firesend-download'}.zip`,
        placeholder: 'download.zip',
        confirmLabel: 'Create and download',
        cancelLabel: 'Cancel',
        requireValue: true,
      });
      if (!archiveInput) return;

      const rawArchiveName = archiveInput.trim();
      const archiveName = archiveKindFromName(rawArchiveName) ? rawArchiveName : `${rawArchiveName}.zip`;
      const archivePath = joinRemotePath(currentDir, archiveName);
      const sourcePaths = targets
        .map((entry) => resolveEntryRemotePath(entry, currentPathRef.current))
        .filter(Boolean);

      const archive = await runArchiveCall((overwrite) => client.archive.create({
        source: 'remote',
        sourcePaths,
        destinationSource: 'remote',
        archivePath,
        profileId,
        overwrite,
      }));
      if (!archive) return;
      const created = await client.transfer.enqueueDownloadBatch([archivePath], folder, { profileId });
      if (!created.length) {
        appendLog('The archive was created, but nothing new was queued for download.', 'warn');
      } else {
        onTransferItemsCreated?.(created);
        appendLog(`Queued archive download for ${archiveName}.`, 'ok');
        appendLog(`Archive retained at ${archivePath} until you delete it.`, 'info');
        Promise.resolve(onTransfersChanged?.()).catch(() => {});
      }
      await loadEntries(currentPathRef.current, { pushHistory: false });
    } catch (error) {
      const message = formatAppError(error);
      appendLog(`Archive download failed: ${message}`, 'error');
    }
  }, [appendLog, client, dialogs, downloadTargetPath, loadEntries, onTransferItemsCreated, onTransfersChanged, profileId, runArchiveCall]);

  const compressToArchive = useCallback(async (targets) => {
    if (!targets.length) return;
    const currentDir = normalizeRemotePath(currentPathRef.current || '/');
    const defaultBaseName = (currentDir === '/' ? 'archive' : (currentDir.split('/').filter(Boolean).pop() || 'archive'))
      .replace(/[^\w.-]/g, '-')
      .replace(/-{2,}/g, '-')
      .replace(/^-|-$/g, '');
    const archiveInput = await dialogs.prompt({
      title: 'Compress to archive',
      message: 'Packs the selected items into one archive in this server folder. Name it .zip, .7z, .tar, .tar.gz, .tar.bz2, .tar.xz or .tar.zst.',
      inputLabel: 'Archive name',
      initialValue: `${defaultBaseName || 'archive'}.zip`,
      placeholder: 'archive.zip',
      confirmLabel: 'Compress',
      cancelLabel: 'Cancel',
      requireValue: true,
    });
    if (!archiveInput) return;

    const rawArchiveName = archiveInput.trim();
    const archiveName = archiveKindFromName(rawArchiveName) ? rawArchiveName : `${rawArchiveName}.zip`;
    const archivePath = joinRemotePath(currentDir, archiveName);
    const sourcePaths = targets
      .map((entry) => resolveEntryRemotePath(entry, currentPathRef.current))
      .filter(Boolean);

    try {
      const archive = await runArchiveCall((overwrite) => client.archive.create({
        source: 'remote',
        sourcePaths,
        destinationSource: 'remote',
        archivePath,
        profileId,
        overwrite,
      }));
      if (!archive) return;
      appendLog(`Created archive ${archivePath}`, 'ok');
      await loadEntries(currentPathRef.current, { pushHistory: false });
    } catch (error) {
      const message = formatAppError(error);
      appendLog(`Archive creation failed: ${message}`, 'error');
    }
  }, [appendLog, client, dialogs, loadEntries, profileId, runArchiveCall]);

  const extractArchives = useCallback(async (targets) => {
    if (!targets.length) return;
    let extractedCount = 0;
    for (const target of targets) {
      if (getEntryType(target) !== 'file') {
        appendLog(`Skipped ${target.name}: only files can be extracted.`, 'warn');
        continue;
      }
      const kind = archiveKindFromName(target.name);
      if (!kind) {
        appendLog(`Skipped ${target.name}: unsupported archive type.`, 'warn');
        continue;
      }
      const archivePath = resolveEntryRemotePath(target, currentPathRef.current);
      const archiveParent = remoteParentPath(archivePath);
      const archiveName = remoteNameFromPath(archivePath) || target.name;
      try {
        const extracted = await runArchiveCall((overwrite) => client.archive.extract({
          source: 'remote',
          path: archivePath,
          profileId,
          entries: [],
          destinationSource: 'remote',
          destination: archiveParent,
          overwrite,
        }));
        if (!extracted) continue;
        appendLog(`Extracted ${archiveName} in ${archiveParent}`, 'ok');
        extractedCount += 1;
      } catch (error) {
        const message = formatAppError(error);
        appendLog(`Extract failed for ${archiveName}: ${message}`, 'error');
      }
    }
    if (extractedCount > 0) {
      await loadEntries(currentPathRef.current, { pushHistory: false });
    }
  }, [appendLog, client, loadEntries, profileId, runArchiveCall]);

  useEffect(() => {
    let cancelled = false;

    const initialize = async () => {
      setCurrentPath(initialPath);
      currentPathRef.current = initialPath;
      setEntries([]);
      setSelectedNames(new Set());
      setFilterText('');
      setDebouncedFilter('');
      setSearchQuery('');
      setSearchResults(null);
      setHistory([]);
      setForwardStack([]);

      if (!cancelled) {
        await loadEntries(initialPath, { pushHistory: false });
      }
    };

    initialize().catch(() => {});

    return () => {
      cancelled = true;
    };
  }, [client, initialPath, loadEntries, sessionId, setSearchResults]);

  useEffect(() => {
    // A list that has just appeared reads its folder anyway.
    if (!sessionId || refreshToken === seenTokenRef.current) return undefined;
    // Upload/copy completed → show the new file immediately.
    // Keep token-driven refreshes quiet to avoid visible table flashing on slower links/VPN.
    // Never over a listing that still runs: a slow one would never be shown.
    let timer = 0;
    const refreshNow = () => {
      timer = listingRef.current ? setTimeout(refreshNow, 300) : 0;
      if (timer) return;
      seenTokenRef.current = refreshToken;
      loadEntries(currentPathRef.current, { pushHistory: false, silent: true }).catch(() => {});
    };
    refreshNow();
    return () => clearTimeout(timer);
  }, [activeProfileId, loadEntries, refreshToken, sessionId]);

  // A folder's size was asked for while its files were still coming: again once nothing more has arrived for a while.
  useEffect(() => {
    if (refreshToken === 0) return undefined;
    const timer = setTimeout(() => setSizesRefresh((count) => count + 1), SIZES_AFTER_MS);
    return () => clearTimeout(timer);
  }, [refreshToken]);

  useEffect(() => {
    if (!sessionId) return undefined;
    let unlisten = null;
    let disposed = false;

    let unlistenMcp = null;

    // One refresh for many changes, and none while a listing runs: a slow one would never be shown.
    let refreshTimer = 0;
    const refreshNow = () => {
      refreshTimer = listingRef.current ? setTimeout(refreshNow, 300) : 0;
      if (refreshTimer) return;
      loadEntries(currentPathRef.current, { pushHistory: false, silent: true }).catch(() => {});
    };

    const handleDirectoryChange = (event) => {
      const payload = event?.payload || {};
      const targetProfileId = payload?.profile_id || payload?.profileId;
      if (targetProfileId && activeProfileId && targetProfileId !== activeProfileId) {
        return;
      }
      const under = (path, root) => `${path}/`.startsWith(root.endsWith('/') ? root : `${root}/`);
      const [changed, shown] = [payload.path || '', currentPathRef.current];
      if (changed.startsWith('/') && shown.startsWith('/') && !under(shown, changed) && !under(changed, shown)) return;
      if (!refreshTimer) refreshTimer = setTimeout(refreshNow, 300);
    };

    listen('remote:directory-changed', handleDirectoryChange)
      .then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlisten = dispose;
      })
      .catch(() => {});

    listen('mcp:filesystem-mutated', handleDirectoryChange)
      .then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlistenMcp = dispose;
      })
      .catch(() => {});

    return () => {
      disposed = true;
      clearTimeout(refreshTimer);
      if (typeof unlisten === 'function') unlisten();
      if (typeof unlistenMcp === 'function') unlistenMcp();
    };
  }, [activeProfileId, loadEntries, sessionId]);

  useEffect(() => {
    if (!isConnected || !sessionId || typeof window === 'undefined') return undefined;
    let cancelled = false;

    const performSilentRefresh = () => {
      if (cancelled) return;
      if (outOfSight()) return;
      // Do not run background polling if user is actively selecting items or has context menu open
      if (shownRef.current.selectedEntries.length > 0 || contextMenu) return;
      // A slow listing would never be shown if every refresh overtook it.
      if (listingRef.current) return;
      loadEntries(currentPathRef.current, { pushHistory: false, silent: true }).catch(() => {});
    };

    // 10s idle background polling loop when connected
    const timer = window.setInterval(() => { if (Date.now() >= nextPollRef.current) performSilentRefresh(); }, 10000);

    // Instant refresh when switching windows back into FireSend
    const handleFocus = () => {
      performSilentRefresh();
    };

    // Instant refresh when tab becomes visible
    const handleVisibility = () => {
      performSilentRefresh();
    };

    window.addEventListener('focus', handleFocus);
    document.addEventListener('visibilitychange', handleVisibility);

    return () => {
      cancelled = true;
      window.clearInterval(timer);
      window.removeEventListener('focus', handleFocus);
      document.removeEventListener('visibilitychange', handleVisibility);
    };
  }, [activeProfileId, contextMenu, isConnected, loadEntries, sessionId]);

  useEffect(() => {
    if (!externalPath || !sessionId || !isConnected) return;
    if (currentPathRef.current === externalPath) return;
    loadEntries(externalPath, { pushHistory: false, clearSearch: true }).catch(() => {});
  }, [externalPath, isConnected, loadEntries, sessionId]);

  useEffect(() => {
    const closeMenu = (event) => {
      if (event?.button === 2) return;
      if (event?.target?.closest?.('.fs-context-menu')) return;
      setContextMenu(null);
    };
    const onEscape = (event) => {
      if (event.key === 'Escape') setContextMenu(null);
    };
    const onGlobalContextMenu = (event) => {
      if (event?.detail?.ownerId !== contextMenuOwnerRef.current) {
        setContextMenu(null);
      }
    };
    window.addEventListener('pointerdown', closeMenu, true);
    window.addEventListener('keydown', onEscape);
    window.addEventListener(GLOBAL_CONTEXT_MENU_EVENT, onGlobalContextMenu);
    return () => {
      window.removeEventListener('pointerdown', closeMenu, true);
      window.removeEventListener('keydown', onEscape);
      window.removeEventListener(GLOBAL_CONTEXT_MENU_EVENT, onGlobalContextMenu);
    };
  }, []);

  useEffect(() => {
    setPathInput(currentPath || '/');
  }, [currentPath]);

  const visibleEntries = useMemo(() => {
    const source = searchResults ?? entries;
    const query = debouncedFilter.trim().toLowerCase();
    const filtered = source.filter((entry) => {
      if (!showHidden && entry.isHidden) return false;
      if (!query) return true;
      return String(entry.name || '').toLowerCase().includes(query);
    });
    return sortedEntries(filtered, sortKey, sortDirection);
  }, [entries, debouncedFilter, searchResults, showHidden, sortDirection, sortKey]);

  // PERF: @tanstack/react-virtual — replaces react-window.
  // Always virtualizes; has near-zero overhead for small lists and handles 50k+ entries smoothly.
  // overscan: 10 keeps rows pre-rendered above/below the viewport for fast scrolling.
  const rowVirtualizer = useVirtualizer({
    count: visibleEntries.length,
    getScrollElement: () => fileListViewportRef.current,
    estimateSize: () => document.documentElement.dataset.density === 'compact' ? 24 : 28,
    overscan: 10,
    getItemKey: (index) => entrySelectionKey(visibleEntries[index], currentPathRef.current),
  });

  const renderedRows = rowVirtualizer.getVirtualItems();
  const firstRow = renderedRows[0]?.index ?? 0;
  const lastRow = renderedRows[renderedRows.length - 1]?.index ?? -1;
  const renderedEntries = useMemo(() => visibleEntries.slice(firstRow, lastRow + 1), [firstRow, lastRow, visibleEntries]);

  const fetchRemoteDirSize = useCallback((path) => client.remote.dirSize(path), [client.remote]);
  const isRemoteDir = useCallback((entry) => getEntryType(entry) === 'dir', []);
  const getRemoteEntryPath = useCallback((entry) => resolveEntryRemotePath(entry, currentPathRef.current), []);

  const {
    directorySizes,
    directorySizesTruncated,
  } = useDirectorySizes({
    entries: renderedEntries,
    currentDirectoryKey: currentPath,
    fetchDirSize: fetchRemoteDirSize,
    getPath: getRemoteEntryPath,
    isDir: isRemoteDir,
    enabled: isConnected && folderSizes,
    mutationKey: sizesRefresh,
  });

  const selectedEntries = useMemo(() => {
    if (selectedNames.size === 0 || archiveBrowser) return []; // inside an archive the list behind it is out of sight
    const source = visibleEntries; // never act on a file that is not on screen
    if (source.length === 0) return [];

    if (selectedNames.size <= 5 && source.length > 100) {
      const found = [];
      for (const entry of source) {
        const key = entrySelectionKey(entry, currentPathRef.current);
        if (selectedNames.has(key)) {
          found.push(entry);
          if (found.length === selectedNames.size) break;
        }
      }
      return found;
    }

    const map = new Map(source.map((entry) => [entrySelectionKey(entry, currentPathRef.current), entry]));
    return [...selectedNames].map((entryKey) => map.get(entryKey)).filter(Boolean);
  }, [archiveBrowser, selectedNames, visibleEntries]);
  useEffect(() => {
    shownRef.current = { transfers, visibleEntries, selectedEntries, selectedNames, searchResults, history, forwardStack };
  }, [forwardStack, history, searchResults, selectedEntries, selectedNames, transfers, visibleEntries]);

  useEffect(() => {
    onSelectionStatsChange?.({
      selected: selectedEntries.length,
      total: visibleEntries.length,
    });
  }, [onSelectionStatsChange, selectedEntries.length, visibleEntries.length]);

  const startColumnResize = (column, event) => {
    event.preventDefault();
    event.stopPropagation();
    resizeStateRef.current = {
      column,
      startX: event.clientX,
      startWidth: columnWidths[column],
    };
    const handlePointerMove = (moveEvent) => {
      const state = resizeStateRef.current;
      if (!state || state.column !== column) return;
      const delta = moveEvent.clientX - state.startX;
      setColumnWidths((current) => ({
        ...current,
        [column]: clampColumnWidth(column, state.startWidth + delta),
      }));
    };
    const handlePointerUp = () => {
      resizeStateRef.current = null;
      window.removeEventListener('pointermove', handlePointerMove);
      window.removeEventListener('pointerup', handlePointerUp);
    };
    window.addEventListener('pointermove', handlePointerMove);
    window.addEventListener('pointerup', handlePointerUp);
  };

  const openArchiveInBrowser = useCallback(async (entry) => {
    const archivePath = resolveEntryRemotePath(entry, currentPathRef.current);
    const archiveName = remoteNameFromPath(archivePath) || entry?.name || 'archive';
    const archiveKind = archiveKindFromName(archiveName);
    if (!archiveKind) {
      pushInlineStatus('Archive browsing is unavailable for this format.', 'warn');
      appendLog(`Cannot browse ${archiveName}: unsupported archive format for listing.`, 'warn');
      return;
    }

    archiveRunRef.current += 1;
    const run = archiveRunRef.current;
    setArchiveBrowser({
      archivePath,
      archiveName,
      archiveKind,
      currentFolder: '',
      index: { dirs: [''], files: [] },
      loading: true,
      error: '',
    });

    try {
      const payload = await client.archive.open('remote', archivePath, profileId);
      if (run !== archiveRunRef.current) return;
      if (payload?.unsupported) {
        const message = payload.message || 'This archive format is not supported.';
        setArchiveBrowser({
          archivePath,
          archiveName,
          archiveKind,
          currentFolder: '',
          index: { dirs: [''], files: [] },
          loading: false,
          error: message,
        });
        appendLog(`Cannot browse ${archiveName}: ${message}`, 'warn');
        return;
      }
      const index = buildArchiveIndexFromEntries(payload?.entries || []);
      const totalItems = Math.max(index.dirs.length - 1, 0) + index.files.length;
      setArchiveBrowser({
        archivePath,
        archiveName,
        archiveKind: payload?.archiveKind || archiveKind,
        currentFolder: '',
        index,
        loading: false,
        error: '',
      });
      appendLog(`Opened archive ${archiveName} (${totalItems} item(s)).`, 'ok');
    } catch (error) {
      if (run !== archiveRunRef.current) return;
      const message = formatAppError(error);
      setArchiveBrowser({
        archivePath,
        archiveName,
        archiveKind,
        currentFolder: '',
        index: { dirs: [''], files: [] },
        loading: false,
        error: message,
      });
      appendLog(`Archive browse failed for ${archiveName}: ${message}`, 'error');
    }
  }, [appendLog, client, profileId, pushInlineStatus]);

  const openEntryInEditor = useCallback(async (entry, newWindow = false) => {
    const path = resolveEntryRemotePath(entry, currentPathRef.current);
    if (getEntryType(entry) !== 'file') {
      pushInlineStatus('Viewer is only available for files.', 'warn');
      appendLog(`Cannot open ${entry.name}: folders are not directly viewable.`, 'warn');
      return;
    }
    await onOpenFile?.({
      ...entry,
      remotePath: path,
      currentPath: currentPathRef.current,
    }, { newWindow });
  }, [appendLog, onOpenFile, pushInlineStatus]);

  /** `open`: chosen in the menu, whatever a double-click does. */
  const handleEntryDoubleClick = useCallback(async (entry, { ctrlKey = false, open = false } = {}) => {
    setContextMenu(null);
    const path = resolveEntryRemotePath(entry, currentPathRef.current);
    if (getEntryType(entry) === 'dir') {
      await loadEntries(path, { clearSearch: true });
      return;
    }
    if (doubleClick === 'transfer' && !ctrlKey && !open) {
      await queueDownloads([entry]);
      return;
    }
    if (isArchiveEntry(entry)) {
      if (!sftp) return;
      const key = entrySelectionKey(entry, currentPathRef.current);
      setSelectedNames(new Set([key]));
      // Double-click browses the archive contents inline. The context menu
      // still offers Browse/Extract for secondary entry points.
      await openArchiveInBrowser(entry);
      return;
    }
    await openEntryInEditor(entry, ctrlKey);
  }, [sftp, doubleClick, loadEntries, openArchiveInBrowser, openEntryInEditor, queueDownloads]);

  const ensureRemoteDirectory = useCallback(async (path) => {
    const normalized = normalizeRemotePath(path);
    if (normalized === '/') return;
    const parent = remoteParentPath(normalized);
    const name = remoteNameFromPath(normalized);
    if (!name) return;
    await client.remote.mkdir(parent, name);
  }, [client]);

  const ensureRemoteParentDirectories = useCallback(async (targetPath) => {
    const parent = remoteParentPath(targetPath);
    if (parent === '/') return;
    const segments = parent.split('/').filter(Boolean);
    let cursor = '/';
    for (const segment of segments) {
      const next = cursor === '/' ? `/${segment}` : `${cursor}/${segment}`;
      try {
        await client.remote.stat(next);
      } catch {
        await ensureRemoteDirectory(next);
      }
      cursor = next;
    }
  }, [client, ensureRemoteDirectory]);

  const createMissingRemotePath = useCallback(async (targetPath) => {
    const normalized = normalizeRemotePath(targetPath);
    const createFolder = await dialogs.confirm({
      title: 'Path not found',
      message: `${normalized} does not exist. Create it as a folder?`,
      confirmLabel: 'Create folder',
      cancelLabel: 'More options',
    });
    if (createFolder) {
      await ensureRemoteParentDirectories(normalized);
      await ensureRemoteDirectory(normalized);
      appendLog(`Created folder ${normalized}`, 'ok');
      return { created: true, kind: 'dir' };
    }

    const createFile = await dialogs.confirm({
      title: 'Create file instead?',
      message: `Create ${normalized} as an empty file? Parent folders will be created.`,
      confirmLabel: 'Create file',
      cancelLabel: 'Cancel',
    });
    if (!createFile) return { created: false };

    await ensureRemoteParentDirectories(normalized);
    await client.remote.write(normalized, '');
    appendLog(`Created file ${normalized}`, 'ok');
    return { created: true, kind: 'file' };
  }, [appendLog, client, dialogs, ensureRemoteDirectory, ensureRemoteParentDirectories]);

  const navigateToPathInput = async () => {
    const targetPath = normalizeRemotePath(pathInput.trim());
    const opened = await loadEntries(targetPath, { clearSearch: true });
    // `null`: another folder or server was chosen meanwhile.
    if (opened !== false) return;
    // A refused folder, a file and a slow server are not "missing"; the list shows their error.
    const missing = await client.remote.stat(targetPath).then(() => false, (error) => /no such file|SFTP\(2\)/i.test(formatAppError(error)));
    if (!missing || unmountedRef.current) return;
    try {
      const result = await createMissingRemotePath(targetPath);
      if (result.created && result.kind === 'dir') {
        await loadEntries(targetPath, { pushHistory: false, clearSearch: true });
      } else if (result.created) {
        await loadEntries(remoteParentPath(targetPath), { pushHistory: false, clearSearch: true });
      }
    } catch (error) {
      appendLog(`Could not create ${targetPath}: ${formatAppError(error)}`, 'error');
    }
  };

  const goAlong = async (stack, setStack, setOther) => {
    const leavingPath = currentPathRef.current;
    // The folder that is shown can be on the way already: the tree leads there without a step of its own.
    const at = stack.findLastIndex((path) => path !== leavingPath);
    const nextPath = stack[at];
    if (!nextPath) {
      setStack([]);
      return;
    }
    await loadEntries(nextPath, {
      pushHistory: false,
      clearSearch: true,
      onMoved: () => {
        setStack(stack.slice(0, at));
        setOther((prev) => [...prev, leavingPath]);
      },
    });
  };
  const handleBack = () => goAlong(history, setHistory, setForwardStack);
  const handleForward = () => goAlong(forwardStack, setForwardStack, setHistory);

  const handleUp = async () => {
    if (currentPathRef.current === '/') return;
    await loadEntries(parentPath(currentPathRef.current), { clearSearch: true });
  };

  const queueUploadPaths = useCallback(async (localPaths, originLabel = 'upload', explicitTargetPath = null) => {
    const uniquePaths = [...new Set((localPaths || []).map((path) => stripWindowsVerbatimPrefix(path)).filter(Boolean))];
    if (!uniquePaths.length) return;
    const targetBasePath = normalizeRemotePath(explicitTargetPath || currentPathRef.current || '/');

    let queuedDuplicateCount = 0;
    let runningDuplicateCount = 0;
    const readyPaths = [];
    const reservedOperationKeys = [];

    for (const localPath of uniquePaths) {
      const fileName = fileNameFromLocalPath(localPath);
      if (!fileName) continue;

      const remoteTargetPath = joinRemotePath(targetBasePath, fileName);
      const duplicate = resolveUploadDuplicate(shownRef.current.transfers, profileId, localPath, remoteTargetPath);
      if (duplicate) {
        if (isRunningUploadStatus(duplicate.status)) runningDuplicateCount += 1;
        else if (isQueuedUploadStatus(duplicate.status)) queuedDuplicateCount += 1;
        else runningDuplicateCount += 1;
        continue;
      }

      const opKey = uploadOperationKey(localPath, remoteTargetPath);
      if (operationInFlightRef.current.has(opKey)) {
        runningDuplicateCount += 1;
        continue;
      }

      operationInFlightRef.current.add(opKey);
      reservedOperationKeys.push(opKey);
      readyPaths.push(localPath);
    }

    if (queuedDuplicateCount > 0) {
      pushInlineStatus('Already in queue', 'warn');
      appendLog(`Already in queue: ${queuedDuplicateCount} item(s).`, 'warn');
    }
    if (runningDuplicateCount > 0) {
      pushInlineStatus('Upload in progress', 'warn');
      appendLog(`Upload in progress: ${runningDuplicateCount} item(s).`, 'warn');
    }
    if (!readyPaths.length) return;

    try {
      const created = onQueueUpload
        ? await onQueueUpload(readyPaths, targetBasePath)
        : await client.transfer.enqueueUpload(readyPaths, targetBasePath, { profileId });
      if (!created?.length) {
        appendLog(`No upload was queued from ${originLabel}.`, 'warn');
        return;
      }
      if (!onQueueUpload) {
        onTransferItemsCreated?.(created);
      }
      appendLog(`Queued ${created.length} upload(s) from ${originLabel} to ${targetBasePath}.`, 'ok');
      Promise.resolve(onTransfersChanged?.()).catch(() => {});
    } catch (error) {
      appendLog(`Upload queue failed: ${formatAppError(error)}`, 'error');
    } finally {
      reservedOperationKeys.forEach((opKey) => operationInFlightRef.current.delete(opKey));
    }
  }, [appendLog, client.transfer, onQueueUpload, onTransferItemsCreated, onTransfersChanged, profileId, pushInlineStatus]);

  const queueUpload = async () => {
    const localPaths = await client.native.pickUploadFiles();
    if (!Array.isArray(localPaths) || localPaths.length === 0) return;
    await queueUploadPaths(localPaths.map((path) => stripWindowsVerbatimPrefix(path)), 'file picker');
  };

  const queueUploadFolder = async () => {
    const folderPath = await client.native.pickUploadFolder();
    if (!folderPath) return;
    await queueUploadPaths([stripWindowsVerbatimPrefix(folderPath)], 'folder picker');
  };

  const handleStartRecheck = useCallback(async (entry = null) => {
    if (archiveBrowser) return; // the open folder is behind the archive on screen
    const remotePath = entry ? (entry.path || joinRemotePath(currentPathRef.current, entry.name)) : currentPathRef.current;
    const isDir = !entry || getEntryType(entry) === 'dir';

    let localPath = null;
    if (isDir) {
      localPath = await client.native.pickUploadFolder();
    } else {
      const files = await client.native.pickUploadFiles();
      if (Array.isArray(files) && files.length > 0) {
        localPath = files[0];
      }
    }

    if (!localPath) return;

    setRecheckModalState({
      open: true,
      localPath: stripWindowsVerbatimPrefix(localPath),
      remotePath,
    });
  }, [archiveBrowser, client.native]);

  const handleRepairDamagedFiles = useCallback(async (damagedItems) => {
    if (!Array.isArray(damagedItems) || damagedItems.length === 0) return;
    // Each file goes back to its own folder on the server, not to the folder that is open now.
    const byFolder = new Map();
    for (const item of damagedItems) {
      const name = item.remote_path.split('/').pop();
      if (fileNameFromLocalPath(item.local_path) !== name) {
        appendLog(`[Recheck] Not repaired: ${item.local_path} has another name than ${item.remote_path}.`, 'warn');
        continue;
      }
      const folder = item.remote_path.slice(0, -name.length - 1) || '/';
      if (!byFolder.has(folder)) byFolder.set(folder, []);
      byFolder.get(folder).push(item.local_path);
    }
    for (const [folder, filePaths] of byFolder) {
      // Another connection gives a new list: the rest must not go to that server.
      if (unmountedRef.current) {
        appendLog('[Recheck] The connection changed: the remaining damaged files were not repaired.', 'warn');
        return;
      }
      await queueUploadPaths(filePaths, 'recheck-repair', folder);
    }
  }, [appendLog, queueUploadPaths]);

  const promptForFolder = async () => {
    const name = await dialogs.prompt({
      title: 'New folder',
      message: `Create a new folder inside ${currentPathRef.current}.`,
      inputLabel: 'Folder name',
      placeholder: 'new-folder',
      confirmLabel: 'Create folder',
      cancelLabel: 'Cancel',
      requireValue: true,
    });
    if (!name) return;
    const folderName = name.trim();
    if (!folderName) return;
    const targetPath = joinRemotePath(currentPathRef.current, folderName);
    await withOperationGuard(
      'mkdir',
      targetPath,
      'Create folder in progress',
      async () => {
        await client.remote.mkdir(currentPathRef.current, folderName);
        appendLog(`Created folder ${targetPath}`, 'ok');
        await loadEntries(currentPathRef.current, { pushHistory: false });
      },
    );
  };

  const promptForFile = async () => {
    const name = await dialogs.prompt({
      title: 'New file',
      message: `Create a new text file inside ${currentPathRef.current}.`,
      inputLabel: 'File name',
      placeholder: 'notes.txt',
      confirmLabel: 'Create file',
      cancelLabel: 'Cancel',
      requireValue: true,
    });
    if (!name) return;
    const path = joinRemotePath(currentPathRef.current, name.trim());
    await client.remote.write(path, '');
    appendLog(`Created file ${path}`, 'ok');
    await loadEntries(currentPathRef.current, { pushHistory: false });
  };

  const s3 = serverType(protocol).family === 's3';
  const confirmRename = useCallback((targets) => {
    if (!targets.some(isRemoteDir)) return true;
    return dialogs.confirm({
      title: 'Rename this folder?',
      message: 'S3 has no folders to rename: every file in it is copied to the new name. This can take long and may cost money.',
      confirmLabel: 'Rename',
      cancelLabel: 'Cancel',
    });
  }, [dialogs, isRemoteDir]);

  const renameEntries = useCallback(async (targets) => {
    if (targets.length !== 1) return;
    const entry = targets[0];
    const entryPath = resolveEntryRemotePath(entry, currentPathRef.current);
    const entryParent = remoteParentPath(entryPath);
    const entryName = remoteNameFromPath(entryPath) || entry.name;
    const newName = await dialogs.prompt({
      title: 'Rename',
      message: `Rename ${entryName}.`,
      inputLabel: 'New name',
      initialValue: entryName,
      confirmLabel: 'Rename',
      cancelLabel: 'Cancel',
      requireValue: true,
    });
    if (!newName || newName.trim() === entryName) return;
    if (s3 && !await confirmRename(targets)) return;
    const didRename = await withOperationGuard(
      'rename',
      entryPath,
      'Rename in progress',
      async () => {
        await client.remote.rename(entryParent, entryName, newName.trim());
      },
    );
    if (!didRename) return;
    appendLog(`Renamed ${entryName} to ${newName.trim()}`, 'ok');
    await loadEntries(currentPathRef.current, { pushHistory: false });
  }, [appendLog, client, confirmRename, dialogs, loadEntries, s3, withOperationGuard]);

  const promptRename = async () => {
    await renameEntries(selectedEntries);
  };

  const confirmDeleteTargets = useCallback(async (targets) => {
    if (targets.length === 0) return false;
    if (!askBeforeDelete) return true;
    return dialogs.confirm({
      title: targets.length === 1 ? 'Delete file' : 'Delete items',
      message: targets.length === 1
        ? `Delete ${targets[0].name} from the server? This cannot be undone.`
        : `Delete ${targets.length} items from the server? This cannot be undone.`,
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      tone: 'danger',
    });
  }, [askBeforeDelete, dialogs]);

  const deleteEntries = useCallback(async (targets) => {
    if (!targets || !targets.length) return;
    if (!(await confirmDeleteTargets(targets))) return;
    const paths = [...new Set(targets
      .map((entry) => resolveEntryRemotePath(entry, currentPathRef.current))
      .filter(Boolean)
      .map(normalizeRemotePath))];
    const reservedKeys = [];
    const readyPaths = [];

    for (const entryPath of paths) {
      const key = `delete:${entryPath}`;
      if (operationInFlightRef.current.has(key)) {
        appendLog(`Delete already queued for ${entryPath}`, 'warn');
        continue;
      }
      operationInFlightRef.current.add(key);
      reservedKeys.push(key);
      readyPaths.push(entryPath);
    }

    if (!readyPaths.length) {
      pushInlineStatus('Delete already in progress', 'warn');
      return;
    }

    try {
      pushInlineStatus(`Deleting ${readyPaths.length} item(s) on server...`, 'info');
      const job = await client.deleteJobs.enqueue(readyPaths, profileId);
      appendLog(`Delete job queued on server for ${readyPaths.length} item(s).`, 'ok');
      if (job?.id) {
        Promise.resolve(onTransfersChanged?.()).catch(() => {});
      }
    } catch (error) {
      appendLog(`Delete failed: ${formatAppError(error)}`, 'error');
      pushInlineStatus('Delete failed', 'error');
    } finally {
      for (const key of reservedKeys) {
        operationInFlightRef.current.delete(key);
      }
    }
  }, [appendLog, client, confirmDeleteTargets, onTransfersChanged, profileId, pushInlineStatus]);

  const deleteSelected = useCallback(async () => {
    await deleteEntries(shownRef.current.selectedEntries);
  }, [deleteEntries]);

  const markListInUse = useDeleteKey(isConnected && selectedEntries.length > 0, deleteSelected);

  // ─── Drag-and-drop upload ─────────────────────────────────────────────────
  const handleDragOver = useCallback((event) => {
    const activeDrag = dragDropStore.getActiveDrag();
    if (activeDrag?.type === 'remote') {
      // Don't drop remote items onto remote browser
      return;
    }
    const lowerTypes = Array.from(event.dataTransfer?.types || []).map((t) => String(t).toLowerCase());
    const hasRemotePayload = lowerTypes.includes('application/x-firesend-remote-paths')
      || lowerTypes.includes('application/x-firesend-remote-text');
    if (hasRemotePayload) return;

    const hasSupportedPayload = activeDrag?.type === 'local'
      || lowerTypes.includes('files')
      || lowerTypes.includes('text/uri-list')
      || lowerTypes.includes('application/x-firesend-local-paths')
      || lowerTypes.includes('text/plain')
      || lowerTypes.length === 0;

    if (!hasSupportedPayload) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
    setDragOver(true);
    setDropActive(true);
    setDropTargetPath(resolveHoveredRemoteDropTarget(event.target, event.clientX, event.clientY));
  }, [resolveHoveredRemoteDropTarget]);

  const handleDragEnter = useCallback((event) => {
    dragEnterCountRef.current += 1;
    handleDragOver(event);
  }, [handleDragOver]);

  const handleDragLeave = useCallback((event) => {
    event.preventDefault();
    event.stopPropagation();
    dragEnterCountRef.current = Math.max(0, dragEnterCountRef.current - 1);
    if (dragEnterCountRef.current === 0) {
      setDragOver(false);
      setDropActive(false);
      setDropTargetPath('');
    }
  }, []);

  const handleDrop = useCallback(async (event) => {
    event.preventDefault();
    event.stopPropagation();
    dragEnterCountRef.current = 0;
    setDragOver(false);
    setDropActive(false);
    const targetPath = resolveHoveredRemoteDropTarget(event.target, event.clientX, event.clientY);
    setDropTargetPath('');

    const activeDrag = dragDropStore.getActiveDrag();
    if (activeDrag?.type === 'remote') {
      dragDropStore.clearDragImmediately();
      return;
    }

    const lowerTypes = Array.from(event.dataTransfer?.types || []).map((t) => String(t).toLowerCase());
    const isRemoteDrag = lowerTypes.includes('application/x-firesend-remote-paths')
      || lowerTypes.includes('application/x-firesend-remote-text');
    if (isRemoteDrag) {
      dragDropStore.clearDragImmediately();
      return;
    }

    let droppedPaths = [];
    let foreign = false;
    if (activeDrag?.type === 'local' && activeDrag.paths?.length) {
      droppedPaths = [...activeDrag.paths];
    } else {
      droppedPaths = parseDroppedLocalPaths(event.dataTransfer);
      foreign = event.dataTransfer?.files?.length > 0;
      if (!droppedPaths.length) droppedPaths = await droppedFilePaths(event.dataTransfer);
    }
    dragDropStore.clearDragImmediately();

    if (!droppedPaths.length) {
      if (foreign || activeDrag?.type === 'local') {
        appendLog('No local files were detected in this drop payload.', 'warn');
      }
      return;
    }

    await queueUploadPaths(droppedPaths, 'drag-and-drop', targetPath);
  }, [appendLog, queueUploadPaths, resolveHoveredRemoteDropTarget]);

  const breadcrumbs = currentPath.split('/').filter(Boolean);
  const archiveFolderBreadcrumbs = useMemo(
    () => (archiveBrowser?.currentFolder ? archiveBrowser.currentFolder.split('/').filter(Boolean) : []),
    [archiveBrowser],
  );
  const archiveFolderEntries = useMemo(
    () => (archiveBrowser ? listArchiveFolderEntries(archiveBrowser.index, archiveBrowser.currentFolder) : []),
    [archiveBrowser],
  );

  const navigateArchiveFolder = useCallback((folderPath) => {
    const normalizedFolder = sanitizeArchiveInnerPath(folderPath);
    setArchiveBrowser((current) => {
      if (!current) return current;
      return {
        ...current,
        currentFolder: normalizedFolder,
      };
    });
  }, []);

  const toggleSort = (nextKey) => {
    setSortDirection((previousDirection) => {
      if (sortKey === nextKey) {
        return previousDirection === 'asc' ? 'desc' : 'asc';
      }
      return 'asc';
    });
    setSortKey(nextKey);
  };

  const contextTargets = useMemo(() => {
    if (!contextMenu?.entry) return selectedEntries;
    const targetKey = entrySelectionKey(contextMenu.entry, currentPathRef.current);
    if (selectedNames.has(targetKey) && selectedEntries.length) return selectedEntries;
    return [contextMenu.entry];
  }, [contextMenu, selectedEntries, selectedNames]);

  const contextSingleTarget = contextTargets.length === 1 ? contextTargets[0] : null;
  const contextSingleType = contextSingleTarget ? getEntryType(contextSingleTarget) : null;
  const contextSingleIsArchive = contextSingleTarget ? isArchiveEntry(contextSingleTarget) : false;
  const contextArchiveTargets = contextTargets.filter((target) => isArchiveEntry(target));
  const contextCanExtract = contextArchiveTargets.length > 0;

  const handleRemoteDragStart = useCallback((event, entry) => {
    const entryKey = entrySelectionKey(entry, currentPathRef.current);
    const { selectedEntries, selectedNames } = shownRef.current;
    const targets = (selectedNames.has(entryKey) && selectedEntries.length)
      ? selectedEntries
      : [entry];
    const remotePaths = targets
      .map((item) => resolveEntryRemotePath(item, currentPathRef.current))
      .filter(Boolean);
    const uniqueRemotePaths = [...new Set(remotePaths.map((value) => normalizeRemotePath(value)))];
    if (!uniqueRemotePaths.length) {
      event.preventDefault();
      return;
    }
    dragDropStore.startRemoteDrag(uniqueRemotePaths, currentPathRef.current);
    event.dataTransfer.effectAllowed = 'copyMove';
    event.dataTransfer.setData('application/x-firesend-remote-paths', JSON.stringify(uniqueRemotePaths));
    event.dataTransfer.setData('application/x-firesend-remote-text', '1');
    event.dataTransfer.setData('text/plain', uniqueRemotePaths.map((value) => `${REMOTE_DRAG_PREFIX}${value}`).join('\n'));
    setDraggingEntryKey(entrySelectionKey(entry, currentPathRef.current));
  }, []);

  const handleRemoteDragEnd = useCallback(() => {
    dragDropStore.clearDrag();
    setDraggingEntryKey('');
  }, []);

  // PERF: Stable row-level callbacks passed to FileRow memo.
  // These are created once (stable refs) so FileRow props never force extra renders.
  const handleFileRowSelect = useCallback((entryKey, multi, checked, range = false) => {
    setSelectedNames((prev) => {
      if (range && lastSelectedEntryKeyRef.current) {
        const keys = shownRef.current.visibleEntries.map((entry) => entrySelectionKey(entry, currentPathRef.current));
        const anchorIndex = keys.indexOf(lastSelectedEntryKeyRef.current);
        const targetIndex = keys.indexOf(entryKey);
        if (anchorIndex >= 0 && targetIndex >= 0) {
          const [start, end] = anchorIndex < targetIndex ? [anchorIndex, targetIndex] : [targetIndex, anchorIndex];
          return new Set([...prev, ...keys.slice(start, end + 1)]);
        }
      }
      if (checked !== undefined) {
        lastSelectedEntryKeyRef.current = entryKey;
        const next = new Set(prev);
        if (checked) next.add(entryKey);
        else next.delete(entryKey);
        return next;
      }
      lastSelectedEntryKeyRef.current = entryKey;
      if (multi) {
        const next = new Set(prev);
        if (next.has(entryKey)) next.delete(entryKey);
        else next.add(entryKey);
        return next;
      }
      return new Set([entryKey]);
    });
  }, []);

  const handleFileRowContextMenu = useCallback((x, y, entry, entryKey) => {
    setSelectedNames((prev) => {
      if (prev.has(entryKey)) return prev;
      return new Set([entryKey]);
    });
    openContextMenuAt(x, y, entry);
  }, [openContextMenuAt]);

  return (
    <div
      ref={rootRef}
      className="fs-browser"
      onPointerDownCapture={markListInUse}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      onContextMenu={(event) => {
        if (event.target?.closest?.('.fs-file-row')) return;
        event.preventDefault();
        event.stopPropagation();
        openContextMenuAt(event.clientX, event.clientY, null);
      }}
    >
      {/* Drag overlay */}
      {dragOver && (
        <div className={`fs-drop-overlay ${dropActive ? 'fs-drop-overlay--active' : ''}`}>
          <div className="fs-drop-overlay__label">
            <div>Drop files to upload</div>
            <div className="fs-drop-overlay__sub">{dropTargetPath || currentPathRef.current || '/'}</div>
          </div>
        </div>
      )}

      {inlineStatus && (
        <div
          className={`fs-inline-status fs-inline-status--${inlineStatus.tone || 'info'}`}
          role="status"
          aria-live="polite"
        >
          {inlineStatus.message}
        </div>
      )}

      <div className="fs-pane-bar">
        <div className="fs-pane-row">
          <IconButton title="Back" aria-label="Back" onClick={handleBack} disabled={!isConnected || history.length === 0} variant="icon">
            <AppIcon name="back" />
          </IconButton>
          <IconButton title="Forward" aria-label="Forward" onClick={handleForward} disabled={!isConnected || forwardStack.length === 0} variant="icon">
            <AppIcon name="forward" />
          </IconButton>
          <IconButton title="Up" aria-label="Up" onClick={handleUp} disabled={!isConnected || currentPath === '/'} variant="icon">
            <AppIcon name="up" />
          </IconButton>
          <div
            className={`fs-address-bar${addressBarFocused ? ' fs-address-bar--editing' : ''}`}
            onClick={() => {
              if (!addressBarFocused) {
                setAddressBarFocused(true);
                // Defer focus so the input is rendered first
                requestAnimationFrame(() => addressInputRef.current?.select());
              }
            }}
          >
            {addressBarFocused ? (
              /* ── Text-input mode ── */
              <Input
                ref={addressInputRef}
                value={pathInput}
                onChange={(event) => setPathInput(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') {
                    event.preventDefault();
                    setAddressBarFocused(false);
                    navigateToPathInput();
                  }
                  if (event.key === 'Escape') {
                    setPathInput(currentPath);
                    setAddressBarFocused(false);
                  }
                }}
                onBlur={(event) => {
                  // Don't close if user clicked the Go button (handled by its onClick)
                  if (event.relatedTarget?.dataset?.addressBarGo) return;
                  setPathInput(currentPath);
                  setAddressBarFocused(false);
                }}
                placeholder="/path/to/folder/or/file"
                variant="address-bar"
                autoFocus
              />
            ) : (
              /* ── Breadcrumb mode ── */
              <div className="fs-address-bar__breadcrumbs">
                <button
                  type="button"
                  title="Go to root"
                  onClick={(event) => { event.stopPropagation(); loadEntries('/', { clearSearch: true }); }}
                  className={`fs-breadcrumb${currentPath === '/' ? ' fs-breadcrumb--active' : ''}`}
                >
                  /
                </button>
                {breadcrumbs.map((part, index) => {
                  const crumbPath = `/${breadcrumbs.slice(0, index + 1).join('/')}`;
                  return (
                    <span key={crumbPath}>
                      {index > 0 ? <span className="fs-address-bar__sep">/</span> : null}
                      <button
                        type="button"
                        title={`Go to ${crumbPath}`}
                        onClick={(event) => { event.stopPropagation(); loadEntries(crumbPath, { clearSearch: true }); }}
                        className={`fs-breadcrumb${crumbPath === currentPath ? ' fs-breadcrumb--active' : ''}`}
                      >
                        {part}
                      </button>
                    </span>
                  );
                })}
              </div>
            )}

            <button
              type="button"
              data-address-bar-go="true"
              title={addressBarFocused ? 'Go' : 'Refresh'}
              aria-label={addressBarFocused ? 'Go' : 'Refresh'}
              disabled={!isConnected}
              className="fs-address-bar__action"
              onClick={(event) => {
                event.stopPropagation();
                if (addressBarFocused) {
                  setAddressBarFocused(false);
                  navigateToPathInput();
                } else {
                  setSizesRefresh((count) => count + 1);
                  loadEntries(currentPathRef.current, { pushHistory: false });
                }
              }}
            >
              <AppIcon name={addressBarFocused ? 'goto' : 'refresh'} size={14} />
            </button>
          </div>
        </div>
        <div className="fs-pane-row fs-pane-actions">
          <IconButton title="Upload" aria-label="Upload" onClick={queueUpload} disabled={!isConnected} variant="icon">
            <AppIcon name="upload" />
          </IconButton>
          <IconButton title="Upload folder" aria-label="Upload folder" onClick={queueUploadFolder} disabled={!isConnected} variant="icon">
            <AppIcon name="upload-folder" />
          </IconButton>
          <IconButton
            title="Fetch a file from a web address into this server folder"
            aria-label="Upload from a web address"
            onClick={() => setShowRemoteUrlModal(true)}
            disabled={!isConnected}
            variant="icon"
          >
            <AppIcon name="link" />
          </IconButton>
          <span className="fs-pane-divider" aria-hidden="true" />
          <IconButton title="Download selected" aria-label="Download selected" onClick={() => queueDownloads(selectedEntries)} disabled={!isConnected || selectedEntries.length === 0} variant="icon">
            <AppIcon name="download" />
          </IconButton>
          {sftp && <>
          <IconButton
            title="Download selected as ZIP"
            aria-label="Download selected as ZIP"
            onClick={() => queueDownloadZip(selectedEntries)}
            disabled={!isConnected || selectedEntries.length === 0}
            variant="icon"
            className="fs-pane-extra"
          >
            <AppIcon name="zip" />
          </IconButton>
          <IconButton
            title="Extract selected archives here"
            aria-label="Extract selected archives"
            onClick={() => extractArchives(selectedEntries)}
            disabled={!isConnected || !selectedEntries.some((entry) => isArchiveEntry(entry))}
            variant="icon"
            className="fs-pane-extra"
          >
            <AppIcon name="extract" />
          </IconButton>
          <span className="fs-pane-divider" aria-hidden="true" />
          <IconButton
            title="Copy selected into another folder on this server"
            aria-label="Copy on this server"
            onClick={() => queueRemoteCopySameServer(selectedEntries)}
            disabled={!isConnected || selectedEntries.length === 0}
            variant="icon"
            className="fs-pane-extra"
          >
            <AppIcon name="copy" />
          </IconButton>
          <IconButton
            title={relayProfileId ? `Copy selected to relay (${relayHostLabel || 'connected'})` : 'Connect a relay target in the sidebar first'}
            aria-label="Copy to relay server"
            onClick={() => queueRemoteRelay(selectedEntries)}
            disabled={!isConnected || selectedEntries.length === 0 || !relayProfileId}
            variant="icon"
            className="fs-pane-extra"
          >
            <AppIcon name="server" />
          </IconButton>
          </>}
          <IconButton title="New folder" aria-label="New folder" onClick={promptForFolder} disabled={!isConnected} variant="icon">
            <AppIcon name="folder-plus" />
          </IconButton>
          <IconButton title="New file" aria-label="New file" onClick={promptForFile} disabled={!isConnected} variant="icon">
            <AppIcon name="file-plus" />
          </IconButton>
          <IconButton title="Rename" aria-label="Rename" onClick={promptRename} disabled={!isConnected || selectedEntries.length !== 1} variant="icon">
            <AppIcon name="rename" />
          </IconButton>
          <span className="fs-pane-divider" aria-hidden="true" />
          <IconButton title="Delete selected" aria-label="Delete selected" onClick={deleteSelected} disabled={!isConnected || selectedEntries.length === 0} variant="icon">
            <AppIcon name="delete" />
          </IconButton>
          {sftp && <IconButton
            title="Compare the selected file or folder, or this folder, with this PC and repair damaged files"
            aria-label="Recheck Integrity"
            onClick={() => handleStartRecheck(selectedEntries[0] || null)}
            disabled={!isConnected || Boolean(archiveBrowser) || selectedEntries.length > 1}
            variant="icon"
            className="fs-pane-extra"
          >
            <AppIcon name="shield-check" />
          </IconButton>}
          {extraActions}
          <div className={`fs-pane-row fs-pane-status${searchResults ? '' : ' fs-pane-status--count'}`} data-selected={selectedEntries.length || ''}>
            {archiveBrowser ? (
              <>
                <span>Archive items: {archiveFolderEntries.length}</span>
                <IconButton variant="icon" onClick={closeArchiveBrowser} title="Close archive view" aria-label="Close archive view">
                  <AppIcon name="close" />
                </IconButton>
              </>
            ) : (
              <>
                <span>
                  {searchResults
                    ? `${searchSummary || `${visibleEntries.length} found`}${selectedEntries.length ? `, ${selectedEntries.length} selected` : ''}`
                    : itemCount('Server', visibleEntries.length, selectedEntries.length)}
                </span>
                <IconButton
                  variant="icon"
                  aria-label="Show hidden files" title="Show hidden files"
                  aria-pressed={showHidden}
                  onClick={() => setPrefs({ showHidden: !showHidden })}
                >
                  <AppIcon name="eye" />
                </IconButton>
              </>
            )}
          </div>
        </div>
        <div className="fs-pane-row fs-pane-search" hidden={!searchRow}>
          <Input value={filterText} onChange={handleFilterChange} placeholder="Filter this folder" variant="input" />
          <Input
            value={searchQuery}
            onChange={(event) => setSearchQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault();
                runSearch();
              }
            }}
            placeholder="Search in subfolders"
            variant="input"
          />
          <IconButton title={isSearching ? 'Searching' : 'Search'} aria-label="Search" onClick={runSearch} disabled={!isConnected || isSearching} variant="icon" className={searchResults ? "fs-pane-primary" : undefined}>
            <AppIcon name="search" />
          </IconButton>
          {searchResults && (
            <IconButton title="Clear search" aria-label="Clear search" onClick={() => { stopSearch(); setSearchResults(null); setSearchQuery(''); }} variant="icon">
              <AppIcon name="close" />
            </IconButton>
          )}
        </div>
        {pinnedRow && <BookmarksBar
          isRemote
          profileId={profileId}
          currentPath={currentPath}
          onNavigate={(target) => loadEntries(target, { clearSearch: true })}
        />}
      </div>

      <div className="file-list-scroll">
        {archiveBrowser ? (
          <div className="fs-archive-view fs-folder-fade">
            <div className="fs-archive-view__top">
              <div className="fs-archive-view__title">
                <FileTypeIcon entryType="file" name={archiveBrowser.archiveName} size={18} />
                <span className="fs-archive-view__title-name">{archiveBrowser.archiveName}</span>
              </div>
              <div style={{ display: 'flex', gap: 6 }}>
                <IconButton
                  variant="icon" wide
                  title="Extract this archive in the current server folder"
                  onClick={() => extractArchives([{
                    name: archiveBrowser.archiveName,
                    type: 'file',
                    remotePath: archiveBrowser.archivePath,
                  }])}
                >
                  Extract here
                </IconButton>
                <IconButton variant="icon" wide onClick={closeArchiveBrowser}>
                  Back to folder
                </IconButton>
              </div>
            </div>
            <div className="fs-archive-view__breadcrumbs">
              <button
                type="button"
                className={`fs-archive-view__crumb${!archiveBrowser.currentFolder ? ' fs-archive-view__crumb--active' : ''}`}
                onClick={() => navigateArchiveFolder('')}
              >
                /
              </button>
              {archiveFolderBreadcrumbs.map((segment, index) => {
                const folder = archiveFolderBreadcrumbs.slice(0, index + 1).join('/');
                const active = folder === archiveBrowser.currentFolder;
                return (
                  <span key={folder} className="fs-archive-view__crumb-wrap">
                    <span className="fs-archive-view__sep">/</span>
                    <button
                      type="button"
                      className={`fs-archive-view__crumb${active ? ' fs-archive-view__crumb--active' : ''}`}
                      onClick={() => navigateArchiveFolder(folder)}
                    >
                      {segment}
                    </button>
                  </span>
                );
              })}
            </div>
            {archiveBrowser.loading ? (
              <div className="fs-archive-view__state">Reading archive contents...</div>
            ) : archiveBrowser.error ? (
              <div className="fs-archive-view__state fs-archive-view__state--error">
                This archive could not be opened: {archiveBrowser.error}
              </div>
            ) : archiveFolderEntries.length === 0 ? (
              <div className="fs-archive-view__state">This archive folder is empty.</div>
            ) : (
              <div className="fs-archive-view__list">
                {archiveFolderEntries.map((entry) => (
                  <button
                    key={entry.path}
                    type="button"
                    className={`fs-archive-view__row${entry.entryType === 'dir' ? '' : ' fs-archive-view__row--file'}`}
                    onClick={() => {
                      if (entry.entryType === 'dir') {
                        navigateArchiveFolder(entry.path);
                        return;
                      }
                      pushInlineStatus('Extract archive entries to open file contents.', 'info');
                    }}
                  >
                    <FileTypeIcon entryType={entry.entryType} name={entry.name} size={16} />
                    <span className="fs-archive-view__row-name">{entry.name}</span>
                    <span className="fs-archive-view__row-type">{entry.entryType === 'dir' ? 'Folder' : 'File'}</span>
                  </button>
                ))}
              </div>
            )}
          </div>
        ) : (
          <>
            <div className="grid-headers" style={{ gridTemplateColumns: tableColumns }}>
              <label>
                <Checkbox
                  aria-label="Select all server files"
                  checked={visibleEntries.length > 0 && selectedEntries.length === visibleEntries.length}
                  onChange={(event) => setSelectedNames(event.target.checked ? new Set(visibleEntries.map((entry) => entrySelectionKey(entry, currentPathRef.current))) : new Set())}
                />
              </label>
              <SortButton column="name" sortKey={sortKey} sortDirection={sortDirection} onSort={toggleSort}>Filename</SortButton>
              <div className="fs-resizable-header-cell fs-file-size">
                <SortButton column="size" sortKey={sortKey} sortDirection={sortDirection} onSort={toggleSort}>Size</SortButton>
                <span className="fs-col-resize-handle" onPointerDown={(event) => startColumnResize('size', event)} />
              </div>
              <div className="fs-resizable-header-cell">
                <SortButton column="type" sortKey={sortKey} sortDirection={sortDirection} onSort={toggleSort}>Type</SortButton>
                <span className="fs-col-resize-handle" onPointerDown={(event) => startColumnResize('type', event)} />
              </div>
              <div className="fs-resizable-header-cell">
                <SortButton column="mtime" sortKey={sortKey} sortDirection={sortDirection} onSort={toggleSort}>Modified</SortButton>
                <span className="fs-col-resize-handle" onPointerDown={(event) => startColumnResize('modified', event)} />
              </div>
              {sftp && <div className="fs-resizable-header-cell">
                <span className="fs-sort-header">Permissions</span>
                <span className="fs-col-resize-handle" onPointerDown={(event) => startColumnResize('permissions', event)} />
              </div>}
            </div>

            {visibleEntries.length === 0 ? (
              loadingEntries ? (
                <div className="fs-file-skeleton-list" aria-hidden="true">
                  {Array.from({ length: 6 }).map((_, index) => (
                    <div key={index} className="fs-file-skeleton-row" />
                  ))}
                </div>
              ) : listError ? (
                <div style={{ padding: 20, color: 'var(--fs-danger)', fontSize: 13, display: 'flex', flexDirection: 'column', gap: 8 }}>
                  <span style={{ fontWeight: 600 }}>This folder could not be opened</span>
                  <span style={{ color: 'var(--fs-text-dim)', fontSize: 12 }}>{listError}</span>
                  <Button
                    variant="chrome"
                    style={{ alignSelf: 'flex-start', marginTop: 'var(--fs-space-4)' }}
                    onClick={() => loadEntries(currentPathRef.current, { pushHistory: false })}
                  >Retry</Button>
                </div>
              ) : (
                <div className="fs-empty-state">
                  {searchResults?.length === 0 ? 'No search results.' : nothingShown((searchResults ?? entries).length, debouncedFilter)}
                </div>
              )
            ) : visibleEntries.length > 0 ? (
              // PERF: @tanstack/react-virtual scroll container
              // The outer div is the scroll element; the inner div sets the total height.
              <div
                key={currentPath}
                ref={fileListViewportRef}
                className="fs-file-viewport"
              >
                <div style={{ height: rowVirtualizer.getTotalSize(), width: '100%', position: 'relative' }}>
                  {rowVirtualizer.getVirtualItems().map((virtualRow) => {
                    const entry = visibleEntries[virtualRow.index];
                    const selected = selectedNames.has(entrySelectionKey(entry, currentPathRef.current));
                    return (
                      <div
                        key={virtualRow.key}
                        data-index={virtualRow.index}
                        ref={rowVirtualizer.measureElement}
                        className="fs-virtual-row"
                        style={{ transform: `translateY(${virtualRow.start}px)` }}
                      >
                        <FileRow
                          sftp={sftp}
                          entry={entry}
                          selected={selected}
                          tableColumns={tableColumns}
                          directorySizes={directorySizes}
                          directorySizesTruncated={directorySizesTruncated}
                          filesizeDisplayFormat={filesizeDisplayFormat}
                          datetimeDisplayFormat={datetimeDisplayFormat}
                          draggingEntryKey={draggingEntryKey}
                          dropTargetPath={dropTargetPath}
                          currentPath={currentPathRef.current}
                          onSelect={handleFileRowSelect}
                          onDoubleClick={handleEntryDoubleClick}
                          onDragStart={handleRemoteDragStart}
                          onDragEnd={handleRemoteDragEnd}
                          onContextMenu={handleFileRowContextMenu}
                        />
                      </div>
                    );
                  })}
                </div>
              </div>
            ) : null}
          </>
        )}
      </div>

      {(backgroundRefreshing || (loadingEntries && visibleEntries.length > 0)) && (
        <div
          className="fs-browser-refresh-indicator"
          role="status"
          aria-live="polite"
          aria-label="Refreshing remote files"
          title="Refreshing remote files"
        >
          <svg
            width="24"
            height="24"
            viewBox="0 0 34 34"
            className="fs-browser-refresh-indicator__ring"
            style={{ animation: 'fs-corner-ring-spin 0.75s linear infinite', transformOrigin: 'center' }}
          >
            <circle
              cx="17"
              cy="17"
              r="12"
              stroke="var(--fs-accent)"
              strokeOpacity="0.2"
              strokeWidth="3.2"
              fill="none"
            />
            <circle
              cx="17"
              cy="17"
              r="12"
              stroke="var(--fs-accent)"
              strokeWidth="3.2"
              fill="none"
              strokeDasharray="75.4"
              strokeDashoffset="50"
              strokeLinecap="round"
            />
          </svg>
        </div>
      )}

      {contextMenu && typeof document !== 'undefined' && createPortal(
        <div
          key={`${contextMenu.x}:${contextMenu.y}`}
          ref={(el) => { clampPanelToViewport(el); focusFirstMenuItem(el); }}
          role="menu"
          className="fs-context-menu"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onPointerDown={(event) => event.stopPropagation()}
          onKeyDown={handleMenuKeyDown}
        >
          {(sftp || !contextSingleIsArchive) && <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={!contextSingleTarget}
            onClick={async () => {
              setContextMenu(null);
              if (!contextSingleTarget) return;
              // Archives browse in-place; everything else (folders/files) opens
              // via the normal double-click handler. Calling that handler for an
              // archive would just re-open this menu, so branch explicitly.
              if (contextSingleIsArchive) {
                await openArchiveInBrowser(contextSingleTarget);
                return;
              }
              await handleEntryDoubleClick(contextSingleTarget, { open: true });
            }}
          >
            {contextSingleType === 'dir'
              ? 'Open folder'
              : (contextSingleIsArchive ? 'Browse archive' : 'Open in viewer')}
          </button>}
          {contextSingleTarget && contextSingleType === 'file' && !contextSingleIsArchive && (
            <button
              type="button"
              role="menuitem" className="fs-context-menu__item"
              title="Ctrl + double-click"
              onClick={() => {
                setContextMenu(null);
                handleEntryDoubleClick(contextSingleTarget, { ctrlKey: true });
              }}
            >
              Open in a new window
            </button>
          )}
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item fs-context-menu__item--group"
            onClick={async () => {
              setContextMenu(null);
              await promptForFolder();
            }}
          >
            New folder
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            onClick={async () => {
              setContextMenu(null);
              await promptForFile();
            }}
          >
            New file
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            onClick={async () => {
              setContextMenu(null);
              await queueUpload();
            }}
          >
            Upload files here
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            onClick={async () => {
              setContextMenu(null);
              await queueUploadFolder();
            }}
          >
            Upload folder here
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            onClick={() => {
              setContextMenu(null);
              setShowRemoteUrlModal(true);
            }}
          >
            Upload from a web address...
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item fs-context-menu__item--group"
            disabled={contextTargets.length === 0}
            onClick={async () => {
              setContextMenu(null);
              await queueDownloads(contextTargets);
            }}
          >
            Download
          </button>
          {sftp && <>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={contextTargets.length === 0}
            onClick={async () => {
              setContextMenu(null);
              await queueDownloadZip(contextTargets);
            }}
          >
            Download as ZIP
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={contextTargets.length === 0}
            onClick={async () => {
              setContextMenu(null);
              await downloadAsArchive(contextTargets);
            }}
          >
            Download as archive...
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={contextTargets.length === 0}
            onClick={async () => {
              setContextMenu(null);
              await compressToArchive(contextTargets);
            }}
          >
            Compress to archive...
          </button>
          {contextCanExtract && (
            <button
              type="button"
              role="menuitem" className="fs-context-menu__item"
              onClick={async () => {
                setContextMenu(null);
                await extractArchives(contextArchiveTargets);
              }}
            >
              Extract here
            </button>
          )}
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item fs-context-menu__item--group"
            disabled={contextTargets.length === 0}
            onClick={async () => {
              setContextMenu(null);
              await queueRemoteCopySameServer(contextTargets);
            }}
          >
            Copy on server
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={contextTargets.length === 0 || !relayProfileId}
            onClick={async () => {
              setContextMenu(null);
              await queueRemoteRelay(contextTargets);
            }}
          >
            Copy to second server
          </button>
          </>}
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item fs-context-menu__item--group"
            disabled={contextTargets.length !== 1}
            onClick={async () => {
              setContextMenu(null);
              await renameEntries(contextTargets);
            }}
          >
            Rename
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={contextTargets.length === 0}
            onClick={() => {
              setContextMenu(null);
              setBatchRenameState({ open: true, files: contextTargets });
            }}
          >
            Rename files ({contextTargets.length})...
          </button>
          {sftp && <>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={!contextSingleTarget}
            onClick={() => {
              setContextMenu(null);
              if (!contextSingleTarget) return;
              const fullPath = contextSingleTarget.path || joinRemotePath(currentPath, contextSingleTarget.name);
              setPermissionsModalState({
                open: true,
                remotePath: fullPath,
                entryName: contextSingleTarget.name || '',
                isDir: getEntryType(contextSingleTarget) === 'dir',
                permissions: contextSingleTarget.permissions ?? null,
                uid: contextSingleTarget.uid != null ? contextSingleTarget.uid : null,
                gid: contextSingleTarget.gid != null ? contextSingleTarget.gid : null,
              });
            }}
          >
            Permissions and owner...
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={Boolean(archiveBrowser) || contextTargets.length > 1} // it compares one file or folder; without one, the open folder
            onClick={async () => {
              setContextMenu(null);
              await handleStartRecheck(contextSingleTarget || null);
            }}
          >
            Compare with the server...
          </button>
          </>}
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item fs-context-menu__item--group"
            disabled={contextTargets.length === 0}
            onClick={async () => {
              setContextMenu(null);
              await deleteEntries(contextTargets);
            }}
          >
            Delete
          </button>
        </div>,
        document.body,
      )}

      <IntegrityRecheckModal
        open={sftp && recheckModalState.open}
        onClose={() => setRecheckModalState((prev) => ({ ...prev, open: false }))}
        profileId={profileId}
        localPath={recheckModalState.localPath}
        remotePath={recheckModalState.remotePath}
        onRepairFiles={handleRepairDamagedFiles}
      />

      <RemoteUrlUploadModal
        sftp={sftp}
        open={showRemoteUrlModal}
        onClose={() => setShowRemoteUrlModal(false)}
        remoteDir={currentPath}
        profileId={profileId}
        onUploadEnqueued={(item) => {
          appendLog(`Remote URL upload queued: ${item?.name || 'file'}`, 'info');
          pushInlineStatus('Remote URL upload queued', 'success');
        }}
      />

      <BatchRenameModal
        isOpen={batchRenameState.open}
        onClose={() => setBatchRenameState({ open: false, files: [] })}
        isRemote
        parentPath={currentPath}
        files={batchRenameState.files}
        confirmRename={s3 ? confirmRename : undefined}
        onStopped={() => loadEntries(currentPath, { pushHistory: false })}
        onRenameSuccess={() => {
          appendLog('Files renamed', 'ok');
          pushInlineStatus('Files renamed', 'success');
          loadEntries(currentPath, { pushHistory: false });
        }}
      />

      <PermissionsModal
        isOpen={sftp && permissionsModalState.open}
        onClose={() => setPermissionsModalState({ open: false, remotePath: '', entryName: '', isDir: false, permissions: null, uid: null, gid: null })}
        remotePath={permissionsModalState.remotePath}
        entryName={permissionsModalState.entryName}
        isDir={permissionsModalState.isDir}
        initialPermissions={permissionsModalState.permissions}
        initialUid={permissionsModalState.uid}
        initialGid={permissionsModalState.gid}
        onPermissionsUpdated={() => {
          appendLog(`Permissions & attributes updated for ${permissionsModalState.entryName}`, 'ok');
          pushInlineStatus('Attributes updated', 'success');
          loadEntries(currentPath, { pushHistory: false });
        }}
      />
    </div>
  );
}

export default memo(FileBrowser);
