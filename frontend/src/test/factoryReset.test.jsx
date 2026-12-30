// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { desktopClient } from '../client/desktopClient.js';

const realLocation = window.location;
let reload;
beforeEach(() => {
  reload = vi.fn();
  Object.defineProperty(window, 'location', { configurable: true, value: { ...realLocation, reload } });
  window.localStorage.clear();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  Object.defineProperty(window, 'location', { configurable: true, value: realLocation });
});

const open = () => {
  render(
    <DialogProvider>
      <AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} />
    </DialogProvider>,
  );
  fireEvent.click(screen.getByRole('button', { name: 'Factory reset...' }));
};

it('Factory Reset asks in the app dialog, says what it deletes and what it keeps, and Cancel changes nothing', async () => {
  const nativeConfirm = vi.spyOn(window, 'confirm').mockImplementation(() => true);
  const reset = vi.spyOn(desktopClient.backup, 'reset').mockResolvedValue(true);
  open();
  const dialog = await screen.findByRole('dialog');
  expect(dialog.textContent).toMatch(/trusted host keys/);
  expect(dialog.textContent).toMatch(/connections and their saved passwords/);
  expect(dialog.textContent).not.toMatch(/passwords stay/);
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(nativeConfirm).not.toHaveBeenCalled();
  expect(reset).not.toHaveBeenCalled();
  expect(reload).not.toHaveBeenCalled();
});

it('confirming resets, clears this computer\'s FireSend view data, keeps other keys, and reloads', async () => {
  // Real shape: desktop_factory_reset returns ApiResponse<bool>; the client unwraps it to true.
  const reset = vi.spyOn(desktopClient.backup, 'reset').mockResolvedValue(true);
  window.localStorage.setItem('firesend.themes.custom.v2', '[]');
  window.localStorage.setItem('firesend_local_bookmarks', '[]');
  window.localStorage.setItem('firesend:hud-position-v1', '{}');
  window.localStorage.setItem('other-app-key', 'keep');
  open();
  await screen.findByRole('dialog');
  fireEvent.click(screen.getByRole('button', { name: 'Reset' }));
  await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
  expect(reset).toHaveBeenCalledTimes(1);
  expect(window.localStorage.getItem('firesend.themes.custom.v2')).toBeNull();
  expect(window.localStorage.getItem('firesend_local_bookmarks')).toBeNull();
  expect(window.localStorage.getItem('firesend:hud-position-v1')).toBeNull();
  expect(window.localStorage.getItem('other-app-key')).toBe('keep');
});

it('a failed reset is shown in the app dialog, keeps the stored data, and does not reload', async () => {
  const nativeAlert = vi.spyOn(window, 'alert').mockImplementation(() => {});
  vi.spyOn(desktopClient.backup, 'reset').mockRejectedValue(new Error('database is locked'));
  window.localStorage.setItem('firesend.themes.custom.v2', '[]');
  open();
  await screen.findByRole('dialog');
  fireEvent.click(screen.getByRole('button', { name: 'Reset' }));
  expect(await screen.findByText('database is locked')).toBeTruthy();
  expect(screen.getByText('Factory reset failed')).toBeTruthy();
  expect(nativeAlert).not.toHaveBeenCalled();
  expect(reload).not.toHaveBeenCalled();
  expect(window.localStorage.getItem('firesend.themes.custom.v2')).toBe('[]');
});

it('a reset that leaves saved passwords behind still finishes: it says so, clears the view data, and reloads after OK', async () => {
  // Real text: ssh.rs factory_reset, after the database was reset, when some keyring entries could not be deleted.
  const warning = 'Settings and connections were reset, but 2 saved password(s) could not be removed from the system credential store.';
  vi.spyOn(desktopClient.backup, 'reset').mockRejectedValue(new Error(warning));
  window.localStorage.setItem('firesend.themes.custom.v2', '[]');
  open();
  await screen.findByRole('dialog');
  fireEvent.click(screen.getByRole('button', { name: 'Reset' }));
  expect(await screen.findByText(warning)).toBeTruthy();
  expect(screen.getByText('Factory reset finished with a warning')).toBeTruthy();
  expect(screen.queryByText('Factory reset failed')).toBeNull();
  expect(window.localStorage.getItem('firesend.themes.custom.v2')).toBeNull();
  expect(reload).not.toHaveBeenCalled();
  fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'OK' }));
  await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
});
