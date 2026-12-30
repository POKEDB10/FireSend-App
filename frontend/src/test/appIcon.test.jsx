// @vitest-environment jsdom
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { cleanup, render } from '@testing-library/react';
import { afterEach, expect, it } from 'vitest';
import AppIcon from '../components/AppIcon';

const FALLBACK = 'circle[r="3"][opacity="0.25"]';
const NEW_ICONS = [
  'chevron-left', 'refresh-cw', 'x', 'menu', 'chart', 'bookmark', 'desktop', 'editor',
  'shield', 'sliders', 'fit', 'history', 'server', 'sync', 'trash', 'trash-2',
];
const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

function collectIconNames(directory = '', names = new Set()) {
  for (const entry of readdirSync(join(SRC, directory), { withFileTypes: true })) {
    const relativePath = directory ? `${directory}/${entry.name}` : entry.name;
    if (relativePath === 'test' || relativePath === 'types/generated') continue;
    if (entry.isDirectory()) {
      collectIconNames(relativePath, names);
      continue;
    }
    if (!entry.isFile() || !/\.[jt]sx?$/.test(entry.name)) continue;

    const source = readFileSync(join(SRC, relativePath), 'utf8');
    for (const [, , name] of source.matchAll(/\biconName\s*:\s*(['"])([\w-]+)\1/g)) {
      names.add(name);
    }
    for (const [, , literal, expression] of source.matchAll(/<AppIcon\b[^>]*?\sname\s*=\s*(?:(['"])([\w-]+)\1|\{([^}]*)\})/g)) {
      if (literal) names.add(literal);
      if (expression === undefined) continue;
      // Comparison operands in ternary conditions are never passed to AppIcon.
      const values = expression.replace(/(?:===?|!==?)\s*(['"])[^'"]*\1/g, '');
      for (const [, , name] of values.matchAll(/(['"])([\w-]+)\1/g)) names.add(name);
    }
  }
  return names;
}

afterEach(cleanup);

it.each(NEW_ICONS)('draws the %s icon', (name) => {
  const { container } = render(<AppIcon name={name} />);
  const svg = container.querySelector('svg');
  expect(svg.querySelector(FALLBACK)).toBeNull();
  expect(svg.querySelector('path, line, polyline, rect, circle')).not.toBeNull();
});

it('draws every icon name collected from app source', () => {
  const names = collectIconNames();
  expect(names.size).toBeGreaterThanOrEqual(44);
  // Also exercise aliases and names chosen at runtime now that view tabs are text only.
  const icons = readFileSync(join(SRC, 'components/AppIcon.jsx'), 'utf8');
  for (const [, name] of icons.matchAll(/case '([\w-]+)':/g)) names.add(name);
  expect(names.size).toBeGreaterThanOrEqual(60);
  for (const name of names) {
    const { container, unmount } = render(<AppIcon name={name} />);
    expect(container.querySelector(`svg ${FALLBACK}`), name).toBeNull();
    unmount();
  }
});

it.each(['no-such-icon'])('draws the fallback for %s', (name) => {
  const { container } = render(<AppIcon name={name} />);
  expect(container.querySelector(`svg ${FALLBACK}`)).not.toBeNull();
});
