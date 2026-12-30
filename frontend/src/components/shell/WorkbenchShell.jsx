import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useSettingsMode } from '../../services/settingsMode.js';
import { useLayout, applyCSSVars, CONSTRAINTS, DEFAULT_LAYOUT } from '../../stores/layoutStore.jsx';
import Splitter from './Splitter.jsx';
import TopChrome from './TopChrome.jsx';
import Sidebar from './Sidebar.jsx';
import LocalPane from './LocalPane.jsx';
import RemotePane from './RemotePane.jsx';
import BottomDock from './BottomDock.jsx';
import NarrowOverlay from './NarrowOverlay.jsx';
import CrashBoundary from '../CrashBoundary.jsx';
import Slot from '../ui/Slot.jsx';

function getLocalRootPath(path) {
  const raw = String(path || '');
  if (!raw) return '';
  const driveMatch = raw.match(/^[A-Za-z]:/);
  if (driveMatch) return `${driveMatch[0]}\\`;
  if (raw.startsWith('/')) return '/';
  return raw;
}

// Names may begin or end with a space: a listed path is never trimmed.
function normalizeRemotePath(path) {
  const raw = String(path || '');
  if (!raw) return '/';
  const normalized = raw.startsWith('/') ? raw : `/${raw}`;
  return normalized.replace(/\/{2,}/g, '/');
}

