// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: (opts) => ({
    getTotalSize: () => (opts?.count || 0) * 38,
    getVirtualItems: () => Array.from({ length: Math.min(opts?.count || 0, 25) }, (_, i) => ({ index: i, key: i, size: 38, start: i * 38 })),
  }),
}));
const { desktopClient } = await import('../client/desktopClient.js');
const { activityLogger } = await import('../services/activityLogger.js');
const { DialogProvider } = await import('../dialogs/DialogProvider.jsx');
const { default: ActivityTab } = await import('../components/shell/ActivityTab.jsx');

// Real shape: types/generated/ActivityLogEntry.ts, as activity_log_list returns it after the desktopClient unwrap.
const saved = (id, category, subject) => ({ id, category, action: 'action', subject, details: null, profileId: 'p1', status: 'ok', createdAt: 1700000000000 + Number(id) });
let record;
beforeEach(() => {
  activityLogger.remove(() => true);
  record = vi.spyOn(desktopClient.activityLog, 'record').mockResolvedValue(undefined);
  vi.spyOn(desktopClient.activityLog, 'list').mockResolvedValue([saved('1', 'transfer', 'video.mp4'), saved('2', 'connection', 'prod.example.test')]);
  // Real shape: activity_log_clear returns ApiResponse<usize>; the client unwraps it to the deleted count.
  vi.spyOn(desktopClient.activityLog, 'clear').mockResolvedValue(1);
});
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

const show = (creds = { profileId: 'p1' }) => render(<DialogProvider><ActivityTab creds={creds} /></DialogProvider>);
const clearButton = () => screen.getByRole('button', { name: 'Clear' });

it('remove drops the matching entries from the list and from the batch not saved yet', () => {
  vi.useFakeTimers();
  activityLogger.log({ category: 'transfer', subject: 'gone.bin', profileId: 'p1' });
  activityLogger.log({ category: 'terminal', subject: 'kept.sh', profileId: 'p1' });
  activityLogger.remove((entry) => entry.category === 'transfer');
  expect(activityLogger.getSnapshot().map((entry) => entry.subject)).toEqual(['kept.sh']);
  vi.advanceTimersByTime(200);
  expect(record.mock.calls.map(([entries]) => entries.map((entry) => entry.subject))).toEqual([['kept.sh']]);
});

it('persists new activity after remove empties the pending batch', () => {
  vi.useFakeTimers();
  activityLogger.log({ subject: 'removed' });
  activityLogger.remove(() => true);
  vi.advanceTimersByTime(200);
  expect(record).not.toHaveBeenCalled();

  const entry = activityLogger.log({ subject: 'new activity' });
  vi.advanceTimersByTime(200);
  expect(record).toHaveBeenCalledExactlyOnceWith([entry]);
});

it('many files that finish together are saved with one call', () => {
  vi.useFakeTimers();
  for (let n = 0; n < 200; n += 1) activityLogger.log({ category: 'transfer', subject: `f${n}` });
  vi.advanceTimersByTime(200);
  expect(record).toHaveBeenCalledTimes(1);
  expect(record.mock.calls[0][0]).toHaveLength(200);
});

it('with a category chosen, Clear asks first, then deletes only that category for this connection', async () => {
  activityLogger.log({ category: 'transfer', subject: 'other-server.bin', profileId: 'p2' });
  show();
  await screen.findByText('video.mp4');
  const kind = screen.getByRole('combobox', { name: 'Kind' });
  fireEvent.change(kind, { target: { value: screen.getByRole('option', { name: 'Transfers' }).value } });
  fireEvent.click(clearButton());
  const dialog = await screen.findByRole('dialog');
  expect(dialog.textContent).toContain('Deletes the saved Transfers activity for this connection. This cannot be undone.');
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(desktopClient.activityLog.clear).not.toHaveBeenCalled();
  fireEvent.click(clearButton());
  await screen.findByRole('dialog');
  fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
  await waitFor(() => expect(screen.queryByText('video.mp4')).toBeNull());
  expect(desktopClient.activityLog.clear).toHaveBeenCalledWith({ profileId: 'p1', category: 'transfer' });
  expect(screen.getByText('other-server.bin')).toBeTruthy();
  fireEvent.change(kind, { target: { value: screen.getByRole('option', { name: 'All kinds' }).value } });
  expect(screen.getByText('prod.example.test')).toBeTruthy();
});

it('a failed clear keeps every entry and says why', async () => {
  desktopClient.activityLog.clear.mockRejectedValue(new Error('database is locked'));
  show();
  await screen.findByText('video.mp4');
  fireEvent.click(clearButton());
  const dialog = await screen.findByRole('dialog');
  expect(dialog.textContent).toContain('Deletes all saved activity for this connection.');
  fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
  expect((await screen.findByRole('alert')).textContent).toBe('Could not clear the activity log: database is locked');
  expect(screen.getByText('video.mp4')).toBeTruthy();
  expect(screen.getByText('prod.example.test')).toBeTruthy();
});

it('Clear waits while a search or status filter is on, because it deletes by category', async () => {
  show();
  await screen.findByText('video.mp4');
  fireEvent.change(screen.getByPlaceholderText('Search actions, paths, details...'), { target: { value: 'video' } });
  expect(clearButton().disabled).toBe(true);
  expect(clearButton().title).toBe('Clear the search and status filter first: Clear deletes by category');
  fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
  expect(clearButton().disabled).toBe(false);
  fireEvent.change(screen.getByTitle('Filter by status'), { target: { value: 'error' } });
  expect(clearButton().disabled).toBe(true);
});

it('with no connection open, Clear deletes for every connection and empties the list', async () => {
  activityLogger.log({ category: 'terminal', subject: 'ls -la', profileId: null });
  show(null);
  await screen.findByText('video.mp4');
  fireEvent.click(clearButton());
  const dialog = await screen.findByRole('dialog');
  expect(dialog.textContent).toContain('Deletes all saved activity for every connection.');
  fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
  await screen.findByText('No activity logs match the selected filter.');
  expect(desktopClient.activityLog.clear).toHaveBeenCalledWith({ profileId: null, category: null });
});

it('activity logged while the clear is in flight stays in view', async () => {
  let finish;
  desktopClient.activityLog.clear.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
  show();
  await screen.findByText('video.mp4');
  fireEvent.click(clearButton());
  await screen.findByRole('dialog');
  fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
  await waitFor(() => expect(desktopClient.activityLog.clear).toHaveBeenCalled());
  act(() => { activityLogger.log({ category: 'transfer', subject: 'late.bin', profileId: 'p1' }); });
  await act(async () => { finish(2); });
  await waitFor(() => expect(screen.queryByText('video.mp4')).toBeNull());
  expect(screen.getByText('late.bin')).toBeTruthy();
});
