/**
 * FireSend Production Desktop Theme Engine & Design Token System
 *
 * Provides:
 * - 12 built-in themes (led by FireSend Dark and FireSend Light)
 * - Complete semantic token schema (--fs-* CSS variables)
 * - Standard vs Compact desktop density system
 * - WCAG 2.1 relative luminance contrast calculator
 * - Custom theme schema, import/export, and SQLite + localStorage persistence
 */

import { desktopClient } from '../client/desktopClient.js';

export const THEME_STORAGE_KEY = 'firesend.theme.active.v2';
export const DENSITY_STORAGE_KEY = 'firesend.density.v2';
export const CUSTOM_THEMES_STORAGE_KEY = 'firesend.themes.custom.v2';
export const SYSTEM_THEME_ID = 'system';
const SYSTEM_COLOR_QUERY = '(prefers-color-scheme: light)';

export function systemThemeLabel() {
  // shortcut: user-agent check, swap for the OS plugin if one is added.
  return typeof navigator !== 'undefined' && navigator.userAgent.includes('Windows')
    ? 'Match Windows'
    : 'Match system';
}

export function systemPrefersLight() {
  return typeof window !== 'undefined' && window.matchMedia?.(SYSTEM_COLOR_QUERY).matches === true;
}

export function watchSystemTheme(onChange) {
  const query = typeof window !== 'undefined' ? window.matchMedia?.(SYSTEM_COLOR_QUERY) : null;
  if (!query) return () => {};
  if (query.addEventListener) {
    query.addEventListener('change', onChange);
    return () => query.removeEventListener('change', onChange);
  }
  query.addListener(onChange);
  return () => query.removeListener(onChange);
}

export const DENSITIES = {
  standard: {
    id: 'standard',
    label: 'Standard (28px)',
    rowHeight: '28px',
    controlHeight: '30px',
    headerHeight: '36px',
    cardPad: '12px 14px',
  },
  compact: {
    id: 'compact',
    label: 'Compact (24px)',
    rowHeight: '24px',
    controlHeight: '26px',
    headerHeight: '32px',
    cardPad: '8px 10px',
  },
};

