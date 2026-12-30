import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

it('the current breadcrumb segment is text coloured, not accent', () => {
  const css = read('index.css');
  const active = [...css.matchAll(/(^|\n)\.fs-breadcrumb--active(:hover)?\s*\{([^}]*)\}/g)].map((m) => m[3]);
  expect(active.length).toBeGreaterThanOrEqual(1);
  expect(active.filter((body) => /--fs-accent/.test(body))).toEqual([]);
  expect(css).toMatch(/\.fs-breadcrumb--active\s*\{\s*color:\s*var\(--fs-text\);/);
});

it('the remote toolbar upload buttons use the default icon tone, not the success green', () => {
  const src = read('components/FileBrowser.jsx');
  for (const label of ['Upload', 'Upload folder', 'Upload from a web address']) {
    const at = src.indexOf(`aria-label="${label}"`);
    expect(at, label).toBeGreaterThan(0);
    // From the opening <IconButton to its icon: covers every prop, including ones after an arrow function.
    const tag = src.slice(src.lastIndexOf('<IconButton', at), src.indexOf('<AppIcon', at));
    expect(tag, label).not.toMatch(/tone=/);
  }
});
