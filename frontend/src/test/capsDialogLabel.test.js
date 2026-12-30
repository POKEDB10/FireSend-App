import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

it('the prompt dialog input label is not tracked capitals', () => {
  const src = read('dialogs/DialogProvider.jsx');
  expect(src).not.toMatch(/textTransform:\s*'uppercase'/);
  expect(src).toMatch(/<label>\s*\{options\.inputLabel\}\s*<Input/);
  const label = read('index.css').match(/\.fs-modal-body label\s*\{([^}]*)\}/);
  expect(label).not.toBeNull();
  expect(label[1]).not.toMatch(/letter-spacing|text-transform/);
});

it('every prompt input label passed by the file browsers is in sentence case', () => {
  const labels = ['components/FileBrowser.jsx', 'components/LocalBrowser.jsx'].flatMap((f) =>
    [...read(f).matchAll(/inputLabel:\s*'([^']+)'/g)].map((m) => m[1]));
  expect(labels.length).toBeGreaterThanOrEqual(10);
  expect(labels.filter((l) => !/^[A-Z][^A-Z]*$/.test(l))).toEqual([]);
});
