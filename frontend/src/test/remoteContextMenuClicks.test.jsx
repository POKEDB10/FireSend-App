// @vitest-environment jsdom
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

// Real shapes: remote.list resolves { list, realPath }; entries follow types/generated/RemoteEntry.ts.
const entry = (dir, name, type) => ({ name, type, path: dir + '/' + name, isHidden: false, size: type === 'dir' ? 0 : 12, mtime: 1, permissions: null, permissionsOctal: null, uid: null, gid: null });
const tree = {
  '/srv': [entry('/srv', 'docs', 'dir'), entry('/srv', 'README.md', 'file'), entry('/srv', 'backup.zip', 'file')],
  '/srv/docs': [entry('/srv/docs', 'guide.txt', 'file')],
};
const remote = vi.hoisted(() => ({}));
const native = vi.hoisted(() => ({}));
const transfer = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote, local: {}, native, transfer, archive: { open: async () => ({ entries: [{ path: 'inside.txt', size: 3, isDir: false }] }) } }) }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => {}) }));

const { default: FileBrowser } = await import('../components/FileBrowser.jsx');
const { DialogProvider } = await import('../dialogs/DialogProvider.jsx');
const { useConnectionStore } = await import('../stores/connectionStore.js');

// jsdom has no layout; give the virtual list a height so its rows render.
const sizes = ['offsetHeight', 'offsetWidth'].map((key) => [key, Object.getOwnPropertyDescriptor(HTMLElement.prototype, key)]);
beforeAll(() => { for (const [key] of sizes) Object.defineProperty(HTMLElement.prototype, key, { configurable: true, get: () => 600 }); });
afterAll(() => { for (const [key, d] of sizes) Object.defineProperty(HTMLElement.prototype, key, d); });
beforeEach(() => {
  Object.assign(remote, {
    list: vi.fn(async (path) => ({ list: tree[path] || [], realPath: path })),
    stat: vi.fn(async () => ({ type: 'dir' })),
    mkdir: vi.fn(async () => ({})),
    write: vi.fn(async () => ({})),
    rename: vi.fn(async () => ({})),
    dirSize: vi.fn(async () => ({ size: 0, truncated: false })),
  });
  Object.assign(native, {
    pickDownloadFolder: vi.fn(async () => 'C:\\Downloads'),
    pickUploadFiles: vi.fn(async () => ['C:\\work\\notes.txt']),
    pickUploadFolder: vi.fn(async () => null),
  });
  Object.assign(transfer, {
    enqueueDownloadBatch: vi.fn(async (paths) => paths.map((p, i) => ({ id: `d${i}` }))),
    enqueueUpload: vi.fn(async (paths) => paths.map((p, i) => ({ id: `u${i}` }))),
    enqueueRemoteCopy: vi.fn(async (paths) => paths.map((p, i) => ({ id: `c${i}` }))),
    enqueueRemoteRelay: vi.fn(async (paths) => paths.map((p, i) => ({ id: `r${i}` }))),
  });
  useConnectionStore.setState({ activeProfile: { id: 'p1' } });
  window.localStorage.clear();
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });

async function setup(props = {}) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const cb = { onLog: vi.fn(), onNavigate: vi.fn(), onOpenFile: vi.fn(), onTransfersChanged: vi.fn() };
  render(
    <QueryClientProvider client={queryClient}>
      <DialogProvider>
        <FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv" {...cb} {...props} />
      </DialogProvider>
    </QueryClientProvider>,
  );
  await screen.findByTitle('README.md');
  return cb;
}
const row = (name) => screen.getByTitle(name).closest('.fs-file-row');
const menuOn = (name) => { fireEvent.contextMenu(row(name), { clientX: 10, clientY: 10 }); return screen.getByRole('menu'); };
const item = (menu, name) => within(menu).getByRole('menuitem', { name });

it('right-click on empty space: the item actions are off, folder actions are on, Escape closes it', async () => {
  await setup();
  fireEvent.contextMenu(screen.getByText('Server: 3 items'), { clientX: 10, clientY: 10 });
  const menu = screen.getByRole('menu');
  for (const name of ['Open in viewer', 'Download', 'Download as ZIP', 'Copy on server', 'Rename', 'Permissions and owner...', 'Delete']) {
    expect(item(menu, name).disabled, name).toBe(true);
  }
  for (const name of ['New folder', 'New file', 'Upload files here', 'Upload folder here']) {
    expect(item(menu, name).disabled, name).toBe(false);
  }
  expect(within(menu).queryByRole('menuitem', { name: 'Extract here' })).toBeNull();
  fireEvent.keyDown(window, { key: 'Escape' });
  await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
});

