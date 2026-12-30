// @vitest-environment jsdom
import { createElement } from 'react';
import { act, cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import TopChrome from '../components/shell/TopChrome.jsx';
import ThemeStudioPanel from '../components/settings/ThemeStudioPanel.jsx';
import {
  applyThemeTokens,
  getStoredActiveThemeId,
  resolveTheme,
  setActiveTheme,
  THEME_STORAGE_KEY,
  watchSystemTheme,
} from '../theme/themeEngine.js';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.removeItem(THEME_STORAGE_KEY);
  const root = document.documentElement;
  root.removeAttribute('style');
  delete root.dataset.theme;
  delete root.dataset.themeId;
  delete root.dataset.density;
});

function stubPreference(matches, legacy = false) {
  const events = new EventTarget();
  const query = { matches };
  if (legacy) {
    query.addListener = (listener) => events.addEventListener('change', listener);
    query.removeListener = (listener) => events.removeEventListener('change', listener);
  } else {
    query.addEventListener = events.addEventListener.bind(events);
    query.removeEventListener = events.removeEventListener.bind(events);
  }
  vi.stubGlobal('matchMedia', vi.fn(() => query));
  return (nextMatches) => {
    query.matches = nextMatches;
    events.dispatchEvent(new Event('change'));
  };
}

it.each([
  [true, 'default-light'],
  [false, 'default-dark'],
  [undefined, 'default-dark'],
])('resolves a system preference of %s to %s', (matches, expected) => {
  if (matches === undefined) vi.stubGlobal('matchMedia', undefined);
  else stubPreference(matches);
  expect(resolveTheme('system').id).toBe(expected);
  if (matches === undefined) expect(() => watchSystemTheme(vi.fn())()).not.toThrow();
  else expect(window.matchMedia).toHaveBeenCalledWith('(prefers-color-scheme: light)');
});

it('stores system in both settings and local storage and applies the resolved tokens', async () => {
  stubPreference(true);
  const client = { settings: { set: vi.fn() } };
  const light = resolveTheme('default-light');

  expect(await setActiveTheme('system', client)).toBe(light);
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('system');
  expect(client.settings.set).toHaveBeenCalledWith({
    themeMode: 'system', activeThemeId: 'system', accentColor: light.accent,
  });
  expect(document.documentElement.style.getPropertyValue('--fs-bg')).toBe(light.bg);
});

it('applies stored system tokens through the startup string path', () => {
  stubPreference(true);
  localStorage.setItem(THEME_STORAGE_KEY, 'system');

  applyThemeTokens(getStoredActiveThemeId(), 'compact');

  expect(getStoredActiveThemeId()).toBe('system');
  expect(document.documentElement.dataset.themeId).toBe('default-light');
  expect(document.documentElement.dataset.density).toBe('compact');
});

it.each([false, true])('watches system changes until unsubscribe (legacy API: %s)', (legacy) => {
  const changePreference = stubPreference(false, legacy);
  const onChange = vi.fn();
  const unsubscribe = watchSystemTheme(onChange);

  changePreference(true);
  expect(onChange).toHaveBeenCalledTimes(1);
  unsubscribe();
  changePreference(false);
  expect(onChange).toHaveBeenCalledTimes(1);
});

it.each([
  ['Windows NT', 'Match Windows'],
  ['Linux', 'Match system'],
])('lists %s system matching first in the toolbar theme picker', (userAgent, label) => {
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(userAgent);
  render(createElement(TopChrome, { creds: null, profiles: [], themeMode: 'system', remotePath: '/' }));

  const select = screen.getByRole('combobox', { name: 'Theme Selection' });
  expect(select.options[0].value).toBe('system');
  expect(select.options[0].text).toBe(label);
  expect(select.value).toBe('system');
});

it('keeps the system choice selected and updates its preview when the system changes', () => {
  const changePreference = stubPreference(true);
  localStorage.setItem(THEME_STORAGE_KEY, 'system');
  render(createElement(ThemeStudioPanel));
  const system = screen.getByRole('radio', { name: /^Match /, checked: true });
  const preview = (radio) => radio.closest('label').querySelector('.fs-theme-preview').style.background;
  const light = screen.getByRole('radio', { name: 'FireSend Light' });
  const dark = screen.getByRole('radio', { name: 'FireSend Dark' });
  expect(preview(system)).toBe(preview(light));
  act(() => changePreference(false));
  expect(system.checked).toBe(true);
  expect(preview(system)).toBe(preview(dark));
  expect(preview(system)).not.toBe(preview(light));
});
