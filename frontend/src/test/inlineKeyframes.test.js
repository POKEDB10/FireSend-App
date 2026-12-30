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

it('every keyframe named in an inline JSX animation is defined in the app CSS', () => {
  const all = files();
  const css = all.filter((f) => f.endsWith('.css')).map((f) => readFileSync(join(SRC, f), 'utf8')).join('\n');
  const defined = new Set([...css.matchAll(/@keyframes\s+([\w-]+)/g)].map((m) => m[1]));
  const used = [];
  for (const f of all.filter((x) => /\.(jsx?|tsx?)$/.test(x))) {
    const src = readFileSync(join(SRC, f), 'utf8');
    for (const m of src.matchAll(/animation:\s*['"`]([\w-]+)\s/g)) used.push(`${f}: ${m[1]}`);
  }
  expect(used.sort()).toEqual([
    'components/FileBrowser.jsx: fs-corner-ring-spin',
    'components/LocalBrowser.jsx: fs-corner-ring-spin',
    'viewers/PdfViewer.jsx: fs-spin',
  ]);
  expect(used.filter((u) => !defined.has(u.split(': ')[1]))).toEqual([]);
});
