// Ensure BigInt serialization never throws in JSON.stringify
if (typeof BigInt !== 'undefined' && typeof (BigInt.prototype as any).toJSON !== 'function') {
  (BigInt.prototype as any).toJSON = function () {
    return Number(this);
  };
}

import { setDisplayFormats } from '../utils/displayFormat.js';
import type {
  ActiveConnectionInfo,
  ActivityLogEntry,
  ArchiveEntryPayload,
  ArchiveCreatePayload,
  ArchiveExtractPayload,
  ArchiveOpenPayload,
  ArchiveReadEntryPayload,
  AutoSyncStartInput,
  ConnectionInfo,
  ConnectionProbePayload,
  ConnectionTestInput,
  DeleteJobStatus,
  DesktopBackupPayload,
  DesktopSettings,
  ImportSummary,
  LocalDirSizePayload,
  LocalEntry,
  LocalSearchPayload,
  LocalListPayload,
  LocalStat,
  ProfileInput,
  ProfileRecord,
  RemoteDirSizePayload,
  RemoteEntry,
  RemoteSearchPayload,
  RemoteExecPayload,
  RemoteListPayload,
  RemoteReadPayload,
  RemoteStat,
  RemoteUrlProbeResponse,
  SecretInput,
  StatsSummaryPayload,
  TransferFolderRef,
  TransferListItem,
  TransferQueueSummary,
  TransferSettings,
  TransferSettingsPatch,
  TransferSnapshot,
  UpdaterCheckResult,
  UpdaterInstallResult,
  UpdaterStatus,
  ViewerMaterializeTempPayload,
  ViewerOpenPayload,
  ViewerReadRangePayload,
  SyncApplyInput,
  SyncApplyResponse,
  SyncPlanPageInput,
  SyncPlanPageResponse,
  SyncPlanStartInput,
  SyncPlanStartResponse,
  SyncWatcherState,
  WizardScaffoldPayload,
  SshConfigScanResult,
  SshConfigImportItem,
  SshConfigImportStrategy,
  SshConfigImportReport,
  ProfileFolder,
  ProfileFolderNode,
  ProfileTree,
  FolderCreateInput,
  FolderRenameInput,
  FolderMoveInput,
  ProfileSetTagsInput,
} from '../types';
import type { ConnectionStatePayload } from '../types/generated/ConnectionStatePayload';
import type { KnownHost } from '../types/generated/KnownHost';
import type { KnownHostRemoveInput } from '../types/generated/KnownHostRemoveInput';
import type { LocalDeleteResult } from '../types/generated/LocalDeleteResult';
import type { ViewerEditExternalPayload } from '../types/generated/ViewerEditExternalPayload';
import type { ViewerEditExternalStopPayload } from '../types/generated/ViewerEditExternalStopPayload';
import type { ViewerEditExternalStopRequest } from '../types/generated/ViewerEditExternalStopRequest';
import type { ViewerMaterializeTempRequest } from '../types/generated/ViewerMaterializeTempRequest';

// Shapes of viewer.rs FileDiffPreview / DiffLine as sync_preview_file_diff sends them (camelCase).
export interface DiffLine {
  oldLineno: number | null;
  newLineno: number | null;
  op: 'equal' | 'insert' | 'delete';
  content: string;
}

export interface FileDiffPreview {
  path: string;
  isBinary: boolean;
  diffMode: string;
  totalInsertions: number;
  totalDeletions: number;
  lines: DiffLine[];
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: {
      invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
    };
    __TAURI__?: {
      core?: {
        invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
      };
    };
  }
}

type TauriInvokeFn = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;

function getTauriInvoke(): TauriInvokeFn | null {
  if (typeof window === 'undefined') return null;
  if (typeof window.__TAURI_INTERNALS__?.invoke === 'function') {
    return window.__TAURI_INTERNALS__.invoke.bind(window.__TAURI_INTERNALS__);
  }
  if (typeof window.__TAURI__?.core?.invoke === 'function') {
    return window.__TAURI__.core.invoke.bind(window.__TAURI__.core);
  }
  return null;
}

export function isDesktopRuntime(): boolean {
  return !!getTauriInvoke();
}

export class AppClientError extends Error {
  code: string | null;
  details: unknown;

  constructor(message: string, { code = null, details = null }: { code?: string | null; details?: unknown } = {}) {
    super(message);
    this.name = 'AppClientError';
    this.code = code;
    this.details = details;
  }
}

interface ErrorEnvelope {
  error?: string;
  code?: string | null;
  [key: string]: unknown;
}

function normalizeDesktopError(raw: unknown): ErrorEnvelope {
  if (typeof raw === 'string') {
    const trimmed = raw.trim();
    if (trimmed.startsWith('{') && trimmed.endsWith('}')) {
      try {
        const parsed = JSON.parse(trimmed);
        if (parsed && typeof parsed === 'object') {
          return {
            ...parsed,
            error: ((parsed as Record<string, unknown>).error as string) || trimmed,
            code: ((parsed as Record<string, unknown>).code as string) || null,
          };
        }
      } catch {
        // Plain string error
      }
    }
    return { error: trimmed, code: null };
  }

  const envelope = (raw && typeof raw === 'object') ? (raw as Record<string, unknown>) : null;
  if (typeof envelope?.error === 'string') {
    try {
      const parsed = JSON.parse(envelope.error);
      if (parsed && typeof parsed === 'object') {
        return {
          ...parsed,
          error: (parsed as Record<string, unknown>).error as string || envelope.error,
          code: ((parsed as Record<string, unknown>).code as string) || (envelope.code as string) || null,
        };
      }
    } catch {
      // Plain string error
    }
  }

  const extractedError = (envelope?.error as string) || (envelope?.message as string) || null;
  return {
    error: extractedError || 'Desktop command failed',
    code: (envelope?.code as string) || null,
  };
}

