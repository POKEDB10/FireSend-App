import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const schema = readFileSync(join(SRC, 'pages/settings/settingsSchema.js'), 'utf8');
const helpOf = (key) => {
  const at = schema.indexOf(`key: '${key}'`);
  const next = schema.indexOf("key: '", at + 5);
  const block = schema.slice(at, next < 0 ? undefined : next);
  const m = block.match(/help: '([^']*)'/);
  return m ? m[1] : null;
};

it('settings help lines stay only where they add a unit, range or consequence (25 lines)', () => {
  expect((schema.match(/^\s+help: '/gm) || []).length).toBe(25);
  for (const key of ['autoReconnect', 'themeMode', 'soundWhenDone']) {
    expect(helpOf(key), key).toBeNull();
  }
  expect(helpOf('maxParallelFiles')).toBe('From 8 on, up to eight small files count as one.');
  expect(helpOf('askBeforeDelete')).toBe('What is deleted on the server is gone for good.');
});

it('no help line overclaims or describes something the app does not do', () => {
  expect(helpOf('integrityVerifySha256')).not.toMatch(/100%|guarantee/);
  expect(helpOf('lowResourceMode')).not.toMatch(/blur|glass|glow/);
  expect(helpOf('sftpRequestKib')).toBeNull();
  expect(schema).not.toMatch(/help: '[^']*[^\x20-\x7e][^']*'/);
});
