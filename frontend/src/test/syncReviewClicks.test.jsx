// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import SyncReviewModal from '../components/SyncReviewModal.jsx';
import { desktopClient } from '../client/desktopClient.ts';

const scan = vi.hoisted(() => ({ phase: 'complete' }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async (_, notify) => {
    notify({ payload: { planId: 'plan-1', phase: scan.phase } });
    return () => {};
  } }));
// jsdom has no layout: render the first 25 rows the way the virtualizer would in a real viewport.
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: (opts) => ({
    getTotalSize: () => (opts?.count || 0) * 36,
    getVirtualItems: () => Array.from({ length: Math.min(opts?.count || 0, 25) }, (_, i) => ({ index: i, key: i, size: 36, start: i * 36 })),
  }),
}));

// Real shapes: sync plan entries and totals as syncPlan.page resolves them (see syncReviewModalComponent.test.jsx).
const row = (id, relativePath, actionKind, extra = {}) => ({ id, relativePath, actionKind, entryType: 'file', localSize: 100, localMtime: 1, remoteSize: 50, remoteMtime: 1, ...extra });
const entries = [row('1', 'src/main.rs', 'UploadNew'), row('2', 'assets/logo.png', 'UploadNewer'), row('3', 'temp/cache.tmp', 'DeleteExtraneous'), row('4', 'README.md', 'Identical')];
const totals = { totalFiles: 4, totalBytes: 400, uploadNewCount: 1, uploadNewBytes: 100, uploadNewerCount: 1, uploadNewerBytes: 100, downloadNewCount: 0, downloadNewBytes: 0, downloadNewerCount: 0, downloadNewerBytes: 0, deleteExtraneousCount: 1, deleteExtraneousBytes: 50, conflictCount: 0, conflictBytes: 0, identicalCount: 1, identicalBytes: 100, skippedCount: 0, skippedBytes: 0 };
const applied = { queuedTransfers: 2, deletedEntries: 0, staleEntries: 0, skippedEntries: 0, results: [] };

beforeEach(() => {
  Object.assign(desktopClient.syncPlan, {
    start: vi.fn().mockResolvedValue({ planId: 'plan-1' }),
    page: vi.fn().mockResolvedValue({ entries, totalFiltered: 4, totals, isComplete: true }),
    apply: vi.fn().mockResolvedValue(applied),
    cancel: vi.fn().mockResolvedValue(true),
    previewDiff: vi.fn().mockResolvedValue({ path: 'x', isBinary: false, diffMode: 'unified', totalInsertions: 0, totalDeletions: 0, lines: [] }),
  });
});
afterEach(() => { cleanup(); vi.clearAllMocks(); scan.phase = 'complete'; });

function setup(props = {}) {
  const cb = { onClose: vi.fn(), onApplied: vi.fn() };
  render(<SyncReviewModal isOpen profileId="prof-1" localPath={'C:\\work\\site'} remotePath="/var/www/site" initialMode="localToRemote" {...cb} {...props} />);
  return cb;
}
const ready = () => screen.findByTestId('row-checkbox-1');
const id = (testId) => screen.getByTestId(testId);

it('opening scans the two folders in the chosen direction and lists the plan', async () => {
  setup();
  await ready();
  expect(desktopClient.syncPlan.start).toHaveBeenCalledWith({ profileId: 'prof-1', localPath: 'C:\\work\\site', remotePath: '/var/www/site', mode: 'localToRemote', deleteExtraneous: true });
  expect(desktopClient.syncPlan.page).toHaveBeenCalledWith({ planId: 'plan-1', offset: 0, limit: 50000 });
  expect(id('sync-row-0').textContent).toContain('src/main.rs');
  expect(id('sync-row-3').textContent).toContain('README.md');
});

it('the direction buttons scan again in that direction', async () => {
  setup();
  await ready();
  fireEvent.click(id('mode-btn-remoteToLocal'));
  await waitFor(() => expect(desktopClient.syncPlan.start).toHaveBeenLastCalledWith(expect.objectContaining({ mode: 'remoteToLocal' })));
  await ready();
  fireEvent.click(id('mode-btn-twoWay'));
  await waitFor(() => expect(desktopClient.syncPlan.start).toHaveBeenLastCalledWith(expect.objectContaining({ mode: 'twoWay' })));
  expect(desktopClient.syncPlan.start).toHaveBeenCalledTimes(3);
});

it('while scanning the direction buttons are off and Stop cancels the plan', async () => {
  scan.phase = 'planning';
  setup();
  await screen.findByText('Comparing...');
  expect(id('sync-scanning-view')).toBeTruthy();
  expect(id('mode-btn-twoWay').disabled).toBe(true);
  fireEvent.click(id('cancel-scan-btn'));
  await waitFor(() => expect(desktopClient.syncPlan.cancel).toHaveBeenCalledWith('plan-1'));
  expect(screen.queryByTestId('sync-scanning-view')).toBeNull();
});

it('Stop while the finished plan is loading drops the plan', async () => {
  let finishPage;
  desktopClient.syncPlan.page.mockReturnValueOnce(new Promise((resolve) => { finishPage = resolve; }));
  setup();
  await waitFor(() => expect(desktopClient.syncPlan.page).toHaveBeenCalled());
  fireEvent.click(id('cancel-scan-btn'));
  expect(screen.queryByTestId('sync-scanning-view')).toBeNull();
  await act(async () => { finishPage({ entries: [], totals, isComplete: true }); });
  expect(id('sync-idle-view')).toBeTruthy();
  expect(screen.queryByTestId('sync-table-body')).toBeNull();
});

