import { useCallback, useMemo, useRef, useState } from 'react';

const PRIMARY_PANE_ID = 'primary';
const RECENT_FILES_LIMIT = 20;

// Names may begin or end with a space: a listed path is never trimmed.
function normalizeRemotePath(path) {
  const raw = String(path || '');
  if (!raw) return '/';
  const normalized = raw.startsWith('/') ? raw : `/${raw}`;
  return normalized.replace(/\/{2,}/g, '/');
}

function normalizeLocalPath(path) {
  return String(path || '');
}

function editorSource(file = {}) {
  return file.source === 'local' ? 'local' : 'remote';
}

function normalizeEditorPath(file = {}) {
  return editorSource(file) === 'local'
    ? normalizeLocalPath(file.localPath || file.path || '')
    : normalizeRemotePath(file.remotePath || file.path || '/');
}

/** `server`: where the saved connection led when the file was opened; its address may have been changed since. */
function buildTabKey(profileId, filePath, source = 'remote', server = '') {
  const normalizedPath = source === 'local' ? normalizeLocalPath(filePath) : normalizeRemotePath(filePath);
  return `${source}::${source === 'local' ? 'local' : `${profileId || ''}|${server || ''}`}::${normalizedPath}`;
}

function fileNameFromPath(path) {
  const normalized = String(path || '').replace(/\\/g, '/');
  const parts = normalized.split('/').filter(Boolean);
  return parts[parts.length - 1] || 'file';
}

function createTabId() {
  return `tab-${Date.now().toString(36)}-${Math.random().toString(16).slice(2, 8)}`;
}

function createWorkspaceTab(file = {}) {
  const source = editorSource(file);
  const filePath = normalizeEditorPath(file);
  const name = String(file.name || fileNameFromPath(filePath));
  return {
    ...file,
    tabId: createTabId(),
    source,
    profileId: source === 'local' ? null : file.profileId,
    remotePath: source === 'local' ? null : filePath,
    localPath: source === 'local' ? filePath : null,
    path: filePath,
    name,
    paneId: PRIMARY_PANE_ID,
    isDirty: false,
    isBinary: false,
    needsLargeFileConfirm: false,
    isLoading: true,
    readOnly: false,
    lineWrapping: false,
    zoomPercent: 100,
    viewMode: 'edit',
    selectionSnapshot: null,
    scrollSnapshot: null,
    encoding: 'UTF-8',
    lineEnding: 'LF',
  };
}

function upsertRecentFiles(previous = [], file = {}) {
  const source = editorSource(file);
  const filePath = normalizeEditorPath(file);
  const profileId = source === 'local' ? null : (file.profileId || null);
  const key = buildTabKey(profileId, filePath, source, file.server);
  const nextEntry = {
    key,
    source,
    profileId,
    ...(file.server && { server: file.server }),
    remotePath: source === 'local' ? null : filePath,
    localPath: source === 'local' ? filePath : null,
    path: filePath,
    name: String(file.name || fileNameFromPath(filePath)),
    openedAt: Date.now(),
  };
  const filtered = previous.filter((entry) => entry.key !== key);
  return [nextEntry, ...filtered].slice(0, RECENT_FILES_LIMIT);
}

function findNextActiveTabId(previousTabs, remainingTabs, removedIds, currentActiveTabId) {
  if (!removedIds.has(currentActiveTabId)) {
    return currentActiveTabId;
  }
  if (!remainingTabs.length) {
    return null;
  }

  const previousIndex = previousTabs.findIndex((tab) => tab.tabId === currentActiveTabId);
  if (previousIndex < 0) {
    return remainingTabs[remainingTabs.length - 1].tabId;
  }

  const preferredIndex = Math.min(previousIndex, remainingTabs.length - 1);
  return remainingTabs[Math.max(0, preferredIndex)]?.tabId || remainingTabs[remainingTabs.length - 1].tabId;
}

