// @vitest-environment jsdom
import { useState } from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { afterEach, expect, it, vi } from 'vitest';
import FirstRunSetup, { isFreshInstall } from '../components/onboarding/FirstRunSetup.jsx';
import { SETTINGS_MODE_STORAGE_KEY } from '../services/settingsMode.js';
import { DENSITY_STORAGE_KEY, getCustomThemes, setActiveTheme, THEME_STORAGE_KEY } from '../theme/themeEngine.js';

const DONE_KEY = 'firesend.setup.done.v1';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  localStorage.clear();
  document.documentElement.removeAttribute('style');
  delete document.documentElement.dataset.theme;
  delete document.documentElement.dataset.themeId;
  delete document.documentElement.dataset.density;
});

function setup() {
  const client = { settings: { set: vi.fn().mockResolvedValue({}) } };
  const onThemeChange = vi.fn((id) => setActiveTheme(id, client));
  const onDone = vi.fn();
  const nextFrame = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(1);
  function TestSetup() {
    const [open, setOpen] = useState(true);
    return open && <FirstRunSetup client={client} onThemeChange={onThemeChange} onDone={() => {
      onDone();
      setOpen(false);
    }} />;
  }
  render(<TestSetup />);
  return { client, onThemeChange, onDone, nextFrame };
}

const button = (name) => screen.getByRole('button', { name });
const radio = (name) => screen.getByRole('radio', { name });
const click = (name) => fireEvent.click(button(name));

it('recognizes empty storage as fresh', () => {
  expect(isFreshInstall()).toBe(true);
});

it.each([DONE_KEY, THEME_STORAGE_KEY])('recognizes an existing %s key, even with an empty value', (key) => {
  localStorage.setItem(key, '');
  expect(isFreshInstall()).toBe(false);
});

it('treats a localStorage error as an existing install', () => {
  vi.spyOn(window, 'localStorage', 'get').mockImplementation(() => { throw new Error('Storage unavailable'); });
  expect(isFreshInstall()).toBe(false);
});

it('previews Light and hides accent choices for Match Windows', () => {
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Windows NT');
  const { onThemeChange } = setup();
  fireEvent.click(radio('Light'));
  expect(onThemeChange).toHaveBeenLastCalledWith('default-light');
  expect(radio('Light')).toHaveAttribute('aria-checked', 'true');
  expect(document.documentElement.dataset.theme).toBe('light');
  expect(screen.getByRole('group', { name: 'Accent colour' })).toBeVisible();
  fireEvent.click(radio('Match Windows'));
  expect(onThemeChange).toHaveBeenLastCalledWith('system');
  expect(screen.queryByRole('group', { name: 'Accent colour' })).toBeNull();
});

it.each([['Normal', 4], ['Tight', 6]])('keeps the %s radio list hidden from screen readers', (name, count) => {
  setup();
  const sketch = radio(name).querySelector('.fs-setup-list');
  expect(sketch).toHaveAttribute('aria-hidden', 'true');
  expect(Array.from(sketch.children, (row) => row.lastChild.textContent)).toEqual(
    ['Documents', 'Downloads', 'Projects', 'notes.txt', 'images.zip', 'config.json'].slice(0, count),
  );
});

it('previews and saves a custom accent and Compact spacing, with Simple as the default', async () => {
  const { client, onThemeChange, onDone, nextFrame } = setup();
  fireEvent.click(radio('Dark'));
  fireEvent.click(radio('Dark'));
  expect(button('Green')).toHaveAttribute('aria-pressed', 'false');
  click('Green');
  fireEvent.click(radio('Tight'));
  expect(button('Green')).toHaveAttribute('aria-pressed', 'true');
  expect(document.documentElement.style.getPropertyValue('--fs-accent')).toBe('#22c55e');
  expect(document.documentElement.dataset.density).toBe('compact');
  click('Continue');
  expect(radio(/^Simple/)).toHaveAttribute('aria-checked', 'true');
  click('Back');
  expect(radio('Tight')).toHaveAttribute('aria-checked', 'true');
  click('Continue');
  click('Continue');
  click('Start using FireSend');
  await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  expect(getCustomThemes()).toEqual([
    expect.objectContaining({ id: 'custom-my-theme', name: 'My theme', accent: '#22c55e', isCustom: true, isBuiltin: false }),
  ]);
  expect(onThemeChange).toHaveBeenLastCalledWith('custom-my-theme');
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('custom-my-theme');
  expect(localStorage.getItem(DENSITY_STORAGE_KEY)).toBe('compact');
  expect(client.settings.set).toHaveBeenLastCalledWith({ uiDensity: 'compact' });
  expect(localStorage.getItem(SETTINGS_MODE_STORAGE_KEY)).toBe('simple');
  expect(localStorage.getItem(DONE_KEY)).toBe('1');
  expect(nextFrame).not.toHaveBeenCalled();
});

