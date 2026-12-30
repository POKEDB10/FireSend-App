// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, renderHook, screen, within } from '@testing-library/react';
import { desktopClient } from '../client/desktopClient.ts';
import LocalBrowser from '../components/LocalBrowser.jsx';
import SyncReviewModal from '../components/SyncReviewModal.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { platformWords, resetPlatformCacheForTests, usePlatform } from '../hooks/usePlatform.js';

const localClient = vi.hoisted(() => ({
  system: { platform: vi.fn() },
  local: { list: vi.fn(async () => ({ list: [], realPath: '/data' })) },
}));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => localClient }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async (_, notify) => {
    notify({ payload: { planId: 'plan-1', phase: 'complete' } });
    return () => {};
  } }));
vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: ({ count }) => ({
    getTotalSize: () => count * 36,
    getVirtualItems: () => Array.from({ length: count }, (_, index) => ({ index, key: index, size: 36, start: index * 36 })),
  }),
}));

afterEach(() => {
  cleanup();
  resetPlatformCacheForTests();
  vi.restoreAllMocks();
});

it.each([
  ['linux', 'file manager', 'Trash'],
  ['macos', 'Finder', 'Trash'],
  ['windows', 'Explorer', 'Recycle Bin'],
  ['', 'Explorer', 'Recycle Bin'],
])('uses the expected wording for %j', (platform, fileManager, trash) => {
  expect(platformWords(platform)).toEqual({ fileManager, trash });
});

it('starts empty and shares one platform request across callers', async () => {
  const platform = vi.fn().mockResolvedValue('linux');
  const client = { system: { platform } };
  const first = renderHook(() => usePlatform(client));
  const second = renderHook(() => usePlatform(client));
  expect(first.result.current).toBe('');
  expect(second.result.current).toBe('');

  await act(async () => {});
  expect(first.result.current).toBe('linux');
  expect(second.result.current).toBe('linux');
  expect(platform).toHaveBeenCalledTimes(1);
});

it('keeps the platform empty after a rejection and does not retry', async () => {
  const platform = vi.fn().mockRejectedValue(new Error('Platform unavailable'));
  const client = { system: { platform } };
  const first = renderHook(() => usePlatform(client));
  await act(async () => {});
  first.unmount();

  const second = renderHook(() => usePlatform(client));
  await act(async () => {});
  expect(second.result.current).toBe('');
  expect(platform).toHaveBeenCalledTimes(1);
});

it.each([
  ['linux', 'Show in file manager'],
  ['windows', 'Show in Explorer'],
])('labels LocalBrowser reveal actions on %s', async (platform, name) => {
  localClient.system.platform.mockResolvedValue(platform);
  const { container } = render(<DialogProvider><LocalBrowser remoteTargetPath="/srv" /></DialogProvider>);

  await act(async () => {});
  expect(screen.getByRole('button', { name }).title).toBe(name);
  fireEvent.contextMenu(container.querySelector('.fs-local-browser'));
  expect(screen.getByRole('menuitem', { name })).toBeTruthy();
});

it.each([
  ['linux', 'Trash'],
  ['windows', 'Recycle Bin'],
])('labels the sync delete confirmation on %s', async (platform, trash) => {
  vi.spyOn(desktopClient.system, 'platform').mockResolvedValue(platform);
  vi.spyOn(desktopClient.syncPlan, 'start').mockResolvedValue({ planId: 'plan-1' });
  vi.spyOn(desktopClient.syncPlan, 'page').mockResolvedValue({
    entries: [{ id: '1', relativePath: 'old.txt', actionKind: 'DeleteExtraneous', entryType: 'file', localSize: 12 }],
    totalFiltered: 1,
    totals: { totalFiles: 1, deleteExtraneousCount: 1, deleteExtraneousBytes: 12 },
    isComplete: true,
  });
  render(<SyncReviewModal isOpen onClose={vi.fn()} localPath="/data" remotePath="/srv" initialMode="remoteToLocal" />);

  fireEvent.click(await screen.findByTestId('row-checkbox-1'));
  fireEvent.click(screen.getByTestId('apply-btn'));
  const dialog = within(screen.getByRole('dialog', { name: `Move 1 file to the ${trash}?` }));
  expect(dialog.getByRole('heading', { name: `Move 1 file to the ${trash}?` })).toBeTruthy();
  expect(dialog.getByText('These files are on this PC but not on the server.')).toBeTruthy();
  expect(dialog.getByRole('button', { name: 'Move and sync' })).toBeTruthy();
});
