// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { settingRow } from '../pages/settings/registry.ts';
import { ADVANCED_CATEGORIES, SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';

afterEach(cleanup);

it('each wired or partially wired setting appears once on its Advanced page', () => {
  const client = { knownHosts: { list: async () => [] } };
  render(<AdvancedSettings client={client} settings={{}} transferSettings={{}} />);
  const nav = within(screen.getByRole('navigation', { name: 'Settings pages' }));
  const panel = screen.getByRole('main');
  const fields = SETTINGS_FIELDS.filter(({ key }) => ['wired', 'partial'].includes(settingRow(key)?.status));
  expect(fields.filter((f) => !ADVANCED_CATEGORIES.some((page) => page.id === f.category))).toEqual([]);
  for (const { id, label } of ADVANCED_CATEGORIES) {
    fireEvent.click(nav.getByRole('button', { name: label }));
    const keys = [...panel.querySelectorAll('input[id^="set-"], select[id^="set-"]')].map((el) => el.id.slice(4));
    for (const group of within(panel).queryAllByRole('radiogroup', { name: 'Theme' })) {
      expect(within(group).getAllByRole('radio').length).toBeGreaterThan(1);
      keys.push('themeMode');
    }
    expect(keys.sort(), label).toEqual(fields.filter((f) => f.category === id).map((f) => f.key).sort());
  }
});

it('search finds a file setting from General and clearing it restores General', () => {
  const page = (query) => <AdvancedSettings settings={{}} transferSettings={{}} searchQuery={query} />;
  const { rerender } = render(page(''));
  const name = 'Ending of unfinished downloads';
  expect(screen.getByRole('button', { name: 'General', current: 'page' })).toBeTruthy();
  expect(screen.queryByLabelText(name)).toBeNull();
  rerender(page('unfinished downloads'));
  expect(screen.getByRole('textbox', { name }).id).toBe('set-tempDownloadFileExtension');
  rerender(page(''));
  expect(screen.queryByLabelText(name)).toBeNull();
  expect(screen.getByRole('checkbox', { name: 'Keep running in the tray when closed' })).toBeTruthy();
});
