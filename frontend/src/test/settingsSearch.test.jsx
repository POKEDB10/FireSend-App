// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

afterEach(cleanup);
const simple = (searchQuery) => render(
  <SimpleSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} searchQuery={searchQuery} />,
);
const advanced = (searchQuery) => render(
  <AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} searchQuery={searchQuery} />,
);

it('Simple search matches setting labels, and says so when nothing matches', () => {
  simple('tray');
  expect(screen.getByText('Keep running in the tray when closed')).toBeTruthy();
  expect(screen.queryByText('Upload limit')).toBeNull();
  cleanup();
  simple('zzz');
  expect(screen.getByText('No setting matches “zzz” here.')).toBeTruthy();
  expect(document.querySelector('.fs-settings-group')).toBeNull();
});

it('Advanced search shows only matching settings, and the empty state when none match', () => {
  // Host Key Checking Policy (upcoming) is hidden now, so search a live setting.
  advanced('connection timeout');
  expect(screen.getByText('Give up connecting after')).toBeTruthy();
  expect(screen.queryByText('Restart a silent transfer after')).toBeNull();
  cleanup();
  advanced('host key checking');
  expect(screen.getByText('No setting matches “host key checking”.')).toBeTruthy();
  cleanup();
  advanced('zzz');
  expect(screen.getByText('No setting matches “zzz”.')).toBeTruthy();
});

it('Advanced search says where a page is when only its name matches, and every setting has its label', () => {
  const page = advanced('mcp');
  expect(screen.getByText('“mcp” is a page: open it in the list on the left.')).toBeTruthy();
  expect(screen.queryByText(/No setting matches/)).toBeNull();
  page.unmount();
  advanced('t');
  const unnamed = [...document.querySelectorAll('.fs-settings-panel select, .fs-settings-panel input')].filter((field) => !field.labels?.length && !field.getAttribute('aria-label'));
  expect(unnamed).toEqual([]);
  expect(document.querySelectorAll('.fs-settings-panel select').length).toBeGreaterThan(0);
});

it.each(['size of everything', 'zoom'])('Advanced search finds the theme panel by "%s"', (words) => {
  advanced(words);
  expect(screen.getByRole('combobox', { name: 'Size of everything' })).toBeTruthy();
  expect(screen.queryByText(/No setting matches|is a page/)).toBeNull();
});
