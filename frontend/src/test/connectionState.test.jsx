// @vitest-environment jsdom
import { listen } from '@tauri-apps/api/event';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import ConnectionSidebar from '../components/ConnectionSidebar.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));

const creds = { sessionId: 'session-1', profileId: 'web', host: 'files.example.com', username: 'deploy', port: 22, proxyJump: '', protocol: 'sftp' };
const connected = { sessionId: creds.sessionId, profileId: creds.profileId, state: 'connected' };
const disconnected = { ...connected, state: 'disconnected', reason: 'Connection lost' };
const needsTrust = { ...connected, state: 'needsTrust' };
const unknownKey = { code: 'HOST_KEY_UNKNOWN', host: creds.host, receivedFingerprint: 'a'.repeat(64) };

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  listen.mockReset();
});

function setup(profiles = []) {
  const unlisten = vi.fn();
  listen.mockResolvedValue(unlisten);
  const connection = {
    alive: vi.fn().mockResolvedValue(disconnected),
    reconnect: vi.fn(),
    open: vi.fn(),
  };
  const client = { connection, presets: { loadSecret: vi.fn().mockResolvedValue({ password: 'pw' }) } };
  const onLog = vi.fn();
  const sidebar = (session = creds) => <DialogProvider><ConnectionSidebar client={client} creds={session} profiles={profiles} onLog={onLog} /></DialogProvider>;
  const view = render(sidebar());
  const emit = (payload) => act(() => listen.mock.lastCall[1]({ payload }));
  return { ...view, sidebar, connection, onLog, emit, unlisten };
}

function status() {
  return screen.getByRole('status').textContent;
}

it('initially shows connected with no reconnect action', () => {
  setup();
  expect(status()).toBe('Connected to files.example.com');
  expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
});

it('shows the current session drop and ignores events for other sessions', () => {
  const { emit } = setup();
  expect(listen).toHaveBeenCalledWith('connection:state', expect.any(Function));
  emit(disconnected);
  emit({ ...connected, sessionId: 'another-session' });
  expect(status()).toBe('Disconnected from files.example.com: Connection lost');
  expect(screen.getByRole('button', { name: 'Reconnect' }).disabled).toBe(false);
});

it('disables Reconnect until the command succeeds', async () => {
  const { connection, emit } = setup();
  const pending = Promise.withResolvers();
  connection.reconnect.mockReturnValue(pending.promise);
  emit(disconnected);
  const button = screen.getByRole('button', { name: 'Reconnect' });
  fireEvent.click(button);
  expect(status()).toBe('Reconnecting to files.example.com...');
  expect(button.disabled).toBe(true);
  fireEvent.click(button);
  expect(connection.reconnect).toHaveBeenCalledTimes(1);
  await act(async () => pending.resolve(connected));
  expect(status()).toBe('Connected to files.example.com');
  expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
});

it.each([
  new Error('HOST_KEY_MISMATCH: received a different fingerprint'),
  new Error('{"code":"HOST_KEY_MISMATCH","error":"HOST_KEY_MISMATCH: received a different fingerprint"}'),
  Object.assign(new Error('A different key was received'), { code: 'HOST_KEY_MISMATCH' }),
])('shows a changed key and never retries it (%s)', async (error) => {
  vi.useFakeTimers();
  const { connection, emit, onLog } = setup();
  connection.alive.mockResolvedValue({ ...disconnected, reason: 'Server key changed' });
  connection.reconnect.mockRejectedValue(error);
  emit(disconnected);
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Reconnect' })));
  expect(status()).toBe('Disconnected from files.example.com: Server key changed');
  expect(onLog).toHaveBeenCalledWith(error.message, 'error');
  expect(screen.getByRole('button', { name: 'Reconnect' }).disabled).toBe(false);
  await act(async () => vi.advanceTimersByTimeAsync(60_000));
  expect(connection.reconnect).toHaveBeenCalledTimes(1);
});

it('keeps polling in needsTrust and checks the server key only on request', async () => {
  vi.useFakeTimers();
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const profile = { id: creds.profileId, host: creds.host, username: creds.username, authKind: 'password' };
  const { connection, emit } = setup([profile]);
  await act(async () => {});
  connection.alive.mockResolvedValue(needsTrust);
  connection.open.mockRejectedValue(Object.assign(new Error('Unknown key'), { code: unknownKey.code, details: unknownKey }));
  emit(needsTrust);
  expect(status()).toBe('Server key not trusted for files.example.com');
  const checkKey = screen.getByRole('button', { name: 'Check server key' });
  expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();

  await act(async () => vi.advanceTimersByTimeAsync(60_000));
  expect(connection.alive).toHaveBeenCalledTimes(4);
  expect(status()).toBe('Server key not trusted for files.example.com');
  expect(connection.reconnect).not.toHaveBeenCalled();
  expect(connection.open).not.toHaveBeenCalled();

  await act(async () => fireEvent.click(checkKey));
  expect(connection.open).toHaveBeenCalledOnce();
  expect(connection.open.mock.calls[0][0].profile.host).toBe(creds.host);
  expect(screen.getByRole('button', { name: 'Trust and connect' })).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
});

