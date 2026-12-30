// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';

vi.mock('../client/desktopClient.js', () => ({ desktopClient: { settings: { get: async () => ({}), set: async () => ({}) } } }));
beforeEach(() => vi.useFakeTimers());
afterEach(() => { cleanup(); localStorage.clear(); vi.useRealTimers(); });

it('the speed graph moves while the speed changes several times a second', async () => {
  const view = (speed) => <BottomDock transfers={[{ id: 't', name: 'f', status: 'running', direction: 'up', size: 9e9, done: 1, speed }]} />;
  const { container, rerender } = render(view(5e6));
  const points = () => container.querySelector('.fs-speed-graph polyline').getAttribute('points').split(' ');
  const before = points();
  expect(before).toHaveLength(24);
  for (let i = 1; i <= 30; i += 1) {
    await act(async () => vi.advanceTimersByTimeAsync(100));
    rerender(view(5e6 + i));
  }
  const sampled = points();
  expect(sampled.slice(0, 21)).toEqual(before.slice(0, 21));
  expect(sampled.slice(21).every((p) => !p.endsWith(',15'))).toBe(true);
  fireEvent.click(screen.getByTitle('Show speed in its own box'));
  expect(points()).toEqual(sampled);
  expect(container.querySelectorAll('.fs-speed-graph')).toHaveLength(1);
  fireEvent.click(screen.getByTitle('Put back into the status bar'));
  expect(points()).toEqual(sampled);
});
