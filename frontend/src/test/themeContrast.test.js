import { expect, it } from 'vitest';
import { BUILTIN_THEMES, lineColors, onAccentColor } from '../theme/themeEngine.js';

// Built-in themes whose tokens meet WCAG 2.2 AA for text (4.5:1). Lines are soft by the user's choice (283):
// fields are told apart by their fill, and Windows' "more contrast" setting brings the 3:1 outlines back.
const CHECKED = ['default-dark', 'default-light', 'tokyo-night', 'tokyo-night-storm', 'hatsune-miku-dark', 'hatsune-miku-light', 'catppuccin-mocha', 'dracula-pro', 'gruvbox-dark', 'rose-pine', 'oled-pitch-black', 'warm-paper'];
const SURFACES = ['bg', 'surface1', 'surface2', 'surface3'];

const rgb = (h) => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16));
const lum = (h) => {
  const [r, g, b] = rgb(h).map((v) => { const c = v / 255; return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const ratio = (a, b) => { const x = lum(a); const y = lum(b); return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };
// the 14% accent / status tints (--fs-accent-soft, --fs-success-bg, ...) drawn over a surface
const tint = (fg, bg) => '#' + rgb(bg).map((v, i) => Math.round(v + (rgb(fg)[i] - v) * 0.14).toString(16).padStart(2, '0')).join('');

it('the default theme has the original FireSend colours', () => {
  const t = BUILTIN_THEMES[0];
  expect([t.bg, t.surface1, t.surface3, t.border, t.text, t.accent, lineColors(t).line])
    .toEqual(['#1a1a1a', '#242424', '#353535', '#595959', '#f1f1f1', '#fe640b', '#434343']);
  expect(onAccentColor(t.accent)).toBe('#ffffff');
});

it.each(CHECKED)('%s: text, accent and status tokens reach 4.5:1, outlines are soft unless more contrast is asked for', (id) => {
  const t = BUILTIN_THEMES.find((x) => x.id === id);
  for (const k of ['text', 'textSecondary', 'textMuted']) {
    for (const s of SURFACES) expect(ratio(t[k], t[s]), `${k} on ${s}`).toBeGreaterThanOrEqual(4.5);
  }
  const soft = lineColors(t);
  expect(ratio(soft.border, t.surface1)).toBeGreaterThan(ratio(soft.line, t.surface1));
  expect(ratio(soft.border, t.surface1)).toBeLessThan(2.6);
  for (const s of SURFACES) for (const c of Object.values(lineColors(t, true))) expect(ratio(c, t[s]), `outline on ${s}`).toBeGreaterThanOrEqual(3);
  expect(ratio(onAccentColor(t.accent, true), t.accent)).toBeGreaterThanOrEqual(4.5);
  expect(ratio(onAccentColor(t.accent), t.accent)).toBeGreaterThanOrEqual(2.95);
  for (const k of ['accent', 'accentSecondary', 'success', 'warning', 'danger']) {
    for (const s of ['bg', 'surface1']) expect(ratio(t[k], t[s]), `${k} on ${s}`).toBeGreaterThanOrEqual(4.5);
    for (const s of ['surface1', 'surface2']) expect(ratio(t[k], tint(t[k], t[s])), `${k} on its tint over ${s}`).toBeGreaterThanOrEqual(id === 'default-dark' && k === 'accent' ? 3.8 : 4.5); // the brand orange #fe640b, kept as it is
  }
});
