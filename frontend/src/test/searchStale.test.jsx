// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import LocalBrowser from '../components/LocalBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { useConnectionStore } from '../stores/connectionStore.js';

const client = vi.hoisted(() => {
  const side = () => ({ list: vi.fn(), search: vi.fn(), dirSize: async () => ({ size: 0, truncated: false }) });
  return { local: side(), remote: side(), native: {}, transfers: {} };
});
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const row = (path, type = 'file') => ({ name: path.split('/').pop(), path, type, size: 1, mtime: 1 });
let searches;
beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  useConnectionStore.setState({ activeProfile: { id: 'p1' }, sessionId: 's1', isConnected: true });
  searches = [];
  for (const side of ['local', 'remote']) {
    client[side].list.mockImplementation(async (path) => {
      const realPath = path || '/';
      const at = realPath === '/' ? '' : realPath;
      return { realPath, list: [row(`${at}/sub`, 'dir'), row(`${at}/plain.txt`)] };
    });
    client[side].search.mockImplementation((path, query) => new Promise((resolve) => {
      if (query) searches.push((names, truncated = false) => act(async () => resolve({ list: names.map((name) => row(`${path}/${name}`)), truncated })));
      else resolve({ list: [], truncated: false });
    }));
  }
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.clearAllMocks(); });

describe.each(['local', 'remote'])('%s pane', (side) => {
  const onLog = vi.fn();
  const open = async () => {
    const view = render(side === 'local'
      ? <DialogProvider><LocalBrowser onLog={onLog} /></DialogProvider>
      : <QueryClientProvider client={new QueryClient()}><DialogProvider><FileBrowser sessionId="s1" profileId="p1" isConnected onLog={onLog} /></DialogProvider></QueryClientProvider>);
    await screen.findByTitle('plain.txt');
    return view;
  };
  const box = () => screen.getByPlaceholderText('Search in subfolders');
  const search = (query) => {
    fireEvent.change(box(), { target: { value: query } });
    if (side === 'local') fireEvent.click(screen.getByRole('button', { name: 'Search' }));
    else fireEvent.keyDown(box(), { key: 'Enter' });
  };
  const ended = () => client[side].search.mock.calls.filter(([, query]) => query === '').length;

  it('shows nothing of a search answered after another folder was opened', async () => {
    await open();
    search('old');
    fireEvent.doubleClick(screen.getByTitle('sub').closest('.fs-file-row'));
    await waitFor(() => expect(ended()).toBe(1));
    await searches[0](['old.txt']);
    expect(screen.queryByTitle('old.txt')).toBeNull();
    expect(screen.queryByText(/search result/)).toBeNull();
    await screen.findByTitle('plain.txt');
  });

  it('"Clear search" empties the box, too', async () => {
    await open();
    search('plan');
    await searches[0](['plan.txt']);
    fireEvent.click(await screen.findByRole('button', { name: 'Clear search' }));
    expect(box().value).toBe('');
    expect(screen.queryByTitle('plan.txt')).toBeNull();
  });

  it('shows the newest of two searches, whichever answers last', async () => {
    await open();
    search('first');
    // Enter can start a new search while the Search button is busy.
    fireEvent.change(box(), { target: { value: 'second' } });
    fireEvent.keyDown(box(), { key: 'Enter' });
    expect(searches).toHaveLength(2);
    await searches[1](['second.txt']);
    await searches[0](['first.txt']);
    expect(await screen.findByTitle('second.txt')).toBeTruthy();
    expect(screen.queryByTitle('first.txt')).toBeNull();
    expect(ended()).toBe(0);
  });

  it('says when it did not look everywhere', async () => {
    await open();
    search('part');
    await searches[0](['part.txt'], true);
    await screen.findByText('Showing 1 search result(s), incomplete: some folders were not searched');
    expect(onLog).toHaveBeenCalledWith(expect.stringContaining('incomplete'), 'warn');
    fireEvent.click(screen.getByTitle('part.txt').closest('.fs-file-row'));
    await screen.findByText(/some folders were not searched, 1 selected$/);
  });

  it('emptying the box or closing the pane ends the running search once', async () => {
    const view = await open();
    fireEvent.change(box(), { target: { value: 'x' } });
    fireEvent.change(box(), { target: { value: '' } });
    expect(ended()).toBe(0);
    search('slow');
    fireEvent.change(box(), { target: { value: '' } });
    await waitFor(() => expect(ended()).toBe(1));
    await searches[0](['slow.txt']);
    expect(screen.queryByTitle('slow.txt')).toBeNull();
    search('again');
    view.unmount();
    expect(ended()).toBe(2);
  });
});
