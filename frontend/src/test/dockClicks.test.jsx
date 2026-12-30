// @vitest-environment jsdom
import { afterAll, afterEach, beforeAll, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';

// jsdom has no layout; give the virtual list a height so its rows render.
const sizes = ['offsetHeight', 'offsetWidth'].map((key) => [key, Object.getOwnPropertyDescriptor(HTMLElement.prototype, key)]);
beforeAll(() => { for (const [key] of sizes) Object.defineProperty(HTMLElement.prototype, key, { configurable: true, get: () => 600 }); });
afterAll(() => { for (const [key, d] of sizes) Object.defineProperty(HTMLElement.prototype, key, d); });
afterEach(() => { cleanup(); });

const row = (id, status, name) => ({ id, status, direction: 'down', name, remotePath: `/${name}`, size: 700, done: 280, speed: status === 'running' ? 46 : 0, etaSecs: 9 });
function setup(props = {}) {
  const cb = { onSetActiveDockTab: vi.fn(), onTransferAction: vi.fn(), onBulkTransferAction: vi.fn(), onClearSelectedCompleted: vi.fn(), onClearAllCompleted: vi.fn(), onClearLogs: vi.fn() };
  const view = (p) => <BottomDock creds={{ profileId: 'p1', sessionId: 's1', host: 'files.example.net' }} transfers={[]} completedTransfers={[]} logEntries={[]} activeDockTab="queue" {...cb} {...p} />;
  const { rerender } = render(view(props));
  return { ...cb, rerender: (p) => rerender(view({ ...props, ...p })) };
}

it('Pause all and Cancel all act on the queue; both are off when nothing runs', () => {
  const { onBulkTransferAction, rerender } = setup();
  expect(screen.getByRole('button', { name: 'Pause all' }).disabled).toBe(true);
  expect(screen.getByRole('button', { name: 'Cancel all' }).disabled).toBe(true);
  rerender({ transfers: [row('t1', 'running', 'backup.tar.gz')] });
  fireEvent.click(screen.getByRole('button', { name: 'Pause all' }));
  fireEvent.click(screen.getByRole('button', { name: 'Cancel all' }));
  expect(onBulkTransferAction.mock.calls).toEqual([['pauseAll'], ['cancelAll']]);
});

it('Resume all shows the paused count and resumes them', () => {
  const { onBulkTransferAction } = setup({ transfers: [row('t1', 'paused', 'a.bin'), row('t2', 'paused', 'b.bin')] });
  fireEvent.click(screen.getByRole('button', { name: 'Resume all (2)' }));
  expect(onBulkTransferAction).toHaveBeenCalledWith('resumeAll');
});

it('Clear queue clears the queue records and is off for an empty queue', () => {
  const { onBulkTransferAction, rerender } = setup();
  expect(screen.getByTitle('Take all transfers off the list').disabled).toBe(true);
  rerender({ transfers: [row('t1', 'queued', 'a.bin')] });
  fireEvent.click(screen.getByTitle('Take all transfers off the list'));
  expect(onBulkTransferAction).toHaveBeenCalledWith('clearAll');
});

it('a running row pauses and cancels that transfer', () => {
  const { onTransferAction } = setup({ transfers: [row('t1', 'running', 'backup.tar.gz')] });
  fireEvent.click(screen.getByTitle('Pause transfer'));
  fireEvent.click(screen.getByTitle('Cancel transfer'));
  expect(onTransferAction.mock.calls).toEqual([['pause', 't1'], ['cancel', 't1']]);
});

it('the queue filter narrows the rows by name', () => {
  setup({ transfers: [row('t1', 'running', 'backup.tar.gz'), row('t2', 'queued', 'photos.zip')] });
  expect(screen.getByText('photos.zip')).toBeTruthy();
  fireEvent.change(screen.getByPlaceholderText('Filter active transfers...'), { target: { value: 'backup' } });
  expect(screen.queryByText('photos.zip')).toBeNull();
  expect(screen.getByText('backup.tar.gz')).toBeTruthy();
});

it('a dock tab asks the app to switch to it', () => {
  const { onSetActiveDockTab } = setup();
  fireEvent.click(screen.getByRole('tab', { name: /Failed/ }));
  expect(onSetActiveDockTab).toHaveBeenCalledWith('failed');
});

it('Failed: Retry all failed and Remove all failed act on the failed list, and a row retries its transfer', () => {
  const { onBulkTransferAction, onTransferAction } = setup({ activeDockTab: 'failed', transfers: [row('t9', 'permanently_failed', 'broken.iso')] });
  fireEvent.click(screen.getByRole('button', { name: 'Retry all failed' }));
  fireEvent.click(screen.getByRole('button', { name: 'Remove all failed' }));
  expect(onBulkTransferAction.mock.calls).toEqual([['retryAllFailed'], ['removeAllFailed']]);
  fireEvent.click(screen.getByTitle('Retry transfer'));
  expect(onTransferAction).toHaveBeenCalledWith('retry', 't9');
});

it('Completed: Clear all calls the app; Clear selected is off with nothing selected', () => {
  const { onClearAllCompleted } = setup({ activeDockTab: 'completed', completedTransfers: [row('c1', 'completed', 'done.txt')] });
  expect(screen.getByRole('button', { name: 'Clear selected' }).disabled).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Clear all' }));
  expect(onClearAllCompleted).toHaveBeenCalledTimes(1);
});

it('Log: Clear shows the entry count and clears them', () => {
  const { onClearLogs } = setup({ activeDockTab: 'log', logEntries: [{ id: 1, message: 'a', level: 'info', ts: 1 }, { id: 2, message: 'b', level: 'info', ts: 2 }] });
  expect(screen.getByText('(2 of 2)')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Clear' }));
  expect(onClearLogs).toHaveBeenCalledTimes(1);
});

it('the status bar hides and shows the dock, and Close snapshots closes the popover', () => {
  setup();
  const bar = screen.getByRole('button', { expanded: true });
  fireEvent.click(bar);
  expect(bar.getAttribute('aria-expanded')).toBe('false');
  expect(screen.queryByRole('tablist', { name: 'Dock' })).toBeNull();
  fireEvent.click(bar);
  fireEvent.click(screen.getByRole('button', { name: 'Snapshots' }));
  expect(screen.getByRole('dialog', { name: 'Queue snapshots' })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Close snapshots' }));
  expect(screen.queryByRole('dialog', { name: 'Queue snapshots' })).toBeNull();
});

it('a new error shows in the status bar for a while, and a click on it opens the Log tab', () => {
  vi.useFakeTimers();
  try {
    const entry = (id, type, message) => ({ id, type, message, when: 1 });
    const old = entry('1', 'error', 'an old one');
    const { onSetActiveDockTab, rerender } = setup({ logEntries: [old] });
    expect(screen.queryByRole('alert')).toBeNull();
    const failed = [old, entry('2', 'error', 'ZIP download failed: permission denied'), entry('3', 'info', 'something else')];
    rerender({ logEntries: failed });
    expect(screen.getByRole('alert').textContent).toBe('ZIP download failed: permission denied');
    act(() => { vi.advanceTimersByTime(10_000); });
    expect(screen.queryByRole('alert')).toBeNull();
    rerender({ logEntries: [...failed, entry('4', 'error', 'Rename failed')] });
    fireEvent.click(screen.getByRole('alert'));
    expect(onSetActiveDockTab).toHaveBeenCalledWith('log');
    expect(screen.queryByRole('alert')).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});
