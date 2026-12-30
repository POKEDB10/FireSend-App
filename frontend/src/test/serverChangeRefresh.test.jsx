// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { useConnectionStore } from '../stores/connectionStore.js';

const { client, handlers } = vi.hoisted(() => ({
  client: { remote: { list: vi.fn() }, native: {}, transfers: {}, deleteJobs: {} },
  handlers: {},
}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name, handler) => { handlers[name] = handler; return () => { delete handlers[name]; }; },
}));

const wait = (ms) => act(() => new Promise((resolve) => { setTimeout(resolve, ms); }));
const change = (path, event = 'remote:directory-changed') => handlers[event]({ payload: { profileId: 'p1', path } });

beforeEach(async () => {
  // Give virtualized rows a viewport in jsdom.
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  useConnectionStore.setState({ activeProfile: { id: 'p1' } });
  client.remote.list.mockReset().mockResolvedValue({ realPath: '/srv/site', list: [] });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DialogProvider><FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv/site" /></DialogProvider>
    </QueryClientProvider>,
  );
  await waitFor(() => expect(client.remote.list).toHaveBeenCalled());
  await waitFor(() => expect(handlers['mcp:filesystem-mutated']).toBeTruthy());
  await wait(50);
  client.remote.list.mockClear();
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('opening a folder reads it once, also when the server gives it another name', async () => {
  const list = [{ name: 'link', path: '/srv/site/link', type: 'dir', size: 0, mtime: 1 }];
  client.remote.list.mockResolvedValue({ realPath: '/srv/site', list });
  change('/srv/site');
  const row = (await screen.findByTitle('link')).closest('.fs-file-row');
  client.remote.list.mockReset().mockResolvedValue({ realPath: '/data/real', list: [] });
  fireEvent.doubleClick(row);
  await wait(500);
  expect(client.remote.list.mock.calls).toEqual([['/srv/site/link']]);
});

it('many changes on the server read the open folder once', async () => {
  for (let n = 0; n < 20; n += 1) change('/srv');
  change('/srv/site/a.txt');
  change('/srv/site/a.txt', 'mcp:filesystem-mutated');
  await wait(500);
  expect(client.remote.list).toHaveBeenCalledTimes(1);
});

it('a change in a folder that is not on screen reads nothing; one named like it is another folder', async () => {
  change('/var/log');
  change('/srv/site-old');
  await wait(500);
  expect(client.remote.list).not.toHaveBeenCalled();
  change('/');
  await wait(500);
  expect(client.remote.list).toHaveBeenCalledTimes(1);
});

it('a slow listing is not started again while it runs, and the last change is still shown', async () => {
  let finish;
  client.remote.list.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  change('/srv/site');
  await wait(400);
  change('/srv/site');
  await wait(700);
  expect(client.remote.list).toHaveBeenCalledTimes(1);
  await act(async () => finish({ realPath: '/srv/site', list: [] }));
  await wait(500);
  expect(client.remote.list).toHaveBeenCalledTimes(2);
});

it('a finished file does not throw away the listing that still runs; the folder is read again after it', async () => {
  cleanup();
  const view = (refreshToken) => (
    <QueryClientProvider client={new QueryClient()}>
      <DialogProvider><FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv/site" refreshToken={refreshToken} /></DialogProvider>
    </QueryClientProvider>
  );
  let answer;
  client.remote.list.mockReset().mockReturnValueOnce(new Promise((resolve) => { answer = resolve; })).mockResolvedValue({ realPath: '/srv/site', list: [] });
  const { rerender } = render(view(0));
  await waitFor(() => expect(client.remote.list).toHaveBeenCalledTimes(1));
  rerender(view(1));
  rerender(view(2));
  await wait(50);
  expect(client.remote.list).toHaveBeenCalledTimes(1);
  answer({ realPath: '/srv/site', list: [] });
  await waitFor(() => expect(client.remote.list).toHaveBeenCalledTimes(2));
  await wait(400);
  expect(client.remote.list).toHaveBeenCalledTimes(2);
});
