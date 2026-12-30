import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
function files(dir = '', out = []) {
  for (const e of readdirSync(join(SRC, dir), { withFileTypes: true })) {
    const rel = dir ? `${dir}/${e.name}` : e.name;
    if (rel === 'test' || rel === 'types/generated') continue;
    if (e.isDirectory()) files(rel, out); else out.push(rel);
  }
  return out;
}
const all = files();
const css = all.filter((f) => f.endsWith('.css')).map((f) => readFileSync(join(SRC, f), 'utf8')).join('\n');
const code = all.filter((f) => /\.(jsx?|tsx?)$/.test(f)).map((f) => readFileSync(join(SRC, f), 'utf8')).join('\n');
const used = (name, text) => new RegExp(`(^|[^\\w-])${name}([^\\w-]|$)`, 'm').test(text);

it('every @keyframes in the app CSS is used by a rule or an inline style', () => {
  const names = [...css.matchAll(/@keyframes\s+([\w-]+)/g)].map((m) => m[1]);
  expect(names.sort()).toEqual(['fs-corner-ring-spin', 'fs-spin']);
  const withoutDefs = css.replace(/@keyframes\s+[\w-]+/g, '');
  const unused = [...new Set(names)].filter((n) => !used(n, withoutDefs) && !used(n, code));
  expect(unused).toEqual([]);
});

it('no rules for the removed connect screen classes and no zero-width glow terms remain', () => {
  expect(css).not.toMatch(/\.connect-(shell|header|main|card|label-strip|advanced)\b/);
  expect(css).not.toMatch(/\.theme-toggle-btn\b/);
  expect(css).not.toMatch(/--fs-glow-spread/);
});
