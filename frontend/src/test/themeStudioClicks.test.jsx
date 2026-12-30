// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import ThemeStudioPanel from '../components/settings/ThemeStudioPanel.jsx';
import { BUILTIN_THEMES, CUSTOM_THEMES_STORAGE_KEY, DENSITY_STORAGE_KEY, THEME_STORAGE_KEY, exportThemeToJson } from '../theme/themeEngine.js';

let client;
beforeEach(() => { window.localStorage.clear(); client = { settings: { set: vi.fn(async () => ({})) } }; });
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); document.documentElement.removeAttribute('style'); });

function setup() {
  const cb = { onThemeChanged: vi.fn(), onDensityChanged: vi.fn() };
  render(<ThemeStudioPanel client={client} {...cb} />);
  return cb;
}
const tile = (name) => screen.getByRole('radio', { name });
const button = (name) => screen.getByRole('button', { name });
const textField = (value) => screen.getAllByDisplayValue(value).find((el) => el.type === 'text');
const saved = () => JSON.parse(window.localStorage.getItem(CUSTOM_THEMES_STORAGE_KEY) || '[]');

it('picking a preset activates it, stores it and syncs it to settings', async () => {
  const cb = setup();
  fireEvent.click(tile('Tokyo Night'));
  await waitFor(() => expect(cb.onThemeChanged).toHaveBeenCalledWith('tokyo-night'));
  expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('tokyo-night');
  const tokyo = BUILTIN_THEMES.find((t) => t.id === 'tokyo-night');
  expect(client.settings.set).toHaveBeenCalledWith({ themeMode: 'dark', activeThemeId: 'tokyo-night', accentColor: tokyo.accent });
});

it('the density buttons store and sync the row height', async () => {
  const cb = setup();
  fireEvent.click(button('Tight'));
  await waitFor(() => expect(cb.onDensityChanged).toHaveBeenCalledWith('compact'));
  expect(window.localStorage.getItem(DENSITY_STORAGE_KEY)).toBe('compact');
  expect(client.settings.set).toHaveBeenCalledWith({ uiDensity: 'compact' });
  fireEvent.click(within(screen.getByRole('group', { name: 'Row spacing' })).getByRole('button', { name: 'Normal' }));
  await waitFor(() => expect(cb.onDensityChanged).toHaveBeenLastCalledWith('standard'));
});

it('the filters show only light, only custom or all presets', () => {
  window.localStorage.setItem(CUSTOM_THEMES_STORAGE_KEY, JSON.stringify([{ ...BUILTIN_THEMES[0], id: 'custom-mine', name: 'Mine', isCustom: true }]));
  setup();
  fireEvent.click(button('Light'));
  expect(tile('FireSend Light')).toBeTruthy();
  expect(screen.queryByRole('radio', { name: 'Tokyo Night' })).toBeNull();
  fireEvent.click(button('Dark'));
  expect(screen.queryByRole('radio', { name: 'FireSend Light' })).toBeNull();
  expect(tile('Tokyo Night')).toBeTruthy();
  fireEvent.click(button('Yours'));
  expect(tile('Mine')).toBeTruthy();
  expect(screen.queryByRole('radio', { name: 'Tokyo Night' })).toBeNull();
  fireEvent.click(button('All'));
  expect(tile('FireSend Light')).toBeTruthy();
});

it('Make your own saves the chosen name, appearance and accent and activates the theme', async () => {
  const cb = setup();
  fireEvent.click(button('Make your own...'));
  const name = screen.getByLabelText('Name');
  expect(name.value).toBe('My theme');
  fireEvent.change(name, { target: { value: 'Night Shift' } });
  fireEvent.change(screen.getByLabelText('Start from'), { target: { value: 'tokyo-night' } });
  expect(name.value).toBe('Night Shift');
  fireEvent.click(screen.getByRole('radio', { name: 'Light' }));
  fireEvent.change(screen.getByLabelText('Other accent'), { target: { value: '#00ff00' } });
  fireEvent.click(button('Save and use'));
  await screen.findByText('"Night Shift" is saved and in use.');
  expect(saved()).toEqual([expect.objectContaining({ name: 'Night Shift', mode: 'light', accent: '#00ff00', isCustom: true })]);
  expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe(saved()[0].id);
  expect(client.settings.set).toHaveBeenCalledWith({ customThemesJson: JSON.stringify(saved()) });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(cb.onThemeChanged).toHaveBeenCalledWith(saved()[0].id);
});

it('Change this one starts with the active theme name and Cancel leaves it unchanged', () => {
  const custom = { ...BUILTIN_THEMES[0], id: 'custom-mine', name: 'Mine', isCustom: true };
  localStorage.setItem(CUSTOM_THEMES_STORAGE_KEY, JSON.stringify([custom]));
  localStorage.setItem(THEME_STORAGE_KEY, custom.id);
  setup();
  fireEvent.click(button('Change this one...'));
  expect(screen.getByLabelText('Name').value).toBe(custom.name);
  fireEvent.click(button('Cancel'));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(saved()).toEqual([custom]);
});

it('the color picker of a token sets the same value as its text field', () => {
  setup();
  fireEvent.click(button('Make your own...'));
  fireEvent.click(screen.getByRole('button', { name: 'All colours' }));
  const picker = screen.getByLabelText('Accent', { selector: 'input[type="color"]' });
  fireEvent.change(picker, { target: { value: '#123456' } });
  expect(textField('#123456')).toBeTruthy();
});

it('Save theme file downloads the active theme as a JSON file', () => {
  const createObjectURL = vi.fn(() => 'blob:theme');
  Object.assign(URL, { createObjectURL, revokeObjectURL: vi.fn() });
  const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function () { this.dataset.clicked = this.download; });
  setup();
  fireEvent.click(button('Save theme file...'));
  expect(click).toHaveBeenCalledTimes(1);
  expect(click.mock.contexts[0].download).toBe('default-dark.json');
  expect(createObjectURL.mock.calls[0][0].type).toBe('application/json');
  expect(screen.getByText('"FireSend Dark" is saved as a file.')).toBeTruthy();
});

it('Open theme file saves and activates a valid theme file and shows the error for a broken one', async () => {
  const cb = setup();
  const input = screen.getByLabelText('Theme file');
  expect(input.accept).toBe('.json');
  const pick = vi.spyOn(input, 'click').mockImplementation(() => {});
  fireEvent.click(button('Open theme file...'));
  expect(pick).toHaveBeenCalledTimes(1);
  const theme = { ...BUILTIN_THEMES.find((t) => t.id === 'gruvbox-dark'), id: 'custom-imported', name: 'Imported Gruv' };
  fireEvent.change(input, { target: { files: [new File([exportThemeToJson(theme)], 'gruv.json', { type: 'application/json' })] } });
  await screen.findByText('"Imported Gruv" is saved and in use.');
  expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('custom-imported');
  expect(cb.onThemeChanged).toHaveBeenCalledWith('custom-imported');
  // Another theme with the same id does not replace it; the same theme once more is no second one.
  for (const name of ['Imported Gruv', 'From a friend']) {
    fireEvent.change(input, { target: { files: [new File([exportThemeToJson({ ...theme, name })], 'again.json')] } });
    await screen.findByText(`"${name}" is saved and in use.`);
  }
  expect(saved().map((own) => own.name)).toEqual(['Imported Gruv', 'From a friend']);
  expect(new Set(saved().map((own) => own.id)).size).toBe(2);
  fireEvent.change(input, { target: { files: [new File(['{"name":"x"}'], 'bad.json')] } });
  await screen.findByText('Could not open the theme: Invalid theme format: Missing color token "bg".');
});
