import { isSftp } from './utils/serverType.js';
import { listen } from '@tauri-apps/api/event';
import { startTransition, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createAppClient } from './client/appClient.js';
import { DEFAULT_LAYOUT, LayoutProvider } from './stores/layoutStore.jsx';
import { loadLayout, persistLayout } from './services/layoutPersistence.js';
import { useDialogs } from './dialogs/DialogProvider.jsx';
import WorkbenchShell from './components/shell/WorkbenchShell.jsx';
import SettingsPage from './pages/SettingsPage.jsx';
import StatsPage from './pages/StatsPage.jsx';
import CommandPaletteModal from './components/CommandPaletteModal.jsx';
import Tour from './components/onboarding/Tour.jsx';
import RemoteUrlUploadModal from './components/RemoteUrlUploadModal.jsx';
import { openRemoteFile } from './services/openRemoteFile.js';
import { getPref, hydratePrefs, setPrefs } from './services/prefs.js';
import { hydratePerformancePrefs, registerPerformanceSyncClient } from './services/performancePrefs.js';
import { useStatsStore } from './stores/statsStore.js';
import { activityLogger } from './services/activityLogger.js';
import { useModalFocus } from './hooks/useModalFocus.js';
import { completedLogEntry } from './utils/transferLog.js';
import { trimMapToMaxByUpdatedAt } from './utils/trimMap.js';

function mergeTransferItem(previous, next) {
  if (!previous) return { ...next };
  const merged = { ...previous, ...next };
  if (!['queued', 'retry_wait'].includes(next.status)) {
    merged.done = Math.max(Number(previous.done ?? 0), Number(next.done ?? 0));
  }
  return merged;
}

export function isQueueTransfer(item) {
  return item && !['completed', 'skipped', 'cancelled', 'permanently_failed'].includes(item.status);
}

// Failed transfers share the active map (the Failed tab shows them) but are no work to do.
const isFailedTransfer = (item) => item.status === 'permanently_failed';


const NO_REST = { count: 0, bytes: 0, folders: new Map() };

/** `summary` counts the whole queue, `active` is the list the backend sent with it. */
function restOfQueue(summary, active) {
  if (!summary) return NO_REST;
  const folders = new Map(summary.folders.map((folder) => [folder.batchId, folder]));
  const live = active.filter(isQueueTransfer);
  // A short list is complete; the two answers can be a few rows apart.
  if (live.length < LISTED_ACTIVE_TRANSFERS) return { ...NO_REST, folders };
  const listedBytes = live.reduce((sum, item) => sum + Math.max(0, Number(item.size ?? 0) - Number(item.done ?? 0)), 0);
  return {
    count: Math.max(0, summary.live - live.length),
    bytes: Math.max(0, summary.liveBytesLeft - listedBytes),
    folders,
  };
}

function sameRows(rows, map) {
  return rows.length === map.size && rows.every((item) => {
    const old = map.get(item.id);
    return old && ['updatedAt', 'status', 'done', 'speed'].every((key) => old[key] === item[key]);
  });
}

function isDeleteJobTerminal(status) {
  return ['completed', 'completed_with_errors', 'failed', 'cancelled'].includes(String(status || ''));
}

function deleteJobLabel(job) {
  if (job.rootPaths?.length === 1) return job.rootPaths[0];
  return `${job.rootCount ?? job.rootPaths?.length ?? 0} root item(s)`;
}

const FLUSH_INTERVAL_MS = 180;
const LISTED_ACTIVE_TRANSFERS = 1000; // ACTIVE_LIST_LIMIT in app_db.rs
const MAX_ACTIVE_TRANSFERS = 4000;
const LIST_REFRESH_MS = 1000;

/** A refresh reads the whole folder: soon after the first finished file, then once a second while more finish. */
function refreshSoon(last, bump) {
  if (last.timer) return;
  last.timer = setTimeout(() => {
    last.timer = 0;
    last.at = Date.now();
    bump((value) => value + 1);
  }, Math.max(120, last.at + LIST_REFRESH_MS - Date.now()));
}
const MAX_COMPLETED_TRANSFERS = 2500;
const MAX_DELETE_JOBS = 200;
const TRANSFER_POLL_ACTIVE_MS = 700;
// While files are moving, events bring what has ended; the finished list itself is read again this often.
const FINISHED_LIST_MS = 5000;
const TRANSFER_POLL_IDLE_MS = 1800;
const TRANSFER_POLL_DISCONNECTED_MS = 3200;
const TRANSFER_POLL_HIDDEN_ACTIVE_MS = 1600;
const TRANSFER_POLL_HIDDEN_IDLE_MS = 4200;
const TRANSFER_POLL_HIDDEN_DISCONNECTED_MS = 6500;

function fileNameFromPath(path) {
  const normalized = String(path || '').replace(/\\/g, '/');
  const parts = normalized.split('/').filter(Boolean);
  return parts[parts.length - 1] || 'file';
}

