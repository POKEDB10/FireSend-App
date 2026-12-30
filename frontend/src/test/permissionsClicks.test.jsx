// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const remote = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ remote }) }));
const { default: PermissionsModal } = await import('../components/PermissionsModal.jsx');

beforeEach(() => { remote.setPermissions = vi.fn(async () => true); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function setup(props = {}) {
  const cb = { onClose: vi.fn(), onPermissionsUpdated: vi.fn() };
  render(<PermissionsModal isOpen remotePath="/srv/app.sh" entryName="app.sh" initialPermissions={0o640} {...cb} {...props} />);
  return cb;
}
const numeric = () => screen.getByDisplayValue(/^0[0-7]{3}$/);
const boxes = (role) => within(screen.getByText(role).closest('tr')).getAllByRole('checkbox');
const checked = (role) => boxes(role).map((box) => box.checked);
const apply = () => fireEvent.click(screen.getByRole('button', { name: 'Apply changes' }));
const sent = () => remote.setPermissions.mock.calls[0];

it('opens on the entry mode: numeric field, matrix and target name', () => {
  setup();
  expect(numeric().value).toBe('0640');
  expect(checked('Owner')).toEqual([true, true, false]);
  expect(checked('Group')).toEqual([true, false, false]);
  expect(checked('Others')).toEqual([false, false, false]);
  expect(screen.getByText('app.sh').tagName).toBe('CODE');
});

it('without a known mode a file starts at 0644 and a folder at 0755', () => {
  setup({ initialPermissions: null });
  expect(numeric().value).toBe('0644');
  cleanup();
  setup({ initialPermissions: null, isDir: true });
  expect(numeric().value).toBe('0755');
});

it('Apply with nothing changed sends the same mode and no owner, time or recursion change, then closes', async () => {
  const cb = setup();
  apply();
  await waitFor(() => expect(cb.onClose).toHaveBeenCalledTimes(1));
  expect(sent()).toEqual(['/srv/app.sh', { mode: 0o640, uid: null, gid: null, mtime: null, atime: null, recursive: false, applyToSubdirs: true, applyToFiles: true }]);
  expect(cb.onPermissionsUpdated).toHaveBeenCalledTimes(1);
});

it('typing a mode sets the matrix and Apply sends it', async () => {
  setup();
  fireEvent.change(numeric(), { target: { value: '0751' } });
  expect(checked('Owner')).toEqual([true, true, true]);
  expect(checked('Group')).toEqual([true, false, true]);
  expect(checked('Others')).toEqual([false, false, true]);
  apply();
  await waitFor(() => expect(sent()[1].mode).toBe(0o751));
});

it('the presets set the numeric field and the matrix', async () => {
  setup();
  for (const [label, text] of [['755 (Dir)', '0755'], ['777 (Full)', '0777'], ['644 (File)', '0644'], ['600 (Key)', '0600']]) {
    fireEvent.click(screen.getByRole('button', { name: label }));
    expect(numeric().value, label).toBe(text);
  }
  expect(checked('Group')).toEqual([false, false, false]);
  apply();
  await waitFor(() => expect(sent()[1].mode).toBe(0o600));
});

it('matrix boxes change the mode that Apply sends; Owner Read also updates the numeric field', async () => {
  setup();
  fireEvent.click(boxes('Owner')[0]);
  expect(numeric().value).toBe('0240');
  fireEvent.click(boxes('Group')[1]);
  fireEvent.click(boxes('Others')[0]);
  apply();
  await waitFor(() => expect(sent()[1].mode).toBe(0o264));
});

it('Change owner or group shows UID and GID filled from the entry and sends the edited values', async () => {
  setup({ initialUid: 1000, initialGid: 100 });
  expect(screen.queryByPlaceholderText('e.g. 1000')).toBeNull();
  fireEvent.click(screen.getByRole('checkbox', { name: 'Change owner or group' }));
  const [uid, gid] = screen.getAllByPlaceholderText('e.g. 1000');
  expect([uid.value, gid.value]).toEqual(['1000', '100']);
  fireEvent.change(uid, { target: { value: '1001' } });
  apply();
  await waitFor(() => expect(sent()[1]).toMatchObject({ uid: 1001, gid: 100 }));
});

it('a denied owner change says who may do that, keeps the server report and keeps the dialog open; other errors show as they are', async () => {
  const cb = setup({ initialUid: 1000, initialGid: 100 });
  remote.setPermissions.mockRejectedValueOnce(new Error('Permission denied: 2 of 5 failed: /srv/a, /srv/b'));
  fireEvent.click(screen.getByRole('checkbox', { name: 'Change owner or group' }));
  apply();
  await screen.findByText(/only an administrator can give files to another owner.*2 of 5 failed: \/srv\/a, \/srv\/b/);
  expect(cb.onClose).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('checkbox', { name: 'Change owner or group' }));
  remote.setPermissions.mockRejectedValueOnce(new Error('No such file'));
  apply();
  await screen.findByText('No such file');
  expect(cb.onPermissionsUpdated).not.toHaveBeenCalled();
});

it('Set to now sends the current time as mtime and atime', async () => {
  vi.spyOn(Date, 'now').mockReturnValue(1700000000500);
  setup();
  fireEvent.click(screen.getByRole('radio', { name: 'Set to now' }));
  apply();
  await waitFor(() => expect(sent()[1]).toMatchObject({ mtime: 1700000000, atime: 1700000000 }));
});

it('a folder can recurse with a scope; a file has no recurse option', async () => {
  setup();
  expect(screen.queryByRole('checkbox', { name: 'Apply to everything inside' })).toBeNull();
  cleanup();
  setup({ isDir: true, remotePath: '/srv/www', entryName: 'www' });
  expect(screen.queryByRole('radio', { name: 'Apply to files only' })).toBeNull();
  fireEvent.click(screen.getByRole('checkbox', { name: 'Apply to everything inside' }));
  fireEvent.click(screen.getByRole('radio', { name: 'Apply to files only' }));
  apply();
  await waitFor(() => expect(sent()).toEqual(['/srv/www', expect.objectContaining({ recursive: true, applyToSubdirs: false, applyToFiles: true })]));
});

it('Cancel, Close and a click on the backdrop close without saving', () => {
  const cb = setup();
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  fireEvent.click(screen.getByRole('button', { name: 'Close' }));
  fireEvent.click(screen.getByRole('dialog').parentElement);
  fireEvent.click(screen.getByRole('dialog'));
  expect(cb.onClose).toHaveBeenCalledTimes(3);
  expect(remote.setPermissions).not.toHaveBeenCalled();
});
