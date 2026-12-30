// @vitest-environment jsdom
import { useState } from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { desktopClient } from '../client/desktopClient.js';
import { BUILTIN_THEMES, exportThemeToJson } from '../theme/themeEngine.js';

beforeEach(() => {
  window.localStorage.clear();
  vi.spyOn(desktopClient.settings, 'set').mockResolvedValue({});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); document.documentElement.removeAttribute('style'); });

// Holds the theme like App does: the Settings list shows themeMode and asks for changes through onThemeModeChange.
function Host() {
  const [themeMode, setThemeMode] = useState('default-dark');
  return (
    <DialogProvider>
      <AdvancedSettings settings={{}} transferSettings={{}} themeMode={themeMode} onThemeModeChange={setThemeMode} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} />
    </DialogProvider>
  );
}
const open = () => {
  render(<Host />);
  fireEvent.click(screen.getByRole('button', { name: 'Appearance' }));
};
const selectedTheme = () => screen.getByRole('radio', { checked: true });
const showCustom = () => fireEvent.click(screen.getByRole('button', { name: 'Yours' }));
const importTheme = async () => {
  const theme = { ...BUILTIN_THEMES.find((t) => t.id === 'gruvbox-dark'), id: 'custom-imported', name: 'Imported Gruv' };
  const input = document.querySelector('input[type="file"][accept=".json"]');
  fireEvent.change(input, { target: { files: [new File([exportThemeToJson(theme)], 'gruv.json', { type: 'application/json' })] } });
  await screen.findByText('"Imported Gruv" is saved and in use.');
};

it('a saved custom theme is listed and selected in the Settings theme list', async () => {
  open();
  fireEvent.click(screen.getByRole('button', { name: 'Make your own...' }));
  fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Night Shift' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save and use' }));
  await screen.findByText('"Night Shift" is saved and in use.');
  await waitFor(() => expect(selectedTheme().closest('label').textContent).toBe('Night Shift'));
  showCustom();
  expect(screen.getByRole('radio', { name: 'Night Shift', checked: true })).toBeTruthy();
});

it('an imported theme is listed and selected in the Settings theme list', async () => {
  open();
  await importTheme();
  await waitFor(() => expect(selectedTheme().value).toBe('custom-imported'));
  showCustom();
  expect(screen.getByRole('radio', { name: 'Imported Gruv', checked: true })).toBeTruthy();
});

it('deleting the active custom theme moves the Settings list back to the default and drops it', async () => {
  open();
  await importTheme();
  await waitFor(() => expect(selectedTheme().value).toBe('custom-imported'));
  fireEvent.click(screen.getByRole('button', { name: 'Delete this one...' }));
  const dialog = await screen.findByRole('dialog');
  expect(dialog.textContent).toContain('Deletes "Imported Gruv". This cannot be undone.');
  fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
  await screen.findByText('Theme deleted.');
  await waitFor(() => expect(selectedTheme().value).toBe('default-dark'));
  expect(screen.queryByRole('radio', { name: 'Imported Gruv' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Yours' })).toBeNull();
});

it('cancelling the delete confirm keeps the custom theme', async () => {
  open();
  await importTheme();
  await waitFor(() => expect(selectedTheme().value).toBe('custom-imported'));
  fireEvent.click(screen.getByRole('button', { name: 'Delete this one...' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(selectedTheme().value).toBe('custom-imported');
  showCustom();
  expect(screen.getByRole('radio', { name: 'Imported Gruv', checked: true })).toBeTruthy();
});
