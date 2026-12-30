// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import TopChrome from '../components/shell/TopChrome.jsx';
import { CUSTOM_THEMES_STORAGE_KEY } from '../theme/themeEngine.js';

afterEach(() => { cleanup(); window.localStorage.removeItem(CUSTOM_THEMES_STORAGE_KEY); });

it('the top bar theme select lists a custom theme saved since the last theme change on its next render', () => {
  const view = (remotePath) => <TopChrome creds={null} profiles={[]} themeMode="default-dark" remotePath={remotePath} />;
  const { rerender } = render(view('/'));
  expect(screen.queryByRole('option', { name: 'Mine' })).toBeNull();
  // Theme Studio saves to storage; the theme mode itself need not change (e.g. a theme deleted or imported).
  window.localStorage.setItem(CUSTOM_THEMES_STORAGE_KEY, JSON.stringify([{ id: 'custom-mine', name: 'Mine' }]));
  rerender(view('/srv'));
  expect(screen.getByRole('option', { name: 'Mine' })).toBeTruthy();
});
