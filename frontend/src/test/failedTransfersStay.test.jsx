// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { listen } from '@tauri-apps/api/event';
import App from '../App.jsx';
import { createAppClient } from '../client/appClient.js';
import { trimMapToMaxByUpdatedAt } from '../utils/trimMap.js';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../client/appClient.js', () => ({ createAppClient: vi.fn() }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
// The real dock with the props the app gives the shell.
const shell = vi.hoisted(() => ({ props: null, tab: 'failed' }));
vi.mock('../components/shell/WorkbenchShell.jsx', async () => {
  const { default: BottomDock } = await vi.importActual('../components/shell/BottomDock.jsx');
  return { default: (props) => { shell.props = props; return <BottomDock {...props} activeDockTab={shell.tab} onBulkTransferAction={props.onBulkTransferAction} />; } };
});

const row = (id, status, more) => ({ id, name: `${id}.csv`, direction: 'up', status, size: 100, done: 40, updatedAt: 1, ...more });
const old = row('old', 'permanently_failed', { error: 'No space left' });
const running = row('busy', 'running');
let queue; let transfer;
beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  queue = [old, running];
  shell.tab = 'failed';
  transfer = {
    list: vi.fn(async () => queue),
    listCompleted: vi.fn(async () => []),
    retry: vi.fn(async () => { queue = [{ ...old, status: 'queued', error: null }]; }),
    remove: vi.fn(async () => { queue = []; }),
  };
  createAppClient.mockReturnValue({ settings: { get: async () => ({}) }, presets: { list: async () => [] }, transfer });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

const settle = (ms = 250) => act(() => vi.advanceTimersByTimeAsync(ms));
const start = async (props) => { await act(async () => { render(<App {...props} />); }); await settle(); };
const send = async (item) => {
  const [, onError] = listen.mock.calls.filter(([event]) => event === 'transfer:error').at(-1);
  await act(async () => onError({ payload: item }));
  await settle();
};
const tab = (name) => screen.getByRole('tab', { name });

it('keeps failed transfers in the Failed tab and out of the queue counts', async () => {
  await start();
  const failed = { ...running, status: 'permanently_failed', error: 'Connection lost' };
  await send(failed);
  await send(failed);
  expect(tab(/^Failed\s?2$/).textContent).toBe('Failed 2');
  expect(tab('Queue')).toBeTruthy();
  expect(shell.props.activeCount).toBe(0);
  expect(screen.getByText('old.csv')).toBeTruthy();
  expect(screen.getByText('Connection lost')).toBeTruthy();
  expect(screen.getByRole('button', { name: 'Retry all failed' }).disabled).toBe(false);
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  expect(shell.props.logEntries.filter(({ message }) => message.startsWith('Failed: busy.csv'))).toHaveLength(1);
});

it('a retry moves it back to the queue, Remove takes it out', async () => {
  queue = [old];
  await start();
  fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
  await settle();
  expect(transfer.retry).toHaveBeenCalledWith('old');
  expect([tab('Queue 1'), tab('Failed')]).toHaveLength(2);
  await send(old);
  fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
  await settle();
  expect([tab('Queue'), tab('Failed')]).toHaveLength(2);
});

it.each([['failed ones only', () => [old], 5], ['a running one too', () => [old, running], 14]])('polls at the pace of the work: %s', async (_name, rows, polls) => {
  queue = rows();
  await start({ creds: { sessionId: 's1', profileId: 'p1' } });
  transfer.list.mockClear();
  await settle(10_000);
  expect(Math.abs(transfer.list.mock.calls.length - polls)).toBeLessThanOrEqual(1);
});

it('a full list drops failed transfers before work that waits', () => {
  const isFailed = (item) => item.status === 'permanently_failed';
  for (const [max, left] of [[3, ['a', 'c', 'd']], [2, ['a', 'c']], [1, ['c']]]) {
    const map = new Map([row('a', 'queued'), row('b', 'permanently_failed', { updatedAt: 5 }), row('c', 'paused', { updatedAt: 2 }), row('d', 'permanently_failed', { updatedAt: 9 })].map((item) => [item.id, item]));
    trimMapToMaxByUpdatedAt(map, max, isFailed);
    expect([...map.keys()]).toEqual(left);
  }
});

it.each([['paused', false], ['permanently_failed', true]])('Clear queue with only a %s transfer: off is %s', async (status, off) => {
  shell.tab = 'queue';
  queue = [row('one', status)];
  await start();
  expect(screen.getByRole('button', { name: 'Clear queue' }).disabled).toBe(off);
});
