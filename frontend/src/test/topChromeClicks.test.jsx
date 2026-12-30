// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import TopChrome from '../components/shell/TopChrome.jsx';
import { desktopClient } from '../client/desktopClient.js';

const prod = { id: 'p1', name: 'Prod', host: 'prod.example.test', username: 'deploy', protocol: 'sftp', tags: [] };
beforeEach(() => {
  // No saved tree: the picker builds its list from the profiles it was given.
  vi.spyOn(desktopClient.presets, 'profileTreeGet').mockRejectedValue(new Error('no tree'));
  vi.spyOn(desktopClient.folders, 'list').mockResolvedValue([]);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup(props = {}) {
  const cb = {
    onThemeModeChange: vi.fn(), onRefreshRemote: vi.fn(), onRefreshLocal: vi.fn(),
    onNavigateView: vi.fn(), onDisconnect: vi.fn(), onSelectProfile: vi.fn(), onToggleSidebar: vi.fn(), onOpenCommandPalette: vi.fn(),
  };
  const view = (extra) => <TopChrome creds={null} profiles={[prod]} themeMode="default-dark" sidebarOpen={false} {...cb} {...props} {...extra} />;
  const { rerender } = render(view());
  return { cb, rerender: (extra) => rerender(view(extra)) };
}
const connected = { profileId: 'p1', host: 'prod.example.test', username: 'deploy' };

it('the sidebar button and the saved servers are here only while the panel is closed; without a handler no button', () => {
  const { cb, rerender } = setup();
  fireEvent.click(screen.getByRole('button', { name: 'Show the sidebar' }));
  expect(cb.onToggleSidebar).toHaveBeenCalledTimes(1);
  rerender({ sidebarOpen: true });
  expect(screen.queryByRole('button', { name: /the sidebar/ })).toBeNull();
  expect(screen.queryByTitle('Click to select profile or new connection')).toBeNull();
  rerender({ sidebarOpen: false });
  rerender({ onToggleSidebar: undefined });
  expect(screen.queryByRole('button', { name: /the sidebar/ })).toBeNull();
});

it('offline the profile button says Profiles, has no Disconnect or path, and picks a profile from the list', async () => {
  const { cb } = setup();
  const trigger = screen.getByTitle('Click to select profile or new connection');
  expect(trigger.textContent).toBe('Profiles');
  expect(screen.queryByRole('button', { name: 'Disconnect' })).toBeNull();
  expect(screen.queryByLabelText('Remote path')).toBeNull();
  fireEvent.click(trigger);
  fireEvent.click(await screen.findByText('Prod'));
  expect(cb.onSelectProfile).toHaveBeenCalledWith('p1');
  fireEvent.click(trigger);
  fireEvent.click(await screen.findByText('New connection...'));
  expect(cb.onSelectProfile).toHaveBeenLastCalledWith('');
});

it('connected the profile button names the profile, or user@host without one, and Disconnect calls back', () => {
  const { cb, rerender } = setup({ creds: connected });
  expect(screen.getByTitle('Connected to Prod. Click to switch.').textContent).toBe('Prod');
  fireEvent.click(screen.getByRole('button', { name: 'Disconnect' }));
  expect(cb.onDisconnect).toHaveBeenCalledTimes(1);
  rerender({ creds: { profileId: '', host: 'adhoc.example.test', username: 'root' } });
  expect(screen.getByTitle('Connected to adhoc.example.test. Click to switch.').textContent).toBe('root@adhoc.example.test');
});

it('the connected top bar shows the profile and leaves path navigation to the remote pane', () => {
  setup({ creds: connected });
  expect(screen.getByRole('img', { name: 'Connected' })).toBeTruthy();
  expect(screen.queryByLabelText('Remote path')).toBeNull();
  expect(screen.getByRole('navigation', { name: 'Main views' })).toBeTruthy();
});

it('the view buttons mark the open view and switch views', () => {
  const { cb } = setup({ activeView: 'settings' });
  const nav = within(screen.getByRole('navigation', { name: 'Main views' }));
  expect(nav.getByRole('button', { name: 'Settings' }).getAttribute('aria-current')).toBe('page');
  expect(nav.getByRole('button', { name: 'Stats' }).getAttribute('aria-current')).toBeNull();
  fireEvent.click(nav.getByRole('button', { name: 'Stats' }));
  fireEvent.click(nav.getByRole('button', { name: 'Workbench' }));
  expect(cb.onNavigateView.mock.calls).toEqual([['stats'], ['workbench']]);
});

it('Search opens the command palette', () => {
  const { cb } = setup();
  fireEvent.click(screen.getByRole('button', { name: 'Search (Ctrl+K)' }));
  expect(cb.onOpenCommandPalette).toHaveBeenCalledTimes(1);
});

it('the theme select changes the theme, and Theme Studio... opens Settings instead', () => {
  const { cb } = setup({ themeMode: 'dark' });
  const select = screen.getByRole('combobox', { name: 'Theme Selection' });
  expect(select.value).toBe('default-dark');
  fireEvent.change(select, { target: { value: 'default-light' } });
  expect(cb.onThemeModeChange).toHaveBeenCalledWith('default-light');
  fireEvent.change(select, { target: { value: '__open_theme_studio__' } });
  expect(cb.onNavigateView).toHaveBeenCalledWith('settings');
  expect(cb.onThemeModeChange).toHaveBeenCalledTimes(1);
});

it('Refresh both lists refreshes each list once', () => {
  const { cb } = setup();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh both lists' }));
  expect(cb.onRefreshRemote).toHaveBeenCalledTimes(1);
  expect(cb.onRefreshLocal).toHaveBeenCalledTimes(1);
});
