// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';

const profile = {
  id: 'web', name: 'Web server', host: 'files.example.com', username: 'deploy', port: 22, authKind: 'password',
};
const creds = {
  profileId: profile.id, sessionId: 'session-1', host: profile.host, username: profile.username, port: profile.port,
};

afterEach(() => {
  cleanup();
  localStorage.removeItem('firesend.hideDisconnectedHint.v1');
});

function setup(props = {}) {
  return render(
    <ConnectionSidebar
      client={{ presets: { loadSecret: vi.fn().mockResolvedValue(null) } }}
      profiles={[profile]}
      creds={creds}
      {...props}
    />,
  );
}

it.each([
  [22, 'deploy@files.example.com', undefined, '/'],
  [2222, 'deploy@files.example.com:2222', '/srv', '/srv'],
])('shows the saved name, address and folder for port %s', async (port, address, remotePath, folder) => {
  setup({ creds: { ...creds, port, remotePath } });
  expect(screen.getByText('Connected to files.example.com')).toBeTruthy();
  expect(await screen.findByText('Web server')).toBeTruthy();
  expect(screen.getByText(address)).toBeTruthy();
  expect(screen.getByText(`Folder: ${folder}`)).toBeTruthy();
});

it('opens and closes the edit form while connected', () => {
  setup({ profiles: [] });
  const edit = screen.getByRole('button', { name: 'Edit details' });
  expect(screen.getByText(creds.host)).toBeTruthy();
  expect(screen.queryByLabelText('Server address')).toBeNull();
  expect(edit.getAttribute('aria-expanded')).toBe('false');
  fireEvent.click(edit);
  expect(screen.getByLabelText('Server address')).toBeTruthy();
  expect(edit.getAttribute('aria-expanded')).toBe('true');
  fireEvent.click(edit);
  expect(screen.queryByLabelText('Server address')).toBeNull();
});

it('offers exactly one Disconnect button and calls the app', () => {
  const onDisconnected = vi.fn();
  setup({ profiles: [], onDisconnected });
  fireEvent.click(screen.getByRole('button', { name: 'Edit details' }));
  const disconnect = screen.getAllByRole('button', { name: 'Disconnect', exact: true });
  expect(disconnect).toHaveLength(1);
  fireEvent.click(disconnect[0]);
  expect(onDisconnected).toHaveBeenCalledTimes(1);
});

it('offers a saved server and shows the fields for its sign-in type', () => {
  setup({ profiles: [
    { ...profile, id: 'password', name: 'Password server' },
    { ...profile, id: 'key', name: 'Key server', authKind: 'key' },
  ] });
  const summary = screen.getByText('Copy between two servers');
  const details = summary.closest('details');
  expect(details.open).toBe(false);
  fireEvent.click(summary);
  const panel = within(details);
  const server = panel.getByLabelText('Second server');
  expect(server.options[0].textContent).toBe('Choose a saved server');
  expect(panel.getByRole('button', { name: 'Connect second server' }).disabled).toBe(true);
  fireEvent.change(server, { target: { value: 'password' } });
  expect(panel.getByLabelText('Password').placeholder).toBe('Leave empty to use the saved one');
  expect(panel.queryByLabelText('Private key')).toBeNull();
  expect(panel.queryByLabelText('Key passphrase')).toBeNull();
  fireEvent.change(server, { target: { value: 'key' } });
  expect(panel.getByLabelText('Private key')).toBeTruthy();
  expect(panel.getByLabelText('Key passphrase').type).toBe('password');
});

it('shows the second server connection in plain language', () => {
  const { container } = setup({
    profiles: [],
    relayCreds: { username: 'backup', host: 'backup.example.com', port: 2222 },
  });
  fireEvent.click(screen.getByText('Copy between two servers - connected'));
  expect(screen.getByText('Connected to backup@backup.example.com')).toBeTruthy();
  expect(screen.getByRole('button', { name: 'Disconnect second server' })).toBeTruthy();
  expect(container.textContent).not.toMatch(/relay/i);
});

it('shows the form and a dismissible hint with a close icon when disconnected', () => {
  setup({ creds: null });
  expect(screen.getByText('Not connected')).toBeTruthy();
  expect(screen.getByLabelText('Server address')).toBeTruthy();
  const hint = 'Pick a saved server or fill in the form. Your local files work without a connection.';
  expect(screen.getByText(hint)).toBeTruthy();
  const dismiss = screen.getByRole('button', { name: 'Dismiss hint' });
  expect(dismiss.querySelector('svg[width="12"][height="12"]')).toBeTruthy();
  expect(dismiss.textContent).toBe('');
  fireEvent.click(dismiss);
  expect(screen.queryByText(hint)).toBeNull();
});

it('leaves other server types out of both ends of a server copy', () => {
  const dav = { ...profile, id: 'dav', protocol: 'webdav', name: 'Cloud' };
  const { unmount } = setup({ profiles: [dav, { ...profile, id: 'ssh' }] });
  fireEvent.click(screen.getByText('Copy between two servers'));
  expect(Array.from(screen.getByLabelText('Second server').options, option => option.value)).toEqual(['', 'ssh']);
  unmount();
  setup({ profiles: [dav], creds: { ...creds, profileId: dav.id } });
  expect(screen.queryByText('Copy between two servers')).toBeNull();
});

it('says that it is connected before it reads the list of servers again, or a newer connection is taken over', async () => {
  const said = [];
  const client = {
    presets: { loadSecret: vi.fn().mockResolvedValue(null) },
    connection: { open: vi.fn(async () => ({ sessionId: 's1', profileId: 'web', realPath: '/', server: 'x' })) },
  };
  render(<DialogProvider><ConnectionSidebar client={client} profiles={[profile]} selectedProfileId="web"
    onConnected={(info) => said.push(info.sessionId)} onProfilesChange={async () => { said.push('list'); }} /></DialogProvider>);
  fireEvent.click(await screen.findByRole('button', { name: 'Connect' }));
  await vi.waitFor(() => expect(said).toEqual(['s1', 'list']));
});