it('Open folder on a folder lists that folder', async () => {
  await setup();
  fireEvent.click(item(menuOn('docs'), 'Open folder'));
  await screen.findByTitle('guide.txt');
  expect(remote.list).toHaveBeenCalledWith('/srv/docs');
  expect(screen.queryByRole('menu')).toBeNull();
});

it('Open in viewer on a file hands the file to onOpenFile', async () => {
  const cb = await setup();
  fireEvent.click(item(menuOn('README.md'), 'Open in viewer'));
  await waitFor(() => expect(cb.onOpenFile).toHaveBeenCalledWith(expect.objectContaining({ name: 'README.md', remotePath: '/srv/README.md', currentPath: '/srv' }), { newWindow: false }));
});

it('an archive offers Browse archive and Extract here', async () => {
  await setup();
  const menu = menuOn('backup.zip');
  expect(item(menu, 'Browse archive')).toBeTruthy();
  expect(item(menu, 'Extract here')).toBeTruthy();
});

it('Download asks for a folder and queues the file there', async () => {
  const cb = await setup();
  fireEvent.click(item(menuOn('README.md'), 'Download'));
  await waitFor(() => expect(transfer.enqueueDownloadBatch).toHaveBeenCalledWith(['/srv/README.md'], 'C:\\Downloads', { filesOnly: true, profileId: 'p1' }));
  expect(native.pickDownloadFolder).toHaveBeenCalledTimes(1);
  await waitFor(() => expect(cb.onTransfersChanged).toHaveBeenCalled());
});

it('Upload files here queues the picked files into the current folder', async () => {
  await setup();
  fireEvent.click(item(menuOn('README.md'), 'Upload files here'));
  await waitFor(() => expect(transfer.enqueueUpload).toHaveBeenCalledWith(['C:\\work\\notes.txt'], '/srv', { profileId: 'p1' }));
});

