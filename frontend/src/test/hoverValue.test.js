// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';
import { applyThemeTokens, BUILTIN_THEMES, mixColors } from '../theme/themeEngine.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const prop = (name) => document.documentElement.style.getPropertyValue(name).trim().toLowerCase();

it('the hover colour differs from the control background in every built-in theme (6% light / 8% dark toward the text)', () => {
  for (const theme of BUILTIN_THEMES) {
    applyThemeTokens(theme);
    const weight = theme.mode === 'light' ? 0.06 : 0.08;
    expect(prop('--fs-hover'), theme.id).toBe(mixColors(theme.surface3, theme.text, weight).toLowerCase());
    expect(prop('--fs-hover'), theme.id).not.toBe(prop('--fs-panel-input'));
  }
});

it('the stylesheet fallbacks use the same blend', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  expect(css).not.toMatch(/--fs-hover: var\(--fs-surface-3\);/);
  expect(css).toMatch(/--fs-hover: color-mix\(in srgb, var\(--fs-surface-3\), var\(--fs-text\) 8%\);/);
});
