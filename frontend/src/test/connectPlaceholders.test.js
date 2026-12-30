import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const sidebar = readFileSync(join(SRC, 'components/ConnectionSidebar.jsx'), 'utf8');

it('the connection name and host fields have placeholders that fit the sidebar', () => {
  expect(sidebar).not.toContain('e.g. VPS, Nextcloud, S3');
  expect(sidebar).not.toContain('e.g. 192.168.1.100, example.com, or sftp://user@host:port');
  expect(sidebar).toContain('placeholder="Optional, e.g. Web server"');
  expect(sidebar).toContain('placeholder="e.g. files.example.com or 203.0.113.10"');
});
