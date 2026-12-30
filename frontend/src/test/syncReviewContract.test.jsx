// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { listen } from '@tauri-apps/api/event';
import { desktopClient } from '../client/desktopClient.ts';
import SyncReviewModal from '../components/SyncReviewModal.jsx';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
const { syncPlan } = desktopClient;
const dialog = <SyncReviewModal isOpen localPath="/data" remotePath="/srv" onClose={vi.fn()} />;
const unsubscribe = vi.fn();
const emit = (phase, planId = 'first', extra = {}) => act(async () => {
  listen.mock.calls.at(-1)[1]({ payload: { phase, planId, ...extra } });
});
const open = () => act(async () => { render(dialog); });

beforeEach(() => {
  listen.mockResolvedValue(unsubscribe);
  vi.spyOn(syncPlan, 'start').mockResolvedValue({ planId: 'first' });
  vi.spyOn(syncPlan, 'page').mockResolvedValue({ entries: [] });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.clearAllMocks(); });

it('uses the generated directions and the event emitted by Rust', async () => {
  await open();
  const type = readFileSync('src/types/generated/SyncPlanMode.ts', 'utf8');
  const modes = [...type.matchAll(/"([^"]+)"/g)].map(match => match[1]);
  const buttons = screen.getAllByTestId(/^mode-btn-/);
  expect.soft(buttons.map(b => b.dataset.testid.slice(9)).sort()).toEqual(modes.sort());
  const rust = readFileSync('src-tauri/src/sync_plan.rs', 'utf8');
  expect(rust.includes('"' + listen.mock.calls[0][0] + '"')).toBe(true);
});

it('shows each progress phase and reads the plan exactly once after complete', async () => {
  await open();
  expect(syncPlan.page).not.toHaveBeenCalled();
  await emit('local_scan', 'first', { scannedLocal: 3 });
  expect(screen.getByText('Reading this PC: 3 files')).toBeTruthy();
  await emit('remote_scan', 'first', { scannedRemote: 7 });
  expect(screen.getByText('Reading the server: 7 files')).toBeTruthy();
  await emit('planning');
  expect(screen.getByText('Comparing...')).toBeTruthy();
  await emit('complete');
  await emit('complete');
  expect(syncPlan.page).toHaveBeenCalledTimes(1);
  expect(syncPlan.page).toHaveBeenCalledWith(expect.objectContaining({ planId: 'first' }));
});

it('awaits registration and remembers complete before start resolves', async () => {
  let register, finish;
  listen.mockReturnValueOnce(new Promise(resolve => { register = resolve; }));
  syncPlan.start.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await open();
  expect(syncPlan.start).not.toHaveBeenCalled();
  await act(async () => register(unsubscribe));
  expect(syncPlan.start).toHaveBeenCalledOnce();
  await emit('complete');
  await emit('planning', 'other');
  expect(syncPlan.page).not.toHaveBeenCalled();
  await act(async () => finish({ planId: 'first' }));
  expect(syncPlan.page).toHaveBeenCalledOnce();
});

it('ignores unrelated events and displays the matching error', async () => {
  await open();
  await emit('error', 'other', { message: 'unrelated' });
  await emit('complete', 'other');
  expect(screen.getByTestId('sync-scanning-view')).toBeTruthy();
  await emit('error', 'first', { message: 'Local scan failed' });
  expect(screen.getByText('Local scan failed')).toBeTruthy();
  expect(syncPlan.page).not.toHaveBeenCalled();
});

it('ignores the first plan after Stop and a scan in another direction', async () => {
  await open();
  vi.spyOn(syncPlan, 'cancel').mockResolvedValue(true);
  await act(async () => fireEvent.click(screen.getByTestId('cancel-scan-btn')));
  syncPlan.start.mockResolvedValue({ planId: 'second' });
  await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Download changes' })));
  expect(syncPlan.start).toHaveBeenCalledTimes(2);
  await emit('complete', 'first');
  expect(syncPlan.page).not.toHaveBeenCalled();
  await emit('complete', 'second');
  expect(syncPlan.page).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ planId: 'second' }));
});

it('discards a pending start on close and removes both listeners across reopen', async () => {
  let finish;
  syncPlan.start.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  const view = render(dialog);
  await act(async () => {});
  const firstListener = listen.mock.calls[0][1];
  view.rerender(null);
  expect(unsubscribe).toHaveBeenCalledOnce();
  syncPlan.start.mockResolvedValue({ planId: 'second' });
  await act(async () => view.rerender(dialog));
  await act(async () => {
    firstListener({ payload: { phase: 'complete', planId: 'first' } });
    finish({ planId: 'first' });
  });
  expect(syncPlan.page).not.toHaveBeenCalled();
  await emit('cancelled', 'second');
  expect(screen.queryByTestId('sync-scanning-view')).toBeNull();
  view.unmount();
  expect(unsubscribe).toHaveBeenCalledTimes(2);
});
