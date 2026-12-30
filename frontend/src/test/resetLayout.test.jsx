// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { desktopClient } from '../client/desktopClient.js';
import BottomDock from '../components/shell/BottomDock.jsx';
import AppRecoveryBoundary from '../components/AppRecoveryBoundary.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const realLocation = window.location;
let reload;
beforeEach(() => {
  reload = vi.fn();
  Object.defineProperty(window, 'location', { configurable: true, value: { ...realLocation, reload } });
  window.localStorage.clear();
  vi.spyOn(console, 'error').mockImplementation(() => {});
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  Object.defineProperty(window, 'location', { configurable: true, value: realLocation });
});

function Boom() {
  throw new Error('render failed');
}

it('Reset Layout forgets the stored view state, keeps themes and bookmarks, and restarts', () => {
  const view = ['firesend.local.columns.v1', 'firesend.remote.columns.v1', 'firesend:hud-position-v1', 'firesend_collapsed_folders', 'firesend.settings.mode.v1'];
  const kept = ['firesend.themes.custom.v2', 'firesend-custom-themes', 'firesend_local_bookmarks', 'firesend.theme.active.v2'];
  [...view, ...kept].forEach((key) => window.localStorage.setItem(key, 'x'));
  render(<AppRecoveryBoundary><Boom /></AppRecoveryBoundary>);
  expect(screen.getByRole('alert').textContent).toMatch(/Themes, bookmarks and connections are kept/);
  fireEvent.click(screen.getByRole('button', { name: 'Reset layout' }));
  expect(reload).toHaveBeenCalledTimes(1);
  view.forEach((key) => expect(window.localStorage.getItem(key), key).toBeNull());
  kept.forEach((key) => expect(window.localStorage.getItem(key), key).toBe('x'));
  const get = vi.spyOn(desktopClient.settings, 'get').mockResolvedValue({ quickHudPositionJson: '{"x":30,"y":40}' });
  const set = vi.spyOn(desktopClient.settings, 'set').mockResolvedValue({});
  render(<BottomDock transfers={[]} />);
  expect(set).toHaveBeenCalledWith({ quickHudPositionJson: null });
  expect(get).not.toHaveBeenCalled();
  expect(screen.queryByRole('group', { name: 'Transfer speed' })).toBeNull();
});

it('neither Reset Layout clears all of this computer\'s storage any more', () => {
  for (const f of ['components/AppRecoveryBoundary.jsx', 'main.jsx']) {
    const src = readFileSync(join(SRC, f), 'utf8');
    expect(src, f).not.toMatch(/localStorage\.clear\(\)/);
    expect(src, f).toMatch(/clearStoredLayout\(\)/);
  }
});
