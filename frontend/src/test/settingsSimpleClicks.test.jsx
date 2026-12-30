// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const backup = vi.hoisted(() => ({ export: vi.fn(), import: vi.fn(), reset: vi.fn() }));
const updater = vi.hoisted(() => ({ status: vi.fn(async () => ({ configured: true, currentVersion: '0.3.15' })), check: vi.fn() }));
const settingsStore = vi.hoisted(() => ({ get: vi.fn() }));
vi.mock('../client/desktopClient.js', () => ({ desktopClient: { backup, updater, settings: settingsStore, system: { zoom: async () => {} } } }));

import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';
import { getPref, setPrefs } from '../services/prefs.js';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';

afterEach(() => { cleanup(); vi.clearAllMocks(); localStorage.clear(); document.documentElement.removeAttribute('style'); });

function setup(props = {}, page = SimpleSettings) {
  const Page = page;
  const cb = { onThemeModeChange: vi.fn(), onUpdateSetting: vi.fn(), onUpdateTransferSetting: vi.fn(), onApplyPreset: vi.fn(), onClearPreviewCache: vi.fn(), onUpdatePref: vi.fn(), onShowAdvanced: vi.fn() };
  render(
    <DialogProvider>
      <Page settings={{}} transferSettings={{}} themeMode="default-dark" {...cb} {...props} />
    </DialogProvider>,
  );
  return cb;
}

it('the theme picker hands the picked theme to the app', async () => {
  const { onThemeModeChange } = setup();
  const tiles = within(screen.getByRole('radiogroup', { name: 'Theme' }));
  expect(tiles.getByRole('radio', { name: 'FireSend Dark' }).checked).toBe(true);
  fireEvent.click(tiles.getByRole('radio', { name: 'Dracula' }));
  await waitFor(() => expect(onThemeModeChange).toHaveBeenCalledWith('dracula-pro'));
});