export default function useEditorWorkspace() {
  const [workspace, setWorkspace] = useState({
    tabs: [],
    activeTabId: null,
    activePaneId: PRIMARY_PANE_ID,
    recentFiles: [],
    lastOpenSeq: 0,
  });
  const [dirtyPrompt, setDirtyPrompt] = useState(null);
  const controllerMapRef = useRef(new Map());
  const pendingPromptRef = useRef(null);
  const tabsRef = useRef([]);
  tabsRef.current = workspace.tabs;
  const closedRef = useRef([]); // for Ctrl+Shift+T

  /** `index`: where the tab goes, else last. */
  const openFile = useCallback(({ index, ...file } = {}) => {
    const source = editorSource(file);
    const profileId = source === 'local' ? null : (file.profileId || null);
    const filePath = normalizeEditorPath(file);
    const lookupKey = buildTabKey(profileId, filePath, source, file.server);
    let openedTabId = null;

    setWorkspace((previous) => {
      // A tab that comes from another window brings its own unsaved text: never drop it for one that is open here.
      const existingTab = !file.draft && previous.tabs.find((tab) => buildTabKey(tab.profileId, normalizeEditorPath(tab), editorSource(tab), tab.server) === lookupKey);
      if (existingTab) {
        openedTabId = existingTab.tabId;
        return {
          ...previous,
          activeTabId: existingTab.tabId,
          activePaneId: existingTab.paneId || PRIMARY_PANE_ID,
          recentFiles: upsertRecentFiles(previous.recentFiles, {
            ...existingTab,
            profileId,
            source,
            path: filePath,
          }),
          lastOpenSeq: previous.lastOpenSeq + 1,
        };
      }

      const nextTab = createWorkspaceTab({
        ...file,
        source,
        profileId,
        path: filePath,
      });
      openedTabId = nextTab.tabId;
      return {
        ...previous,
        tabs: previous.tabs.toSpliced(index ?? previous.tabs.length, 0, nextTab),
        activeTabId: nextTab.tabId,
        activePaneId: nextTab.paneId,
        recentFiles: upsertRecentFiles(previous.recentFiles, nextTab),
        lastOpenSeq: previous.lastOpenSeq + 1,
      };
    });

    return openedTabId;
  }, []);

  const activateTab = useCallback((tabId) => {
    setWorkspace((previous) => {
      const targetTab = previous.tabs.find((tab) => tab.tabId === tabId);
      if (!targetTab) return previous;
      return {
        ...previous,
        activeTabId: tabId,
        activePaneId: targetTab.paneId || PRIMARY_PANE_ID,
        recentFiles: upsertRecentFiles(previous.recentFiles, targetTab),
      };
    });
  }, []);

  const updateTab = useCallback((tabId, patch) => {
    if (!tabId) return;
    setWorkspace((previous) => {
      let changed = false;
      const nextTabs = previous.tabs.map((tab) => {
        if (tab.tabId !== tabId) return tab;
        const nextPatch = typeof patch === 'function' ? patch(tab) : patch;
        if (!nextPatch || typeof nextPatch !== 'object') return tab;
        changed = true;
        return { ...tab, ...nextPatch };
      });
      return changed ? { ...previous, tabs: nextTabs } : previous;
    });
  }, []);

  const registerController = useCallback((tabId, controllerApi) => {
    if (!tabId) return;
    if (!controllerApi) {
      controllerMapRef.current.delete(tabId);
      return;
    }
    controllerMapRef.current.set(tabId, controllerApi);
  }, []);

  const closeTabsImmediate = useCallback((tabIds) => {
    const removedIds = new Set((tabIds || []).filter(Boolean));
    if (!removedIds.size) return;
    tabsRef.current.filter((tab) => removedIds.has(tab.tabId) && !tab.leaving)
      .forEach(({ source, profileId, server, path, name }) => closedRef.current.push({ source, profileId, server, path, name }));

    setWorkspace((previous) => {
      const remainingTabs = previous.tabs.filter((tab) => !removedIds.has(tab.tabId));
      return {
        ...previous,
        tabs: remainingTabs,
        activeTabId: findNextActiveTabId(previous.tabs, remainingTabs, removedIds, previous.activeTabId),
        activePaneId: remainingTabs.length ? previous.activePaneId : PRIMARY_PANE_ID,
      };
    });
  }, []);

  const saveTabs = useCallback(async (tabIds) => {
    const uniqueIds = [...new Set((tabIds || []).filter(Boolean))];
    for (const tabId of uniqueIds) {
      const controller = controllerMapRef.current.get(tabId);
      if (!controller?.save) return false;
      const ok = await controller.save();
      if (!ok) {
        return false;
      }
    }
    return true;
  }, []);

  const discardTabChanges = useCallback((tabIds) => {
    const uniqueIds = [...new Set((tabIds || []).filter(Boolean))];
    for (const tabId of uniqueIds) {
      controllerMapRef.current.get(tabId)?.discard?.();
    }
  }, []);

  const buildPromptState = useCallback((kind, targetTabIds, labels = {}, title, message) => ({
    kind,
    targetTabIds,
    title,
    message,
    saveLabel: labels.saveLabel || 'Save',
    discardLabel: labels.discardLabel || 'Discard',
    cancelLabel: labels.cancelLabel || 'Cancel',
    busy: false,
    error: '',
  }), []);

  const requestDirtyResolution = useCallback(({
    kind,
    targetTabIds,
    title,
    message,
    labels,
  }) => {
    const targetIds = [...new Set((targetTabIds || []).filter(Boolean))];
    if (!targetIds.length) {
      return Promise.resolve(true);
    }

    const dirtyIds = workspace.tabs
      .filter((tab) => targetIds.includes(tab.tabId) && tab.isDirty)
      .map((tab) => tab.tabId);

    if (!dirtyIds.length) {
      if (kind === 'close-tabs' || kind === 'close-workspace') {
        closeTabsImmediate(targetIds);
      }
      return Promise.resolve(true);
    }

    return new Promise((resolve) => {
      pendingPromptRef.current = {
        kind,
        targetTabIds: targetIds,
        dirtyTabIds: dirtyIds,
        resolve,
      };
      setDirtyPrompt(buildPromptState(kind, targetIds, labels, title, message));
    });
  }, [buildPromptState, closeTabsImmediate, workspace.tabs]);

  const resolveDirtyPrompt = useCallback(async (action) => {
    const pending = pendingPromptRef.current;
    if (!pending) return;

    if (action === 'cancel') {
      pending.resolve(false);
      pendingPromptRef.current = null;
      setDirtyPrompt(null);
      return;
    }

    setDirtyPrompt((current) => (current ? { ...current, busy: true, error: '' } : current));

    if (action === 'save') {
      const ok = await saveTabs(pending.dirtyTabIds);
      if (!ok) {
        setDirtyPrompt((current) => (
          current
            ? {
              ...current,
              busy: false,
              error: 'One or more files could not be saved. Fix the error and try again.',
            }
            : current
        ));
        return;
      }
    }

    if (pending.kind === 'close-tabs' || pending.kind === 'close-workspace') {
      closeTabsImmediate(pending.targetTabIds);
    }

    pending.resolve(true);
    pendingPromptRef.current = null;
    setDirtyPrompt(null);
  }, [closeTabsImmediate, saveTabs]);

  const requestCloseTab = useCallback((tabId) => {
    const targetTab = workspace.tabs.find((tab) => tab.tabId === tabId);
    const fileName = targetTab?.name || 'this file';
    return requestDirtyResolution({
      kind: 'close-tabs',
      targetTabIds: [tabId],
      title: `Save changes to "${fileName}"?`,
      message: 'Do you want to save the changes you made? Your changes will be lost if you close without saving.',
      labels: {
        saveLabel: 'Save',
        discardLabel: "Don't save",
        cancelLabel: 'Cancel',
      },
    });
  }, [requestDirtyResolution, workspace.tabs]);

  const requestCloseWorkspace = useCallback(() => requestDirtyResolution({
    kind: 'close-workspace',
    targetTabIds: workspace.tabs.map((tab) => tab.tabId),
    title: 'Save changes before closing?',
    message: 'There are unsaved changes across your open files. Do you want to save your work before closing the workspace?',
    labels: {
      saveLabel: 'Save all',
      discardLabel: "Don't save",
      cancelLabel: 'Cancel',
    },
  }), [requestDirtyResolution, workspace.tabs]);

  /** `tabId`: the tab whose menu was used, else the active one. */
  const runWorkspaceAction = useCallback(async (action, tabId = workspace.activeTabId) => {
    const tabs = workspace.tabs || [];
    if (!tabs.length) return false;

    if (action === 'reopenTab') {
      const last = closedRef.current.pop();
      if (last) openFile(last);
      return Boolean(last);
    }

    if (/^tab[1-9]$/.test(action)) {
      const number = Number(action.at(-1));
      const tab = number === 9 ? tabs.at(-1) : tabs[number - 1];
      if (tab) activateTab(tab.tabId);
      return Boolean(tab);
    }

    if (action === 'nextTab' || action === 'previousTab') {
      setWorkspace((previous) => {
        if (previous.tabs.length < 2) return previous;
        const currentIndex = Math.max(0, previous.tabs.findIndex((tab) => tab.tabId === previous.activeTabId));
        const offset = action === 'nextTab' ? 1 : -1;
        const nextIndex = (currentIndex + offset + previous.tabs.length) % previous.tabs.length;
        const nextTab = previous.tabs[nextIndex];
        if (!nextTab) return previous;
        return {
          ...previous,
          activeTabId: nextTab.tabId,
          activePaneId: nextTab.paneId || PRIMARY_PANE_ID,
          recentFiles: upsertRecentFiles(previous.recentFiles, nextTab),
        };
      });
      return true;
    }

    if (action === 'closeOtherTabs') {
      const targetTabIds = tabs
        .filter((tab) => tab.tabId !== tabId)
        .map((tab) => tab.tabId);
      if (!targetTabIds.length) return false;
      return requestDirtyResolution({
        kind: 'close-tabs',
        targetTabIds,
        title: 'Close Other Tabs',
        message: 'Save changes before closing the other tabs?',
        labels: {
          saveLabel: 'Save & Close Others',
          discardLabel: 'Discard & Close Others',
          cancelLabel: 'Cancel',
        },
      });
    }

    if (action === 'closeTabsToRight') {
      const currentIndex = tabs.findIndex((tab) => tab.tabId === tabId);
      if (currentIndex === -1 || currentIndex >= tabs.length - 1) return false;
      const targetTabIds = tabs.slice(currentIndex + 1).map((tab) => tab.tabId);
      if (!targetTabIds.length) return false;
      return requestDirtyResolution({
        kind: 'close-tabs',
        targetTabIds,
        title: 'Close tabs to the right',
        message: 'Save changes before closing tabs to the right?',
        labels: {
          saveLabel: 'Save & Close',
          discardLabel: 'Discard & Close',
          cancelLabel: 'Cancel',
        },
      });
    }

    if (action === 'closeAllSavedTabs') {
      const targetTabIds = tabs
        .filter((tab) => !tab.isDirty)
        .map((tab) => tab.tabId);
      if (!targetTabIds.length) return false;
      closeTabsImmediate(targetTabIds);
      return true;
    }

    return false;
  }, [activateTab, closeTabsImmediate, openFile, requestDirtyResolution, workspace.activeTabId, workspace.tabs]);

  const activeTab = useMemo(
    () => workspace.tabs.find((tab) => tab.tabId === workspace.activeTabId) || null,
    [workspace.activeTabId, workspace.tabs],
  );

  const runTabAction = useCallback(async (tabId, action) => {
    if (!tabId || !action) return false;

    if (action === 'save') {
      return saveTabs([tabId]);
    }

    if (action === 'discard') {
      discardTabChanges([tabId]);
      return true;
    }

    if (action === 'close') {
      return requestCloseTab(tabId);
    }

    const controller = controllerMapRef.current.get(tabId);
    const handler = controller?.[action];
    if (typeof handler !== 'function') {
      return false;
    }

    const result = await handler();
    return typeof result === 'boolean' ? result : true;
  }, [discardTabChanges, requestCloseTab, saveTabs]);

  const runActiveTabAction = useCallback((action) => {
    if (!workspace.activeTabId) {
      return Promise.resolve(false);
    }
    return runTabAction(workspace.activeTabId, action);
  }, [runTabAction, workspace.activeTabId]);

  /** Puts a tab in front of the tab at `index` (or last). */
  const reorderTab = useCallback((tabId, index) => {
    setWorkspace((previous) => {
      const from = previous.tabs.findIndex((tab) => tab.tabId === tabId);
      if (from < 0) return previous;
      const tabs = previous.tabs.filter((tab) => tab.tabId !== tabId);
      tabs.splice(index > from ? index - 1 : index, 0, previous.tabs[from]);
      return { ...previous, tabs };
    });
  }, []);

  /** Hands the tab with its unsaved text to `send`; it leaves this window only when that worked. */
  const releaseTab = useCallback(async (tabId, send) => {
    const tab = workspace.tabs.find((one) => one.tabId === tabId);
    if (!tab || tab.leaving) return;
    // A save on its way decides what is still unsaved; its answer must not come to a tab that is gone.
    await controllerMapRef.current.get(tabId)?.saveSettled?.();
    if (!tabsRef.current.some((one) => one.tabId === tabId && !one.leaving)) return;
    updateTab(tabId, { leaving: true }); // nothing can be typed any more
    const controller = controllerMapRef.current.get(tabId);
    const { source, profileId, server, remotePath, localPath, path, name } = tab;
    const draft = controller?.exportDraft ? controller.exportDraft() : tab.draft;
    try {
      await send({ source, profileId, server, remotePath, localPath, path, name, ...(draft ? { draft } : {}) });
    } catch (error) {
      updateTab(tabId, { leaving: false });
      throw error;
    }
    controller?.handOver?.();
    closeTabsImmediate([tabId]);
  }, [closeTabsImmediate, updateTab, workspace.tabs]);

  const dirtyTabIds = useMemo(
    () => workspace.tabs.filter((tab) => tab.isDirty).map((tab) => tab.tabId),
    [workspace.tabs],
  );

  return {
    workspace,
    activeTab,
    dirtyPrompt,
    dirtyTabIds,
    hasOpenTabs: workspace.tabs.length > 0,
    hasDirtyTabs: dirtyTabIds.length > 0,
    openFile,
    reorderTab,
    releaseTab,
    activateTab,
    updateTab,
    registerController,
    closeTabsImmediate,
    requestCloseTab,
    requestCloseWorkspace,
    resolveDirtyPrompt,
    runTabAction,
    runActiveTabAction,
    runWorkspaceAction,
  };
}
