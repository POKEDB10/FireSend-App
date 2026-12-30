// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, createEvent, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import DirectoryTree from '../components/DirectoryTree.jsx';
import FileBrowser from '../components/FileBrowser.jsx';
import LocalBrowser from '../components/LocalBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { droppedFilePaths, refuseStrayFileDrops } from '../services/droppedFiles.js';
import { useConnectionStore } from '../stores/connectionStore.js';

const { client, handlers, invoke } = vi.hoisted(() => ({
  invoke: vi.fn(),
  client: {
    local: { list: vi.fn(async () => ({ realPath: 'C:\\', list: [] })) },
    remote: { list: vi.fn(async () => ({ realPath: '/srv', list: [{ name: 'docs', path: '/srv/docs', type: 'dir', size: 0, mtime: 1 }] })) },
    native: {}, transfers: {}, deleteJobs: {},
  },
  handlers: {},
}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/core', async (original) => ({ ...(await original()), invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name, handler) => { handlers[name] = handler; return () => { delete handlers[name]; }; },
}));

// As in WebView2: a dropped file has a name and no path; the app answers with the paths of the files it was handed.
const file = { name: 'a.txt' };
const drag = { types: ['Files'], files: [file], getData: () => '' };

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  window.chrome = { webview: { postMessageWithAdditionalObjects: vi.fn((message, files) => {
    const { firesendDropped: id } = JSON.parse(message); // only text gets past the framework's own handler
    handlers['desktop:files-dropped']({ payload: { id: id + 1, paths: ['C:\\another drop'] } });
    handlers['desktop:files-dropped']({ payload: { id, paths: files.map((f) => `C:\\in\\${f.name}`) } });
  }) } };
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); delete window.chrome; });

it('files from another program dropped on a server folder are uploaded there', async () => {
  useConnectionStore.setState({ activeProfile: { id: 'p1' } });
  const onQueueUpload = vi.fn(async () => {});
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DialogProvider><FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv" onQueueUpload={onQueueUpload} /></DialogProvider>
    </QueryClientProvider>,
  );
  fireEvent.drop((await screen.findByTitle('docs')).closest('.fs-file-row'), { dataTransfer: drag });
  await waitFor(() => expect(onQueueUpload).toHaveBeenCalled());
  expect(onQueueUpload.mock.calls[0].slice(0, 2)).toEqual([['C:\\in\\a.txt'], '/srv/docs']);
  expect(handlers['desktop:files-dropped']).toBeUndefined();
});

it('on Linux the app is asked for the paths it saw', async () => {
  delete window.chrome;
  invoke.mockResolvedValue({ ok: true, data: ['/home/me/a b.txt'] });
  // What WebKitGTK shows of dropped files: no names, no content.
  const seen = { types: ['text/uri-list', 'text/html'], files: [], getData: () => '' };
  expect(await droppedFilePaths(seen)).toEqual(['/home/me/a b.txt']);
  expect(invoke.mock.calls[0][0]).toBe('dragged_file_paths');
  invoke.mockRejectedValue(new Error('no such command'));
  expect(await droppedFilePaths(seen)).toEqual([]);
  invoke.mockClear();
  expect(await droppedFilePaths({ types: ['text/plain'], files: [] })).toEqual([]);
  expect(invoke).not.toHaveBeenCalled();
});

it('files dropped on the local list are uploaded to the open server folder', async () => {
  const onQueueUpload = vi.fn(async () => {});
  const { container } = render(<DialogProvider><LocalBrowser onQueueUpload={onQueueUpload} remoteTargetPath="/srv" /></DialogProvider>);
  await waitFor(() => expect(client.local.list).toHaveBeenCalled());
  fireEvent.drop(container.querySelector('.fs-file-list, .fs-local-browser, [data-local-drop-target]') || container.firstChild, { dataTransfer: drag });
  await waitFor(() => expect(onQueueUpload).toHaveBeenCalledWith(['C:\\in\\a.txt'], '/srv'));
});

it('files dropped on a folder of the server tree are uploaded there', async () => {
  const onQueueUpload = vi.fn(async () => {});
  const list = async () => ({ list: [{ type: 'dir', path: '/web', name: 'web' }] });
  render(<DirectoryTree rootPath="/" currentPath="/" isRemote fetchChildren={list} onQueueUpload={onQueueUpload} />);
  fireEvent.drop((await screen.findByText('web')).closest('.fs-directory-tree__row'), { dataTransfer: drag });
  await waitFor(() => expect(onQueueUpload).toHaveBeenCalledWith(['C:\\in\\a.txt'], '/web'));
});

it('a file dropped where nothing takes it does not open in place of the app; dragged text is left alone', () => {
  refuseStrayFileDrops();
  const field = document.body.appendChild(document.createElement('input'));
  const drop = (types, target = document.body) => {
    const event = createEvent.drop(target, { dataTransfer: { types } });
    fireEvent(target, event);
    return event.defaultPrevented;
  };
  expect([drop(['Files']), drop(['text/plain'])]).toEqual([true, false]);
  expect([drop(['Files'], field), drop(['text/uri-list']), drop(['text/uri-list'], field)]).toEqual([true, true, false]);
  field.remove();
});
