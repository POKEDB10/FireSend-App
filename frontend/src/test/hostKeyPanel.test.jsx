// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createDesktopClient } from '../client/desktopClient.ts';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { formatDateTime } from '../utils/displayFormat.js';

const host = '[files.example.com]:2222';
const receivedFingerprint = 'a'.repeat(64);
const presentedFingerprint = 'SHA256:presented';
const firstTrusted = Date.UTC(2025, 0, 2, 10);
const lastSeen = Date.UTC(2025, 2, 4, 18);
const mismatch = {
  code: 'HOST_KEY_MISMATCH',
  error: 'HOST_KEY_MISMATCH: received a different host key',
  host,
  port: 2222,
  keyTypePresented: 'ssh-ed25519',
  presentedFingerprint,
  stored: [
    { keyType: 'ssh-rsa', fingerprint: 'SHA256:stored-rsa', firstTrusted, lastSeen },
    { keyType: null, fingerprint: 'SHA256:stored-legacy', firstTrusted: null, lastSeen: null },
  ],
  trustAllowed: false,
  trustRefusedReason: 'This server already trusts a key of this type.',
  knownFingerprint: 'b'.repeat(64),
  receivedFingerprint,
};
const unknown = { code: 'HOST_KEY_UNKNOWN', host, knownFingerprint: '', receivedFingerprint };

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function connect(payload, trustHostKey = vi.fn().mockResolvedValue({ ok: true, data: true })) {
  const open = vi.fn()
    .mockResolvedValueOnce({ ok: false, error: JSON.stringify(payload) })
    .mockResolvedValue({ ok: true, data: { sessionId: 's1', profileId: 'p1' } });
  vi.stubGlobal('__TAURI_INTERNALS__', {
    invoke: (command, args) => (command === 'desktop_settings_get' ? Promise.resolve({ ok: true, data: {} }) : command === 'known_host_trust' ? trustHostKey(args.input) : open(args.input)),
  });
  const onLog = vi.fn();
  render(<DialogProvider><ConnectionSidebar client={createDesktopClient()} creds={null} profiles={[]} onLog={onLog} /></DialogProvider>);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: host } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'deploy' } });
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Connect' })));
  return { open, trustHostKey, onLog };
}

it('shows an unknown key the way other programs write it, and trusts the key it was sent', async () => {
  const { trustHostKey } = await connect({ ...unknown, receivedKeyType: 'ssh-ed25519', receivedFingerprintSha256: 'SHA256:as-ssh-shows-it' });
  expect(screen.getByText('Key of this server (ssh-ed25519)')).toBeTruthy();
  expect(screen.getByText('SHA256:as-ssh-shows-it')).toBeTruthy();
  expect(screen.queryByText(receivedFingerprint)).toBeNull();
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Trust and connect' })));
  expect(trustHostKey).toHaveBeenCalledWith({ host, fingerprint: receivedFingerprint });
});

it('asks in a dialog and shows no error, neither in the form nor in the log', async () => {
  const { onLog, open } = await connect(unknown);
  expect(screen.getByRole('dialog', { name: 'Trust files.example.com:2222?' })).toBeTruthy();
  expect(document.querySelector('.fs-conn-error')).toBeNull();
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Cancel' })));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.querySelector('.fs-conn-error')).toBeNull();
  expect(onLog.mock.calls.some(([, type]) => type === 'error')).toBe(false);
  expect(open).toHaveBeenCalledOnce();
});

it('shows the presented key, stored keys, and the refusal without a Trust button', async () => {
  await connect(mismatch);
  const dialog = screen.getByRole('dialog', { name: 'The key of files.example.com:2222 has changed' });
  expect(dialog.textContent).toContain(`Key of this server (ssh-ed25519)${presentedFingerprint}`);
  expect(dialog.textContent).toContain(`(ssh-rsa)SHA256:stored-rsatrusted ${formatDateTime(firstTrusted)}, last seen ${formatDateTime(lastSeen)}`);
  expect(dialog.textContent).toContain('(unknown type)SHA256:stored-legacytrusted -, last seen -');
  expect(screen.getByText(mismatch.trustRefusedReason)).toBeTruthy();
  expect(screen.queryByRole('button', { name: /Trust/ })).toBeNull();
});

it('points to Trusted servers when the payload leaves the refusal reason empty', async () => {
  await connect({ ...mismatch, trustRefusedReason: null });
  expect(screen.getByText(/remove the old key in Settings > Advanced > Connection/)).toBeTruthy();
});

it('trusts the displayed fingerprint even if the expected fingerprint field was edited', async () => {
  const { open, trustHostKey } = await connect({ ...mismatch, trustAllowed: true, trustRefusedReason: null });
  fireEvent.click(screen.getByText('More options'));
  fireEvent.change(screen.getByLabelText('Expected host key fingerprint'), { target: { value: 'another fingerprint' } });
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Trust the new key' })));
  expect(trustHostKey).toHaveBeenCalledExactlyOnceWith({ host, fingerprint: presentedFingerprint });
  expect(open).toHaveBeenCalledTimes(2);
});

