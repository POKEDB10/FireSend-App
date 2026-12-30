// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);
const dock = (transfers) => (
  <BottomDock transfers={transfers} completedTransfers={[]} logEntries={[]} activeDockTab="queue"
    onSetActiveDockTab={vi.fn()} onTransferAction={vi.fn()} onBulkTransferAction={vi.fn()} />
);
// Real shape: TransferListItem fields the dock reads.
const running = { id: 't1', status: 'running', direction: 'down', name: 'backup.tar.gz', remotePath: '/backup.tar.gz', size: 700, done: 280, speed: 46, etaSecs: 9 };

it('shows the connection and neutral counts when idle', () => {
  render(dock([]));
  const bar = document.querySelector('.fs-status-bar');
  expect(bar.textContent).toContain('Not connected');
  expect(bar.textContent).toContain('0 active,');
  expect(bar.textContent).toContain('0 waiting');
  expect(bar.textContent).not.toContain('failed');
  expect(bar.querySelector('.fs-pill-dot, .fs-status-pill, .fs-speed-graph')).toBeNull();
});

it('counts waiting files separately and highlights only failures', () => {
  render(dock([running, { ...running, id: 'q', status: 'queued' }, { ...running, id: 'f', status: 'permanently_failed' }]));
  const bar = document.querySelector('.fs-status-bar');
  expect(bar.textContent).toContain('Downloading backup.tar.gz');
  expect(bar.textContent).toContain('1 active,');
  expect(bar.textContent).toContain('1 waiting');
  expect(bar.querySelector('.fs-status-bar__failed').textContent).toBe('1 failed,');
  expect(bar.querySelector('.fs-pill-dot, .fs-status-pill')).toBeNull();
  expect(bar.textContent).toContain('Download 46 B/s');
});

it('ETA is not drawn in purple', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).not.toMatch(/\.fs-status-pill--eta\s*\{/);
  expect(css).not.toMatch(/\.fs-meta-eta\s*\{/);
});
