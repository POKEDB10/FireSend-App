import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (f) => readFileSync(join(SRC, f), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

// A glow = a shadow term centred on the element (x 0, y 0) with a blur (`0 0 8px ...`), or any non-ring term in the accent
// glow colour. A ring (`0 0 0 2px ...`, no blur) marks focus or selection and is allowed.
const isRing = (term) => /^\s*0\s+0\s+0\s+\d/.test(term);
const glowTerms = (value) => value.split(/,(?![^(]*\))/).filter((t) => !isRing(t) && (/^\s*0\s+0\s+[1-9]\d*(\.\d+)?px/.test(t) || /--fs-accent-glow/.test(t)));

it('no glow shadows in the app CSS', () => {
  const found = [];
  for (const f of ['index.css', 'ui-animations.css']) {
    for (const m of read(f).matchAll(/(box-shadow|text-shadow)\s*:\s*([^;}]+)/g)) {
      for (const t of glowTerms(m[2])) found.push(`${f}: ${m[1]}: ${t.trim()}`);
    }
  }
  expect(found).toEqual([]);
});

it('no glow shadows in inline styles of the HUD, picker and command palette', () => {
  const found = [];
  for (const f of ['components/QuickHUDOverlay.jsx', 'components/ProfilePicker.jsx', 'components/CommandPaletteModal.jsx']) {
    const src = read(f);
    // The value may be a multi-line ternary: look at the next three lines after each `boxShadow:`.
    for (const m of src.matchAll(/boxShadow:((?:[^\n]*\n){0,3})/g)) {
      const value = m[1].split(/\n\s*[a-zA-Z]+:/)[0];
      for (const s of value.matchAll(/'([^']*)'/g)) for (const t of glowTerms(s[1])) found.push(`${f}: ${t.trim()}`);
    }
  }
  expect(found).toEqual([]);
});
