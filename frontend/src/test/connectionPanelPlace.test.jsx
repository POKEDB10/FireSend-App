// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import WorkbenchShell from '../components/shell/WorkbenchShell.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { desktopClient } from '../client/desktopClient.ts';
import { writeSettingsMode } from '../services/settingsMode.js';
import { LayoutProvider } from '../stores/layoutStore.jsx';

const events = vi.hoisted(() => ({}));
vi.mock('@tauri-apps/api/event', () => ({ listen: async (name, cb) => { events[name] = cb; return () => {}; } }));
vi.mock('../components/shell/LocalPane.jsx', () => ({ default: () => null }));
vi.mock('../components/shell/BottomDock.jsx', () => ({ default: () => null }));
vi.mock('../components/FileBrowser.jsx', () => ({ default: () => <div>server files</div> }));
vi.mock('../components/DirectoryTree.jsx', () => ({ default: () => null }));
afterEach(() => { cleanup(); localStorage.clear(); });

const creds = { sessionId: 's1', profileId: 'p1', host: 'files.example.com', username: 'deploy', port: 22 };
function setup(mode, profiles = []) {
  localStorage.setItem('firesend.settings.mode.v1', mode);
  const client = { settings: { get: vi.fn(async () => ({})), set: vi.fn(async () => ({})) }, presets: { loadSecret: async () => ({}) }, connection: {} };
  const onPersistLayout = vi.fn();
  const view = (props) => (
    <DialogProvider><LayoutProvider onPersist={onPersistLayout}>
      <WorkbenchShell client={client} profiles={profiles} transfers={[]} onPersistLayout={onPersistLayout} {...props} />
    </LayoutProvider></DialogProvider>
  );
  const { container, rerender } = render(view({ creds: null }));
  return { client, container, onPersistLayout, show: (props) => rerender(view(props)) };
}
const side = (container) => container.querySelector('.fs-sidebar');
const pane = (container) => container.querySelector('.fs-remote-pane');

it('Simple mode asks for the server in the server pane and shows the files there after connecting', async () => {
  const { container, show } = setup('simple');
  expect(side(container)).toBeNull();
  expect(within(pane(container)).getByRole('heading', { name: 'Connect to a server' })).toBeTruthy();
  expect(within(pane(container)).getByRole('radiogroup', { name: 'Sign in with' })).toBeTruthy();
  expect(screen.queryByLabelText('Name')).toBeNull();
  expect(screen.queryByTitle(/select profile/)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'More options' }));
  expect(screen.getByLabelText('Name')).toBeTruthy();
  expect(screen.getByLabelText('Start in folder')).toBeTruthy();
  show({ creds });
  await waitFor(() => expect(side(container).hidden).toBe(true));
  expect(within(pane(container)).getByText('server files')).toBeTruthy();
});

it('Advanced mode shows the panel while nothing is connected and closes it after connecting; what is typed stays', async () => {
  const { container, onPersistLayout, show } = setup('advanced');
  expect(side(container).hidden).toBe(false);
  expect(screen.queryByTitle(/select profile/)).toBeNull(); // the saved servers are in the panel
  fireEvent.click(screen.getByRole('button', { name: 'Collapse sidebar' }));
  expect(side(container).hidden).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Show the sidebar' }));
  expect(side(container).hidden).toBe(false);
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: 'typed.example.com' } });
  act(() => writeSettingsMode('simple'));
  expect(within(pane(container)).getByLabelText('Server address').value).toBe('typed.example.com');
  act(() => writeSettingsMode('advanced'));
  show({ creds });
  await waitFor(() => expect(side(container).hidden).toBe(true));
  expect(container.firstChild.style.gridTemplateColumns).toBe('minmax(0, 1fr)');
  show({ creds: null });
  await waitFor(() => expect(side(container).hidden).toBe(false));
  // The width the user chose stays stored.
  await waitFor(() => expect(onPersistLayout).toHaveBeenCalled(), { timeout: 3000 });
  onPersistLayout.mock.calls.forEach(([saved]) => expect(saved.sidebarWidth).toBe(240));
});

it('the panel comes back when the server is gone', async () => {
  const { container, show } = setup('advanced');
  show({ creds });
  await waitFor(() => expect(side(container).hidden).toBe(true));
  act(() => events['connection:state']({ payload: { sessionId: 's1', state: 'disconnected', reason: 'Password refused' } }));
  await waitFor(() => expect(side(container).hidden).toBe(false));
  act(() => events['connection:state']({ payload: { sessionId: 's1', state: 'connected' } }));
  await waitFor(() => expect(side(container).hidden).toBe(true));
});

it('"Reconnect to last server on startup" is stored, and comes back off when that fails', async () => {
  const { client } = setup('advanced');
  const check = screen.getByRole('checkbox', { name: 'Reconnect to last server on startup' });
  fireEvent.click(check);
  expect(client.settings.set).toHaveBeenCalledWith({ reconnectOnStart: true });
  client.settings.set.mockRejectedValue(new Error('disk full'));
  fireEvent.click(check);
  await waitFor(() => expect(check.checked).toBe(true));
  expect(screen.getByText('disk full')).toBeTruthy();
});

it('another server picked while one is connected can be looked at and connected to', async () => {
  const profiles = [{ id: 'p1', name: 'First', host: 'files.example.com' }, { id: 'p2', name: 'Second', host: 'two.example.com', port: 22, username: 'x' }];
  vi.spyOn(desktopClient.presets, 'profileTreeGet').mockResolvedValue({ rootFolders: [], rootProfiles: profiles, allTags: [] });
  vi.spyOn(desktopClient.folders, 'list').mockResolvedValue([]);
  const { container, show } = setup('advanced', profiles);
  show({ creds });
  await waitFor(() => expect(side(container).hidden).toBe(true));
  fireEvent.click(screen.getByTitle(/Click to switch/));
  fireEvent.click(await within(screen.getByRole('dialog')).findByText('Second'));
  await waitFor(() => expect(side(container).hidden).toBe(false));
  expect((await screen.findByLabelText('Server address')).value).toBe('two.example.com');
});

it('while the app looks up whether to sign in, the form waits too, without a name', () => {
  const { show } = setup('advanced');
  show({ creds: null, openingName: ' ' });
  expect(screen.getByRole('status').textContent).toBe('Not connected');
  expect(screen.getByRole('button', { name: 'Working...' }).disabled).toBe(true);
});

it('while the app signs in by itself the form waits', () => {
  const { show } = setup('advanced');
  show({ creds: null, openingName: 'Web server' });
  expect(screen.getByRole('status').textContent).toBe('Connecting to Web server...');
  expect(screen.getByRole('button', { name: 'Working...' }).disabled).toBe(true);
});