function joinRemotePath(base, name) {
  const safeBase = String(base || '/');
  return safeBase === '/' ? `/${name}` : `${safeBase.replace(/\/+$/, '')}/${name}`;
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

function fileNameFromLocalPath(path) {
  const normalized = String(path || '').replace(/\\/g, '/');
  const parts = normalized.split('/').filter(Boolean);
  return parts[parts.length - 1] || '';
}

function isLiveTransfer(item) {
  return item && ['queued', 'connecting', 'running', 'paused', 'retry_wait', 'finalizing'].includes(String(item.status || ''));
}

/** What the queue already sends or fetches for this connection, one text per transfer. */
function liveKeys(transfers, profileId, matches, key) {
  const activeProfileId = profileId == null ? '' : String(profileId);
  return new Set((transfers || [])
    .filter((item) => isLiveTransfer(item) && matches(String(item.direction || '')) && String(item.profileId ?? '') === activeProfileId)
    .map(key));
}

const uploadKey = (localPath, remotePath) => JSON.stringify([normalizeLocalPathKey(localPath), normalizeRemotePath(remotePath)]);

const liveUploads = (transfers, profileId) => liveKeys(
  transfers, profileId, (direction) => direction === 'up', (item) => uploadKey(item.localPath, item.remotePath),
);

const downloadKey = (remotePath, localDirKey) => JSON.stringify([normalizeRemotePath(remotePath), localDirKey]);

const liveDownloads = (transfers, profileId) => liveKeys(
  transfers, profileId, (direction) => direction.startsWith('down'), (item) => downloadKey(item.remotePath, localParentDirectoryKey(item.localPath)),
);

/**
 * WorkbenchShell — root layout component for the FireSend workbench.
 * Renders six resizable regions controlled by custom splitters.
 */
export default function WorkbenchShell({
  client,
  creds,
  relayCreds,
  profiles,
  onProfilesChange,
  onConnected,
  onRelayConnected,
  takeTurn,
  onRelayDisconnect,
  onDisconnect,
  remotePath,
  localPath,
  onRemotePathChange,
  onLocalPathChange,
  transfers,
  queueRest,
  deleteJobs = [],
  completedTransfers,
  activeCount,
  onTransferAction,
  onBulkTransferAction,
  onRefreshTransfers,
  onClearSelectedCompleted,
  onClearAllCompleted,
  activeDockTab,
  dockRequest,
  onSetActiveDockTab,
  onOpenFile,
  themeMode,
  onThemeModeChange,
  remoteRefreshToken,
  localRefreshToken,
  onRefreshRemote,
  onRefreshLocal,
  onTransferItemsCreated,
  logEntries,
  onLog,
  onClearLogs,
  transfersLoading = false,
  onPersistLayout,
  activeView = 'workbench',
  onNavigateView,
  onOpenCommandPalette,
  openingName = '',
}) {
  const { layout, layoutRef, setLayout, validate, tooNarrow, dragLayout, endDrag } = useLayout();
  // Simple mode asks for the server where its files will be; otherwise the form is the panel at the side.
  const formInPane = useSettingsMode() === 'simple' && !creds;
  const [panelOpen, setPanelOpen] = useState(true);
  const sidebarOpen = !formInPane && panelOpen && layout.sidebarWidth > 0;
  const [connectHost] = useState(() => {
    const host = document.createElement('div');
    host.className = 'fs-connect-host';
    return host;
  });
  const chromeRef = useRef(null);

  useEffect(() => {
    applyCSSVars(sidebarOpen ? layout : { ...layout, sidebarWidth: 0 }, tooNarrow);
  }, [layout, sidebarOpen, tooNarrow]);

  useEffect(() => {
    let rafId = 0;
    const check = () => validate(window.innerWidth, window.innerHeight, chromeRef.current?.offsetHeight ?? 48, sidebarOpen);
    const handleResize = () => {
      if (rafId) return;
      rafId = requestAnimationFrame(() => {
        rafId = 0;
        check();
      });
    };
    window.addEventListener('resize', handleResize);
    check();
    return () => {
      window.removeEventListener('resize', handleResize);
      if (rafId) cancelAnimationFrame(rafId);
    };
  }, [sidebarOpen, validate]);

  const resizeSidebar = useCallback((px) => dragLayout({ sidebarWidth: px }), [dragLayout]);
  const resizePanes = useCallback((px, room) => dragLayout({ workbenchSplitRatio: px / room }), [dragLayout]);
  const resizeDock = useCallback((px) => dragLayout({ bottomDockHeight: px }), [dragLayout]);

  const localRootPath = useMemo(() => getLocalRootPath(localPath || ''), [localPath]);

  const queueUploadsSafely = useCallback(async (paths, target) => {
    if (!creds?.sessionId) {
      throw new Error('Connect to a remote server before queueing uploads.');
    }

    const activeProfileId = creds?.profileId || null;
    const uniquePaths = [...new Set((paths || []).map((value) => String(value || '')).filter(Boolean))];
    const queued = liveUploads(transfers, activeProfileId);
    const readyPaths = [];
    let duplicateCount = 0;

    for (const localFilePath of uniquePaths) {
      const fileName = fileNameFromLocalPath(localFilePath);
      if (!fileName) continue;
      const remoteTargetPath = joinRemotePath(target, fileName);
      if (queued.has(uploadKey(localFilePath, remoteTargetPath))) {
        duplicateCount += 1;
        continue;
      }
      readyPaths.push(localFilePath);
    }

    if (duplicateCount > 0) {
      onLog?.(`Skipped ${duplicateCount} upload duplicate(s) already in progress.`, 'warn');
    }
    if (!readyPaths.length) {
      return [];
    }

    const created = await client.transfer.enqueueUpload(readyPaths, target, { profileId: creds?.profileId });
    if (created.length) {
      onTransferItemsCreated?.(created);
      onSetActiveDockTab?.('queue');
      onLog?.(`Queued ${created.length} upload item(s) to ${target}`, 'ok');
    } else {
      onLog?.('Nothing new was queued for upload.', 'warn');
    }
    return created;
  }, [client.transfer, creds?.profileId, creds?.sessionId, onLog, onSetActiveDockTab, onTransferItemsCreated, transfers]);

  const queueDownloadsToLocalSafely = useCallback(async (remotePaths, localTargetPath) => {
    if (!creds?.sessionId) {
      throw new Error('Connect to a remote server before queueing downloads.');
    }

    const activeProfileId = creds?.profileId || null;
    const normalizedTargetPath = String(localTargetPath || '');
    if (!normalizedTargetPath) {
      throw new Error('Choose a local folder before queueing downloads.');
    }

    const uniqueRemotePaths = [...new Set((remotePaths || []).map((value) => normalizeRemotePath(value)).filter(Boolean))];
    const queued = liveDownloads(transfers, activeProfileId);
    const localDirKey = normalizeLocalDirectoryKey(normalizedTargetPath);
    const readyRemotePaths = [];
    let duplicateCount = 0;

    for (const remoteFilePath of uniqueRemotePaths) {
      if (queued.has(downloadKey(remoteFilePath, localDirKey))) {
        duplicateCount += 1;
        continue;
      }
      readyRemotePaths.push(remoteFilePath);
    }

    if (duplicateCount > 0) {
      onLog?.(`Skipped ${duplicateCount} download duplicate(s) already in progress.`, 'warn');
    }
    if (!readyRemotePaths.length) {
      return [];
    }

    const created = await client.transfer.enqueueDownloadBatch(readyRemotePaths, normalizedTargetPath, { profileId: creds?.profileId });
    if (created.length) {
      onTransferItemsCreated?.(created);
      onSetActiveDockTab?.('queue');
      onLog?.(`Queued ${created.length} download item(s) to ${normalizedTargetPath}`, 'ok');
    } else {
      onLog?.('Nothing new was queued for download.', 'warn');
    }
    return created;
  }, [client.transfer, creds?.profileId, creds?.sessionId, onLog, onSetActiveDockTab, onTransferItemsCreated, transfers]);

  // Open or closed is not stored: the panel shows while nothing is connected and closes itself after connecting.
  const setSidebarOpen = useCallback((open) => {
    // Up to 0.3.1 a closed panel was stored as width 0.
    if (open && !(layoutRef.current.sidebarWidth > 0)) setLayout({ sidebarWidth: DEFAULT_LAYOUT.sidebarWidth });
    setPanelOpen(open);
  }, [layoutRef, setLayout]);
  const handleToggleSidebar = useCallback(() => setSidebarOpen(!sidebarOpen), [setSidebarOpen, sidebarOpen]);

  const [selectedProfileId, setSelectedProfileId] = useState(null);

  const handleSelectProfile = useCallback((profileId) => {
    setSelectedProfileId(profileId);
    setSidebarOpen(true);
  }, [setSidebarOpen]);

  return (
    <div
      className="fs-workbench-shell"
      style={{ gridTemplateColumns: sidebarOpen ? 'var(--fs-sidebar-width) var(--fs-splitter-size) minmax(0, 1fr)' : 'minmax(0, 1fr)' }}
    >
      <Sidebar
        host={connectHost}
        inPane={formInPane}
        client={client}
        creds={creds}
        openingName={openingName}
        view={activeView}
        activeCount={activeCount}
        relayCreds={relayCreds}
        profiles={profiles}
        selectedProfileId={selectedProfileId}
        onProfilesChange={onProfilesChange}
        onConnected={onConnected}
        onRelayConnected={onRelayConnected}
        takeTurn={takeTurn}
        onRelayDisconnected={onRelayDisconnect}
        onDisconnected={onDisconnect}
        onCollapse={handleToggleSidebar}
        onNeeded={setSidebarOpen}
        onLog={onLog}
      />
      {!formInPane && <Slot node={connectHost} className="fs-sidebar" role="complementary" aria-label="Connection" data-tour="servers-sidebar" hidden={!sidebarOpen} />}
      {sidebarOpen && <Splitter label="Width of the side panel" axis="x" onResize={resizeSidebar} onEnd={endDrag} />}

      <div className="fs-main-area">
        <TopChrome
          ref={chromeRef}
          creds={creds}
          profiles={profiles}
          remotePath={remotePath}
          onRemotePathChange={onRemotePathChange}
          themeMode={themeMode}
          onThemeModeChange={onThemeModeChange}
          onDisconnect={onDisconnect}
          onSelectProfile={handleSelectProfile}
          onRefreshRemote={onRefreshRemote}
          onRefreshLocal={onRefreshLocal}
          activeView={activeView}
          onNavigateView={onNavigateView}
          sidebarOpen={sidebarOpen || formInPane}
          onToggleSidebar={handleToggleSidebar}
          onOpenCommandPalette={onOpenCommandPalette}
        />

        <div className="fs-center-column">
          <div
            className="fs-panes-row"
            style={{ gridTemplateColumns: `minmax(${CONSTRAINTS.paneMinWidth}px, var(--fs-local-share)) var(--fs-splitter-size) minmax(${CONSTRAINTS.paneMinWidth}px, var(--fs-remote-share))` }}
          >
            <LocalPane
              client={client}
              creds={creds}
              localPath={localPath}
              localRootPath={localRootPath}
              localRefreshToken={localRefreshToken}
              onLog={onLog}
              onPathChange={onLocalPathChange}
              remotePath={remotePath}
              onQueueUpload={queueUploadsSafely}
              onQueueDownloadFromRemote={queueDownloadsToLocalSafely}
              onPersistLayout={onPersistLayout}
              onOpenFile={onOpenFile}
            />

            <Splitter label="Width of the lists" axis="x" onResize={resizePanes} onEnd={endDrag} />

            <RemotePane
              client={client}
              creds={creds}
              relayCreds={relayCreds}
              remotePath={remotePath}
              remoteRefreshToken={remoteRefreshToken}
              activeCount={activeCount}
              transfers={transfers}
              downloadTargetPath={localPath || localRootPath || ''}
              profileId={creds?.profileId || null}
              onQueueUpload={queueUploadsSafely}
              onTransferItemsCreated={onTransferItemsCreated}
              onNavigate={onRemotePathChange}
              onLog={onLog}
              onTransfersChanged={onRefreshTransfers}
              onOpenFile={onOpenFile}
              onPersistLayout={onPersistLayout}
              connectForm={formInPane && <Slot node={connectHost} className="fs-connect-pane" data-tour="servers-sidebar" />}
            />
          </div>

          <Splitter label="Height of the bottom area" axis="y" sizes="next" onResize={resizeDock} onEnd={endDrag} />

          <CrashBoundary
            regionLabel="Transfer dock"
            onError={(error) => {
              onLog?.(`Transfer dock crashed: ${String(error?.message || error)}`, 'error');
            }}
          >
            <BottomDock
              creds={creds}
              remotePath={remotePath}
              localPath={localPath}
              transfers={transfers}
              queueRest={queueRest}
              deleteJobs={deleteJobs}
              isRefreshing={transfersLoading}
              completedTransfers={completedTransfers}
              logEntries={logEntries}
              activeDockTab={activeDockTab}
              dockRequest={dockRequest}
              onSetActiveDockTab={onSetActiveDockTab}
              onTransferAction={onTransferAction}
              onBulkTransferAction={onBulkTransferAction}
              onClearSelectedCompleted={onClearSelectedCompleted}
              onClearAllCompleted={onClearAllCompleted}
              onClearLogs={onClearLogs}
            />
          </CrashBoundary>
        </div>
      </div>

      {tooNarrow && <NarrowOverlay />}
    </div>
  );
}
