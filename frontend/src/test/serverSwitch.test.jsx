// @vitest-environment jsdom
// Round 97: what was started for one server, folder or website ends there, also when another one is shown by then.
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import LocalBrowser from '../components/LocalBrowser.jsx';
import BottomDock from '../components/shell/BottomDock.jsx';
import { createDesktopClient } from '../client/desktopClient.js';
import { openRemoteFile } from '../services/openRemoteFile.js';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { PREF_DEFAULTS, setPrefs } from '../services/prefs.js';
import { mockInvoke } from './setup.js';

const client = vi.hoisted(() => ({
  local: { list: vi.fn(), search: vi.fn(), dirSize: async () => ({ size: 0 }) },
  remote: { list: vi.fn(), stat: vi.fn(), search: vi.fn(), dirSize: async () => ({ size: 0 }) },
  transfer: { enqueueDownloadBatch: vi.fn(async () => []) },
  archive: { create: vi.fn(), open: vi.fn(), extract: vi.fn() },
  native: {}, transfers: {}, files: { open: vi.fn(async () => 'files-1') },
}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const file = (path, type = 'file') => ({ name: path.split(/[\\/]/).pop(), path, type, size: 1, mtime: 1 });
const later = () => { let done; let fail; const promise = new Promise((a, b) => { done = a; fail = b; }); return { promise, done, fail }; };
const FOLDERS = {
  '/srv': [file('/srv/a.txt'), file('/srv/docs', 'dir'), file('/srv/one.zip')],
  '/srv/docs': [file('/srv/docs/b.txt'), file('/srv/docs/deep', 'dir')],
  '/srv/docs/deep': [file('/srv/docs/deep/c.txt')],
};
const listed = (path) => ({ realPath: path, list: FOLDERS[path] });
const row = async (name) => (await screen.findByTitle(name)).closest('.fs-file-row');
const props = { onNavigate: vi.fn(), onListed: vi.fn(), onLog: vi.fn(), onQueueUpload: vi.fn(async () => {}), onOpenFile: vi.fn(), onQueueDownload: vi.fn(async () => {}) };
const query = new QueryClient();
const server = (id, more = {}) => (
  <QueryClientProvider client={query}><DialogProvider>
    <FileBrowser key={id} sessionId={id} isConnected profileId={id} initialPath="/srv" downloadTargetPath="C:/" {...props} {...more} />
  </DialogProvider></QueryClientProvider>
);
const button = (name) => screen.getByRole('button', { name });

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  client.remote.list.mockImplementation(async (path) => { if (!FOLDERS[path]) throw new Error('No such file'); return listed(path); });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.clearAllMocks(); setPrefs(PREF_DEFAULTS); localStorage.clear(); });

it('an archive that is ready after another server took the place is fetched from its own, and that one stays where it is', async () => {
  const packed = later();
  client.archive.create.mockReturnValue(packed.promise);
  const { rerender } = render(server('one'));
  fireEvent.contextMenu(await row('a.txt'));
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Download as archive...' }));
  const dialog = await screen.findByRole('dialog');
  fireEvent.click(within(dialog).getByRole('button', { name: 'Create and download' }));
  await waitFor(() => expect(client.archive.create).toHaveBeenCalled());
  rerender(server('two', { initialPath: '/srv/docs' }));
  await row('b.txt');
  props.onNavigate.mockClear();
  await act(async () => packed.done({ skipped: [] }));
  await waitFor(() => expect(client.transfer.enqueueDownloadBatch).toHaveBeenCalledWith([expect.stringContaining('.zip')], 'C:/', { profileId: 'one' }));
  await act(async () => {});
  expect(props.onNavigate).not.toHaveBeenCalled();
});

it('while a folder is being opened, uploads already go there; when it cannot be opened, to the one before', async () => {
  render(server('one'));
  const slow = later();
  client.remote.list.mockImplementation(() => slow.promise);
  fireEvent.doubleClick(await row('docs'));
  await waitFor(() => expect(props.onNavigate).toHaveBeenLastCalledWith('/srv/docs'));
  await act(async () => slow.fail(new Error('No permission')));
  await waitFor(() => expect(props.onNavigate).toHaveBeenLastCalledWith('/srv'));
});

it('an archive that was left does not come back over the folder that is shown', async () => {
  render(server('one'));
  const slow = later();
  client.archive.open.mockReturnValue(slow.promise);
  fireEvent.doubleClick(await row('one.zip'));
  await waitFor(() => expect(client.archive.open).toHaveBeenCalledWith('remote', '/srv/one.zip', 'one'));
  fireEvent.click(await screen.findByRole('button', { name: 'Back to folder' }));
  await act(async () => slow.done({ entries: [{ path: 'inside.txt', size: 3, isDir: false }] }));
  expect(screen.queryByRole('button', { name: 'Back to folder' })).toBeNull();
});

