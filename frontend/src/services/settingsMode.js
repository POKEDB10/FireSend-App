import { useSyncExternalStore } from 'react';

export const SETTINGS_MODE_STORAGE_KEY = 'firesend.settings.mode.v1';
const CHANGED = 'firesend:settings-mode';

/** 'simple' (the default) or 'advanced'. */
export function readSettingsMode() {
  try {
    return window.localStorage.getItem(SETTINGS_MODE_STORAGE_KEY) || 'simple';
  } catch {
    return 'simple';
  }
}

export function writeSettingsMode(mode) {
  try {
    window.localStorage.setItem(SETTINGS_MODE_STORAGE_KEY, mode);
  } catch {
    // Storage can be unavailable; the page that asked still switches.
  }
  window.dispatchEvent(new Event(CHANGED));
}

function subscribe(onChange) {
  window.addEventListener(CHANGED, onChange);
  return () => window.removeEventListener(CHANGED, onChange);
}

export function useSettingsMode() {
  return useSyncExternalStore(subscribe, readSettingsMode, () => 'simple');
}
