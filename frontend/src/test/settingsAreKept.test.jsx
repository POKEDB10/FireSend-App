// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

import { createDesktopClient } from '../client/desktopClient.ts';
import SettingsPage from '../pages/SettingsPage.jsx';

const stored = { now: {} };
beforeEach(() => {
  stored.now = { closeToTrayWhenIdle: false, activeThemeId: 'default-dark', uiDensity: 'standard' };
  window.__TAURI_INTERNALS__ = {
    invoke: async (command, input) => {
      await new Promise((resolve) => { setTimeout(resolve, 5); });
      if (command === 'desktop_settings_set') stored.now = input.settings;
      return { ok: true, data: { ...stored.now } };
    },
  };
});
afterEach(cleanup);

function pageClient() {
  const transferSettings = { get: vi.fn(async () => ({})), set: vi.fn(async (patch) => patch) };
  return { settings: createDesktopClient().settings, transferSettings };
}
const page = (client, onLog = vi.fn()) => (
  <SettingsPage client={client} profiles={[]} themeMode="default-dark" onThemeModeChange={vi.fn()} onBack={vi.fn()} onLog={onLog} />
);

it('a change made just before the page is left is stored', async () => {
  const { unmount } = render(page(pageClient()));
  fireEvent.click(await screen.findByLabelText('Keep running in the tray when closed'));
  unmount();
  await waitFor(() => expect(stored.now.closeToTrayWhenIdle).toBe(true), { timeout: 400 });
});

it('a setting does not bring back the theme of before the page was opened', async () => {
  const client = pageClient();
  render(page(client));
  const toggle = await screen.findByLabelText('Keep running in the tray when closed');
  await client.settings.set({ activeThemeId: 'default-light' });
  fireEvent.click(toggle);
  await waitFor(() => expect(stored.now.closeToTrayWhenIdle).toBe(true), { timeout: 3000 });
  expect(stored.now.activeThemeId).toBe('default-light');
});

it('two changes at the same time are both stored', async () => {
  const { settings } = createDesktopClient();
  await settings.get();
  await Promise.all([settings.set({ activeThemeId: 'nord' }), settings.set({ uiDensity: 'compact' })]);
  expect(stored.now).toMatchObject({ activeThemeId: 'nord', uiDensity: 'compact' });
});

it('settings that another window or an import stored stay', async () => {
  const { settings } = createDesktopClient();
  await settings.get();
  stored.now = { ...stored.now, closeToTrayWhenIdle: true };
  await settings.set({ uiDensity: 'compact' });
  expect(stored.now).toMatchObject({ closeToTrayWhenIdle: true, uiDensity: 'compact' });
});

it('a change that could not be stored is sent again with the next one', async () => {
  const client = pageClient();
  const onLog = vi.fn();
  client.settings = { get: async () => ({ ...stored.now }), set: vi.fn().mockRejectedValueOnce(new Error('disk full')).mockImplementation(async (patch) => patch) };
  render(page(client, onLog));
  fireEvent.click(await screen.findByLabelText('Keep running in the tray when closed'));
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Autosave failed: disk full', 'err'), { timeout: 3000 });
  fireEvent.click(screen.getByLabelText('Reconnect to last server on startup'));
  await waitFor(() => expect(client.settings.set).toHaveBeenCalledTimes(2), { timeout: 3000 });
  expect(client.settings.set.mock.calls[1][0]).toMatchObject({ closeToTrayWhenIdle: true });
});

it('when only one of the two halves could not be stored, only that one is sent again', async () => {
  const client = pageClient();
  const onLog = vi.fn();
  client.settings = { get: async () => ({}), set: vi.fn(async (patch) => patch) };
  client.transferSettings = { get: async () => ({ uploadConflictPolicy: 'overwrite', downloadConflictPolicy: 'overwrite' }), set: vi.fn().mockRejectedValueOnce(new Error('disk full')).mockImplementation(async (patch) => patch) };
  localStorage.setItem('firesend.settings.mode.v1', 'simple');
  render(page(client, onLog));
  fireEvent.click(await screen.findByLabelText('Reconnect to last server on startup'));
  fireEvent.change(screen.getByLabelText('If a file already exists'), { target: { value: 'skip' } });
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Autosave failed: disk full', 'err'), { timeout: 3000 });
  fireEvent.click(screen.getByLabelText('Check files after a transfer'));
  await waitFor(() => expect(client.transferSettings.set).toHaveBeenCalledTimes(2), { timeout: 3000 });
  expect(client.transferSettings.set.mock.calls[1][0]).toMatchObject({ uploadConflictPolicy: 'skip', downloadConflictPolicy: 'skip' });
  expect(client.settings.set).toHaveBeenCalledTimes(1);
});

it('settings that could not be read are said to be so, with a way to try again and one back', async () => {
  const client = pageClient();
  client.settings = { ...client.settings, get: vi.fn().mockRejectedValueOnce(new Error('database is locked')).mockResolvedValue({}) };
  render(page(client));
  expect((await screen.findByRole('alert')).textContent).toContain('database is locked');
  expect(screen.getByRole('button', { name: 'Close settings' })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
  expect(await screen.findByLabelText('Reconnect to last server on startup')).toBeTruthy();
});

it('a change made while the one before is still being stored does not hide that the first one failed', async () => {
  const client = pageClient();
  let refuse;
  client.settings = {
    get: async () => ({}),
    set: vi.fn().mockImplementationOnce(() => new Promise((_, reject) => { refuse = () => reject(new Error('disk full')); })).mockImplementation(async (patch) => patch),
  };
  render(page(client));
  fireEvent.click(await screen.findByLabelText('Reconnect to last server on startup'));
  await waitFor(() => expect(client.settings.set).toHaveBeenCalledTimes(1), { timeout: 3000 });
  fireEvent.click(screen.getByLabelText('Keep running in the tray when closed'));
  await new Promise((resolve) => { setTimeout(resolve, 800); });
  expect(client.settings.set, 'one after the other').toHaveBeenCalledTimes(1);
  refuse();
  await waitFor(() => expect(client.settings.set).toHaveBeenCalledTimes(2));
  expect(client.settings.set.mock.calls[1][0]).toEqual({ reconnectOnStart: true, closeToTrayWhenIdle: true });
});
