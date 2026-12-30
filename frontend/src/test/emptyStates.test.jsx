// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import StatsPage from '../pages/StatsPage.jsx';
import { useStatsStore } from '../stores/statsStore.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
afterEach(() => { cleanup(); vi.restoreAllMocks(); useStatsStore.setState({ samples: [] }); });

// Real shape: StatsSummaryPayload after the desktopClient unwrap (trimmed to what the page reads).
const summary = {
  generatedAt: 1, sessionStartedAt: 0, sessionDurationMs: 60000,
  sessionUploadBytes: 0, sessionDownloadBytes: 0, sessionRelayBytes: 0, sessionFilesTransferred: 0,
  queue: { queued: 0, connecting: 0, running: 0, retryWait: 0, finalizing: 0, paused: 0, failed: 0, completed: 0, cancelled: 0, deleteActive: 0, deleteFailed: 0 },
  profiles: [],
  connection: { connected: false, profileId: null, host: null, port: null, username: null, authMethod: null, cipher: null, allowRemoteExec: null, sessionId: null },
workerHealth: {}, systemStatsEnabled: false, system: null,
};

it('the empty chart keeps its time axis and the chart and server hints say what will appear', async () => {
  useStatsStore.setState({ samples: [] });
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary) } };
  render(<StatsPage client={client} creds={null} onBack={vi.fn()} />);
  await waitFor(() => expect(client.stats.summary).toHaveBeenCalled());
  const hint = screen.getByText('Upload and download speeds will appear here when files transfer.');
  expect(hint.closest('.fs-stats-chart')).toBeTruthy();
  const chart = within(hint.closest('.fs-stats-chart'));
  await chart.findByText('60 s ago');
  expect(chart.getByText('30 s')).toBeTruthy();
  expect(chart.getByText('now')).toBeTruthy();
  fireEvent.click(screen.getByRole('tab', { name: 'Servers' }));
  localStorage.removeItem('firesend.statsTab.v1');
  expect(screen.getByText('Each server you upload to or download from gets a row here with its totals.')).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/No speed samples yet|historical|Per-profile/);
  expect(await chart.findByText('1.0 MB/s')).toBeTruthy();
});

it('the remote pane Not connected state has no accent logo tile', () => {
  expect(read('components/shell/RemotePane.jsx')).not.toMatch(/fs-remote-pane__empty-icon|FireSendLogo/);
  expect(read('index.css')).not.toMatch(/\.fs-remote-pane__empty-icon/);
});
