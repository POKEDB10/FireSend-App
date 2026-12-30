// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

vi.mock('@tanstack/react-virtual', () => ({
  useVirtualizer: (opts) => ({
    getTotalSize: () => (opts?.count || 0) * 38,
    getVirtualItems: () => Array.from({ length: Math.min(opts?.count || 0, 25) }, (_, i) => ({ index: i, key: i, size: 38, start: i * 38 })),
  }),
}));
const logger = vi.hoisted(() => ({ logs: [], subs: new Set() }));
vi.mock('../services/activityLogger.js', () => ({
  activityLogger: {
    getSnapshot: () => logger.logs,
    subscribe: (fn) => { logger.subs.add(fn); return () => logger.subs.delete(fn); },
    hydrateFromDatabase: vi.fn(),
    clear: vi.fn(),
  },
}));
const { activityLogger } = await import('../services/activityLogger.js');
const { desktopClient } = await import('../client/desktopClient.js');
const { default: ActivityTab } = await import('../components/shell/ActivityTab.jsx');

// Real shape: types/generated/ActivityLogEntry.ts.
const entry = (id, category, action, subject, status, details = null) => ({ id, category, action, subject, details, profileId: 'p1', status, createdAt: 1700000000000 });
beforeEach(() => {
  logger.logs = [
    entry('1', 'file_system', 'renamed', 'report.pdf', 'ok', 'renamed from draft.pdf'),
    entry('2', 'transfer', 'upload_failed', 'video.mp4', 'error'),
    entry('3', 'connection', 'connected', 'prod.example.test', 'ok'),
    entry('4', 'editor_viewer', 'saved_remote_file', 'nginx.conf', 'warn'),
  ];
  logger.subs.clear();
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const count = () => screen.getByText(/^\(\d+ of \d+\)$/).textContent;
const shown = () => ['report.pdf', 'video.mp4', 'prod.example.test', 'nginx.conf'].filter((s) => screen.queryByText(s));

it('loads the saved log for the profile and lists every entry', () => {
  render(<ActivityTab creds={{ profileId: 'p1' }} />);
  expect(activityLogger.hydrateFromDatabase).toHaveBeenCalledWith('p1');
  expect(count()).toBe('(4 of 4)');
  expect(shown()).toHaveLength(4);
});

it('the Kind filter shows one category and All kinds restores every entry', () => {
  render(<ActivityTab creds={{ profileId: 'p1' }} />);
  const kind = screen.getByRole('combobox', { name: 'Kind' });
  fireEvent.change(kind, { target: { value: screen.getByRole('option', { name: 'Transfers' }).value } });
  expect(shown()).toEqual(['video.mp4']);
  expect(count()).toBe('(1 of 4)');
  fireEvent.change(kind, { target: { value: screen.getByRole('option', { name: 'Editor and viewers' }).value } });
  expect(shown()).toEqual(['nginx.conf']);
  fireEvent.change(kind, { target: { value: screen.getByRole('option', { name: 'All kinds' }).value } });
  expect(count()).toBe('(4 of 4)');
});

it('the status filter shows only entries with that status', () => {
  render(<ActivityTab creds={{ profileId: 'p1' }} />);
  const status = screen.getByTitle('Filter by status');
  fireEvent.change(status, { target: { value: 'error' } });
  expect(shown()).toEqual(['video.mp4']);
  fireEvent.change(status, { target: { value: 'ok' } });
  expect(shown()).toEqual(['report.pdf', 'prod.example.test']);
  fireEvent.change(status, { target: { value: '' } });
  expect(count()).toBe('(4 of 4)');
});

it('search matches the subject, action or details, and Clear search empties it', async () => {
  render(<ActivityTab creds={{ profileId: 'p1' }} />);
  const search = screen.getByPlaceholderText('Search actions, paths, details...');
  fireEvent.change(search, { target: { value: 'DRAFT' } });
  await waitFor(() => expect(shown()).toEqual(['report.pdf']));
  fireEvent.change(search, { target: { value: 'upload_failed' } });
  await waitFor(() => expect(shown()).toEqual(['video.mp4']));
  fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
  expect(search.value).toBe('');
  await waitFor(() => expect(count()).toBe('(4 of 4)'));
  expect(screen.queryByRole('button', { name: 'Clear search' })).toBeNull();
});

it('Export saves the log for the profile', async () => {
  const exportLog = vi.spyOn(desktopClient.activityLog, 'export').mockResolvedValue('[]');
  render(<ActivityTab creds={{ profileId: 'p1' }} />);
  fireEvent.click(screen.getByRole('button', { name: 'Export' }));
  await waitFor(() => expect(exportLog).toHaveBeenCalledWith('p1'));
  expect(screen.getByRole('button', { name: 'Export' }).disabled).toBe(false);
});

it('with an empty log Export and Clear are off; new entries from the logger appear live', () => {
  logger.logs = [];
  render(<ActivityTab creds={null} />);
  expect(screen.getByRole('button', { name: 'Export' }).disabled).toBe(true);
  expect(screen.getByRole('button', { name: 'Clear' }).disabled).toBe(true);
  act(() => { logger.subs.forEach((fn) => fn([entry('9', 'terminal', 'opened', 'shell', 'info')])); });
  expect(screen.getByText('shell')).toBeTruthy();
  expect(count()).toBe('(1 of 1)');
  expect(screen.getByRole('button', { name: 'Export' }).disabled).toBe(false);
});

it('an export that fails says so', async () => {
  vi.spyOn(desktopClient.activityLog, 'export').mockRejectedValue(new Error('The disk is full.'));
  render(<ActivityTab creds={{ profileId: 'p1' }} />);
  fireEvent.click(screen.getByRole('button', { name: 'Export' }));
  expect((await screen.findByRole('alert')).textContent).toBe('Could not export the activity log: The disk is full.');
});
