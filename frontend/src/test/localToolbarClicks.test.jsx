// @vitest-environment jsdom
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { PREF_DEFAULTS, setPrefs } from '../services/prefs.js';

// Real shapes: local.list / local.search resolve { list, realPath }; entries follow types/generated/LocalEntry.ts,
// with Windows paths as the backend returns them (backslashes).
const DATA = String.raw`C:\data`;
const DOCS = String.raw`C:\data\docs`;
const entry = (dir, name, type, isHidden = false) => ({ name, path: `${dir}\\${name}`, type, isHidden, size: type === 'dir' ? 0 : 12, mtime: 1 });
const tree = {
  [DATA]: [entry(DATA, 'docs', 'dir'), entry(DATA, 'notes.txt', 'file'), entry(DATA, '.cache', 'dir', true)],
  [DOCS]: [entry(DOCS, 'guide.txt', 'file')],
};
const local = vi.hoisted(() => ({}));
const native = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ local, native }) }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }) }));

const { default: LocalBrowser } = await import('../components/LocalBrowser.jsx');
const { DialogProvider } = await import('../dialogs/DialogProvider.jsx');

// jsdom has no layout; give the virtual list a height so its rows render.
const sizes = ['offsetHeight', 'offsetWidth'].map((key) => [key, Object.getOwnPropertyDescriptor(HTMLElement.prototype, key)]);
beforeAll(() => { for (const [key] of sizes) Object.defineProperty(HTMLElement.prototype, key, { configurable: true, get: () => 600 }); });
afterAll(() => { for (const [key, d] of sizes) Object.defineProperty(HTMLElement.prototype, key, d); });
beforeEach(() => {
  Object.assign(local, {
    list: vi.fn(async (path) => ({ list: tree[path || DATA] || [], realPath: path || DATA })),
    stat: vi.fn(() => Promise.reject(new Error('n/a'))),
    dirSize: vi.fn(async () => ({ size: 0, truncated: false })),
    search: vi.fn(async () => ({ list: [entry(String.raw`C:\data\old`, 'found.log', 'file')], realPath: DATA })),
  });
  Object.assign(native, { revealInFolder: vi.fn(async () => {}) });
  window.localStorage.clear();
  setPrefs(PREF_DEFAULTS);
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });

function setup(props = {}) {
  const cb = { onLog: vi.fn(), onQueueUpload: vi.fn(async () => {}), onPathChange: vi.fn(), onSyncFolder: vi.fn() };
  render(<DialogProvider><LocalBrowser remoteTargetPath="/srv" {...cb} {...props} /></DialogProvider>);
  return cb;
}
const button = (name) => screen.getByRole('button', { name });
const row = (name) => screen.getByTitle(name).closest('.fs-file-row');

it('lists the start folder; Back and Forward are off until there is history', async () => {
  setup();
  await screen.findByTitle('notes.txt');
  expect(button('Back').disabled).toBe(true);
  expect(button('Forward').disabled).toBe(true);
});

it('opening a folder, then Back, Forward and Up move through the history', async () => {
  setup();
  await screen.findByTitle('docs');
  fireEvent.doubleClick(row('docs'));
  await screen.findByTitle('guide.txt');
  fireEvent.click(button('Back'));
  await screen.findByTitle('notes.txt');
  fireEvent.click(button('Forward'));
  await screen.findByTitle('guide.txt');
  fireEvent.click(button('Up'));
  await screen.findByTitle('notes.txt');
});

