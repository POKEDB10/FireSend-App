import { serverType } from '../utils/serverType.js';
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { desktopClient } from '../client/desktopClient.js';
import AppIcon from './AppIcon.jsx';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';

const typeLabels = { webdav: 'WebDAV', s3: 'S3', ftps: 'FTPS', ftp: 'FTP' };

// Profile row: isActive = selected in picker, isConnected = currently live session. Styles live in index.css
// (.fs-profile-row*): a row with inline style objects cost ~1 ms each to render and ignored the theme.
export const ProfileRow = memo(function ProfileRow({ profile, isActive, isConnected, onClick, depth = 0, onMoveClick }) {
  const type = typeLabels[serverType(profile.protocol).family];
  const tags = profile.tags || [];
  const state = isConnected ? ' fs-profile-row--connected' : isActive ? ' fs-profile-row-active' : '';

  return (
    <div
      data-profile-id={profile.id}
      className={`fs-profile-row${state}`}
      onClick={onClick}
    >
      <div className="fs-profile-row__name" style={depth ? { paddingLeft: depth * 18 } : undefined}>
        <button type="button" className="fs-profile-row__title">
          {(isConnected || isActive) && <span className="fs-profile-row__dot" aria-hidden="true" />}
          <span className="fs-profile-row__label">{profile.name}</span>
          {isConnected && <span className="fs-profile-row__live">Connected</span>}
        </button>
        {tags.length > 0 && (
          <div className="fs-profile-row__tags">{tags.join(', ')}</div>
        )}
      </div>
      <span className="fs-profile-row__cell">{profile.host || '-'}{type && ` ${type}`}</span>
      <span className="fs-profile-row__cell">{profile.username || '-'}</span>
      <span className="fs-profile-row__end">
        {profile.proxyJump && (
          <span className="fs-proxy-jump-badge" title={`Connects through ${profile.proxyJump}`}>
            jump host
          </span>
        )}
        {profile.id && onMoveClick && (
          <button
            type="button"
            className="fs-move-to-btn"
            onClick={(e) => {
              e.stopPropagation();
              onMoveClick(profile);
            }}
            title="Move this server to a folder"
          >
            Move to...
          </button>
        )}
      </span>
    </div>
  );
});

// Profile count in this node and sub-nodes
function countProfiles(n) {
  let count = n.profiles?.length || 0;
  if (n.children) {
    for (const child of n.children) {
      count += countProfiles(child);
    }
  }
  return count;
}

