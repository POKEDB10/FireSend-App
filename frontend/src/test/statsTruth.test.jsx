// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import StatsPage from '../pages/StatsPage.jsx';
import { useStatsStore } from '../stores/statsStore.js';

// Real shape: StatsSummaryPayload (types/generated), as stats_summary returns it after the desktopClient unwrap.
function summary({ files = 0, failed = 0, connected = true } = {}) {
  return {
    generatedAt: 1, sessionStartedAt: 0, sessionDurationMs: 60000,
    sessionUploadBytes: 0, sessionDownloadBytes: 0, sessionRelayBytes: 0, sessionFilesTransferred: files,
    queue: { queued: 0, connecting: 0, running: 0, retryWait: 0, finalizing: 0, paused: 0, failed, completed: files, cancelled: 0, deleteActive: 0, deleteFailed: 0 },
    profiles: [],
    connection: connected
      ? { connected: true, profileId: 'p1', host: 'files.example.net', port: 2222, username: 'deploy', authMethod: 'key', cipher: null, allowRemoteExec: false, sessionId: 's1' }
      : { connected: false, profileId: null, host: null, port: null, username: null, authMethod: null, cipher: null, allowRemoteExec: null, sessionId: null },
    workerHealth: {}, systemStatsEnabled: false, system: null,
  };
}
const creds = { sessionId: 's1', host: 'files.example.net', username: 'deploy' };

afterEach(() => { cleanup(); localStorage.removeItem('firesend.statsTab.v1'); vi.useRealTimers(); vi.restoreAllMocks(); });

it('claims no success rate or "Optimal" before any transfer finished', async () => {
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary()) } };
  render(<StatsPage client={client} creds={creds} onBack={vi.fn()} />);
  await screen.findByText('Download now');
  expect(screen.queryByText('Failed')).toBeNull();
  expect(screen.getByText('No completed transfers yet.')).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/Success/);
  expect(document.body.textContent).not.toMatch(/Optimal/);
});

it('shows finished and failed transfers as plain counts, not a percentage', async () => {
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary({ files: 3, failed: 1 })) } };
  render(<StatsPage client={client} creds={creds} onBack={vi.fn()} />);
  await screen.findByText('3');
  expect(screen.getByText('Files finished').nextElementSibling.textContent).toBe('3');
  expect(screen.getByText('Failed').nextElementSibling.textContent).toBe('1');
  fireEvent.click(screen.getByRole('tab', { name: 'Details' }));
  expect(screen.getByText('Open for').nextElementSibling.textContent).toBe('1m 0s');
  expect(document.body.textContent).not.toMatch(/\d%/);
});

it('the Server entry follows the backend connection state', async () => {
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary({ connected: false })) } };
  render(<StatsPage client={client} creds={creds} onBack={vi.fn()} />);
  fireEvent.click(screen.getByRole('tab', { name: 'Details' }));
  await screen.findByText('Not connected');
  expect(screen.queryByText('Port')).toBeNull();
  expect(document.body.textContent).not.toContain('deploy@files.example.net');
});

it('connected: shows user@host and the port from the backend', async () => {
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary({ connected: true })) } };
  render(<StatsPage client={client} creds={null} onBack={vi.fn()} />);
  fireEvent.click(screen.getByRole('tab', { name: 'Details' }));
  await screen.findByText('deploy@files.example.net');
  expect(screen.getByText('Port').nextElementSibling.textContent).toBe('2222');
  expect(document.body.textContent).not.toMatch(/SFTP v3/);
});

it('while a file moves the totals and its row come with every sample, once more after its end, and then calm down', async () => {
  vi.useFakeTimers();
  const answer = { ...summary(), sessionUploadBytes: 0 };
  const client = { stats: { summary: vi.fn(async () => ({ ...answer })) } };
  const row = (done) => [{ id: 'f', name: 'film.mkv', status: 'running', direction: 'up', size: 4000, done, speed: 500 }];
  const page = render(<StatsPage client={client} transfers={row(0)} />);
  await act(() => vi.advanceTimersByTimeAsync(0));
  const second = async (activeTransfers, done) => {
    answer.sessionUploadBytes = done;
    page.rerender(<StatsPage client={client} transfers={activeTransfers ? row(done) : []} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
      useStatsStore.getState().addSample({ activeTransfers });
    });
  };
  for (let i = 1; i <= 3; i += 1) {
    await second(1, i * 1000);
    expect(client.stats.summary).toHaveBeenCalledTimes(1 + i);
    expect(screen.getByText('Uploaded').nextElementSibling.textContent).toBe(`${i}.0 KB`);
    expect(screen.getByRole('row', { name: /^film.mkv / }).textContent).toContain(`${i}.0 KB of 4.0 KB`);
  }
  await second(0, 4000);
  expect(client.stats.summary).toHaveBeenCalledTimes(5);
  expect(screen.queryByRole('row', { name: /^film.mkv / })).toBeNull();
  await second(0, 4000);
  await second(0, 4000);
  expect(client.stats.summary).toHaveBeenCalledTimes(5);
});

