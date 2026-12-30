// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';
import { desktopClient } from '../client/desktopClient.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const creds = { sessionId: 'session-1', username: 'deploy', host: 'files.example.net' };
// Real shape: TransferListItem fields the HUD reads (status, direction, name, speed, done, size).
const running = [{ id: 't1', status: 'running', direction: 'down', name: 'backup.tar.gz', speed: 46 * 1024 * 1024, done: 280 * 1024 * 1024, size: 700 * 1024 * 1024 }];

beforeEach(() => {
  window.localStorage.clear();
  vi.spyOn(desktopClient.settings, 'get').mockResolvedValue({});
  vi.spyOn(desktopClient.settings, 'set').mockResolvedValue({});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('shows aggregate progress and time left without repeating the speed label or exposing Mbps', () => {
  render(<BottomDock creds={creds} transfers={running} />);
  const bar = screen.getByRole('button', { expanded: true });
  expect(bar.textContent).toContain('Download 48.2 MB/s');
  expect(bar.textContent).toContain('40%, 293.6 of 734 MB');
  expect(bar.textContent).toContain('10 s left');
  expect(bar.textContent).not.toMatch(/HUD|Speed:|Mbps/);
  expect(screen.queryAllByTitle(/Mbps/i)).toHaveLength(0);
  fireEvent.click(screen.getByTitle('Show speed in its own box'));
  expect(bar.textContent).toContain('deploy@files.example.net');
  expect(document.body.textContent).not.toMatch(/HUD|Speed:|Peak/);
  expect(screen.queryAllByTitle(/Mbps/i)).toHaveLength(0);
});

it('keeps both rates on one line and drops the graph before the byte counts', () => {
  render(<BottomDock creds={creds} transfers={[...running, { ...running[0], id: 't2', direction: 'up' }]} />);
  const rates = document.querySelectorAll('.fs-status-bar .fs-speed-rate');
  expect([...rates].map((el) => el.textContent)).toEqual(['Download 48.2 MB/s', 'Upload 48.2 MB/s']);
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).toMatch(/\.fs-speed-rate\s*\{[^}]*white-space: nowrap/);
  expect(css).not.toMatch(/\.fs-speed-rate\s*\{[^}]*(text-transform|letter-spacing)/);
  const cutoff = (name) => Number(css.match(new RegExp(`@container \\(max-width: (\\d+)px\\) \\{\\s*[^{}]*\\.${name} \\{ display: none`))[1]);
  expect(cutoff('fs-speed-graph')).toBeGreaterThan(cutoff('fs-speed-bytes'));
});
