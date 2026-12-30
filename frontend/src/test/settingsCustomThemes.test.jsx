// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { CUSTOM_THEMES_STORAGE_KEY } from '../theme/themeEngine.js';

afterEach(() => { cleanup(); window.localStorage.removeItem(CUSTOM_THEMES_STORAGE_KEY); });

it('the settings theme picker lists a theme as soon as it is saved', async () => {
  const view = (settings) => (
    <AdvancedSettings settings={settings} transferSettings={{}} themeMode="default-dark" onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} onApplyPreset={vi.fn()} />
  );
  render(view({}));
  fireEvent.click(screen.getByRole('button', { name: 'Appearance' }));
  expect(screen.queryByRole('radio', { name: 'Mine' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Make your own...' }));
  fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Mine' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save and use' }));
  await waitFor(() => expect(screen.getByRole('radio', { name: 'Mine' })).toBeTruthy());
});
