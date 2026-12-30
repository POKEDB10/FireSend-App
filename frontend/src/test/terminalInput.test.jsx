// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

const terms = [];
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    constructor(options) { this.options = { ...options }; this.cols = 20; this.shown = ''; this.selection = ''; terms.push(this); }
    loadAddon(addon) { addon.term = this; }
    open() {}
    clear() {}
    reset() { this.shown = ''; }
    write(data) { this.shown += data; }
    writeln() {}
    input(data) { this.dataHandler(data); }
    paste(data) { this.dataHandler(data); }
    onData(handler) { this.dataHandler = handler; return { dispose() {} }; }
    onSelectionChange(handler) { this.selected = handler; }
    attachCustomKeyEventHandler(handler) { this.keyHandler = handler; }
    getSelection() { return this.selection; }
    hasSelection() { return this.selection !== ''; }
    clearSelection() { this.selection = ''; }
    dispose() {}
  },
}));
let width = 20;
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class { fit() { this.term.cols = width; } proposeDimensions() { return { cols: width, rows: 5 }; } },
}));
vi.mock('@xterm/xterm/css/xterm.css', () => ({}));
const handlers = new Map();
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async (name, handler) => { handlers.set(name.split(':')[0], handler); return () => {}; }) }));
let isConsole = false;
const sent = [];
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command, args) => {
    if (command === 'terminal_write') sent.push(new TextDecoder().decode(new Uint8Array(args.input.payload)));
    return { ok: true, data: command === 'terminal_is_console' ? isConsole : 't1' };
  }),
}));
let resized;
vi.stubGlobal('ResizeObserver', class { constructor(callback) { resized = callback; } observe() {} disconnect() {} });

import { invoke } from '@tauri-apps/api/core';
import TerminalDrawer from '../components/shell/TerminalDrawer.jsx';
import { PREF_DEFAULTS, setPrefs } from '../services/prefs.js';
import { wordWrapper } from '../utils/wordWrap.js';

const clipboard = { writeText: vi.fn(async () => {}), readText: vi.fn(async () => 'from the clipboard') };
beforeEach(() => {
  terms.length = 0; sent.length = 0; handlers.clear(); isConsole = false; width = 20;
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: clipboard });
});
afterEach(() => { cleanup(); setPrefs(PREF_DEFAULTS); vi.clearAllMocks(); });
const open = async () => {
  render(<TerminalDrawer creds={{ profileId: 'p1' }} visible />);
  await screen.findByText('Connected');
  return terms.at(-1);
};

it('the field sends a line with Enter, brings earlier lines back with the arrows, and Ctrl+C stops a program', async () => {
  await open();
  const field = screen.getByLabelText('Command');
  for (const line of ['ls -la', 'say hi']) {
    fireEvent.change(field, { target: { value: line } });
    fireEvent.keyDown(field, { key: 'Enter' });
    expect(field.value).toBe('');
  }
  await waitFor(() => expect(sent.join('')).toBe('ls -la\rsay hi\r'));
  fireEvent.keyDown(field, { key: 'ArrowUp' });
  fireEvent.keyDown(field, { key: 'ArrowUp' });
  fireEvent.keyDown(field, { key: 'ArrowUp' });
  expect(field.value).toBe('ls -la');
  fireEvent.keyDown(field, { key: 'ArrowDown' });
  expect(field.value).toBe('say hi');
  fireEvent.keyDown(field, { key: 'ArrowDown' });
  expect(field.value).toBe('');
  sent.length = 0;
  fireEvent.keyDown(field, { key: 'c', ctrlKey: true });
  await waitFor(() => expect(sent).toEqual(['\x03']));
});

it('the field, the text size, the kept lines and the cursor follow the settings', async () => {
  setPrefs({ terminalInputLine: false, terminalFontSize: 16, terminalScrollback: 900, terminalCursorBlink: false });
  const term = await open();
  expect(screen.queryByLabelText('Command')).toBeNull();
  expect(term.options).toMatchObject({ fontSize: 16, scrollback: 900, cursorBlink: false });
  act(() => { setPrefs({ terminalInputLine: true, terminalFontSize: 10 }); });
  expect(screen.getByLabelText('Command')).toBeTruthy();
  expect(term.options.fontSize).toBe(10);
});

it('Ctrl+C copies selected text and stays Ctrl+C without; Ctrl+V is left to the page', async () => {
  const term = await open();
  const key = (code) => term.keyHandler({ type: 'keydown', code, ctrlKey: true });
  expect(key('KeyC')).toBe(true);
  term.selection = 'a line';
  expect(key('KeyC')).toBe(false);
  expect(clipboard.writeText).toHaveBeenCalledExactlyOnceWith('a line');
  expect(key('KeyV')).toBe(false);
  expect(key('KeyD')).toBe(true);
});

