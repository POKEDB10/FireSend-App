import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useVirtualizer } from '@tanstack/react-virtual';
import { createAppClient } from '../client/appClient.js';
import { focusFirstMenuItem, handleMenuKeyDown } from '../utils/menuKeys.js';
import { useDialogs } from '../dialogs/DialogProvider.jsx';
import { outOfSight } from '../services/outOfSight.js';
import { announceGlobalContextMenu, clampFloatingPanelPosition, clampPanelToViewport, dateColumn, GLOBAL_CONTEXT_MENU_EVENT, typeColumn } from '../utils/uiGeometry.js';
import AppIcon from './AppIcon.jsx';
import FileTypeIcon from './FileTypeIcon.jsx';
import { setPrefs, usePrefs } from '../services/prefs.js';
import BookmarksBar from './BookmarksBar.jsx';
import BatchRenameModal from './BatchRenameModal.jsx';
import { dragDropStore } from '../stores/dragDropStore.js';
import useDirectorySizes from '../hooks/useDirectorySizes.js';
import usePaneSearch from '../hooks/usePaneSearch.js';
import { platformWords, usePlatform } from '../hooks/usePlatform.js';
import { formatDateTime, formatSize, itemCount, nothingShown } from '../utils/displayFormat.js';
import { listenPerformancePrefs } from '../services/performancePrefs.js';
import { droppedFilePaths } from '../services/droppedFiles.js';
import { useDeleteKey } from '../hooks/useDeleteKey.js';
import { Button, IconButton, SortButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Checkbox } from './ui/Checkbox.jsx';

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
      ea?.entry_type !== eb?.entry_type
    ) {
      return false;
    }
  }
  return true;
}

function localParent(path) {
  if (!path) return path;
  const normalized = path.replace(/[\\/]+$/, '');
  if (/^[A-Za-z]:$/.test(normalized)) return `${normalized}\\`;
  const share = normalized.match(/^\\\\[^\\/]+(?:[\\/][^\\/]+)?/)?.[0]; // \\server\share has nothing above it
  if (share) return normalized === share ? share : normalized.replace(/[\\/]+[^\\/]+$/, '');
  const separator = normalized.includes('\\') ? '\\' : '/';
  const pieces = normalized.split(/[\\/]/).filter(Boolean);
  if (pieces.length <= 1) {
    return separator === '\\'
      ? normalized.slice(0, 2) || normalized
      : '/';
  }
  const parent = pieces.slice(0, -1).join(separator);
  if (separator === '\\' && /^[A-Za-z]:/.test(normalized)) {
    return `${normalized.slice(0, 2)}\\${parent.slice(2).replace(/^\\+/, '')}`;
  }
  return parent.startsWith(separator) ? parent : `${separator}${parent}`;
}

function pathSegments(path) {
  if (!path) return [];
  const separator = path.includes('\\') ? '\\' : '/';
  if (separator === '\\') {
    // a drive, or the share of a network folder: \\server\share is one place, not two folders
    const root = path.match(/^(?:[A-Za-z]:|\\\\[^\\/]+(?:[\\/][^\\/]+)?)/)?.[0] ?? '';
    const rest = path.slice(root.length).split(/[\\/]/).filter(Boolean);
    return root ? [root, ...rest] : rest;
  }
  return ['/', ...path.split('/').filter(Boolean)];
}

function stripWindowsVerbatimPrefix(path) {
  const raw = String(path || '');
  if (!raw) return '';
  if (raw.startsWith('\\\\?\\UNC\\')) return `\\\\${raw.slice('\\\\?\\UNC\\'.length)}`;
  if (raw.startsWith('\\\\?\\')) return raw.slice('\\\\?\\'.length);
  if (raw.startsWith('\\?\\UNC\\')) return `\\\\${raw.slice('\\?\\UNC\\'.length)}`;
  if (raw.startsWith('\\?\\')) return raw.slice('\\?\\'.length);
  return raw;
}

