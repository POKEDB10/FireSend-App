// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const client = vi.hoisted(() => ({ transfer: {}, remote: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
const { default: RemoteUrlUploadModal } = await import('../components/RemoteUrlUploadModal.jsx');
const { default: PermissionsModal } = await import('../components/PermissionsModal.jsx');

beforeEach(() => {
  client.transfer = { probeRemoteUrl: vi.fn(async (url) => ({ filename: url.split('/').pop(), totalSize: 5 })), enqueueRemoteUrl: vi.fn(async () => ({ id: 't1' })) };
  client.remote = { setPermissions: vi.fn(async () => true) };
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const address = () => screen.getByPlaceholderText('https://example.com/file.zip');
const type = (value) => { fireEvent.change(address(), { target: { value } }); fireEvent.blur(address()); };
const start = () => fireEvent.click(screen.getByRole('button', { name: 'Upload' }));
const sent = () => client.transfer.enqueueRemoteUrl.mock.calls.at(-1);

it('the sign-in of one site is not sent to the next one', async () => {
  const props = { remoteDir: '/srv', onClose: vi.fn() };
  const { rerender } = render(<RemoteUrlUploadModal open {...props} />);
  type('https://one.test/a.bin');
  fireEvent.click(screen.getByRole('button', { name: 'Add sign-in' }));
  fireEvent.change(screen.getByLabelText('User name'), { target: { value: 'me' } });
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'secret' } });
  start();
  await waitFor(() => expect(props.onClose).toHaveBeenCalledTimes(1));
  rerender(<RemoteUrlUploadModal open={false} {...props} />);
  rerender(<RemoteUrlUploadModal open {...props} />);
  type('https://two.test/b.bin');
  start();
  await waitFor(() => expect(client.transfer.enqueueRemoteUrl).toHaveBeenCalledTimes(2));
  expect(sent()[2]).toMatchObject({ httpAuthUsername: undefined, httpAuthPassword: undefined });
});

it('a changed address gets its own file name; a name typed by the user stays', async () => {
  render(<RemoteUrlUploadModal open remoteDir="/srv" onClose={vi.fn()} />);
  type('https://one.test/a.bin');
  await screen.findByDisplayValue('a.bin');
  type('https://one.test/b.bin');
  await screen.findByDisplayValue('b.bin');
  fireEvent.change(screen.getByDisplayValue('b.bin'), { target: { value: 'mine.bin' } });
  type('https://one.test/c.bin');
  await waitFor(() => expect(client.transfer.probeRemoteUrl).toHaveBeenCalledTimes(3));
  expect(screen.getByDisplayValue('mine.bin')).toBeTruthy();
});

it('a slow answer for the address before is not used', async () => {
  const answers = {};
  client.transfer.probeRemoteUrl = vi.fn((url) => new Promise((resolve) => { answers[url] = resolve; }));
  render(<RemoteUrlUploadModal open remoteDir="/srv" onClose={vi.fn()} />);
  type('https://one.test/slow.bin');
  type('https://one.test/new.bin');
  await act(async () => answers['https://one.test/new.bin']({ filename: 'new.bin' }));
  await act(async () => answers['https://one.test/slow.bin']({ filename: 'slow.bin' }));
  expect(screen.getByDisplayValue('new.bin')).toBeTruthy();
});

it('a new owner for a whole folder keeps the permissions of the files in it', async () => {
  const open = async (change) => {
    render(<PermissionsModal isOpen isDir onClose={vi.fn()} remotePath="/srv/www" entryName="www" initialPermissions={0o755} initialUid={0} initialGid={0} />);
    change?.();
    fireEvent.click(screen.getByRole('checkbox', { name: /Apply to everything inside/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Apply changes' }));
    await waitFor(() => expect(client.remote.setPermissions).toHaveBeenCalled());
    const options = client.remote.setPermissions.mock.calls.at(-1)[1];
    cleanup();
    return options;
  };
  const owner = () => {
    fireEvent.click(screen.getByRole('checkbox', { name: /Change owner or group/ }));
    fireEvent.change(screen.getAllByDisplayValue('0')[0], { target: { value: '33' } });
  };
  expect(await open(owner)).toMatchObject({ uid: 33, mode: null, recursive: true });
  expect(await open(() => { owner(); fireEvent.click(screen.getByRole('button', { name: '644 (File)' })); })).toMatchObject({ uid: 33, mode: 0o644 });
  expect(await open()).toMatchObject({ uid: null, mode: 0o755, recursive: true });
});

it('uploads through this PC without offering server commands on other server types', async () => {
  render(<RemoteUrlUploadModal open sftp={false} remoteDir="/srv" onClose={vi.fn()} />);
  expect(screen.queryAllByRole('radio')).toHaveLength(0);
  type('https://one.test/a.bin');
  start();
  await waitFor(() => expect(sent()[2].preferServerExec).toBe(false));
});

it('the sign-in fields take nothing before there is an address', () => {
  render(<RemoteUrlUploadModal open remoteDir="/srv" onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole('button', { name: 'Add sign-in' }));
  expect(screen.getByLabelText('Password').disabled).toBe(true);
  type('https://one.test/a.bin');
  expect(screen.getByLabelText('Password').disabled).toBe(false);
});

it('a name typed while the website is being asked stays', async () => {
  let answer;
  client.transfer.probeRemoteUrl = vi.fn(() => new Promise((resolve) => { answer = resolve; }));
  render(<RemoteUrlUploadModal open remoteDir="/srv" profileId="p1" onClose={vi.fn()} />);
  type('https://one.test/a.bin');
  fireEvent.change(screen.getByLabelText('Name on the server'), { target: { value: 'mine.bin' } });
  await act(async () => answer({ filename: 'a.bin' }));
  start();
  await waitFor(() => expect(sent()[2]).toMatchObject({ filename: 'mine.bin', profileId: 'p1' }));
});

it('a sign-in typed for an address without https is not sent to another website', async () => {
  render(<RemoteUrlUploadModal open remoteDir="/srv" onClose={vi.fn()} />);
  const password = () => screen.getByLabelText('Password');
  type('one.test/a.bin');
  fireEvent.click(screen.getByRole('button', { name: 'Add sign-in' }));
  fireEvent.change(password(), { target: { value: 'secret' } });
  type('https://two.test/b.bin');
  start();
  await screen.findByText(/The sign-in was for https:\/\/one\.test/);
  expect(client.transfer.enqueueRemoteUrl).not.toHaveBeenCalled();
  // The same address, now complete, keeps it.
  type('one.test/a.bin');
  fireEvent.change(password(), { target: { value: 'secret' } });
  type('https://one.test/a.bin');
  start();
  await waitFor(() => expect(sent()[2]).toMatchObject({ httpAuthPassword: 'secret' }));
});