it.each([
  ['C:\\', 'C:\\', [['C:', 'C:\\']]],
  ['C:\\data\\docs', 'C:\\data\\docs', [['C:', 'C:\\'], ['data', 'C:\\data'], ['docs', 'C:\\data\\docs']]],
  ['\\\\nas\\media\\films\\old', '\\\\nas\\media\\films\\old', [['\\\\nas\\media', '\\\\nas\\media\\'], ['films', '\\\\nas\\media\\films']]],
  ['/', '/', [['/', '/']]],
  ['/tmp/home', '/tmp/home', [['/', '/'], ['tmp', '/tmp'], ['home', '/tmp/home']]],
])('the path bar of %s shows it as it is, and each part leads to its folder', async (path, shown, parts) => {
  local.list = vi.fn(async (asked) => ({ list: [], realPath: asked || path }));
  setup();
  const bar = await waitFor(() => document.querySelector('.fs-address-bar__breadcrumbs'));
  await waitFor(() => expect(bar.textContent).toBe(shown.replace(/^C:\\$/, 'C:')));
  expect([...bar.querySelectorAll('button')].slice(0, parts.length).map((b) => [b.textContent, b.title])).toEqual(parts);
});

it.each([['\\\\nas\\media\\films', '\\\\nas\\media'], ['C:\\data', 'C:\\'], ['/tmp', '/']])('Up from %s goes to %s', async (path, parent) => {
  local.list = vi.fn(async (asked) => ({ list: [], realPath: asked || path }));
  setup();
  await waitFor(() => expect(button('Up').disabled).toBe(false));
  fireEvent.click(button('Up'));
  await waitFor(() => expect(local.list.mock.lastCall[0].replace(/(?<=media)\\$/, '')).toBe(parent));
});

it.each(['C:\\', 'C:\\'.replace('C', 'd'), '/', '\\\\nas\\media'])('Up from %s stays there', async (path) => {
  local.list = vi.fn(async (asked) => ({ list: [], realPath: asked || path }));
  const { onPathChange } = setup();
  await waitFor(() => expect(onPathChange).toHaveBeenLastCalledWith(path));
  fireEvent.click(button('Up'));
  await new Promise((done) => { setTimeout(done, 50); });
  expect(local.list.mock.calls.filter(([asked]) => asked && asked !== path)).toEqual([]);
});

it('hidden items stay out until Show hidden files is clicked', async () => {
  setup();
  await screen.findByTitle('notes.txt');
  expect(screen.queryByTitle('.cache')).toBeNull();
  fireEvent.click(screen.getByTitle('Show hidden files'));
  await screen.findByTitle('.cache');
});

it('the filter narrows the rows by name', async () => {
  setup();
  await screen.findByTitle('notes.txt');
  fireEvent.change(screen.getByPlaceholderText('Filter this folder'), { target: { value: 'notes' } });
  await waitFor(() => expect(screen.queryByTitle('docs')).toBeNull());
  expect(screen.getByTitle('notes.txt')).toBeTruthy();
});

it('Search runs a local search from the current folder and shows the results', async () => {
  setup();
  await screen.findByTitle('notes.txt');
  fireEvent.change(screen.getByPlaceholderText('Search in subfolders'), { target: { value: 'found' } });
  fireEvent.click(button('Search'));
  await screen.findByTitle('found.log');
  expect(local.search).toHaveBeenCalledWith(DATA, 'found');
});

it('Upload selected is off with no selection and queues the selected file to the remote target', async () => {
  const { onQueueUpload } = setup();
  await screen.findByTitle('notes.txt');
  expect(button('Upload selected').disabled).toBe(true);
  fireEvent.click(row('notes.txt'));
  fireEvent.click(button('Upload selected'));
  await waitFor(() => expect(onQueueUpload).toHaveBeenCalledWith([String.raw`C:\data\notes.txt`], '/srv'));
});

it('Upload selected stays off when uploads are not available', async () => {
  setup({ uploadEnabled: false });
  await screen.findByTitle('notes.txt');
  fireEvent.click(row('notes.txt'));
  expect(button('Upload selected').disabled).toBe(true);
});

