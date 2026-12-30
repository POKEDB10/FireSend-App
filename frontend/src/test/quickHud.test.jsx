// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';
import { desktopClient } from '../client/desktopClient.js';

const creds = { sessionId: 'session-1', username: 'deploy', host: 'files.example.net' };
const running = [{
  id: 't1', status: 'running', direction: 'down', name: 'backup.tar.gz', speed: 4 * 1024 * 1024,
  done: 100 * 1024 * 1024, size: 400 * 1024 * 1024,
}];

beforeEach(() => {
  window.localStorage.clear();
  vi.spyOn(desktopClient.settings, 'get').mockResolvedValue({});
  vi.spyOn(desktopClient.settings, 'set').mockResolvedValue({});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('keeps the speed in the bar until requested, with real values and no invented data', () => {
  render(<BottomDock creds={creds} transfers={running} />);
  const bar = screen.getByRole('button', { expanded: true });
  expect(screen.queryByRole('group', { name: 'Transfer speed' })).toBeNull();
  expect(bar.textContent).toContain('Download 4.2 MB/s');
  expect(bar.textContent).not.toContain('Mbps');
  expect(screen.getByTitle('Download 4.2 MB/s')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Show speed in its own box' }));
  const box = screen.getByRole('group', { name: 'Transfer speed' });
  expect(bar.getAttribute('aria-expanded')).toBe('true');
  expect(bar.textContent).not.toContain('MB/s');
  expect(box.textContent).toContain('Download 4.2 MB/s');
  expect(box.textContent).toContain('Upload 0 B/s');
  expect(box.textContent).toContain('backup.tar.gz');
  expect(box.textContent).toContain('25%');
  expect(box.textContent).toContain('1 min 15 s left');
  expect(box.textContent).not.toMatch(/ISP|RTT|Frankfurt|Pipelined|Slots|64KB|245M|Peak|deploy@|active|queue|HUD/i);
});

it('moves by ten pixels with the keyboard, persists and docks without collapsing the drawer', () => {
  render(<BottomDock creds={creds} transfers={running} />);
  fireEvent.click(screen.getByTitle('Show speed in its own box'));
  const box = screen.getByRole('group', { name: 'Transfer speed' });
  expect(document.activeElement).toBe(box);
  const key = 'firesend:hud-position-v1';
  const before = JSON.parse(localStorage.getItem(key));
  box.getBoundingClientRect = () => ({ left: before.x, top: before.y });
  fireEvent.keyDown(box, { key: 'ArrowLeft' });
  const moved = JSON.stringify({ x: before.x - 10, y: before.y });
  expect(localStorage.getItem(key)).toBe(moved);
  expect(desktopClient.settings.set).toHaveBeenLastCalledWith({ quickHudPositionJson: moved });
  fireEvent.click(screen.getByRole('button', { name: 'Put back into the status bar' }));
  expect(localStorage.getItem(key)).toBeNull();
  expect(desktopClient.settings.set).toHaveBeenLastCalledWith({ quickHudPositionJson: null });
  expect(screen.queryByRole('group', { name: 'Transfer speed' })).toBeNull();
  expect(screen.getByRole('button', { expanded: true }).textContent).toContain('Download 4.2 MB/s');
});

it('restores a desktop-only position and saves a drag on release', async () => {
  desktopClient.settings.get.mockResolvedValue({ quickHudPositionJson: '{"x":75,"y":60}' });
  render(<BottomDock creds={creds} transfers={[]} />);
  const box = await screen.findByRole('group', { name: 'Transfer speed' });
  expect(box.style.getPropertyValue('--speed-x')).toBe('75px');
  box.setPointerCapture = vi.fn();
  box.getBoundingClientRect = () => ({ left: 75, top: 60 });
  fireEvent.pointerDown(box, { button: 0, pointerId: 1, clientX: 80, clientY: 70 });
  fireEvent.pointerMove(box, { pointerId: 1, clientX: 110, clientY: 120 });
  expect(desktopClient.settings.set).not.toHaveBeenCalled();
  fireEvent.pointerUp(box, { pointerId: 1 });
  expect(desktopClient.settings.set).toHaveBeenCalledWith({ quickHudPositionJson: '{"x":105,"y":110}' });
});

it('ignores a late settings response after docking', async () => {
  let resolve;
  desktopClient.settings.get.mockReturnValue(new Promise((done) => { resolve = done; }));
  render(<BottomDock transfers={running} />);
  fireEvent.click(screen.getByTitle('Show speed in its own box'));
  fireEvent.click(screen.getByTitle('Put back into the status bar'));
  await act(async () => resolve({ quickHudPositionJson: '{"x":40,"y":80}' }));
  expect(screen.queryByRole('group', { name: 'Transfer speed' })).toBeNull();
});