it('refreshes every four seconds and has a single way back in the header', async () => {
  vi.useFakeTimers();
  const onBack = vi.fn();
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary()) } };
  const page = render(<StatsPage client={client} onBack={onBack} />);
  await act(() => vi.advanceTimersByTimeAsync(3999));
  expect(client.stats.summary).toHaveBeenCalledTimes(1);
  await act(() => vi.advanceTimersByTimeAsync(1));
  expect(client.stats.summary).toHaveBeenCalledTimes(2);
  const back = within(screen.getByRole('banner')).getByRole('button');
  expect(back.getAttribute('aria-label')).toBe('Back to Workbench (Esc)');
  fireEvent.click(back);
  expect(onBack).toHaveBeenCalledTimes(1);
  page.unmount();
  await vi.advanceTimersByTimeAsync(4000);
  expect(client.stats.summary).toHaveBeenCalledTimes(2);
});

it('shows recorded relay, connection and system data without inventing an active average', async () => {
  const payload = {
    ...summary(), sessionRelayBytes: 2048,
    workerHealth: { totalSessions: 9, idleSessions: 2, pools: [{ profileId: 'p1', totalSessions: 1, idleSessions: 1, russhHandles: 6 }, { profileId: 'other', totalSessions: 8, idleSessions: 1, russhHandles: 1 }] },
    system: { cpuPercent: 6.25, usedMemoryBytes: 1024, totalMemoryBytes: 4096 },
  };
  render(<StatsPage client={{ stats: { summary: async () => payload } }} />);
  await screen.findByText('Copied between servers');
  expect(screen.getByText('2.0 KB')).toBeTruthy();
  fireEvent.click(screen.getByRole('tab', { name: 'Details' }));
  expect(screen.getByText('Connections open').nextElementSibling.textContent).toBe('7');
  expect(screen.getByText('6.3%')).toBeTruthy();
  expect(screen.getByText('1.0 KB of 4.1 KB')).toBeTruthy();
  expect(screen.queryByText(/Average speed/)).toBeNull();
});

it('sorts servers by total bytes, then by the selected heading, keeping totals last', async () => {
  const profiles = [
    { profileName: 'Alpha', uploadBytes: 1024, downloadBytes: 0, relayBytes: 0, filesTransferred: 1, failedTransfers: 1 },
    { profileName: 'Beta', uploadBytes: 0, downloadBytes: 512, relayBytes: 1024, filesTransferred: 2, failedTransfers: 0 },
  ];
  render(<StatsPage client={{ stats: { summary: async () => ({ ...summary(), profiles }) } }} />);
  fireEvent.click(screen.getByRole('tab', { name: 'Servers' }));
  const table = within(await screen.findByRole('table', { name: 'Totals per server' }));
  const rows = () => table.getAllByRole('row').slice(1);
  expect(rows()[0].textContent).toContain('Beta');
  const uploaded = table.getByRole('columnheader', { name: 'Uploaded' });
  fireEvent.click(within(uploaded).getByRole('button'));
  expect(uploaded.getAttribute('aria-sort')).toBe('descending');
  expect(rows()[0].textContent).toContain('Alpha');
  fireEvent.click(within(uploaded).getByRole('button'));
  expect(uploaded.getAttribute('aria-sort')).toBe('ascending');
  expect(rows()[0].textContent).toContain('Beta');
  expect(rows()[2].textContent).toContain('Total');
  expect(rows()[2].textContent).toContain('2.6 KB');
  expect(rows()[2].cells.length).toBe(table.getAllByRole('columnheader').length);
});

it('lists the 50 latest completed files with an average only for measured durations', async () => {
  const completedTransfers = Array.from({ length: 52 }, (_, id) => ({
    id, name: 'file-' + id, status: id === 51 ? 'skipped' : 'completed', direction: 'down',
    size: 4096, durationMs: id === 50 ? null : 2000, completedAt: 1700000000000 + id,
  }));
  render(<StatsPage client={{ stats: { summary: async () => summary() } }} completedTransfers={completedTransfers} />);
  const rows = within(await screen.findByRole('table', { name: 'Recent transfers' })).getAllByRole('row').slice(1);
  expect(rows).toHaveLength(50);
  expect(rows[0].cells[0].textContent).toBe('file-50');
  expect(rows[0].textContent).not.toMatch(/B\/s|Infinity/);
  expect(rows[49].cells[0].textContent).toBe('file-1');
  expect(Array.from(rows[1].cells, (cell) => cell.textContent).slice(1, 5)).toEqual(['Download', '4.1 KB', '2s', '2.0 KB/s']);
});
