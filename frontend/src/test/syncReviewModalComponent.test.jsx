// @vitest-environment jsdom
import React from 'react';
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import '@testing-library/jest-dom/vitest';
import { render, screen, fireEvent, waitFor, cleanup } from '@testing-library/react';
import SyncReviewModal from '../components/SyncReviewModal.jsx';
import { desktopClient } from '../client/desktopClient.ts';

vi.mock('@tauri-apps/api/event', () => ({
  listen: async (_, notify) => {
    notify({ payload: { planId: 'plan-test-123', phase: 'complete' } });
    return () => {};
  },
}));

// Mock @tanstack/react-virtual to simulate viewport virtualization (max 25 rendered rows)
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: (opts) => {
    const totalCount = opts?.count || 0;
    const windowSize = Math.min(totalCount, 25);
    return {
      getTotalSize: () => totalCount * 36,
      getVirtualItems: () =>
        Array.from({ length: windowSize }, (_, i) => ({
          index: i,
          key: i,
          size: 36,
          start: i * 36,
        })),
    };
  },
}));

describe('SyncReviewModal Component Interactions (JSDOM)', () => {
  const mockEntries = [
    {
      id: '1',
      relativePath: 'src/main.rs',
      actionKind: 'UploadNew',
      entryType: 'file',
      localSize: 1024,
      localMtime: 1728561200,
      remoteSize: null,
      remoteMtime: null,
    },
    {
      id: '2',
      relativePath: 'assets/logo.png',
      actionKind: 'UploadNewer',
      entryType: 'file',
      localSize: 2048,
      localMtime: 1728564800,
      remoteSize: 1024,
      remoteMtime: 1728550000,
    },
    {
      id: '3',
      relativePath: 'temp/cache.tmp',
      actionKind: 'DeleteExtraneous',
      entryType: 'file',
      localSize: null,
      localMtime: null,
      remoteSize: 512,
      remoteMtime: 1728540000,
    },
    {
      id: '4',
      relativePath: 'config.json',
      actionKind: 'Conflict',
      conflictReason: 'Remote is newer - push won\'t overwrite',
      entryType: 'file',
      localSize: 300,
      localMtime: 1728550000,
      remoteSize: 500,
      remoteMtime: 1728564000,
    },
    {
      id: '5',
      relativePath: 'README.md',
      actionKind: 'Identical',
      entryType: 'file',
      localSize: 800,
      localMtime: 1728500000,
      remoteSize: 800,
      remoteMtime: 1728500000,
    },
  ];

  const mockTotals = {
    totalFiles: 5,
    totalBytes: 4684,
    uploadNewCount: 1,
    uploadNewBytes: 1024,
    uploadNewerCount: 1,
    uploadNewerBytes: 2048,
    downloadNewCount: 0,
    downloadNewBytes: 0,
    downloadNewerCount: 0,
    downloadNewerBytes: 0,
    deleteExtraneousCount: 1,
    deleteExtraneousBytes: 512,
    conflictCount: 1,
    conflictBytes: 300,
    identicalCount: 1,
    identicalBytes: 800,
    skippedCount: 0,
    skippedBytes: 0,
  };

  beforeEach(() => {
    vi.clearAllMocks();
    desktopClient.syncPlan.start = vi.fn().mockResolvedValue({ planId: 'plan-test-123' });
    desktopClient.syncPlan.page = vi.fn().mockResolvedValue({
      entries: mockEntries,
      totalFiltered: 5,
      totals: mockTotals,
      isComplete: true,
    });
    desktopClient.syncPlan.apply = vi.fn().mockResolvedValue({
      queuedTransfers: 2,
      deletedEntries: 1,
      staleEntries: 0,
      skippedEntries: 0,
      results: [],
    });
  });

  afterEach(() => {
    cleanup();
  });

  // ── Behavior 1: Deletes unchecked by default ─────────────────────────────────────────
  it('1. deletes unchecked by default, while upload/download items are checked', async () => {
    render(
      <SyncReviewModal
        isOpen={true}
        onClose={vi.fn()}
        profileId="prof-1"
        localPath="C:/Projects/site"
        remotePath="/var/www/remote"
        initialMode="localToRemote"
      />
    );

    const cb1 = await screen.findByTestId('row-checkbox-1'); // UploadNew
    const cb2 = screen.getByTestId('row-checkbox-2'); // UploadNewer
    const cb3 = screen.getByTestId('row-checkbox-3'); // DeleteExtraneous

    expect(cb1).toBeChecked();
    expect(cb2).toBeChecked();
    expect(cb3).not.toBeChecked(); // MUST NOT be checked by default!

    // Conflict has disabled checkbox and Identical has no checkbox
    expect(screen.getByTestId('row-checkbox-4')).toBeDisabled();
    expect(screen.getByTestId('no-checkbox')).toBeEmptyDOMElement();
    expect(screen.getByTestId('sync-row-4').querySelector('input')).toBeNull();
  });

  // ── Behavior 2: Delete-confirm modal count + first 10 list ───────────────────────────
  it('2. delete-confirm modal shows exact deletion count and lists up to first 10 paths with overflow notice', async () => {
    const fifteenDeletes = Array.from({ length: 15 }, (_, i) => ({
      id: `del-${i}`,
      relativePath: `logs/old_file_${i}.log`,
      actionKind: 'DeleteExtraneous',
      entryType: 'file',
      localSize: null,
      localMtime: null,
      remoteSize: 100,
      remoteMtime: 1728540000,
    }));

    desktopClient.syncPlan.page = vi.fn().mockResolvedValue({
      entries: fifteenDeletes,
      totalFiltered: 15,
      totals: { ...mockTotals, deleteExtraneousCount: 15 },
      isComplete: true,
    });

    render(
      <SyncReviewModal
        isOpen={true}
        onClose={vi.fn()}
        profileId="prof-1"
        localPath="C:/Projects/site"
        remotePath="/var/www/remote"
        initialMode="localToRemote"
      />
    );

    // Check first 12 delete checkboxes manually
    for (let i = 0; i < 12; i++) {
      const cb = await screen.findByTestId(`row-checkbox-del-${i}`);
      fireEvent.click(cb);
      expect(cb).toBeChecked();
    }

    // Click Apply
    fireEvent.click(screen.getByTestId('apply-btn'));

    // Verify confirmation modal opens
    expect(screen.getByRole('dialog', { name: 'Delete 12 files for good?' })).toBe(screen.getByTestId('delete-confirm-modal'));

    // Verify first 10 are listed and overflow notice shows 2 more files
    const listContainer = screen.getByTestId('delete-confirm-path-list');
    expect([...listContainer.children].slice(0, 10).map((el) => el.textContent)).toEqual(fifteenDeletes.slice(0, 10).map((e) => e.relativePath));
    expect(listContainer.children).toHaveLength(11);
    expect(screen.getByTestId('delete-overflow-notice')).toHaveTextContent('and 2 more');
  });

  // ── Behavior 3: Select All exclusions ────────────────────────────────────────────────
  it('3. select all strictly excludes deletes, conflicts, and identical items', async () => {
    render(
      <SyncReviewModal
        isOpen={true}
        onClose={vi.fn()}
        profileId="prof-1"
        localPath="C:/Projects/site"
        remotePath="/var/www/remote"
        initialMode="localToRemote"
      />
    );

    const selectAllBtn = await screen.findByTestId('select-all-btn');
    const deselectAllBtn = screen.getByTestId('deselect-all-btn');

    // Deselect all
    fireEvent.click(deselectAllBtn);
    expect(screen.getByTestId('row-checkbox-1')).not.toBeChecked();
    expect(screen.getByTestId('row-checkbox-2')).not.toBeChecked();

    // Select all
    fireEvent.click(selectAllBtn);
    expect(screen.getByTestId('row-checkbox-1')).toBeChecked(); // UploadNew included
    expect(screen.getByTestId('row-checkbox-2')).toBeChecked(); // UploadNewer included
    expect(screen.getByTestId('row-checkbox-3')).not.toBeChecked(); // DeleteExtraneous EXCLUDED
    expect(screen.getByTestId('row-checkbox-4')).toBeDisabled(); // Conflict EXCLUDED
  });

  // ── Behavior 4: Search/category filtering ───────────────────────────────────────────
  it('4. search and category filtering filters displayed rows dynamically', async () => {
    render(
      <SyncReviewModal
        isOpen={true}
        onClose={vi.fn()}
        profileId="prof-1"
        localPath="C:/Projects/site"
        remotePath="/var/www/remote"
        initialMode="localToRemote"
      />
    );

    // Initial view: all 5 items visible
    await waitFor(() => {
      expect(screen.getByTestId('sync-row-0')).toBeInTheDocument();
      expect(screen.getByTestId('sync-row-4')).toBeInTheDocument();
    });

    // Switch to Uploads filter tab
    fireEvent.click(screen.getByTestId('filter-tab-uploads'));
    expect(screen.getByTestId('sync-row-0')).toHaveTextContent('src/main.rs');
    expect(screen.getByTestId('sync-row-1')).toHaveTextContent('assets/logo.png');
    expect(screen.queryByTestId('sync-row-2')).not.toBeInTheDocument(); // Only 2 upload items

    // Filter by search query
    fireEvent.click(screen.getByTestId('filter-tab-all'));
    const searchInput = screen.getByTestId('search-input');
    fireEvent.change(searchInput, { target: { value: 'cache' } });

    expect(screen.getByTestId('sync-row-0')).toHaveTextContent('temp/cache.tmp');
    expect(screen.queryByTestId('sync-row-1')).not.toBeInTheDocument();
  });

  // ── Behavior 5: Cancel leaves modal and selection state intact ───────────────────────
  it('5. cancel on delete modal leaves selection state intact without calling apply', async () => {
    render(
      <SyncReviewModal
        isOpen={true}
        onClose={vi.fn()}
        profileId="prof-1"
        localPath="C:/Projects/site"
        remotePath="/var/www/remote"
        initialMode="localToRemote"
      />
    );

    const cb3 = await screen.findByTestId('row-checkbox-3');
    fireEvent.click(cb3);
    expect(cb3).toBeChecked();

    // Click Apply -> open delete modal
    fireEvent.click(screen.getByTestId('apply-btn'));
    expect(screen.getByTestId('delete-confirm-modal')).toBeInTheDocument();

    // Click Cancel on delete confirm modal
    fireEvent.click(screen.getByTestId('delete-confirm-cancel-btn'));

    // Modal closes, selection state remains checked, apply was NOT called
    expect(screen.queryByTestId('delete-confirm-modal')).not.toBeInTheDocument();
    expect(cb3).toBeChecked();
    expect(desktopClient.syncPlan.apply).not.toHaveBeenCalled();
  });

  // ── Behavior 6: Virtualization viewport limit (<100 DOM rows at 10,000 items) ────────
  it('6. virtualization renders bounded DOM row count (<100 rows, exactly 25) for 10,000 items', async () => {
    const tenThousandEntries = Array.from({ length: 10000 }, (_, i) => ({
      id: `item-${i}`,
      relativePath: `dir/file_${i}.txt`,
      actionKind: 'UploadNew',
      entryType: 'file',
      localSize: 512,
      localMtime: 1728560000,
      remoteSize: null,
      remoteMtime: null,
    }));

    desktopClient.syncPlan.page = vi.fn().mockResolvedValue({
      entries: tenThousandEntries,
      totalFiltered: 10000,
      totals: { ...mockTotals, totalFiles: 10000, uploadNewCount: 10000 },
      isComplete: true,
    });

    render(
      <SyncReviewModal
        isOpen={true}
        onClose={vi.fn()}
        profileId="prof-1"
        localPath="C:/Projects/site"
        remotePath="/var/www/remote"
        initialMode="localToRemote"
      />
    );

    await waitFor(() => {
      expect(screen.getByTestId('sync-row-0')).toBeInTheDocument();
    });

    const renderedRows = screen.getAllByTestId(/^sync-row-/);
    expect(renderedRows.length).toBeGreaterThan(0);
    expect(renderedRows.length).toBeLessThan(100);
    expect(renderedRows.length).toBe(25); // Exactly 25 virtualized window rows
  });
});