it('a failed scan shows the error and Compare again scans again', async () => {
  desktopClient.syncPlan.start.mockRejectedValueOnce(new Error('connection lost'));
  setup();
  expect((await screen.findByTestId('sync-error-view')).textContent).toContain('connection lost');
  fireEvent.click(id('retry-scan-btn'));
  await ready();
  expect(desktopClient.syncPlan.start).toHaveBeenCalledTimes(2);
});

it('without a remote folder it shows an error and does not scan', async () => {
  setup({ remotePath: '' });
  expect((await screen.findByTestId('sync-error-view')).textContent).toContain('Choose a local folder and a server folder first.');
  expect(desktopClient.syncPlan.start).not.toHaveBeenCalled();
});

it('the Deletes and Same tabs show only their rows', async () => {
  setup();
  await ready();
  fireEvent.click(id('filter-tab-deletes'));
  expect(id('sync-row-0').textContent).toContain('temp/cache.tmp');
  expect(screen.queryByTestId('sync-row-1')).toBeNull();
  fireEvent.click(id('filter-tab-identical'));
  expect(id('sync-row-0').textContent).toContain('README.md');
  expect(screen.queryByTestId('sync-row-1')).toBeNull();
});

it('Select none clears the selection and turns Sync off; Select all brings back the transfers but not the delete', async () => {
  setup();
  await ready();
  fireEvent.click(screen.getByRole('button', { name: 'Select none' }));
  expect(id('row-checkbox-1').checked).toBe(false);
  expect(id('row-checkbox-2').checked).toBe(false);
  expect(id('apply-btn').disabled).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Select all' }));
  expect(id('row-checkbox-1').checked).toBe(true);
  expect(id('row-checkbox-2').checked).toBe(true);
  expect(id('row-checkbox-3').checked).toBe(false);
  expect(id('apply-btn').disabled).toBe(false);
});

it('Sync without deletions queues the selected transfers, shows the result and reports it', async () => {
  const cb = setup();
  await ready();
  fireEvent.click(id('row-checkbox-2'));
  fireEvent.click(id('apply-btn'));
  const done = await screen.findByTestId('sync-applied-view');
  expect(desktopClient.syncPlan.apply).toHaveBeenCalledWith({ planId: 'plan-1', selectedEntryIds: ['1'], options: { deleteExtraneous: true, confirmDeletes: false } });
  expect(screen.queryByTestId('delete-confirm-modal')).toBeNull();
  expect(done.textContent).toMatch(/^Sync started2 transfers added/);
  expect(cb.onApplied).toHaveBeenCalledWith(applied);
});

it('after syncing, stale entries are flagged, Compare again rescans and Done closes', async () => {
  desktopClient.syncPlan.apply.mockResolvedValueOnce({ ...applied, staleEntries: 1 });
  const cb = setup();
  await ready();
  fireEvent.click(id('apply-btn'));
  const done = await screen.findByTestId('sync-applied-view');
  expect(id('stale-warning-note')).toBeTruthy();
  fireEvent.click(within(done).getByRole('button', { name: 'Compare again' }));
  await ready();
  expect(desktopClient.syncPlan.start).toHaveBeenCalledTimes(2);
  fireEvent.click(id('apply-btn'));
  fireEvent.click(within(await screen.findByTestId('sync-applied-view')).getByRole('button', { name: 'Done' }));
  expect(cb.onClose).toHaveBeenCalledTimes(1);
});

it('a failed sync shows the error', async () => {
  desktopClient.syncPlan.apply.mockRejectedValueOnce(new Error('plan expired'));
  setup();
  await ready();
  fireEvent.click(id('apply-btn'));
  expect((await screen.findByTestId('sync-error-view')).textContent).toContain('plan expired');
});

it('clicking a row opens the diff panel; the view buttons switch it and clicking again or Close hides it', async () => {
  setup();
  await ready();
  fireEvent.click(id('sync-row-0'));
  const panel = await screen.findByTestId('sync-diff-viewer-panel');
  expect(panel.textContent).toContain('src/main.rs');
  await screen.findByTestId('unified-diff-view');
  fireEvent.click(id('diff-mode-side-by-side-btn'));
  expect(id('side-by-side-diff-view')).toBeTruthy();
  fireEvent.click(id('diff-mode-unified-btn'));
  expect(id('unified-diff-view')).toBeTruthy();
  fireEvent.click(id('sync-row-0'));
  expect(screen.queryByTestId('sync-diff-viewer-panel')).toBeNull();
  fireEvent.click(id('sync-row-1'));
  await screen.findByTestId('sync-diff-viewer-panel');
  fireEvent.click(id('diff-close-btn'));
  expect(screen.queryByTestId('sync-diff-viewer-panel')).toBeNull();
});

it('Close and Cancel close the dialog without applying', async () => {
  const cb = setup();
  await ready();
  fireEvent.click(id('close-btn'));
  fireEvent.click(id('cancel-btn'));
  expect(cb.onClose).toHaveBeenCalledTimes(2);
  expect(desktopClient.syncPlan.apply).not.toHaveBeenCalled();
});

it('a new comparison shows everything again, not only what an old search left', async () => {
  setup();
  await ready();
  fireEvent.change(screen.getByRole('textbox'), { target: { value: 'logo' } });
  expect(screen.queryByTestId('row-checkbox-1')).toBeNull();
  fireEvent.click(id('mode-btn-twoWay'));
  await ready();
  expect(screen.getByRole('textbox').value).toBe('');
});
