// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import ThemeStudioPanel from '../components/settings/ThemeStudioPanel.jsx';
import {
  BUILTIN_THEMES, deriveTheme, getContrastRatio, getCustomThemes, getRelativeLuminance,
  getStoredActiveThemeId, getStoredDensity, saveCustomTheme, THEME_STORAGE_KEY,
} from '../theme/themeEngine.js';

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  localStorage.clear();
  document.documentElement.removeAttribute('style');
});

function start(button = 'Make your own...') {
  render(<ThemeStudioPanel />);
  const opener = screen.getByRole('button', { name: button });
  opener.focus();
  fireEvent.click(opener);
  return within(screen.getByRole('dialog', { name: button === 'Change this one...' ? 'Change theme' : 'Make a theme' }));
}

const token = (key) => document.documentElement.style.getPropertyValue(`--fs-${key}`);

it.each([['dark', '#12161f'], ['light', '#f7f7f5']])('derives readable %s text and stepped surfaces', (mode, bg) => {
  const base = BUILTIN_THEMES[0];
  const theme = deriveTheme({ mode, bg, accent: '#22c55e', base });
  expect(theme).toMatchObject({ mode, bg, accent: '#22c55e', accentSecondary: base.accentSecondary,
    success: base.success, warning: base.warning, danger: base.danger });
  expect(getContrastRatio(theme.text, theme.bg)).toBeGreaterThanOrEqual(7);
  expect(getContrastRatio(theme.textSecondary, theme.surface2)).toBeGreaterThanOrEqual(4.5);
  const levels = [theme.bg, theme.surface1, theme.surface2, theme.surface3].map(getRelativeLuminance);
  expect(levels).toEqual([...levels].sort((a, b) => mode === 'dark' ? a - b : b - a));
  expect(new Set(levels).size).toBe(4);
});

