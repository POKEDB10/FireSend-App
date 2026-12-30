import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

it('the file inspector headings are not tracked capitals and use sentence case', () => {
  const src = read('viewers/MetadataInspector.jsx');
  expect(src).not.toMatch(/textTransform:\s*'uppercase'/);
  expect(src).not.toMatch(/letterSpacing/);
  expect(src).toContain('<h2>File details</h2>');
  for (const title of ['File', 'Media', 'Text']) expect(src).toContain(`<Facts title="${title}"`);
  for (const label of ['Place', 'Path', 'Modified']) expect(src).toContain(`['${label}',`);
});

it('theme names and mode choices use sentence case without tracking', () => {
  const src = read('components/settings/ThemeStudioPanel.jsx');
  expect(src).toContain('<span title={theme.name}>{theme.name}</span>');
  const editor = read('components/settings/ThemeEditorDialog.jsx');
  for (const text of [src, editor]) expect(text).not.toMatch(/textTransform|letterSpacing/);
  expect(editor).toContain("[['dark', 'Dark'], ['light', 'Light']]");
  expect(editor).toContain("'Text and lines'");
  expect(editor).toContain("'Signals'");
});

it('the remote URL probe shows the name and size without tracked capitals', () => {
  const css = read('index.css');
  const body = css.match(/(^|\n)\.fs-dim\s*\{([^}]*)\}/);
  expect(body).not.toBeNull();
  expect(body[2]).not.toMatch(/text-transform|letter-spacing/);
  const modal = read('components/RemoteUrlUploadModal.jsx');
  expect(modal).toContain('<div className="fs-dim" role="status">');
  expect(modal).toContain("[effectiveFilename, probeResult?.totalSize ? formatSize(probeResult.totalSize) : 'size unknown', probeResult?.mimeType].filter(Boolean).join(', ')");
});
