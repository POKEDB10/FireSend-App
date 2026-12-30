// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

// Real shapes after the desktopClient unwrap: presets.save -> ProfileRecord; connection.open -> { sessionId, profileId, realPath, hostFingerprint }.
function setup(props = {}) {
  const client = {
    connection: { probe: vi.fn(), test: vi.fn(), open: vi.fn().mockResolvedValue({ sessionId: 's1', profileId: 'p9', realPath: '/srv', hostFingerprint: 'SHA256:x' }) },
    presets: { loadSecret: vi.fn().mockResolvedValue(null), save: vi.fn().mockResolvedValue({ id: 'p9', name: 'Box' }), delete: vi.fn().mockResolvedValue({}) },
  };
  const cb = { onProfilesChange: vi.fn(), onConnected: vi.fn(), onDisconnected: vi.fn(), onCollapse: vi.fn(), onLog: vi.fn() };
  render(<DialogProvider><ConnectionSidebar client={client} creds={null} profiles={[]} {...cb} {...props} /></DialogProvider>);
  return { client, ...cb };
}
const type = (label, value) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
function fillPasswordForm() {
  type('Name', 'Box');
  type('Server address', 'files.example.net');
  type('Username', 'deploy');
  type('Password', 'pw');
}

it('Save stores the profile and its password, then refreshes the list and logs it', async () => {
  const { client, onProfilesChange, onLog } = setup();
  fillPasswordForm();
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Saved profile Box', 'ok'));
  const [profile, secret] = client.presets.save.mock.calls[0];
  expect(profile).toMatchObject({ name: 'Box', host: 'files.example.net', port: 22, username: 'deploy', authMethod: 'password', remotePath: '/' });
  expect(secret).toMatchObject({ password: 'pw' });
  expect(onProfilesChange).toHaveBeenCalled();
});

it('Connect opens a session with the form and hands it to the app, then clears the password', async () => {
  const { client, onConnected } = setup();
  fillPasswordForm();
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  await waitFor(() => expect(onConnected).toHaveBeenCalled());
  const [{ profile, secret }] = client.connection.open.mock.calls[0];
  expect(profile).toMatchObject({ host: 'files.example.net', port: 22, username: 'deploy', protocol: 'sftp' });
  expect(secret).toMatchObject({ password: 'pw' });
  expect(onConnected.mock.calls[0][0]).toMatchObject({ sessionId: 's1', profileId: 'p9', remotePath: '/srv', host: 'files.example.net' });
  expect(screen.getByLabelText('Password').value).toBe('');
});

it('Connect without a username says so and opens nothing', async () => {
  const { client } = setup();
  type('Server address', 'files.example.net');
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  await screen.findByText('SSH username is required.');
  expect(client.connection.open).not.toHaveBeenCalled();
});

it('Disconnect calls the app, and editing a connected server offers Reconnect', () => {
  const { onDisconnected } = setup({ creds: { host: 'files.example.net', sessionId: 's1' } });
  expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Edit details' }));
  expect(screen.getByRole('button', { name: 'Reconnect' })).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Disconnect' }));
  expect(onDisconnected).toHaveBeenCalledTimes(1);
});

