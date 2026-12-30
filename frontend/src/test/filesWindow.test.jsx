// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const client = vi.hoisted(() => ({ viewer: {}, native: {}, system: {}, files: {}, settings: {} }));
const events = vi.hoisted(() => ({}));
const emitTo = vi.hoisted(() => vi.fn(async () => {}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}), emitTo }));
vi.mock('@tauri-apps/api/webviewWindow', () => ({
  getCurrentWebviewWindow: () => ({ label: 'editor-1', listen: async (name, cb) => { events[name] = cb; return () => {}; } }),
}));
vi.mock('../components/Editor.jsx', () => ({
  default: ({ value, onChange }) => <textarea aria-label="Editor" value={value} onChange={(e) => onChange(e.target.value)} />,
}));
const { default: FilesWindow } = await import('../components/FilesWindow.jsx');
const { DialogProvider } = await import('../dialogs/DialogProvider.jsx');

let waiting;
const file = (name) => ({ source: 'remote', profileId: 'p1', server: 'deploy@files.example.com:22', path: `/srv/${name}`, remotePath: `/srv/${name}`, name });

beforeEach(() => {
  Object.assign(client.viewer, {
    open: vi.fn(async (source, path) => ({ source, path, name: 'notes.txt', extension: 'txt', mime: 'text/plain', viewerKind: 'text', size: 5, mtime: 7, large: false, binary: false })),
    readRange: vi.fn(async ({ path, offset }) => ({ path, offset, totalSize: 5, bytes: Array.from(new TextEncoder().encode('hello')), eof: true })),
    save: vi.fn(async ({ content }) => ({ size: content.length, mtime: 8 })),
    cleanupTemp: vi.fn(async () => null),
  });
  client.system = { editorUnsaved: vi.fn(async () => null), quit: vi.fn(async () => null) };
  client.settings = { get: vi.fn(async () => ({})) };
  client.files = {
    take: vi.fn(async () => waiting.splice(0)), open: vi.fn(async () => 'editor-2'), close: vi.fn(async () => null), title: vi.fn(async () => null),
  };
  waiting = [file('notes.txt')];
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); });

const start = async () => {
  render(<DialogProvider><FilesWindow /></DialogProvider>);
  return screen.findByLabelText('Editor');
};
const type = (value) => fireEvent.change(screen.getByLabelText('Editor'), { target: { value } });

it('takes the waiting files at the start and when told; reading names the server they came from', async () => {
  await start();
  expect(client.viewer.open).toHaveBeenCalledWith('remote', '/srv/notes.txt', 'p1|deploy@files.example.com:22');
  expect(client.viewer.readRange).toHaveBeenCalledWith(expect.objectContaining({ profileId: 'p1|deploy@files.example.com:22' }));
  waiting = [file('b.txt')];
  await act(() => events['files:waiting']());
  expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual(['notes.txt', 'b.txt']);
  await waitFor(() => expect(client.files.title).toHaveBeenLastCalledWith('b.txt - FireSend'));
});

it('a tab that is moved takes its unsaved text along and opens with it in the other window without reading the file', async () => {
  await start();
  type('typed text');
  await act(() => events['files:move-tab']({ payload: { tabId: screenTabId(), to: 'editor-5' } }));
  const [[moved], options] = client.files.open.mock.calls[0];
  expect(options).toMatchObject({ newWindow: false, target: 'editor-5' });
  expect(client.files.close).toHaveBeenCalled(); // that was its last tab
  cleanup();

  client.viewer.open.mockClear();
  client.system.editorUnsaved.mockClear();
  waiting = [JSON.parse(JSON.stringify(moved))]; // as it comes through the app
  expect((await start()).value).toBe('typed text');
  expect(client.viewer.open).not.toHaveBeenCalled();
  await waitFor(() => expect(client.system.editorUnsaved).toHaveBeenLastCalledWith(true));
  fireEvent.keyDown(document.body, { key: 's', ctrlKey: true });
  await waitFor(() => expect(client.viewer.save).toHaveBeenCalledWith(expect.objectContaining({ content: 'typed text', profileId: 'p1|deploy@files.example.com:22', expectedMtime: 7 })));
  await waitFor(() => expect(emitTo).toHaveBeenCalledWith('main', 'files:saved', { source: 'remote' }));
});

