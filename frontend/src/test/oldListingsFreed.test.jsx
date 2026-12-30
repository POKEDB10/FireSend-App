// @vitest-environment jsdom
import { setFlagsFromString } from 'node:v8';
import { runInNewContext } from 'node:vm';
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, render } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import LocalBrowser from '../components/LocalBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { useConnectionStore } from '../stores/connectionStore.js';

const { client } = vi.hoisted(() => ({ client: { remote: {}, local: {}, native: {}, transfers: {}, deleteJobs: {} } }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const wait = (ms) => act(() => new Promise((resolve) => { setTimeout(resolve, ms); }));

/** Shows 12 listings (local: two folders in turn) with a progress update after each. */
async function listingsLeft(kind, view) {
  setFlagsFromString('--expose-gc');
  const collect = runInNewContext('gc');
  const old = [];
  client[kind].list = vi.fn(async () => {
    const list = Array.from({ length: 200 }, (_, n) => ({ name: `f${n}`, path: `/srv/f${n}`, type: 'file', size: old.length, mtime: 1 }));
    old.push(new globalThis.WeakRef(list[0]));
    return { realPath: kind === 'local' ? `/srv${old.length % 2}` : '/srv', list };
  });
  const queries = new QueryClient();
  const show = (token) => <QueryClientProvider client={queries}><DialogProvider>{view(token)}</DialogProvider></QueryClientProvider>;
  const { rerender } = render(show(0));
  await wait(50);
  for (let token = 1; token <= 12; token += 1) {
    rerender(show(token));
    await wait(20);
    rerender(show(token)); // a progress update: new transfers, same folder
    await wait(5);
  }
  client[kind].list.mockClear();
  await wait(50);
  collect();
  await wait(0);
  collect();
  expect(old.length).toBeGreaterThan(10);
  return old.filter((ref) => ref.deref()).length;
}

it('the server list lets go of old listings while transfers run', async () => {
  useConnectionStore.setState({ activeProfile: { id: 'p1' } });
  expect(await listingsLeft('remote', (token) => (
    <FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv" refreshToken={token} transfers={[{ id: 't', done: token }]} />
  ))).toBeLessThan(6);
});

it('the local list lets go of old listings', async () => {
  expect(await listingsLeft('local', (token) => <LocalBrowser refreshToken={token} />)).toBeLessThan(6);
});
