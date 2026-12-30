// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import LocalBrowser from '../components/LocalBrowser.jsx';
import FileBrowser from '../components/FileBrowser.jsx';
import BatchRenameModal from '../components/BatchRenameModal.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { useConnectionStore } from '../stores/connectionStore.js';

const client = vi.hoisted(() => ({
  local: { dirSize: async () => ({ size: 0 }), list: vi.fn(), delete: vi.fn(), rename: vi.fn() },
  remote: { list: vi.fn(), rename: vi.fn() },
  deleteJobs: { enqueue: vi.fn() },
  native: {},
  transfers: {},
}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

beforeEach(() => {
  client.local.delete.mockImplementation(async (paths) => ({ deleted: paths, failed: [], notRecyclable: [] }));
  // Give virtualized rows a viewport in jsdom.
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

async function deleteRow(name) {
  fireEvent.click((await screen.findByTitle(name)).closest('.fs-file-row'));
  fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));
}

it('deletes the file in B after navigating from A with identical listing metadata', async () => {
  const onPathChange = vi.fn();
  client.local.list.mockImplementation(async (path) => {
    const realPath = path || 'C:\\A';
    return { realPath, list: [
      { name: 'B', path: realPath + '\\B', type: 'dir', size: 0, mtime: 1 },
      { name: 'report', path: realPath + '\\report', type: 'file', size: 12, mtime: 1 },
    ] };
  });
  render(<DialogProvider><LocalBrowser onPathChange={onPathChange} /></DialogProvider>);
  fireEvent.doubleClick((await screen.findByTitle('B')).closest('.fs-file-row'));
  await waitFor(() => expect(onPathChange).toHaveBeenCalledWith('C:\\A\\B'));
  await deleteRow('report');
  await waitFor(() => expect(client.local.delete).toHaveBeenCalled());
  expect(client.local.delete.mock.calls).toEqual([[['C:\\A\\B\\report'], false]]);
});

it.each([['Delete for good', true], ['Keep', false]])('asks before it deletes what the Recycle Bin cannot take: %s', async (answer, deletes) => {
  client.local.list.mockResolvedValue({ realPath: 'E:\\', list: [{ name: 'report', path: 'E:\\report', type: 'file', size: 12, mtime: 1 }] });
  client.local.delete.mockResolvedValueOnce({ deleted: [], failed: [], notRecyclable: [{ path: 'E:\\report', error: 'this drive has no Recycle Bin' }] });
  render(<DialogProvider><LocalBrowser /></DialogProvider>);
  await deleteRow('report');
  expect(await screen.findByText(/report cannot go to the Recycle Bin: this drive has no Recycle Bin\. Delete for good\? This cannot be undone\./)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: answer }));
  await waitFor(() => expect(client.local.list.mock.calls.length).toBeGreaterThan(1));
  expect(client.local.delete.mock.calls.slice(1)).toEqual(deletes ? [[['E:\\report'], true]] : []);
});

it.each(['local', 'remote'])('batch renames a nested %s search result in its own folder', async (side) => {
  const onClose = vi.fn();
  const files = [{ name: 'old.txt', path: '/work/nested/old.txt' }];
  render(<BatchRenameModal isOpen isRemote={side === 'remote'} parentPath="/work" files={files} onClose={onClose} />);
  fireEvent.change(screen.getByPlaceholderText('e.g. old_text'), { target: { value: 'old' } });
  fireEvent.change(screen.getByPlaceholderText('e.g. new_text'), { target: { value: 'new' } });
  fireEvent.click(screen.getByRole('button', { name: 'Rename 1 file' }));
  await waitFor(() => expect(onClose).toHaveBeenCalled());
  expect(client[side].rename.mock.calls).toEqual(side === 'remote'
    ? [['/work/nested', 'old.txt', 'new.txt']]
    : [['/work/nested/old.txt', 'new.txt']]);
});

it('preserves the trailing space in the path queued for remote deletion', async () => {
  useConnectionStore.setState({ activeProfile: { id: 'p1' } });
  client.remote.list.mockResolvedValue({
    realPath: '/srv', list: [{ name: 'report ', path: '/srv/report ', type: 'file', size: 12, mtime: 1 }],
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DialogProvider><FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv" /></DialogProvider>
    </QueryClientProvider>,
  );
  await deleteRow('report');
  await waitFor(() => expect(client.deleteJobs.enqueue).toHaveBeenCalled());
  expect(client.deleteJobs.enqueue.mock.calls).toEqual([[['/srv/report '], 'p1']]);
});
