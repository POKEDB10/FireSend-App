// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import App from '../App.jsx';
import { createAppClient } from '../client/appClient.js';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../client/appClient.js', () => ({ createAppClient: vi.fn() }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('../components/shell/WorkbenchShell.jsx', async () => {
  const { default: BottomDock } = await vi.importActual('../components/shell/BottomDock.jsx');
  return { default: (props) => <BottomDock {...props} activeDockTab="queue" /> };
});

const row = (n, dir) => ({
  id: `t${n}`, name: `${n}.jpg`, relativePath: `${dir}/${n}.jpg`, batchId: 'b1', batchName: 'photos',
  direction: 'down', status: n ? 'queued' : 'running', size: 10, done: 0, updatedAt: 1,
});
let transfer; let summary; let queue;
beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(900);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  queue = Array.from({ length: 1000 }, (_, n) => row(n, n % 2 ? 'odd' : 'even'));
  summary = {
    live: 9000, liveBytesLeft: 90000, failed: 0,
    folders: [{ batchId: 'b1', files: 10000, doneFiles: 1000, failedFiles: 0, size: 100000, doneBytes: 10000 }],
  };
  transfer = {
    list: vi.fn(async () => queue),
    listCompleted: vi.fn(async () => []),
    queueSummary: vi.fn(async () => summary),
    bulkAction: vi.fn(async () => ({ count: 9000 })),
  };
  createAppClient.mockReturnValue({ settings: { get: async () => ({}) }, presets: { list: async () => [] }, transfer });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

const settle = (ms = 400) => act(() => vi.advanceTimersByTimeAsync(ms));
const start = async () => { await act(async () => { render(<App />); }); await settle(); };
const inFolder = (name) => screen.getByTitle(name).closest('.fs-activity-card');
const press = async (card, label) => {
  await act(async () => { [...card.querySelectorAll('button')].find((b) => b.textContent === label).click(); });
};

it('counts the whole folder and the whole queue, not only the listed files', async () => {
  await start();
  expect(inFolder('photos').textContent).toContain('1,000 of 10,000 files');
  expect(inFolder('photos').textContent).toContain('10%');
  expect(screen.getByRole('tab', { name: 'Queue 9000' })).toBeTruthy();
  expect(screen.getByText(/^8,000 more waiting/)).toBeTruthy();
});

it('a folder action also reaches the files that are not listed', async () => {
  await start();
  await press(inFolder('photos'), 'Cancel');
  expect(transfer.bulkAction).toHaveBeenLastCalledWith('cancel', expect.any(Array), [{ batchId: 'b1', path: '' }]);
  await settle();
  await act(async () => { screen.getByRole('button', { name: 'Expand folder' }).click(); });
  await settle();
  expect(inFolder('photos/odd').textContent).toContain('500 left');
  await press(inFolder('photos/odd'), 'Pause');
  expect(transfer.bulkAction).toHaveBeenLastCalledWith('pause', expect.any(Array), [{ batchId: 'b1', path: 'odd' }]);
});

it('while filtering, a folder action takes only the files that match', async () => {
  await start();
  fireEvent.change(screen.getByPlaceholderText('Filter active transfers...'), { target: { value: '7.jpg' } });
  await settle();
  expect(inFolder('photos').textContent).toContain('100 left');
  await press(inFolder('photos'), 'Cancel');
  const [, ids, folders] = transfer.bulkAction.mock.calls.at(-1);
  expect([ids.length, folders]).toEqual([100, []]);
});

it('works without the totals', async () => {
  transfer.queueSummary = vi.fn(async () => { throw new Error('busy'); });
  queue = queue.slice(0, 4);
  await start();
  expect(inFolder('photos').textContent).toContain('4 left');
  expect(screen.queryByText(/more waiting/)).toBeNull();
});

it('two folders of the same name are two rows, each with its own buttons', async () => {
  const sent = (batchId, to) => ({ ...row(1, 'photos'), id: batchId, relativePath: 'photos/2026/a.jpg', batchId, direction: 'up', remotePath: `${to}/photos/2026/a.jpg` });
  queue = [sent('b1', '/backup1'), sent('b2', '/backup2')];
  await start();
  const second = screen.getByText('photos to /backup2/photos').closest('.fs-activity-card');
  await press(second, 'Cancel');
  expect(transfer.bulkAction.mock.calls.at(-1)).toEqual(['cancel', ['b2'], [{ batchId: 'b2', path: '' }]]);
});