it('two quick clicks on Back leave both folders on the way forward', async () => {
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  fireEvent.doubleClick(await row('deep'));
  await row('c.txt');
  const slow = later();
  client.remote.list.mockImplementation(async (path) => { await slow.promise; return listed(path); });
  fireEvent.click(button('Back'));
  await row('b.txt');
  fireEvent.click(button('Back'));
  await row('a.txt');
  await act(async () => slow.done());
  fireEvent.click(button('Forward'));
  await row('b.txt');
  fireEvent.click(button('Forward'));
  await row('c.txt');
});

it('the same in the list of this PC', async () => {
  const folders = { 'C:\\A': [file('C:\\A\\B', 'dir')], 'C:\\A\\B': [file('C:\\A\\B\\D', 'dir')], 'C:\\A\\B\\D': [file('C:\\A\\B\\D\\x.txt')] };
  let wait = null;
  client.local.list.mockImplementation(async (path) => { await wait; return { realPath: path || 'C:\\A', list: folders[path || 'C:\\A'] }; });
  render(<QueryClientProvider client={query}><DialogProvider><LocalBrowser path="C:\A" initialPath="C:\A" remoteTargetPath="/srv" {...props} /></DialogProvider></QueryClientProvider>);
  fireEvent.doubleClick(await row('B'));
  fireEvent.doubleClick(await row('D'));
  await row('x.txt');
  const slow = later();
  wait = slow.promise;
  fireEvent.click(button('Back'));
  await row('D');
  fireEvent.click(button('Back'));
  await row('B');
  await act(async () => slow.done());
  fireEvent.click(button('Forward'));
  await row('D');
  fireEvent.click(button('Forward'));
  await row('x.txt');
});

it('a refresh leaves the selection in search results alone', async () => {
  client.remote.search.mockResolvedValue({ list: [file('/srv/docs/deep/c.txt')], truncated: false });
  const { rerender } = render(server('one', { refreshToken: 1 }));
  await row('a.txt');
  fireEvent.change(screen.getByPlaceholderText(/search/i), { target: { value: 'c' } });
  fireEvent.click(button('Search'));
  fireEvent.click(await row('c.txt'));
  const before = client.remote.list.mock.calls.length;
  rerender(server('one', { refreshToken: 2 }));
  await waitFor(() => expect(client.remote.list.mock.calls.length).toBeGreaterThan(before));
  await act(async () => {});
  expect((await row('c.txt')).getAttribute('aria-selected') ?? (await row('c.txt')).className).toMatch(/true|selected/);
});

it('two servers are connected one after the other, so the last one chosen stays', async () => {
  const slow = later();
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command, { input }) => {
    if (input.profile.host === 'slow') await slow.promise;
    return { ok: true, data: { sessionId: input.profile.host } };
  });
  const { connection } = createDesktopClient();
  const done = [];
  const open = (host) => connection.open({ profile: { host, port: 22, username: 'me' } }).then((session) => done.push(session.sessionId));
  const both = [open('slow'), open('fast')];
  await act(() => new Promise((next) => setTimeout(next, 10)));
  expect([done, mockInvoke.mock.calls.length]).toEqual([[], 1]);
  slow.done();
  await Promise.all(both);
  expect(done).toEqual(['slow', 'fast']);
});

it('Disconnect ends the connections that are still being made', async () => {
  const slow = later();
  const calls = [];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command, args) => {
    calls.push(command === 'connection_open' ? args.input.profile.host : command);
    if (command === 'connection_open') await slow.promise;
    return { ok: true, data: { sessionId: 's' } };
  });
  const { connection } = createDesktopClient();
  const opened = ['slow', 'next'].map((host) => connection.open({ profile: { host, port: 22, username: 'me' } }).catch((error) => error.code));
  await connection.close();
  slow.done();
  expect(await Promise.all(opened)).toEqual(['CONNECT_STOPPED', 'CONNECT_STOPPED']);
  expect(calls).toEqual(['slow', 'connection_close', 'connection_close']);
});

it('Back while a folder is still being opened goes to the one before it', async () => {
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  const slow = later();
  await row('b.txt');
  client.remote.list.mockImplementationOnce(() => slow.promise);
  fireEvent.doubleClick(await row('deep'));
  fireEvent.click(button('Back'));
  await row('b.txt');
  fireEvent.click(button('Back'));
  await row('a.txt');
});