it('shows and trusts the received fingerprint for an unknown key', async () => {
  const { trustHostKey } = await connect(unknown);
  expect(screen.getByText(receivedFingerprint)).toBeTruthy();
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Trust and connect' })));
  expect(trustHostKey).toHaveBeenCalledExactlyOnceWith({ host, fingerprint: receivedFingerprint });
});

it('asks again on every Connect until the key is trusted', async () => {
  const { open, trustHostKey } = await connect(unknown);
  open.mockResolvedValue({ ok: false, error: JSON.stringify(unknown) });
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Cancel' })));
  fireEvent.click(screen.getByText('More options'));
  expect(screen.getByLabelText('Expected host key fingerprint').value).toBe('');
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Connect' })));
  expect(open).toHaveBeenCalledTimes(2);
  // A fingerprint sent here would pass for the user's own confirmation.
  expect(open.mock.calls[1][0].fingerprint ?? null).toBeNull();
  expect(screen.getByRole('button', { name: 'Trust and connect' })).toBeTruthy();
  expect(trustHostKey).not.toHaveBeenCalled();
});

it('says why a trust was refused and waits for the user to connect again', async () => {
  vi.useFakeTimers();
  const error = 'HOST_KEY_TRUST_REFUSED: The server presented a different key. Connect again.';
  const { open, trustHostKey } = await connect(unknown, vi.fn().mockRejectedValue(error));
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Trust and connect' })));
  expect(screen.getByText(error)).toBeTruthy();
  expect(screen.queryByRole('dialog')).toBeNull();
  await act(async () => vi.advanceTimersByTimeAsync(60_000));
  expect(trustHostKey).toHaveBeenCalledOnce();
  expect(open).toHaveBeenCalledOnce();
});

it('a second server with an unknown key gets the question too, and Trust connects that server', async () => {
  const asked = [];
  vi.stubGlobal('__TAURI_INTERNALS__', {
    invoke: async (command, args) => {
      asked.push([command, args?.input]);
      if (command === 'connection_open_secondary') {
        return asked.some(([name]) => name === 'known_host_trust')
          ? { ok: true, data: { sessionId: 's2', profileId: 'p2' } }
          : { ok: false, error: JSON.stringify(unknown) };
      }
      return { ok: true, data: true };
    },
  });
  const onRelayConnected = vi.fn();
  render(<DialogProvider><ConnectionSidebar client={createDesktopClient()} creds={{ sessionId: 's1', profileId: 'p1', host: 'first' }} onRelayConnected={onRelayConnected}
    profiles={[{ id: 'p2', name: 'Second', host: 'files.example.com', port: 2222, username: 'deploy', authKind: 'password' }]} /></DialogProvider>);
  fireEvent.change(screen.getByLabelText('Second server'), { target: { value: 'p2' } });
  await act(async () => fireEvent.click(screen.getByText('Connect second server')));
  await act(async () => fireEvent.click(screen.getByText('Trust and connect')));
  expect(asked).toContainEqual(['known_host_trust', { host, fingerprint: receivedFingerprint }]);
  // The password field says "Leave empty to use the saved one".
  expect(asked.filter(([name]) => name === 'connection_open_secondary').map(([, input]) => input.secret.password)).toEqual([null, null]);
  expect(onRelayConnected).toHaveBeenCalledWith(expect.objectContaining({ sessionId: 's2', profileId: 'p2' }));
  expect(asked.some(([name]) => name === 'connection_open')).toBe(false);
  expect(screen.queryByText('Trust and connect')).toBeNull();
});

it('after "Trust", the server that was asked about is connected, not what the form says by then', async () => {
  const { open } = await connect(unknown);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'other.example.com' } });
  await act(async () => fireEvent.click(screen.getByText('Trust and connect')));
  const servers = open.mock.calls.map(([input]) => input.profile.host);
  expect(servers).toHaveLength(2);
  expect(servers[1]).toBe(servers[0]);
});

it('describes a changed TLS certificate without SSH key wording', async () => {
  await connect({ ...mismatch, keyTypePresented: 'tls-certificate', stored: [] });
  expect(screen.getByText(/remove the old certificate/)).toBeTruthy();
  expect(screen.queryByText(mismatch.trustRefusedReason)).toBeNull();
});

it('a trusted key does not connect any more when another server was chosen meanwhile', async () => {
  const open = vi.fn().mockResolvedValue({ ok: false, error: JSON.stringify(unknown) });
  vi.stubGlobal('__TAURI_INTERNALS__', {
    invoke: (command, args) => (command === 'desktop_settings_get' ? Promise.resolve({ ok: true, data: {} }) : command === 'known_host_trust' ? Promise.resolve({ ok: true, data: true }) : open(args.input)),
  });
  let newest = true;
  render(<DialogProvider><ConnectionSidebar client={createDesktopClient()} creds={null} profiles={[]} onLog={vi.fn()} takeTurn={() => () => newest} /></DialogProvider>);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: host } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'deploy' } });
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Connect' })));
  newest = false;
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Trust and connect' })));
  expect(open).toHaveBeenCalledOnce();
});
