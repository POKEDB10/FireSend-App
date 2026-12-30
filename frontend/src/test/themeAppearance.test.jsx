// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { desktopClient } from '../client/desktopClient.js';
import ThemeStudioPanel from '../components/settings/ThemeStudioPanel.jsx';
import { APPEARANCE_STORAGE_KEY, applyThemeTokens, getStoredAppearance, setAppearance } from '../theme/themeEngine.js';

const css = (name) => document.documentElement.style.getPropertyValue(name);
beforeEach(() => window.localStorage.clear());
afterEach(() => { cleanup(); window.localStorage.clear(); document.documentElement.removeAttribute('style'); });

it('large text and round corners scale the size tokens, are stored, and survive a theme change', () => {
  setAppearance({ textSize: 'large', corners: 'round' });
  expect(css('--fs-font-size-12')).toBe('14px');
  expect(css('--fs-font-size-11-5')).toBe('13px');
  expect(css('--fs-radius-md')).toBe('9px');
  expect(css('--fs-radius-8')).toBe('12px');
  expect(JSON.parse(window.localStorage.getItem(APPEARANCE_STORAGE_KEY))).toEqual({ textSize: 'large', corners: 'round', zoom: 0 });
  applyThemeTokens('default-light', 'standard');
  expect(css('--fs-font-size-12')).toBe('14px');
  expect(css('--fs-radius-md')).toBe('9px');
});

it('the default and unknown stored values give the sizes in tokens.css', () => {
  expect(getStoredAppearance()).toEqual({ textSize: 'standard', corners: 'standard', zoom: 0 });
  window.localStorage.setItem(APPEARANCE_STORAGE_KEY, JSON.stringify({ textSize: 'huge', corners: 7, zoom: 5000 }));
  expect(getStoredAppearance().zoom).toBe(0);
  applyThemeTokens('default-dark', 'standard');
  expect(css('--fs-font-size-12')).toBe('12px');
  expect(css('--fs-radius-md')).toBe('6px');
  expect(css('--fs-radius-sm')).toBe('4px');
});

it('Theme Studio offers text size and corners and applies the choice at once', () => {
  render(<ThemeStudioPanel client={{ settings: { set: vi.fn(async () => ({})) } }} />);
  const small = within(screen.getByRole('group', { name: 'Text size' })).getByRole('button', { name: 'Small' });
  fireEvent.click(small);
  expect(css('--fs-font-size-10')).toBe('9px');
  fireEvent.click(within(screen.getByRole('group', { name: 'Corners' })).getByRole('button', { name: 'Sharp' }));
  expect(css('--fs-radius-6')).toBe('3px');
  expect(small.getAttribute('aria-pressed')).toBe('true');
  expect(getStoredAppearance()).toEqual({ textSize: 'small', corners: 'sharp', zoom: 0 });
});

it('"Size of everything" is kept, told to the window at once, and told again at the next start', () => {
  const zoom = vi.spyOn(desktopClient.system, 'zoom').mockResolvedValue(true);
  render(<ThemeStudioPanel client={{ settings: { set: vi.fn(async () => ({})) } }} />);
  const choice = screen.getByRole('combobox', { name: 'Size of everything' });
  expect(choice.value).toBe('0');
  applyThemeTokens('default-dark', 'standard');
  expect(document.documentElement.hasAttribute('data-size-auto')).toBe(true); // Settings and Stats grow a bit more then
  fireEvent.change(choice, { target: { value: '150' } });
  expect(zoom).toHaveBeenLastCalledWith(150);
  expect(getStoredAppearance().zoom).toBe(150);
  expect(document.documentElement.hasAttribute('data-size-auto')).toBe(false);
  zoom.mockClear();
  applyThemeTokens('default-dark', 'standard');
  expect(zoom).toHaveBeenLastCalledWith(150);
  zoom.mockRestore();
});
