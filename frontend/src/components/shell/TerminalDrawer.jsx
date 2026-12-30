import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import '@xterm/xterm/css/xterm.css';
import { Button } from '../ui/Button.jsx';
import { Input } from '../ui/Input.jsx';
import { getPref, usePrefs } from '../../services/prefs.js';
import { wordWrapper } from '../../utils/wordWrap.js';

// The backend refuses one write above 64 KiB.
const MAX_WRITE_BYTES = 32 * 1024;
// What a game console sent, kept to wrap it again when the width changes.
const MIN_KEPT_CHARS = 200_000;
const CHARS_PER_LINE = 120;
// "Password:" in any language, "Password> ". What is typed there is not kept.
const ASKS = /[:\uff1a]\s*$|pass(word|phrase|code)|\bpin\b/i;
const ESCAPES = new RegExp(`${String.fromCharCode(27)}\\[[0-9;?]*[A-Za-z]`, 'g');

function TerminalSession({ creds, visible, shown, onRemoved, children }) {
  const terminalContainerRef = useRef(null);
  const terminalRef = useRef(null);
  const fitAddonRef = useRef(null);
  const onDataDisposableRef = useRef(null);
  const terminalIdRef = useRef(null);
  const visibleRef = useRef(visible);
  const mountedRef = useRef(true);
  const encoderRef = useRef(new TextEncoder());
  const unlistenersRef = useRef([]);
  // Raised by every connect and close: an answer for an older number is stale.
  const attemptRef = useRef(0);
  // Game consoles only: what came so far, and the wrapper it went through.
  const consoleRef = useRef(null);
  const historyRef = useRef({ lines: [], at: 0, draft: '' });
  const prefs = usePrefs();

  const [terminalId, setTerminalId] = useState(null);
  const [error, setError] = useState(null);
  const [ended, setEnded] = useState(false);

  const profileId = creds?.profileId;
  // Terminal commands answer { ok, error }; a refusal (e.g. the PTY is gone) is shown instead of dropped.
  const reportRefusal = useCallback((res, id) => {
    if (terminalIdRef.current !== id) return; // that shell is over
    if (res && typeof res === 'object' && res.ok === false && mountedRef.current) setError(res.error || 'Terminal command failed');
  }, []);

  useEffect(() => {
    if (!visible) return;
    if (!profileId) {
      setError('Connect to a server first.');
      return;
    }
    setError(null);
  }, [profileId, visible]);

  useEffect(() => {
    visibleRef.current = visible;
  }, [visible]);

  useEffect(() => {
    terminalIdRef.current = terminalId;
  }, [terminalId]);

  useEffect(() => {
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const cleanupListeners = useCallback(() => {
    for (const unlisten of unlistenersRef.current) {
      try {
        unlisten();
      } catch {
        // no-op
      }
    }
    unlistenersRef.current = [];

    if (onDataDisposableRef.current) {
      try {
        onDataDisposableRef.current.dispose();
      } catch {
        // no-op
      }
      onDataDisposableRef.current = null;
    }
  }, []);

  const ensureTerminalInstance = useCallback(() => {
    if (!terminalContainerRef.current) return null;
    if (!terminalRef.current) {
      const computed = getComputedStyle(document.documentElement);
      const bg = computed.getPropertyValue('--fs-bg').trim() || '#1a1a1a';
      const fg = computed.getPropertyValue('--fs-text').trim() || '#f1f1f1';
      const cursor = computed.getPropertyValue('--fs-accent-secondary').trim() || '#38bdf8';

      const term = new Terminal({
        cursorBlink: getPref('terminalCursorBlink'),
        fontSize: getPref('terminalFontSize'),
        scrollback: getPref('terminalScrollback'),
        // The name itself: the terminal measures its letters on a canvas, which knows no var().
        fontFamily: computed.getPropertyValue('--fs-font-mono').trim() || 'monospace',
        theme: {
          background: bg,
          foreground: fg,
          cursor: cursor,
        },
      });
      const fitAddon = new FitAddon();
      term.loadAddon(fitAddon);
      term.open(terminalContainerRef.current);
      const copy = () => {
        const text = term.getSelection();
        if (text) navigator.clipboard?.writeText?.(text).catch(() => {});
        return Boolean(text);
      };
      term.onSelectionChange(() => { if (getPref('terminalCopyOnSelect')) copy(); });
      // Ctrl+C copies while text is selected; Ctrl+V reaches the page as a paste. Both would go to the shell as they are.
      term.attachCustomKeyEventHandler((event) => {
        if (!event.ctrlKey || event.shiftKey || event.altKey) return true;
        if (event.code === 'KeyC' && term.hasSelection()) {
          if (event.type === 'keydown') {
            copy();
            term.clearSelection();
          }
          return false;
        }
        return event.code !== 'KeyV';
      });
      terminalRef.current = term;
      fitAddonRef.current = fitAddon;
    }
    return terminalRef.current;
  }, []);

  const closeTerminal = useCallback(async () => {
    attemptRef.current += 1;
    cleanupListeners();
    const id = terminalIdRef.current;
    terminalIdRef.current = null;
    if (mountedRef.current) setTerminalId(null);
    if (!id) return;
    try {
      await invoke('terminal_close', { id });
    } catch {
      // no-op
    }
  }, [cleanupListeners]);

  // The lines of a game console, wrapped for the width the terminal has now.
  const wrapAgain = useCallback(() => {
    const received = consoleRef.current;
    const term = terminalRef.current;
    if (!received?.isConsole || !term) return;
    received.wrap = getPref('terminalWordWrap') ? wordWrapper(term.cols) : null;
    term.reset();
    term.write(received.wrap ? received.wrap(received.text) : received.text);
  }, []);

  const fitTerminal = useCallback(() => {
    const id = terminalIdRef.current;
    if (!visibleRef.current || !id || !fitAddonRef.current) return;
    if (terminalContainerRef.current.closest('[hidden]')) return; // no size; it is fitted when it is shown
    const before = terminalRef.current.cols;
    fitAddonRef.current.fit();
    if (terminalRef.current.cols !== before) wrapAgain();
    const dims = fitAddonRef.current.proposeDimensions();
    if (dims) {
      invoke('terminal_resize', { input: { id, cols: dims.cols, rows: dims.rows } }).then((res) => reportRefusal(res, id)).catch(() => {});
    }
  }, [reportRefusal, wrapAgain]);

  const connectTerminal = useCallback(async () => {
    if (!visibleRef.current || !profileId || terminalIdRef.current) return;
    const term = ensureTerminalInstance();
    if (!term) return;

    setError(null);
    setEnded(false);
    cleanupListeners();

    term.clear();
    term.writeln('Connecting to remote shell...');

    const attempt = ++attemptRef.current;
    const current = () => attempt === attemptRef.current && mountedRef.current && visibleRef.current;
    const id = crypto.randomUUID();
    const listeners = [];
    const decoder = new TextDecoder();
    const received = { text: '', wrap: null };
    consoleRef.current = received;
    let openedId = null;
    let exited = false;

    try {
      // Listening comes first: the login message can arrive before the answer of terminal_open.
      listeners.push(await listen(`pty-out:${id}`, (event) => {
        if (attempt !== attemptRef.current || !terminalRef.current) return;
        const text = typeof event.payload === 'string' ? event.payload : decoder.decode(new Uint8Array(event.payload), { stream: true });
        received.text += text;
        const room = Math.max(MIN_KEPT_CHARS, getPref('terminalScrollback') * CHARS_PER_LINE);
        if (received.text.length > 2 * room) received.text = received.text.slice(-room);
        terminalRef.current.write(received.wrap ? received.wrap(text) : text);
      }));
      listeners.push(await listen(`pty-exit:${id}`, () => {
        exited = true;
        if (attempt !== attemptRef.current) return;
        if (terminalRef.current) terminalRef.current.writeln('\r\n[Process Exited]');
        terminalIdRef.current = null;
        if (mountedRef.current) {
          setTerminalId(null);
          setError(null);
          setEnded(true);
        }
      }));

      if (current()) {
        const openRes = await invoke('terminal_open', { profileId, terminalId: id });
        if (openRes && typeof openRes === 'object' && openRes.ok === false) {
          throw new Error(openRes.error || 'Terminal connection failed');
        }
        openedId = (openRes && typeof openRes === 'object' && openRes.data) ? openRes.data : openRes;
      }

      if (!current()) {
        listeners.forEach((unlisten) => unlisten());
        if (openedId != null) await invoke('terminal_close', { id: openedId }).catch(() => {});
        return;
      }

      unlistenersRef.current = listeners;
      if (exited) return;
      terminalIdRef.current = openedId;
      setTerminalId(openedId);
      invoke('terminal_is_console', { profileId }).then((res) => {
        if (res?.data !== true || consoleRef.current !== received) return;
        received.isConsole = true;
        wrapAgain();
      }).catch(() => {});

      // One write at a time, so a long paste stays in order; a refusal drops the rest of what was typed so far.
      let queue = [];
      let sending = false;
      const send = async () => {
        if (sending) return;
        sending = true;
        while (queue.length && terminalIdRef.current === openedId) {
          const res = await invoke('terminal_write', { input: { id: openedId, payload: Array.from(queue.shift()) } }).catch(() => null);
          reportRefusal(res, openedId);
          if (!res || res.ok === false) queue = [];
        }
        queue = [];
        sending = false;
      };
      onDataDisposableRef.current = term.onData((data) => {
        if (terminalIdRef.current !== openedId) return;
        const bytes = encoderRef.current.encode(data);
        for (let at = 0; at < bytes.length; at += MAX_WRITE_BYTES) queue.push(bytes.slice(at, at + MAX_WRITE_BYTES));
        send();
      });

      requestAnimationFrame(() => fitTerminal());
    } catch (err) {
      listeners.forEach((unlisten) => unlisten());
      if (attempt !== attemptRef.current) return;
      const message = String(err?.message || err || 'Terminal connection failed');
      setError(message);
      if (terminalRef.current) {
        terminalRef.current.writeln(`\r\nConnection Error: ${message}`);
      }
      if (openedId != null) {
        try {
          await invoke('terminal_close', { id: openedId });
        } catch {
          // no-op
        }
      }
      terminalIdRef.current = null;
      if (mountedRef.current) setTerminalId(null);
    }
  }, [cleanupListeners, ensureTerminalInstance, fitTerminal, profileId, reportRefusal, wrapAgain]);

  useEffect(() => {
    if (!visible) {
      closeTerminal().catch(() => {});
      return;
    }
    connectTerminal().catch(() => {});
  }, [closeTerminal, connectTerminal, visible]);

  useEffect(() => {
    let timeoutId = 0;
    // The area changes without the window, too: the bar above it, or the side panel.
    const observer = new ResizeObserver(() => {
      clearTimeout(timeoutId);
      timeoutId = window.setTimeout(fitTerminal, 100);
    });
    observer.observe(terminalContainerRef.current);
    return () => {
      observer.disconnect();
      clearTimeout(timeoutId);
    };
  }, [fitTerminal]);

  useEffect(() => {
    const term = terminalRef.current;
    if (!term) return;
    Object.assign(term.options, { fontSize: prefs.terminalFontSize, scrollback: prefs.terminalScrollback, cursorBlink: prefs.terminalCursorBlink });
    fitTerminal();
    wrapAgain();
  }, [fitTerminal, prefs.terminalCursorBlink, prefs.terminalFontSize, prefs.terminalScrollback, prefs.terminalWordWrap, wrapAgain]);

  // Goes the same way as typing in the terminal itself. The shell expects Enter as a carriage return.
  const type = (text) => terminalRef.current?.input(text);
  const onInputKeyDown = (event) => {
    if (event.nativeEvent.isComposing) return; // Enter chooses a word there
    const field = event.currentTarget;
    const history = historyRef.current;
    if (event.key === 'Enter') {
      const lastLine = (consoleRef.current?.text ?? '').slice(-500).replace(ESCAPES, '').split('\n').at(-1);
      if (field.value && !ASKS.test(lastLine)) history.lines = [...history.lines.filter((line) => line !== field.value), field.value].slice(-200);
      history.at = history.lines.length;
      type(`${field.value}\r`);
      field.value = '';
      history.draft = '';
    } else if (event.key === 'ArrowUp' || event.key === 'ArrowDown') {
      if (history.at === history.lines.length) history.draft = field.value;
      history.at = Math.min(history.lines.length, Math.max(0, history.at + (event.key === 'ArrowUp' ? -1 : 1)));
      field.value = history.lines[history.at] ?? history.draft;
    } else if (event.ctrlKey && event.key.toLowerCase() === 'c' && field.selectionStart === field.selectionEnd) {
      type('\x03');
    } else return;
    event.preventDefault();
  };
  const onContextMenu = (event) => {
    if (!getPref('terminalRightClickPaste') || !terminalId) return;
    event.preventDefault();
    navigator.clipboard?.readText?.().then((text) => terminalRef.current?.paste(text)).catch(() => {});
  };

  useEffect(() => {
    return () => {
      attemptRef.current += 1;
      cleanupListeners();
      const id = terminalIdRef.current;
      if (id) invoke('terminal_close', { id }).catch(() => {});
      terminalIdRef.current = null;
      if (terminalRef.current) {
        terminalRef.current.dispose();
        terminalRef.current = null;
      }
      fitAddonRef.current = null;
    };
  }, [cleanupListeners]);

  return (
    <div className="fs-activity-tab" hidden={!visible || !shown}>
      <div className="fs-activity-drawer__toolbar">
        {children}
        <span className="fs-terminal-state">
          {error
            ? <span className="fs-danger">{error}</span>
            : terminalId
              ? <span className="fs-success">Connected</span>
              : ended ? 'Session ended' : 'Connecting...'}
        </span>
        <>
          <Button
            variant="chrome"
            onClick={async () => {
              await closeTerminal();
              await connectTerminal();
            }}
          >
            Reconnect
          </Button>
          <Button variant="chrome" onClick={onRemoved}>Close</Button>
        </>
      </div>
      <div ref={terminalContainerRef} className="fs-terminal-content" onContextMenu={onContextMenu} />
      {prefs.terminalInputLine && (
        <div className="fs-terminal-input">
          <Input variant="input" aria-label="Command" placeholder="Type a command and press Enter" autoComplete="off" spellCheck={false}
            disabled={!terminalId} onKeyDown={onInputKeyDown} />
        </div>
      )}
    </div>
  );
}

export default function TerminalDrawer({ creds, visible }) {
  const initialSessionIdRef = useRef(Date.now());
  const [sessions, setSessions] = useState(() => [initialSessionIdRef.current]);
  const [activeSession, setActiveSession] = useState(() => initialSessionIdRef.current);

  const addSession = useCallback(() => {
    const id = Date.now() + Math.floor(Math.random() * 1000);
    setSessions((previous) => [...previous, id]);
    setActiveSession(id);
  }, []);

  const removeSession = (id) => {
    const rest = sessions.filter((sessionId) => sessionId !== id);
    setSessions(rest);
    if (activeSession === id) setActiveSession(rest.at(-1) ?? null);
  };

  if (sessions.length === 0) {
    return <div className="fs-activity-drawer__toolbar" hidden={!visible}>
      <Button variant="chrome" onClick={addSession}>New terminal</Button>
    </div>;
  }

  // Each keeps its shell while another one is looked at.
  return sessions.map((session) => (
    <TerminalSession key={session} creds={creds} visible={visible} shown={session === activeSession} onRemoved={() => removeSession(session)}>
      {sessions.map((id, index) => (
        <Button key={id} variant="chrome" aria-pressed={activeSession === id}
          onClick={() => setActiveSession(id)}>Terminal {index + 1}</Button>
      ))}
      <Button variant="chrome" onClick={addSession}>New terminal</Button>
    </TerminalSession>
  ));
}