// Folder Node recursive component
export function FolderView({
  node,
  depth = 0,
  activeProfileId,
  connectedProfileId,
  onSelectProfile,
  filterTag,
  searchQuery = '',
  onMoveClick,
}) {
  const [collapsed, setCollapsed] = useState(() => {
    try {
      const saved = JSON.parse(localStorage.getItem('firesend_collapsed_folders') || '{}');
      return Boolean(saved[node.folder.id]);
    } catch {
      return false;
    }
  });
  const [hovered, setHovered] = useState(false);
  const open = !collapsed || Boolean(searchQuery || filterTag); // a search shows what it found

  const toggleCollapsed = () => {
    setCollapsed((prev) => {
      const next = !prev;
      try {
        const saved = JSON.parse(localStorage.getItem('firesend_collapsed_folders') || '{}');
        saved[node.folder.id] = next;
        localStorage.setItem('firesend_collapsed_folders', JSON.stringify(saved));
      } catch {}
      return next;
    });
  };

  const matchesSearch = useCallback((p) => {
    if (!searchQuery) return true;
    const q = searchQuery.toLowerCase();
    const nameMatch = (p.name || '').toLowerCase().includes(q);
    const hostMatch = (p.host || '').toLowerCase().includes(q);
    const userMatch = (p.username || '').toLowerCase().includes(q);
    const tagMatch = p.tags && p.tags.some((t) => t.toLowerCase().includes(q));
    return nameMatch || hostMatch || userMatch || tagMatch;
  }, [searchQuery]);

  const totalCount = useMemo(() => countProfiles(node), [node]);
  const isEmpty = (!node.children || node.children.length === 0) && (!node.profiles || node.profiles.length === 0);

  // Filter profiles by tag and search query
  const matchingProfiles = useMemo(() => {
    if (!node.profiles) return [];
    return node.profiles.filter((p) => {
      if (filterTag && (!p.tags || !p.tags.includes(filterTag))) return false;
      return matchesSearch(p);
    });
  }, [node.profiles, filterTag, matchesSearch]);

  const hasMatchingDescendants = useMemo(() => {
    if (!filterTag && !searchQuery) return true;
    if (matchingProfiles.length > 0) return true;
    const checkChildren = (children) => {
      if (!children) return false;
      for (const c of children) {
        if (c.profiles?.some((p) => {
          if (filterTag && (!p.tags || !p.tags.includes(filterTag))) return false;
          return matchesSearch(p);
        })) return true;
        if (checkChildren(c.children)) return true;
      }
      return false;
    };
    return checkChildren(node.children);
  }, [filterTag, searchQuery, matchingProfiles, node.children, matchesSearch]);

  if ((filterTag || searchQuery) && !hasMatchingDescendants) {
    return null;
  }

  return (
    <div className="fs-folder-view-node" style={{ display: 'flex', flexDirection: 'column' }}>
      <div
        role="button"
        tabIndex={0}
        className="fs-folder-header-row"
        data-folder-id={node.folder.id}
        aria-expanded={open}
        onClick={toggleCollapsed}
        onKeyDown={(e) => {
          if (e.key !== 'Enter' && e.key !== ' ') return;
          e.preventDefault();
          toggleCollapsed();
        }}
        onMouseEnter={() => setHovered(true)}
        onMouseLeave={() => setHovered(false)}
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          padding: '8px 12px',
          paddingLeft: 12 + depth * 18,
          background: hovered ? 'var(--fs-hover)' : 'transparent',
          borderBottom: '1px solid var(--fs-border-soft)',
          cursor: 'pointer',
          userSelect: 'none',
          color: 'var(--fs-text)',
          fontSize: 13,
          fontWeight: 600,
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 7 }}>
          <span style={{ display: 'inline-flex', alignItems: 'center', color: 'var(--fs-text-dim)', width: 12, justifyContent: 'center' }}>
            <AppIcon name={open ? "chevron-down" : "chevron-right"} size={10} />
          </span>
          <span style={{ display: 'inline-flex', alignItems: 'center' }}>
            <AppIcon name={open ? "folder-open" : "folder"} size={14} />
          </span>
          <span>{node.folder.name}</span>
          <span
            style={{
              fontSize: 11,
              padding: '1px 6px',
              borderRadius: 10,
              background: 'var(--fs-surface-1)',
              color: 'var(--fs-text-dim)',
              fontWeight: 600,
            }}
          >
            {totalCount}
          </span>
        </div>
      </div>

      {open && (
        <div className="fs-folder-children-container">
          {/* Subfolders */}
          {node.children && node.children.map((child) => (
            <FolderView
              key={child.folder.id}
              node={child}
              depth={depth + 1}
              activeProfileId={activeProfileId}
              connectedProfileId={connectedProfileId}
              onSelectProfile={onSelectProfile}
              filterTag={filterTag}
              searchQuery={searchQuery}
              onMoveClick={onMoveClick}
            />
          ))}

          {/* Child profiles */}
          {matchingProfiles.map((profile) => (
            <ProfileRow
              key={profile.id}
              profile={profile}
              depth={depth + 1}
              isActive={profile.id === activeProfileId}
              isConnected={profile.id === connectedProfileId}
              onClick={() => onSelectProfile(profile.id)}
              onMoveClick={onMoveClick}
            />
          ))}

          {isEmpty && (
            <div
              style={{
                padding: '6px 12px',
                paddingLeft: 12 + (depth + 1) * 18,
                fontSize: 12,
                fontStyle: 'italic',
                color: 'var(--fs-text-dim)',
                borderBottom: '1px solid var(--fs-border-soft)',
              }}
            >
              (empty)
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function flattenFolders(nodes, result = []) {
  if (!nodes) return result;
  for (const n of nodes) {
    if (n.folder) result.push(n.folder);
    if (n.children && n.children.length > 0) {
      flattenFolders(n.children, result);
    }
  }
  return result;
}

export default function ProfilePicker({
  profiles = [],
  value = '',
  onChange,
  placeholder = 'Select profile...',
  connectedProfileId = '',
  renderTrigger = null,
}) {
  const [open, setOpen] = useState(false);
  const [treeData, setTreeData] = useState(null);
  const [selectedTag, setSelectedTag] = useState(null);
  const [searchQuery, setSearchQuery] = useState('');
  const [error, setError] = useState('');
  const [showNewFolderModal, setShowNewFolderModal] = useState(false);
  const [newFolderName, setNewFolderName] = useState('');
  // Move to... (every row) opens this folder chooser; profile_set_folder moves the profile (rust-requests R1).
  const [movingProfile, setMovingProfile] = useState(null);
  const [availableFolders, setAvailableFolders] = useState([]);

  // Selected profile record for trigger button
  const selected = useMemo(
    () => profiles.find((profile) => profile.id === value) || null,
    [profiles, value],
  );

  // Load tree data from desktopClient or fallback
  const loadTree = useCallback(async () => {
    try {
      const res = await desktopClient.presets.profileTreeGet();
      if (res && (res.rootFolders || res.rootProfiles)) {
        setAvailableFolders(flattenFolders(res.rootFolders));
        setTreeData(res);
        return;
      }
    } catch {
      // Fallback: build tree client-side from profiles prop
    }

    // Client-side fallback tree
    const rootProfiles = [];
    const foldersMap = new Map();
    const allTagsSet = new Set();

    for (const p of profiles) {
      if (!p.id) continue;
      if (p.tags) {
        p.tags.forEach((t) => allTagsSet.add(t));
      }
      if (p.folderId) {
        if (!foldersMap.has(p.folderId)) {
          foldersMap.set(p.folderId, {
            folder: { id: p.folderId, name: p.folderName || 'Folder', parent_id: null, sort_order: 0, created_at: 0 },
            children: [],
            profiles: [],
          });
        }
        foldersMap.get(p.folderId).profiles.push(p);
      } else {
        rootProfiles.push(p);
      }
    }

    const builtFolders = Array.from(foldersMap.values());
    setAvailableFolders(builtFolders.map((b) => b.folder));
    setTreeData({
      rootFolders: builtFolders,
      rootProfiles,
      totalProfiles: profiles.filter((p) => p.id).length,
      allTags: Array.from(allTagsSet).sort(),
    });
  }, [profiles]);

  useEffect(() => {
    if (open) {
      loadTree();
    }
  }, [open, loadTree]);

  // Window test hooks for automated capture & verification
  useEffect(() => {
    window.__openProfilePicker = () => setOpen(true);
    window.__closeProfilePicker = () => setOpen(false);
    window.__triggerCycleError = (msg) => {
      setError(msg || 'Folder hierarchy cannot contain cycles or exceed depth 5');
    };
    window.__setProfileTagFilter = (tag) => setSelectedTag(tag);
    window.__setProfileSearch = (query) => setSearchQuery(query);
    window.__setMockTreeData = (mockTree) => {
      setTreeData(mockTree);
      if (mockTree && mockTree.rootFolders) {
        setAvailableFolders(flattenFolders(mockTree.rootFolders));
      }
    };
    window.__openMoveModal = (profile) => setMovingProfile(profile);
    window.__getCollapsedState = () => {
      try {
        return JSON.parse(localStorage.getItem('firesend_collapsed_folders') || '{}');
      } catch {
        return {};
      }
    };
    return () => {
      delete window.__openProfilePicker;
      delete window.__closeProfilePicker;
      delete window.__triggerCycleError;
      delete window.__setProfileTagFilter;
      delete window.__setProfileSearch;
      delete window.__setMockTreeData;
      delete window.__openMoveModal;
      delete window.__getCollapsedState;
    };
  }, []);

  const allTags = useMemo(() => {
    if (treeData?.allTags && treeData.allTags.length > 0) {
      return treeData.allTags;
    }
    const tags = new Set();
    for (const p of profiles) {
      if (p.tags) {
        p.tags.forEach((t) => tags.add(t));
      }
    }
    return Array.from(tags).sort();
  }, [treeData, profiles]);

  const handleCreateFolder = async (e) => {
    e.preventDefault();
    const cleanName = newFolderName.trim();
    if (!cleanName) return;
    try {
      await desktopClient.folders.create(cleanName, null);
      setNewFolderName('');
      setShowNewFolderModal(false);
      await loadTree();
    } catch (err) {
      setError(String(err?.message || err || 'Failed to create folder'));
    }
  };

  const handleMoveProfile = async (targetFolderId) => {
    if (!movingProfile) return;
    try {
      if (desktopClient.presets?.profileSetFolder) {
        await desktopClient.presets.profileSetFolder(movingProfile.id, targetFolderId);
      }
      setMovingProfile(null);
      await loadTree();
    } catch (err) {
      setError(String(err?.message || err || 'Failed to move profile'));
    }
  };

  const matchesSearch = useCallback((p) => {
    if (!searchQuery) return true;
    const q = searchQuery.toLowerCase();
    const nameMatch = (p.name || '').toLowerCase().includes(q);
    const hostMatch = (p.host || '').toLowerCase().includes(q);
    const userMatch = (p.username || '').toLowerCase().includes(q);
    const tagMatch = p.tags && p.tags.some((t) => t.toLowerCase().includes(q));
    return nameMatch || hostMatch || userMatch || tagMatch;
  }, [searchQuery]);

  const panelRef = useRef(null);
  const folderFormRef = useRef(null);
  const movePanelRef = useRef(null);
  useModalFocus(panelRef, { open, onEscape: () => setOpen(false) });
  useModalFocus(movePanelRef, { open: Boolean(movingProfile), onEscape: () => setMovingProfile(null) });
  useModalFocus(folderFormRef, {
    open: showNewFolderModal,
    onEscape: () => {
      setShowNewFolderModal(false);
      setNewFolderName('');
    },
  });

  const dialog = open ? (
    <ModalOverlay
      variant="overlay"
      role="dialog"
      aria-modal="true"
      aria-labelledby="fs-profile-picker-title"
      onClick={(event) => {
        if (event.target === event.currentTarget) setOpen(false);
      }}
      style={{ zIndex: 20000 }}
    >
      <ModalPanel
        variant="card"
        ref={panelRef}
        className="fs-profile-picker"
      >
        <div className="fs-picker-toolbar">
          <span id="fs-profile-picker-title">Saved servers</span>
          <Input
            type="text"
            placeholder="Search servers or tags..."
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            variant="input"
          />
          <Button
            onClick={() => setShowNewFolderModal(true)}
            variant="chrome"
          >
            New folder
          </Button>
          <IconButton
            aria-label="Close"
            onClick={() => setOpen(false)}
            variant="icon" title="Close"
          >
            <AppIcon name="close" size={14} />
          </IconButton>
        </div>

        {/* Error Alert / Toast (e.g. Cycle or Depth rejection) */}
        {error && (
          <div
            role="alert"
            className="fs-cycle-error-alert"
          >
            <span>{error}</span>
            <IconButton
              aria-label="Dismiss error"
              onClick={() => setError('')}
              variant="icon" title="Dismiss error"
            >
              <AppIcon name="close" size={14} />
            </IconButton>
          </div>
        )}

        {/* Tag Filter Bar */}
        {allTags.length > 0 && (
          <div
            className="fs-tag-filter-bar"
          >
            <span>Tags</span>
            <Button
              onClick={() => setSelectedTag(null)}
              variant="chrome" aria-pressed={selectedTag === null}
            >
              All
            </Button>
            {allTags.map((tag) => {
              const active = selectedTag === tag;
              return (
                <Button
                  key={tag}
                  onClick={() => setSelectedTag(active ? null : tag)}
                  variant="chrome" aria-pressed={active}
                >
                  {tag}
                </Button>
              );
            })}
          </div>
        )}

        {/* Column Headers */}
        <div className="fs-picker-columns">
          <span>Name and tags</span>
          <span>Host</span>
          <span>User</span>
          <span />
        </div>

        {/* Tree Content */}
        <div className="fs-profile-tree-scroll" style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
          {/* New Connection Action Row */}
          {!searchQuery && !selectedTag && (
            <ProfileRow
              profile={{ id: '', name: 'New connection...', host: '', username: '', protocol: 'SFTP', tags: [] }}
              isActive={value === ''}
              isConnected={false}
              onClick={() => {
                onChange?.('');
                setOpen(false);
              }}
            />
          )}

          {treeData?.rootFolders && treeData.rootFolders.map((folderNode) => (
            <FolderView
              key={folderNode.folder.id}
              node={folderNode}
              depth={0}
              activeProfileId={value}
              connectedProfileId={connectedProfileId}
              onSelectProfile={(id) => {
                onChange?.(id);
                setOpen(false);
              }}
              filterTag={selectedTag}
              searchQuery={searchQuery}
              onMoveClick={setMovingProfile}
            />
          ))}

          {/* Root Profiles */}
          {treeData?.rootProfiles && (
            treeData.rootProfiles
              .filter((p) => {
                if (selectedTag && (!p.tags || !p.tags.includes(selectedTag))) return false;
                return matchesSearch(p);
              })
              .map((profile) => (
                <ProfileRow
                  key={profile.id}
                  profile={profile}
                  depth={0}
                  isActive={Boolean(profile.id) && profile.id === value}
                  isConnected={Boolean(profile.id) && profile.id === connectedProfileId}
                  onClick={() => {
                    onChange?.(profile.id);
                    setOpen(false);
                  }}
                  onMoveClick={setMovingProfile}
                />
              ))
          )}

          {(!treeData?.rootFolders?.length && !treeData?.rootProfiles?.length && !profiles.length) && (
            <div style={{ padding: '24px 16px', color: 'var(--fs-text-dim)', fontSize: 13, textAlign: 'center' }}>
              No profiles configured yet.
            </div>
          )}
        </div>

        {/* Create Folder Modal */}
        {showNewFolderModal && typeof document !== 'undefined' && createPortal(
          <ModalOverlay
            variant="overlay"
            role="dialog"
            aria-modal="true"
            aria-labelledby="fs-new-folder-title"
            style={{ zIndex: 99999 }}
            onClick={(e) => {
              if (e.target === e.currentTarget) {
                setShowNewFolderModal(false);
                setNewFolderName('');
              }
            }}
          >
            <form
              ref={folderFormRef}
              onSubmit={handleCreateFolder}
              className="fs-picker-form"
            >
              <div id="fs-new-folder-title">Create new folder</div>
              <Input
                type="text"
                autoFocus
                placeholder="Folder name (e.g. Production)"
                value={newFolderName}
                onChange={(e) => setNewFolderName(e.target.value)}
                variant="input"
              />
              <div className="fs-picker-actions">
                <Button
                  onClick={() => {
                    setShowNewFolderModal(false);
                    setNewFolderName('');
                  }}
                  variant="chrome"
                >
                  Cancel
                </Button>
                <Button type="submit" variant="chrome" active>
                  Create
                </Button>
              </div>
            </form>
          </ModalOverlay>,
          document.body
        )}

        {/* Move Profile Modal */}
        {movingProfile && typeof document !== 'undefined' && createPortal(
          <ModalOverlay
            variant="overlay"
            role="dialog"
            aria-modal="true"
            aria-label={`Move ${movingProfile.name}`}
            style={{ zIndex: 99999 }}
            onClick={(e) => {
              if (e.target === e.currentTarget) setMovingProfile(null);
            }}
          >
            <ModalPanel
              variant="card"
              ref={movePanelRef}
              className="fs-move-to-modal"
              style={{
                width: 400,
                padding: 'var(--fs-space-20)',
                gap: 'var(--fs-space-14)',
              }}
            >
              <div style={{ fontWeight: 600, fontSize: 15 }}>
                Move "{movingProfile.name}" to...
              </div>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6, maxHeight: 260, overflowY: 'auto' }}>
                <Button
                  variant="chrome" className="fs-move-dest-btn"
                  style={{ textAlign: 'left', padding: 'var(--fs-space-10) var(--fs-space-14)', fontSize: 'var(--fs-font-size-13)', display: 'flex', alignItems: 'center', gap: 'var(--fs-space-8)' }}
                  onClick={() => handleMoveProfile(null)}
                >
                  <AppIcon name="folder" size={14} />
                  <span>Root (Unfiled / No folder)</span>
                </Button>
                {availableFolders.map((f) => (
                  <Button
                    key={f.id}
                    variant="chrome" className="fs-move-dest-btn"
                    style={{ textAlign: 'left', padding: 'var(--fs-space-10) var(--fs-space-14)', fontSize: 'var(--fs-font-size-13)', display: 'flex', alignItems: 'center', gap: 'var(--fs-space-8)' }}
                    onClick={() => handleMoveProfile(f.id)}
                  >
                    <AppIcon name="folder-open" size={14} />
                    <span>{f.name}</span>
                  </Button>
                ))}
              </div>
              <div style={{ display: 'flex', justifyContent: 'flex-end', marginTop: 4 }}>
                <Button
                  variant="chrome"
                  onClick={() => setMovingProfile(null)}
                >
                  Cancel
                </Button>
              </div>
            </ModalPanel>
          </ModalOverlay>,
          document.body
        )}
      </ModalPanel>
    </ModalOverlay>
  ) : null;

  return (
    <>
      {typeof renderTrigger === 'function' ? (
        renderTrigger({ openPicker: () => setOpen(true), selected, open })
      ) : (
        <button
          type="button"
          className="fs-select"
          onClick={() => setOpen(true)}
          title={selected?.host || placeholder}
        >
          {selected ? (selected.host ? `${selected.name} (${selected.host})` : selected.name) : placeholder}
        </button>
      )}
      {typeof document !== 'undefined' && createPortal(dialog, document.body)}
    </>
  );
}