it('Back to a folder that is gone stays where it is, with the way back unchanged', async () => {
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  await row('b.txt');
  client.remote.list.mockRejectedValueOnce(new Error('No such file'));
  fireEvent.click(button('Back'));
  await screen.findByText(/Could not open \/srv/);
  await row('b.txt');
  expect(props.onNavigate).toHaveBeenLastCalledWith('/srv/docs');
  expect(button('Forward').disabled).toBe(true);
  fireEvent.click(button('Back'));
  await row('a.txt');
});

it('the same on this PC', async () => {
  const folders = { 'C:\\A': [file('C:\\A\\B', 'dir')], 'C:\\A\\B': [file('C:\\A\\B\\x.txt')] };
  client.local.list.mockImplementation(async (path) => ({ realPath: path || 'C:\\A', list: folders[path || 'C:\\A'] }));
  render(<QueryClientProvider client={query}><DialogProvider><LocalBrowser path="C:\A" initialPath="C:\A" remoteTargetPath="/srv" {...props} /></DialogProvider></QueryClientProvider>);
  fireEvent.doubleClick(await row('B'));
  await row('x.txt');
  client.local.list.mockRejectedValueOnce(new Error('gone'));
  fireEvent.click(button('Back'));
  await screen.findByText(/Could not open C:/);
  await row('x.txt');
  expect(button('Forward').disabled).toBe(true);
});

it('a search made while the folder is still being read again stays', async () => {
  client.remote.search.mockResolvedValue({ list: [file('/srv/docs/deep/c.txt')], truncated: false });
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  await row('b.txt');
  const slow = later();
  client.remote.list.mockImplementationOnce(() => slow.promise);
  fireEvent.click(button('Back'));
  await row('a.txt');
  fireEvent.change(screen.getByPlaceholderText(/search/i), { target: { value: 'c' } });
  fireEvent.click(button('Search'));
  fireEvent.click(await row('c.txt'));
  await act(async () => slow.done(listed('/srv')));
  expect((await row('c.txt')).className).toMatch(/selected/);
});

it('while the server looks up the login folder, both lists stay in the folder that is shown', async () => {
  render(server('one'));
  await row('a.txt');
  props.onNavigate.mockClear();
  const slow = later();
  client.remote.list.mockImplementationOnce(() => slow.promise);
  fireEvent.click(screen.getByRole('button', { name: /home/i }));
  await waitFor(() => expect(client.remote.list).toHaveBeenLastCalledWith('~'));
  expect(props.onNavigate).not.toHaveBeenCalled();
  await row('a.txt');
  await act(async () => slow.done({ realPath: '/home/me', list: [file('/home/me/h.txt')] }));
  await row('h.txt');
  expect(props.onNavigate).toHaveBeenLastCalledWith('/home/me');
  fireEvent.click(button('Back'));
  await row('a.txt');
});

it('a file from a link opens with the connection the link has made', async () => {
  await openRemoteFile(client, { profileId: 'b', username: 'me', host: 'b.test', port: 22 }, '/srv/a.txt');
  expect(client.files.open).toHaveBeenCalledWith([{ source: 'remote', name: 'a.txt', path: '/srv/a.txt', remotePath: '/srv/a.txt', profileId: 'b', server: 'me@b.test:22' }], { newWindow: false });
});

it('a folder in the queue names the place it goes to', () => {
  const item = (id, more) => ({ id, name: 'x', batchId: id, batchName: 'x', status: 'queued', size: 1, done: 0, ...more });
  const dock = (transfers) => (
    <BottomDock creds={{ sessionId: 's' }} transfers={transfers} activeDockTab="queue" completedTransfers={[]} deleteJobs={[]} logEntries={[]} />
  );
  const view = render(dock([
    item('1', { direction: 'up', batchKind: 'folder_upload_lazy', remotePath: '/dst/x' }),
    item('2', { direction: 'up', batchKind: 'folder_upload_lazy', remotePath: '/other/x' }),
  ]));
  expect(screen.getByText('x to /dst/x')).toBeTruthy();
  view.rerender(dock([
    item('3', { direction: 'copy', batchKind: 'folder_copy', relativePath: 'x/a.txt', remotePath: '/one/x/a.txt' }),
    item('4', { direction: 'copy', batchKind: 'folder_copy', relativePath: 'x/a.txt', remotePath: '/two/x/a.txt' }),
  ]));
  expect(screen.getByText('x to /two/x')).toBeTruthy();
});

it('the sync tab of another server starts with its own folder', async () => {
  const dock = (id, remotePath) => <BottomDock creds={{ sessionId: id, profileId: id }} remotePath={remotePath} localPath="C:\a" transfers={[]} activeDockTab="sync" completedTransfers={[]} deleteJobs={[]} logEntries={[]} />;
  const view = render(dock('a', '/production'));
  expect((await screen.findByTestId('sync-remote-input')).value).toBe('/production');
  view.rerender(dock('b', '/staging'));
  expect((await screen.findByTestId('sync-remote-input')).value).toBe('/staging');
});

