import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import { expect, it } from 'vitest';

const SRC = join(process.cwd(), 'src');
const files = readdirSync(SRC, { recursive: true }).map(String).map((f) => f.replaceAll('\\', '/'))
  .filter((f) => /\.(css|jsx|js)$/.test(f) && !f.startsWith('test/'));
const read = (f) => readFileSync(join(SRC, f), 'utf8');

it('every --fs- name that is used is also defined', () => {
  const all = files.map(read).join('\n');
  const defined = new Set([...all.matchAll(/(?:^\s*|setProperty\(\s*['"`]|['"])(--fs-[a-z0-9-]+)(?=['"`]?\s*[:,])/gm)].map((m) => m[1]));
  const sized = /^--fs-(font-size|radius)-/; // set in a loop by the theme engine
  // editorTheme.test.js checks every expansion of the syntax colour template.
  const missing = files.flatMap((f) => [...read(f).matchAll(/var\((?!--fs-code-\$\{name\})(--fs-[a-z0-9-]+)/g)]
    .filter((m) => !defined.has(m[1]) && !sized.test(m[1])).map((m) => `${f}: ${m[1]}`));
  expect(missing).toEqual([]);
});

// Files that need real colours: the engine, palettes to pick from, the page shown when the app fails, file-type icons,
// the terminal (its library takes no variables), and pages of a document, which are paper.
const OWN_COLOURS = /^(theme\/|main\.jsx|components\/(AppRecoveryBoundary|FileTypeIcon|FireSendLogo|settings\/|onboarding\/|shell\/TerminalDrawer)|viewers\/PdfViewer|pages\/settings\/(settingsSchema|SimpleSettings))/;

it('screens take their colours from the theme', () => {
  const literal = /#(?:[0-9a-f]{6}|[0-9a-f]{3})\b|rgba?\(/i;
  const found = files.filter((f) => !OWN_COLOURS.test(f)).flatMap((f) => {
    let text = read(f).replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '');
    if (f === 'index.css') {
      // The light theme and picture palette also define syntax colours outside :root.
      text = text.replace(/html\[data-theme(?:-id)?="[\w-]+"\]\s*\{[^}]*\}/g,
        (block) => block.replace(/--fs-code-[\w-]+:\s*#[\da-f]{6};/gi, ''))
        .replace(/:root \{[\s\S]*?\n\}/g, '').replace(/url\([^)]*\)/g, '')
        .replace(/[^{}]*(docx-paper|viewer-frame|media__stage|tour-spotlight)[^{}]*\{[^}]*\}/g, '');
    }
    return text.split('\n').filter((line) => literal.test(line)).map((line) => `${f}: ${line.trim().slice(0, 90)}`);
  });
  expect(found).toEqual([]);
});
