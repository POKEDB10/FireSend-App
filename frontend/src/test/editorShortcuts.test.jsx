// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const client = vi.hoisted(() => ({ viewer: {}, native: {}, system: {} }));
const seen = vi.hoisted(() => ({ props: null }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../components/Editor.jsx', async (original) => {
  const { default: Editor } = await original();
  return { default: (props) => { seen.props = props; return <Editor {...props} />; } };
});
const { default: RemoteEditorWorkspace } = await import('../components/RemoteEditorWorkspace.jsx');
const { default: useEditorWorkspace } = await import('../hooks/useEditorWorkspace.js');

let editor;
function Host() {
  editor = useEditorWorkspace();
  return (
    <RemoteEditorWorkspace
      workspace={editor.workspace}
      dirtyPrompt={editor.dirtyPrompt}
      onUpdateTab={editor.updateTab}
      onRegisterController={editor.registerController}
      onRunTabAction={editor.runTabAction}
      onRunWorkspaceAction={editor.runWorkspaceAction}
    />
  );
}

beforeEach(async () => {
  const text = 'one\ntwo\nthree';
  Object.assign(client.viewer, {
    open: vi.fn(async (source, path) => ({ source, path, name: 'notes.txt', extension: 'txt', mime: 'text/plain', viewerKind: 'text', size: text.length, large: false, binary: false })),
    readRange: vi.fn(async ({ path, offset }) => ({ path, offset, totalSize: text.length, bytes: Array.from(new TextEncoder().encode(text)), eof: true })),
    cleanupTemp: vi.fn(async () => null),
  });
  render(<Host />);
  act(() => { editor.openFile({ source: 'remote', remotePath: '/srv/notes.txt', name: 'notes.txt' }); });
  await waitFor(() => expect(document.querySelector('.cm-content')).not.toBeNull());
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); });

const press = async (key) => { await act(async () => { fireEvent.keyDown(document.body, { key, ctrlKey: true }); }); };

it('shows the cursor position and the loaded file format', () => {
  const status = document.querySelector('.fs-full-editor-status');
  expect([...status.children].map((item) => item.textContent)).toEqual(['Ln 1, Col 1', 'text', 'UTF-8', 'LF']);
  act(() => seen.props.ref.current.getView().dispatch({ selection: { anchor: 5 } }));
  expect(status.firstElementChild.textContent).toBe('Ln 2, Col 2');
});

it('Ctrl+F opens the search of the file and Ctrl+G asks for a line', async () => {
  await press('f');
  expect(document.querySelector('.cm-search')).not.toBeNull();
  await press('g');
  expect(document.querySelector('.cm-gotoLine, .cm-dialog')).not.toBeNull();
});

it('Ctrl+plus, minus and 0 change the text size', async () => {
  await press('+');
  await press('+');
  expect(seen.props.zoomPercent).toBe(120);
  await press('-');
  expect(seen.props.zoomPercent).toBe(110);
  await press('0');
  expect(seen.props.zoomPercent).toBe(100);
});

it('Ctrl+Z and Ctrl+Y reach the text itself', () => {
  expect(fireEvent.keyDown(document.body, { key: 'z', ctrlKey: true })).toBe(true);
  expect(fireEvent.keyDown(document.body, { key: 'y', ctrlKey: true })).toBe(true);
});

it('every file command of the palette does something', async () => {
  const run = (action) => act(async () => { expect(await editor.runTabAction(editor.workspace.tabs[0].tabId, action)).toBe(true); });
  await run('toggleLineWrapping');
  expect(seen.props.lineWrapping).toBe(false);
  await run('toggleReadOnly');
  expect(seen.props.readOnly).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Allow editing' }));
  expect(seen.props.readOnly).toBe(false);
  await run('replace');
  expect(document.querySelector('.cm-search')).not.toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Commands (Ctrl+Shift+P)' }));
  expect(screen.queryByText('Open Diff View')).toBeNull(); // there is no such view
});