it('saves Advanced and starts the tour on the frame after setup closes', async () => {
  const { onDone, nextFrame } = setup();
  const onTour = vi.fn();
  window.addEventListener('firesend:tour', onTour, { once: true });
  try {
    click('Continue');
    fireEvent.click(radio(/^Advanced/));
    click('Continue');
    click('Show me around');
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
    expect(localStorage.getItem(SETTINGS_MODE_STORAGE_KEY)).toBe('advanced');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(onTour).not.toHaveBeenCalled();
    act(() => nextFrame.mock.calls[0][0]());
    expect(onTour).toHaveBeenCalledTimes(1);
  } finally {
    window.removeEventListener('firesend:tour', onTour);
  }
});

it.each(['Skip setup', 'Escape'])('%s completes setup with the defaults: system theme, Simple, tray off', async (action) => {
  const { client, onThemeChange, onDone, nextFrame } = setup();
  fireEvent.click(screen.getByRole('dialog').parentElement);
  expect(onDone).not.toHaveBeenCalled();
  if (action === 'Escape') fireEvent.keyDown(document.activeElement, { key: action });
  else click(action);
  await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  expect(onThemeChange.mock.calls).toEqual([['system']]);
  expect(client.settings.set).toHaveBeenCalledWith({ closeToTrayWhenIdle: false });
  expect(nextFrame).not.toHaveBeenCalled();
  expect(localStorage.getItem(DONE_KEY)).toBe('1');
  expect(localStorage.getItem(SETTINGS_MODE_STORAGE_KEY)).toBe('simple');
});

it('moves focus and selection with arrow keys in Appearance and wraps at either end', () => {
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Linux');
  const { onThemeChange } = setup();
  const dark = radio('Dark');
  const light = radio('Light');
  const system = radio('Match system');
  expect(system).toHaveAttribute('aria-checked', 'true');
  system.focus();
  fireEvent.keyDown(system, { key: 'ArrowRight' });
  expect(dark).toHaveFocus();
  fireEvent.keyDown(dark, { key: 'ArrowRight' });
  expect(light).toHaveFocus();
  expect(light).toHaveAttribute('aria-checked', 'true');
  expect(dark).toHaveAttribute('tabindex', '-1');
  fireEvent.keyDown(light, { key: 'ArrowUp' });
  fireEvent.keyDown(dark, { key: 'ArrowLeft' });
  expect(system).toHaveFocus();
  expect(system).toHaveAttribute('aria-checked', 'true');
  expect(onThemeChange.mock.calls).toEqual([['default-dark'], ['default-light'], ['default-dark'], ['system']]);
});

it('a settings write that fails still closes setup and marks it done', async () => {
  const { onThemeChange, onDone } = setup();
  onThemeChange.mockImplementation(async (id) => { if (id === 'custom-my-theme') throw new Error('disk full'); });
  fireEvent.click(radio('Dark'));
  click('Green');
  click('Skip setup');
  await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  expect(localStorage.getItem(DONE_KEY)).toBe('1');
});

it('a fresh install starts on the system theme, and the tray switch is off until turned on', async () => {
  const { client, onDone } = setup();
  expect(radio(/^Match/)).toHaveAttribute('aria-checked', 'true');
  click('Continue');
  const tray = screen.getByRole('checkbox', { name: 'Keep running in the tray when closed' });
  expect(tray).not.toBeChecked();
  fireEvent.click(tray);
  click('Continue');
  click('Start using FireSend');
  await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  expect(client.settings.set).toHaveBeenCalledWith({ closeToTrayWhenIdle: true });
});

it('the level defaults come from one table, and Skip uses the Simple row', async () => {
  const { profileDefaults } = await import('../components/onboarding/profileDefaults.js');
  expect(Object.keys(profileDefaults)).toEqual(['simple', 'advanced']);
  expect(profileDefaults.simple).toEqual({ settingsMode: 'simple', themeMode: 'system', closeToTrayWhenIdle: false });
  expect(profileDefaults.advanced.settingsMode).toBe('advanced');
});
