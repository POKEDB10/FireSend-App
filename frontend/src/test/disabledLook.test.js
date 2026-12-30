import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const css = readFileSync(join(SRC, 'index.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '').trim();

it('every native control has the approved disabled look as a last, zero-weight default', () => {
  const rule = /:where\(button, input, select, textarea\):disabled\s*\{\s*opacity:\s*0\.4;\s*cursor:\s*not-allowed;\s*\}$/;
  // Last in the file: it must beat plain `.class { cursor: pointer }` rules of the same specificity.
  const lastRule = css.slice(css.lastIndexOf('}', css.length - 2) + 1).trim();
  expect(lastRule).toMatch(rule);
});

it('component disabled rules that already exist keep their own values', () => {
  expect(css).toMatch(/\.fs-chrome-btn:disabled \{ opacity: 0\.4; cursor: not-allowed; pointer-events: none; \}/);
  expect(css).toMatch(/\.fs-stepper-btn:disabled\s*\{\s*opacity: 0\.35;\s*cursor: not-allowed;\s*\}/);
  expect(css).toMatch(/\.fs-address-bar__action:disabled \{ opacity: 0\.4; cursor: default; \}/);
});
