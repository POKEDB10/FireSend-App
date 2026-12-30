// @vitest-environment jsdom
// Round 87: what a list, a tab or a queue row shows is what its buttons act on.
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import RemotePane from '../components/shell/RemotePane.jsx';
import { LayoutProvider } from '../stores/layoutStore.jsx';
import LocalBrowser from '../components/LocalBrowser.jsx';
import useEditorWorkspace from '../hooks/useEditorWorkspace.js';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { dragDropStore } from '../stores/dragDropStore.js';
import { PREF_DEFAULTS, setPrefs } from '../services/prefs.js';

const client = vi.hoisted(() => ({
  local: { list: vi.fn(), search: vi.fn(), dirSize: async () => ({ size: 0 }) },
  remote: { list: vi.fn(), rename: vi.fn(), dirSize: async () => ({ size: 0 }) },
  deleteJobs: { enqueue: vi.fn(async () => ({})) },
  transfer: { enqueueDownloadBatch: vi.fn(async () => []) },
  native: {}, transfers: {},
}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const file = (path, type = 'file') => ({ name: path.split(/[\\/]/).pop(), path, type, size: 1, mtime: 1 });
const answers = (folders) => async (path) => {
  const listed = folders[path ?? ''];
  if (listed instanceof Error || !listed) throw listed || new Error('No such file');
  return { realPath: path || 'C:\\A', list: listed };
};
const row = async (name) => (await screen.findByTitle(name)).closest('.fs-file-row');
const props = { onNavigate: vi.fn(), onListed: vi.fn(), onLog: vi.fn(), onQueueUpload: vi.fn(async () => {}), onOpenFile: vi.fn(), onQueueDownload: vi.fn(async () => {}) };
const query = new QueryClient();
const server = (id, more = {}) => (
  <QueryClientProvider client={query}>
    <DialogProvider>
      <FileBrowser key={id} sessionId={id} isConnected profileId={id} initialPath="/srv" downloadTargetPath="C:/" {...props} {...more} />
    </DialogProvider>
  </QueryClientProvider>
);

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  client.remote.list.mockImplementation(answers({ '/srv': [file('/srv/a.txt'), file('/srv/secret', 'dir'), file('/srv/docs', 'dir')], '/srv/docs': [file('/srv/docs/b.txt')] }));
});
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); vi.clearAllMocks(); setPrefs(PREF_DEFAULTS); localStorage.clear(); document.querySelector('.fs-app-shell')?.remove(); });

it.each([['Delete selected', 'Delete'], ['Rename', 'Rename']])('%s: an answer given after another server is shown does nothing', async (button, answer) => {
  const { rerender } = render(server('one'));
  fireEvent.click(await row('a.txt'));
  if (button === 'Rename') {
    fireEvent.contextMenu(await row('a.txt'));
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Rename' }));
  } else {
    fireEvent.click(screen.getByRole('button', { name: button }));
  }
  const dialog = await screen.findByRole('dialog');
  rerender(server('two'));
  await waitFor(() => expect(client.remote.list).toHaveBeenCalledTimes(2));
  const box = within(dialog).queryByRole('textbox');
  if (box) fireEvent.change(box, { target: { value: 'b.txt' } });
  fireEvent.click(within(dialog).getByRole('button', { name: answer }));
  await act(async () => {});
  expect(client.deleteJobs.enqueue).not.toHaveBeenCalled();
  expect(client.remote.rename).not.toHaveBeenCalled();
});

it('a delete names the server its files were listed on', async () => {
  render(server('one'));
  fireEvent.click(await row('a.txt'));
  fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Delete' }));
  await waitFor(() => expect(client.deleteJobs.enqueue).toHaveBeenCalledWith(['/srv/a.txt'], 'one'));
});

