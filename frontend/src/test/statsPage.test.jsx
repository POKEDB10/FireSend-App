// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import StatsPage, { withQuietGaps } from '../pages/StatsPage.jsx';
import { useStatsStore } from '../stores/statsStore.js';
import { formatDateTime } from '../utils/displayFormat.js';

beforeEach(() => vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} }));
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
  useStatsStore.setState(useStatsStore.getInitialState());
});

const MB = 1024 ** 2;
const empty = {
  connection: { connected: false }, workerHealth: {}, profiles: [],
  queue: { running: 0, connecting: 0, finalizing: 0, queued: 0, retryWait: 0, failed: 0 },
sessionDurationMs: 0,
  sessionUploadBytes: 0, sessionDownloadBytes: 0, sessionFilesTransferred: 0,
};

it('explains the empty chart and server list before the first transfer', async () => {
  render(<StatsPage client={{ stats: { summary: async () => empty } }} />);
  expect(screen.getByText('Upload and download speeds will appear here when files transfer.')).toBeTruthy();
  expect(screen.getByText('No completed transfers yet.')).toBeTruthy();
  fireEvent.click(screen.getByRole('tab', { name: 'Servers' }));
  expect(await screen.findByText('Each server you upload to or download from gets a row here with its totals.')).toBeTruthy();
  expect(screen.queryByRole('table')).toBeNull();
  expect(screen.queryByLabelText('Peak of')).toBeNull();
});

it('defaults to this server and remembers the all-server peak choice', async () => {
  const { addSample, setServer } = useStatsStore.getState();
  addSample({ downloadSpeed: 900, servers: { other: [0, 900] } });
  setServer('current');
  addSample({ downloadSpeed: 300, servers: { current: [0, 300] } });
  const client = { stats: { summary: async () => empty } };
  const page = render(<StatsPage client={client} />);
  await screen.findByText('Download now');
  const select = screen.getByLabelText('Peak of');
  expect(select.selectedOptions[0].textContent).toBe('This server');
  expect(screen.getByText('(peak 300 B/s)')).toBeTruthy();
  fireEvent.change(select, { target: { value: 'all' } });
  expect(screen.getByText('(peak 900 B/s)')).toBeTruthy();
  page.unmount();
  render(<StatsPage client={client} />);
  await screen.findByText('Download now');
  expect(screen.getByLabelText('Peak of').selectedOptions[0].textContent).toBe('All servers');
});

it('labels each peak speed even when it uses the same unit as the current speed', async () => {
  useStatsStore.getState().addSample({ uploadSpeed: MB, downloadSpeed: 2 * MB });
  render(<StatsPage client={{ stats: { summary: async () => empty } }} />);
  await screen.findByText('Download now');
  expect.soft(screen.getByText(/^Upload 1\.0 MB\/s/).textContent).toBe('Upload 1.0 MB/s (peak 1.0 MB/s)');
  expect(screen.getByText(/^Download 2\.1 MB\/s/).textContent).toBe('Download 2.1 MB/s (peak 2.1 MB/s)');
});

