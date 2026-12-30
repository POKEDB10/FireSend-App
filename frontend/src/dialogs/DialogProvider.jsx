import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';
import { Button } from '../components/ui/Button.jsx';
import { Input } from '../components/ui/Input.jsx';
import { Checkbox } from '../components/ui/Checkbox.jsx';
import { ModalOverlay, ModalPanel } from '../components/ui/Modal.jsx';
import { FOCUSABLE_SELECTOR, nextFocusable } from '../hooks/useModalFocus.js';

const DialogContext = createContext({
  prompt: async () => null,
  confirm: async () => false,
  alert: async () => {},
});

function DialogRenderer({ dialog, onResolve }) {
  const panelRef = useRef(null);
  const inputRef = useRef(null);
  const confirmRef = useRef(null);
  const previouslyFocusedRef = useRef(null);
  const [value, setValue] = useState(dialog?.options?.initialValue ?? '');
  const [checkboxChecked, setCheckboxChecked] = useState(!!dialog?.options?.checkboxInitialValue);

  useEffect(() => {
    if (!dialog) return undefined;
    setValue(dialog.options?.initialValue ?? '');
    setCheckboxChecked(!!dialog.options?.checkboxInitialValue);
  }, [dialog]);

  useEffect(() => {
    if (!dialog) return undefined;

    previouslyFocusedRef.current = document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;

    const root = document.getElementById('root');
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';

    if (root) {
      root.setAttribute('aria-hidden', 'true');
      try {
        root.inert = true;
      } catch {
        // Best effort only.
      }
    }

    const focusTimer = window.setTimeout(() => {
      // Enter presses the button that has the focus, so the answer it gives is the one that is marked.
      const target = dialog.kind === 'prompt' ? inputRef.current : confirmRef.current;
      (target || panelRef.current?.querySelector(FOCUSABLE_SELECTOR))?.focus();
    }, 0);

    const handleFocusIn = (event) => {
      if (!panelRef.current || panelRef.current.contains(event.target)) return;
      const target = nextFocusable(panelRef.current, false);
      target?.focus();
    };

    document.addEventListener('focusin', handleFocusIn);

    return () => {
      window.clearTimeout(focusTimer);
      document.removeEventListener('focusin', handleFocusIn);
      document.body.style.overflow = previousOverflow;
      if (root) {
        root.removeAttribute('aria-hidden');
        try {
          root.inert = false;
        } catch {
          // Best effort only.
        }
      }
      previouslyFocusedRef.current?.focus?.();
    };
  }, [dialog]);

  if (!dialog) return null;

  const { kind, options = {} } = dialog;
  const danger = options.tone === 'danger';
  const title = options.title || (kind === 'prompt' ? 'Input Required' : kind === 'confirm' ? 'Confirm Action' : 'Notice');
  const confirmLabel = options.confirmLabel || (kind === 'alert' ? 'OK' : 'Confirm');
  const cancelLabel = options.cancelLabel || 'Cancel';
  const confirmDisabled = kind === 'prompt' && options.requireValue && !String(value || '').trim();

  const resolveAndClose = async (result) => {
    try {
      if (typeof options.onResolve === 'function') {
        await options.onResolve(result, {
          value,
          checkboxChecked,
        });
      }
    } catch (error) {
      console.error('Dialog resolve hook failed:', error);
    }
    onResolve(result);
  };

  const handleCancel = () => {
    if (kind === 'prompt') {
      void resolveAndClose(null);
      return;
    }
    if (kind === 'confirm') {
      void resolveAndClose(false);
      return;
    }
    void resolveAndClose(undefined);
  };

  const handleConfirm = () => {
    if (confirmDisabled) return;
    if (kind === 'prompt') {
      void resolveAndClose(value);
      return;
    }
    if (kind === 'confirm') {
      void resolveAndClose(true);
      return;
    }
    void resolveAndClose(undefined);
  };

  const onKeyDown = (event) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      handleCancel();
      return;
    }
    if (event.key === 'Tab') {
      event.preventDefault();
      const target = nextFocusable(panelRef.current, event.shiftKey);
      target?.focus();
      return;
    }
    if (event.key === 'Enter') {
      // The key that opened the dialog may still be held down.
      if (event.repeat) event.preventDefault();
      else if (event.target?.tagName !== 'BUTTON') {
        event.preventDefault();
        handleConfirm();
      }
    }
  };

  return createPortal(
    <ModalOverlay
      variant="overlay"
      aria-hidden="false"
      style={{ zIndex: 20000 }}
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) {
          handleCancel();
        }
      }}
    >
      <ModalPanel
        variant="card"
        className="fs-modal-panel"
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="firesend-dialog-title"
        onKeyDown={onKeyDown}
        style={{ width: options.maxWidth || 400 }}
      >
        <div className="fs-modal-header">
          <h3 id="firesend-dialog-title">{title}</h3>
        </div>
        <div className="fs-modal-body">
          {options.message && <div className="fs-dialog-message">{options.message}</div>}
          {kind === 'prompt' && (
            <label>
              {options.inputLabel}
              <Input
                variant="input"
                ref={inputRef}
                value={value}
                onChange={(event) => setValue(event.target.value)}
                placeholder={options.placeholder || ''}
              />
            </label>
          )}
          {kind === 'confirm' && options.checkboxLabel && (
            <label>
              <Checkbox
                checked={checkboxChecked}
                onChange={(event) => setCheckboxChecked(event.target.checked)}
              />
              {options.checkboxLabel}
            </label>
          )}
        </div>
        <div className="fs-modal-footer">
          {kind !== 'alert' && (
            <Button variant="chrome" onClick={handleCancel}>
              {cancelLabel}
            </Button>
          )}
          <Button
            variant="chrome"
            className={danger ? 'fs-chrome-btn--danger' : undefined}
            active={!danger}
            onClick={handleConfirm}
            ref={confirmRef}
            disabled={confirmDisabled}
          >
            {confirmLabel}
          </Button>
        </div>
      </ModalPanel>
    </ModalOverlay>,
    document.body,
  );
}

export function DialogProvider({ children }) {
  const [queue, setQueue] = useState([]);

  const enqueue = useCallback((kind, options = {}) => new Promise((resolve) => {
    setQueue((current) => [
      ...current,
      {
        id: `${Date.now()}-${Math.random().toString(16).slice(2)}`,
        kind,
        options,
        resolve,
      },
    ]);
  }), []);

  const resolveCurrent = useCallback((result) => {
    setQueue((current) => {
      if (current.length === 0) return current;
      const [dialog, ...rest] = current;
      dialog.resolve(result);
      return rest;
    });
  }, []);

  const value = useMemo(() => ({
    prompt: (options) => enqueue('prompt', options),
    confirm: (options) => enqueue('confirm', options),
    alert: (options) => enqueue('alert', options),
  }), [enqueue]);

  const active = queue[0] || null;

  return (
    <DialogContext.Provider value={value}>
      {children}
      <DialogRenderer dialog={active} onResolve={resolveCurrent} />
    </DialogContext.Provider>
  );
}

export function useDialogs() {
  return useContext(DialogContext);
}
