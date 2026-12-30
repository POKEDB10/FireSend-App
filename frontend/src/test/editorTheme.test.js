import { readFileSync } from 'node:fs';
import { expect, it, vi } from 'vitest';
import { getRelativeLuminance, resolveTheme } from '../theme/themeEngine.js';
import { editorTheme } from '../services/editorTheme.js';

// Inspect the resolved styles before CodeMirror turns them into generated classes.
vi.mock('@codemirror/view', () => ({ EditorView: { theme: (rules) => rules } }));
vi.mock('@codemirror/language', () => ({ HighlightStyle: { define: (rules) => rules }, syntaxHighlighting: (rules) => rules }));

const css = readFileSync(new URL('../index.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
const [view, highlights] = editorTheme;
const styles = [...Object.values(view), ...highlights];

it('the editor takes its colours only from app tokens', () => {
  const source = readFileSync(new URL('../services/editorTheme.js', import.meta.url), 'utf8');
  expect(source).not.toMatch(/#[\da-f]{3,8}\b|\b(?:rgba?|hsla?)\(|var\((?!--fs-)/i);
  expect(view['&'].backgroundColor).toBe('var(--fs-editor-bg)');
  expect(css).toContain('--fs-editor-bg: var(--fs-bg)');
  for (const style of styles) {
    for (const [key, value] of Object.entries(style)) {
      if (!/(color|background|border(?:Left|Right|Top|Bottom)?|outline|shadow)$/i.test(key)) continue;
      if (['transparent', 'none', 0].includes(value)) continue;
      expect(value, key).toMatch(/var\(--fs-[\w-]+\)/);
    }
  }
});

it.each([['dark', ':root'], ['light', 'html[data-theme="light"]']])(
  'every %s syntax colour is defined and has at least 4.5:1 contrast on the file list', (mode, selector) => {
    const palette = css.split(selector + ' {')[1].split('}')[0];
    const tokens = new Set(styles.flatMap((style) => Object.values(style).join(' ').match(/--fs-code-[\w-]+/g) || []));
    expect(tokens.size).toBeGreaterThanOrEqual(5);
    const background = getRelativeLuminance(resolveTheme(mode).bg);
    for (const token of tokens) {
      const colour = palette.match(new RegExp(`${token}:\\s*(#[\\da-f]{6});`, 'i'));
      expect(colour, token).not.toBeNull();
      const foreground = getRelativeLuminance(colour[1]);
      const ratio = (Math.max(background, foreground) + 0.05) / (Math.min(background, foreground) + 0.05);
      expect(ratio, token).toBeGreaterThanOrEqual(4.5);
    }
  },
);
