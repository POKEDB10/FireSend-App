// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import LocalBrowser from '../components/LocalBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { PREF_DEFAULTS, setPrefs } from '../services/prefs.js';

const client = vi.hoisted(() => {
  const row = (path, name, type = 'file', isHidden = false) => ({ name, path, type, isHidden, size: 1, mtime: 1 });
  return {
    local: {
      list: vi.fn(async () => ({ realPath: 'C:\\', list: [row('C:\\mine.txt', 'mine.txt'), row('C:\\music', 'music', 'dir'), row('C:\\.secret', '.secret', 'file', true)] })),
      delete: vi.fn(async () => ({ notRecyclable: [] })),
      dirSize: vi.fn(async () => ({ size: 5, truncated: false })),
    },
    remote: {
      list: vi.fn(async () => ({ realPath: '/srv', list: [row('/srv/server.txt', 'server.txt'), row('/srv/world', 'world', 'dir'), row('/srv/.env', '.env', 'file', true)] })),
      dirSize: vi.fn(async () => ({ size: 5, truncated: false })),
    },
    transfers: {},
    native: { openPath: vi.fn(async () => {}) },
    transfer: { enqueueDownloadBatch: vi.fn(async () => []) },
    deleteJobs: { start: vi.fn(async () => ({})) },
  };
});
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const props = { onQueueUpload: vi.fn(async () => {}), onOpenFile: vi.fn(), onOpenLocalFile: vi.fn(), onLog: vi.fn(), onDownload: vi.fn() };
beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.clearAllMocks(); setPrefs(PREF_DEFAULTS); localStorage.clear(); });

async function open() {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DialogProvider>
        <div data-testid="local"><LocalBrowser {...props} remoteTargetPath="/srv" uploadEnabled /></div>
        <div data-testid="server"><FileBrowser {...props} sessionId="s1" isConnected profileId="p1" initialPath="/srv" downloadTargetPath="C:/" /></div>
      </DialogProvider>
    </QueryClientProvider>,
  );
  await screen.findByTitle('server.txt');
  await screen.findByTitle('mine.txt');
  return [screen.getByTestId('local'), screen.getByTestId('server')];
}
const rowOf = (name) => screen.getByTitle(name).closest('.fs-file-row');

it('hidden files show in both lists once they are switched on', async () => {
  await open();
  expect(screen.queryByTitle('.env')).toBeNull();
  expect(screen.queryByTitle('.secret')).toBeNull();
  act(() => { setPrefs({ showHidden: true }); });
  expect(screen.getByTitle('.env')).toBeTruthy();
  expect(screen.getByTitle('.secret')).toBeTruthy();
});

it('icons, the row to filter and the row of pinned folders can be left out of both lists', async () => {
  const lists = await open();
  const icons = () => ['server.txt', 'mine.txt'].map((name) => rowOf(name).querySelectorAll('svg').length);
  const bars = () => lists.map((list) => [!list.querySelector('.fs-pane-search').hidden, Boolean(within(list).queryByRole('button', { name: /Pin this folder/ }))]);
  const before = icons();
  expect(bars()).toEqual([[true, true], [true, true]]);
  act(() => { setPrefs({ fileIcons: false, searchRow: false, pinnedRow: false }); });
  expect(icons()).toEqual(before.map((n) => n - 1));
  expect(bars()).toEqual([[false, false], [false, false]]);
});

it('folder sizes are not asked for when they are off', async () => {
  setPrefs({ folderSizes: false });
  await open();
  await act(() => new Promise((resolve) => { setTimeout(resolve, 400); }));
  expect(client.remote.dirSize).not.toHaveBeenCalled();
  expect(client.local.dirSize).not.toHaveBeenCalled();
  act(() => { setPrefs({ folderSizes: true }); });
  await waitFor(() => expect(client.remote.dirSize).toHaveBeenCalled());
  await waitFor(() => expect(client.local.dirSize).toHaveBeenCalled());
});

it('a double-click copies the file to the other side when that is chosen', async () => {
  setPrefs({ doubleClick: 'transfer' });
  await open();
  fireEvent.doubleClick(rowOf('mine.txt'));
  await waitFor(() => expect(props.onQueueUpload).toHaveBeenCalledTimes(1));
  fireEvent.doubleClick(rowOf('server.txt'));
  await waitFor(() => expect(client.transfer.enqueueDownloadBatch).toHaveBeenCalledWith(['/srv/server.txt'], 'C:/', expect.anything()));
  expect(props.onOpenFile).not.toHaveBeenCalled();
});

it('nothing is asked before deleting when that is off', async () => {
  const [local] = await open();
  const remove = () => { fireEvent.pointerDown(rowOf('mine.txt')); fireEvent.click(screen.getByTitle('mine.txt')); fireEvent.keyDown(document.activeElement, { key: 'Delete' }); };
  remove();
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(client.local.delete).not.toHaveBeenCalled();
  act(() => { setPrefs({ askBeforeDelete: false }); });
  remove();
  await waitFor(() => expect(client.local.delete).toHaveBeenCalledTimes(1));
  expect(within(local).queryByRole('dialog')).toBeNull();
});

it('a selected file that is hidden again is neither deleted nor counted', async () => {
  setPrefs({ showHidden: true, askBeforeDelete: false });
  await open();
  fireEvent.pointerDown(rowOf('.secret'));
  fireEvent.click(screen.getByTitle('.secret'));
  fireEvent.click(screen.getByTitle('mine.txt'), { ctrlKey: true });
  act(() => { setPrefs({ showHidden: false }); });
  fireEvent.keyDown(document.activeElement, { key: 'Delete' });
  await waitFor(() => expect(client.local.delete).toHaveBeenCalledTimes(1));
  expect(JSON.stringify(client.local.delete.mock.calls[0])).toContain('mine.txt');
  expect(JSON.stringify(client.local.delete.mock.calls[0])).not.toContain('.secret');
});

it('a filter ends when its row is left out, or files would be missing without a word', async () => {
  await open();
  for (const field of screen.getAllByPlaceholderText('Filter this folder')) fireEvent.change(field, { target: { value: 'no such file' } });
  await waitFor(() => expect(screen.queryByTitle('mine.txt') ?? screen.queryByTitle('server.txt')).toBeNull());
  act(() => { setPrefs({ searchRow: false }); });
  expect(await screen.findByTitle('mine.txt')).toBeTruthy();
  expect(screen.getByTitle('server.txt')).toBeTruthy();
});

it('"select all" selects when a hidden file is still marked', async () => {
  setPrefs({ showHidden: true });
  const [local] = await open();
  fireEvent.click(screen.getByTitle('.secret'));
  fireEvent.click(screen.getByTitle('mine.txt'), { ctrlKey: true });
  act(() => { setPrefs({ showHidden: false }); });
  fireEvent.click(within(local).getByTitle('Select all local files'));
  expect(within(local).getByTitle('Delete 2 selected local item(s)')).toBeTruthy();
});
