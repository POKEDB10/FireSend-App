// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';
import { desktopClient } from '../client/desktopClient.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const creds = { sessionId: 'session-1', username: 'deploy', host: 'files.example.net' };

beforeEach(() => {
  window.localStorage.clear();
  vi.spyOn(desktopClient.settings, 'get').mockResolvedValue({});
  vi.spyOn(desktopClient.settings, 'set').mockResolvedValue({});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('opens twelve pixels above the actual dock and from the right edge', () => {
  render(<BottomDock creds={creds} transfers={[]} />);
  document.querySelector('.fs-status-bar').getBoundingClientRect = () => ({ top: 500 });
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(80);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(220);
  fireEvent.click(screen.getByTitle('Show speed in its own box'));
  expect(JSON.parse(localStorage.getItem('firesend:hud-position-v1'))).toEqual({ x: window.innerWidth - 232, y: 408 });
});

it('keeps a stored position and clamps it to the viewport even after a resize', () => {
  localStorage.setItem('firesend:hud-position-v1', JSON.stringify({ x: 3000, y: -100 }));
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(220);
  render(<BottomDock creds={creds} transfers={[]} />);
  const box = screen.getByRole('group', { name: 'Transfer speed' });
  expect(box.style.getPropertyValue('--speed-x')).toBe(`${window.innerWidth - 220}px`);
  expect(box.style.getPropertyValue('--speed-y')).toBe('0px');
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).toMatch(/\.fs-speed-box\s*\{[^}]*clamp\([^)]*var\(--speed-x\), 100vw - 100%\)[^}]*100vh - 100%/);
});
