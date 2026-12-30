// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen } from '@testing-library/react';
import { listen } from '@tauri-apps/api/event';
import App, { isQueueTransfer } from '../App.jsx';
import { createAppClient } from '../client/appClient.js';
import BottomDock from '../components/shell/BottomDock.jsx';
import WorkbenchShell from '../components/shell/WorkbenchShell.jsx';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../client/appClient.js', () => ({ createAppClient: vi.fn() }));
vi.mock('../components/shell/WorkbenchShell.jsx', () => ({ default: vi.fn(() => null) }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));

const running = { id: 'upload-1', name: 'report.csv', direction: 'up', status: 'running', size: 100, done: 40 };
const skipped = {
  ...running,
  status: 'skipped',
  done: running.size,
  error: 'Skipped: /report.csv already exists on the server and was kept.',
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it('excludes skipped transfers from the active queue and shows them in Completed', () => {
  expect(isQueueTransfer(running)).toBe(true);
  expect(isQueueTransfer(skipped)).toBe(false);

  // jsdom has no layout. Give the virtual list dimensions so the row renders.
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  render(
    <BottomDock
      transfers={[skipped]}
      completedTransfers={[skipped]}
      logEntries={[]}
      activeDockTab="completed"
    />,
  );

  expect(screen.getByText('Idle')).toBeTruthy();
  expect(screen.getByRole('tab', { name: 'Queue' })).toBeTruthy();
  expect(screen.getByRole('tab', { name: 'Failed' })).toBeTruthy();
  expect(screen.getByRole('tab', { name: 'Completed 1' })).toBeTruthy();
  expect(screen.getByRole('checkbox', { name: 'Select report.csv' })).toBeTruthy();
  expect(screen.getByText(skipped.error).title).toBe(skipped.error);
  expect(screen.queryByRole('button', { name: /^(Cancel|Retry|Pause)$/ })).toBeNull();
});

it('moves a skipped upload to history and logs it once without refreshing either browser', async () => {
  vi.useFakeTimers();
  createAppClient.mockReturnValue({
    settings: { get: async () => ({}) },
    presets: { list: async () => [] },
    transfer: { list: async () => [running], listCompleted: async () => [] },
  });
  await act(async () => { render(<App />); });
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });

  const shellProps = () => WorkbenchShell.mock.lastCall[0];
  const { localRefreshToken, remoteRefreshToken } = shellProps();
  expect(shellProps().activeCount).toBe(1);
  const [, onCompleted] = listen.mock.calls.find(([event]) => event === 'transfer:completed');
  await act(async () => {
    onCompleted({ payload: skipped });
    onCompleted({ payload: skipped });
    await vi.advanceTimersByTimeAsync(250);
  });

  expect(shellProps().activeCount).toBe(0);
  expect(shellProps().transfers).toEqual([]);
  expect(shellProps().completedTransfers).toEqual([skipped]);
  expect(shellProps().logEntries).toEqual([expect.objectContaining({ message: 'Skipped: report.csv', type: 'info' })]);
  expect(shellProps().remoteRefreshToken).toBe(remoteRefreshToken);
  expect(shellProps().localRefreshToken).toBe(localRefreshToken);
});
