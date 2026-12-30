import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
const css = read('index.css');
const ruleBody = (sel) => {
  const m = css.match(new RegExp(`(^|\\n)${sel.replace(/[.]/g, '\\.')}\\s*\\{([^}]*)\\}`));
  return m ? m[2] : null;
};

it('small transfer numbers use the UI font with tabular digits', () => {
  expect(ruleBody('.fs-activity-card > progress ~ span')).toMatch(/text-align:\s*right/);
  for (const sel of ['.fs-activity-card', '.fs-status-bar', '.fs-speed-rate', '.fs-status-bar__toggle', '.fs-speed-box']) {
    const body = ruleBody(sel);
    expect(body, sel).not.toBeNull();
    expect(body, sel).not.toMatch(/font-mono|monospace/);
    expect(body, sel).toMatch(/font-variant-numeric:\s*tabular-nums/);
  }
});

it('media player times use the UI font with tabular digits; code and paths keep mono', () => {
  for (const f of ['viewers/AudioViewer.jsx', 'viewers/VideoViewer.jsx']) {
    const src = read(f);
    expect(src, f).not.toMatch(/fontFamily: 'monospace'/);
    expect(src, f).toMatch(/fontVariantNumeric: 'tabular-nums'/);
  }
  // Paths stay mono (slop.md D11 keep list): one of the two .fs-address-bar__input rules sets it.
  expect(css).toMatch(/\.fs-address-bar__input\s*\{[^}]*monospace/);
});
