import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';
import { settingRow } from '../pages/settings/registry.ts';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

it('the main page always starts the main shell; files open on a page of their own (files.html)', () => {
  expect(existsSync(join(SRC, 'components/RemoteEditorWindow.jsx'))).toBe(false);
  const main = readFileSync(join(SRC, 'main.jsx'), 'utf8');
  expect(main).not.toMatch(/RemoteEditorWindow|parseEditorLaunchContext|editorLaunch/);
  expect(main).toContain('<Shell />');
  expect(readFileSync(join(SRC, '../files.html'), 'utf8')).toContain('/src/files.jsx');
  expect(readFileSync(join(SRC, '../vite.config.js'), 'utf8')).toContain("input: ['index.html', 'files.html']");
});

it('the legacy theme key has no reader left and is retired', () => {
  expect(settingRow('theme').status).toBe('retired');
});
