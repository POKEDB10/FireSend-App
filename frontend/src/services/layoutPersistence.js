import { DEFAULT_LAYOUT } from '../stores/layoutStore.jsx';

/**
 * Layout field keys stored in desktop settings.
 */
const LAYOUT_KEYS = [
  'sidebarWidth',
  'workbenchSplitRatio',
  'utilityDrawerWidth',
  'utilityDrawerCollapsed',
  'bottomDockHeight',
  'localTreeRatio',
  'remoteTreeRatio',
  'localTreeCollapsed',
  'remoteTreeCollapsed',
];

function clamp(value, min, max) {
  return Math.max(min, Math.min(max, value));
}

function normalizeRatio(value, fallback) {
  const parsed = Number(value ?? NaN); // null = never stored; Number(null) is 0
  if (!Number.isFinite(parsed)) return fallback;
  return clamp(parsed, 0.01, 0.99);
}

function normalizeSidebarWidth(value, fallback) {
  const parsed = Number(value);
  if (!Number.isFinite(parsed)) return fallback;
  if (parsed <= 0) return 0;
  return clamp(parsed, 180, 1200);
}

function normalizeDockHeight(value, fallback) {
  const parsed = Number(value);
  if (!Number.isFinite(parsed)) return fallback;
  // Never restore a zero/hidden dock — user can collapse it after launch
  if (parsed <= 0) return fallback;
  return clamp(parsed, 120, 2000);
}

/**
 * Sanitize raw settings into a valid layout object.
 * Applies loose bounds; the full constraint validation happens via validateLayout.
 *
 * @param {object} settings
 * @returns {typeof DEFAULT_LAYOUT}
 */
export function sanitizeLayout(settings = {}) {
  // Sidebar is always forced open on app launch — the user needs it to connect.
  // "collapsed" is a runtime-only UI state; we never restore a zero-width sidebar.
  const rawSidebarWidth = normalizeSidebarWidth(settings.sidebarWidth, DEFAULT_LAYOUT.sidebarWidth);
  return {
    sidebarWidth: rawSidebarWidth <= 0 ? DEFAULT_LAYOUT.sidebarWidth : rawSidebarWidth,
    workbenchSplitRatio: normalizeRatio(settings.workbenchSplitRatio, DEFAULT_LAYOUT.workbenchSplitRatio),
    utilityDrawerWidth: clamp(Number(settings.utilityDrawerWidth ?? DEFAULT_LAYOUT.utilityDrawerWidth), 280, 700),
    utilityDrawerCollapsed: settings.utilityDrawerCollapsed !== undefined ? !!settings.utilityDrawerCollapsed : DEFAULT_LAYOUT.utilityDrawerCollapsed,
    bottomDockHeight: normalizeDockHeight(settings.bottomDockHeight, DEFAULT_LAYOUT.bottomDockHeight),
    localTreeRatio: normalizeRatio(settings.localTreeRatio, DEFAULT_LAYOUT.localTreeRatio),
    remoteTreeRatio: normalizeRatio(settings.remoteTreeRatio, DEFAULT_LAYOUT.remoteTreeRatio),
    localTreeCollapsed: !!settings.localTreeCollapsed,
    remoteTreeCollapsed: !!settings.remoteTreeCollapsed,
  };
}

/**
 * Load layout from desktop settings and return a sanitized layout object.
 *
 * @param {ReturnType<import('../client/desktopClient.js').createDesktopClient>} client
 * @returns {Promise<typeof DEFAULT_LAYOUT>}
 */
export async function loadLayout(client) {
  try {
    const settings = await client.settings.get();
    return sanitizeLayout(settings);
  } catch {
    return { ...DEFAULT_LAYOUT };
  }
}

/**
 * Persist a partial layout update to desktop settings.
 * Only writes layout-relevant fields.
 *
 * @param {ReturnType<import('../client/desktopClient.js').createDesktopClient>} client
 * @param {Partial<typeof DEFAULT_LAYOUT>} partialLayout
 */
export async function persistLayout(client, partialLayout) {
  const toSave = {};
  for (const key of LAYOUT_KEYS) {
    if (Object.prototype.hasOwnProperty.call(partialLayout, key)) {
      toSave[key] = partialLayout[key];
    }
  }
  if (Object.keys(toSave).length === 0) return;
  try {
    await client.settings.set(toSave);
  } catch (error) {
    console.warn('Failed to persist layout:', error);
  }
}
