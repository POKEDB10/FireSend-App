// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const transfer = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ transfer }) }));
const { default: RemoteUrlUploadModal } = await import('../components/RemoteUrlUploadModal.jsx');

beforeEach(() => {
  // Real shape: transfer_enqueue_remote_url returns the queued transfer; only its id is read here.
  Object.assign(transfer, { probeRemoteUrl: vi.fn(), enqueueRemoteUrl: vi.fn(async () => ({ id: 't-url-1' })) });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const button = (name) => within(screen.getByRole('dialog')).getByRole('button', { name });

// Spaces can be part of a password or token, so the field is sent exactly as typed (the username is still trimmed).
it('the HTTP password or token is sent exactly as typed, spaces included', async () => {
  render(<RemoteUrlUploadModal open profileId="p1" remoteDir="/srv/www" onClose={vi.fn()} />);
  fireEvent.change(screen.getByPlaceholderText('https://example.com/file.zip'), { target: { value: 'https://example.test/a.bin' } });
  fireEvent.click(button('Add sign-in'));
  expect(screen.getByText(/the file always comes through this PC/)).toBeTruthy();
  fireEvent.change(screen.getByLabelText('User name'), { target: { value: ' test-user ' } });
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: ' pass phrase ' } });
  fireEvent.click(button('Upload'));
  await waitFor(() => expect(transfer.enqueueRemoteUrl).toHaveBeenCalledWith('https://example.test/a.bin', '/srv/www', { profileId: 'p1', filename: undefined, preferServerExec: true, httpAuthUsername: 'test-user', httpAuthPassword: ' pass phrase ' }));
});

it('a sign-in never goes to another website than the one it was typed for', async () => {
  render(<RemoteUrlUploadModal open remoteDir="/srv" onClose={vi.fn()} />);
  const address = screen.getByPlaceholderText('https://example.com/file.zip');
  const go = (value) => fireEvent.change(address, { target: { value } });
  go('https://one.test/a.bin');
  fireEvent.click(button('Add sign-in'));
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'secret' } });
  go('https://two.test/a.bin');
  fireEvent.click(button('Upload'));
  await screen.findByText(/The sign-in was for https:\/\/one\.test/);
  expect(transfer.enqueueRemoteUrl).not.toHaveBeenCalled();
  expect(screen.getByLabelText('Password').value).toBe('');
  // Another file of the same website keeps it.
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'other' } });
  go('https://two.test/b.bin');
  fireEvent.click(button('Upload'));
  await waitFor(() => expect(transfer.enqueueRemoteUrl).toHaveBeenCalledWith('https://two.test/b.bin', '/srv', expect.objectContaining({ httpAuthPassword: 'other' })));
});

it('going into one sign-in field for another website, or the open http one, empties both', async () => {
  render(<RemoteUrlUploadModal open remoteDir="/srv" onClose={vi.fn()} />);
  const go = (value) => fireEvent.change(screen.getByPlaceholderText('https://example.com/file.zip'), { target: { value } });
  const user = () => screen.getByLabelText('User name');
  const password = () => screen.getByLabelText('Password');
  go('https://one.test/a.bin');
  fireEvent.click(button('Add sign-in'));
  for (const next of ['https://two.test/a.bin', 'http://two.test/a.bin']) {
    fireEvent.change(user(), { target: { value: 'anna' } });
    fireEvent.change(password(), { target: { value: 'secret' } });
    go(next);
    fireEvent.focus(user());
    expect([user().value, password().value], next).toEqual(['', '']);
  }
});
