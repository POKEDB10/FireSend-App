// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen } from '@testing-library/react';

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

beforeEach(() => vi.useFakeTimers());
afterEach(() => { cleanup(); list.mockReset(); vi.useRealTimers(); });

it('the background refresh waits for a listing that takes longer than its own pause', async () => {
  const answers = [];
  list.mockImplementation(() => new Promise((resolve) => { answers.push(resolve); }));
  render(<DialogProvider><LocalBrowser onLog={vi.fn()} /></DialogProvider>);
  await act(async () => vi.advanceTimersByTimeAsync(35000));
  expect(list).toHaveBeenCalledTimes(1);
  await act(async () => answers[0]({ list: [], realPath: 'C:/data' }));
  expect(screen.getByText('This folder is empty.')).toBeTruthy();
  await act(async () => vi.advanceTimersByTimeAsync(10000));
  expect(list).toHaveBeenCalledTimes(2);
});
