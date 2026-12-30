// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const tauri = vi.hoisted(() => ({ invoke: null }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: (...args) => tauri.invoke(...args) }));
const { default: TimelineTab } = await import('../components/shell/TimelineTab.jsx');

// Real shape: types/generated/HistoryRecord.ts inside ApiResponse.
const record = (i, action = 'upload') => ({ id: `h${i}`, profileId: 'p1', action, subject: `/srv/file${i}.txt`, createdAt: 1700000000000 - i });
const page = (from, count, action) => Array.from({ length: count }, (_, i) => record(from + i, action));
beforeEach(() => { tauri.invoke = vi.fn(async () => ({ ok: true, data: page(0, 3) })); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const request = (n) => tauri.invoke.mock.calls[n][1].input;

it('without a profile nothing is loaded and the list says so', () => {
  render(<TimelineTab creds={null} />);
  expect(tauri.invoke).not.toHaveBeenCalled();
  expect(screen.getByText('No operations recorded.')).toBeTruthy();
});

it('loads the first 30 entries of the profile and lists them', async () => {
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('/srv/file0.txt');
  expect(tauri.invoke).toHaveBeenCalledWith('history_list', { input: { profileId: 'p1', limit: 30, offset: 0, eventTypeFilter: null } });
  expect(screen.getByText('/srv/file2.txt')).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
});

it('the event filter loads again with that event type from the start', async () => {
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('/srv/file0.txt');
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: [record(7, 'rename')] });
  fireEvent.change(screen.getByRole('combobox', { name: 'Result' }), { target: { value: 'transfer_failed' } });
  await screen.findByText('/srv/file7.txt');
  expect(request(1)).toEqual({ profileId: 'p1', limit: 30, offset: 0, eventTypeFilter: 'transfer_failed' });
  expect(screen.queryByText('/srv/file0.txt')).toBeNull();
});

it('Load more shows after a full page, asks for the next page and adds it; it goes away after a short page', async () => {
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: page(0, 30) });
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('/srv/file29.txt');
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: page(30, 5) });
  fireEvent.click(screen.getByRole('button', { name: 'Load more' }));
  await screen.findByText('/srv/file34.txt');
  expect(request(1).offset).toBe(30);
  expect(screen.getByText('/srv/file0.txt')).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
});

it('Refresh loads the first page again and replaces the list', async () => {
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('/srv/file0.txt');
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: [record(9)] });
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await screen.findByText('/srv/file9.txt');
  expect(request(1).offset).toBe(0);
  expect(screen.queryByText('/srv/file0.txt')).toBeNull();
});

it('a failed load keeps what is shown and turns Refresh back on', async () => {
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('/srv/file0.txt');
  vi.spyOn(console, 'error').mockImplementation(() => {});
  tauri.invoke.mockRejectedValueOnce(new Error('database is locked'));
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' }).disabled).toBe(false));
  expect(screen.getByText('/srv/file0.txt')).toBeTruthy();
  tauri.invoke.mockResolvedValueOnce({ ok: false, error: 'nope' });
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledTimes(3));
  expect(screen.getByText('/srv/file0.txt')).toBeTruthy();
});

// What app_db.rs stores when a transfer ends.
const transfer = (action, subject) => ({ ...record(1, action), subject: JSON.stringify({ transfer_id: 't1', name: 'a.bin', ...subject }) });

it('a transfer is shown as from, to, size and error, not as raw data', async () => {
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: [
    { ...transfer('transfer_completed', { direction: 'up', local_path: 'C:\\a.bin', remote_path: '/srv/a.bin', size: 2048 }), id: 'h1' },
    { ...transfer('transfer_failed', { direction: 'down', local_path: 'C:\\b.bin', remote_path: '/srv/b.bin', size: 0, error: 'No space left' }), id: 'h2' },
  ] });
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('C:\\a.bin to /srv/a.bin');
  expect(screen.getByText('/srv/b.bin to C:\\b.bin')).toBeTruthy();
  expect(screen.getByText('2.0 KB')).toBeTruthy();
  expect(screen.getByText('No space left')).toBeTruthy();
  expect(document.body.textContent).not.toContain('transfer_id');
});

it('offers only results the app records', () => {
  render(<TimelineTab creds={null} />);
  expect([...screen.getByRole('combobox', { name: 'Result' }).options].map((o) => o.value)).toEqual(['', 'transfer_completed', 'transfer_skipped', 'transfer_failed']);
});

it('a slow answer for the earlier filter does not replace the chosen one', async () => {
  let answerAll;
  tauri.invoke.mockReturnValueOnce(new Promise((resolve) => { answerAll = resolve; }));
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: [record(9)] });
  fireEvent.change(screen.getByRole('combobox', { name: 'Result' }), { target: { value: 'transfer_failed' } });
  await screen.findByText('/srv/file9.txt');
  answerAll({ ok: true, data: page(0, 3) });
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(screen.queryByText('/srv/file0.txt')).toBeNull();
  expect(screen.getByText('/srv/file9.txt')).toBeTruthy();
});

it('a failed first load says so instead of "No operations recorded."', async () => {
  tauri.invoke.mockResolvedValueOnce({ ok: false, error: 'database is locked' });
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  expect((await screen.findByRole('alert')).textContent).toContain('database is locked');
  expect(screen.queryByText('No operations recorded.')).toBeNull();
});

it('Load more does not list a row twice when transfers ended since the first page', async () => {
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: page(0, 30) });
  render(<TimelineTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('/srv/file29.txt');
  tauri.invoke.mockResolvedValueOnce({ ok: true, data: page(28, 5) });
  fireEvent.click(screen.getByRole('button', { name: 'Load more' }));
  await screen.findByText('/srv/file32.txt');
  expect(screen.getAllByText('/srv/file28.txt')).toHaveLength(1);
  expect(screen.getAllByText('/srv/file29.txt')).toHaveLength(1);
});
