// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, render, renderHook } from '@testing-library/react';
import { listen } from '@tauri-apps/api/event';
import App from '../App.jsx';
import { createAppClient } from '../client/appClient.js';
import WorkbenchShell from '../components/shell/WorkbenchShell.jsx';
import useEditorWorkspace from '../hooks/useEditorWorkspace.js';
import { LayoutProvider } from '../stores/layoutStore.jsx';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../client/appClient.js', () => ({ createAppClient: vi.fn() }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
const panes = vi.hoisted(() => ({ local: null, remote: null, renders: 0, last: null }));
vi.mock('../components/shell/LocalPane.jsx', () => ({ default: (props) => { panes.local = props; return null; } }));
vi.mock('../components/shell/RemotePane.jsx', () => ({ default: (props) => { panes.remote = props; return null; } }));
vi.mock('../components/shell/Sidebar.jsx', () => ({ default: () => null }));
vi.mock('../components/shell/TopChrome.jsx', () => ({ default: () => null }));
vi.mock('../components/RemoteEditorWorkspace.jsx', () => ({ default: () => null }));
vi.mock('../components/shell/BottomDock.jsx', () => ({
  default: (props) => { if (props.transfers !== panes.last) { panes.renders += 1; panes.last = props.transfers; } return null; },
}));

const transfer = {
  list: async () => [], listCompleted: async () => [], enqueueUpload: vi.fn(async () => []), enqueueDownloadBatch: vi.fn(async () => []),
};
beforeEach(() => {
  Object.assign(panes, { local: null, remote: null, renders: 0, last: null });
  createAppClient.mockReturnValue({ settings: { get: async () => ({}) }, presets: { list: async () => [] }, transfer });
});
afterEach(() => { cleanup(); vi.clearAllMocks(); vi.useRealTimers(); });

it('an upload and a download use the listed paths as they are', async () => {
  render(<LayoutProvider><WorkbenchShell client={{ transfer }} creds={{ sessionId: 's1', profileId: 'p1' }} transfers={[]} localPath="/home/me" remotePath="/srv" /></LayoutProvider>);
  await act(async () => { await panes.local.onQueueUpload(['/home/me/report '], '/srv/in '); });
  expect(transfer.enqueueUpload).toHaveBeenCalledWith(['/home/me/report '], '/srv/in ', { profileId: 'p1' });
  await act(async () => { await panes.local.onQueueDownloadFromRemote(['/srv/ data.txt', '/srv/b '], '/home/me/dir '); });
  expect(transfer.enqueueDownloadBatch).toHaveBeenCalledWith(['/srv/ data.txt', '/srv/b '], '/home/me/dir ', { profileId: 'p1' });
});

it('the editor keeps two files that differ only in a trailing space apart', () => {
  const { result } = renderHook(() => useEditorWorkspace());
  for (const remotePath of ['/srv/a', '/srv/a ']) act(() => { result.current.openFile({ source: 'remote', profileId: 'p1', remotePath }); });
  expect(result.current.workspace.tabs.map((tab) => tab.path)).toEqual(['/srv/a', '/srv/a ']);
});

const startApp = async () => {
  vi.useFakeTimers();
  await act(async () => { render(<App creds={{ sessionId: 's1', profileId: 'p1' }} />); });
  await act(() => vi.advanceTimersByTimeAsync(400));
  return (name) => listen.mock.calls.filter(([event]) => event === name).at(-1)?.[1] ?? (() => {});
};

it('one batch of updates changes the shown list once', async () => {
  const handler = await startApp();
  const before = panes.renders;
  const items = Array.from({ length: 50 }, (_, n) => ({ id: `t${n}`, name: `f${n}`, direction: 'up', status: 'running', size: 100, done: n }));
  await act(async () => { handler('desktop:transfer-progress-batch')({ payload: items }); });
  await act(() => vi.advanceTimersByTimeAsync(250));
  expect(panes.renders - before).toBe(1);
  expect(panes.last.map((item) => item.done)).toEqual(items.map((item) => item.done));
});

it('a file saved back from another app refreshes the server listing, a refused one does not', async () => {
  const handler = await startApp();
  const send = async (state) => {
    await act(async () => { handler('edit-external:state')({ payload: { editId: 'e1', path: '/srv/a', state } }); });
    await act(() => vi.advanceTimersByTimeAsync(200));
    return panes.remote.remoteRefreshToken ?? panes.remote.refreshToken;
  };
  const before = await send('conflict');
  expect(await send('failed')).toBe(before);
  expect(await send('uploaded')).toBe(before + 1);
});

it('files that keep finishing refresh only the list they land in, once a second, and once more at the end', async () => {
  const handler = await startApp();
  const seen = () => [panes.local.localRefreshToken ?? panes.local.refreshToken, panes.remote.remoteRefreshToken ?? panes.remote.refreshToken];
  const [local, remote] = seen();
  for (let n = 0; n < 30; n += 1) {
    await act(async () => { handler('desktop:transfer-progress-batch')({ payload: [{ id: `d${n}`, name: `d${n}`, direction: 'down', status: 'completed', size: 1, done: 1, updatedAt: n }] }); });
    await act(() => vi.advanceTimersByTimeAsync(100));
  }
  const during = seen()[0] - local;
  expect(during).toBeGreaterThanOrEqual(3);
  expect(during).toBeLessThanOrEqual(4);
  await act(() => vi.advanceTimersByTimeAsync(1000));
  expect(seen()).toEqual([local + during + 1, remote]);
});
