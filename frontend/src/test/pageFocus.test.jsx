// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(() => { cleanup(); vi.useRealTimers(); });
const flush = () => act(() => { vi.runAllTimers(); });

it('the restore-defaults dialog is named, keeps Tab inside, and Escape closes only it', () => {
  vi.useFakeTimers();
  const onResetFactoryDefaults = vi.fn();
  render(<AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} onResetFactoryDefaults={onResetFactoryDefaults} />);
  const opener = screen.getByRole('button', { name: 'Restore...' });
  opener.focus();
  fireEvent.click(opener);
  flush();
  const dialog = screen.getByRole('dialog', { name: 'Restore default settings' });
  expect(dialog.contains(document.activeElement)).toBe(true);
  for (let i = 0; i < 10; i += 1) fireEvent.keyDown(document.activeElement, { key: 'Tab' });
  expect(dialog.contains(document.activeElement)).toBe(true);
  fireEvent.keyDown(document.activeElement, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(onResetFactoryDefaults).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(opener);
});

it('the Settings and Stats pages use the shared keyboard hook instead of an overlay-only Escape handler', () => {
  const app = readFileSync(join(SRC, 'App.jsx'), 'utf8');
  expect(app).not.toMatch(/if \(e\.key === 'Escape'\) setActiveView\('workbench'\);/);
  expect(app).toContain("useModalFocus(settingsPanelRef, { open: activeView === 'settings', trap: false, onEscape: () => setActiveView('workbench') });");
  expect(app).toContain("useModalFocus(statsPanelRef, { open: activeView === 'stats', trap: false, onEscape: () => setActiveView('workbench') });");
  expect(app).toContain('<section ref={settingsPanelRef} className="fs-page" aria-label="Settings">');
  expect(app).toContain('<section ref={statsPanelRef} className="fs-page" aria-label="Stats">');
});
