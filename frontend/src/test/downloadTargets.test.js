import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

it('a remote download decides filesOnly from the items it was given, not from a remembered selection', () => {
  const src = readFileSync(join(SRC, 'components/FileBrowser.jsx'), 'utf8');
  const start = src.indexOf('const queueDownloads = useCallback(');
  const end = src.indexOf('const queueRemoteCopySameServer', start);
  expect(start).toBeGreaterThan(-1);
  const body = src.slice(start, end);
  // queueDownloads is memoized without the selection, so reading selectedEntries inside it saw an old selection:
  // a folder picked after the last re-memo went out with filesOnly: true and the backend treated it as one file.
  expect(body).toContain("const hasDirectories = targets.some((e) => getEntryType(e) === 'dir');");
  expect(body).not.toContain('selectedEntries');
});