it('a delete that takes a while to be noted is not called failed', async () => {
  let noted;
  client.deleteJobs.enqueue.mockImplementationOnce(() => new Promise((done) => { noted = done; }));
  render(server('one'));
  fireEvent.click(await row('a.txt'));
  fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));
  const answer = within(await screen.findByRole('dialog')).getByRole('button', { name: 'Delete' });
  vi.useFakeTimers();
  fireEvent.click(answer);
  await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
  await act(async () => noted({ id: 'j' }));
  const said = props.onLog.mock.calls.map(([entry]) => JSON.stringify(entry)).join();
  expect(said).toContain('Delete job queued');
  expect(said).not.toContain('Delete failed');
});

it('after connecting, the tree and the file list read the folder once, also when uploads ran before', async () => {
  const pane = (token) => (
    <QueryClientProvider client={query}>
      <DialogProvider>
        <LayoutProvider>
          <RemotePane client={client} creds={{ sessionId: 'one', remotePath: '/srv' }} remotePath="/srv" remoteRefreshToken={token} profileId="one" onPersistLayout={vi.fn()} {...props} />
        </LayoutProvider>
      </DialogProvider>
    </QueryClientProvider>
  );
  client.remote.list.mockImplementation(answers({ '/': [file('/srv', 'dir')], '/srv': [file('/srv/a.txt'), file('/srv/docs', 'dir')] }));
  const { rerender } = render(pane(3));
  await row('a.txt');
  await waitFor(() => expect(document.querySelector('.fs-directory-tree').textContent).toContain('docs'));
  await act(() => new Promise((done) => setTimeout(done, 350))); // a refresh waits 300 ms for a listing that runs
  expect(client.remote.list.mock.calls.map(([path]) => path).sort()).toEqual(['/', '/srv']);
  rerender(pane(4));
  await waitFor(() => expect(client.remote.list).toHaveBeenCalledTimes(3));
});

it('the tree waits for the answer the file list is getting for the same folder', async () => {
  client.remote.list.mockImplementation(answers({ '/': [file('/a.txt'), file('/docs', 'dir')] }));
  render(
    <QueryClientProvider client={query}>
      <DialogProvider>
        <LayoutProvider>
          <RemotePane client={client} creds={{ sessionId: 'one', remotePath: '/' }} remotePath="/" remoteRefreshToken={0} profileId="one" onPersistLayout={vi.fn()} {...props} />
        </LayoutProvider>
      </DialogProvider>
    </QueryClientProvider>,
  );
  await row('a.txt');
  await waitFor(() => expect(document.querySelector('.fs-directory-tree').textContent).toContain('docs'));
  await act(async () => {});
  expect(client.remote.list).toHaveBeenCalledTimes(1);
});

it('a slow listing of the server that was left does not move the new one', async () => {
  let late;
  const { rerender } = render(server('one'));
  const docs = await row('docs');
  client.remote.list.mockImplementationOnce(() => new Promise((done) => { late = done; }));
  fireEvent.doubleClick(docs);
  await waitFor(() => expect(late).toBeTruthy());
  rerender(server('two'));
  await row('a.txt');
  props.onNavigate.mockClear();
  props.onListed.mockClear();
  await act(async () => late({ realPath: '/srv/docs', list: [] }));
  expect(props.onNavigate).not.toHaveBeenCalled();
  expect(props.onListed).not.toHaveBeenCalled();
});

it('a folder that cannot be opened leaves both lists in the folder before it', async () => {
  render(server('one'));
  fireEvent.doubleClick(await row('secret'));
  await screen.findByText(/Could not open \/srv\/secret: No such file/);
  await row('a.txt');
  expect(props.onNavigate).toHaveBeenLastCalledWith('/srv');
});

it('a file selected while a known folder is read again stays selected', async () => {
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  await row('b.txt');
  let answer;
  client.remote.list.mockImplementationOnce(() => new Promise((done) => { answer = done; }));
  fireEvent.click(screen.getByRole('button', { name: 'Back' }));
  fireEvent.click(await row('a.txt'));
  await act(async () => answer({ realPath: '/srv', list: [file('/srv/a.txt')] }));
  expect((await row('a.txt')).className).toContain('fs-file-row--selected');
});

