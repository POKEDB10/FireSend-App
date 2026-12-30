import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import { typeColumn } from '../utils/uiGeometry.js';

it('collapses Type below a list width of 480px and caps it at the chosen width', () => {
  expect(typeColumn(56)).toBe('clamp(0px, (100cqw - 480px) * 99, 56px)');
});

it.each(['LocalBrowser', 'FileBrowser'])('%s uses the responsive Type column in the header and rows', (name) => {
  const src = readFileSync(new URL(`../components/${name}.jsx`, import.meta.url), 'utf8');
  expect(src).toMatch(/const tableColumns = useMemo\(\s*\(\) => `[^`]*\$\{typeColumn\(columnWidths\.type\)\}/);
  expect(src).toContain('className="grid-headers" style={{ gridTemplateColumns: tableColumns }}');
  expect(src).toContain('tableColumns={tableColumns}');
  expect(src.match(/gridTemplateColumns: tableColumns/g)).toHaveLength(2);
});
