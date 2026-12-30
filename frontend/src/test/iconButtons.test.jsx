// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { SettingsHeader } from '../pages/settings/SettingsHeader.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
afterEach(cleanup);

it('toolbar, refresh, close and disconnect icon buttons use the one icon-button look', () => {
  const top = read('components/shell/TopChrome.jsx');
  expect(top).not.toMatch(/variant="toolbar-disconnect"/);
  expect(top.match(/<IconButton\s+variant="icon"/g)).toHaveLength(2);
  expect((top.match(/<IconButton\s+variant="toolbar"/g) || []).length).toBe(1);
  for (const f of ['pages/settings/SettingsHeader.jsx', 'pages/StatsPage.jsx']) {
    const src = read(f);
    expect(src, f).not.toMatch(/<IconButton\s+variant="settings"/);
    expect(src, f).not.toMatch(/variant="settings-close"/);
  }
});

it('the settings page close button uses the icon-button look and goes back', () => {
  const onBack = vi.fn();
  render(<SettingsHeader mode="simple" onModeChange={vi.fn()} searchQuery="" onSearchChange={vi.fn()} onBack={onBack} />);
  const close = screen.getByRole('button', { name: 'Close settings' });
  expect(close.title).toBe('Close settings (Esc)');
  expect(close.className).toBe('fs-icon-btn');
  fireEvent.click(close);
  expect(onBack).toHaveBeenCalledTimes(1);
});
