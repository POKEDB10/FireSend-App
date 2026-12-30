// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import SyncReviewModal from '../components/SyncReviewModal.jsx';
import { desktopClient } from '../client/desktopClient.ts';

vi.mock('@tauri-apps/api/event', () => ({ listen: async (_, notify) => {
  notify({ payload: { planId: 'plan-1', phase: 'complete' } });
  return () => {};
} }));
// jsdom has no layout: render the first 25 rows the way the virtualizer would in a real viewport.
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: (opts) => ({
    getTotalSize: () => (opts?.count || 0) * 36,
    getVirtualItems: () => Array.from({ length: Math.min(opts?.count || 0, 25) }, (_, i) => ({ index: i, key: i, size: 36, start: i * 36 })),
  }),
}));

const row = (id, relativePath) => ({ id, relativePath, actionKind: 'UploadNewer', entryType: 'file', localSize: 10, localMtime: 2, remoteSize: 9, remoteMtime: 1 });
// Real shape: viewer.rs FileDiffPreview / DiffLine (serde camelCase), old = local file, new = remote file.
const preview = {
  path: '/var/www/site/src/main.rs', isBinary: false, diffMode: 'unified', totalInsertions: 1, totalDeletions: 1,
  lines: [
    { oldLineno: 1, newLineno: 1, op: 'equal', content: 'fn main() {' },
    { oldLineno: 2, newLineno: null, op: 'delete', content: 'old_call();' },
    { oldLineno: null, newLineno: 2, op: 'insert', content: 'new_call();' },
  ],
};

beforeEach(() => {
  Object.assign(desktopClient.syncPlan, {
    start: vi.fn().mockResolvedValue({ planId: 'plan-1' }),
    page: vi.fn().mockResolvedValue({ entries: [row('1', 'src/main.rs'), row('2', '../../secret.txt')], totalFiltered: 2, totals: null, isComplete: true }),
    previewDiff: vi.fn().mockResolvedValue(preview),
  });
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });

async function openDiff(index, props = {}) {
  render(<SyncReviewModal isOpen onClose={vi.fn()} profileId="prof-1" localPath={'C:\\work\\site\\'} remotePath="/var/www/site/" {...props} />);
  await screen.findByTestId('row-checkbox-1');
  fireEvent.click(screen.getByTestId(`sync-row-${index}`));
  return screen.findByTestId('sync-diff-viewer-panel');
}

it('asks for the diff of the two files, not of the two folders', async () => {
  await openDiff(0);
  await waitFor(() => expect(desktopClient.syncPlan.previewDiff).toHaveBeenCalledWith({
    profileId: 'prof-1', localPath: 'C:\\work\\site/src/main.rs', remotePath: '/var/www/site/src/main.rs', relativePath: 'src/main.rs',
  }));
});

it('shows the counts and every line with its number and text', async () => {
  const panel = await openDiff(0);
  const view = await screen.findByTestId('unified-diff-view');
  expect(within(panel).getByText('+1 only on the server, -1 only on this PC')).toBeTruthy();
  const lines = [...view.children].map((line) => line.textContent);
  expect(lines).toEqual(['11 fn main() {', '2-old_call();', '2+new_call();']);
});

it('side by side puts the local lines left and the remote lines right', async () => {
  await openDiff(0);
  await screen.findByTestId('unified-diff-view');
  fireEvent.click(screen.getByTestId('diff-mode-side-by-side-btn'));
  const [left, right] = screen.getByTestId('side-by-side-diff-view').children;
  expect(within(left).getByText('old_call();')).toBeTruthy();
  expect(within(left).queryByText('new_call();')).toBeNull();
  expect(within(right).getByText('new_call();')).toBeTruthy();
  expect(within(right).getByText('fn main() {')).toBeTruthy();
});

it('a path that leaves the folder is not previewed', async () => {
  const panel = await openDiff(1);
  await waitFor(() => expect(panel.textContent).toContain('This path cannot be previewed.'));
  expect(desktopClient.syncPlan.previewDiff).not.toHaveBeenCalled();
});

it('a slow answer for the file before is not shown under the next file', async () => {
  let answerFirst;
  desktopClient.syncPlan.page.mockResolvedValue({ entries: [row('1', 'src/main.rs'), row('3', 'src/next.rs')], totalFiltered: 2, totals: null, isComplete: true });
  desktopClient.syncPlan.previewDiff.mockReturnValueOnce(new Promise((resolve) => { answerFirst = resolve; })).mockReturnValueOnce(new Promise(() => {}));
  const panel = await openDiff(0);
  fireEvent.click(screen.getByTestId('sync-row-1'));
  await act(async () => { answerFirst(preview); });
  expect(panel.textContent).toContain('src/next.rs');
  expect(panel.textContent).toContain('Comparing the two files...');
  expect(screen.queryByTestId('unified-diff-view')).toBeNull();
});

it('of 10,000 lines only those in sight are made, and the server is named', async () => {
  const lines = Array.from({ length: 10_000 }, (_, n) => ({ oldLineno: n + 1, newLineno: n + 1, op: 'equal', content: `line ${n}` }));
  desktopClient.syncPlan.previewDiff.mockResolvedValue({ ...preview, lines });
  await openDiff(0, { server: 'me@web:22' });
  expect((await screen.findByTestId('unified-diff-view')).children.length).toBeLessThan(200);
  fireEvent.click(screen.getByTestId('diff-mode-side-by-side-btn'));
  expect(screen.getByTestId('side-by-side-diff-view').querySelectorAll('.fs-diff__line').length).toBeLessThan(400);
  expect(screen.getByTestId('sync-review-paths').textContent).toContain('on me@web:22');
});
