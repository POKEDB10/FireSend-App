// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, render } from '@testing-library/react';
import { listen } from '@tauri-apps/api/event';
import App from '../App.jsx';
import { createAppClient } from '../client/appClient.js';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../client/appClient.js', () => ({ createAppClient: vi.fn() }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
let shown;
let renders;
vi.mock('../components/shell/WorkbenchShell.jsx', () => ({ default: (props) => { shown = props; renders += 1; return null; } }));

const item = (id, status, updatedAt = 1) => ({ id, name: id, direction: 'down', status, size: 10, done: status === 'completed' ? 10 : 0, updatedAt });
let live; let finished; let transfer; let saved;
beforeEach(() => {
  vi.useFakeTimers();
  renders = 0;
  live = [];
  saved = [];
  finished = [item('old', 'completed')];
  transfer = {
    list: vi.fn(async () => live),
    listCompleted: vi.fn(async () => finished),
    queueSummary: vi.fn(async () => ({ live: live.length, liveBytesLeft: 0, failed: 0, folders: [], finished: finished.map((t) => t.id).join() })),
  };
  createAppClient.mockReturnValue({ settings: { get: async () => ({}) }, presets: { list: async () => structuredClone(saved) }, transfer });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

const wait = (ms) => act(() => vi.advanceTimersByTimeAsync(ms));
const start = async () => { await act(async () => { render(<App />); }); await wait(4000); };
const send = (rows) => act(async () => {
  listen.mock.calls.filter(([name]) => name === 'desktop:transfer-progress-batch').at(-1)[1]({ payload: rows });
});
const names = (rows) => rows.map((t) => t.id);

it('an idle app does not read or draw the finished list again and again', async () => {
  await start();
  const [reads, polls, before] = [transfer.listCompleted.mock.calls.length, transfer.list.mock.calls.length, renders];
  await wait(60_000);
  expect(transfer.list.mock.calls.length).toBeGreaterThan(polls + 10);
  expect(transfer.listCompleted.mock.calls.length).toBe(reads);
  expect(renders).toBe(before);
});

it('what finished without an event still appears with the next poll', async () => {
  await start();
  finished = [item('new', 'completed', 2), ...finished];
  await wait(4000);
  expect(names(shown.completedTransfers)).toEqual(['new', 'old']);
});

it('while files move the list is read at most every five seconds, and a finished file is never shown as running', async () => {
  live = [item('a', 'running'), item('b', 'running')];
  await start();
  const reads = transfer.listCompleted.mock.calls.length;
  // The event is newer than the list the backend read a moment before.
  finished = [item('a', 'completed', 5), ...finished];
  await send([item('a', 'completed', 5)]);
  await wait(3300);
  expect(names(shown.transfers)).toEqual(['b']);
  expect(names(shown.completedTransfers).sort()).toEqual(['a', 'old']);
  for (let n = 0; n < 20; n += 1) {
    finished = [item(`f${n}`, 'completed', 10 + n), ...finished];
    await wait(1000);
  }
  expect(transfer.listCompleted.mock.calls.length - reads).toBeLessThanOrEqual(5);
  expect(names(shown.completedTransfers)).toContain('f10');
});

it('a finished file that starts again leaves the finished list', async () => {
  await start();
  live = [item('old', 'running', 9), item('x', 'running', 9)];
  await wait(4000);
  expect([names(shown.transfers), names(shown.completedTransfers)]).toEqual([['old', 'x'], []]);
});

it('a server saved by the command line shows up when the window gets the focus, and an unchanged list stays the same', async () => {
  const focus = () => act(async () => { window.dispatchEvent(new Event('focus')); });
  await start();
  saved = [{ id: 'web', name: 'web' }];
  await focus();
  const { profiles } = shown;
  expect(names(profiles)).toEqual(['web']);
  await focus();
  expect(shown.profiles).toBe(profiles);
});
