// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, render } from '@testing-library/react';
import WorkbenchShell from '../components/shell/WorkbenchShell.jsx';
import { LayoutProvider } from '../stores/layoutStore.jsx';

const pane = vi.hoisted(() => ({ remote: null, local: null }));
vi.mock('../components/shell/RemotePane.jsx', () => ({ default: (props) => { pane.remote = props; return null; } }));
vi.mock('../components/shell/LocalPane.jsx', () => ({ default: (props) => { pane.local = props; return null; } }));
vi.mock('../components/shell/BottomDock.jsx', () => ({ default: () => null }));
vi.mock('../components/shell/Sidebar.jsx', () => ({ default: () => null }));
afterEach(cleanup);

const up = (n, more) => ({ id: `u${n}`, profileId: 'p1', direction: 'up', status: 'queued', localPath: `C:\\in\\${n}.txt`, remotePath: `/srv/${n}.txt`, ...more });
const down = { id: 'd1', profileId: 'p1', direction: 'down', status: 'running', localPath: 'C:\\out\\a.txt', remotePath: '/srv/a.txt' };

it('skips what this connection already sends or fetches, and only that', async () => {
  const transfer = { enqueueUpload: vi.fn(async () => []), enqueueDownloadBatch: vi.fn(async () => []) };
  const transfers = [up(1), up(2, { status: 'completed' }), up(3, { profileId: 'p2' }), down];
  render(
    <LayoutProvider><WorkbenchShell client={{ transfer }} creds={{ sessionId: 's', profileId: 'p1' }} transfers={transfers} profiles={[]} localPath="C:\\out" remotePath="/srv" /></LayoutProvider>,
  );
  await act(() => pane.remote.onQueueUpload([1, 2, 3, 4].map((n) => `C:\\in\\${n}.txt`), '/srv'));
  expect(transfer.enqueueUpload).toHaveBeenCalledWith([2, 3, 4].map((n) => `C:\\in\\${n}.txt`), '/srv', { profileId: 'p1' });
  const queueDownload = Object.values(pane.local).find((value) => typeof value === 'function' && String(value).includes('enqueueDownloadBatch'));
  await act(() => queueDownload(['/srv/a.txt', '/srv/b.txt'], 'C:\\out'));
  expect(transfer.enqueueDownloadBatch).toHaveBeenCalledWith(['/srv/b.txt'], 'C:\\out', { profileId: 'p1' });
  await act(() => queueDownload(['/srv/a.txt'], 'C:\\other'));
  expect(transfer.enqueueDownloadBatch).toHaveBeenLastCalledWith(['/srv/a.txt'], 'C:\\other', { profileId: 'p1' });
});

it('reads each queued transfer once, however many files are dropped', async () => {
  const transfer = { enqueueUpload: vi.fn(async () => []) };
  let reads = 0;
  const transfers = Array.from({ length: 100 }, (_, n) => ({ ...up(n), get localPath() { reads += 1; return `C:\\in\\${n}.txt`; } }));
  render(
    <LayoutProvider><WorkbenchShell client={{ transfer }} creds={{ sessionId: 's', profileId: 'p1' }} transfers={transfers} profiles={[]} localPath="C:\\out" remotePath="/srv" /></LayoutProvider>,
  );
  const files = Array.from({ length: 500 }, (_, n) => `C:\\in\\${n}.txt`);
  await act(() => pane.remote.onQueueUpload(files, '/srv'));
  expect(transfer.enqueueUpload.mock.calls[0][0]).toHaveLength(400);
  expect(reads).toBe(100);
});