it('Change this one opens with the active name and Escape restores the original preview and focus', async () => {
  const active = await saveCustomTheme({ ...BUILTIN_THEMES.find((theme) => theme.id === 'tokyo-night'), id: 'custom-night' });
  localStorage.setItem(THEME_STORAGE_KEY, active.id);
  const dialog = start('Change this one...');
  expect(dialog.getByLabelText('Name').value).toBe(active.name);
  fireEvent.click(dialog.getByRole('button', { name: '#0f1115' }));
  expect(token('bg')).toBe('#0f1115');
  fireEvent.click(screen.getByRole('dialog').parentElement);
  expect(token('bg')).toBe('#0f1115');
  fireEvent.keyDown(dialog.getByLabelText('Name'), { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(token('bg')).toBe(active.bg);
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Change this one...' }));
});

it('Escape restores the preview at the spacing chosen in Settings', () => {
  render(<ThemeStudioPanel />);
  fireEvent.click(screen.getByRole('button', { name: 'Tight' }));
  expect(getStoredDensity()).toBe('compact');
  fireEvent.click(screen.getByRole('button', { name: 'Make your own...' }));
  fireEvent.click(screen.getByRole('button', { name: '#22c55e' }));
  fireEvent.keyDown(screen.getByLabelText('Name'), { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(getStoredDensity()).toBe('compact');
  expect(document.documentElement.dataset.density).toBe('compact');
});

it('previews accent and leaves arrow navigation to the native appearance radios', () => {
  const dialog = start();
  fireEvent.click(dialog.getByRole('button', { name: '#22c55e' }));
  expect(token('accent')).toBe('#22c55e');
  const dark = dialog.getByRole('radio', { name: 'Dark' });
  const light = dialog.getByRole('radio', { name: 'Light' });
  // jsdom does not perform the browser's default arrow action for native radios.
  expect(dark.type).toBe('radio');
  expect(light.type).toBe('radio');
  expect(dialog.getAllByRole('radio', { name: /^(Dark|Light)$/ })).toEqual([dark, light]);
  expect(dark.name).toBeTruthy();
  expect(light.name).toBe(dark.name);
  for (const [from, to] of [[dark, light], [light, dark]]) {
    from.focus();
    expect(fireEvent.keyDown(from, { key: 'ArrowRight' })).toBe(true);
    expect(to.disabled).toBe(false);
    to.focus();
    fireEvent.click(to);
    expect(to.checked).toBe(true);
    expect(from.checked).toBe(false);
    expect(document.activeElement).toBe(to);
  }
});

it('normalizes valid hex, marks invalid hex and preserves the last valid preview', () => {
  const dialog = start();
  fireEvent.click(dialog.getByRole('button', { name: 'All colours' }));
  expect(dialog.getByRole('button', { name: 'All colours' }).getAttribute('aria-pressed')).toBe('true');
  const field = dialog.getByRole('textbox', { name: 'Main text' });
  fireEvent.change(field, { target: { value: 'abc' } });
  fireEvent.blur(field);
  expect(token('text')).toBe('#aabbcc');
  expect(dialog.getByLabelText('Main text', { selector: 'input[type="color"]' }).value).toBe('#aabbcc');
  fireEvent.change(field, { target: { value: 'zz' } });
  expect(field.getAttribute('aria-invalid')).toBe('true');
  expect(token('text')).toBe('#aabbcc');
});

it('undoes and redoes colour changes using buttons and shortcuts on a swatch', () => {
  const dialog = start();
  const swatch = dialog.getByRole('button', { name: '#22c55e' });
  const original = token('accent');
  fireEvent.click(swatch);
  fireEvent.click(dialog.getByRole('button', { name: 'Undo' }));
  expect(token('accent')).toBe(original);
  fireEvent.click(dialog.getByRole('button', { name: 'Redo' }));
  expect(token('accent')).toBe('#22c55e');
  fireEvent.keyDown(dialog.getByLabelText('Name'), { key: 'z', ctrlKey: true });
  expect(token('accent')).toBe('#22c55e');
  swatch.focus();
  fireEvent.keyDown(swatch, { key: 'z', ctrlKey: true });
  expect(token('accent')).toBe(original);
  fireEvent.keyDown(swatch, { key: 'Z', ctrlKey: true, shiftKey: true });
  expect(token('accent')).toBe('#22c55e');
});

it('saves a new custom theme from a built-in and activates it', async () => {
  const builtIns = structuredClone(BUILTIN_THEMES);
  const dialog = start();
  fireEvent.click(dialog.getByRole('button', { name: '#22c55e' }));
  fireEvent.click(dialog.getByRole('button', { name: 'Save and use' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  const [saved] = getCustomThemes();
  expect(saved).toMatchObject({ id: expect.stringMatching(/^custom-\d+$/), isCustom: true, accent: '#22c55e' });
  expect(getStoredActiveThemeId()).toBe(saved.id);
  expect(BUILTIN_THEMES).toEqual(builtIns);
});

it('saves over the active custom theme even when starting from another preset', async () => {
  const custom = await saveCustomTheme({ ...BUILTIN_THEMES[0], id: 'custom-existing', name: 'Existing' });
  localStorage.setItem(THEME_STORAGE_KEY, custom.id);
  const dialog = start('Change this one...');
  fireEvent.change(dialog.getByLabelText('Start from'), { target: { value: 'default-light' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Save and use' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(getCustomThemes()).toEqual([expect.objectContaining({ id: custom.id, name: 'Existing', mode: 'light' })]);
});

it('All colours shows the contrast against the required level and resets one colour', () => {
  const dialog = start();
  fireEvent.click(dialog.getByRole('button', { name: 'All colours' }));
  const field = dialog.getByRole('textbox', { name: 'Main text' });
  const original = field.value;
  const reset = () => dialog.queryByRole('button', { name: 'Undo Main text' });
  expect(reset()).toBeNull();
  fireEvent.change(field, { target: { value: '#123456' } });
  expect(token('text')).toBe('#123456');
  const ratio = getContrastRatio('#123456', token('bg'));
  expect(dialog.getByText(`hard to read, ${ratio} of 4.5`)).toBeTruthy();
  expect(reset().disabled).toBe(false);
  fireEvent.click(reset());
  expect(token('text')).toBe(original);
  expect(reset()).toBeNull();
});

it('Simple and All colours are two buttons that the Tab key reaches and that say which is on', () => {
  const dialog = start();
  const buttons = ['Simple', 'All colours'].map((name) => dialog.getByRole('button', { name }));
  expect(buttons.map((button) => button.tabIndex)).toEqual([0, 0]);
  expect(buttons.map((button) => button.getAttribute('aria-pressed'))).toEqual(['true', 'false']);
  fireEvent.click(buttons[1]);
  expect(buttons.map((button) => button.getAttribute('aria-pressed'))).toEqual(['false', 'true']);
});

it('All colours lists the 13 colours in groups, each text colour with its contrast', () => {
  const dialog = start();
  fireEvent.click(dialog.getByRole('button', { name: 'All colours' }));
  expect(dialog.getAllByRole('textbox')).toHaveLength(13);
  expect(dialog.getAllByRole('heading', { level: 4 }).map((h) => h.textContent)).toEqual(['Backgrounds', 'Text and lines', 'Signals']);
  const text = dialog.getByRole('textbox', { name: 'Main text' });
  expect(within(text.parentElement).getByText(`contrast ${getContrastRatio(token('text'), token('bg'))}:1`).title).toContain('"File lists"');
});

it('Make your own saves a copy of the active theme under a new name and activates it', async () => {
  const active = BUILTIN_THEMES.find((theme) => theme.id === getStoredActiveThemeId());
  const dialog = start();
  fireEvent.change(dialog.getByLabelText('Name'), { target: { value: `${active.name} copy` } });
  fireEvent.click(dialog.getByRole('button', { name: 'Save and use' }));
  await waitFor(() => expect(getCustomThemes().map((theme) => theme.name)).toEqual([`${active.name} copy`]));
  expect(getStoredActiveThemeId()).toBe(getCustomThemes()[0].id);
  expect(getCustomThemes()[0]).toMatchObject({ bg: active.bg, accent: active.accent, isCustom: true });
});

it('Simple accepts codes with or without a hash and leaves invalid changes out of the preview', () => {
  const dialog = start();
  fireEvent.change(dialog.getByLabelText('Background code'), { target: { value: '#123456' } });
  expect(token('bg')).toBe('#123456');
  const accent = dialog.getByLabelText('Accent code');
  fireEvent.change(accent, { target: { value: '39c5bb' } });
  expect(dialog.getByLabelText('Other accent').value).toBe('#39c5bb');
  fireEvent.change(accent, { target: { value: 'wrong' } });
  expect(accent.getAttribute('aria-invalid')).toBe('true');
  expect(token('accent')).toBe('#39c5bb');
});

it('keeps unfinished codes separate and accepts shorthand only on blur or Enter', () => {
  const dialog = start();
  const bg = dialog.getByLabelText('Background code');
  const accent = dialog.getByLabelText('Accent code');
  const save = dialog.getByRole('button', { name: 'Save and use' });
  const original = token('accent');
  for (const digit of '#12345') {
    fireEvent.change(accent, { target: { value: digit === '#' ? digit : accent.value + digit } });
    expect(token('accent')).toBe(original);
  }
  fireEvent.blur(accent);
  fireEvent.change(bg, { target: { value: '#abc' } });
  fireEvent.keyDown(bg, { key: 'Enter' });
  expect(token('bg')).toBe('#aabbcc');
  expect(accent.value).toBe('#12345');
  expect(accent.getAttribute('aria-invalid')).toBe('true');
  expect(save.disabled).toBe(true);
  fireEvent.change(accent, { target: { value: '#123' } });
  expect(token('accent')).toBe(original);
  fireEvent.blur(accent);
  expect(token('accent')).toBe('#112233');
  expect(save.disabled).toBe(false);
});

it('matches Kind to typed and picked Simple backgrounds and keeps text readable', () => {
  const dialog = start();
  fireEvent.click(dialog.getByRole('radio', { name: 'Dark' }));
  for (const [label, value, kind] of [['Background code', '#ffffff', 'Light'], ['Other background', '#000000', 'Dark']]) {
    fireEvent.change(dialog.getByLabelText(label), { target: { value } });
    expect(dialog.getByRole('radio', { name: kind }).checked).toBe(true);
    expect(token('bg')).toBe(value);
    expect(getContrastRatio(token('text'), token('bg'))).toBeGreaterThanOrEqual(4.5);
  }
});

it('restores picture number boxes with Undo and Redo buttons and shortcuts', async () => {
  const picture = { src: 'data:image/png;base64,iVBORw0KGgo=', place: 'fill', fit: 'tile' };
  const active = await saveCustomTheme({ ...BUILTIN_THEMES[0], id: 'custom-history', picture });
  localStorage.setItem(THEME_STORAGE_KEY, active.id);
  const dialog = start('Change this one...');
  for (const label of ['Across', 'Down', 'Size']) {
    const field = dialog.getByLabelText(`${label} percent`);
    const original = field.value;
    fireEvent.change(field, { target: { value: '42' } });
    fireEvent.keyDown(field, { key: 'z', ctrlKey: true });
    expect(field.value).toBe(original);
    fireEvent.keyDown(field, { key: 'y', ctrlKey: true });
    expect(field.value).toBe('42');
    fireEvent.change(field, { target: { value: '17' } });
    fireEvent.click(dialog.getByRole('button', { name: 'Undo' }));
    expect(field.value).toBe('42');
    fireEvent.click(dialog.getByRole('button', { name: 'Redo' }));
    expect(field.value).toBe('17');
  }
});

it('keeps the old right placement until edited and saves repeat size and position', async () => {
  const picture = { src: 'data:image/png;base64,iVBORw0KGgo=', strength: 25, place: 'right' };
  const active = await saveCustomTheme({ ...BUILTIN_THEMES[0], id: 'custom-picture', picture });
  localStorage.setItem(THEME_STORAGE_KEY, active.id);
  const dialog = start('Change this one...');
  expect(token('picture-place')).toBe('100% 100%');
  expect(token('picture-size')).toBe('auto min(92vh, 60vw)');
  const set = (name, value) => fireEvent.change(dialog.getByLabelText(name), { target: { value } });
  set('Show', 'tile');
  expect(dialog.getByLabelText('Size percent').value).toBe('30');
  fireEvent.click(dialog.getByRole('button', { name: 'Centre' }));
  expect(token('picture-place')).toBe('50vw 50vh');
  set('Size percent', '42');
  set('Across percent', '17');
  set('Down percent', '83');
  expect(dialog.getByRole('slider', { name: 'Across' }).value).toBe('17');
  fireEvent.click(dialog.getByRole('button', { name: 'Save and use' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(getCustomThemes()[0].picture).toEqual({ ...picture, fit: 'tile', size: 42, x: 17, y: 83 });
});

it('moves the sliders with the picture and undoes each drag separately', async () => {
  const picture = { src: 'data:image/png;base64,iVBORw0KGgo=', strength: 25, place: 'fill', fit: 'tile' };
  const active = await saveCustomTheme({ ...BUILTIN_THEMES[0], id: 'custom-drag', picture });
  localStorage.setItem(THEME_STORAGE_KEY, active.id);
  const dialog = start('Change this one...');
  const preview = screen.getByRole('dialog').querySelector('.fs-theme-preview--large');
  Object.defineProperties(preview, { clientWidth: { value: 200 }, clientHeight: { value: 100 } });
  preview.setPointerCapture = () => {};
  const pointer = (type, clientX, clientY) => fireEvent(preview, new MouseEvent(type, { bubbles: true, clientX, clientY }));
  for (let i = 0; i < 2; i++) {
    pointer('pointerdown', 50, 50);
    pointer('pointermove', 60, 55);
    pointer('pointermove', 70, 60);
    pointer('lostpointercapture', 70, 60);
  }
  expect(dialog.getByRole('slider', { name: 'Across' }).value).toBe('70');
  expect(dialog.getByRole('slider', { name: 'Down' }).value).toBe('70');
  fireEvent.click(dialog.getByRole('button', { name: 'Undo' }));
  expect(token('picture-place')).toBe('60vw 60vh');
  fireEvent.click(dialog.getByRole('button', { name: 'Undo' }));
  expect(token('picture-place')).toBe('50vw 50vh');
});
