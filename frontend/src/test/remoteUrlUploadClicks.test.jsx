// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

const transfer = vi.hoisted(() => ({}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => ({ transfer }) }));
const { default: RemoteUrlUploadModal } = await import('../components/RemoteUrlUploadModal.jsx');

// Real shape: types/generated/RemoteUrlProbeResponse.ts.
const probe = { url: 'https://example.test/pkg.tar.gz', filename: 'pkg.tar.gz', totalSize: 5242880, mimeType: 'application/gzip', acceptRanges: true };
beforeEach(() => {
  Object.assign(transfer, {
    probeRemoteUrl: vi.fn(async () => probe),
    enqueueRemoteUrl: vi.fn(async () => ({ id: 't-url-1' })),
  });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); delete navigator.clipboard; });

function setup(props = {}) {
  const cb = { onClose: vi.fn(), onUploadEnqueued: vi.fn() };
  render(<RemoteUrlUploadModal open profileId="p1" remoteDir="/srv/www" {...cb} {...props} />);
  return cb;
}
const urlField = () => screen.getByPlaceholderText('https://example.com/file.zip');
const button = (name) => within(screen.getByRole('dialog')).getByRole('button', { name });
const start = () => button('Upload');

it('Check and Upload are off until there is a link; the target folder is shown', () => {
  setup();
  expect(screen.getByText('/srv/www/downloaded_file.bin').tagName).toBe('CODE');
  expect(button('Check').disabled).toBe(true);
  expect(start().disabled).toBe(true);
  fireEvent.change(urlField(), { target: { value: '  https://example.test/a.bin ' } });
  expect(button('Check').disabled).toBe(false);
  expect(start().disabled).toBe(false);
});

it('Check shows the detected name, size and type, and fills the file name', async () => {
  setup();
  fireEvent.change(urlField(), { target: { value: 'https://example.test/pkg.tar.gz' } });
  fireEvent.click(button('Check'));
  expect((await screen.findByRole('status')).textContent).toBe('pkg.tar.gz, 5.2 MB, application/gzip');
  expect(transfer.probeRemoteUrl).toHaveBeenCalledWith('https://example.test/pkg.tar.gz');
  // An interrupted upload from an address starts again, whatever its server can do.
  expect(screen.queryByText('Resumable')).toBeNull();
  expect(screen.getByDisplayValue('pkg.tar.gz')).toBeTruthy();
  expect(screen.getByText('/srv/www/pkg.tar.gz').tagName).toBe('CODE');
});

it('a failed probe shows a warning and still lets you start', async () => {
  transfer.probeRemoteUrl.mockRejectedValueOnce(new Error('HTTP 404'));
  setup();
  fireEvent.change(urlField(), { target: { value: 'https://example.test/missing' } });
  fireEvent.click(button('Check'));
  await screen.findByText('The website did not answer the question for name and size: HTTP 404. You can still start the upload.');
  expect(start().disabled).toBe(false);
});

it('Paste reads the clipboard, fills the link and probes it', async () => {
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { readText: vi.fn(async () => '  https://example.test/pkg.tar.gz\n') } });
  setup();
  fireEvent.click(button('Paste'));
  await waitFor(() => expect(transfer.probeRemoteUrl).toHaveBeenCalledWith('https://example.test/pkg.tar.gz'));
  expect(urlField().value).toBe('https://example.test/pkg.tar.gz');
});

it('Upload queues the link into the folder with the defaults, reports it and closes', async () => {
  const cb = setup();
  fireEvent.change(urlField(), { target: { value: ' https://example.test/a.bin ' } });
  fireEvent.click(start());
  await waitFor(() => expect(cb.onClose).toHaveBeenCalledTimes(1));
  expect(transfer.enqueueRemoteUrl).toHaveBeenCalledWith('https://example.test/a.bin', '/srv/www', { profileId: 'p1', filename: undefined, preferServerExec: true, httpAuthUsername: undefined, httpAuthPassword: undefined });
  expect(cb.onUploadEnqueued).toHaveBeenCalledWith({ id: 't-url-1' });
});

it('the file name, Through this PC and sign-in fields go into the request', async () => {
  setup();
  fireEvent.change(urlField(), { target: { value: 'https://example.test/a.bin' } });
  fireEvent.change(screen.getByPlaceholderText('downloaded_file.bin'), { target: { value: 'b.bin' } });
  fireEvent.click(screen.getByRole('radio', { name: /Through this PC/ }));
  expect(screen.queryByLabelText('User name')).toBeNull();
  fireEvent.click(button('Add sign-in'));
  fireEvent.change(screen.getByLabelText('User name'), { target: { value: 'test-user' } });
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'test-token' } });
  fireEvent.click(start());
  await waitFor(() => expect(transfer.enqueueRemoteUrl).toHaveBeenCalledWith('https://example.test/a.bin', '/srv/www', { profileId: 'p1', filename: 'b.bin', preferServerExec: false, httpAuthUsername: 'test-user', httpAuthPassword: 'test-token' }));
  fireEvent.click(button('Hide sign-in'));
  expect(screen.queryByLabelText('Password')).toBeNull();
});

it('a failed enqueue shows the error and keeps the dialog open', async () => {
  transfer.enqueueRemoteUrl.mockRejectedValueOnce(new Error('No SSH session'));
  const cb = setup();
  fireEvent.change(urlField(), { target: { value: 'https://example.test/a.bin' } });
  fireEvent.click(start());
  await screen.findByText('No SSH session');
  expect(cb.onClose).not.toHaveBeenCalled();
  expect(cb.onUploadEnqueued).not.toHaveBeenCalled();
});

it('Cancel, Close and the backdrop close without queueing', () => {
  const cb = setup();
  fireEvent.click(button('Cancel'));
  fireEvent.click(button('Close'));
  fireEvent.click(screen.getByRole('dialog').parentElement);
  expect(cb.onClose).toHaveBeenCalledTimes(3);
  expect(transfer.enqueueRemoteUrl).not.toHaveBeenCalled();
});
