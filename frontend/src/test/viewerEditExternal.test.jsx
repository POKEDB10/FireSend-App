// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const { client, listen } = vi.hoisted(() => ({ client: { viewer: {} }, listen: vi.fn() }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('../components/Editor.jsx', () => ({ default: () => <div>Editor</div> }));

import UniversalViewer from '../viewers/UniversalViewer.jsx';

const path = '/srv/notes.txt';
const localPath = 'C:/Temp/notes.txt';
const editId = 'edit-1';
const startText = 'Editing in another app. Each save there is uploaded to the server.';
const keptText = `Stopped. Your last changes did not reach the server; your copy is kept at ${localPath}.`;
const unlisten = vi.fn();

beforeEach(() => {
  unlisten.mockClear();
  listen.mockReset().mockResolvedValue(unlisten);
  Object.assign(client.viewer, {
    open: vi.fn().mockResolvedValue({ size: 0 }),
    readRange: vi.fn().mockResolvedValue({ bytes: [] }),
    editExternal: vi.fn().mockResolvedValue({ editId, localPath }),
    openWith: vi.fn().mockResolvedValue({ editId, localPath }),
    editExternalStop: vi.fn().mockResolvedValue({ editId }),
  });
});
afterEach(cleanup);

const button = (name) => screen.getByRole('button', { name });

function renderFile(file = { source: 'remote', remotePath: path, profileId: 'p1' }) {
  return render(<UniversalViewer tabId="tab-1" active file={file} />);
}

async function startEdit() {
  const view = renderFile();
  fireEvent.click(button('Edit in another app'));
  await screen.findByText(startText);
  return view;
}

function emit(state, fields = {}) {
  expect(listen).toHaveBeenCalledWith('edit-external:state', expect.any(Function));
  const handler = listen.mock.lastCall[1];
  act(() => handler({ payload: { editId, path, localPath, state, ...fields } }));
}

it('opens in the default app using the tab server and disables the buttons during launch', async () => {
  let finish;
  client.viewer.editExternal.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  renderFile();
  fireEvent.click(button('Edit in another app'));
  expect(client.viewer.editExternal).toHaveBeenCalledWith('remote', path, 'p1');
  expect(button('Edit in another app').disabled).toBe(true);
  expect(button('Open with...').disabled).toBe(true);

  await act(async () => { finish({ editId, localPath }); });
  expect(screen.getByText(startText)).toBeTruthy();
  expect(button('Edit in another app').disabled).toBe(true);
  expect(button('Open with...').disabled).toBe(false);
});

it('shows the last upload only for this tab’s edit', async () => {
  await startEdit();
  const at = Date.UTC(2026, 0, 1, 12);
  emit('uploaded', { editId: 'other-edit', at });
  expect(screen.getByText(startText)).toBeTruthy();
  emit('uploaded', { at });
  expect(screen.getByText(`Editing in another app. Last upload: ${new Date(at).toLocaleTimeString()}`)).toBeTruthy();
});

it('shows conflict and upload failures with the local copy path', async () => {
  await startEdit();
  emit('conflict');
  expect(screen.getByRole('alert').textContent).toContain(`The file changed on the server, so your saves are no longer uploaded. Your copy is at ${localPath}.`);
  emit('failed', { error: 'Permission denied' });
  expect(screen.getByRole('alert').textContent).toContain(`Upload failed: Permission denied. Your copy is kept at ${localPath}.`);
});

it('stops the edit and shows the kept path from the response', async () => {
  client.viewer.editExternalStop.mockResolvedValueOnce({ editId, keptPath: localPath });
  const view = await startEdit();
  fireEvent.click(button('Stop'));
  expect(client.viewer.editExternalStop).toHaveBeenCalledWith(editId);
  expect(await screen.findByText(keptText)).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
  expect(button('Edit in another app').disabled).toBe(false);
  view.unmount();
  expect(client.viewer.editExternalStop).toHaveBeenCalledTimes(1);
});

it.each([true, false])('ends the edit on a stopped event with kept=%s', async (kept) => {
  await startEdit();
  emit('stopped', { kept });
  expect(Boolean(screen.queryByText(keptText))).toBe(kept);
  expect(screen.queryByText(startText)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
});

it('stops an active edit and unlistens when the tab closes', async () => {
  const view = await startEdit();
  view.unmount();
  expect(client.viewer.editExternalStop).toHaveBeenCalledWith(editId);
  expect(unlisten).toHaveBeenCalledTimes(1);
});

it('stops a remote edit whose launch finishes after the tab closes', async () => {
  let finish;
  client.viewer.editExternal.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const view = renderFile();
  fireEvent.click(button('Edit in another app'));
  view.unmount();
  await act(async () => { finish({ editId, localPath }); });
  expect(client.viewer.editExternalStop).toHaveBeenCalledWith(editId);
  expect(unlisten).toHaveBeenCalledTimes(1);
});

it.each([
  ['report.docx', ' LibreOffice (free) can open this type.'],
  ['notes.xyz', ''],
])('shows the no-app error for %s', async (name, hint) => {
  const message = `No app on this computer opens .${name.split('.').pop()} files.`;
  client.viewer.editExternal.mockRejectedValueOnce(Object.assign(new Error(message), { code: 'NO_APP_FOR_TYPE' }));
  renderFile({ source: 'remote', remotePath: `/srv/${name}`, profileId: 'p1' });
  fireEvent.click(button('Edit in another app'));
  expect((await screen.findByRole('alert')).textContent).toBe(message + hint);
});

it('opens a local file in place without an edit status or watcher', async () => {
  client.viewer.editExternal.mockResolvedValueOnce({ localPath });
  const view = renderFile({ source: 'local', localPath });
  fireEvent.click(button('Edit in another app'));
  await waitFor(() => expect(button('Edit in another app').disabled).toBe(false));
  expect(client.viewer.editExternal).toHaveBeenCalledWith('local', localPath, null);
  expect(screen.queryByText(startText)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
  expect(listen).not.toHaveBeenCalled();
  view.unmount();
  expect(client.viewer.editExternalStop).not.toHaveBeenCalled();
});

it('opens the OS app chooser using the tab server', async () => {
  renderFile();
  fireEvent.click(button('Open with...'));
  expect(client.viewer.openWith).toHaveBeenCalledWith('remote', path, 'p1');
  expect(await screen.findByText(startText)).toBeTruthy();
});

it('preserves the backend error when opening the chooser fails', async () => {
  const message = "FireSend won't open x.sh in another app: this file type can run programs.";
  client.viewer.openWith.mockRejectedValueOnce(new Error(message));
  renderFile({ source: 'remote', remotePath: '/srv/x.sh', profileId: 'p1' });
  fireEvent.click(button('Open with...'));
  expect((await screen.findByRole('alert')).textContent).toBe(message);
});
