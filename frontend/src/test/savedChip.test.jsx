// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import SettingsPage from '../pages/SettingsPage.jsx';

// Real shapes after the desktopClient unwrap: settings.get/set -> DesktopSettings, transferSettings.get/set -> TransferSettings.
function makeClient() {
  const desktop = { closeToTrayWhenIdle: false };
  return {
    settings: { get: vi.fn().mockResolvedValue(desktop), set: vi.fn().mockImplementation(async (s) => ({ ...s })) },
    transferSettings: { get: vi.fn().mockResolvedValue({}), set: vi.fn().mockImplementation(async (p) => ({ ...p })) },
  };
}
const page = (client) => (
  <SettingsPage client={client} profiles={[]} onProfilesChange={vi.fn()} themeMode="default-dark" onThemeModeChange={vi.fn()} onBack={vi.fn()} onLog={vi.fn()} />
);

afterEach(cleanup);

it('shows no "Saved" status until something was changed and saved', async () => {
  const client = makeClient();
  render(page(client));
  await screen.findByLabelText('Keep running in the tray when closed');
  await waitFor(() => expect(client.settings.get).toHaveBeenCalled());
  expect(screen.queryByText('Saved')).toBeNull();
});

it('a change autosaves and then shows "Saved"', async () => {
  const client = makeClient();
  render(page(client));
  const toggle = await screen.findByLabelText('Keep running in the tray when closed');
  fireEvent.click(toggle);
  await waitFor(() => expect(client.settings.set).toHaveBeenCalledWith(expect.objectContaining({ closeToTrayWhenIdle: true })), { timeout: 3000 });
  await screen.findByText('Saved', {}, { timeout: 3000 });
});