it('the menu opens a file, whatever a double-click does', async () => {
  setPrefs({ doubleClick: 'transfer' });
  client.local.list.mockImplementation(answers({ '': [file('C:\\A\\mine.txt')] }));
  render(<DialogProvider><LocalBrowser {...props} uploadEnabled remoteTargetPath="/srv" /></DialogProvider>);
  for (const name of ['Open in viewer', 'Open in a new window']) {
    fireEvent.contextMenu(await row('mine.txt'));
    fireEvent.click(await screen.findByRole('menuitem', { name }));
  }
  await waitFor(() => expect(props.onOpenFile).toHaveBeenCalledTimes(2));
  cleanup();
  render(server('one'));
  for (const name of ['Open in viewer', 'Open in a new window']) {
    fireEvent.contextMenu(await row('a.txt'));
    fireEvent.click(await screen.findByRole('menuitem', { name }));
  }
  await waitFor(() => expect(props.onOpenFile).toHaveBeenCalledTimes(4));
  expect(props.onQueueUpload).not.toHaveBeenCalled();
  expect(client.transfer.enqueueDownloadBatch).not.toHaveBeenCalled();
});

it('a pinned folder takes the place of the search results', async () => {
  setPrefs({ pinnedRow: true });
  client.local.list.mockImplementation(answers({ '': [file('C:\\A\\mine.txt')], '~/Downloads': [file('C:\\D\\new.txt')] }));
  client.local.search.mockResolvedValue({ list: [file('C:\\A\\deep\\found.txt')], truncated: false });
  render(<DialogProvider><LocalBrowser {...props} /></DialogProvider>);
  await row('mine.txt');
  const box = screen.getByPlaceholderText(/search/i);
  fireEvent.change(box, { target: { value: 'found' } });
  fireEvent.keyDown(box, { key: 'Enter' });
  await row('found.txt');
  fireEvent.click(screen.getByRole('button', { name: /Downloads/ }));
  await waitFor(() => expect(client.local.list).toHaveBeenCalledWith('~/Downloads'));
  await row('new.txt');
  expect(screen.queryByTitle('found.txt')).toBeNull();
});

it('files dropped on a folder whose name ends with a space go there', async () => {
  client.local.list.mockResolvedValue({ realPath: '/home/me', list: [file('/home/me/reports ', 'dir')] });
  render(<DialogProvider><LocalBrowser {...props} /></DialogProvider>);
  const target = await row('reports');
  dragDropStore.setActiveDrag?.({ type: 'remote', paths: ['/srv/a.txt'] });
  fireEvent.drop(target, { dataTransfer: { getData: () => JSON.stringify(['/srv/a.txt']), types: ['application/x-firesend-remote-paths'], files: [] } });
  await waitFor(() => expect(props.onQueueDownload).toHaveBeenCalledWith(['/srv/a.txt'], '/home/me/reports '));
});

it('the lists are not read again behind Settings', async () => {
  vi.useFakeTimers();
  await act(async () => { render(server('one')); });
  const before = client.remote.list.mock.calls.length;
  document.body.insertAdjacentHTML('beforeend', '<div class="fs-app-shell"><section class="fs-page"></section></div>');
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(client.remote.list.mock.calls.length).toBe(before);
  document.querySelector('.fs-app-shell').remove();
  await act(() => vi.advanceTimersByTimeAsync(20_000));
  expect(client.remote.list.mock.calls.length).toBeGreaterThan(before);
});

it('the same path on a saved server that now leads elsewhere is another tab', () => {
  const { result } = renderHook(() => useEditorWorkspace());
  const open = (address) => act(() => { result.current.openFile({ profileId: 'p', path: '/config.txt', server: address }); });
  open('me@old:22');
  open('me@old:22');
  open('me@new:22');
  expect(result.current.workspace.tabs.map((tab) => tab.server)).toEqual(['me@old:22', 'me@new:22']);
});
