// @vitest-environment jsdom
import { afterAll, afterEach, beforeAll, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';
import { completedLogEntry } from '../utils/transferLog.js';

// jsdom has no layout; give the virtual list a height so its rows render.
const sizes = ['offsetHeight', 'offsetWidth'].map((key) => [key, Object.getOwnPropertyDescriptor(HTMLElement.prototype, key)]);
beforeAll(() => {
  for (const [key] of sizes) Object.defineProperty(HTMLElement.prototype, key, { configurable: true, get: () => 600 });
});
afterAll(() => {
  for (const [key, descriptor] of sizes) Object.defineProperty(HTMLElement.prototype, key, descriptor);
});
afterEach(cleanup);

const skipNote = 'Skipped 1 special file: app.sock.';
const unverifiedNote = 'SHA-256 unverified (size matched): this connection runs no commands';

it.each([
  [skipNote, 'Completed: d.zip (Skipped 1 special file: app.sock.)', 'warn'],
  [undefined, 'Completed: d.zip', 'ok'],
  [unverifiedNote, `Completed: d.zip (${unverifiedNote})`, 'warn'],
])('logs a completed transfer with message %s', (note, message, type) => {
  expect(completedLogEntry('d.zip', note)).toEqual({ message, type });
});

it('119.5 seconds are 2 minutes, not "1m 60s"', () => {
  const row = { id: 't1', status: 'running', direction: 'down', name: 'd.zip', remotePath: '/d.zip', size: 700, done: 280, speed: 46, etaSecs: 119.5 };
  const { container } = render(
    <BottomDock creds={{ profileId: 'p1', sessionId: 's1', host: 'files.example.net' }} transfers={[row]} completedTransfers={[]} logEntries={[]}
      activeDockTab="queue" onSetActiveDockTab={vi.fn()} onTransferAction={vi.fn()} onBulkTransferAction={vi.fn()} />,
  );
  expect(container.querySelector('.fs-transfer-eta').textContent).toBe('2 min 0 s left');
});

it.each([
  ['completed', 'completed', skipNote, 'fs-dim'],
  ['failed', 'permanently_failed', 'Connection lost', 'fs-danger fs-meta-error'],
])('styles the transfer message in the %s dock tab', (tab, status, error, className) => {
  const row = { id: 't1', status, error, direction: 'down', name: 'd.zip', remotePath: '/d.zip', size: 700, done: 280, speed: 0, etaSecs: 9 };
  render(
    <BottomDock
      creds={{ profileId: 'p1', sessionId: 's1', host: 'files.example.net' }}
      transfers={tab === 'failed' ? [row] : []}
      completedTransfers={tab === 'completed' ? [row] : []}
      logEntries={[]}
      activeDockTab={tab}
      onSetActiveDockTab={vi.fn()}
      onTransferAction={vi.fn()}
      onBulkTransferAction={vi.fn()}
      onClearSelectedCompleted={vi.fn()}
      onClearAllCompleted={vi.fn()}
      onClearLogs={vi.fn()}
    />,
  );
  const note = screen.getByText(error);
  expect(note.className).toBe(className);
  expect(note.title).toBe(error);
});