it('a tab that could not be moved stays with its text', async () => {
  await start();
  type('typed text');
  client.files.open.mockRejectedValue(new Error('no window'));
  await act(() => events['files:move-tab']({ payload: { tabId: screenTabId(), to: 'editor-5' } }));
  expect(screen.getByLabelText('Editor').value).toBe('typed text');
  expect(screen.getByLabelText('Editor').closest('[inert]')).toBeNull();
  expect(client.files.close).not.toHaveBeenCalled();
});

it('closing the window asks about unsaved text first; F5 does not throw the page away', async () => {
  await start();
  type('typed text');
  expect(fireEvent.keyDown(document.body, { key: 'F5' })).toBe(false);
  await act(() => events['files:close']());
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
  expect(client.files.close).not.toHaveBeenCalled();
  await act(() => events['files:close']());
  fireEvent.click(await screen.findByRole('button', { name: "Don't save" }));
  await waitFor(() => expect(client.files.close).toHaveBeenCalled());
});

const names = () => screen.getAllByRole('tab').map((tab) => tab.textContent);
const three = async () => {
  waiting = [file('a.txt'), file('b.txt'), file('c.txt')];
  render(<DialogProvider><FilesWindow /></DialogProvider>);
  await waitFor(() => expect(names()).toEqual(['a.txt', 'b.txt', 'c.txt'])); // c.txt is shown
};

it('the tab menu closes the others of the tab that was clicked, not of the one that is shown', async () => {
  await three();
  const menu = (name, label) => {
    fireEvent.contextMenu(screen.getAllByRole('tab').find((tab) => tab.textContent === name), { clientX: 5, clientY: 5 });
    fireEvent.click(screen.getByText(label).closest('button'));
  };
  menu('b.txt', 'Close tabs to the right');
  await waitFor(() => expect(names()).toEqual(['a.txt', 'b.txt']));
  menu('a.txt', 'Close other tabs');
  await waitFor(() => expect(names()).toEqual(['a.txt']));
  fireEvent.keyDown(document.body, { key: 'T', ctrlKey: true, shiftKey: true });
  await waitFor(() => expect(names()).toEqual(['a.txt', 'b.txt']));
});

it('a tab from another window lands where it was let go', async () => {
  await three();
  await act(() => events['files:move-tab']({ payload: { tabId: screenTabId(), to: 'editor-5', index: 1 } }));
  expect(client.files.open).toHaveBeenCalledWith([expect.objectContaining({ name: 'a.txt', index: 1 })], expect.anything());
  await waitFor(() => expect(names()).toEqual(['b.txt', 'c.txt']));
  waiting = [{ ...file('d.txt'), index: 1 }];
  await act(() => events['files:waiting']());
  expect(names()).toEqual(['b.txt', 'd.txt', 'c.txt']);
});

it('a tab that is moved while it is being saved waits for the answer', async () => {
  await start();
  type('first');
  let answer;
  client.viewer.save.mockImplementation(() => new Promise((resolve) => { answer = resolve; }));
  fireEvent.keyDown(document.body, { key: 's', ctrlKey: true });
  await waitFor(() => expect(client.viewer.save).toHaveBeenCalled());
  type('first and more');
  await act(async () => { events['files:move-tab']({ payload: { tabId: screenTabId(), to: 'editor-5' } }); });
  expect(client.files.open).not.toHaveBeenCalled();
  await act(async () => answer({ size: 5, mtime: 99 }));
  await waitFor(() => expect(client.files.open).toHaveBeenCalled());
  expect(client.files.open.mock.calls[0][0][0].draft).toMatchObject({ content: 'first and more', savedContent: 'first', expected: { mtime: 99 } });
});

it('closing a window without unsaved text ends what its tabs started, also when it has no tab yet', async () => {
  client.viewer.editExternalStop = vi.fn(async () => ({}));
  waiting = [{ ...file('notes.txt'), draft: { externalEdit: { editId: 'e1', state: 'uploaded' } } }];
  render(<DialogProvider><FilesWindow /></DialogProvider>);
  await screen.findByRole('tab');
  await act(() => events['files:close']());
  await waitFor(() => expect(client.files.close).toHaveBeenCalled());
  expect(client.viewer.editExternalStop).toHaveBeenCalledWith('e1');
  cleanup();
  client.files.close.mockClear();
  render(<DialogProvider><FilesWindow /></DialogProvider>);
  await act(() => events['files:close']());
  expect(client.files.close).toHaveBeenCalledOnce();
});

// The id is what a drag carries.
function screenTabId() {
  const data = {};
  fireEvent.dragStart(screen.getAllByRole('tab')[0], { dataTransfer: { setData: (type, value) => { data.value = value; } } });
  return JSON.parse(data.value).tabId;
}
