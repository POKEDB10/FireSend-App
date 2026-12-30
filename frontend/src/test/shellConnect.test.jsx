// @vitest-environment jsdom
// Round 97: which server stays, and where the file of a link opens.
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, waitFor } from '@testing-library/react';

const h = vi.hoisted(() => {
  globalThis.document.body.innerHTML = '<div id="root"></div>';
  return { app: null, link: null, client: {} };
});
vi.mock('../client/appClient.js', () => ({ createAppClient: () => h.client }));
vi.mock('../App.jsx', () => ({ default: (props) => { h.app = props; return null; } }));
vi.mock('../hooks/useDeepLink.js', () => ({ default: (handler) => { h.link = handler; } }));
vi.mock('../components/onboarding/FirstRunSetup.jsx', () => ({ default: () => null, isFreshInstall: async () => false }));
vi.mock('../updates/desktopUpdater.js', () => ({ runDesktopUpdateCheck: async () => {} }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const saved = (id) => ({ id, name: id, host: `${id}.test`, port: 22, username: 'me' });
const later = () => { let done; const promise = new Promise((next) => { done = next; }); return { promise, done }; };
const secrets = { a: later(), b: { promise: Promise.resolve({}) } };
Object.assign(h.client, {
  settings: { get: async () => ({}), set: async () => ({}) },
  presets: { list: async () => [saved('a'), saved('b')], loadSecret: vi.fn((id) => secrets[id].promise) },
  connection: {
    active: async () => null, close: vi.fn(async () => true), closeSecondary: async () => true,
    open: vi.fn(async ({ profile }) => ({ sessionId: `s-${profile.id}`, profileId: profile.id, realPath: '/', server: `me@${profile.host}:22` })),
  },
  transfer: { pauseAll: async () => ({}) },
  files: { open: vi.fn(async () => 'files-1') },
});
beforeEach(() => { vi.clearAllMocks(); secrets.a = later(); });
afterEach(() => vi.restoreAllMocks());

it('the server chosen last stays, also when the password of the one before took longer', async () => {
  await act(async () => { await import('../main.jsx'); });
  await waitFor(() => expect(h.app).toBeTruthy());
  await act(async () => { h.app.onConnectSaved(saved('a')); });
  await act(async () => { await h.app.onConnectSaved(saved('b')); });
  expect(h.app.creds.profileId).toBe('b');
  await act(async () => secrets.a.done({}));
  expect(h.client.connection.open).toHaveBeenCalledTimes(1);
  expect(h.app.creds.profileId).toBe('b');
});

it('Disconnect also ends a connection that is still being made', async () => {
  await act(async () => { h.app.onConnectSaved(saved('a')); });
  await act(async () => { await h.app.onDisconnect(); });
  await act(async () => secrets.a.done({}));
  expect(h.client.connection.open).not.toHaveBeenCalled();
  expect(h.app.creds).toBeNull();
});

it('a link opens its file on the server it has just connected', async () => {
  await act(async () => { h.link({ action: 'open', profile: 'b', path: '/srv/a.txt' }); });
  await waitFor(() => expect(h.client.files.open).toHaveBeenCalledWith(
    [expect.objectContaining({ remotePath: '/srv/a.txt', profileId: 'b', server: 'me@b.test:22' })], { newWindow: false },
  ));
});

it('a link that waits for the start does not take the place of a server chosen later', async () => {
  document.body.innerHTML = '<div id="root"></div>';
  vi.resetModules();
  const start = later();
  h.client.connection.active = () => start.promise;
  await act(async () => { await import('../main.jsx'); });
  secrets.a.done({});
  await act(async () => { h.link({ action: 'connect', profile: 'a' }); });
  await act(async () => { await h.app.onConnectSaved(saved('b')); });
  await act(async () => start.done(null));
  expect(h.app.creds.profileId).toBe('b');
  expect(h.client.connection.open).toHaveBeenCalledTimes(1);
});

it('a server chosen while a link still looks for its own stays, wherever it was chosen', async () => {
  const listed = later();
  h.client.presets.list = () => listed.promise;
  await act(async () => { h.link({ action: 'connect', profile: 'a' }); h.link({ action: 'endpoint', endpoint: 'sftp://me@a.test' }); });
  secrets.a.done({});
  await act(async () => { await h.app.onConnectSaved(saved('b')); });
  await act(async () => listed.done([saved('a'), saved('b')]));
  expect(h.client.connection.open).toHaveBeenCalledTimes(1);
  expect(h.app.creds.profileId).toBe('b');
});

it('a server chosen in the side panel ends one that still waits for its password', async () => {
  await act(async () => { h.app.onConnectSaved(saved('a')); });
  const newest = h.app.takeTurn();
  await act(async () => secrets.a.done({}));
  expect(h.client.connection.open).not.toHaveBeenCalled();
  expect(newest()).toBe(true);
  await act(async () => { await h.app.onDisconnect(); });
  expect(newest()).toBe(false);
});

it('a link to an unknown server does not stop the one that is being connected', async () => {
  h.client.presets.list = async () => [saved('a')];
  await act(async () => { h.app.onConnectSaved(saved('a')); });
  await act(async () => { h.link({ action: 'connect', profile: 'nobody' }); });
  await act(async () => secrets.a.done({}));
  expect(h.app.creds.profileId).toBe('a');
});
