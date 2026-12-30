import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import AppIcon from './AppIcon.jsx';
import IconButtonWithTooltip from './IconButtonWithTooltip.jsx';
import UniversalViewer from '../viewers/UniversalViewer.jsx';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';

const EMPTY_TABS = [];
const TAB_DRAG_TYPE = 'application/x-firesend-tab';
// The window's own title bar lies outside the page; a tab let go there stays.
const OUTSIDE_PX = 40;

function getFileTabIcon(path = '', name = '') {
  const target = String(name || path || '').toLowerCase();
  const ext = target.split('.').pop() || '';
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'ico', 'bmp', 'avif'].includes(ext)) return 'image';
  if (['mp4', 'webm', 'mov', 'mkv', 'avi', 'm4v'].includes(ext)) return 'video';
  if (['mp3', 'wav', 'ogg', 'flac', 'm4a', 'aac', 'wma'].includes(ext)) return 'audio';
  if (['zip', 'tar', 'gz', 'tgz', 'bz2', 'xz', '7z', 'rar'].includes(ext)) return 'zip';
  if (['html', 'htm', 'jsx', 'tsx', 'js', 'ts', 'vue', 'svelte', 'css', 'scss', 'json', 'py', 'rs', 'go', 'c', 'cpp', 'h', 'java', 'sh', 'ps1', 'bat', 'xml', 'yaml', 'yml', 'md', 'sql'].includes(ext)) return 'code';
  return 'file';
}

const COMMAND_PALETTE_COMMANDS = [
  { id: 'save', label: 'Save (Ctrl+S)', kind: 'tab', action: 'save' },
  { id: 'reload', label: 'Reload (Ctrl+R)', kind: 'tab', action: 'reload' },
  { id: 'close-tab', label: 'Close active tab (Ctrl+W)', kind: 'tab', action: 'close' },
  { id: 'close-other-tabs', label: 'Close other tabs', kind: 'workspace', action: 'closeOtherTabs' },
  { id: 'close-tabs-to-right', label: 'Close tabs to the right', kind: 'workspace', action: 'closeTabsToRight' },
  { id: 'close-all-saved-tabs', label: 'Close all saved tabs', kind: 'workspace', action: 'closeAllSavedTabs' },
  { id: 'next-tab', label: 'Next tab (Ctrl+Tab)', kind: 'workspace', action: 'nextTab' },
  { id: 'previous-tab', label: 'Previous tab (Ctrl+Shift+Tab)', kind: 'workspace', action: 'previousTab' },
  { id: 'reopen-tab', label: 'Reopen closed tab (Ctrl+Shift+T)', kind: 'workspace', action: 'reopenTab' },
  { id: 'toggle-wrap', label: 'Toggle word wrap', kind: 'tab', action: 'toggleLineWrapping' },
  { id: 'toggle-read-only', label: 'Toggle read only', kind: 'tab', action: 'toggleReadOnly' },
  { id: 'open-search', label: 'Open search (Ctrl+F)', kind: 'tab', action: 'find' },
  { id: 'open-replace', label: 'Open replace', kind: 'tab', action: 'replace' },
  { id: 'go-to-line', label: 'Go to line (Ctrl+G)', kind: 'tab', action: 'goToLine' },
  { id: 'zoom-in', label: 'Zoom in (Ctrl++)', kind: 'tab', action: 'zoomIn' },
  { id: 'zoom-out', label: 'Zoom out (Ctrl+-)', kind: 'tab', action: 'zoomOut' },
  { id: 'zoom-reset', label: 'Reset zoom (Ctrl+0)', kind: 'tab', action: 'zoomReset' },
];

