// @vitest-environment jsdom
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { PREF_DEFAULTS, setPrefs } from '../services/prefs.js';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

// Real shapes: remote.list / remote.search resolve { list, realPath }; entries follow types/generated/RemoteEntry.ts.
const entry = (dir, name, type, isHidden = false) => ({ name, type, path: (dir === '/' ? '' : dir) + '/' + name, isHidden, size: type === 'dir' ? 0 : 12, mtime: 1, permissions: null, permissionsOctal: null, uid: null, gid: null });
const tree = {
  '/srv': [entry('/srv', 'docs', 'dir'), entry('/srv', 'README.md', 'file'), entry('/srv', '.env', 'file', true)],
  '/srv/docs': [entry('/srv/docs', 'guide.txt', 'file')],
  '/': [entry('/', 'srv', 'dir')],
};
const remote = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote, local: {}, native: {}, transfers: {} }) }));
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
    search: vi.fn(async () => ({ list: [entry('/srv/logs', 'found.log', 'file')], realPath: '/srv' })),
    mkdir: vi.fn(async () => ({})),
    write: vi.fn(async () => ({})),
    rename: vi.fn(async () => ({})),
    dirSize: vi.fn(async () => ({ size: 0, truncated: false })),
  });
  useConnectionStore.setState({ activeProfile: { id: 'p1' } });
  window.localStorage.clear();
  setPrefs(PREF_DEFAULTS);
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });

function setup(props = {}) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const cb = { onLog: vi.fn(), onNavigate: vi.fn(), onOpenFile: vi.fn(), onTransfersChanged: vi.fn() };
  render(
    <QueryClientProvider client={queryClient}>
      <DialogProvider>
        <FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv" {...cb} {...props} />
      </DialogProvider>
    </QueryClientProvider>,
  );
  return cb;
}
const toolbar = (name) => screen.getByRole('button', { name });
const row = (name) => screen.getByTitle(name).closest('.fs-file-row');

it('disconnected: the toolbar actions are off', () => {
  setup({ isConnected: false });
  for (const name of ['Back', 'Forward', 'Up', 'Upload', 'Upload folder', 'Upload from a web address', 'New folder', 'New file', 'Search']) {
    expect(toolbar(name).disabled, name).toBe(true);
  }
});

