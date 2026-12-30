// @vitest-environment jsdom
import { useRef, useState } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { useModalFocus } from '../hooks/useModalFocus.js';
import BatchRenameModal from '../components/BatchRenameModal.jsx';
import PermissionsModal from '../components/PermissionsModal.jsx';
import IntegrityRecheckModal from '../components/IntegrityRecheckModal.jsx';

afterEach(() => { cleanup(); vi.useRealTimers(); });

function Harness({ inner = false }) {
  const [open, setOpen] = useState(false);
  const [innerOpen, setInnerOpen] = useState(false);
  const panelRef = useRef(null);
  const innerRef = useRef(null);
  useModalFocus(panelRef, { open, onEscape: () => setOpen(false) });
  useModalFocus(innerRef, { open: innerOpen, onEscape: () => setInnerOpen(false) });
  return (
    <div>
      <button type="button" onClick={() => setOpen(true)}>Open</button>
      {open && (
        <div ref={panelRef} role="dialog" aria-modal="true" aria-label="Outer">
          <button type="button">First</button>
          <button type="button" disabled>Off</button>
          <button type="button" onClick={() => setInnerOpen(true)}>Last</button>
          {inner && innerOpen && (
            <div ref={innerRef} role="dialog" aria-modal="true" aria-label="Inner">
              <button type="button">Inner only</button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

const flush = () => act(() => { vi.runAllTimers(); });

it('focus moves in on open, Tab and Shift+Tab stay inside, Escape closes, focus returns to the opener', () => {
  vi.useFakeTimers();
  render(<Harness />);
  const opener = screen.getByText('Open');
  opener.focus();
  fireEvent.click(opener);
  flush();
  expect(document.activeElement.textContent).toBe('First');
  fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(document.activeElement.textContent).toBe('Last');
  fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(document.activeElement.textContent).toBe('First');
  fireEvent.keyDown(document.activeElement, { key: 'Tab', shiftKey: true });
  expect(document.activeElement.textContent).toBe('Last');
  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.activeElement).toBe(opener);
});

it('with a dialog open above it, only the top dialog answers Tab and Escape', () => {
  vi.useFakeTimers();
  render(<Harness inner />);
  fireEvent.click(screen.getByText('Open'));
  flush();
  fireEvent.click(screen.getByText('Last'));
  flush();
  expect(document.activeElement.textContent).toBe('Inner only');
  fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(document.activeElement.textContent).toBe('Inner only');
  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(screen.queryByLabelText('Inner')).toBeNull();
  expect(screen.getByLabelText('Outer')).toBeTruthy();
});

it('a key the app dialog already handled (default prevented) is left alone', () => {
  vi.useFakeTimers();
  render(<Harness />);
  fireEvent.click(screen.getByText('Open'));
  flush();
  const event = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
  event.preventDefault();
  act(() => { document.activeElement.dispatchEvent(event); });
  expect(screen.getByRole('dialog')).toBeTruthy();
});

it('Batch rename, Permissions and Recheck are named dialogs that close on Escape and keep Tab inside', () => {
  vi.useFakeTimers();
  const cases = [
    ['Rename files', (onClose) => <BatchRenameModal isOpen onClose={onClose} files={[{ name: 'a.txt', path: '/srv/a.txt' }]} parentPath="/srv" />],
    ['Permissions and owner', (onClose) => <PermissionsModal isOpen onClose={onClose} remotePath="/srv/a.txt" entryName="a.txt" initialPermissions={0o644} />],
    ['Compare with the server', (onClose) => <IntegrityRecheckModal open onClose={onClose} />],
  ];
  for (const [name, make] of cases) {
    const onClose = vi.fn();
    render(make(onClose));
    flush();
    const dialog = screen.getByRole('dialog', { name });
    expect(dialog.getAttribute('aria-modal'), name).toBe('true');
    expect(dialog.contains(document.activeElement), name).toBe(true);
    for (let i = 0; i < 30; i += 1) fireEvent.keyDown(document.activeElement, { key: 'Tab' });
    expect(dialog.contains(document.activeElement), name).toBe(true);
    fireEvent.keyDown(document.activeElement, { key: 'Escape' });
    expect(onClose, name).toHaveBeenCalledTimes(1);
    cleanup();
  }
});