interface CommandEnvelope<T> {
  ok?: boolean;
  data?: T;
  error?: string;
  code?: string;
}

function normalizeProfileInput(
  body: Partial<ProfileInput> & Record<string, unknown> = {},
  secret: Partial<SecretInput> | null = null
): ProfileInput {
  const authMethod = (body as Record<string, unknown>).authMethod as string | undefined;
  const remotePath = (body as Record<string, unknown>).remotePath as string | undefined;
  return {
    id: body.id ?? null,
    name: body.name || body.host || 'Profile',
    host: body.host || '',
    port: (typeof body.port === 'number' ? body.port : (body.port ? Number(body.port) : 22)) as any,
    username: body.username || '',
    authKind: body.authKind || authMethod || (secret?.privateKey ? 'key' : 'password'),
    defaultRemotePath: body.defaultRemotePath || remotePath || '/',
    allowRemoteExec: !!body.allowRemoteExec,
    transferSettings: body.transferSettings || {} as TransferSettings,
    // Left out keeps the stored value; null or "" clears it (round 34, D2). Never default these to null.
    protocol: body.protocol,
    compression: body.compression,
    proxyJump: body.proxyJump,
    identityFile: body.identityFile,
    folderId: body.folderId,
    tags: body.tags,
  };
}

let connecting: Promise<ConnectionInfo> | null = null;
let disconnects = 0;

async function invokeCommand<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  const invoke = getTauriInvoke();
  if (!invoke) {
    throw new AppClientError('Desktop runtime unavailable', {
      code: 'DESKTOP_UNAVAILABLE',
    });
  }

  try {
    const raw = await invoke(command, args);
    const envelope = (raw && typeof raw === 'object') ? (raw as CommandEnvelope<T>) : null;
    if (envelope?.ok === true) {
      return envelope.data as T;
    }
    if (envelope?.ok === false) {
      const errorData = normalizeDesktopError(envelope);
      throw new AppClientError(errorData.error || 'Desktop command failed', {
        code: errorData.code,
        details: errorData,
      });
    }
    // If not wrapped in an ok/error envelope (e.g. raw return)
    if (envelope !== null && !('ok' in envelope)) {
      return raw as T;
    }
    throw new AppClientError('Invalid desktop response format', {
      code: 'DESKTOP_PROTOCOL_ERROR',
      details: envelope,
    });
  } catch (error) {
    if (error instanceof AppClientError) {
      throw error;
    }
    const errorData = normalizeDesktopError(error);
    const fallback = typeof error === 'string'
      ? error
      : ((error as Record<string, unknown>)?.message ? String((error as Record<string, unknown>).message) : 'Desktop command failed');
    const finalMessage = (errorData.error && errorData.error !== 'Desktop command failed')
      ? errorData.error
      : fallback;
    throw new AppClientError(finalMessage, {
      code: errorData.code,
      details: errorData,
    });
  }
}

// Older answers were a plain list.
function searchPayload<T>(res: { list: T[]; truncated: boolean } | T[]): { list: T[]; truncated: boolean } {
  if (Array.isArray(res)) return { list: res, truncated: false };
  return { list: Array.isArray(res?.list) ? res.list : [], truncated: Boolean(res?.truncated) };
}

