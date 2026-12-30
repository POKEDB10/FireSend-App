import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const css = readFileSync(join(SRC, 'index.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

// Every rule block whose selector list is exactly `sel` (outside media queries the first match is the base rule).
function blocks(sel) {
  const out = [];
  const re = /([^{}]+)\{([^{}]*)\}/g;
  for (const m of css.matchAll(re)) {
    const selectors = m[1].split(',').map((s) => s.trim());
    if (selectors.includes(sel)) out.push(m[2]);
  }
  return out;
}

const SURFACES = ['.fs-top-chrome', '.fs-sidebar', '.fs-pane-tree', '.fs-pane-table', '.fs-bottom-dock',
  '.fs-history-row', '.fs-archive-view', '.fs-folder-fade', '.fs-page', '.fs-editor-workspace-tab', '.fs-editor-workspace-pane'];

it('app surfaces do not animate in on load or on every navigation', () => {
  for (const sel of SURFACES) {
    const animated = blocks(sel).filter((b) => /(^|[;\s])animation(?:-name)?:\s*(?!none\b)\S/.test(b));
    expect(animated, sel).toEqual([]);
  }
});

it('the log entrance and folder fade keyframes are gone', () => {
  expect(css).not.toMatch(/@keyframes\s+fs-log-enter\b/);
  expect(css).not.toMatch(/@keyframes\s+fs-folder-fade-in\b/);
});