it('Show in Explorer opens the selected item, or the current folder with nothing selected', async () => {
  setup();
  await screen.findByTitle('notes.txt');
  fireEvent.click(button('Show in Explorer'));
  await waitFor(() => expect(native.revealInFolder).toHaveBeenCalledWith(DATA));
  fireEvent.click(row('notes.txt'));
  fireEvent.click(button('Show in Explorer'));
  await waitFor(() => expect(native.revealInFolder).toHaveBeenLastCalledWith(String.raw`C:\data\notes.txt`));
});

it('Auto-Sync folder hands the current folder to the app', async () => {
  const { onSyncFolder } = setup();
  await screen.findByTitle('notes.txt');
  fireEvent.click(button('Auto-Sync folder'));
  expect(onSyncFolder).toHaveBeenCalledWith(DATA);
});

it('Select all selects every visible row and a second click clears it', async () => {
  setup();
  await screen.findByTitle('notes.txt');
  const all = screen.getByTitle('Select all local files');
  fireEvent.click(all);
  expect(button('Upload selected').textContent).toContain('Upload (2)');
  fireEvent.click(all);
  expect(button('Upload selected').textContent).not.toContain('(');
});

// Linux file managers drop file:// URIs; a POSIX path keeps its leading slash and forward slashes.
const dropUris = (uris) => fireEvent.drop(document.querySelector('.fs-local-browser'), {
  dataTransfer: { files: [], types: ['text/uri-list'], getData: (type) => (type === 'text/uri-list' ? uris : '') },
});

it('a file:// drop from a Linux file manager uploads the absolute POSIX path', async () => {
  const cb = setup();
  await screen.findByTitle('notes.txt');
  dropUris('file:///home/u/My%20File.txt');
  await waitFor(() => expect(cb.onQueueUpload).toHaveBeenCalledWith(['/home/u/My File.txt'], '/srv'));
});

it('a file:// drop with a drive letter still uploads the Windows path', async () => {
  const cb = setup();
  await screen.findByTitle('notes.txt');
  dropUris('file:///C:/data/notes.txt');
  await waitFor(() => expect(cb.onQueueUpload).toHaveBeenCalledWith([String.raw`C:\data\notes.txt`], '/srv'));
});

// Linux: the backend flags a name that is not valid UTF-8 and refuses every action on it.
it('a non-UTF-8 entry is greyed with a tooltip, cannot be selected or opened, and Select all leaves it out', async () => {
  const bad = { ...entry(DATA, 'bad�.txt', 'file'), nonUtf8Name: true };
  local.list.mockImplementation(async (path) => ({ list: [...(tree[path || DATA] || []), bad], realPath: path || DATA }));
  const { onQueueUpload } = setup();
  const badRow = (await screen.findByTitle('bad�.txt')).closest('.fs-file-row');
  expect(badRow.getAttribute('aria-disabled')).toBe('true');
  expect(badRow.getAttribute('title')).toMatch(/not valid UTF-8/);
  expect(badRow.getAttribute('draggable')).toBe('false');
  expect(badRow.querySelector('input[type="checkbox"]').disabled).toBe(true);
  fireEvent.click(badRow);
  expect(button('Upload selected').disabled).toBe(true);
  fireEvent.contextMenu(badRow);
  expect(screen.queryByRole('menu')).toBeNull();
  fireEvent.click(screen.getByTitle('Select all local files'));
  expect(button('Upload selected').textContent).toContain('Upload (2)');
  fireEvent.click(button('Upload selected'));
  await waitFor(() => expect(onQueueUpload).toHaveBeenCalled());
  expect(onQueueUpload.mock.calls[0][0]).not.toContain(bad.path);
});

it('a file:// drop of a UNC or \\\\?\\ path still uploads the Windows path', async () => {
  const cb = setup();
  await screen.findByTitle('notes.txt');
  dropUris('file://///server/share/a.txt\nfile:///%5C%5C%3F%5CC:%5Cdata%5Cb.txt');
  await waitFor(() => expect(cb.onQueueUpload).toHaveBeenCalledWith([String.raw`\\server\share\a.txt`, String.raw`C:\data\b.txt`], '/srv'));
});