function DirtyDecisionDialog({ prompt, onAction }) {
  const panelRef = useRef(null);
  useModalFocus(panelRef, { open: !!prompt });
  useEffect(() => {
    if (!prompt) return undefined;
    const handleKeyDown = (event) => {
      if (event.key === 'Escape' && !prompt.busy) {
        event.preventDefault();
        onAction('cancel');
      } else if (event.key === 'Enter' && !prompt.busy && !(event.target instanceof HTMLButtonElement)) { // a focused button acts for itself
        event.preventDefault();
        onAction('save');
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [onAction, prompt]);

  if (!prompt) return null;

  const content = (
    <ModalOverlay
      variant="overlay"
      className="fs-editor-question"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget && !prompt.busy) onAction('cancel');
      }}
    >
      <ModalPanel
        variant="card"
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="firesend-editor-dirty-title"
        onMouseDown={(e) => e.stopPropagation()}
      >
        <div className="fs-modal-header">
          <h2 id="firesend-editor-dirty-title" className="fs-modal-title">{prompt.title}</h2>
        </div>
        <div className="fs-modal-body">
          {prompt.message}
          {prompt.error && <div role="alert" className="fs-danger">{prompt.error}</div>}
        </div>
        <div className="fs-modal-footer">
          <Button variant="chrome" onClick={() => onAction('cancel')} disabled={prompt.busy}>
            {prompt.cancelLabel || 'Cancel'}
          </Button>
          <Button variant="chrome" onClick={() => onAction('discard')} disabled={prompt.busy}>
            {prompt.discardLabel || "Don't save"}
          </Button>
          <Button variant="chrome" active autoFocus onClick={() => onAction('save')} disabled={prompt.busy}>
            {prompt.busy ? 'Saving...' : (prompt.saveLabel || 'Save')}
          </Button>
        </div>
      </ModalPanel>
    </ModalOverlay>
  );

  return typeof document !== 'undefined' ? createPortal(content, document.body) : content;
}

