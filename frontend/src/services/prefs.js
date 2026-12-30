import { useSyncExternalStore } from 'react';

// Preferences only the page needs (Settings, `store: 'page'`). Kept in this window's storage for the first paint and in
// the desktop settings (`uiPrefsJson`) for backups; only what differs from here is stored.
export const PREF_DEFAULTS = {
  showHidden: false,
  fileIcons: true,
  searchRow: true,
  pinnedRow: true,
  folderSizes: true,
  doubleClick: 'open',
  askBeforeDelete: true,
  notifications: true, // also read by transfer_observer.rs
  soundWhenDone: false,
  tabActivity: true,
  tabLog: true,
  tabTimeline: true,
  tabSync: true,
  tabTerminal: true,
  autoReconnect: true,
  terminalFontSize: 12,
  terminalScrollback: 5000,
  terminalCursorBlink: true,
  terminalCopyOnSelect: false,
  terminalRightClickPaste: true,
  terminalInputLine: true,
  terminalWordWrap: true,
  editorFontSize: 13,
  editorTabSize: 2,
  editorWordWrap: true,
  editorLineNumbers: true,
  editorActiveLine: true,
};

/** Smallest and largest value; Settings offers the same. */
export const PREF_LIMITS = { terminalFontSize: [8, 28], terminalScrollback: [500, 50000], editorFontSize: [8, 32], editorTabSize: [1, 8] };

// A backup is a file anyone can edit: a value the page could not work with becomes one it can.
function valid(key, value) {
  if (typeof value !== typeof PREF_DEFAULTS[key]) return PREF_DEFAULTS[key];
  if (key === 'doubleClick' && !['open', 'transfer'].includes(value)) return PREF_DEFAULTS[key];
  const [min, max] = PREF_LIMITS[key] ?? [];
  return min === undefined ? value : Math.min(max, Math.max(min, Math.round(value)));
}

const STORAGE_KEY = 'firesend.prefs.v1';
const listeners = new Set();
let client = null;
let writing = Promise.resolve();
let prefs = read(globalThis.localStorage?.getItem(STORAGE_KEY)) ?? {
  ...PREF_DEFAULTS,
  // Where the choice was kept before.
  showHidden: globalThis.localStorage?.getItem('firesend.showHidden.v1') === '1',
};

function read(text) {
  let stored;
  try {
    stored = JSON.parse(text);
  } catch {
    // Damaged: as if nothing was stored.
  }
  if (!stored) return null;
  return Object.fromEntries(Object.keys(PREF_DEFAULTS).map((key) => [key, valid(key, stored[key])]));
}

function changed(next) {
  prefs = next;
  listeners.forEach((listener) => listener());
}

const stored = () => JSON.stringify(Object.fromEntries(Object.entries(prefs).filter(([key, value]) => value !== PREF_DEFAULTS[key])));

function keep() {
  try {
    window.localStorage.setItem(STORAGE_KEY, stored());
  } catch {
    // Storage unavailable: the desktop settings still hold it.
  }
}

// Another window (files open in windows of their own) changed something.
globalThis.window?.addEventListener('storage', (event) => {
  if (event.key === STORAGE_KEY) changed(read(event.newValue) ?? PREF_DEFAULTS);
});

/** At the start and after loading a backup: what the desktop settings hold wins. */
export function hydratePrefs(settings, nextClient) {
  client = nextClient ?? client;
  const saved = read(settings?.uiPrefsJson);
  if (!saved) return;
  changed(saved);
  keep();
}

export const getPref = (key) => prefs[key];

export function setPrefs(patch) {
  changed({ ...prefs, ...patch });
  keep();
  writing = Promise.resolve(client?.settings.set({ uiPrefsJson: stored() }));
  return writing;
}

/** Ends when the last change is in the desktop settings; rejects when it did not get there. */
export const prefsStored = () => writing;

function subscribe(listener) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function usePrefs() {
  return useSyncExternalStore(subscribe, () => prefs, () => prefs);
}

export const usePref = (key) => useSyncExternalStore(subscribe, () => prefs[key], () => prefs[key]);
