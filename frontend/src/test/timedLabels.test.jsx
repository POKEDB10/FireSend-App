// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const client = vi.hoisted(() => ({ viewer: {}, native: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
vi.mock('../components/Editor.jsx', () => ({ default: ({ value }) => <textarea aria-label="Editor" value={value} readOnly /> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
import { invoke } from '@tauri-apps/api/core';
import McpAccessSection from '../pages/settings/McpAccessSection.jsx';
import ThemeStudioPanel from '../components/settings/ThemeStudioPanel.jsx';
const { default: UniversalViewer } = await import('../viewers/UniversalViewer.jsx');

let pending; // timer id -> length, for timers started and not cancelled
beforeEach(() => {
  window.localStorage.clear();
  pending = new Map();
  const start = globalThis.setTimeout;
  const stop = globalThis.clearTimeout;
  vi.spyOn(globalThis, 'setTimeout').mockImplementation((fn, ms, ...args) => {
    const id = start(fn, ms, ...args);
    pending.set(id, ms);
    return id;
  });
  vi.spyOn(globalThis, 'clearTimeout').mockImplementation((id) => { pending.delete(id); stop(id); });
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn(async () => {}) } });
});
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); delete navigator.clipboard; window.localStorage.clear(); });
const waiting = (ms) => [...pending.values()].filter((value) => value === ms).length;

async function copyViewerPath() {
  client.viewer.open = vi.fn(async (source, path) => ({ source, path, name: 'notes.txt', extension: 'txt', mime: 'text/plain', viewerKind: 'text', size: 5, large: false, binary: false }));
  client.viewer.readRange = vi.fn(async ({ path, offset }) => ({ path, offset, totalSize: 5, bytes: [104, 101, 108, 108, 111], eof: true }));
  const { unmount } = render(<UniversalViewer tabId="tab-1" active file={{ source: 'remote', remotePath: '/srv/notes.txt', name: 'notes.txt' }} />);
  await screen.findByLabelText('Editor');
  fireEvent.click(screen.getByTitle('Copy path: /srv/notes.txt'));
  await screen.findByText('Path copied!');
  return unmount;
}

it('closing the viewer cancels the "Path copied!" timer', async () => {
  const unmount = await copyViewerPath();
  await waitFor(() => expect(waiting(2000)).toBe(1)); // started in an effect, after the text is drawn
  unmount();
  expect(waiting(2000)).toBe(0);
});

it('"Path copied!" goes away by itself after 2 seconds', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  await copyViewerPath();
  await act(async () => {}); // the timer starts in an effect, after the text is drawn
  act(() => { vi.advanceTimersByTime(2000); });
  expect(screen.queryByText('Path copied!')).toBeNull();
  expect(screen.getByTitle('Copy path: /srv/notes.txt')).toBeTruthy();
});

it('leaving the MCP page cancels the "Copied" timer', async () => {
  invoke.mockImplementation(async (cmd) => ({ ok: true, error: null, code: null, data: cmd === 'mcp_get_bridge_status'
    ? { activeClients: 0, endpoint: '\\\\.\\pipe\\firesend-mcp', totalTools: 28, totalToolCalls: 0, enabled: true }
    : cmd === 'profiles_list' ? [] : null }));
  const { unmount } = render(<McpAccessSection />);
  fireEvent.click(await screen.findByRole('button', { name: 'Copy' }));
  await screen.findByRole('button', { name: 'Copied' });
  await waitFor(() => expect(waiting(2000)).toBe(1)); // started in an effect, after the text is drawn
  unmount();
  expect(waiting(2000)).toBe(0);
});

it('saving a theme shows confirmation without leaving a message timer', async () => {
  const { unmount } = render(<ThemeStudioPanel client={{ settings: { set: vi.fn(async () => ({})) } }} onThemeChanged={vi.fn()} onDensityChanged={vi.fn()} />);
  fireEvent.click(screen.getByRole('button', { name: 'Make your own...' }));
  fireEvent.click(screen.getByRole('button', { name: 'Save and use' }));
  await screen.findByText('"My theme" is saved and in use.');
  expect(waiting(3000)).toBe(0);
  unmount();
  expect(waiting(3000)).toBe(0);
});
