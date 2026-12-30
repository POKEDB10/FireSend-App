// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('Show the tour sends the event the app listens for', () => {
  render(<AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} />);
  expect(screen.queryByText(/Get Tour/)).toBeNull();
  expect(screen.queryByText(/Guided Tour/i)).toBeNull();
  expect(screen.queryByText(/product tour/i)).toBeNull();
  const open = vi.fn();
  window.addEventListener('firesend:tour', open, { once: true });
  fireEvent.click(screen.getByRole('button', { name: 'Show the tour' }));
  expect(open).toHaveBeenCalledTimes(1);
  expect(readFileSync(join(SRC, 'App.jsx'), 'utf8')).toContain("window.addEventListener('firesend:tour', openTour)");
  expect(screen.getByRole('button', { name: 'Save backup...' })).toBeTruthy();
  expect(screen.getByRole('button', { name: 'Factory reset...' })).toBeTruthy();
});

it('no source dispatches the obsolete tour event or draws the sparkles icon', () => {
  const src = readFileSync(join(SRC, 'pages/settings/settingsActions.jsx'), 'utf8');
  expect(src).not.toMatch(/start-guided-tour/);
  expect(src).not.toMatch(/sparkles/);
  const iconTest = readFileSync(join(SRC, 'test/appIcon.test.jsx'), 'utf8');
  expect(iconTest).not.toMatch(/FALLBACK_EXCEPTION|sparkles/);
});
