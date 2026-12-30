// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';

// Real shapes: every snapshot_* command returns ApiResponse { ok, data, error, code }; requests are camelCase
// (SnapshotListRequest/SnapshotSaveRequest { profileId, name? }, SnapshotActionRequest { id }); TransferSnapshot is camelCase.
const snap = (id, name) => ({ id, profileId: 'p1', name, itemsJson: '[]', createdAt: 1700000000 });
let saved;
let failNext;
let restored;
// The app reads window.__TAURI_INTERNALS__.invoke at call time (desktopClient getTauriInvoke); install a fake backend there.
const invoke = vi.fn();
let previousInternals;
const running = { id: 't1', status: 'running', direction: 'down', name: 'backup.tar.gz', remotePath: '/backup.tar.gz', size: 700, done: 280, speed: 46, etaSecs: 9 };

beforeEach(() => {
  previousInternals = window.__TAURI_INTERNALS__;
  window.__TAURI_INTERNALS__ = { invoke };
  saved = [snap('s1', 'before-deploy')];
  failNext = null;
  restored = {};
  invoke.mockReset();
  invoke.mockImplementation(async (command, args) => {
    if (failNext === command) return { ok: false, data: null, error: `${command} refused by backend`, code: 'E' };
    if (command === 'snapshot_list') return { ok: true, data: args.input.profileId === 'p1' ? saved : [], error: null, code: null };
    if (command === 'snapshot_save') { saved = [...saved, snap('s2', args.input.name)]; return { ok: true, data: { id: 's2' }, error: null, code: null }; }
    if (command === 'snapshot_delete') { saved = saved.filter((s) => s.id !== args.input.id); return { ok: true, data: {}, error: null, code: null }; }
    if (command === 'snapshot_restore') return { ok: true, data: restored, error: null, code: null };
    return { ok: true, data: null, error: null, code: null };
  });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); window.__TAURI_INTERNALS__ = previousInternals; });

const openPopover = async () => {
  render(<BottomDock creds={{ profileId: 'p1', sessionId: 's1' }} transfers={[running]} completedTransfers={[]} logEntries={[]}
    activeDockTab="queue" onSetActiveDockTab={vi.fn()} onTransferAction={vi.fn()} onBulkTransferAction={vi.fn()} />);
  fireEvent.click(screen.getByRole('button', { name: 'Snapshots' }));
  await screen.findByText('before-deploy');
};

it('lists the profile snapshots: sends profileId and unwraps the response', async () => {
  await openPopover();
  expect(invoke).toHaveBeenCalledWith('snapshot_list', { input: { profileId: 'p1' } });
});

it('Save sends profileId and the name, then shows the new snapshot', async () => {
  await openPopover();
  fireEvent.change(screen.getByPlaceholderText('Snapshot name'), { target: { value: 'nightly' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await screen.findByText('nightly');
  expect(invoke).toHaveBeenCalledWith('snapshot_save', { input: { profileId: 'p1', name: 'nightly' } });
});

it('Delete removes the row; a refused Load shows the backend error', async () => {
  await openPopover();
  failNext = 'snapshot_restore';
  fireEvent.click(screen.getByRole('button', { name: 'Load' }));
  await screen.findByText('snapshot_restore refused by backend');
  expect(invoke).toHaveBeenCalledWith('snapshot_restore', { input: { id: 's1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
  await waitFor(() => expect(screen.queryByText('before-deploy')).toBeNull());
  expect(invoke).toHaveBeenCalledWith('snapshot_delete', { input: { id: 's1' } });
});

it('Load says what it left out and stays open; with nothing left out it closes', async () => {
  await openPopover();
  restored = { restored: 4, missingSources: ['C:/a.txt', 'C:/b.txt', 'C:/c.txt', 'C:/d.txt'], alreadyQueued: 2 };
  fireEvent.click(screen.getByRole('button', { name: 'Load' }));
  expect((await screen.findByRole('status')).textContent)
    .toBe('4 restored. 2 already in the queue. Not restored, the local file is gone: C:/a.txt, C:/b.txt, C:/c.txt and 1 more.');
  restored = { restored: 6, missingSources: [], alreadyQueued: 0 };
  fireEvent.click(screen.getByRole('button', { name: 'Load' }));
  await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Queue snapshots' })).toBeNull());
});
