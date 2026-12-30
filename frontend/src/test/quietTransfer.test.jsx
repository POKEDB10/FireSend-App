// @vitest-environment jsdom
import { act, cleanup, render } from '@testing-library/react';
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import BottomDock from '../components/shell/BottomDock.jsx';

// jsdom has no layout; give the virtual list a height so its rows render.
const sizes = ['offsetHeight', 'offsetWidth'].map((key) => [key, Object.getOwnPropertyDescriptor(HTMLElement.prototype, key)]);
beforeAll(() => {
  for (const [key] of sizes) Object.defineProperty(HTMLElement.prototype, key, { configurable: true, get: () => 600 });
});
afterAll(() => {
  for (const [key, descriptor] of sizes) Object.defineProperty(HTMLElement.prototype, key, descriptor);
});
beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const dock = (done, more) => (
  <BottomDock
    creds={{ profileId: 'p1', sessionId: 's1', host: 'files.example.net' }}
    transfers={[{ id: 't1', status: 'running', direction: 'down', name: 'd.zip', remotePath: '/d.zip', size: 9_000_000, done, speed: 2_000_000, etaSecs: 9, ...more }]}
    completedTransfers={[]} logEntries={[]} activeDockTab="queue"
    onSetActiveDockTab={vi.fn()} onTransferAction={vi.fn()} onBulkTransferAction={vi.fn()}
  />
);
const wait = (ms) => act(() => vi.advanceTimersByTime(ms));

it('a transfer that stands still shows no speed and no time left, and shows them again when it goes on', () => {
  const { container, rerender } = render(dock(1_000_000));
  const text = (name) => container.querySelector(name).textContent;
  expect(text('.fs-meta-status')).toBe('2.0 MB/s');
  wait(4000);
  expect(text('.fs-meta-status')).toBe('2.0 MB/s');
  wait(3000);
  expect(text('.fs-meta-status')).toBe('No answer');
  expect(text('.fs-transfer-eta')).toBe('');
  expect(text('.fs-status-bar')).not.toContain('left');
  rerender(dock(3_000_000));
  wait(1100);
  expect(text('.fs-meta-status')).toBe('2.0 MB/s');
  expect(text('.fs-transfer-eta')).toBe('9 s left');
});

it('a low speed limit makes long steps, which are no silence', () => {
  const { container, rerender } = render(dock(1_000_000));
  for (let step = 1; step < 4; step += 1) {
    wait(4900 + step * 3000);
    rerender(dock(1_000_000 + step * 1000));
  }
  wait(12_000);
  expect(container.querySelector('.fs-meta-status').textContent).toBe('2.0 MB/s');
});

it('a file whose bytes are all there is being checked, not waited for', () => {
  const { container } = render(dock(9_000_000, { speed: 0 }));
  wait(20_000);
  expect(container.querySelector('.fs-meta-status').textContent).toBe('Running');
});
