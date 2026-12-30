// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { useStatsStore } from '../stores/statsStore.js';
import StatsPage from '../pages/StatsPage.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
// Real shape: StatsSummaryPayload (types/generated), as stats_summary returns it after the desktopClient unwrap.
const summary = {
  generatedAt: 1, sessionStartedAt: 0, sessionDurationMs: 60000,
  sessionUploadBytes: 2048, sessionDownloadBytes: 4096, sessionRelayBytes: 0, sessionFilesTransferred: 3,
  queue: { queued: 0, connecting: 0, running: 0, retryWait: 0, finalizing: 0, paused: 0, failed: 1, completed: 3, cancelled: 0, deleteActive: 0, deleteFailed: 0 },
  profiles: [],
  connection: { connected: true, profileId: 'p1', host: 'files.example.net', port: 2222, username: 'deploy', authMethod: 'key', cipher: null, allowRemoteExec: false, sessionId: 's1' },
workerHealth: {}, systemStatsEnabled: false, system: null,
};
afterEach(() => { cleanup(); localStorage.removeItem('firesend.statsTab.v1'); vi.restoreAllMocks(); useStatsStore.setState(useStatsStore.getInitialState()); });

it('the summary uses plain rows: no KPI cards, chips, arrow glyphs or success rate', async () => {
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary) } };
  render(<StatsPage client={client} creds={null} onBack={vi.fn()} />);
  await screen.findByText('Download now');
  expect(document.querySelector('.fs-stats-kpi-grid, .fs-stats-kpi-card, .fs-stats-kpi-badge')).toBeNull();
  const labels = [...document.querySelectorAll('.fs-stats-summary > div > dt')].map((dt) => dt.firstChild.textContent);
  expect(labels).toEqual(['Download now', 'Upload now', 'Downloaded', 'Uploaded', 'Files finished', 'Failed']);
  expect(screen.getAllByText('since FireSend started')).toHaveLength(3);
  expect(screen.getByText('in queue')).toBeTruthy();
  fireEvent.click(screen.getByRole('tab', { name: 'Details' }));
  expect(screen.getByText('deploy@files.example.net')).toBeTruthy();
  expect(screen.getByText('key')).toBeTruthy();
  expect(screen.getByText('Off')).toBeTruthy();
  expect(screen.queryByText('Retries')).toBeNull();
  expect(screen.getByText('2.0 KB')).toBeTruthy();
  expect(screen.getByText('4.1 KB')).toBeTruthy();
  expect(screen.getByText('1m 0s')).toBeTruthy();
  expect(screen.getByText('0 active, 0 queued')).toBeTruthy();
  expect(screen.getByText('2222')).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/[↑↓]|Success|System Engine|live samples/);
});

it('shows current speeds and peaks in the heading and keeps idle history outside the minute off the scale', async () => {
  const store = useStatsStore.getState();
  store.addSample({ timestamp: 1000, downloadSpeed: 100 * 1024 ** 2 });
  store.addSample({ timestamp: 2000 });
  store.addSample({ timestamp: 65000 });
  const client = { stats: { summary: vi.fn().mockResolvedValue(summary) } };
  render(<StatsPage client={client} onBack={vi.fn()} />);
  await screen.findByText('Download now');
  const heading = screen.getByText('Speed, last 60 seconds').parentElement;
  expect(heading.textContent).toContain('Download 0 B/s (peak 104.9 MB/s)');
  expect(heading.textContent).toContain('Upload 0 B/s (peak 0 B/s)');
  expect(screen.getByText('1.0 MB/s')).toBeTruthy();
});

it('the summary has no card boxes and tables align numeric columns to the right', () => {
  const css = read('index.css');
  expect(css).not.toContain('.fs-stats-kpi');
  expect(css).not.toContain('.fs-stats-panel--chart');
  const summaryRule = css.match(/(^|\n)\.fs-stats-summary\s*\{([^}]*)\}/);
  expect(summaryRule).not.toBeNull();
  expect(summaryRule[2]).not.toMatch(/background|border|box-shadow|--fs-accent/);
  const table = css.match(/(^|\n)\.fs-stats-table\s*\{([^}]*)\}/)[2];
  expect(table).toContain('text-align: right');
});
