import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseSync, traverse } from '@babel/core';
import { expect, it } from 'vitest';

const src = fileURLToPath(new URL('..', import.meta.url));
const files = readdirSync(src, { recursive: true }).map((f) => f.replaceAll('\\', '/'))
  .filter((f) => /\.(?:css|[jt]sx?)$/.test(f) && !/(^|\/)(test|vendor)\/|\.test\./.test(f))
  .map((file) => [file, readFileSync(join(src, file), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '')]);

it('styles avoid blur, broad transitions, heavy type, extra gradients and uppercase labels', () => {
  const found = [];
  for (const [file, text] of files) {
    const rest = file === 'index.css' ? text
      .replace('.fs-full-editor-status span:nth-child(2)::first-letter { text-transform: uppercase; }', '')
      .replace('linear-gradient(var(--fs-picture-veil), var(--fs-picture-veil))', '')
      .replace('linear-gradient(var(--fs-border-soft), var(--fs-border-soft))', '') : text;
    const banned = /backdrop-?filter|transition['"]?\s*:\s*['"`]?all\b|text-?transform['"]?\s*:\s*['"`]?uppercase\b|linear-gradient/gi;
    for (const [, weight] of rest.matchAll(/font-?weight['"]?\s*:\s*['"`]?(bold(?:er)?|[\d.]+)/gi)) {
      if (/^bold/i.test(weight) || Number(weight) > 600) found.push(`${file}: font weight ${weight}`);
    }
    for (const match of rest.matchAll(banned)) found.push(`${file}: ${match[0]}`);
  }
  expect(found).toEqual([]);
});

it('JSX text and CSS content use no emoji or symbol icons', () => {
  const icon = /[\p{Extended_Pictographic}\p{Regional_Indicator}\u2190-\u21ff\u25b2-\u25c5\u25ec-\u25ef\u25f8-\u25ff\u2700-\u27bf\u27f0-\u27ff\u2900-\u297f\u2b00-\u2bff\u00d7]|\u20e3/u;
  const found = [];
  for (const [file, text] of files) {
    const check = (value) => {
      if (icon.test(value)) found.push(`${file}: ${value.trim()}`);
    };
    if (file.endsWith('.css')) {
      for (const [, value] of text.matchAll(/\bcontent\s*:\s*([^;}]+)/gi)) {
        check(value.replace(/\\([\da-f]{1,6})\s?/gi, (_, hex) => String.fromCodePoint(parseInt(hex, 16))));
      }
    } else if (file.endsWith('x') && (icon.test(text) || /\\u|&#|&\w+;/.test(text))) {
      const ast = parseSync(text, { configFile: false, babelrc: false, parserOpts: { plugins: ['jsx', 'typescript'] } });
      traverse(ast, {
        JSXAttribute(path) { path.skip(); },
        JSXText({ node }) {
          const context = text.slice(node.start - 1, node.end + 1);
          check(/[}\d]\s*×\s*[{\d]/.test(context) ? node.value.replace('×', '') : node.value);
        },
        StringLiteral(path) {
          if (path.findParent((p) => p.isJSXExpressionContainer())) check(path.node.value);
        },
        TemplateElement(path) {
          if (path.findParent((p) => p.isJSXExpressionContainer())) check(path.node.value.cooked);
        },
      });
    }
  }
  expect(found).toEqual([]);
});
