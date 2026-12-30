// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

// The review dialog is replaced by a stub that shows what it was opened with.
vi.mock('../components/SyncReviewModal.jsx', () => ({
  default: ({ isOpen, onClose, onApplied, profileId, localPath, remotePath, initialMode }) => (isOpen ? (
    <div role="dialog" aria-label="Sync review">
      <span>{`${profileId}|${localPath}|${remotePath}|${initialMode}`}</span>
      <button type="button" onClick={onApplied}>Applied</button>
      <button type="button" onClick={onClose}>Close review</button>
    </div>
  ) : null),
}));
const { desktopClient } = await import('../client/desktopClient.js');
const { default: SyncingTab } = await import('../components/shell/SyncingTab.jsx');

// Real shape: SyncWatcherState (types/generated) as autoSync.list returns it after the desktopClient unwrap.
const watcher = { id: 'w1', profileId: 'p1', localPath: 'C:/site', remotePath: '/var/www', mirrorDeletions: false, active: true, createdAt: 1, debounceMs: null };
beforeEach(() => {
  vi.spyOn(desktopClient.autoSync, 'list').mockResolvedValue([]);
  vi.spyOn(desktopClient.autoSync, 'start').mockResolvedValue('w2');
  vi.spyOn(desktopClient.autoSync, 'stop').mockResolvedValue({});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const localField = () => screen.getByLabelText('Local folder');
const remoteField = () => screen.getByLabelText('Server folder');

it('Watch local folder sends the two folders without mirrored deletions, clears the local field and lists the watchers again', async () => {
  render(<SyncingTab creds={{ profileId: 'p1' }} />);
  await waitFor(() => expect(desktopClient.autoSync.list).toHaveBeenCalledTimes(1));
  fireEvent.change(localField(), { target: { value: 'C:/site' } });
  fireEvent.change(remoteField(), { target: { value: '/var/www' } });
  desktopClient.autoSync.list.mockResolvedValue([watcher]);
  fireEvent.click(screen.getByRole('button', { name: 'Watch local folder' }));
  await screen.findByText('C:/site');
  expect(desktopClient.autoSync.start).toHaveBeenCalledWith({ profileId: 'p1', localPath: 'C:/site', remotePath: '/var/www', mirrorDeletions: false, debounceMs: null });
  expect(localField().value).toBe('');
  expect(remoteField().value).toBe('/var/www');
  expect(screen.getByText('Watching')).toBeTruthy();
});

it('Stop stops that watcher and lists the watchers again', async () => {
  desktopClient.autoSync.list.mockResolvedValue([watcher]);
  render(<SyncingTab creds={{ profileId: 'p1' }} />);
  await screen.findByText('C:/site');
  desktopClient.autoSync.list.mockResolvedValue([]);
  fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
  await screen.findByText('No active watchers.');
  expect(desktopClient.autoSync.stop).toHaveBeenCalledWith('w1');
});

it('Review changes opens the review for the typed folders, local to remote', async () => {
  render(<SyncingTab creds={{ profileId: 'p1' }} localPath="C:/pane" currentPath="/srv" />);
  fireEvent.change(remoteField(), { target: { value: '/srv/app' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review changes' }));
  expect(screen.getByText('p1|C:/pane|/srv/app|localToRemote')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Close review' }));
  expect(screen.queryByRole('dialog', { name: 'Sync review' })).toBeNull();
});

it('Review changes without folders explains why and stays closed', async () => {
  render(<SyncingTab creds={{ profileId: 'p1' }} />);
  fireEvent.click(screen.getByRole('button', { name: 'Review changes' }));
  expect(screen.getByRole('alert').textContent).toBe('Choose a local folder and a server folder first.');
  expect(screen.queryByRole('dialog', { name: 'Sync review' })).toBeNull();
});

it('after the review applies the watcher list is loaded again', async () => {
  render(<SyncingTab creds={null} localPath="C:/pane" currentPath="/srv" />);
  await waitFor(() => expect(desktopClient.autoSync.list).toHaveBeenCalledTimes(1));
  fireEvent.click(screen.getByRole('button', { name: 'Review changes' }));
  expect(screen.getByText('default|C:/pane|/srv|localToRemote')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Applied' }));
  await waitFor(() => expect(desktopClient.autoSync.list).toHaveBeenCalledTimes(2));
});
