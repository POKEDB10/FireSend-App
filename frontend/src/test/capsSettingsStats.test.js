import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
const css = read('index.css');
const ruleBody = (sel) => {
  const m = css.match(new RegExp(`(^|\\n)${sel.replace(/\./g, '\\.')}\\s*\\{([^}]*)\\}`));
  return m ? m[2] : null;
};

it('the settings navigation items and the stats summary labels are not tracked capitals', () => {
  for (const sel of ['.fs-stats-summary dt', '.fs-settings-nav__item', '.fs-settings-nav__item.active']) {
    const body = ruleBody(sel);
    expect(body, sel).not.toBeNull();
    expect(body, sel).not.toMatch(/text-transform/);
    expect(body, sel).not.toMatch(/letter-spacing/);
  }
  expect(ruleBody('.fs-settings-nav__item.active')).toMatch(/font-weight:\s*600/);
});

it('the stats summary labels are written in sentence case', () => {
  const src = read('pages/StatsPage.jsx');
  for (const t of ['Uploaded', 'Downloaded', 'Files finished', 'Open for', 'Queue', 'Server']) {
    expect(src).toContain(`label="${t}"`);
  }
});
