// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { SettingsHeader } from '../pages/settings/SettingsHeader.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('the settings header has no mode badge next to the title; the mode switch alone shows the mode', () => {
  const onModeChange = vi.fn();
  render(<SettingsHeader mode="simple" onModeChange={onModeChange} searchQuery="" onSearchChange={vi.fn()} />);
  expect(document.querySelector('.fs-settings-mode-badge')).toBeNull();
  expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Settings');
  fireEvent.click(screen.getByRole('radio', { name: /Advanced/ }));
  expect(onModeChange).toHaveBeenCalledWith('advanced');
});

it('no CSS rule for the removed badge remains', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).not.toMatch(/\.fs-settings-mode-badge\b/);
});
