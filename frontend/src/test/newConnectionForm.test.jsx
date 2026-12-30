// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('going back to New connection after a saved profile gives a full blank form, so Connect sends the password', async () => {
  const saved = { id: 'p1', name: 'Box', host: 'old.example.net', port: 22, username: 'old', authKind: 'password', defaultRemotePath: '/' };
  const client = {
    connection: { open: vi.fn().mockResolvedValue({ sessionId: 's1', profileId: 'p2', realPath: '/', hostFingerprint: '' }) },
    presets: { loadSecret: vi.fn().mockResolvedValue(null), save: vi.fn(), delete: vi.fn() },
  };
  const view = (selectedProfileId) => (
    <ConnectionSidebar client={client} creds={null} profiles={[saved]} selectedProfileId={selectedProfileId} onProfilesChange={vi.fn()} onConnected={vi.fn()} onLog={vi.fn()} />
  );
  const { rerender } = render(view('p1'));
  await waitFor(() => expect(screen.getByLabelText('Server address').value).toBe('old.example.net'));
  rerender(view(''));
  await waitFor(() => expect(screen.getByLabelText('Server address').value).toBe(''));
  expect(screen.getByLabelText('Port').value).toBe('22');
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'new.example.net' } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'deploy' } });
  fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'pw' } });
  fireEvent.click(screen.getByRole('button', { name: 'Connect' }));
  await waitFor(() => expect(client.connection.open).toHaveBeenCalled());
  const [{ profile, secret }] = client.connection.open.mock.calls[0];
  expect(profile).toMatchObject({ host: 'new.example.net', authMethod: 'password', remotePath: '/' });
  expect(secret.password).toBe('pw');
});

it('sends the jump host and the key file, shows the saved ones, and a chosen file empties the pasted key', async () => {
  const saved = { id: 'p1', name: 'Box', host: 'box.example.net', port: 22, username: 'ops', authKind: 'key', defaultRemotePath: '/', proxyJump: 'gate.example.net', identityFile: '~/.ssh/old' };
  const client = {
    connection: { open: vi.fn().mockResolvedValue({ sessionId: 's1', profileId: 'p1', realPath: '/', hostFingerprint: '' }), probe: vi.fn().mockResolvedValue({}), test: vi.fn().mockResolvedValue({}) },
    presets: { loadSecret: vi.fn().mockResolvedValue({ privateKey: 'pasted' }), save: vi.fn().mockResolvedValue(saved), delete: vi.fn() },
    native: { pickUploadFiles: vi.fn().mockResolvedValue(['C:\\keys\\id_new']) },
  };
  render(<ConnectionSidebar client={client} creds={null} profiles={[saved]} selectedProfileId="p1" onProfilesChange={vi.fn()} onConnected={vi.fn()} onLog={vi.fn()} />);
  await waitFor(() => expect(screen.getByLabelText('Key file').value).toBe('~/.ssh/old'));
  expect(screen.getByLabelText('Private key').value).toBe('pasted');
  fireEvent.click(screen.getByRole('button', { name: 'Browse...' }));
  await waitFor(() => expect(screen.getByLabelText('Key file').value).toBe('C:\\keys\\id_new'));
  expect(screen.getByLabelText('Private key').value).toBe('');
  fireEvent.click(screen.getByRole('button', { name: 'More options' }));
  expect(screen.getByLabelText('Jump host').value).toBe('gate.example.net');
  fireEvent.change(screen.getByLabelText('Jump host'), { target: { value: ' me@gate2.example.net:2222 ' } });
  const sent = { proxyJump: 'me@gate2.example.net:2222', identityFile: 'C:\\keys\\id_new' };
  fireEvent.click(screen.getByRole('button', { name: /^Test/ }));
  await waitFor(() => expect(client.connection.test).toHaveBeenCalledWith(expect.objectContaining({ ...sent, privateKey: '' })));
  expect(client.connection.probe).toHaveBeenCalledWith(expect.objectContaining(sent));
  fireEvent.change(screen.getByLabelText('Jump host'), { target: { value: '' } });
  fireEvent.click(await screen.findByRole('button', { name: 'Connect' }));
  await waitFor(() => expect(client.connection.open).toHaveBeenCalled());
  expect(client.connection.open.mock.calls[0][0].profile).toMatchObject({ proxyJump: '', identityFile: 'C:\\keys\\id_new' });
});

it('Escape closes the result of "Test"', async () => {
  const client = { connection: { probe: vi.fn().mockResolvedValue({ reachable: true }), test: vi.fn().mockResolvedValue({}) }, presets: { loadSecret: vi.fn() } };
  render(<ConnectionSidebar client={client} creds={null} profiles={[]} onLog={vi.fn()} />);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'files.example.net' } });
  fireEvent.change(screen.getByLabelText('Username'), { target: { value: 'me' } });
  fireEvent.click(screen.getByRole('button', { name: /^Test/ }));
  await screen.findByText('Connection works');
  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  await waitFor(() => expect(screen.queryByText('Connection works')).toBeNull());
});
