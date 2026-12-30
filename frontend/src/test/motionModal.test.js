import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const strip = (s) => s.replace(/\/\*[\s\S]*?\*\//g, '');
const index = strip(readFileSync(join(SRC, 'index.css'), 'utf8'));
const anim = strip(readFileSync(join(SRC, 'ui-animations.css'), 'utf8'));
const css = `${index}\n${anim}`;

function rules(text) {
  const out = [];
  for (const m of text.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    out.push({ selectors: m[1].split(',').map((s) => s.trim().replace(/\s+/g, ' ')), body: m[2] });
  }
  return out;
}
const MODALS = ['.fs-modal-overlay', '.fs-modal-panel', '.fs-modal-card'];

it('dialogs and full pages open without animation', () => {
  const app = readFileSync(join(SRC, 'App.jsx'), 'utf8');
  for (const title of ['Settings', 'Stats']) expect(app).toContain(`className="fs-page" aria-label="${title}"`);
  for (const sel of [...MODALS, '.fs-page']) {
    const matching = rules(css).filter((r) => r.selectors.some((s) => s.includes(sel)));
    expect(matching.some((r) => r.selectors.includes(sel)), sel).toBe(true);
    for (const { body } of matching) expect(body, sel).not.toMatch(/animation(?:-name)?:\s*(?!none\b)\S/);
  }
});

it('the OS reduced-motion setting explicitly disables dialog animations', () => {
  const media = index.match(/@media \(prefers-reduced-motion: reduce\)\s*\{([\s\S]*?)\n\}/);
  const disabled = rules(media[1]).filter((r) => /animation:\s*none !important/.test(r.body));
  for (const sel of MODALS) expect(disabled.flatMap((r) => r.selectors)).toContain(sel);
});

it('one spin keyframe and one .fs-spin rule', () => {
  expect([...css.matchAll(/@keyframes\s+fs-spin\b/g)]).toHaveLength(1);
  expect(css).not.toMatch(/@keyframes\s+fsSpin\b/);
  expect(rules(css).filter((r) => r.selectors.includes('.fs-spin'))).toHaveLength(1);
});