export default function App({
  creds,
  onConnect,
  onConnectSaved,
  onDisconnect,
  openingName,
  relayCreds,
  onRelayConnect,
  takeTurn,
  onRelayDisconnect,
  themeMode,
  onThemeModeChange,
}) {
  const dialogs = useDialogs();
  const client = useMemo(() => createAppClient(), []);

  const [profiles, setProfiles] = useState([]);
  const sftp = isSftp(creds?.protocol);
  const [initialLayout, setInitialLayout] = useState(null);
  const [remotePath, setRemotePath] = useState(creds?.remotePath || '/');
  const [localPath, setLocalPath] = useState('');
  const [transfers, setTransfers] = useState([]);
  // What the listed rows leave out of a long queue, and the totals of each folder with work left.
  const [queueRest, setQueueRest] = useState(NO_REST);
  const [completedTransfers, setCompletedTransfers] = useState([]);
  const [deleteJobs, setDeleteJobs] = useState([]);
  const [transfersLoading, setTransfersLoading] = useState(false);
  const [activeDockTab, setActiveDockTab] = useState('queue');
  const [dockRequest, setDockRequest] = useState(0);
  // Asked for by name, so a tab that was switched off comes back.
  const openDockTab = (tab, pref) => {
    if (!getPref(pref)) setPrefs({ [pref]: true });
    setActiveDockTab(tab);
    setDockRequest((count) => count + 1);
    setActiveView('workbench');
  };
  const [logEntries, setLogEntries] = useState([]);
  const [remoteRefreshToken, setRemoteRefreshToken] = useState(0);
  const [localRefreshToken, setLocalRefreshToken] = useState(0);
  const [activeView, setActiveView] = useState('workbench');
  const [isCommandPaletteOpen, setIsCommandPaletteOpen] = useState(false);
  const [tourOpen, setTourOpen] = useState(false);
  const [isRemoteUrlUploadOpen, setIsRemoteUrlUploadOpen] = useState(null);
  const settingsPanelRef = useRef(null);
  const statsPanelRef = useRef(null);
  useModalFocus(settingsPanelRef, { open: activeView === 'settings', trap: false, onEscape: () => setActiveView('workbench') });
  useModalFocus(statsPanelRef, { open: activeView === 'stats', trap: false, onEscape: () => setActiveView('workbench') });

  const activeMapRef = useRef(new Map());
  const completedMapRef = useRef(new Map());
  const deleteJobMapRef = useRef(new Map());
  const flushRafRef = useRef(0);
  const flushTimerRef = useRef(0);
  const lastFlushAtRef = useRef(0);
  const transferStatusRef = useRef(new Map());
  const deleteStatusRef = useRef(new Map());
  const lastTransferPollErrorAtRef = useRef(0);
  const [pageHidden, setPageHidden] = useState(
    typeof document !== 'undefined' ? document.visibilityState === 'hidden' : false,
  );
  // A window with opened files saved one.
  useEffect(() => {
    const listening = listen('files:saved', ({ payload }) => {
      (payload?.source === 'local' ? setLocalRefreshToken : setRemoteRefreshToken)((value) => value + 1);
    });
    return () => { listening.then((off) => off(), () => {}); };
  }, []);

  // While rendering, so nothing is ever shown with this server and the folder of the one before. Also for another server
  // that starts in the folder of the same name.
  const start = `${creds?.sessionId}:${creds?.remotePath}`;
  const [startedAt, setStartedAt] = useState(start);
  if (startedAt !== start) {
    setStartedAt(start);
    if (creds?.remotePath) setRemotePath(creds.remotePath);
  }

  // Behind Settings and Stats the lists are not read again by themselves (services/outOfSight.js).
  const coveredSinceRef = useRef(0);
  useEffect(() => {
    if (activeView !== 'workbench') {
      coveredSinceRef.current ||= Date.now();
      return;
    }
    if (coveredSinceRef.current && Date.now() - coveredSinceRef.current > 10_000) {
      setRemoteRefreshToken((value) => value + 1);
      setLocalRefreshToken((value) => value + 1);
    }
    coveredSinceRef.current = 0;
  }, [activeView]);

  useEffect(() => {
    if (typeof document === 'undefined') return undefined;
    const handleVisibility = () => {
      setPageHidden(document.visibilityState === 'hidden');
    };
    document.addEventListener('visibilitychange', handleVisibility);
    return () => document.removeEventListener('visibilitychange', handleVisibility);
  }, []);

  useEffect(() => {
    registerPerformanceSyncClient(client);

    client.settings.get().then((settings) => {
      hydratePerformancePrefs(settings);
      hydratePrefs(settings, client);
    }).catch(() => {});
  }, [client]);

  useEffect(() => {
    useStatsStore.getState().setServer(creds?.profileId || null);
  }, [creds?.profileId]);

  useEffect(() => {
    useStatsStore.getState().startListening();
    return () => {
      useStatsStore.getState().stopListening();
    };
  }, []);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const handleKeyDown = (e) => {
      // Ctrl+K / Cmd+K -> Command Palette
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        if (!tourOpen) setIsCommandPaletteOpen((prev) => !prev);
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, [tourOpen]);

  useEffect(() => {
    const openTour = () => {
      setActiveView('workbench');
      setTourOpen(true);
    };
    window.addEventListener('firesend:tour', openTour);
    return () => window.removeEventListener('firesend:tour', openTour);
  }, []);

  const LOG_CAP = 1000;
  const appendLog = useCallback((message, type = 'info', meta = {}) => {
    const entry = { id: `${Date.now()}-${Math.random()}`, when: Date.now(), message, type };
    setLogEntries((previous) => {
      if (previous.length < LOG_CAP) return [...previous, entry];
      const next = previous.slice(-(LOG_CAP - 1));
      next.push(entry);
      return next;
    });
    activityLogger.log({
      category: meta.category || (type === 'error' ? 'system' : 'system'),
      action: meta.action || (type === 'error' ? 'system_error' : 'system_event'),
      subject: meta.subject || String(message || ''),
      details: meta.details || null,
      status: type === 'error' ? 'error' : type === 'ok' ? 'ok' : 'info',
      profileId: creds?.profileId || null,
    });
  }, [creds?.profileId]);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const handleUnhandledRejection = (event) => {
      const reason = event?.reason;
      const message = reason instanceof Error ? reason.message : String(reason ?? 'Unknown promise rejection');
      appendLog(`Unhandled promise rejection: ${message}`, 'error');
      event?.preventDefault?.();
    };
    window.addEventListener('unhandledrejection', handleUnhandledRejection);
    return () => {
      window.removeEventListener('unhandledrejection', handleUnhandledRejection);
    };
  }, [appendLog]);

  useEffect(() => {
    let disposed = false;
    let unlistenError = null;
    let unlistenPanic = null;

    const register = async (eventName, label, assign) => {
      try {
        const unlisten = await listen(eventName, (event) => {
          const payload = event?.payload;
          const message = payload instanceof Error
            ? payload.message
            : typeof payload === 'string'
              ? payload
              : String(payload?.message || payload || label);
          appendLog(`${label}: ${message}`, 'error');
        });
        if (disposed) {
          try {
            unlisten();
          } catch {
            // no-op
          }
          return;
        }
        assign(unlisten);
      } catch (error) {
        appendLog(`Failed to listen for ${eventName}: ${String(error?.message || error)}`, 'warn');
      }
    };

    register('tauri://error', 'Backend error', (unlisten) => {
      unlistenError = unlisten;
    });
    register('tauri://panic', 'Backend panic', (unlisten) => {
      unlistenPanic = unlisten;
    });

    return () => {
      disposed = true;
      if (typeof unlistenError === 'function') {
        try {
          unlistenError();
        } catch {
          // no-op
        }
      }
      if (typeof unlistenPanic === 'function') {
        try {
          unlistenPanic();
        } catch {
          // no-op
        }
      }
    };
  }, [appendLog]);

  const refreshProfiles = useCallback(async () => {
    try {
      const nextProfiles = await client.presets.list();
      // Asked at every focus: an unchanged list must not draw the whole app again.
      setProfiles((shown) => (JSON.stringify(shown) === JSON.stringify(nextProfiles) ? shown : nextProfiles));
    } catch (error) {
      appendLog(`Failed to load profiles: ${String(error?.message || error)}`, 'error');
    }
  }, [appendLog, client.presets]);

  const flushTransfers = useCallback(() => {
    const now = (typeof performance !== 'undefined' ? performance.now() : Date.now());
    const elapsed = now - lastFlushAtRef.current;

    const scheduleRafFlush = () => {
      if (flushRafRef.current) return;
      flushRafRef.current = requestAnimationFrame(() => {
        flushRafRef.current = 0;
        lastFlushAtRef.current = (typeof performance !== 'undefined' ? performance.now() : Date.now());
        startTransition(() => {
          setTransfers([...activeMapRef.current.values()]);
          setCompletedTransfers([...completedMapRef.current.values()]);
        });
      });
    };

    if (elapsed >= FLUSH_INTERVAL_MS) {
      if (flushTimerRef.current) {
        clearTimeout(flushTimerRef.current);
        flushTimerRef.current = 0;
      }
      scheduleRafFlush();
      return;
    }

    if (flushTimerRef.current) return;
    const waitMs = Math.max(0, Math.ceil(FLUSH_INTERVAL_MS - elapsed));
    flushTimerRef.current = setTimeout(() => {
      flushTimerRef.current = 0;
      scheduleRafFlush();
    }, waitMs);
  }, []);

  useEffect(() => {
    return () => {
      if (flushRafRef.current) cancelAnimationFrame(flushRafRef.current);
      if (flushTimerRef.current) clearTimeout(flushTimerRef.current);
    };
  }, []);

  const finishedListRef = useRef({ stamp: null, at: 0 });
  const remoteRefreshRef = useRef({ timer: 0, at: 0 });
  const localRefreshRef = useRef({ timer: 0, at: 0 });

  const scheduleRemoteRefresh = useCallback(() => refreshSoon(remoteRefreshRef.current, setRemoteRefreshToken), []);

  const scheduleLocalRefresh = useCallback(() => refreshSoon(localRefreshRef.current, setLocalRefreshToken), []);

  const applyTransferItemInternal = useCallback((item) => {
    if (!item?.id) return;
    const previousStatus = transferStatusRef.current.get(item.id);
    const nextStatus = item.status;
    const folderRead = String(item.batchKind || '').endsWith('_lazy');
    if (previousStatus !== nextStatus) {
      const label = item.relativePath || item.name || item.id;
      if (nextStatus === 'completed') {
        const { message, type } = completedLogEntry(label, item.error, folderRead ? 'Folder read' : 'Completed');
        appendLog(message, type);
      } else if (nextStatus === 'skipped') {
        appendLog(`Skipped: ${label}`, 'info');
      } else if (nextStatus === 'permanently_failed') {
        appendLog(`Failed: ${label}${item.error ? ` (${item.error})` : ''}`, 'error');
      } else if (nextStatus === 'cancelled') {
        appendLog(`Cancelled: ${label}`, 'warn');
      }
    }

    if (nextStatus === 'completed' || nextStatus === 'skipped') {
      activeMapRef.current.delete(item.id);
      // Its files are still to come: the finished list brings the folder's row once they are through.
      if (!folderRead) completedMapRef.current.set(item.id, mergeTransferItem(completedMapRef.current.get(item.id), item));
      transferStatusRef.current.set(item.id, item.status);
    } else if (item.status === 'cancelled') {
      activeMapRef.current.delete(item.id);
      completedMapRef.current.delete(item.id);
      transferStatusRef.current.delete(item.id);
    } else {
      activeMapRef.current.set(item.id, mergeTransferItem(activeMapRef.current.get(item.id), item));
      completedMapRef.current.delete(item.id);
      transferStatusRef.current.set(item.id, item.status);
    }

    if (previousStatus !== item.status && item.status === 'completed') {
      if (['up', 'remote_copy', 'remote_relay', 'remote_url'].includes(item.direction)) {
        scheduleRemoteRefresh();
      }
      if (String(item.direction || '').startsWith('down')) {
        scheduleLocalRefresh();
      }
    }
  }, [appendLog, scheduleLocalRefresh, scheduleRemoteRefresh]);

  const applyTransferItems = useCallback((items) => {
    const list = Array.isArray(items) ? items : [items];
    list.forEach((item) => applyTransferItemInternal(item));
    // Once per batch: each trim walks the whole list.
    trimMapToMaxByUpdatedAt(completedMapRef.current, MAX_COMPLETED_TRANSFERS);
    trimMapToMaxByUpdatedAt(activeMapRef.current, MAX_ACTIVE_TRANSFERS, isFailedTransfer);
    flushTransfers();
  }, [applyTransferItemInternal, flushTransfers]);

  const applyDeleteJob = useCallback((rawJob) => {
    const job = rawJob;
    if (!job?.id) return;

    const previousStatus = deleteStatusRef.current.get(job.id);
    deleteJobMapRef.current.set(job.id, job);
    deleteStatusRef.current.set(job.id, job.status);
    trimMapToMaxByUpdatedAt(deleteJobMapRef.current, MAX_DELETE_JOBS);

    startTransition(() => {
      setDeleteJobs([...deleteJobMapRef.current.values()]
        .sort((left, right) => Number(right.updatedAt ?? 0) - Number(left.updatedAt ?? 0)));
    });

    if (previousStatus !== job.status) {
      const label = deleteJobLabel(job);
      const deletedCount = Number(job.deletedFiles ?? 0) + Number(job.deletedDirs ?? 0);
      if ((job.status === 'running' || job.status === 'deleting') && (!previousStatus || previousStatus === 'queued')) {
        appendLog(`Delete started: ${label}`, 'info');
      } else if (job.status === 'completed') {
        appendLog(`Delete completed: ${label} (${deletedCount} item(s))`, 'ok');
      } else if (job.status === 'completed_with_errors') {
        appendLog(`Delete completed with errors: ${label} (${job.failedItems} failed)`, 'warn');
        (job.errors || []).forEach((item) => {
          appendLog(`Delete failed: ${item.path}${item.error ? ` (${item.error})` : ''}`, 'error');
        });
      } else if (job.status === 'failed') {
        appendLog(`Delete failed: ${label}${job.error ? ` (${job.error})` : ''}`, 'error');
        (job.errors || []).forEach((item) => {
          appendLog(`Delete failed: ${item.path}${item.error ? ` (${item.error})` : ''}`, 'error');
        });
      }
    }

    if (previousStatus !== job.status && isDeleteJobTerminal(job.status)) {
      const activeProfileId = creds?.profileId || null;
      if (!activeProfileId || !job.profileId || String(activeProfileId) === String(job.profileId)) {
        setRemoteRefreshToken((value) => value + 1);
      }
    }
  }, [appendLog, creds?.profileId]);

  const refreshTransfers = useCallback(async ({ silent = false } = {}) => {
    if (!silent) setTransfersLoading(true);
    try {
      const [listed, summary] = await Promise.all([
        client.transfer.list(),
        // Without the totals the list still works.
        Promise.resolve().then(() => client.transfer.queueSummary()).catch(() => null),
      ]);
      // Up to 2,500 rows: read them only when there is something new.
      const stamp = summary?.finished;
      const last = finishedListRef.current;
      const due = !silent || !stamp
        || (stamp !== last.stamp && (Date.now() - last.at >= FINISHED_LIST_MS || !listed.some(isQueueTransfer)));
      const completed = due ? await client.transfer.listCompleted() : null;
      if (due) finishedListRef.current = { stamp, at: Date.now() };
      const ended = completed ? new Map(completed.map((item) => [item.id, item])) : completedMapRef.current;
      // The lists are not read at the same moment, and an event can be newer than both: what has ended stays ended.
      const active = listed.filter((item) => !(ended.get(item.id)?.updatedAt >= item.updatedAt));
      const rest = restOfQueue(summary, listed);
      setQueueRest((prev) => (prev.count === rest.count && prev.bytes === rest.bytes && !prev.folders.size && !rest.folders.size ? prev : rest));
      if (!completed && sameRows(active, activeMapRef.current)) return;
      activeMapRef.current = new Map(active.map((item) => [item.id, item]));
      active.forEach((item) => ended.delete(item.id));
      completedMapRef.current = ended;
      transferStatusRef.current = new Map(
        [...active, ...ended.values()].map((item) => [item.id, item.status]),
      );
      trimMapToMaxByUpdatedAt(activeMapRef.current, MAX_ACTIVE_TRANSFERS, isFailedTransfer);
      trimMapToMaxByUpdatedAt(completedMapRef.current, MAX_COMPLETED_TRANSFERS);
      flushTransfers();
    } finally {
      if (!silent) setTransfersLoading(false);
    }
  }, [client.transfer, flushTransfers]);

  const handlePersistLayout = useCallback(async (partialLayout) => {
    try {
      await persistLayout(client, partialLayout);
    } catch (error) {
      appendLog(`Failed to persist layout: ${String(error?.message || error)}`, 'warn');
    }
  }, [appendLog, client]);

  useEffect(() => {
    let cancelled = false;
    let fallbackTimer = 0;

    (async () => {
      try {
        const layoutData = await loadLayout(client);
        if (!cancelled) {
          setInitialLayout(layoutData || { ...DEFAULT_LAYOUT });
        }
      } catch (error) {
        if (!cancelled) {
          appendLog(`Layout restore failed, using defaults: ${String(error?.message || error)}`, 'warn');
          setInitialLayout({ ...DEFAULT_LAYOUT });
        }
      }
    })();

    fallbackTimer = window.setTimeout(() => {
      if (cancelled) return;
      setInitialLayout((previous) => previous || { ...DEFAULT_LAYOUT });
    }, 2000);

    refreshProfiles().catch((error) => {
      appendLog(`Failed to load profiles: ${String(error?.message || error)}`, 'error');
    });
    refreshTransfers().catch((error) => {
      appendLog(`Failed to load transfers: ${String(error?.message || error)}`, 'error');
    });

    return () => {
      cancelled = true;
      if (fallbackTimer) {
        window.clearTimeout(fallbackTimer);
      }
    };
  }, [appendLog, client, refreshProfiles, refreshTransfers]);

  // The command line and assistants save servers too.
  useEffect(() => {
    window.addEventListener('focus', refreshProfiles);
    return () => window.removeEventListener('focus', refreshProfiles);
  }, [refreshProfiles]);

  useEffect(() => {
    let disposed = false;
    const unlisteners = [];

    ['transfer:state', 'transfer:progress', 'transfer:error', 'transfer:completed', 'desktop:transfer-progress-batch'].forEach((eventName) => {
      listen(eventName, (event) => {
        applyTransferItems(event?.payload || []);
      })
        .then((unlisten) => {
          if (disposed) {
            try {
              unlisten();
            } catch {
              // no-op
            }
            return;
          }
          unlisteners.push(unlisten);
        })
        .catch((error) => {
          appendLog(`Failed to listen for ${eventName}: ${String(error?.message || error)}`, 'warn');
        });
    });

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        try {
          unlisten();
        } catch {
          // no-op
        }
      }
    };
  }, [appendLog, applyTransferItems]);

  useEffect(() => {
    let disposed = false;
    let unlistenDeleteProgress = null;

    listen('delete:progress-batch', (event) => {
      const payload = event?.payload;
      const jobs = Array.isArray(payload) ? payload : [payload];
      jobs.forEach((job) => applyDeleteJob(job));
    })
      .then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlistenDeleteProgress = dispose;
      })
      .catch((error) => {
        appendLog(`Failed to listen for delete:progress-batch: ${String(error?.message || error)}`, 'warn');
      });

    return () => {
      disposed = true;
      if (typeof unlistenDeleteProgress === 'function') {
        unlistenDeleteProgress();
      }
    };
  }, [appendLog, applyDeleteJob]);

  useEffect(() => {
    let disposed = false;
    let unlistenListChanged = null;

    listen('transfer:list-changed', (event) => {
      const payload = event?.payload;
      if (payload?.id && payload?.status) {
        applyTransferItems(payload);
        return;
      }
      refreshTransfers({ silent: true }).catch(() => {});
    })
      .then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlistenListChanged = dispose;
      })
      .catch((error) => {
        appendLog(`Failed to listen for transfer:list-changed: ${String(error?.message || error)}`, 'warn');
      });

    return () => {
      disposed = true;
      if (typeof unlistenListChanged === 'function') {
        unlistenListChanged();
      }
    };
  }, [appendLog, applyTransferItems, creds?.profileId, refreshTransfers]);

  // A file edited in another app was saved back to the server: its size and date changed.
  useEffect(() => {
    const listening = listen('edit-external:state', ({ payload }) => {
      if (payload?.state === 'uploaded') scheduleRemoteRefresh();
    });
    listening.catch((error) => {
      appendLog(`Failed to listen for edit-external:state: ${String(error?.message || error)}`, 'warn');
    });
    return () => { listening.then((unlisten) => unlisten()).catch(() => {}); };
  }, [appendLog, scheduleRemoteRefresh]);

  useEffect(() => {
    let cancelled = false;
    let timerId = 0;

    const schedule = () => {
      if (cancelled) return;
      const hasActiveTransfers = [...activeMapRef.current.values()].some(isQueueTransfer);
      const waitMs = pageHidden
        ? (creds?.sessionId
          ? (hasActiveTransfers ? TRANSFER_POLL_HIDDEN_ACTIVE_MS : TRANSFER_POLL_HIDDEN_IDLE_MS)
          : TRANSFER_POLL_HIDDEN_DISCONNECTED_MS)
        : (creds?.sessionId
          ? (hasActiveTransfers ? TRANSFER_POLL_ACTIVE_MS : TRANSFER_POLL_IDLE_MS)
          : TRANSFER_POLL_DISCONNECTED_MS);
      timerId = window.setTimeout(tick, waitMs);
    };

    const tick = async () => {
      if (cancelled) return;
      try {
        await refreshTransfers({ silent: true });
      } catch (error) {
        const now = Date.now();
        // Throttle poll warnings to keep the log readable.
        if (now - lastTransferPollErrorAtRef.current > 8000) {
          lastTransferPollErrorAtRef.current = now;
          appendLog(`Transfer refresh delayed: ${String(error?.message || error)}`, 'warn');
        }
      } finally {
        schedule();
      }
    };

    schedule();

    return () => {
      cancelled = true;
      if (timerId) window.clearTimeout(timerId);
    };
  }, [appendLog, creds?.sessionId, pageHidden, refreshTransfers]);

  const handleTransferAction = useCallback(async (action, transferId) => {
    // Instant optimistic update (0ms UI feedback)
    setTransfers((prev) =>
      prev
        .map((item) => {
          if (item.id !== transferId) return item;
          if (action === 'pause') return { ...item, status: 'paused', speed: 0 };
          if (action === 'resume') return { ...item, status: 'queued' };
          if (action === 'cancel') return { ...item, status: 'cancelled', speed: 0 };
          if (action === 'retry') return { ...item, status: 'queued', error: null, speed: 0 };
          return item;
        })
        .filter((item) => !(item.id === transferId && action === 'remove'))
    );

    try {
      if (action === 'pause') await client.transfer.pause(transferId);
      if (action === 'resume') await client.transfer.resume(transferId);
      if (action === 'cancel') await client.transfer.cancel(transferId);
      if (action === 'retry') await client.transfer.retry(transferId);
      if (action === 'remove') await client.transfer.remove(transferId);
      await refreshTransfers();
    } catch (error) {
      appendLog(`Transfer action failed: ${String(error?.message || error)}`, 'error');
      await refreshTransfers();
    }
  }, [appendLog, client.transfer, refreshTransfers]);

  const handleBulkTransferAction = useCallback(async (bulkAction, itemIds = null, folders = []) => {
    const targetSet = Array.isArray(itemIds) && itemIds.length > 0 ? new Set(itemIds) : null;

    // Instant optimistic update across all targeted transfers (0ms UI feedback)
    setTransfers((prev) => {
      if (bulkAction === 'cancel' || bulkAction === 'cancelAll') {
        return prev.map((item) => {
          if (targetSet && !targetSet.has(item.id)) return item;
          if (!isQueueTransfer(item)) return item;
          return { ...item, status: 'cancelled', speed: 0 };
        });
      }
      if (bulkAction === 'pause' || bulkAction === 'pauseAll') {
        return prev.map((item) => {
          if (targetSet && !targetSet.has(item.id)) return item;
          if (!['queued', 'connecting', 'running', 'retry_wait'].includes(item.status)) return item;
          return { ...item, status: 'paused', speed: 0 };
        });
      }
      if (bulkAction === 'resume' || bulkAction === 'resumeAll' || bulkAction === 'startQueue') {
        return prev.map((item) => {
          if (targetSet && !targetSet.has(item.id)) return item;
          if (!['paused', 'retry_wait'].includes(item.status)) return item;
          return { ...item, status: 'queued' };
        });
      }
      if (bulkAction === 'retry' || bulkAction === 'retryAllFailed') {
        return prev.map((item) => {
          if (targetSet && !targetSet.has(item.id)) return item;
          if (item.status !== 'permanently_failed') return item;
          return { ...item, status: 'queued', error: null, speed: 0 };
        });
      }
      if (bulkAction === 'remove' || bulkAction === 'removeAllFailed') {
        return prev.filter((item) => {
          if (targetSet && !targetSet.has(item.id)) return true;
          return isQueueTransfer(item);
        });
      }
      if (bulkAction === 'clear' || bulkAction === 'clearAll' || bulkAction === 'purgeAll') {
        return prev.filter((item) => {
          if (targetSet && !targetSet.has(item.id)) return true;
          return false;
        });
      }
      return prev;
    });

    try {
      const response = await client.transfer.bulkAction(bulkAction, itemIds, folders);
      const count = response?.count ?? response?.affected ?? (Array.isArray(itemIds) ? itemIds.length : 0);
      if (bulkAction === 'pause' || bulkAction === 'pauseAll') {
        appendLog(`Paused ${count} transfer(s).`, count ? 'ok' : 'info');
      } else if (bulkAction === 'resume' || bulkAction === 'resumeAll' || bulkAction === 'startQueue') {
        appendLog(`Resumed ${count} transfer(s).`, count ? 'ok' : 'info');
      } else if (bulkAction === 'cancel' || bulkAction === 'cancelAll') {
        appendLog(`Cancelled ${count} transfer(s).`, count ? 'ok' : 'info');
      } else if (bulkAction === 'retry' || bulkAction === 'retryAllFailed') {
        appendLog(`Retrying ${count} transfer(s).`, count ? 'ok' : 'info');
      } else if (bulkAction === 'remove' || bulkAction === 'removeAllFailed') {
        appendLog(`Removed ${count} transfer(s).`, count ? 'ok' : 'info');
      }
      await refreshTransfers();
    } catch (error) {
      appendLog(`Bulk action failed: ${String(error?.message || error)}`, 'error');
      await refreshTransfers();
    }
  }, [appendLog, client.transfer, refreshTransfers]);

  const activeCount = useMemo(() => transfers.filter(isQueueTransfer).length + queueRest.count, [queueRest, transfers]);
  const failedCount = useMemo(() => transfers.filter(isFailedTransfer).length, [transfers]);

  const handleDisconnectRequested = useCallback(async () => {
    if (activeCount) {
      const confirmed = await dialogs.confirm({
        title: 'Disconnect',
        message: 'Transfers are still active. Disconnect anyway?',
        confirmLabel: 'Disconnect',
        cancelLabel: 'Stay connected',
        tone: 'danger',
      });
      if (!confirmed) return;
    }
    if (await client.files.unsaved().catch(() => false)) {
      const confirmed = await dialogs.confirm({
        title: 'Files with unsaved changes',
        message: 'A file window has changes that are not saved. The text stays there, but it can only be saved to this server while you are connected.',
        confirmLabel: 'Disconnect',
        cancelLabel: 'Stay connected',
        tone: 'danger',
      });
      if (!confirmed) return;
    }
    onDisconnect?.();
  }, [activeCount, client, dialogs, onDisconnect]);

  const clearSelectedCompleted = useCallback(async (ids) => {
    if (!ids || !ids.length) return;
    const idSet = new Set(ids);
    setCompletedTransfers((prev) => prev.filter((item) => !idSet.has(item.id)));
    try {
      await client.transfer.bulkAction('remove', ids);
      appendLog(`Cleared ${ids.length} completed record(s).`, 'ok');
      await refreshTransfers();
    } catch (error) {
      appendLog(`Cleared failed: ${String(error?.message || error)}`, 'error');
      await refreshTransfers();
    }
  }, [appendLog, client.transfer, refreshTransfers]);

  const clearAllCompleted = useCallback(async () => {
    if (!completedTransfers.length) return;
    const count = completedTransfers.length;
    setCompletedTransfers([]);
    try {
      await client.transfer.clearCompleted();
      appendLog(`Cleared ${count} completed record(s).`, 'ok');
      await refreshTransfers();
    } catch (error) {
      appendLog(`Clear completed failed: ${String(error?.message || error)}`, 'error');
      await refreshTransfers();
    }
  }, [appendLog, client.transfer, completedTransfers.length, refreshTransfers]);

  const clearLogs = useCallback(() => {
    setLogEntries([]);
  }, []);

  // Files open as tabs of a window of their own (FilesWindow.jsx); `newWindow`: not in the one that is open already.
  const handleOpenFile = useCallback(async (file, { newWindow = false } = {}) => {
    const show = (tab) => client.files.open([tab], { newWindow })
      .catch((error) => appendLog(String(error?.message || error), 'error'));
    if (file?.source === 'local') {
      const localPathValue = String(file?.localPath || file?.path || '');
      if (!localPathValue) {
        appendLog('Cannot open viewer: missing local path.', 'error');
        return;
      }
      const name = String(file?.name || fileNameFromPath(localPathValue));
      show({ source: 'local', name, path: localPathValue, localPath: localPathValue });
      activityLogger.log({
        category: 'editor_viewer',
        action: 'opened_local_file',
        subject: name,
        details: localPathValue,
        status: 'ok',
      });
      return;
    }

    const profileId = creds?.profileId;
    const remotePathValue = String(file?.remotePath || file?.path || '');
    if (!profileId) {
      appendLog('Cannot open viewer: no active profile.', 'error');
      return;
    }
    if (!remotePathValue) {
      appendLog('Cannot open viewer: missing remote path.', 'error');
      return;
    }

    openRemoteFile(client, creds, remotePathValue, { name: file?.name, newWindow })
      .catch((error) => appendLog(String(error?.message || error), 'error'));
  }, [appendLog, client, creds]);

  if (!initialLayout) {
    return (
      <div
        style={{
          height: '100%',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          background: 'var(--fs-surface)',
          color: 'var(--fs-text-dim)',
          fontSize: 13,
          fontWeight: 600,
        }}
      >
        Loading layout...
      </div>
    );
  }

  return (
    <LayoutProvider initialLayout={initialLayout} onPersist={handlePersistLayout}>
      <div className="fs-app-shell">
        <WorkbenchShell
        client={client}
        creds={creds}
        relayCreds={relayCreds}
        profiles={profiles}
        onProfilesChange={refreshProfiles}
        onConnected={(info) => {
          onConnect?.(info);
          setRemotePath(info.realPath || info.remotePath || '/');
        }}
        takeTurn={takeTurn}
        onRelayConnected={(info) => {
          onRelayConnect?.(info);
        }}
        onRelayDisconnect={onRelayDisconnect}
        onDisconnect={handleDisconnectRequested}
        remotePath={remotePath}
        localPath={localPath}
        onRemotePathChange={setRemotePath}
        onLocalPathChange={setLocalPath}
        transfers={transfers}
        queueRest={queueRest}
        deleteJobs={deleteJobs}
        transfersLoading={transfersLoading}
        completedTransfers={completedTransfers}
        activeCount={activeCount}
        failedCount={failedCount}
        onTransferAction={handleTransferAction}
        onBulkTransferAction={handleBulkTransferAction}
        onRefreshTransfers={refreshTransfers}
        onClearSelectedCompleted={clearSelectedCompleted}
        onClearAllCompleted={clearAllCompleted}
        activeDockTab={activeDockTab}
        dockRequest={dockRequest}
        onSetActiveDockTab={setActiveDockTab}
        onOpenFile={handleOpenFile}
        themeMode={themeMode}
        onThemeModeChange={onThemeModeChange}
        remoteRefreshToken={remoteRefreshToken}
        localRefreshToken={localRefreshToken}
        onRefreshRemote={() => setRemoteRefreshToken((v) => v + 1)}
        onRefreshLocal={() => setLocalRefreshToken((v) => v + 1)}
        onTransferItemsCreated={applyTransferItems}
        logEntries={logEntries}
        onLog={appendLog}
        onClearLogs={clearLogs}
        onPersistLayout={handlePersistLayout}
        activeView={activeView}
        onNavigateView={setActiveView}
        onOpenCommandPalette={() => setIsCommandPaletteOpen(true)}
        openingName={openingName}
      />
        {activeView === 'settings' && (
          <section ref={settingsPanelRef} className="fs-page" aria-label="Settings">
            <SettingsPage
              client={client}
              profiles={profiles}
              onProfilesChange={refreshProfiles}
              themeMode={themeMode}
              onThemeModeChange={onThemeModeChange}
              onBack={() => setActiveView('workbench')}
              onLog={appendLog}
            />
          </section>
        )}
        {activeView === 'stats' && (
          <section ref={statsPanelRef} className="fs-page" aria-label="Stats">
            <StatsPage sftp={sftp}
              client={client}
              transfers={transfers}
              completedTransfers={completedTransfers}
              onBack={() => setActiveView('workbench')}
              onOpenSettings={() => setActiveView('settings')}
            />
          </section>
        )}

        {/* Command Palette & Quick Switcher (Ctrl+K) */}
        <CommandPaletteModal sftp={sftp}
          isOpen={isCommandPaletteOpen}
          onClose={() => setIsCommandPaletteOpen(false)}
          profiles={profiles}
          onConnectProfile={onConnectSaved}
          onOpenRemoteUrlUpload={() => setIsRemoteUrlUploadOpen(creds?.sessionId)}
          onOpenSettings={() => setActiveView('settings')}
          onOpenTerminal={() => openDockTab('terminal', 'tabTerminal')}
          onOpenSync={() => openDockTab('sync', 'tabSync')}
          onClearTransfers={clearAllCompleted}
          onNavigateRemote={setRemotePath}
          onNavigateLocal={setLocalPath}
        />
        <Tour sftp={sftp} open={tourOpen} onClose={() => setTourOpen(false)} />

        {/* Remote URL Upload Modal */}
        <RemoteUrlUploadModal sftp={sftp}
          key={creds?.sessionId}
          isOpen={isRemoteUrlUploadOpen === creds?.sessionId}
          onClose={() => setIsRemoteUrlUploadOpen(null)}
          remoteDir={remotePath}
          profileId={creds?.profileId}
          onEnqueueSuccess={() => {
            setRemoteRefreshToken((v) => v + 1);
            refreshTransfers();
          }}
        />
      </div>
    </LayoutProvider>
  );
}
