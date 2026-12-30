// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within, waitFor } from '@testing-library/react';
import SettingsPage from '../pages/SettingsPage.jsx';

// Real shapes after the desktopClient unwrap: transfer_settings_reset_defaults returns the restored TransferSettings.
function makeClient(resetDefaults) {
  return {
    settings: { get: vi.fn().mockResolvedValue({}), set: vi.fn().mockImplementation(async (s) => ({ ...s })) },
    transferSettings: {
      get: vi.fn().mockResolvedValue({ maxParallelFiles: 9 }),
      set: vi.fn().mockImplementation(async (p) => ({ ...p })),
      resetDefaults,
    },
  };
}
beforeEach(() => window.localStorage.setItem('firesend.settings.mode.v1', 'advanced'));
afterEach(() => { cleanup(); window.localStorage.clear(); });

const restore = async (client, onLog, onThemeModeChange = vi.fn()) => {
  render(<SettingsPage client={client} profiles={[]} themeMode="default-dark" onThemeModeChange={onThemeModeChange} onBack={vi.fn()} onLog={onLog} />);
  fireEvent.click(await screen.findByRole('button', { name: 'Restore...' }));
  fireEvent.change(screen.getByLabelText('Type RESET to confirm'), { target: { value: 'RESET' } });
  fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Restore defaults' }));
};

it('the Advanced restore also restores the transfer settings and then reloads what the backend holds', async () => {
  const client = makeClient(vi.fn().mockResolvedValue({ maxParallelFiles: 4 }));
  const onLog = vi.fn();
  await restore(client, onLog);
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Restored default app settings', 'ok'));
  expect(client.transferSettings.resetDefaults).toHaveBeenCalledTimes(1);
  expect(client.transferSettings.resetDefaults).toHaveBeenCalledWith();
  await waitFor(() => expect(client.transferSettings.get).toHaveBeenCalledTimes(2));
  expect(client.transferSettings.set).not.toHaveBeenCalled();
});

it('a transfer reset that could not be saved is logged and the page still reloads the settings', async () => {
  const client = makeClient(vi.fn().mockRejectedValue(new Error('Transfer settings were reset until restart but not saved: disk full')));
  const onLog = vi.fn();
  await restore(client, onLog);
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Restoring default app settings failed: Transfer settings were reset until restart but not saved: disk full', 'err'));
  await waitFor(() => expect(client.transferSettings.get).toHaveBeenCalledTimes(2));
});

it('the restore switches the theme to the system theme right away, so it also wins at the next start', async () => {
  const client = makeClient(vi.fn().mockResolvedValue({ maxParallelFiles: 4 }));
  const onLog = vi.fn();
  const onThemeModeChange = vi.fn();
  await restore(client, onLog, onThemeModeChange);
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Restored default app settings', 'ok'));
  expect(onThemeModeChange).toHaveBeenCalledWith('system');
});

it('the restore also resets low resource mode, reduced motion, ZIP level and row spacing, and applies them now', async () => {
  const client = makeClient(vi.fn().mockResolvedValue({ maxParallelFiles: 4 }));
  const onLog = vi.fn();
  document.documentElement.dataset.performanceMode = 'low';
  document.documentElement.dataset.density = 'compact';
  await restore(client, onLog);
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Restored default app settings', 'ok'));
  expect(client.settings.set).toHaveBeenCalledWith(expect.objectContaining({
    lowResourceMode: false, forceReducedMotion: false, archiveCompressionLevel: 3,
    reconnectOnStart: false, filesizeDisplayFormat: 'auto', datetimeDisplayFormat: 'locale', systemStatsEnabled: false,
  }));
  expect(client.settings.set).toHaveBeenCalledWith({ uiDensity: 'standard' });
  expect(document.documentElement.dataset.performanceMode).not.toBe('low');
  expect(document.documentElement.dataset.density).toBe('standard');
});

it('the restore also puts text size and corners back to standard', async () => {
  window.localStorage.setItem('firesend.appearance.v1', JSON.stringify({ textSize: 'large', corners: 'round', zoom: 150 }));
  const client = makeClient(vi.fn().mockResolvedValue({ maxParallelFiles: 4 }));
  const onLog = vi.fn();
  await restore(client, onLog);
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Restored default app settings', 'ok'));
  expect(JSON.parse(window.localStorage.getItem('firesend.appearance.v1'))).toEqual({ textSize: 'standard', corners: 'standard', zoom: 0 });
  expect(document.documentElement.style.getPropertyValue('--fs-font-size-12')).toBe('12px');
});
