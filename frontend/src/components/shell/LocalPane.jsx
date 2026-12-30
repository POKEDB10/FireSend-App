import { useCallback, useRef } from 'react';
import DirectoryTree from '../DirectoryTree.jsx';
import LocalBrowser from '../LocalBrowser.jsx';
import CrashBoundary from '../CrashBoundary.jsx';
import AppIcon from '../AppIcon.jsx';
import Splitter from './Splitter.jsx';
import { LOW_WINDOW, useMedia } from '../../hooks/useMedia.js';
import { useLayout } from '../../stores/layoutStore.jsx';
import { IconButton } from '../ui/Button.jsx';

/**
 * Local pane shell — tree + horizontal splitter + file table.
 */
export default function LocalPane({
  client,
  creds,
  localPath,
  localRootPath,
  localRefreshToken,
  onLog,
  onPathChange,
  remotePath,
  onQueueUpload,
  onQueueDownloadFromRemote,
  onPersistLayout,
  onSyncFolder,
  onSelectionStatsChange,
  onOpenFile,
}) {
  const { layout, layoutRef, setLayout, dragLayout, endDrag } = useLayout();
  const treeListedRef = useRef(null);
  const reportListed = useCallback((path, entries) => treeListedRef.current?.(path, entries), []);

  const resizeTree = useCallback((px, room) => dragLayout({ localTreeRatio: px / room }), [dragLayout]);

  const toggleTree = useCallback(() => {
    const next = !layoutRef.current.localTreeCollapsed;
    setLayout({ localTreeCollapsed: next });
    onPersistLayout({ localTreeCollapsed: next });
  }, [layoutRef, setLayout, onPersistLayout]);

  const separator = String(localRootPath).includes('\\') ? '\\' : '/';

  const low = useMedia(LOW_WINDOW);
  const showTree = !low && !layout.localTreeCollapsed;
  const treeButton = !low && layout.localTreeCollapsed && (
    <IconButton variant="icon" className="fs-tree-button" onClick={toggleTree} title="Show local folder tree" aria-label="Show local folder tree">
      <AppIcon name="tree" />
    </IconButton>
  );

  return (
    <div className="fs-local-pane" data-tour="local-pane">
      {showTree && (
        <div className="fs-pane-tree fs-pane-tree--local">
          <DirectoryTree
            listedRef={treeListedRef}
            title="Local folders"
            rootPath={localRootPath}
            currentPath={localPath || localRootPath}
            separator={separator}
            fetchChildren={(path) => client.local.list(path)}
            onNavigate={onPathChange}
            onLog={onLog}
            disabled={!localRootPath}
            onClose={toggleTree}
            onQueueDownload={onQueueDownloadFromRemote}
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
        <CrashBoundary
          regionLabel="Local browser"
          onError={(error) => {
            onLog?.(`Local browser crashed: ${String(error?.message || error)}`, 'error');
          }}
        >
          <LocalBrowser
            extraActions={treeButton}
            frameless
            refreshToken={localRefreshToken}
            externalPath={localPath || null}
            onLog={onLog}
            onQueueUpload={async (paths, target) => {
              if (!creds?.sessionId) {
                throw new Error('Connect to a remote server before queueing uploads.');
              }
              await onQueueUpload(paths, target);
            }}
            onQueueDownload={async (remotePaths, localTargetPath) => {
              if (!creds?.sessionId) {
                throw new Error('Connect to a remote server before queueing downloads.');
              }
              await onQueueDownloadFromRemote?.(remotePaths, localTargetPath);
            }}
            onPathChange={onPathChange}
            onListed={reportListed}
            remoteTargetPath={remotePath}
            uploadEnabled={!!creds?.sessionId}
            onSyncFolder={onSyncFolder}
            onSelectionStatsChange={onSelectionStatsChange}
            onOpenFile={onOpenFile}
          />
        </CrashBoundary>
      </div>
    </div>
  );
}