it('shows units for speeds, sizes, durations, CPU and memory, and labels the counts', async () => {
  const profile = { profileName: 'Test', uploadBytes: MB, downloadBytes: 2 * MB, relayBytes: 3 * MB,
    filesTransferred: 4, failedTransfers: 1, lastActivity: 1700000000000 };
  const summary = { ...empty, profiles: [profile], sessionUploadBytes: MB, sessionDownloadBytes: 2 * MB,
    sessionRelayBytes: 3 * MB, sessionFilesTransferred: 4, sessionDurationMs: 62000 };
  const transfer = { id: '1', name: 'notes', status: 'completed', size: 2048, durationMs: 500, completedAt: profile.lastActivity };
  const { addSample } = useStatsStore.getState();
  addSample({ uploadSpeed: MB, downloadSpeed: 2 * MB });
  addSample({ uploadSpeed: 512, downloadSpeed: 2048, cpuPercent: 12.3, usedMemoryBytes: 512 * MB, totalMemoryBytes: 1024 * MB });
  render(<StatsPage client={{ stats: { summary: async () => summary } }} completedTransfers={[transfer]} />);
  fireEvent.click(screen.getByRole('tab', { name: 'Details' }));
  await screen.findByText('Not connected');
  expect(screen.getByText(/^Upload 512 B\/s/).textContent).toBe('Upload 512 B/s (peak 1.0 MB/s)');
  expect(screen.getByText(/^Download 2\.0 KB\/s/).textContent).toBe('Download 2.0 KB/s (peak 2.1 MB/s)');
  const details = [...document.querySelectorAll('dt')].map((dt) => [dt.textContent, dt.nextElementSibling.textContent]);
  expect(Object.fromEntries(details)).toEqual({
    'Download now': '2.0 KB/s', 'Upload now': '512 B/s',
    'Uploaded since FireSend started': '1.0 MB', 'Downloaded since FireSend started': '2.1 MB',
    'Copied between servers': '3.1 MB', 'Files finished since FireSend started': '4',
    'Open for': '1m 2s', Queue: '0 active, 0 queued',
    CPU: '12.3%', Memory: '536.9 MB of 1.07 GB',
  });
  fireEvent.click(screen.getByRole('tab', { name: 'Servers' }));
  const table = screen.getByRole('table', { name: 'Totals per server' });
  const time = formatDateTime(profile.lastActivity);
  const cells = (row) => within(row).getAllByRole('cell').map((cell) => cell.textContent);
  const rows = within(table).getAllByRole('row');
  expect(rows).toHaveLength(3);
  expect(within(rows[0]).getAllByRole('columnheader').map((cell) => cell.textContent))
    .toEqual(['Server', 'Uploaded', 'Downloaded', 'Copied', 'Total bytes', 'Files', 'Failed', 'Last activity']);
  for (const row of rows.slice(1)) {
    expect(cells(row)).toEqual(['1.0 MB', '2.1 MB', '3.1 MB', '6.3 MB', '4', '1', time]);
  }
  fireEvent.click(screen.getByRole('tab', { name: 'Recent transfers' }));
  expect(screen.getAllByRole('table')).toHaveLength(1);
  expect(cells(screen.getByRole('row', { name: /^notes / }))).toEqual(['Download', '2.0 KB', '500 ms', '4.1 KB/s', time]);
});

it('inserts zero speeds one second inside each gap longer than 2.5 seconds', () => {
  const points = [0, 2500, 5001, 12000].map((timestamp) => ({ timestamp, uploadSpeed: 5, downloadSpeed: 10 }));
  const quiet = (timestamp) => ({ timestamp, uploadSpeed: 0, downloadSpeed: 0 });
  expect(withQuietGaps(points)).toEqual([
    points[0], points[1], quiet(3500), quiet(4001), points[2], quiet(6001), quiet(11000), points[3],
  ]);
  expect(points).toHaveLength(4);
  expect(withQuietGaps([])).toEqual([]);
});

it('selects tabs from the keyboard and restores the selection on reopen', async () => {
  localStorage.setItem('firesend.statsTab.v1', 'unknown');
  const client = { stats: { summary: async () => empty } };
  const page = render(<StatsPage client={client} />);
  const recent = screen.getByRole('tab', { name: 'Recent transfers', selected: true });
  recent.focus();
  fireEvent.keyDown(recent, { key: 'End' });
  expect(document.activeElement).toBe(screen.getByRole('tab', { name: 'Details', selected: true }));
  expect(localStorage.getItem('firesend.statsTab.v1')).toBe('details');
  page.unmount();
  render(<StatsPage client={client} />);
  expect(await within(screen.getByRole('tabpanel', { name: 'Details' })).findByText('Not connected')).toBeTruthy();
});
