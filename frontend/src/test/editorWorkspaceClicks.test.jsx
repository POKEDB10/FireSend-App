// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, createEvent, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

// The file viewer (CodeMirror, previews) has its own tests; here it only marks which tab it shows.
vi.mock('../viewers/UniversalViewer.jsx', () => ({ default: ({ file, active }) => <div data-testid={`viewer-${file.tabId}`} data-active={String(active)} /> }));
const { default: RemoteEditorWorkspace } = await import('../components/RemoteEditorWorkspace.jsx');

afterEach(() => { cleanup(); vi.restoreAllMocks(); window.localStorage.clear(); });

const tab = (tabId, name, extra = {}) => ({ tabId, name, remotePath: `/srv/app/${name}`, isDirty: false, ...extra });
const workspace = { tabs: [tab('t1', 'index.js'), tab('t2', 'notes.md', { isDirty: true })], activeTabId: 't1' };

function setup(props = {}) {
  const cb = { onActivateTab: vi.fn(), onCloseTab: vi.fn(), onReorderTab: vi.fn(), onMoveTab: vi.fn(), onFetchTab: vi.fn(), onRunTabAction: vi.fn(), onRunWorkspaceAction: vi.fn(), onResolveDirtyPrompt: vi.fn() };
  render(<RemoteEditorWorkspace windowId="editor-1" workspace={workspace} {...cb} {...props} />);
  return cb;
}
const button = (name) => screen.getByRole('button', { name });
const tabEl = (name) => screen.getByText(name, { selector: 'span' }).closest('[role="tab"]');
const openPalette = () => { fireEvent.click(button('Commands (Ctrl+Shift+P)')); return screen.getByPlaceholderText('Type a command...'); };

it('nothing renders without tabs; with tabs each file gets a viewer and the active one is marked', () => {
  const { container } = render(<RemoteEditorWorkspace workspace={{ tabs: [], activeTabId: null }} />);
  expect(container.innerHTML).toBe('');
  cleanup();
  setup();
  expect(screen.getByTestId('viewer-t1').dataset.active).toBe('true');
  expect(screen.getByTestId('viewer-t2').dataset.active).toBe('false');
});

it('clicking a tab or pressing Enter on it activates it; its close button closes only that tab', () => {
  const cb = setup();
  expect(screen.getAllByRole('button', { name: /Ctrl\+Shift\+P/ })).toHaveLength(1);
  expect(within(tabEl('notes.md')).getByTitle('Not saved').textContent).toBe('');
  expect(within(tabEl('index.js')).queryByTitle('Not saved')).toBeNull();
  fireEvent.click(tabEl('notes.md'));
  fireEvent.keyDown(tabEl('notes.md'), { key: 'Enter' });
  expect(cb.onActivateTab.mock.calls).toEqual([['t2'], ['t2']]);
  fireEvent.click(within(tabEl('notes.md')).getByRole('button', { name: 'Close tab (Ctrl+W)' }));
  expect(cb.onCloseTab).toHaveBeenCalledWith('t2');
  expect(cb.onActivateTab).toHaveBeenCalledTimes(2);
});

it('the command palette filters commands and runs a tab command on the active tab', async () => {
  const cb = setup();
  const input = openPalette();
  fireEvent.change(input, { target: { value: 'reload' } });
  expect(screen.queryByRole('button', { name: 'Save (Ctrl+S)' })).toBeNull();
  fireEvent.click(button('Reload (Ctrl+R)'));
  await waitFor(() => expect(cb.onRunTabAction).toHaveBeenCalledWith('t1', 'reload'));
  expect(screen.queryByPlaceholderText('Type a command...')).toBeNull();
});

it('in the palette the arrow keys move the choice, Enter runs it and Escape closes it', async () => {
  const cb = setup();
  let input = openPalette();
  fireEvent.change(input, { target: { value: 'tabs' } });
  fireEvent.keyDown(input, { key: 'ArrowDown' });
  fireEvent.keyDown(input, { key: 'Enter' });
  await waitFor(() => expect(cb.onRunWorkspaceAction).toHaveBeenCalledWith('closeTabsToRight'));
  input = openPalette();
  fireEvent.keyDown(input, { key: 'Escape' });
  expect(screen.queryByPlaceholderText('Type a command...')).toBeNull();
  fireEvent.keyDown(document.body, { key: 'p', ctrlKey: true, shiftKey: true });
  expect(screen.getByPlaceholderText('Type a command...')).toBeTruthy();
});

it('the tab menu closes, closes others / to the right / saved tabs and reloads, each for that tab', () => {
  const cb = setup();
  const menu = (label) => { fireEvent.contextMenu(tabEl('notes.md'), { clientX: 5, clientY: 5 }); fireEvent.click(screen.getByText(label).closest('button')); };
  menu('Close tab');
  menu('Close other tabs');
  menu('Close tabs to the right');
  menu('Close saved tabs');
  menu('Reload tab');
  expect(cb.onCloseTab).toHaveBeenCalledWith('t2');
  expect(cb.onRunWorkspaceAction.mock.calls).toEqual([['closeOtherTabs', 't2'], ['closeTabsToRight', 't2'], ['closeAllSavedTabs']]);
  expect(cb.onRunTabAction).toHaveBeenCalledWith('t2', 'reload');
  expect(screen.queryByText('Reload tab')).toBeNull();
});

