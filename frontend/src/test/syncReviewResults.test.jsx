// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import SyncReviewModal from '../components/SyncReviewModal.jsx';
import { desktopClient } from '../client/desktopClient.ts';

vi.mock('@tauri-apps/api/event', () => ({
  listen: async (_, notify) => {
    notify({ payload: { planId: 'plan-1', phase: 'complete' } });
    return () => {};
  },
}));
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: ({ count }) => ({
    getTotalSize: () => count * 36,
    getVirtualItems: () => Array.from({ length: Math.min(count, 25) }, (_, index) => ({
      index, key: index, size: 36, start: index * 36,
    })),
  }),
}));

afterEach(cleanup);

const upload = { id: 'last', relativePath: 'last.txt', actionKind: 'UploadNew', entryType: 'file', localSize: 100 };
const queued = { entryId: upload.id, relativePath: upload.relativePath, status: 'queued', message: null };

async function review(entries, results) {
  Object.assign(desktopClient.syncPlan, {
    start: vi.fn().mockResolvedValue({ planId: 'plan-1' }),
    page: vi.fn(async ({ offset, limit }) => ({
      entries: entries.slice(offset, offset + limit), totalFiltered: entries.length,
      totals: { totalFiles: entries.length }, isComplete: true,
    })),
    apply: vi.fn().mockResolvedValue({ queuedTransfers: 1, deletedEntries: 0, staleEntries: 0, skippedEntries: 0, results }),
    cancel: vi.fn().mockResolvedValue(true),
  });
  render(<SyncReviewModal isOpen profileId="prof-1" localPath="C:/work" remotePath="/site" initialMode="localToRemote" onClose={vi.fn()} />);
  return screen.findByTestId('search-input');
}

it('finds and applies the only actionable entry on page two and shows success', async () => {
  const entries = Array.from({ length: 50000 }, (_, i) => ({
    id: String(i), relativePath: i + '.txt', actionKind: 'Identical', entryType: 'file',
  }));
  entries.push(upload);
  const search = await review(entries, [queued]);
  fireEvent.change(search, { target: { value: 'last.txt' } });
  expect(screen.queryByTestId('sync-row-0')?.textContent ?? '').toContain('last.txt');
  expect(desktopClient.syncPlan.page).toHaveBeenLastCalledWith({ planId: 'plan-1', offset: 50000, limit: 50000 });
  fireEvent.click(screen.getByTestId('apply-btn'));
  expect((await screen.findByTestId('sync-applied-view')).textContent).toContain('Sync started');
  expect(desktopClient.syncPlan.apply).toHaveBeenCalledWith(expect.objectContaining({ selectedEntryIds: ['last'] }));
});

it('shows the failed path and message instead of success for mixed results', async () => {
  const blocked = { ...upload, id: 'blocked', relativePath: 'private/file.txt' };
  await review([upload, blocked], [queued, {
    entryId: blocked.id, relativePath: blocked.relativePath, status: 'error', message: 'Permission denied',
  }]);
  fireEvent.click(screen.getByTestId('apply-btn'));
  const done = await screen.findByTestId('sync-applied-view');
  expect(done.textContent).toContain('Sync started with errors');
  expect(done.textContent).toContain('1 of 2 actions failed');
  expect(done.textContent).toContain('private/file.txt');
  expect(done.textContent).toContain('Permission denied');
  expect(done.textContent).not.toContain('no errors');
});
