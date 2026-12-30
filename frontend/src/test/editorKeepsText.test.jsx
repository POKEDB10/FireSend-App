// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const client = vi.hoisted(() => ({ viewer: {}, native: {}, system: {} }));
const events = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('@tauri-apps/api/webviewWindow', () => ({ getCurrentWebviewWindow: () => ({ listen: vi.fn(async (name, cb) => { events[name] = cb; return () => { delete events[name]; }; }) }) }));
vi.mock('../components/Editor.jsx', () => ({
  default: ({ value, onChange }) => <textarea aria-label="Editor" value={value} onChange={(e) => onChange(e.target.value)} />,
}));
const { default: RemoteEditorWorkspace } = await import('../components/RemoteEditorWorkspace.jsx');
const { default: useEditorWorkspace } = await import('../hooks/useEditorWorkspace.js');
const { DialogProvider } = await import('../dialogs/DialogProvider.jsx');
const { useUnsavedEditsGuard } = await import('../hooks/useUnsavedEditsGuard.js');

let editor;
function Host() {
  editor = useEditorWorkspace();
  return (
    <RemoteEditorWorkspace
      workspace={editor.workspace}
      dirtyPrompt={editor.dirtyPrompt}
      onActivateTab={editor.activateTab}
      onUpdateTab={editor.updateTab}
      onRegisterController={editor.registerController}
      onRunTabAction={editor.runTabAction}
      onRunWorkspaceAction={editor.runWorkspaceAction}
      onResolveDirtyPrompt={editor.resolveDirtyPrompt}
      onCloseTab={editor.requestCloseTab}
    />
  );
}

beforeEach(async () => {
  Object.assign(client.viewer, {
    open: vi.fn(async (source, path) => ({ source, path, name: 'notes.txt', extension: 'txt', mime: 'text/plain', viewerKind: 'text', size: 5, large: false, binary: false })),
    readRange: vi.fn(async ({ path, offset }) => ({ path, offset, totalSize: 5, bytes: Array.from(new TextEncoder().encode('hello')), eof: true })),
    save: vi.fn(async ({ content }) => ({ size: content.length, mtime: null })),
    cleanupTemp: vi.fn(async () => null),
  });
  client.system.editorUnsaved = vi.fn(async () => null);
  client.system.quit = vi.fn(async () => null);
  render(<DialogProvider><Host /></DialogProvider>);
  act(() => { editor.openFile({ source: 'remote', remotePath: '/srv/notes.txt', name: 'notes.txt' }); });
  fireEvent.change(await screen.findByLabelText('Editor'), { target: { value: 'typed text' } });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); });

const click = (name) => fireEvent.click(screen.getByRole('button', { name }));

it('Save while closing the window really saves', async () => {
  act(() => { editor.requestCloseWorkspace(); });
  fireEvent.click(within(await screen.findByRole('dialog', { name: 'Save changes before closing?' })).getByRole('button', { name: 'Save all' }));
  await waitFor(() => expect(editor.hasOpenTabs).toBe(false));
  expect(client.viewer.save).toHaveBeenCalledWith(expect.objectContaining({ content: 'typed text' }));
});

it('a file that cannot be reached for saving is not counted as saved', async () => {
  const { tabId } = editor.workspace.tabs[0];
  act(() => { editor.registerController(tabId, null); });
  expect(await editor.runTabAction(tabId, 'save')).toBe(false);
});

it('Reload asks before it drops unsaved text', async () => {
  click('Reload (Ctrl+R)');
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
  await act(async () => {});
  expect(screen.getByLabelText('Editor').value).toBe('typed text');
  click('Reload (Ctrl+R)');
  fireEvent.click(await screen.findByRole('button', { name: 'Discard and reload' }));
  await waitFor(() => expect(screen.getByLabelText('Editor').value).toBe('hello'));
});

it('Ctrl+X is left to the text (cut); only Ctrl+W closes the tab', async () => {
  expect(fireEvent.keyDown(document.body, { key: 'x', ctrlKey: true })).toBe(true);
  expect(editor.dirtyPrompt).toBeNull();
  fireEvent.keyDown(document.body, { key: 'w', ctrlKey: true });
  await waitFor(() => expect(editor.dirtyPrompt).not.toBeNull());
});

it('Enter on a focused button of the question does what the button says, not Save', async () => {
  fireEvent.keyDown(document.body, { key: 'w', ctrlKey: true });
  const dialog = await screen.findByRole('dialog');
  expect(fireEvent.keyDown(within(dialog).getByRole('button', { name: 'Cancel' }), { key: 'Enter' })).toBe(true);
  await act(async () => {});
  expect(client.viewer.save).not.toHaveBeenCalled();
});

it('typing does not update the whole window for every letter', async () => {
  const before = editor.workspace;
  fireEvent.change(screen.getByLabelText('Editor'), { target: { value: 'typed text!' } });
  fireEvent.change(screen.getByLabelText('Editor'), { target: { value: 'typed text!!' } });
  expect(editor.workspace).toBe(before);
});

it('closing the app asks about unsaved text and quits only when it is dealt with', async () => {
  const ask = vi.fn(async () => false);
  const { rerender } = renderHook(({ unsaved }) => useUnsavedEditsGuard(client, unsaved, ask), { initialProps: { unsaved: false } });
  expect(client.system.editorUnsaved).toHaveBeenLastCalledWith(false);
  rerender({ unsaved: true });
  await waitFor(() => expect(events['desktop:unsaved-edits']).toBeTruthy());
  client.system.editorUnsaved.mockClear();
  await events['desktop:unsaved-edits']();
  expect(client.system.editorUnsaved).toHaveBeenCalledWith(true); // a second X asks again
  expect(client.system.quit).not.toHaveBeenCalled();
  ask.mockResolvedValue(true);
  await events['desktop:unsaved-edits']();
  expect(client.system.quit).toHaveBeenCalledTimes(1);
});
