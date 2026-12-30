import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import AppIcon from './AppIcon.jsx';
import { dragDropStore } from '../stores/dragDropStore.js';
import { droppedFilePaths } from '../services/droppedFiles.js';
import { usePref } from '../services/prefs.js';
import { IconButton } from './ui/Button.jsx';

function stripWindowsVerbatimPrefix(value) {
  const raw = String(value || '');
  if (!raw) return '';
  if (raw.startsWith('\\\\?\\UNC\\')) return `\\\\${raw.slice('\\\\?\\UNC\\'.length)}`;
  if (raw.startsWith('\\\\?\\')) return raw.slice('\\\\?\\'.length);
  if (raw.startsWith('\\?\\UNC\\')) return `\\\\${raw.slice('\\?\\UNC\\'.length)}`;
  if (raw.startsWith('\\?\\')) return raw.slice('\\?\\'.length);
  return raw;
}

function normalizePath(path, separator) {
  const raw = stripWindowsVerbatimPrefix(path);
  if (!raw) return separator === '/' ? '/' : '';
  if (separator === '/') {
    const normalized = raw.startsWith('/') ? raw : `/${raw}`;
    return normalized === '/' ? '/' : normalized.replace(/\/+$/, '');
  }

  const driveMatch = raw.match(/^[A-Za-z]:/);
  const prefix = driveMatch ? driveMatch[0] : '';
  const remainder = raw
    .slice(prefix.length)
    .replace(/[\\/]+/g, '\\')
    .replace(/\\+$/, '');
  if (!prefix) return remainder || raw;
  return remainder ? `${prefix}${remainder.startsWith('\\') ? '' : '\\'}${remainder}` : `${prefix}\\`;
}

function buildAncestors(rootPath, currentPath, separator) {
  const normalizedRoot = normalizePath(rootPath, separator);
  const normalizedCurrent = normalizePath(currentPath, separator);
  if (!normalizedRoot || !normalizedCurrent) return normalizedRoot ? [normalizedRoot] : [];

  if (separator === '/') {
    const parts = normalizedCurrent.split('/').filter(Boolean);
    const items = ['/'];
    let cursor = '';
    for (const part of parts) {
      cursor = `${cursor}/${part}`;
      items.push(cursor || '/');
    }
    return items.filter((value, index) => value.startsWith(normalizedRoot) || index === 0);
  }

  const rootDrive = normalizedRoot.slice(0, 2);
  const items = [`${rootDrive}\\`];
  const remainder = normalizedCurrent.slice(items[0].length).split('\\').filter(Boolean);
  let cursor = `${rootDrive}\\`;
  for (const part of remainder) {
    cursor = cursor.endsWith('\\') ? `${cursor}${part}` : `${cursor}\\${part}`;
    items.push(cursor);
  }
  return items.filter((value) => value.startsWith(normalizedRoot.slice(0, 2)));
}

function nodeLabel(path, rootPath) {
  if (!path) return '';
  if (path === rootPath) return rootPath === '/' ? '/' : rootPath.replace(/[\\/]+$/, '');
  const normalized = String(path).replace(/[\\/]+$/, '');
  const parts = normalized.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || normalized;
}

function createNode(path, name) {
  return {
    path,
    name,
    children: [],
    loaded: false,
    loading: false,
  };
}

