// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { invoke } from '@tauri-apps/api/core';
import FileBrowser from '../components/FileBrowser.jsx';
import IntegrityRecheckModal from '../components/IntegrityRecheckModal.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';

const client = vi.hoisted(() => ({ local: {}, remote: { list: vi.fn() }, native: { pickUploadFolder: vi.fn() }, transfer: { enqueueUpload: vi.fn() } }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

// Real shape: ApiResponse<RecheckSummary> (src-tauri/src/recheck.rs, snake_case fields).
const item = (rel, status, local = `/home/me/work/${rel}`) => ({ relative_path: rel, local_path: local, remote_path: `/srv/${rel}`, local_size: 1, remote_size: 1, status, detail: null });
const answer = (items, mode = 'sha256_cryptographic', sampled = 0) => {
  const count = (status) => items.filter((entry) => entry.status === status).length;
  return { ok: true, data: { total_files: items.length, matched_files: count('matched'), mismatched_files: count('mismatch'), missing_files: count('missing_remote'), unverified_files: count('unverified'), verification_mode: mode, sampled_files: sampled, exec_enabled: true, items } };
};
beforeEach(() => {
  client.remote.list.mockResolvedValue({ realPath: '/other', list: [] });
  client.native.pickUploadFolder.mockResolvedValue('/home/me/work');
  client.transfer.enqueueUpload.mockImplementation(async (paths) => paths.map((path) => ({ id: path })));
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });

it('sends each damaged file to its own folder and never one that could not be checked', async () => {
  const onLog = vi.fn();
  invoke.mockResolvedValue(answer([
    item('config.txt', 'mismatch'), item('sub/config.txt', 'missing_remote'), item('sub/b.txt', 'mismatch'), item('locked.txt', 'unverified'),
    item('ok.txt', 'matched'), item('named.txt', 'mismatch', '/home/me/work/other.txt'),
  ]));
  render(
    <QueryClientProvider client={new QueryClient()}><DialogProvider>
      <FileBrowser sessionId="s1" profileId="p1" isConnected initialPath="/other" onLog={onLog} />
    </DialogProvider></QueryClientProvider>,
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Recheck Integrity' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Upload 4 damaged files again' }));
  await waitFor(() => expect(client.transfer.enqueueUpload).toHaveBeenCalledTimes(2));
  expect(client.transfer.enqueueUpload.mock.calls).toEqual([
    [['/home/me/work/config.txt'], '/srv', { profileId: 'p1' }],
    [['/home/me/work/sub/config.txt', '/home/me/work/sub/b.txt'], '/srv/sub', { profileId: 'p1' }],
  ]);
  expect(onLog.mock.calls.some(([message]) => message.includes('other.txt'))).toBe(true);
});

it('stops the repair when the connection changes', async () => {
  const onLog = vi.fn();
  let queued;
  client.transfer.enqueueUpload.mockImplementationOnce(() => new Promise((resolve) => { queued = resolve; }));
  invoke.mockResolvedValue(answer([item('a.txt', 'mismatch'), item('sub/b.txt', 'mismatch')]));
  const view = render(
    <QueryClientProvider client={new QueryClient()}><DialogProvider>
      <FileBrowser sessionId="s1" profileId="p1" isConnected initialPath="/other" onLog={onLog} />
    </DialogProvider></QueryClientProvider>,
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Recheck Integrity' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Upload 2 damaged files again' }));
  await waitFor(() => expect(client.transfer.enqueueUpload).toHaveBeenCalledOnce());
  view.unmount(); // the app shows another server: its list is a new one
  await act(async () => queued([{ id: 'a' }]));
  expect(client.transfer.enqueueUpload).toHaveBeenCalledOnce();
  expect(onLog.mock.calls.some(([message]) => message.includes('not repaired'))).toBe(true);
});

it('cannot be started for two selected files, which it would take for the whole folder', async () => {
  client.remote.list.mockResolvedValue({ realPath: '/other', list: ['a.txt', 'b.txt'].map((name) => ({ name, type: 'f', size: 1, mtime: 1 })) });
  render(
    <QueryClientProvider client={new QueryClient()}><DialogProvider>
      <FileBrowser sessionId="s1" profileId="p1" isConnected initialPath="/other" onLog={() => {}} />
    </DialogProvider></QueryClientProvider>,
  );
  const all = await screen.findByRole('checkbox', { name: 'Select all server files' });
  await screen.findByText('Server: 2 items');
  const start = screen.getByRole('button', { name: 'Recheck Integrity' });
  expect(start.disabled).toBe(false);
  fireEvent.click(all);
  await screen.findByText('2 of 2 selected');
  expect(start.disabled).toBe(true);
});

const modal = (props) => <IntegrityRecheckModal open onClose={() => {}} onRepairFiles={() => {}} profileId="p1" localPath="/home/me/work" remotePath="/srv" {...props} />;

it.each([
  [[item('a', 'matched')], 'sha256_cryptographic', 0, 'The file is identical.'],
  [[item('a', 'matched'), item('b', 'matched')], 'content', 0, 'All 2 files are identical.'],
  [[item('a', 'matched')], 'content', 1, 'No damaged files found.'],
  [[item('a', 'matched'), item('b', 'unverified')], 'sha256_cryptographic', 0, 'No damaged files found; 1 could not be checked.'],
])('claims only what was checked (%#)', async (items, mode, sampled, words) => {
  invoke.mockResolvedValue(answer(items, mode, sampled));
  render(modal());
  await screen.findByText(words);
  expect(screen.queryByRole('button', { name: /damaged files? again/ })).toBeNull();
  expect(screen.queryAllByText(/identical/i).length > 0).toBe(sampled === 0 && items.every((entry) => entry.status === 'matched'));
});

it('compares large files in full when asked, and stops the work when closed', async () => {
  invoke.mockResolvedValue(answer([item('a', 'matched')], 'content', 1));
  const view = render(modal());
  fireEvent.click(await screen.findByRole('button', { name: 'Compare every byte' }));
  await waitFor(() => expect(invoke.mock.calls.filter(([name]) => name === 'transfer_recheck_integrity').map(([, args]) => args.input.every_byte)).toEqual([false, true]));
  expect(invoke.mock.calls.some(([name]) => name === 'transfer_recheck_stop')).toBe(false);
  view.unmount();
  expect(invoke).toHaveBeenCalledWith('transfer_recheck_stop');
});

it('lists files that could not be checked in their own tab', async () => {
  invoke.mockResolvedValue(answer([item('a', 'matched'), item('b', 'unverified')]));
  render(modal());
  expect((await screen.findByText('b')).parentElement.textContent).toContain('Not checked');
  fireEvent.click(screen.getByRole('tab', { name: 'Not checked (1)' }));
  expect(screen.queryByText('a')).toBeNull();
  expect(screen.getByRole('tab', { name: 'Damaged (0)' })).toBeTruthy();
});

it('ignores the late answer of a run that was closed', async () => {
  const waiting = [];
  invoke.mockImplementation((name) => (name === 'transfer_recheck_stop' ? Promise.resolve() : new Promise((resolve) => { waiting.push(resolve); })));
  const view = render(modal());
  view.rerender(modal({ open: false }));
  view.rerender(modal({ remotePath: '/new' }));
  await act(async () => waiting[1](answer([item('new.txt', 'matched')])));
  await act(async () => waiting[0](answer([item('old.txt', 'mismatch')])));
  expect(screen.getByText('new.txt')).toBeTruthy();
  expect(screen.queryByText('old.txt')).toBeNull();
});
