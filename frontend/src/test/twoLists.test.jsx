// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import FileBrowser from '../components/FileBrowser.jsx';
import LocalBrowser from '../components/LocalBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { dragDropStore } from '../stores/dragDropStore.js';

const { client } = vi.hoisted(() => {
  const file = (path, name) => ({ name, path, type: 'file', size: 1, mtime: 1 });
  return {
    client: {
      local: {
        list: vi.fn(async (path) => {
          if (path === 'C:\\refused') throw new Error('Access is denied. (os error 5)');
          if (path === 'C:\\gone') throw new Error('The system cannot find the file specified. (os error 2)');
          return { realPath: 'C:\\', list: [file('C:\\mine.txt', 'mine.txt')] };
        }),
        delete: vi.fn(async () => true),
      },
      remote: {
        list: vi.fn(async (path) => {
          if (path !== '/srv') throw new Error('cannot open');
          return { realPath: '/srv', list: [file('/srv/server.txt', 'server.txt')] };
        }),
        stat: vi.fn(async (path) => {
          if (path === '/gone') throw new Error('[SFTP(2)] no such file');
          return { path, type: 'f' };
        }),
      },
      native: {}, transfers: {}, deleteJobs: {},
    },
  };
});
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const onQueueUpload = vi.fn(async () => {});
const click = (element) => { fireEvent.pointerDown(element); fireEvent.click(element); };
const pressDelete = () => fireEvent.keyDown(document.activeElement, { key: 'Delete' });

beforeEach(async () => {
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DialogProvider>
        <div data-testid="local"><LocalBrowser onQueueUpload={onQueueUpload} remoteTargetPath="/srv" /></div>
        <div data-testid="server"><FileBrowser sessionId="s1" isConnected profileId="p1" initialPath="/srv" onQueueUpload={onQueueUpload} /></div>
        <button type="button">elsewhere</button>
      </DialogProvider>
    </QueryClientProvider>,
  );
  click(await screen.findByTitle('server.txt'));
  click(await screen.findByTitle('mine.txt'));
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); onQueueUpload.mockClear(); });

it('Delete asks only about the list that was clicked last', async () => {
  pressDelete();
  const dialog = await screen.findByRole('dialog');
  expect(dialog.textContent).toContain('mine.txt');
  fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
});

it('Delete does nothing after a click outside both lists', async () => {
  click(screen.getByText('elsewhere'));
  pressDelete();
  await new Promise((done) => { setTimeout(done, 50); });
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('a local file let go inside the local list is not uploaded', async () => {
  const row = screen.getByTitle('mine.txt').closest('.fs-file-row');
  dragDropStore.startLocalDrag(['C:\\mine.txt'], 'C:\\');
  fireEvent.drop(row, { dataTransfer: { types: ['text/plain'], files: [], getData: () => '' } });
  await new Promise((done) => { setTimeout(done, 50); });
  expect(onQueueUpload).not.toHaveBeenCalled();
});

it.each([
  ['local', 'C:\\refused', false], ['local', 'C:\\gone', true],
  ['server', '/etc/hosts', false], ['server', '/gone', true],
])('a typed path (%s %s) offers to create it only when it is missing', async (pane, path, offered) => {
  const box = screen.getByTestId(pane);
  fireEvent.click(box.querySelector('.fs-address-bar'));
  const input = box.querySelector('.fs-address-bar input');
  fireEvent.change(input, { target: { value: path } });
  fireEvent.keyDown(input, { key: 'Enter' });
  await new Promise((done) => { setTimeout(done, 100); });
  expect(Boolean(screen.queryByText('Path not found'))).toBe(offered);
});
