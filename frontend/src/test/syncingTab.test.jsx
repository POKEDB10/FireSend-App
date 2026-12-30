// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import SyncingTab from '../components/shell/SyncingTab.jsx';

// Real shapes: dialog_pick_upload_folder -> ApiResponse<Option<String>>; auto_sync_list -> ApiResponse<Vec<SyncWatcherState>>;
// auto_sync_start(input: AutoSyncStartInput) -> ApiResponse<String>; auto_sync_stop(id) -> ApiResponse<Value>.
const watcher = { id: 'w1', profileId: 'p1', localPath: 'C:\\site', remotePath: '/var/www', mirrorDeletions: false, active: true, createdAt: 1, debounceMs: null };
const ok = (data) => ({ ok: true, data, error: null, code: null });
const refused = (error) => ({ ok: false, data: null, error, code: 'E' });
let replies;
const invoke = vi.fn();
let previousInternals;

beforeEach(() => {
  previousInternals = window.__TAURI_INTERNALS__;
  window.__TAURI_INTERNALS__ = { invoke };
  replies = { auto_sync_list: ok([]), dialog_pick_upload_folder: ok('C:\\Users\\me\\site'), auto_sync_start: ok('w2'), auto_sync_stop: ok({}) };
  invoke.mockReset();
  invoke.mockImplementation(async (command) => replies[command] ?? ok(null));
  vi.spyOn(window, 'alert').mockImplementation(() => {});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.__TAURI_INTERNALS__ = previousInternals; });

const localInput = () => screen.getByLabelText('Local folder');

it('Browse fills the local folder from the picker', async () => {
  render(<SyncingTab creds={{ profileId: 'p1' }} localPath="" currentPath="/var/www" />);
  fireEvent.click(screen.getByRole('button', { name: 'Browse' }));
  await waitFor(() => expect(localInput().value).toBe('C:\\Users\\me\\site'));
});

it('a refused start shows the backend message and keeps the form; missing paths are reported inline, not by alert', async () => {
  replies.auto_sync_start = refused('Profile id is required.');
  render(<SyncingTab creds={{ profileId: 'p1' }} localPath={'C:\\site'} currentPath="/var/www" />);
  fireEvent.click(screen.getByRole('button', { name: 'Watch local folder' }));
  await screen.findByText('Profile id is required.');
  expect(localInput().value).toBe('C:\\site');
  expect(invoke).toHaveBeenCalledWith('auto_sync_start', {
    input: { profileId: 'p1', localPath: 'C:\\site', remotePath: '/var/www', mirrorDeletions: false, debounceMs: null },
  });
  fireEvent.change(localInput(), { target: { value: '' } });
  fireEvent.click(screen.getByRole('button', { name: 'Watch local folder' }));
  await screen.findByText('Choose a local folder and a server folder first.');
  expect(window.alert).not.toHaveBeenCalled();
});

it('lists watchers from the wrapped response, and a refused stop shows the message', async () => {
  replies.auto_sync_list = ok([watcher]);
  replies.auto_sync_stop = refused('Watcher id is required.');
  render(<SyncingTab creds={{ profileId: 'p1' }} localPath="" currentPath="/var/www" />);
  fireEvent.click(await screen.findByRole('button', { name: 'Stop' }));
  await screen.findByText('Watcher id is required.');
  expect(invoke).toHaveBeenCalledWith('auto_sync_stop', { id: 'w1' });
});

it('the local folder follows the pane only while the field is empty', () => {
  const view = (localPath) => <SyncingTab creds={{ profileId: 'p1' }} localPath={localPath} currentPath="/var/www" />;
  const { rerender } = render(view(''));
  expect(localInput().value).toBe('');
  rerender(view('C:/a'));
  expect(localInput().value).toBe('C:/a');
  rerender(view('C:/b'));
  expect(localInput().value).toBe('C:/a');
  fireEvent.change(localInput(), { target: { value: 'C:/mine' } });
  rerender(view('C:/c'));
  expect(localInput().value).toBe('C:/mine');
  fireEvent.change(localInput(), { target: { value: '' } });
  rerender(view('C:/c'));
  expect(localInput().value).toBe('');
  rerender(view('C:/d'));
  expect(localInput().value).toBe('C:/d');
});

it('the remote folder follows the pane only while the field is empty or the root', () => {
  const remoteInput = () => screen.getByLabelText('Server folder');
  const view = (currentPath) => <SyncingTab creds={{ profileId: 'p1' }} localPath="" currentPath={currentPath} />;
  const { rerender } = render(view('/'));
  expect(remoteInput().value).toBe('/');
  rerender(view('/srv'));
  expect(remoteInput().value).toBe('/srv');
  rerender(view('/var'));
  expect(remoteInput().value).toBe('/srv');
  fireEvent.change(remoteInput(), { target: { value: '/mine' } });
  rerender(view('/x'));
  expect(remoteInput().value).toBe('/mine');
  fireEvent.change(remoteInput(), { target: { value: '/' } });
  rerender(view('/y'));
  expect(remoteInput().value).toBe('/y');
  fireEvent.change(remoteInput(), { target: { value: '' } });
  rerender(view('/y'));
  expect(remoteInput().value).toBe('');
  rerender(view('/z'));
  expect(remoteInput().value).toBe('/z');
});
