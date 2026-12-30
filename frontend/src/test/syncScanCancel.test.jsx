// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { listen } from '@tauri-apps/api/event';
import SyncReviewModal from '../components/SyncReviewModal.jsx';
import { desktopClient } from '../client/desktopClient.ts';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));

const { syncPlan } = desktopClient;
beforeEach(() => {
  listen.mockResolvedValue(() => {});
  Object.assign(syncPlan, {
    start: vi.fn().mockResolvedValue({ planId: 'plan-1' }),
    page: vi.fn().mockResolvedValue({ entries: [], isComplete: true }),
    cancel: vi.fn().mockResolvedValue(true),
  });
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });

async function openScan() {
  const modal = render(<SyncReviewModal isOpen profileId="prof-1" localPath="C:\work" remotePath="/site" onClose={vi.fn()} />);
  await waitFor(() => expect(syncPlan.start).toHaveBeenCalledOnce());
  return modal;
}

it('cancels once when Cancel Scan is pressed before the id arrives', async () => {
  let resolveStart;
  syncPlan.start.mockReturnValueOnce(new Promise(resolve => { resolveStart = resolve; }));
  const modal = await openScan();
  fireEvent.click(screen.getByTestId('cancel-scan-btn'));
  expect(syncPlan.cancel.mock.calls).toEqual([]);
  await act(async () => { resolveStart({ planId: 'late' }); });
  modal.unmount();
  expect(syncPlan.cancel.mock.calls).toEqual([['late']]);
});

it('cancels once when Cancel Scan is pressed after the id arrives', async () => {
  const modal = await openScan();
  fireEvent.click(screen.getByTestId('cancel-scan-btn'));
  modal.unmount();
  expect(syncPlan.cancel.mock.calls).toEqual([['plan-1']]);
});

it('cancels once on unmount during a scan', async () => {
  const modal = await openScan();
  modal.unmount();
  expect(syncPlan.cancel.mock.calls).toEqual([['plan-1']]);
});

it('does not cancel on unmount after complete', async () => {
  const modal = await openScan();
  const [, notify] = listen.mock.calls[0];
  await act(async () => { notify({ payload: { planId: 'plan-1', phase: 'complete' } }); });
  expect(syncPlan.page).toHaveBeenCalledOnce();
  modal.unmount();
  expect(syncPlan.cancel.mock.calls).toEqual([]);
});
