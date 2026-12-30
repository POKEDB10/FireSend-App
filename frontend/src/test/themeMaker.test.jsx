// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { desktopClient } from '../client/desktopClient.js';
import { getContrastRatio, getCustomThemes, getStoredActiveThemeId } from '../theme/themeEngine.js';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  localStorage.clear();
  document.documentElement.removeAttribute('style');
});

function openMaker() {
  vi.spyOn(desktopClient.settings, 'set').mockResolvedValue({});
  render(<AdvancedSettings settings={{}} transferSettings={{}} />);
  fireEvent.click(screen.getByRole('button', { name: 'Appearance' }));
  fireEvent.click(screen.getByRole('button', { name: 'Make your own...' }));
  const dialog = screen.getByRole('dialog', { name: 'Make a theme' });
  const click = (name) => fireEvent.click(within(dialog).getByRole('button', { name }));
  return { dialog, click, preview: dialog.querySelector('.fs-theme-preview--large') };
}

it('Simple previews background, accent and Light, and Fix can be undone and redone', () => {
  const { dialog, click, preview } = openMaker();
  click('#161a22');
  expect(preview.style.backgroundColor).toBe('rgb(22, 26, 34)');
  click('#22c55e');
  const upload = within(preview).getByText('Upload');
  expect(upload.style.backgroundColor).toBe('rgb(34, 197, 94)');
  fireEvent.click(within(dialog).getByRole('radio', { name: 'Light' }));
  expect(preview.style.backgroundColor).toBe('rgb(255, 255, 255)');
  const accent = within(dialog).getByLabelText('Other accent');
  expect(getContrastRatio(accent.value, '#ffffff')).toBeLessThan(4.5);
  click('Fix');
  const fixed = accent.value;
  expect(getContrastRatio(fixed, '#ffffff')).toBeGreaterThanOrEqual(4.5);
  click('Undo');
  expect(accent.value).toBe('#22c55e');
  click('Redo');
  expect(accent.value).toBe(fixed);
});

it('All colours resets just the chosen colour and Save and use stores and applies the theme', async () => {
  const { dialog, click, preview } = openMaker();
  click('#3b82f6');
  click('All colours');
  const field = within(dialog).getByRole('textbox', { name: 'Main text' });
  const original = field.value;
  fireEvent.change(field, { target: { value: '#abcdef' } });
  expect(preview.style.color).toBe('rgb(171, 205, 239)');
  click('Undo Main text');
  expect(field.value).toBe(original);
  click('Save and use');
  await screen.findByText('"My theme" is saved and in use.');
  const [theme] = getCustomThemes();
  expect(theme).toMatchObject({ name: 'My theme', text: original, accent: '#3b82f6' });
  expect(getStoredActiveThemeId()).toBe(theme.id);
  expect(document.documentElement.style.getPropertyValue('--fs-accent')).toBe(theme.accent);
  expect(screen.getByRole('radio', { name: 'My theme' }).checked).toBe(true);
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('a storage failure leaves the theme open for another save', async () => {
  const { dialog, click } = openMaker();
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('full'); });
  click('Save and use');
  expect((await within(dialog).findByRole('alert')).textContent).toBe('There is no room to keep this theme.');
  expect(screen.getByRole('dialog')).toBe(dialog);
  expect(within(dialog).getByRole('button', { name: 'Save and use' }).disabled).toBe(false);
  expect(getCustomThemes()).toEqual([]);
  expect(desktopClient.settings.set).not.toHaveBeenCalled();
});
