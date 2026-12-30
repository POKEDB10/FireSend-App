import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const css = readFileSync(join(SRC, 'index.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
// The approved focus ring (SC-1): 2px solid accent, 2px offset.
const RING = /outline:\s*2px solid var\(--fs-accent\);\s*outline-offset:\s*2px;/;
const rulesFor = (selectorPart) => [...css.matchAll(/([^{}]+)\{([^}]*)\}/g)]
  .filter((m) => m[1].split(',').some((s) => s.trim() === selectorPart))
  .map((m) => m[2]);

it('the global keyboard focus ring uses the approved offset', () => {
  const bodies = [...css.matchAll(/:where\(button, input, select, textarea, \[role="button"\]\):focus-visible\s*\{([^}]*)\}/g)].map((m) => m[1]);
  expect(bodies).toHaveLength(1);
  expect(bodies[0]).toMatch(RING);
});

it('the toolbar connection button and native checkboxes show the ring despite their outline resets', () => {
  for (const sel of ['.fs-toolbar-connection-btn:focus-visible', 'input[type="checkbox"]:focus-visible']) {
    const bodies = rulesFor(sel);
    expect(bodies.length, sel).toBeGreaterThanOrEqual(1);
    expect(bodies.some((b) => RING.test(b)), sel).toBe(true);
  }
  // Placed after the reset it overrides, next to the component's other rules.
  expect(css.indexOf('.fs-toolbar-connection-btn:focus-visible')).toBeGreaterThan(css.indexOf('.fs-toolbar-connection-btn {'));
});
