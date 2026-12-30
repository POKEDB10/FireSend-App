import React, { useState, useEffect } from 'react';
import { desktopClient } from '../../client/desktopClient.js';
import { outOfSight } from '../../services/outOfSight.js';
import SyncReviewModal from '../SyncReviewModal.jsx';
import { Button } from '../ui/Button.jsx';
import { Input, Select } from '../ui/Input.jsx';

export default function SyncingTab({ creds, localPath: propLocalPath, currentPath }) {
  const [mode, setMode] = useState('localToRemote');
  const [watchers, setWatchers] = useState([]);
  const [localPath, setLocalPath] = useState(propLocalPath || '');
  const [remotePath, setRemotePath] = useState(currentPath || '');
  const [error, setError] = useState('');

  // Keep synced with active panes if not manually changed
  useEffect(() => {
    if (propLocalPath) {
      setLocalPath((current) => current || propLocalPath);
    }
  }, [propLocalPath]);

  useEffect(() => {
    if (currentPath) {
      setRemotePath((current) => (!current || current === '/' ? currentPath : current));
    }
  }, [currentPath]);

  // Sync review modal state
  const [reviewModalOpen, setReviewModalOpen] = useState(false);

  const refreshWatchers = async () => {
    try {
      setWatchers(await desktopClient.autoSync.list());
    } catch (error) {
      console.error('Failed to refresh sync watchers:', error);
    }
  };

  useEffect(() => {
    refreshWatchers();
    const interval = setInterval(() => { if (!outOfSight()) refreshWatchers(); }, 5000);
    return () => clearInterval(interval);
  }, []);

  const handlePickFolder = async () => {
    try {
      const picked = await desktopClient.native.pickUploadFolder();
      if (picked) setLocalPath(picked);
    } catch (err) {
      console.error(err);
    }
  };

  const handleStart = async () => {
    if (!localPath || !remotePath) {
      setError('Choose a local folder and a server folder first.');
      return;
    }
    try {
      await desktopClient.autoSync.start({
        profileId: creds?.profileId,
        localPath,
        remotePath,
        mirrorDeletions: false,
        debounceMs: null,
      });
      setError('');
      setLocalPath('');
      refreshWatchers();
    } catch (e) {
      setError(String(e?.message || e));
    }
  };

  const handleStop = async (id) => {
    try {
      await desktopClient.autoSync.stop(id);
      setError('');
      refreshWatchers();
    } catch (e) {
      setError(String(e?.message || e));
    }
  };

  const handleOpenReview = () => {
    const effectiveLocal = localPath || propLocalPath;
    const effectiveRemote = remotePath || currentPath;
    if (!effectiveLocal || !effectiveRemote) {
      setError('Choose a local folder and a server folder first.');
      return;
    }
    setReviewModalOpen(true);
  };
  return (
    <div className="fs-sync">
      <div className="fs-sync-fields">
        <div>
          <label htmlFor="sync-local">Local folder</label>
          <div className="fs-input-with-button">
            <Input variant="input" id="sync-local" data-testid="sync-local-input" placeholder="Choose a local folder"
              value={localPath} onChange={(e) => setLocalPath(e.target.value)} />
            <Button variant="chrome" onClick={handlePickFolder}>Browse</Button>
          </div>
        </div>
        <label>Server folder
          <Input variant="input" data-testid="sync-remote-input" placeholder="/var/www"
            value={remotePath} onChange={(e) => setRemotePath(e.target.value)} />
        </label>
        <label>Direction
          <Select variant="select" value={mode} onChange={(e) => setMode(e.target.value)}>
            <option value="localToRemote">Local to server</option>
            <option value="remoteToLocal">Server to local</option>
            <option value="twoWay">Both ways</option>
          </Select>
        </label>
        <label>Compare by<Input variant="input" readOnly value="Size and modification time" /></label>
      </div>
      <div className="fs-sync-actions">
        <Button data-testid="open-sync-review-btn" variant="chrome" active onClick={handleOpenReview}>Review changes</Button>
        <Button variant="chrome" onClick={handleStart} disabled={mode !== 'localToRemote'}>Watch local folder</Button>
        <span className="fs-dim">Watching sends local changes to the server while FireSend runs.</span>
      </div>
      {error && <div className="fs-danger" role="alert">{error}</div>}
      <h4>Watched folders</h4>
      {!watchers.length && <span className="fs-dim">No active watchers.</span>}
      {watchers.map((w) => (
        <div key={w.id} className="fs-sync-watcher">
          <span><code>{w.localPath}</code> to <code>{w.remotePath}</code></span>
          <span className={w.active ? 'fs-success' : 'fs-result-warn'}>{w.active ? 'Watching' : 'Not running'}</span>
          <Button variant="chrome" onClick={() => handleStop(w.id)}>Stop</Button>
        </div>
      ))}

      <SyncReviewModal
        isOpen={reviewModalOpen}
        onClose={() => setReviewModalOpen(false)}
        profileId={creds?.profileId || 'default'}
        server={creds?.server || creds?.host}
        localPath={localPath || propLocalPath}
        remotePath={remotePath || currentPath}
        initialMode={mode}
        onApplied={() => {
          refreshWatchers();
        }}
      />
    </div>
  );
}
