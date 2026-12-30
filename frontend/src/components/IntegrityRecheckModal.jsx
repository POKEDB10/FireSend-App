import React, { useState, useEffect, useMemo, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import AppIcon from './AppIcon.jsx';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Tab } from './ui/Tabs.jsx';
import { handleTabListKeyDown } from '../utils/tabKeys.js';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';
import { formatSize } from '../utils/displayFormat.js';

// `unverified` files could not be compared: that is no damage, and repairing would replace the server's copy.
const isDamaged = (item) => item.status === 'mismatch' || item.status === 'missing_remote';
// The list is there to look through; thousands of rows at once freeze the window.
const MAX_ROWS = 500;
const STATUS_WORDS = {
  matched: 'Same', mismatch: 'Different', missing_remote: 'Not on the server', missing_local: 'Not on this PC', unverified: 'Not checked', error: 'Error',
};

function verdict({ total_files: total, unverified_files: unverified, sampled_files: sampled }) {
  if (unverified > 0) return `No damaged files found; ${unverified} could not be checked.`;
  if (sampled > 0) return 'No damaged files found.';
  return total === 1 ? 'The file is identical.' : `All ${total.toLocaleString()} files are identical.`;
}

function method({ verification_mode: mode, sampled_files: sampled }) {
  if (mode === 'sha256_cryptographic') return 'Compared by SHA-256 of the content.';
  if (!sampled) return 'Compared byte by byte: the files were read back from the server.';
  return `Read back from the server. ${sampled === 1 ? '1 large file was' : `${sampled} large files were`} compared in 512 places, not in full.`;
}

