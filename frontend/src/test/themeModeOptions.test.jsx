// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';
import { systemThemeLabel } from '../theme/themeEngine.js';

afterEach(() => { cleanup(); localStorage.clear(); document.documentElement.removeAttribute('style'); });

it('Application Theme offers only what the theme engine applies: match the OS, Dark and Light', () => {
  const field = SETTINGS_FIELDS.find((f) => f.key === 'themeMode');
  expect(field.options).toEqual([['system', systemThemeLabel()], ['dark', 'Dark'], ['light', 'Light']]);
});

it('choosing Light applies it through the theme engine', async () => {
  const onThemeModeChange = vi.fn();
  render(<AdvancedSettings settings={{ themeMode: 'dark' }} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()}
    onThemeModeChange={onThemeModeChange} />);
  fireEvent.click(screen.getByText('Appearance'));
  fireEvent.click(screen.getByRole('radio', { name: 'FireSend Light' }));
  await waitFor(() => expect(onThemeModeChange).toHaveBeenCalledWith('default-light'));
});