it('an address asked for before a switch offers no new folder on the other server', async () => {
  const slow = later();
  const view = render(server('one'));
  await row('a.txt');
  client.remote.list.mockImplementationOnce(() => slow.promise.then(() => { throw new Error('No such file'); }));
  client.remote.stat.mockRejectedValue(new Error('No such file'));
  fireEvent.click(document.querySelector('.fs-address-bar'));
  const address = screen.getByPlaceholderText('/path/to/folder/or/file');
  fireEvent.change(address, { target: { value: '/missing' } });
  fireEvent.keyDown(address, { key: 'Enter' });
  await waitFor(() => expect(client.remote.list).toHaveBeenLastCalledWith('/missing'));
  view.rerender(server('two'));
  await act(async () => slow.done());
  expect(client.remote.stat).not.toHaveBeenCalled();
});

it('Back skips the folder that the tree has opened already', async () => {
  const view = render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  await row('b.txt');
  view.rerender(server('one', { externalPath: '/srv' }));
  await row('a.txt');
  expect(button('Back').disabled).toBe(false);
  fireEvent.click(button('Back'));
  await waitFor(() => expect(button('Back').disabled).toBe(true));
});

it('a refresh while a folder is being opened keeps the way back to the one that can be read', async () => {
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  await row('b.txt');
  const slow = later();
  client.remote.list.mockImplementationOnce(() => slow.promise);
  fireEvent.click(button('Back'));
  await row('a.txt');
  client.remote.list.mockRejectedValueOnce(new Error('gone'));
  fireEvent.click(button('Refresh'));
  await screen.findByText(/Could not open \/srv/);
  await act(async () => slow.done(listed('/srv')));
  await row('b.txt');
  expect(button('Forward').disabled).toBe(true);
});

it('a folder that cannot be opened leaves the search and its selection', async () => {
  client.remote.search.mockResolvedValue({ list: [file('/srv/docs/deep/c.txt')], truncated: false });
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  await row('b.txt');
  fireEvent.change(screen.getByPlaceholderText(/search/i), { target: { value: 'c' } });
  fireEvent.click(button('Search'));
  fireEvent.click(await row('c.txt'));
  client.remote.list.mockRejectedValueOnce(new Error('gone'));
  fireEvent.click(button('Back'));
  await screen.findByText(/Could not open \/srv/);
  expect((await row('c.txt')).className).toMatch(/selected/);
});

it('on this PC a folder that cannot be opened leaves Forward, and the tree goes back to the one shown', async () => {
  const folders = { 'C:\\A': [file('C:\\A\\B', 'dir'), file('C:\\A\\C', 'dir')], 'C:\\A\\B': [file('C:\\A\\B\\x.txt')] };
  client.local.list.mockImplementation(async (path) => {
    if (path && !folders[path]) throw new Error('refused');
    return { realPath: path || 'C:\\A', list: folders[path || 'C:\\A'] };
  });
  const onPathChange = vi.fn();
  const pane = (path) => <QueryClientProvider client={query}><DialogProvider><LocalBrowser externalPath={path} onPathChange={onPathChange} remoteTargetPath="/srv" {...props} /></DialogProvider></QueryClientProvider>;
  const view = render(pane(null));
  fireEvent.doubleClick(await row('B'));
  await row('x.txt');
  fireEvent.click(button('Back'));
  await waitFor(() => expect(button('Forward').disabled).toBe(false));
  fireEvent.doubleClick(await row('C'));
  await waitFor(() => expect(client.local.list).toHaveBeenLastCalledWith('C:\\A\\C'));
  await act(async () => {});
  expect(button('Forward').disabled).toBe(false);
  onPathChange.mockClear();
  view.rerender(pane('C:\\A\\C'));
  await waitFor(() => expect(onPathChange).toHaveBeenLastCalledWith('C:\\A'));
});

it('a search whose row was switched off does not come back with the folder', async () => {
  client.remote.search.mockResolvedValue({ list: [file('/srv/docs/deep/c.txt')], truncated: false });
  render(server('one'));
  fireEvent.doubleClick(await row('docs'));
  await row('b.txt');
  fireEvent.change(screen.getByPlaceholderText(/search/i), { target: { value: 'c' } });
  fireEvent.click(button('Search'));
  await row('c.txt');
  const slow = later();
  client.remote.list.mockReturnValueOnce(slow.promise);
  fireEvent.click(button('Back'));
  await row('a.txt');
  act(() => { setPrefs({ searchRow: false }); });
  await act(async () => slow.fail(new Error('gone')));
  await row('b.txt');
  expect(screen.queryByTitle('c.txt')).toBeNull();
});