function normalizeLocalPath(path, fallbackPath = '') {
  const raw = stripWindowsVerbatimPrefix(path);
  if (!raw) return stripWindowsVerbatimPrefix(fallbackPath);
  if (/^[A-Za-z]:$/.test(raw)) return `${raw}\\`;
  if (/^[A-Za-z]:[\\/]/.test(raw)) return raw.replace(/\//g, '\\');
  return raw;
}

function joinLocalPath(basePath, name) {
  const base = normalizeLocalPath(basePath);
  const trimmedBase = String(base || '').replace(/[\\/]+$/, '');
  if (!trimmedBase) return normalizeLocalPath(name);
  const separator = trimmedBase.includes('\\') ? '\\' : '/';
  if (/^[A-Za-z]:$/.test(trimmedBase)) return `${trimmedBase}\\${name}`;
  if (trimmedBase === '/') return `/${name}`;
  return `${trimmedBase}${separator}${name}`;
}

function formatLocalError(error) {
  return String(error?.message || error || 'Unknown error');
}


function parseDroppedRemotePaths(dataTransfer) {
  if (!dataTransfer) return [];
  const collected = [];

  const encoded = dataTransfer.getData('application/x-firesend-remote-paths');
  if (encoded) {
    try {
      const parsed = JSON.parse(encoded);
      if (Array.isArray(parsed)) {
        parsed
          .map((value) => String(value || '').trim())
          .filter(Boolean)
          .forEach((value) => collected.push(value));
      }
    } catch {
      // Ignore malformed custom payload.
    }
  }

  const plainText = dataTransfer.getData('text/plain');
  if (plainText) {
    plainText
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
      .forEach((line) => {
        if (line.startsWith('firesend-remote:')) {
          const raw = line.slice('firesend-remote:'.length).trim();
          if (raw) collected.push(raw);
        }
      });
  }

  if (!collected.length) {
    const dragTypes = Array.from(dataTransfer.types || []);
    const hasOsFiles = dragTypes.includes('Files') || dragTypes.includes('text/uri-list');
    if (!hasOsFiles && plainText) {
      // Fallback for runtimes that drop custom MIME types:
      // treat pure POSIX absolute paths as remote drag payload.
      const lines = plainText
        .split(/\r?\n/)
        .map((line) => line.trim())
        .filter(Boolean);
      const looksRemote = lines.length > 0 && lines.every((line) => line.startsWith('/') && !/^[A-Za-z]:[\\/]/.test(line));
      if (looksRemote) {
        lines.forEach((line) => collected.push(line));
      }
    }
  }

  return [...new Set(collected.map((value) => String(value || '').trim()).filter(Boolean))];
}

const nameCollator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
const typeCollator = new Intl.Collator(undefined, { sensitivity: 'base' });

function sortEntries(entries = [], sortKey = 'name', sortDirection = 'asc') {
  const factor = sortDirection === 'desc' ? -1 : 1;
  return [...entries].sort((left, right) => {
    if (left.type !== right.type) return left.type === 'dir' ? -1 : 1;
    let comparison = 0;
    if (sortKey === 'size') {
      comparison = Number(left.size ?? 0) - Number(right.size ?? 0);
    } else if (sortKey === 'mtime') {
      comparison = Number(left.mtime ?? 0) - Number(right.mtime ?? 0);
    } else if (sortKey === 'type') {
      comparison = typeCollator.compare(String(left.type || ''), String(right.type || ''));
    } else {
      comparison = nameCollator.compare(String(left.name || ''), String(right.name || ''));
    }
    if (comparison === 0) {
      comparison = nameCollator.compare(String(left.name || ''), String(right.name || ''));
    }
    return comparison * factor;
  });
}

const NON_UTF8_TITLE = 'This name is not valid UTF-8, so FireSend cannot open, copy or move it. Rename it with another tool first.';
const LOCAL_VIRTUALIZE_THRESHOLD = 120;
const LOCAL_COLUMN_STORAGE_KEY = 'firesend.local.columns.v1';
const LOCAL_COLUMN_DEFAULTS = {
  size: 85,
  type: 56,
  modified: 140,
};
const LOCAL_COLUMN_BOUNDS = {
  size: [40, 400],
  type: [40, 400],
  modified: [50, 400],
};

function clampLocalColumn(column, width) {
  const [min, max] = LOCAL_COLUMN_BOUNDS[column] || [40, 400];
  const value = Number(width);
  if (!Number.isFinite(value)) return LOCAL_COLUMN_DEFAULTS[column];
  return Math.max(min, Math.min(max, Math.round(value)));
}

function loadLocalColumnWidths() {
  if (typeof window === 'undefined') return { ...LOCAL_COLUMN_DEFAULTS };
  try {
    const parsed = JSON.parse(window.localStorage.getItem(LOCAL_COLUMN_STORAGE_KEY) || '{}');
    return {
      size: clampLocalColumn('size', parsed.size ?? LOCAL_COLUMN_DEFAULTS.size),
      type: clampLocalColumn('type', parsed.type ?? LOCAL_COLUMN_DEFAULTS.type),
      modified: clampLocalColumn('modified', parsed.modified ?? LOCAL_COLUMN_DEFAULTS.modified),
    };
  } catch {
    return { ...LOCAL_COLUMN_DEFAULTS };
  }
}

// PERF: LocalFileRow defined at module scope + React.memo.
// Works identically to FileRow in FileBrowser — only the row with changed
// selected/dragging state re-renders when the virtualizer scrolls.
const LocalFileRow = memo(function LocalFileRow({
  entry,
  selected,
  tableColumns,
  directorySizes,
  directorySizesTruncated,
  filesizeDisplayFormat,
  datetimeDisplayFormat,
  draggingPath,
  dropTargetPath,
  onSelect,
  onDoubleClick,
  onDragStart,
  onDragEnd,
  onContextMenu,
}) {
  const isDragging = draggingPath === entry.path;
  const isDropTarget = Boolean(dropTargetPath && dropTargetPath === entry.path && entry.type === 'dir');
  // The backend flags a name that is not valid UTF-8 (Linux) and refuses every action on it, so the row is inert.
  const blocked = Boolean(entry.nonUtf8Name);
  return (
    <div
      className={`grid-row fs-file-row${isDragging ? ' fs-file-row--dragging' : ''}${isDropTarget ? ' fs-file-row--drop-target' : ''}${selected ? ' fs-file-row--selected selected' : ''}`}
      data-local-drop-target={blocked ? 'false' : 'true'}
      data-entry-type={entry.type}
      data-entry-path={entry.path}
      aria-disabled={blocked || undefined}
      title={blocked ? NON_UTF8_TITLE : undefined}
      draggable={!blocked}
      onClick={(event) => {
        if (blocked || event?.target?.closest?.('input[type="checkbox"]')) return;
        onSelect(entry.path, event.ctrlKey || event.metaKey, undefined, event.shiftKey);
      }}
      onDragStart={(event) => onDragStart(event, entry, selected)}
      onDragEnd={onDragEnd}
      onDoubleClick={(event) => { if (!blocked) onDoubleClick(entry, event); }}
      onContextMenu={(event) => {
        event.preventDefault();
        event.stopPropagation();
        if (!blocked) onContextMenu(event.clientX, event.clientY, entry);
      }}
      style={{ gridTemplateColumns: tableColumns }}
    >
      <label onClick={(e) => e.stopPropagation()}>
        <input
          type="checkbox"
          aria-label={`Select ${entry.name}`}
          checked={selected}
          disabled={blocked}
          onChange={(event) => onSelect(entry.path, false, event.target.checked, event.nativeEvent?.shiftKey)}
        />
      </label>
      <span className="fs-file-name" title={entry.path}>
        <FileTypeIcon entryType={entry.type} name={entry.name} size={18} />
        <span className="fs-path-truncate" title={entry.name}>{entry.name}</span>
      </span>
      <span className="fs-file-cell fs-file-size">
        {entry.type === 'dir'
          ? (directorySizes?.[entry.path] === null ? '...' : directorySizes?.[entry.path] === undefined ? ''
            : formatSize(directorySizes[entry.path], filesizeDisplayFormat, { truncated: directorySizesTruncated?.has(entry.path) }))
          : formatSize(entry.size, filesizeDisplayFormat)}
      </span>
      <span className="fs-file-cell">{entry.type}</span>
      <span className="fs-file-cell">{formatDateTime(entry.mtime, datetimeDisplayFormat)}</span>
    </div>
  );
});

const LocalBrowser = memo(function LocalBrowser({
  refreshToken = 0,
  onListed = null,
  onLog,
  onQueueUpload,
  onQueueDownload = null,
  onPathChange,
  remoteTargetPath = '/',
  frameless = false,
  externalPath = null,
  uploadEnabled = true,
  extraActions = null,
  onSyncFolder = null,
  onSelectionStatsChange = null,
  onOpenFile = null,
}) {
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
  const { fileManager, trash } = platformWords(usePlatform(client));
  const revealLabel = `Show in ${fileManager}`;
  const dialogs = useDialogs();

  const [currentPath, setCurrentPath] = useState('');
  const [entries, setEntries] = useState([]);
  const [selectedPaths, setSelectedPaths] = useState(new Set());
  // Callbacks that must stay the same read what is shown from here. Two that are made anew at different times keep each
  // other's old versions alive in a chain, each with a whole listing.
  const shownRef = useRef({ visibleEntries: [], selectedEntries: [], selectedPaths: new Set(), searchResults: null, history: [], forwardStack: [] });
  const [filterText, setFilterText] = useState('');
  const [debouncedFilter, setDebouncedFilter] = useState('');
  const [searchQuery, setSearchQuery] = useState('');
  const [loading, setLoading] = useState(false);
  const [backgroundRefreshing, setBackgroundRefreshing] = useState(false);
  const [listError, setListError] = useState('');
  const { showHidden, searchRow, pinnedRow, folderSizes, doubleClick, askBeforeDelete } = usePrefs();
  const [sortKey, setSortKey] = useState('name');
  const [sortDirection, setSortDirection] = useState('asc');
  const [history, setHistory] = useState([]);
  const [forwardStack, setForwardStack] = useState([]);
  const [pathInput, setPathInput] = useState('');
  const [addressBarFocused, setAddressBarFocused] = useState(false);
  const [columnWidths, setColumnWidths] = useState(() => loadLocalColumnWidths());
  const [inlineStatus, setInlineStatus] = useState(null);
  const [dropMode, setDropMode] = useState(null);
  const [dropTargetPath, setDropTargetPath] = useState('');
  const [contextMenu, setContextMenu] = useState(null);
  const [draggingPath, setDraggingPath] = useState('');
  const [batchRenameState, setBatchRenameState] = useState({ open: false, files: [] });
  const currentPathRef = useRef('');
  const filterTimerRef = useRef(null);
  const inlineStatusTimerRef = useRef(null);
  const fileListViewportRef = useRef(null);
  const resizeStateRef = useRef(null);
  const addressInputRef = useRef(null);
  const directoryCacheRef = useRef(new Map());
  const loadRequestIdRef = useRef(0);
  const listingRef = useRef(false);
  const undoRef = useRef(null);
  const contextMenuOwnerRef = useRef(`local-${Math.random().toString(36).slice(2)}`);
  const lastSelectedPathRef = useRef(null);
  const rootRef = useRef(null);
  const dragEnterCountRef = useRef(0);

  const tableColumns = useMemo(
    () => `18px minmax(110px,1fr) minmax(64px,${columnWidths.size}px) ${typeColumn(columnWidths.type)} ${dateColumn(columnWidths.modified)}`,
    [columnWidths.modified, columnWidths.size, columnWidths.type],
  );

  // Debounce filter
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
    if (typeof window === 'undefined') return;
    window.localStorage.setItem(LOCAL_COLUMN_STORAGE_KEY, JSON.stringify(columnWidths));
  }, [columnWidths]);

  const appendLog = useCallback((message, type = 'info') => {
    onLog?.(message, type);
  }, [onLog]);

  const { searchResults, setSearchResults, searchSummary, isSearching, runSearch, stopSearch } = usePaneSearch({
    search: client.local.search,
    pathRef: currentPathRef,
    scope: currentPath,
    query: searchQuery,
    label: 'Local search',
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

  const pushInlineStatus = useCallback((message, tone = 'info', timeout = 2600) => {
    setInlineStatus({ message, tone });
    if (inlineStatusTimerRef.current) clearTimeout(inlineStatusTimerRef.current);
    inlineStatusTimerRef.current = setTimeout(() => {
      inlineStatusTimerRef.current = null;
      setInlineStatus(null);
    }, timeout);
  }, []);

  const rememberDirectory = useCallback((path, payload) => {
    const key = normalizeLocalPath(path);
    if (!key) return;
    const cache = directoryCacheRef.current;
    cache.set(key, {
      ...payload,
      savedAt: Date.now(),
    });
    if (cache.size > 48) {
      const oldestKey = cache.keys().next().value;
      if (oldestKey) cache.delete(oldestKey);
    }
  }, []);

  const loadEntries = useCallback(async (path = null, { pushHistory = true, clearSearch = false, silent = false, onMoved } = {}) => {
    const previousPath = currentPathRef.current;
    const requestedPath = normalizeLocalPath(path, currentPathRef.current);
    const requestId = loadRequestIdRef.current + 1;
    loadRequestIdRef.current = requestId;
    listingRef.current = true;
    const cached = directoryCacheRef.current.get(requestedPath);
    // The way back and forward changes with what is shown, not with the answer: the next click may come before that.
    // When the folder cannot be read, all of it is as before, also when a refresh of it took over the question.
    const undo = (requestedPath === previousPath && undoRef.current) || {
      path: previousPath, listing: directoryCacheRef.current.get(normalizeLocalPath(previousPath)), back: shownRef.current.history, forward: shownRef.current.forwardStack,
      search: shownRef.current.searchResults, selected: shownRef.current.selectedPaths,
    };
    undoRef.current = undo;
    let moved = false;
    const move = () => {
      if (moved) return;
      moved = true;
      undo.moved = true;
      if (pushHistory && previousPath) {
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
      if (previousPath && cachedPath !== previousPath) {
        setSelectedPaths(new Set());
      }
      clearOnce();
      if (cachedPath !== previousPath) move();
      onPathChange?.(cachedPath);
    }
    if (!silent) {
      setLoading(!cached);
      if (cached) setBackgroundRefreshing(true);
    }
    try {
      const payload = await client.local.list(path);
      if (requestId !== loadRequestIdRef.current) return null;
      const nextPath = payload.realPath || path || '';
      const nextEntries = payload.list || [];
      rememberDirectory(nextPath, payload);
      onListed?.(nextPath, nextEntries);
      setListError('');
      setEntries((prev) => (entriesEqual(prev, nextEntries) ? prev : nextEntries));
      const shownPath = currentPathRef.current;
      setCurrentPath(nextPath);
      currentPathRef.current = nextPath;
      // What was selected since the folder is on screen stays, also when it came from the cache first.
      if (shownPath && nextPath !== shownPath) {
        setSelectedPaths(new Set());
      } else {
        setSelectedPaths((prev) => {
          // Search results come from the folders below, too.
          if (!prev.size || (shownRef.current.searchResults && !clear)) return prev;
          const nextSet = new Set(nextEntries.map((e) => e.path));
          const updated = new Set();
          prev.forEach((p) => {
            if (nextSet.has(p)) updated.add(p);
          });
          return updated.size === prev.size ? prev : updated;
        });
      }
      clearOnce();
      if (nextPath !== previousPath) move();
      onPathChange?.(nextPath);
      return true;
    } catch (error) {
      if (requestId !== loadRequestIdRef.current) return null;
      if (!silent || undo.moved) {
        appendLog(`Failed to open local path: ${String(error?.message || error)}`, 'error');
        if (undo.moved && undo.listing) {
          setEntries(undo.listing.list || []);
          setCurrentPath(undo.path);
          currentPathRef.current = undo.path;
          directoryCacheRef.current.delete(requestedPath);
          setSelectedPaths(undo.selected);
          setSearchResults((newer) => newer ?? undo.search);
          setHistory(undo.back);
          setForwardStack(undo.forward);
          onPathChange?.(undo.path);
          pushInlineStatus(`Could not open ${requestedPath}: ${String(error?.message || error)}`, 'error');
        } else {
          setListError(String(error?.message || error));
          // The tree has chosen the folder already: downloads go to the one that is shown.
          if (previousPath) onPathChange?.(previousPath);
        }
      }
      return false;
    } finally {
      if (requestId === loadRequestIdRef.current) {
        listingRef.current = false;
        undoRef.current = null;
        setLoading(false);
        setBackgroundRefreshing(false);
      }
    }
  }, [pushInlineStatus, appendLog, client.local, onListed, onPathChange, rememberDirectory, setSearchResults]);

  const resolveHoveredLocalDropTarget = useCallback((target, clientX = null, clientY = null) => {
    let hovered = target?.closest?.('[data-local-drop-target="true"]');
    if (!hovered && typeof document !== 'undefined' && Number.isFinite(clientX) && Number.isFinite(clientY)) {
      const el = document.elementFromPoint(clientX, clientY);
      hovered = el?.closest?.('[data-local-drop-target="true"]');
    }
    if (!hovered) return normalizeLocalPath(currentPathRef.current);
    const entryType = String(hovered.getAttribute('data-entry-type') || '').toLowerCase();
    const entryPath = normalizeLocalPath(hovered.getAttribute('data-entry-path') || currentPathRef.current);
    return entryType === 'dir' ? entryPath : normalizeLocalPath(currentPathRef.current);
  }, []);

  useEffect(() => {
    loadEntries(null, { pushHistory: false }).catch(() => { });
  }, [loadEntries]);

  useEffect(() => {
    if (refreshToken === 0) return undefined;
    // Never over a listing that still runs: a slow one would never be shown.
    let timer = 0;
    const refreshNow = () => {
      timer = listingRef.current ? setTimeout(refreshNow, 300) : 0;
      if (!timer) loadEntries(currentPathRef.current, { pushHistory: false, silent: true }).catch(() => {});
    };
    refreshNow();
    return () => clearTimeout(timer);
  }, [loadEntries, refreshToken]);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    let cancelled = false;

    const performSilentRefresh = () => {
      if (cancelled) return;
      if (outOfSight()) return;
      if (shownRef.current.selectedEntries.length > 0 || contextMenu) return;
      // A slow listing would never be shown if every refresh overtook it.
      if (listingRef.current) return;
      loadEntries(currentPathRef.current, { pushHistory: false, silent: true }).catch(() => {});
    };

    // 10s idle polling loop
    const timer = window.setInterval(performSilentRefresh, 10000);

    // Instant refresh when user switches focus to FireSend
    const handleFocus = () => {
      performSilentRefresh();
    };

    // Instant refresh when tab / window becomes visible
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
  }, [contextMenu, loadEntries]);

  useEffect(() => {
    if (!externalPath) return;
    if (currentPathRef.current === externalPath) return;
    loadEntries(externalPath, { pushHistory: false, clearSearch: true }).catch(() => { });
  }, [externalPath, loadEntries]);

  useEffect(() => {
    setPathInput(currentPath || '');
  }, [currentPath]);

  const visibleEntries = useMemo(() => {
    const source = searchResults ?? entries;
    const query = debouncedFilter.trim().toLowerCase();
    const filtered = source.filter((entry) => {
      if (!showHidden && entry.isHidden) return false;
      if (!query) return true;
      return String(entry.name || '').toLowerCase().includes(query);
    });
    return sortEntries(filtered, sortKey, sortDirection);
  }, [entries, debouncedFilter, searchResults, showHidden, sortDirection, sortKey]);

  // PERF: @tanstack/react-virtual — replaces react-window for the local file list.
  const localRowVirtualizer = useVirtualizer({
    count: visibleEntries.length,
    getScrollElement: () => fileListViewportRef.current,
    estimateSize: () => document.documentElement.dataset.density === 'compact' ? 24 : 28,
    overscan: 10,
    getItemKey: (index) => visibleEntries[index]?.path ?? index,
  });

  const renderedRows = localRowVirtualizer.getVirtualItems();
  const firstRow = renderedRows[0]?.index ?? 0;
  const lastRow = renderedRows[renderedRows.length - 1]?.index ?? -1;
  const renderedEntries = useMemo(() => visibleEntries.slice(firstRow, lastRow + 1), [firstRow, lastRow, visibleEntries]);

  const fetchLocalDirSize = useCallback((path) => client.local.dirSize(path), [client.local]);
  const isLocalDir = useCallback((entry) => entry.type === 'dir', []);
  const getLocalEntryPath = useCallback((entry) => entry.path, []);

  const {
    directorySizes,
    directorySizesTruncated,
  } = useDirectorySizes({
    entries: renderedEntries,
    currentDirectoryKey: currentPath,
    fetchDirSize: fetchLocalDirSize,
    getPath: getLocalEntryPath,
    isDir: isLocalDir,
    enabled: folderSizes,
    mutationKey: refreshToken,
  });

  const selectedEntries = useMemo(() => {
    if (selectedPaths.size === 0) return [];
    const source = visibleEntries; // never act on a file that is not on screen
    if (source.length === 0) return [];

    if (selectedPaths.size <= 5 && source.length > 100) {
      const found = [];
      for (const entry of source) {
        if (selectedPaths.has(entry.path)) {
          found.push(entry);
          if (found.length === selectedPaths.size) break;
        }
      }
      return found;
    }

    const lookup = new Map(source.map((entry) => [entry.path, entry]));
    return [...selectedPaths].map((path) => lookup.get(path)).filter(Boolean);
  }, [selectedPaths, visibleEntries]);

  useEffect(() => {
    shownRef.current = { visibleEntries, selectedEntries, selectedPaths, searchResults, history, forwardStack };
  }, [forwardStack, history, searchResults, selectedEntries, selectedPaths, visibleEntries]);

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
        [column]: clampLocalColumn(column, state.startWidth + delta),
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

  const openContextMenuAt = useCallback((x, y, entry = null) => {
    announceGlobalContextMenu(contextMenuOwnerRef.current);
    const position = clampFloatingPanelPosition(x, y, { width: 230, height: 300 });
    setContextMenu({ x: position.x, y: position.y, entry });
  }, []);

  /** `open`: chosen in the menu, whatever a double-click does. */
  const handleEntryOpen = useCallback(async (entry, { ctrlKey: newWindow = false, open = false } = {}) => {
    if (entry.type === 'dir') {
      await loadEntries(entry.path, { clearSearch: true });
      return;
    }
    setSelectedPaths(new Set([entry.path]));
    if (doubleClick === 'transfer' && uploadEnabled && !newWindow && !open) {
      await onQueueUpload?.([entry.path], remoteTargetPath);
      return;
    }

    // Archives open in the in-app archive browser (browse/preview/extract),
    // symmetric with the remote side. The context menu still offers native
    // open / reveal for when the OS handler is preferred.
    if (typeof onOpenFile === 'function') {
      onOpenFile({
        ...entry,
        source: 'local',
        localPath: entry.path,
        path: entry.path,
      }, { newWindow });
      return;
    }
    await client.native.openPath(entry.path).catch(() => client.native.revealInFolder(entry.path).catch(() => {}));
  }, [client.native, doubleClick, loadEntries, onOpenFile, onQueueUpload, remoteTargetPath, uploadEnabled]);


  const navigateToPathInput = async () => {
    const targetPath = normalizeLocalPath(pathInput.trim().replace(/^"(.*)"$/, '$1'), currentPathRef.current);
    if (!targetPath) return;
    const opened = await loadEntries(targetPath, { clearSearch: true });
    // `null`: another folder was chosen meanwhile.
    if (opened !== false) return;
    // A refused folder or a file is not "missing"; the list shows their error.
    const missing = await client.local.list(targetPath).then(() => false, (error) => /\(os error [23]\)/.test(String(error?.message || error)));
    if (!missing) return;

    const createFolder = await dialogs.confirm({
      title: 'Path not found',
      message: `${targetPath} does not exist. Create it as a folder?`,
      confirmLabel: 'Create folder',
      cancelLabel: 'More options',
    });
    if (createFolder) {
      try {
        await client.local.createPath(targetPath, 'dir');
        appendLog(`Created folder ${targetPath}`, 'ok');
        await loadEntries(targetPath, { pushHistory: false, clearSearch: true });
      } catch (error) {
        appendLog(`Failed to create folder: ${String(error?.message || error)}`, 'error');
      }
      return;
    }

    const createFile = await dialogs.confirm({
      title: 'Create file instead?',
      message: `${targetPath} does not exist. Create it as a file instead?`,
      confirmLabel: 'Create file',
      cancelLabel: 'Cancel',
    });
    if (!createFile) return;
    try {
      await client.local.createPath(targetPath, 'file');
      appendLog(`Created file ${targetPath}`, 'ok');
      await loadEntries(localParent(targetPath), { pushHistory: false, clearSearch: true });
    } catch (error) {
      appendLog(`Failed to create file: ${String(error?.message || error)}`, 'error');
    }
  };

  const handleUploadSelected = async () => {
    if (!selectedEntries.length) return;
    try {
      await onQueueUpload?.(selectedEntries.map((entry) => entry.path), remoteTargetPath);
    } catch (error) {
      appendLog(`Upload queue failed: ${String(error?.message || error)}`, 'error');
    }
  };

  const promptForFolder = useCallback(async () => {
    const name = await dialogs.prompt({
      title: 'New folder',
      message: `Create a new folder inside ${currentPathRef.current || 'this location'}.`,
      inputLabel: 'Folder name',
      placeholder: 'New folder',
      confirmLabel: 'Create folder',
      cancelLabel: 'Cancel',
      requireValue: true,
    });
    const folderName = String(name || '').trim();
    if (!folderName) return;
    try {
      await client.local.createPath(joinLocalPath(currentPathRef.current, folderName), 'dir');
      appendLog(`Created folder ${folderName}`, 'ok');
      await loadEntries(currentPathRef.current, { pushHistory: false });
    } catch (error) {
      appendLog(`Failed to create folder: ${formatLocalError(error)}`, 'error');
    }
  }, [appendLog, client.local, dialogs, loadEntries]);

  const promptForFile = useCallback(async () => {
    const name = await dialogs.prompt({
      title: 'New file',
      message: `Create a new file inside ${currentPathRef.current || 'this location'}.`,
      inputLabel: 'File name',
      placeholder: 'notes.txt',
      confirmLabel: 'Create file',
      cancelLabel: 'Cancel',
      requireValue: true,
    });
    const fileName = String(name || '').trim();
    if (!fileName) return;
    try {
      await client.local.createPath(joinLocalPath(currentPathRef.current, fileName), 'file');
      appendLog(`Created file ${fileName}`, 'ok');
      await loadEntries(currentPathRef.current, { pushHistory: false });
    } catch (error) {
      appendLog(`Failed to create file: ${formatLocalError(error)}`, 'error');
    }
  }, [appendLog, client.local, dialogs, loadEntries]);

  const renameEntries = useCallback(async (targets) => {
    if (targets.length !== 1) return;
    const entry = targets[0];
    const nextName = await dialogs.prompt({
      title: 'Rename',
      message: `Rename ${entry.name}.`,
      inputLabel: 'New name',
      initialValue: entry.name,
      confirmLabel: 'Rename',
      cancelLabel: 'Cancel',
      requireValue: true,
    });
    const trimmed = String(nextName || '').trim();
    if (!trimmed || trimmed === entry.name) return;
    try {
      await client.local.rename(entry.path, trimmed);
      appendLog(`Renamed ${entry.name} to ${trimmed}`, 'ok');
      await loadEntries(currentPathRef.current, { pushHistory: false });
    } catch (error) {
      appendLog(`Rename failed: ${formatLocalError(error)}`, 'error');
    }
  }, [appendLog, client.local, dialogs, loadEntries]);

  const deleteEntries = useCallback(async (targets) => {
    if (!targets || !targets.length) return;
    const names = new Map(targets.map((entry) => [entry.path, entry.name]));
    const named = (paths) => (paths.length === 1 ? names.get(paths[0]) : `${paths.length} items`);
    const confirmed = !askBeforeDelete || await dialogs.confirm({
      title: targets.length === 1 ? 'Delete item' : 'Delete items',
      message: `Move ${named([...names.keys()])} to the ${trash}?`,
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      tone: 'danger',
    });
    if (!confirmed) return;

    // Returns what the Recycle Bin cannot take.
    const remove = async (paths, permanent) => {
      try {
        const { deleted, failed, notRecyclable } = await client.local.delete(paths, permanent);
        if (deleted.length) appendLog(permanent ? `Deleted ${named(deleted)}` : `Moved ${named(deleted)} to the ${trash}`, 'ok');
        failed.slice(0, 20).forEach(({ path, error }) => appendLog(`Delete failed for ${names.get(path)}: ${error}`, 'error'));
        if (failed.length > 20) appendLog(`Delete failed for ${failed.length - 20} more items`, 'error');
        return notRecyclable;
      } catch (error) {
        appendLog(`Delete failed: ${formatLocalError(error)}`, 'error');
        return [];
      }
    };
    const left = await remove([...names.keys()], false);
    if (left.length) {
      const paths = left.map(({ path }) => path);
      const forGood = await dialogs.confirm({
        title: 'Delete for good',
        message: `${named(paths)} cannot go to the ${trash}: ${left[0].error.replace(/\.$/, '')}. Delete for good? This cannot be undone.`,
        confirmLabel: 'Delete for good',
        cancelLabel: 'Keep',
        tone: 'danger',
      });
      if (forGood) await remove(paths, true);
    }

    await loadEntries(currentPathRef.current, { pushHistory: false, silent: true });
    setSelectedPaths((prev) => {
      const next = new Set(prev);
      targets.forEach((t) => next.delete(t.path));
      return next;
    });
  }, [appendLog, askBeforeDelete, client.local, dialogs, loadEntries, trash]);

  const deleteSelected = useCallback(async () => {
    await deleteEntries(shownRef.current.selectedEntries);
  }, [deleteEntries]);

  const markListInUse = useDeleteKey(selectedEntries.length > 0, deleteSelected);

  const handleLocalDragStart = useCallback((event, entry, selected) => {
    const { selectedEntries, selectedPaths } = shownRef.current;
    const selectedList = (selected && selectedPaths instanceof Set && selectedPaths.has(entry.path))
      ? selectedEntries.map(({ path }) => path)
      : [entry.path];
    const payloadPaths = selectedList.filter(Boolean);
    if (!payloadPaths.length && entry?.path) payloadPaths.push(entry.path);

    dragDropStore.startLocalDrag(payloadPaths, currentPathRef.current);
    event.dataTransfer.effectAllowed = 'copyMove';
    event.dataTransfer.setData('application/x-firesend-local-paths', JSON.stringify(payloadPaths));
    event.dataTransfer.setData('text/plain', payloadPaths.join('\n'));
    event.dataTransfer.setData(
      'text/uri-list',
      payloadPaths
        .map((value) => `file:///${String(value || '').replace(/\\/g, '/').replace(/^\/+/, '')}`)
        .join('\n'),
    );
    setDraggingPath(entry.path);
  }, []);

  const handleLocalDragEnd = useCallback(() => {
    dragDropStore.clearDrag();
    setDraggingPath('');
  }, []);

  // ── OS / Remote → LocalBrowser drop ──
  const osDragOver = Boolean(dropMode);

  const handleOsDragOver = useCallback((event) => {
    const activeDrag = dragDropStore.getActiveDrag();
    if (activeDrag?.type === 'local') return; // this list's own files, let go where they were
    const lowerTypes = Array.from(event.dataTransfer?.types || []).map((t) => String(t).toLowerCase());

    const hasRemotePayload = activeDrag?.type === 'remote'
      || lowerTypes.includes('application/x-firesend-remote-paths')
      || lowerTypes.includes('application/x-firesend-remote-text');

    const hasLocalPayload = activeDrag?.type === 'local'
      || lowerTypes.includes('application/x-firesend-local-paths')
      || lowerTypes.includes('files')
      || lowerTypes.includes('text/uri-list');

    const nextMode = hasRemotePayload
      ? 'download'
      : (hasLocalPayload ? 'upload' : (lowerTypes.includes('text/plain') || lowerTypes.length === 0 ? 'upload' : null));

    if (!nextMode) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
    setDropMode(nextMode);
    setDropTargetPath(resolveHoveredLocalDropTarget(event.target, event.clientX, event.clientY));
  }, [resolveHoveredLocalDropTarget]);

  const handleOsDragEnter = useCallback((event) => {
    dragEnterCountRef.current += 1;
    handleOsDragOver(event);
  }, [handleOsDragOver]);

  const handleOsDragLeave = useCallback((event) => {
    event.preventDefault();
    event.stopPropagation();
    dragEnterCountRef.current = Math.max(0, dragEnterCountRef.current - 1);
    if (dragEnterCountRef.current === 0) {
      setDropMode(null);
      setDropTargetPath('');
    }
  }, []);

  const handleOsDrop = useCallback(async (event) => {
    event.preventDefault();
    event.stopPropagation();
    dragEnterCountRef.current = 0;
    setDropMode(null);
    const localDropTargetPath = resolveHoveredLocalDropTarget(event.target, event.clientX, event.clientY);
    setDropTargetPath('');

    const activeDrag = dragDropStore.getActiveDrag();

    // Check for Remote -> Local drop (Download)
    let remotePaths = [];
    if (activeDrag?.type === 'remote' && activeDrag.paths?.length) {
      remotePaths = [...activeDrag.paths];
    } else {
      remotePaths = parseDroppedRemotePaths(event.dataTransfer);
    }

    if (remotePaths.length) {
      dragDropStore.clearDragImmediately();
      const localTargetPath = normalizeLocalPath(localDropTargetPath || currentPathRef.current);
      if (!localTargetPath) {
        pushInlineStatus('Navigate to a local folder first.', 'warn');
        appendLog('Navigate to a local folder first.', 'warn');
        return;
      }
      try {
        await onQueueDownload?.(remotePaths, localTargetPath);
      } catch (error) {
        appendLog(`Drop download failed: ${String(error?.message || error)}`, 'error');
      }
      return;
    }

    // Check for OS files drop
    if (activeDrag?.type === 'local') {
      dragDropStore.clearDragImmediately();
      return;
    }
    let osPaths = [];
    if (event.dataTransfer.files?.length) {
      osPaths = await droppedFilePaths(event.dataTransfer);
    } else {
      const uriList = event.dataTransfer.getData('text/uri-list');
      if (uriList) {
        uriList.split(/\r?\n/).forEach((line) => {
          const trimmed = line.trim();
          if (!trimmed || trimmed.startsWith('#')) return;
          if (trimmed.startsWith('file:///')) {
            const decoded = decodeURIComponent(trimmed.slice(8));
            const path = stripWindowsVerbatimPrefix(/^([A-Za-z]:|[\\/])/.test(decoded) ? decoded.replace(/\//g, '\\') : `/${decoded}`);
            if (path) osPaths.push(path);
          }
        });
      } else {
        osPaths = await droppedFilePaths(event.dataTransfer);
      }
    }
    dragDropStore.clearDragImmediately();

    if (!osPaths.length) {
      appendLog('No file paths were detected in the drop payload.', 'warn');
      return;
    }

    try {
      await onQueueUpload(osPaths, remoteTargetPath);
    } catch (error) {
      appendLog(`Drop upload failed: ${String(error?.message || error)}`, 'error');
    }
  }, [appendLog, onQueueDownload, onQueueUpload, pushInlineStatus, remoteTargetPath, resolveHoveredLocalDropTarget]);


  const segments = useMemo(() => pathSegments(currentPath), [currentPath]);

  const contextTargets = useMemo(() => {
    if (!contextMenu?.entry) return selectedEntries;
    if (selectedPaths.has(contextMenu.entry.path) && selectedEntries.length) return selectedEntries;
    return [contextMenu.entry];
  }, [contextMenu, selectedEntries, selectedPaths]);

  const contextSingleTarget = contextTargets.length === 1 ? contextTargets[0] : null;

  const toggleSort = (nextKey) => {
    setSortDirection((previousDirection) => {
      if (sortKey === nextKey) {
        return previousDirection === 'asc' ? 'desc' : 'asc';
      }
      return 'asc';
    });
    setSortKey(nextKey);
  };

  // PERF: Stable callbacks for LocalFileRow memo — created once, passed as stable refs.
  const handleLocalRowSelect = useCallback((path, toggleMulti = false, explicitChecked = undefined, range = false) => {
    setSelectedPaths((current) => {
      const keys = shownRef.current.visibleEntries.filter((entry) => !entry.nonUtf8Name).map((entry) => entry.path);
      if (range && lastSelectedPathRef.current) {
        const anchorIndex = keys.indexOf(lastSelectedPathRef.current);
        const targetIndex = keys.indexOf(path);
        if (anchorIndex >= 0 && targetIndex >= 0) {
          const [start, end] = anchorIndex < targetIndex ? [anchorIndex, targetIndex] : [targetIndex, anchorIndex];
          const rangeSet = new Set(keys.slice(start, end + 1));
          return new Set([...current, ...rangeSet]);
        }
      }
      lastSelectedPathRef.current = path;
      if (explicitChecked !== undefined) {
        const next = new Set(current);
        if (explicitChecked) next.add(path);
        else next.delete(path);
        return next;
      }
      if (toggleMulti) {
        const next = new Set(current);
        if (next.has(path)) next.delete(path);
        else next.add(path);
        return next;
      }
      return new Set([path]);
    });
  }, []);

  const toggleSelectAll = (event) => {
    setSelectedPaths(new Set(event.target.checked ? visibleEntries.filter((entry) => !entry.nonUtf8Name).map((entry) => entry.path) : []));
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

  const handleUp = useCallback(async () => {
    const parent = localParent(currentPathRef.current);
    if (parent && parent !== currentPathRef.current) {
      await loadEntries(parent, { clearSearch: true });
    }
  }, [loadEntries]);

  const handleLocalRowContextMenu = useCallback((x, y, entry) => {
    setSelectedPaths((current) => {
      if (current.has(entry.path)) return current;
      return new Set([entry.path]);
    });
    openContextMenuAt(x, y, entry);
  }, [openContextMenuAt]);

  return (
    <div
      ref={rootRef}
      className={`fs-browser fs-local-browser${frameless ? '' : ' fs-browser--framed'}`}
      onPointerDownCapture={markListInUse}
      onDragEnter={handleOsDragEnter}
      onDragOver={handleOsDragOver}
      onDragLeave={handleOsDragLeave}
      onDrop={handleOsDrop}
      onContextMenu={(event) => {
        if (event.target?.closest?.('.fs-file-row')) return;
        event.preventDefault();
        event.stopPropagation();
        openContextMenuAt(event.clientX, event.clientY, null);
      }}
    >
      {/* OS / Remote drag-and-drop overlay */}
      {osDragOver && (
        <div className="fs-drop-overlay">
          <div className="fs-drop-overlay__label">
            <div>{dropMode === 'download' ? 'Drop to download' : 'Drop to upload'}</div>
            <div className="fs-drop-overlay__sub">
              {dropMode === 'download'
                ? `to ${dropTargetPath || currentPathRef.current || '(local folder not loaded)'}`
                : `to ${remoteTargetPath || '/'}`}
            </div>
          </div>
        </div>
      )}

      <div className="fs-pane-bar">
        <div className="fs-pane-row">
          <IconButton
            variant="icon"
            disabled={!history.length}
            onClick={handleBack}
            title="Back" aria-label="Back"
          >
            <AppIcon name="back" />
          </IconButton>
          <IconButton
            variant="icon"
            disabled={!forwardStack.length}
            onClick={handleForward}
            title="Forward" aria-label="Forward"
          >
            <AppIcon name="forward" />
          </IconButton>
          <IconButton
            variant="icon"
            onClick={handleUp}
            title="Up" aria-label="Up"
          >
            <AppIcon name="up" />
          </IconButton>
          {/* Win11-style unified address bar */}
          <div
            className={`fs-address-bar${addressBarFocused ? ' fs-address-bar--editing' : ''}`}
            onClick={() => {
              if (!addressBarFocused) {
                setAddressBarFocused(true);
                requestAnimationFrame(() => addressInputRef.current?.select());
              }
            }}
          >
            {addressBarFocused ? (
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
                  if (event.relatedTarget?.dataset?.addressBarAction) return;
                  setPathInput(currentPath);
                  setAddressBarFocused(false);
                }}
                placeholder={currentPath.startsWith('/') ? '/path/to/folder' : 'C:\\path\\to\\folder'}
                variant="address-bar"
                autoFocus
              />
            ) : (
              <div className="fs-address-bar__breadcrumbs">
                {segments.map((segment, index) => {
                  const separator = currentPath.includes('\\') ? '\\' : '/';
                  const crumbPath = separator === '\\'
                    ? `${segments.slice(0, index + 1).join('\\')}${index === 0 ? '\\' : ''}`
                    : `/${segments.slice(1, index + 1).join('/')}`;
                  return (
                    <span key={`${segment}-${index}`}>
                      {index > 0 && segments[index - 1] !== '/' && <span className="fs-address-bar__sep">{separator}</span>}
                      <button
                        type="button"
                        title={crumbPath}
                        onClick={(event) => { event.stopPropagation(); loadEntries(crumbPath, { clearSearch: true }); }}
                        className={`fs-breadcrumb${index === segments.length - 1 ? ' fs-breadcrumb--active' : ''}`}
                      >
                        {segment}
                      </button>
                    </span>
                  );
                })}
              </div>
            )}
            {/* Refresh / Go icon inside bar */}
            <button
              type="button"
              data-address-bar-action="true"
              title={loading ? 'Loading...' : addressBarFocused ? 'Go' : 'Refresh'}
              aria-label={addressBarFocused ? 'Go' : 'Refresh'}
              disabled={loading}
              className="fs-address-bar__action"
              onClick={(event) => {
                event.stopPropagation();
                if (addressBarFocused) {
                  setAddressBarFocused(false);
                  navigateToPathInput();
                } else {
                  loadEntries(currentPathRef.current, { pushHistory: false });
                }
              }}
            >
              <AppIcon name={addressBarFocused ? 'goto' : 'refresh'} size={14} />
            </button>
          </div>
        </div>
        <div className="fs-pane-row fs-pane-actions">
          <IconButton
            variant="icon" wide className="fs-pane-upload"
            onClick={handleUploadSelected}
            title={selectedEntries.length ? `Upload ${selectedEntries.length} item${selectedEntries.length === 1 ? '' : 's'} to ${remoteTargetPath || '/'}` : `Select items to upload to ${remoteTargetPath || '/'}`}
            aria-label="Upload selected"
            disabled={!selectedEntries.length || !uploadEnabled}
          >
            Upload{selectedEntries.length > 0 ? ` (${selectedEntries.length})` : ''}
          </IconButton>
          <IconButton
            variant="icon"
            onClick={async () => {
              const path = selectedEntries[0]?.path || currentPath;
              if (path) await client.native.revealInFolder(path);
            }}
            title={revealLabel}
            aria-label={revealLabel}
          >
            <AppIcon name="folder-open" />
          </IconButton>

          {onSyncFolder && (
            <IconButton
              variant="icon"
              onClick={() => {
                const path = selectedEntries[0]?.path || currentPath;
                if (path) onSyncFolder(path);
              }}
              title="Watch this folder"
              aria-label="Auto-Sync folder"
            >
              <AppIcon name="sync" />
            </IconButton>
          )}

          <IconButton
            variant="icon"
            onClick={deleteSelected}
            disabled={selectedEntries.length === 0}
            title={selectedEntries.length ? `Delete ${selectedEntries.length} selected local item(s)` : 'Select items to delete'}
            aria-label="Delete selected"
          >
            <AppIcon name="delete" />
          </IconButton>
          {extraActions}
          <div className={`fs-pane-row fs-pane-status${searchResults ? '' : ' fs-pane-status--count'}`} data-selected={selectedEntries.length || ''}>
            <span>
              {searchResults
                ? `${searchSummary || `${visibleEntries.length} found`}${selectedEntries.length ? `, ${selectedEntries.length} selected` : ''}`
                : itemCount('Local', visibleEntries.length, selectedEntries.length)}
            </span>
            <IconButton
              variant="icon"
              aria-label="Show hidden files" title="Show hidden files"
              aria-pressed={showHidden}
              onClick={() => setPrefs({ showHidden: !showHidden })}
            >
              <AppIcon name="eye" />
            </IconButton>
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
          <IconButton title={isSearching ? 'Searching' : 'Search'} aria-label="Search" onClick={runSearch} disabled={isSearching} variant="icon" className={searchResults ? "fs-pane-primary" : undefined}>
            <AppIcon name="search" />
          </IconButton>
          {searchResults && (
            <IconButton title="Clear search" aria-label="Clear search" onClick={() => { stopSearch(); setSearchResults(null); setSearchQuery(''); }} variant="icon">
              <AppIcon name="close" />
            </IconButton>
          )}
        </div>
        {pinnedRow && <BookmarksBar
          isRemote={false}
          currentPath={currentPath}
          onNavigate={(target) => loadEntries(target, { clearSearch: true })}
        />}
      </div>

      <div className="file-list-scroll">
        {inlineStatus && (
          <div
            className={`fs-inline-status fs-inline-status--${inlineStatus.tone || 'info'}`}
            role="status"
            aria-live="polite"
          >
            {inlineStatus.message}
          </div>
        )}

        <div className="grid-headers" style={{ gridTemplateColumns: tableColumns }}>
          <label>
            <Checkbox
              checked={selectedEntries.length > 0 && selectedEntries.length === visibleEntries.filter((entry) => !entry.nonUtf8Name).length}
              onChange={toggleSelectAll}
              title="Select all local files"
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
        </div>
        {loading ? (
          <div className="fs-file-skeleton-list" aria-hidden="true">
            {Array.from({ length: 6 }).map((_, index) => (
              <div key={index} className="fs-file-skeleton-row" />
            ))}
          </div>
        ) : visibleEntries.length === 0 ? (
          listError ? (
            <div style={{ padding: 18, color: 'var(--fs-danger)', fontSize: 13, display: 'flex', flexDirection: 'column', gap: 8 }}>
              <span style={{ fontWeight: 600 }}>This folder could not be opened</span>
              <span style={{ color: 'var(--fs-text-dim)', fontSize: 12 }}>{listError}</span>
              <Button
                variant="chrome"
                style={{ alignSelf: 'flex-start', marginTop: 'var(--fs-space-4)' }}
                onClick={() => loadEntries(currentPathRef.current || null, { pushHistory: false })}
              >Retry</Button>
            </div>
          ) : (
            <div className="fs-empty-state">{searchResults?.length === 0 ? 'No search results.' : nothingShown((searchResults ?? entries).length, debouncedFilter)}</div>
          )
        ) : visibleEntries.length > 0 ? (
          // PERF: @tanstack/react-virtual scroll container for local file list
          <div
            key={currentPath}
            ref={fileListViewportRef}
            className="fs-file-viewport"
          >
            <div style={{ height: localRowVirtualizer.getTotalSize(), width: '100%', position: 'relative' }}>
              {localRowVirtualizer.getVirtualItems().map((virtualRow) => {
                const entry = visibleEntries[virtualRow.index];
                const selected = selectedPaths.has(entry.path);
                return (
                  <div
                    key={virtualRow.key}
                    data-index={virtualRow.index}
                    ref={localRowVirtualizer.measureElement}
                    className="fs-virtual-row"
                    style={{ transform: `translateY(${virtualRow.start}px)` }}
                  >
                    <LocalFileRow
                      entry={entry}
                      selected={selected}
                      tableColumns={tableColumns}
                      directorySizes={directorySizes}
                      directorySizesTruncated={directorySizesTruncated}
                      filesizeDisplayFormat={filesizeDisplayFormat}
                      datetimeDisplayFormat={datetimeDisplayFormat}
                      draggingPath={draggingPath}
                      dropTargetPath={dropTargetPath}
                      onSelect={handleLocalRowSelect}
                      onDoubleClick={handleEntryOpen}
                      onDragStart={handleLocalDragStart}
                      onDragEnd={handleLocalDragEnd}
                      onContextMenu={handleLocalRowContextMenu}
                    />
                  </div>
                );
              })}
            </div>
          </div>
        ) : null}
      </div>

      {(backgroundRefreshing || (loading && visibleEntries.length > 0)) && (
        <div
          className="fs-browser-refresh-indicator"
          role="status"
          aria-live="polite"
          aria-label="Refreshing local files"
          title="Refreshing local files"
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
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={!contextSingleTarget}
            onClick={async () => {
              setContextMenu(null);
              if (!contextSingleTarget) return;
              await handleEntryOpen(contextSingleTarget, { open: true });
            }}
          >
            {contextSingleTarget?.type === 'dir'
              ? 'Open folder'
              : 'Open in viewer'}
          </button>
          {contextSingleTarget?.type === 'file' && (
            <button
              type="button"
              role="menuitem" className="fs-context-menu__item"
              title="Ctrl + double-click"
              onClick={() => {
                setContextMenu(null);
                handleEntryOpen(contextSingleTarget, { ctrlKey: true });
              }}
            >
              Open in a new window
            </button>
          )}
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={!contextSingleTarget || contextSingleTarget?.type === 'dir'}
            onClick={async () => {
              setContextMenu(null);
              if (contextSingleTarget?.path) {
                await client.native.openPath(contextSingleTarget.path).catch(() => client.native.revealInFolder(contextSingleTarget.path).catch(() => {}));
              }
            }}
          >
            Open with system app
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item"
            disabled={!contextTargets.length || !uploadEnabled}
            onClick={async () => {
              setContextMenu(null);
              await onQueueUpload?.(contextTargets.map((entry) => entry.path), remoteTargetPath);
            }}
          >
            Upload
          </button>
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
            role="menuitem" className="fs-context-menu__item fs-context-menu__item--group"
            disabled={!contextSingleTarget}
            onClick={async () => {
              setContextMenu(null);
              const revealPath = contextSingleTarget?.path || currentPathRef.current;
              if (revealPath) {
                await client.native.revealInFolder(revealPath).catch(() => {});
              }
            }}
          >
            {revealLabel}
          </button>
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
            disabled={!contextTargets.length}
            onClick={() => {
              setContextMenu(null);
              setBatchRenameState({ open: true, files: contextTargets });
            }}
          >
            Rename files ({contextTargets.length})...
          </button>
          <button
            type="button"
            role="menuitem" className="fs-context-menu__item fs-context-menu__item--group"
            disabled={!contextTargets.length}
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

      <BatchRenameModal
        isOpen={batchRenameState.open}
        onClose={() => setBatchRenameState({ open: false, files: [] })}
        isRemote={false}
        parentPath={currentPath}
        files={batchRenameState.files}
        onStopped={() => loadEntries(currentPath, { pushHistory: false })}
        onRenameSuccess={() => {
          pushInlineStatus('Files renamed', 'success');
          loadEntries(currentPath, { pushHistory: false });
        }}
      />
    </div>
  );
});

export default LocalBrowser;