export const BUILTIN_THEMES = [
  {
    id: 'default-dark',
    name: 'FireSend Dark',
    mode: 'dark',
    bg: '#1a1a1a',
    surface1: '#242424',
    surface2: '#2d2d2d',
    surface3: '#353535',
    border: '#595959',
    text: '#f1f1f1',
    textSecondary: '#d1d1d1',
    textMuted: '#b0b0b0',
    accent: '#fe640b',
    accentSecondary: '#38bdf8',
    success: '#4fd787',
    warning: '#f2c15e',
    danger: '#f68989',
    isBuiltin: true,
  },
  {
    id: 'default-light',
    name: 'FireSend Light',
    mode: 'light',
    bg: '#f4f4f3',
    surface1: '#ffffff',
    surface2: '#eeeeec',
    surface3: '#e5e5e2',
    border: '#c4c4c4',
    text: '#1c1c1c',
    textSecondary: '#454545',
    textMuted: '#5c5c5c',
    accent: '#a83602',
    accentSecondary: '#0a609c',
    success: '#0f6b34',
    warning: '#874a04',
    danger: '#b51d1d',
    isBuiltin: true,
  },
  {
    id: 'tokyo-night',
    name: 'Tokyo Night',
    mode: 'dark',
    bg: '#1a1b26',
    surface1: '#16161e',
    surface2: '#24283b',
    surface3: '#292e42',
    border: '#424556',
    text: '#c0caf5',
    textSecondary: '#a9b1d6',
    textMuted: '#8f95b1',
    accent: '#7aa2f7',
    accentSecondary: '#bb9af7',
    success: '#9ece6a',
    warning: '#e0af68',
    danger: '#f77990',
    isBuiltin: true,
  },
  {
    id: 'tokyo-night-storm',
    name: 'Tokyo Night Storm',
    mode: 'dark',
    bg: '#24283b',
    surface1: '#1f2335',
    surface2: '#292e42',
    surface3: '#343b58',
    border: '#494e67',
    text: '#c0caf5',
    textSecondary: '#a9b1d6',
    textMuted: '#a0a5bd',
    accent: '#7dcfff',
    accentSecondary: '#bb9af7',
    success: '#73daca',
    warning: '#e0af68',
    danger: '#f8889d',
    isBuiltin: true,
  },
  {
    id: 'hatsune-miku-dark',
    name: 'Hatsune Miku',
    mode: 'dark',
    bg: '#0e1618',
    surface1: '#142023',
    surface2: '#1a292d',
    surface3: '#213439',
    border: '#4b585a',
    text: '#e8f7f6',
    textSecondary: '#a9cdca',
    textMuted: '#8fb0ae',
    accent: '#39c5bb',
    accentSecondary: '#ff66a8',
    success: '#5fe0a0',
    warning: '#ffd166',
    danger: '#ff7d9c',
    isBuiltin: true,
  },
  {
    id: 'hatsune-miku-light',
    name: 'Hatsune Miku (light)',
    mode: 'light',
    bg: '#eef9f8',
    surface1: '#ffffff',
    surface2: '#e1f3f1',
    surface3: '#d3ebe9',
    border: '#c1c7c8',
    text: '#10262a',
    textSecondary: '#36565a',
    textMuted: '#486468',
    accent: '#00665f',
    accentSecondary: '#b2175a',
    success: '#0b6847',
    warning: '#7f4b00',
    danger: '#b0173a',
    isBuiltin: true,
  },
  {
    id: 'catppuccin-mocha',
    name: 'Catppuccin Mocha',
    mode: 'dark',
    bg: '#1e1e2e',
    surface1: '#181825',
    surface2: '#313244',
    surface3: '#45475a',
    border: '#47495b',
    text: '#cdd6f4',
    textSecondary: '#bac2de',
    textMuted: '#b4b6c1',
    accent: '#cba6f7',
    accentSecondary: '#89b4fa',
    success: '#a6e3a1',
    warning: '#f9e2af',
    danger: '#f495b0',
    isBuiltin: true,
  },
  {
    id: 'dracula-pro',
    name: 'Dracula',
    mode: 'dark',
    bg: '#282a36',
    surface1: '#21222c',
    surface2: '#343746',
    surface3: '#44475a',
    border: '#595a5f',
    text: '#f8f8f2',
    textSecondary: '#c0c5ce',
    textMuted: '#adb6d0',
    accent: '#cbaafa',
    accentSecondary: '#ff94d1',
    success: '#50fa7b',
    warning: '#f1fa8c',
    danger: '#ff9b9b',
    isBuiltin: true,
  },
  {
    id: 'gruvbox-dark',
    name: 'Gruvbox Material',
    mode: 'dark',
    bg: '#1d2021',
    surface1: '#282828',
    surface2: '#32302f',
    surface3: '#3c3836',
    border: '#5b574c',
    text: '#ebdbb2',
    textSecondary: '#d5c4a1',
    textMuted: '#aba094',
    accent: '#fe8f35',
    accentSecondary: '#97b3a8',
    success: '#b8bb26',
    warning: '#fabd2f',
    danger: '#fd8e81',
    isBuiltin: true,
  },
  {
    id: 'rose-pine',
    name: 'Rosé Pine',
    mode: 'dark',
    bg: '#191724',
    surface1: '#1f1d2e',
    surface2: '#26233a',
    surface3: '#312f44',
    border: '#514f61',
    text: '#e0def4',
    textSecondary: '#9a96b2',
    textMuted: '#9a97aa',
    accent: '#ebbcba',
    accentSecondary: '#c4a7e7',
    success: '#79a5b6',
    warning: '#f6c177',
    danger: '#ed7b9b',
    isBuiltin: true,
  },
  {
    id: 'oled-pitch-black',
    name: 'OLED Pitch Black',
    mode: 'dark',
    bg: '#000000',
    surface1: '#08080a',
    surface2: '#101014',
    surface3: '#18181f',
    border: '#48484a',
    text: '#ffffff',
    textSecondary: '#c0c0c8',
    textMuted: '#80808c',
    accent: '#0ea5e9',
    accentSecondary: '#38bdf8',
    success: '#10b981',
    warning: '#f59e0b',
    danger: '#f43f5e',
    isBuiltin: true,
  },
  {
    id: 'warm-paper',
    name: 'Warm Paper (Light)',
    mode: 'light',
    bg: '#f4f1ea',
    surface1: '#faf8f5',
    surface2: '#ebe6dc',
    surface3: '#e0d9cc',
    border: '#c0bebb',
    text: '#1c1917',
    textSecondary: '#57534e',
    textMuted: '#645e5a',
    accent: '#015f8f',
    accentSecondary: '#09655c',
    success: '#116831',
    warning: '#924307',
    danger: '#ae1a1a',
    isBuiltin: true,
  },
];

