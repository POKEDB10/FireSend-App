// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen } from '@testing-library/react';

// xterm needs a real canvas; a small fake records what the drawer does with it.
const terms = [];
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    constructor() { this.lines = []; terms.push(this); }
    loadAddon() {}
    open() {}
    clear() {}
    write() {}
    writeln(line) { this.lines.push(line); }
    onData(handler) { this.dataHandler = handler; return { dispose() {} }; }
    options = {};
    reset() {}
    onSelectionChange() {}
    attachCustomKeyEventHandler() {}
    dispose() {}
  },
}));
vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} proposeDimensions() { return { cols: 80, rows: 24 }; } } }));
vi.mock('@xterm/xterm/css/xterm.css', () => ({}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
// Real shapes: terminal_open(profileId) -> ApiResponse<String>; terminal_write(input: { id, payload }) and
// terminal_resize(input: { id, cols, rows }) -> ApiResponse<Value> (ok:false e.g. "Terminal not found").
const replies = {};
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async (command) => replies[command]) }));

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import TerminalDrawer from '../components/shell/TerminalDrawer.jsx';

const ok = (data) => ({ ok: true, data, error: null, code: null });
beforeEach(() => {
  terms.length = 0;
  Object.assign(replies, { terminal_is_console: ok(false), terminal_open: ok('term-1'), terminal_write: ok({ sent: true }), terminal_resize: ok({}), terminal_close: ok({}) });
  vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => { cb(); return 0; });
});
afterEach(() => { cleanup(); vi.clearAllMocks(); vi.restoreAllMocks(); });

const openDrawer = async () => {
  render(<TerminalDrawer creds={{ profileId: 'p1' }} visible />);
  await screen.findByText('Connected');
  return terms[0];
};

it('a refused keystroke write is shown instead of being dropped silently', async () => {
  const term = await openDrawer();
  replies.terminal_write = { ok: false, data: null, error: 'Terminal not found', code: 'E' };
  await act(async () => { term.dataHandler('ls'); });
  await screen.findByText('Terminal not found');
  expect(invoke).toHaveBeenCalledWith('terminal_write', { input: { id: 'term-1', payload: [108, 115] } });
});

it('a shell that ended says so, and a late refusal does not hide it', async () => {
  const term = await openDrawer();
  let answer;
  invoke.mockImplementationOnce(() => new Promise((resolve) => { answer = resolve; }));
  await act(async () => { term.dataHandler('x'); });
  const exit = listen.mock.calls.find(([name]) => name.startsWith('pty-exit:'))[1];
  await act(async () => { exit(); });
  await screen.findByText('Session ended');
  await act(async () => { answer({ ok: false, data: null, error: 'Terminal not found', code: 'E' }); });
  screen.getByText('Session ended');
});

it('a refused resize is shown too', async () => {
  replies.terminal_resize = { ok: false, data: null, error: 'Terminal not found', code: 'E' };
  await openDrawer().catch(() => {});
  await screen.findByText('Terminal not found');
  expect(invoke).toHaveBeenCalledWith('terminal_resize', { input: { id: 'term-1', cols: 80, rows: 24 } });
});
