// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { getPref, hydratePrefs, PREF_DEFAULTS, PREF_LIMITS, setPrefs } from '../services/prefs.js';
import { SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';

afterEach(() => { setPrefs(PREF_DEFAULTS); localStorage.clear(); });

it('every preference has a row in the settings, and every row a preference of the same kind', () => {
  const rows = SETTINGS_FIELDS.filter(({ store }) => store === 'page');
  expect(rows.map(({ key }) => key).sort()).toEqual(Object.keys(PREF_DEFAULTS).sort());
  for (const { key, type } of rows) expect(typeof PREF_DEFAULTS[key], key).toBe(type === 'select' ? 'string' : type);
});

it('a change is stored for the next start and in the settings a backup holds, only where it differs', async () => {
  const set = vi.fn(async () => {});
  hydratePrefs({ uiPrefsJson: null }, { settings: { set } });
  await setPrefs({ showHidden: true, fileIcons: true });
  expect(set).toHaveBeenLastCalledWith({ uiPrefsJson: '{"showHidden":true}' });
  expect(localStorage.getItem('firesend.prefs.v1')).toBe('{"showHidden":true}');
});

it('stored settings win at the start, and a value of the wrong kind or a damaged text is left out', () => {
  hydratePrefs({ uiPrefsJson: '{"editorFontSize":20,"tabLog":"no","unknown":1}' });
  expect(getPref('editorFontSize')).toBe(20);
  expect(getPref('tabLog')).toBe(true);
  hydratePrefs({ uiPrefsJson: '{damaged' });
  expect(getPref('editorFontSize')).toBe(20);
});

it('a number outside its range or an unknown choice from a backup is corrected', () => {
  hydratePrefs({ uiPrefsJson: '{"editorFontSize":0,"terminalScrollback":9e9,"editorTabSize":2.4,"doubleClick":"explode"}' });
  expect(['editorFontSize', 'terminalScrollback', 'editorTabSize', 'doubleClick'].map(getPref)).toEqual([8, 50000, 2, 'open']);
  const rows = SETTINGS_FIELDS.filter(({ store, type }) => store === 'page' && type === 'number');
  expect(Object.fromEntries(rows.map(({ key, min, max }) => [key, [min, max]]))).toEqual(PREF_LIMITS);
});

it('a change in another window arrives here', () => {
  window.dispatchEvent(new StorageEvent('storage', { key: 'firesend.prefs.v1', newValue: '{"editorTabSize":8}' }));
  expect(getPref('editorTabSize')).toBe(8);
});