it('moves the session to needsTrust when reconnect fails with an unknown-key payload', async () => {
  const { connection, emit, onLog } = setup();
  connection.reconnect.mockRejectedValue(new Error(JSON.stringify(unknownKey)));
  emit(disconnected);
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Reconnect' })));
  expect(status()).toBe('Server key not trusted for files.example.com');
  expect(screen.getByRole('button', { name: 'Check server key' })).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
  expect(onLog.mock.calls.filter(([, type]) => type === 'error')).toEqual([]);
});

it('comes back by itself after a network failure, without a line in the log for each try', async () => {
  vi.useFakeTimers();
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const { connection, emit, onLog } = setup();
  connection.reconnect.mockRejectedValueOnce(new Error('failed on all resolved addresses')).mockResolvedValue(connected);
  emit(disconnected);
  await act(async () => vi.advanceTimersByTimeAsync(15_000));
  expect(connection.reconnect).toHaveBeenCalledTimes(1);
  expect(onLog).not.toHaveBeenCalled();
  connection.alive.mockResolvedValue({ ...disconnected, reason: 'Server unreachable' });
  await act(async () => vi.advanceTimersByTimeAsync(15_000));
  expect(connection.reconnect).toHaveBeenCalledTimes(2);
  expect(status()).toBe('Connected to files.example.com');
});

it.each(['Wrong password or key', 'Server key changed', undefined])('never tries again by itself after: %s', async (reason) => {
  vi.useFakeTimers();
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const { connection } = setup();
  connection.alive.mockResolvedValue({ ...disconnected, reason });
  await act(async () => vi.advanceTimersByTimeAsync(60_000));
  expect(connection.reconnect).not.toHaveBeenCalled();
});

it('polls every 15 seconds when visible and cleans up on session change and unmount', async () => {
  vi.useFakeTimers();
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const { connection, rerender, sidebar, unmount, unlisten } = setup();
  connection.alive.mockRejectedValueOnce(new Error('No primary session'));
  const advance = (ms) => act(async () => vi.advanceTimersByTimeAsync(ms));

  await advance(14_999);
  expect(connection.alive).not.toHaveBeenCalled();
  await advance(1);
  expect(connection.alive).toHaveBeenCalledTimes(1);
  expect(status()).toBe('Disconnected from files.example.com');
  await advance(15_000);
  expect(connection.alive).toHaveBeenCalledTimes(2);
  expect(status()).toBe('Disconnected from files.example.com: Connection lost');

  visibility.mockReturnValue('hidden');
  await advance(30_000);
  expect(connection.alive).toHaveBeenCalledTimes(2);
  visibility.mockReturnValue('visible');
  await advance(5_000);
  rerender(sidebar({ ...creds, sessionId: 'session-2' }));
  expect(unlisten).toHaveBeenCalledTimes(1);
  expect(status()).toBe('Connected to files.example.com');
  await advance(14_999);
  expect(connection.alive).toHaveBeenCalledTimes(2);
  await advance(1);
  expect(connection.alive).toHaveBeenCalledTimes(3);
  expect(status()).toBe('Connected to files.example.com');

  unmount();
  expect(unlisten).toHaveBeenCalledTimes(2);
  await advance(30_000);
  expect(connection.alive).toHaveBeenCalledTimes(3);
});

it('checks the key of the connected server, also when the form shows another one', async () => {
  const profile = { id: creds.profileId, host: creds.host, username: creds.username, authKind: 'password' };
  const other = { id: 'other', name: 'Other', host: 'other.example.com', username: 'root', authKind: 'password' };
  const { connection, emit } = setup([profile, other]);
  await act(async () => {});
  connection.open.mockRejectedValue(new Error('refused'));
  emit(needsTrust);
  fireEvent.click(screen.getByRole('button', { name: 'Edit details' }));
  fireEvent.change(screen.getByLabelText('Server address'), { target: { value: other.host } });
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Check server key' })));
  expect(connection.open).toHaveBeenCalledOnce();
  expect(connection.open.mock.calls[0][0].profile).toMatchObject({ id: creds.profileId, host: creds.host });
});

it.each([{ host: 'moved.example.com' }, { proxyJump: 'other-gateway' }, { protocol: 'ftp' }])('a key check does not go to the new address of a server that was changed: %o', async (change) => {
  const { connection, emit } = setup([{ id: creds.profileId, host: creds.host, username: creds.username, authKind: 'password', ...change }]);
  await act(async () => {});
  emit(needsTrust);
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Check server key' })));
  expect(connection.open).not.toHaveBeenCalled();
  expect(screen.getByText(/address of this server was changed/)).toBeTruthy();
});

it('a key check whose password comes late does not replace a server chosen meanwhile', async () => {
  listen.mockResolvedValue(vi.fn());
  const profile = { id: creds.profileId, host: creds.host, username: creds.username, authKind: 'password' };
  const secret = Promise.withResolvers();
  const connection = { alive: vi.fn().mockResolvedValue(needsTrust), open: vi.fn() };
  let turns = 0;
  const takeTurn = () => { const mine = ++turns; return () => mine === turns; };
  render(<DialogProvider><ConnectionSidebar client={{ connection, presets: { loadSecret: () => secret.promise } }} creds={creds} profiles={[profile]} onLog={vi.fn()} takeTurn={takeTurn} /></DialogProvider>);
  act(() => listen.mock.lastCall[1]({ payload: needsTrust }));
  fireEvent.click(screen.getByRole('button', { name: 'Check server key' }));
  takeTurn();
  await act(async () => secret.resolve({ password: 'pw' }));
  expect(connection.open).not.toHaveBeenCalled();
});
