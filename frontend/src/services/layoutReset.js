// Reset Layout (startup recovery): forget the view state stored on this computer. Themes, bookmarks and connections stay.
// The active theme, density and pane sizes are read from the app settings first, so they are not reset here.
export const SPEED_POSITION_KEY = 'firesend:hud-position-v1';
export const SPEED_RESET_KEY = 'firesend:speed-reset';

export const LAYOUT_STORAGE_KEYS = [
  'firesend.local.columns.v1',
  'firesend.remote.columns.v1',
  SPEED_POSITION_KEY,
  'firesend_collapsed_folders',
  'firesend.settings.mode.v1',
];

export function clearStoredLayout() {
  try {
    LAYOUT_STORAGE_KEYS.forEach((key) => window.localStorage.removeItem(key));
    // Both recovery buttons reload immediately. Clear the desktop setting on the next mount.
    window.localStorage.setItem(SPEED_RESET_KEY, '1');
  } catch {
    // Storage unavailable: the reload still restarts the app.
  }
}
