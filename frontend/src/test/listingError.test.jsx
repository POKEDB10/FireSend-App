// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const list = vi.fn();
vi.mock('../client/appClient.js', () => ({
  createAppClient: () => ({
    local: { list, stat: vi.fn(() => Promise.reject(new Error('n/a'))), dirSize: vi.fn(() => Promise.resolve({ size: 0, truncated: false })) },
    native: {},
  }),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }) }));

const { default: LocalBrowser } = await import('../components/LocalBrowser.jsx');
const { DialogProvider } = await import('../dialogs/DialogProvider.jsx');
const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

afterEach(() => { cleanup(); list.mockReset(); });

it('a local folder that cannot be read says so with the reason, and Retry lists it again', async () => {
  // Real shape: local_list rejects with the OS error text; a good listing is { list, realPath }.
  list.mockRejectedValueOnce(new Error('Access is denied. (os error 5)'));
  list.mockResolvedValue({ list: [{ name: 'notes.txt', type: 'file', path: 'C:/data/notes.txt', size: 12, mtime: 1 }], realPath: 'C:/data' });
  render(<DialogProvider><LocalBrowser onLog={vi.fn()} /></DialogProvider>);
  expect(await screen.findByText('This folder could not be opened')).toBeTruthy();
  expect(screen.getByText('Access is denied. (os error 5)')).toBeTruthy();
  expect(screen.queryByText('This folder is empty.')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
  await waitFor(() => expect(screen.queryByText('This folder could not be opened')).toBeNull());
  expect(list).toHaveBeenCalledTimes(2);
  // the listing now has one row (the virtual list draws no rows in jsdom), so neither the error nor the empty line shows
  expect(screen.queryByText('This folder is empty.')).toBeNull();
});

it('the remote list shows its error block for a failed listing', () => {
  const remote = readFileSync(join(SRC, 'components/FileBrowser.jsx'), 'utf8');
  expect(remote).toContain(') : listError ? (');
  expect(remote).toContain("{listError}</span>");
  expect(remote).toMatch(/setListError\(formatAppError\(error\)\)/);
});