function RemoteEditorWorkspace({
  windowId = '',
  workspace,
  onActivateTab,
  onCloseTab,
  onReorderTab,
  onMoveTab,
  onFetchTab,
  onUpdateTab,
  onRegisterController,
  onRunTabAction,
  onRunWorkspaceAction,
  onResolveDirtyPrompt,
  dirtyPrompt,
  onSaved,
}) {
  const [tabContextMenu, setTabContextMenu] = useState(null);
  // Where a dragged tab would land: in front of the tab with this number.
  const [dropIndex, setDropIndex] = useState(null);
  const [commandPaletteOpen, setCommandPaletteOpen] = useState(false);
  const [commandPaletteQuery, setCommandPaletteQuery] = useState('');
  const [commandPaletteActiveIndex, setCommandPaletteActiveIndex] = useState(0);
  const commandPaletteInputRef = useRef(null);
  const tabsRef = useRef(null);
  const tabs = workspace?.tabs || EMPTY_TABS;
  const activeTab = useMemo(
    () => tabs.find((tab) => tab.tabId === workspace?.activeTabId) || tabs[0] || null,
    [tabs, workspace?.activeTabId],
  );

  const filteredCommandPaletteCommands = useMemo(() => {
    const query = String(commandPaletteQuery || '').trim().toLowerCase();
    if (!query) return COMMAND_PALETTE_COMMANDS;
    return COMMAND_PALETTE_COMMANDS.filter((command) => command.label.toLowerCase().includes(query));
  }, [commandPaletteQuery]);

  const closeCommandPalette = useCallback(() => {
    setCommandPaletteOpen(false);
    setCommandPaletteQuery('');
    setCommandPaletteActiveIndex(0);
  }, []);

  useEffect(() => {
    tabsRef.current?.querySelector('[aria-selected="true"]')?.scrollIntoView?.({ inline: 'nearest', block: 'nearest' });
  }, [workspace?.activeTabId]);

  useEffect(() => {
    if (!commandPaletteOpen) return;
    window.requestAnimationFrame(() => {
      commandPaletteInputRef.current?.focus?.();
      commandPaletteInputRef.current?.select?.();
    });
  }, [commandPaletteOpen]);

  useEffect(() => {
    setCommandPaletteActiveIndex(0);
  }, [commandPaletteQuery]);

  useEffect(() => {
    if (!commandPaletteOpen) return undefined;
    const handlePointerDown = (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest('[data-fs-command-palette="true"]')) return;
      closeCommandPalette();
    };
    window.addEventListener('mousedown', handlePointerDown, true);
    return () => {
      window.removeEventListener('mousedown', handlePointerDown, true);
    };
  }, [closeCommandPalette, commandPaletteOpen]);

  useEffect(() => {
    if (!tabContextMenu) return undefined;
    const handleCloseContextMenu = (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest('[data-fs-tab-context-menu="true"]')) return;
      setTabContextMenu(null);
    };
    window.addEventListener('mousedown', handleCloseContextMenu, true);
    return () => {
      window.removeEventListener('mousedown', handleCloseContextMenu, true);
    };
  }, [tabContextMenu]);

  const executeCommandPaletteCommand = useCallback(async (command) => {
    if (!command) return false;
    const activeTabId = activeTab?.tabId || null;
    if (command.kind === 'tab') {
      if (!activeTabId) return false;
      await onRunTabAction?.(activeTabId, command.action);
      closeCommandPalette();
      return true;
    }
    if (command.kind === 'workspace') {
      await onRunWorkspaceAction?.(command.action);
      closeCommandPalette();
      return true;
    }
    return false;
  }, [activeTab?.tabId, closeCommandPalette, onRunTabAction, onRunWorkspaceAction]);

  const handleKeyDown = useCallback((event) => {
    if (event.defaultPrevented || dirtyPrompt || !tabs.length) return;

    const targetElement = event.target instanceof Element ? event.target : null;
    const insideCommandPalette = !!targetElement?.closest('[data-fs-command-palette="true"]');
    const insideContextMenu = !!targetElement?.closest('[data-fs-tab-context-menu="true"]');
    const key = String(event.key || '').toLowerCase();
    const isPrimaryModifier = event.ctrlKey || event.metaKey;

    if (isPrimaryModifier && event.shiftKey && key === 'p') {
      event.preventDefault();
      event.stopPropagation();
      setCommandPaletteOpen(true);
      return;
    }

    if (commandPaletteOpen) {
      if (!insideCommandPalette && key === 'escape') {
        event.preventDefault();
        event.stopPropagation();
        closeCommandPalette();
      }
      return;
    }

    if (tabContextMenu) {
      if (!insideContextMenu && key === 'escape') {
        event.preventDefault();
        event.stopPropagation();
        setTabContextMenu(null);
      }
      return;
    }

    if (isPrimaryModifier && key === 'tab') {
      event.preventDefault();
      event.stopPropagation();
      onRunWorkspaceAction?.(event.shiftKey ? 'previousTab' : 'nextTab');
      return;
    }

    const tabAction = isPrimaryModifier && !event.altKey
      && (event.shiftKey ? key === 't' && 'reopenTab' : /^[1-9]$/.test(key) && `tab${key}`);
    if (tabAction) {
      event.preventDefault();
      event.stopPropagation();
      onRunWorkspaceAction?.(tabAction);
      return;
    }

    const insideCodeMirror = !!targetElement?.closest('.cm-editor');
    const insideNativeField = !!targetElement?.closest('input, textarea, select');
    if (!insideCodeMirror && insideNativeField) {
      return;
    }

    let action = null;
    if (isPrimaryModifier && !event.shiftKey && key === 's') action = 'save';
    else if (isPrimaryModifier && !event.shiftKey && key === 'w') action = 'close';
    else if (isPrimaryModifier && !event.shiftKey && key === 'r') action = 'reload';
    else if (isPrimaryModifier && !event.shiftKey && key === 'f') action = 'find';
    else if (isPrimaryModifier && !event.shiftKey && key === 'g') action = 'goToLine';
    else if (isPrimaryModifier && !event.shiftKey && (key === '=' || key === '+')) action = 'zoomIn';
    else if (isPrimaryModifier && !event.shiftKey && key === '-') action = 'zoomOut';
    else if (isPrimaryModifier && !event.shiftKey && key === '0') action = 'zoomReset';
    else if (!isPrimaryModifier && event.altKey && key === 'z') action = 'toggleLineWrapping';

    if (!action) return;

    event.preventDefault();
    event.stopPropagation();
    Promise.resolve(onRunTabAction?.(activeTab?.tabId, action)).catch(() => {});
  }, [activeTab?.tabId, closeCommandPalette, commandPaletteOpen, dirtyPrompt, onRunTabAction, onRunWorkspaceAction, tabContextMenu, tabs.length]);

  useEffect(() => {
    if (!tabs.length) return undefined;
    document.addEventListener('keydown', handleKeyDown, true);
    return () => {
      document.removeEventListener('keydown', handleKeyDown, true);
    };
  }, [handleKeyDown, tabs.length]);

  if (!tabs.length) {
    return null;
  }

  const landingIndex = (event) => {
    const boxes = [...tabsRef.current.querySelectorAll('[role="tab"]')].map((node) => node.getBoundingClientRect());
    const index = boxes.findIndex((box) => event.clientX < box.left + box.width / 2);
    return index < 0 ? boxes.length : index;
  };
  const dragOver = (event) => {
    if (!event.dataTransfer.types.includes(TAB_DRAG_TYPE)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = 'move';
    setDropIndex(landingIndex(event));
  };
  const drop = (event) => {
    setDropIndex(null);
    const dragged = event.dataTransfer.getData(TAB_DRAG_TYPE);
    if (!dragged) return;
    event.preventDefault();
    const { windowId: from, tabId } = JSON.parse(dragged);
    if (from === windowId) onReorderTab?.(tabId, landingIndex(event));
    else onFetchTab?.(from, tabId, landingIndex(event));
  };
  // Let go where nothing takes it: outside this window it gets a window of its own.
  const dragEnd = (event, tab) => {
    setDropIndex(null);
    const { clientX: x, clientY: y } = event;
    const outside = x < -OUTSIDE_PX || y < -OUTSIDE_PX || x > window.innerWidth + OUTSIDE_PX || y > window.innerHeight + OUTSIDE_PX;
    if (event.dataTransfer.dropEffect !== 'none' || !outside || tabs.length < 2) return;
    onMoveTab?.(tab.tabId, { at: [event.screenX - 80, event.screenY - 40] })?.catch?.(() => {});
  };

  const menuPosition = tabContextMenu && {
    top: Math.max(0, Math.min(tabContextMenu.y, window.innerHeight - 270)),
    left: Math.max(0, Math.min(tabContextMenu.x, window.innerWidth - 230)),
  };

  return (
    <>
      <div className="fs-editor-window">
          <div className="fs-editor-tabbar" onDragOver={dragOver} onDragLeave={() => setDropIndex(null)} onDrop={drop}>
            <div className="fs-editor-tabs" ref={tabsRef} role="tablist" aria-label="Open files">
              {tabs.map((tab, index) => {
                const active = tab.tabId === workspace.activeTabId;
                const tabIcon = getFileTabIcon(tab.remotePath || tab.localPath || tab.path, tab.name);
                return (
                  <div
                    key={tab.tabId}
                    className={`fs-editor-workspace-tab${active ? ' fs-editor-workspace-tab--active' : ''}`}
                    data-drop={dropIndex === index ? 'before' : dropIndex === tabs.length && index === tabs.length - 1 ? 'after' : undefined}
                    role="tab"
                    aria-selected={active}
                    tabIndex={0}
                    draggable
                    onDragStart={(event) => {
                      event.dataTransfer.effectAllowed = 'move';
                      event.dataTransfer.setData(TAB_DRAG_TYPE, JSON.stringify({ windowId, tabId: tab.tabId }));
                    }}
                    onDragEnd={(event) => dragEnd(event, tab)}
                    onMouseDown={(event) => { if (event.button === 1) event.preventDefault(); }}
                    onAuxClick={(event) => { if (event.button === 1) onCloseTab?.(tab.tabId); }}
                    onClick={() => onActivateTab?.(tab.tabId)}
                    onContextMenu={(event) => {
                      event.preventDefault();
                      event.stopPropagation();
                      setTabContextMenu({
                        x: event.clientX,
                        y: event.clientY,
                        tabId: tab.tabId,
                        tab,
                      });
                    }}
                    onKeyDown={(event) => {
                      if (event.target === event.currentTarget && (event.key === 'Enter' || event.key === ' ')) {
                        event.preventDefault();
                        onActivateTab?.(tab.tabId);
                      }
                    }}
                  >
                    <AppIcon name={tabIcon} size={13} />
                    <span className="fs-editor-name" title={tab.remotePath || tab.localPath || tab.path}>
                      {tab.name}
                    </span>
                    {tab.isDirty && <span className="fs-editor-dirty" title="Not saved" />}
                    <IconButton
                      aria-label="Close tab (Ctrl+W)" title="Close tab (Ctrl+W)"
                      onClick={(event) => {
                        event.stopPropagation();
                        onCloseTab?.(tab.tabId);
                      }}
                      className="fs-editor-tab-close"
                    >
                      <AppIcon name="close" size={12} />
                    </IconButton>
                  </div>
                );
              })}
            </div>
            <div className="fs-editor-actions">
              <IconButtonWithTooltip
                label="Commands (Ctrl+Shift+P)"
                onClick={() => setCommandPaletteOpen(true)}
                active={commandPaletteOpen}
                ariaPressed={commandPaletteOpen}
                tooltipPlacement="bottom"
              >
                <AppIcon name="search" />
              </IconButtonWithTooltip>
            </div>
          </div>

          <div className="fs-editor-body">
            {commandPaletteOpen ? (
              <div
                data-fs-command-palette="true"
                className="fs-context-menu fs-editor-commands"
              >
                <div className="fs-modal-header">
                  <Input
                    ref={commandPaletteInputRef}
                    value={commandPaletteQuery}
                    onChange={(event) => setCommandPaletteQuery(event.target.value)}
                    onKeyDown={(event) => {
                      if (!filteredCommandPaletteCommands.length) {
                        if (event.key === 'Escape') {
                          event.preventDefault();
                          closeCommandPalette();
                        }
                        return;
                      }
                      if (event.key === 'ArrowDown') {
                        event.preventDefault();
                        setCommandPaletteActiveIndex((current) => (current + 1) % filteredCommandPaletteCommands.length);
                      } else if (event.key === 'ArrowUp') {
                        event.preventDefault();
                        setCommandPaletteActiveIndex((current) => (
                          (current - 1 + filteredCommandPaletteCommands.length) % filteredCommandPaletteCommands.length
                        ));
                      } else if (event.key === 'Enter') {
                        event.preventDefault();
                        executeCommandPaletteCommand(filteredCommandPaletteCommands[commandPaletteActiveIndex]).catch(() => {});
                      } else if (event.key === 'Escape') {
                        event.preventDefault();
                        closeCommandPalette();
                      }
                    }}
                    placeholder="Type a command..."
                    variant="input"
                  />
                </div>
                <div className="fs-editor-command-list">
                  {filteredCommandPaletteCommands.length ? filteredCommandPaletteCommands.map((command, index) => {
                    const active = index === commandPaletteActiveIndex;
                    return (
                      <Button
                        key={command.id}
                        onMouseEnter={() => setCommandPaletteActiveIndex(index)}
                        onClick={() => {
                          executeCommandPaletteCommand(command).catch(() => {});
                        }}
                        className="fs-context-menu__item"
                        aria-current={active}
                      >
                        {command.label}
                      </Button>
                    );
                  }) : (
                    <div className="fs-modal-body">No commands match your search.</div>
                  )}
                </div>
              </div>
            ) : null}

            {tabs.map((tab) => (
              <div
                key={tab.tabId}
                className="fs-editor-workspace-pane"
                hidden={tab.tabId !== workspace.activeTabId}
                inert={tab.leaving}
              >
                <UniversalViewer
                  tabId={tab.tabId}
                  file={tab}
                  active={tab.tabId === workspace.activeTabId}
                  onSaved={() => onSaved?.(tab)}
                  onTabStateChange={onUpdateTab}
                  onRegisterController={onRegisterController}
                />
              </div>
            ))}
          </div>
      </div>

      {/* Tab Right-Click Context Menu Popup */}
      {tabContextMenu ? (
        <div
          data-fs-tab-context-menu="true"
          className="fs-context-menu fs-editor-tab-menu"
          style={menuPosition}
        >
          <button
            type="button"
            className="fs-context-menu__item"
            onClick={() => {
              onCloseTab?.(tabContextMenu.tabId);
              setTabContextMenu(null);
            }}
          >
            <span>Close tab</span>
            <small>Ctrl+W</small>
          </button>
          <button
            type="button"
            className="fs-context-menu__item"
            onClick={() => {
              onRunWorkspaceAction?.('closeOtherTabs', tabContextMenu.tabId);
              setTabContextMenu(null);
            }}
          >
            <span>Close other tabs</span>
          </button>
          <button
            type="button"
            className="fs-context-menu__item"
            onClick={() => {
              onRunWorkspaceAction?.('closeTabsToRight', tabContextMenu.tabId);
              setTabContextMenu(null);
            }}
          >
            <span>Close tabs to the right</span>
          </button>
          <button
            type="button"
            className="fs-context-menu__item"
            onClick={() => {
              onRunWorkspaceAction?.('closeAllSavedTabs');
              setTabContextMenu(null);
            }}
          >
            <span>Close saved tabs</span>
          </button>
          {tabs.length > 1 && (
            <button
              type="button"
              className="fs-context-menu__item"
              onClick={() => {
                onMoveTab?.(tabContextMenu.tabId)?.catch?.(() => {});
                setTabContextMenu(null);
              }}
            >
              <span>Move to a new window</span>
            </button>
          )}
          <hr />
          <button
            type="button"
            className="fs-context-menu__item"
            onClick={() => {
              const p = tabContextMenu.tab.remotePath || tabContextMenu.tab.localPath || tabContextMenu.tab.path || '';
              navigator.clipboard?.writeText?.(p).catch(() => {});
              setTabContextMenu(null);
            }}
          >
            <span>Copy full path</span>
          </button>
          <button
            type="button"
            className="fs-context-menu__item"
            onClick={() => {
              navigator.clipboard?.writeText?.(tabContextMenu.tab.name || '').catch(() => {});
              setTabContextMenu(null);
            }}
          >
            <span>Copy file name</span>
          </button>
          <button
            type="button"
            className="fs-context-menu__item"
            onClick={() => {
              onRunTabAction?.(tabContextMenu.tabId, 'reload');
              setTabContextMenu(null);
            }}
          >
            <span>Reload tab</span>
          </button>
        </div>
      ) : null}

      <DirtyDecisionDialog prompt={dirtyPrompt} onAction={onResolveDirtyPrompt} />
    </>
  );
}

export default memo(RemoteEditorWorkspace);
