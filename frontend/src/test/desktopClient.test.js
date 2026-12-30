import { describe, it, expect, beforeEach } from 'vitest';
import {
  isDesktopRuntime,
  AppClientError,
  createDesktopClient,
} from '../client/desktopClient.js';
import { mockInvoke } from './setup.js';

describe('DesktopClient Bridge and Error Handling', () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it('detects desktop runtime when mock Tauri invoke is present', () => {
    expect(isDesktopRuntime()).toBe(true);
  });

  it.each(['remote', 'local'])('a %s search says whether it is complete; an old plain list counts as complete', async (side) => {
    const client = createDesktopClient();
    const list = [{ name: 'a' }];
    mockInvoke.mockResolvedValueOnce({ ok: true, data: { list, truncated: true } }).mockResolvedValueOnce({ ok: true, data: list });
    expect(await client[side].search('/srv', 'a')).toEqual({ list, truncated: true });
    expect(await client[side].search('/srv', 'a')).toEqual({ list, truncated: false });
  });

  it('instantiates AppClientError with message, code, and details', () => {
    const error = new AppClientError('Host key verification failed', {
      code: 'HOST_KEY_MISMATCH',
      details: { expected: 'abc', received: 'xyz' },
    });

    expect(error.name).toBe('AppClientError');
    expect(error.message).toBe('Host key verification failed');
    expect(error.code).toBe('HOST_KEY_MISMATCH');
    expect(error.details).toEqual({ expected: 'abc', received: 'xyz' });
    expect(error instanceof Error).toBe(true);
  });

  it('correctly handles desktop and transfer power settings across IPC', async () => {
    const client = createDesktopClient();

    // Mock desktop_settings_get
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'desktop_settings_get') {
        return {
          ok: true,
          data: {
            themeMode: 'nord',
            accentColor: 'cyan',
            terminalColorScheme: 'tokyo_night',
            terminalFontSize: 14,
            terminalCursorStyle: 'bar',
            terminalCopyOnSelect: true,
            terminalRightClickPaste: true,
            networkStatsOverlayEnabled: true,
            webhookNotificationsEnabled: true,
            webhookUrl: 'https://discord.com/api/webhooks/test',
            masterPasswordVaultEnabled: true,
            autoLockVaultTimeoutMins: 20,
            diffToolPreset: 'beyond_compare',
            diffToolExecutablePath: 'C:\\Program Files\\Beyond Compare 4\\BCompare.exe',
            externalEditorPreset: 'vscode',
          },
        };
      }
      if (cmd === 'transfer_settings_get') {
        return {
          ok: true,
          data: {
            maxParallelFiles: 32,
            tcpKeepaliveTimeSecs: 45,
            tempDownloadDirectory: 'D:\\ScratchSSD',
            tempDownloadFileExtension: '.fsdownload',
            textTransferModeNewline: 'crlf_to_lf',
            textTransferEncoding: 'utf-8',
            syncModePolicy: 'mirror_source',
            syncDeleteExtraneousFiles: true,
            syncComparisonCriteria: 'size_and_mtime',
            sftpFsyncBeforeClose: true,
          },
        };
      }
      if (cmd === 'desktop_settings_set') {
        return { ok: true, data: args.settings };
      }
      if (cmd === 'transfer_settings_set') {
        return { ok: true, data: args.patch };
      }
      return { ok: true, data: null };
    });

    const desktop = await client.settings.get();
    expect(desktop.themeMode).toBe('nord');
    expect(desktop.accentColor).toBe('cyan');
    expect(desktop.terminalColorScheme).toBe('tokyo_night');
    expect(desktop.terminalFontSize).toBe(14);
    expect(desktop.terminalCursorStyle).toBe('bar');
    expect(desktop.networkStatsOverlayEnabled).toBe(true);
    expect(desktop.webhookNotificationsEnabled).toBe(true);
    expect(desktop.webhookUrl).toBe('https://discord.com/api/webhooks/test');
    expect(desktop.masterPasswordVaultEnabled).toBe(true);
    expect(desktop.diffToolPreset).toBe('beyond_compare');
    expect(desktop.externalEditorPreset).toBe('vscode');

    const transfer = await client.transferSettings.get();
    expect(transfer.maxParallelFiles).toBe(32);
    expect(transfer.tcpKeepaliveTimeSecs).toBe(45);
    expect(transfer.tempDownloadDirectory).toBe('D:\\ScratchSSD');
    expect(transfer.textTransferModeNewline).toBe('crlf_to_lf');
    expect(transfer.syncModePolicy).toBe('mirror_source');
    expect(transfer.syncDeleteExtraneousFiles).toBe(true);
    expect(transfer.sftpFsyncBeforeClose).toBe(true);
  });

  it('correctly invokes transfer_enqueue_remote_url and transfer_remote_url_probe', async () => {
    const client = createDesktopClient();

    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'transfer_remote_url_probe') {
        return {
          ok: true,
          data: {
            url: args.url,
            filename: 'package-v1.0.tar.gz',
            totalSize: 52428800,
            mimeType: 'application/gzip',
            acceptRanges: true,
          },
        };
      }
      if (cmd === 'transfer_enqueue_remote_url') {
        return {
          ok: true,
          data: {
            id: 'transfer-url-123',
            profileId: 'prof-abc',
            direction: 'remote_url',
            name: args.input.filename || 'package-v1.0.tar.gz',
            remotePath: `${args.input.remoteDir}/package-v1.0.tar.gz`,
            remoteSourcePath: args.input.url,
            size: 52428800,
            done: 0,
            status: 'queued',
          },
        };
      }
      return { ok: false, error: `Unhandled command: ${cmd}` };
    });

    const probe = await client.transfer.probeRemoteUrl('https://example.com/downloads/package-v1.0.tar.gz');
    expect(probe.filename).toBe('package-v1.0.tar.gz');
    expect(probe.totalSize).toBe(52428800);
    expect(probe.mimeType).toBe('application/gzip');
    expect(probe.acceptRanges).toBe(true);

    const queued = await client.transfer.enqueueRemoteUrl(
      'https://example.com/downloads/package-v1.0.tar.gz',
      '/var/www/uploads',
      { preferServerExec: true }
    );
    expect(queued.id).toBe('transfer-url-123');
    expect(queued.direction).toBe('remote_url');
    expect(queued.remoteSourcePath).toBe('https://example.com/downloads/package-v1.0.tar.gz');
    expect(queued.remotePath).toBe('/var/www/uploads/package-v1.0.tar.gz');
    expect(queued.status).toBe('queued');
  });

  it('correctly passes itemIds in camelCase for bulk actions', async () => {
    const client = createDesktopClient();
    let lastCallArgs = null;

    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'transfer_bulk_action') {
        lastCallArgs = args;
        return { ok: true, data: { success: true, action: args.action, count: 5 } };
      }
      return { ok: true };
    });

    await client.transfer.bulkAction('resume', ['item-1', 'item-2']);
    expect(lastCallArgs).toEqual({
      action: 'resume',
      itemIds: ['item-1', 'item-2'],
    });

    await client.transfer.clearAll();
    expect(lastCallArgs).toEqual({
      action: 'clearAll',
      itemIds: null,
    });
  });

  it('correctly handles backup export, import with merge/replace strategies, and factory reset', async () => {
    const client = createDesktopClient();
    let exportCalled = false;
    let importArgs = null;
    let resetCalled = false;

    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'desktop_backup_export') {
        exportCalled = true;
        return {
          ok: true,
          data: {
            version: 1,
            exported_at: 1000,
            app_version: '0.2.0',
            profiles: [{ id: 'p1', name: 'Server 1' }],
            settings: { onboarding_completed: false },
          },
        };
      }
      if (cmd === 'desktop_backup_import') {
        importArgs = args;
        return {
          ok: true,
          data: {
            profilesImported: 1,
            settingsRestored: true,
            customThemesCount: 0,
            profilesNeedingCredentials: ['Server 1'],
          },
        };
      }
      if (cmd === 'desktop_factory_reset') {
        resetCalled = true;
        return { ok: true, data: true };
      }
      return { ok: true, data: null };
    });

    const exported = await client.backup.export();
    expect(exportCalled).toBe(true);
    expect(exported.version).toBe(1);

    const summary = await client.backup.import(exported, 'replace');
    expect(importArgs.strategy).toBe('replace');
    expect(summary.profilesImported).toBe(1);
    expect(summary.profilesNeedingCredentials).toEqual(['Server 1']);

    const resetResult = await client.backup.reset();
    expect(resetCalled).toBe(true);
    expect(resetResult).toBe(true);
  });

  it('records, queries, and clears activity logs through activityLog API', async () => {
    const client = createDesktopClient();
    let recordedEntry = null;
    let listInput = null;
    let clearArgs = null;

    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'activity_log_record') {
        [recordedEntry] = args.entries;
        return { ok: true, data: true };
      }
      if (cmd === 'activity_log_list') {
        listInput = args.input;
        return {
          ok: true,
          data: [
            {
              id: 'act-1',
              category: 'file_system',
              action: 'open_file',
              subject: 'config.json',
              details: '/etc/config.json',
              profile_id: 'p1',
              status: 'ok',
              created_at: 1000,
            },
          ],
        };
      }
      if (cmd === 'activity_log_clear') {
        clearArgs = args;
        return { ok: true, data: 1 };
      }
      return { ok: true, data: null };
    });

    const recorded = await client.activityLog.record([{
      category: 'file_system',
      action: 'open_file',
      subject: 'config.json',
      details: '/etc/config.json',
      profileId: 'p1',
    }]);
    expect(recorded).toBe(true);
    expect(recordedEntry.category).toBe('file_system');
    expect(recordedEntry.subject).toBe('config.json');

    const logs = await client.activityLog.list({ profileId: 'p1', category: 'file_system' });
    expect(logs.length).toBe(1);
    expect(logs[0].action).toBe('open_file');
    expect(listInput.profileId).toBe('p1');

    const clearedCount = await client.activityLog.clear({ profileId: 'p1' });
    expect(clearedCount).toBe(1);
    expect(clearArgs.profileId).toBe('p1');
  });
});



describe('profile save keeps fields the caller leaves out (round 34, D2)', () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it('sends no key for an absent field and passes null or "" through as a clear', async () => {
    const client = createDesktopClient();
    const sent = [];
    mockInvoke.mockImplementation(async (cmd, args) => {
      sent.push({ cmd, args });
      return { ok: true, data: {} };
    });

    await client.presets.save({ id: 'p1', name: 'web', host: 'web.example.test', username: 'deploy', compression: null });
    await client.presets.save({ id: 'p1', name: 'web', host: 'web.example.test', username: 'deploy', proxyJump: '', tags: [] });

    const first = sent[0].args.profile;
    for (const key of ['protocol', 'proxyJump', 'identityFile', 'folderId', 'tags']) {
      expect(first[key]).toBeUndefined();
    }
    expect(first.compression).toBeNull();
    expect(JSON.parse(JSON.stringify(first))).not.toHaveProperty('proxyJump');

    const second = sent[1].args.profile;
    expect(second.proxyJump).toBe('');
    expect(second.tags).toEqual([]);
    expect(second.folderId).toBeUndefined();
  });
});