function DirectoryTree({
  title,
  rootName = '',
  rootPath,
  currentPath,
  separator = '/',
  isRemote = false,
  listedRef = null,
  fetchChildren,
  onNavigate,
  onLog,
  disabled = false,
  showHidden = false,
  onClose,
  onQueueDownload = null,
  onQueueUpload = null,
}) {
  const normalizedRoot = useMemo(
    () => normalizePath(rootPath || (separator === '/' ? '/' : ''), separator),
    [rootPath, separator],
  );
  const normalizedCurrent = useMemo(
    () => normalizePath(currentPath || normalizedRoot, separator),
    [currentPath, normalizedRoot, separator],
  );
  const [nodes, setNodes] = useState(() => new Map());
  const [expanded, setExpanded] = useState(() => new Set());
  const [dropTargetPath, setDropTargetPath] = useState('');
  const icons = usePref('fileIcons');
  const bodyRef = useRef(null);
  const nodesRef = useRef(new Map());
  const pendingRef = useRef(new Set());
  // Read at call time: the panes pass new functions at every render, and a load must not start again for that.
  const callbacksRef = useRef({});
  callbacksRef.current = { fetchChildren, onLog };

  // The ref is right at once; state only after the next render, and a second load in between asked the server again.
  const updateNodes = useCallback((change) => {
    nodesRef.current = change(nodesRef.current);
    setNodes(nodesRef.current);
  }, []);

  const resetTree = useCallback(() => {
    if (!normalizedRoot) {
      setNodes(new Map());
      setExpanded(new Set());
      return;
    }
    const rootNode = createNode(normalizedRoot, nodeLabel(normalizedRoot, normalizedRoot));
    const nextNodes = new Map([[normalizedRoot, rootNode]]);
    nodesRef.current = nextNodes;
    setNodes(nextNodes);
    setExpanded(new Set([normalizedRoot]));
  }, [normalizedRoot]);

  const setChildren = useCallback((path, entries) => {
    const children = entries
      .filter((entry) => ['d', 'dir'].includes(String(entry.type).toLowerCase())) // the server list says "d", the local list "dir"
      .filter((entry) => showHidden || !entry.isHidden)
      .map((entry) => ({
        path: normalizePath(entry.path, separator),
        name: entry.name,
      }))
      .sort((left, right) => left.name.localeCompare(right.name, undefined, { numeric: true, sensitivity: 'base' }));
    const paths = children.map((child) => child.path);
    const known = nodesRef.current.get(path);
    if (known?.loaded && !known.loading && known.children.length === paths.length && known.children.every((child, i) => child === paths[i])) return;

    updateNodes((previous) => {
      const next = new Map(previous);
      next.set(path, {
        path,
        name: previous.get(path)?.name || nodeLabel(path, normalizedRoot),
        children: paths,
        loaded: true,
        loading: false,
      });
      for (const child of children) {
        const existing = next.get(child.path);
        next.set(child.path, {
          path: child.path,
          name: child.name,
          children: existing?.children || [],
          loaded: existing?.loaded || false,
          loading: existing?.loading || false,
        });
      }
      return next;
    });
  }, [normalizedRoot, separator, showHidden, updateNodes]);

  // The file list next to the tree reports each folder it lists, so new and removed folders show here too.
  useEffect(() => {
    if (!listedRef) return undefined;
    listedRef.current = (path, entries) => setChildren(normalizePath(path, separator), entries);
    return () => { listedRef.current = null; };
  }, [listedRef, separator, setChildren]);

  const loadNode = useCallback(async (path) => {
    if (!path || disabled || pendingRef.current.has(path)) return;
    const currentNode = nodesRef.current.get(path);
    // Only skip if already fully loaded - don't skip just because a previous
    // load succeeded; we still need to allow re-fetching after collapse+expand.
    // The pendingRef guard above already prevents duplicate in-flight requests.
    if (currentNode?.loaded && !currentNode.loading) return;

    pendingRef.current.add(path);
    updateNodes((previous) => {
      const next = new Map(previous);
      const existing = next.get(path);
      next.set(path, {
        path,
        name: existing?.name || nodeLabel(path, normalizedRoot),
        children: existing?.children || [],
        loaded: false,
        loading: true,
      });
      return next;
    });

    try {
      const payload = await callbacksRef.current.fetchChildren(path);
      setChildren(path, Array.isArray(payload?.list) ? payload.list : Array.isArray(payload) ? payload : []);
    } catch (error) {
      callbacksRef.current.onLog?.(`${title || 'Tree'} failed to load ${path}: ${String(error?.message || error)}`, 'error');
      // Not loaded: opening the folder again tries again.
      updateNodes((previous) => {
        const next = new Map(previous);
        next.set(path, {
          path,
          name: previous.get(path)?.name || nodeLabel(path, normalizedRoot),
          children: previous.get(path)?.children || [],
          loaded: false,
          loading: false,
        });
        return next;
      });
    } finally {
      pendingRef.current.delete(path);
    }
  }, [disabled, normalizedRoot, setChildren, title, updateNodes]);

  useEffect(() => {
    resetTree();
  }, [resetTree]);

  useEffect(() => {
    if (!normalizedRoot || disabled) return;
    loadNode(normalizedRoot).catch(() => {});
  }, [disabled, loadNode, normalizedRoot]);

  useEffect(() => {
    if (!normalizedRoot || disabled) return;
    const ancestors = buildAncestors(normalizedRoot, normalizedCurrent, separator);
    if (!ancestors.length) return;
    setExpanded((previous) => {
      const next = new Set(previous);
      for (const ancestor of ancestors) next.add(ancestor);
      return next;
    });
    ancestors.reduce(
      (chain, ancestor) => chain.then(() => loadNode(ancestor)),
      Promise.resolve(),
    ).catch(() => {});
  }, [disabled, loadNode, normalizedCurrent, normalizedRoot, separator]);

  // The folder shown in the list is brought into sight once, when its row is drawn: that is after all folders above it are read.
  const shownRef = useRef('');
  useEffect(() => {
    if (shownRef.current === normalizedCurrent) return;
    const row = bodyRef.current?.querySelector('[aria-current]');
    if (!row) return;
    shownRef.current = normalizedCurrent;
    row.scrollIntoView?.({ block: 'nearest' });
  }, [expanded, nodes, normalizedCurrent]);

  const toggleExpanded = useCallback((path) => {
    const opening = !expanded.has(path);
    setExpanded((previous) => {
      const next = new Set(previous);
      if (opening) next.add(path);
      else next.delete(path);
      return next;
    });
    // Not in the state update above: React may run that twice.
    if (opening && !nodesRef.current.get(path)?.loaded) loadNode(path).catch(() => {});
  }, [expanded, loadNode]);

  const renderNode = useCallback((path, depth = 0) => {
    const node = nodes.get(path);
    if (!node) return null;
    const isExpanded = expanded.has(path);
    const hasChildren = !node.loaded || node.children.length > 0;
    const isActive = normalizedCurrent === path;
    const isOpen = isExpanded && node.children.length > 0;
    const name = path === normalizedRoot && rootName ? rootName : node.name;
    const icon = path === normalizedRoot ? (isRemote ? 'server' : 'drive') : isOpen ? 'folder-open' : 'folder';

    return (
      <div
        key={path}
        className="fs-directory-tree__node"
        style={{ '--fs-tree-depth': String(depth) }}
      >
        <div
          className={`fs-directory-tree__row${isActive ? ' fs-directory-tree__row--active' : ''}${dropTargetPath === path ? ' fs-directory-tree__row--drop-target' : ''}`}
          data-remote-drop-target={isRemote ? 'true' : undefined}
          data-local-drop-target={isRemote ? undefined : 'true'}
          data-entry-type="dir"
          data-entry-path={path}
          onDragOver={(event) => {
            event.preventDefault();
            event.stopPropagation();
            if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
            if (dropTargetPath !== path) setDropTargetPath(path);
          }}
          onDragLeave={(event) => {
            if (event.relatedTarget && event.currentTarget.contains(event.relatedTarget)) return;
            if (dropTargetPath === path) setDropTargetPath('');
          }}
          onDrop={async (event) => {
            event.preventDefault();
            event.stopPropagation();
            setDropTargetPath('');
            const activeDrag = dragDropStore.getActiveDrag();
            if (!isRemote) {
              // Local tree: accept remote files to download into this folder
              let remotePaths = [];
              if (activeDrag?.type === 'remote' && activeDrag.paths?.length) {
                remotePaths = [...activeDrag.paths];
              }
              if (remotePaths.length && onQueueDownload) {
                dragDropStore.clearDragImmediately();
                try {
                  await onQueueDownload(remotePaths, path);
                } catch (err) {
                  onLog?.(`Tree download drop failed: ${String(err?.message || err)}`, 'error');
                }
              }
            } else {
              // Remote tree: accept local files to upload into this folder
              let localPaths = [];
              if (activeDrag?.type === 'local' && activeDrag.paths?.length) {
                localPaths = [...activeDrag.paths];
              } else {
                localPaths = await droppedFilePaths(event.dataTransfer);
              }
              if (localPaths.length && onQueueUpload) {
                dragDropStore.clearDragImmediately();
                try {
                  await onQueueUpload(localPaths, path);
                } catch (err) {
                  onLog?.(`Tree upload drop failed: ${String(err?.message || err)}`, 'error');
                }
              }
            }
          }}
        >
          <button
            type="button"
            onClick={() => hasChildren && toggleExpanded(path)}
            className={`fs-directory-tree__expander${hasChildren ? '' : ' fs-directory-tree__expander--leaf'}`}
            disabled={!hasChildren}
            aria-label={hasChildren ? `${isExpanded ? 'Collapse' : 'Expand'} ${name}` : `${name} has no subfolders`}
          >
            <AppIcon name={isExpanded ? "chevron-down" : "chevron-right"} size={12} />
          </button>
          <button
            type="button"
            title={path}
            aria-current={isActive ? 'true' : undefined}
            onClick={() => onNavigate?.(path)}
            className="fs-directory-tree__target"
          >
            {icons && <AppIcon name={icon} size={16} />}
            <span className="fs-directory-tree__name">{name}</span>
            {node.loading && <span className="fs-directory-tree__loading">Loading</span>}
          </button>
        </div>
        {isOpen && (
          <div className="fs-directory-tree__children">
            {node.children.map((childPath) => renderNode(childPath, depth + 1))}
          </div>
        )}
      </div>
    );
  }, [dropTargetPath, expanded, icons, nodes, isRemote, normalizedCurrent, normalizedRoot, rootName, onLog, onNavigate, onQueueDownload, onQueueUpload, toggleExpanded]);

  return (
    <div className="fs-directory-tree" role="group" aria-label={title}>
      <div className="fs-directory-tree__header">
        {onClose && (
          <IconButton
            onClick={onClose}
            title="Close tree view"
            aria-label="Close tree view"
            variant="icon"
          >
            <AppIcon name="close" size={11} />
          </IconButton>
        )}
      </div>
      <div className="fs-directory-tree__body" ref={bodyRef}>
        {disabled ? (
          <div className="fs-directory-tree__empty">
            {isRemote ? 'Connect to browse folders.' : 'No folders to show.'}
          </div>
        ) : renderNode(normalizedRoot)}
      </div>
    </div>
  );
}

export default memo(DirectoryTree);