it('Make your own opens the theme maker and Cancel closes it', () => {
  setup({}, AdvancedSettings);
  fireEvent.click(screen.getByRole('button', { name: 'Appearance' }));
  fireEvent.click(screen.getByRole('button', { name: 'Make your own...' }));
  expect(screen.getByRole('dialog', { name: 'Make a theme' })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('a performance preset button applies that preset, and the matching button is marked active', () => {
  const { onApplyPreset } = setup({ transferSettings: { maxParallelFiles: 12, sessionPoolSize: 8 } });
  const speed = within(screen.getByRole('group', { name: 'Transfer speed' }));
  expect(speed.getByRole('button', { name: 'Normal', pressed: true }).className).toContain('active');
  fireEvent.click(speed.getByRole('button', { name: 'Fast' }));
  expect(onApplyPreset).toHaveBeenCalledWith(expect.objectContaining({ id: 'throughput' }));
});

it('the upload limit stepper adds 0.1 MB/s per click and cannot go below 0', () => {
  const { onUpdateTransferSetting } = setup({}, AdvancedSettings);
  fireEvent.click(screen.getByRole('button', { name: 'Transfers' }));
  const [minus] = screen.getAllByRole('button', { name: 'Decrease by 0.1' });
  expect(minus.disabled).toBe(true);
  fireEvent.click(screen.getAllByRole('button', { name: 'Increase by 0.1' })[0]);
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('uploadBandwidthLimitKbps', 98);
});

it('typing an upload limit in MB/s saves it in KiB/s', () => {
  const { onUpdateTransferSetting } = setup({}, AdvancedSettings);
  fireEvent.click(screen.getByRole('button', { name: 'Transfers' }));
  fireEvent.change(screen.getByLabelText('Upload limit'), { target: { value: '2.5' } });
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('uploadBandwidthLimitKbps', 2441);
});

it('the conflict select sets the upload and the download policy together', () => {
  const { onUpdateTransferSetting } = setup();
  const select = screen.getByDisplayValue('Replace it');
  expect(Array.from(select.options, (option) => option.value)).toEqual(['overwrite', 'rename', 'skip']);
  fireEvent.change(select, { target: { value: 'skip' } });
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('uploadConflictPolicy', 'skip');
  expect(onUpdateTransferSetting).toHaveBeenCalledWith('downloadConflictPolicy', 'skip');
});

it('Save power saves the switch state', () => {
  const { onUpdateSetting } = setup({}, AdvancedSettings);
  fireEvent.click(screen.getByLabelText('Save power'));
  expect(onUpdateSetting).toHaveBeenCalledWith('lowResourceMode', true);
});

it('Delete copies calls the app unless already cleaning', () => {
  const { onClearPreviewCache } = setup({}, AdvancedSettings);
  const clear = screen.getByRole('button', { name: 'Delete copies' });
  fireEvent.click(clear);
  expect(onClearPreviewCache).toHaveBeenCalledTimes(1);
  cleanup();
  setup({ cacheCleaning: true }, AdvancedSettings);
  expect(screen.getByRole('button', { name: 'Deleting...' }).disabled).toBe(true);
});

it('Save backup runs the backup export and shows a dialog when it fails', async () => {
  setup();
  fireEvent.click(screen.getByRole('button', { name: 'Save backup...' }));
  await waitFor(() => expect(backup.export).toHaveBeenCalledTimes(1));
  backup.export.mockRejectedValueOnce(new Error('disk full'));
  fireEvent.click(screen.getByRole('button', { name: 'Save backup...' }));
  expect(await screen.findByText('Export failed')).toBeTruthy();
  expect(screen.getByText('disk full')).toBeTruthy();
});

async function pickBackup(text) {
  setup();
  fireEvent.change(screen.getByLabelText('Backup file'), { target: { files: [new File([text], 'mine.json')] } });
}

it('Load backup asks, loads the file and shows whose password is missing', async () => {
  const payload = { profiles: [{ id: 'a' }, { id: 'b' }], settings: {} };
  backup.import.mockResolvedValue({ profilesImported: 2, profilesNeedingCredentials: ['Web'] });
  settingsStore.get.mockResolvedValue({ customThemesJson: '[{"id":"own"}]', bookmarksJson: '{"firesend_local_bookmarks":[{"id":"x"}],"firesend.themes.hidden":["a"],"firesend_remote_bookmarks_a":"no list"}' });
  setPrefs({ askBeforeDelete: false });
  await pickBackup(JSON.stringify(payload));
  expect(await screen.findByText(/Loads 2 connections.*of mine\.json/)).toBeTruthy();
  expect(backup.import).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Load' }));
  expect(await screen.findByText('2 connections loaded. Passwords are not in a backup. Enter them again for: Web.')).toBeTruthy();
  expect(backup.import).toHaveBeenCalledWith(payload, 'merge');
  expect(JSON.parse(localStorage.getItem('firesend.themes.custom.v2'))).toEqual([{ id: 'own' }]);
  expect(JSON.parse(localStorage.getItem('firesend_local_bookmarks'))).toEqual([{ id: 'x' }]);
  expect(localStorage.getItem('firesend.themes.hidden'), 'only pinned folders').toBeNull();
  expect(localStorage.getItem('firesend_remote_bookmarks_a')).toBeNull();
  expect(getPref('askBeforeDelete'), 'a backup of before the preferences brings the defaults').toBe(true);
});

it.each(['not json', '{"name":"a theme"}'])('Load backup refuses a file that is no backup: %s', async (text) => {
  await pickBackup(text);
  expect(await screen.findByText('mine.json is not a FireSend backup.')).toBeTruthy();
  expect(backup.import).not.toHaveBeenCalled();
});

it('the version stands next to the button that looks for a newer one', async () => {
  setup();
  expect(await screen.findByText('This is FireSend 0.3.15.')).toBeTruthy();
  updater.check.mockResolvedValue({ available: false, currentVersion: '0.3.15' });
  fireEvent.click(screen.getByRole('button', { name: 'Check for updates' }));
  expect(await screen.findByText('FireSend is up to date')).toBeTruthy();
});

it('Backup lists what is saved without a separate profile count', () => {
  setup({ profiles: [{ id: 'a' }, { id: 'b' }] });
  expect(screen.getByText('Connections, themes, pinned folders and settings in one file. Passwords are not in it.')).toBeTruthy();
  expect(screen.queryByText(/2 Active|2 server profile/)).toBeNull();
});

it('a preference of the page is changed from Simple, and the button leads to all settings', () => {
  const { onUpdatePref, onShowAdvanced } = setup({ prefs: { showHidden: false, notifications: true } });
  fireEvent.click(screen.getByLabelText('Show hidden files'));
  expect(onUpdatePref).toHaveBeenLastCalledWith('showHidden', true);
  fireEvent.click(screen.getByLabelText('Tell me when transfers finish or fail'));
  expect(onUpdatePref).toHaveBeenLastCalledWith('notifications', false);
  fireEvent.click(screen.getByRole('button', { name: 'Show all settings' }));
  expect(onShowAdvanced).toHaveBeenCalledTimes(1);
});

it('one rule for existing files in both directions, unless they differ', () => {
  const { onUpdateTransferSetting } = setup({ transferSettings: { uploadConflictPolicy: 'skip', downloadConflictPolicy: 'overwrite' } });
  const rule = screen.getByLabelText('If a file already exists');
  expect(rule.selectedOptions[0].textContent).toBe('Different for uploads and downloads');
  fireEvent.change(rule, { target: { value: 'rename' } });
  expect(onUpdateTransferSetting.mock.calls).toEqual([['uploadConflictPolicy', 'rename'], ['downloadConflictPolicy', 'rename']]);
});

it('choosing a page ends the search', () => {
  const onSearchChange = vi.fn();
  setup({ searchQuery: 'trans', onSearchChange }, AdvancedSettings);
  fireEvent.click(screen.getByRole('button', { name: 'Transfers' }));
  expect(onSearchChange).toHaveBeenCalledWith('');
});
