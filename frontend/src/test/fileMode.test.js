import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const MODULE = join(SRC, 'utils/fileMode.js');

it('formats a listing mode as ls does (real RemoteEntry.permissions values, type bits included)', async () => {
  expect(existsSync(MODULE)).toBe(true);
  const { formatMode } = await import('../utils/fileMode.js');
  expect(formatMode(16877)).toBe('drwxr-xr-x'); // 0o40755, a directory
  expect(formatMode(33188)).toBe('-rw-r--r--'); // 0o100644, a file
  expect(formatMode(0o120777)).toBe('lrwxrwxrwx'); // a symlink
  expect(formatMode(0o100600)).toBe('-rw-------');
  expect(formatMode(null)).toBeNull();
  expect(formatMode(undefined)).toBeNull();
});

it('the remote listing shows the formatted mode, with the octal value as the tooltip', () => {
  const src = readFileSync(join(SRC, 'components/FileBrowser.jsx'), 'utf8');
  expect(src).not.toMatch(/\{entry\.permissions \|\| '-'\}/);
  const cells = src.match(/title=\{entry\.permissionsOctal \|\| undefined\}>\{formatMode\(entry\.permissions\) \|\| '-'\}/g) || [];
  expect(cells.length).toBe(1);
});
