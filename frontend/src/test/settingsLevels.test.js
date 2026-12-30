// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it } from 'vitest';
import { desktopRows, pageRows, transferRows } from '../pages/settings/registry.ts';
import { PERFORMANCE_PRESETS, SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';
import { applyPerformancePrefs } from '../services/performancePrefs.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const rows = Object.fromEntries([...Object.entries(desktopRows), ...Object.entries(transferRows), ...Object.entries(pageRows)]);
const shown = (key) => ['wired', 'partial'].includes(rows[key]?.status);
// The theme panel handles these keys in both modes.
const THEME_KEYS = ['activeThemeId', 'uiDensity', 'themeMode'];

afterEach(() => {
  delete document.documentElement.dataset.performanceMode;
  delete document.documentElement.dataset.forceReducedMotion;
});

it('every setting a user can see has a level and a proof', () => {
  const visible = [...SETTINGS_FIELDS.map((f) => f.key).filter(shown), ...THEME_KEYS];
  for (const key of visible) {
    expect(rows[key].level, key).toMatch(/^(simple|advanced)$/);
    expect(String(rows[key].proof || '').trim(), key).not.toBe('');
  }
  for (const [key, row] of Object.entries(rows)) if (row.level) expect(shown(key), key).toBe(true);
});

it('Simple shows exactly the rows marked simple', () => {
  const simple = ['SimpleSettings', 'settingsActions'].map((name) => readFileSync(join(SRC, `pages/settings/${name}.jsx`), 'utf8')).join('');
  const asked = new Set([...simple.matchAll(/(?:setting|onUpdateTransferSetting)\('([A-Za-z0-9]+)'/g)].map((m) => m[1]));
  expect(simple).toContain('themeMode || settings?.themeMode');
  const shownInSimple = [...asked].filter(shown).sort();
  const marked = Object.keys(rows).filter((k) => rows[k].level === 'simple' && !THEME_KEYS.includes(k)).sort();
  expect(shownInSimple).toEqual(marked);
});

it('presets write only keys the app reads', () => {
  for (const preset of PERFORMANCE_PRESETS) {
    for (const key of [...Object.keys(preset.transfers || {}), ...Object.keys(preset.desktop || {})]) {
      expect(shown(key), `${preset.id}: ${key}`).toBe(true);
    }
  }
});

it('settings still waiting for an effect test are listed here, so the list can only shrink on purpose', () => {
  const pending = Object.keys(rows).filter((k) => String(rows[k].proof || '').startsWith('pending: ')).sort();
  expect(pending).toEqual(['uploadConflictPolicy']);
});

it('the performance switches set the root attributes the CSS reads', () => {
  applyPerformancePrefs({ lowResourceMode: true, forceReducedMotion: true });
  expect(document.documentElement.dataset.performanceMode).toBe('low');
  expect(document.documentElement.dataset.forceReducedMotion).toBe('1');
  applyPerformancePrefs({ lowResourceMode: false, forceReducedMotion: false });
  expect(document.documentElement.dataset.performanceMode).toBe('balanced');
  expect(document.documentElement.dataset.forceReducedMotion).toBeUndefined();
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).toContain("html[data-performance-mode='low']");
  expect(css).toContain("html[data-force-reduced-motion='1']");
});
