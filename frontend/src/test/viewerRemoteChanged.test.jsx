// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const client = vi.hoisted(() => ({ viewer: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('../components/Editor.jsx', () => ({
  default: ({ value, onChange }) => <textarea aria-label="Editor" value={value} onChange={(event) => onChange(event.target.value)} />,
}));

import UniversalViewer from '../viewers/UniversalViewer.jsx';

const path = '/srv/notes.txt';
const changedMessage = 'Changed on the server since you opened it.';
const openMeta = { source: 'remote', path, name: 'notes.txt', extension: 'txt', viewerKind: 'text', size: 5, mtime: 100 };
const saveInput = { source: 'remote', path, profileId: 'p1', content: 'edited draft', expectedSize: 5, expectedMtime: 100 };

beforeEach(() => {
  Object.assign(client.viewer, {
    open: vi.fn().mockResolvedValue(openMeta),
    readRange: vi.fn().mockResolvedValue({ bytes: Array.from(new TextEncoder().encode('hello')) }),
    save: vi.fn().mockResolvedValue({ size: 9, mtime: 200 }),
  });
});
afterEach(cleanup);

async function editFile(onRegisterController) {
  const onSaved = vi.fn();
  render(<UniversalViewer tabId="tab-1" active file={{ source: 'remote', remotePath: path, profileId: 'p1' }} onSaved={onSaved} onRegisterController={onRegisterController} />);
  fireEvent.change(await screen.findByLabelText('Editor'), { target: { value: saveInput.content } });
  return onSaved;
}

async function editAndSave() {
  const onSaved = await editFile();
  fireEvent.click(screen.getByRole('button', { name: 'Save (Ctrl+S)' }));
  return onSaved;
}

it('uses the tab server and refreshes the expected size and mtime after a save', async () => {
  const onSaved = await editAndSave();
  await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
  expect(client.viewer.open).toHaveBeenCalledWith('remote', path, 'p1');
  expect(client.viewer.save).toHaveBeenNthCalledWith(1, saveInput);

  fireEvent.change(screen.getByLabelText('Editor'), { target: { value: 'second edit' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save (Ctrl+S)' }));
  await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(2));
  expect(client.viewer.save).toHaveBeenNthCalledWith(2, { ...saveInput, content: 'second edit', expectedSize: 9, expectedMtime: 200 });
});

it('shows the conflict dialog and only forces the save after Overwrite', async () => {
  client.viewer.save.mockRejectedValueOnce(new Error(`REMOTE_CHANGED: ${changedMessage}`));
  const register = vi.fn();
  const onSaved = await editFile(register);
  const controller = register.mock.lastCall[1];
  const saveFinished = vi.fn();
  act(() => { controller.save().then(saveFinished); });
  const dialog = within(await screen.findByRole('dialog', { name: 'File changed' }));
  expect(dialog.getByText(changedMessage)).toBeTruthy();
  expect(dialog.getAllByRole('button').map((button) => button.textContent)).toEqual(['Overwrite', 'Cancel']);
  expect(client.viewer.save).toHaveBeenCalledTimes(1);
  expect(saveFinished).not.toHaveBeenCalled();

  fireEvent.click(dialog.getByRole('button', { name: 'Overwrite' }));
  await waitFor(() => expect(saveFinished).toHaveBeenCalledWith(true));
  expect(onSaved).toHaveBeenCalledWith('tab-1');
  expect(client.viewer.save).toHaveBeenNthCalledWith(2, { ...saveInput, force: true });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByText('Not saved')).toBeNull();
  expect(screen.getByRole('button', { name: 'Save (Ctrl+S)' }).disabled).toBe(true);
});

it.each(['Escape', 'Cancel'])('%s closes the conflict dialog and keeps the edits unsaved', async (label) => {
  client.viewer.save.mockRejectedValueOnce(new Error(`REMOTE_CHANGED: ${changedMessage}`));
  const onSaved = await editAndSave();
  const dialog = within(await screen.findByRole('dialog', { name: 'File changed' }));
  const cancel = dialog.getByRole('button', { name: 'Cancel' });
  expect(document.activeElement).toBe(cancel);
  await act(async () => {}); // the dialog listens for keys a moment after it is drawn; a busy computer shows the gap
  if (label === 'Escape') fireEvent.keyDown(cancel, { key: 'Escape' });
  else fireEvent.click(cancel);

  expect(screen.queryByRole('dialog')).toBeNull();
  expect(client.viewer.save).toHaveBeenCalledTimes(1);
  expect(onSaved).not.toHaveBeenCalled();
  expect(screen.getByLabelText('Editor').value).toBe(saveInput.content);
  expect(screen.getByText('Not saved')).toBeTruthy();
});

it('keeps the edits and shows the save error without a conflict dialog for a different error', async () => {
  client.viewer.save.mockRejectedValueOnce(new Error('Permission denied'));
  await editAndSave();
  expect((await screen.findByRole('alert')).textContent).toContain('Could not save: Permission denied.');
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.getByLabelText('Editor').value).toBe(saveInput.content);
  expect(screen.getByText('Not saved')).toBeTruthy();
});

it('a second save waits for the running one and sends only what was typed since', async () => {
  let finishFirst;
  client.viewer.save.mockImplementationOnce(() => new Promise((resolve) => { finishFirst = resolve; }));
  const register = vi.fn();
  await editFile(register);
  const save = () => register.mock.lastCall[1].save();
  const results = vi.fn();
  act(() => { save().then(results); });
  // Closing the tab while the first save runs: the same text is not sent again and nothing "could not be saved".
  act(() => { save().then(results); });
  fireEvent.change(screen.getByLabelText('Editor'), { target: { value: 'typed during the save' } });
  act(() => { save().then(results); save().then(results); });
  await act(async () => {});
  expect(results).not.toHaveBeenCalled();
  expect(client.viewer.save).toHaveBeenCalledTimes(1);

  await act(async () => { finishFirst({ size: 9, mtime: 200 }); });
  await waitFor(() => expect(results.mock.calls).toEqual([[true], [true], [true], [true]]));
  expect(client.viewer.save).toHaveBeenCalledTimes(2);
  expect(client.viewer.save).toHaveBeenLastCalledWith({ ...saveInput, content: 'typed during the save', expectedSize: 9, expectedMtime: 200 });
});

it('omits expectedMtime when the open response has no mtime', async () => {
  client.viewer.open.mockResolvedValueOnce({ ...openMeta, mtime: null });
  const onSaved = await editAndSave();
  await waitFor(() => expect(onSaved).toHaveBeenCalled());
  const input = client.viewer.save.mock.calls[0][0];
  expect(input.expectedSize).toBe(5);
  expect(input).not.toHaveProperty('expectedMtime');
});