it('New folder and New file from the menu create them in the current folder', async () => {
  await setup();
  fireEvent.click(item(menuOn('README.md'), 'New folder'));
  let dialog = await screen.findByRole('dialog');
  fireEvent.change(within(dialog).getByPlaceholderText('new-folder'), { target: { value: 'build' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Create folder' }));
  await waitFor(() => expect(remote.mkdir).toHaveBeenCalledWith('/srv', 'build'));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  fireEvent.click(item(menuOn('README.md'), 'New file'));
  dialog = await screen.findByRole('dialog');
  fireEvent.change(within(dialog).getByPlaceholderText('notes.txt'), { target: { value: 'todo.txt' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Create file' }));
  await waitFor(() => expect(remote.write).toHaveBeenCalledWith('/srv/todo.txt', ''));
});

it('Copy on server asks for a folder and queues the copy', async () => {
  await setup();
  fireEvent.click(item(menuOn('README.md'), 'Copy on server'));
  const dialog = await screen.findByRole('dialog');
  fireEvent.change(within(dialog).getByDisplayValue('/srv'), { target: { value: '/backup' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Queue copy' }));
  await waitFor(() => expect(transfer.enqueueRemoteCopy).toHaveBeenCalledWith(['/srv/README.md'], '/backup'));
});

it('Copy to second server is off without a relay and queues to the relay profile when one is set', async () => {
  await setup();
  expect(item(menuOn('README.md'), 'Copy to second server').disabled).toBe(true);
  cleanup();
  await setup({ relayProfileId: 'relay1' });
  fireEvent.click(item(menuOn('README.md'), 'Copy to second server'));
  const dialog = await screen.findByRole('dialog');
  fireEvent.change(within(dialog).getByDisplayValue('/'), { target: { value: '/incoming' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Queue relay' }));
  await waitFor(() => expect(transfer.enqueueRemoteRelay).toHaveBeenCalledWith(['/srv/README.md'], '/incoming', 'relay1'));
});

it('Rename from the menu sends the new name', async () => {
  await setup();
  fireEvent.click(item(menuOn('README.md'), 'Rename'));
  const dialog = await screen.findByRole('dialog');
  fireEvent.change(within(dialog).getByDisplayValue('README.md'), { target: { value: 'READ.md' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Rename' }));
  await waitFor(() => expect(remote.rename).toHaveBeenCalledWith('/srv', 'README.md', 'READ.md'));
});

it('Download as ZIP saves into the local pane folder without the OS folder picker', async () => {
  transfer.enqueueDownloadZip = vi.fn(async () => ({ id: 'z1' }));
  await setup({ downloadTargetPath: 'D:\\work' });
  fireEvent.click(item(menuOn('README.md'), 'Download as ZIP'));
  const dialog = await screen.findByRole('dialog');
  expect(within(dialog).getByText(/archive in D:\\work\./)).toBeTruthy();
  fireEvent.click(within(dialog).getByRole('button', { name: 'Download ZIP' }));
  await waitFor(() => expect(transfer.enqueueDownloadZip).toHaveBeenCalledWith(['/srv/README.md'], 'D:\\work', 'srv.zip'));
  expect(native.pickDownloadFolder).not.toHaveBeenCalled();
});

it('Download as ZIP asks for a folder only when the local pane has none', async () => {
  transfer.enqueueDownloadZip = vi.fn(async () => ({ id: 'z1' }));
  await setup();
  fireEvent.click(item(menuOn('README.md'), 'Download as ZIP'));
  const confirm = within(await screen.findByRole('dialog')).getByRole('button', { name: 'Download ZIP' });
  await waitFor(() => expect(confirm.disabled).toBe(false));
  fireEvent.click(confirm);
  await waitFor(() => expect(transfer.enqueueDownloadZip).toHaveBeenCalledWith(['/srv/README.md'], 'C:\\Downloads', 'srv.zip'));
  expect(native.pickDownloadFolder).toHaveBeenCalledTimes(1);
});

it.each([['webdav', false], ['sftp', true]])('remote toolbar and menu on %s', async (protocol, visible) => {
  await setup({ protocol });
  expect(Boolean(screen.queryByText('Permissions'))).toBe(visible);
  for (const name of ['Download selected as ZIP', 'Extract selected archives', 'Copy on this server', 'Copy to relay server', 'Recheck Integrity']) {
    expect(Boolean(screen.queryByRole('button', { name }))).toBe(visible);
  }
  const menu = within(menuOn('backup.zip'));
  expect(menu.getByText('Upload from a web address...')).toBeTruthy();
  for (const name of ['Browse archive', 'Download as ZIP', 'Download as archive...', 'Compress to archive...', 'Extract here',
    'Copy on server', 'Copy to second server', 'Permissions and owner...', 'Compare with the server...']) {
    expect(Boolean(menu.queryByText(name)), name).toBe(visible);
  }
});

it.each([['s3', 'docs', true], ['s3', 'README.md', false], ['webdav', 'docs', false]])('rename on %s for %s', async (protocol, name, asks) => {
  await setup({ protocol });
  fireEvent.click(row(name));
  fireEvent.click(screen.getByRole('button', { name: 'Rename' }));
  const prompt = within(await screen.findByRole('dialog', { name: 'Rename' }));
  fireEvent.change(prompt.getByDisplayValue(name), { target: { value: 'new.zip' } });
  fireEvent.click(prompt.getByRole('button', { name: 'Rename' }));
  if (asks) {
    const warning = within(await screen.findByRole('dialog', { name: 'Rename this folder?' }));
    expect(warning.getByText(/every file in it is copied/)).toBeTruthy();
    fireEvent.click(warning.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(remote.rename).not.toHaveBeenCalled();
  } else {
    await waitFor(() => expect(remote.rename).toHaveBeenCalledWith('/srv', name, 'new.zip'));
  }
});

it('inside an archive nothing of the list behind it can be deleted or compared', async () => {
  await setup();
  fireEvent.click(row('backup.zip'));
  expect(screen.getByLabelText('Delete selected').disabled).toBe(false);
  fireEvent.doubleClick(row('backup.zip'));
  await screen.findByText('inside.txt');
  expect(screen.getByLabelText('Delete selected').disabled).toBe(true);
  expect(screen.getByLabelText('Recheck Integrity').disabled).toBe(true);
});

it('a file nobody may read is shown with 0000, not with the usual 0644', async () => {
  remote.list.mockResolvedValue({ list: [{ ...entry('/srv', 'README.md', 'file'), permissions: 0, permissionsOctal: '0000' }], realPath: '/srv' });
  await setup();
  fireEvent.click(item(menuOn('README.md'), 'Permissions and owner...'));
  expect((await screen.findByLabelText('Numeric permissions')).value).toBe('0000');
});