it('Delete appears only for a saved server, asks with its name, and deletes only after a yes', async () => {
  const profile = { id: 'p1', name: 'Box', host: 'files.example.net', port: 22, username: 'deploy', authKind: 'password', defaultRemotePath: '/' };
  setup();
  expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();
  cleanup();
  const { client, onProfilesChange } = setup({ profiles: [profile], selectedProfileId: 'p1' });
  const remove = await screen.findByTitle('Delete this saved server');
  await waitFor(() => expect(remove.disabled).toBe(false));
  const answer = async (name) => {
    fireEvent.click(remove);
    const question = await screen.findByRole('dialog');
    expect(question.textContent).toContain('Delete "Box" and its saved password or key?');
    fireEvent.click(within(question).getByRole('button', { name }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  };
  await answer('Cancel');
  expect(client.presets.delete).not.toHaveBeenCalled();
  await answer('Delete');
  await waitFor(() => expect(client.presets.delete).toHaveBeenCalledWith('p1'));
  expect(onProfilesChange).toHaveBeenCalled();
});

it('More options shows and hides labelled extra fields', () => {
  setup();
  const more = screen.getByRole('button', { name: 'More options' });
  expect(screen.queryByLabelText('Expected host key fingerprint')).toBeNull();
  fireEvent.click(more);
  expect(screen.getByLabelText('Expected host key fingerprint')).toBeTruthy();
  expect(screen.getByLabelText('Let FireSend run commands on this server').checked).toBe(true);
  expect(screen.getByLabelText('Check every file with SHA-256 after transfer').value).toBe('');
  expect(screen.queryByLabelText('Key passphrase')).toBeNull();
  fireEvent.click(screen.getByRole('radio', { name: 'SSH key' }));
  expect(screen.getByLabelText('Key passphrase').type).toBe('password');
  fireEvent.click(more);
  expect(screen.queryByLabelText('Expected host key fingerprint')).toBeNull();
});

it('the main fields have visible labels and sign-in switches by mouse and arrows', () => {
  setup();
  for (const label of ['Name', 'Server address', 'Port', 'Username', 'Start in folder', 'Password']) {
    expect(screen.getByLabelText(label).labels[0].textContent).toBe(label);
  }
  expect(screen.queryByRole('radiogroup')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'More options' }));
  expect(screen.getByRole('radiogroup', { name: 'Sign in with' })).toBeTruthy();
  const password = screen.getByRole('radio', { name: 'Password', checked: true });
  const keyFile = screen.getByRole('radio', { name: 'SSH key', checked: false });
  fireEvent.click(keyFile);
  expect(keyFile.getAttribute('aria-checked')).toBe('true');
  expect(keyFile.tabIndex).toBe(0);
  expect(screen.queryByLabelText('Password')).toBeNull();
  expect(screen.getByLabelText('Private key').labels[0].textContent).toBe('Private key');
  fireEvent.keyDown(keyFile, { key: 'ArrowLeft' });
  expect(password.getAttribute('aria-checked')).toBe('true');
  expect(document.activeElement).toBe(password);
  expect(screen.getByLabelText('Password').type).toBe('password');
  fireEvent.keyDown(password, { key: 'ArrowRight' });
  expect(keyFile.getAttribute('aria-checked')).toBe('true');
  expect(document.activeElement).toBe(keyFile);
});

it('Enter in the private key makes a new line and on the sign-in choice picks it: neither connects', () => {
  const { client } = setup();
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'files.example.net' } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'deploy' } });
  fireEvent.click(screen.getByRole('button', { name: 'More options' }));
  const keyChoice = screen.getByRole('radio', { name: 'SSH key' });
  // true: left to the browser, which presses the button or adds the line.
  expect(fireEvent.keyDown(keyChoice, { key: 'Enter' })).toBe(true);
  fireEvent.click(keyChoice);
  expect(fireEvent.keyDown(screen.getByLabelText('Private key'), { key: 'Enter' })).toBe(true);
  expect(client.connection.open).not.toHaveBeenCalled();
});

it('Connect and Save keep a saved WebDAV profile', async () => {
  const saved = { id: 'p9', name: 'Box', protocol: 'webdav', host: 'files.example.net', port: 2222, username: 'deploy' };
  const { client, onConnected, onLog } = setup({ profiles: [saved], selectedProfileId: saved.id });
  await waitFor(() => expect(screen.getByLabelText('Server address').value).toBe(saved.host));
  expect(screen.queryByTitle('Connection Protocol')).toBeNull();
  expect(screen.getByLabelText('Server type').value).toBe('webdav');
  fireEvent.keyDown(screen.getByLabelText('Username'), { key: 'Enter' });
  await waitFor(() => expect(onConnected).toHaveBeenCalled());
  expect(client.connection.open.mock.calls[0][0].profile).toMatchObject({ id: saved.id, protocol: 'webdav', port: 2222 });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(onLog).toHaveBeenCalledWith('Saved profile Box', 'ok'));
  expect(client.presets.save.mock.calls[0][0]).toMatchObject({ id: saved.id, protocol: 'webdav', port: 2222 });
});

it.each([
  ['Connection works', null],
  ['Connection failed', new Error('Handshake failed.')],
])('the test dialog says %s without a status glyph', async (title, error) => {
  const { client } = setup();
  fillPasswordForm();
  if (error) client.connection.test.mockRejectedValue(error);
  fireEvent.click(screen.getByRole('button', { name: 'Test connection' }));
  expect(screen.getByRole('dialog', { name: 'Testing...' }).textContent).not.toMatch(/[\u2714\u2718\u23F3]/);
  const dialog = await screen.findByRole('dialog', { name: title });
  expect(dialog.textContent).not.toMatch(/[\u2714\u2718\u23F3]/);
});

