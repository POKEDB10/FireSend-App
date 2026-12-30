import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
const count = (text, re) => (text.match(re) || []).length;

it('the profile picker has no capitals, no letter tracking and no protocol chip; a live row says Connected', () => {
  const src = read('components/ProfilePicker.jsx');
  expect(count(src, /textTransform:\s*'uppercase'/g)).toBe(0);
  expect(src).not.toMatch(/letterSpacing/);
  expect(src).not.toContain("profile.protocol || 'SFTP'");
  expect(src).toContain('<span className="fs-profile-row__live">Connected</span>');
});

it('the SSH config import modal has no caps labels and uses sentence case', () => {
  const src = read('components/ImportSshConfigModal.jsx');
  expect(src).not.toMatch(/textTransform:\s*'uppercase'/);
  expect(src).toMatch(/Already exists/);
  expect(src).toMatch(/If the profile already exists/);
});
