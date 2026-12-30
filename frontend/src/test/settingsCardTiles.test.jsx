// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('settings groups have headings but no accent icon tiles', () => {
  render(<SimpleSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} />);
  expect(document.querySelector('.fs-settings-card__icon-badge')).toBeNull();
  expect(screen.getByRole('heading', { name: 'Look' })).toBeTruthy();
  expect(screen.getAllByRole('heading', { level: 2 }).map((h) => h.textContent))
    .toEqual(['Look', 'Transfers', 'FireSend']);
});

it('no CSS rule for the removed icon tile remains', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).not.toMatch(/\.fs-settings-card__icon-badge\b/);
});
