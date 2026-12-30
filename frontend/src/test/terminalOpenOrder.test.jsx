// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, waitFor } from '@testing-library/react';

const terms = [];
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    constructor() { this.written = []; terms.push(this); }
    loadAddon() {}
    open() {}
    clear() {}
    write(data) { this.written.push(data); }
    writeln() {}
    onData(handler) { this.dataHandler = handler; return { dispose() {} }; }
    options = {};
    reset() {}
    onSelectionChange() {}
    attachCustomKeyEventHandler() {}
    dispose() {}
  },
}));
vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} proposeDimensions() { return null; } } }));
vi.mock('@xterm/xterm/css/xterm.css', () => ({}));
const calls = [];
const handlers = new Map();
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name, handler) => {
    await Promise.resolve();
    handlers.set(name, handler);
    calls.push(`listen ${name.split(':')[0]}`);
    return () => handlers.delete(name);
  }),
}));
const answers = {};
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn((command, args) => { calls.push(command); return answers[command](args); }),
}));

import { invoke } from '@tauri-apps/api/core';
import TerminalDrawer from '../components/shell/TerminalDrawer.jsx';

const ok = async (data) => ({ ok: true, data, error: null, code: null });
beforeEach(() => {
  terms.length = 0; calls.length = 0; handlers.clear();
  Object.assign(answers, {
    terminal_is_console: () => ok(false),
    terminal_open: ({ terminalId }) => ok(terminalId), terminal_write: () => ok({ sent: true }), terminal_close: () => ok({}), terminal_resize: () => ok({}),
  });
});
afterEach(() => { cleanup(); vi.clearAllMocks(); });
const drawer = (visible = true) => <TerminalDrawer creds={{ profileId: 'p1' }} visible={visible} />;

it('listens before it opens the shell, so output sent before the answer is shown', async () => {
  let answer;
  answers.terminal_open = ({ terminalId }) => new Promise((resolve) => { answer = () => resolve({ ok: true, data: terminalId }); });
  render(drawer());
  await waitFor(() => expect(answer).toBeTruthy());
  expect(calls).toEqual(['listen pty-out', 'listen pty-exit', 'terminal_open']);
  const { profileId, terminalId } = invoke.mock.calls[0][1];
  expect(profileId).toBe('p1');
  act(() => handlers.get(`pty-out:${terminalId}`)({ payload: 'Welcome' }));
  await act(async () => answer());
  await screen.findByText('Connected');
  expect(terms[0].written).toEqual(['Welcome']);
});

it('sends a 100 KiB paste in order, one piece at a time, and keys typed meanwhile after it', async () => {
  const sent = [];
  let running = 0; let most = 0;
  answers.terminal_write = async ({ input }) => {
    running += 1; most = Math.max(most, running);
    await new Promise((resolve) => setTimeout(resolve, 1));
    sent.push(input.payload); running -= 1;
    return { ok: true, data: {} };
  };
  render(drawer());
  await screen.findByText('Connected');
  const paste = Array.from({ length: 100 * 1024 }, (_, n) => String.fromCharCode(97 + (n % 26))).join('');
  act(() => { terms[0].dataHandler(paste); terms[0].dataHandler('!'); });
  await waitFor(() => expect(sent).toHaveLength(5));
  expect(most).toBe(1);
  expect(Math.max(...sent.map((piece) => piece.length))).toBeLessThanOrEqual(32 * 1024);
  expect(new TextDecoder().decode(new Uint8Array(sent.flat())) === `${paste}!`).toBe(true);
});

it('a refused piece stops the rest of the paste and is shown', async () => {
  answers.terminal_write = async () => ({ ok: false, error: 'The shell takes no input' });
  render(drawer());
  await screen.findByText('Connected');
  await act(async () => terms[0].dataHandler('x'.repeat(100 * 1024)));
  await screen.findByText('The shell takes no input');
  expect(calls.filter((name) => name === 'terminal_write')).toHaveLength(1);
});

it('leaves no listener after a failed open, and closes a shell that opened too late', async () => {
  answers.terminal_open = async () => ({ ok: false, error: 'No shell' });
  const failed = render(drawer());
  await screen.findByText('No shell');
  expect(handlers.size).toBe(0);
  failed.unmount();

  let answer;
  answers.terminal_open = ({ terminalId }) => new Promise((resolve) => { answer = () => resolve({ ok: true, data: terminalId }); });
  const late = render(drawer());
  await waitFor(() => expect(answer).toBeTruthy());
  late.rerender(drawer(false));
  await act(async () => answer());
  await waitFor(() => expect(calls).toContain('terminal_close'));
  expect(handlers.size).toBe(0);
});
