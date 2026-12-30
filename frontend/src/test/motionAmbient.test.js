import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (f) => readFileSync(join(SRC, f), 'utf8');
const css = read('index.css') + read('ui-animations.css');

it('no idle loop or pop animations remain (pulse glow, bobbing label, count pop, connect pulse)', () => {
  for (const name of ['fs-pulse-glow', 'fs-drop-label-bob', 'fs-count-pop', 'fs-connection-pulse']) {
    expect(css, name).not.toContain(name);
  }
});

it('the profile picker active dot does not pulse', () => {
  const src = read('components/ProfilePicker.jsx');
  expect(src).not.toMatch(/animation:\s*'fs-pulse/);
});

it('loading spinners turn but saving text, drop targets and dialogs stay still', () => {
  expect(css).toMatch(/\.fs-spin\s*\{[^}]*animation:\s*fs-spin /);
  expect(css).toMatch(/\.fs-browser-refresh-indicator__ring\s*\{[^}]*animation:\s*fs-corner-ring-spin /);
  expect(read('components/DirectoryTree.jsx')).toContain('<span className="fs-directory-tree__loading">Loading</span>');
  expect(read('viewers/UniversalViewer.jsx')).toContain("saving ? 'Saving' : dirty ? 'Not saved'");
  for (const sel of ['.fs-directory-tree__loading', '.fs-viewer-toolbar__meta', '.fs-drop-overlay', '.fs-modal-overlay']) {
    const rule = css.split('\n' + sel + ' {')[1].split('}')[0];
    expect(rule, sel).not.toMatch(/animation:/);
  }
});
