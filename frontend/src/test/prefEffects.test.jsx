// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, render, renderHook, screen } from '@testing-library/react';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import BottomDock from '../components/shell/BottomDock.jsx';
import Editor from '../components/Editor.jsx';
import { useConnectionState } from '../hooks/useConnectionState.js';
import { PREF_DEFAULTS, setPrefs } from '../services/prefs.js';
import { playDone } from '../utils/doneSound.js';

const events = vi.hoisted(() => ({}));
vi.mock('../utils/doneSound.js', () => ({ playDone: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async (name, handler) => { events[name] = handler; return () => {}; }) }));

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
beforeEach(() => { vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.clearAllMocks(); vi.useRealTimers(); setPrefs(PREF_DEFAULTS); localStorage.clear(); });

const dock = (transfers = [], activeDockTab = 'queue') => (
  <BottomDock creds={{ profileId: 'p1', sessionId: 's1', host: 'h' }} transfers={transfers} completedTransfers={[]} logEntries={[]} activeDockTab={activeDockTab} onSetActiveDockTab={vi.fn()} />
);
const row = (status) => ({ id: 't1', status, direction: 'down', name: 'a.bin', remotePath: '/a.bin', size: 9, done: 0, speed: 0 });

it('each tab of the bottom area can be left out; an open one gives way to the queue', () => {
  render(dock([], 'timeline'));
  const names = () => screen.getAllByRole('tab').map((tab) => tab.textContent.replace(/[\s\d()]+$/, ''));
  const all = names();
  for (const [key, name] of [['tabActivity', 'Activity'], ['tabLog', 'Log'], ['tabTimeline', 'Timeline'], ['tabSync', 'Sync'], ['tabTerminal', 'Terminal']]) {
    act(() => { setPrefs({ [key]: false }); });
    expect(names(), key).toEqual(all.filter((tab) => tab !== name));
    act(() => { setPrefs({ [key]: true }); });
  }
  act(() => { setPrefs({ tabTimeline: false }); });
  expect(screen.getByRole('tab', { selected: true }).textContent).toMatch(/^Queue/);
});

it('the sound comes when the last transfer is done, not for a pause and only when it is switched on', () => {
  const { rerender } = render(dock([row('running')]));
  rerender(dock([]));
  expect(playDone).not.toHaveBeenCalled();
  setPrefs({ soundWhenDone: true });
  rerender(dock([row('running')]));
  rerender(dock([row('paused')]));
  expect(playDone).not.toHaveBeenCalled();
  rerender(dock([row('running')]));
  rerender(dock([]));
  expect(playDone).toHaveBeenCalledTimes(1);
});

it('the editor follows text size, tab size, line numbers and the current line', async () => {
  setPrefs({ editorFontSize: 20, editorTabSize: 8, editorLineNumbers: false, editorActiveLine: false });
  let view;
  render(<Editor value={'one\n\ttwo'} onChange={vi.fn()} onReady={(ready) => { view = ready; }} ref={(editor) => { view ??= editor?.getView?.(); }} />);
  await act(async () => {});
  expect(view.state.tabSize).toBe(8);
  expect(getComputedStyle(view.dom.querySelector('.cm-scroller')).fontSize).toBe('20px');
  expect(view.dom.querySelector('.cm-lineNumbers')).toBeNull();
  expect(view.dom.querySelector('.cm-activeLine')).toBeNull();
  act(() => { setPrefs({ editorFontSize: 11, editorTabSize: 2, editorLineNumbers: true, editorActiveLine: true }); });
  expect(view.state.tabSize).toBe(2);
  expect(getComputedStyle(view.dom.querySelector('.cm-scroller')).fontSize).toBe('11px');
  expect(view.dom.querySelector('.cm-lineNumbers')).not.toBeNull();
  expect(view.dom.querySelector('.cm-activeLine')).not.toBeNull();
});

it('a new file window starts with long lines wrapped as chosen', () => {
  const viewer = readFileSync(join(SRC, 'viewers/UniversalViewer.jsx'), 'utf8');
  expect(viewer).toContain("useState(() => getPref('editorWordWrap'))");
});

it('a lost connection is not opened again when that is off', async () => {
  vi.useFakeTimers();
  const lost = { sessionId: 's1', profileId: 'p1', state: 'disconnected', reason: 'Connection lost' };
  const connection = { alive: vi.fn(async () => lost), reconnect: vi.fn(async () => lost) };
  setPrefs({ autoReconnect: false });
  const onLog = vi.fn();
  renderHook(() => useConnectionState('s1', connection, onLog));
  await act(async () => { events['connection:state']?.({ payload: lost }); await vi.advanceTimersByTimeAsync(60_000); });
  expect(connection.reconnect).not.toHaveBeenCalled();
  setPrefs({ autoReconnect: true });
  await act(async () => { events['connection:state']?.({ payload: lost }); await vi.advanceTimersByTimeAsync(60_000); });
  expect(connection.reconnect).toHaveBeenCalled();
});
