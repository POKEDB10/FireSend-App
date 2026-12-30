// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import CommandPaletteModal from '../components/CommandPaletteModal.jsx';
import { isSftp } from '../utils/serverType.js';
vi.mock('../components/shell/TerminalDrawer.jsx', () => ({ default: () => <div data-testid="shell" /> }));
import BottomDock from '../components/shell/BottomDock.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('the palette commands Open Terminal and Open Sync switch the dock tab', () => {
  const app = readFileSync(join(SRC, 'App.jsx'), 'utf8');
  expect(app).toContain("onOpenTerminal={() => openDockTab('terminal', 'tabTerminal')}");
  expect(app).toContain("onOpenSync={() => openDockTab('sync', 'tabSync')}");
});

it('a collapsed dock opens when another tab is requested from outside', () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  const props = { transfers: [], completedTransfers: [], logEntries: [], onSetActiveDockTab: vi.fn(), onTransferAction: vi.fn(), onBulkTransferAction: vi.fn() };
  const { rerender } = render(<BottomDock {...props} activeDockTab="queue" />);
  const toggle = document.querySelector('[aria-expanded]');
  fireEvent.click(toggle);
  expect(toggle.getAttribute('aria-expanded')).toBe('false');
  rerender(<BottomDock {...props} activeDockTab="sync" />);
  expect(toggle.getAttribute('aria-expanded')).toBe('true');
  expect(screen.getByRole('tab', { name: 'Sync' }).className).toMatch(/active/);
  fireEvent.click(toggle);
  rerender(<BottomDock {...props} activeDockTab="sync" dockRequest={1} />);
  expect(toggle.getAttribute('aria-expanded'), 'asked for the tab that was chosen already').toBe('true');
});

it('the terminal goes on behind the other tabs and in a closed dock, and ends with its server', async () => {
  const props = { transfers: [], completedTransfers: [], logEntries: [], onSetActiveDockTab: vi.fn(), onTransferAction: vi.fn(), onBulkTransferAction: vi.fn(), creds: { sessionId: 's1', profileId: 'p1' } };
  const { rerender } = render(<BottomDock {...props} activeDockTab="queue" />);
  expect(screen.queryByTestId('shell')).toBeNull();
  rerender(<BottomDock {...props} activeDockTab="terminal" />);
  const shell = await screen.findByTestId('shell');
  rerender(<BottomDock {...props} activeDockTab="queue" />);
  expect(screen.getByTestId('shell')).toBe(shell);
  expect(shell.closest('[hidden]')).not.toBeNull();
  rerender(<BottomDock {...props} activeDockTab="terminal" />);
  expect(shell.closest('[hidden]')).toBeNull();
  fireEvent.click(document.querySelector('[aria-expanded]'));
  expect(screen.getByTestId('shell')).toBe(shell);
  rerender(<BottomDock {...props} activeDockTab="queue" creds={{ sessionId: 's2', profileId: 'p2' }} />);
  expect(screen.queryByTestId('shell')).toBeNull();
});

it.each([['webdav', false], ['sftp', true]])('palette and dock on %s', (protocol, visible) => {
  render(<BottomDock creds={{ protocol }} activeDockTab="queue" transfers={[]} completedTransfers={[]} logEntries={[]} />);
  expect(Boolean(screen.queryByRole('tab', { name: 'Terminal' }))).toBe(visible);
  expect(screen.getByRole('tab', { name: 'Sync' })).toBeTruthy();
  render(<CommandPaletteModal isOpen sftp={isSftp(protocol)} onClose={vi.fn()} />);
  expect(screen.getByText('Upload from a URL')).toBeTruthy();
  expect(Boolean(screen.queryByText('Open terminal'))).toBe(visible);
  expect(screen.getByText('Compare and sync folders')).toBeTruthy();
});
