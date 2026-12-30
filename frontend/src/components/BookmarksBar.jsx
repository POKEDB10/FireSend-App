import React, { useState, useEffect, useCallback } from 'react';
import AppIcon from './AppIcon.jsx';
import { desktopClient } from '../client/desktopClient.js';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';

const DEFAULT_REMOTE_BOOKMARKS = [
  { id: 'home', label: 'Home (~)', path: '~' },
  { id: 'var_log', label: 'Logs (/var/log)', path: '/var/log' },
  { id: 'etc_nginx', label: 'Nginx (/etc/nginx)', path: '/etc/nginx' },
  { id: 'var_www', label: 'Web (/var/www)', path: '/var/www' },
  { id: 'tmp', label: 'Temp (/tmp)', path: '/tmp' },
];

const DEFAULT_LOCAL_BOOKMARKS = [
  { id: 'downloads', label: 'Downloads', path: '~/Downloads' },
  { id: 'desktop', label: 'Desktop', path: '~/Desktop' },
  { id: 'documents', label: 'Documents', path: '~/Documents' },
  { id: 'projects', label: 'Projects', path: '~/Projects' },
];

// They may come from a backup, a file anyone can edit.
const usable = (pins) => (Array.isArray(pins) ? pins.filter((pin) => typeof pin?.path === 'string' && typeof pin.label === 'string') : null);

function storedBookmarks(storageKey) {
  try {
    return usable(JSON.parse(localStorage.getItem(storageKey)));
  } catch {
    return null;
  }
}

export default function BookmarksBar({
  isRemote = false,
  profileId = null,
  currentPath = '/',
  onNavigate,
}) {
  const storageKey = isRemote
    ? `firesend_remote_bookmarks_${profileId || 'global'}`
    : 'firesend_local_bookmarks';

  const defaults = isRemote ? DEFAULT_REMOTE_BOOKMARKS : DEFAULT_LOCAL_BOOKMARKS;
  const [bookmarks, setBookmarks] = useState(() => storedBookmarks(storageKey) ?? defaults);

  const [isAdding, setIsAdding] = useState(false);
  const [newLabel, setNewLabel] = useState('');

  useEffect(() => {
    // Another server may be shown before the settings answer: its pins must not be replaced by this one's.
    let current = true;
    setIsAdding(false);
    const saved = storedBookmarks(storageKey);
    setBookmarks(saved ?? defaults);
    if (!saved) {
      desktopClient.settings.get().then((settings) => {
        const stored = usable(JSON.parse(settings.bookmarksJson || '{}')?.[storageKey]);
        // A pin added while waiting is newer.
        if (!current || !stored || storedBookmarks(storageKey)) return;
        setBookmarks(stored);
        localStorage.setItem(storageKey, JSON.stringify(stored));
      }).catch(() => { /* the default pins stay */ });
    }
    return () => { current = false; };
  }, [storageKey, defaults]);

  const saveBookmarks = useCallback(
    (nextList) => {
      setBookmarks(nextList);
      try {
        localStorage.setItem(storageKey, JSON.stringify(nextList));
        desktopClient.settings.get().then((settings) => {
          let allBookmarks = {};
          if (settings.bookmarksJson) {
            try { allBookmarks = JSON.parse(settings.bookmarksJson) || {}; } catch (_e) { /* ignore */ }
          }
          allBookmarks[storageKey] = nextList;
          desktopClient.settings.set({ bookmarksJson: JSON.stringify(allBookmarks) }).catch(() => {});
        }).catch(() => {});
      } catch (_e) {
        // Ignore localStorage write errors
      }
    },
    [storageKey]
  );

  const handleAddCurrent = () => {
    if (!currentPath) return;
    // Split on both separators: a Windows path has no '/', so splitting on '/' alone returned the whole path.
    const defaultLabel = currentPath.split(/[\\/]/).filter(Boolean).pop() || currentPath;
    setNewLabel(defaultLabel);
    setIsAdding(true);
  };

  const handleConfirmAdd = (e) => {
    e.preventDefault();
    if (!newLabel.trim()) return;
    const item = {
      id: `${Date.now()}_${Math.random().toString(36).substr(2, 5)}`,
      label: newLabel.trim(),
      path: currentPath,
    };
    saveBookmarks([...bookmarks, item]);
    setIsAdding(false);
    setNewLabel('');
  };

  const handleRemove = (id, e) => {
    e.stopPropagation();
    saveBookmarks(bookmarks.filter((b) => b.id !== id));
  };

  return (
    <div className="fs-pane-row fs-bookmarks-bar" role="group" aria-label="Pinned folders">
      {isAdding ? (
        <form className="fs-pane-row" onSubmit={handleConfirmAdd}>
          <Input
            variant="input"
            type="text"
            autoFocus
            value={newLabel}
            onChange={(e) => setNewLabel(e.target.value)}
            placeholder="Bookmark label"
            aria-label="Bookmark label"
          />
          <Button variant="chrome" type="submit">Save</Button>
          <IconButton variant="icon" aria-label="Cancel" title="Cancel" onClick={() => setIsAdding(false)}>
            <AppIcon name="close" size={14} />
          </IconButton>
        </form>
      ) : (
        <Button className="fs-pin-folder" onClick={handleAddCurrent} title="Adds the open folder to this list">
          Pin this folder
        </Button>
      )}
      {bookmarks.map((b) => (
        <div className="fs-bookmark" key={b.id}>
          <Button title={b.path} aria-current={currentPath === b.path ? 'location' : undefined} onClick={() => onNavigate?.(b.path)}>
            {b.label}
          </Button>
          <IconButton onClick={(e) => handleRemove(b.id, e)} aria-label="Unpin" title="Unpin">
            <AppIcon name="close" size={12} />
          </IconButton>
        </div>
      ))}
    </div>
  );
}
