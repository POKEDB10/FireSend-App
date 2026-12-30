import { desktopClient } from '../client/desktopClient.js';

const MAX_IN_MEMORY_LOGS = 1000;
let inMemoryLogs = [];
const subscribers = new Set();
let pendingFlush = [];
let flushTimeout = null;

function notifySubscribers() {
  const snapshot = [...inMemoryLogs];
  subscribers.forEach((fn) => {
    try {
      fn(snapshot);
    } catch (e) {
      console.error('Activity logger subscriber error:', e);
    }
  });
}

function flushPendingLogs() {
  flushTimeout = null;
  if (pendingFlush.length === 0) return;
  const toFlush = [...pendingFlush];
  pendingFlush = [];

  // Persist to SQLite in background with zero UI thread blocking
  desktopClient.activityLog.record(toFlush).catch(() => {
    // Silent catch - local memory is primary and unaffected
  });
}

export const activityLogger = {
  /**
   * Log an activity event.
   * @param {Object} options
   * @param {string} options.category - "file_system" | "editor_viewer" | "transfer" | "connection" | "settings_workspace" | "terminal" | "system"
   * @param {string} options.action - e.g. "open_file", "save_file", "delete", "rename", "theme_change", etc.
   * @param {string} options.subject - file path, profile name, setting name, etc.
   * @param {string} [options.details] - optional extra details
   * @param {string} [options.profileId] - optional profile ID
   * @param {"ok"|"error"|"info"|"warn"} [options.status="info"]
   */
  log({
    category = 'system',
    action = 'action',
    subject = '',
    details = null,
    profileId = null,
    status = 'info',
  } = {}) {
    const entry = {
      id: typeof crypto !== 'undefined' && crypto.randomUUID ? crypto.randomUUID() : `act_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`,
      category,
      action,
      subject: String(subject || ''),
      details: details ? String(details) : null,
      profileId: profileId || null,
      status,
      createdAt: Date.now(),
    };

    // Fast prepend to ring buffer (capped at MAX_IN_MEMORY_LOGS)
    inMemoryLogs.unshift(entry);
    if (inMemoryLogs.length > MAX_IN_MEMORY_LOGS) {
      inMemoryLogs.length = MAX_IN_MEMORY_LOGS;
    }

    notifySubscribers();

    // Queue for micro-batched background persistence
    pendingFlush.push(entry);
    if (!flushTimeout) {
      flushTimeout = setTimeout(flushPendingLogs, 150);
    }

    return entry;
  },

  /**
   * Subscribe to live activity log updates
   * @param {Function} callback - Receives array of logs
   * @returns {Function} unsubscribe function
   */
  subscribe(callback) {
    if (typeof callback === 'function') {
      subscribers.add(callback);
      callback([...inMemoryLogs]);
    }
    return () => {
      subscribers.delete(callback);
    };
  },

  /**
   * Get current in-memory log snapshot
   */
  getSnapshot() {
    return [...inMemoryLogs];
  },

  /**
   * Remove the entries that match, also from the batch not yet saved, so they are not written after a clear.
   */
  remove(matches) {
    inMemoryLogs = inMemoryLogs.filter((entry) => !matches(entry));
    pendingFlush = pendingFlush.filter((entry) => !matches(entry));
    notifySubscribers();
  },

  /**
   * Hydrate in-memory logs from SQLite on app boot
   */
  async hydrateFromDatabase(profileId = null) {
    try {
      const records = await desktopClient.activityLog.list({
        profileId,
        limit: 300,
      });
      if (Array.isArray(records) && records.length > 0) {
        const mapped = records.map((r) => ({
          id: r.id,
          category: r.category,
          action: r.action,
          subject: r.subject,
          details: r.details,
          profileId: r.profileId ?? null,
          status: r.status,
          createdAt: r.createdAt,
        }));
        // Merge without duplicating
        const existingIds = new Set(inMemoryLogs.map((l) => l.id));
        const newItems = mapped.filter((m) => !existingIds.has(m.id));
        inMemoryLogs = [...inMemoryLogs, ...newItems]
          .sort((a, b) => b.createdAt - a.createdAt)
          .slice(0, MAX_IN_MEMORY_LOGS);
        notifySubscribers();
      }
    } catch {
      // Ignored
    }
  },
};
