import { useCallback, useRef } from 'react';
import DirectoryTree from '../DirectoryTree.jsx';
import FileBrowser from '../FileBrowser.jsx';
import CrashBoundary from '../CrashBoundary.jsx';
import Splitter from './Splitter.jsx';
import { LOW_WINDOW, useMedia } from '../../hooks/useMedia.js';
import { useLayout } from '../../stores/layoutStore.jsx';
import AppIcon from '../AppIcon.jsx';
import { IconButton } from '../ui/Button.jsx';

/**
 * Remote pane shell — tree + horizontal splitter + file table.
 */
export default function RemotePane({
  client,
  creds,
  relayCreds,
  remotePath,
  remoteRefreshToken,
  transfers = [],
  downloadTargetPath = '',
  profileId = null,
  onQueueUpload = null,
  onTransferItemsCreated = null,
  onNavigate,
  onLog,
  onTransfersChanged,
  onOpenFile,
  onPersistLayout,
  connectForm = null,
}) {
  const { layout, layoutRef, setLayout, dragLayout, endDrag } = useLayout();
  const treeListedRef = useRef(null);
  const runningListRef = useRef(null);
  // After connecting, the tree and the file list want the same folder at the same moment (the list a moment later): one question for both.
  const fetchChildren = useCallback(async (path) => {
    await null;
    const running = runningListRef.current;
    return running?.path === path ? running.asked : client.remote.list(path);
  }, [client]);
  const reportListed = useCallback((path, entries) => treeListedRef.current?.(path, entries), []);

  const resizeTree = useCallback((px, room) => dragLayout({ remoteTreeRatio: px / room }), [dragLayout]);

  const toggleTree = useCallback(() => {
    const next = !layoutRef.current.remoteTreeCollapsed;
    setLayout({ remoteTreeCollapsed: next });
    onPersistLayout({ remoteTreeCollapsed: next });
  }, [layoutRef, onPersistLayout, setLayout]);

  const low = useMedia(LOW_WINDOW);
  const showTree = !low && !layout.remoteTreeCollapsed;
  const treeButton = !low && layout.remoteTreeCollapsed && (
    <IconButton variant="icon" className="fs-tree-button" onClick={toggleTree} title="Show server folder tree" aria-label="Show server folder tree">
      <AppIcon name="tree" />
    </IconButton>
  );

  if (connectForm) {
    return <div className="fs-remote-pane" data-tour="remote-pane">{connectForm}</div>;
  }

  return (
    <div className="fs-remote-pane" data-tour="remote-pane">
      {showTree && (
        <div className="fs-pane-tree fs-pane-tree--remote">
          <DirectoryTree
            listedRef={treeListedRef}
            key={creds?.sessionId || 'none'}
            isRemote
            title="Server folders"
            rootName={creds?.host}
            rootPath="/"
            currentPath={remotePath || '/'}
            separator="/"
            fetchChildren={fetchChildren}
            onNavigate={onNavigate}
            onLog={onLog}
            onClose={toggleTree}
            disabled={!creds?.sessionId}
            onQueueUpload={onQueueUpload}
          />
        </div>
      )}

      {showTree && (
        <Splitter
          label="Height of the folder tree"
          axis="y"
          onResize={resizeTree}
          onEnd={endDrag}
        />
      )}

      <div className="fs-pane-table">
        {creds?.sessionId ? (
          <CrashBoundary
            regionLabel="Remote file browser"
            onError={(error) => {
              onLog?.(`Remote file browser crashed: ${String(error?.message || error)}`, 'error');
            }}
          >
            <FileBrowser
              key={creds.sessionId}
              sessionId={creds.sessionId}
              protocol={creds.protocol}
              isConnected
              initialPath={creds.remotePath || '/'}
              externalPath={remotePath || '/'}
              refreshToken={remoteRefreshToken}
              runningListRef={runningListRef}
              relayProfileId={relayCreds?.profileId || null}
              relayHostLabel={relayCreds ? `${relayCreds.username}@${relayCreds.host}` : null}
              profileId={profileId}
              onNavigate={onNavigate}
              onListed={reportListed}
              onLog={onLog}
              onQueueUpload={onQueueUpload}
              onTransfersChanged={onTransfersChanged}
              onTransferItemsCreated={onTransferItemsCreated}
              onOpenFile={onOpenFile}
              transfers={transfers}
              downloadTargetPath={downloadTargetPath}
              extraActions={treeButton}
            />
          </CrashBoundary>
        ) : (
          <div className="fs-remote-pane__empty">
            {treeButton && <div className="fs-pane-bar"><div className="fs-pane-row">{treeButton}</div></div>}
            <div className="fs-remote-pane__empty-body">
              <h2>Not connected</h2>
              <p>Connect from the panel at the left to browse server files.</p>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