export default function IntegrityRecheckModal({
  open,
  onClose,
  profileId,
  localPath,
  remotePath,
  onRepairFiles,
}) {
  const [loading, setLoading] = useState(false);
  const [summary, setSummary] = useState(null);
  const [error, setError] = useState(null);
  const [filter, setFilter] = useState('all'); // 'all' | 'damaged' | 'unverified' | 'matched'
  const [searchQuery, setSearchQuery] = useState('');
  const [progress, setProgress] = useState(null);

  // Raised by every run and by closing: the answer of an older run is not shown.
  const runRef = useRef(0);

  const runRecheck = useCallback(async (everyByte = false) => {
    if (!profileId || !localPath || !remotePath) return;
    const run = ++runRef.current;
    setLoading(true);
    setSummary(null); // the repair button must not offer the files of the run before
    setError(null);
    setProgress(null);
    try {
      const res = await invoke('transfer_recheck_integrity', {
        input: {
          profile_id: profileId,
          local_path: localPath,
          remote_path: remotePath,
          every_byte: everyByte,
        },
      });
      if (run !== runRef.current) return;
      if (res?.ok) {
        setSummary(res.data);
      } else {
        setError(res?.error || 'Recheck failed');
      }
    } catch (err) {
      if (run === runRef.current) setError(String(err?.message || err));
    } finally {
      if (run === runRef.current) setLoading(false);
    }
  }, [profileId, localPath, remotePath]);

  useEffect(() => {
    if (!open) return undefined;
    setSummary(null);
    setError(null);
    setFilter('all');
    runRecheck();
    let unlisten;
    let closed = false;
    listen('recheck:progress', ({ payload }) => setProgress(payload)).then((stop) => {
      if (closed) stop();
      else unlisten = stop;
    }).catch(() => {});
    return () => {
      closed = true;
      unlisten?.();
      runRef.current += 1;
      invoke('transfer_recheck_stop').catch(() => {});
    };
  }, [open, runRecheck]);

  const damagedItems = useMemo(() => {
    if (!summary?.items) return [];
    return summary.items.filter(isDamaged);
  }, [summary]);

  const displayedItems = useMemo(() => {
    if (!summary?.items) return [];
    let items = summary.items;
    if (filter === 'damaged') {
      items = items.filter(isDamaged);
    } else if (filter !== 'all') {
      items = items.filter((item) => item.status === filter);
    }

    if (searchQuery.trim()) {
      const q = searchQuery.toLowerCase().trim();
      items = items.filter((item) =>
        item.relative_path.toLowerCase().includes(q) ||
        item.local_path.toLowerCase().includes(q)
      );
    }
    return items;
  }, [summary, filter, searchQuery]);

  const handleRepairOnly = useCallback(() => {
    if (!damagedItems.length || !onRepairFiles) return;
    onRepairFiles(damagedItems);
    onClose();
  }, [damagedItems, onRepairFiles, onClose]);

  const panelRef = useRef(null);
  useModalFocus(panelRef, { open: open, onEscape: onClose });

  if (!open) return null;
  const unverified = summary?.unverified_files ?? 0;

  return (
    <ModalOverlay variant="overlay" onClick={onClose}>
      <ModalPanel variant="card" ref={panelRef} role="dialog" aria-modal="true" aria-label="Compare with the server" className="fs-recheck-modal" onClick={(e) => e.stopPropagation()}>
        <div className="fs-modal-header">
          <h3>Compare with the server</h3>
          <IconButton variant="icon" aria-label="Close" title="Close" onClick={onClose}><AppIcon name="close" size={14} /></IconButton>
        </div>

        <div className="fs-modal-body">
          <div className="fs-dim"><code>{localPath}</code> and <code>{remotePath}</code></div>
          {loading && (
            <div className="fs-recheck-loading">
              <div>Comparing the files with the server...</div>
              {progress?.totalBytes > 0 && (
                <>
                  <progress aria-label="Progress" max={progress.totalBytes} value={progress.bytes} />
                  <div className="fs-dim">
                    {progress.files.toLocaleString()} of {progress.totalFiles.toLocaleString()} files, {formatSize(progress.bytes)} of {formatSize(progress.totalBytes)}
                  </div>
                </>
              )}
            </div>
          )}

          {error && (
            <div role="alert">{error}</div>
          )}

          {summary && !loading && (
            <>
              <div>{method(summary)}</div>

              <div className="fs-recheck-controls">
                <div className="fs-modal-tabs" role="tablist" aria-label="Show" onKeyDown={handleTabListKeyDown}>
                  <Tab
                    role="tab" aria-selected={filter === 'all'} tabIndex={filter === 'all' ? 0 : -1}
                    variant="dock" active={filter === 'all'}
                    onClick={() => setFilter('all')}
                  >
                    All ({summary.total_files})
                  </Tab>
                  <Tab
                    role="tab" aria-selected={filter === 'damaged'} tabIndex={filter === 'damaged' ? 0 : -1}
                    variant="dock" active={filter === 'damaged'}
                    onClick={() => setFilter('damaged')}
                  >
                    Damaged ({damagedItems.length})
                  </Tab>
                  {unverified > 0 && (
                    <Tab
                      role="tab" aria-selected={filter === 'unverified'} tabIndex={filter === 'unverified' ? 0 : -1}
                      variant="dock" active={filter === 'unverified'}
                      onClick={() => setFilter('unverified')}
                    >
                      Not checked ({unverified})
                    </Tab>
                  )}
                  <Tab
                    role="tab" aria-selected={filter === 'matched'} tabIndex={filter === 'matched' ? 0 : -1}
                    variant="dock" active={filter === 'matched'}
                    onClick={() => setFilter('matched')}
                  >
                    Same ({summary.matched_files})
                  </Tab>
                </div>
                <Input
                  type="text"
                  placeholder="Filter files..."
                  variant="dock-search"
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                />
              </div>

              <div className="fs-recheck-list">
                {displayedItems.length === 0 ? (
                  <div className="fs-empty-state">No matching files.</div>
                ) : (
                  displayedItems.slice(0, MAX_ROWS).map((item, idx) => (
                    <div key={idx} className={`fs-recheck-row fs-recheck-row--${item.status}`}>
                      <span className={item.status === 'matched' ? 'fs-dim' : `fs-recheck-${item.status}`}>
                        {STATUS_WORDS[item.status] ?? 'Not checked'}
                      </span>
                      <span className="fs-recheck-name" title={item.relative_path}>{item.relative_path}</span>
                      <span className="fs-dim">{item.detail}</span>
                      <span className="fs-dim">{formatSize(item.local_size)}</span>
                    </div>
                  ))
                )}
                {displayedItems.length > MAX_ROWS && (
                  <div className="fs-empty-state">
                    The first {MAX_ROWS} of {displayedItems.length} files are shown. Filter to see others.
                  </div>
                )}
              </div>
            </>
          )}
        </div>

        <div className="fs-modal-footer">
          <Button variant="chrome" onClick={onClose}>
            Close
          </Button>
          {!loading && summary?.sampled_files > 0 && (
            <Button variant="chrome" onClick={() => runRecheck(true)} title="Reads the large files back in full. This takes as long as downloading them.">Compare every byte</Button>
          )}
          {loading ? null : damagedItems.length > 0 ? (
            <Button
              variant="chrome" active
              onClick={handleRepairOnly}
            >
              Upload {damagedItems.length} damaged {damagedItems.length === 1 ? 'file' : 'files'} again
            </Button>
          ) : summary && summary.total_files > 0 ? (
            <div className={unverified > 0 ? 'fs-dim' : 'fs-success'}>
              {verdict(summary)}
            </div>
          ) : null}
        </div>
      </ModalPanel>
    </ModalOverlay>
  );
}
