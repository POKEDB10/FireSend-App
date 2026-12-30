// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import BottomDock from '../components/shell/BottomDock.jsx';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const GB = 1000 ** 3;
const folder = { id: 'f', batchId: 'b', batchKind: 'folder_upload_lazy', direction: 'up', name: 'world', status: 'completed', localPath: 'C:\\srv\\world', remotePath: '/srv/world', size: 4 * GB, durationMs: 400_000, completedAt: 1_798_000_000_000 };
const file = { id: 'a', batchId: 'b', direction: 'up', name: 'region.dat', status: 'completed', localPath: 'C:\\srv\\world\\region.dat', remotePath: '/srv/world/region.dat', size: 4 * GB, durationMs: 400_000, completedAt: 1_798_000_000_000 };

function show(rows) {
  // jsdom has no layout: a height for the virtual list.
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(1200);
  render(<BottomDock transfers={[]} completedTransfers={rows} logEntries={[]} activeDockTab="completed" />);
  return (name) => [...screen.getByRole('checkbox', { name: `Select ${name}` }).parentElement.children].slice(1).map((cell) => cell.textContent);
}

it('shows size, time and speed of a finished file in columns', () => {
  const cells = show([file])('region.dat');
  expect(cells.slice(0, 6)).toEqual(['region.dat', 'Upload', '/srv/world/', '4.00 GB', '6m 40s', '10.0 MB/s']);
  expect(screen.getByText('Took')).toBeTruthy();
});

it('names a folder as one and says how many files it had', () => {
  expect(show([file, folder])('world')[0]).toBe('world (folder, 1 file)');
});

it('claims no speed for a file that was skipped', () => {
  const cells = show([{ ...file, status: 'skipped', durationMs: 5 }])('region.dat');
  expect([cells[5], cells[7]]).toEqual(['-', 'Skipped']);
});
