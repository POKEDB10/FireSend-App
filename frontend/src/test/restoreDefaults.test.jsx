// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('the Advanced restore is not called a factory reset and says what it restores and what it keeps; RESET confirms it', () => {
  const onResetFactoryDefaults = vi.fn();
  render(<AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} onResetFactoryDefaults={onResetFactoryDefaults} />);
  expect(screen.getByText('Restore default settings')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Restore...' }));
  const dialog = screen.getByRole('dialog');
  expect(dialog.textContent).not.toMatch(/Factory Reset/i);
  expect(dialog.textContent).toMatch(/^Restore default settings/);
  expect(dialog.textContent).toMatch(/all settings go back to their defaults\. Connections are kept/);
  expect(within(dialog).getByRole('button', { name: 'Restore defaults' }).disabled).toBe(true);
  fireEvent.change(screen.getByLabelText('Type RESET to confirm'), { target: { value: 'RESET' } });
  fireEvent.click(within(dialog).getByRole('button', { name: 'Restore defaults' }));
  expect(onResetFactoryDefaults).toHaveBeenCalledTimes(1);
});

it('the restore no longer sends an empty transfer-settings patch (it changed nothing) and logs what it did', () => {
  const page = readFileSync(join(SRC, 'pages/SettingsPage.jsx'), 'utf8');
  expect(page).not.toContain('await client.transferSettings.set({});');
  expect(page).toContain("onLog?.('Restored default app settings', 'ok');");
  expect(page).toContain('onLog?.(`Restoring default app settings failed: ${String(err?.message || err)}`, \'err\');');
});
