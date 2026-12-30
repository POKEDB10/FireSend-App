// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import ImportSshConfigModal from '../components/ImportSshConfigModal.jsx';
import CommandPaletteModal from '../components/CommandPaletteModal.jsx';
import RemoteUrlUploadModal from '../components/RemoteUrlUploadModal.jsx';

afterEach(() => { cleanup(); vi.useRealTimers(); });

const flush = () => act(() => { vi.runAllTimers(); });

it('Import SSH config, the command palette and URL upload are named dialogs that keep Tab inside and close on Escape', () => {
  vi.useFakeTimers();
  const cases = [
    ['Import SSH config', (onClose) => <ImportSshConfigModal isOpen onClose={onClose} />],
    ['Command palette', (onClose) => <CommandPaletteModal isOpen onClose={onClose} profiles={[]} />],
    ['Upload from a web address', (onClose) => <RemoteUrlUploadModal isOpen onClose={onClose} remoteDir="/srv" />],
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
    // Escape from a button where there is one (the palette's search field handles Escape itself)
    dialog.querySelector('button')?.focus();
    fireEvent.keyDown(document.activeElement, { key: 'Escape' });
    expect(onClose, name).toHaveBeenCalledTimes(1);
    cleanup();
  }
});
