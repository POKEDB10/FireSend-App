import { useCallback, useEffect, useMemo, useRef } from 'react';
import { emitTo } from '@tauri-apps/api/event';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import { createAppClient } from '../client/appClient.js';
import useEditorWorkspace from '../hooks/useEditorWorkspace.js';
import { useUnsavedEditsGuard } from '../hooks/useUnsavedEditsGuard.js';
import {
  APPEARANCE_STORAGE_KEY, applyThemeTokens, CUSTOM_THEMES_STORAGE_KEY, DENSITY_STORAGE_KEY,
  getStoredActiveThemeId, getStoredDensity, SYSTEM_THEME_ID, THEME_STORAGE_KEY, watchSystemTheme,
} from '../theme/themeEngine.js';
import RemoteEditorWorkspace from './RemoteEditorWorkspace.jsx';

const LOOK_KEYS = [THEME_STORAGE_KEY, DENSITY_STORAGE_KEY, CUSTOM_THEMES_STORAGE_KEY, APPEARANCE_STORAGE_KEY];

/** A window with opened files as tabs. Which files: the app keeps them until this page fetches them (file_windows.rs). */
export default function FilesWindow() {
  const client = useMemo(() => createAppClient(), []);
  const here = useMemo(() => getCurrentWebviewWindow(), []);
  const editor = useEditorWorkspace();
  const { workspace, activeTab, openFile, releaseTab, requestCloseWorkspace } = editor;
  const tabCount = workspace.tabs.length;
  useUnsavedEditsGuard(client, editor.hasDirtyTabs, requestCloseWorkspace);

  /** Moves a tab, with its unsaved text, to the window `to` or to a new one at `at` (screen position). */
  const moveTab = useCallback(async (tabId, { to, at, index } = {}) => {
    await releaseTab(tabId, (file) => client.files.open([{ ...file, index }], { newWindow: !to, target: to, at }));
  }, [client.files, releaseTab]);

  // Always the newest functions; the listeners below stay the same.
  const latest = useRef({});
  latest.current = { openFile, moveTab, requestCloseWorkspace, tabCount };
  useEffect(() => {
    const take = async () => (await client.files.take()).forEach((file) => latest.current.openFile(file));
    const listening = [
      here.listen('files:waiting', take),
      here.listen('files:move-tab', ({ payload }) => latest.current.moveTab(payload.tabId, { to: payload.to, index: payload.index }).catch(() => {})),
      here.listen('files:close', () => {
        client.system.editorUnsaved(true).catch(() => {}); // this page reacts
        if (latest.current.tabCount) latest.current.requestCloseWorkspace();
        else client.files.close().catch(() => {});
      }),
    ];
    listening[0].then(take, take);
    return () => listening.forEach((one) => one.then((off) => off(), () => {}));
  }, [client, here]);

  // The browser's own reload would throw the page away, and unsaved text with it.
  useEffect(() => {
    const noReload = (event) => {
      if (event.key === 'F5' || ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'r')) event.preventDefault();
    };
    window.addEventListener('keydown', noReload);
    return () => window.removeEventListener('keydown', noReload);
  }, []);

  // The last tab closes the window.
  const hadTabs = useRef(false);
  useEffect(() => {
    if (tabCount) hadTabs.current = true;
    else if (hadTabs.current) client.files.close().catch(() => {});
  }, [client, tabCount]);

  const title = activeTab ? `${activeTab.isDirty ? '* ' : ''}${activeTab.name} - FireSend` : 'FireSend';
  useEffect(() => {
    document.title = title;
    client.files.title(title).catch(() => {});
  }, [client, title]);

  // Theme and units are changed in the main window.
  useEffect(() => {
    const look = () => applyThemeTokens(getStoredActiveThemeId(), getStoredDensity());
    const stored = ({ key }) => { if (key === null || LOOK_KEYS.includes(key)) look(); };
    const units = () => client.settings.get().catch(() => {});
    const offSystem = watchSystemTheme(() => { if (getStoredActiveThemeId() === SYSTEM_THEME_ID) look(); });
    window.addEventListener('storage', stored);
    window.addEventListener('focus', units);
    units();
    return () => {
      offSystem?.();
      window.removeEventListener('storage', stored);
      window.removeEventListener('focus', units);
    };
  }, [client]);

  return (
    <RemoteEditorWorkspace
      windowId={here.label}
      workspace={workspace}
      dirtyPrompt={editor.dirtyPrompt}
      onActivateTab={editor.activateTab}
      onUpdateTab={editor.updateTab}
      onRegisterController={editor.registerController}
      onRunTabAction={editor.runTabAction}
      onRunWorkspaceAction={editor.runWorkspaceAction}
      onResolveDirtyPrompt={editor.resolveDirtyPrompt}
      onCloseTab={editor.requestCloseTab}
      onReorderTab={editor.reorderTab}
      onMoveTab={moveTab}
      onFetchTab={(from, tabId, index) => emitTo(from, 'files:move-tab', { tabId, to: here.label, index })}
      onSaved={(tab) => emitTo('main', 'files:saved', { source: tab.source }).catch(() => {})}
    />
  );
}
