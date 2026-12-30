// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import SyncReviewModal from '../components/SyncReviewModal.jsx';
import { desktopClient } from '../client/desktopClient.ts';

vi.mock('@tauri-apps/api/event', () => ({ listen: async (_, notify) => {
    notify({ payload: { planId: 'plan-1', phase: 'complete' } });
    return () => {};
  } }));
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: (opts) => ({
    getTotalSize: () => (opts?.count || 0) * 36,
    getVirtualItems: () => Array.from({ length: Math.min(opts?.count || 0, 25) }, (_, i) => ({ index: i, key: i, size: 36, start: i * 36 })),
  }),
}));

// Real shapes: sync_plan_start -> { planId }; sync_plan_page -> { entries, totalFiltered, totals, isComplete }.
const entries = [
  { id: '1', relativePath: 'src/main.rs', actionKind: 'UploadNew', entryType: 'file', localSize: 1024, localMtime: 1728561200, remoteSize: null, remoteMtime: null },
  { id: '3', relativePath: 'temp/cache.tmp', actionKind: 'DeleteExtraneous', entryType: 'file', localSize: null, localMtime: null, remoteSize: 512, remoteMtime: 1728540000 },
];
const totals = {
  totalFiles: 2, totalBytes: 1536, uploadNewCount: 1, uploadNewBytes: 1024, uploadNewerCount: 0, uploadNewerBytes: 0,
  downloadNewCount: 0, downloadNewBytes: 0, downloadNewerCount: 0, downloadNewerBytes: 0, deleteExtraneousCount: 1,
  deleteExtraneousBytes: 512, conflictCount: 0, conflictBytes: 0, identicalCount: 0, identicalBytes: 0, skippedCount: 0, skippedBytes: 0,
};

beforeEach(() => {
  desktopClient.syncPlan.start = vi.fn().mockResolvedValue({ planId: 'plan-1' });
  desktopClient.syncPlan.page = vi.fn().mockResolvedValue({ entries, totalFiltered: 2, totals, isComplete: true });
  desktopClient.syncPlan.apply = vi.fn().mockResolvedValue({ queuedTransfers: 1, deletedEntries: 1, staleEntries: 0, skippedEntries: 0, results: [] });
});
afterEach(cleanup);

it('Sync review and its delete confirmation keep Tab inside and close on Escape one at a time', async () => {
  const onClose = vi.fn();
  render(<SyncReviewModal isOpen onClose={onClose} profileId="p1" localPath="C:/data" remotePath="/srv" initialMode="localToRemote" />);
  const review = screen.getByRole('dialog', { name: 'Review sync' });
  expect(review.getAttribute('aria-modal')).toBe('true');
  await waitFor(() => expect(review.contains(document.activeElement)).toBe(true));
  for (let i = 0; i < 40; i += 1) fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(review.contains(document.activeElement)).toBe(true);

  fireEvent.click(await screen.findByTestId('row-checkbox-3'));
  fireEvent.click(screen.getByTestId('apply-btn'));
  const confirm = screen.getByTestId('delete-confirm-modal');
  expect(confirm.getAttribute('aria-modal')).toBe('true');
  await waitFor(() => expect(confirm.contains(document.activeElement)).toBe(true));
  for (let i = 0; i < 10; i += 1) fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(confirm.contains(document.activeElement)).toBe(true);
  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(screen.queryByTestId('delete-confirm-modal')).toBeNull();
  expect(onClose).not.toHaveBeenCalled();
  expect(desktopClient.syncPlan.apply).not.toHaveBeenCalled();

  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(onClose).toHaveBeenCalledTimes(1);
});