it('copying on selection is off, pasting with the right button on, until the settings say otherwise', async () => {
  const term = await open();
  const area = document.querySelector('.fs-terminal-content');
  term.selection = 'picked';
  term.selected();
  expect(clipboard.writeText).not.toHaveBeenCalled();
  fireEvent.contextMenu(area);
  await waitFor(() => expect(sent).toEqual(['from the clipboard']));
  setPrefs({ terminalCopyOnSelect: true, terminalRightClickPaste: false });
  term.selected();
  expect(clipboard.writeText).toHaveBeenCalledExactlyOnceWith('picked');
  fireEvent.contextMenu(area);
  expect(clipboard.readText).toHaveBeenCalledTimes(1);
});

it('lines of a game console are wrapped at words, again when the width changes, and not for a shell', async () => {
  const line = '[12:00:01] Server started on port 25565\r\n';
  const shell = await open();
  act(() => handlers.get('pty-out')({ payload: line }));
  expect(shell.shown).toBe(line);
  cleanup();

  isConsole = true;
  const term = await open();
  act(() => handlers.get('pty-out')({ payload: line }));
  await waitFor(() => expect(term.shown).toBe('[12:00:01] Server \r\nstarted on port \r\n25565\r\n'));
  width = 30;
  act(() => resized());
  await waitFor(() => expect(term.shown).toBe('[12:00:01] Server started on \r\nport 25565\r\n'));
  act(() => { setPrefs({ terminalWordWrap: false }); });
  expect(term.shown).toBe(line);
});

it('wrapping counts no colours, cuts only words longer than a line, and stops where a program moves the cursor', () => {
  expect(wordWrapper(10)('\x1b[33maaaa\x1b[0m bbbb cc\r\n')).toBe('\x1b[33maaaa\x1b[0m bbbb \r\ncc\r\n');
  expect(wordWrapper(5)('abcdefgh ij')).toBe('abcdefgh \r\nij');
  expect(wordWrapper(4)('abcd  ef')).toBe('abcd\r\nef');
  const wrap = wordWrapper(5);
  expect(wrap('ab \x1b[2Acdef gh')).toBe('ab \x1b[2Acdef gh');
  expect(wrap('abc defg')).toBe('abc defg');
  const parts = wordWrapper(8);
  expect(parts('one two ') + parts('three')).toBe('one two \r\nthree');
});

it('what is typed at a password question is not kept, a half-written line is, and Enter in an input method sends nothing', async () => {
  await open();
  const field = screen.getByLabelText('Command');
  const say = (text) => act(async () => { handlers.get('pty-out')({ payload: text }); });
  const enter = (text) => { fireEvent.change(field, { target: { value: text } }); fireEvent.keyDown(field, { key: 'Enter' }); };
  await say('user@box:~$ ');
  enter('sudo ls');
  await say('sudo ls\r\n\x1b[1m[sudo] password for user:\x1b[0m ');
  enter('hunter2');
  await say('\r\nPassword> ');
  enter('hunter3');
  await say('\r\nuser@box:~$ ');
  fireEvent.change(field, { target: { value: 'half' } });
  fireEvent.keyDown(field, { key: 'ArrowUp' });
  expect(field.value).toBe('sudo ls');
  fireEvent.keyDown(field, { key: 'ArrowDown' });
  expect(field.value).toBe('half');
  sent.length = 0;
  fireEvent.keyDown(field, { key: 'Enter', isComposing: true });
  expect(field.value).toBe('half');
  expect(sent).toEqual([]);
});

it('a second terminal leaves the first one running', async () => {
  await open();
  fireEvent.click(screen.getByRole('button', { name: 'New terminal' }));
  await waitFor(() => expect(terms).toHaveLength(2));
  await screen.findAllByText('Connected');
  fireEvent.click(screen.getAllByRole('button', { name: 'Terminal 1' })[0]);
  expect(terms).toHaveLength(2);
  expect(invoke.mock.calls.filter(([command]) => command === 'terminal_close')).toEqual([]);
  expect(screen.getAllByLabelText('Command').map((field) => Boolean(field.closest('[hidden]')))).toEqual([false, true]);
});

it('closing one terminal leaves the others alone', async () => {
  await open();
  fireEvent.click(screen.getByRole('button', { name: 'New terminal' }));
  await waitFor(() => expect(screen.getAllByText('Connected')).toHaveLength(2));
  fireEvent.click(screen.getByRole('button', { name: 'Close' }));
  await waitFor(() => expect(screen.getAllByLabelText('Command')).toHaveLength(1));
  expect(invoke.mock.calls.filter(([command]) => command === 'terminal_close')).toHaveLength(1);
  expect(invoke.mock.calls.filter(([command]) => command === 'terminal_open')).toHaveLength(2);
  expect(screen.getByLabelText('Command').closest('[hidden]')).toBeNull();
});
