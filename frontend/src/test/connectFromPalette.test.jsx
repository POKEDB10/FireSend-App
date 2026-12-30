// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import App from '../App.jsx';
import { createAppClient } from '../client/appClient.js';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../client/appClient.js', () => ({ createAppClient: vi.fn() }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
let shell;
let watch = null;
vi.mock('../components/shell/WorkbenchShell.jsx', () => ({ default: (props) => { shell = props; watch?.(); return null; } }));

const saved = { id: 'p1', name: 'Web', host: 'web.example', port: 22, username: 'me' };
beforeEach(() => {
  createAppClient.mockReturnValue({
    settings: { get: async () => ({}) }, presets: { list: async () => [saved] },
    transfer: { list: async () => [], listCompleted: async () => [], queueSummary: async () => ({}) },
  });
});
afterEach(cleanup);

it('Connect in the palette signs in; the saved entry itself is no connection', async () => {
  const onConnect = vi.fn();
  const onConnectSaved = vi.fn();
  await act(async () => { render(<App onConnect={onConnect} onConnectSaved={onConnectSaved} />); });
  await act(async () => shell.onOpenCommandPalette());
  fireEvent.click(await screen.findByText('Connect: Web'));
  expect(onConnectSaved).toHaveBeenCalledWith(saved);
  expect(onConnect).not.toHaveBeenCalled();
});

it('another server starts in its own folder, also when both start in the one of the same name', async () => {
  const creds = (id) => ({ sessionId: id, profileId: id, host: id, port: 22, username: 'me', remotePath: '/' });
  let view;
  await act(async () => { view = render(<App creds={creds('a')} />); });
  await act(async () => shell.onRemotePathChange('/only/on/a'));
  expect(shell.remotePath).toBe('/only/on/a');
  await act(async () => view.rerender(<App creds={creds('b')} />));
  expect(shell.remotePath).toBe('/');
});

it('an upload from a web address that was being typed for one server closes when another takes its place', async () => {
  const creds = (id) => ({ sessionId: id, profileId: id, host: id, port: 22, username: 'me', remotePath: '/' });
  let view;
  await act(async () => { view = render(<App creds={creds('a')} />); });
  await act(async () => shell.onOpenCommandPalette());
  fireEvent.click(await screen.findByText('Upload from a URL'));
  expect(screen.getByPlaceholderText('https://example.com/file.zip')).toBeTruthy();
  await act(async () => view.rerender(<App creds={creds('b')} />));
  expect(screen.queryByPlaceholderText('https://example.com/file.zip')).toBeNull();
});

it('a new server is never shown together with the folder of the one before', async () => {
  const creds = (id, remotePath) => ({ sessionId: id, profileId: id, host: id, port: 22, username: 'me', remotePath });
  const seen = [];
  let view;
  await act(async () => { view = render(<App creds={creds('a', '/production')} />); });
  watch = () => seen.push(`${shell.creds?.profileId} ${shell.remotePath}`);
  await act(async () => view.rerender(<App creds={creds('b', '/staging')} />));
  watch = null;
  expect(seen.length).toBeGreaterThan(0);
  expect(new Set(seen)).toEqual(new Set(['b /staging']));
});
