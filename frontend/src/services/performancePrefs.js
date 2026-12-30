const PREFS_STORAGE_KEY = 'firesend.performance.prefs.v1';
const QUICK_CONNECT_DRAFT_KEY = 'firesend.quick-connect.draft.v1';
const PREFS_EVENT = 'firesend:performance-prefs-changed';

const DEFAULT_PREFS = {
  lowResourceMode: false,
  forceReducedMotion: false,
  systemStatsDefault: false,
};

function safeParse(raw) {
  try {
    return JSON.parse(raw || '{}');
  } catch {
    return {};
  }
}

function coerceBoolean(value, fallback) {
  if (typeof value === 'boolean') return value;
  return fallback;
}

export function readPerformancePrefs() {
  if (typeof window === 'undefined') return { ...DEFAULT_PREFS };
  const parsed = safeParse(window.localStorage.getItem(PREFS_STORAGE_KEY));
  return {
    lowResourceMode: coerceBoolean(parsed.lowResourceMode, DEFAULT_PREFS.lowResourceMode),
    forceReducedMotion: coerceBoolean(parsed.forceReducedMotion, DEFAULT_PREFS.forceReducedMotion),
    systemStatsDefault: coerceBoolean(parsed.systemStatsDefault, DEFAULT_PREFS.systemStatsDefault),
  };
}

export function applyPerformancePrefs(prefs = readPerformancePrefs()) {
  if (typeof document === 'undefined') return;
  const root = document.documentElement;
  root.dataset.performanceMode = prefs.lowResourceMode ? 'low' : 'balanced';
  if (prefs.forceReducedMotion) root.dataset.forceReducedMotion = '1';
  else delete root.dataset.forceReducedMotion;
}

let syncClient = null;

export function registerPerformanceSyncClient(client) {
  syncClient = client;
}

export function hydratePerformancePrefs(settings = {}) {
  if (typeof window === 'undefined') return;
  try {
    const patch = {};
    if (settings.lowResourceMode !== undefined) patch.lowResourceMode = !!settings.lowResourceMode;
    if (settings.forceReducedMotion !== undefined) patch.forceReducedMotion = !!settings.forceReducedMotion;
    if (settings.systemStatsEnabled !== undefined) patch.systemStatsDefault = !!settings.systemStatsEnabled;

    if (settings.performancePrefsJson) {
      const parsed = typeof settings.performancePrefsJson === 'string'
        ? JSON.parse(settings.performancePrefsJson)
        : settings.performancePrefsJson;
      if (parsed && typeof parsed === 'object') {
        Object.assign(patch, parsed);
      }
    }

    if (Object.keys(patch).length > 0) {
      const current = readPerformancePrefs();
      const next = { ...current, ...patch };
      window.localStorage.setItem(PREFS_STORAGE_KEY, JSON.stringify(next));
      applyPerformancePrefs(next);
      window.dispatchEvent(new CustomEvent(PREFS_EVENT, { detail: next }));
    }
  } catch (err) {
    console.warn('Failed to hydrate performance prefs:', err);
  }
}

export function writePerformancePrefs(patch = {}) {
  if (typeof window === 'undefined') return { ...DEFAULT_PREFS, ...patch };
  const next = {
    ...readPerformancePrefs(),
    ...patch,
  };
  window.localStorage.setItem(PREFS_STORAGE_KEY, JSON.stringify(next));
  applyPerformancePrefs(next);
  window.dispatchEvent(new CustomEvent(PREFS_EVENT, { detail: next }));

  if (syncClient?.settings?.set) {
    syncClient.settings.set({
      lowResourceMode: next.lowResourceMode,
      forceReducedMotion: next.forceReducedMotion,
      systemStatsEnabled: next.systemStatsDefault,
      performancePrefsJson: JSON.stringify(next),
    }).catch(() => {});
  }

  return next;
}

export function clearQuickConnectDraft() {
  if (typeof window === 'undefined') return;
  window.localStorage.removeItem(QUICK_CONNECT_DRAFT_KEY);
}

export function listenPerformancePrefs(callback) {
  if (typeof window === 'undefined') return () => {};
  const handler = (event) => {
    callback(event?.detail || readPerformancePrefs());
  };
  window.addEventListener(PREFS_EVENT, handler);
  return () => window.removeEventListener(PREFS_EVENT, handler);
}

