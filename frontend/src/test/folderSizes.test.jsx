// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it, vi } from 'vitest';
import { renderHook, waitFor } from '@testing-library/react';
import { useDirectorySizes } from '../hooks/useDirectorySizes.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

const ENTRIES = [{ name: 'ok', type: 'dir', path: '/srv/ok' }, { name: 'locked', type: 'dir', path: '/srv/locked' }];

it('a folder whose size lookup failed stays unknown instead of becoming 0 B', async () => {
  // Real shape of a size lookup: { size, truncated }; a denied folder rejects.
  const fetchDirSize = vi.fn((path) => (path === '/srv/ok'
    ? Promise.resolve({ size: 4096, truncated: false })
    : Promise.reject(new Error('Permission denied'))));
  const { result } = renderHook(() => useDirectorySizes({ entries: ENTRIES, currentDirectoryKey: '/srv', fetchDirSize }));
  await waitFor(() => expect(result.current.directorySizes['/srv/ok']).toBe(4096));
  await waitFor(() => expect(fetchDirSize).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(result.current.directorySizes['/srv/locked']).not.toBeNull());
  expect('/srv/locked' in result.current.directorySizes).toBe(true);
  expect(result.current.directorySizes['/srv/locked']).toBeUndefined();
});

it('folder sizes read "..." while loading and stay blank when unknown, in both lists', () => {
  const remote = read('components/FileBrowser.jsx');
  const local = read('components/LocalBrowser.jsx');
  for (const list of [remote, local]) {
    expect(list.match(/=== null \? '\.\.\.' : directorySizes.*?=== undefined \? ''/g)).toHaveLength(1);
  }
});

it('the remote list keeps Size and Type apart and writes the type in one casing', () => {
  const remote = read('components/FileBrowser.jsx');
  expect(remote).not.toMatch(/textTransform: 'capitalize' \}\}>\{type\}/);
  expect(remote).toMatch(/className="fs-file-cell fs-file-size">[\s\S]*?<\/span>\s*<span className="fs-file-cell">\{type\}<\/span>/);
  expect(read('index.css')).toMatch(/\.fs-file-size\s*\{\s*padding-right: 10px;\s*text-align: right;/);
});

it('the remote Type header lines up with its cells', () => {
  const remote = read('components/FileBrowser.jsx');
  expect(remote).toContain('<SortButton column="type" sortKey={sortKey} sortDirection={sortDirection} onSort={toggleSort}>Type</SortButton>');
  const css = read('index.css');
  expect(css).toMatch(/\.grid-headers,\s*\.grid-row\s*\{[^}]*column-gap: 6px;\s*padding: 0 8px;/);
  expect(css).toMatch(/\.fs-sort-header\s*\{[^}]*padding: 0;\s*text-align: left;/);
});