it('Import opens the import dialog', () => {
  setup();
  expect(screen.getByText('Saved servers')).toBeTruthy();
  const button = screen.getByRole('button', { name: 'Import' });
  expect(button.title).toBe('Import servers from your SSH config file');
  fireEvent.click(button);
  expect(screen.getByRole('dialog')).toBeTruthy();
});

it('Collapse sidebar and Dismiss hint do what they say', () => {
  const { onCollapse } = setup();
  fireEvent.click(screen.getByRole('button', { name: 'Collapse sidebar' }));
  expect(onCollapse).toHaveBeenCalledTimes(1);
  expect(screen.getByText(/Your local files work without a connection/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Dismiss hint' }));
  expect(screen.queryByText(/Your local files work without a connection/)).toBeNull();
});

it.each([
  ['sftp', 22, true], ['webdav', 443, true], ['webdav-http', 80, false],
  ['s3', 443, true], ['s3-http', 80, false], ['ftps', 21, true],
  ['ftps-implicit', 990, true], ['ftp', 21, false],
])('saves %s with the matching port and warning', async (protocol, port, encrypted) => {
  const { client } = setup();
  fillPasswordForm();
  expect(screen.getByLabelText('Server type').value).toBe('sftp');
  type('Server type', protocol.split('-')[0]);
  if (protocol.endsWith('-http')) fireEvent.click(screen.getByLabelText('Secure connection (HTTPS)'));
  if (protocol === 'ftps-implicit') type('Encryption', protocol);
  expect(Boolean(screen.queryByText(/Your password and files travel unencrypted/))).toBe(!encrypted);
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(client.presets.save).toHaveBeenCalled());
  expect(client.presets.save.mock.calls[0][0]).toMatchObject({ protocol, port, allowRemoteExec: protocol === 'sftp' });
});

it('keeps a custom port and restores SSH fields without sending them to WebDAV', async () => {
  const { client } = setup();
  fillPasswordForm();
  type('Port', '2222');
  fireEvent.click(screen.getByRole('button', { name: 'More options' }));
  fireEvent.click(screen.getByRole('radio', { name: 'SSH key' }));
  type('Private key', 'key text');
  type('Key passphrase', 'phrase');
  type('Expected host key fingerprint', 'pin');
  type('Jump host', 'gateway');
  type('Server type', 'webdav');
  for (const label of ['Private key', 'Key passphrase', 'Expected host key fingerprint', 'Jump host', 'Check every file with SHA-256 after transfer']) {
    expect(screen.queryByLabelText(label)).toBeNull();
  }
  fireEvent.blur(screen.getByLabelText('Server address'));
  fireEvent.click(screen.getByRole('button', { name: 'Test connection' }));
  const dialog = await screen.findByRole('dialog', { name: 'Connection works' });
  expect(dialog.textContent).not.toMatch(/ssh|handshake|host key/i);
  expect(client.connection.probe).not.toHaveBeenCalled();
  const [body] = client.connection.test.mock.calls[0];
  expect(body).toMatchObject({ protocol: 'webdav', port: 2222, authKind: 'password', password: 'pw', proxyJump: '', identityFile: '', allowRemoteExec: false });
  expect(body.privateKey || body.passphrase || body.hostFingerprint).toBeFalsy();
  fireEvent.keyDown(dialog, { key: 'Escape' });
  type('Server type', 'sftp');
  expect(screen.getByLabelText('Private key').value).toBe('key text');
  expect(screen.getByLabelText('Key passphrase').value).toBe('phrase');
});

it('Enter uses a typed address without putting the password in the name or log', async () => {
  const { client, onConnected, onLog } = setup();
  type('Server address', 'https://alice:secret@cloud.example/files');
  fireEvent.keyDown(screen.getByLabelText('Server address'), { key: 'Enter' });
  await waitFor(() => expect(onConnected).toHaveBeenCalled());
  expect(client.connection.open.mock.calls[0][0]).toMatchObject({
    profile: { protocol: 'webdav', host: 'cloud.example', name: 'cloud.example', username: 'alice', remotePath: '/files', port: 443 },
    secret: { password: 'secret' },
  });
  expect(JSON.stringify(onLog.mock.calls)).not.toContain('secret');
});

it('keeps saved implicit FTPS', async () => {
  const saved = { id: 'p9', name: 'Box', protocol: 'ftps-implicit', host: 'files.example.net', port: 990, username: 'deploy' };
  const { client } = setup({ profiles: [saved], selectedProfileId: saved.id });
  expect((await screen.findByLabelText('Encryption')).value).toBe(saved.protocol);
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(client.presets.save).toHaveBeenCalled());
  expect(client.presets.save.mock.calls[0][0]).toMatchObject(saved);
});

