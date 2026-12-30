// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { useConnectionStore } from '../stores/connectionStore.js';
import { useDirectorySizes } from '../hooks/useDirectorySizes.js';

const client = vi.hoisted(() => ({ local: {}, remote: { list: vi.fn(), dirSize: vi.fn() }, native: {}, transfers: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.clearAllMocks(); });

const rows = (from, to, dir = '/srv') => Array.from({ length: to - from }, (_, n) => ({ type: 'dir', path: `${dir}/d${from + n}` }));
function lookup() {
  const waiting = new Map();
  const asked = [];
  return {
    asked,
    waiting,
    fetchDirSize: (path) => {
      asked.push(path);
      return new Promise((resolve) => { waiting.set(path, resolve); });
    },
    answer: (path, size = 7) => act(async () => { const resolve = waiting.get(path); waiting.delete(path); resolve({ size, truncated: false }); }),
  };
}
const hook = (look, props) => renderHook((more) => useDirectorySizes({ fetchDirSize: look.fetchDirSize, currentDirectoryKey: '/srv', ...props, ...more }));
const rest = (ms = 200) => act(() => new Promise((resolve) => { setTimeout(resolve, ms); }));

it('asks only for the folders on screen, two at a time, and keeps the sizes when the queue changes', async () => {
  useConnectionStore.setState({ activeProfile: { id: 'p1' }, sessionId: 's1', isConnected: true });
  const list = Array.from({ length: 5000 }, (_, n) => ({ name: `d${String(n).padStart(4, '0')}`, path: `/d${String(n).padStart(4, '0')}`, type: 'dir', size: 0, mtime: 1 }));
  client.remote.list.mockResolvedValue({ realPath: '/', list });
  let running = 0; let most = 0;
  client.remote.dirSize.mockImplementation(async () => {
    running += 1; most = Math.max(most, running);
    await new Promise((resolve) => { setTimeout(resolve, 1); });
    running -= 1;
    return { size: 4096, truncated: false };
  });
  const queries = new QueryClient();
  const pane = (queueCount) => (
    <QueryClientProvider client={queries}><DialogProvider>
      <FileBrowser sessionId="s1" profileId="p1" isConnected queueCount={queueCount} />
    </DialogProvider></QueryClientProvider>
  );
  const view = render(pane(0));
  await screen.findByTitle('d0000');
  const shown = document.querySelectorAll('.fs-file-row').length;
  await waitFor(() => expect(screen.queryAllByText('...')).toHaveLength(0));
  await waitFor(() => expect(client.remote.dirSize).toHaveBeenCalledTimes(shown));
  expect(shown).toBeLessThan(60);
  expect(most).toBe(2);

  view.rerender(pane(9));
  await rest();
  expect(client.remote.dirSize).toHaveBeenCalledTimes(shown);
  expect(screen.queryAllByText('...')).toHaveLength(0);
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(client.remote.dirSize).toHaveBeenCalledTimes(2 * shown));
});

it('after a scroll only the new rows are asked, and a running answer is kept', async () => {
  const look = lookup();
  const { result, rerender } = hook(look, { entries: rows(0, 20) });
  await waitFor(() => expect(look.asked).toEqual(['/srv/d0', '/srv/d1']));
  rerender({ entries: rows(100, 103) });
  await rest();
  expect(look.asked).toHaveLength(2);
  await look.answer('/srv/d0', 11);
  await look.answer('/srv/d1', 12);
  expect(look.asked).toEqual(['/srv/d0', '/srv/d1', '/srv/d100', '/srv/d101']);
  rerender({ entries: rows(0, 2) });
  await rest();
  expect([result.current.directorySizes['/srv/d0'], result.current.directorySizes['/srv/d1']]).toEqual([11, 12]);
  expect(look.asked).toHaveLength(4);
});

it('leaving the folder drops what has not started', async () => {
  const look = lookup();
  const { rerender } = hook(look, { entries: rows(0, 20) });
  await waitFor(() => expect(look.asked).toHaveLength(2));
  rerender({ entries: rows(0, 1, '/other'), currentDirectoryKey: '/other' });
  await look.answer('/srv/d0');
  await look.answer('/srv/d1');
  await rest(20);
  expect(look.asked).toEqual(['/srv/d0', '/srv/d1', '/other/d0']);
});

it('an answer asked for before a refresh is not kept', async () => {
  const look = lookup();
  const entries = rows(0, 1);
  const { result, rerender } = hook(look, { entries, mutationKey: 0 });
  await waitFor(() => expect(look.asked).toHaveLength(1));
  const old = look.waiting.get('/srv/d0');
  rerender({ mutationKey: 1 });
  await rest();
  expect(look.asked).toHaveLength(2);
  await act(async () => old({ size: 1 }));
  expect(result.current.directorySizes['/srv/d0']).toBeNull();
  await look.answer('/srv/d0', 2);
  expect(result.current.directorySizes['/srv/d0']).toBe(2);
});

it('asks for a folder size again once an upload has been quiet for a while', async () => {
  useConnectionStore.setState({ activeProfile: { id: 'p1' }, sessionId: 's1', isConnected: true });
  client.remote.list.mockResolvedValue({ realPath: '/', list: [{ name: 'world', path: '/world', type: 'dir', size: 0, mtime: 1 }] });
  client.remote.dirSize.mockResolvedValue({ size: 3870, truncated: false });
  const queries = new QueryClient();
  const pane = (refreshToken) => (
    <QueryClientProvider client={queries}><DialogProvider>
      <FileBrowser sessionId="s1" profileId="p1" isConnected refreshToken={refreshToken} />
    </DialogProvider></QueryClientProvider>
  );
  const view = render(pane(0));
  await waitFor(() => expect(client.remote.dirSize).toHaveBeenCalledTimes(1));
  client.remote.dirSize.mockResolvedValue({ size: 4060, truncated: false });
  view.rerender(pane(1));
  await waitFor(() => expect(client.remote.dirSize).toHaveBeenCalledTimes(2), { timeout: 5000 });
  await waitFor(() => expect(document.querySelector('.fs-file-row').textContent).toContain('4.1 KB'));
}, 10_000);
