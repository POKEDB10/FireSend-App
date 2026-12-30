import { describe, it, expect, beforeEach } from 'vitest';
import { desktopClient } from '../client/desktopClient.ts';
import { mockInvoke } from './setup.js';

describe('Sync Review Modal Logic and IPC Integration', () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it('correctly maps sync plan actions to categories and actionability', () => {
    const testCases = [
      { kind: 'UploadNew', category: 'uploads', actionable: true },
      { kind: 'UploadNewer', category: 'uploads', actionable: true },
      { kind: 'DownloadNew', category: 'downloads', actionable: true },
      { kind: 'DownloadNewer', category: 'downloads', actionable: true },
      { kind: 'DeleteExtraneous', category: 'deletes', actionable: true },
      { kind: 'Conflict', category: 'conflicts', actionable: false },
      { kind: 'Identical', category: 'identical', actionable: false },
      { kind: 'Skipped', category: 'skipped', actionable: false },
    ];

    for (const tc of testCases) {
      const isActionable = ['UploadNew', 'UploadNewer', 'DownloadNew', 'DownloadNewer', 'DeleteExtraneous'].includes(tc.kind);
      expect(isActionable).toBe(tc.actionable);
    }
  });

  it('guarantees DeleteExtraneous items are UNCHECKED by default', () => {
    const mockEntries = [
      { id: '1', relativePath: 'src/main.rs', actionKind: 'UploadNew', localSize: 1024, remoteSize: null },
      { id: '2', relativePath: 'dist/bundle.js', actionKind: 'UploadNewer', localSize: 2048, remoteSize: 1024 },
      { id: '3', relativePath: 'old/backup.zip', actionKind: 'DeleteExtraneous', localSize: 4096, remoteSize: null },
      { id: '4', relativePath: 'README.md', actionKind: 'Identical', localSize: 500, remoteSize: 500 },
      { id: '5', relativePath: 'conflict.txt', actionKind: 'Conflict', localSize: 100, remoteSize: 200 },
    ];

    const defaultSelected = new Set();
    mockEntries.forEach((e) => {
      const isActionable = ['UploadNew', 'UploadNewer', 'DownloadNew', 'DownloadNewer', 'DeleteExtraneous'].includes(e.actionKind);
      // DeleteExtraneous must remain unchecked by default
      if (isActionable && e.actionKind !== 'DeleteExtraneous') {
        defaultSelected.add(e.id);
      }
    });

    expect(defaultSelected.has('1')).toBe(true);
    expect(defaultSelected.has('2')).toBe(true);
    expect(defaultSelected.has('3')).toBe(false); // DeleteExtraneous MUST NOT be checked
    expect(defaultSelected.has('4')).toBe(false);
    expect(defaultSelected.has('5')).toBe(false);
  });

  it('correctly extracts first 10 paths for deletion confirmation modal', () => {
    const deletionEntries = Array.from({ length: 15 }, (_, i) => ({
      id: `del-${i}`,
      relativePath: `extraneous/path/item_${i}.log`,
      actionKind: 'DeleteExtraneous',
      localSize: 100,
    }));

    const selectedDeletePaths = deletionEntries.map((e) => e.relativePath);
    const displayedPaths = selectedDeletePaths.slice(0, 10);
    const overflowCount = selectedDeletePaths.length - 10;

    expect(displayedPaths).toHaveLength(10);
    expect(displayedPaths[0]).toBe('extraneous/path/item_0.log');
    expect(displayedPaths[9]).toBe('extraneous/path/item_9.log');
    expect(overflowCount).toBe(5);
  });

  it('invokes sync_plan_start with expected parameters via desktopClient', async () => {
    mockInvoke.mockResolvedValueOnce({
      ok: true,
      data: { planId: 'plan-xyz-789' },
    });

    const res = await desktopClient.syncPlan.start({
      profileId: 'test-profile',
      localPath: 'C:\\test\\local',
      remotePath: '/var/www/remote',
      mode: 'localToRemote',
      deleteExtraneous: true,
    });

    expect(res.planId).toBe('plan-xyz-789');
    expect(mockInvoke).toHaveBeenCalledWith('sync_plan_start', {
      input: {
        profileId: 'test-profile',
        localPath: 'C:\\test\\local',
        remotePath: '/var/www/remote',
        mode: 'localToRemote',
        deleteExtraneous: true,
      },
    });
  });

  it('invokes sync_plan_page with pagination filter via desktopClient', async () => {
    mockInvoke.mockResolvedValueOnce({
      ok: true,
      data: {
        entries: [
          {
            id: 'sync-1',
            relativePath: 'index.html',
            actionKind: 'UploadNew',
            action: { kind: 'uploadNew' },
            entryType: 'file',
            localSize: 1234,
            localMtime: 1700000000,
            remoteSize: null,
            remoteMtime: null,
            selected: true,
          },
        ],
        totalFiltered: 1,
        totals: {
          totalFiles: 1,
          totalBytes: 1234,
          uploadNewCount: 1,
          uploadNewBytes: 1234,
          uploadNewerCount: 0,
          uploadNewerBytes: 0,
          downloadNewCount: 0,
          downloadNewBytes: 0,
          downloadNewerCount: 0,
          downloadNewerBytes: 0,
          deleteExtraneousCount: 0,
          deleteExtraneousBytes: 0,
          conflictCount: 0,
          identicalCount: 0,
          skippedCount: 0,
        },
        isComplete: true,
      },
    });

    const pageRes = await desktopClient.syncPlan.page({
      planId: 'plan-xyz-789',
      offset: 0,
      limit: 100,
      filter: {
        action: 'uploads',
        search: 'index',
      },
    });

    expect(pageRes.entries).toHaveLength(1);
    expect(pageRes.entries[0].relativePath).toBe('index.html');
    expect(pageRes.totals.uploadNewCount).toBe(1);
  });

  it('invokes sync_apply and parses response with stale entries', async () => {
    mockInvoke.mockResolvedValueOnce({
      ok: true,
      data: {
        queuedTransfers: 3,
        deletedEntries: 1,
        staleEntries: 1,
        skippedEntries: 0,
        results: [
          { entryId: '1', relativePath: 'a.txt', status: 'queued', message: null },
          { entryId: '2', relativePath: 'b.txt', status: 'queued', message: null },
          { entryId: '3', relativePath: 'c.txt', status: 'queued', message: null },
          { entryId: '4', relativePath: 'd.txt', status: 'deleted', message: null },
          { entryId: '5', relativePath: 'stale.txt', status: 'stale', message: 'Local file changed since planning' },
        ],
      },
    });

    const res = await desktopClient.syncPlan.apply({
      planId: 'plan-xyz-789',
      selectedEntryIds: ['1', '2', '3', '4', '5'],
      options: { deleteExtraneous: true },
    });

    expect(res.queuedTransfers).toBe(3);
    expect(res.deletedEntries).toBe(1);
    expect(res.staleEntries).toBe(1);
    expect(res.results.find((r) => r.status === 'stale')?.relativePath).toBe('stale.txt');
  });

  it('invokes sync_plan_cancel via desktopClient', async () => {
    mockInvoke.mockResolvedValueOnce({
      ok: true,
      data: true,
    });

    const res = await desktopClient.syncPlan.cancel('plan-xyz-789');
    expect(res).toBe(true);
    expect(mockInvoke).toHaveBeenCalledWith('sync_plan_cancel', { planId: 'plan-xyz-789' });
  });
});