it('the tab menu copies the full path and the file name', () => {
  const writeText = vi.fn(() => Promise.resolve());
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
  setup();
  fireEvent.contextMenu(tabEl('notes.md'), { clientX: 5, clientY: 5 });
  fireEvent.click(screen.getByText('Copy full path').closest('button'));
  fireEvent.contextMenu(tabEl('notes.md'), { clientX: 5, clientY: 5 });
  fireEvent.click(screen.getByText('Copy file name').closest('button'));
  expect(writeText.mock.calls).toEqual([['/srv/app/notes.md'], ['notes.md']]);
  delete navigator.clipboard;
});

it('the unsaved-changes prompt sends save, discard or cancel', () => {
  const cb = setup({ dirtyPrompt: { title: 'Unsaved changes', message: 'notes.md has unsaved changes.', saveLabel: 'Save', discardLabel: "Don't Save", cancelLabel: 'Cancel', busy: false } });
  const dialog = screen.getByRole('dialog');
  within(dialog).getByRole('button', { name: 'Save' }).focus();
  fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(document.activeElement.textContent).toBe('Cancel'); // Tab stays in the question
  fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
  fireEvent.click(within(dialog).getByRole('button', { name: "Don't Save" }));
  fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
  expect(cb.onResolveDirtyPrompt.mock.calls).toEqual([['save'], ['discard'], ['cancel']]);
});

const dataTransfer = () => {
  const data = {};
  return { data, dropEffect: 'none', get types() { return Object.keys(data); }, setData: (type, value) => { data[type] = value; }, getData: (type) => data[type] || '' };
};
const drag = (type, node, transfer, place = {}) => {
  const event = createEvent[type](node, { dataTransfer: transfer });
  Object.entries(place).forEach(([key, value]) => Object.defineProperty(event, key, { value }));
  fireEvent(node, event);
};

it('a dragged tab lands in front of the tab it is dropped on, and one from another window is fetched', () => {
  const cb = setup();
  const box = (left) => () => ({ left, width: 100 });
  tabEl('index.js').getBoundingClientRect = box(0);
  tabEl('notes.md').getBoundingClientRect = box(100);
  const transfer = dataTransfer();
  drag('dragStart', tabEl('notes.md'), transfer);
  drag('dragOver', tabEl('index.js'), transfer, { clientX: 20 });
  expect(tabEl('index.js').dataset.drop).toBe('before');
  drag('drop', tabEl('index.js'), transfer, { clientX: 20 });
  expect(cb.onReorderTab).toHaveBeenCalledWith('t2', 0);
  expect(tabEl('index.js').dataset.drop).toBeUndefined();
  transfer.setData(Object.keys(transfer.data)[0], JSON.stringify({ windowId: 'editor-2', tabId: 't9' }));
  drag('drop', tabEl('index.js'), transfer, { clientX: 20 });
  expect(cb.onFetchTab).toHaveBeenCalledWith('editor-2', 't9', 0);
});

it('a tab let go outside the window gets a window of its own there; inside, or taken by another window, it does not', () => {
  const cb = setup();
  const transfer = dataTransfer();
  const outside = { clientX: 5000, clientY: 200, screenX: 5100, screenY: 300 };
  drag('dragEnd', tabEl('notes.md'), transfer, { ...outside, clientX: 200 });
  drag('dragEnd', tabEl('notes.md'), { ...transfer, dropEffect: 'move' }, outside);
  expect(cb.onMoveTab).not.toHaveBeenCalled();
  drag('dragEnd', tabEl('notes.md'), transfer, outside);
  expect(cb.onMoveTab).toHaveBeenCalledWith('t2', { at: [5020, 260] });
});

it('the middle button closes a tab; Ctrl+number and Ctrl+Shift+T go to a tab and bring a closed one back', () => {
  const cb = setup();
  fireEvent(tabEl('notes.md'), new MouseEvent('auxclick', { bubbles: true, button: 1 }));
  expect(cb.onCloseTab).toHaveBeenCalledWith('t2');
  fireEvent.keyDown(document.body, { key: '2', ctrlKey: true });
  fireEvent.keyDown(document.body, { key: 'T', ctrlKey: true, shiftKey: true });
  expect(cb.onRunWorkspaceAction.mock.calls).toEqual([['tab2'], ['reopenTab']]);
});

it('the tab menu moves a tab to a new window', () => {
  const cb = setup();
  fireEvent.contextMenu(tabEl('notes.md'), { clientX: 5, clientY: 5 });
  fireEvent.click(screen.getByText('Move to a new window').closest('button'));
  expect(cb.onMoveTab).toHaveBeenCalledWith('t2');
});
