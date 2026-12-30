import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const css = (readFileSync(join(SRC, 'index.css'), 'utf8') + '\n' + readFileSync(join(SRC, 'ui-animations.css'), 'utf8'))
  .replace(/\/\*[\s\S]*?\*\//g, '');

it('no hover or focus state lifts or grows its element', () => {
  const lifts = [];
  for (const m of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const selector = m[1].trim().replace(/\s+/g, ' ');
    if (!/:(hover|focus)/.test(selector)) continue;
    const t = m[2].match(/transform:\s*([^;]+)/);
    if (t && /translateY\(-|scale\(1\.\d*[1-9]/.test(t[1])) lifts.push(`${selector} -> ${t[1].trim()}`);
  }
  expect(lifts).toEqual([]);
});
