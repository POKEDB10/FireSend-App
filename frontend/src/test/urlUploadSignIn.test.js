import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

it('the remote URL upload sign-in toggle uses plain words in sentence case', () => {
  const src = readFileSync(join(SRC, 'components/RemoteUrlUploadModal.jsx'), 'utf8');
  expect(src).not.toMatch(/HTTP Basic Authentication/);
  expect(src).toContain("{showAuth ? 'Hide sign-in' : 'Add sign-in'}");
});
