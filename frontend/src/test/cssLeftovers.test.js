import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

it('no empty CSS rules and no comment for the removed indeterminate bar', () => {
  for (const f of ['index.css', 'ui-animations.css']) {
    const css = readFileSync(join(SRC, f), 'utf8').replace(/\/\*[\s\S]*?\*\//g, (c) => (/sliding indeterminate bar/.test(c) ? c : ''));
    const empty = [...css.matchAll(/([^{}]+)\{\s*\}/g)].map((m) => m[1].trim());
    expect(empty, f).toEqual([]);
    expect(css, f).not.toMatch(/sliding indeterminate bar/);
  }
});