it('fills S3 credentials and folder on paste without showing the secret in feedback', () => {
  setup();
  fireEvent.paste(screen.getByLabelText('Server address'), { clipboardData: { getData: () => 's3://alice:private@storage.example/bucket' } });
  expect(screen.getByLabelText('Access key').value).toBe('alice');
  expect(screen.getByLabelText('Secret key').value).toBe('private');
  expect(screen.getByLabelText('Start in folder').value).toBe('/bucket');
  expect(screen.getByLabelText('Server address').value).toBe('storage.example');
  expect(document.body.textContent).not.toContain('private');
});

it('asks about an unknown certificate on FTPS and retries after trust', async () => {
  const { client } = setup();
  client.connection.trustHostKey = vi.fn().mockResolvedValue(true);
  client.connection.open.mockRejectedValueOnce(Object.assign(new Error('Unknown host key'), {
    code: 'HOST_KEY_UNKNOWN', details: { receivedKeyType: 'tls-certificate', receivedFingerprint: 'abc' },
  }));
  fillPasswordForm();
  type('Server type', 'ftps');
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  expect(await screen.findByText('Certificate of this server')).toBeTruthy();
  expect(screen.getByText('This certificate is not signed by a known authority. That is common for a NAS or a home server. Compare the fingerprint before you trust it.')).toBeTruthy();
  expect(screen.queryByText(/Unknown host key/)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Trust and connect' }));
  await waitFor(() => expect(client.connection.open).toHaveBeenCalledTimes(2));
  expect(client.connection.trustHostKey).toHaveBeenCalledWith({ host: 'files.example.net', fingerprint: 'abc' });
});

it('trusting a certificate after a test tests again and does not connect', async () => {
  const { client, onConnected } = setup();
  client.connection.trustHostKey = vi.fn().mockResolvedValue(true);
  client.connection.test.mockRejectedValueOnce(Object.assign(new Error('Unknown host key'), {
    code: 'HOST_KEY_UNKNOWN', details: { receivedKeyType: 'tls-certificate', receivedFingerprint: 'abc' },
  }));
  fillPasswordForm();
  type('Server type', 'ftps');
  fireEvent.click(screen.getByRole('button', { name: 'Test connection' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Trust and connect' }));
  await waitFor(() => expect(client.connection.test).toHaveBeenCalledTimes(2));
  expect(client.connection.open).not.toHaveBeenCalled();
  expect(onConnected).not.toHaveBeenCalled();
});

it('a certificate that is not trusted is not stored and nothing connects', async () => {
  const { client } = setup();
  client.connection.trustHostKey = vi.fn();
  client.connection.open.mockRejectedValueOnce(Object.assign(new Error('Unknown host key'), {
    code: 'HOST_KEY_UNKNOWN', details: { receivedKeyType: 'tls-certificate', receivedFingerprint: 'abc' },
  }));
  fillPasswordForm();
  type('Server type', 'ftps');
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  fireEvent.click(within(await screen.findByRole('dialog', { name: /^Trust / })).getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(client.connection.trustHostKey).not.toHaveBeenCalled();
  expect(client.connection.open).toHaveBeenCalledTimes(1);
});

it('the saved secret of one kind of server is not sent to another', async () => {
  const saved = { id: 'p9', name: 'Store', protocol: 's3', host: 'storage.example', port: 443, username: 'key' };
  const { client } = setup({ profiles: [saved], selectedProfileId: saved.id });
  client.presets.loadSecret.mockResolvedValue({ password: 's3-secret' });
  await waitFor(() => expect(screen.getByLabelText('Server address').value).toBe('storage.example'));
  type('Secret key', 's3-secret');
  type('Server address', 'https://other.example/files');
  fireEvent.blur(screen.getByLabelText('Server address'));
  await waitFor(() => expect(screen.getByLabelText('Password').value).toBe(''));
  fireEvent.click(screen.getByRole('button', { name: 'Test connection' }));
  await waitFor(() => expect(client.connection.test).toHaveBeenCalled());
  expect(client.connection.test.mock.calls[0][0]).toMatchObject({ protocol: 'webdav', host: 'other.example', password: '' });
});
