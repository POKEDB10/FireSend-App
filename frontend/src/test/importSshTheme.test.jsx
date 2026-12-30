// @vitest-environment jsdom
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import ImportSshConfigModal from '../components/ImportSshConfigModal.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('Import SSH config draws with the theme variables, not a fixed palette, in every theme', () => {
  render(<ImportSshConfigModal isOpen onClose={vi.fn()} />);
  const title = screen.getByText('Import SSH config');
  expect(title.matches('.fs-modal-header h3')).toBe(true);
  expect(title.style.color).toBe('');
  const panel = title.closest('.fs-modal-card');
  expect(panel.style.fontFamily).toBe('');
  expect(panel.style.color).toBe('');
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css.match(/\.fs-modal-header h3,\s*\.fs-modal-title \{([^}]*)\}/)[1]).not.toMatch(/\bcolor:/);
  expect(css).toMatch(/\.fs-modal-card \{[^}]*color: var\(--fs-text\);/);
  expect(css).toMatch(/body,\s*#root \{[^}]*font-family: var\(--fs-font-sans,/);
});

it('the fixed palette module is gone and nothing imports it', () => {
  expect(existsSync(join(SRC, 'styles/tokens.js'))).toBe(false);
  expect(readFileSync(join(SRC, 'components/ImportSshConfigModal.jsx'), 'utf8')).not.toMatch(/styles\/tokens'|CLight/);
});