// Color Math & WCAG Contrast Utilities

export function clampByte(val) {
  return Math.max(0, Math.min(255, Math.round(val)));
}

export function normalizeHex(hex, fallback = '#000000') {
  if (!hex || typeof hex !== 'string') return fallback.toLowerCase();
  const raw = hex.trim();
  if (/^#[0-9a-f]{6}$/i.test(raw)) return raw.toLowerCase();
  if (/^#[0-9a-f]{3}$/i.test(raw)) {
    const [, r, g, b] = raw;
    return `#${r}${r}${g}${g}${b}${b}`.toLowerCase();
  }
  return fallback.toLowerCase();
}

export function hexToRgb(hex) {
  const norm = normalizeHex(hex);
  return {
    r: Number.parseInt(norm.slice(1, 3), 16),
    g: Number.parseInt(norm.slice(3, 5), 16),
    b: Number.parseInt(norm.slice(5, 7), 16),
  };
}

export function rgbToHex({ r, g, b }) {
  return `#${clampByte(r).toString(16).padStart(2, '0')}${clampByte(g).toString(16).padStart(2, '0')}${clampByte(b).toString(16).padStart(2, '0')}`;
}

export function hexToRgba(hex, alpha = 1) {
  const { r, g, b } = hexToRgb(hex);
  const a = Math.max(0, Math.min(1, Number(alpha) || 0));
  return `rgba(${r}, ${g}, ${b}, ${a})`;
}

export function mixColors(colorA, colorB, weight = 0.5) {
  const a = hexToRgb(colorA);
  const b = hexToRgb(colorB);
  const w = Math.max(0, Math.min(1, Number(weight) || 0));
  return rgbToHex({
    r: a.r * (1 - w) + b.r * w,
    g: a.g * (1 - w) + b.g * w,
    b: a.b * (1 - w) + b.b * w,
  });
}

export function deriveTheme({ bg, accent, base }) {
  const mode = getRelativeLuminance(bg) < 0.18 ? 'dark' : 'light';
  const opposite = mode === 'dark' ? '#ffffff' : '#000000';
  return {
    ...base,
    mode,
    bg,
    surface1: mixColors(bg, opposite, 0.035),
    surface2: mixColors(bg, opposite, 0.07),
    surface3: mixColors(bg, opposite, 0.12),
    border: mixColors(bg, opposite, 0.27),
    text: mixColors(bg, opposite, 0.9),
    textSecondary: mixColors(bg, opposite, 0.62),
    textMuted: mixColors(bg, opposite, 0.46),
    accent,
  };
}

/**
 * Calculates WCAG 2.1 relative luminance
 * Formula: 0.2126 * R + 0.7152 * G + 0.0722 * B
 */
export function getRelativeLuminance(hex) {
  const { r, g, b } = hexToRgb(hex);
  const toLinear = (c) => {
    const v = c / 255;
    return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

/**
 * Calculates WCAG 2.1 contrast ratio between two hex colors
 * Returns a float (e.g. 13.4)
 */
export function getContrastRatio(hex1, hex2) {
  const l1 = getRelativeLuminance(hex1);
  const l2 = getRelativeLuminance(hex2);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  const ratio = (lighter + 0.05) / (darker + 0.05);
  return Math.round(ratio * 10) / 10;
}

/** The same colour, made lighter or darker only as far as `needed` contrast on `background` asks for. */
export function readableOn(color, background, needed = 4.5) {
  const towards = getRelativeLuminance(background) < 0.18 ? '#ffffff' : '#000000';
  for (let weight = 0; weight < 1; weight += 0.02) {
    const mixed = mixColors(color, towards, weight);
    if (getContrastRatio(mixed, background) >= needed) return mixed;
  }
  return towards;
}

/**
 * Returns WCAG compliance badge text for normal text
 */
export function getContrastBadge(ratio) {
  if (ratio >= 7.0) return 'AAA';
  if (ratio >= 4.5) return 'AA';
  if (ratio >= 3.0) return 'AA Large';
  return 'LOW';
}

/**
 * Resolves theme ID with backward compatibility for 'dark', 'light', null, undefined
 */
export function resolveThemeId(rawId) {
  if (!rawId || rawId === 'dark') return 'default-dark';
  if (rawId === 'light') return 'default-light';
  return rawId;
}

/**
 * Retrieves custom themes from localStorage
 */
export function getCustomThemes() {
  if (typeof window === 'undefined') return [];
  try {
    const raw = window.localStorage.getItem(CUSTOM_THEMES_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

/**
 * Saves custom themes to localStorage; false when there is no room for them
 */
export function saveCustomThemesToStorage(themes) {
  if (typeof window === 'undefined') return false;
  try {
    window.localStorage.setItem(CUSTOM_THEMES_STORAGE_KEY, JSON.stringify(themes));
    return true;
  } catch (err) {
    console.warn('Failed to save custom themes to localStorage:', err);
    return false;
  }
}

/**
 * Resolves a full theme object given an ID or mode
 */
export function resolveTheme(idOrMode, customThemes = null) {
  const id = idOrMode === SYSTEM_THEME_ID
    ? resolveThemeId(systemPrefersLight() ? 'light' : 'dark')
    : resolveThemeId(idOrMode);
  const builtin = BUILTIN_THEMES.find((t) => t.id === id);
  if (builtin) return builtin;

  const customs = customThemes || getCustomThemes();
  const custom = customs.find((t) => t.id === id);
  if (custom) return custom;

  // Fallback to default-dark
  return BUILTIN_THEMES[0];
}

/**
 * Reads the active theme ID from localStorage (default: 'default-dark')
 */
export function getStoredActiveThemeId() {
  if (typeof window === 'undefined') return 'default-dark';
  try {
    const stored = window.localStorage.getItem(THEME_STORAGE_KEY);
    return resolveThemeId(stored);
  } catch {
    return 'default-dark';
  }
}

/**
 * Reads the active UI density from localStorage (default: 'standard')
 */
export const APPEARANCE_STORAGE_KEY = 'firesend.appearance.v1';
// px sizes of the font-size and radius tokens in styles/tokens.css (and the sm/md/lg radii this engine sets).
const FONT_TOKENS = { 9: 9, 10: 10, 11: 11, '11-5': 11.5, 12: 12, 13: 13, 14: 14, 16: 16 };
const RADIUS_TOKENS = { sm: 4, md: 6, lg: 8, 4: 4, 6: 6, 7: 7, 8: 8, 10: 10, 12: 12 };
const TEXT_SCALES = { small: 0.9, standard: 1, large: 1.15 };
/** Size of everything in percent; 0 follows the size of the window (desktop_shell.rs `zoom_for`). */
export const ZOOM_STEPS = [0, 80, 90, 100, 110, 125, 150, 175, 200];
const CORNER_SCALES = { sharp: 0.5, standard: 1, round: 1.5 };

function normalizeAppearance(raw) {
  return {
    textSize: ['small', 'standard', 'large'].includes(raw?.textSize) ? raw.textSize : 'standard',
    corners: ['sharp', 'standard', 'round'].includes(raw?.corners) ? raw.corners : 'standard',
    zoom: ZOOM_STEPS.includes(raw?.zoom) ? raw.zoom : 0,
  };
}

export function getStoredAppearance() {
  if (typeof window === 'undefined') return normalizeAppearance({});
  try {
    return normalizeAppearance(JSON.parse(window.localStorage.getItem(APPEARANCE_STORAGE_KEY) || '{}'));
  } catch {
    return normalizeAppearance({});
  }
}

function applyAppearance(style, { textSize, corners, zoom }) {
  document.documentElement.toggleAttribute('data-size-auto', !zoom);
  desktopClient.system.zoom(zoom).catch(() => {}); // in a plain browser there is no window to ask
  // shortcut: only token-based sizes scale; the few hard-coded px sizes stay, retire them as they are touched.
  for (const [name, px] of Object.entries(FONT_TOKENS)) {
    style.setProperty(`--fs-font-size-${name}`, `${Math.round(px * TEXT_SCALES[textSize] * 2) / 2}px`);
  }
  for (const [name, px] of Object.entries(RADIUS_TOKENS)) {
    style.setProperty(`--fs-radius-${name}`, `${Math.round(px * CORNER_SCALES[corners])}px`);
  }
}

/** Text size and corners: app-wide, stored on this computer only (like the settings mode), applied at once. */
export function setAppearance(patch) {
  const next = normalizeAppearance({ ...getStoredAppearance(), ...patch });
  try {
    window.localStorage.setItem(APPEARANCE_STORAGE_KEY, JSON.stringify(next));
  } catch (e) {
    console.warn('Failed to store appearance in localStorage:', e);
  }
  if (typeof document !== 'undefined') applyAppearance(document.documentElement.style, next);
  return next;
}

export function getStoredDensity() {
  if (typeof window === 'undefined') return 'standard';
  try {
    const stored = window.localStorage.getItem(DENSITY_STORAGE_KEY);
    return stored === 'compact' ? 'compact' : 'standard';
  } catch {
    return 'standard';
  }
}

/**
 * Calculates accent hover state depending on light/dark mode
 */
function getAccentHover(accent, mode) {
  return mode === 'light'
    ? mixColors(accent, '#000000', 0.14)
    : mixColors(accent, '#ffffff', 0.16);
}

/** Text on a filled accent button: white where it can be read, else near-black. */
export function onAccentColor(accent, highContrast = false) {
  return getContrastRatio('#ffffff', accent) >= (highContrast ? 4.5 : 3) ? '#ffffff' : '#141414';
}

/** Outline of fields and buttons, and the softer line between areas. Windows "more contrast" gets 3:1 for both. */
export function lineColors(theme, highContrast = false) {
  if (!highContrast) return { border: theme.border, line: mixColors(theme.surface1, theme.text, 0.15) };
  let weight = 0.2;
  let strong = theme.border;
  while (getContrastRatio(strong, theme.surface3) < 3 && weight < 1) {
    weight += 0.05;
    strong = mixColors(theme.surface1, theme.text, weight);
  }
  return { border: strong, line: strong };
}

/**
 * Applies all semantic `--fs-*` CSS variables to document.documentElement
 */
export function applyThemeTokens(themeInput, densityInput = 'standard') {
  if (typeof document === 'undefined') return;

  const theme = typeof themeInput === 'string' ? resolveTheme(themeInput) : (themeInput || BUILTIN_THEMES[0]);
  const densityKey = densityInput === 'compact' ? 'compact' : 'standard';
  const density = DENSITIES[densityKey];

  const root = document.documentElement;
  const style = root.style;

  // Set dataset attributes
  root.dataset.theme = theme.mode || 'dark';
  root.dataset.themeId = theme.id;
  root.dataset.density = densityKey;

  // Surfaces
  style.setProperty('--fs-bg', theme.bg);
  style.setProperty('--fs-surface-1', theme.surface1);
  style.setProperty('--fs-surface-2', theme.surface2);
  style.setProperty('--fs-surface-3', theme.surface3);
  style.setProperty('--fs-modal-bg', theme.surface1);
  style.setProperty(
    '--fs-overlay-bg',
    theme.mode === 'dark' ? 'rgba(0, 0, 0, 0.5)' : 'rgba(0, 0, 0, 0.3)'
  );

  // Borders & Dividers
  const highContrast = window.matchMedia?.('(prefers-contrast: more)').matches === true;
  const { border, line } = lineColors(theme, highContrast);
  applyPicture(root, theme, highContrast);
  style.setProperty('--fs-border', border);
  style.setProperty('--fs-border-subtle', line);
  style.setProperty('--fs-border-focus', theme.accent);

  // Typography
  style.setProperty('--fs-text', theme.text);
  style.setProperty('--fs-text-secondary', theme.textSecondary);
  style.setProperty('--fs-text-muted', theme.textMuted);

  // Accents & Semantic Status
  style.setProperty('--fs-accent', theme.accent);
  style.setProperty('--fs-accent-hover', getAccentHover(theme.accent, theme.mode));
  style.setProperty('--fs-on-accent', onAccentColor(theme.accent, highContrast));
  style.setProperty('--fs-accent-secondary', theme.accentSecondary);
  style.setProperty('--fs-info', theme.accentSecondary);
  style.setProperty('--fs-info-bg', hexToRgba(theme.accentSecondary, 0.14));
  style.setProperty('--fs-accent-muted', hexToRgba(theme.accent, 0.14));

  style.setProperty('--fs-success', theme.success);
  style.setProperty('--fs-success-bg', hexToRgba(theme.success, 0.14));
  style.setProperty('--fs-warning', theme.warning);
  style.setProperty('--fs-warning-bg', hexToRgba(theme.warning, 0.14));
  style.setProperty('--fs-danger', theme.danger);
  style.setProperty('--fs-danger-bg', hexToRgba(theme.danger, 0.14));

  // Density & Geometry Tokens
  style.setProperty('--fs-row-height', density.rowHeight);
  style.setProperty('--fs-control-height', density.controlHeight);
  style.setProperty('--fs-header-height', density.headerHeight);
  style.setProperty('--fs-card-pad', density.cardPad);

  applyAppearance(style, getStoredAppearance());
  style.setProperty('--fs-font-sans', "'Inter', -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif");
  style.setProperty('--fs-font-mono', "'JetBrains Mono', 'Cascadia Code', Consolas, monospace");

  // Backward-compatible CSS alias mappings
  style.setProperty('--fs-surface', theme.bg);
  style.setProperty('--fs-panel', theme.surface1);
  style.setProperty('--fs-topbar', theme.surface1);
  style.setProperty('--fs-panel-bg', theme.surface1);
  style.setProperty('--fs-panel-input', theme.surface3);
  style.setProperty('--fs-border-strong', border);
  style.setProperty('--fs-border-soft', line);
  style.setProperty('--fs-text-dim', theme.textSecondary);
  style.setProperty('--fs-muted', theme.textMuted);
  style.setProperty('--fs-hover', mixColors(theme.surface3, theme.text, theme.mode === 'light' ? 0.06 : 0.08));
  style.setProperty('--fs-row-hover', hexToRgba(theme.text, theme.mode === 'light' ? 0.06 : 0.08));
  style.setProperty('--fs-sep', line);
  style.setProperty('--fs-grid-header', theme.surface2);
  style.setProperty('--fs-modal', theme.surface1);
  style.setProperty('--fs-search-bg', theme.surface3);
  style.setProperty('--fs-card-bg', theme.surface2);
  style.setProperty('--fs-topbar-bg', theme.surface1);
  style.setProperty('--fs-text-primary', theme.text);
  style.setProperty('--fs-accent-soft', hexToRgba(theme.accent, 0.14));
  style.setProperty('--fs-accent-border', hexToRgba(theme.accent, 0.38));
  style.setProperty('--fs-success-soft', hexToRgba(theme.success, 0.14));
  style.setProperty('--fs-danger-soft', hexToRgba(theme.danger, 0.14));
}

// A theme can carry a picture that shows behind the file lists: { src, strength 0-60, place }.
// src is an image the user chose, stored in the theme as a data address. The app ships none.
const PICTURE_PLACES = { left: [0, 100], center: [50, 100], right: [100, 100], fill: [50, 50] };
const PICTURE_DATA = /^data:image\/(png|jpeg|webp);base64,[A-Za-z0-9+/=]+$/;

export function cleanPicture(picture) {
  const src = picture?.src;
  if (typeof src !== 'string' || !PICTURE_DATA.test(src)) return null;
  const clamp = (n, min, max) => Math.min(max, Math.max(min, Math.round(n)));
  const strength = typeof picture.strength === 'string' ? Number(picture.strength) : picture.strength;
  const { place, fit, size, x, y } = picture;
  return {
    src,
    strength: Number.isFinite(strength) ? clamp(strength, 0, 60) : 30,
    place: typeof place === 'string' && Object.hasOwn(PICTURE_PLACES, place) ? place : 'right',
    ...(['cover', 'contain', 'tile', 'size'].includes(fit) && { fit }),
    ...(Number.isFinite(size) && { size: clamp(size, 5, 300) }),
    ...(Number.isFinite(x) && { x: clamp(x, 0, 100) }),
    ...(Number.isFinite(y) && { y: clamp(y, 0, 100) }),
  };
}

export function pictureLayout(picture, preview = false) {
  const [left, top] = PICTURE_PLACES[picture.place];
  const { fit = picture.place === 'fill' ? 'cover' : 'size', x = left, y = top } = picture;
  const tile = fit === 'tile';
  const size = picture.size ?? (tile ? 30 : 60);
  const unit = preview ? 'cq' : 'v';
  const legacy = !picture.fit && picture.place !== 'fill';
  return {
    fit, size, x, y, legacy,
    backgroundPosition: tile ? `${x}${unit}w ${y}${unit}h` : `${x}% ${y}%`,
    backgroundSize: legacy ? `auto min(92${unit}h, 60${unit}w)` : tile || fit === 'size' ? `${size}% auto` : fit,
    backgroundRepeat: tile ? 'repeat' : 'no-repeat',
  };
}

function applyPicture(root, theme, highContrast) {
  const picture = highContrast ? null : cleanPicture(theme.picture);
  if (!picture?.strength) {
    delete root.dataset.picture;
    ['', '-veil', '-place', '-size', '-repeat'].forEach((part) => root.style.removeProperty(`--fs-picture${part}`));
    return;
  }
  root.dataset.picture = picture.place;
  root.style.setProperty('--fs-picture', `url("${picture.src}")`);
  root.style.setProperty('--fs-picture-veil', hexToRgba(theme.bg, 1 - picture.strength / 100));
  const layout = pictureLayout(picture);
  root.style.setProperty('--fs-picture-place', layout.backgroundPosition);
  root.style.setProperty('--fs-picture-size', layout.backgroundSize);
  root.style.setProperty('--fs-picture-repeat', layout.backgroundRepeat);
}

/**
 * Activates a theme, applies tokens to the document, saves to localStorage,
 * and asynchronously syncs to SQLite desktop settings.
 */
export async function setActiveTheme(themeIdOrTheme, client = null, density = null) {
  const theme = typeof themeIdOrTheme === 'string' ? resolveTheme(themeIdOrTheme) : themeIdOrTheme;
  const isSystem = themeIdOrTheme === SYSTEM_THEME_ID;
  const activeThemeId = isSystem ? SYSTEM_THEME_ID : theme.id;
  const currentDensity = density || getStoredDensity();

  if (typeof window !== 'undefined') {
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, activeThemeId);
    } catch (e) {
      console.warn('Failed to store active theme in localStorage:', e);
    }
  }

  applyThemeTokens(theme, currentDensity);

  if (client?.settings?.set) {
    try {
      await client.settings.set({
        themeMode: isSystem ? SYSTEM_THEME_ID : theme.mode,
        activeThemeId,
        accentColor: theme.accent,
      });
    } catch (err) {
      console.warn('Failed to sync theme preference to SQLite:', err);
    }
  }

  return theme;
}

/**
 * Activates UI density ('compact' | 'standard'), saves, and syncs
 */
export async function setDensity(density, client = null) {
  const target = density === 'compact' ? 'compact' : 'standard';
  if (typeof window !== 'undefined') {
    try {
      window.localStorage.setItem(DENSITY_STORAGE_KEY, target);
    } catch (e) {
      console.warn('Failed to store density in localStorage:', e);
    }
  }

  const activeThemeId = getStoredActiveThemeId();
  applyThemeTokens(activeThemeId, target);

  if (client?.settings?.set) {
    try {
      await client.settings.set({ uiDensity: target });
    } catch (err) {
      console.warn('Failed to sync density preference to SQLite:', err);
    }
  }

  return target;
}

/**
 * Saves a custom theme (insert or update), persists to storage and SQLite
 */
export async function saveCustomTheme(customTheme, client = null) {
  const themes = getCustomThemes();
  const id = customTheme.id || `custom-${Date.now()}`;
  const normalized = {
    ...customTheme,
    id,
    isCustom: true,
    isBuiltin: false,
    updatedAt: new Date().toISOString(),
  };

  const existingIndex = themes.findIndex((t) => t.id === id);
  let nextThemes;
  if (existingIndex >= 0) {
    nextThemes = [...themes];
    nextThemes[existingIndex] = normalized;
  } else {
    nextThemes = [...themes, normalized];
  }

  if (!saveCustomThemesToStorage(nextThemes)) {
    throw new Error(cleanPicture(customTheme.picture)?.src.startsWith('data:') ? 'The picture is too large to keep.' : 'There is no room to keep this theme.');
  }

  if (client?.settings?.set) {
    try {
      await client.settings.set({
        customThemesJson: JSON.stringify(nextThemes),
      });
    } catch (err) {
      console.warn('Failed to sync custom themes to SQLite:', err);
    }
  }

  return normalized;
}

/**
 * Deletes a custom theme
 */
export async function deleteCustomTheme(themeId, client = null) {
  const themes = getCustomThemes();
  const nextThemes = themes.filter((t) => t.id !== themeId);
  saveCustomThemesToStorage(nextThemes);

  // If the active theme was deleted, fallback to default-dark
  if (getStoredActiveThemeId() === themeId) {
    await setActiveTheme('default-dark', client);
  }

  if (client?.settings?.set) {
    try {
      await client.settings.set({
        customThemesJson: JSON.stringify(nextThemes),
      });
    } catch (err) {
      console.warn('Failed to sync custom themes deletion to SQLite:', err);
    }
  }

  return nextThemes;
}

/**
 * Validates and imports a JSON string representing a custom theme or array of themes
 */
export function importThemeFromJson(jsonString) {
  const parsed = JSON.parse(jsonString);
  const candidate = Array.isArray(parsed) ? parsed[0] : parsed;

  if (!candidate || typeof candidate !== 'object') {
    throw new Error('Invalid theme format: Expected a JSON object.');
  }

  const requiredTokens = [
    'bg', 'surface1', 'surface2', 'surface3', 'border',
    'text', 'textSecondary', 'textMuted',
    'accent', 'accentSecondary', 'success', 'warning', 'danger'
  ];

  for (const token of requiredTokens) {
    if (!candidate[token] || typeof candidate[token] !== 'string') {
      throw new Error(`Invalid theme format: Missing color token "${token}".`);
    }
  }

  return {
    id: candidate.id && candidate.id.startsWith('custom-') ? candidate.id : `custom-${Date.now()}`,
    name: String(candidate.name || 'Imported theme').trim().slice(0, 40),
    mode: candidate.mode === 'light' ? 'light' : 'dark',
    bg: normalizeHex(candidate.bg),
    surface1: normalizeHex(candidate.surface1),
    surface2: normalizeHex(candidate.surface2),
    surface3: normalizeHex(candidate.surface3),
    border: normalizeHex(candidate.border),
    text: normalizeHex(candidate.text),
    textSecondary: normalizeHex(candidate.textSecondary),
    textMuted: normalizeHex(candidate.textMuted),
    accent: normalizeHex(candidate.accent),
    accentSecondary: normalizeHex(candidate.accentSecondary),
    success: normalizeHex(candidate.success),
    warning: normalizeHex(candidate.warning),
    danger: normalizeHex(candidate.danger),
    ...(cleanPicture(candidate.picture) && { picture: cleanPicture(candidate.picture) }),
    isCustom: true,
    isBuiltin: false,
  };
}

/**
 * Exports a theme as clean formatted JSON
 */
export function exportThemeToJson(theme) {
  const exportPayload = {
    id: theme.id,
    name: theme.name,
    mode: theme.mode,
    bg: theme.bg,
    surface1: theme.surface1,
    surface2: theme.surface2,
    surface3: theme.surface3,
    border: theme.border,
    text: theme.text,
    textSecondary: theme.textSecondary,
    textMuted: theme.textMuted,
    accent: theme.accent,
    accentSecondary: theme.accentSecondary,
    success: theme.success,
    warning: theme.warning,
    danger: theme.danger,
    picture: cleanPicture(theme.picture) ?? undefined,
    schemaVersion: 1,
  };
  return JSON.stringify(exportPayload, null, 2);
}