export function createDesktopClient() {
  // The settings are stored as one record, so changes are written one after the other, each on top of what is stored now.
  const noteDisplayFormats = (settings: DesktopSettings) => {
    setDisplayFormats(settings);
    return settings;
  };
  let settingsWrite: Promise<unknown> = Promise.resolve();

  return {
    kind: 'desktop' as const,

    settings: {
      get(): Promise<DesktopSettings> {
        // After a change that is on its way, or the old value would be shown.
        return settingsWrite.then(() => invokeCommand<DesktopSettings>('desktop_settings_get')).then(noteDisplayFormats);
      },
      set(partialSettings: Partial<DesktopSettings> = {}): Promise<DesktopSettings> {
        const write = settingsWrite.then(async () => {
          const current = await invokeCommand<DesktopSettings>('desktop_settings_get');
          return invokeCommand<DesktopSettings>('desktop_settings_set', { settings: { ...current, ...partialSettings } }).then(noteDisplayFormats);
        });
        settingsWrite = write.catch(() => {});
        return write;
      },
    },

    transferSettings: {
      get(): Promise<TransferSettings> {
        return invokeCommand<TransferSettings>('transfer_settings_get');
      },
      set(patch: Partial<TransferSettingsPatch> = {}): Promise<TransferSettings> {
        return invokeCommand<TransferSettings>('transfer_settings_set', {
          patch,
        });
      },
      // Restores and saves the backend's startup preset (SHA-256 verification on) and returns it.
      resetDefaults(): Promise<TransferSettings> {
        return invokeCommand<TransferSettings>('transfer_settings_reset_defaults');
      },
    },

    system: {
      platform(): Promise<string> {
        return invokeCommand<string>('app_platform');
      },
      /** Percent (50 to 200), or 0: by the size of the window. */
      async zoom(percent: number) {
        return invokeCommand<boolean>('window_zoom', { percent });
      },
      /** Closing the window or the app asks first (`files:close`, `desktop:unsaved-edits`) while this window holds unsaved text. */
      editorUnsaved(unsaved: boolean): Promise<unknown> {
        return invokeCommand('editor_unsaved', { unsaved });
      },
      quit(): Promise<unknown> {
        return invokeCommand('app_quit');
      },
      stats(): Promise<unknown> {
        return invokeCommand('system_stats');
      },
    },

    stats: {
      summary(): Promise<StatsSummaryPayload> {
        return invokeCommand<StatsSummaryPayload>('stats_summary');
      },
    },

    updater: {
      status(): Promise<UpdaterStatus> {
        return invokeCommand<UpdaterStatus>('updater_status');
      },
      check(): Promise<UpdaterCheckResult> {
        return invokeCommand<UpdaterCheckResult>('updater_check');
      },
      openPage(): Promise<unknown> {
        return invokeCommand<unknown>('updater_open_page');
      },
      install(): Promise<UpdaterInstallResult> {
        return invokeCommand<UpdaterInstallResult>('updater_install');
      },
    },

    presets: {
      list(): Promise<ProfileRecord[]> {
        return invokeCommand<ProfileRecord[]>('profiles_list').then((items) =>
          Array.isArray(items) ? items : []
        );
      },
      save(body: Partial<ProfileInput> = {}, secret: Partial<SecretInput> | null = null): Promise<ProfileRecord> {
        const profileInput = normalizeProfileInput(body, secret);
        const secretInput: SecretInput | null = secret
          ? {
            password: secret.password ?? null,
            privateKey: secret.privateKey ?? null,
            passphrase: secret.passphrase ?? null,
          }
          : null;
        return invokeCommand<ProfileRecord>('profiles_save', {
          profile: profileInput,
          secret: secretInput,
        });
      },
      delete(id: string): Promise<boolean> {
        return invokeCommand<boolean>('profiles_delete', { profileId: id });
      },
      loadSecret(id: string): Promise<SecretInput> {
        return invokeCommand<SecretInput>('profile_secret_load', { profileId: id });
      },
      sshConfigScan(path?: string): Promise<SshConfigScanResult> {
        return invokeCommand<SshConfigScanResult>('ssh_config_scan', { path: path || null });
      },
      sshConfigImport(selected: SshConfigImportItem[], strategy?: SshConfigImportStrategy): Promise<SshConfigImportReport> {
        return invokeCommand<SshConfigImportReport>('ssh_config_import', {
          input: {
            selected,
            strategy: strategy || 'skipExisting',
          },
        });
      },
      folderCreate(name: string, parentId?: string | null): Promise<ProfileFolder> {
        return invokeCommand<ProfileFolder>('folder_create', {
          name,
          parentId: parentId ?? null,
          parent_id: parentId ?? null,
        });
      },
      folderRename(id: string, name: string): Promise<{ id: string; name: string }> {
        return invokeCommand<{ id: string; name: string }>('folder_rename', { id, name });
      },
      folderMove(id: string, newParentId?: string | null): Promise<{ id: string; newParentId: string | null }> {
        return invokeCommand<{ id: string; newParentId: string | null }>('folder_move', {
          id,
          newParentId: newParentId ?? null,
          new_parent_id: newParentId ?? null,
        });
      },
      folderDelete(id: string): Promise<{ id: string; deleted: boolean }> {
        return invokeCommand<{ id: string; deleted: boolean }>('folder_delete', { id });
      },
      profileSetTags(profileId: string, tags: string[]): Promise<{ profileId: string; tags: string[] }> {
        return invokeCommand<{ profileId: string; tags: string[] }>('profile_set_tags', {
          profileId,
          tags,
          profile_id: profileId,
        });
      },
      tagsList(): Promise<string[]> {
        return invokeCommand<string[]>('tags_list');
      },
      profileTreeGet(): Promise<ProfileTree> {
        return invokeCommand<ProfileTree>('profile_tree_get');
      },
      profileSetFolder(profileId: string, folderId: string | null): Promise<boolean> {
        return invokeCommand<any>('profile_set_folder', {
          profileId,
          profile_id: profileId,
          folderId,
          folder_id: folderId,
        }).then(() => true);
      },
    },

    folders: {
      create(name: string, parentId?: string | null): Promise<ProfileFolder> {
        return invokeCommand<ProfileFolder>('folder_create', {
          name,
          parentId: parentId ?? null,
          parent_id: parentId ?? null,
        });
      },
      rename(id: string, name: string): Promise<{ id: string; name: string }> {
        return invokeCommand<{ id: string; name: string }>('folder_rename', { id, name });
      },
      move(id: string, newParentId?: string | null): Promise<{ id: string; newParentId: string | null }> {
        return invokeCommand<{ id: string; newParentId: string | null }>('folder_move', {
          id,
          newParentId: newParentId ?? null,
          new_parent_id: newParentId ?? null,
        });
      },
      delete(id: string): Promise<{ id: string; deleted: boolean }> {
        return invokeCommand<{ id: string; deleted: boolean }>('folder_delete', { id });
      },
      tree(): Promise<ProfileTree> {
        return invokeCommand<ProfileTree>('profile_tree_get');
      },
      async list(): Promise<ProfileFolder[]> {
        const tree = await invokeCommand<ProfileTree>('profile_tree_get');
        const collect = (nodes: any[]): ProfileFolder[] => {
          const list: ProfileFolder[] = [];
          for (const n of nodes) {
            if (n.folder) list.push(n.folder);
            if (n.children?.length) list.push(...collect(n.children));
          }
          return list;
        };
        return collect(tree.rootFolders || []);
      },
    },

    tags: {
      set(profileId: string, tags: string[]): Promise<{ profileId: string; tags: string[] }> {
        return invokeCommand<{ profileId: string; tags: string[] }>('profile_set_tags', {
          profileId,
          tags,
          profile_id: profileId,
        });
      },
      list(): Promise<string[]> {
        return invokeCommand<string[]>('tags_list');
      },
    },

    connection: {
      test(body: Partial<ConnectionTestInput> & Record<string, unknown> = {}): Promise<ConnectionInfo> {
        const authMethod = (body as Record<string, unknown>).authMethod as string | undefined;
        const hostFingerprint = (body as Record<string, unknown>).hostFingerprint as string | undefined;
        const defaultRemotePath = (body as Record<string, unknown>).defaultRemotePath as string | undefined;
        const input: ConnectionTestInput = {
          profileId: body.profileId ?? null,
          host: body.host || '',
          port: (typeof body.port === 'number' ? body.port : (body.port ? Number(body.port) : 22)) as any,
          username: body.username || '',
          authKind: body.authKind || authMethod || (body.privateKey ? 'key' : 'password'),
          protocol: body.protocol ?? null,
          password: body.password ?? null,
          privateKey: body.privateKey ?? null,
          passphrase: body.passphrase ?? null,
          remotePath: body.remotePath || defaultRemotePath || '/',
          fingerprint: body.fingerprint || hostFingerprint || null,
          proxyJump: body.proxyJump,
          identityFile: body.identityFile,
        };
        return invokeCommand<ConnectionInfo>('connection_test', { input });
      },
      probe(body: Partial<ConnectionTestInput> & Record<string, unknown> = {}): Promise<ConnectionProbePayload> {
        const authMethod = (body as Record<string, unknown>).authMethod as string | undefined;
        const hostFingerprint = (body as Record<string, unknown>).hostFingerprint as string | undefined;
        const defaultRemotePath = (body as Record<string, unknown>).defaultRemotePath as string | undefined;
        const input: ConnectionTestInput = {
          profileId: body.profileId ?? null,
          host: body.host || '',
          port: (typeof body.port === 'number' ? body.port : (body.port ? Number(body.port) : 22)) as any,
          username: body.username || '',
          authKind: body.authKind || authMethod || (body.privateKey ? 'key' : 'password'),
          protocol: body.protocol ?? null,
          password: body.password ?? null,
          privateKey: body.privateKey ?? null,
          passphrase: body.passphrase ?? null,
          remotePath: body.remotePath || defaultRemotePath || '/',
          fingerprint: body.fingerprint || hostFingerprint || null,
          proxyJump: body.proxyJump,
          identityFile: body.identityFile,
        };
        return invokeCommand<ConnectionProbePayload>('connection_probe', { input });
      },
      open({ profile, secret, fingerprint }: { profile: ProfileInput; secret?: Partial<SecretInput> | null; fingerprint?: string | null }): Promise<ConnectionInfo> {
        const asked = disconnects;
        const goOn = () => { if (asked !== disconnects) throw new AppClientError('Disconnected before the connection was there.', { code: 'CONNECT_STOPPED' }); };
        const connect = () => invokeCommand<ConnectionInfo>('connection_open', {
          input: {
            profile: normalizeProfileInput(profile as any, secret),
            secret: {
              password: secret?.password ?? null,
              privateKey: secret?.privateKey ?? null,
              passphrase: secret?.passphrase ?? null,
            },
            fingerprint: fingerprint ?? null,
          },
        });
        const open = async () => {
          goOn();
          const session = await connect().catch((error) => { goOn(); throw error; });
          if (asked !== disconnects) await invokeCommand<boolean>('connection_close').catch(() => {});
          goOn();
          return session;
        };
        // One after the other: the server that was chosen last is the one that stays, also when the one before is slow.
        const session = connecting ? connecting.then(open, open) : open();
        connecting = session;
        const over = () => { if (connecting === session) connecting = null; };
        session.then(over, over);
        return session;
      },
      close(): Promise<boolean> {
        disconnects += 1;
        return invokeCommand<boolean>('connection_close');
      },
      openSecondary({ profile, secret, fingerprint }: { profile: ProfileInput; secret?: Partial<SecretInput> | null; fingerprint?: string | null }): Promise<ConnectionInfo> {
        return invokeCommand<ConnectionInfo>('connection_open_secondary', {
          input: {
            profile: normalizeProfileInput(profile as any, secret),
            secret: {
              password: secret?.password ?? null,
              privateKey: secret?.privateKey ?? null,
              passphrase: secret?.passphrase ?? null,
            },
            fingerprint: fingerprint ?? null,
          },
        });
      },
      closeSecondary(): Promise<boolean> {
        return invokeCommand<boolean>('connection_close_secondary');
      },
      active(): Promise<ActiveConnectionInfo> {
        return invokeCommand<ActiveConnectionInfo>('connection_active');
      },
      alive(): Promise<ConnectionStatePayload> {
        return invokeCommand<ConnectionStatePayload>('connection_alive');
      },
      reconnect(): Promise<ConnectionStatePayload> {
        return invokeCommand<ConnectionStatePayload>('connection_reconnect');
      },
      activeSecondary(): Promise<ActiveConnectionInfo> {
        return invokeCommand<ActiveConnectionInfo>('connection_active_secondary');
      },
      trustHostKey(body: { host: string; fingerprint: string }): Promise<boolean> {
        return invokeCommand<boolean>('known_host_trust', {
          input: {
            host: body.host || '',
            fingerprint: body.fingerprint || '',
          },
        });
      },
    },

    knownHosts: {
      list(): Promise<KnownHost[]> {
        return invokeCommand<KnownHost[]>('known_hosts_list');
      },
      remove(input: KnownHostRemoveInput): Promise<unknown> {
        return invokeCommand<unknown>('known_host_remove', { input });
      },
    },

    remote: {
      list(remotePath: string): Promise<RemoteListPayload> {
        return invokeCommand<RemoteListPayload>('remote_list', {
          input: { remotePath },
        });
      },
      stat(remotePath: string): Promise<RemoteStat> {
        return invokeCommand<RemoteStat>('remote_stat', {
          input: { remotePath },
        });
      },
      dirSize(remotePath: string): Promise<RemoteDirSizePayload> {
        return invokeCommand<RemoteDirSizePayload>('remote_dir_size', {
          input: { remotePath },
        });
      },
      search(remotePath: string, query: string): Promise<RemoteSearchPayload> {
        return invokeCommand<RemoteSearchPayload | RemoteEntry[]>('remote_search', {
          input: { remotePath, query },
        }).then(searchPayload);
      },
      read(remotePath: string): Promise<RemoteReadPayload> {
        return invokeCommand<RemoteReadPayload>('remote_read_text', {
          input: { remotePath },
        });
      },
      write(remotePath: string, content: string): Promise<boolean> {
        return invokeCommand<boolean>('remote_write_text', {
          input: { remotePath, content },
        });
      },
      mkdir(remotePath: string, newDirName: string): Promise<boolean> {
        return invokeCommand<boolean>('remote_mkdir', {
          input: { remotePath, newDirName },
        });
      },
      delete(remotePath: string, targetName: string): Promise<boolean> {
        return invokeCommand<boolean>('remote_delete', {
          input: { remotePath, targetName },
        });
      },
      rename(remotePath: string, oldName: string, newName: string): Promise<boolean> {
        return invokeCommand<boolean>('remote_rename', {
          input: { remotePath, oldName, newName },
        });
      },
      setPermissions(remotePath: string, modeOrOpts: unknown, maybeOpts: Record<string, unknown> = {}): Promise<boolean> {
        const opts = (typeof modeOrOpts === 'object' && modeOrOpts !== null)
          ? (modeOrOpts as Record<string, unknown>)
          : { mode: modeOrOpts, ...maybeOpts };
        const modeNum = opts.mode != null ? (typeof opts.mode === 'string' ? parseInt(opts.mode, 8) : Number(opts.mode)) : null;
        const uidNum = opts.uid != null && opts.uid !== '' ? Number(opts.uid) : null;
        const gidNum = opts.gid != null && opts.gid !== '' ? Number(opts.gid) : null;
        const mtimeNum = opts.mtime != null && opts.mtime !== '' ? Number(opts.mtime) : null;
        const atimeNum = opts.atime != null && opts.atime !== '' ? Number(opts.atime) : null;

        return invokeCommand<boolean>('remote_set_permissions', {
          input: {
            remotePath,
            mode: modeNum,
            uid: uidNum,
            gid: gidNum,
            mtime: mtimeNum,
            atime: atimeNum,
            recursive: Boolean(opts.recursive),
            applyToSubdirs: opts.applyToSubdirs !== false,
            applyToFiles: opts.applyToFiles !== false,
          },
        });
      },
      exec(cwd: string, command: string): Promise<RemoteExecPayload> {
        return invokeCommand<RemoteExecPayload>('remote_exec', {
          input: { cwd, command },
        });
      },
    },

    deleteJobs: {
      /** Refused when another server than `profileId` is the connected one by now. */
      enqueue(remotePaths: string | string[], profileId?: string | null): Promise<DeleteJobStatus> {
        return invokeCommand<DeleteJobStatus>('delete_enqueue', {
          input: {
            remotePaths: Array.isArray(remotePaths) ? remotePaths : [remotePaths],
            ...(profileId ? { profileId } : {}),
          },
        });
      },
      status(jobId: string): Promise<DeleteJobStatus> {
        return invokeCommand<DeleteJobStatus>('delete_job_status', {
          input: { jobId },
        });
      },
    },

    archive: {
      open(source: string, path: string, profileId?: string | null): Promise<ArchiveOpenPayload> {
        return invokeCommand<ArchiveOpenPayload>('archive_open', {
          input: { source, path, ...(profileId ? { profileId } : {}) },
        });
      },
      extract({ source = 'remote', path, profileId, entries = [], destinationSource = 'remote', destination, overwrite = false }: {
        source?: string;
        path: string;
        profileId?: string | null;
        entries?: string[];
        destinationSource?: string;
        destination: string;
        overwrite?: boolean;
      }): Promise<ArchiveExtractPayload> {
        return invokeCommand<ArchiveExtractPayload>('archive_extract', {
          input: {
            source,
            path,
            ...(profileId ? { profileId } : {}),
            entries,
            destinationSource,
            destination,
            ...(overwrite ? { overwrite } : {}),
          },
        });
      },
      create({ source = 'remote', sourcePaths = [], destinationSource = 'remote', archivePath, profileId = null, overwrite = false }: {
        source?: string;
        sourcePaths?: string[];
        destinationSource?: string;
        archivePath: string;
        profileId?: string | null;
        overwrite?: boolean;
      }): Promise<ArchiveCreatePayload> {
        return invokeCommand<ArchiveCreatePayload>('archive_create', {
          input: {
            source,
            sourcePaths,
            destinationSource,
            archivePath,
            ...(profileId ? { profileId } : {}),
            ...(overwrite ? { overwrite } : {}),
          },
        });
      },
      readEntry({ source = 'remote', path, profileId, entryPath, maxBytes = null }: {
        source?: string;
        path: string;
        profileId?: string | null;
        entryPath: string;
        maxBytes?: number | null;
      }): Promise<ArchiveReadEntryPayload> {
        return invokeCommand<ArchiveReadEntryPayload>('archive_read_entry', {
          input: {
            source,
            path,
            ...(profileId ? { profileId } : {}),
            entryPath,
            maxBytes,
          },
        });
      },
      update(): Promise<unknown> {
        return invokeCommand('archive_update');
      },
    },

    // The windows files open in, see file_windows.rs.
    files: {
      open(files: Record<string, unknown>[], { newWindow = false, target, at }: {
        newWindow?: boolean;
        target?: string;
        at?: [number, number];
      } = {}): Promise<string> {
        return invokeCommand<string>('files_open', { files, newWindow, target: target ?? null, at: at ?? null });
      },
      take(): Promise<Record<string, unknown>[]> {
        return invokeCommand<Record<string, unknown>[]>('files_take');
      },
      close(): Promise<unknown> {
        return invokeCommand('files_close');
      },
      title(title: string): Promise<unknown> {
        return invokeCommand('files_title', { title });
      },
      unsaved(): Promise<boolean> {
        return invokeCommand<boolean>('files_unsaved');
      },
    },

    viewer: {
      open(source: string, path: string, profileId?: string | null): Promise<ViewerOpenPayload> {
        return invokeCommand<ViewerOpenPayload>('viewer_open', {
          input: { source, path, ...(profileId != null ? { profileId } : {}) },
        });
      },
      readRange({ source = 'remote', path, offset = 0, length = 1024 * 1024, profileId }: {
        source?: string;
        path: string;
        profileId?: string | null;
        offset?: number;
        length?: number;
      } = { path: '' }): Promise<ViewerReadRangePayload> {
        return invokeCommand<ViewerReadRangePayload>('viewer_read_range', {
          input: {
            source,
            path,
            offset,
            length,
            ...(profileId != null ? { profileId } : {}),
          },
        });
      },
      async readRangeBin({ source = 'remote', path, offset = 0, length, profileId }: {
        source?: string;
        path: string;
        profileId?: string | null;
        offset?: number;
        length: number;
      }) {
        const buf = await invokeCommand<ArrayBuffer>('viewer_read_range_bin', {
          input: { source, path, offset, length, ...(profileId != null ? { profileId } : {}) },
        });
        return {
          totalSize: Number(new DataView(buf).getBigUint64(0, true)),
          bytes: new Uint8Array(buf, 8),
        };
      },
      materializeTemp(source: string, path: string, profileId?: string | null): Promise<ViewerMaterializeTempPayload> {
        return invokeCommand<ViewerMaterializeTempPayload>('viewer_materialize_temp', {
          input: { source, path, ...(profileId != null ? { profileId } : {}) },
        });
      },
      editExternal(source: string, path: string, profileId?: string | null): Promise<ViewerEditExternalPayload> {
        const input: ViewerMaterializeTempRequest = { source, path, ...(profileId != null ? { profileId } : {}) };
        return invokeCommand<ViewerEditExternalPayload>('viewer_edit_external', { input });
      },
      openWith(source: string, path: string, profileId?: string | null): Promise<ViewerEditExternalPayload> {
        const input: ViewerMaterializeTempRequest = { source, path, ...(profileId != null ? { profileId } : {}) };
        return invokeCommand<ViewerEditExternalPayload>('viewer_open_with', { input });
      },
      editExternalStop(editId: string): Promise<ViewerEditExternalStopPayload> {
        const input: ViewerEditExternalStopRequest = { editId };
        return invokeCommand<ViewerEditExternalStopPayload>('viewer_edit_external_stop', { input });
      },
      save({ source = 'remote', path, content = '', profileId, expectedMtime, expectedSize, force }: {
        source?: string;
        path: string;
        content?: string;
        profileId?: string | null;
        expectedMtime?: number | null;
        expectedSize?: number | null;
        force?: boolean | null;
      }): Promise<{ size: number; mtime: number | null }> {
        return invokeCommand('viewer_save', {
          input: {
            source,
            path,
            content,
            ...(profileId != null ? { profileId } : {}),
            ...(expectedMtime != null ? { expectedMtime } : {}),
            ...(expectedSize != null ? { expectedSize } : {}),
            ...(force != null ? { force } : {}),
          },
        });
      },
      cleanupTemp({ tempId = null, path = null }: { tempId?: string | null; path?: string | null } = {}): Promise<unknown> {
        return invokeCommand('viewer_cleanup_temp', {
          input: { tempId, path },
        });
      },
    },

    editor: {
      async readFile(profileId: string, remotePath: string): Promise<string> {
        try {
          const payload = await invokeCommand<RemoteReadPayload>('remote_read_text', {
            input: { remotePath },
          });
          return payload.content;
        } catch {
          return await invokeCommand<string>('sftp_read_file', {
            input: { profileId, remotePath },
          });
        }
      },
      async writeFile(profileId: string, remotePath: string, content: string): Promise<unknown> {
        try {
          return await invokeCommand('remote_write_text', {
            input: { remotePath, content },
          });
        } catch {
          return await invokeCommand('sftp_write_file', {
            input: { profileId, remotePath, content },
          });
        }
      },
    },

    local: {
      list(localPath: string | null = null): Promise<LocalListPayload> {
        return invokeCommand<LocalListPayload>('local_list', {
          input: { localPath },
        });
      },
      stat(localPath: string | null = null): Promise<LocalStat> {
        return invokeCommand<LocalStat>('local_stat', {
          input: { localPath },
        });
      },
      dirSize(localPath: string | null = null): Promise<LocalDirSizePayload> {
        return invokeCommand<LocalDirSizePayload>('local_dir_size', {
          input: { localPath },
        });
      },
      search(localPath: string | null = null, query: string = ''): Promise<LocalSearchPayload> {
        return invokeCommand<LocalSearchPayload | LocalEntry[]>('local_search', {
          input: { localPath, query },
        }).then(searchPayload);
      },
      createPath(localPath: string, createKind: string = 'dir'): Promise<boolean> {
        return invokeCommand<boolean>('local_create_path', {
          input: { localPath, createKind },
        });
      },
      rename(localPath: string, newName: string): Promise<boolean> {
        return invokeCommand<boolean>('local_rename', {
          input: { localPath, newName },
        });
      },
      // Into the Recycle Bin (Trash), or for good.
      delete(localPaths: string[], permanent = false): Promise<LocalDeleteResult> {
        return invokeCommand<LocalDeleteResult>('local_delete', {
          input: { localPaths, permanent },
        });
      },
      readFile(localPath: string): Promise<RemoteReadPayload> {
        return invokeCommand<RemoteReadPayload>('local_read_file', { path: localPath });
      },
      writeFile(localPath: string, content: string): Promise<boolean> {
        return invokeCommand<boolean>('local_write_file', { path: localPath, content });
      },
    },

    transfer: {
      enqueueUpload(localPaths: string[], remoteDir: string, options: { conflictPolicy?: string | null; profileId?: string | null } = {}): Promise<TransferListItem[]> {
        return invokeCommand<TransferListItem[]>('transfer_enqueue_upload', {
          input: {
            localPaths,
            remoteDir,
            conflictPolicy: options.conflictPolicy ?? null,
          },
          profileId: options.profileId ?? null,
        }).then((items) => (Array.isArray(items) ? items : []));
      },
      enqueueDownload(remotePath: string, localDir: string, options: { conflictPolicy?: string | null } = {}): Promise<TransferListItem> {
        return invokeCommand<TransferListItem>('transfer_enqueue_download', {
          input: {
            remotePath,
            localDir,
            conflictPolicy: options.conflictPolicy ?? null,
          },
        });
      },
      enqueueDownloadBatch(remotePaths: string[], localDir: string, options: { conflictPolicy?: string | null; filesOnly?: boolean | null; profileId?: string | null } = {}): Promise<TransferListItem[]> {
        return invokeCommand<TransferListItem[]>('transfer_enqueue_download_batch', {
          input: {
            remotePaths,
            localDir,
            conflictPolicy: options.conflictPolicy ?? null,
            filesOnly: options.filesOnly ?? null,
          },
          profileId: options.profileId ?? null,
        }).then((items) => (Array.isArray(items) ? items : []));
      },
      enqueueDownloadZip(remotePaths: string[], localDir: string, archiveName: string): Promise<TransferListItem> {
        return invokeCommand<TransferListItem>('transfer_enqueue_download_zip', {
          input: {
            remotePaths,
            localDir,
            archiveName,
          },
        });
      },
      enqueueRemoteCopy(remotePaths: string[], remoteDestDir: string): Promise<TransferListItem[]> {
        return invokeCommand<TransferListItem[]>('transfer_enqueue_remote_copy', {
          input: {
            remotePaths,
            remoteDestDir,
          },
        }).then((items) => (Array.isArray(items) ? items : []));
      },
      enqueueRemoteRelay(remotePaths: string[], remoteDestDir: string, destProfileId: string): Promise<TransferListItem[]> {
        return invokeCommand<TransferListItem[]>('transfer_enqueue_remote_relay', {
          input: {
            remotePaths,
            remoteDestDir,
            destProfileId,
          },
        }).then((items) => (Array.isArray(items) ? items : []));
      },
      enqueueRemoteUrl(url: string, remoteDir: string, options: {
        filename?: string | null;
        httpAuthUsername?: string | null;
        httpAuthPassword?: string | null;
        customHeaders?: string | null;
        preferServerExec?: boolean | null;
        profileId?: string | null;
      } = {}): Promise<TransferListItem> {
        return invokeCommand<TransferListItem>('transfer_enqueue_remote_url', {
          input: {
            url,
            remoteDir,
            filename: options.filename ?? null,
            httpAuthUsername: options.httpAuthUsername ?? null,
            httpAuthPassword: options.httpAuthPassword ?? null,
            customHeaders: options.customHeaders ?? null,
            preferServerExec: typeof options.preferServerExec === 'boolean' ? options.preferServerExec : null,
          },
          profileId: options.profileId ?? null,
        });
      },
      probeRemoteUrl(url: string): Promise<RemoteUrlProbeResponse> {
        return invokeCommand<RemoteUrlProbeResponse>('transfer_remote_url_probe', {
          url,
        });
      },
      list(): Promise<TransferListItem[]> {
        return invokeCommand<TransferListItem[]>('transfer_list').then((items) =>
          Array.isArray(items) ? items : []
        );
      },
      /** The whole queue in numbers; `list` holds only its first rows. */
      queueSummary(): Promise<TransferQueueSummary> {
        return invokeCommand<TransferQueueSummary>('transfer_queue_summary');
      },
      listCompleted(): Promise<TransferListItem[]> {
        return invokeCommand<TransferListItem[]>('transfer_list_completed').then((items) =>
          Array.isArray(items) ? items : []
        );
      },
      pause(transferId: string): Promise<boolean> {
        return invokeCommand<boolean>('transfer_pause', { input: { transferId } });
      },
      resume(transferId: string): Promise<boolean> {
        return invokeCommand<boolean>('transfer_resume', { input: { transferId } });
      },
      cancel(transferId: string): Promise<boolean> {
        return invokeCommand<boolean>('transfer_cancel', { input: { transferId } });
      },
      retry(transferId: string): Promise<boolean> {
        return invokeCommand<boolean>('transfer_retry', { input: { transferId } });
      },
      remove(transferId: string): Promise<boolean> {
        return invokeCommand<boolean>('transfer_remove', { input: { transferId } });
      },
      clearCompleted(): Promise<unknown> {
        return invokeCommand('transfer_clear_completed');
      },
      /** `folders`: every file in them, listed or not. */
      bulkAction(action: string, itemIds: string[] | null = null, folders: TransferFolderRef[] = []): Promise<unknown> {
        const ids = Array.isArray(itemIds) && itemIds.length > 0 ? itemIds : null;
        return invokeCommand('transfer_bulk_action', {
          action,
          itemIds: ids,
          ...(folders.length ? { folders } : {}),
        });
      },
      pauseAll(): Promise<unknown> {
        return this.bulkAction('pauseAll');
      },
      resumeAll(): Promise<unknown> {
        return this.bulkAction('resumeAll');
      },
      cancelAll(): Promise<unknown> {
        return this.bulkAction('cancelAll');
      },
      clearAll(): Promise<unknown> {
        return this.bulkAction('clearAll');
      },
      retryAllFailed(): Promise<unknown> {
        return this.bulkAction('retryAllFailed');
      },
      removeAllFailed(): Promise<unknown> {
        return this.bulkAction('removeAllFailed');
      },
    },

    wizard: {
      prepareScaffold(body: {
        currentPath?: string;
        folderName?: string;
        appType?: string;
        ramGb?: number;
        ram?: number;
        port?: number;
      } = {}): Promise<WizardScaffoldPayload> {
        return invokeCommand<WizardScaffoldPayload>('wizard_prepare_scaffold', {
          input: {
            currentPath: body.currentPath || '/',
            folderName: body.folderName || 'NewServer',
            appType: body.appType || 'mc_paper',
            ramGb: Number(body.ramGb ?? body.ram ?? 4) || 4,
            port: Number(body.port) || 25565,
          },
        });
      },
    },

    snapshots: {
      list(profileId: string) {
        return invokeCommand<TransferSnapshot[]>('snapshot_list', { input: { profileId } });
      },
      save(profileId: string, name: string) {
        return invokeCommand<unknown>('snapshot_save', { input: { profileId, name } });
      },
      restore(id: string) {
        return invokeCommand<unknown>('snapshot_restore', { input: { id } });
      },
      remove(id: string) {
        return invokeCommand<unknown>('snapshot_delete', { input: { id } });
      },
    },

    backup: {
      async export(): Promise<DesktopBackupPayload> {
        const payload = await invokeCommand<DesktopBackupPayload>('desktop_backup_export');
        const jsonStr = JSON.stringify(payload, null, 2);
        if (typeof window !== 'undefined' && typeof document !== 'undefined' && typeof document.createElement === 'function') {
          const blob = new Blob([jsonStr], { type: 'application/json' });
          const url = URL.createObjectURL(blob);
          const a = document.createElement('a');
          const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
          a.href = url;
          a.download = `firesend-backup-${timestamp}.json`;
          document.body?.appendChild(a);
          a.click();
          document.body?.removeChild(a);
          URL.revokeObjectURL(url);
        }
        return payload;
      },
      import(payload: DesktopBackupPayload, strategy: 'merge' | 'replace' = 'merge'): Promise<ImportSummary> {
        const strat = strategy === 'replace' ? 'replace' : 'merge';
        return invokeCommand<ImportSummary>('desktop_backup_import', {
          payload,
          strategy: strat,
        });
      },
      reset(): Promise<boolean> {
        return invokeCommand<boolean>('desktop_factory_reset');
      },
    },

    activityLog: {
      record(entries: Partial<ActivityLogEntry>[]): Promise<boolean> {
        return invokeCommand<boolean>('activity_log_record', {
          entries: entries.map((entry) => ({
            id: entry.id || (typeof crypto !== 'undefined' && crypto.randomUUID ? crypto.randomUUID() : `act_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`),
            category: entry.category || 'system',
            action: entry.action || 'action',
            subject: entry.subject || '',
            details: entry.details ?? null,
            profileId: entry.profileId ?? null,
            status: entry.status || 'info',
            createdAt: (typeof entry.createdAt === 'number' ? entry.createdAt : Number(entry.createdAt ?? Date.now())) as any,
          })),
        });
      },
      list({ profileId, category, search, limit = 200, offset = 0 }: {
        profileId?: string | null;
        category?: string | null;
        search?: string | null;
        limit?: number;
        offset?: number;
      } = {}): Promise<ActivityLogEntry[]> {
        return invokeCommand<ActivityLogEntry[]>('activity_log_list', {
          input: {
            profileId: profileId ?? null,
            category: category ?? null,
            search: search ?? null,
            limit: Number(limit) as any,
            offset: Number(offset) as any,
          },
        });
      },
      clear({ profileId, category }: { profileId?: string | null; category?: string | null } = {}): Promise<number> {
        return invokeCommand<number>('activity_log_clear', {
          profileId: profileId ?? null,
          category: category ?? null,
        });
      },
      async export(profileId: string | null = null): Promise<string> {
        const jsonStr = await invokeCommand<string>('activity_log_export', {
          profileId: profileId ?? null,
        });
        if (typeof window !== 'undefined' && typeof document !== 'undefined' && typeof document.createElement === 'function') {
          const blob = new Blob([jsonStr], { type: 'application/json' });
          const url = URL.createObjectURL(blob);
          const a = document.createElement('a');
          const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
          a.href = url;
          a.download = `firesend-activity-log-${timestamp}.json`;
          document.body?.appendChild(a);
          a.click();
          document.body?.removeChild(a);
          URL.revokeObjectURL(url);
        }
        return jsonStr;
      },
    },

    autoSync: {
      list() {
        return invokeCommand<SyncWatcherState[]>('auto_sync_list');
      },
      start(input: AutoSyncStartInput) {
        return invokeCommand<string>('auto_sync_start', { input });
      },
      stop(id: string) {
        return invokeCommand<unknown>('auto_sync_stop', { id });
      },
    },

    syncPlan: {
      start(input: SyncPlanStartInput): Promise<SyncPlanStartResponse> {
        return invokeCommand<SyncPlanStartResponse>('sync_plan_start', { input });
      },
      page(input: SyncPlanPageInput): Promise<SyncPlanPageResponse> {
        return invokeCommand<SyncPlanPageResponse>('sync_plan_page', { input });
      },
      getPage(input: SyncPlanPageInput): Promise<SyncPlanPageResponse> {
        return invokeCommand<SyncPlanPageResponse>('sync_get_plan_page', { input });
      },
      apply(input: SyncApplyInput): Promise<SyncApplyResponse> {
        return invokeCommand<SyncApplyResponse>('sync_apply', { input });
      },
      cancel(planId: string): Promise<boolean> {
        return invokeCommand<boolean>('sync_plan_cancel', { planId });
      },
      previewDiff(request: { profileId: string; localPath: string; remotePath: string; relativePath: string }): Promise<FileDiffPreview> {
        return invokeCommand<FileDiffPreview>('sync_preview_file_diff', { request });
      },
    },

    native: {
      pickUploadFiles(): Promise<string[] | null> {
        return invokeCommand<string[] | null>('dialog_pick_upload_files');
      },
      pickUploadFolder(): Promise<string | null> {
        return invokeCommand<string | null>('dialog_pick_upload_folder');
      },
      pickDownloadFolder(): Promise<string | null> {
        return invokeCommand<string | null>('dialog_pick_download_folder');
      },
      openPath(path: string): Promise<boolean> {
        return invokeCommand<boolean>('open_path', { path });
      },
      revealInFolder(path: string): Promise<boolean> {
        return invokeCommand<boolean>('reveal_in_folder', { path });
      },
    },
  };
}

export const desktopClient = createDesktopClient();