it('lists the folder and hides dotfiles until Show hidden files is turned on', async () => {
  setup();
  await screen.findByTitle('README.md');
  expect(screen.queryByTitle('.env')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Show hidden files', pressed: false }));
  await screen.findByTitle('.env');
});

// Each opening and each refresh asked for the folder's own entry as well, only to show "Current: d (4.0 KB)".
it('opening a folder is one request, and the status line counts what is shown', async () => {
  setup();
  await screen.findByTitle('README.md');
  expect(screen.getByText('Server: 2 items')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Show hidden files', pressed: false }));
  await screen.findByText('Server: 3 items');
  expect(screen.queryByText(/^Current:/)).toBeNull();
  expect(remote.list).toHaveBeenCalledTimes(1);
  expect(remote.stat).not.toHaveBeenCalled();
});

// The refresh compared names with the "path::name" keys of the selection: every automatic refresh unselected everything.
it('a refresh keeps the selection, without what is gone', async () => {
  setup();
  await screen.findByTitle('README.md');
  fireEvent.click(row('docs'));
  fireEvent.click(row('README.md'), { ctrlKey: true });
  expect(screen.getByText('2 of 2 selected')).toBeTruthy();
  remote.list.mockResolvedValueOnce({ list: [...tree['/srv'], entry('/srv', 'new.txt', 'file')], realPath: '/srv' });
  fireEvent.click(toolbar('Refresh'));
  await screen.findByTitle('new.txt');
  expect(screen.getByText('2 of 3 selected')).toBeTruthy();
  remote.list.mockResolvedValueOnce({ list: [entry('/srv', 'docs', 'dir')], realPath: '/srv' });
  fireEvent.click(toolbar('Refresh'));
  await screen.findByText('1 of 1 selected');
});

it('opening a folder, then Back and Up move through the history', async () => {
  setup();
  await screen.findByTitle('docs');
  fireEvent.doubleClick(row('docs'));
  await screen.findByTitle('guide.txt');
  fireEvent.click(toolbar('Back'));
  await screen.findByTitle('README.md');
  fireEvent.click(toolbar('Up'));
  await screen.findByTitle('srv');
  expect(toolbar('Up').disabled).toBe(true);
});

it('selecting one file turns on Rename and the download buttons; Rename sends the new name', async () => {
  setup();
  await screen.findByTitle('README.md');
  expect(toolbar('Rename').disabled).toBe(true);
  expect(toolbar('Download selected').disabled).toBe(true);
  fireEvent.click(row('README.md'));
  expect(toolbar('Download selected').disabled).toBe(false);
  expect(toolbar('Download selected as ZIP').disabled).toBe(false);
  fireEvent.click(toolbar('Rename'));
  const dialog = await screen.findByRole('dialog');
  const input = within(dialog).getByDisplayValue('README.md');
  fireEvent.change(input, { target: { value: 'READ.md' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Rename' }));
  await waitFor(() => expect(remote.rename).toHaveBeenCalledWith('/srv', 'README.md', 'READ.md'));
});

it('New folder asks for a name and creates it in the current folder', async () => {
  setup();
  await screen.findByTitle('README.md');
  fireEvent.click(toolbar('New folder'));
  const dialog = await screen.findByRole('dialog');
  fireEvent.change(within(dialog).getByPlaceholderText('new-folder'), { target: { value: 'build' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Create folder' }));
  await waitFor(() => expect(remote.mkdir).toHaveBeenCalledWith('/srv', 'build'));
});

it('New file asks for a name and writes an empty file', async () => {
  setup();
  await screen.findByTitle('README.md');
  fireEvent.click(toolbar('New file'));
  const dialog = await screen.findByRole('dialog');
  fireEvent.change(within(dialog).getByPlaceholderText('notes.txt'), { target: { value: 'todo.txt' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Create file' }));
  await waitFor(() => expect(remote.write).toHaveBeenCalledWith('/srv/todo.txt', ''));
});

it('the filter narrows the rows by name', async () => {
  setup();
  await screen.findByTitle('README.md');
  fireEvent.change(screen.getByPlaceholderText('Filter this folder'), { target: { value: 'read' } });
  await waitFor(() => expect(screen.queryByTitle('docs')).toBeNull());
  expect(screen.getByTitle('README.md')).toBeTruthy();
});

it('Search runs a remote search from the current folder and Clear search goes back to the listing', async () => {
  setup();
  await screen.findByTitle('README.md');
  fireEvent.change(screen.getByPlaceholderText('Search in subfolders'), { target: { value: 'found' } });
  fireEvent.click(toolbar('Search'));
  await screen.findByText('Showing 1 search result(s)');
  expect(remote.search).toHaveBeenCalledWith('/srv', 'found');
  fireEvent.click(toolbar('Clear search'));
  expect(screen.queryByText('Showing 1 search result(s)')).toBeNull();
});

it('Upload from a web address opens its dialog', async () => {
  setup();
  await screen.findByTitle('README.md');
  fireEvent.click(toolbar('Upload from a web address'));
  expect(await screen.findByRole('dialog')).toBeTruthy();
});

it('the status line counts the selection', async () => {
  setup();
  await screen.findByTitle('README.md');
  expect(screen.getByText('Server: 2 items')).toBeTruthy();
  fireEvent.click(row('README.md'));
  expect(screen.getByText('1 of 2 selected')).toBeTruthy();
});

it('Back then Forward returns to the folder you left, and Back works again after that', async () => {
  setup();
  await screen.findByTitle('docs');
  fireEvent.doubleClick(row('docs'));
  await screen.findByTitle('guide.txt');
  fireEvent.click(toolbar('Back'));
  await screen.findByTitle('README.md');
  fireEvent.click(toolbar('Forward'));
  await screen.findByTitle('guide.txt');
  expect(toolbar('Forward').disabled).toBe(true);
  fireEvent.click(toolbar('Back'));
  await screen.findByTitle('README.md');
});
